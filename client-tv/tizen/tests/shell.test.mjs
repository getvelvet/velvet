// The shipped shell, rollback and outage recovery on Tizen's platform and a strict AVPlay.
import test from "node:test";
import assert from "node:assert/strict";
import ABI from "../../web-shell/js/abi_layout.js";
import captionsModule from "../../web-shell/js/captions.js";
import SourceRollback from "../../web-shell/js/source-rollback.js";
import webos from "../../webos/js/platform.js";
import { A, B, MOVIE, VIDEO, audio, read, settle, shell } from "./harness.mjs";

const names = t => t.avplay.calls.map(c => c[0]);
const clean = t => assert.deepEqual(t.avplay.violations, []);
const source = t => t.avplay.url?.split("/").pop();
const NOTICES = SourceRollback.NOTICES;

test("AVPlay gets a see-through plane of its own and <video> stays out of the way", async () => {
  const t = shell();
  assert.ok(t.log.includes("insert av-player before starfish-video"));
  const plane = t.elements["av-player"];
  assert.deepEqual([plane.type, plane.className, plane.hidden], ["application/avplayer", "avplay-plane", true]);
  await t.playA();
  assert.equal(plane.hidden, false);
  assert.equal(t.elements["starfish-video"].hidden, true);
  t.player.stop(false);
  assert.equal(plane.hidden, true);
  const css = read("web-shell/styles.css");
  assert.match(css, /\nhtml \{\s*background: transparent;\s*\}/);
  assert.match(css, /\nbody \{\s*background: var\(--obsidian\);\s*\}/);
  assert.match(css, /body\.playing \{\s*background: transparent;/);
  assert.match(css, /\.avplay-plane \{[^}]*background: transparent;/);
  clean(t);
});

test("a desktop browser falls back to <video>; a TV without Samsung's API says so instead", () => {
  const desktop = shell({}, { webapis: null, userAgent: "Mozilla/5.0 (X11; Linux x86_64) Chrome/140.0.0.0" });
  const element = desktop.document.getElementById("starfish-video");
  assert.equal(desktop.Platform.createVideo(element), element);
  const broken = shell({}, { webapis: null });
  assert.throws(() => broken.Platform.createVideo(element), /webapis\.avplay\) did not load/);
});

test("plays the chosen language by AVPlay's own index and reports the real picture size", async () => {
  const t = shell({ tracks: [VIDEO, audio(5, "eng"), audio(8, "jpn")], current: 5 });
  t.brain.resolveStreamsRaw = async () => JSON.stringify({ auto_play: A, candidates: [A, B], audio_mode: "sub", original_language: "ja" });
  await t.playA();
  assert.deepEqual(t.avplay.calls.filter(c => c[0] === "setSelectTrack"), [["setSelectTrack", "AUDIO", 8]]);
  const geometry = t.feeds.filter(([kind]) => kind === ABI.FeedKind.video_geometry).map(([, raw]) => JSON.parse(raw));
  assert.deepEqual(geometry, [{ aspect: 2.4, fit: "fit" }]);
  const tracks = JSON.parse(t.feeds.filter(([kind]) => kind === ABI.FeedKind.playback_tracks).at(-1)[1]);
  assert.deepEqual(tracks.audio_tracks.map(a => a.selected), [false, true]);
  clean(t);
});

test("the viewer's language is found behind a track the TV cannot decode", async () => {
  const cases = [
    [[VIDEO, audio(1, "eng", "DTS"), audio(2, "spa", "AC-3"), audio(3, "eng", "AC-3")], "en"],
    [[VIDEO, audio(1, "spa", "AC-3"), audio(2, "eng", "DTS"), audio(3, "eng", "AC-3")], "en"],
    [[VIDEO, audio(1, "jpn", "TRUEHD"), audio(2, "eng", "AC-3"), audio(3, "jpn", "AC-3")], "ja"],
  ];
  for (const [tracks, original_language] of cases) {
    const t = shell({ tracks });
    t.brain.resolveStreamsRaw = async () => JSON.stringify({ auto_play: A, candidates: [A, B], audio_mode: "sub", original_language });
    await t.playA();
    assert.equal(t.avplay.selected, 3, tracks[1].extra_info);
    assert.deepEqual([...t.video.audioTracks].map(a => a.enabled), [false, false, true], "still one entry for each of the Brain's");
    clean(t);
  }
});

