import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import vm from "node:vm";
import ABI from "../../web-shell/js/abi_layout.js";
import coreHost from "../../web-shell/js/core-host.js";

const read = file => fs.readFileSync(new URL(file, import.meta.url));
const flush = () => new Promise(resolve => setImmediate(resolve));
const movie = { type: "play_media", media_id: "movie:7" };
const top = { id: "top", score: 10, cached: true };
const manual = { id: "manual", score: 5, cached: false };
const bookmark = { position_secs: 750, duration_secs: 3000, percent: 25, watched: false };

// Run each shell with its own state and no TV boot. Keep the real Brain adapters.
function shell(globals = {}) {
  const context = vm.createContext({
    VELVET_ABI: ABI, URL, localStorage: { getItem: () => null },
    requestAnimationFrame: () => 1, document: { getElementById: () => null }, ...globals,
  });
  vm.runInContext(read("../js/platform.js").toString(), context);
  vm.runInContext(read("../../web-shell/js/brain.js").toString(), context);
  vm.runInContext(read("../../web-shell/js/player.js").toString(), context);
  vm.runInContext(read("../../web-shell/js/source-rollback.js").toString(), context);
  context.module = { exports: {} };
  vm.runInContext(read("../../web-shell/js/app.js").toString().replace("module.exports = {", `
    applyFrameBlock = applySnapshots = function () {};
    module.exports = { state, handleWsEvent, executeCommand, computeResumeSecs,
      loadPlaybackQueueForEpisode, renderSeries, bindInput, stepFrame, playbackEnded,
  `), context);
  const api = context.module.exports;
  const brain = new context.VelvetBrain.BrainClient();
  const started = [], feeds = [];
  brain.connected = true;
  brain.setViewer(""); // These playback fixtures use the legacy household Brain.
  brain.getHomeRaw = async () => "{}";
  brain.resolveStreamsRaw = async () => JSON.stringify({ auto_play: top, candidates: [top, manual] });
  brain.playStream = async () => ({ direct_url: "fixture.mp4" });
  api.state.brain = brain;
  api.state.core = {
    feed: (kind, raw) => feeds.push([kind, JSON.parse(raw)]),
    readSnapshot: () => api.state.snapshots,
  };
  api.state.player = { active: true, start: async opts => started.push(opts), stop() {} };
  return { ...api, brain, started, feeds, Player: context.VelvetStarfishPlayer };
}

test("handoff honors a named source and explicit playhead, including zero", async () => {
  const { brain, handleWsEvent, started } = shell();
  brain._indexMediaItem({ id: movie.media_id, progress: bookmark });
  for (const start_secs of [undefined, 600, 0, -1]) {
    handleWsEvent({ ...movie, start_secs, stream_id: start_secs == null ? null : manual.id });
    await flush();
  }
  assert.deepEqual(started.map(o => [o.streamId, o.startSecs, o.protectBookmark]), [
    ["top", 750, false], ["manual", 600, false], ["manual", 0, true], ["manual", 750, false],
  ]);
});

test("picker keeps the handoff or Start Fresh even over the same playing title", async () => {
  for (const [intent, expected] of [[{ start_secs: 45 }, 45], [{ start_from_beginning: true }, 0]]) {
    const { brain, state, started, handleWsEvent, executeCommand } = shell();
    const host = state.core = await loadCore();
    brain.resolveStreamsRaw = async () => JSON.stringify({ auto_play: expected ? top : null, candidates: [manual, top] });
    brain._indexMediaItem({ id: movie.media_id, progress: bookmark });
    Object.assign(state.player, { mediaId: movie.media_id, video: { currentTime: 33 } });
    handleWsEvent({ ...movie, ...intent, stream_id: "gone" });
    await flush();
    assert.equal(started.length, 0);
    host.dpad(ABI.DpadAction.select, false);
    const pick = host.drainCommands().find(c => c.cmd === "play_stream");
    assert.equal(pick?.stream_id, manual.id);
    executeCommand(pick);
    await flush();
    assert.deepEqual(started.map(o => [o.streamId, o.startSecs, o.protectBookmark]), [["manual", expected, !expected]]);
  }
});

test("both remote Stop commands cancel resolves and release late leases", async () => {
  for (const stop of [{ type: "stop" }, { type: "playback_control", action: "stop" }]) {
    for (const phase of ["resolveStreamsRaw", "playStream"]) {
      const { brain, started, handleWsEvent } = shell();
      const pending = Promise.withResolvers();
      const released = [];
      brain[phase] = () => pending.promise;
      brain.releaseStream = id => released.push(id);
      handleWsEvent(movie);
      await flush();
      handleWsEvent(stop);
      pending.resolve(phase === "playStream" ? { lease_id: "late", url: "late.mp4" } : JSON.stringify({ auto_play: top }));
      await flush();
      assert.deepEqual(started, []);
      assert.deepEqual(released, phase === "playStream" ? ["late"] : []);
    }
  }
});

test("automatic launch needs a Brain pick and retries only eligible backups", async () => {
  const { brain, started, feeds, handleWsEvent } = shell();
  const blocked = [manual, { ...top, id: "zero", score: 0 }, { ...top, id: "veto", veto: 1 },
    { ...top, id: "negative", score: -1 }, { ...top, id: "unsupported", veto_line: "unsupported" }];
  const candidates = [top, ...blocked, { ...top, id: "backup" }];
  for (const auto_play of [null, ...blocked, top]) {
    brain.resolveStreamsRaw = async () => JSON.stringify({ auto_play, candidates });
    brain.playStream = async req => {
      if (req.stream_id === top.id) throw new Error("unavailable");
      return { url: "backup.mp4" };
    };
    handleWsEvent(movie);
    await flush();
  }
  assert.deepEqual(feeds.map(([kind]) => kind), Array(blocked.length + 1).fill(ABI.FeedKind.streams));
  assert.deepEqual(started.map(o => o.streamId), ["backup"]);
});

test("automatic retries respect the Brain's match list and a manual pick can still play another source", async () => {
  const { brain, started, handleWsEvent } = shell();
  const other = { ...top, id: "other" };
  const fallback = { ...top, id: "matched" };
  const attempts = [];
  brain.resolveStreamsRaw = async () => JSON.stringify({
    auto_play: top, candidates: [top, other, fallback], auto_fallback_indices: [2],
  });
  brain.playStream = async req => {
    attempts.push(req.stream_id);
    if (req.stream_id === top.id) throw new Error("unavailable");
    return { url: "fixture.mp4" };
  };
  handleWsEvent(movie);
  await flush();
  assert.deepEqual(attempts, ["top", "matched"]);
  handleWsEvent({ ...movie, stream_id: other.id });
  await flush();
  assert.deepEqual(started.map(o => o.streamId), ["matched", "other"]);
});

const series = "series:77";
const seasonData = season => ({
  media_id: series, season,
  episodes: [1, 2].map(episode => ({ season, episode, title: "Episode " + episode })),
});

test("Specials stay season zero in detail and playback requests", async () => {
  const { brain, state, executeCommand } = shell();
  const requested = [];
  brain.getSeasonRaw = async (_, season) => { requested.push(season); return JSON.stringify(seasonData(season)); };
  state.playbackQueueCtx = { series_id: series, loaded_season: 1 };
  for (const cmd of ["load_season", "load_playback_season"]) executeCommand({ cmd, tmdb_id: 77, season: 0 });
  assert.deepEqual(requested, [0, 0]);
});

