import test from "node:test";
import assert from "node:assert/strict";
import vm from "node:vm";
import { Clock, VIDEO, audio, facade, read } from "./harness.mjs";

const names = t => t.avplay.calls.map(c => c[0]);
const clean = t => assert.deepEqual(t.avplay.violations, []);

test("a source opens in Samsung's order, starts at its bookmark, and proves itself by a running clock", () => {
  const t = facade();
  t.start();
  assert.equal(t.video.paused, false, "wanted from the first moment, so a hung prepare counts as a stall");
  // What player.start() does to resume.
  t.video.addEventListener("loadedmetadata", () => { t.video.currentTime = 750; });
  t.clock.run(400);
  assert.deepEqual(names(t), ["open", "setListener", "setDisplayRect", "setDisplayMethod", "setSilentSubtitle", "prepareAsync", "getDuration", "seekTo"]);
  assert.deepEqual(t.avplay.calls[2], ["setDisplayRect", 0, 0, 1920, 1080]);
  assert.equal(t.video.currentTime, 750, "already its place while still seeking");
  assert.equal(t.video.videoWidth, 0);
  t.clock.run(400);
  assert.equal(names(t).at(-1), "play", "only after the seek settled");
  assert.ok(!t.events.includes("playing"), "play() alone shows nothing");
  t.clock.run(600);
  assert.deepEqual(t.events, ["play", "loadedmetadata", "seeked", "playing"]);
  assert.deepEqual([t.video.videoWidth, t.video.videoHeight, t.video.readyState, t.video.duration], [3840, 1600, 4, 7200]);
  assert.ok(Math.abs(t.video.currentTime - 750.5) < 0.3);
  clean(t);
});

test("relative seeks add up while one is in flight, and only the last target is sent", () => {
  const t = facade();
  t.start();
  t.clock.run(2000);
  t.video.currentTime = 100;
  for (let i = 0; i < 5; i++) t.video.currentTime += 15;
  assert.equal(t.video.currentTime, 175);
  assert.equal(t.video.seeking, true);
  t.clock.run(900);
  assert.deepEqual(t.avplay.calls.filter(c => c[0] === "seekTo").map(c => c[1]), [100_000, 175_000]);
  assert.equal(t.video.seeking, false);
  assert.equal(t.events.filter(e => e === "seeked").length, 1);
  t.video.currentTime = 0;
  t.clock.run(500);
  t.video.currentTime = 7200;
  t.clock.run(500);
  assert.deepEqual(t.avplay.calls.filter(c => c[0] === "seekTo").slice(2).map(c => c[1]), [1000, 7_199_000], "never the very start or end");
  clean(t);
});

test("pause before prepare settles is honoured; play then starts it", () => {
  const t = facade();
  t.start();
  t.video.pause();
  t.clock.run(5000);
  assert.equal(t.avplay.state, "READY");
  assert.ok(!names(t).includes("play"));
  t.video.play();
  t.clock.run(1000);
  assert.equal(t.avplay.state, "PLAYING");
  t.video.pause();
  assert.equal(t.avplay.state, "PAUSED");
  clean(t);
});

test("teardown waits for a pending operation, however slow, and the next source follows", () => {
  for (const opMs of [400, 5000, 20_000, 32_000, 38_000]) {
    const t = facade({ opMs });
    t.start("http://a/1");
    t.clock.run(100);
    t.avplay.media.opMs = 400;
    t.start("http://a/2");
    t.clock.run(opMs - 200);
    assert.equal(t.avplay.url, "http://a/1");
    assert.equal(names(t).at(-1), "prepareAsync", "nothing else while the first prepares");
    t.clock.run(1500);
    assert.equal(t.avplay.url, "http://a/2");
    assert.equal(t.avplay.state, "PLAYING");
    assert.equal(t.avplay.forcedCloses, 0);
    assert.equal(t.events.filter(e => e === "loadedmetadata").length, 1, "only the second one's");
    clean(t);
  }
});

test("an operation that never answers is closed after 40 s; one the TV still holds then keeps it until it lets go", () => {
  const t = facade({ prepare: "hang" });
  t.start("http://a/1");
  t.avplay.media.prepare = "ok";
  t.start("http://a/2");
  t.clock.run(39_000);
  assert.equal(t.avplay.url, "http://a/1");
  t.clock.run(2500);
  assert.equal(t.avplay.forcedCloses, 1);
  assert.deepEqual([t.avplay.url, t.avplay.state], ["http://a/2", "PLAYING"]);
  clean(t);

  const u = facade({ opMs: 70_000 });
  u.start("http://a/1");
  u.avplay.media.opMs = 400;
  u.start("http://a/2");
  u.clock.run(69_000);
  assert.equal(names(u).filter(n => n === "open").length, 1, "a refused close never counts as closed");
  assert.deepEqual([...new Set(u.avplay.violations)], ["stop during prepareAsync", "close during prepareAsync"], "asked again, nothing more");
  u.clock.run(3000);
  assert.deepEqual([u.avplay.url, u.avplay.state], ["http://a/2", "PLAYING"]);
});

test("an error on the listener frees the player soon, also when the pending callback never comes", () => {
  const t = facade({ opMs: 20_000 });
  t.start("http://a/1");
  t.clock.run(1000);
  t.avplay.raise("PLAYER_ERROR_CONNECTION_FAILED");
  t.clock.run(10);
  assert.equal(t.video.error.code, 2);
  t.avplay.media.opMs = 400;
  t.start("http://a/2");
  t.clock.run(5000);
  assert.deepEqual([t.avplay.url, t.avplay.state], ["http://a/2", "PLAYING"]);
  clean(t);
});