test("a language AVPlay refuses is asked for once; the next track in it gets its turn, and the viewer may insist", async () => {
  const picks = t => t.avplay.calls.filter(c => c[0] === "setSelectTrack").map(c => c[2]);
  for (const [extra, refuses, asked, playing] of [
    [[], [2], [2], 1],
    [[audio(3, "jpn")], [2], [2, 3], 3],
    [[audio(3, "jpn")], [2, 3], [2, 3], 1],
  ]) {
    const t = shell({ tracks: [VIDEO, audio(1, "eng"), audio(2, "jpn"), ...extra], refuses });
    t.brain.resolveStreamsRaw = async () => JSON.stringify({ auto_play: A, candidates: [A, B], audio_mode: "sub", original_language: "ja" });
    await t.playA();
    // Everything that makes the shell look at the languages again.
    t.avplay.listener.onbufferingstart();
    await t.run(5000);
    assert.deepEqual(picks(t), asked);
    assert.deepEqual([t.avplay.selected, t.avplay.state, t.video.error], [playing, "PLAYING", null]);
    const menu = JSON.parse(t.feeds.filter(([kind]) => kind === ABI.FeedKind.playback_tracks).at(-1)[1]);
    assert.equal(menu.audio_tracks.findIndex(a => a.selected), playing - 1, "the menu shows what plays");
    t.avplay.media.refuses = [];
    t.player.selectAudio(1);
    assert.equal(t.avplay.selected, 2);
    clean(t);
  }
});

// ---------------- #94: going back when a manual switch fails ----------------

for (const [name, fault, notice, outcomes] of [
  ["never finishes preparing", { prepare: "hang" }, NOTICES.start, ["pb-2:network_error"]],
  ["cannot be opened", { open: "throw" }, NOTICES.start, []],
  ["is refused by AVPlay", { prepare: "fail", error: "PLAYER_ERROR_NOT_SUPPORTED_FILE" }, NOTICES.start, []],
  ["has only DTS sound", { tracks: [VIDEO, audio(1, "eng", "DTS")] }, NOTICES.decode, ["pb-2:decoder_error"]],
  ["plays no picture", { tracks: [audio(1, "eng")] }, NOTICES.decode, ["pb-2:decoder_error"]],
  ["needs 32 s to prepare", { opMs: 32_000 }, NOTICES.start, ["pb-2:network_error"]],
  ["has DTS sound and an AC-3 track AVPlay will not switch to", { tracks: [VIDEO, audio(1, "eng", "DTS"), audio(2, "eng")], refuses: [2] },
    NOTICES.decode, ["pb-2:decoder_error"]],
]) {
  test(`a picked source that ${name} gives way to the previous one, at its place`, async () => {
    const t = shell();
    await t.playA();
    t.player.seekTo(600);
    await t.run(2000);
    const healthy = { ...t.avplay.media };
    Object.assign(t.avplay.media, fault);
    t.reply = (_req, n) => { if (n === 3) Object.assign(t.avplay.media, { open: undefined, error: undefined, ...healthy }); return {}; };
    await t.pick(B);
    await t.run(45_000);
    assert.deepEqual(t.plays.map(p => p.stream_id), [A.id, B.id, A.id]);
    assert.ok(Math.abs(t.plays[2].start_secs - 601) < 2, String(t.plays[2].start_secs));
    assert.equal(t.plays[2].expected_playback_id, "pb-2");
    assert.ok(t.releases.includes("lease-2"));
    assert.deepEqual(t.outcomes, outcomes);
    assert.equal(source(t), A.id + ".mkv");
    assert.equal(t.avplay.state, "PLAYING");
    assert.equal(t.state.rollback.state, "idle");
    assert.ok([notice, null].includes(t.toast()));
    clean(t);
  });
}