test("episode progress overrides title progress and responds to watched edits", async () => {
  const { brain, computeResumeSecs, handleWsEvent } = shell();
  const data = seasonData(2);
  data.episodes[0].progress = bookmark;
  brain.requestRaw = async () => JSON.stringify(data);
  brain.postJson = async () => ({});
  await brain.getSeasonRaw(77, 2);
  const resume = fresh => computeResumeSecs(series, 2, 1, fresh);
  brain._indexMediaItem({ id: series, progress: { ...bookmark, position_secs: 500, season: 1, episode: 1 } });
  assert.equal(resume(false).startSecs, 750);
  assert.equal(computeResumeSecs(series, 1, 1, false).startSecs, 500);
  assert.equal(computeResumeSecs(series, 2, 2, false).startSecs, 0);
  assert.equal(resume(true).startSecs, 0);
  assert.equal(resume(true).hadBookmark, true);
  await brain.markWatched({ media_id: series, season: 2, episode: 1, watched: true });
  assert.equal(resume(false).startSecs, 0);
  handleWsEvent({ type: "watch_progress", progress: { ...bookmark, media_id: series, season: 2, episode: 1 } });
  assert.equal(resume(false).startSecs, 750);
  handleWsEvent({ type: "history_removed", media_id: series });
  assert.equal(resume(false).startSecs, 0);
});

test("EOF requires a picture before marking watched or keeping the post-episode slate", async () => {
  for (const scenario of ["metadata only", "audio only", "guest", "video"]) {
    const { brain, Player } = shell({ setInterval: () => 1, clearInterval() {} });
    const events = {}, reports = [], releases = [];
    const video = {
      style: {}, currentTime: 120, duration: 120, paused: false,
      videoWidth: 0, videoHeight: 0, load() {}, play() {}, pause() {}, removeAttribute() {},
      addEventListener(name, handler) { events[name] = handler; },
    };
    brain.postProgress = p => reports.push(p);
    brain.releaseStream = id => releases.push(id);
    let completed = 0;
    const player = new Player({ video, brain, onEnded() { completed++; return true; } });
    await player.start({ mediaId: series, season: 2, episode: 1, leaseId: "lease",
      viewer: { id: scenario === "guest" ? "guest" : "household" }, url: "https://example.test/stream" });
    if (scenario === "video" || scenario === "metadata only") {
      Object.assign(video, { videoWidth: 1920, videoHeight: 1080 });
    }
    events.loadedmetadata();
    if (scenario !== "metadata only") events.playing();
    video.paused = video.ended = true;
    events.pause();
    events.ended();
    const shown = scenario === "video";
    assert.equal(completed, shown ? 1 : 0, scenario);
    assert.equal(player.active, shown, scenario);
    assert.deepEqual(releases, shown ? [] : ["lease"], scenario);
    assert.deepEqual(reports.map(p => [p.playback_stopped, p.watched]),
      shown ? [[true, true]] : scenario === "guest" ? [[true, false]] : [], scenario);
  }
});

const splitEpisode = { cmd: "play_media", media_id: "series:77", season: 2, episode: 1 };

// An episode in three files next to a single-file copy, over the real player.
async function splitShell(globals = {}, core = null) {
  const s = shell({ setInterval: () => 1, clearInterval() {}, ...globals });
  const { brain, state, Player } = s;
  const listeners = {}, plays = [], reports = [], releases = [], states = [];
  const video = {
    style: {}, currentTime: 0, duration: 1200, paused: true, ended: false, videoWidth: 0, videoHeight: 0, src: "",
    addEventListener(name, fn) { (listeners[name] ??= []).push(fn); },
    removeEventListener(name, fn) { listeners[name] = listeners[name].filter(f => f !== fn); },
    removeAttribute() { this.src = ""; }, pause() { this.paused = true; },
    load() { Object.assign(this, { currentTime: 0, ended: false, videoWidth: 0, videoHeight: 0 }); },
    play() { this.paused = false; },
  };
  const emit = name => [...(listeners[name] ?? [])].forEach(fn => fn());
  const file = id => ({ id, provider: "local", score: 9, cached: true, print: "1080p" });
  // `auto` leads; each copy is a list of file names in order.
  const offer = (auto, names, ...copies) => {
    const files = names.map(name => file("local:" + name));
    brain.resolveStreamsRaw = async () => JSON.stringify({
      auto_play: files.find(f => f.id === "local:" + auto) ?? null, candidates: files, auto_fallback_indices: [1],
      episode_parts: copies.map(copy => ({ total: copy.length, parts: copy.map((n, i) => ({ candidate_id: "local:" + n, part: i + 1 })) })),
    });
  };
  offer("p1", ["p1", "whole", "p2", "p3"], ["p1", "p2", "p3"]);
  brain.playStream = async req => {
    plays.push(req);
    return { url: "https://example.test/" + plays.length, playback_id: "pb-" + plays.length, lease_id: "lease-" + plays.length };
  };
  brain.releaseStream = async id => { releases.push(id); };
  brain.getDirectTracks = () => new Promise(() => {});
  brain.getSegments = async () => null;
  brain.getSeriesRaw = async () => JSON.stringify({ active_season: 2, seasons: [], ...seasonData(2) });
  brain.requestJson = async (path, opts) => {
    if (path.endsWith("/progress")) reports.push(JSON.parse(opts.body));
    return { ok: true, applied: true, receipt_at: new Date(1_800_000_000_000 + reports.length * 1000).toISOString() };
  };
  if (core) state.core = core;
  else Object.assign(state.core, { abi: ABI, setPlaybackMeta() {}, setPlaybackClock() {}, u32: () => ABI.FocusZone.playback_osd });
  state.player = new Player({ video, brain, core: state.core, onEnded: s.playbackEnded, onStateChange: st => states.push(st) });
  const show = at => {
    Object.assign(video, { videoWidth: 1920, videoHeight: 1080, currentTime: at });
    emit("loadedmetadata");
    emit("playing");
  };
  const end = async () => {
    Object.assign(video, { currentTime: video.duration, paused: true, ended: true });
    emit("pause");
    emit("ended");
    await flush();
    await flush();
  };
  s.executeCommand(splitEpisode);
  await flush();
  await flush();
  return { ...s, video, plays, reports, releases, states, offer, show, end };
}

// Ends part 1 while the Brain keeps the request for part 2 waiting.
async function betweenParts(globals, core) {
  const s = await splitShell(globals, core);
  s.show(10);
  const late = Promise.withResolvers();
  const playStream = s.brain.playStream;
  s.brain.playStream = req => { s.plays.push(req); return late.promise; };
  await s.end();
  s.brain.playStream = playStream;
  assert.equal(s.plays.at(-1).stream_id, "local:p2");
  return { ...s, answer: async () => { late.resolve({ url: "https://example.test/late", playback_id: "late", lease_id: "late" }); await flush(); await flush(); } };
}

const ids = plays => plays.map(r => r.stream_id);

test("a split episode plays every part and is watched only after the last", async () => {
  const { state, feeds, plays, reports, states, video, show, end } = await splitShell();
  const queue = () => feeds.filter(([kind]) => kind === ABI.FeedKind.playback_queue).at(-1)[1];
  for (const next of ["local:p2", "local:p3"]) {
    assert.equal(queue().suppress_up_next, true);
    show(10);
    states.length = 0;
    await end();
    assert.equal(plays.at(-1).stream_id, next);
    assert.equal(plays.at(-1).start_secs, 0);
    assert.equal(video.src, "https://example.test/" + plays.length);
    assert.equal(video.paused, false);
    assert.ok(states.every(st => st.active !== false), "never back to the series page");
  }
  assert.ok(reports.length > 0);
  assert.ok(reports.every(r => !r.watched && r.percent <= 85 && r.position_secs <= 1195));
  assert.ok(!feeds.some(([kind, q]) => kind === ABI.FeedKind.playback_queue && q.ended));
  assert.equal(state.player.badge, "Part 3 of 3 \u00b7 1080p");

  assert.equal(queue().suppress_up_next, false);
  show(10);
  await end();
  assert.equal(plays.length, 3);
  assert.deepEqual([reports.at(-1).watched, reports.at(-1).percent, reports.at(-1).playback_id], [true, 100, "pb-3"]);
  assert.equal(queue().ended, true);
  assert.equal(state.player.active, true, "the post-episode slate stays up");
});