test("a source nobody wants any more still frees the player soon after its error, which stays its own", () => {
  const t = facade({ prepare: "hang" });
  t.start("http://a/1");
  t.clock.run(1000);
  t.avplay.media.prepare = "ok";
  t.start("http://a/2");
  assert.equal(t.video.held, true, "the second waits for the first");
  t.clock.run(1000);
  // Said over and over, it must not put the end off.
  for (let i = 0; i < 4; i++) {
    t.avplay.raise("PLAYER_ERROR_CONNECTION_FAILED");
    assert.equal(t.avplay.url, "http://a/1");
    t.clock.run(900);
  }
  assert.equal(t.avplay.url, "http://a/2", "3 s after the first report");
  assert.equal(t.video.held, false);
  t.clock.run(3000);
  assert.deepEqual([t.avplay.state, t.video.error, t.events.includes("error")], ["PLAYING", null, false]);
  clean(t);

  const u = facade({ seek: "hang" });
  u.start("http://a/1");
  u.clock.run(2000);
  u.video.currentTime = 500;
  assert.equal(u.video.held, false, "its own operation does not hold a source up");
  u.start("http://a/2");
  u.avplay.raise("PLAYER_ERROR_SEEK_FAILED");
  u.clock.run(5000);
  assert.equal(u.avplay.url, "http://a/1", "a failed seek is left to its callback");
});

test("an open or a restore that never answers ends as a network error, not as an endless wait", () => {
  const t = facade({ prepare: "hang" });
  t.start();
  t.clock.run(39_000);
  assert.equal(t.video.error, null);
  t.clock.run(2000);
  assert.equal(t.video.error.code, 2);
  const u = facade({ restore: "hang" });
  u.start();
  u.clock.run(3000);
  u.hide(true);
  u.hide(false);
  u.clock.run(41_000);
  assert.deepEqual([u.video.error.code, u.video.error.expired], [2, true]);
  for (const x of [t, u]) {
    assert.equal(x.avplay.state, "NONE");
    clean(x);
  }
});

test("time behind Home never counts against a pending open, frozen or not", () => {
  for (const away of ["run", "freeze"]) {
    const t = facade({ opMs: 65_000 });
    t.start();
    t.clock.run(100);
    t.hide(true);
    t.clock[away](60_000);
    t.hide(false);
    t.clock.run(8000);
    assert.equal(t.video.error, null, away);
    assert.equal(t.avplay.state, "PLAYING", away);
    clean(t);
  }
});

test("emptying the element releases AVPlay and forgets the source", () => {
  const t = facade();
  t.start();
  t.clock.run(2000);
  t.video.pause();
  t.video.removeAttribute("src");
  t.video.load();
  assert.equal(t.avplay.state, "NONE");
  assert.deepEqual([t.video.src, t.video.currentTime, t.video.videoWidth, t.video.readyState, t.video.error], ["", 0, 0, 0, null]);
  const heard = t.events.length;
  t.clock.run(5000);
  assert.equal(t.events.length, heard, "nothing of it arrives later");
  clean(t);
});

test("each way to fail arrives once, as an event, after start() has returned", () => {
  for (const [media, code] of [
    [{ open: "throw" }, 4],
    [{ prepare: "throw" }, 2],
    [{ prepare: "fail" }, 2],
    [{ prepare: "fail", error: "PLAYER_ERROR_NOT_SUPPORTED_FILE" }, 4],
    [{ prepare: "fail", error: "PLAYER_ERROR_NO_SUCH_FILE" }, 2],
    [{ prepare: "fail", error: "" }, 4],
  ]) {
    const t = facade(media);
    let heard = null;
    t.video.addEventListener("error", () => { heard = t.video.error.code; });
    t.start();
    assert.equal(heard, null, JSON.stringify(media));
    t.clock.run(3000);
    assert.equal(heard, code, JSON.stringify(media));
    assert.equal(t.events.filter(e => e === "error").length, 1);
    assert.equal(t.avplay.state, "NONE", "the decoder is freed");
    clean(t);
  }
});

test("errors while playing keep the place and say whether it was the network or the file", () => {
  for (const [type, code] of [["PLAYER_ERROR_CONNECTION_FAILED", 2], ["PLAYER_ERROR_NOT_SUPPORTED_FORMAT", 3], ["PLAYER_ERROR_GENEREIC", 4]]) {
    const t = facade();
    t.start();
    t.clock.run(3000);
    const { listener } = t.avplay;
    listener.onerror("PLAYER_ERROR_SEEK_FAILED");
    listener.onerror(type);
    listener.onerror(type);
    t.clock.run(1000);
    assert.equal(t.video.error.code, code);
    assert.equal(t.events.filter(e => e === "error").length, 1);
    assert.ok(t.video.currentTime > 1.5);
    clean(t);
  }
});

test("a failed seek during playback goes on from where it is", () => {
  for (const seek of ["fail", "throw"]) {
    const t = facade();
    t.start();
    t.clock.run(3000);
    t.avplay.media.seek = seek;
    t.video.currentTime = 500;
    t.clock.run(900);
    assert.equal(t.video.seeking, false, seek);
    assert.ok(t.video.currentTime < 20, seek);
    assert.equal(t.video.error, null);
    clean(t);
  }
});

test("a slow seek is over when AVPlay says so, and nothing is asked of it before", () => {
  const t = facade();
  t.start();
  t.clock.run(3000);
  t.avplay.media.opMs = 28_000;
  t.video.currentTime = 500;
  const asked = names(t).length;
  t.clock.run(27_500);
  assert.equal(names(t).length, asked);
  assert.equal(names(t).at(-1), "seekTo");
  assert.deepEqual([t.video.seeking, t.video.currentTime, t.events.includes("seeked")], [true, 500, false]);
  t.clock.run(1500);
  assert.deepEqual([t.video.seeking, t.video.error, t.events.filter(e => e === "seeked").length], [false, null, 1]);
  assert.ok(t.video.currentTime >= 500 && t.video.currentTime < 502);
  clean(t);

  const u = facade();
  u.start();
  u.clock.run(3000);
  u.avplay.media.seek = "hang";
  u.video.currentTime = 500;
  u.clock.run(39_000);
  assert.deepEqual([u.video.seeking, u.video.error, u.events.includes("seeked")], [true, null, false]);
  u.clock.run(2000);
  assert.equal(u.video.error.code, 4, "the shell opens the same source again");
  assert.deepEqual([u.video.currentTime, u.events.includes("seeked"), u.avplay.state], [500, false, "NONE"], "at the target");
  clean(u);
});