test("subtitles are timed to the soundtrack AVPlay plays, and again after a switch", async () => {
  const t = shell({ tracks: [VIDEO, audio(5, "eng"), audio(8, "jpn")], current: 5 });
  const loads = [], polls = [], asked = [];
  const ready = new Set(["lease-0"]);
  t.player.captions = new captionsModule.CaptionsEngine({
    fetcher: async url => {
      loads.push(url);
      return `WEBVTT\nNOTE velvet from=0.000 until=7200.000 complete=1\n\n00:00:01.000 --> 01:59:00.000\n${url}\n`;
    },
  });
  t.brain.getDirectTracks = async (_, { audioIndex }) => {
    asked.push(audioIndex);
    return { audio_index: audioIndex ?? 0, auto_subtitle: 0,
      subtitles: [{ id: 0, label: "English", lang: "en", origin: "embedded", sync_id: "lease-" + (audioIndex ?? 0), vtt_url: "/subs/0.vtt" }] };
  };
  t.brain.getSubtitleSync = async id => {
    polls.push(id);
    return ready.has(id) ? { state: "timed", variant: id } : { state: "pending" };
  };
  const timing = () => JSON.parse(t.feeds.filter(([kind]) => kind === ABI.FeedKind.playback_tracks).at(-1)[1]).sync_timing;
  await t.playA();
  assert.equal(loads.at(-1), "/subs/0.vtt?v=lease-0");
  assert.deepEqual(timing(), { available: true, original: false });

  t.player.selectAudio(1);
  await settle();
  assert.equal(t.avplay.selected, 8);
  assert.equal(asked.at(-1), 1);
  assert.equal(polls.at(-1), "lease-1");
  assert.equal(timing()?.available ?? false, false, "the other soundtrack's timing is not this one's");
  ready.add("lease-1");
  await t.run(1000);
  assert.equal(loads.at(-1), "/subs/0.vtt?v=lease-1");
  assert.deepEqual(timing(), { available: true, original: false });
  t.player.stop(false);
  clean(t);
});

test("Home during a trial's prepare: nothing plays behind the other app, and it is there on return", async () => {
  const t = shell();
  t.bindInput();
  await t.playA();
  await t.pick(B);
  await t.hide(true);
  await t.run(60_000);
  assert.equal(t.avplay.state, "NONE");
  assert.equal(t.plays.length, 2, "no trial runs in an empty room");
  await t.hide(false);
  await t.run(2000);
  assert.equal(source(t), B.id + ".mkv");
  assert.equal(t.avplay.state, "READY");
  t.key(415);
  await t.run(8000);
  assert.equal(t.avplay.state, "PLAYING");
  assert.equal(t.state.rollback.state, "idle");
  clean(t);
});

// AVPlay keeps an operation that never answers for 40 s. Neither limit of 25 s may count the wait
// of a source that cannot open before that.
const back = t => {
  assert.deepEqual(t.plays.map(p => p.stream_id), [A.id, B.id, A.id]);
  assert.deepEqual([source(t), t.avplay.state, t.state.rollback.state], [A.id + ".mkv", "PLAYING", "idle"]);
  assert.equal(t.player.active, true);
  clean(t);
};

test("a hung prepare, Home and back: the way back outlasts AVPlay's new 40 s", async () => {
  const t = shell();
  t.bindInput();
  await t.playA();
  t.avplay.media.prepare = "hang";
  await t.pick(B);
  await t.run(15_000);
  await t.hide(true);
  await t.run(10_000);
  await t.hide(false);
  t.avplay.media.prepare = "ok";
  t.key(415);
  await t.run(12_000);
  assert.equal(t.plays.length, 3, "B's own time ran on after Home");
  assert.deepEqual([t.video.held, t.state.rollback.state], [true, "reverting"]);
  await t.run(26_500);
  assert.deepEqual([t.video.held, t.state.rollback.state], [true, "reverting"], "still waiting, and not given up");
  await t.run(10_000);
  back(t);
});

test("a source picked while the last one's seek hangs is not blamed for the wait", async () => {
  const t = shell();
  await t.playA();
  t.avplay.media.seek = "hang";
  t.player.seekTo(600);
  await t.run(10_000);
  t.avplay.media.seek = "ok";
  await t.pick(B);
  await t.run(28_000);
  assert.deepEqual([t.video.held, t.state.rollback.state], [true, "starting"]);
  await t.run(15_000);
  assert.deepEqual(t.plays.map(p => p.stream_id), [A.id, B.id]);
  assert.deepEqual(t.outcomes, []);
  assert.deepEqual([source(t), t.avplay.state, t.state.rollback.state], [B.id + ".mkv", "PLAYING", "idle"]);
  clean(t);

  // Once it can open, its own 25 s count as ever.
  const u = shell();
  await u.playA();
  u.avplay.media.seek = "hang";
  u.player.seekTo(600);
  await u.run(10_000);
  Object.assign(u.avplay.media, { seek: "ok", prepare: "hang" });
  await u.pick(B);
  await u.run(31_000);
  assert.equal(source(u), B.id + ".mkv");
  u.avplay.media.prepare = "ok";
  await u.run(70_000);
  assert.deepEqual(u.outcomes, ["pb-2:network_error"]);
  back(u);
});