test("a picked part starts at its beginning and continues, a picked single file ends as usual", async () => {
  for (const [id, startSecs, after] of [["local:p2", 0, ["local:p3"]], ["local:whole", 600, []]]) {
    const { state, plays, reports, executeCommand, show, end } = await splitShell();
    show(600);
    executeCommand({ ...splitEpisode, cmd: "fetch_streams", over_video: true });
    await flush();
    executeCommand({ cmd: "play_stream", stream_id: id, resolve_id: state.resolvedSources.resolveId });
    await flush();
    await flush();
    assert.deepEqual([plays.at(-1).stream_id, plays.at(-1).start_secs], [id, startSecs]);
    show(startSecs);
    await end();
    assert.deepEqual(ids(plays).slice(2), after);
    assert.equal(reports.some(r => r.watched), !after.length);
    if (after.length) assert.equal(plays.at(-1).manual_choice, true);
  }
});

test("Stop ends a split episode's chain, also while the next part opens", async () => {
  const { brain, state, plays, reports, releases, executeCommand, show, end } = await splitShell();
  show(600);
  executeCommand({ cmd: "stop" });
  await flush();
  assert.deepEqual(ids(plays), ["local:p1"]);

  executeCommand({ ...splitEpisode, start_from_beginning: true });
  await flush();
  show(10);
  const late = Promise.withResolvers();
  brain.playStream = req => { plays.push(req); return late.promise; };
  await end();
  assert.equal(plays.at(-1).stream_id, "local:p2");
  executeCommand({ cmd: "stop" });
  late.resolve({ url: "https://example.test/late", lease_id: "late" });
  await flush();
  assert.equal(state.player.active, false);
  assert.ok(releases.includes("late"));
  assert.ok(!reports.some(r => r.watched));
});

test("the finished part is let go at once, and its end is reported once", async () => {
  const { state, video, reports, releases, answer } = await betweenParts();
  const ends = () => reports.filter(r => r.playback_stopped).map(r => r.playback_id);
  assert.deepEqual([state.player.active, state.player.detached, state.player.betweenParts, video.src], [true, true, true, ""]);
  assert.deepEqual(releases, ["lease-1"]);
  assert.deepEqual(ends(), ["pb-1"]);
  await answer();
  assert.deepEqual([state.player.betweenParts, state.player.detached, state.player.playbackId], [false, false, "late"]);
  assert.deepEqual(ends(), ["pb-1"]);
  assert.deepEqual(releases, ["lease-1"]);
  assert.equal(video.paused, false);
});

test("Back between two parts ends playback and never reaches the engine", async () => {
  const node = () => ({ style: {}, dataset: {}, hidden: true, children: [], appendChild() {}, getAttribute: () => null, setAttribute() {}, removeAttribute() {},
    classList: { add() {}, remove() {}, toggle() {}, contains: () => false }, addEventListener(type, fn) { this[type] = fn; } });
  for (const physical of [false, true]) {
    const document = { ...node(), body: node(), getElementById: node };
    const s = await betweenParts(physical ? { document, window: node() } : {});
    const keys = [];
    s.state.core.dpad = key => keys.push(key);
    if (physical) {
      s.bindInput();
      document.keydown({ keyCode: 461, preventDefault() {} });
    } else s.handleWsEvent({ type: "dpad", action: "back" });
    assert.deepEqual(keys, []);
    assert.equal(s.state.player.active, false);
    await s.answer();
    assert.equal(s.state.player.active, false);
    assert.ok(s.releases.includes("late"));
    assert.equal(s.plays.length, 2);
  }
});

test("the next part replaces exactly the finished play, and another screen's play ends the wait", async () => {
  const fenced = await splitShell();
  const fences = [];
  for (const _ of [2, 3]) {
    fenced.show(10);
    await fenced.end();
    const { expected_playback_id, strict_expected_playback_id, switch_seq } = fenced.plays.at(-1);
    fences.push([expected_playback_id, strict_expected_playback_id]);
    assert.ok(switch_seq > (fenced.plays.at(-2).switch_seq ?? 0));
  }
  assert.deepEqual(fences, [["pb-1", true], ["pb-2", true]]);

  const refused = await splitShell();
  refused.show(10);
  refused.brain.playStream = async req => { refused.plays.push(req); throw Object.assign(new Error("moved"), { status: 409, code: "SUPERSEDED" }); };
  await refused.end();
  assert.deepEqual([refused.plays.length, refused.state.player.active], [2, false]);

  const moved = await betweenParts();
  moved.handleWsEvent({ type: "playhead_moved", media_id: "series:77", season: 2, episode: 1, owner_device: "phone", playback_id: "theirs", position_secs: 70 });
  assert.equal(moved.state.player.active, false);
  await moved.answer();
  assert.equal(moved.state.player.active, false);
  assert.ok(moved.releases.includes("late"));
});

test("a continuation that is no longer wanted never leaves an ended player behind", async () => {
  const gone = s => { s.brain.resolveStreamsRaw = async () => { throw new Error("offline"); }; };
  const interruptions = {
    profiles: s => { s.state.profileBusy = true; s.handleWsEvent({ type: "profiles_changed" }); },
    "failed play": s => { gone(s); s.executeCommand({ ...splitEpisode, episode: 2 }); },
    "nothing to play": s => { s.offer("", []); s.executeCommand({ ...splitEpisode, episode: 2 }); },
    "another viewer": s => { s.brain.setViewer("profile:b"); },
  };
  for (const [name, interrupt] of Object.entries(interruptions)) {
    const s = await betweenParts();
    interrupt(s);
    await flush();
    await s.answer();
    assert.equal(s.state.player.active, false, name);
    assert.equal(s.plays.length, 2, name);
    assert.ok(s.releases.includes("late"), name);
  }
});

test("Sources opened between two parts stays open over the next part, with the real core", async () => {
  const key = (host, name) => { host.dpad(ABI.DpadAction[name], false); host.tick(1 / 60); return host.drainCommands(); };
  for (const then of ["pick", "back"]) {
    const host = await loadCore();
    const s = await betweenParts({}, host);
    const picker = () => host.readSnapshot(1 << ABI.Region.picker).picker;
    host.drainCommands();
    const fetch = key(host, "long_select").find(c => c.cmd === "fetch_streams");
    assert.ok(fetch, "Hold OK asks for sources");
    s.executeCommand(fetch);
    assert.ok(picker(), "loading");
    if (then === "back") {
      // Back closes the picker only. The next part is still on its way.
      assert.equal(host.u32("focus_zone"), ABI.FocusZone.source_picker);
      s.handleWsEvent({ type: "dpad", action: "back" });
      host.tick(1 / 60);
      assert.ok(!host.drainCommands().some(c => c.cmd === "playback_play"));
      assert.notEqual(host.u32("focus_zone"), ABI.FocusZone.source_picker);
      assert.equal(s.state.player.betweenParts, true);
      await s.answer();
      assert.equal(s.state.player.playbackId, "late");
      continue;
    }
    await flush();
    assert.equal(picker().candidates.length, 4);
    await s.answer();
    assert.deepEqual([s.state.player.playbackId, s.state.player.betweenParts], ["late", false]);
    assert.equal(picker().candidates.length, 4, "the next part opened under it");
    assert.equal(host.u32("focus_zone"), ABI.FocusZone.source_picker);
    assert.ok(s.state.playbackQueueCtx?.suppress_up_next, "the part under it has its own queue");

    key(host, "down");
    const pick = key(host, "select").find(c => c.cmd === "play_stream");
    assert.equal(pick?.stream_id, "local:whole");
    s.executeCommand(pick);
    await flush();
    await flush();
    assert.equal(s.plays.at(-1).stream_id, "local:whole");
    assert.equal(s.state.player.part, null);
  }
});