test("resuming never starts over: a refused seek is retried once in playback, then the source fails", () => {
  const t = facade({ seek: "fail" });
  t.video.addEventListener("loadedmetadata", () => { t.video.currentTime = 750; });
  t.start();
  t.clock.run(900);
  assert.equal(t.video.currentTime, 750, "progress reports keep the bookmark");
  t.avplay.media.seek = "ok";
  t.clock.run(1200);
  assert.ok(t.events.includes("playing"));
  assert.ok(t.video.currentTime >= 750);

  const u = facade({ seek: "fail" });
  u.video.addEventListener("loadedmetadata", () => { u.video.currentTime = 750; });
  u.start();
  u.clock.run(4000);
  assert.equal(u.video.error.code, 4);
  assert.equal(u.video.currentTime, 750);
  clean(t);
  clean(u);
});

test("sound guard: fails only when there is sound and none of it can be decoded", () => {
  const cases = [
    ["DTS only", [VIDEO, audio(1, "eng", "DTS")], 1, 3],
    ["TrueHD and DTS-HD", [VIDEO, audio(1, "eng", "TRUEHD"), audio(2, "eng", "dtsh")], 1, 3],
    ["Matroska's codec names", [VIDEO, audio(1, "eng", "A_DTS"), audio(2, "eng", "A_TRUEHD"), audio(3, "eng", " a_mlp")], 1, 3],
    ["Matroska's AC-3", [VIDEO, audio(1, "eng", "A_AC3")], 1, null],
    ["video only", [VIDEO], null, null],
    ["no metadata at all", [], null, null],
    ["unreadable metadata", [VIDEO, { index: 1, type: "AUDIO", extra_info: "{oops" }], 1, null],
    ["metadata without a codec", [VIDEO, { index: 1, type: "AUDIO", extra_info: null }], 1, null],
    ["Dolby", [VIDEO, audio(1, "eng", "EAC3")], 1, null],
  ];
  for (const [name, tracks, current, code] of cases) {
    const t = facade({ tracks, current });
    t.start();
    t.clock.run(4000);
    assert.equal(t.video.error?.code ?? null, code, name);
    assert.equal(t.events.includes("playing"), code === null, name + ": never called playing before the check");
    assert.equal(t.video.readyState >= 2, code === null, name);
    assert.equal(t.video.videoWidth > 0, code === null, name);
    clean(t);
  }
});

test("a silent default track gives way to one that can be heard before playback counts", () => {
  const t = facade({ tracks: [VIDEO, audio(4, "eng", "TrueHD"), audio(7, "eng", "AC-3")], current: 4 });
  t.start();
  t.clock.run(2000);
  assert.deepEqual(t.avplay.calls.filter(c => c[0] === "setSelectTrack"), [["setSelectTrack", "AUDIO", 7]]);
  assert.deepEqual([...t.video.audioTracks].map(a => a.enabled), [false, true]);
  t.video.audioTracks[0].enabled = true;
  assert.equal(t.video.audioTracks[0].enabled, false, "and the silent one cannot be picked");
  clean(t);
});

test("a silent default: every track that can be heard is tried, and if AVPlay takes none the source fails unproved", () => {
  const tracks = [VIDEO, audio(1, "eng", "DTS"), audio(2, "eng", "AAC"), audio(3, "eng", "TrueHD"), audio(4, "spa", "AC-3")];
  const picks = t => t.avplay.calls.filter(c => c[0] === "setSelectTrack").map(c => c[2]);
  const t = facade({ tracks, refuses: [2] });
  t.start();
  t.clock.run(2000);
  assert.deepEqual(picks(t), [2, 4]);
  assert.deepEqual([t.avplay.selected, t.video.error, t.events.includes("playing")], [4, null, true]);
  clean(t);

  const u = facade({ tracks, refuses: [2, 4] });
  u.start();
  u.clock.run(4000);
  assert.deepEqual(picks(u), [2, 4]);
  assert.deepEqual([u.video.error.code, u.events.includes("playing"), u.video.videoWidth, u.avplay.state], [3, false, 0, "NONE"]);
  clean(u);

  // Home puts the TV's own choice back, and now it refuses to leave it.
  const v = facade({ tracks });
  v.start();
  v.clock.run(3000);
  v.hide(true);
  v.avplay.media.refuses = [2, 4];
  v.hide(false);
  v.clock.run(1000);
  assert.equal(v.video.error.code, 3, "not silent after a restore either");
  clean(v);
});

test("a restore that comes back with a track the TV cannot decode goes on with the one from before, or fails", () => {
  const tracks = [VIDEO, audio(1, "eng"), audio(2, "eng", "DTS"), audio(3, "spa")];
  // Also when AVPlay says only later which track it came back with.
  for (const mute of [0, 1, 4]) {
    for (const restoresTo of ["PLAYING", "PAUSED"]) {
      const t = facade({ tracks, restoredCurrent: 2, restoresTo });
      t.start();
      t.clock.run(3000);
      assert.equal(t.avplay.selected, 1);
      t.hide(true);
      t.avplay.media.mute = mute;
      t.hide(false);
      t.clock.run(400);
      if (!mute) assert.equal(t.avplay.selected, 1, "before any of it is heard");
      t.clock.run(2000);
      assert.deepEqual([t.avplay.selected, t.avplay.state, t.video.error], [1, "PLAYING", null], `${mute} ${restoresTo}`);
      assert.deepEqual([...t.video.audioTracks].map(a => a.enabled), [true, false, false]);
      clean(t);
    }
  }
  for (const [refuses, selected, code] of [[[1], 3, null], [[1, 3], null, 3]]) {
    const t = facade({ tracks, restoredCurrent: 2 });
    t.start();
    t.clock.run(3000);
    t.hide(true);
    t.avplay.media.refuses = refuses;
    t.hide(false);
    t.clock.run(2000);
    assert.deepEqual([t.avplay.selected, t.video.error?.code ?? null], [selected, code]);
    clean(t);
  }
});