test("a slow prepare and then a hung seek: the previous source still gets its turn", async () => {
  const t = shell();
  await t.playA();
  t.player.seekTo(600);
  await t.run(2000);
  Object.assign(t.avplay.media, { opMs: 12_000, seek: "hang" });
  await t.pick(B);
  await t.run(20_000);
  assert.equal(t.avplay.pending.kind, "seekTo");
  Object.assign(t.avplay.media, { opMs: 400, seek: "ok" });
  await t.run(31_000);
  assert.deepEqual([t.video.held, t.state.rollback.state], [true, "reverting"], "past 25 s of waiting");
  await t.run(10_000);
  back(t);
});

// ---------------- #102: outages ----------------

test("an outage holds the title without AVPlay, through Home too, and resumes it on a new link", async () => {
  const t = shell();
  t.bindInput();
  await t.playA();
  const at = t.player.position();
  t.health = async () => { throw new Error("offline"); };
  t.avplay.listener.onerror("PLAYER_ERROR_CONNECTION_FAILED");
  await t.run(3000);
  assert.equal(t.state.recoveryHold.layer, "B");
  assert.equal(t.avplay.state, "NONE");
  const before = names(t).length;
  await t.hide(true);
  await t.run(5000);
  await t.hide(false);
  assert.equal(names(t).length, before, "a closed player is neither suspended nor restored");
  t.health = async () => ({ info: { wan: "online" } });
  t.key(415);
  await t.run(10_000);
  assert.equal(t.plays.length, 2);
  assert.equal(t.plays[1].expected_playback_id, "pb-1");
  assert.ok(Math.abs(t.plays[1].start_secs - at) < 1);
  assert.equal(t.avplay.state, "PLAYING");
  assert.ok(t.player.position() >= at);
  assert.equal(t.state.recoveryHold, null);
  clean(t);
});

test("a silent stall during a trial is held, and a late native callback cannot move the hold", async () => {
  const t = shell();
  await t.playA();
  await t.pick(B);
  await t.run(3000);
  t.avplay.media.stalled = true;
  t.health = async () => { throw new Error("offline"); };
  const late = t.avplay.listener;
  await t.run(27_000);
  assert.equal(t.avplay.state, "NONE");
  const at = t.player.position();
  for (const callback of ["onbufferingstart", "onbufferingcomplete", "onstreamcompleted"]) late[callback]();
  late.onerror("PLAYER_ERROR_CONNECTION_FAILED");
  await t.run(3000);
  assert.equal(t.player.position(), at);
  assert.equal(t.player.active, true);
  clean(t);
});

test("a link that lapsed behind Home comes back as a new one, on Play, as often as needed", async () => {
  const t = shell();
  t.bindInput();
  await t.playA();
  for (const round of [1, 2]) {
    const at = t.player.position();
    await t.hide(true);
    assert.equal(t.avplay.suspendedFrom, "PAUSED");
    t.avplay.media.restore = "fail";
    await t.hide(false);
    // The second time, the listener hears of it before the restore's own callback.
    if (round === 2) t.avplay.raise("PLAYER_ERROR_CONNECTION_FAILED");
    await t.run(30_000);
    assert.equal(t.plays.length, round, "not before the viewer wants it");
    assert.equal(t.player.active, true);
    t.avplay.media.restore = "ok";
    t.key(10252 - 9837); // MediaPlay, 415
    await t.run(8000);
    assert.equal(t.plays.length, round + 1);
    assert.equal(t.plays[round].stream_id, A.id, "the same source");
    assert.ok(Math.abs(t.plays[round].start_secs - at) < 1);
    assert.equal(t.avplay.state, "PLAYING");
  }
  assert.deepEqual(t.outcomes, [], "and nobody is blamed");
  clean(t);
});