test("a part without a picture neither advances nor counts", async () => {
  const { state, plays, reports, end } = await splitShell();
  await end();
  assert.deepEqual(ids(plays), ["local:p1"]);
  assert.deepEqual(reports, []);
  assert.equal(state.player.active, false);
});

test("a next part that cannot open leaves playback instead of trying another copy", async () => {
  const { brain, state, plays, show, end } = await splitShell();
  brain.playStream = async req => { plays.push(req); throw Object.assign(new Error("gone"), { status: 404, code: "SOURCE_GONE" }); };
  show(10);
  await end();
  assert.deepEqual(ids(plays), ["local:p1", "local:p2"]);
  assert.equal(state.player.active, false);
});

test("a new TV resumes the next file at the boundary and ten seconds into it", async () => {
  const tv = await splitShell();
  tv.show(10);
  await tv.end();
  const boundary = tv.reports.at(-1);
  assert.equal(boundary.position_secs, 1195);
  assert.deepEqual(boundary.part_bookmark, { candidate_id: "local:p2", start_secs: 0 });
  tv.show(10);
  tv.executeCommand({ cmd: "stop" });
  await flush();
  const early = tv.reports.at(-1);
  assert.equal(early.position_secs, 10);
  assert.ok(early.percent > 1, "still in Continue Watching");
  assert.deepEqual(early.part_bookmark, { candidate_id: "local:p2", start_secs: 10 });

  for (const report of [boundary, early]) {
    const other = await splitShell();
    other.executeCommand({ cmd: "stop" });
    const resolve = other.brain.resolveStreamsRaw;
    other.brain.resolveStreamsRaw = async () => JSON.stringify({
      ...JSON.parse(await resolve()), resume_part: { ...report.part_bookmark, bookmark_secs: report.position_secs },
    });
    other.executeCommand(splitEpisode);
    await flush();
    await flush();
    assert.deepEqual([other.plays.at(-1).stream_id, other.plays.at(-1).start_secs], ["local:p2", report.part_bookmark.start_secs]);
    assert.equal(other.state.fallbackQueue.length, 0);
    other.executeCommand({ ...splitEpisode, start_from_beginning: true });
    await flush();
    await flush();
    assert.deepEqual([other.plays.at(-1).stream_id, other.plays.at(-1).start_secs], ["local:p1", 0]);
    other.show(10);
    other.executeCommand({ cmd: "stop" });
    await flush();
    assert.equal(other.reports.length, 0, "Start Fresh protects the other TV's bookmark");
  }
});

test("phone Resume follows the Brain's file over a stale local part and preserves genuine seeks", async () => {
  for (const [start_secs, missing, pending, id, start] of [
    [undefined, false, false, "p2", 7],
    [401, false, false, "p2", 7],
    [400, true, false, "p1", 0],
    [0, false, false, "p1", 0],
    [402, false, false, "p1", 402],
    [undefined, false, true, "p1", 400],
  ]) {
    const s = await splitShell();
    s.show(400);
    s.executeCommand({ cmd: "stop" });
    await flush();
    assert.equal(s.reports.at(-1).part_bookmark.candidate_id, "local:p1");
    const resolve = s.brain.resolveStreamsRaw;
    const saved = missing ? { resume_from_start: true } :
      { resume_part: { candidate_id: "local:p2", start_secs: 7, bookmark_secs: 400 } };
    s.brain.resolveStreamsRaw = async () => JSON.stringify({ ...JSON.parse(await resolve()), ...saved });
    if (pending) {
      s.brain.requestJson = () => new Promise(() => {});
      s.brain.postProgress(s.reports.at(-1));
    }
    s.executeCommand({ ...splitEpisode, start_secs });
    await flush();
    await flush();
    assert.deepEqual([s.plays.at(-1).stream_id, s.plays.at(-1).start_secs], ["local:" + id, start]);
  }
});

test("a missing, vetoed or manually replaced part never transfers its time", async () => {
  for (const mode of ["missing", "vetoed", "manual", "picker"]) {
    const s = await splitShell();
    s.executeCommand({ cmd: "stop" });
    s.brain.indexProgress({ ...splitEpisode, watched: false, position_secs: 400, percent: 33 });
    const resolve = s.brain.resolveStreamsRaw;
    s.brain.resolveStreamsRaw = async () => {
      const res = JSON.parse(await resolve());
      if (mode === "missing") {
        delete res.episode_parts;
        res.auto_play = res.candidates[1];
        res.resume_from_start = true;
      } else {
        res.resume_part = { candidate_id: "local:p2", start_secs: 400, bookmark_secs: 400 };
        if (mode === "vetoed") res.candidates[2].veto = 1;
        if (mode === "picker") res.auto_play = null;
      }
      return JSON.stringify(res);
    };
    s.executeCommand({ ...splitEpisode, stream_id: mode === "manual" ? "local:whole" : undefined });
    await flush();
    if (mode === "picker") s.executeCommand({ cmd: "play_stream", stream_id: "local:whole", resolve_id: s.state.resolvedSources.resolveId });
    await flush();
    await flush();
    assert.deepEqual([s.plays.at(-1).stream_id, s.plays.at(-1).start_secs], [mode === "vetoed" ? "local:p1" : "local:whole", 0], mode);
  }
});

test("switching from Part 2 to Part 2 of another copy starts at zero", async () => {
  const s = await splitShell();
  s.show(10);
  await s.end();
  s.show(400);
  s.offer("p1", ["p1", "p2", "q1", "q2"], ["p1", "p2"], ["q1", "q2"]);
  s.executeCommand({ ...splitEpisode, cmd: "fetch_streams", over_video: true });
  await flush();
  s.executeCommand({ cmd: "play_stream", stream_id: "local:q2", resolve_id: s.state.resolvedSources.resolveId });
  await flush();
  await flush();
  assert.deepEqual([s.plays.at(-1).stream_id, s.plays.at(-1).start_secs], ["local:q2", 0]);
});

test("the next file cannot replace the lease before the previous stop lands", async () => {
  const s = await splitShell();
  const pending = Promise.withResolvers();
  s.brain.postProgress = () => pending.promise;
  s.show(10);
  await s.end();
  assert.deepEqual(ids(s.plays), ["local:p1"]);
  s.executeCommand({ cmd: "stop" });
  pending.resolve({ applied: true });
  await flush();
  assert.deepEqual(ids(s.plays), ["local:p1"]);
});

test("resuming a split episode returns to the part that was playing", async () => {
  const { plays, video, executeCommand, show, end } = await splitShell();
  show(10);
  await end();
  show(20);
  for (const at of [20, 400]) {
    video.currentTime = at;
    executeCommand({ cmd: "stop" });
    await flush();
    executeCommand(splitEpisode);
    await flush();
    await flush();
    assert.deepEqual([plays.at(-1).stream_id, plays.at(-1).start_secs], ["local:p2", at]);
    show(at);
  }
});

// Stops at 400 s in part 2 of copy p, then offers other files.
async function savedInPartTwo() {
  const s = await splitShell();
  s.show(10);
  await s.end();
  s.show(400);
  s.executeCommand({ cmd: "stop" });
  await flush();
  return s;
}