test("a refused pick leaves the one before it standing, through Home too", () => {
  const t = facade({ tracks: [VIDEO, audio(1, "eng"), audio(2, "jpn"), audio(3, "spa")], refuses: [3] });
  t.start();
  t.clock.run(2000);
  t.video.audioTracks[1].enabled = true;
  t.video.audioTracks[2].enabled = true;
  assert.equal(t.avplay.selected, 2);
  t.hide(true);
  t.clock.run(5000);
  t.hide(false);
  t.clock.run(2000);
  assert.deepEqual([t.avplay.selected, t.avplay.state, t.video.error], [2, "PLAYING", null]);
  assert.deepEqual([...t.video.audioTracks].map(a => a.enabled), [false, true, false]);
  clean(t);

  // Through the end too, where the source is opened anew rather than restored.
  const u = facade({ tracks: [VIDEO, audio(1, "eng"), audio(2, "jpn"), audio(3, "spa")], refuses: [3], durationMs: 20_000 });
  u.start();
  u.clock.run(2000);
  u.video.audioTracks[1].enabled = true;
  u.video.audioTracks[2].enabled = true;
  u.clock.run(20_000);
  assert.deepEqual([u.video.ended, u.avplay.state], [true, "NONE"]);
  u.avplay.media.stalled = false;
  u.video.play();
  u.clock.run(3000);
  assert.deepEqual([u.avplay.selected, u.avplay.state], [2, "PLAYING"]);
  clean(u);
});

test("after Home, a refused reselection proves no silence until AVPlay says what plays, or never does", () => {
  const tracks = [VIDEO, audio(1, "eng", "DTS"), audio(2, "eng"), audio(3, "spa")];
  const back = (media, mute, before = 3000) => {
    const t = facade({ tracks, ...media });
    t.start();
    t.clock.run(before);
    t.hide(true);
    Object.assign(t.avplay.media, { mute, refuses: [2, 3], ...media });
    t.hide(false);
    return t;
  };
  // It came back with the track from before, which it will not be told to select again.
  for (const mute of [0, 1, 4, 7]) {
    const t = back({ restoredCurrent: 2 }, mute);
    t.clock.run(5000);
    assert.deepEqual([t.video.error, t.avplay.state, t.avplay.selected], [null, "PLAYING", 2], `mute ${mute}`);
    assert.deepEqual([...t.video.audioTracks].map(a => [a.enabled, a.refused]), [[false, false], [true, false], [false, false]]);
    assert.ok(!t.avplay.calls.some(c => c[0] === "setSelectTrack" && c[2] === 3), "no other language meanwhile");
    clean(t);
  }
  // It says that it plays the silent one, or never says anything.
  for (const [mute, early] of [[2, 400], [Infinity, 2000]]) {
    const t = back({}, mute);
    t.clock.run(400 + early);
    assert.equal(t.video.error, null, "not before that is known");
    t.clock.run(1000);
    assert.deepEqual([t.video.error?.code, t.avplay.state], [3, "NONE"], `mute ${mute}`);
    clean(t);
  }
  // Never says, but takes another track in the end.
  const u = back({ refuses: [2] }, Infinity);
  u.clock.run(4000);
  assert.deepEqual([u.video.error, u.avplay.selected], [null, 3]);
  clean(u);

  // Home before the tracks were known: nothing counts as playing while that is open.
  const v = back({}, 4, 450);
  assert.equal(v.video.audioTracks.length, 0);
  v.clock.run(5000);
  assert.deepEqual([v.video.error?.code, v.events.includes("playing")], [3, false]);
  clean(v);
});

test("after Home, a default that could be decoded is no proof of sound until AVPlay says what plays, or never does", () => {
  const tracks = [VIDEO, audio(1, "eng"), audio(2, "eng", "DTS")];
  const back = (before, media) => {
    const t = facade({ tracks });
    t.start();
    t.clock.run(before);
    t.hide(true);
    Object.assign(t.avplay.media, { restoredCurrent: 2, mute: 4, refuses: [1], ...media });
    t.events.length = 0;
    t.hide(false);
    return t;
  };
  // Home before the first "playing": it fails before that, so the shell can still roll back.
  const t = back(700);
  assert.equal(t.video.audioTracks.length, 2);
  t.clock.run(5000);
  assert.deepEqual([t.video.error?.code, t.events.includes("playing"), t.avplay.state], [3, false, "NONE"]);
  clean(t);

  // Buffering after a return is not over either while that is open.
  const u = back(3000);
  u.clock.run(450);
  u.avplay.listener.onbufferingstart();
  u.clock.run(5000);
  assert.deepEqual([u.video.error?.code, u.events.includes("playing"), u.avplay.state], [3, false, "NONE"]);
  clean(u);

  // Back on the default: "playing" waits for the answer, but not for one that never comes.
  for (const [mute, early] of [[4, 900], [Infinity, 1900]]) {
    const v = back(700, { restoredCurrent: 1, mute });
    v.clock.run(400 + early);
    assert.ok(!v.events.includes("playing"), `mute ${mute}: too early`);
    v.clock.run(1000);
    assert.deepEqual([v.video.error, v.events.filter(e => e === "playing").length], [null, 1], `mute ${mute}`);
    clean(v);
  }
});