test("the buffering pill does not outlast the wait, through Home or an end AVPlay never reports", async () => {
  const t = shell();
  t.bindInput();
  await t.playA();
  t.avplay.listener.onbufferingstart();
  await t.run(10);
  assert.equal(t.player.buffering, true);
  await t.run(1000);
  assert.equal(t.player.buffering, false);
  t.avplay.listener.onbufferingstart();
  await t.run(10);
  await t.hide(true);
  await t.run(5000);
  assert.equal(t.player.buffering, true);
  await t.hide(false);
  await t.run(1000);
  assert.deepEqual([t.player.buffering, t.avplay.state], [false, "PAUSED"]);
  clean(t);
});

test("another screen taking the title pauses AVPlay and writes no more progress", async () => {
  const t = shell();
  await t.playA();
  t.player.setYielded(true);
  assert.equal(t.avplay.state, "PAUSED");
  const reports = t.progress.length;
  await t.run(30_000);
  t.player.stop(false);
  assert.equal(t.progress.length, reports);
  clean(t);
});

// ---------------- Nothing starts behind another app; trailers ----------------

test("an automatic play that resolves behind another app waits, paused, for the return", async () => {
  const t = shell();
  t.bindInput();
  t.handleWsEvent({ type: "play_media", media_id: MOVIE });
  t.document.hidden = true;
  await settle();
  await t.run(5000);
  assert.equal(t.plays.length, 1);
  assert.deepEqual(names(t), []);
  assert.equal(t.player.playWhenReady, false);
  await t.hide(false);
  await t.run(3000);
  assert.equal(t.avplay.state, "READY");
  clean(t);
});

test("a trailer reply that comes late never plays next to AVPlay, hidden, or after a stop", async () => {
  const t = shell();
  const trailer = t.document.getElementById("detail-trailer-video");
  t.state.core.u32 = name => (name === "screen_mode" ? ABI.ScreenMode.detail : 0);
  let answer;
  t.brain.getTrailer = () => new Promise(resolve => { answer = () => resolve({ stream_url: "http://192.168.1.50/t.mp4" }); });
  const ask = async before => {
    t.startDetailTrailer({ media_id: MOVIE });
    const reply = answer;
    await before();
    reply();
    await settle();
    return trailer.played;
  };
  assert.equal(await ask(() => {}), 1);
  assert.equal(await ask(() => t.startDetailTrailer({ media_id: MOVIE })), 1, "superseded");
  assert.equal(await ask(() => { t.document.hidden = true; }), 1, "hidden");
  t.document.hidden = false;
  assert.equal(await ask(() => t.playA()), 1, "playing");
  clean(t);
});

// ---------------- Keys, keyboard, exit, network, profile ----------------

test("remote keys: claimed one by one, and each reaches what the shell already does", () => {
  const t = shell();
  t.bindInput();
  assert.ok(!t.registered.includes("MediaTrackNext"), "this remote lacks it");
  assert.deepEqual(t.registered.slice(0, 8), ["MediaPlayPause", "MediaPlay", "MediaPause", "MediaStop", "MediaRewind", "MediaFastForward", "MediaTrackPrevious", "Info"]);
  assert.deepEqual(t.registered.slice(8), [..."0123456789"], "the rest still register");
  const DA = ABI.DpadAction;
  for (const code of [38, 40, 37, 39, 10252, 10233, 10232, 457, 49]) t.key(code);
  assert.deepEqual(t.keys, [DA.up, DA.down, DA.left, DA.right, DA.play_pause, DA.media_next, DA.media_prev, DA.trailer, DA.digit_1]);
  t.key(417);
  t.key(412);
  assert.deepEqual(t.keys.slice(-2), ["seek1", "seek-1"]);
  t.state.core.u32 = name => (name === "screen_mode" ? ABI.ScreenMode.detail : 0);
  t.key(10009);
  assert.equal(t.keys.at(-1), DA.back);
  assert.ok(!t.log.includes("exit"));
});

test("Back at the root closes AVPlay, gives the screen saver back and exits", async () => {
  const savers = [];
  const t = shell({}, { webapis: { appcommon: {
    AppCommonScreenSaverState: { SCREEN_SAVER_OFF: 0, SCREEN_SAVER_ON: 1 }, setScreenSaver: state => savers.push(state),
  } } });
  t.bindInput();
  await t.playA();
  t.Platform.keepScreenOn(true);
  t.state.core.u32 = name => ({ screen_mode: ABI.ScreenMode.browse, section: ABI.Section.movies, focus_zone: ABI.FocusZone.top_tabs })[name] ?? 0;
  assert.equal(t.key(10009), true);
  assert.equal(t.avplay.state, "NONE");
  assert.deepEqual(savers, [0, 1]);
  assert.equal(t.log.at(-1), "exit");
  clean(t);
});