test("a position saved in one part is used for that file only", async () => {
  for (const [name, offer, expected] of [
    ["another copy leads", ["q1", ["q1", "p1", "q2", "p2"], ["q1", "q2"], ["p1", "p2"]], ["local:p2", 400]],
    ["a single file leads", ["whole", ["whole", "p1", "p2"], ["p1", "p2"]], ["local:p2", 400]],
    ["only another copy is left", ["q1", ["q1", "q2"], ["q1", "q2"]], ["local:q1", 0]],
    ["only a single file is left", ["whole", ["whole"]], ["local:whole", 0]],
  ]) {
    const s = await savedInPartTwo();
    s.offer(...offer);
    s.executeCommand(splitEpisode);
    await flush();
    await flush();
    assert.deepEqual([s.plays.at(-1).stream_id, s.plays.at(-1).start_secs], expected, name);
  }
});

test("a part chosen by hand starts at its own place unless a time was asked for", async () => {
  for (const [id, intent, expected] of [
    ["p1", {}, 0], ["p2", {}, 400], ["p3", {}, 0], ["whole", {}, 0],
    ["p2", { start_from_beginning: true }, 0], ["p3", { start_secs: 90 }, 90],
  ]) {
    for (const picker of [false, true]) {
      const s = await savedInPartTwo();
      // No automatic pick opens the picker, which then owns the start.
      if (picker) s.offer("", ["p1", "whole", "p2", "p3"], ["p1", "p2", "p3"]);
      s.executeCommand({ ...splitEpisode, ...intent, ...(picker ? {} : { stream_id: "local:" + id }) });
      await flush();
      if (picker) s.executeCommand({ cmd: "play_stream", stream_id: "local:" + id, resolve_id: s.state.resolvedSources.resolveId });
      await flush();
      await flush();
      assert.deepEqual([s.plays.at(-1).stream_id, s.plays.at(-1).start_secs], ["local:" + id, expected], `${id} ${JSON.stringify(intent)} ${picker}`);
    }
  }
});

test("episode_parts names the playing file's own copy and ignores malformed ones", () => {
  const context = vm.createContext({ URL });
  vm.runInContext(read("../../web-shell/js/brain.js").toString(), context);
  const { episodePart, nextPart } = context.VelvetBrain;
  const candidates = ["b1", "a1", "whole", "a2", "b2"].map(id => ({ id }));
  const copy = (total, ...names) => ({ total, parts: names.map((candidate_id, i) => ({ candidate_id, part: i + 1, title: "T" })) });
  const res = { candidates, episode_parts: [copy(3, "a1", "a2"), copy(2, "b1", "b2")] };
  const first = episodePart(res, "a1");
  assert.deepEqual([first.number, first.total, nextPart(first).candidate.id], [1, 3, "a2"]);
  assert.equal(nextPart(nextPart(first)), null, "the last file that is there");
  assert.equal(nextPart(episodePart(res, "b1")).candidate.id, "b2");
  assert.equal(episodePart(res, "whole"), null);
  for (const episode_parts of [undefined, null, {}, [null, {}], [copy(1, "a1")], [copy(2, "a1", "gone")]]) {
    assert.equal(episodePart({ candidates, episode_parts }, "a1"), null);
  }
});

test("Start Fresh protects the episode bookmark for the first two minutes", async () => {
  const { brain, state, Player, executeCommand } = shell({ setInterval: () => 1, clearInterval() {} });
  const video = { style: {}, duration: 3000, videoWidth: 1920, videoHeight: 1080,
    addEventListener(name, handler) { this[name + "Handler"] = handler; }, play() {}, load() {} };
  state.player = new Player({ video, brain });
  const reports = [];
  brain.postProgress = p => reports.push(p.position_secs);
  brain.playStream = async () => ({ direct_url: "https://example.test/movie" });
  brain.getSeriesRaw = async () => JSON.stringify({ active_season: 2, ...seasonData(2) });
  brain.getSegments = async () => null;
  brain.indexEpisode(series, 2, 1, bookmark);
  executeCommand({ cmd: "play_media", media_id: series, season: 2, episode: 1, start_from_beginning: true });
  await flush();
  video.playingHandler();
  for (const pos of [15, 119, 120]) {
    video.currentTime = pos;
    state.player._reportProgress(false, false);
  }
  assert.deepEqual(reports, [120]);
});

test("saved and history variants bypass the catalog cache", async () => {
  const { brain } = shell();
  let revision = 0;
  brain.requestRaw = async () => JSON.stringify({ revision });
  const readAll = () => Promise.all(["saved_movies", "history_tv", "trending_tv"].map(async key =>
    JSON.parse(await brain.getFeedRaw(key, 1)).revision));
  assert.deepEqual(await readAll(), [0, 0, 0]);
  revision++;
  assert.deepEqual(await readAll(), [1, 1, 0]);
});

test("Up Next uses the playing season when series detail defaults elsewhere", async () => {
  const { state, brain, loadPlaybackQueueForEpisode } = shell();
  brain.getSegments = async () => null;
  brain.requestRaw = async url => JSON.stringify(url.endsWith("/season/2?inline_specials=1") ? seasonData(2)
    : { active_season: 1, ...seasonData(1) });
  loadPlaybackQueueForEpisode(series, 2, 1, "session");
  await flush();
  assert.equal(state.playbackQueueCtx.episodes[0].season, 2);
  assert.equal(state.playbackQueueCtx.next_episode.episode, 2);
});

test("only the latest tray request can replace episodes in its own queue", async () => {
  for (const change of ["show", "newer", "cached", "playback"]) {
    const { brain, state, executeCommand } = shell();
    const pending = Promise.withResolvers();
    brain.getSeasonRaw = (_, sn) => sn === 2 ? pending.promise : Promise.resolve(JSON.stringify(seasonData(sn)));
    const host = state.core = await loadCore();
    host.setPlaybackClock(true, false, 30, 1800);
    state.playbackQueueCtx = {
      active: true, series_id: series, show_title: "Show", episode_title: "One",
      current_season: 1, current_episode: 1, loaded_season: 1, episodes: seasonData(1).episodes,
      seasons: [1, 2, 3].map(season_number => ({ season_number, name: "Season", episode_count: 2 })),
    };
    assert.equal(host.feed(ABI.FeedKind.playback_queue, JSON.stringify(state.playbackQueueCtx), 0), 0);
    function key(action) {
      host.dpad(ABI.DpadAction[action], false);
      for (const cmd of host.drainCommands()) if (cmd.cmd === "load_playback_season") executeCommand(cmd);
    }
    ["down", "down", "up", "right"].forEach(key);
    assert.equal(host.readSnapshot(1 << ABI.Region.playback).playback.tray.season_idx, 1);
    if (change === "show") state.playbackQueueCtx = { series_id: "series:88", loaded_season: 1 };
    if (change === "playback") state.playGen++;
    if (change === "newer") key("right");
    if (change === "cached") key("left");
    await flush();
    pending.resolve(JSON.stringify(seasonData(2)));
    await flush();
    assert.equal(state.playbackQueueCtx.loaded_season, change === "newer" ? 3 : 1, change);
  }
});