test("a pick refused after Home goes back to the track from before, not to AVPlay's default", () => {
  const tracks = [VIDEO, audio(1, "eng"), audio(2, "jpn"), audio(3, "spa")];
  // Whichever track it came back with, and however late it says so.
  for (const restoredCurrent of [1, 2]) {
    for (const mute of [0, 1, 4, 20, Infinity]) {
      for (const refuses of [[3], [2, 3]]) {
        const t = facade({ tracks, restoredCurrent });
        t.start();
        t.clock.run(2000);
        t.video.audioTracks[1].enabled = true;
        t.doc.hidden = true;
        t.video.pause();
        t.video.visibilityChanged();
        t.clock.run(5000);
        Object.assign(t.avplay.media, { mute, refuses });
        t.hide(false);
        t.clock.run(2000);
        t.video.audioTracks[2].enabled = true;
        t.video.play();
        t.clock.run(8000);
        const where = `back on ${restoredCurrent}, mute ${mute}, refuses ${refuses}`;
        const selected = refuses.includes(2) ? restoredCurrent : 2;
        assert.deepEqual([t.avplay.selected, t.avplay.state, t.video.error], [selected, "PLAYING", null], where);
        if (mute < 20) assert.deepEqual([...t.video.audioTracks].map(a => a.enabled), [1, 2, 3].map(n => n === selected), where);
        assert.ok(!t.avplay.calls.some(c => c[0] === "setSelectTrack" && c[2] === 1), where + ": never asked for the default");
        assert.ok(t.avplay.calls.filter(c => c[0] === "setSelectTrack").length < 15, where + ": and not asked forever");
        clean(t);
      }
    }
  }
});

test("a source with sound but no picture fails before it counts as playing; a late picture is waited for", () => {
  const t = facade({ tracks: [audio(1, "eng"), audio(2, "jpn")] });
  t.start();
  t.clock.run(1500);
  assert.equal(t.video.error, null);
  t.clock.run(2500);
  assert.deepEqual([t.video.error.code, t.events.includes("playing"), t.video.readyState, t.avplay.state], [3, false, 1, "NONE"]);
  clean(t);

  const u = facade({ videoAfter: 5 });
  u.start();
  u.clock.run(4000);
  assert.deepEqual([u.video.error, u.video.videoWidth, u.events.includes("playing")], [null, 3840, true]);
  clean(u);

  // The last list being empty takes nothing back.
  const v = facade({ tracks: [], trackLists: Array(7).fill([audio(1, "eng")]) });
  v.start();
  v.clock.run(4000);
  assert.deepEqual([v.video.error?.code, v.events.includes("playing"), v.video.videoWidth, v.avplay.state], [3, false, 0, "NONE"]);
  clean(v);
});

test("audio tracks: by position for the shell, by raw index for AVPlay, and only while playing", () => {
  const t = facade({ tracks: [audio(3, "eng"), VIDEO, audio(9, "jpn")], current: 3 });
  t.start();
  assert.equal(t.video.audioTracks.length, 0);
  t.clock.run(2000);
  assert.deepEqual([...t.video.audioTracks].map(a => a.language), ["eng", "jpn"]);
  t.video.pause();
  t.video.audioTracks[1].enabled = true;
  assert.equal(t.video.audioTracks[1].enabled, true);
  assert.equal(t.avplay.selected, 3, "not while paused");
  t.video.play();
  assert.equal(t.avplay.selected, 9);

  t.avplay.media.refuses = [3];
  t.video.audioTracks[0].enabled = true;
  assert.deepEqual([...t.video.audioTracks].map(a => a.enabled), [false, true], "a refused pick is not shown as made");
  clean(t);
});

test("Fill asks for a crop and falls back to letterbox, never to a stretch", () => {
  for (const cropped of [true, false]) {
    const t = facade({ cropped });
    t.start();
    t.clock.run(1000);
    t.video.style.objectFit = "cover";
    assert.equal(t.avplay.displayMethod, cropped ? "PLAYER_DISPLAY_MODE_CROPPED_FULL" : "PLAYER_DISPLAY_MODE_LETTER_BOX");
    t.video.style.objectFit = "contain";
    assert.equal(t.avplay.displayMethod, "PLAYER_DISPLAY_MODE_LETTER_BOX");
    clean(t);
  }
});

test("buffering and the end reach the page; the end frees the decoder and can be left again", () => {
  const t = facade({ durationMs: 60_000 });
  t.start();
  t.clock.run(2000);
  t.avplay.listener.onbufferingstart();
  t.avplay.listener.onbufferingcomplete();
  t.clock.run(60_000);
  assert.deepEqual(t.events.slice(-4), ["waiting", "canplay", "pause", "ended"]);
  assert.deepEqual([t.video.ended, t.video.currentTime, t.video.paused, t.avplay.state], [true, 60, true, "NONE"]);
  t.avplay.media.stalled = false;
  t.video.currentTime = 30;
  t.video.play();
  t.clock.run(3000);
  assert.equal(t.avplay.state, "PLAYING");
  assert.ok(t.video.currentTime > 30 && t.video.currentTime < 33);
  clean(t);
});

test("buffering ends with a running clock or a return from Home, whether or not AVPlay says so", () => {
  const t = facade();
  t.start();
  t.clock.run(2000);
  t.avplay.media.stalled = true;
  t.avplay.listener.onbufferingstart();
  t.clock.run(5000);
  assert.equal(t.events.at(-1), "waiting", "not while it stands still");
  t.avplay.media.stalled = false;
  t.clock.run(600);
  assert.equal(t.events.at(-1), "playing");
  t.clock.run(5000);
  assert.equal(t.events.filter(e => e === "playing").length, 2, "said once");
  t.avplay.listener.onbufferingstart();
  t.avplay.listener.onbufferingcomplete();
  t.clock.run(2000);
  assert.equal(t.events.at(-1), "canplay", "nothing to add when it does say so");

  t.avplay.listener.onbufferingstart();
  t.doc.hidden = true;
  t.video.pause();
  t.video.visibilityChanged();
  t.clock.run(5000);
  t.hide(false);
  t.clock.run(1000);
  assert.deepEqual(t.events.slice(-3), ["waiting", "pause", "canplay"], "paused, with nothing left to wait for");
  t.video.play();
  t.clock.run(2000);
  assert.equal(t.events.at(-1), "play");
  clean(t);
});