test("the on-screen keyboard closes without leaving setup, and Done submits", () => {
  const t = shell();
  t.bindInput();
  t.elements["setup-overlay"].hidden = false;
  const field = t.document.getElementById("setup-url");
  for (const close of [65385, 10009]) {
    field.focus();
    assert.equal(t.key(close), false, "Samsung needs the key's own action");
    assert.equal(t.document.activeElement.id, "setup-connect-btn");
  }
  assert.deepEqual(t.log.filter(l => l === "exit" || l.startsWith("click")), []);
  field.focus();
  t.key(65376);
  assert.equal(t.log.at(-1), "click setup-connect-btn");
  t.key(10009);
  assert.equal(t.log.at(-1), "exit", "a second Back leaves");

  t.elements["setup-overlay"].hidden = true;
  const search = t.document.getElementById("search-input");
  for (const close of [65385, 65376, 10009]) {
    search.focus();
    t.key(close);
    assert.equal(t.document.activeElement, null);
  }
  assert.equal(t.keys.length, 0, "none of it reaches the core");
});

test("network: the gateway is the LAN, and losing the internet is not losing it", () => {
  let gateway = true, listener;
  const t = shell({}, { webapis: { network: {
    isConnectedToGateway: () => gateway, getIp: () => "192.168.1.77", addNetworkStateChangeListener: fn => { listener = fn; return 1; },
  } } });
  const seen = [];
  t.Platform.subscribeNetwork(net => seen.push([net.lanUp, net.internetUp, net.ipAddress]));
  listener(9); // INTERNET_DISCONNECTED
  gateway = false;
  listener(5); // GATEWAY_DISCONNECTED
  assert.deepEqual(seen, [[true, null, "192.168.1.77"], [true, null, "192.168.1.77"], [false, null, ""]]);
  const quiet = shell();
  quiet.Platform.subscribeNetwork(() => assert.fail("a TV that cannot say must not claim an outage"));
});

test("device profile: what the TV says, conservative where it does not, and never its hardware ID", async () => {
  const productinfo = { getRealModel: () => "QN65Q80TAFXZA", isUdPanelSupported: () => true, getFirmware: () => "T-NKM2", getDuid: () => assert.fail("DUID stays on the TV") };
  const t = shell({}, { webapis: { productinfo, avinfo: { isHdrTvSupport: () => true } } });
  const { profile, meta } = await t.Platform.probeHardware();
  assert.match(profile.device_id, /^tizen-qn65q80tafxza-[a-z0-9]+$/);
  assert.equal((await t.Platform.probeHardware()).profile.device_id, profile.device_id);
  assert.deepEqual([profile.name, profile.max_width, profile.max_bitrate_mbps, profile.supports_hdr10, profile.supports_av1, profile.supports_dolby_vision],
    ["Samsung QN65Q80TAFXZA", 3840, 65, true, false, false]);
  assert.equal(profile.audio_output, "stereo_pcm");
  assert.ok(!profile.audio_decode.some(codec => /dts|truehd/.test(codec)));
  assert.equal(meta.firmware, "T-NKM2");
  t.Platform.setAudioOverride("hdmi_earc");
  assert.equal((await t.Platform.probeHardware()).profile.audio_output, "hdmi_earc");

  const bare = await shell().Platform.probeHardware();
  assert.deepEqual([bare.profile.max_width, bare.profile.supports_hdr10, bare.profile.max_bitrate_mbps], [1920, false, 40]);
});

test("both platforms offer everything the shared shell asks for", () => {
  const used = new Set([...read("web-shell/js/app.js").matchAll(/\bPlatform\.(\w+)/g)].map(m => m[1]));
  assert.ok(used.size >= 12, [...used].join(" "));
  const tizen = shell().Platform;
  for (const [name, platform] of [["webos", webos], ["tizen", tizen]]) {
    assert.deepEqual([...used].filter(member => platform[member] === undefined), [], name);
    assert.deepEqual(Object.keys(platform.info).sort(), ["coreFlag", "fallbackProfile", "label"], name);
  }
  assert.deepEqual([webos.info.coreFlag, tizen.info.coreFlag], [2, 4]);
  assert.equal(webos.mapKey({ keyCode: 461 }), 461);
});