test("native queues map spine positions to work IDs for units and timeline", async () => {
  for (const [id, season, work_id] of [["al:123", 2, 41], ["work:41", 2, 41], ["work:59", 1, 59]]) {
    const { brain, state, loadPlaybackQueueForEpisode } = shell();
    const calls = [];
    brain.requestRaw = async () => JSON.stringify({
      item: { id, title: "Show" }, work_id, active_work_id: 41,
      spine: [{ work_id: 41 }, { work_id: 59 }], units: [{ unit: 1 }], total_units: 1,
    });
    brain.requestJson = async url => {
      calls.push(url);
      return { total: 2, units: [{ unit: 1 }, { unit: 2 }] };
    };
    loadPlaybackQueueForEpisode(id, season, 1, "session");
    await flush();
    assert.equal(state.playbackQueueCtx?.next_episode?.episode, 2);
    assert.ok(calls.includes("/api/v1/works/59/units/1/timeline"));
    assert.ok(calls.some(url => url.startsWith("/api/v1/works/59/units?")));
  }
});

test("native tray playback uses the selected part on the wire and its display season in the queue", async () => {
  const { state, brain, executeCommand, started } = shell();
  const id = "al:123";
  const requests = [];
  brain.requestRaw = async () => JSON.stringify({
    item: { id, title: "Show" }, work_id: 41, active_work_id: 59,
    spine: [{ work_id: 41, media_id: id }, { work_id: 59, media_id: "al:456" }],
    units: [{ unit: 1 }, { unit: 2 }], total_units: 2,
  });
  brain.getSegments = async () => null;
  const resolve = brain.resolveStreamsRaw, play = brain.playStream;
  brain.resolveStreamsRaw = req => { requests.push([req.media_id, req.season]); return resolve(req); };
  brain.playStream = req => { requests.push([req.media_id, req.season]); return play(req); };
  executeCommand({ cmd: "load_work", media_id: id });
  await flush();
  executeCommand({ cmd: "play_next_episode", media_id: id, season: 2, episode: 1 });
  await flush();
  assert.deepEqual(requests, [["al:456", 1], ["al:456", 1]]);
  assert.deepEqual(started.map(o => [o.mediaId, o.season]), [["al:456", 1]]);
  assert.equal(state.playbackQueueCtx.current_season, 2);
  assert.equal(state.playbackQueueCtx.next_episode.episode, 2);
});

async function loadCore() {
  const host = new coreHost.CoreHost(ABI, { nowUnix: () => 1795984920, utcOffsetSecs: () => 0 });
  const wasm = ["../../web-shell/wasm/", "../../engine/zig-out/web/"].map(dir =>
    new URL(dir + "velvet_core.wasm", import.meta.url)).find(file => fs.existsSync(file));
  await host.loadFromBytes(fs.readFileSync(wasm), 0);
  return host;
}

test("Play on graduated Saved arrival resolves the followed episode and resumes its own bookmark", async () => {
  const id = "series:42";
  const item = { id, title: "Story", kind: "series", overview: "", saved: true };
  const unit = { season: 2, episode: 2 };
  const home = { rails: [
    { id: "continue-tv", section: "tv", title: "Continue Watching", card_style: "landscape",
      items: [{ ...item, progress: { ...bookmark, media_id: id, season: 1, episode: 5 } }] },
  ] };
  const savedFeed = {
    feed: "saved_tv", title: "Saved TV Shows", section: "tv", page: 1, has_more: false,
    items: [{ ...item, up_next: unit, progress: { ...bookmark, ...unit, media_id: id, position_secs: 315 } }],
  };
  const { state, brain, started, executeCommand } = shell();
  state.player.active = false;
  const host = state.core = await loadCore();
  const requests = [];
  const resolve = brain.resolveStreamsRaw, play = brain.playStream;
  brain.resolveStreamsRaw = req => { requests.push([req.media_id, req.season, req.episode]); return resolve(req); };
  brain.playStream = req => { requests.push([req.media_id, req.season, req.episode]); return play(req); };
  const profiles = { action: "profiles", ok: true, active_id: "household", profiles: [{ id: "household", name: "Everyone" }] };
  const radar = { action: "radar", ok: true, items: [{ media_id: id, mode: "season", season: 2, newly_ready: true }] };
  assert.equal(host.feed(ABI.FeedKind.history_action, JSON.stringify(profiles), 0), 0);
  assert.equal(host.feed(ABI.FeedKind.history_action, JSON.stringify(radar), 0), 0);
  assert.equal(host.feed(ABI.FeedKind.home, brain._indexMediaFromRaw(JSON.stringify(home)), 0), 0);
  host.tick(1 / 60);
  host.drainCommands();
  // Home landed on TV Shows. Open drawer -> Saved -> TV Shows tab.
  for (const key of ["left", "down", "down", "select", "right", "right"]) {
    host.dpad(ABI.DpadAction[key], false);
    host.tick(1 / 60);
  }
  const load = host.drainCommands().filter(c => c.cmd === "load_feed").at(-1);
  assert.equal(host.feed(ABI.FeedKind.feed, brain._indexMediaFromRaw(JSON.stringify(savedFeed)), load.gen * 2), 0);
  host.tick(1 / 60);
  host.drainCommands();
  for (const key of ["down", "play_pause", "select"]) {
    host.dpad(ABI.DpadAction[key], false);
    host.tick(1 / 60);
    if (key === "play_pause") {
      const { resume } = host.readSnapshot(1 << ABI.Region.overlays).overlays;
      assert.equal(resume.pos, 315);
    }
    for (const command of host.drainCommands()) {
      if (command.cmd === "play_media") executeCommand(command);
    }
  }
  await flush();
  const { tabs } = host.readSnapshot(1 << ABI.Region.browse).browse;
  assert.equal(tabs[host.u32("tab")].label, "TV Shows");
  assert.equal(tabs.at(-1).label, "Radar");
  assert.deepEqual(requests, [[id, 2, 2], [id, 2, 2]]);
  assert.deepEqual(started.map(o => [o.mediaId, o.season, o.episode, o.startSecs]), [[id, 2, 2, 315]]);
});

test("House Lights dims after 25 seconds through the idle scheduler", async () => {
  let callback, elapsed = 0;
  const { state, stepFrame } = shell({
    requestAnimationFrame(fn) { callback = () => fn(elapsed += 1000 / 60); return 1; },
    setTimeout(fn, delay) { callback = () => { elapsed += delay; fn(); }; return 1; },
  });
  const host = state.core = await loadCore();
  host.setPlaybackClock(true, true, 600, 3000);
  stepFrame(++elapsed);
  for (let i = 0; i < 2000 && !host.f32("house_veil"); i++) callback();
  assert.ok(host.f32("house_veil") > 0 && elapsed >= 25000 && elapsed < 26000, String(elapsed));
});

async function seriesInput() {
  const nodes = new Map();
  const node = () => ({
    children: [], style: {}, dataset: {}, hidden: true,
    appendChild(child) { child.parentElement = this; this.children.push(child); },
    addEventListener(type, fn) { this[type] = fn; },
  });
  const document = {
    ...node(), body: node(), createElement: node,
    getElementById(id) {
      if (!nodes.has(id)) nodes.set(id, node());
      return nodes.get(id);
    },
  };
  const { state, renderSeries, bindInput } = shell({ document, window: node() });
  const host = state.core = await loadCore();
  const { journeys, feeds, fixtures } = JSON.parse(read("../../engine/src/dpad_journeys.json"));
  const journey = journeys.find(j => j.name === "series-playback-rail");
  let gen = 0;
  for (const step of journey.steps) {
    if (step.key) host.dpad(ABI.DpadAction[step.key], false);
    else {
      const feed = feeds[fixtures[journey.fixture][step.feed || "initial"]];
      assert.equal(host.feed(ABI.FeedKind[feed.kind], JSON.stringify(feed.payload), feed.kind === "feed" ? gen * 2 : 0), 0);
    }
    host.tick(1 / 60);
    gen = host.drainCommands().filter(c => c.cmd === "load_feed").at(-1)?.gen ?? gen;
    if (step.feed === "series") break;
  }
  bindInput();
  const snapshot = () => host.readSnapshot(1 << ABI.Region.series).series;
  renderSeries(snapshot());
  const row = nodes.get("series-episodes").children[1];
  const chip = row.children.find(child => child.className === "ep-mark-chip");
  assert.equal(chip.textContent, "Mark watched");
  return { host, snapshot, row, chip, click: target => nodes.get("stage").click({ target }) };
}