test("Fill and the silenced native subtitles are asked for again after Home", () => {
  for (const [fit, method] of [["cover", "PLAYER_DISPLAY_MODE_CROPPED_FULL"], ["contain", "PLAYER_DISPLAY_MODE_LETTER_BOX"]]) {
    const t = facade({ cropped: true });
    t.start();
    t.video.style.objectFit = fit;
    t.clock.run(2000);
    t.hide(true);
    t.clock.run(5000);
    t.hide(false);
    t.clock.run(1000);
    assert.equal(names(t).filter(n => n === "restoreAsync").length, 1);
    assert.deepEqual([t.avplay.displayMethod, t.avplay.silentSubtitle], [method, true]);
    clean(t);
  }
});

test("Home: suspended from playback, restored paused at the same place, silent throughout", () => {
  for (const restoresTo of ["PLAYING", "PAUSED"]) {
    const t = facade({ restoresTo });
    t.start();
    t.clock.run(5000);
    t.video.audioTracks[1].enabled = true;
    const at = t.video.currentTime;
    // The shell pauses first, then tells the platform.
    t.doc.hidden = true;
    t.video.pause();
    t.video.visibilityChanged();
    assert.equal(t.avplay.suspendedFrom, "PAUSED");
    t.clock.run(60_000);
    t.hide(false);
    t.clock.run(2000);
    assert.deepEqual(t.avplay.calls.find(c => c[0] === "restoreAsync").slice(1), ["http://192.168.1.50:7420/a.mkv", Math.round(at * 1000), false]);
    assert.equal(t.avplay.state, "PAUSED", "whatever the TV restored it to");
    assert.equal(t.video.currentTime, at);
    t.video.play();
    t.clock.run(1000);
    assert.equal(t.avplay.state, "PLAYING");
    assert.equal(t.avplay.selected, 2, "with the chosen language");
    clean(t);
  }
});

test("Home before the first frame: nothing to suspend, so it closes and opens again on return", () => {
  for (const after of [0, 200, 400]) {
    const t = facade();
    t.start();
    t.video.addEventListener("loadedmetadata", () => { if (!t.video.seeking) t.video.currentTime = 750; });
    t.clock.run(after);
    t.doc.hidden = true;
    t.video.pause();
    t.video.visibilityChanged();
    t.clock.run(10_000);
    assert.equal(t.avplay.state, "NONE", `after ${after} ms`);
    assert.ok(!names(t).includes("suspend"));
    t.hide(false);
    t.clock.run(3000);
    assert.equal(t.avplay.state, "READY");
    t.video.play();
    t.clock.run(2000);
    assert.equal(t.avplay.state, "PLAYING");
    clean(t);
  }
  const t = facade();
  t.doc.hidden = true;
  t.start();
  t.clock.run(5000);
  assert.deepEqual(names(t), [], "a source that arrives behind another app waits");
  t.hide(false);
  assert.equal(names(t)[0], "open");
});

test("Home with nothing open touches nothing, and a dead link on return is a network error", () => {
  const t = facade();
  t.hide(true);
  t.hide(false);
  assert.deepEqual(names(t), []);
  t.start();
  t.clock.run(3000);
  t.hide(true);
  t.avplay.media.restore = "fail";
  t.hide(false);
  t.clock.run(1000);
  assert.deepEqual([t.video.error.code, t.video.error.expired], [2, true]);
  assert.ok(t.video.currentTime > 1.5, "with its place");
  clean(t);
});

test("a link that lapsed is the same news from the listener as from the restore, before or during it", () => {
  for (const when of ["suspended", "restoring"]) {
    const t = facade({ restore: "fail" });
    t.start();
    t.clock.run(3000);
    t.hide(true);
    if (when === "suspended") t.avplay.raise("PLAYER_ERROR_CONNECTION_FAILED");
    t.hide(false);
    if (when === "restoring") {
      assert.equal(t.avplay.pending.kind, "restoreAsync");
      t.avplay.raise("PLAYER_ERROR_CONNECTION_FAILED");
    }
    t.clock.run(1000);
    assert.deepEqual([t.video.error.code, t.video.error.expired], [2, true], when);
    assert.equal(t.events.filter(e => e === "error").length, 1);
    assert.equal(t.avplay.state, "NONE");
    clean(t);
  }
  const t = facade();
  t.start();
  t.clock.run(3000);
  t.hide(true);
  t.hide(false);
  t.clock.run(1000);
  t.avplay.raise("PLAYER_ERROR_CONNECTION_FAILED");
  t.clock.run(10);
  assert.equal(t.video.error.expired, false, "once restored, an error is an error");
});

// ---------------- The same script on a plain <video> ----------------

/** HTMLVideoElement's behaviour for the parts the player uses, on the same clock and timings. */
function plainVideo(clock, { durationMs = 7_200_000, opMs = 400 } = {}) {
  const listeners = {};
  let gen = 0, pos = 0, target = null, ready = false, shown = false, at = clock.now;
  const later = (fn, ms = 0) => { const g = gen; clock.globals.setTimeout(() => { if (g === gen) fn(); }, ms); };
  const fire = name => (listeners[name] ?? []).slice().forEach(fn => fn({ type: name }));
  const emit = name => later(() => fire(name));
  const moving = () => ready && !v.paused && target === null && !v.ended;
  const catchUp = () => { if (moving()) pos += (clock.now - at) / 1000; at = clock.now; };
  const v = {
    style: {}, buffered: { length: 0 }, audioTracks: undefined, src: "", error: null,
    paused: true, ended: false, seeking: false, readyState: 0, videoWidth: 0, videoHeight: 0, duration: NaN,
    addEventListener: (name, fn) => { (listeners[name] ??= []).push(fn); },
    removeEventListener: (name, fn) => { listeners[name] = (listeners[name] ?? []).filter(f => f !== fn); },
    removeAttribute() { this.src = ""; },
    load() {
      gen += 1; catchUp();
      Object.assign(this, { paused: true, ended: false, seeking: false, readyState: 0, videoWidth: 0, videoHeight: 0, duration: NaN, error: null });
      pos = 0; target = null; ready = shown = false;
      if (this.src) later(() => { ready = true; at = clock.now; v.duration = durationMs / 1000; v.readyState = 1; fire("loadedmetadata"); }, opMs);
    },
    play() { if (this.paused) { catchUp(); this.paused = false; emit("play"); } return Promise.resolve(); },
    pause() { if (!this.paused) { catchUp(); this.paused = true; emit("pause"); } },
    get currentTime() { catchUp(); return target ?? pos; },
    set currentTime(secs) {
      catchUp(); target = secs; v.seeking = true;
      later(() => { if (target !== secs) return; pos = secs; target = null; at = clock.now; v.seeking = false; fire("seeked"); }, opMs);
    },
  };
  clock.globals.setInterval(() => {
    catchUp();
    if (!moving()) return;
    if (!shown) { shown = true; Object.assign(v, { readyState: 4, videoWidth: 3840, videoHeight: 1600 }); fire("playing"); }
    if (pos * 1000 >= durationMs) { pos = durationMs / 1000; v.ended = v.paused = true; fire("pause"); fire("ended"); return; }
    fire("timeupdate");
  }, 250);
  return { video: v, fail(code) { v.error = { code }; fire("error"); } };
}

test("the shared player behaves the same on AVPlay as on a plain <video>", () => {
  function play(kind) {
    const clock = new Clock();
    let video, fail;
    if (kind === "avplay") {
      const t = facade({ durationMs: 900_000 });
      Object.assign(clock, t.clock);
      clock.steps = t.clock.steps.bind(t.clock);
      video = t.video;
      fail = () => t.avplay.listener.onerror("PLAYER_ERROR_CONNECTION_FAILED");
      t.clock.view = clock;
      return drive(t.clock, video, fail, () => assert.deepEqual(t.avplay.violations, []));
    }
    const plain = plainVideo(clock, { durationMs: 900_000 });
    return drive(clock, plain.video, () => plain.fail(2), () => {});
  }
  function drive(clock, video, fail, check) {
    const log = [];
    const near = secs => Math.round(secs / 2) * 2;
    const FakeDate = class extends Date { constructor() { super(clock.now); } static now() { return clock.now; } };
    const context = vm.createContext({ ...clock.globals, Date: FakeDate, VelvetBrain: { isSafeHttpUrl: () => true }, localStorage: { getItem: () => null, setItem() {} } });
    vm.runInContext(read("web-shell/js/player.js"), context);
    const player = new context.VelvetStarfishPlayer({
      video,
      brain: {
        viewer: { id: "household" }, getDirectTracks: () => new Promise(() => {}),
        postProgress: body => { log.push(["progress", near(body.position_secs), body.playback_stopped]); },
        postPlaybackOutcome: body => { log.push(["outcome", body.result]); },
        releaseStream: lease => { log.push(["release", lease]); },
      },
      onStateChange: st => { log.push(["state", JSON.stringify(st)]); },
      onPlaybackError: info => { log.push(["error", info.code, near(info.pos)]); return true; },
      onEnded: () => { log.push(["ended"]); return true; },
    });
    const sample = label => log.push([label, player.playWhenReady, player.buffering, near(player.position()), video.paused, video.ended,
      video.seeking, video.readyState >= 2, video.videoWidth > 0]);
    const start = (id, startSecs) => player.start({ url: "http://192.168.1.50/" + id, playbackId: id, leaseId: "lease-" + id, streamId: id, mediaId: "movie:7", startSecs });
    start("one", 300);
    sample("starting");
    clock.run(3000); sample("playing");
    player.pause(); clock.run(1000); sample("paused");
    player.togglePause(); clock.run(1000); sample("again");
    player.seekTo(video.currentTime + 60); player.seekTo(video.currentTime + 60); sample("seeking");
    clock.run(3000); sample("sought");
    clock.run(100_000); sample("later");
    player.holdStalled(); sample("held");
    clock.run(5000); sample("still held");
    start("two", 500); clock.run(3000); sample("two");
    fail(); clock.run(100); log.push(["code", video.error.code]);
    player.detachForRevert(); clock.run(1000); sample("detached");
    start("three", 890); clock.run(20_000); sample("over");
    player.stop(true); clock.run(1000); sample("stopped");
    check();
    return log;
  }
  assert.deepEqual(play("avplay"), play("plain"));
});

// ---------------- Seeded interleavings ----------------