test("direct chip click marks the pointed episode like Right + OK, while the row plays", async () => {
  for (const input of ["dpad", "chip", "row"]) {
    const { host, snapshot, row, chip, click } = await seriesInput();
    if (input === "dpad") {
      for (const key of ["down", "right", "select"]) host.dpad(ABI.DpadAction[key], false);
    } else click(input === "row" ? row : chip);
    host.tick(1 / 60);
    const actions = host.drainCommands().filter(c => c.cmd === "play_media" || c.cmd === "mark_watched");
    assert.deepEqual(actions.map(c => [c.cmd, c.episode]), [[input === "row" ? "play_media" : "mark_watched", 2]], input);
    assert.equal(snapshot().episode_idx, 1);
    assert.equal(snapshot().ep_focus, input === "row" ? "row" : "mark_episode");
  }
});

const episode = { type: "play_media", media_id: series, season: 1, episode: 2 };
const print = {
  ...top, info_hash: "a".repeat(40), filename: "Pack/S01E02.mkv", size_bytes: 999, debrid_provider: "fixture",
};
const remembered = { pin_id: 8, revision: 0 };
const seasonPlan = {
  work_id: 71, remembered, sources: [
    { index: 0, choice: "scoped-choice", line: "Remembered · Files E2–5 · Tracks unverified", remembered: true },
    { index: 1, line: "Coverage unknown" },
  ],
};
const pinHit = {
  pin: { ...remembered, work_id: 71, cut: "default", provider_id: "fixture", info_hash: print.info_hash },
  file: { file_path: print.filename, file_idx: 7, path_only: true, byte_length: 999, state: "verified" },
  unit: { unit_kind: "episode", season_num: 1, unit: 2 },
};

test("season picker shows focused evidence, forgets only the displayed revision via Hold OK", async () => {
  const { brain, state, executeCommand, handleWsEvent } = shell();
  const host = state.core = await loadCore();
  const calls = [];
  brain.requestRaw = async (path, req) => { calls.push([path, JSON.parse(req.body)]); return ""; };
  brain.resolveStreamsRaw = async () => JSON.stringify({ candidates: [print, manual], season_plan: seasonPlan });
  handleWsEvent(episode);
  await flush();
  const snapshot = () => host.readSnapshot(1 << ABI.Region.picker).picker;
  const picker = snapshot();
  assert.equal(picker.can_forget_print, true);
  assert.deepEqual(picker.candidates.map(c => c.season_line), seasonPlan.sources.map(c => c.line));
  assert.equal(JSON.stringify(picker).includes("scoped-choice"), false);
  host.dpad(ABI.DpadAction.down, false);
  assert.equal(snapshot().selected_idx, 1);
  host.dpad(ABI.DpadAction.long_select, false);
  const clear = host.drainCommands().find(c => c.cmd === "forget_print");
  assert.ok(clear?.resolve_id);
  executeCommand({ ...clear, resolve_id: clear.resolve_id + 1 });
  assert.equal(calls.length, 0);
  executeCommand(clear);
  executeCommand(clear);
  await flush();
  assert.deepEqual(calls, [["/api/v1/pins/71/clear", { cut: "default", expected: remembered }]]);
  assert.equal(snapshot(), null);
});

test("automatic and manual playback carry the same season offer and reject a changed binding", async () => {
  for (const manualChoice of [false, true]) {
    for (const valid of [false, true]) {
      const { brain, started, handleWsEvent } = shell();
      const plays = [], releases = [];
      brain.resolveStreamsRaw = async () => JSON.stringify({
        auto_play: print, candidates: [print, { ...top, id: "backup" }], season_plan: seasonPlan,
      });
      brain.playStream = async req => {
        plays.push(req);
        return { url: "fixture.mp4", lease_id: "provisional", playback_id: "0102", pin_playback_id: "01-02",
          pin_hit: valid ? pinHit : { ...pinHit, file: { ...pinHit.file, file_path: "Other/S01E02.mkv" } } };
      };
      brain.releaseStream = id => releases.push(id);
      handleWsEvent({ ...episode, stream_id: manualChoice ? print.id : null });
      await flush();
      assert.equal(plays.length, 1);
      assert.equal(plays[0].season_choice, "scoped-choice");
      assert.equal(plays[0].manual_choice, manualChoice ? true : undefined);
      assert.equal(plays[0].file_idx, undefined);
      assert.equal(started.length, valid ? 1 : 0);
      assert.deepEqual(releases, valid ? [] : ["provisional"]);
    }
  }
});

test("TV manual choices use the exact current row, even with duplicate supplier IDs", async () => {
  const { brain, state, started, handleWsEvent, executeCommand } = shell();
  const host = state.core = await loadCore();
  const calls = [];
  const second = { ...print, filename: "Other/S01E02.mkv", info_hash: "b".repeat(40) };
  brain.resolveStreamsRaw = async () => JSON.stringify({
    candidates: [second, print], auto_play: second, season_plan: { ...seasonPlan, sources: [
      { ...seasonPlan.sources[0], index: 1, pick_id: "season:bound" },
      { index: 0, choice: "other-choice", pick_id: "season:other" },
    ] },
  });
  brain.playStream = async req => {
    calls.push([req.stream_id, req.candidate.filename, req.season_choice]);
    return { url: "stream.mp4", playback_id: "0102", pin_playback_id: "01-02", pin_hit: pinHit };
  };
  for (const stream_id of ["season:expired", print.id]) {
    handleWsEvent({ ...episode, stream_id });
    await flush();
    assert.equal(started.length, 0);
    assert.equal(calls.length, 0);
  }
  host.dpad(ABI.DpadAction.down, false);
  host.dpad(ABI.DpadAction.select, false);
  const pick = host.drainCommands().find(c => c.cmd === "play_stream");
  assert.equal(pick?.stream_id, "season:bound");
  executeCommand(pick);
  await flush();
  handleWsEvent({ ...episode, stream_id: print.id, season_pick: "season:bound" });
  await flush();
  assert.equal(started.length, 2);
  assert.deepEqual(calls, Array(2).fill([print.id, print.filename, "scoped-choice"]));
});

test("a stale learning choice stops before an automatic Usenet grab", async () => {
  const { brain, state, started, handleWsEvent } = shell();
  const backup = { id: "aio:play:" + "b".repeat(32), provider: "aio", score: 100, cached: true };
  const attempts = [];
  brain.resolveStreamsRaw = async () => JSON.stringify({
    auto_play: print, candidates: [print, backup],
    season_plan: { work_id: 71, sources: [{ index: 0, choice: "learn:old", remembered: false }] },
  });
  brain.playStream = async req => {
    attempts.push([req.stream_id, req.season_choice]);
    throw { code: "PIN_CONFLICT" };
  };
  handleWsEvent(episode);
  await flush();
  assert.deepEqual(attempts, [[print.id, "learn:old"]]);
  assert.equal(state.fallbackQueue.length, 0);
  assert.equal(started.length, 0);
});