test("any interleaving of actions, faults and late answers keeps Samsung's rules and settles where asked", () => {
  const seeds = Number(process.env.TIZEN_EXPLORER_SEEDS || 600);
  let forced = 0, failures = 0, ended = 0, restored = 0, outlived = 0;
  for (let seed = 1; seed <= seeds; seed++) {
    let s = seed;
    const random = () => { s = (s + 0x6d2b79f5) | 0; let x = Math.imul(s ^ (s >>> 15), 1 | s); x = (x + Math.imul(x ^ (x >>> 7), 61 | x)) ^ x; return ((x ^ (x >>> 14)) >>> 0) / 4294967296; };
    const pick = list => list[Math.floor(random() * list.length)];
    const t = facade({ durationMs: pick([20_000, 7_200_000]) });
    const { video, avplay, clock } = t;
    const trail = [];
    const slowOps = new Set();
    let url = "", n = 0, errors = 0;
    video.addEventListener("error", () => { errors += 1; });
    const fail = video._fail;
    video._fail = function (code, expired) {
      const heard = avplay.tracks.find(a => a.type === "AUDIO" && a.index === avplay.selected);
      if (code === 3 && avplay.tracks.includes(VIDEO)) assert.match(heard?.extra_info ?? "", /DTS/, "failed as silent while it could be heard");
      return fail.call(this, code, expired);
    };
    video.addEventListener("playing", () => {
      assert.equal(avplay.url, url, "an event of an earlier source");
      assert.ok(video.videoWidth > 0, "playing without a picture");
      assert.ok(!/DTS/.test(avplay.tracks.find(a => a.index === avplay.selected)?.extra_info), "playing in silence");
    });
    const actions = {
      load() { if (avplay.pending) slowOps.add(avplay.pending); url = "http://a/" + ++n; errors = 0; avplay.media.stalled = false; t.start(url); },
      loadPaused() { actions.load(); video.pause(); },
      empty() { url = ""; errors = 0; video.pause(); video.removeAttribute("src"); video.load(); },
      play: () => video.play(),
      pause: () => video.pause(),
      seek() { avplay.media.stalled = false; video.currentTime = random() * 25; },
      nudge() { avplay.media.stalled = false; video.currentTime += 10; },
      hide() { t.doc.hidden = true; video.pause(); video.visibilityChanged(); },
      hideOnly: () => t.hide(true),
      show: () => t.hide(false),
      track() { const list = video.audioTracks; if (list.length) list[Math.floor(random() * list.length)].enabled = true; },
      fit() { video.style.objectFit = pick(["cover", "contain"]); },
      buffer() { avplay.listener.onbufferingstart?.(); },
      nativeError() { avplay.raise(pick(["PLAYER_ERROR_CONNECTION_FAILED", "PLAYER_ERROR_INVALID_OPERATION", "PLAYER_ERROR_SEEK_FAILED"])); },
      faults() { for (const op of ["prepare", "seek", "restore"]) avplay.media[op] = pick(["ok", "ok", "fail", "hang", "throw"]); },
      heal() { Object.assign(avplay.media, { prepare: "ok", seek: "ok", restore: "ok" }); },
      slow() { avplay.media.opMs = pick([0, 50, 400, 2500, 5000, 12_000, 20_000, 32_000, 35_000]); },
      // A trial nobody waits for any longer: what replaces it is quick, but has to wait its turn.
      rollBack() { actions.load(); clock.run(pick([3500, 16_000, 25_500])); actions.heal(); avplay.media.opMs = 400; actions.load(); },
      restoredTrack() { avplay.media.restoredCurrent = pick([null, 1, 2]); avplay.media.mute = pick([0, 0, 1, 3]); },
      // Back from Home on a source with a silent default, which AVPlay then will not leave or name.
      silentReturn() {
        actions.heal();
        Object.assign(avplay.media, { opMs: 400, refuses: [], mute: 0, tracks: [VIDEO, audio(1, "eng", "DTS"), audio(2, "jpn")] });
        t.hide(false); actions.load(); clock.run(pick([600, 3000])); t.hide(true);
        Object.assign(avplay.media, { refuses: [2], restoredCurrent: pick([1, 2]), mute: pick([0, 1, 3, 6]) });
        t.hide(false);
      },
      refuse() { avplay.media.refuses = pick([[], [], [1], [2], [1, 2]]); },
      codecs() { avplay.media.tracks = pick([[VIDEO, audio(1, "eng"), audio(2, "jpn")], [VIDEO, audio(1, "eng", "DTS"), audio(2, "jpn")], [VIDEO], [audio(1, "eng"), audio(2, "jpn")]]); },
    };
    try {
      for (let i = 0; i < 40; i++) {
        const name = pick(Object.keys(actions));
        trail.push(name);
        actions[name]();
        assert.ok(errors <= 1, "one error per source");
        clock.run(pick([0, 0, 10, 300, 1200, 4000, 26_000]));
        for (const op of slowOps) if (avplay.pending !== op) { slowOps.delete(op); outlived += op.dead ? 0 : 1; }
      }
      actions.heal();
      avplay.media.opMs = 100;
      avplay.media.stalled = true;
      t.hide(false);
      // One dead operation, given up after its full time, and the source that waits behind it.
      clock.run(50_000);
      assert.deepEqual(avplay.violations, []);
      assert.equal(avplay.pending, null);
      if (!url || video.error || video.ended) {
        assert.equal(avplay.state, "NONE", "nothing wanted, nothing open");
      } else {
        assert.equal(avplay.url, url);
        assert.equal(avplay.state === "PLAYING", !video.paused, `${avplay.state}, paused ${video.paused}`);
        assert.equal(avplay.suspendedFrom, null);
        assert.equal(video.held, false, "nothing left to wait for");
        if (!video.paused) assert.ok(!/DTS/.test(avplay.tracks.find(a => a.index === avplay.selected)?.extra_info), "left in silence");
        assert.equal(video.seeking && !video.paused, false, "no seek left hanging");
      }
      video.destroy();
      if (!avplay.pending) assert.equal(avplay.state, "NONE");
    } catch (err) {
      err.message = `seed ${seed} [${trail.join(" ")}]: ${err.message}`;
      throw err;
    }
    forced += avplay.forcedCloses;
    failures += video.error || errors ? 1 : 0;
    ended += t.events.includes("ended") ? 1 : 0;
    restored += avplay.calls.some(c => c[0] === "restoreAsync") ? 1 : 0;
  }
  // The walk has to have been somewhere for its silence to mean anything.
  assert.ok(forced > 0 && failures > 0 && ended > 0 && restored > 0 && outlived > 0, JSON.stringify({ forced, failures, ended, restored, outlived }));
});