test("a failed pinned episode never spends another addon play", async () => {
  const backup = { id: "aio:play:other", provider: "aio", score: 100, cached: true };
  for (const code of ["PIN_CONFLICT", "PLAYBACK_EXPIRED", undefined]) {
    const { brain, state, started, handleWsEvent } = shell();
    const attempts = [];
    let stops = 0;
    state.player.stop = () => stops++;
    brain.resolveStreamsRaw = async () => JSON.stringify({
      auto_play: print, candidates: [print, backup], season_plan: seasonPlan,
    });
    brain.playStream = async req => {
      attempts.push([req.stream_id, req.season_choice]);
      throw { code };
    };
    handleWsEvent(episode);
    await flush();
    assert.deepEqual(attempts, [[print.id, "scoped-choice"]]);
    assert.equal(started.length, 0);
    assert.equal(stops, 0, "a healthy player survives a failed switch");
  }
});

test("a rate limit skips that addon and keeps the exact fallback, playhead and lease rules", async () => {
  const first = { id: "aio:play:first", provider: "aio", score: 200, cached: true };
  const next = { ...first, id: "aio:play:second" };
  const last = { ...first, id: "another:play:last", provider: "another" };
  const plan = { ...seasonPlan, sources: [{ ...seasonPlan.sources[0], index: 2 }] };
  for (const reply of ["expired", "wrong-file", "confirmed"]) {
    const { brain, state, started, handleWsEvent } = shell();
    const attempts = [], releases = [];
    let stops = 0;
    state.player.video = { error: { code: 2 } };
    state.player.stop = () => stops++;
    brain.resolveStreamsRaw = async () => JSON.stringify({
      auto_play: first, candidates: [first, next, print, last], season_plan: plan,
    });
    brain.releaseStream = id => releases.push(id);
    brain.playStream = async req => {
      attempts.push([req.stream_id, req.season_choice, req.start_secs]);
      if (req.stream_id === first.id) throw { code: "ADDON_RATE_LIMITED" };
      if (reply === "expired") throw { code: "PIN_CONFLICT" };
      return { url: "episode.mkv", lease_id: "provisional", playback_id: "0102", pin_playback_id: "01-02",
        pin_hit: reply === "confirmed" ? pinHit : { ...pinHit, file: { ...pinHit.file, byte_length: 1 } } };
    };
    handleWsEvent({ ...episode, start_secs: 56 });
    await flush();
    assert.deepEqual(attempts, [[first.id, undefined, 56], [print.id, "scoped-choice", 56]]);
    assert.deepEqual(releases, reply === "wrong-file" ? ["provisional"] : []);
    assert.equal(started.length, reply === "confirmed" ? 1 : 0);
    if (reply === "confirmed") {
      assert.equal(started[0].startSecs, 56);
      assert.equal(started[0].isFallback, true);
    } else {
      assert.equal(stops, 1, "clear the failed video when there is no playable backup");
    }
  }
});

test("a pinned stream rejected before the player takes its lease is released", async () => {
  const { brain, state, handleWsEvent } = shell();
  const attempts = [], releases = [];
  brain.resolveStreamsRaw = async () => JSON.stringify({
    auto_play: print, candidates: [print, { ...top, id: "aio:play:backup" }], season_plan: seasonPlan,
  });
  brain.playStream = async req => {
    attempts.push(req.stream_id);
    return { url: "invalid", lease_id: "unused", playback_id: "0102", pin_playback_id: "01-02", pin_hit: pinHit };
  };
  brain.releaseStream = id => releases.push(id);
  state.player.start = async () => { throw new Error("Invalid stream URL"); };
  handleWsEvent(episode);
  await flush();
  assert.deepEqual(attempts, [print.id]);
  assert.deepEqual(releases, ["unused"]);
});

test("only an unsolicited auto-play fallback explains a slow provider in the picker", async () => {
  for (const manualChoice of [false, true]) {
    const { brain, state, handleWsEvent } = shell();
    const host = state.core = await loadCore();
    brain.resolveStreamsRaw = async () => JSON.stringify({
      candidates: [manual], resolve_status: "degraded",
      degraded_providers: [{ provider: "premiumize", reason: "timeout" }],
    });
    handleWsEvent(manualChoice ? { ...movie, stream_id: "gone" } : movie);
    await flush();
    const picker = host.readSnapshot(1 << ABI.Region.picker).picker;
    assert.equal(picker.notice, manualChoice ? undefined : "Premiumize is slow. Some sources couldn’t be checked.");
  }
});

test("inline specials follow display order across gaps with canonical progress", async () => {
  const { state, brain, loadPlaybackQueueForEpisode, computeResumeSecs } = shell();
  const calls = [];
  brain.getSegments = async () => null;
  brain.requestRaw = async url => {
    calls.push(url);
    return JSON.stringify(url.includes("/season/") ? {
      media_id: series, season: 1953, episodes: [
        { season: 0, episode: 5, display_season: 1953, progress: bookmark },
        { season: 1953, episode: 5 },
      ],
    } : { active_season: 1950, seasons: [{ season_number: 1953 }, { season_number: 1950 }], ...seasonData(1950) });
  };
  loadPlaybackQueueForEpisode(series, 1950, 2, "first");
  await flush();
  assert.deepEqual(calls, ["/api/v1/series/77?inline_specials=1", "/api/v1/series/77/season/1953?inline_specials=1"]);
  const special = state.playbackQueueCtx.next_episode;
  assert.equal(special.season, 0);
  assert.equal(special.display_season, 1953);
  loadPlaybackQueueForEpisode(series, 0, 5, "second", null, special.display_season);
  await flush();
  assert.equal(state.playbackQueueCtx.current_season, 0);
  assert.equal(state.playbackQueueCtx.loaded_season, 1953);
  assert.equal(state.playbackQueueCtx.next_episode.season, 1953);
  assert.equal(computeResumeSecs(series, 0, 5, false).startSecs, bookmark.position_secs);
});

test("a special cannot replay itself on season rollover", async () => {
  const { state, brain, loadPlaybackQueueForEpisode } = shell();
  brain.getSegments = async () => null;
  brain.requestRaw = async url => JSON.stringify(url.includes("/season/") ? {
    media_id: series, season: 2, episodes: [{ season: 0, episode: 5 }, { season: 2, episode: 1 }],
  } : { media_id: series, active_season: 1, seasons: [{ season_number: 1 }, { season_number: 2 }],
    episodes: [{ season: 0, episode: 5 }] });
  loadPlaybackQueueForEpisode(series, 0, 5, "last", null, 1);
  await flush();
  assert.equal(state.playbackQueueCtx.next_episode.season, 2);
});

test("explicit Specials stops at the end while an unhinted Home resume recovers its host", async () => {
  const { state, brain, loadPlaybackQueueForEpisode } = shell();
  brain.getSegments = async () => null;
  const calls = [];
  brain.requestRaw = async url => {
    calls.push(url);
    return JSON.stringify(url.includes("/season/") ? {
      media_id: series, season: 0, episodes: [{ season: 0, episode: 5 }],
    } : { media_id: series, active_season: 2, seasons: [{ season_number: 0 }, { season_number: 2 }],
      episodes: [{ season: 0, episode: 5, display_season: 2 }, { season: 2, episode: 1 }] });
  };
  loadPlaybackQueueForEpisode(series, 0, 5, "last", null, 0);
  await flush();
  assert.equal(state.playbackQueueCtx.container_season, 0);
  assert.equal(state.playbackQueueCtx.next_episode, null);
  assert.equal(calls.length, 2);
  assert.match(calls[1], /\/season\/0\?inline_specials=1/);

  for (const hint of [undefined, null]) {
    loadPlaybackQueueForEpisode(series, 0, 5, "resume", null, hint);
    await flush();
    assert.equal(state.playbackQueueCtx.current_season, 0);
    assert.equal(state.playbackQueueCtx.container_season, 2);
    assert.equal(state.playbackQueueCtx.next_episode.season, 2);
  }
});
