// Velvet for web TVs — Path A2 Shell (Wasm32 Core + Retained 60fps Composited DOM).
// Strict ES5 / Chromium 68 safe; zero innerHTML on Brain/metadata strings.
// `state.zig` (compiled to velvet_core{_simd}.wasm) is the single source of truth for
// focus, navigation, springs, WallClock Ends-at, 3-column Settings, Source Picker,
// Resume Cue, OSD, Projectionist Rail, Episode Tray, Post-Episode Slate, and commands.
(function (root) {
  "use strict";

  var ABI = root.VELVET_ABI;
  var CoreHost = root.VelvetCoreHost && root.VelvetCoreHost.CoreHost;
  var BrainClient = root.VelvetBrain && root.VelvetBrain.BrainClient;
  var CaptionsEngine = root.VelvetCaptions && root.VelvetCaptions.CaptionsEngine;
  var StarfishPlayer = root.VelvetStarfishPlayer;
  var SourceRollback = root.VelvetSourceRollback;
  var NavSounds = root.VelvetNavSounds;
  // What differs between LG and Samsung: js/platform.js in client-tv/webos and client-tv/tizen.
  var Platform = root.VelvetPlatform;

  var FLAG_REDUCED_MOTION = 1;
  // Samsung's on-screen keyboard, whatever its key map says about the rest.
  var KEY_IME_DONE = 65376;
  var KEY_IME_CANCEL = 65385;
  var APP_VERSION = "0.2.0";

  var elCache = {};
  function $(id) {
    var el = elCache[id];
    if (!el) {
      el = document.getElementById(id);
      if (el) elCache[id] = el;
    }
    return el;
  }

  var TUNE = {
    backdropDebounceMs: 160,
    backdropFadeMs: 280,
    artPrefetchConcurrency: 2,
    posterRowsAhead: 2,
    posterRowsBehind: 1,
    searchDebounceMs: 280,
    settleEpsilonPx: 0.15
  };

  var WALL_TRACK_W = 1744;
  var LAMP_PAD = 4;

  var textMemo = {};
  var hiddenMemo = {};
  var transformMemo = {};
  var opacityMemo = {};

  function setText(id, text) {
    if (textMemo[id] !== text) {
      textMemo[id] = text;
      var el = $(id);
      if (el) el.textContent = text;
    }
  }

  function setHidden(id, hidden) {
    if (hiddenMemo[id] !== hidden) {
      hiddenMemo[id] = hidden;
      var el = $(id);
      if (el) el.hidden = hidden;
    }
  }

  function setTransform(id, value) {
    if (transformMemo[id] !== value) {
      transformMemo[id] = value;
      var el = $(id);
      if (el) el.style.transform = value;
    }
  }

  function setOpacity(id, value) {
    if (opacityMemo[id] !== value) {
      opacityMemo[id] = value;
      var el = $(id);
      if (el) el.style.opacity = value;
    }
  }

  function fmtTime(secs) {
    var s = Math.max(0, Math.floor(isFinite(secs) ? secs : 0));
    var h = Math.floor(s / 3600);
    var m = Math.floor((s % 3600) / 60);
    var r = s % 60;
    var mm = m < 10 && h > 0 ? "0" + m : String(m);
    var rr = r < 10 ? "0" + r : String(r);
    return h > 0 ? (h + ":" + mm + ":" + rr) : (m + ":" + rr);
  }

  function fmtTapDelta(secs) {
    if (!secs) return "";
    var sign = secs > 0 ? "+" : "-";
    var a = Math.abs(secs);
    if (a >= 60 && a % 60 === 0) return sign + (a / 60) + "m";
    if (a >= 60) return sign + Math.floor(a / 60) + "m " + (a % 60) + "s";
    return sign + a + "s";
  }

  function fmtPairCode(code) {
    var s = String(code || "").replace(/\s+/g, "");
    if (s.length === 6) return s.slice(0, 3) + " " + s.slice(3);
    if (s.length === 8) return s.slice(0, 4) + " " + s.slice(4);
    return s;
  }

  function clearEl(el) {
    while (el && el.firstChild) el.removeChild(el.firstChild);
  }

  function makeEl(tag, cls, text) {
    var el = document.createElement(tag);
    if (cls) el.className = cls;
    if (text != null) el.textContent = String(text);
    return el;
  }

  function drawQrCanvas(canvas, qrObj) {
    if (!canvas || !qrObj || !qrObj.size || !qrObj.bits) return false;
    var ctx = canvas.getContext && canvas.getContext("2d");
    if (!ctx) return false;
    var size = qrObj.size;
    var bits = qrObj.bits;
    var w = canvas.width;
    var h = canvas.height;
    ctx.fillStyle = "#f2efea";
    ctx.fillRect(0, 0, w, h);
    var quiet = 2;
    var total = size + quiet * 2;
    var cell = Math.floor(Math.min(w, h) / total);
    var offset = Math.floor((w - cell * total) / 2);
    ctx.fillStyle = "#0a0908";
    var idx = 0;
    for (var y = 0; y < size; y++) {
      for (var x = 0; x < size; x++) {
        var nibIdx = idx >> 2;
        var bitPos = 3 - (idx & 3);
        var hexVal = parseInt(bits.charAt(nibIdx) || "0", 16);
        if ((hexVal >> bitPos) & 1) {
          ctx.fillRect(offset + (x + quiet) * cell, offset + (y + quiet) * cell, cell, cell);
        }
        idx += 1;
      }
    }
    return true;
  }

  var state = {
    core: null,
    brain: null,
    captions: null,
    player: null,
    deviceProfile: null,
    hwMeta: null,
    rafId: 0,
    lastFrameMs: 0,
    lowRateTimer: 0,
    trailerGen: 0,
    snapshots: {},
    okHoldTimer: 0,
    okHoldFired: false,
    cursorVisible: false,
    lastMouseX: -1,
    lastMouseY: -1,
    hoverTimer: 0,
    lastWheelMs: 0,
    lastClickMs: 0,
    scrubRepeatCount: 0,
    toastTimer: 0,
    // TMDb id, or the `tt…` of a show only its IMDb id is known of.
    activeSeriesTmdb: 0,
    episodeRequest: null,
    hybridLibrary: false,
    discoveryRetry: 0,
    discoveryGen: 0,
    discoveryWarming: false,
    discoveryBusy: false, // a whole catalog is on its way
    discoveryRaw: "", // the catalog on screen, and what of it a retry compares
    discoveryShown: "",
    discoveryBase: "", // the same before the anime and wrestling catalogs were merged in
    libraryGen: 0,
    activeWorkId: 0,
    workSpines: Object.create(null),
    // The season of the franchise on screen, as Zig asked for it, with the episodes it lists.
    shownWork: null,
    // The `shownWork` that something has changed since it was read.
    staleShown: null,
    shownRefresh: 0,
    seriesGen: 0,
    feedGen: 0,
    facetsGen: 0,
    clipGens: { load_collection: 0, load_extras: 0 },
    playGen: 0,
    automaticGen: null,
    resolveSeq: 1,
    activeResolveGen: 0,
    activeRequestId: null,
    resolvedSources: null,
    fallbackQueue: [],
    fallbackRetried: Object.create(null),
    fallbackMeta: null,
    fallbackBestPos: 0,
    lanUp: null,
    recoveryHold: null,
    lastLaunchOpts: null,
    // The playGen of a title that is still resolving.
    startingGen: 0,
    rollback: new SourceRollback(),
    rollbackTimer: 0,
    // The playGen of a source switch still resolving over the video it would replace.
    pendingSwitch: 0,
    // Counts every switch and recovery this TV asks for. The Brain never lets an earlier one
    // take the title from a later one, in whatever order they arrive.
    switchSeq: 0,
    // A failed switch waiting for someone to watch before it goes back: { token, reason }.
    deferredRevert: null,
    code4RetriedKey: "",
    lastHomeRaw: "",
    homeLive: false, // the Brain sent `lastHomeRaw` in this session, not the cache
    radarHomeStale: false,
    wrestlingEnabled: false,
    brainSourceManual: false,
    lastWsStateMs: 0,
    wsStateTimer: 0,
    playbackQueueCtx: null,
    playbackSeasonGen: 0,
    connectionSeq: 0,
    profileSeq: 0,
    profileBusy: false,
    profileQueued: false,
    audienceKey: null,
    pendingAudience: null,
    pendingPlay: null,
    selectingViewer: null,
    profileRetry: 0,
    profileFailures: 0,
    profileConflictMs: 0,
    policyChanged: false,
    policyRev: null,
    radarSeq: 0,
    radarWriting: false,
    radarQueued: false,
    radarWrites: [],
    playbackPrefs: null,
    confirmedPrefs: null,
    prefsRev: -1,
    prefsWriting: null,
    prefsQueued: {},
    ephemeralPrefs: {},
    serverPrefKeys: {},
    _drawerKey: "",
    _drawerActiveKey: "",
    _browseTabKey: "",
    _tabsNeedFit: false,
    _placesNeedFit: false,
    _browseStripKey: "",
    _hintsKey: "",
    _searchResKey: "",
    _lastOsdCtrl: -1,
    _lastRailTabKey: "",
    _lastSettingsInspKey: "",
    _pairingPrefetched: false,
    // Retained wall
    gridCards: [],
    gridSigs: [],
    gridArt: [],
    seriesEpRows: [],
    trayEpRows: [],
    gridLandscape: false,
    focusCard: null,
    focusIdx: -1,
    focusScale: -1,
    focusScaleStr: "",
    lampPos: "",
    lampSize: "",
    scrollY: NaN,
    settingsRowEls: [],
    settingsOptEls: [],
    searchSeq: 0,
    searchTimer: 0,
    searchAbort: null,
    setupFocusIdx: 0
  };

  function showToast(msg, persist) {
    var el = $("toast");
    if (!el || !msg) return;
    el.textContent = String(msg);
    el.hidden = false;
    if (state.toastTimer) { clearTimeout(state.toastTimer); state.toastTimer = 0; }
    if (!persist) {
      state.toastTimer = setTimeout(function () { el.hidden = true; }, 3400);
    }
  }

  function hideToast() {
    var el = $("toast");
    if (state.toastTimer) { clearTimeout(state.toastTimer); state.toastTimer = 0; }
    if (el) el.hidden = true;
  }

  function requestFrame() {
    if (state.rafId) return;
    state.rafId = requestAnimationFrame(stepFrame);
  }

  function stepFrame(nowMs) {
    state.rafId = 0;
    // Wasm caps motion separately from elapsed time (up to 250 ms per tick).
    var dt = state.lastFrameMs ? Math.max(0.001, (nowMs - state.lastFrameMs) / 1000) : 0.016;
    state.lastFrameMs = nowMs;

    var status = state.core.tick(dt);
    if (status & 2) drainAndExecuteCommands();

    var navSound = state.core.pollNavSound();
    if (navSound > 0 && NavSounds) NavSounds.play(navSound);

    var dirty = state.core.dirtyRegionMask();
    if (dirty) {
      var patch = state.core.readSnapshot(dirty);
      if (patch) applySnapshots(patch);
    }
    applyFrameBlock((status & 1) === 0);

    if (status & 1) {
      requestFrame();
    } else if (status & 8) {
      if (!state.lowRateTimer) {
        state.lowRateTimer = setTimeout(function () {
          state.lowRateTimer = 0;
          requestFrame();
        }, 250 - 1000 / 60); // Leave one display frame for requestAnimationFrame.
      }
    }
  }

  // ---------------- Runtime Telemetry Sync into Zig Core ----------------
  function syncRuntimeToCore() {
    if (!state.core || !state.deviceProfile) return;
    var prof = state.deviceProfile;
    var meta = state.hwMeta || {};
    var codecs = [];
    if (prof.supports_hevc) codecs.push("HEVC");
    if (prof.supports_av1) codecs.push("AV1");
    if (prof.supports_hdr10) codecs.push("HDR10");
    if (Array.isArray(prof.audio_decode)) {
      if (prof.audio_decode.indexOf("eac3") >= 0) codecs.push("DD+");
      else if (prof.audio_decode.indexOf("ac3") >= 0) codecs.push("AC-3");
    }
    var payload = {
      brain_url: state.brain.baseUrl || "",
      brain_source: state.brainSourceManual ? "explicit" : "discovered",
      brain_reachable: !!state.brain.connected,
      brain_socket_open: !!state.brain.wsConnected,
      device_name: prof.name || Platform.info.fallbackProfile.name,
      device_model: meta.model || prof.model || Platform.info.fallbackProfile.name,
      device_id: prof.device_id || Platform.info.fallbackProfile.device_id,
      max_resolution: (prof.max_width || 1920) >= 3840 ? "4K UHD" : "1080p",
      codecs: codecs.join(" · ") || "H.264 · AAC",
      max_bitrate_mbps: prof.max_bitrate_mbps || 65,
      app_version: APP_VERSION,
      resolved_audio_output: meta.resolvedAudioOutput || prof.audio_output || "stereo_pcm"
    };
    state.core.feed(ABI.FeedKind.settings, JSON.stringify(payload), 0);
    requestFrame();
  }

  // ---------------- Outbound WebSocket `device_state` Telemetry ----------------
  function buildDeviceStatePayload(opts) {
    var profile = opts.deviceProfile || {};
    var p = opts.player || null;
    var active = !!(p && p.active);
    var v = p && p.video;
    var screen = active ? "player" : (opts.isSearch ? "search" : "browse");
    var nowPlaying = null;
    if (active) {
      nowPlaying = {
        media_id: p.mediaId || "",
        title: p.title || "",
        subtitle: null,
        position_secs: p.stalled ? p.stalled.pos : (v && isFinite(v.currentTime) ? v.currentTime : 0),
        duration_secs: p.stalled ? (p.stalled.duration || 0) : (v && isFinite(v.duration) ? v.duration : 0),
        paused: p.stalled ? !p.playWhenReady : (v ? !!v.paused : false),
        stream_badge: p.badge || ""
      };
      if (p.playbackId) nowPlaying.playback_id = p.playbackId;
      if (p.season != null) nowPlaying.season = p.season;
      if (p.season === 0 && opts.containerSeason != null && opts.containerSeason >= 0) nowPlaying.display_season = opts.containerSeason;
      if (p.episode != null) nowPlaying.episode = p.episode;
    }
    var payload = {
      type: "device_state",
      device_id: profile.device_id || Platform.info.fallbackProfile.device_id,
      device_name: profile.name || Platform.info.fallbackProfile.name,
      screen: screen,
      now_playing: nowPlaying
    };
    if (active && typeof p.getTelemetry === "function") {
      var rawTel = p.getTelemetry();
      if (rawTel) {
        payload.telemetry = {
          video_codec: rawTel.video_codec || null,
          audio_codec: rawTel.audio_codec || null,
          audio_output: profile.audio_output || null,
          width: rawTel.width > 0 ? rawTel.width : null,
          height: rawTel.height > 0 ? rawTel.height : null,
          dropped_frames: typeof rawTel.dropped_frames === "number" ? rawTel.dropped_frames : 0,
          last_error: null,
          updated_at: new Date().toISOString()
        };
      }
    }
    return payload;
  }

  function samePlaybackUnit(ev, player) {
    if (!player || !player.active) return false;
    function key(id) { return String(id || "").replace(/^(tv|anime):/, "series:"); }
    function byImdb(id) { return /^\w+:tt\d+$/.test(String(id || "")); }
    // A title goes by its IMDb id until its TMDb id is known. When the Brain
    // names this very play, one of each is the same title.
    var linked = !!player.playbackId &&
      (ev.prev_playback_id === player.playbackId || ev.playback_id === player.playbackId) &&
      byImdb(ev.media_id) !== byImdb(player.mediaId);
    return (!ev.media_id || linked || key(ev.media_id) === key(player.mediaId)) &&
      (ev.season == null || ev.season === player.season) &&
      (ev.episode == null || ev.episode === player.episode);
  }

  function shouldYieldPlayhead(ev, myDeviceId, player) {
    if (!ev || !player || !player.active) return false;
    if (ev.owner_device && myDeviceId && ev.owner_device === myDeviceId) return false;
    if (player.playbackId && ev.playback_id && ev.playback_id === player.playbackId) return false;
    if (player.playbackId) {
      if (ev.prev_playback_id) {
        if (ev.prev_playback_id !== player.playbackId) return false;
      } else if (ev.viewer_id) {
        return false;
      }
    }
    return samePlaybackUnit(ev, player);
  }

  function resolvePlaybackControlSeek(ev, currentSecs) {
    if (!ev || typeof ev.seek_secs !== "number" || !isFinite(ev.seek_secs)) return null;
    if (ev.relative === true) {
      var base = typeof currentSecs === "number" && isFinite(currentSecs) ? currentSecs : 0;
      return base + ev.seek_secs;
    }
    return ev.seek_secs;
  }

  // The work whose units a season lists. The Specials of a franchise belong to several, and any lists them.
  function seasonWorkId(season) {
    return (season && (season.work_id || season.listed_by)) || 0;
  }

  function resolvePlaybackSeasonTarget(cmd, playbackQueueCtx, workSpines) {
    if (!cmd) return null;
    var sn = cmd.season == null ? 1 : cmd.season;
    var mediaId = String(cmd.media_id || (playbackQueueCtx && playbackQueueCtx.series_id) || "");
    var tmdbId = cmd.tmdb_id ? Number(cmd.tmdb_id) : 0;
    if (!tmdbId && mediaId) {
      var m = /^(?:series|tv|anime):(\d+)$/.exec(mediaId);
      if (m) tmdbId = parseInt(m[1], 10);
      // A show without a TMDb id is asked for by the id it has.
      var other = /^(?:series|tv|anime):(tt\d+|lshow_[0-9a-f]{16})$/.exec(mediaId);
      if (other) return { kind: "tmdb", tmdbId: other[1], season: sn, mediaId: mediaId };
    }
    if (tmdbId > 0) {
      return { kind: "tmdb", tmdbId: tmdbId, season: sn, mediaId: mediaId };
    }
    var spineMap = workSpines && mediaId ? workSpines[mediaId] : null;
    var spineEntry = spineMap ? spineMap[sn] : null;
    var workId = cmd.work_id || seasonWorkId(spineEntry);
    var partName = (spineEntry && spineEntry.name) || null;
    if (!workId && playbackQueueCtx && Array.isArray(playbackQueueCtx.seasons)) {
      for (var i = 0; i < playbackQueueCtx.seasons.length; i++) {
        var s = playbackQueueCtx.seasons[i];
        if (s && s.season_number === sn && seasonWorkId(s) > 0) {
          workId = seasonWorkId(s);
          if (!partName && s.name) partName = s.name;
          break;
        }
      }
    }
    if (workId > 0) {
      return { kind: "work", workId: workId, season: sn, mediaId: mediaId, partName: partName };
    }
    return null;
  }

  function rememberWorkSpine(mediaId, rawAdapted, forPlayback) {
    if (!mediaId || !rawAdapted) return;
    try {
      var parsed = typeof rawAdapted === "string" ? JSON.parse(rawAdapted) : rawAdapted;
      if (!parsed || !Array.isArray(parsed.seasons)) return;
      var bySeason = Object.create(null);
      for (var i = 0; i < parsed.seasons.length; i++) {
        var s = parsed.seasons[i];
        if (s && seasonWorkId(s) > 0) {
          bySeason[s.season_number] = s;
        }
      }
      state.workSpines[mediaId] = bySeason;
      if (parsed.item && parsed.item.id && parsed.item.id !== mediaId) {
        state.workSpines[parsed.item.id] = bySeason;
      }
      if (!forPlayback && parsed.item && parsed.item.work_id > 0) {
        state.activeWorkId = parsed.item.work_id;
        // Zig goes on under the native id a legacy card turned out to have.
        var native = /^(?:al|work):/;
        state.shownWork = {
          mediaId: !native.test(mediaId) && native.test(parsed.item.id) ? parsed.item.id : mediaId,
          season: parsed.active_season,
          episodes: parsed.episodes
        };
      }
    } catch (_) {}
  }

  // The part of the franchise an episode belongs to. A special is in the list of the part that
  // shows it, and in the Specials list, where only its own work tells.
  function spinePart(cmd) {
    var spine = state.workSpines[cmd.media_id];
    if (cmd.season !== 0) return (spine && spine[cmd.season]) || null;
    if (cmd.display_season > 0 && spine && spine[cmd.display_season]) return spine[cmd.display_season];
    if (!spine || !(cmd.work_id > 0)) return null;
    for (var season in spine) if (spine[season].work_id === cmd.work_id) return spine[season];
    return { work_id: cmd.work_id, entity_kind: "cour" };
  }

  function partMediaId(part) {
    return part.media_id || "work:" + part.work_id;
  }

  // Zig navigates a franchise by display season. Brain resolves and records
  // each native part by its own media ID, with episode numbers local to season 1.
  function playbackPartId(cmd) {
    if (!cmd.season_is_spine && cmd.cmd !== "play_next_episode") return null;
    var part = spinePart(cmd);
    return part && partMediaId(part);
  }

  function wireUnit(mediaId, season, episode, partId) {
    var spine = partId && state.workSpines[mediaId];
    var part = spine && spine[season];
    var film = part && part.entity_kind === "movie";
    return { media_id: partId || mediaId, season: film ? undefined : (partId && season !== 0 ? 1 : season),
      episode: film ? undefined : episode };
  }

  function watchedUnit(cmd) {
    if (cmd.scope === "title" || !/^(?:al|work):/.test(cmd.media_id)) return cmd;
    var part = spinePart(cmd);
    if (!part) return cmd;
    var unit = wireUnit(cmd.media_id, cmd.season, cmd.episode, partMediaId(part));
    var film = part.entity_kind === "movie";
    return Object.assign({}, cmd, unit, { work_id: part.work_id, title: part.work_title || part.name || cmd.title,
      kind: film ? "movie" : "anime", scope: film ? "title" : cmd.scope });
  }

  function pushWsDeviceState() {
    if (!state.brain || !state.brain.wsConnected || !state.core) return;
    // Between two sources there is no position to report.
    if (state.player && state.player.detached) return;
    var isSearch = ABI && ABI.Section ? (state.core.u32("section") === ABI.Section.search) : false;
    var payload = buildDeviceStatePayload({
      deviceProfile: state.deviceProfile,
      player: state.player,
      containerSeason: state.playbackQueueCtx ? state.playbackQueueCtx.container_season : state.lastLaunchOpts && state.lastLaunchOpts.displaySeason,
      isSearch: isSearch
    });
    state.brain.sendWsEvent(payload);
    state.lastWsStateMs = Date.now();
  }

  function startWsStateHeartbeat() {
    if (state.wsStateTimer) clearInterval(state.wsStateTimer);
    state.wsStateTimer = setInterval(function () {
      if (!state.brain || !state.brain.wsConnected) return;
      var active = !!(state.player && state.player.active);
      var interval = active ? 1000 : 10000;
      if (Date.now() - state.lastWsStateMs >= interval) {
        pushWsDeviceState();
      }
    }, 1000);
  }

  // ---------------- Stream Resolve Helpers & Multi-Source Fallback ----------------
  function audioLanguage(prefs) {
    if (prefs.audio_lang === "original") return null;
    if (prefs.audio_lang !== "device_default") return prefs.audio_lang;
    var lang = root.navigator && root.navigator.language;
    var code = typeof lang === "string" && lang.toLowerCase().split(/[-_]/)[0];
    return /^[a-z]{2}$/.test(code) ? code : "en";
  }

  function streamResolveRequest(cmd, partId) {
    var prefs = state.playbackPrefs || loadLocalTvPrefs();
    var req = wireUnit(cmd.media_id, cmd.season, cmd.episode, partId);
    if (partId && req.season == null) req.kind = "movie";
    req.season_is_spine = !partId && !!cmd.season_is_spine;
    if (cmd.season === 0 && cmd.work_id > 0) req.work_id = cmd.work_id;
    var audio = audioLanguage(prefs);
    if (audio) req.preferred_audio_lang = audio;
    if (prefs.sub_lang && prefs.sub_lang !== "device_default") {
      req.preferred_subtitle_lang = prefs.sub_lang;
    }
    // Audio output is a hardware capability, not a sub/dub preference.
    // Leave audio_mode unset so the work's stored preference can apply.
    return req;
  }

  // Keep the work's effective choices with this resolve through manual picks
  // and automatic backups. Older Brains only return original_language.
  function playbackLanguages(res, meta) {
    var prefs = state.playbackPrefs || loadLocalTvPrefs();
    var audio = audioLanguage(prefs);
    var subtitle = prefs.sub_lang === "device_default" ? null : prefs.sub_lang;
    return {
      mode: res.audio_mode,
      original: res.original_language || (meta && meta.original_language),
      audio: res.preferred_audio_lang || (res.audio_mode === "sub" ? null : audio),
      subtitle: res.preferred_subtitle_lang || subtitle
    };
  }

  // An automatic pick can spend an indexer download. Apply the same rule to
  // the first pick and every backup. Manual picks stay available.
  function pickAutoPlayCandidates(res) {
    var cands = res && Array.isArray(res.candidates) ? res.candidates : [];
    var out = [];
    var seen = Object.create(null);
    function add(c) {
      if (!c || !c.id || seen[c.id]) return;
      if (c.cached !== true || !(c.score > 0) || c.veto || c.veto_line) return;
      seen[c.id] = true;
      out.push(c);
    }
    if (res) add(res.auto_play);
    if (!out.length) return out;
    // The Brain can narrow automatic retries for this viewer. Validate the
    // whole list before queuing anything and retain the original ranking.
    var allowed = null;
    if (Object.prototype.hasOwnProperty.call(res, "auto_fallback_indices")) {
      var indices = res.auto_fallback_indices;
      if (!Array.isArray(indices)) return out;
      allowed = Object.create(null);
      for (var j = 0; j < indices.length; j++) {
        var index = indices[j];
        if (!Number.isSafeInteger(index) || index < 0 || index >= cands.length) return out;
        allowed[index] = true;
      }
    }
    for (var i = 0; i < cands.length && out.length < 4; i++) {
      if (!allowed || allowed[i]) add(cands[i]);
    }
    return out;
  }

  // What a failed /api/v1/streams/play does to the rest of an automatic play's queue
  // (docs/AIOSTREAMS.md, section 2), keyed on each candidate's `provider`.
  // An expired link costs nothing to skip, and sources from other providers may still be good.
  var FALLBACK_SKIP_PROVIDER = {
    ADDON_RATE_LIMITED: true, ADDON_RETRY_PAUSED: true, ADDON_ACCOUNT: true, ADDON_BASE_URL_MISMATCH: true,
    PLAYBACK_EXPIRED: true
  };
  var FALLBACK_ONE_MORE = {
    ADDON_NOT_READY: true, ADDON_SOURCE_GONE: true, ADDON_STREAM_UNSUPPORTED: true, ADDON_P2P_REFUSED: true,
    ADDON_PLAYBACK_FAILED: true
  };
  var FALLBACK_STOP = { ADDON_PLAYBACK_BUSY: true, PIN_CONFLICT: true };

  function candidateProvider(cand) {
    var p = cand && typeof cand.provider === "string" ? cand.provider.trim() : "";
    return p || null;
  }

  // Returns the queue to keep after `failed` failed with `code`. `retried` maps providers that
  // already spent their one extra try in this play; it is updated in place. Codes outside the
  // table, and no code, keep today's order.
  function pruneFallbackQueue(code, failed, queue, retried, error) {
    var list = Array.isArray(queue) ? queue : [];
    if (error && error.skipProvider && code !== "SOURCE_UNCACHED") {
      var debrid = error.provider || (failed && failed.debrid_provider);
      if (debrid) return list.filter(function (c) { return c.debrid_provider !== debrid; });
    }
    var key = code && Object.prototype.hasOwnProperty.call(FALLBACK_STOP, code) ? "stop" :
      code && Object.prototype.hasOwnProperty.call(FALLBACK_SKIP_PROVIDER, code) ? "skip" :
      code && Object.prototype.hasOwnProperty.call(FALLBACK_ONE_MORE, code) ? "one" : "";
    if (key === "stop") return [];
    var provider = candidateProvider(failed);
    if (!key || !provider) return list;
    if (key === "one" && !retried[provider]) {
      retried[provider] = true;
      var kept = false;
      return list.filter(function (c) {
        if (candidateProvider(c) !== provider) return true;
        if (kept) return false;
        kept = true;
        return true;
      });
    }
    return list.filter(function (c) { return candidateProvider(c) !== provider; });
  }

  // The brain's own message and hint when it sent one.
  // A restricted profile asked for a title it may not open. Calm, no retry advice.
  function contentBlocked(err) {
    return !!err && err.status === 403 && err.code === "CONTENT_BLOCKED";
  }

  function blockedText(err) {
    return (err && err.serverMessage) || "Not available on this profile.";
  }

  // Returns true when the failure was a profile restriction and the toast is shown.
  function notifyBlocked(err) {
    if (!contentBlocked(err)) return false;
    showToast(blockedText(err));
    return true;
  }

  // The Brain has the show but no source that lists its episodes.
  function notifyNoEpisodes(err, showId) {
    if (err && err.code === "NO_EPISODE_LIST") {
      showToast(/^lshow_/.test(showId)
        ? "This show’s folder isn’t available right now."
        : "No episode list for this show. A TMDb key in Setup can add it.");
    }
  }

  function serviceName(id) {
    switch (id) {
      case "realdebrid": return "Real-Debrid";
      case "premiumize": return "Premiumize";
      case "torbox": return "TorBox";
      case "alldebrid": return "AllDebrid";
      default: return "A source service";
    }
  }

  function resolveNotice(res) {
    if (res.resolve_status === "brain_offline") return "Velvet Brain can’t reach the internet.";
    var issue = res.degraded_providers && res.degraded_providers[0];
    if (!issue) return "";
    var name = serviceName(issue.provider);
    switch (issue.reason) {
      case "expired": return name + " subscription has expired.";
      case "auth_failed": return name + " needs to be reconnected.";
      case "quota_exceeded": return name + " has reached its download limit.";
      case "unreachable": return name + " can’t be reached.";
      case "rate_limited": return name + " is limiting requests. Try again shortly.";
      case "timeout": case "slow": return name + " is slow. Try again shortly.";
      default: return name + " couldn’t check every source.";
    }
  }

  function formatPlayError(err) {
    if (err && err.code !== "TORBOX_MONTHLY_LIMIT" && err.provider && err.serverMessage) return serviceName(err.provider) + " · " + err.serverMessage;
    if (contentBlocked(err)) return blockedText(err);
    if (err && err.code === "BRAIN_NO_INTERNET") return "Velvet Brain has no internet. Check your router.";
    if (err && err.code === "SUPERSEDED") return "Playback moved to another device";
    if (err && err.serverMessage) return err.hint ? err.serverMessage + " " + err.hint : err.serverMessage;
    return "Could not start stream";
  }

  function isLocalCandidate(c) {
    var id = c && c.id ? String(c.id) : "";
    return id.indexOf("local:") === 0 || id.indexOf("adapter:") === 0;
  }

  function formatHoldTime(secs) {
    var total = Math.max(0, Math.floor(secs || 0));
    var h = Math.floor(total / 3600);
    var m = Math.floor((total % 3600) / 60);
    var s = total % 60;
    var pad = function (n) { return n < 10 ? "0" + n : String(n); };
    return h > 0 ? (h + ":" + pad(m) + ":" + pad(s)) : (m + ":" + pad(s));
  }

  function clearRecoveryHold() {
    var h = state.recoveryHold;
    if (!h) return;
    if (h.timer) clearTimeout(h.timer);
    state.recoveryHold = null;
  }

  // Changes whenever the player starts, detaches or stops a source: a late answer about one
  // source never acts on the next.
  function playerSession() {
    return state.player ? state.player.sessionGen : 0;
  }

  // A source picked by hand is still resolving over the video it would replace.
  function switchPending() {
    return !!state.pendingSwitch && state.pendingSwitch === state.playGen;
  }

  // The app is in front and playback was not paused.
  function watching() {
    return !document.hidden && !!state.player && !!state.player.playWhenReady;
  }

  // A hold lives as long as its source, and its trial if it is on one. Not as long as playGen:
  // opening Sources or picking over it must not strand it.
  function holdIsStale(hold) {
    return (!!hold.token && hold.token !== state.rollback.token) ||
      hold.session !== playerSession() || !state.brain || hold.viewer !== state.brain.viewer || !!(state.player && state.player.yielded);
  }

  function holdCopyForLayer(layer) {
    if (layer === "A") return "This TV is offline. Check its Wi-Fi or cable — we\u2019ll resume here.";
    if (layer === "B") return "Can\u2019t reach Velvet Brain. Check that it\u2019s awake — we\u2019ll resume here.";
    if (layer === "C") return "Velvet Brain has no internet. Check your router — we\u2019ll resume here.";
    return "Reconnecting\u2026";
  }

  function enterRecoveryHold(layer, info) {
    var currentLaunch = state.lastLaunchOpts;
    if (!currentLaunch) return false;
    var existing = state.recoveryHold;
    var sinceMs = (info && typeof info.sinceMs === "number")
      ? info.sinceMs
      : (existing ? existing.sinceMs : Date.now());
    if (existing && existing.timer) clearTimeout(existing.timer);
    var pos = (info && info.pos > 0) ? info.pos : (existing ? existing.pos : (currentLaunch.startSecs || 0));
    var playbackId = (info && info.playbackId) || (existing && existing.playbackId) || (state.player && state.player.playbackId) || "";
    var hold = {
      gen: state.playGen,
      token: state.rollback.active() ? state.rollback.token : 0,
      session: playerSession(),
      viewer: state.brain ? state.brain.viewer : null,
      layer: layer,
      launchOpts: currentLaunch,
      playbackId: playbackId,
      pos: pos,
      sinceMs: sinceMs,
      delayMs: existing ? Math.min(5000, Math.max(2000, existing.delayMs || 2000)) : 2000,
      checkGen: 0,
      probeInFlight: false,
      resuming: false,
      paused: existing ? existing.paused : !(state.player && state.player.playWhenReady),
      expired: false,
      timer: 0
    };
    state.recoveryHold = hold;
    state.rollback.suspend();
    if (Date.now() - hold.sinceMs >= 600000) {
      expireRecoveryHold(hold);
      return true;
    }
    if (hold.paused) {
      showToast("Paused — press Play to resume when reconnected.", true);
      return true;
    }
    showToast(holdCopyForLayer(layer), true);
    scheduleRecoveryCheck(hold);
    return true;
  }

  function expireRecoveryHold(hold) {
    if (!hold || state.recoveryHold !== hold) return;
    if (hold.timer) {
      clearTimeout(hold.timer);
      hold.timer = 0;
    }
    hold.expired = true;
    hold.paused = false;
    showToast("Press Play to pick up at " + formatHoldTime(hold.pos), true);
  }

  function scheduleRecoveryCheck(hold) {
    if (!hold || state.recoveryHold !== hold || hold.paused || hold.expired) return;
    if (hold.timer) clearTimeout(hold.timer);
    var elapsed = Date.now() - hold.sinceMs;
    if (elapsed >= 600000) {
      // 10-minute auto-resume cap: keep the hold so explicit Play can still resume it.
      expireRecoveryHold(hold);
      return;
    }
    hold.timer = setTimeout(function () {
      if (state.recoveryHold !== hold) return;
      runRecoveryCheck(hold);
    }, hold.delayMs);
    hold.delayMs = Math.min(5000, Math.floor(hold.delayMs * 1.5));
  }

  // A pick made over a hold outranks the check already on its way: whatever that one still
  // answers is void. The hold waits the pick out, then asks afresh if it is still here.
  function restartRecoveryCheck(hold) {
    hold.checkGen += 1;
    hold.probeInFlight = false;
    hold.resuming = false;
    scheduleRecoveryCheck(hold);
  }

  function runRecoveryCheck(hold) {
    if (!hold || state.recoveryHold !== hold || hold.probeInFlight || hold.resuming || hold.paused || hold.expired) return;
    // Nothing starts behind another app. Coming back runs this again.
    if (document.hidden) return;
    if (holdIsStale(hold)) {
      clearRecoveryHold();
      return;
    }
    if (Date.now() - hold.sinceMs >= 600000) {
      expireRecoveryHold(hold);
      return;
    }
    if (switchPending()) {
      // The pick decides what plays next. If it fails, the hold is still here.
      scheduleRecoveryCheck(hold);
      return;
    }
    if (state.lanUp === false) {
      hold.layer = "A";
      showToast(holdCopyForLayer("A"), true);
      scheduleRecoveryCheck(hold);
      return;
    }
    var checkGen = hold.checkGen;
    hold.probeInFlight = true;
    state.brain.probeHealth(state.brain.baseUrl, 2500, true).then(function (res) {
      if (checkGen !== hold.checkGen) return;
      hold.probeInFlight = false;
      if (state.recoveryHold !== hold || hold.resuming || hold.paused || hold.expired || document.hidden) return;
      if (holdIsStale(hold)) {
        clearRecoveryHold();
        return;
      }
      if (switchPending()) {
        scheduleRecoveryCheck(hold);
        return;
      }
      if (Date.now() - hold.sinceMs >= 600000) {
        expireRecoveryHold(hold);
        return;
      }
      var wanDown = !!(res && res.info && res.info.wan === "offline");
      var route = state.player ? state.player.streamRoute : "unknown";
      if (wanDown && route !== "local" && route !== "unknown") {
        if (revertOnOutage()) return;
        hold.layer = "C";
        showToast(holdCopyForLayer("C"), true);
        scheduleRecoveryCheck(hold);
        return;
      }
      // Connectivity restored: keep hold intact and single-flight (`hold.resuming`) until
      // launch settles so wake events cannot double-mint playback IDs and failed retries keep sinceMs.
      hold.resuming = true;
      var resumeOpts = {};
      var keys = Object.keys(hold.launchOpts);
      for (var i = 0; i < keys.length; i++) resumeOpts[keys[i]] = hold.launchOpts[keys[i]];
      resumeOpts.gen = hold.gen;
      resumeOpts.startSecs = hold.pos;
      resumeOpts.isFallback = true;
      resumeOpts.isRecovery = true;
      resumeOpts.sinceMs = hold.sinceMs;
      resumeOpts.recoveryHold = hold;
      resumeOpts.expectedPlaybackId = hold.playbackId || undefined;
      launchStreamCandidate(resumeOpts);
    }, function () {
      if (checkGen !== hold.checkGen) return;
      hold.probeInFlight = false;
      if (state.recoveryHold !== hold || hold.resuming || hold.paused || hold.expired) return;
      if (holdIsStale(hold)) {
        clearRecoveryHold();
        return;
      }
      hold.layer = state.lanUp === false ? "A" : "B";
      showToast(holdCopyForLayer(hold.layer), true);
      scheduleRecoveryCheck(hold);
    });
  }

  function diagnoseAndHandlePlaybackError(info) {
    var code = info && info.code ? info.code : 0;
    if (code === 1) return true; // aborted
    // Strictly never interrupt buffered playback if video still has playable buffer and no fatal error.
    if (info && info.bufferedAhead > 1.5 && state.player && state.player.video && !state.player.video.error) {
      return true;
    }
    if (code === 3) {
      // Confirmed decode error: report and fall back immediately.
      if (state.player) state.player.reportOutcome("decoder_error");
      return sourceFailed("decode") || tryNextFallback(info ? info.pos : 0);
    }
    // Back from another app to a link that lapsed: the same source, from a new link, once the
    // viewer wants it to play.
    if (info && info.expired) return enterRecoveryHold(state.lanUp === false ? "A" : "", info);
    // Code 2 (network) or code 4 (ambiguous load/src): diagnose TV/Brain/WAN first
    // before burning backups or poisoning decoder_fails.
    if (state.lanUp === false) {
      return enterRecoveryHold("A", info);
    }
    if (!state.brain || !state.brain.baseUrl) {
      return enterRecoveryHold("B", info);
    }
    var errGen = state.playGen;
    var errViewer = state.brain.viewer;
    var errSession = playerSession();
    // During a switch's trial the answer belongs to the trial: opening Sources bumps playGen,
    // and must not drop the new source's failure.
    var token = state.rollback.active() ? state.rollback.token : 0;
    function stale() {
      return (token ? token !== state.rollback.token : errGen !== state.playGen) ||
        errSession !== playerSession() || !state.brain || errViewer !== state.brain.viewer || !!(state.player && state.player.yielded);
    }
    state.rollback.suspend();
    showToast("Reconnecting\u2026", true);
    state.brain.probeHealth(state.brain.baseUrl, 2500, true).then(function (res) {
      if (stale()) return;
      var wanDown = !!(res && res.info && res.info.wan === "offline");
      var route = (info && info.streamRoute) || (state.player && state.player.streamRoute) || "unknown";
      if (wanDown && route !== "local" && route !== "unknown") {
        if (!revertOnOutage()) enterRecoveryHold("C", info);
        return;
      }
      if (token) {
        // Going back beats retrying. A code 4 nobody retried is not evidence about the decoder.
        if (state.player && code !== 4) state.player.reportOutcome("network_error");
        sourceFailed("start");
        return;
      }
      if (switchPending()) {
        // The old source died while the pick that replaces it resolves. A retry could land on
        // top of that pick, so it ends here.
        if (state.player && code !== 4) state.player.reportOutcome("network_error");
        settleFailedPlay(state.player, null);
        showToast("Starting stream…", true);
        return;
      }
      // Brain and WAN are healthy: genuine source failure (State D).
      // For code 4, retry the same candidate once before ever recording decoder_error.
      var candKey = errGen + ":" + (state.lastLaunchOpts
        ? ((state.lastLaunchOpts.candidate && state.lastLaunchOpts.candidate.id) || state.lastLaunchOpts.streamId || "")
        : "");
      if (code === 4 && state.lastLaunchOpts && state.code4RetriedKey !== candKey) {
        state.code4RetriedKey = candKey;
        var retryOpts = {};
        var ks = Object.keys(state.lastLaunchOpts);
        for (var i = 0; i < ks.length; i++) retryOpts[ks[i]] = state.lastLaunchOpts[ks[i]];
        retryOpts.gen = errGen;
        retryOpts.startSecs = info ? info.pos : 0;
        retryOpts.isFallback = true;
        retryOpts.isRecovery = true;
        retryOpts.expectedPlaybackId = (info && info.playbackId) || undefined;
        launchStreamCandidate(retryOpts);
        return;
      }
      if (state.player) {
        state.player.reportOutcome(code === 4 ? "decoder_error" : "network_error");
      }
      if (!tryNextFallback(info ? info.pos : 0)) {
        showToast(settleFailedPlay(state.player, null));
      }
    }, function () {
      if (stale()) return;
      enterRecoveryHold(state.lanUp === false ? "A" : "B", info);
    });
    return true;
  }

  function unitProgress(mediaId, season, episode) {
    var meta = state.brain ? state.brain.getIndexedMedia(mediaId) : null;
    var p = meta && meta.progress;
    if (season != null && episode != null) {
      var rows = meta && meta.episodes && meta.episodes[season];
      if (rows && rows[episode] !== undefined) p = rows[episode];
      else if (p && (p.season !== season || p.episode !== episode)) p = null;
    }
    return p;
  }

  function computeResumeSecs(mediaId, season, episode, startFromBeginning) {
    var p = unitProgress(mediaId, season, episode);
    var resumable = p && !p.watched && p.position_secs > 30 && (p.percent == null || p.percent < 98) ? p.position_secs : 0;
    return { startSecs: startFromBeginning ? 0 : resumable, hadBookmark: resumable > 0 };
  }

  function partBookmark(unit, res) {
    var brain = state.brain;
    if (brain.viewer && brain.viewer.id === "guest") return null;
    var remote = root.VelvetBrain.resumePart(res);
    if ((remote || (res && res.resume_from_start)) && !brain._pendingProgress[brain._progressTitle(unit.media_id)]) return remote;
    var p = unitProgress(unit.media_id, unit.season, unit.episode);
    var player = state.player;
    var local = p && !p.watched && player && player.partBookmark
      ? player.partBookmark(state.brain.viewer, unit.media_id, unit.season, unit.episode, p.position_secs) : null;
    return local || remote;
  }

  // A validated file seek also works before the ordinary 30-second resume threshold.
  function partStart(part, bookmarkSecs, saved, res) {
    if (saved) return part && saved.id === part.candidate.id ? saved.startSecs : 0;
    if (res && (res.resume_from_start || res.resume_part)) return 0;
    return part && part.number > 1 ? 0 : bookmarkSecs;
  }

  function samePart(a, b) {
    if ((a && a.number > 1) || (b && b.number > 1)) return a && b && a.candidate.id === b.candidate.id;
    return true;
  }

  function pauseRecoveryHold() {
    var hold = state.recoveryHold;
    if (!hold) return false;
    if (hold.timer) {
      clearTimeout(hold.timer);
      hold.timer = 0;
    }
    hold.paused = true;
    if (state.player) state.player.playWhenReady = false;
    showToast("Paused — press Play to resume when reconnected.", true);
    return true;
  }

  // A stalled source whose trial ended some other way (a cancelled pick, an Undo) has no loader
  // left to play. Opens it again where it was.
  function resumeStalled() {
    if (!enterRecoveryHold("B", { pos: state.player.position() }) || state.recoveryHold.paused) return;
    showToast("Reconnecting\u2026", true);
    runRecoveryCheck(state.recoveryHold);
  }

  function playOrReclaim(toggle) {
    if (state.deferredRevert) {
      if (toggle) state.player.togglePause();
      else state.player.play();
      settleDeferredRevert();
      return;
    }
    var hold = state.recoveryHold;
    if (hold) {
      if (toggle && !hold.paused && !hold.expired) {
        pauseRecoveryHold();
        return;
      }
      hold.sinceMs = Date.now();
      hold.expired = false;
      hold.paused = false;
      hold.delayMs = 2000;
      if (state.player) state.player.playWhenReady = true;
      showToast(holdCopyForLayer(hold.layer), true);
      runRecoveryCheck(hold);
      return;
    }
    var player = state.player;
    if (player.active && !player.yielded && player.stalled && !state.rollback.active() && !switchPending()) {
      player.play();
      resumeStalled();
      return;
    }
    if (!player.active || !player.yielded) {
      // Nothing starts behind another app. A toggle can still pause what plays, and a source
      // with no picture yet only notes what was asked.
      if (document.hidden && player.active && !player.stalled && !player.detached && player.video.paused) return;
      return toggle ? player.togglePause() : player.play();
    }
    if (player.viewer !== state.brain.viewer) return;
    // An explicit Play after Catch needs a new lease. Keep the old session
    // yielded while resolving so Back cannot overwrite the phone's position.
    var progress = unitProgress(player.mediaId, player.season, player.episode);
    var queue = state.playbackQueueCtx;
    executeCommand({ cmd: "play_media", media_id: player.mediaId, title: player.title,
      season: player.season, episode: player.episode,
      work_id: player.season === 0 ? player.workId ||
        (queue && queue.playback_id === player.playbackId && queue.current_work_id) || undefined : undefined,
      display_season: player.season === 0 && state.playbackQueueCtx ? state.playbackQueueCtx.container_season : undefined,
      start_secs: progress && !progress.watched && !(progress.percent >= 98) ? progress.position_secs : 0 });
  }

  // ---------------- Episodic Playback Queue (Up Next, Skip Intro/Recap, Episode Tray, Post-Episode) ----------------
  function fetchPlaybackSeason(brain, target) {
    var req = target.kind === "work"
      ? brain.getWorkSeasonRaw(target.workId, target.season, target.mediaId, target.partName)
      : brain.getSeasonRaw(target.tmdbId, target.season);
    return req.then(function (raw) {
      var data = JSON.parse(raw);
      if (data.season !== target.season || !Array.isArray(data.episodes)) throw new Error("Unexpected season");
      return data.episodes;
    });
  }

  // Which work the special that plays as `id` belongs to.
  function specialWorkId(ser, id) {
    var work = /^work:(\d+)$/.exec(id);
    if (work) return Number(work[1]);
    for (var i = 0; i < ser.seasons.length; i++) {
      if (ser.seasons[i].media_id === id) return ser.seasons[i].work_id;
    }
    return ser.item && ser.item.id === id ? ser.item.work_id : undefined;
  }

  // S00E01 is another episode than S01E01, and every work of a franchise can have its own.
  function isUnit(ep, season, episode, workId) {
    return ep.season === season && ep.episode === episode &&
      (season !== 0 || !workId || !ep.work_id || ep.work_id === workId);
  }

  function loadPlaybackQueueForEpisode(mediaId, season, episode, playbackId, partId, displaySeason) {
    var containerSeason;
    state.playbackQueueCtx = null;
    var m = /^(?:series|tv|anime):(\d+|tt\d+|lshow_[0-9a-f]{16})$/.exec(mediaId);
    var nativeWork = /^(?:al|work):\d+$/.test(mediaId);
    if ((!m && !nativeWork) || season == null || episode == null) return;
    var brain = state.brain;
    var gen = state.playGen;
    var request = ++state.playbackSeasonGen;
    var isAnime = nativeWork || mediaId.indexOf("anime:") === 0;
    var detail = nativeWork ? brain.getWorkRaw({ mediaId: mediaId }) : brain.getSeriesRaw(m[1]);
    detail.then(function (raw) {
      if (gen !== state.playGen || request !== state.playbackSeasonGen) return;
      var ser = JSON.parse(raw);
      if (nativeWork && !partId && season === 1 && Array.isArray(ser.seasons)) {
        // A handoff can name a sequel directly using its work-local season 1.
        for (var i = 0; i < ser.seasons.length; i++) {
          var part = ser.seasons[i];
          if (part.media_id === mediaId || (ser.item && part.work_id === ser.item.work_id)) {
            season = part.season_number;
            break;
          }
        }
      }
      containerSeason = season;
      if (season === 0) {
        if (displaySeason != null && displaySeason >= 0) containerSeason = displaySeason;
        else if (displaySeason == null && ser.active_season > 0 && Array.isArray(ser.episodes) &&
          ser.episodes.some(function (ep) { return ep.season === 0 && ep.episode === episode; })) {
          containerSeason = ser.active_season;
        }
      }
      var target = resolvePlaybackSeasonTarget({ media_id: mediaId, season: containerSeason }, ser);
      if (!target) return;
      var episodes = ser.active_season === containerSeason && Array.isArray(ser.episodes)
        ? ser.episodes : fetchPlaybackSeason(brain, target);
      return Promise.all([ser, episodes, brain.getSegments(mediaId, season, episode, target.workId)]);
    }).then(function (parts) {
      if (!parts || gen !== state.playGen || request !== state.playbackSeasonGen || !state.player || !state.player.active) return;
      var ser = parts[0];
      if (nativeWork) rememberWorkSpine(mediaId, ser, true);
      var eps = parts[1];
      var segResp = parts[2];
      var curWork = nativeWork && season === 0 && Array.isArray(ser.seasons) ? specialWorkId(ser, partId || mediaId) : undefined;
      var curEp = null;
      var nextEp = null;
      for (var i = 0; i < eps.length; i++) {
        if (curEp && isEpisodeAired(eps[i])) {
          nextEp = eps[i];
          break;
        }
        if (isUnit(eps[i], season, episode, curWork)) curEp = eps[i];
      }
      if (!nativeWork && containerSeason > 0 && curEp && !nextEp && Array.isArray(ser.seasons)) {
        var following = ser.seasons.filter(function (s) {
          return s.season_number > containerSeason && s.episode_count !== 0 && isEpisodeAired(s);
        }).sort(function (a, b) { return a.season_number - b.season_number; })[0];
        if (following) {
          var nextTarget = resolvePlaybackSeasonTarget({ media_id: mediaId, season: following.season_number }, ser);
          return fetchPlaybackSeason(brain, nextTarget).then(function (rows) {
            for (var j = 0; j < rows.length; j++) {
              if (rows[j].season === season && rows[j].episode === episode) continue;
              if (isEpisodeAired(rows[j])) { nextEp = rows[j]; break; }
            }
          }, function () { /* Keep the current tray if the next season is offline. */ }).then(publish);
        }
      }
      publish();

      function publish() {
        if (gen !== state.playGen || request !== state.playbackSeasonGen || !state.player || !state.player.active) return;
        var segs = (segResp && Array.isArray(segResp.segments)) ? segResp.segments : [];
        var payload = {
          active: true,
          series_id: mediaId,
          show_title: (ser.item && ser.item.title) || state.player.title || "",
          is_anime: isAnime,
          current_season: season,
          current_episode: episode,
          current_work_id: curWork,
          episode_title: (curEp && curEp.title) || root.VelvetBrain.unitName(season, episode),
          credits_window_secs: 45,
          credits_exact: false,
          // An earlier part's end is not the episode's.
          suppress_up_next: !!(state.player.part && state.player.part.next),
          buffering: !!state.player.buffering,
          ended: false,
          segments: segs,
          segments_settled: true,
          seekable: true,
          playback_id: playbackId || "",
          current_still_path: (curEp && curEp.still_path) || null,
          backdrop_path: (ser.item && ser.item.backdrop_path) || null,
          seasons: Array.isArray(ser.seasons) ? ser.seasons : [],
          loaded_season: containerSeason,
          container_season: containerSeason,
          episodes: eps,
          next_episode: nextEp ? {
            season: nextEp.season,
            display_season: containerSeason === 0 ? 0 : nextEp.display_season,
            work_id: nextEp.work_id,
            episode: nextEp.episode,
            title: nextEp.title || root.VelvetBrain.unitName(nextEp.season, nextEp.episode),
            overview: nextEp.overview || "",
            still_path: nextEp.still_path || null,
            runtime_mins: nextEp.runtime_mins || null,
            air_date: nextEp.air_date || null,
            watched: !!(nextEp.progress && (nextEp.progress.watched || nextEp.progress.percent >= 98))
          } : null
        };
        state.playbackQueueCtx = payload;
        state.core.feed(ABI.FeedKind.playback_queue, JSON.stringify(payload), 0);
        requestFrame();
      }
    }).catch(function () { /* Queue metadata is optional during playback. */ });
  }

  function updatePlaybackQueueFlag(patch) {
    if (!state.playbackQueueCtx || !state.core) return;
    for (var k in patch) {
      if (Object.prototype.hasOwnProperty.call(patch, k)) {
        state.playbackQueueCtx[k] = patch[k];
      }
    }
    state.core.feed(ABI.FeedKind.playback_queue, JSON.stringify(state.playbackQueueCtx), 0);
    requestFrame();
  }

  // `S02E05` at the front of a title is the number of a file the Brain could not match. Its unit,
  // like any from 60000 up, is only the Brain's handle on it.
  function titleNumber(title) {
    var own = /^S\d+E\d+(?= |$)/.exec(title || "");
    return own && own[0];
  }

  function unitBadge(season, episode, title) {
    if (season === 0) return "SP" + episode % 10000;
    return episode >= 60000 || titleNumber(title) ? "" : "E" + episode;
  }

  function episodeTag(season, episode, title) {
    if (season === 0) return "Special · E" + episode % 10000;
    return titleNumber(title) || (episode >= 60000 ? "Episode" : "S" + season + " · E" + episode);
  }

  function isEpisodeAired(ep, todayIso) {
    var raw = ep && typeof ep.air_date === "string" ? ep.air_date.trim() : "";
    if (!raw) return true;
    var today = todayIso || new Date().toISOString().slice(0, 10);
    return raw.slice(0, 10) <= today;
  }

  function applyWatchedChangedToPlaybackQueue(ev, todayIso) {
    var q = state.playbackQueueCtx;
    if (!q || !state.core || !ev || typeof ev.watched !== "boolean" || !ev.media_id) return false;
    var brain = state.brain;
    var rawIncoming = String(ev.media_id);
    var incomingTitle = brain._progressTitle(rawIncoming);
    var queueTitle = brain._progressTitle(q.series_id);
    var isNativeWork = /^(?:al|work):/i.test(String(q.series_id || ""));
    var workSeason = null;
    var mediaSeason = null;
    var matchedFilmSeason = null;
    if (Array.isArray(q.seasons)) {
      for (var si = 0; si < q.seasons.length; si++) {
        var s = q.seasons[si];
        if (!s) continue;
        var matchesWork = ev.work_id > 0 && s.work_id === ev.work_id;
        var matchesMedia = !!(s.media_id && String(s.media_id) === rawIncoming);
        var matchesNormalized = !!(s.media_id && brain._progressTitle(s.media_id) === incomingTitle);
        if (matchesWork) workSeason = s.season_number;
        if (matchesNormalized) mediaSeason = s.season_number;
        if (isNativeWork && s.entity_kind === "movie" && (matchesWork || matchesMedia)) {
          matchedFilmSeason = s.season_number;
        }
      }
    }

    var host = workSeason != null ? workSeason : mediaSeason;
    var special = isNativeWork && ev.season === 0;
    var hostWork = ev.work_id;
    for (var hi = 0; special && !(hostWork > 0) && hi < q.seasons.length; hi++) {
      if (q.seasons[hi].season_number === host) hostWork = q.seasons[hi].work_id;
    }
    if (special && host == null && !(hostWork > 0)) return false;
    var targetSeason;
    var scope;
    var targetEpisode = ev.episode;
    if (matchedFilmSeason != null && (ev.scope === "title" || !ev.scope || ev.kind === "movie")) {
      // Single-film part inside an anime franchise spine: map strictly to unit 1 of its season.
      targetSeason = matchedFilmSeason;
      scope = "episode";
      targetEpisode = 1;
    } else {
      if (ev.scope === "title" || ev.kind === "movie" || /^movie:/i.test(rawIncoming)) return false;
      // The host of a special need not be a part this viewer sees.
      if (incomingTitle !== queueTitle && workSeason == null && mediaSeason == null && !(special && ev.work_id > 0)) return false;
      targetSeason = special || host == null ? ev.season : host;
      scope = ev.scope || (targetEpisode != null ? "episode" : (targetSeason != null ? "season" : null));
      if (scope !== "episode" && scope !== "season") return false;
    }
    var changed = false;

    function matchesUnit(seasonNum, epNum, bucket, work) {
      if (special && (work > 0 && hostWork > 0 ? work !== hostWork : host !== bucket)) return false;
      if (targetSeason == null || seasonNum !== targetSeason) return false;
      if (scope === "season") return true;
      return targetEpisode != null && epNum === targetEpisode;
    }

    var nextEpRow = null;
    if (Array.isArray(q.episodes)) {
      for (var ei = 0; ei < q.episodes.length; ei++) {
        var ep = q.episodes[ei];
        if (!ep) continue;
        var epSeason = ep.season != null ? ep.season : q.loaded_season;
        if (q.next_episode && isUnit(ep, q.next_episode.season, q.next_episode.episode, q.next_episode.work_id)) {
          nextEpRow = ep;
        }
        if (!matchesUnit(epSeason, ep.episode, q.loaded_season, ep.work_id)) continue;
        if (scope === "season" && ev.watched && !isEpisodeAired(ep, todayIso)) continue;
        var wasWatched = !!(ep.progress && (ep.progress.watched || ep.progress.percent >= 98));
        if (ev.watched) {
          if (!wasWatched) {
            ep.progress = Object.assign({}, ep.progress || {}, { watched: true, percent: 100 });
            changed = true;
          }
        } else if (wasWatched) {
          ep.progress = null;
          changed = true;
        }
      }
    }
    if (q.next_episode && matchesUnit(q.next_episode.season, q.next_episode.episode, q.next_episode.display_season == null ? q.container_season : q.next_episode.display_season,
        q.next_episode.work_id)) {
      var nextAired = scope !== "season" || !ev.watched ||
        (isEpisodeAired(q.next_episode, todayIso) && (!nextEpRow || isEpisodeAired(nextEpRow, todayIso)));
      if (nextAired && !!q.next_episode.watched !== ev.watched) {
        q.next_episode.watched = ev.watched;
        changed = true;
      }
    }
    if (changed) {
      state.core.feed(ABI.FeedKind.playback_queue, JSON.stringify(q), 0);
      requestFrame();
    }
    return changed;
  }

  // ---------------- Detail Trailer Preview ----------------
  function stopDetailTrailer() {
    state.trailerGen += 1;
    var vid = $("detail-trailer-video");
    if (!vid) return;
    try {
      vid.pause();
      vid.removeAttribute("src");
      vid.load();
    } catch (_) {}
    vid.hidden = true;
    setHidden("detail-trailer-caption", true);
  }

  function startDetailTrailer(cmd) {
    var vid = $("detail-trailer-video");
    if (!vid || !state.brain || !state.brain.connected) return;
    var mediaId = cmd.media_id || "";
    var m = /^(movie|series|tv|anime):(\d+)$/.exec(String(mediaId));
    if (!m) return;
    var muted = cmd.muted !== false;
    var brain = state.brain;
    var gen = ++state.trailerGen;
    brain.getTrailer(m[1], m[2]).then(brain.forViewer(function (info) {
      // Samsung cannot run this <video> next to AVPlay, and nothing starts behind another app.
      if (gen !== state.trailerGen || (state.player && state.player.active) || document.hidden) return;
      if (!info || !info.stream_url || !root.VelvetBrain.isSafeHttpUrl(info.stream_url)) return;
      if (state.core.u32("screen_mode") !== ABI.ScreenMode.detail) return;
      vid.muted = muted;
      vid.src = info.stream_url;
      vid.hidden = false;
      setText("detail-trailer-caption", muted ? "Official trailer · Muted" : "Official trailer");
      setHidden("detail-trailer-caption", false);
      var p = vid.play();
      if (p && p.catch) p.catch(brain.forViewer(stopDetailTrailer));
    }));
  }

  function historyAction(payload) {
    state.core.feed(ABI.FeedKind.history_action, JSON.stringify(payload), 0);
    requestFrame();
  }

  function changeHistory(cmd) {
    var brain = state.brain;
    var reply = { action: cmd.cmd, ok: false, media_id: cmd.media_id || "" };
    var writable = brain.connected && brain.viewer.id !== "guest";
    var request;
    if (cmd.cmd === "set_saved") {
      if (!cmd.media_id || typeof cmd.saved !== "boolean") return;
      reply.saved = cmd.saved;
      if (writable) request = brain.setSaved(cmd.media_id, cmd.kind, cmd.title, cmd.saved, cmd.work_id);
    } else if (cmd.cmd === "mark_watched") {
      if (!cmd.media_id) return;
      reply.season = cmd.season;
      reply.episode = cmd.episode;
      reply.watched = !!cmd.watched;
      reply.scope = cmd.episode != null ? "episode" : (cmd.season != null ? "season" : "title");
      // Two works of a franchise can each have an S00E01 in flight.
      reply.work_id = cmd.work_id;
      if (writable) request = brain.markWatched(watchedUnit(cmd));
    } else if (cmd.cmd === "remove_history") {
      if (!cmd.media_id) return;
      reply.action = "remove";
      if (writable) request = brain.removeHistory(cmd.media_id);
    } else {
      if (!cmd.removal_id) return;
      reply.action = "restore";
      reply.removal_id = cmd.removal_id;
      if (writable) request = brain.restoreHistory(cmd.removal_id);
    }
    if (!request) return historyAction(reply);
    return request.then(brain.forViewer(function (res) {
      if (res && res.ok === false) return historyAction(reply);
      reply.ok = true;
      if (reply.action === "remove") {
        reply.removal_id = (res && res.removal_id) || "";
        reply.removed_rows = (res && res.removed_rows) || 0;
      } else if (reply.action === "restore") {
        reply.media_id = reply.media_id || (res && res.media_id) || "";
        reply.restored_rows = (res && res.restored_rows) || 0;
        reply.latest_progress = (res && res.latest_progress) || null;
      }
      if (cmd.cmd === "set_saved") invalidateSaved();
      else brain.clearResponseCache();
      historyAction(reply);
      syncRadar();
    }), brain.forViewer(function () { historyAction(reply); }));
  }

  function persistentViewer(id) {
    return id === "household" || /^profile:.+/.test(id);
  }

  function invalidateSaved() {
    state.brain.invalidateSaved();
    state.lastHomeRaw = "";
    state.radarHomeStale = true;
  }

  function radarText(value, limit) {
    if (typeof value !== "string" || value.length > limit) return false;
    try { return encodeURIComponent(value).replace(/%../g, "x").length <= limit; }
    catch (_) { return false; }
  }

  // A read started before a write cannot undo the write. Coalesce refreshes
  // arriving during a mutation, but always send its acknowledgement first.
  function syncRadar(cmd) {
    var brain = state.brain;
    var id = brain.viewer.id;
    if (!brain.connected || !persistentViewer(id)) {
      if (cmd) historyAction({ action: "radar", ok: false, media_id: cmd.media_id, mode: cmd.mode, season: cmd.season });
      return;
    }
    if (state.radarWriting) {
      state.radarQueued = true;
      // Back closes the sheet before the previous write has necessarily
      // committed. Serialize intent on the wire, then reconcile once.
      if (cmd) return new Promise(function (resolve) {
        state.radarWrites.push({ cmd: cmd, resolve: resolve });
      });
      return;
    }
    var seq = ++state.radarSeq;
    state.radarWriting = !!cmd;
    function finish(data) {
      if (seq !== state.radarSeq) return;
      state.radarWriting = false;
      var items = Array.isArray(data) ? data : data && data.items;
      var reply = { action: "radar", ok: Array.isArray(items) && data.ok !== false && items.every(function (item) {
        return item && typeof item.media_id === "string" && typeof item.mode === "string";
      }) };
      if (reply.ok) {
        if (radarText(data.outcome, 32)) reply.outcome = data.outcome;
        var coverage = data.coverage;
        if (coverage && radarText(coverage.tier, 16) && radarText(coverage.summary, 160)) {
          reply.coverage = { tier: coverage.tier, summary: coverage.summary };
        }
        reply.items = items.map(function (item) {
          var row = { media_id: item.media_id, mode: item.mode, summary: item.summary, newly_ready: !!item.newly_ready };
          if (typeof item.newly_found === "boolean") row.newly_found = item.newly_found;
          if (typeof item.arrived === "boolean") row.arrived = item.arrived;
          if (item.season != null) row.season = item.season;
          if (item.episode != null) row.episode = item.episode;
          if (typeof item.state === "string") row.state = item.state;
          if (typeof item.confidence === "string") row.confidence = item.confidence;
          if (typeof item.found === "number") row.found = item.found;
          if (typeof item.total === "number") row.total = item.total;
          if (typeof item.revision === "string") row.revision = item.revision;
          return row;
        });
      }
      if (cmd) {
        reply.media_id = cmd.media_id;
        reply.mode = cmd.mode;
        if (cmd.season != null) reply.season = cmd.season;
        if (reply.ok) invalidateSaved();
        else state.radarQueued = true;
      }
      var repeated = cmd && state.radarWrites.some(function (write) {
        return write.cmd.media_id === cmd.media_id
          && write.cmd.mode === cmd.mode
          && write.cmd.season === cmd.season
          && write.cmd.milestone === cmd.milestone;
      });
      if (!repeated && (cmd || reply.ok)) historyAction(reply);
      if (state.radarWrites.length) {
        var next = state.radarWrites.shift();
        Promise.resolve(syncRadar(next.cmd)).then(next.resolve, next.resolve);
      } else if (state.radarQueued) {
        state.radarQueued = false;
        syncRadar();
      }
    }
    var request = cmd ? brain.setRadar(cmd) : brain.getRadar();
    return request.then(brain.forViewer(finish), brain.forViewer(function () { finish(null); }));
  }

  // A Radar event can arrive over Search results, a choice sheet, or live
  // playback. Refresh the rails only when the browse wall can accept them.
  function canUpdateRadarHome() {
    var core = state.core;
    var zone = core.u32("focus_zone");
    return !(state.player && state.player.active) && core.u32("screen_mode") === ABI.ScreenMode.browse &&
      core.u32("section") !== ABI.Section.search &&
      (zone === ABI.FocusZone.content_grid || zone === ABI.FocusZone.top_tabs || zone === ABI.FocusZone.category_strip);
  }

  function refreshRadarHome() {
    if (state.radarHomeStale && state.brain.connected && canUpdateRadarHome()) {
      loadHome(true).catch(function () {});
    }
  }

  // The engine opens on a section from a saved Home, then settles it on the first live one.
  function feedHome(raw) {
    state.core.feed(ABI.FeedKind.home, raw, state.homeLive ? 0 : 1);
  }

  function loadHome(radarOnly) {
    var brain = state.brain;
    state.radarHomeStale = false;
    if (!radarOnly) syncRadar();
    return brain.getHomeRaw().then(brain.forViewer(function (raw) {
      if (!raw) return; // Superseded by a newer Home request.
      if (radarOnly && !canUpdateRadarHome()) {
        state.radarHomeStale = true;
        return;
      }
      state.lastHomeRaw = raw;
      state.homeLive = true;
      if (Date.now() - state.profileConflictMs >= 10000) state.profileFailures = 0;
      feedHome(raw);
      requestFrame();
    }));
  }

  function cancelPlayback() {
    cancelRollback();
    clearRecoveryHold();
    state.playGen += 1;
    state.playbackSeasonGen += 1;
    beginStreamResolve(state, null);
    state.fallbackQueue = [];
    state.fallbackMeta = null;
    state.lastLaunchOpts = null;
    state.fallbackRetried = Object.create(null);
    state.fallbackBestPos = 0;
    state.playbackQueueCtx = null;
    if (state.player && state.player.active) state.player.stop(false);
    hideToast();
  }

  function clearViewer() {
    clearServices();
    cancelPlayback();
    stopDetailTrailer();
    cancelSearch();
    cancelPendingOkHold();
    cancelDiscoveryRetry();
    state.discoveryWarming = false;
    state.discoveryRaw = state.discoveryShown = state.discoveryBase = "";
    if (state.hoverTimer) { clearTimeout(state.hoverTimer); state.hoverTimer = 0; }
    if (state.searchTimer) { clearTimeout(state.searchTimer); state.searchTimer = 0; }
    var input = $("search-input");
    if (input) {
      input.value = "";
      if (document.activeElement === input) input.blur();
    }
    state.seriesGen += 1;
    state.activeSeriesTmdb = state.activeWorkId = 0;
    state.shownWork = state.staleShown = null;
    state.episodeRequest = null;
    state.hybridLibrary = false;
    state.brain.ownedOnly = false;
    state.workSpines = Object.create(null);
    state.lastHomeRaw = "";
    state.homeLive = false;
    state.radarHomeStale = false;
    state.policyRev = null;
    state.playbackPrefs = null;
    state.confirmedPrefs = state.prefsWriting = null;
    state.prefsRev = -1;
    state.prefsQueued = {};
    state.ephemeralPrefs = {};
    state.serverPrefKeys = {};
    state.snapshots = {};
    state._pairingPrefetched = false;
    // A null region can mean "off-screen" to the normal retained renderers.
    // Erase visible titles now, even if Home is slow or the new Brain is offline.
    if (state.gridCards.length) renderGrid({ items: [] });
    if (heroMetaSlots) renderHero({});
    art.bdWant = null;
    art.bdGen += 1;
    if (art.bdSlots) commitBackdrop("", art.bdGen);
    art.seen = {};
    art.seenCount = 0;
    state.focusCard = null;
    setHidden("wall-focus-lamp", true);
    clearEl($("search-grid"));
    clearEl($("series-episodes"));
    state.seriesEpRows = [];
    setZoneFocus("series-episodes", null);
    // Home videos and extras are this viewer's alone.
    ["detail-extras", "series-extras", "collection-list"].forEach(function (id) { renderClips(id, [], 0); });
    setText("collection-title", "");
    setText("collection-meta", "");
    setText("collection-status", "");
    clearTrayRows();
    // The filter menu lists what this viewer alone tagged and may see.
    setHidden("modal-library-filter", true);
    clearEl($("library-filter-rows"));
    state._searchResKey = state._hintsKey = state._filterRowsKey = "";
    state.radarSeq += 1;
    state.radarWriting = state.radarQueued = false;
    while (state.radarWrites.length) state.radarWrites.shift().resolve();
  }

  // ---------------- Command Executor (Complete Zig Command Parity) ----------------
  function drainAndExecuteCommands() {
    var cmds = state.core.drainCommands();
    for (var i = 0; i < cmds.length; i++) {
      executeCommand(cmds[i]);
    }
  }

  function playbackViewerMatches(cmd, viewer) {
    // Old remotes omit the field. An explicit empty, null or encoded ID
    // must never make a delayed Resume apply to whoever is watching now.
    if (!Object.prototype.hasOwnProperty.call(cmd, "viewer_id")) return true;
    var id = cmd.viewer_id;
    return id === (viewer.id || "household") && !!root.VelvetBrain.profileHeader(id) &&
      (persistentViewer(id) || id === "guest" || /^viewer:.+/.test(id));
  }

  function executeCommand(cmd) {
    if (!cmd || !cmd.cmd) return;
    if (cmd.cmd === "stop" || cmd.cmd === "stop_playback") state.pendingPlay = null;
    var brain = state.brain;
    var core = state.core;
    var FK = ABI.FeedKind;
    // Only a profiles 404 enables legacy household access. A failed lookup
    // leaves the viewer unresolved until a new connection or device update.
    if (brain.viewer.id == null && cmd.cmd !== "reconnect_brain" && cmd.cmd !== "edit_brain_url") return;
    if ((cmd.cmd === "play_media" || cmd.cmd === "play_next_episode" || cmd.cmd === "play_stream") &&
        !playbackViewerMatches(cmd, brain.viewer)) return;

    if (/^load_(series|season|work|work_season)$/.test(cmd.cmd)) state.episodeRequest = cmd;
    switch (cmd.cmd) {
      case "select_profile":
        return syncProfiles(cmd);

      case "set_radar":
        return syncRadar(cmd);

      case "load_feed":
        if (!brain.connected) return;
        if (/^saved(_|$)/.test(cmd.feed) && !cmd.append) syncRadar();
        // A first page orphans everything asked for before it, in any section: neither an older page
        // nor an older failure may answer for it. The engine checks `gen` too, for the answers that
        // arrive while this command is still waiting to be drained.
        if (!cmd.append) state.feedGen += 1;
        var feedGen = state.feedGen;
        var feedArg = (cmd.gen || 0) * 2 + (cmd.append ? 1 : 0);
        var ifNewest = function (callback) {
          return brain.forViewer(function (value) { if (feedGen === state.feedGen) return callback(value); });
        };
        var fetchPage = function () { return brain.getFeedRaw(cmd.feed, cmd.page || 0, cmd); };
        // Stopping a film asks for the unwatched ones while its last progress is still on the way. A
        // smart playlist may go by what was watched without saying so.
        (cmd.watch || /^library:shelf:/.test(cmd.feed) ? brain.progressSettled().then(ifNewest(fetchPage)) : fetchPage())
          .then(ifNewest(function (raw) {
            core.feed(FK.feed, raw, feedArg);
            requestFrame();
          }))
          .catch(ifNewest(function (err) {
            notifyBlocked(err);
            core.feedFailed(FK.feed, feedArg);
            requestFrame();
          }));
        break;

      case "fetch_library_facets":
        if (!brain.connected) return;
        (function (gen) {
          var fetchFacets = brain.forViewer(function () {
            if (gen === state.facetsGen) return brain.getLibraryFacetsRaw(cmd.section);
          });
          (/^shelf:/.test(cmd.section) ? brain.progressSettled().then(fetchFacets) : fetchFacets()).then(brain.forViewer(function (raw) {
            if (gen !== state.facetsGen) return;
            core.feed(FK.library_facets, raw, 0);
            requestFrame();
          })).catch(brain.forViewer(function () {
            if (gen !== state.facetsGen) return;
            core.feedFailed(FK.library_facets);
            requestFrame();
          }));
        })(++state.facetsGen);
        break;

      case "load_collection":
      case "load_extras":
        if (!brain.connected) return;
        (function (folder, clipGen) {
          // The newest request of its kind, from the viewer who is still here. The engine checks
          // `gen` too, but by then an older answer would have reset the bookmarks playback uses.
          var ifNewest = function (callback) {
            return brain.forViewer(function (value) { if (clipGen === state.clipGens[cmd.cmd]) return callback(value); });
          };
          // What just stopped playing is among these, and its last progress may still be on the way.
          brain.progressSettled().then(ifNewest(function () {
            return folder ? brain.getCollectionRaw(cmd.id, ifNewest) : brain.getExtrasRaw(cmd, ifNewest);
          })).then(ifNewest(function (raw) {
            core.feed(folder ? FK.collection : FK.extras, raw, cmd.gen || 0);
            requestFrame();
          })).catch(ifNewest(function (err) {
            // Gone, or no longer for this viewer: nothing of it may stay on screen.
            var removed = contentBlocked(err) || (!!err && err.status === 404);
            // Otherwise a title without extras looks the same as one whose extras never came.
            if (!folder && !removed) return;
            if (folder) notifyBlocked(err);
            if (removed) core.feed(folder ? FK.collection : FK.extras, folder ? '{"missing":true}' : '{"extras":[]}', cmd.gen || 0);
            else core.feedFailed(FK.collection, cmd.gen || 0);
            requestFrame();
          }));
        })(cmd.cmd === "load_collection", ++state.clipGens[cmd.cmd]);
        break;

      case "load_discovery":
        if (!brain.connected) return;
        (cmd.after_watching ? refreshLibraryShelves() : loadDiscovery()).catch(function () {});
        break;

      case "fetch_service_status": fetchServiceStatus(); return;
      case "refresh_home":
      case "load_home":
      case "refresh_library":
        if (!brain.connected) return;
        brain.clearResponseCache();
        Promise.all([
          loadDiscovery().catch(function () {}),
          loadHome()
        ]).then(brain.forViewer(function () {
          showToast("Library refreshed");
          requestFrame();
        })).catch(brain.forViewer(function () {
          showToast("Could not refresh library");
        }));
        break;

      case "load_series":
        var showId = cmd.tmdb_id || cmd.imdb_id || cmd.show_id;
        if (!brain.connected || !showId) return;
        syncRadar();
        state.activeSeriesTmdb = showId;
        state.activeWorkId = 0;
        state.shownWork = null;
        state.seriesGen += 1;
        (function (gen, tid) {
          brain.getSeriesRaw(tid)
            .then(function (raw) {
              if (gen !== state.seriesGen) return;
              core.feed(FK.series, raw, 0);
              requestFrame();
            })
            .catch(function (err) {
              if (gen !== state.seriesGen) return;
              if (!notifyBlocked(err)) notifyNoEpisodes(err, tid);
              core.feedFailed(FK.series);
              requestFrame();
            });
        })(state.seriesGen, showId);
        break;

      case "load_season":
        if (!brain.connected) return;
        var tid = cmd.tmdb_id || cmd.imdb_id || cmd.show_id || state.activeSeriesTmdb;
        if (!tid) return;
        state.seriesGen += 1;
        (function (gen, id, sn) {
          brain.getSeasonRaw(id, sn == null ? 1 : sn)
            .then(function (raw) {
              if (gen !== state.seriesGen) return;
              core.feed(FK.series, raw, 0);
              requestFrame();
            })
            .catch(function (err) {
              if (gen !== state.seriesGen) return;
              notifyBlocked(err);
              core.feedFailed(FK.series);
              requestFrame();
            });
        })(state.seriesGen, tid, cmd.season);
        break;

      case "load_work":
        if (!brain.connected || (!cmd.work_id && !cmd.media_id)) return;
        syncRadar();
        state.activeWorkId = cmd.work_id || 0;
        state.shownWork = null;
        state.activeSeriesTmdb = 0;
        state.seriesGen += 1;
        (function (gen, wid, mid, fallbackShow) {
          brain.getWorkRaw({ workId: wid, mediaId: mid })
            .then(function (raw) {
              if (gen !== state.seriesGen) return;
              rememberWorkSpine(mid, raw);
              core.feed(FK.series, raw, 0);
              requestFrame();
            })
            .catch(function (err) {
              if (gen !== state.seriesGen) return;
              if (fallbackShow && err && err.status === 404) {
                state.activeSeriesTmdb = fallbackShow;
                brain.getSeriesRaw(fallbackShow)
                  .then(function (raw) {
                    if (gen !== state.seriesGen) return;
                    core.feed(FK.series, raw, 0);
                    requestFrame();
                  })
                  .catch(function (err) {
                    if (gen !== state.seriesGen) return;
                    notifyNoEpisodes(err);
                    core.feedFailed(FK.series);
                    requestFrame();
                  });
                return;
              }
              notifyBlocked(err);
              core.feedFailed(FK.series);
              requestFrame();
            });
        })(state.seriesGen, cmd.work_id || 0, cmd.media_id || "", cmd.tmdb_id || cmd.imdb_id);
        break;

      case "load_work_season":
        if (!brain.connected) return;
        var wsSeason = cmd.season == null ? 1 : cmd.season;
        var wsSpine = cmd.media_id && state.workSpines[cmd.media_id] ? state.workSpines[cmd.media_id][wsSeason] : null;
        var wid = cmd.work_id || seasonWorkId(wsSpine) || state.activeWorkId;
        if (!wid) {
          core.feedFailed(FK.series);
          requestFrame();
          return;
        }
        state.shownWork = { mediaId: cmd.media_id || "", season: wsSeason };
        state.seriesGen += 1;
        (function (gen, id, sn, rootMid, partName) {
          brain.getWorkSeasonRaw(id, sn, rootMid, partName)
            .then(function (raw) {
              if (gen !== state.seriesGen) return;
              state.shownWork.episodes = JSON.parse(raw).episodes;
              core.feed(FK.series, raw, 0);
              requestFrame();
            })
            .catch(function (err) {
              if (gen !== state.seriesGen) return;
              notifyBlocked(err);
              core.feedFailed(FK.series);
              requestFrame();
            });
        })(state.seriesGen, wid, wsSeason, cmd.media_id || "", wsSpine && wsSpine.name);
        break;

      case "load_playback_season":
        if (!brain.connected || !state.playbackQueueCtx) return;
        if (cmd.media_id && cmd.media_id !== state.playbackQueueCtx.series_id) return;
        var pbTarget = resolvePlaybackSeasonTarget(cmd, state.playbackQueueCtx, state.workSpines);
        if (!pbTarget) return;
        (function (target, queue, gen, request) {
          if (target.season === queue.loaded_season) return;
          fetchPlaybackSeason(brain, target).then(function (episodes) {
            if (gen !== state.playGen || queue !== state.playbackQueueCtx || request !== state.playbackSeasonGen) return;
            // Moving back to the loaded season emits no command. Check live tray focus too.
            var snapshot = core.readSnapshot(1 << ABI.Region.playback);
            var playback = snapshot && snapshot.playback;
            var tray = playback && playback.tray;
            var selected = tray && tray.seasons[tray.season_idx];
            if (!selected || selected.number !== target.season) return;
            updatePlaybackQueueFlag({ loaded_season: target.season, episodes: episodes });
          }).catch(function () {});
        })(pbTarget, state.playbackQueueCtx, state.playGen, ++state.playbackSeasonGen);
        break;

      case "search":
        if (!brain.connected) return;
        var q = String(cmd.query || "").trim();
        if (!q) {
          cancelSearch();
          var cleared = root.VelvetBrain.composeSearchHomeSnapshot(state.lastHomeRaw, "[]", null);
          feedHome(cleared);
          requestFrame();
          return;
        }
        runSearch(q);
        break;

      case "load_connections":
        if (!brain.connected || !cmd.media_id) return;
        syncRadar();
        (function (mid) {
          brain.getConnectionsRaw(mid)
            .then(brain.forViewer(function (raw) {
              var parsed = JSON.parse(raw);
              var wrapped = Array.isArray(parsed)
                ? JSON.stringify({ media_id: mid, connections: parsed })
                : (parsed && !parsed.media_id ? JSON.stringify({ media_id: mid, connections: parsed.connections || [] }) : raw);
              core.feed(FK.connections, wrapped, 0);
              requestFrame();
            }))
            .catch(function () {});
        })(cmd.media_id);
        break;

      case "open_connection":
      case "load_connection_wall":
        if (!brain.connected || !cmd.kind || !cmd.id) return;
        (function (kind, id, role) {
          // Two-stage fetch matching Android: fast local catalog first, then enriched full wall.
          brain.getConnectionWallRaw(kind, id, role, true)
            .then(brain.forViewer(function (localRaw) {
              core.feed(FK.connection_wall, localRaw, 0);
              requestFrame();
            }))
            .catch(function () {});
          brain.getConnectionWallRaw(kind, id, role, false)
            .then(brain.forViewer(function (fullRaw) {
              core.feed(FK.connection_wall, fullRaw, 0);
              requestFrame();
            }))
            .catch(function () {});
        })(cmd.kind, cmd.id, cmd.role);
        break;

      case "fetch_streams":
        if (!brain.connected) return;
        (function (c) {
          if (switchPending()) hideToast();
          // Between two parts the next one still opens, under the picker: stopping there would
          // close the picker that asked.
          state.playGen += 1;
          var token = beginStreamResolve(state, c);
          var partId = playbackPartId(c);
          brain.resolveStreamsRaw(streamResolveRequest(c, partId), true)
            .then(function (raw) {
              var parsed = JSON.parse(raw);
              var meta = brain.getIndexedMedia(c.media_id);
              var committed = commitStreamResolve(state, token, c, parsed, meta);
              if (!committed) return;
              committed.resolvedSources.partId = partId;
              core.feed(FK.streams, pickerPayload(committed.parsed), 0);
              requestFrame();
            })
            .catch(function (err) {
              var failure = failStreamResolve(state, token, c);
              if (!failure) return;
              notifyBlocked(err);
              core.feed(FK.streams, JSON.stringify(failure), 0);
              requestFrame();
            });
        })(cmd);
        break;

      case "play_media":
      case "play_next_episode":
        if (!brain.connected) return;
        if (cmd.cmd === "play_next_episode") {
          if (cmd.playback_id && cmd.playback_id !== state.player.playbackId) return;
          if (brain.viewer.id && (!state.playbackQueueCtx || state.playbackQueueCtx.series_id !== cmd.media_id ||
              state.player.viewer !== brain.viewer)) return;
        }
        stopDetailTrailer();
        startMediaPlayback(cmd);
        break;

      case "forget_print":
        if (brain.viewer.id === "guest") return;
        var chosen = state.resolvedSources;
        if (chosen && chosen.resolveId === cmd.resolve_id && chosen.remembered) {
          state.resolvedSources = null;
          brain.forgetPrint(chosen.remembered).then(brain.forViewer(function () {
            showToast("Print forgotten");
          })).catch(brain.forViewer(function () { showToast("Couldn’t forget this print. Open Sources again."); }));
        }
        break;

      case "play_stream":
        stopDetailTrailer();
        startSpecificStream(cmd);
        break;

      case "playback_toggle":
      case "toggle_pause":
        playOrReclaim(true);
        requestFrame();
        break;

      case "playback_play":
        playOrReclaim(false);
        requestFrame();
        break;

      case "seek":
        if (typeof cmd.secs === "number") {
          var base = cmd.relative && state.player.video ? (state.player.video.currentTime || 0) : 0;
          state.player.seekTo(base + cmd.secs);
        } else if (typeof cmd.position_secs === "number") {
          state.player.seekTo(cmd.position_secs);
        } else if (typeof cmd.delta_secs === "number" && state.player.video) {
          state.player.seekTo((state.player.video.currentTime || 0) + cmd.delta_secs);
        }
        requestFrame();
        break;

      case "stop_playback":
      case "stop":
        cancelPlayback();
        refreshPlayedSeason();
        if (brain.connected) loadHome().catch(function () {});
        requestFrame();
        break;

      case "select_subtitle":
        state.player.selectSubtitle(cmd.off || cmd.id === "off" ? null : cmd.id);
        requestFrame();
        break;

      case "select_audio":
        state.player.selectAudio(cmd.id);
        requestFrame();
        break;

      case "fetch_external_subtitles":
        state.player.fetchExternalSubtitles();
        break;

      case "subtitle_timing":
        state.player.setSubtitleTiming(typeof cmd.original === "boolean" ? cmd.original : (cmd.action || "toggle"));
        requestFrame();
        break;

      case "set_video_fit":
        state.player.setVideoFit(cmd.mode || cmd.fit || "fit", true);
        requestFrame();
        break;

      case "caption_safe_rect":
        if (state.captions) state.captions.setSafeRect(cmd);
        break;

      case "playback_overlay_state":
        pushWsDeviceState();
        break;

      case "fetch_pairing":
      case "open_pairing":
      case "refresh_pairing":
        if (!brain.connected) return;
        brain.getPairingRaw()
          .then(brain.forViewer(function (raw) { core.feed(FK.pairing, raw, 0); requestFrame(); }))
          .catch(brain.forViewer(function () {
            core.feed(FK.pairing, JSON.stringify({ error: "unavailable" }), 0);
            requestFrame();
          }));
        break;

      case "set_nav_sound":
        saveLocalTvPrefs({ nav_sound: cmd.sound || "velvet_felt" });
        if (NavSounds && ABI.NavSound && ABI.NavSound[cmd.sound] > 0) {
          NavSounds.preload(ABI.NavSound[cmd.sound]);
        }
        break;

      case "set_library_sort":
        // The core already shows the new order; boot feeds it back with the other TV prefs.
        saveLocalTvPrefs({ library_sort: cmd.sort === "az" ? "az" : "recent" });
        break;

      case "set_playback_settings":
        handlePlaybackSettingsCmd(cmd);
        break;

      case "set_subtitle_settings":
      case "set_subtitle_appearance":
      case "set_subtitle_style":
        handleSubtitleSettingsCmd(cmd);
        break;

      case "reset_settings":
        resetAllLocalSettings();
        break;

      case "set_lights_out":
        if (brain.connected && brain.viewer.id !== "guest") {
          brain.setLightsOut(cmd.mode === "off" ? null : cmd.mins).catch(function () {});
        }
        break;

      case "set_wrestling_enabled":
        if (brain.viewer.id === "guest") return;
        state.wrestlingEnabled = !!cmd.enabled;
        saveLocalTvPrefs({ wrestling_enabled: state.wrestlingEnabled });
        if (brain.connected) {
          brain.setWrestlingEnabled(state.wrestlingEnabled)
            .then(brain.forViewer(function () {
              return Promise.all([
                loadDiscovery().catch(function () {}),
                loadHome().catch(function () {})
              ]);
            }))
            .then(requestFrame, function () {});
        }
        break;

      case "set_saved":
      case "mark_watched":
      case "remove_history":
      case "restore_history":
        return changeHistory(cmd);

      case "clear_cache":
        brain.clearCachedHome();
        art.seen = {};
        art.seenCount = 0;
        showToast("Local cache cleared");
        if (brain.connected) loadHome().catch(function () {});
        break;

      case "edit_brain_url":
        var urlField = $("brain-url-input");
        if (urlField) {
          setHidden("brain-connect-panel", false);
          urlField.focus();
        }
        break;

      case "reconnect_brain":
        showToast("Reconnecting to Velvet Brain…");
        if (brain.baseUrl) connectBrain(brain.baseUrl);
        else discoverAndConnect();
        break;

      case "play_trailer":
        startDetailTrailer(cmd);
        break;

      case "stop_trailer":
        stopDetailTrailer();
        break;

      case "set_trailer_muted":
        var tv = $("detail-trailer-video");
        if (tv) {
          tv.muted = !!cmd.muted;
          if (!tv.hidden) setText("detail-trailer-caption", tv.muted ? "Official trailer · Muted" : "Official trailer");
        }
        break;

      default:
        break;
    }
  }

  function handlePlaybackSettingsCmd(cmd) {
    var patch = {
      audio_output: cmd.audio_output || "auto",
      volume_leveling: !!cmd.volume_leveling,
      audio_lang: cmd.audio_lang || "original",
      seek_step_secs: cmd.seek_step_secs || 15,
      instant_trailer: !!cmd.instant_trailer,
      trailer_sound: cmd.trailer_sound !== false,
      auto_play_next: cmd.auto_play_next !== false,
      skip_segments: cmd.skip_segments || "ask",
      match_frame_rate: !!cmd.match_frame_rate,
      chapters_enabled: !!cmd.chapters_enabled,
      default_felt: cmd.default_felt || "oxblood",
      adaptive_color: cmd.adaptive_color === true,
      adaptive_color_v2: true,
      poster_size: cmd.poster_size || "regular",
      hide_watched: cmd.hide_watched === true,
      owned_only: cmd.owned_only === true,
      blur_unwatched_episodes: cmd.blur_unwatched_episodes === true,
      reduced_motion: !!cmd.reduced_motion
    };
    syncEpisodeFilter(patch.owned_only);
    applyPosterSize(patch.poster_size);
    saveLocalTvPrefs(patch);
    if (state.brain.viewer.id === "guest") return;
    Platform.setAudioOverride(patch.audio_output);
    if (state.deviceProfile) {
      var resolved = patch.audio_output !== "auto"
        ? patch.audio_output
        : ((state.hwMeta && state.hwMeta.resolvedAudioOutput) || "stereo_pcm");
      if (state.deviceProfile.audio_output !== resolved) {
        state.deviceProfile.audio_output = resolved;
        if (state.brain && state.brain.connected) {
          state.brain.registerDevice().catch(function () {});
        }
      }
    }
    syncRuntimeToCore();
  }

  function handleSubtitleSettingsCmd(cmd) {
    var patch = {};
    if (cmd.default_mode) patch.sub_default = cmd.default_mode;
    if (cmd.lang) patch.sub_lang = cmd.lang;
    if (typeof cmd.translate_foreign === "boolean") patch.translate_foreign = cmd.translate_foreign;
    if (cmd.style) patch.sub_style = cmd.style;
    if (cmd.opacity) patch.sub_opacity = cmd.opacity;
    if (cmd.color) patch.sub_color = cmd.color;
    if (cmd.size) patch.sub_size = cmd.size;
    if (cmd.position) patch.sub_position = cmd.position;
    if (cmd.stream_styling) patch.sub_stream_styling = cmd.stream_styling;
    if (typeof cmd.speaker_sfx === "boolean") patch.sub_speaker_sfx = cmd.speaker_sfx;
    if (typeof cmd.reduced_motion === "boolean") patch.reduced_motion = cmd.reduced_motion;
    saveLocalTvPrefs(patch);
    if (state.captions) {
      state.captions.setAppearance({
        style: cmd.style,
        opacity: cmd.opacity,
        color: cmd.color,
        size: cmd.size,
        position: cmd.position,
        stream_styling: cmd.stream_styling,
        speaker_sfx: cmd.speaker_sfx,
        default_mode: cmd.default_mode
      });
    }
    if (state.player && cmd.lang) {
      state.player.setPreferredSubLang(cmd.lang);
    }
  }

  function resetCaptionPreferences() {
    if (state.player && state.player.setPreferredSubLang) state.player.setPreferredSubLang("device_default");
    if (state.captions) {
      state.captions.setAppearance({
        style: "minimal",
        opacity: "default",
        color: "white",
        size: "default",
        position: "default",
        stream_styling: "velvet",
        speaker_sfx: true,
        default_mode: "on"
      });
    }
  }

  function syncEpisodeFilter(preference) {
    var effective = !!preference && state.hybridLibrary;
    if (state.brain.ownedOnly === effective) return;
    state.brain.ownedOnly = effective;
    if (state.episodeRequest && state.core.u32("screen_mode") === ABI.ScreenMode.series_detail) {
      // Reissue the current detail or selected season. Its new generation retires stale replies.
      executeCommand(state.episodeRequest);
    }
  }

  function resetAllLocalSettings() {
    syncEpisodeFilter(false);
    resetLocalTvPrefs();
    resetCaptionPreferences();
    if (state.brain.viewer.id === "guest") return;
    Platform.setAudioOverride("auto");
    if (state.brain && state.brain.connected) {
      state.brain.getHouseholdPrefs().then(state.brain.forViewer(function (hp) {
        if (hp && Object.prototype.hasOwnProperty.call(hp, "lights_out_mins")) {
          state.core.feed(ABI.FeedKind.settings, JSON.stringify({ lights_out_mins: hp.lights_out_mins }), 0);
          requestFrame();
        }
      })).catch(function () {});
    }
    showToast("Settings restored to defaults");
  }

  // ---------------- Stream Resolve Fencing & Playback Launching ----------------
  function beginStreamResolve(resolveState, cmd) {
    resolveState.activeResolveGen = (resolveState.activeResolveGen || 0) + 1;
    resolveState.activeRequestId = (cmd && cmd.request_id != null) ? cmd.request_id : null;
    resolveState.resolvedSources = null;
    return {
      gen: resolveState.activeResolveGen,
      viewer: resolveState.brain && resolveState.brain.viewer,
      requestId: resolveState.activeRequestId
    };
  }

  function isCurrentStreamResolve(resolveState, token) {
    if (!resolveState || !token) return false;
    if (token.viewer && token.viewer !== resolveState.brain.viewer) return false;
    if (token.gen !== resolveState.activeResolveGen) return false;
    if (token.requestId != null && token.requestId !== resolveState.activeRequestId) return false;
    return true;
  }

  // The planner identifies rows in this resolve only. No lookup by title,
  // URL or release group and no new provider work on a focus change.
  function seasonEvidence(parsed) {
    var plan = parsed && parsed.season_plan;
    if (!plan || !Array.isArray(plan.sources) || !Array.isArray(parsed.candidates)) return null;
    var pin = plan.remembered;
    var active = pin && Number.isSafeInteger(pin.pin_id) && pin.pin_id > 0 &&
      Number.isSafeInteger(pin.revision) && pin.revision >= 0 &&
      Number.isSafeInteger(plan.work_id) && plan.work_id > 0 ?
      {work: plan.work_id, id: pin.pin_id, revision: pin.revision} : null;
    parsed.can_forget_print = !!active;
    // Exact matches can promote a later row. An ambiguous source identity
    // must never borrow another candidate's pin or choice.
    var auto = parsed.auto_play;
    var matches = auto && !auto.direct_url ? parsed.candidates.filter(function (c) {
      return c && !c.direct_url && auto.id === c.id && auto.info_hash === c.info_hash &&
        auto.debrid_provider === c.debrid_provider && auto.file_idx === c.file_idx &&
        auto.filename === c.filename && auto.size_bytes === c.size_bytes;
    }) : [];
    plan.sources.forEach(function (row) {
      var c = parsed.candidates[row.index];
      if (!c || !Number.isSafeInteger(row.index)) return;
      if (typeof row.line === "string") c.season_line = row.line;
      if (typeof row.choice !== "string" || !row.choice || c.direct_url) return;
      c.season_choice = row.choice;
      if (typeof row.pick_id === "string" && row.pick_id) c.season_pick = row.pick_id;
      if (active && row.remembered) c.season_pin = active;
      if (matches.length === 1 && matches[0] === c) parsed.auto_play = c;
    });
    return active;
  }

  function pickerPayload(response) {
    return JSON.stringify(response, function (key, value) {
      if (key === "season_plan" || key === "season_choice") return undefined;
      return key === "id" && this.season_pick ? this.season_pick : value;
    });
  }

  function namedCandidate(candidates, id) {
    var pick = id.indexOf("season:") === 0;
    var matches = candidates.filter(function (c) {
      return pick ? c.season_pick === id : c.id === id;
    });
    return matches.length === 1 ? matches[0] : null;
  }

  function confirmsPrint(c, req, reply) {
    var expected = c.season_pin;
    var hit = reply && reply.pin_hit, spec = hit && hit.pin, unit = hit && hit.unit, file = hit && hit.file;
    var native = /^(work|al|anilist):/.test(req.media_id);
    return !!(expected && spec && unit && file && reply.playback_id && reply.pin_playback_id &&
      reply.pin_playback_id.replace(/-/g, "") === reply.playback_id &&
      spec.work_id === expected.work && spec.pin_id === expected.id && spec.revision === expected.revision &&
      spec.cut === "default" && spec.provider_id === c.debrid_provider && spec.info_hash === c.info_hash &&
      unit.unit_kind === "episode" && unit.unit === req.episode && (native ? unit.season_num == null : unit.season_num === req.season) &&
      file.state === "verified" && file.file_path === c.filename && file.byte_length === c.size_bytes &&
      (file.path_only ? c.file_idx == null : file.file_idx === c.file_idx));
  }

  function commitStreamResolve(resolveState, token, cmd, parsed, meta) {
    if (!isCurrentStreamResolve(resolveState, token)) return null;
    var rid = ++resolveState.resolveSeq;
    if (cmd && cmd.request_id != null) parsed.request_id = cmd.request_id;
    parsed.resolve_id = rid;
    resolveState.resolvedSources = {
      resolveId: rid,
      viewer: token.viewer,
      remembered: seasonEvidence(parsed),
      languages: playbackLanguages(parsed, meta),
      mediaId: cmd.media_id,
      season: cmd.season,
      displaySeason: cmd.display_season,
      episode: cmd.episode,
      workId: cmd.work_id,
      title: (meta && meta.title) || "",
      kind: (meta && meta.kind) || "movie",
      overVideo: !!cmd.over_video,
      candidates: Array.isArray(parsed.candidates) ? parsed.candidates : [],
      episode_parts: parsed.episode_parts,
      resume_part: parsed.resume_part,
      resume_from_start: parsed.resume_from_start,
      autoPlay: parsed.auto_play || null
    };
    return {
      parsed: parsed,
      resolvedSources: resolveState.resolvedSources
    };
  }

  function failStreamResolve(resolveState, token, cmd) {
    if (!isCurrentStreamResolve(resolveState, token)) return null;
    resolveState.resolvedSources = null;
    return {
      candidates: [],
      request_id: (cmd && cmd.request_id) || 0,
      failed: true
    };
  }

  function selectResolvedStream(resolveState, cmd) {
    var src = resolveState && resolveState.resolvedSources;
    if (src && src.viewer && src.viewer !== resolveState.brain.viewer) return { ok: false, reason: "stale_resolve" };
    var hasResolveId = !!(cmd && cmd.resolve_id != null);
    if (hasResolveId && (!src || src.resolveId !== cmd.resolve_id)) {
      return { ok: false, reason: "stale_resolve" };
    }
    var cand = null;
    if (src && Array.isArray(src.candidates)) {
      if (cmd && cmd.stream_id) cand = namedCandidate(src.candidates, cmd.stream_id);
      if (!cand && cmd && !cmd.stream_id && cmd.url) {
        for (var j = 0; j < src.candidates.length; j++) {
          if (src.candidates[j].direct_url === cmd.url) {
            cand = src.candidates[j];
            break;
          }
        }
      }
    }
    if ((hasResolveId || (cmd && cmd.stream_id && cmd.stream_id.indexOf("season:") === 0)) && !cand) {
      return { ok: false, reason: "missing_candidate" };
    }
    return { ok: true, src: src, candidate: cand };
  }

  // ---------------- Playback Launching & Multi-Source Fallback ----------------
  function currentStart(gen, manualChoice) {
    return gen === state.playGen && (manualChoice || gen === state.automaticGen);
  }

  function startMediaPlayback(cmd) {
    cancelRollback();
    clearRecoveryHold();
    state.code4RetriedKey = "";
    var gen = ++state.playGen;
    state.startingGen = gen;
    state.automaticGen = cmd.stream_id ? null : gen;
    var token = beginStreamResolve(state, cmd);
    state.fallbackQueue = [];
    var brain = state.brain;
    var partId = playbackPartId(cmd);
    var meta = brain.getIndexedMedia(cmd.media_id);
    // Zig omits the default true for play_next_episode and false for play_media.
    var fresh = cmd.start_from_beginning == null ? cmd.cmd === "play_next_episode" : cmd.start_from_beginning;
    var unit = wireUnit(cmd.media_id, cmd.season, cmd.episode, partId);
    var resumeInfo = computeResumeSecs(unit.media_id, unit.season, unit.episode, fresh);
    var exactStart = typeof cmd.start_secs === "number" && isFinite(cmd.start_secs) && cmd.start_secs >= 0;
    var title = (meta && meta.title) || cmd.title || "";
    var kind = (meta && meta.kind) || (/^(?:al|work):/.test(cmd.media_id) ? "anime" : (cmd.season != null ? "series" : "movie"));

    showToast("Finding the best stream…", true);
    brain.resolveStreamsRaw(streamResolveRequest(cmd, partId)).then(function (raw) {
      if (!currentStart(gen, cmd.stream_id) || !isCurrentStreamResolve(state, token)) return;
      var res = JSON.parse(raw);
      seasonEvidence(res);
      var saved = partBookmark(unit, res);
      // Phone Resume and takeover send the episode position, which can name a different file.
      if (exactStart && cmd.start_secs > 0 && !fresh) {
        var progress = res.resume_from_start && unitProgress(unit.media_id, unit.season, unit.episode);
        var at = saved ? saved.at : progress && !progress.watched && progress.position_secs;
        if (typeof at === "number" && Math.abs(cmd.start_secs - at) <= 1) exactStart = false;
      }
      if (exactStart) resumeInfo.startSecs = cmd.start_secs;
      var protectBookmark = resumeInfo.startSecs === 0 && resumeInfo.hadBookmark;
      if ((fresh || exactStart) && !resumeInfo.startSecs && (saved || res.resume_from_start)) protectBookmark = true;
      // A named source is an explicit choice, just like picking a row.
      var named = cmd.stream_id && namedCandidate(res.candidates || [], cmd.stream_id);
      var queue = cmd.stream_id ? (named ? [named] : []) : pickAutoPlayCandidates(res);
      if (!queue.length) {
        state.automaticGen = null;
        hideToast();
        if (!cmd.stream_id && !(res.candidates || []).length && resolveNotice(res)) {
          showToast(resolveNotice(res));
          return;
        }
        // The engine needs an unsolicited reply to open this picker even
        // for a stale explicit selection. Only auto-play gets attribution.
        res.unsolicited = true;
        if (cmd.stream_id) {
          delete res.degraded_providers;
          delete res.resolve_status;
        }
        res.media_id = cmd.media_id;
        res.season = cmd.season;
        res.episode = cmd.episode;
        res.title = title;
        var picker = commitStreamResolve(state, token, cmd, res, {
          title: title, kind: kind, original_language: meta && meta.original_language
        });
        picker.resolvedSources.partId = partId;
        picker.resolvedSources.startSecs = resumeInfo.startSecs;
        picker.resolvedSources.exactStart = fresh || exactStart;
        picker.resolvedSources.protectBookmark = protectBookmark;
        state.core.feed(ABI.FeedKind.streams, pickerPayload(res), 0);
        requestFrame();
        return;
      }
      var first = queue.shift();
      var part = root.VelvetBrain.episodePart(res, first.id);
      var startSecs = resumeInfo.startSecs;
      if (!fresh && !exactStart) {
        // The saved position can be in another file than the one automatic playback starts at:
        // a later part, or one of another copy. No backup can stand in for that one.
        var resumed = !cmd.stream_id && saved && root.VelvetBrain.episodePart(res, saved.id);
        if (resumed && pickAutoPlayCandidates({ auto_play: resumed.candidate }).length) {
          queue = [];
          first = resumed.candidate;
          part = resumed;
        }
        startSecs = partStart(part, startSecs, saved, res);
      }
      var fallbackParts = {};
      queue.forEach(function (c) { fallbackParts[c.id] = root.VelvetBrain.episodePart(res, c.id); });
      state.fallbackQueue = queue;
      state.fallbackRetried = Object.create(null);
      state.fallbackBestPos = startSecs;
      state.fallbackMeta = {
        viewer: token.viewer,
        languages: playbackLanguages(res, meta),
        mediaId: cmd.media_id,
        partId: partId,
        kind: kind,
        season: cmd.season,
        displaySeason: cmd.display_season,
        episode: cmd.episode,
        workId: cmd.work_id,
        title: title,
        parts: fallbackParts,
        protectBookmark: protectBookmark
      };
      return launchStreamCandidate({
        gen: gen,
        candidate: first,
        languages: state.fallbackMeta.languages,
        manualChoice: !!cmd.stream_id,
        mediaId: cmd.media_id,
        partId: partId,
        kind: kind,
        season: cmd.season,
        displaySeason: cmd.display_season,
        episode: cmd.episode,
        workId: cmd.work_id,
        title: title,
        part: part,
        startSecs: startSecs,
        protectBookmark: protectBookmark
      });
    }).catch(function (err) {
      if (currentStart(gen, cmd.stream_id) && isCurrentStreamResolve(state, token)) {
        state.automaticGen = null;
        showToast(contentBlocked(err) ? blockedText(err) : "Could not resolve stream");
      }
    }).then(function () {
      if (state.startingGen === gen) state.startingGen = 0;
    });
  }

  function startSpecificStream(cmd) {
    var picked = selectResolvedStream(state, cmd);
    if (!picked.ok) {
      showToast("That source is no longer available");
      return;
    }
    var gen = ++state.playGen;
    // A newer pick replaces the last one for good: the source before both is not kept.
    var interrupted = state.player && state.player.detached ? state.rollback.saved : null;
    cancelRollback();
    // An outage's hold on what plays stays until this pick starts: it may fail. Its trial is over.
    if (state.recoveryHold) state.recoveryHold.token = 0;
    state.code4RetriedKey = "";
    state.activeResolveGen += 1;
    state.activeRequestId = null;
    var src = picked.src;
    var cand = picked.candidate;
    var partId = src && src.partId;
    var mediaId = (src && src.mediaId) || cmd.media_id || (state.player && state.player.mediaId) || "";
    var season = (src && src.season != null) ? src.season : (cmd.season != null ? cmd.season : (state.player ? state.player.season : null));
    var episode = (src && src.episode != null) ? src.episode : (cmd.episode != null ? cmd.episode : (state.player ? state.player.episode : null));
    var title = (src && src.title) || cmd.title || (state.player && state.player.title) || "";
    var kind = (src && src.kind) || (state.player && state.player.kind) || (season != null ? "series" : "movie");
    var unit = wireUnit(mediaId, season, episode, partId);
    var part = cand && root.VelvetBrain.episodePart(src, cand.id);
    var saved = partBookmark(unit, src);

    // Preserve live playhead when switching source mid-playback; otherwise use resume/start_fresh
    var startSecs = 0;
    var protectBookmark = false;
    var player = state.player;
    if (!cmd.start_from_beginning && src && src.startSecs != null) {
      startSecs = src.exactStart ? src.startSecs : partStart(part, src.startSecs, saved, src);
      protectBookmark = src.protectBookmark;
    } else if (!cmd.start_from_beginning && interrupted && interrupted.unit.media_id === unit.media_id &&
        interrupted.unit.season == unit.season && interrupted.unit.episode == unit.episode) {
      startSecs = samePart(interrupted.launch.part, part) ? interrupted.launch.startSecs : 0;
    } else if (!cmd.start_from_beginning && player && player.active && !player.yielded && player.video &&
        player.mediaId === unit.media_id && player.season == unit.season && player.episode == unit.episode) {
      startSecs = player.stalled ? player.stalled.pos : (isFinite(player.video.currentTime) ? player.video.currentTime : 0);
      if (!samePart(state.lastLaunchOpts && state.lastLaunchOpts.part, part)) startSecs = 0;
    } else {
      var resInfo = computeResumeSecs(unit.media_id, unit.season, unit.episode, !!cmd.start_from_beginning);
      startSecs = cmd.start_from_beginning ? 0 : partStart(part, resInfo.startSecs, saved, src);
      protectBookmark = !!cmd.start_from_beginning && !!(resInfo.hadBookmark || saved || (src && src.resume_from_start));
    }

    state.fallbackQueue = [];
    state.fallbackRetried = Object.create(null);
    state.fallbackBestPos = startSecs;
    state.fallbackMeta = null;

    if (player && player.active) state.pendingSwitch = gen;
    if (state.recoveryHold) restartRecoveryCheck(state.recoveryHold);
    showToast("Starting stream…", true);
    launchStreamCandidate({
      gen: gen,
      isSwitch: true,
      candidate: cand,
      languages: (src && src.languages) || playbackLanguages({}, state.brain.getIndexedMedia(mediaId)),
      manualChoice: true,
      streamId: cmd.stream_id,
      directUrl: cmd.url || (cand && cand.direct_url),
      partId: partId,
      mediaId: mediaId,
      kind: kind,
      season: season,
      displaySeason: src && src.displaySeason != null ? src.displaySeason : cmd.display_season,
      episode: episode,
      workId: src ? src.workId : cmd.work_id,
      title: title,
      badge: cmd.badge || (cand && cand.print) || "",
      part: part,
      startSecs: startSecs,
      protectBookmark: protectBookmark
    });
  }

  function shownSeason() {
    var shown = state.shownWork;
    var spine = shown && state.workSpines[shown.mediaId];
    return (spine && spine[shown.season]) || null;
  }

  // Whether the season behind the player lists this unit. A special is in every list that names its
  // work, which need not be a part this viewer sees. An episode is only in its own part's.
  function shownLists(mediaId, season, episode, workId) {
    var listed = shownSeason();
    if (!listed) return false;
    var brain = state.brain;
    var title = brain._progressTitle(mediaId);
    function plays(part) { return part.work_id > 0 && brain._progressTitle(partMediaId(part)) === title; }
    if (season !== 0) return plays(listed);
    if (!(workId > 0)) {
      var spine = state.workSpines[state.shownWork.mediaId];
      var own = /^work:(\d+)$/.exec(mediaId);
      for (var number in spine) if (plays(spine[number])) workId = spine[number].work_id;
      if (!(workId > 0)) workId = own ? Number(own[1]) : 0;
    }
    return workId > 0 && (state.shownWork.episodes || []).some(function (ep) {
      return ep.season === 0 && ep.work_id === workId && (episode == null || ep.episode === episode);
    });
  }

  // The tray can start something else before the player closes, so what was played is noted each time.
  function notePlayed() {
    var player = state.player;
    if (player && player.mediaId && shownLists(player.mediaId, player.season, player.episode, player.workId)) state.staleShown = state.shownWork;
  }

  function refreshPlayedSeason() {
    notePlayed();
    refreshShownSeason();
  }

  // Every way the player closes comes through here: Stop, an end, and a source that failed with
  // nothing left to try.
  function playerChanged(st) {
    var player = state.player;
    var video = player && player.video;
    if (st.error) showToast(st.error);
    if (st.yielded) {
      cancelRollback();
      showToast("Playback moved to another device");
    }
    if (st.active !== undefined) {
      document.body.classList.toggle("playing", !!st.active);
      Platform.showVideo(video, !!st.active);
    }
    // A start also closes what it replaces, and is active again by the time this runs.
    if (st.active === false) Promise.resolve().then(function () {
      if (!player.active) refreshPlayedSeason();
    });
    if (st.buffering !== undefined) {
      updatePlaybackQueueFlag({ buffering: !!st.buffering });
    }
    Platform.keepScreenOn(!!(player && player.active && !video.paused));
    pushWsDeviceState();
    requestFrame();
  }

  // Reads the season on screen again, once the Brain has every place that was left in it.
  function refreshShownSeason() {
    var brain = state.brain;
    var shown = state.shownWork;
    var listed = shownSeason();
    if (!listed || state.staleShown !== shown || !brain.connected) return;
    var gen = state.seriesGen;
    var request = ++state.shownRefresh;
    function wanted() { return gen === state.seriesGen && request === state.shownRefresh; }
    brain.progressSettled().then(brain.forViewer(function () {
      if (!wanted() || state.core.u32("screen_mode") !== ABI.ScreenMode.series_detail) return;
      state.staleShown = null;
      return brain.getWorkSeasonRaw(seasonWorkId(listed), shown.season, shown.mediaId, listed.name).then(function (raw) {
        if (!wanted()) return;
        shown.episodes = JSON.parse(raw).episodes;
        state.core.feed(ABI.FeedKind.series, raw, 0);
        requestFrame();
      });
    })).catch(function () {
      // What is listed stays, and the next time the player closes it is asked for again.
      if (wanted()) state.staleShown = shown;
    });
  }

  // The player reached the end of its file. True keeps playback on screen.
  function playbackEnded(receipt) {
    cancelRollback();
    if (state.player.part && state.player.part.next) return playNextPart(receipt);
    refreshPlayedSeason();
    if (state.playbackQueueCtx) {
      updatePlaybackQueueFlag({ ended: true });
      return true;
    }
    return false;
  }

  // Opens the next file of a split episode from its start, with playback still on screen.
  function playNextPart(receipt) {
    var launch = state.lastLaunchOpts;
    var next = launch && root.VelvetBrain.nextPart(launch.part);
    // Something else the viewer asked for is already on its way.
    if (!next || switchPending() || state.startingGen === state.playGen || state.player.viewer !== state.brain.viewer) return false;
    var gen = ++state.playGen;
    state.automaticGen = launch.manualChoice ? null : gen;
    // The finished part's backups cannot stand in for this one.
    state.fallbackQueue = [];
    state.fallbackMeta = null;
    state.fallbackBestPos = 0;
    state.player.detachForNextPart();
    // Replacing the lease first would fence out the final report for the preceding file.
    Promise.resolve(receipt).then(function () {
      if (gen !== state.playGen || !state.player.betweenParts || state.player.viewer !== state.brain.viewer) return;
      launchStreamCandidate(Object.assign({}, launch, {
        gen: gen,
        continues: true,
        candidate: next.candidate,
        streamId: next.candidate.id,
        directUrl: next.candidate.direct_url,
        badge: next.candidate.print || "",
        part: next,
        startSecs: 0,
        protectBookmark: false,
        isFallback: true
      }));
    });
    return true;
  }

  // The next part is no longer wanted, and the finished one has nothing left to show.
  function stopBetweenParts() {
    if (state.player && state.player.betweenParts) state.player.stop(true);
  }

  // Everything `/streams/play` needs to open what `opts` launched.
  function playRequest(opts) {
    var cand = opts.candidate || null;
    var req = wireUnit(opts.mediaId, opts.season, opts.episode, opts.partId);
    req.stream_id = cand ? cand.id : opts.streamId;
    // Explicit picks stay explicit even for direct files and films without
    // a season plan. Automatic retries never bypass Brain's quarantine.
    if (opts.manualChoice) req.manual_choice = true;
    // A direct file can carry an informational torrent hash. Forwarding it
    // as a debrid choice would resolve another source instead of registering this URL.
    if (cand && /^https?:\/\//i.test(cand.direct_url || "") && cand.info_hash &&
        !cand.season_choice && !/^(local|adapter):|:play:/.test(cand.id || "") &&
        !/^(loc|adp):/.test(cand.info_hash)) {
      req.direct_url = cand.direct_url;
    } else if (cand) {
      req.candidate = cand;
      if (cand.season_choice) req.season_choice = cand.season_choice;
      if (cand.info_hash) req.info_hash = cand.info_hash;
      if (cand.file_idx != null) req.file_idx = cand.file_idx;
      if (cand.debrid_provider || cand.provider) req.provider = cand.debrid_provider || cand.provider;
      if (cand.debrid_provider) req.debrid_provider = cand.debrid_provider;
      if (cand.direct_url) req.direct_url = cand.direct_url;
    } else if (opts.directUrl) {
      req.direct_url = opts.directUrl;
    }
    if (opts.startSecs != null) req.start_secs = opts.startSecs;
    return req;
  }

  function playableUrl(reply, opts) {
    return (reply && (reply.lan_stream_url || reply.url || reply.direct_url || reply.stream_url)) ||
      opts.directUrl || (opts.candidate && opts.candidate.direct_url);
  }

  // Attaches what `opts` launched. From here on it is what a retry or a recovery replays: not
  // sooner, while the previous source still plays and could fail, and not later, as its own
  // error can arrive at any time.
  function startPlayer(opts, req, reply, url, viewer) {
    var playbackId = (reply && reply.playback_id) || "";
    var accepted = root.VelvetBrain.isSafeHttpUrl(url);
    var replaced = accepted ? workingSource(opts, req, playbackId) : null;
    if (accepted) {
      // Without transient recovery fields, so later retries never inherit a stale
      // recoveryHold or a chain of old holds.
      var saved = {};
      Object.keys(opts).forEach(function (key) {
        if (!/^(recoveryHold|sinceMs|isRecovery|expectedPlaybackId|isSwitch|continues)$/.test(key)) saved[key] = opts[key];
      });
      state.lastLaunchOpts = saved;
      state.playbackQueueCtx = null;
      if (!opts.isRecovery) clearRecoveryHold();
      state.brain.unitStarted(req.media_id, req.season, req.episode, playbackId);
      // What plays until now leaves its last place in the list behind the player.
      if (state.player.active) notePlayed();
      stopDetailTrailer();
    }
    // Home was pressed while this resolved, or a backup takes over from a paused source: it is
    // there on return, but nothing plays.
    var quiet = accepted && (document.hidden || (!!opts.isFallback && state.player.active && state.player.playWhenReady === false));
    var started = state.player.start({
      url: url,
      viewer: viewer,
      languages: opts.languages,
      playbackId: playbackId,
      streamRoute: (reply && reply.stream_route) || "unknown",
      leaseId: reply && reply.lease_id ? reply.lease_id : null,
      streamId: req.stream_id || "",
      mediaId: req.media_id,
      kind: opts.partId && req.season == null ? "movie" : opts.kind || "movie",
      season: req.season,
      episode: req.episode,
      workId: req.season === 0 ? opts.workId : 0,
      title: opts.title || (reply && reply.title) || "",
      badge: [opts.part && "Part " + opts.part.number + " of " + opts.part.total,
        opts.badge || (opts.candidate && opts.candidate.print)].filter(Boolean).join(" \u00b7 "),
      part: opts.part ? { number: opts.part.number, next: nextPartId(opts.part) } : null,
      startSecs: opts.startSecs || 0,
      protectBookmark: !!opts.protectBookmark,
      isFallback: !!opts.isFallback
    });
    if (replaced) {
      state.rollback.arm(replaced, replaced.local, Date.now());
      scheduleRollbackTick();
    } else if (accepted) {
      state.rollback.resume(Date.now());
    }
    if (quiet) state.player.pause();
    return started;
  }

  function nextPartId(part) {
    var next = root.VelvetBrain.nextPart(part);
    return next ? next.candidate.id : "";
  }

  // ---------------- Going back when a manual source switch fails ----------------
  // The source a manual pick is about to replace, if it is worth coming back to.
  function workingSource(opts, req, playbackId) {
    var player = state.player;
    var video = player && player.video;
    var launch = state.lastLaunchOpts;
    if (!opts.manualChoice || opts.isRecovery || !playbackId || !launch || !video || state.recoveryHold ||
        !player.active || player.detached || player.stalled || player.yielded || player.viewer !== state.brain.viewer) return null;
    var from = launch.candidate || { id: launch.streamId, direct_url: launch.directUrl };
    var to = opts.candidate || { id: opts.streamId, direct_url: opts.directUrl };
    var sameUnit = player.mediaId === req.media_id && player.season == req.season && player.episode == req.episode;
    if (!SourceRollback.canArm(player._firstFrameMs > 0 && video.videoWidth > 0, from.id || from.direct_url,
        sameUnit, SourceRollback.sameSource(from, to))) return null;
    return {
      unit: { media_id: req.media_id, season: req.season, episode: req.episode },
      local: player.streamRoute === "local" || isLocalCandidate(launch.candidate),
      launch: Object.assign({}, launch, {
        candidate: SourceRollback.savedCandidate(launch.candidate),
        startSecs: player.position(),
        isFallback: true
      })
    };
  }

  function scheduleRollbackTick() {
    if (state.rollbackTimer || !state.rollback.active()) return;
    state.rollbackTimer = setTimeout(function () {
      state.rollbackTimer = 0;
      tickRollback();
      scheduleRollbackTick();
    }, SourceRollback.TICK_MS);
  }

  function tickRollback() {
    var player = state.player;
    var video = player && player.video;
    if (!video) return;
    // A failed or held picture is still on screen, but it is not playback.
    var attached = player.active && !player.detached && !video.error && !state.recoveryHold;
    // On Tizen a source can wait for AVPlay to let go of the one before it (`held`). That is no
    // fault of its own, so neither a trial nor a way back runs out meanwhile.
    var effect = state.rollback.tick(Date.now(), (isFinite(video.currentTime) ? video.currentTime : 0) * 1000,
      attached && video.videoWidth > 0 && video.readyState >= 2,
      attached && !player.yielded && !video.paused && !video.held && !document.hidden);
    if (effect === "restored") showToast(SourceRollback.NOTICES[state.rollback.reason]);
    else if (effect === "failed") revertFailed(false);
    else if (effect === "check_outage") {
      // Nothing has moved for a while. It may be the network rather than the source. Either way
      // it must not start again on its own while that is being found out.
      player.holdStalled();
      diagnoseAndHandlePlaybackError({
        code: 2, pos: player.position(), bufferedAhead: 0,
        streamRoute: player.streamRoute || "unknown", playbackId: player.playbackId || ""
      });
    }
  }

  // True when the failure was a switch's (or its rollback's) to settle.
  function sourceFailed(reason) {
    if (state.rollback.armed() && !watching()) {
      // Nothing starts behind another app or in an empty room. It waits, silent, for Play.
      state.rollback.suspend();
      clearRecoveryHold();
      state.player.holdStalled();
      state.player.pause();
      state.deferredRevert = { token: state.rollback.token, reason: reason };
      showToast("Paused — press Play to resume.", true);
      return true;
    }
    var effect = state.rollback.fail(reason);
    if (effect === "revert") revertToPrevious();
    else if (effect === "failed") revertFailed(false);
    return effect !== "none";
  }

  function settleDeferredRevert() {
    var deferred = state.deferredRevert;
    if (!deferred || !watching()) return;
    state.deferredRevert = null;
    if (deferred.token === state.rollback.token) sourceFailed(deferred.reason);
  }

  // Without internet, only a source from this house is worth going back to. Paused or hidden,
  // the hold stays as it is, and Play comes back through here.
  function revertOnOutage() {
    if (!watching()) return false;
    if (state.rollback.outage(true) !== "revert") return false;
    revertToPrevious();
    return true;
  }

  function revertFailed(alreadyReported) {
    cancelTrial();
    clearRecoveryHold();
    state.player.stop(alreadyReported);
    showToast(SourceRollback.NOTICES.failed);
  }

  function cancelTrial() {
    state.rollback.cancel();
    state.deferredRevert = null;
  }

  // Nothing is owed to the previous source any more. A revert under way leaves no picture.
  function cancelRollback() {
    cancelTrial();
    if (state.player && state.player.detached) state.player.stop(true);
  }

  // One attempt, under the failed source's exact lease (the last one the Brain minted for it):
  // any newer play wins over it.
  function revertToPrevious() {
    var brain = state.brain;
    var player = state.player;
    var token = state.rollback.token;
    var opts = state.rollback.saved.launch;
    var viewer = brain.viewer;
    var req = playRequest(opts);
    req.expected_playback_id = player.unstartedId || player.playbackId;
    req.strict_expected_playback_id = true;
    req.switch_seq = ++state.switchSeq;
    function wanted() { return token === state.rollback.token; }
    clearRecoveryHold();
    showToast("Starting stream…", true);
    var released = player.detachForRevert();
    Promise.race([released, new Promise(function (done) { setTimeout(done, 2000); })]).then(function () {
      if (wanted()) return brain.playStream(req);
    }).then(function (reply) {
      if (!wanted()) {
        if (reply && reply.lease_id) brain.releaseStream(reply.lease_id, false, viewer);
        return;
      }
      state.rollback.restarting();
      // Home or Pause was pressed since: the picture is there on return, but nothing plays.
      var paused = !watching();
      var started = startPlayer(opts, req, reply, playableUrl(reply, opts), viewer);
      if (paused) player.pause();
      return started.then(function () {
        hideToast();
        loadPlaybackQueueForEpisode(opts.mediaId, opts.season, opts.episode, player.playbackId, opts.partId, opts.displaySeason);
        pushWsDeviceState();
      }, function (err) {
        if (reply && reply.lease_id) brain.releaseStream(reply.lease_id, false, viewer);
        throw err;
      });
    }).catch(function (err) {
      if (!wanted()) return;
      if (err && err.code === "SUPERSEDED") {
        cancelRollback();
        showToast("Playback moved to another device");
      } else revertFailed(true);
    });
  }

  // Back while a switch is still resolving keeps what plays; back during a revert ends it, and
  // so does back between two parts. The engine must not see that one: it would ask for Play.
  // With Sources open it only closes those, as over a playing video.
  function cancelSwitchOrRevert() {
    if (state.player && state.player.betweenParts) {
      if (state.core.u32("focus_zone") === ABI.FocusZone.source_picker) return false;
      executeCommand({ cmd: "stop" });
      return true;
    }
    if (state.player && state.player.detached) {
      cancelRollback();
    } else if (switchPending() && state.player && state.player.active) {
      state.playGen += 1;
    } else return false;
    state.pendingSwitch = 0;
    showToast("Cancelled");
    // What the pick was to replace carries on: held, stalled or playing.
    if (state.recoveryHold) runRecoveryCheck(state.recoveryHold);
    else if (state.player.stalled) resumeStalled();
    requestFrame();
    return true;
  }

  // The play of this same unit on screen, unless another screen has the title by now.
  function playingUnitId(req) {
    var p = state.player;
    return p && p.active && !p.detached && !p.yielded && p.mediaId === req.media_id &&
      p.season == req.season && p.episode == req.episode ? p.playbackId : "";
  }

  // A play the TV will not start. If the one it was to replace is still on screen, that one gets
  // the playhead back. Once anything newer plays, the lease is no longer this reply's to give.
  function dropReply(reply, replaced, viewer) {
    if (!reply) return;
    var p = state.player;
    var kept = replaced && reply.playback_id && p && p.active && !p.detached && p.playbackId === replaced;
    state.brain.releaseStream(reply.lease_id, false, viewer, kept ? reply.playback_id : undefined);
  }

  // A recovery whose reply cannot be played. If its source is about to give way to the previous
  // one, that swap has to name this newest lease, so nothing is given back first.
  function dropUnplayable(reply, opts, replaced, viewer) {
    if (opts.isRecovery && reply && reply.playback_id && state.rollback.armed()) {
      state.player.unstartedId = reply.playback_id;
      replaced = "";
    }
    dropReply(reply, replaced, viewer);
  }

  function launchStreamCandidate(opts) {
    var brain = state.brain;
    var viewer = brain.viewer;
    var gen = opts.gen || state.playGen;
    var session = playerSession();
    var checkGen = opts.recoveryHold ? opts.recoveryHold.checkGen : 0;
    // A pick made since restarted the hold's check, so this one no longer speaks for it.
    function overtaken() {
      return !!opts.recoveryHold && checkGen !== opts.recoveryHold.checkGen;
    }
    function stillWanted() {
      if (opts.isRecovery) {
        if (session !== playerSession() || overtaken()) return false;
        var activeHold = opts.recoveryHold;
        if (activeHold) {
          if (state.recoveryHold !== activeHold || activeHold.paused || activeHold.expired) {
            return false;
          }
          if (Date.now() - activeHold.sinceMs >= 600000) {
            expireRecoveryHold(activeHold);
            return false;
          }
        }
        if (activeHold) {
          return !document.hidden && !switchPending() && !holdIsStale(activeHold) && viewer === brain.viewer;
        }
        return gen === state.playGen && viewer === brain.viewer && !(state.player && state.player.yielded);
      }
      // A next part waits for the player rather than playGen, which opening Sources moves on.
      if (opts.continues) {
        return session === playerSession() && viewer === brain.viewer && (opts.manualChoice || gen === state.automaticGen);
      }
      return currentStart(gen, opts.manualChoice) && viewer === brain.viewer &&
        !(opts.isFallback && state.player.yielded);
    }
    // A hold whose recovery came at the wrong moment tries again.
    function unwanted() {
      if (stillWanted()) return false;
      if (opts.continues && session === playerSession()) stopBetweenParts();
      if (!overtaken()) scheduleRecoveryCheck(opts.recoveryHold);
      return true;
    }
    // A retry answered after Pause or Home starts nothing. Its source waits in a hold for Play.
    function parked() {
      return !!opts.isRecovery && !opts.recoveryHold && !watching() &&
        enterRecoveryHold("", { pos: opts.startSecs || 0, playbackId: opts.expectedPlaybackId || "" });
    }
    var cand = opts.candidate || null;
    var req = playRequest(opts);
    if (cand && cand.season_pin) state.fallbackQueue = [];
    if (opts.expectedPlaybackId) {
      req.expected_playback_id = opts.expectedPlaybackId;
      req.switch_seq = ++state.switchSeq;
    }
    var replaced = opts.isRecovery ? opts.expectedPlaybackId : playingUnitId(req);
    var fence = opts.continues ? state.player.playbackId : opts.isSwitch && replaced;
    if (fence) {
      // Exact, so a slow reply can never retire a newer play. The Brain may still hold an
      // earlier switch from this same play that was dropped or lost: this later one replaces it.
      req.expected_playback_id = fence;
      req.strict_expected_playback_id = true;
      req.switch_seq = ++state.switchSeq;
    }
    function settled() {
      if (state.pendingSwitch === gen) state.pendingSwitch = 0;
      if (opts.recoveryHold && !overtaken()) opts.recoveryHold.resuming = false;
    }
    return brain.playStream(req)
      .then(function (reply) {
        settled();
        // Stale or cancelled play: release minted lease immediately and abort
        if (unwanted() || parked()) {
          dropReply(reply, replaced, viewer);
          return;
        }
        hideToast();
        var url = playableUrl(reply, opts);
        var unconfirmed = cand && cand.season_pin && (!url || !confirmsPrint(cand, req, reply));
        if (unconfirmed || !url) {
          if (opts.recoveryHold && state.recoveryHold === opts.recoveryHold) clearRecoveryHold();
          dropUnplayable(reply, opts, replaced, viewer);
          if (opts.isRecovery && sourceFailed("start")) return;
          if (unconfirmed) failPinnedEpisode();
          else failStreamCandidate(cand, null, opts.startSecs || 0);
          return;
        }
        var started = startPlayer(opts, req, reply, url, viewer);
        var attached = playerSession();
        return started.then(function () {
          if (attached !== playerSession() || viewer !== brain.viewer || (!opts.recoveryHold && !opts.continues && gen !== state.playGen)) return;
          clearRecoveryHold();
          state.automaticGen = null;
          loadPlaybackQueueForEpisode(opts.mediaId, opts.season, opts.episode, (reply && reply.playback_id) || "", opts.partId, opts.displaySeason);
          pushWsDeviceState();
        }, function (err) {
          // start() rejects an unusable URL before the player takes the lease.
          dropUnplayable(reply, opts, replaced, viewer);
          throw err;
        });
      }, function (err) {
        settled();
        throw err;
      })
      .catch(function (err) {
        if (unwanted()) return;
        if (err && err.code === "SUPERSEDED") {
          cancelRollback();
          clearRecoveryHold();
          state.fallbackQueue = [];
          if (state.player && state.player.active) state.player.setYielded(true);
          showToast("Playback moved to another device");
          return;
        }
        if (parked()) return;
        // Only the connection is worth waiting for. A reply that cannot be played stays so.
        if (opts.isRecovery && err && (err.networkError || err.timeout || err.code === "BRAIN_NO_INTERNET")) {
          if (err.code === "BRAIN_NO_INTERNET" && revertOnOutage()) return;
          var recLayer = state.lanUp === false ? "A" : (err.code === "BRAIN_NO_INTERNET" ? "C" : "B");
          enterRecoveryHold(recLayer, {
            pos: opts.startSecs || 0,
            playbackId: opts.expectedPlaybackId || "",
            sinceMs: opts.sinceMs
          });
          return;
        }
        if (opts.isRecovery && sourceFailed("start")) return;
        // A settings change can invalidate even a learning-only offer.
        // Never spend a grab on a different source from that stale list.
        if (err && err.code === "PIN_CONFLICT") {
          if (opts.recoveryHold) clearRecoveryHold();
          state.fallbackQueue = [];
          state.resolvedSources = null;
          settleFailedPlay(state.player, null);
          showToast("This choice has changed. Open Sources again.");
          return;
        }
        if (opts.recoveryHold && state.recoveryHold === opts.recoveryHold) clearRecoveryHold();
        if (cand && cand.season_pin) {
          failPinnedEpisode();
          return;
        }
        failStreamCandidate(cand, err, opts.startSecs || 0);
      });
  }

  // A pinned episode is terminal even when an addon tried it as a backup.
  // Drop the broken video left on screen, but keep a healthy current play.
  function failPinnedEpisode() {
    settleFailedPlay(state.player, null);
    showToast("Could not confirm the pinned episode. Choose a source.");
  }

  // A play failed: narrow the queue by what the brain said, try the next source, and when
  // nothing is left, clear a dead video element and say why.
  function failStreamCandidate(cand, err, pos) {
    var code = err && err.code ? err.code : null;
    // Every source of a blocked title is blocked too: stop, don't cycle backups.
    if (contentBlocked(err)) {
      state.fallbackQueue = [];
      showToast(settleFailedPlay(state.player, err));
      return;
    }
    if (code === "BRAIN_NO_INTERNET") {
      // Keep local/adapter backups only; never burn online backups during a WAN outage.
      state.fallbackQueue = (state.fallbackQueue || []).filter(isLocalCandidate);
      if (tryNextFallback(pos)) return;
      showToast(settleFailedPlay(state.player, err));
      return;
    }
    if (err && (err.networkError || err.timeout) && !err.status && !code) {
      // Brain itself is unreachable: do not drain remaining backups.
      showToast(settleFailedPlay(state.player, { serverMessage: "Can\u2019t reach Velvet Brain. Check that it\u2019s awake." }));
      return;
    }
    if (cand && state.fallbackQueue && state.fallbackQueue.length) {
      state.fallbackQueue = pruneFallbackQueue(code, cand, state.fallbackQueue, state.fallbackRetried, err);
    }
    if (tryNextFallback(pos)) return;
    showToast(settleFailedPlay(state.player, err));
  }

  // Nothing is left to try. A fallback started from a video error keeps the failed element up,
  // so it is stopped; a video that is still playing, or held through an outage, stays. Returns
  // the text to show.
  function settleFailedPlay(player, err) {
    if (player && player.betweenParts) player.stop(true);
    else if (player && player.active && !state.recoveryHold && ((player.video && player.video.error) || player.stalled)) {
      player.stop(false);
    }
    return formatPlayError(err);
  }

  function tryNextFallback(currentPos) {
    if (state.fallbackMeta && state.fallbackMeta.viewer !== state.brain.viewer) return false;
    if (currentPos > state.fallbackBestPos) state.fallbackBestPos = currentPos;
    if (state.fallbackQueue && state.fallbackQueue.length > 0 && state.fallbackMeta) {
      var nextCand = state.fallbackQueue.shift();
      var fm = state.fallbackMeta;
      state.automaticGen = state.playGen;
      showToast("Switching to backup stream…", true);
      launchStreamCandidate({
        gen: state.playGen,
        candidate: nextCand,
        languages: fm.languages,
        mediaId: fm.mediaId,
        partId: fm.partId,
        kind: fm.kind,
        season: fm.season,
        displaySeason: fm.displaySeason,
        episode: fm.episode,
        workId: fm.workId,
        title: fm.title,
        part: fm.parts && fm.parts[nextCand.id],
        startSecs: state.fallbackBestPos,
        protectBookmark: fm.protectBookmark,
        isFallback: true
      });
      return true;
    }
    hideToast();
    return false;
  }

  // ---------------- Search (latest query wins + Home rail preservation + Recall Hops) ----------------
  function cancelSearch() {
    state.searchSeq += 1;
    var ctl = state.searchAbort;
    state.searchAbort = null;
    if (ctl) {
      try { ctl.abort(); } catch (_) {}
    }
  }

  function runSearch(q) {
    cancelSearch();
    var seq = state.searchSeq;
    var ctl = typeof AbortController === "function" ? new AbortController() : null;
    state.searchAbort = ctl;
    var sig = ctl ? ctl.signal : undefined;
    Promise.all([
      state.brain.searchRaw(q, sig),
      state.brain.recallRaw(q, sig).catch(function () { return null; })
    ])
      .then(function (parts) {
        if (seq !== state.searchSeq) return;
        state.searchAbort = null;
        var composed = root.VelvetBrain.composeSearchHomeSnapshot(state.lastHomeRaw, parts[0], parts[1]);
        feedHome(composed);
        requestFrame();
      })
      .catch(function () {
        if (seq === state.searchSeq) state.searchAbort = null;
      });
  }

  // ---------------- Retained DOM Reconcilers (Zero innerHTML) ----------------
  function applySnapshots(patch) {
    if (patch.chrome && patch.chrome.saved_toast && !(state.snapshots.chrome && state.snapshots.chrome.saved_toast)) {
      showToast(patch.chrome.saved_toast);
    }
    var wasChoosing = state.snapshots.overlays && state.snapshots.overlays.choice;
    for (var k in patch) {
      if (Object.prototype.hasOwnProperty.call(patch, k)) {
        state.snapshots[k] = patch[k];
      }
    }
    // Watching opens the viewer picker from the drawer or the player.
    // Refresh on entry, never on focus moves, confirmation or the reply.
    if (!wasChoosing && patch.overlays && patch.overlays.choice &&
        ((state.snapshots.chrome && state.snapshots.chrome.drawer_open) || (state.player && state.player.active)) &&
        state.brain.viewer.id && !state.profileBusy) syncProfiles();
    if (patch.chrome !== undefined) renderChrome(patch.chrome);
    if (patch.browse !== undefined) renderBrowse(patch.browse);
    if (patch.grid !== undefined) renderGrid(patch.grid);
    if (patch.hero !== undefined) renderHero(patch.hero);
    if (patch.detail !== undefined) renderDetail(patch.detail);
    if (patch.series !== undefined) renderSeries(patch.series);
    if (patch.picker !== undefined) renderPicker(patch.picker);
    if (patch.overlays !== undefined) renderOverlays(patch.overlays);
    if (patch.playback !== undefined) renderPlayback(patch.playback);
    if (patch.settings !== undefined) renderSettings(patch.settings);
    if (patch.search !== undefined) renderSearch(patch.search);
    if (patch.wall !== undefined) renderWall(patch.wall);
    if (patch.collection !== undefined) renderCollection(patch.collection);
    renderHints();
  }

  // ---------------- Artwork pipeline (focused art first, posters windowed) ----------------
  var art = {
    bdSlots: null,
    bdLive: -1,
    bdShown: "",
    bdWant: null,
    bdGen: 0,
    bdTimer: 0,
    bdSettleTimer: 0,
    bdFadeUntil: 0,
    logoSlot: null,
    logoLoaded: "",
    logoWant: null,
    logoGen: 0,
    logoTimer: 0,
    seen: {},
    seenCount: 0,
    queue: [],
    inflight: 0,
    holds: 0,
    holdUntil: 0,
    holdTimer: 0,
    row: -1,
    reducedMotion: false
  };

  function artSlots() {
    if (!art.bdSlots) {
      art.bdSlots = [
        { el: $("backdrop-a"), token: 0, done: null },
        { el: $("backdrop-b"), token: 0, done: null }
      ];
      art.logoSlot = { el: $("hero-clearlogo"), token: 0, done: null };
    }
    return art.bdSlots;
  }

  function markSeen(url) {
    if (art.seen[url]) return;
    if (art.seenCount >= 256) {
      art.seen = {};
      art.seenCount = 0;
    }
    art.seen[url] = true;
    art.seenCount += 1;
  }

  function decodeArt(slot, url, done) {
    var img = slot.el;
    var token = ++slot.token;
    var stale = slot.done;
    slot.done = done;
    if (stale) stale(false);

    function finish(ok) {
      if (slot.token !== token || !slot.done) return;
      var cb = slot.done;
      slot.done = null;
      img.onload = img.onerror = null;
      cb(ok);
    }

    try { img.decoding = "async"; } catch (_) {}
    img.onload = img.onerror = null;
    if (typeof img.decode === "function") {
      img.src = url;
      var pending = null;
      try { pending = img.decode(); } catch (_) { pending = null; }
      if (pending && typeof pending.then === "function") {
        pending.then(function () { finish(true); }, function () {
          finish(img.complete && img.naturalWidth > 0);
        });
        return;
      }
    }
    img.onload = function () { finish(true); };
    img.onerror = function () { finish(false); };
    img.src = url;
  }

  function holdPrefetch() {
    art.holds += 1;
    art.holdUntil = Date.now() + 1500;
  }

  function releasePrefetch() {
    if (art.holds > 0) art.holds -= 1;
    pumpArtQueue();
  }

  function backdropFadeMs() {
    return art.reducedMotion ? 0 : TUNE.backdropFadeMs;
  }

  function settleBackdropLayers() {
    if (art.bdSettleTimer) {
      clearTimeout(art.bdSettleTimer);
      art.bdSettleTimer = 0;
    }
    var slots = artSlots();
    for (var i = 0; i < slots.length; i++) {
      if (i !== art.bdLive) slots[i].el.classList.remove("leaving");
    }
  }

  var ART_RETRY_BACKOFF_MS = [2000, 8000, 30000];

  function requestBackdrop(path) {
    var url = path ? state.brain.resolveArtUrl(path, "backdrop") : "";
    if (url === art.bdWant) return;
    art.bdWant = url;
    art.bdGen += 1;
    art.bdRetries = 0;
    if (art.bdTimer) {
      clearTimeout(art.bdTimer);
      art.bdTimer = 0;
    }
    if (url === art.bdShown) return;
    var gen = art.bdGen;
    var delay = art.bdShown ? Math.max(TUNE.backdropDebounceMs, art.bdFadeUntil - Date.now()) : 0;
    art.bdTimer = setTimeout(function () {
      art.bdTimer = 0;
      commitBackdrop(url, gen);
    }, delay);
  }

  function commitBackdrop(url, gen) {
    if (gen !== art.bdGen) return;
    var slots = artSlots();
    settleBackdropLayers();
    if (!url) {
      if (art.bdLive >= 0) slots[art.bdLive].el.classList.remove("live");
      art.bdLive = -1;
      art.bdShown = "";
      return;
    }
    var idx = art.bdLive === 0 ? 1 : 0;
    var slot = slots[idx];
    holdPrefetch();
    decodeArt(slot, url, function (ok) {
      releasePrefetch();
      if (gen !== art.bdGen) return;
      if (!ok) {
        var attempt = art.bdRetries || 0;
        if (attempt < ART_RETRY_BACKOFF_MS.length) {
          art.bdRetries = attempt + 1;
          art.bdTimer = setTimeout(function () {
            art.bdTimer = 0;
            commitBackdrop(url, gen);
          }, ART_RETRY_BACKOFF_MS[attempt]);
        } else {
          // Allow refocusing this item later to retry cleanly.
          art.bdWant = "";
        }
        return;
      }
      art.bdRetries = 0;
      var prev = art.bdLive;
      if (prev >= 0) {
        var out = slots[prev].el;
        out.classList.remove("live");
        out.classList.add("leaving");
      }
      slot.el.classList.add("live");
      art.bdLive = idx;
      art.bdShown = url;
      markSeen(url);
      var fade = backdropFadeMs();
      art.bdFadeUntil = Date.now() + fade;
      art.bdSettleTimer = setTimeout(settleBackdropLayers, fade + 40);
    });
  }

  function requestHeroLogo(path) {
    var url = path ? state.brain.resolveArtUrl(path, "clearlogo") : "";
    if (url === art.logoWant) return;
    artSlots();
    art.logoWant = url;
    art.logoGen += 1;
    art.logoRetries = 0;
    if (art.logoTimer) {
      clearTimeout(art.logoTimer);
      art.logoTimer = 0;
    }
    if (url && url === art.logoLoaded) {
      setHidden("hero-logo-wrap", false);
      setHidden("hero-title", true);
      return;
    }
    setHidden("hero-logo-wrap", true);
    setHidden("hero-title", false);
    if (!url) return;
    var gen = art.logoGen;
    function loadLogo() {
      art.logoTimer = 0;
      if (gen !== art.logoGen) return;
      art.logoLoaded = "";
      holdPrefetch();
      decodeArt(art.logoSlot, url, function (ok) {
        releasePrefetch();
        if (gen !== art.logoGen) return;
        if (!ok) {
          var attempt = art.logoRetries || 0;
          if (attempt < ART_RETRY_BACKOFF_MS.length) {
            art.logoRetries = attempt + 1;
            art.logoTimer = setTimeout(loadLogo, ART_RETRY_BACKOFF_MS[attempt]);
          } else {
            art.logoWant = "";
          }
          return;
        }
        art.logoRetries = 0;
        art.logoLoaded = url;
        markSeen(url);
        setHidden("hero-logo-wrap", false);
        setHidden("hero-title", true);
      });
    }
    art.logoTimer = setTimeout(loadLogo, art.seen[url] ? 0 : TUNE.backdropDebounceMs);
  }

  function startPoster(rec, counted) {
    var img = rec.img;
    if (!img) return;
    if (rec.retryTimer) {
      clearTimeout(rec.retryTimer);
      rec.retryTimer = 0;
    }
    rec.state = 2;
    var open = true;
    var finish = function (ok) {
      if (!open) return;
      open = false;
      if (watchdog) clearTimeout(watchdog);
      img.onload = img.onerror = null;
      if (counted) {
        art.inflight -= 1;
        pumpArtQueue();
      }
      if (ok) {
        rec.retries = 0;
        return;
      }
      rec.state = 0;
      var attempt = rec.retries || 0;
      if (attempt < ART_RETRY_BACKOFF_MS.length && rec.img === img) {
        rec.retries = attempt + 1;
        var gridSnapshot = state.gridArt;
        rec.retryTimer = setTimeout(function () {
          rec.retryTimer = 0;
          if (state.gridArt !== gridSnapshot || rec.state !== 0 || rec.img !== img) return;
          startPoster(rec, false);
        }, ART_RETRY_BACKOFF_MS[attempt]);
      }
    };
    var watchdog = counted ? setTimeout(function () { finish(false); }, 8000) : 0;
    if (counted) art.inflight += 1;
    img.onload = function () { finish(true); };
    img.onerror = function () { finish(false); };
    // Clear src before retrying the same URL so WebKit/Blink fires a fresh request.
    if ((rec.retries || 0) > 0 && img.getAttribute("src") === rec.url) {
      img.removeAttribute("src");
    }
    img.src = rec.url;
  }

  function pumpArtQueue() {
    if (art.holds > 0) {
      var wait = art.holdUntil - Date.now();
      if (wait > 0) {
        if (!art.holdTimer) {
          art.holdTimer = setTimeout(function () {
            art.holdTimer = 0;
            pumpArtQueue();
          }, wait);
        }
        return;
      }
      art.holds = 0;
    }
    while (art.inflight < TUNE.artPrefetchConcurrency && art.queue.length) {
      var rec = art.queue.shift();
      if (rec.state === 1) startPoster(rec, true);
    }
  }

  function updateArtWindow(focusIdx, force) {
    var recs = state.gridArt;
    var n = recs.length;
    var cols = state.gridLandscape ? 3 : posterMetrics().cols;
    var row = Math.floor(Math.max(0, focusIdx) / cols);
    if (!force && row === art.row) return;
    var down = row >= art.row;
    art.row = row;
    var i;
    var rec;
    for (i = 0; i < art.queue.length; i++) {
      if (art.queue[i].state === 1) art.queue[i].state = 0;
    }
    art.queue.length = 0;
    if (!n) return;

    var from = Math.max(0, (row - 1) * cols);
    var to = Math.min(n, (row + 2) * cols);
    for (i = from; i < to; i++) {
      rec = recs[i];
      if (rec && rec.img && rec.state !== 2) startPoster(rec, false);
    }
    var below = Math.min(n, to + (down ? TUNE.posterRowsAhead : TUNE.posterRowsBehind) * cols);
    var above = Math.max(0, from - (down ? TUNE.posterRowsBehind : TUNE.posterRowsAhead) * cols);
    var lead = [];
    var trail = [];
    for (i = to; i < below; i++) {
      rec = recs[i];
      if (rec && rec.img && rec.state === 0) lead.push(rec);
    }
    for (i = from - 1; i >= above; i--) {
      rec = recs[i];
      if (rec && rec.img && rec.state === 0) trail.push(rec);
    }
    var ordered = down ? lead.concat(trail) : trail.concat(lead);
    for (i = 0; i < ordered.length; i++) {
      ordered[i].state = 1;
      art.queue.push(ordered[i]);
    }
    pumpArtQueue();
  }

  // ---------------- Chrome & Drawer ----------------
  function renderChrome(c) {
    if (!c) return;
    setText("clock-label", c.clock || "");
    setText("osd-clock", c.clock || "");
    setText("drawer-brain-name", c.brain_name || state.brain.brainName || "Velvet Brain");
    requestBackdrop(c.backdrop);

    var items = c.drawer_items || [];
    var structKey = "";
    var activeKey = "";
    var i;
    for (i = 0; i < items.length; i++) {
      structKey += items[i].id + ":" + items[i].label + "|";
      if (items[i].active) activeKey += i + ",";
    }
    if (structKey === state._drawerKey && activeKey === state._drawerActiveKey) return;

    var nav = $("drawer-nav");
    var FZ = ABI.FocusZone;
    if (structKey !== state._drawerKey) {
      clearEl(nav);
      var sepInserted = false;
      for (i = 0; i < items.length; i++) {
        var d = items[i];
        var profile = !!d.profile || d.id === ABI.DRAWER_PROFILE_ID;
        var minor = profile || d.id === ABI.Section.search || d.id === ABI.Section.settings;
        if (minor && !sepInserted) {
          sepInserted = true;
          nav.appendChild(makeEl("div", "drawer-sep"));
        }
        var el = makeEl("div", "drawer-item" + (minor ? " minor" : "") + (profile ? " drawer-profile" : "") + (d.active ? " active" : ""));
        if (profile) el.appendChild(makeEl("span", "drawer-profile-label", d.label));
        else el.textContent = d.label;
        el.dataset.z = String(FZ.drawer);
        el.dataset.i = String(i);
        nav.appendChild(el);
      }
    } else {
      var navKids = nav.querySelectorAll(".drawer-item");
      for (i = 0; i < items.length && i < navKids.length; i++) {
        navKids[i].classList.toggle("active", !!items[i].active);
      }
    }
    state._drawerKey = structKey;
    state._drawerActiveKey = activeKey;
  }

  // ---------------- Hero & Browse ----------------
  var heroMetaSlots = null;

  function fillHeroMeta(parts, endsAt) {
    var i;
    if (!heroMetaSlots) {
      heroMetaSlots = [];
      var metaEl = $("hero-meta");
      clearEl(metaEl);
      for (i = 0; i < 6; i++) {
        var sep = makeEl("span", "hero-meta-sep", "·");
        var val = makeEl("span", "");
        sep.hidden = true;
        val.hidden = true;
        metaEl.appendChild(sep);
        metaEl.appendChild(val);
        heroMetaSlots.push({ sep: sep, val: val, text: "", shown: false, sepShown: false, ends: false });
      }
    }
    var n = parts.length;
    for (i = 0; i < heroMetaSlots.length; i++) {
      var slot = heroMetaSlots[i];
      var isEnds = !!endsAt && i === n;
      var show = i < n || isEnds;
      var text = i < n ? parts[i] : (isEnds ? "Ends at " + endsAt : "");
      var sepShow = show && i > 0;
      if (slot.ends !== isEnds) {
        slot.ends = isEnds;
        slot.val.className = isEnds ? "hero-ends-at" : "";
      }
      if (slot.text !== text) {
        slot.text = text;
        slot.val.textContent = text;
      }
      if (slot.shown !== show) {
        slot.shown = show;
        slot.val.hidden = !show;
      }
      if (slot.sepShown !== sepShow) {
        slot.sepShown = sepShow;
        slot.sep.hidden = !sepShow;
      }
    }
  }

  function renderHero(h) {
    if (!h) return;
    var hero = h.item;
    if (!hero) {
      requestHeroLogo(null);
      setText("hero-title", "");
      setText("hero-overview", "");
      fillHeroMeta([], null);
      return;
    }
    setText("hero-title", hero.title || "");
    requestHeroLogo(hero.clearlogo);
    var metaParts = [];
    if (hero.year) metaParts.push(String(hero.year));
    if (hero.certification) metaParts.push(hero.certification);
    if (hero.runtime_mins) {
      var hrs = Math.floor(hero.runtime_mins / 60);
      var mins = hero.runtime_mins % 60;
      metaParts.push(hrs > 0 ? (hrs + "h " + mins + "m") : (mins + "m"));
    }
    if (hero.rating && hero.rating > 0.1) metaParts.push(hero.rating.toFixed(1));
    if (h.up_next_label) metaParts.push(h.up_next_label);
    else if (hero.print_ready) metaParts.push("4K ready");
    fillHeroMeta(metaParts, h.ends_at);
    setText("hero-overview", hero.overview || "");
  }

  function scrollCategoryStripTo(idx) {
    var stripEl = $("category-strip");
    if (!stripEl || !stripEl.children.length) return;
    var child = stripEl.children[idx];
    if (!child) return;
    var wrapW = WALL_TRACK_W;
    var rightEdge = child.offsetLeft + child.offsetWidth;
    var shift = 0;
    if (rightEdge > wrapW - 80) {
      shift = Math.min(Math.max(0, stripEl.scrollWidth - wrapW), Math.max(0, child.offsetLeft - 140));
    }
    setTransform("category-strip", "translate3d(" + (-shift) + "px, 0, 0)");
  }

  function posterMetrics(sizeKey) {
    var L = ABI.LAYOUT;
    var sizes = L.POSTER_SIZES || null;
    var key = sizeKey || state.posterSize || "regular";
    if (sizes && sizes[key]) return sizes[key];
    if (sizes && sizes.regular) return sizes.regular;
    return { cols: 6, w: L.POSTER_W, h: L.POSTER_H, gap_x: 41.6, row_gap: 40, row_pitch: L.POSTER_ROW_PITCH };
  }

  function applyPosterSize(size) {
    var sizes = ABI.LAYOUT.POSTER_SIZES || null;
    var next = (sizes && sizes[size]) ? size : (size === "compact" ? "compact" : "regular");
    if (state.posterSize === next) return;
    var prevFocus = state.focusIdx;
    state.posterSize = next;
    state.focusIdx = -1;
    state.lampSize = "";
    var pm = posterMetrics(next);
    var de = document.documentElement;
    if (de) {
      if (next === "regular") de.removeAttribute("data-poster-size");
      else de.setAttribute("data-poster-size", next);
      if (pm.cols === 6) de.removeAttribute("data-poster-cols");
      else de.setAttribute("data-poster-cols", String(pm.cols));
      if (de.style && de.style.setProperty) {
        de.style.setProperty("--poster-w", pm.w + "px");
        de.style.setProperty("--poster-h", pm.h + "px");
        de.style.setProperty("--poster-gap-x", pm.gap_x + "px");
        de.style.setProperty("--poster-gap-y", pm.row_gap + "px");
      }
    }
    if (state.gridArt && state.gridArt.length) {
      updateArtWindow(prevFocus >= 0 ? prevFocus : 0, true);
    }
  }

  var PLACE_GAP = 14;

  // A library can be called anything; its tab is not as wide as that.
  function tabText(label) {
    return label.length > 26 ? label.slice(0, 25).replace(/[\uD800-\uDBFF\s]+$/, "") + "…" : label;
  }

  // Every library can have a tab. When they don't fit, the whole ones around the open tab are
  // shown, and Sort and Filter keep their place. A bar that is not on screen has no widths to go
  // by, so applyFrameBlock fits it once it is.
  function fitTabs(bar, count, active) {
    state._tabsNeedFit = !(bar.clientWidth > 0);
    if (state._tabsNeedFit) return;
    var kids = bar.children;
    var i;
    for (i = 0; i < count; i++) kids[i].hidden = false;
    if (!(bar.scrollWidth > bar.clientWidth) || !(active < count)) return;
    var room = bar.clientWidth;
    for (i = count; i < kids.length; i++) room -= kids[i].offsetWidth + 14;
    showAround(kids, count, active, room, 16);
  }

  // The places in Collections are in a row of their own, and fitted the same way.
  function fitPlaces(row, active) {
    var wrap = $("category-strip-wrap");
    state._placesNeedFit = !(wrap.clientWidth > 0);
    if (state._placesNeedFit) return;
    for (var i = 0; i < row.children.length; i++) row.children[i].hidden = false;
    // The last one has a gap after it too.
    if (active < row.children.length) showAround(row.children, row.children.length, active, wrap.clientWidth + PLACE_GAP, PLACE_GAP);
  }

  // Hides all but the whole items around the active one that fit, as windowAround of ui.zig does.
  function showAround(kids, count, active, room, gap) {
    var i;
    var width = function (at) { return kids[at].offsetWidth + gap; };
    var first = active;
    var last = active + 1;
    room -= width(active);
    while (first > 0 || last < count) {
      var back = first > 0 && (last === count || last > active + 1);
      room -= width(back ? first - 1 : last);
      if (room < 0) break;
      if (back) first -= 1;
      else last += 1;
    }
    for (i = 0; i < count; i++) kids[i].hidden = i < first || i >= last;
  }

  function renderBrowse(b) {
    if (!b) return;
    if (b.poster_size) applyPosterSize(b.poster_size);
    var FZ = ABI.FocusZone;

    var tabBar = $("tab-bar");
    var tabs = b.tabs || [];
    var filter = b.library_filter;
    var sortSuffix = b.library_sort ? ("|sort:" + b.library_sort + ":" + (b.library_sort_label || b.library_sort)) : "";
    if (filter) sortSuffix += "|filter:" + !!filter.active + ":" + filter.label;
    var tabKey = tabs.map(function (t) { return t.id + ":" + t.label; }).join("|") + sortSuffix;
    if (tabKey !== state._browseTabKey) {
      state._browseTabKey = tabKey;
      clearEl(tabBar);
      for (var ti = 0; ti < tabs.length; ti++) {
        var t = tabs[ti];
        var tEl = makeEl("div", "tab-item" + (t.id === b.tab ? " active" : ""), tabText(t.label));
        tEl.dataset.z = String(FZ.top_tabs);
        tEl.dataset.i = String(ti);
        tabBar.appendChild(tEl);
      }
      if (b.library_sort) {
        var sortEl = makeEl(
          "div",
          "tab-sort" + (b.library_sort_focused ? " focused" : ""),
          "Sort: " + (b.library_sort_label || (b.library_sort === "az" ? "A–Z" : "Recent"))
        );
        sortEl.dataset.z = String(FZ.top_tabs);
        sortEl.dataset.i = String(tabs.length);
        tabBar.appendChild(sortEl);
      }
      if (filter) {
        var filterEl = makeEl("div", "tab-sort tab-filter" + (filter.active ? " active" : "") +
          (filter.focused ? " focused" : ""), filter.label);
        filterEl.dataset.z = String(FZ.top_tabs);
        filterEl.dataset.i = String(tabs.length + 1);
        tabBar.appendChild(filterEl);
      }
      fitTabs(tabBar, tabs.length, b.tab);
    } else {
      var tabKids = tabBar.children;
      for (var tj = 0; tj < tabs.length && tj < tabKids.length; tj++) {
        tabKids[tj].classList.toggle("active", tabs[tj].id === b.tab);
      }
      if (b.library_sort && tabKids[tabs.length]) {
        tabKids[tabs.length].classList.toggle("focused", !!b.library_sort_focused);
      }
      if (filter && tabKids[tabs.length + 1]) {
        tabKids[tabs.length + 1].classList.toggle("focused", !!filter.focused);
      }
      if (state._browseTab !== b.tab) fitTabs(tabBar, tabs.length, b.tab);
    }
    state._browseTab = b.tab;

    var stripWrap = $("category-strip-wrap");
    var stripEl = $("category-strip");
    var vpEl = $("wall-viewport");
    var strip = b.strip || [];
    // In Library the strip is the row of folders and smart playlists in Collections.
    var places = !!b.library_sort;
    var stripKey = (places ? "places|" : "") + strip.map(function (sw) { return sw.label; }).join("|");
    var stripMoved = stripKey !== state._browseStripKey || state._browseStrip !== b.strip_idx;
    state._browseStrip = b.strip_idx;
    if (stripKey !== state._browseStripKey) {
      state._browseStripKey = stripKey;
      clearEl(stripEl);
      if (strip.length > 0) {
        stripWrap.hidden = false;
        vpEl.classList.add("has-strip");
        for (var si = 0; si < strip.length; si++) {
          var sw = makeEl("div", (places ? "strip-place" : "strip-word") + (si === b.strip_idx ? " active" : ""), strip[si].label);
          sw.dataset.z = String(FZ.category_strip);
          sw.dataset.i = String(si);
          stripEl.appendChild(sw);
        }
      } else {
        stripWrap.hidden = true;
        vpEl.classList.remove("has-strip");
      }
    } else if (strip.length > 0) {
      var stripKids = stripEl.children;
      for (var sj = 0; sj < strip.length && sj < stripKids.length; sj++) {
        stripKids[sj].classList.toggle("active", sj === b.strip_idx);
      }
    }
    if (strip.length > 0 && places) {
      setTransform("category-strip", "translate3d(0px, 0, 0)");
      if (stripMoved) fitPlaces(stripEl, b.strip_idx || 0);
    } else {
      state._placesNeedFit = false;
      if (strip.length > 0) scrollCategoryStripTo(b.strip_idx || 0);
    }

    updateWallEmpty();
  }

  function updateWallEmpty() {
    var b = state.snapshots.browse;
    if (!b) return;
    if (state.gridCards.length > 0) {
      setHidden("wall-empty", true);
      return;
    }
    var title;
    var body;
    // The empty wall stands in for its tab while OK there clears the filters.
    var noMatch = b.library_no_match;
    var target = $("wall-empty").dataset;
    if (noMatch) {
      target.z = String(ABI.FocusZone.top_tabs);
      target.i = String(b.tab);
    } else {
      delete target.z;
      delete target.i;
    }
    var sec = state.core.u32("section");
    var saved = sec === ABI.Section.saved;
    var library = sec === ABI.Section.library;
    // The snapshot carries positions. Newly Ready shifts History one place.
    var current = b.tabs && b.tabs[b.tab];
    var history = current ? current.label === "History" : (!library && b.tab === ABI.FilterTab.history);
    var libCw = library && current && current.label === "Continue Watching";
    if (noMatch) {
      title = noMatch.title;
      body = noMatch.body;
    } else if (b.loading || !b.initial_loaded) {
      title = "Loading…";
      body = "Fetching titles from your Velvet Brain.";
    } else if (b.failed) {
      title = "Nothing came back";
      body = "Press OK to try again or check your Brain connection in Settings.";
    } else if (b.guest && (saved || history || libCw || (!library && b.tab === ABI.FilterTab.continue_watching))) {
      title = "Watching as Guest";
      body = saved ? "Switch profiles to save titles for later." : "Switch profiles to keep your place and watch history.";
    } else if (saved) {
      title = "Nothing saved here yet";
      body = "Choose Save on a film or series to find it here.";
    } else if (library) {
      var place = (b.strip || [])[b.strip_idx];
      if (libCw) {
        title = "Nothing in progress";
        body = "Start something from All, Movies or TV Shows.";
      } else if (place && place.id) {
        title = "Nothing on this shelf right now";
        body = "Titles show up here once they match this playlist.";
      } else {
        title = "Your library is empty";
        body = "Scan a local folder or sync a media server from Velvet setup to see titles here.";
      }
    } else if (b.tonight_lens === "ends_before" && b.lights_out_empty) {
      title = b.lights_out_empty;
      body = "Adjust Lights out in Settings › Playback for later screenings.";
    } else if (b.tab === ABI.FilterTab.continue_watching) {
      title = "Nothing in progress";
      body = "Start a film or episode and it will wait for you right here.";
    } else {
      title = "Nothing here yet";
      body = "Try another tab or section from the drawer.";
    }
    setText("empty-title", title);
    setText("empty-body", body);
    setHidden("wall-empty", false);
  }

  function fillCard(card, idx, it, landscape) {
    var FZ = ABI.FocusZone;
    card.className = (landscape ? "card-landscape" : "card-poster") + (card === state.focusCard ? " focused" : "");
    clearEl(card);

    var artPath = landscape ? (it.landscape || it.backdrop || it.poster) : (it.poster || it.backdrop);
    var portrait = landscape && !it.landscape && !it.backdrop && !!it.poster;
    var artUrl = state.brain.resolveArtUrl(artPath, landscape && !portrait ? "backdrop" : "poster");
    var rec = { url: artUrl, img: null, state: 0 };
    if (artUrl) {
      var img = makeEl("img", portrait ? "card-img card-portrait" : "card-img");
      img.alt = "";
      try { img.decoding = "async"; } catch (_) {}
      card.appendChild(img);
      rec.img = img;
    }
    if (landscape || !it.poster_has_title || !artUrl) {
      var scrim = makeEl("div", "card-title-scrim");
      scrim.appendChild(makeEl("div", "card-title", it.title));
      if (landscape && it.progress) {
        var sub = [];
        if (it.progress.season != null && it.progress.episode) sub.push(episodeTag(it.progress.season, it.progress.episode));
        if (it.progress.dur && it.progress.pos) {
          var leftMins = Math.max(1, Math.round((it.progress.dur - it.progress.pos) / 60));
          sub.push(leftMins + "m left");
        }
        if (sub.length) scrim.appendChild(makeEl("div", "card-sub", sub.join(" · ")));
      }
      card.appendChild(scrim);
    }
    if (it.progress && !it.progress.watched && it.progress.percent > 1 && it.progress.percent < 98) {
      var pill = makeEl("div", "card-progress-pill");
      var fill = makeEl("div", "card-progress-fill");
      fill.style.transform = "scaleX(" + Math.min(1, Math.max(0, it.progress.percent / 100)).toFixed(3) + ")";
      pill.appendChild(fill);
      card.appendChild(pill);
    }
    if (!landscape && it.watched) card.appendChild(makeEl("div", "card-watched"));
    card.dataset.z = String(FZ.content_grid);
    card.dataset.i = String(idx);
    state.gridArt[idx] = rec;
  }

  function renderGrid(g) {
    if (!g) return;
    var items = g.items || [];
    var landscape = !!g.landscape;
    var grid = $("wall-grid");
    var cards = state.gridCards;
    var sigs = state.gridSigs;
    var mode = landscape ? "L" : "P";
    var fresh = null;
    for (var i = 0; i < items.length; i++) {
      var it = items[i];
      var sig = mode + JSON.stringify(it);
      var card = cards[i];
      if (card && sigs[i] === sig) continue;
      if (!card) {
        card = document.createElement("div");
        cards[i] = card;
        if (!fresh) fresh = document.createDocumentFragment();
        fresh.appendChild(card);
      }
      fillCard(card, i, it, landscape);
      sigs[i] = sig;
    }
    if (fresh) grid.appendChild(fresh);
    while (cards.length > items.length) {
      var dead = cards.pop();
      sigs.pop();
      state.gridArt.pop();
      if (dead === state.focusCard) state.focusCard = null;
      grid.removeChild(dead);
    }
    state.gridLandscape = landscape;
    state.focusIdx = -1;
    updateWallEmpty();
    updateArtWindow(state.core.u32("focused_index"), true);
  }

  // ---------------- Detail ----------------
  function renderDetail(d) {
    if (!d || !d.item) {
      stopDetailTrailer();
      return;
    }
    var FZ = ABI.FocusZone;
    var it = d.item;
    var logoWrap = $("detail-logo-wrap");
    var titleEl = $("detail-title");
    if (it.clearlogo) {
      $("detail-clearlogo").src = state.brain.resolveArtUrl(it.clearlogo, "clearlogo");
      logoWrap.hidden = false;
      titleEl.hidden = true;
    } else {
      logoWrap.hidden = true;
      titleEl.hidden = false;
      titleEl.textContent = it.title || "";
    }
    var meta = [];
    if (it.year) meta.push(String(it.year));
    if (it.certification) meta.push(it.certification);
    if (it.runtime_mins) meta.push(it.runtime_mins + " min");
    if (it.rating) meta.push(it.rating.toFixed(1));
    $("detail-meta").textContent = meta.join(" · ");

    var progWrap = $("detail-progress");
    if (it.progress && !it.progress.watched && it.progress.percent > 1 && it.progress.percent < 98) {
      progWrap.hidden = false;
      $("detail-progress-fill").style.transform = "scaleX(" + Math.min(1, Math.max(0, it.progress.percent / 100)).toFixed(3) + ")";
      var pText = "Watched " + fmtTime(it.progress.pos);
      if (it.progress.dur && it.progress.dur > it.progress.pos) {
        pText += " · " + Math.max(1, Math.round((it.progress.dur - it.progress.pos) / 60)) + "m left";
      }
      $("detail-progress-label").textContent = pText;
    } else if (it.progress && it.progress.watched) {
      progWrap.hidden = false;
      $("detail-progress-fill").style.transform = "scaleX(1)";
      $("detail-progress-label").textContent = "Watched";
    } else {
      progWrap.hidden = true;
    }

    $("detail-overview").textContent = it.overview || "";
    setText("detail-radar-summary", d.radar_summary || "");
    setHidden("detail-radar-summary", !d.radar_summary);

    var stageArt = d.stage_art || it.backdrop || it.landscape || it.poster;
    var stageImg = $("detail-stage-img");
    if (stageArt) stageImg.src = state.brain.resolveArtUrl(stageArt, "backdrop");

    var actsEl = $("detail-actions");
    clearEl(actsEl);
    var acts = d.actions || [];
    $("view-detail").classList.toggle("with-radar", !!d.radar_summary);
    $("view-detail").classList.toggle("many-actions", acts.length > 6);
    for (var i = 0; i < acts.length; i++) {
      var fullRow = acts[i].id === "remove_history" || (acts[i].id === "radar" && i % 2 === 0);
      var btn = makeEl("div", "action-btn" + (fullRow ? " full-row" : ""), acts[i].label);
      btn.dataset.z = String(FZ.detail_actions);
      btn.dataset.i = String(i);
      actsEl.appendChild(btn);
    }

    var noteEl = $("detail-history-note");
    if (d.history_error === "remove_failed") {
      noteEl.textContent = "Couldn’t remove from History — press OK to try again.";
      noteEl.hidden = false;
    } else if (d.history_error === "restore_failed") {
      noteEl.textContent = "Couldn’t restore History entry.";
      noteEl.hidden = false;
    } else if (d.history_state === "removed") {
      noteEl.textContent = "Removed from History · Press OK on Undo Remove to restore.";
      noteEl.hidden = false;
    } else {
      noteEl.hidden = true;
    }
    $("detail-overview").classList.toggle("with-history-note", !noteEl.hidden);

    var genresEl = $("detail-genres");
    if (it.genres && it.genres.length) {
      genresEl.textContent = it.genres.slice(0, 4).join(" · ");
      genresEl.hidden = false;
    } else {
      genresEl.hidden = true;
    }

    var connsEl = $("detail-connections");
    clearEl(connsEl);
    var conns = d.connections || [];
    if (conns.length) {
      connsEl.hidden = false;
      for (var c = 0; c < conns.length; c++) {
        var chip = makeEl("div", "conn-chip");
        chip.dataset.z = String(FZ.detail_connections);
        chip.dataset.i = String(c);
        chip.appendChild(makeEl("div", "conn-role", conns[c].role));
        chip.appendChild(makeEl("div", "conn-name", conns[c].name));
        connsEl.appendChild(chip);
      }
    } else {
      connsEl.hidden = true;
    }

    setHidden("detail-extras-wrap", !d.extra_count);
    setText("detail-extras-count", d.extra_count ? d.extra_count + (d.extra_count === 1 ? " extra" : " extras") : "");
    renderClips("detail-extras", d.extras || [], FZ.detail_extras);
  }

  // ---------------- Clips: extras, and the videos behind a folder card ----------------
  // Rows stay in the DOM until one of them changes. Each names its own pointer index.
  function renderClips(id, items, zone) {
    var list = $(id);
    var key = JSON.stringify(items);
    if (list._clipKey === key) return;
    list._clipKey = key;
    setZoneFocus(id, null);
    clearEl(list);
    items.forEach(function (clip) {
      var row = makeEl("div", "clip-row" + (clip.watched ? " watched" : ""));
      row.dataset.z = String(zone);
      row.dataset.i = String(clip.index);
      var still = makeEl("div", "clip-still");
      if (clip.still) {
        var img = makeEl("img", "ep-still");
        img.alt = "";
        img.loading = "lazy";
        img.src = state.brain.resolveArtUrl(clip.still, "backdrop");
        still.appendChild(img);
      } else still.appendChild(makeEl("span", "clip-play", "▶"));
      row.appendChild(still);
      var info = makeEl("div", "clip-info");
      info.appendChild(makeEl("div", "clip-title", clip.title));
      if (clip.meta) info.appendChild(makeEl("div", "clip-meta", clip.meta));
      if (clip.percent > 0) {
        var bar = makeEl("div", "clip-progress");
        var fill = makeEl("div", "ep-progress-fill");
        fill.style.transform = "scaleX(" + Math.min(1, clip.percent / 100).toFixed(3) + ")";
        bar.appendChild(fill);
        info.appendChild(bar);
      }
      row.appendChild(info);
      list.appendChild(row);
    });
  }

  function syncClipFocus(id, active, idx) {
    var rows = $(id).children;
    var at = rows.length ? idx - parseInt(rows[0].dataset.i, 10) : -1;
    setZoneFocus(id, active ? (rows[at] || null) : null);
  }

  function renderCollection(c) {
    if (!c) return renderClips("collection-list", [], 0);
    var FZ = ABI.FocusZone;
    var items = c.items || [];
    setText("collection-title", c.title || "");
    var watched = items.filter(function (clip) { return clip.watched; }).length;
    setText("collection-meta", !items.length ? "" : items.length + (items.length === 1 ? " video" : " videos") +
      (watched ? " · " + watched + " watched" : ""));
    var sort = $("collection-sort");
    setHidden("collection-sort", !c.sort_label);
    setText("collection-sort", "Sort: " + (c.sort_label || ""));
    sort.dataset.z = String(FZ.collection_sort);
    sort.dataset.i = "0";
    setHidden("collection-status", !c.status);
    setText("collection-status", c.status || "");
    var status = $("collection-status").dataset;
    if (c.can_retry) {
      status.z = String(FZ.collection_list);
      status.i = "0";
    } else {
      delete status.z;
      delete status.i;
    }
    renderClips("collection-list", items, FZ.collection_list);
  }

  // ---------------- Series & Episodes ----------------
  function renderSeries(s) {
    if (!s) return;
    var FZ = ABI.FocusZone;
    var it = s.item;
    if (it && it.clearlogo) {
      $("series-clearlogo").src = state.brain.resolveArtUrl(it.clearlogo, "clearlogo");
      setHidden("series-logo-wrap", false);
      setHidden("series-title", true);
    } else {
      setHidden("series-logo-wrap", true);
      setHidden("series-title", false);
      $("series-title").textContent = it ? it.title : "";
    }
    var smeta = [];
    if (it && it.year) smeta.push(String(it.year));
    if (it && it.certification) smeta.push(it.certification);
    if (it && it.rating) smeta.push(it.rating.toFixed(1));
    if (s.seasons && s.seasons.length) smeta.push(s.seasons.length + (s.seasons.length === 1 ? " Season" : " Seasons"));
    $("series-meta").textContent = smeta.join(" · ");
    setText("series-radar-summary", s.radar_summary || "");
    setHidden("series-radar-summary", !s.radar_summary);
    var ovEl = $("series-overview");
    if (it && it.overview) {
      ovEl.textContent = it.overview;
      ovEl.hidden = false;
    } else {
      ovEl.hidden = true;
    }

    var seasonsEl = $("series-seasons");
    clearEl(seasonsEl);
    var seasons = s.seasons || [];
    var activeSnIdx = typeof s.active_season_idx === "number" ? s.active_season_idx : s.season_idx;
    // Windowed 4-row season list matching Android ui.zig
    var winStart = 0;
    if (seasons.length > 4) {
      winStart = Math.max(0, Math.min(seasons.length - 4, s.season_idx - 1));
    }
    var winEnd = Math.min(seasons.length, winStart + 4);
    for (var i = winStart; i < winEnd; i++) {
      var sn = seasons[i];
      var row = makeEl("div", "season-row" + (i === activeSnIdx ? " active" : ""));
      row.dataset.z = String(FZ.series_seasons);
      row.dataset.i = String(i);
      row.appendChild(makeEl("span", "season-name", sn.name || ("Season " + sn.number)));
      var cnt = sn.watched_count > 0 && sn.episode_count > 0
        ? (sn.watched_count + " of " + sn.episode_count)
        : ((sn.episode_count || 0) + " ep");
      row.appendChild(makeEl("span", "season-count", cnt));
      seasonsEl.appendChild(row);
    }

    var eps = s.episodes || [];
    var activeSn = seasons[activeSnIdx];
    $("series-ep-heading").textContent = activeSn
      ? ((activeSn.name || ("Season " + activeSn.number)) + " · " + eps.length + " EPISODES")
      : (eps.length + " EPISODES");

    // The last three u16 episode indices address header actions in the pointer ABI.
    function headerChip(id, index, label) {
      var chip = $(id);
      chip.hidden = !label;
      chip.textContent = label || "";
      chip.dataset.z = String(FZ.series_episodes);
      chip.dataset.i = String(index);
    }
    headerChip("series-radar-chip", 65533, s.radar_label);
    headerChip("series-save-chip", 65534, !s.guest && it && (it.saved ? "Saved" : "Save"));
    headerChip("series-mark-season-chip", 65535, !s.guest && eps.length && s.can_mark_season !== false && (s.season_all_watched ? "Season watched" : "Mark season watched"));

    var statusEl = $("series-ep-status");
    if (s.loading) {
      statusEl.textContent = "Loading episodes…";
      statusEl.hidden = false;
    } else if (s.failed) {
      statusEl.textContent = "Couldn’t load episodes — press OK to try again.";
      statusEl.hidden = false;
    } else if (!eps.length) {
      statusEl.textContent = "No episodes listed yet.";
      statusEl.hidden = false;
    } else {
      statusEl.hidden = true;
    }

    var epsEl = $("series-episodes");
    var retained = state.seriesEpRows;
    var guest = !!s.guest;
    var blurSetting = !!s.blur_unwatched;
    var artBase = (state.brain && state.brain.baseUrl) || "";
    for (var j = 0; j < eps.length; j++) {
      var ep = eps[j];
      var stillRaw = ep.still || "";
      var watched = !!ep.watched;
      var blur = !!(blurSetting && !watched);
      var pct = (!watched && ep.percent > 1 && ep.percent < 98) ? ep.percent : -1;
      var epNum = unitBadge(ep.season, ep.episode, ep.title);
      var runtime = ep.runtime_mins || 0;
      var rating = ep.rating || 0;
      var titleRaw = ep.title || "";
      var overview = ep.overview || "";
      var rec = retained[j];
      if (!rec) {
        var er = makeEl("div", "episode-row");
        er.dataset.z = String(FZ.series_episodes);
        er.dataset.i = String(j);
        var stWrap = makeEl("div", "ep-still-wrap");
        var info = makeEl("div", "ep-info");
        var numEl = makeEl("div", "ep-num");
        var titleEl = makeEl("div", "ep-title");
        info.appendChild(numEl);
        info.appendChild(titleEl);
        er.appendChild(stWrap);
        er.appendChild(info);
        epsEl.appendChild(er);
        rec = {
          el: er, stWrap: stWrap, stillEl: null, progBar: null, progFill: null,
          infoEl: info, numEl: numEl, titleEl: titleEl, ovEl: null, markChip: null,
          stillRaw: null, artBase: null, blur: null, watched: null, pct: null,
          epNum: null, runtime: null, rating: null, titleRaw: null, overview: "", guest: true
        };
        retained.push(rec);
      } else if (rec.stillRaw === stillRaw && rec.artBase === artBase && rec.blur === blur &&
          rec.watched === watched && rec.pct === pct && rec.epNum === epNum &&
          rec.runtime === runtime && rec.rating === rating && rec.titleRaw === titleRaw &&
          rec.overview === overview && rec.guest === guest) {
        continue;
      }

      if (rec.stillRaw !== stillRaw || rec.artBase !== artBase) {
        if (rec.stillEl) {
          rec.stWrap.removeChild(rec.stillEl);
          rec.stillEl = null;
        }
        var stillUrl = stillRaw ? state.brain.resolveArtUrl(stillRaw, "backdrop") : "";
        if (stillUrl) {
          // Replace the <img> node on URL change so stale decoded pixels never flash unblurred.
          rec.stillEl = makeEl("img", "ep-still" + (blur ? " spoiler-blur" : ""));
          rec.stillEl.alt = "";
          rec.stillEl.src = stillUrl;
          if (rec.progBar) {
            rec.stWrap.removeChild(rec.progBar);
            rec.stWrap.appendChild(rec.stillEl);
            rec.stWrap.appendChild(rec.progBar);
          } else {
            rec.stWrap.appendChild(rec.stillEl);
          }
        }
        rec.stillRaw = stillRaw;
        rec.artBase = artBase;
        rec.blur = blur;
      } else if (rec.blur !== blur) {
        if (rec.stillEl) rec.stillEl.classList.toggle("spoiler-blur", blur);
        rec.blur = blur;
      }
      if (rec.pct !== pct) {
        if (pct > 0) {
          if (!rec.progBar) {
            rec.progBar = makeEl("div", "ep-progress-bar");
            rec.progFill = makeEl("div", "ep-progress-fill");
            rec.progBar.appendChild(rec.progFill);
            rec.stWrap.appendChild(rec.progBar);
          }
          rec.progFill.style.transform = "scaleX(" + Math.min(1, Math.max(0, pct / 100)).toFixed(3) + ")";
        } else if (rec.progBar) {
          rec.stWrap.removeChild(rec.progBar);
          rec.progBar = null;
          rec.progFill = null;
        }
        rec.pct = pct;
      }
      if (rec.epNum !== epNum || rec.runtime !== runtime || rec.rating !== rating || rec.watched !== watched) {
        var numParts = epNum ? [epNum] : [];
        if (runtime) numParts.push(runtime + "m");
        if (rating) numParts.push("★ " + rating.toFixed(1));
        if (watched) numParts.push("Watched");
        rec.numEl.textContent = numParts.join(" · ");
      }
      if (rec.titleRaw !== titleRaw || rec.epNum !== epNum) {
        rec.titleEl.textContent = titleRaw || root.VelvetBrain.unitName(ep.season, ep.episode);
        rec.titleRaw = titleRaw;
      }
      rec.epNum = epNum;
      rec.runtime = runtime;
      rec.rating = rating;
      if (rec.overview !== overview) {
        if (overview) {
          if (!rec.ovEl) {
            rec.ovEl = makeEl("div", "ep-overview", overview);
            rec.infoEl.appendChild(rec.ovEl);
          } else {
            rec.ovEl.textContent = overview;
          }
        } else if (rec.ovEl) {
          rec.infoEl.removeChild(rec.ovEl);
          rec.ovEl = null;
        }
        rec.overview = overview;
      }
      if (rec.guest !== guest || rec.watched !== watched) {
        if (!guest) {
          if (!rec.markChip) {
            rec.markChip = makeEl("div", "ep-mark-chip", watched ? "Watched" : "Mark watched");
            rec.markChip.dataset.z = rec.el.dataset.z;
            rec.markChip.dataset.i = rec.el.dataset.i;
            rec.markChip.dataset.markEpisode = "1";
            rec.el.appendChild(rec.markChip);
          } else {
            rec.markChip.textContent = watched ? "Watched" : "Mark watched";
          }
        } else if (rec.markChip) {
          rec.el.removeChild(rec.markChip);
          rec.markChip = null;
        }
        rec.guest = guest;
      }
      rec.watched = watched;
    }
    while (retained.length > eps.length) {
      var staleEp = retained.pop();
      if (zoneFocus["series-episodes"] === staleEp.el) setZoneFocus("series-episodes", null);
      if (staleEp.el.parentElement === epsEl) epsEl.removeChild(staleEp.el);
    }

    var extras = s.extras || [];
    setHidden("series-extras-heading", !extras.length);
    setText("series-extras-heading", "EXTRAS · " + extras.length);
    renderClips("series-extras", extras, FZ.series_extras);
  }

  // ---------------- Source Picker ----------------
  function renderPicker(p) {
    var modal = $("modal-picker");
    if (!p) { modal.hidden = true; return; }
    modal.hidden = false;
    var FZ = ABI.FocusZone;
    $("picker-title").textContent = p.title || "Select a stream";
    var subText = p.loading
      ? "Searching cached prints…"
      : (p.failed ? "Could not resolve sources — press Back and try again." : (p.subtitle || ""));
    if (!p.loading && !p.failed && p.candidates && p.candidates.length) {
      subText = p.candidates.length + " sources" + (p.elapsed_ms ? (" · " + p.elapsed_ms + " ms") : "");
    }
    $("picker-subtitle").textContent = p.notice || subText;

    var cueEl = $("picker-inline-cue");
    if (p.has_inline_cue) {
      cueEl.hidden = false;
      $("picker-cue-fresh").classList.toggle("active", !!p.start_fresh);
      $("picker-cue-resume").classList.toggle("active", !p.start_fresh);
      $("picker-cue-resume").textContent = "Resume · " + fmtTime(p.resume_pos || 0);
      $("picker-cue-ends").textContent = p.resume_ends_at ? ("Ends at " + p.resume_ends_at) : "";
    } else {
      cueEl.hidden = true;
    }

    var list = $("picker-list");
    clearEl(list);
    var cands = p.candidates || [];
    for (var i = 0; i < cands.length; i++) {
      var c = cands[i];
      var row = makeEl("div", "picker-row" + (c.vetoed ? " vetoed" : "") + (i === p.selected_idx ? " focused" : ""));
      row.dataset.z = String(FZ.source_picker);
      row.dataset.i = String(i);
      var resLabel = c.res >= 2000 ? "4K" : (c.res > 0 ? (c.res + "p") : "HD");
      row.appendChild(makeEl("div", "picker-res", resLabel));
      var specParts = [];
      if (c.is_remux) specParts.push("REMUX");
      else if (c.is_webdl) specParts.push("WEB-DL");
      if (c.hdr) specParts.push(c.hdr);
      if (c.codec) specParts.push(c.codec);
      if (c.audio) specParts.push(c.audio);
      if (c.channels) specParts.push(c.channels);
      if (c.size) specParts.push(c.size);
      row.appendChild(makeEl("div", "picker-specs", specParts.join(" · ") || c.title));

      var truth = makeEl("div", "picker-truth");
      var topText = c.vetoed
        ? (c.veto_line || "Warning")
        : ((c.cached ? "Cached" : (c.seeders > 0 ? (c.seeders + " seeders") : "Stream")) + (c.provider ? (" · " + c.provider) : ""));
      var topCls = "picker-truth-top" + (c.vetoed ? " veto" : (c.cached ? " cached" : ""));
      truth.appendChild(makeEl("div", topCls, topText));
      var subLabel = (p.optical_room && c.optical_badge) ? c.optical_badge : (c.provenance || "");
      truth.appendChild(makeEl("div", "picker-truth-sub", subLabel));
      row.appendChild(truth);
      list.appendChild(row);
    }

    var focused = cands[p.selected_idx];
    var season = $("picker-season");
    season.hidden = !cands.some(function (c) { return !!c.season_line; });
    season.textContent = (focused && focused.season_line) || "";
    $("picker-hints").textContent = "Up/Down Choose" + (p.has_inline_cue ? " · Left/Right Starting point" : "") +
      " · OK Play" + (p.can_forget_print ? " · Hold OK Forget print" : "") + " · Back Close";
    var printEl = $("picker-print");
    printEl.textContent = focused ? (focused.print || focused.title || "") : "";
  }

  // ---------------- Resume Cue & Pairing Overlays ----------------
  function renderChoice(choice) {
    setHidden("modal-choice", !choice);
    var list = $("choice-rows");
    clearEl(list);
    if (!choice) return;
    setText("choice-title", choice.title || "");
    setText("choice-subtitle", choice.subtitle || "");
    setHidden("choice-subtitle", !choice.subtitle);
    list.setAttribute("aria-busy", String(!!choice.pending));
    var rows = choice.rows || [];
    var focused = 0;
    var i;
    for (i = 0; i < rows.length; i++) {
      if (rows[i].focused) focused = i;
    }
    // Fit the 1080p panel without reading layout. The engine can also supply a
    // window of its own, so a row's display position is never its pointer ID.
    var first = Math.max(0, Math.min(rows.length - 7, focused - 3));
    for (i = first; i < Math.min(first + 7, rows.length); i++) {
      var row = rows[i];
      var el = makeEl("div", "option-item" + (row.focused ? " focused" : ""));
      if (DYE_NAMES.indexOf(row.color) >= 0) {
        var swatch = makeEl("span", "profile-swatch");
        swatch.setAttribute("data-dye", row.color);
        swatch.setAttribute("aria-hidden", "true");
        el.appendChild(swatch);
      }
      el.appendChild(makeEl("span", "option-label", row.label));
      if (row.kids) {
        var kids = makeEl("span", "kids-pill", "Kids");
        if (DYE_NAMES.indexOf(row.color) >= 0) kids.setAttribute("data-dye", row.color);
        el.appendChild(kids);
      }
      if (row.locked) {
        var lock = makeEl("span", "lock-icon");
        lock.setAttribute("aria-hidden", "true");
        el.appendChild(lock);
        el.appendChild(makeEl("span", "sr-only", "PIN required"));
      }
      if (row.selected) el.appendChild(makeEl("span", "option-detail", "Selected"));
      if (!choice.pending) {
        el.dataset.z = String(ABI.FocusZone.household);
        el.dataset.i = String(row.index);
      }
      list.appendChild(el);
    }
    var total = choice.total || rows.length;
    var count = rows.length && total > Math.min(7, rows.length) ? (rows[focused].index + 1) + " of " + total + " · " : "";
    setText("choice-hints", choice.pending ? "Working…" : count + "Up/Down Choose · OK Select · Back Cancel");
  }

  var FILTER_ROW_W = 1010;

  // Quick Library filters: one line of words per list. Rows and words come from the engine, and
  // stay in the DOM while only the focus or what is in effect changes.
  function renderLibraryFilters(f) {
    setHidden("modal-library-filter", !f);
    if (!f) return;
    var list = $("library-filter-rows");
    var rows = f.rows || [];
    var key = JSON.stringify(rows.map(function (row) { return [row.id, row.options]; }));
    var rebuilt = key !== state._filterRowsKey;
    if (rebuilt) {
      state._filterRowsKey = key;
      clearEl(list);
      rows.forEach(function (row) {
        var clear = row.id === "clear";
        var rowEl = makeEl("div", "filter-row");
        rowEl.appendChild(makeEl("div", "filter-title", clear ? "" : row.title));
        var view = makeEl("div", "filter-view");
        var track = makeEl("div", "filter-track");
        if (!clear) {
          track.setAttribute("role", "radiogroup");
          track.setAttribute("aria-label", row.title);
        }
        row.options.forEach(function (label, i) {
          var word = makeEl("div", "filter-option");
          word.setAttribute("role", clear ? "button" : "radio");
          word.appendChild(makeEl("span", "filter-word", label));
          word.dataset.z = String(ABI.FocusZone.library_filter);
          word.dataset.i = String(row.base + i);
          track.appendChild(word);
        });
        view.appendChild(track);
        rowEl.appendChild(view);
        list.appendChild(rowEl);
      });
    }
    list.classList.toggle("can-clear", rows.length > 0 && rows[rows.length - 1].id === "clear");
    var at = "";
    rows.forEach(function (row, r) {
      var rowEl = list.children[r];
      var track = rowEl.children[1].children[0];
      rowEl.classList.toggle("current", !!row.focused);
      for (var i = 0; i < track.children.length; i++) {
        var picked = row.id !== "clear" && i === row.selected;
        track.children[i].classList.toggle("focused", !!row.focused && i === row.cursor);
        track.children[i].classList.toggle("picked", picked);
        if (row.id !== "clear") track.children[i].setAttribute("aria-checked", String(picked));
      }
      if (row.focused && row.options.length > 8) at = (row.cursor + 1) + " of " + row.options.length;
      // Keep the cursor's word whole, with part of the next one showing there is more. A row
      // never moves under a resting pointer.
      var word = track.children[row.cursor];
      if (word && (rebuilt || !f.pointer)) {
        var shift = Math.max(0, Math.min(track.scrollWidth, word.offsetLeft + word.offsetWidth + 90) - FILTER_ROW_W);
        track.style.transform = "translate3d(" + -shift + "px, 0, 0)";
      }
    });
    setText("library-filter-count", at);
  }

  var PIN_KEYS = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "⌫", "0", "✓", "Cancel"];
  var PIN_KEY_NAMES = { 9: "Delete", 11: "Done" };

  // The last status announced by #pin-announce. A lockout counts down every
  // second on screen, but only its start is spoken.
  var pinAnnounced = null;

  // Masked PIN keypad. The snapshot carries counts only, never digits.
  function renderPin(pin) {
    setHidden("modal-pin", !pin);
    var keys = $("pin-keys");
    var dots = $("pin-dots");
    clearEl(keys);
    clearEl(dots);
    if (!pin) {
      pinAnnounced = null;
      setText("pin-announce", "");
      return;
    }
    setText("pin-title", pin.title || "Enter PIN");
    var swatch = $("pin-swatch");
    if (swatch) {
      if (DYE_NAMES.indexOf(pin.color) >= 0) swatch.setAttribute("data-dye", pin.color);
      else swatch.removeAttribute("data-dye");
    }
    var need = Math.max(4, Math.min(6, pin.need || 4));
    var entered = Math.max(0, Math.min(need, pin.entered || 0));
    for (var d = 0; d < need; d++) dots.appendChild(makeEl("span", "pin-dot" + (d < entered ? " filled" : "")));
    dots.setAttribute("aria-label", entered + " of " + need + " digits entered");
    var status = $("pin-status");
    var tone = pin.error === "locked" ? "warn" : (pin.error_text ? "error" : "");
    status.className = "pin-status" + (tone ? " " + tone : "");
    var message = pin.error_text || pin.hint || (pin.pending ? "Checking…" : "");
    setText("pin-status", message);
    var locked = pin.error === "locked";
    var announce = locked ? "locked" : message;
    if (announce !== pinAnnounced) {
      pinAnnounced = announce;
      setText("pin-announce", message);
    }
    var busy = !!pin.pending;
    for (var i = 0; i < PIN_KEYS.length; i++) {
      var disabled = i !== 12 && (locked || busy || (i === 9 && entered === 0) || (i === 11 && entered < need));
      var key = makeEl("div", "pin-key" + (i === 12 ? " pin-cancel" : "") + (pin.focused === i ? " focused" : "") +
        (disabled ? " dim" : ""), PIN_KEYS[i]);
      key.setAttribute("role", "button");
      if (PIN_KEY_NAMES[i]) key.setAttribute("aria-label", PIN_KEY_NAMES[i]);
      if (disabled) key.setAttribute("aria-disabled", "true");
      // A lockout leaves only Cancel under the pointer; a pending check leaves none.
      if (!busy && (!locked || i === 12)) {
        key.dataset.z = String(ABI.FocusZone.household);
        key.dataset.i = String(i);
      }
      keys.appendChild(key);
    }
    setText("pin-hints", busy ? "Checking…" : (entered > 0 ? "OK Select · Back Delete" : "OK Select · Back Close"));
  }

  function renderOverlays(o) {
    renderChoice(o && o.choice);
    renderPin(o && o.pin);
    renderLibraryFilters(o && o.library_filter);
    if (!o) return;
    var FZ = ABI.FocusZone;
    var rModal = $("modal-resume");
    if (o.resume) {
      rModal.hidden = false;
      $("resume-title").textContent = o.resume.title || "Resume watching?";
      $("resume-subtitle").textContent = o.resume.resolving
        ? ("Starting at " + fmtTime(o.resume.choice === 1 ? 0 : o.resume.pos) + " · Finding the best stream…")
        : (o.resume.subtitle || ("Saved at " + fmtTime(o.resume.pos)));
      $("resume-timeline-fill").style.transform = "scaleX(" + Math.min(1, Math.max(0, o.resume.frac || 0)).toFixed(3) + ")";
      $("resume-ends-at").textContent = o.resume.ends_at ? ("Ends at " + o.resume.ends_at) : "";

      // Canonical timeline order: LEFT = From Beginning (choice=1), RIGHT = Resume (choice=0)
      var rActs = $("resume-actions");
      clearEl(rActs);
      var stops = [
        { choice: 1, label: "From Beginning" },
        { choice: 0, label: "Resume · " + fmtTime(o.resume.pos) }
      ];
      for (var i = 0; i < stops.length; i++) {
        var st = stops[i];
        var b = makeEl("div", "action-btn" + (o.resume.choice === st.choice ? " focused" : ""), st.label);
        b.dataset.z = String(FZ.resume_prompt);
        b.dataset.i = String(st.choice);
        rActs.appendChild(b);
      }
    } else {
      rModal.hidden = true;
    }

    var pModal = $("modal-pairing");
    if (o.pairing) {
      pModal.hidden = false;
      $("pairing-code").textContent = o.pairing.pair_code
        ? fmtPairCode(o.pairing.pair_code)
        : (o.pairing.loading ? "…" : "Open Brain");
      $("pairing-url").textContent = o.pairing.url || state.brain.baseUrl || "";
      var altEl = $("pairing-alt-url");
      if (o.pairing.tailscale_url && o.pairing.tailscale_url !== o.pairing.url) {
        altEl.textContent = "Tailscale: " + o.pairing.tailscale_url;
        altEl.hidden = false;
      } else {
        altEl.hidden = true;
      }
      var errEl = $("pairing-error");
      if (o.pairing.load_failed) {
        errEl.textContent = "Couldn’t fetch pairing code from Velvet Brain. Press Refresh to retry.";
        errEl.hidden = false;
      } else {
        errEl.hidden = true;
      }
      var qrWrap = $("pairing-qr-wrap");
      if (o.pairing.qr && drawQrCanvas($("pairing-qr-canvas"), o.pairing.qr)) {
        qrWrap.hidden = false;
      } else {
        qrWrap.hidden = true;
      }
      var pActs = $("pairing-actions");
      clearEl(pActs);
      var pLabels = ["Refresh", "Close"];
      for (var j = 0; j < pLabels.length; j++) {
        var pb = makeEl("div", "action-btn" + (o.pairing.action_idx === j ? " focused" : ""), pLabels[j]);
        pb.dataset.z = String(FZ.pairing_modal);
        pb.dataset.i = String(j);
        pActs.appendChild(pb);
      }
    } else {
      pModal.hidden = true;
    }
  }

  function clearTrayRows() {
    if (!state.trayEpRows.length) return;
    clearEl($("tray-episodes"));
    state.trayEpRows = [];
    setZoneFocus("tray-episodes", null);
  }

  // ---------------- Playback OSD, Projectionist Rail, Episode Tray & Post-Episode Slate ----------------
  function renderPlayback(pb) {
    var layer = $("playback-layer");
    if (!pb) {
      layer.hidden = true;
      clearTrayRows();
      return;
    }
    layer.hidden = false;
    var FZ = ABI.FocusZone;

    $("osd-title").textContent = pb.title || "";
    $("osd-badge").textContent = pb.badge || "";
    $("osd-ends-at").textContent = pb.ends_at ? ("Ends at " + pb.ends_at) : "";
    $("house-lights-title").textContent = pb.title || "";
    $("house-lights-meta").textContent = pb.badge || "";
    setHidden("buffering-pill", !pb.buffering);

    var tapEl = $("osd-tap-delta");
    if (pb.tap_skip_secs) {
      tapEl.textContent = fmtTapDelta(pb.tap_skip_secs);
      tapEl.hidden = false;
    } else {
      tapEl.hidden = true;
    }

    if (state.captions) {
      state.captions.setAppearance({
        style: pb.sub_style,
        opacity: pb.sub_opacity,
        size: pb.sub_size,
        color: pb.sub_color,
        position: pb.sub_position,
        stream_styling: pb.sub_stream_styling,
        speaker_sfx: pb.sub_speaker_sfx
      });
    }

    // All canonical OSD control pills: Pause/Resume(1), Subtitles(2), Audio(3), [Chapters(6)], Sources(4), [Watching(7)], Stop(5)
    var pills = $("osd-pills");
    clearEl(pills);
    var osdItems = [
      { idx: 1, label: pb.paused ? "Resume" : "Pause" },
      { idx: 2, label: "Subtitles · " + (pb.subtitle_label || "Off") },
      { idx: 3, label: "Audio · " + (pb.audio_label || "Default") }
    ];
    if (pb.has_chapters) osdItems.push({ idx: 6, label: "Chapters" });
    osdItems.push({ idx: 4, label: "Sources" });
    if (pb.has_profiles) osdItems.push({ idx: 7, label: "Watching" });
    osdItems.push({ idx: 5, label: "Stop" });

    var activeCtrl = typeof pb.osd_control === "number" ? pb.osd_control : state.core.u32("osd_control");
    for (var i = 0; i < osdItems.length; i++) {
      var pill = makeEl("div", "osd-pill" + (activeCtrl === osdItems[i].idx ? " focused" : ""), osdItems[i].label);
      pill.dataset.z = String(FZ.playback_osd);
      pill.dataset.i = String(osdItems[i].idx);
      pills.appendChild(pill);
    }
    state._lastOsdCtrl = activeCtrl;

    // Skip chip (clickable) & Skip Undo badge
    var skipEl = $("skip-chip");
    skipEl.dataset.z = String(FZ.playback_skip_segment);
    skipEl.dataset.i = "0";
    if (pb.skip_label) {
      skipEl.textContent = pb.skip_label;
      skipEl.hidden = false;
    } else {
      skipEl.hidden = true;
    }
    var undoEl = $("skip-undo-chip");
    if (pb.skip_undo_label) {
      undoEl.textContent = "OK · " + pb.skip_undo_label;
      undoEl.hidden = false;
    } else {
      undoEl.hidden = true;
    }

    // Rich Up Next card (clickable)
    var unEl = $("up-next-card");
    unEl.dataset.z = String(FZ.playback_up_next);
    unEl.dataset.i = "0";
    if (pb.up_next) {
      var un = pb.up_next;
      $("up-next-ep").textContent = episodeTag(un.season, un.episode, un.title) + (un.runtime_mins ? (" · " + un.runtime_mins + "m") : "");
      $("up-next-title").textContent = un.title || root.VelvetBrain.unitName(un.season, un.episode);
      $("up-next-countdown").textContent = un.countdown_active
        ? ("Play Next · " + Math.max(0, un.countdown) + "s · Back Dismiss")
        : "OK Play Next · Back Dismiss";
      var stillEl = $("up-next-still");
      var thumbWrap = $("up-next-thumb-wrap");
      if (un.still) {
        stillEl.src = state.brain.resolveArtUrl(un.still, "backdrop");
        stillEl.classList.toggle("spoiler-blur", !!(pb.blur_unwatched && !un.watched));
        stillEl.hidden = false;
        if (thumbWrap) thumbWrap.hidden = false;
      } else {
        stillEl.removeAttribute("src");
        stillEl.classList.remove("spoiler-blur");
        stillEl.hidden = true;
        if (thumbWrap) thumbWrap.hidden = true;
      }
      var frac = un.countdown_active ? Math.min(1, Math.max(0, 1 - (un.countdown / 8))) : 0;
      $("up-next-bar-fill").style.transform = "scaleX(" + frac.toFixed(3) + ")";
      unEl.hidden = false;
    } else {
      unEl.hidden = true;
    }

    // Projectionist Rail (exact Zig `pb.rail_rows` — zero index desync!)
    var railEl = $("rail");
    railEl.hidden = !pb.rail_open;
    if (pb.rail_open) {
      var rHeader = $("rail-header");
      var rTabs = $("rail-tabs");
      if (pb.rail_chapters) {
        rHeader.hidden = false;
        rTabs.hidden = true;
      } else {
        rHeader.hidden = true;
        rTabs.hidden = false;
        clearEl(rTabs);
        var tabNames = ["Subtitles", "Audio", "Style"];
        if (pb.has_video_fit) tabNames.push("Picture");
        var fzNow = state.core.u32("focus_zone");
        for (var t = 0; t < tabNames.length; t++) {
          var tabCls = "rail-tab" + (pb.rail_tab === t ? " active" : "") +
            (fzNow === FZ.playback_rail_tabs && pb.rail_tab === t ? " focused" : "");
          var rt = makeEl("div", tabCls, tabNames[t]);
          rt.dataset.z = String(FZ.playback_rail_tabs);
          rt.dataset.i = String(t);
          rTabs.appendChild(rt);
        }
      }
      var rList = $("rail-list");
      clearEl(rList);
      var rRows = pb.rail_rows || [];
      var listFocused = state.core.u32("focus_zone") === FZ.playback_rail_list;
      for (var ri = 0; ri < rRows.length; ri++) {
        var rr = rRows[ri];
        var cls = "rail-row" + (rr.tucked ? " tucked" : "") + (rr.active ? " active" : "") +
          (listFocused && pb.rail_idx === ri ? " focused" : "");
        var rowEl = makeEl("div", cls);
        rowEl.dataset.z = String(FZ.playback_rail_list);
        rowEl.dataset.i = String(ri);
        rowEl.appendChild(makeEl("span", "rail-row-label", rr.label));
        rowEl.appendChild(makeEl("span", "rail-row-detail", rr.detail || ""));
        rList.appendChild(rowEl);
      }
    }

    // Episode Tray
    var trayEl = $("episode-tray");
    if (pb.tray) {
      trayEl.hidden = false;
      var tSeasons = $("tray-seasons");
      clearEl(tSeasons);
      var snList = pb.tray.seasons || [];
      for (var si = 0; si < snList.length; si++) {
        var sp = makeEl("div", "tray-season-pill" + (snList[si].number === pb.tray.loaded_season ? " active" : ""),
          snList[si].name || ("Season " + snList[si].number));
        sp.dataset.z = String(FZ.playback_tray_seasons);
        sp.dataset.i = String(si);
        tSeasons.appendChild(sp);
      }
      var tEps = $("tray-episodes");
      var epList = pb.tray.episodes || [];
      var trayRetained = state.trayEpRows;
      var trayBlur = !!pb.blur_unwatched;
      var trayArtBase = (state.brain && state.brain.baseUrl) || "";
      for (var ei = 0; ei < epList.length; ei++) {
        var tep = epList[ei];
        var tStillRaw = tep.still || "";
        var tBlur = !!(trayBlur && !tep.watched);
        var tEpNum = [unitBadge(tep.season, tep.episode, tep.title), tep.current ? "Now playing" : ""].filter(Boolean).join(" · ");
        var tTitleRaw = tep.title || "";
        var trec = trayRetained[ei];
        if (!trec) {
          var card = makeEl("div", "tray-ep-card");
          card.dataset.z = String(FZ.playback_tray_episodes);
          card.dataset.i = String(ei);
          var metaEl = makeEl("div", "tray-ep-meta");
          card.appendChild(metaEl);
          tEps.appendChild(card);
          trec = {
            el: card, wrapEl: null, stillEl: null, metaEl: metaEl,
            stillRaw: null, artBase: null, blur: null, epNum: null, titleRaw: null
          };
          trayRetained.push(trec);
        } else if (trec.stillRaw === tStillRaw && trec.artBase === trayArtBase &&
            trec.blur === tBlur && trec.epNum === tEpNum && trec.titleRaw === tTitleRaw) {
          continue;
        }
        if (trec.stillRaw !== tStillRaw || trec.artBase !== trayArtBase) {
          var tStillUrl = tStillRaw ? state.brain.resolveArtUrl(tStillRaw, "backdrop") : "";
          if (tStillUrl) {
            if (!trec.wrapEl) {
              trec.wrapEl = makeEl("div", "tray-ep-still-wrap");
              trec.el.removeChild(trec.metaEl);
              trec.el.appendChild(trec.wrapEl);
              trec.el.appendChild(trec.metaEl);
            } else if (trec.stillEl) {
              trec.wrapEl.removeChild(trec.stillEl);
            }
            // Replace the <img> node on URL change so stale decoded art never flashes unblurred.
            trec.stillEl = makeEl("img", "tray-ep-still" + (tBlur ? " spoiler-blur" : ""));
            trec.stillEl.alt = "";
            trec.stillEl.src = tStillUrl;
            trec.wrapEl.appendChild(trec.stillEl);
          } else if (trec.wrapEl) {
            trec.el.removeChild(trec.wrapEl);
            trec.wrapEl = null;
            trec.stillEl = null;
          }
          trec.stillRaw = tStillRaw;
          trec.artBase = trayArtBase;
          trec.blur = tBlur;
        } else if (trec.blur !== tBlur) {
          if (trec.stillEl) trec.stillEl.classList.toggle("spoiler-blur", tBlur);
          trec.blur = tBlur;
        }
        if (trec.epNum !== tEpNum || trec.titleRaw !== tTitleRaw) {
          trec.metaEl.textContent = (tEpNum && tEpNum + " · ") + (tTitleRaw || root.VelvetBrain.unitName(tep.season, tep.episode));
          trec.epNum = tEpNum;
          trec.titleRaw = tTitleRaw;
        }
      }
      while (trayRetained.length > epList.length) {
        var staleTray = trayRetained.pop();
        if (zoneFocus["tray-episodes"] === staleTray.el) setZoneFocus("tray-episodes", null);
        if (staleTray.el.parentElement === tEps) tEps.removeChild(staleTray.el);
      }
    } else {
      trayEl.hidden = true;
      clearTrayRows();
    }

    // Post-Episode Slate
    var postEl = $("post-episode-slate");
    if (pb.post_episode) {
      var pe = pb.post_episode;
      postEl.hidden = false;
      var blurPost = !!(pb.blur_unwatched && pe.has_next && pe.still_is_next && !pe.next_watched);
      var pArt = blurPost ? (pe.backdrop || pe.still) : (pe.still || pe.backdrop);
      var postBackdrop = $("post-ep-backdrop");
      var resolvedUrl = pArt ? state.brain.resolveArtUrl(pArt, "backdrop") : "";
      if (resolvedUrl) {
        postBackdrop.src = resolvedUrl;
        postBackdrop.hidden = false;
      } else {
        postBackdrop.removeAttribute("src");
        postBackdrop.hidden = true;
      }
      postBackdrop.classList.toggle("spoiler-blur", !!(resolvedUrl && blurPost && !pe.backdrop && pe.still));
      $("post-ep-eyebrow").textContent = pe.has_next ? "UP NEXT" : "EPISODE FINISHED";
      $("post-ep-title").textContent = pe.has_next ? (unitBadge(pe.next_season, pe.next_episode, pe.next_title) ? episodeTag(pe.next_season, pe.next_episode) + " — " : "") + pe.next_title : pe.show_title;
      $("post-ep-sub").textContent = pe.show_title + " · Finished " + episodeTag(pe.completed_season, pe.completed_episode, pe.completed_title);
      $("post-ep-overview").textContent = pe.next_overview || "";
      var pActs = $("post-ep-actions");
      clearEl(pActs);
      var acts = [];
      if (pe.has_next) {
        acts.push({ idx: 0, label: pe.countdown_active ? ("Play Next · " + Math.max(0, pe.countdown) + "s") : "Play Next Episode" });
      }
      acts.push({ idx: 1, label: "Episodes" });
      acts.push({ idx: 2, label: "Back to Show" });
      var postFocused = state.core.u32("focus_zone") === FZ.post_episode_actions;
      for (var pi = 0; pi < acts.length; pi++) {
        var b = makeEl("div", "action-btn" + (postFocused && pe.action_idx === acts[pi].idx ? " focused" : ""), acts[pi].label);
        b.dataset.z = String(FZ.post_episode_actions);
        b.dataset.i = String(acts[pi].idx);
        pActs.appendChild(b);
      }
    } else {
      postEl.hidden = true;
    }
  }

  // ---------------- Settings: Canonical 3-Column Projection Room Monolith Ledger ----------------
  function renderSettings(st) {
    if (!st) return;
    var FZ = ABI.FocusZone;

    // Column 1: Vertical Left Category Rail
    var tabsEl = $("settings-tabs");
    clearEl(tabsEl);
    var tabs = st.tabs || [];
    for (var i = 0; i < tabs.length; i++) {
      var el = makeEl("div", "settings-tab-item" + (tabs[i].id === st.tab ? " active" : ""), tabs[i].label);
      el.dataset.z = String(FZ.settings_tabs);
      el.dataset.i = String(i);
      tabsEl.appendChild(el);
    }

    // Column 2: Scrollable Rows (`FZ.content_grid` so Magic Remote clicks activate rows!)
    var rowsEl = $("settings-rows");
    clearEl(rowsEl);
    var rows = st.rows || [];
    var rowEls = [];
    var lastGroup = "";
    for (var r = 0; r < rows.length; r++) {
      var row = rows[r];
      if (row.group && row.group !== lastGroup) {
        lastGroup = row.group;
        rowsEl.appendChild(makeEl("div", "settings-group", lastGroup));
      }
      var rowCls = "settings-row" + (row.tucked ? " tucked" : "") + (row.armed ? " armed" : "");
      var rowEl = makeEl("div", rowCls);
      if (row.warning) rowEl.classList.add(row.warning === "expired" ? "expired" : "attention");
      rowEl.dataset.z = String(FZ.content_grid);
      rowEl.dataset.i = String(r);
      rowEl.appendChild(makeEl("span", "", row.label));
      if (row.kind === "toggle" && typeof row.toggled === "boolean") {
        rowEl.appendChild(makeEl("span", "toggle-pill" + (row.toggled ? " on" : "")));
      } else {
        rowEl.appendChild(makeEl("span", "settings-val", row.value || ""));
      }
      rowsEl.appendChild(rowEl);
      rowEls.push(rowEl);
    }
    state.settingsRowEls = rowEls;

    // Column 3: Contextual Open Inspector & Option Ladder (`FZ.settings_options`)
    var insp = st.inspector || {};
    setText("inspector-eyebrow", insp.eyebrow || "SETTINGS");
    setText("inspector-title", insp.title || "");
    setText("inspector-desc", insp.description || "");
    setText("inspector-footer", insp.footer || "");

    // Live 16:9 Subtitle Preview
    var subPrevWrap = $("inspector-sub-preview");
    if (insp.show_sub_preview && insp.sub_preview) {
      var sp = insp.sub_preview;
      var stage = $("sub-preview-stage");
      stage.setAttribute("data-style", sp.style || "cinema");
      stage.setAttribute("data-opacity", sp.opacity || "default");
      stage.setAttribute("data-color", sp.color || "white");
      stage.setAttribute("data-size", sp.size || "default");
      stage.setAttribute("data-position", sp.position || "default");
      $("sub-preview-sfx").classList.toggle("caption-sfx", !!sp.speaker_sfx);
      $("sub-preview-meta").textContent = [sp.style, sp.color, sp.size, sp.position].join(" · ").toUpperCase();
      subPrevWrap.hidden = false;
    } else {
      subPrevWrap.hidden = true;
    }

    // Interactive Option Ladder (`FZ.settings_options`)
    var optWrap = $("inspector-options-wrap");
    var optEl = $("inspector-options");
    clearEl(optEl);
    var opts = insp.options || [];
    var optEls = [];
    if (opts.length) {
      optWrap.hidden = false;
      for (var oi = 0; oi < opts.length; oi++) {
        var o = opts[oi];
        var item = makeEl("div", "option-item" + (o.active ? " active" : ""));
        item.dataset.z = String(FZ.settings_options);
        item.dataset.i = String(oi);
        var left = makeEl("div", "option-left");
        if (o.swatch) {
          var sw = makeEl("span", "option-swatch");
          sw.style.backgroundColor = o.swatch;
          left.appendChild(sw);
        }
        left.appendChild(makeEl("span", "option-label", o.label));
        item.appendChild(left);
        if (o.detail) item.appendChild(makeEl("span", "option-detail", o.detail));
        optEl.appendChild(item);
        optEls.push(item);
      }
      // Keep focused option scrolled inside Column 3 wrap (especially for 15-item Lights Out ladder)
      var optShift = Math.max(0, (st.option_idx || 0) - 5) * 60;
      setTransform("inspector-options", "translate3d(0, " + (-optShift) + "px, 0)");
    } else {
      optWrap.hidden = true;
    }
    state.settingsOptEls = optEls;

    // Spec Rows
    var specsEl = $("inspector-specs");
    clearEl(specsEl);
    var specs = insp.specs || [];
    if (specs.length) {
      specsEl.hidden = false;
      for (var si = 0; si < specs.length; si++) {
        var srow = makeEl("div", "spec-row");
        srow.appendChild(makeEl("span", "spec-label", specs[si].label));
        srow.appendChild(makeEl("span", "spec-value" + (specs[si].accent ? " accent" : ""), specs[si].value));
        specsEl.appendChild(srow);
      }
    } else {
      specsEl.hidden = true;
    }

    // Inline QR Pedestal on Phone Remote & pairing row
    var qrWrap = $("inspector-qr-wrap");
    if (insp.show_pairing_qr) {
      if (!insp.pairing_qr && !state._pairingPrefetched && state.brain.connected) {
        state._pairingPrefetched = true;
        state.brain.getPairingRaw().then(state.brain.forViewer(function (raw) {
          state.core.feed(ABI.FeedKind.pairing, raw, 0);
          requestFrame();
        })).catch(function () {});
      }
      if (insp.pairing_qr && drawQrCanvas($("inspector-qr-canvas"), insp.pairing_qr)) {
        qrWrap.hidden = false;
        $("inspector-qr-meta").textContent = "Scan with your phone camera, or press OK for the full-screen pairing card.";
      } else {
        qrWrap.hidden = true;
      }
    } else {
      qrWrap.hidden = true;
    }

    // Manual Brain URL & TV Enrollment Form (only on `brain_address` row)
    var brainPanel = $("brain-connect-panel");
    brainPanel.hidden = !insp.show_brain_form;
    var urlInput = $("brain-url-input");
    if (urlInput && !urlInput.value && state.brain.baseUrl) urlInput.value = state.brain.baseUrl;
    var bu = st.brain_update || {};
    var statusEl = $("inspector-status");
    if (statusEl) {
      statusEl.textContent = state.brain.connected
        ? ("Connected to " + state.brain.brainName + (bu.current ? (" v" + bu.current) : "") + (state.hwMeta ? (" · " + state.hwMeta.model) : ""))
        : "Not connected";
    }

    // Quiet About Update Notice
    var updEl = $("inspector-update");
    if (updEl) {
      var latest = typeof bu.latest === "string" ? bu.latest : "";
      updEl.hidden = !latest || insp.row_id !== "about_velvet";
      if (latest) $("inspector-update-version").textContent = "v" + latest;
    }
  }

  // ---------------- Search ----------------
  function renderSearch(sr) {
    if (!sr) return;
    var FZ = ABI.FocusZone;
    var inp = $("search-input");
    if (document.activeElement !== inp) inp.value = sr.query || "";

    var kbEl = $("search-keyboard");
    if (!kbEl.childNodes.length) {
      var keys = "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
      for (var k = 0; k < keys.length; k++) {
        var ke = makeEl("div", "kb-key", keys.charAt(k));
        ke.dataset.z = String(FZ.search_keyboard);
        ke.dataset.i = String(k);
        kbEl.appendChild(ke);
      }
      var actions = ["SPACE", "DEL", "CLEAR"];
      for (var a = 0; a < actions.length; a++) {
        var ae = makeEl("div", "kb-key wide", actions[a]);
        ae.dataset.z = String(FZ.search_keyboard);
        ae.dataset.i = String(36 + a);
        kbEl.appendChild(ae);
      }
    }

    var filtEl = $("search-filters");
    var f;
    if (!filtEl.childNodes.length) {
      var fLabels = ["All", "Movies", "TV Shows", "Anime"];
      for (f = 0; f < fLabels.length; f++) {
        var fp = makeEl("div", "filter-pill", fLabels[f]);
        fp.dataset.z = String(FZ.search_filters);
        fp.dataset.i = String(f);
        filtEl.appendChild(fp);
      }
    }
    var pills = filtEl.children;
    for (f = 0; f < pills.length; f++) {
      pills[f].classList.toggle("active", sr.filter === f);
    }

    // Entity Hops (`FZ.search_hops`)
    var hopsWrap = $("search-hops-wrap");
    var hopsEl = $("search-hops");
    var hops = sr.hops || [];
    clearEl(hopsEl);
    if (hops.length) {
      hopsWrap.hidden = false;
      for (var hi = 0; hi < hops.length; hi++) {
        var hc = makeEl("div", "search-hop-chip");
        hc.dataset.z = String(FZ.search_hops);
        hc.dataset.i = String(hi);
        hc.appendChild(makeEl("span", "", hops[hi].name));
        hc.appendChild(makeEl("span", "search-hop-role", hops[hi].role));
        hopsEl.appendChild(hc);
      }
    } else {
      hopsWrap.hidden = true;
    }

    var results = sr.results || [];
    var hdr = $("search-results-header");
    if (!sr.query) {
      hdr.textContent = "Start typing to search your library and catalogs";
    } else if (!results.length) {
      hdr.textContent = "No matches for “" + sr.query + "”";
    } else {
      hdr.textContent = (sr.total_count || results.length) + " results for “" + sr.query + "”";
    }

    var i;
    var resKey = "";
    for (i = 0; i < results.length; i++) {
      var r = results[i];
      resKey += (r ? (r.id + "\u0001" + (r.poster || r.backdrop || "") + "\u0001" + (r.watched ? "1" : "0")) : "") + "\u0002";
    }
    if (resKey === state._searchResKey) return;
    state._searchResKey = resKey;
    var grid = $("search-grid");
    clearEl(grid);
    for (i = 0; i < results.length; i++) {
      var it = results[i];
      if (!it) continue;
      var sc = makeEl("div", "search-card");
      sc.dataset.z = String(FZ.search_results);
      sc.dataset.i = String(i);
      var url = state.brain.resolveArtUrl(it.poster || it.backdrop, "poster");
      if (url) {
        var img = makeEl("img", "card-img");
        img.alt = "";
        try { img.decoding = "async"; } catch (_) {}
        img.src = url;
        sc.appendChild(img);
      }
      if (!it.poster_has_title || !url) {
        var scrim = makeEl("div", "card-title-scrim");
        scrim.appendChild(makeEl("div", "card-title", it.title));
        sc.appendChild(scrim);
      }
      if (it.watched) sc.appendChild(makeEl("div", "card-watched"));
      grid.appendChild(sc);
    }
  }

  // ---------------- Connection Wall ----------------
  function renderWall(w) {
    if (!w) return;
    var FZ = ABI.FocusZone;
    var eyebrow = $("wall-origin-eyebrow");
    if (w.origin_title) {
      eyebrow.textContent = (w.role ? (w.role + " · ") : "") + "FROM " + w.origin_title;
      eyebrow.hidden = false;
    } else if (w.role) {
      eyebrow.textContent = w.role;
      eyebrow.hidden = false;
    } else {
      eyebrow.hidden = true;
    }
    $("wall-title").textContent = w.title || "";

    var sibEl = $("wall-siblings");
    clearEl(sibEl);
    var strip = w.strip || [];
    if (strip.length > 1) {
      sibEl.hidden = false;
      for (var si = 0; si < strip.length; si++) {
        var chip = makeEl("div", "wall-sibling-chip" + (si === w.strip_active ? " active" : ""), strip[si].name);
        chip.dataset.z = String(FZ.wall_siblings);
        chip.dataset.i = String(si);
        sibEl.appendChild(chip);
      }
    } else {
      sibEl.hidden = true;
    }

    var emptyEl = $("wall-view-empty");
    var items = w.items || [];
    if (!w.has_data) {
      emptyEl.textContent = "Gathering titles…";
      emptyEl.hidden = false;
    } else if (!items.length) {
      emptyEl.textContent = "Nothing on this wall yet.";
      emptyEl.hidden = false;
    } else {
      emptyEl.hidden = true;
    }

    var container = $("wall-items");
    if (w.poster_size) applyPosterSize(w.poster_size);
    clearEl(container);
    for (var i = 0; i < items.length; i++) {
      var it = items[i];
      var card = makeEl("div", "card-poster");
      card.dataset.z = String(FZ.wall_grid);
      card.dataset.i = String(i);
      var url = state.brain.resolveArtUrl(it.poster || it.backdrop, "poster");
      if (url) {
        var img = makeEl("img", "card-img");
        img.alt = "";
        img.src = url;
        card.appendChild(img);
      }
      if (!it.poster_has_title || !url) {
        var scrim = makeEl("div", "card-title-scrim");
        scrim.appendChild(makeEl("div", "card-title", it.title));
        card.appendChild(scrim);
      }
      if (it.watched) {
        card.appendChild(makeEl("div", "card-watched"));
      }
      if (w.origin_id && it.id === w.origin_id) {
        card.appendChild(makeEl("div", "wall-origin-dot" + (it.watched ? " beside-watched" : "")));
      }
      container.appendChild(card);
    }
  }

  // What OK does to the focused clip.
  function clipOkLabel(fz) {
    var FZ = ABI.FocusZone;
    var snaps = state.snapshots;
    var list = null;
    var idx = 0;
    if (fz === FZ.collection_list && snaps.collection) {
      if (snaps.collection.can_retry) return "Try Again";
      list = snaps.collection.items;
      idx = state.core.u32("clip_idx");
    } else if (fz === FZ.detail_extras && snaps.detail) {
      list = snaps.detail.extras;
      idx = snaps.detail.extra_idx;
    } else if (fz === FZ.series_extras && snaps.series) {
      list = snaps.series.extras;
      idx = snaps.series.extra_idx;
    }
    var clip = (list || []).filter(function (row) { return row.index === idx; })[0];
    return clip ? (clip.resume ? "Resume" : "Play") : "";
  }

  // ---------------- Contextual Bottom Hints Bar ----------------
  function renderHints() {
    var fz = state.core.u32("focus_zone");
    var sec = state.core.u32("section");
    var sm = state.core.u32("screen_mode");
    var FZ = ABI.FocusZone;
    var SEC = ABI.Section;
    var SM = ABI.ScreenMode;
    var series = state.snapshots.series;
    var guest = series && series.guest;
    var header = series && fz === FZ.series_episodes && /^(radar|mark_season|save_title)$/.test(series.ep_focus);
    var browse = state.snapshots.browse || {};
    var places = sec === SEC.library && !!(browse.strip && browse.strip.length);
    var control = places && fz === FZ.category_strip ? (browse.library_no_match ? "clear-place" : "place")
      : fz !== FZ.top_tabs || sec !== SEC.library ? "" : browse.library_sort_focused ? "sort"
      : browse.library_filter && browse.library_filter.focused ? "filter" : browse.library_no_match ? "clear"
      : browse.library_sort ? "tab" : "";
    var hero = state.snapshots.hero || {};
    var ok = clipOkLabel(fz) || (fz === FZ.content_grid && hero.ok_label) || "";
    var modeKey = sm + ":" + sec + ":" + fz + ":" + !!guest + ":" + !!header + ":" + control + ":" + places + ":" + ok + ":" + hero.has_details;
    if (modeKey === state._hintsKey) return;
    state._hintsKey = modeKey;

    var bar = $("hints-bar");
    clearEl(bar);
    var hints;
    if (fz === FZ.drawer) {
      hints = [["OK", "Select"], ["Right / Back", "Close Drawer"]];
    } else if (sm === SM.collection) {
      hints = fz === FZ.collection_sort ? [["OK", "Change Sort"], ["Down", "Videos"]] : ok ? [["OK", ok]] : [];
      hints.push(["Back", "Library"]);
    } else if (fz === FZ.detail_extras) {
      hints = [["OK", ok], ["Left / Right", "Extras"], ["Up", "Details"], ["Back", "Return"]];
    } else if (fz === FZ.series_extras) {
      hints = [["OK", ok], ["Up", "Episodes"], ["Left", "Seasons"], ["Back", "Return"]];
    } else if (sec === SEC.settings) {
      if (fz === FZ.settings_tabs) hints = [["Up / Down", "Category"], ["Right / OK", "Settings"], ["Left / Back", "Sections"]];
      else if (fz === FZ.settings_options) hints = [["Up / Down", "Choose Option"], ["Left / OK", "Done"]];
      else hints = [["OK", "Toggle / Select"], ["Right", "Options"], ["Left / Back", "Categories"]];
    } else if (sec === SEC.search) {
      hints = [["OK", "Select"], ["Down", "Filters & People"], ["Right", "Results"], ["Back", "Keyboard / Drawer"]];
    } else if (sm === SM.detail) {
      hints = [["OK", "Select"], ["Right", "Connections"], ["Back", "Return"]];
    } else if (sm === SM.series_detail) {
      if (header) hints = [["OK", "Select"], ["Left / Right", "Actions"], ["Down", "Episodes"], ["Back", "Return"]];
      else if (guest) hints = [["OK", "Play Episode"], ["Left", "Seasons"], ["Back", "Return"]];
      else hints = [["OK", "Play Episode"], ["Right", "Mark Watched"], ["Left", "Seasons"], ["Back", "Return"]];
    } else if (sm === SM.connection_wall) {
      hints = [["OK", "Open Title"], ["Up", "Other Connections"], ["Back", "Return"]];
    } else if (fz === FZ.content_grid) {
      hints = [["OK", hero.ok_label || "Play / Episodes"], ["Hold OK", "Details"], ["Left", "Sections"], ["Back", places ? "Shelves" : "Tabs"]];
      // A folder opens; it has no details of its own.
      if (hero.has_details === false) hints.splice(1, 1);
    } else if (control === "sort") {
      hints = [["OK", "Change Sort"], ["Right", "Filter"], ["Down", "Tabs"]];
    } else if (control === "filter") {
      hints = [["OK", "Filter"], ["Left", "Sort"], ["Down", "Tabs"]];
    } else if (control === "clear") {
      hints = [["OK", "Clear Filters"], ["Left / Right", "Switch"], ["Up", "Sort & Filter"]];
    } else if (control === "tab") {
      hints = [["Left / Right", "Switch"], ["Up", "Sort & Filter"], ["Down", places ? "Shelves" : "Browse Wall"]];
    } else if (control === "place") {
      hints = [["Left / Right", "Switch Shelf"], ["Up", "Tabs"], ["Down", "Browse Wall"]];
    } else if (control === "clear-place") {
      hints = [["OK", "Clear Filters"], ["Left / Right", "Switch Shelf"], ["Up", "Tabs"]];
    } else if (fz === FZ.top_tabs || fz === FZ.category_strip) {
      hints = [["Left / Right", "Switch"], ["Down", "Browse Wall"], ["Left", "Sections"]];
    } else {
      hints = [["OK", "Select"], ["Back", "Return"]];
    }
    for (var i = 0; i < hints.length; i++) {
      var span = makeEl("span", "hint-item");
      span.appendChild(makeEl("span", "hint-key", hints[i][0]));
      span.appendChild(document.createTextNode(hints[i][1]));
      bar.appendChild(span);
    }
  }

  var LOCAL_TV_PREFS_KEY = "velvet_tv_prefs_v1";

  function loadLocalTvPrefs() {
    try {
      var raw = localStorage.getItem(LOCAL_TV_PREFS_KEY);
      if (!raw) return {};
      var parsed = JSON.parse(raw);
      if (!parsed || typeof parsed !== "object") return {};
      var dirty = false;
      if (parsed.adaptive_color === true && !parsed.adaptive_color_v2) {
        parsed.adaptive_color = false;
        parsed.adaptive_color_v2 = true;
        dirty = true;
      }
      if (typeof parsed.sub_translate_foreign === "boolean") {
        if (typeof parsed.translate_foreign !== "boolean") {
          parsed.translate_foreign = parsed.sub_translate_foreign;
        }
        delete parsed.sub_translate_foreign;
        dirty = true;
      }
      if (dirty) {
        try { localStorage.setItem(LOCAL_TV_PREFS_KEY, JSON.stringify(parsed)); } catch (_) {}
      }
      return parsed;
    } catch (_) {
      return {};
    }
  }

  // The wire shares these fields across a viewer's screens. Output hardware,
  // motion and appearance remain on this TV. Pre-profile Brains use local
  // preferences throughout, as before.
  var VIEWER_FIELDS = {
    audio_lang: "audio_lang", volume_leveling: "volume_leveling", seek_step_secs: "seek_step_secs",
    auto_play_next: "auto_play_next", skip_segments: "skip_segments", chapters_enabled: "chapters",
    blur_unwatched_episodes: "blur_unwatched_episodes",
    sub_default: "subtitle_default", sub_lang: "subtitle_lang", translate_foreign: "subtitle_translate_foreign",
    sub_style: "subtitle_style", sub_opacity: "subtitle_opacity", sub_color: "subtitle_color",
    sub_size: "subtitle_size", sub_position: "subtitle_position", sub_stream_styling: "subtitle_stream_styling",
    sub_speaker_sfx: "subtitle_speaker_sfx"
  };
  var VIEWER_DEFAULTS = {
    audio_lang: "original", volume_leveling: false, seek_step_secs: 15, auto_play_next: true,
    skip_segments: "ask", chapters_enabled: false, blur_unwatched_episodes: false, sub_default: "on", sub_lang: "device_default",
    translate_foreign: true, sub_style: "minimal", sub_opacity: "default", sub_color: "white",
    sub_size: "default", sub_position: "default", sub_stream_styling: "velvet", sub_speaker_sfx: true
  };

  function blurFallbackKey(viewer) {
    if (!viewer || !persistentViewer(viewer.id)) return null;
    var scope = viewer.brainId || viewer.baseUrl || "";
    if (!scope) return null;
    return scope + "\u0000" + viewer.id;
  }

  function writeBlurFallback(viewer, val) {
    var key = blurFallbackKey(viewer);
    if (!key) return;
    try {
      var fbMap = JSON.parse(localStorage.getItem("velvet_tv_blur_fallback_v1") || "{}") || {};
      if (val) {
        fbMap[key] = true;
        localStorage.setItem("velvet_tv_blur_fallback_v1", JSON.stringify(fbMap));
      } else if (Object.prototype.hasOwnProperty.call(fbMap, key)) {
        delete fbMap[key];
        if (Object.keys(fbMap).length) {
          localStorage.setItem("velvet_tv_blur_fallback_v1", JSON.stringify(fbMap));
        } else {
          localStorage.removeItem("velvet_tv_blur_fallback_v1");
        }
      }
    } catch (_) {}
  }

  function editViewerPrefs(patch, reset) {
    if (!state.playbackPrefs) return;
    var store = persistentViewer(state.brain.viewer.id);
    for (var key in patch) {
      if (!VIEWER_FIELDS[key] || (!reset && state.playbackPrefs[key] === patch[key])) continue;
      state.playbackPrefs[key] = patch[key];
      if (!store) {
        // Keep Guest / temporary viewer:* edits in memory only so a late GET
        // cannot overwrite them, while never posting or persisting them.
        state.ephemeralPrefs[key] = patch[key];
      } else {
        if (state.prefsRev >= 0 && state.confirmedPrefs && !state.serverPrefKeys[key]) {
          // On older profile-aware Brains keep unacknowledged newer fields aligned
          // so reconcile() never snaps them back.
          state.confirmedPrefs[key] = patch[key];
        }
        state.prefsQueued[key] = patch[key];
      }
    }
    if (store) sendViewerPrefs();
  }

  function sendViewerPrefs() {
    var brain = state.brain;
    if (!brain || !persistentViewer(brain.viewer.id)) {
      state.prefsQueued = {};
      return;
    }
    if (state.prefsWriting || !Object.keys(state.prefsQueued).length) return;
    var patch = state.prefsWriting = state.prefsQueued;
    state.prefsQueued = {};
    var body = {};
    for (var key in patch) body[VIEWER_FIELDS[key]] = patch[key];
    function finish(reply) {
      if (state.prefsWriting !== patch) return;
      state.prefsWriting = null;
      if (!reply) showToast("Couldn’t save playback settings");
      if (reply && Number.isSafeInteger(reply.rev) && state.confirmedPrefs) {
        var viewer = state.brain && state.brain.viewer;
        for (var pk in patch) {
          if (!VIEWER_FIELDS[pk]) continue;
          var wireKey = VIEWER_FIELDS[pk];
          if (typeof reply[wireKey] !== typeof VIEWER_DEFAULTS[pk] && !state.serverPrefKeys[pk]) {
            // Older profile-aware Brain accepted the POST (returned rev) but omitted this newer field.
            state.confirmedPrefs[pk] = patch[pk];
            if (pk === "blur_unwatched_episodes") writeBlurFallback(viewer, !!patch[pk]);
          }
        }
      }
      applyPlaybackPrefs(reply || {});
      sendViewerPrefs();
    }
    brain.setPlaybackPrefs(body).then(brain.forViewer(finish), brain.forViewer(function () { finish(null); }));
  }

  function saveLocalTvPrefs(patch) {
    editViewerPrefs(patch, false);
    if (state.brain && state.brain.viewer.id && !persistentViewer(state.brain.viewer.id)) return;
    try {
      var cur = loadLocalTvPrefs();
      var keys = Object.keys(patch || {});
      for (var i = 0; i < keys.length; i++) {
        var k = keys[i];
        if (!state.playbackPrefs || !VIEWER_FIELDS[k]) {
          cur[k] = patch[k];
        } else if (k === "blur_unwatched_episodes" && state.prefsRev >= 0 && !state.serverPrefKeys[k]) {
          writeBlurFallback(state.brain && state.brain.viewer, !!patch[k]);
        }
      }
      localStorage.setItem(LOCAL_TV_PREFS_KEY, JSON.stringify(cur));
    } catch (_) {}
  }

  function resetLocalTvPrefs() {
    editViewerPrefs(VIEWER_DEFAULTS, true);
    applyPosterSize("regular");
    if (state.brain && state.brain.viewer.id && !persistentViewer(state.brain.viewer.id)) return;
    try { localStorage.removeItem(LOCAL_TV_PREFS_KEY); } catch (_) {}
    writeBlurFallback(state.brain && state.brain.viewer, false);
  }

  var DYE_NAMES = [];
  var DYE_WITH = {
    oxblood: "#5c1420",
    bottle: "#245940",
    ochre: "#8f5614",
    rust: "#8a321c",
    teal: "#1a5263"
  };
  (function () {
    var dyeIds = (ABI && ABI.DyeId) || {};
    var keys = Object.keys(dyeIds);
    for (var i = 0; i < keys.length; i++) {
      DYE_NAMES[dyeIds[keys[i]]] = keys[i];
    }
    if (!DYE_NAMES.length) DYE_NAMES = ["oxblood", "bottle", "ochre", "rust", "teal"];
  })();
  var lastUiDye = "";
  var lastFloorColor = "";

  // ---------------- FrameBlock Fast Path (60 fps Composite-Only Transforms & Focus Sync) ----------------
  function applyFrameBlock(settled) {
    var c = state.core;
    if (state.radarHomeStale) refreshRadarHome();
    var sm = c.u32("screen_mode");
    var sec = c.u32("section");
    var fz = c.u32("focus_zone");
    var fIdx = c.u32("focused_index");
    var dIdx = c.u32("drawer_idx");
    var SM = ABI.ScreenMode;
    var SEC = ABI.Section;
    var FZ = ABI.FocusZone;
    var snaps = state.snapshots;

    // Sync Velvet v3 Swatch Book dye from Wasm core
    var uiDyeIdx = c.u32("ui_dye");
    var dyeName = DYE_NAMES[uiDyeIdx] || "oxblood";
    if (dyeName !== lastUiDye) {
      lastUiDye = dyeName;
      document.documentElement.setAttribute("data-dye", dyeName);
    }
    var focusNeutral = c.u32("focus_neutral") !== 0;
    var focusDyeName = DYE_NAMES[c.u32("focus_dye")] || "oxblood";
    var floorColor = focusNeutral ? "#0a0908" : (DYE_WITH[focusDyeName] || DYE_WITH.oxblood);
    if (floorColor !== lastFloorColor) {
      lastFloorColor = floorColor;
      var floor = $("ambient-floor");
      if (floor) floor.style.backgroundColor = floorColor;
    }
    var reducedMotion = c.u32("reduced_motion") !== 0;
    if (reducedMotion !== art.reducedMotion) {
      art.reducedMotion = reducedMotion;
      document.documentElement.classList.toggle("reduced-motion", reducedMotion);
    }

    // View visibility & contextual Top Bar crumb
    var browsing = sm === SM.browse;
    var browseVisible = browsing && sec !== SEC.settings && sec !== SEC.search;
    setHidden("view-browse", !browseVisible);
    if (browseVisible && state._tabsNeedFit && snaps.browse) {
      fitTabs($("tab-bar"), (snaps.browse.tabs || []).length, snaps.browse.tab);
    }
    if (browseVisible && state._placesNeedFit && snaps.browse) {
      // A row that is not there never has a width, and would be measured on every frame.
      if (snaps.browse.library_sort && snaps.browse.strip && snaps.browse.strip.length) fitPlaces($("category-strip"), snaps.browse.strip_idx || 0);
      else state._placesNeedFit = false;
    }
    setHidden("view-detail", sm !== SM.detail);
    setHidden("view-series", sm !== SM.series_detail);
    setHidden("view-wall", sm !== SM.connection_wall);
    setHidden("view-collection", sm !== SM.collection);
    setHidden("view-settings", !(browsing && sec === SEC.settings));
    setHidden("view-search", !(browsing && sec === SEC.search));
    setHidden("drawer-edge-pull", !browseVisible || c.f32("drawer_t") > 0.01);

    if (sm === SM.detail) {
      setText("crumb-glyph", "←");
      setText("section-label", (snaps.chrome && snaps.chrome.trail_back) || "Details");
    } else if (sm === SM.connection_wall) {
      setText("crumb-glyph", "←");
      setText("section-label", (snaps.chrome && snaps.chrome.trail_back) || "Connections");
    } else if (sm === SM.series_detail) {
      setText("crumb-glyph", "←");
      setText("section-label", "Episodes");
    } else if (sm === SM.collection) {
      setText("crumb-glyph", "←");
      setText("section-label", (snaps.chrome && snaps.chrome.section_label) || "Library");
    } else {
      setText("crumb-glyph", "≡");
      setText("section-label", (snaps.chrome && snaps.chrome.section_label) || "Movies");
    }

    // Drawer slide transform & scrim
    var dt = c.f32("drawer_t");
    var drawerHidden = dt <= 0.002;
    setHidden("drawer", drawerHidden);
    setHidden("drawer-scrim", drawerHidden);
    if (!drawerHidden) {
      setTransform("drawer", "translate3d(" + (-450 * (1 - dt)).toFixed(1) + "px, 0, 0)");
      setOpacity("drawer-scrim", dt.toFixed(3));
    }

    // Wall scroll transform
    var eps = TUNE.settleEpsilonPx;
    var scrollY = c.f32("grid_scroll_y");
    if (browseVisible && (settled || !(Math.abs(scrollY - state.scrollY) < eps))) {
      state.scrollY = scrollY;
      setTransform("wall-track", "translate3d(0, " + (-scrollY).toFixed(1) + "px, 0)");
    }

    // Focused card + single translated Quiet Champagne lamplight focus ring
    var cards = state.gridCards;
    var nextFocus = fz === FZ.content_grid && browseVisible && fIdx < cards.length ? fIdx : -1;
    var card = nextFocus >= 0 ? cards[nextFocus] : null;
    var prevCard = state.focusCard;
    if (card !== prevCard) {
      if (prevCard) {
        prevCard.classList.remove("focused");
        prevCard.style.transform = "";
      }
      if (card) card.classList.add("focused");
      state.focusCard = card;
      state.focusScale = -1;
    }
    if (card) {
      var L = ABI.LAYOUT;
      var land = state.gridLandscape;
      var pm = posterMetrics();
      var cardW = land ? L.LANDSCAPE_W : pm.w;
      if (nextFocus !== state.focusIdx) {
        state.focusIdx = nextFocus;
        state.focusScale = -1;
        var cols = land ? 3 : pm.cols;
        var cardH = land ? L.LANDSCAPE_H : pm.h;
        var pitchX = cardW + (WALL_TRACK_W - cols * cardW) / (cols - 1);
        var pitchY = land ? L.LANDSCAPE_ROW_PITCH : pm.row_pitch;
        state.lampPos = "translate3d(" + ((nextFocus % cols) * pitchX - LAMP_PAD).toFixed(1) + "px, " +
          (Math.floor(nextFocus / cols) * pitchY - LAMP_PAD) + "px, 0) scale(";
        var lampSize = land ? "L" : ("P" + cols);
        if (lampSize !== state.lampSize) {
          state.lampSize = lampSize;
          var lamp = $("wall-focus-lamp");
          lamp.style.width = (cardW + LAMP_PAD * 2) + "px";
          lamp.style.height = (cardH + LAMP_PAD * 2) + "px";
        }
      }
      var sc = c.f32At("card_scale", nextFocus % ABI.MAX_CARD_ANIM);
      if (settled || !(Math.abs(sc - state.focusScale) * cardW < eps)) {
        state.focusScale = sc;
        var scStr = sc.toFixed(4);
        if (scStr !== state.focusScaleStr || card !== prevCard) {
          state.focusScaleStr = scStr;
          card.style.transform = "scale(" + scStr + ")";
        }
        setTransform("wall-focus-lamp", state.lampPos + scStr + ")");
      }
      setHidden("wall-focus-lamp", false);
      updateArtWindow(nextFocus, false);
    } else {
      state.focusIdx = -1;
      setHidden("wall-focus-lamp", true);
    }

    // Drawer focus (skipping `.drawer-sep` divider)
    var drawerNav = $("drawer-nav");
    if (drawerNav) {
      var dItems = drawerNav.querySelectorAll(".drawer-item");
      setZoneFocus("drawer-nav", fz === FZ.drawer ? (dItems[dIdx] || null) : null);
    }

    var tabFocusIdx = c.u32("tab");
    if (snaps.browse && snaps.browse.tabs) {
      if (snaps.browse.library_sort_focused) tabFocusIdx = snaps.browse.tabs.length;
      else if (snaps.browse.library_filter && snaps.browse.library_filter.focused) tabFocusIdx = snaps.browse.tabs.length + 1;
    }
    syncZoneFocus("tab-bar", fz === FZ.top_tabs, tabFocusIdx);
    if (snaps.browse) {
      syncZoneFocus("category-strip", fz === FZ.category_strip, snaps.browse.strip_idx);
    }
    if (snaps.detail) {
      syncZoneFocus("detail-actions", fz === FZ.detail_actions, snaps.detail.action_idx);
      syncZoneFocus("detail-connections", fz === FZ.detail_connections, snaps.detail.conn_idx);
      syncClipFocus("detail-extras", fz === FZ.detail_extras, snaps.detail.extra_idx);
    }
    if (snaps.series) {
      var sSeasons = $("series-seasons");
      var activeSeasonEl = null;
      if (fz === FZ.series_seasons && sSeasons) {
        for (var ss = 0; ss < sSeasons.children.length; ss++) {
          if (parseInt(sSeasons.children[ss].dataset.i, 10) === snaps.series.season_idx) {
            activeSeasonEl = sSeasons.children[ss];
            break;
          }
        }
      }
      setZoneFocus("series-seasons", activeSeasonEl);
      var epFocusMode = snaps.series.ep_focus || "row";
      var epZone = fz === FZ.series_episodes;
      syncZoneFocus("series-episodes", epZone && epFocusMode === "row", snaps.series.episode_idx);
      $("series-radar-chip").classList.toggle("focused", epZone && epFocusMode === "radar");
      $("series-save-chip").classList.toggle("focused", epZone && epFocusMode === "save_title");
      $("series-mark-season-chip").classList.toggle("focused", epZone && epFocusMode === "mark_season");
      var epRows = $("series-episodes").children;
      for (var ei = 0; ei < epRows.length; ei++) {
        var chip = epRows[ei].querySelector(".ep-mark-chip");
        if (chip) chip.classList.toggle("focused", epZone && epFocusMode === "mark_episode" && ei === snaps.series.episode_idx);
      }
      syncClipFocus("series-extras", fz === FZ.series_extras, snaps.series.extra_idx);
      setTransform("series-list", "translate3d(0, " + (-c.f32("episode_scroll_y")).toFixed(1) + "px, 0)");
    }

    // Settings 3-column focus + scroll transform
    if (snaps.settings) {
      syncZoneFocus("settings-tabs", fz === FZ.settings_tabs, snaps.settings.tab);
      var curRowEl = state.settingsRowEls[snaps.settings.row_idx] || null;
      setZoneFocus("settings-rows", (sec === SEC.settings && fz === FZ.content_grid) ? curRowEl : null);
      for (var sr = 0; sr < state.settingsRowEls.length; sr++) {
        state.settingsRowEls[sr].classList.toggle("focused-dim", sec === SEC.settings && fz === FZ.settings_options && sr === snaps.settings.row_idx);
      }
      var curOptEl = state.settingsOptEls[snaps.settings.option_idx] || null;
      setZoneFocus("inspector-options", (sec === SEC.settings && fz === FZ.settings_options) ? curOptEl : null);
      setTransform("settings-rows", "translate3d(0, " + (-c.f32("settings_scroll_y")).toFixed(1) + "px, 0)");
    }

    // Search focus + scroll transform
    if (snaps.search && sec === SEC.search) {
      syncZoneFocus("search-keyboard", fz === FZ.search_keyboard, snaps.search.key_idx);
      syncZoneFocus("search-filters", fz === FZ.search_filters, snaps.search.filter);
      syncZoneFocus("search-hops", fz === FZ.search_hops, snaps.search.hop_idx || 0);
      syncZoneFocus("search-grid", fz === FZ.search_results, fIdx);
      setTransform("search-grid", "translate3d(0, " + (-c.f32("grid_scroll_y")).toFixed(1) + "px, 0)");
    }

    // Connection Wall focus + scroll transform
    if (snaps.wall && sm === SM.connection_wall) {
      syncZoneFocus("wall-siblings", fz === FZ.wall_siblings, snaps.wall.strip_focus || 0);
      syncZoneFocus("wall-items", fz === FZ.wall_grid, snaps.wall.focus_idx || 0);
      setTransform("wall-items", "translate3d(0, " + (-c.f32("wall_scroll_y")).toFixed(1) + "px, 0)");
    }

    // Folder card focus + scroll transform
    if (snaps.collection && sm === SM.collection) {
      $("collection-sort").classList.toggle("focused", fz === FZ.collection_sort);
      syncClipFocus("collection-list", fz === FZ.collection_list, c.u32("clip_idx"));
      setTransform("collection-list", "translate3d(0, " + (-c.f32("collection_scroll_y")).toFixed(1) + "px, 0)");
    }

    // Focus also moves without a new snapshot. This returns at once while the hints stay the same.
    renderHints();

    // Source Picker scroll transform
    if (snaps.picker) {
      setTransform("picker-list", "translate3d(0, " + (-c.f32("picker_scroll_y")).toFixed(1) + "px, 0)");
    }

    // Playback OSD alpha + live pill/scrub focus + scrub scaleX + Rail/Tray/House Lights/Credit Dark
    if (state.player && (state.player.active || (snaps.playback && snaps.playback.post_episode))) {
      var osdA = c.f32("osd_alpha");
      setOpacity("osd", osdA.toFixed(3));
      if (state.captions && !state.captions._safeRect) state.captions.setOsdLift(osdA > 0.15);

      var pos = c.f32("playback_pos");
      var dur = c.f32("playback_dur");
      setText("osd-pos", fmtTime(pos));
      setText("osd-dur", fmtTime(dur));
      var frac = dur > 0 ? Math.min(1, Math.max(0, pos / dur)) : 0;
      setTransform("osd-scrub-fill", "scaleX(" + frac.toFixed(4) + ")");

      // Live OSD control focus sync every frame (fixes frozen Left/Right pill highlight!)
      var osdCtrl = c.u32("osd_control");
      var osdZone = fz === FZ.playback_osd && osdA > 0.05;
      var trackEl = $("osd-scrub-track");
      if (trackEl) trackEl.classList.toggle("focused", osdZone && osdCtrl === 0);
      var pillWrap = $("osd-pills");
      if (pillWrap) {
        var nextPill = null;
        if (osdZone && osdCtrl > 0) {
          for (var pi = 0; pi < pillWrap.children.length; pi++) {
            if (parseInt(pillWrap.children[pi].dataset.i, 10) === osdCtrl) {
              nextPill = pillWrap.children[pi];
              break;
            }
          }
        }
        setZoneFocus("osd-pills", nextPill);
      }

      // Projectionist Rail slide + scroll + focus
      var rt = c.f32("rail_t");
      setTransform("rail", "translate3d(" + (600 * (1 - rt)).toFixed(1) + "px, 0, 0)");
      if (snaps.playback && snaps.playback.rail_open) {
        setTransform("rail-list", "translate3d(0, " + (-c.f32("rail_scroll_y")).toFixed(1) + "px, 0)");
        syncZoneFocus("rail-tabs", fz === FZ.playback_rail_tabs, snaps.playback.rail_tab);
        syncZoneFocus("rail-list", fz === FZ.playback_rail_list, snaps.playback.rail_idx);
      }

      // Episode Tray scroll + focus
      if (snaps.playback && snaps.playback.tray) {
        syncZoneFocus("tray-seasons", fz === FZ.playback_tray_seasons, snaps.playback.tray.season_idx);
        syncZoneFocus("tray-episodes", fz === FZ.playback_tray_episodes, snaps.playback.tray.episode_idx);
        setTransform("tray-episodes", "translate3d(" + (-c.f32("tray_scroll_x")).toFixed(1) + "px, 0, 0)");
      }

      // Credit Dark & House Lights (with gentle sinusoidal OLED burn-in drift)
      var cd = c.f32("credit_dark");
      setHidden("credit-dark-scrim", cd <= 0.01);
      if (cd > 0.01) setOpacity("credit-dark-scrim", cd.toFixed(3));

      var hv = c.f32("house_veil");
      setHidden("house-lights", hv <= 0.01);
      if (hv > 0.01) {
        setOpacity("house-lights", hv.toFixed(3));
        var driftT = Date.now() / 12000;
        setTransform("house-lights-card", "translate3d(" + (Math.sin(driftT) * 18).toFixed(1) + "px, " + (Math.cos(driftT * 0.7) * 12).toFixed(1) + "px, 0)");
      }
    }
  }

  var zoneFocus = {};

  function setZoneFocus(id, next) {
    var prev = zoneFocus[id] || null;
    if (prev === next) return;
    if (prev) prev.classList.remove("focused");
    if (next) next.classList.add("focused");
    zoneFocus[id] = next;
  }

  function syncZoneFocus(id, active, idx) {
    var parent = $(id);
    if (!parent) return;
    setZoneFocus(id, active ? (parent.children[idx] || null) : null);
  }

  // ---------------- D-Pad + Hold-OK + Media Keys + Setup D-Pad + Modality-Latched Magic Remote ----------------
  function setInputMode(mode) {
    if (document.body.getAttribute("data-input") !== mode) {
      document.body.setAttribute("data-input", mode);
    }
  }

  function cancelPendingOkHold() {
    if (state.okHoldTimer) {
      clearTimeout(state.okHoldTimer);
      state.okHoldTimer = 0;
    }
    state.okHoldFired = false;
  }

  function isAtRootBack() {
    var c = state.core;
    if (!c) return true;
    if (c.u32("overlay_mask") !== 0) return false;
    if (c.u32("screen_mode") !== ABI.ScreenMode.browse) return false;
    // Movies, or the section the engine opened this viewer's session on.
    var section = c.u32("section");
    var chrome = state.snapshots.chrome;
    if (section !== ABI.Section.movies && !(chrome && chrome.landing_section === section)) return false;
    return c.u32("focus_zone") === ABI.FocusZone.top_tabs;
  }

  // Enter in a Settings field.
  function submitField(id) {
    if (id === "brain-url-input") connectBrain($("brain-url-input").value);
    else if (id === "tv-pair-input") pairTv($("tv-pair-input").value);
  }

  // Closes the on-screen keyboard. Done also submits. Neither may leave setup or the app, and
  // Samsung needs the key's default action, so nothing here prevents it.
  function handleImeKey(done) {
    var field = document.activeElement;
    if (!field || field.tagName !== "INPUT") return;
    field.blur();
    if (!$("setup-overlay").hidden) {
      $("setup-connect-btn").focus();
      if (done) $("setup-connect-btn").click();
    } else if (done) submitField(field.id);
  }

  function handleSetupKey(ev) {
    var kc = Platform.mapKey(ev);
    if (kc === 461 || kc === 27) {
      ev.preventDefault();
      Platform.exit();
      return;
    }
    var focusables = [$("setup-url")];
    if (!$("setup-pair-row").hidden) focusables.push($("setup-code"));
    focusables.push($("setup-connect-btn"), $("setup-discover-btn"));
    var cur = focusables.indexOf(document.activeElement);
    if (cur < 0) cur = 0;
    if (kc === 40 || kc === 39) {
      ev.preventDefault();
      focusables[(cur + 1) % focusables.length].focus();
    } else if (kc === 38 || kc === 37) {
      ev.preventDefault();
      focusables[(cur - 1 + focusables.length) % focusables.length].focus();
    } else if (kc === 13) {
      if (document.activeElement && document.activeElement.tagName === "INPUT") {
        ev.preventDefault();
        $("setup-connect-btn").click();
      }
    }
  }

  function bindInput() {
    var DA = ABI.DpadAction;
    var PK = ABI.PointerKind;

    document.addEventListener("keydown", function (ev) {
      var kc = Platform.mapKey(ev);
      var rep = !!ev.repeat;

      if (kc === KEY_IME_DONE || kc === KEY_IME_CANCEL) {
        handleImeKey(kc === KEY_IME_DONE);
        return;
      }

      if (!$("setup-overlay").hidden) {
        handleSetupKey(ev);
        return;
      }

      if (document.activeElement && (document.activeElement.tagName === "INPUT" || document.activeElement.tagName === "TEXTAREA")) {
        if (kc === 27 || kc === 461) {
          document.activeElement.blur();
          ev.preventDefault();
        } else if (kc === 13) {
          ev.preventDefault();
          var actId = document.activeElement.id;
          document.activeElement.blur();
          submitField(actId);
        }
        return;
      }

      setInputMode("dpad");

      // webOS Back = 461, Escape = 27, Backspace = 8 (ignore key repeat to prevent multi-layer bounce)
      if (kc === 461 || kc === 27 || kc === 8) {
        ev.preventDefault();
        if (rep) return;
        cancelPendingOkHold();
        if (cancelSwitchOrRevert()) return;
        // Cancel any in-flight stream resolve cleanly
        if (state.toastTimer === 0 && !$("toast").hidden && !state.player.active) {
          state.playGen += 1;
          hideToast();
        }
        if (isAtRootBack()) {
          Platform.exit();
          return;
        }
        state.core.dpad(DA.back, false);
        requestFrame();
        return;
      }

      // Number keys ('0'..'9' and the numeric keypad). Only first press enters a PIN digit.
      var digit = kc >= 48 && kc <= 57 ? kc - 48 : (kc >= 96 && kc <= 105 ? kc - 96 : -1);
      if (digit >= 0 && DA["digit_" + digit] !== undefined) {
        ev.preventDefault();
        if (!rep) {
          state.core.dpad(DA["digit_" + digit], false);
          requestFrame();
        }
        return;
      }

      if (kc === 38) { ev.preventDefault(); state.core.dpad(DA.up, rep); requestFrame(); return; }
      if (kc === 40) { ev.preventDefault(); state.core.dpad(DA.down, rep); requestFrame(); return; }
      if (kc === 37) { ev.preventDefault(); state.core.dpad(DA.left, rep); requestFrame(); return; }
      if (kc === 39) { ev.preventDefault(); state.core.dpad(DA.right, rep); requestFrame(); return; }

      // OK / Enter with Hold-OK (550ms -> long_select = Details)
      if (kc === 13) {
        ev.preventDefault();
        if (Date.now() - state.lastClickMs < 140) return;
        if (!rep) {
          state.okHoldFired = false;
          state.okHoldTimer = setTimeout(function () {
            state.okHoldTimer = 0;
            state.okHoldFired = true;
            state.core.dpad(DA.long_select, false);
            requestFrame();
          }, 550);
        }
        return;
      }

      // Media keys (webOS codes; see Platform.mapKey): Play=415, Pause=19, Play/Pause=179, Stop=413, FF=417, RW=412, Next=425/33, Prev=424/34, Info=457, T=84
      if (kc === 415) {
        ev.preventDefault();
        if (rep) return;
        if (state.player && state.player.active) playOrReclaim(false);
        else state.core.dpad(DA.play_pause, false);
        requestFrame();
        return;
      }
      if (kc === 19) {
        ev.preventDefault();
        if (rep) return;
        if (state.player && state.player.active) {
          if (!pauseRecoveryHold()) state.player.pause();
        }
        else state.core.dpad(DA.play_pause, false);
        requestFrame();
        return;
      }
      if (kc === 179) {
        ev.preventDefault();
        if (rep) return;
        state.core.dpad(DA.play_pause, false);
        requestFrame();
        return;
      }
      if (kc === 413) {
        ev.preventDefault();
        if (rep) return;
        executeCommand({ cmd: "stop" });
        return;
      }
      if (kc === 417 || kc === 412) {
        ev.preventDefault();
        if (rep) {
          state.scrubRepeatCount += 1;
          if (state.scrubRepeatCount % 5 !== 0) return;
        } else {
          state.scrubRepeatCount = 0;
        }
        state.core.seekInput(kc === 417 ? 1 : -1, rep);
        requestFrame();
        return;
      }
      if ((kc === 425 || kc === 176 || kc === 33) && DA.media_next !== undefined) {
        ev.preventDefault();
        if (!rep) { state.core.dpad(DA.media_next, false); requestFrame(); }
        return;
      }
      if ((kc === 424 || kc === 177 || kc === 34) && DA.media_prev !== undefined) {
        ev.preventDefault();
        if (!rep) { state.core.dpad(DA.media_prev, false); requestFrame(); }
        return;
      }
      if ((kc === 457 || kc === 84) && DA.trailer !== undefined) {
        ev.preventDefault();
        if (!rep) { state.core.dpad(DA.trailer, false); requestFrame(); }
        return;
      }
    });

    document.addEventListener("keyup", function (ev) {
      if (ev.keyCode === 13 && state.okHoldTimer) {
        clearTimeout(state.okHoldTimer);
        state.okHoldTimer = 0;
        if (!state.okHoldFired && Date.now() - state.lastClickMs >= 140) {
          state.core.dpad(DA.select, false);
          requestFrame();
        }
      }
    });

    // LG webOS cursorStateChange (Magic Remote wake/sleep)
    document.addEventListener("cursorStateChange", function (ev) {
      state.cursorVisible = !!(ev && ev.detail && ev.detail.visibility);
      setInputMode(state.cursorVisible ? "pointer" : "dpad");
    });

    // Real pointer travel (>12px) re-arms pointer mode; 120ms dwell focuses silently
    document.addEventListener("mousemove", function (ev) {
      if (state.lastMouseX < 0) {
        state.lastMouseX = ev.clientX;
        state.lastMouseY = ev.clientY;
        return;
      }
      var dx = ev.clientX - state.lastMouseX;
      var dy = ev.clientY - state.lastMouseY;
      if (dx * dx + dy * dy > 144) {
        state.lastMouseX = ev.clientX;
        state.lastMouseY = ev.clientY;
        setInputMode("pointer");
      }
    });

    function pointAt(node, click) {
      if (!node.markEpisode) return state.core.pointer(click ? PK.click : PK.hover, node.z, node.i);
      // Hover targets the row even on a direct click. Right selects its chip
      // only for aired episodes. Never send OK if focus stayed on Play.
      if (!state.core.pointer(PK.hover, node.z, node.i)) return false;
      state.core.dpad(DA.right, false);
      if (click) {
        var snapshot = state.core.readSnapshot(1 << ABI.Region.series);
        var series = snapshot && snapshot.series;
        if (series && series.episode_idx === node.i && series.ep_focus === "mark_episode") {
          state.core.dpad(DA.select, false);
        }
      }
      return true;
    }

    $("stage").addEventListener("mouseover", function (ev) {
      if (document.body.getAttribute("data-input") !== "pointer") return;
      if (!$("setup-overlay").hidden) return;
      var node = findZoneTarget(ev.target);
      if (!node) return;
      if (state.hoverTimer) clearTimeout(state.hoverTimer);
      state.hoverTimer = setTimeout(function () {
        if (pointAt(node, false)) requestFrame();
      }, 120);
    });

    $("stage").addEventListener("click", function (ev) {
      if (!$("setup-overlay").hidden) return;
      var node = findZoneTarget(ev.target);
      if (!node) return;
      state.lastClickMs = Date.now();
      cancelPendingOkHold();
      if (state.hoverTimer) { clearTimeout(state.hoverTimer); state.hoverTimer = 0; }
      if (pointAt(node, true)) requestFrame();
    });

    // Click-to-seek on OSD scrub track
    $("osd-scrub-track").addEventListener("click", function (ev) {
      if (!state.player || !state.player.active || !state.player.video) return;
      var dur = state.player.video.duration;
      if (!isFinite(dur) || dur <= 0) return;
      var rect = ev.currentTarget.getBoundingClientRect();
      var frac = Math.min(1, Math.max(0, (ev.clientX - rect.left) / Math.max(1, rect.width)));
      state.lastClickMs = Date.now();
      state.player.seekTo(frac * dur);
      requestFrame();
    });

    document.addEventListener("wheel", function (ev) {
      if (!$("setup-overlay").hidden) return;
      if (document.activeElement && document.activeElement.tagName === "INPUT") return;
      var now = Date.now();
      if (now - state.lastWheelMs < 120) return;
      state.lastWheelMs = now;
      if (state.core.pointer(ev.deltaY > 0 ? PK.wheel_down : PK.wheel_up, 0, 0)) requestFrame();
    }, { passive: true });

    // Top-bar crumb: Back on sub-screens, open Drawer on Browse
    $("drawer-trigger").addEventListener("click", function () {
      state.lastClickMs = Date.now();
      var sm = state.core.u32("screen_mode");
      if (sm !== ABI.ScreenMode.browse) {
        state.core.dpad(DA.back, false);
      } else {
        // Open drawer reliably regardless of current column via long_select in Settings or repeated/direct open
        if (state.core.u32("focus_zone") === ABI.FocusZone.drawer) {
          state.core.dpad(DA.right, false);
        } else {
          state.core.dpad(DA.left, false);
          if (state.core.u32("focus_zone") !== ABI.FocusZone.drawer) {
            // Ensure drawer opens even when focused in col > 0
            for (var g = 0; g < 6 && state.core.u32("focus_zone") !== ABI.FocusZone.drawer; g++) {
              state.core.dpad(DA.left, false);
            }
          }
        }
      }
      requestFrame();
    });

    // Search system IME input bridge
    var searchInput = $("search-input");
    var composing = false;
    function onSearchInput() {
      var q = String(searchInput.value || "").trim();
      state.core.feed(ABI.FeedKind.search_query, q, 0);
      requestFrame();
      if (state.searchTimer) {
        clearTimeout(state.searchTimer);
        state.searchTimer = 0;
      }
      if (q.length < 2 || !state.brain.connected) {
        cancelSearch();
        if (!q) {
          var cleared = root.VelvetBrain.composeSearchHomeSnapshot(state.lastHomeRaw, "[]", null);
          feedHome(cleared);
          requestFrame();
        }
        return;
      }
      state.searchTimer = setTimeout(function () {
        state.searchTimer = 0;
        if (state.brain.connected) runSearch(q);
      }, TUNE.searchDebounceMs);
    }
    searchInput.addEventListener("compositionstart", function () { composing = true; });
    searchInput.addEventListener("compositionend", function () {
      composing = false;
      onSearchInput();
    });
    searchInput.addEventListener("input", function (ev) {
      if (composing || ev.isComposing) return;
      onSearchInput();
    });

    // Settings & Setup Brain connection buttons
    $("btn-brain-connect").addEventListener("click", function () {
      state.brainSourceManual = true;
      connectBrain($("brain-url-input").value);
    });
    $("btn-brain-discover").addEventListener("click", function () {
      state.brainSourceManual = false;
      discoverAndConnect();
    });
    $("btn-tv-pair").addEventListener("click", function () {
      pairTv($("tv-pair-input").value);
    });
    $("setup-connect-btn").addEventListener("click", function () {
      var code = $("setup-code").value.trim();
      if (!$("setup-pair-row").hidden && code) {
        pairTv(code);
      } else {
        state.brainSourceManual = true;
        connectBrain($("setup-url").value);
      }
    });
    $("setup-discover-btn").addEventListener("click", function () {
      state.brainSourceManual = false;
      discoverAndConnect();
    });

    // App lifecycle: webOSLaunch, webOSRelaunch, visibilitychange, blur, online, beforeunload
    window.addEventListener("blur", function () {
      cancelPendingOkHold();
      if (state.hoverTimer) { clearTimeout(state.hoverTimer); state.hoverTimer = 0; }
    });

    document.addEventListener("visibilitychange", function () {
      if (document.hidden) {
        cancelPendingOkHold();
        cancelDiscoveryRetry();
        if (state.hoverTimer) { clearTimeout(state.hoverTimer); state.hoverTimer = 0; }
        if (state.lowRateTimer) { clearTimeout(state.lowRateTimer); state.lowRateTimer = 0; }
        if (state.player && state.player.active) {
          if (!pauseRecoveryHold()) state.player.pause();
          state.player._reportProgress(false, false, true);
        }
        stopDetailTrailer();
        Platform.keepScreenOn(false);
        if (NavSounds && NavSounds.suspend) NavSounds.suspend();
        // Last: the pause and its progress report above still need the player.
        if (state.player) Platform.onHide(state.player.video);
      } else {
        if (state.player) Platform.onShow(state.player.video);
        if (NavSounds && NavSounds.resume) NavSounds.resume();
        settleDeferredRevert();
        runRecoveryCheck(state.recoveryHold);
        if (state.brain && state.brain.connected && !state.brain.wsConnected) {
          state.brain.connectWs();
        }
        if (state.discoveryWarming && state.brain.connected) loadDiscovery().catch(function () {});
        requestFrame();
      }
    });

    document.addEventListener("webOSLaunch", function () {
      requestFrame();
    });

    document.addEventListener("webOSRelaunch", function () {
      if (state.brain && state.brain.connected && !state.brain.wsConnected) {
        state.brain.connectWs();
      }
      requestFrame();
    });

    window.addEventListener("online", function () {
      if (state.brain && state.brain.baseUrl && !state.brain.connected) {
        connectBrain(state.brain.baseUrl);
      } else if (state.brain && state.brain.connected && !state.brain.wsConnected) {
        state.brain.connectWs();
      }
    });

    window.addEventListener("beforeunload", function () {
      cancelDiscoveryRetry();
      Platform.keepScreenOn(false);
      if (state.player && state.player.active) state.player.stop(false, false, true);
    });
  }

  function findZoneTarget(el) {
    var cur = el;
    while (cur && cur !== document.body) {
      if (cur.dataset && cur.dataset.z !== undefined && cur.dataset.i !== undefined) {
        return { z: parseInt(cur.dataset.z, 10), i: parseInt(cur.dataset.i, 10), markEpisode: cur.dataset.markEpisode === "1" };
      }
      cur = cur.parentElement;
    }
    return null;
  }

  // ---------------- Brain release status (Settings › About) ----------------
  var BRAIN_UPDATE_DELAY_MS = 12000;
  var BRAIN_UPDATE_TIMEOUT_MS = 4000;
  var brainUpdateTimer = null;
  var serviceRead = null;
  function clearServices() {
    if (!serviceRead) return;
    serviceRead = null;
    if (state.core && ABI.FeedKind.service_status) state.core.feed(ABI.FeedKind.service_status, "{}", 0);
    requestFrame();
  }

  function fetchServiceStatus() {
    var brain = state.brain, kind = ABI.FeedKind.service_status;
    if (!brain || !brain.connected || !kind || !brain.getServiceStatusRaw) return;
    var viewer = brain.viewer, now = Date.now();
    if (!viewer || !viewer.id) return;
    if (serviceRead && serviceRead.viewer === viewer && now - serviceRead.time < 60000) return;
    var read = serviceRead = { viewer: viewer, time: now, connection: state.connectionSeq };
    brain.getServiceStatusRaw(4000).catch(function () { return ""; }).then(function (body) {
      if (serviceRead !== read || state.connectionSeq !== read.connection || brain.viewer !== viewer) return;
      if (!body || !body.trim()) return clearServices();
      state.core.feed(kind, body, 0);
      requestFrame();
    });
  }

  function scheduleBrainUpdateCheck() {
    var kind = ABI.FeedKind.brain_update;
    var connection = state.connectionSeq;
    if (kind === undefined || typeof state.brain.getUpdateStatusRaw !== "function") return;
    if (brainUpdateTimer) clearTimeout(brainUpdateTimer);
    brainUpdateTimer = setTimeout(function () {
      brainUpdateTimer = null;
      if (connection !== state.connectionSeq) return;
      fetchServiceStatus();
      state.brain.getUpdateStatusRaw(BRAIN_UPDATE_TIMEOUT_MS)
        .catch(function () { return ""; }).then(function (raw) {
          if (connection !== state.connectionSeq) return;
          state.core.feed(kind, raw, 0);
          requestFrame();
        });
    }, BRAIN_UPDATE_DELAY_MS);
  }

  // ---------------- Brain Connection & Startup ----------------
  function applyPlaybackPrefs(ev) {
    if (!ev) return;
    // A late GET or POST cannot roll back a newer socket revision. Keep local
    // edits visible until the server has acknowledged the last key repeat.
    var base = state.confirmedPrefs;
    if (!base) {
      base = state.confirmedPrefs = Object.assign({}, VIEWER_DEFAULTS);
      try {
        var fbKey = blurFallbackKey(state.brain && state.brain.viewer);
        if (fbKey) {
          var fbMap = JSON.parse(localStorage.getItem("velvet_tv_blur_fallback_v1") || "{}") || {};
          if (typeof fbMap[fbKey] === "boolean") base.blur_unwatched_episodes = fbMap[fbKey];
        }
      } catch (_) {}
    }
    if (ev.rev == null || ev.rev >= state.prefsRev) {
      if (Number.isSafeInteger(ev.rev)) state.prefsRev = ev.rev;
      for (var key in VIEWER_FIELDS) {
        var value = ev[VIEWER_FIELDS[key]];
        if (typeof value === typeof VIEWER_DEFAULTS[key]) {
          state.serverPrefKeys[key] = true;
          base[key] = value;
          if (key === "blur_unwatched_episodes") {
            writeBlurFallback(state.brain && state.brain.viewer, false);
          }
        }
      }
    }
    var pp = Object.assign({}, base, state.prefsWriting || {}, state.prefsQueued, state.ephemeralPrefs);
    if (state.brain.viewer.id) state.playbackPrefs = pp;
    state.core.feed(ABI.FeedKind.settings, JSON.stringify(pp), 0);
    if (pp.sub_lang && state.player && state.player.setPreferredSubLang) state.player.setPreferredSubLang(pp.sub_lang);
    if (state.captions) state.captions.setAppearance({
      style: pp.sub_style, opacity: pp.sub_opacity, color: pp.sub_color,
      size: pp.sub_size, position: pp.sub_position, stream_styling: pp.sub_stream_styling,
      speaker_sfx: pp.sub_speaker_sfx, default_mode: pp.sub_default
    });
    requestFrame();
  }

  function cancelDiscoveryRetry() {
    if (state.discoveryRetry) clearTimeout(state.discoveryRetry);
    state.discoveryRetry = 0;
    state.discoveryBusy = false;
    state.discoveryGen += 1;
  }

  function showDiscovery(raw, catalog, afterWatching) {
    var library = catalog.library;
    state.discoveryRaw = raw;
    state.discoveryShown = JSON.stringify([catalog.categories, library]);
    state.hybridLibrary = !!library && library.enabled === true && library.library_only !== true;
    syncEpisodeFilter(loadLocalTvPrefs().owned_only === true);
    state.core.feed(ABI.FeedKind.discovery, afterWatching ? JSON.stringify(Object.assign({ after_watching: true }, catalog)) : raw, 0);
    requestFrame();
  }

  // Something was watched, so a smart playlist may have run empty or have something for the first
  // time. Nothing else of the catalog goes by that, and no answer changes nothing. When more did
  // change, that is a new catalog, and all of it is asked for.
  function refreshLibraryShelves() {
    var brain = state.brain;
    var gen = state.libraryGen += 1;
    return brain.progressSettled().then(brain.forViewer(function () {
      if (gen !== state.libraryGen) return;
      // One on its way may have been put together before. Ask for all of it again.
      if (state.discoveryBusy || !state.discoveryRaw) return loadDiscovery();
      var catalogGen = state.discoveryGen;
      return brain.getDiscoveryRaw().then(brain.forViewer(function (raw) {
        // A catalog asked for since then knows better.
        if (gen !== state.libraryGen || catalogGen !== state.discoveryGen) return;
        var base = JSON.parse(raw);
        if (!base || !Array.isArray(base.categories)) return;
        if (JSON.stringify(base.categories) !== JSON.stringify(JSON.parse(state.discoveryBase).categories)) return loadDiscovery();
        var catalog = JSON.parse(state.discoveryRaw);
        var library = base.library;
        if (JSON.stringify(catalog.library) === JSON.stringify(library)) return;
        catalog.library = library;
        showDiscovery(JSON.stringify(catalog), catalog, true);
      }));
    }));
  }

  // On a cold start the Brain answers without the shelves of addons it has not
  // read yet, and says so. Ask again a few times. A new load, another viewer,
  // a lost connection and a hidden app all end the retries.
  var DISCOVERY_RETRIES = 3;
  var DISCOVERY_RETRY_MS = 2500;

  function loadDiscovery(retry) {
    var brain = state.brain;
    var left = retry ? retry.left : DISCOVERY_RETRIES;
    if (retry) state.discoveryGen += 1;
    else cancelDiscoveryRetry();
    var gen = state.discoveryGen;
    state.discoveryBusy = true;
    // `seen`: this load or the one it retries has an answer on screen.
    function again(seen) {
      if (left <= 0 || document.hidden) return;
      state.discoveryRetry = setTimeout(function () {
        state.discoveryRetry = 0;
        if (brain.connected) loadDiscovery({ left: left - 1, seen: seen }).catch(function () {});
      }, DISCOVERY_RETRY_MS);
    }
    return brain.getMergedDiscovery(state.wrestlingEnabled).then(brain.forViewer(function (answer) {
      if (gen !== state.discoveryGen) return;
      state.discoveryBusy = false;
      state.discoveryBase = answer.base;
      var raw = answer.merged;
      var catalog = JSON.parse(raw);
      state.discoveryWarming = catalog.addon_catalogs_warming === true;
      // A retry that learned nothing new leaves the screen alone.
      if (!(retry && retry.seen) || state.discoveryShown !== JSON.stringify([catalog.categories, catalog.library])) showDiscovery(raw, catalog);
      if (state.discoveryWarming) again(true);
    }), brain.forViewer(function (err) {
      // This load may have replaced a retry that was still due.
      if (gen === state.discoveryGen) {
        state.discoveryBusy = false;
        again(retry && retry.seen);
      }
      throw err;
    }));
  }

  function loadViewer() {
    var brain = state.brain;
    var FK = ABI.FeedKind;
    // An offline Home belongs to a verified Brain and the viewer selected on
    // this TV. Do not flash the last viewer's progress during profile lookup.
    var cached = brain.getCachedHome();
    if (cached) {
      state.lastHomeRaw = cached;
      state.homeLive = false;
      feedHome(cached);
      requestFrame();
    }
    if (persistentViewer(brain.viewer.id)) {
      brain.getPlaybackPrefs().then(brain.forViewer(applyPlaybackPrefs)).catch(function () {});
    }
    brain.getHouseholdPrefs().then(brain.forViewer(function (hp) {
      if (hp && Object.prototype.hasOwnProperty.call(hp, "lights_out_mins")) {
        state.core.feed(FK.settings, JSON.stringify({ lights_out_mins: hp.lights_out_mins }), 0);
        requestFrame();
      }
    })).catch(function () {});
    brain.getWrestlingSettings().catch(function () { return null; }).then(brain.forViewer(function (ws) {
      if (ws && typeof ws.enabled === "boolean") {
        state.wrestlingEnabled = ws.enabled;
        state.core.feed(FK.settings, JSON.stringify({ wrestling_enabled: ws.enabled }), 0);
        requestFrame();
      }
      return loadDiscovery();
    })).catch(function () {});
    return loadHome().catch(brain.forViewer(function () {
      if (!cached) state.core.feedFailed(FK.home);
      showToast("Couldn’t refresh Home");
      requestFrame();
    }));
  }

  // Check the compact payload before changing the shell viewer. Otherwise the
  // engine could reject the new roster while HTTP requests use its active ID.
  function projectProfiles(data) {
    var validId = root.VelvetBrain.profileHeader;
    if (!data || data.ok === false || !Array.isArray(data.profiles) || !validId(data.active_id) ||
        !validId(data.default_id)) throw new Error("Invalid profiles");
    var active = data.active_id;
    var temporary = active.indexOf("viewer:") === 0;
    var limit = temporary ? 19 : 18; // Everyone, 16 saved, Guest, and the active Tonight viewer.
    if (!data.profiles.length || data.profiles.length > limit) throw new Error("Invalid roster size");
    var seen = Object.create(null);
    var profiles = data.profiles.map(function (p) {
      if (!p || !validId(p.id) || seen[p.id] || typeof p.name !== "string" || !p.name.trim() ||
          p.name.length > 160 || encodeURIComponent(p.name).replace(/%../g, "x").length > 160)
        throw new Error("Invalid profile");
      seen[p.id] = true;
      var profile = { id: p.id, name: p.name };
      if (DYE_NAMES.indexOf(p.color) >= 0) profile.color = p.color;
      // Lock and kids flags are additive: absent means an ordinary profile.
      if (p.is_kids === true) profile.is_kids = true;
      if (p.pin_required === true) {
        profile.pin_required = true;
        profile.pin_length = pinLength(p.pin_length);
      }
      if (restrictedProfile(p)) profile.restricted = true;
      return profile;
    });
    if (!seen[active]) {
      if (!temporary || profiles.length >= limit) throw new Error("Missing active profile");
      profiles.push({ id: active, name: active.slice("viewer:".length) });
    }
    var out = { action: "profiles", ok: true, profiles: profiles, active_id: active, default_id: data.default_id };
    if (data.parental_pin_configured === true) {
      out.parental_pin_configured = true;
      out.parental_pin_length = pinLength(data.parental_pin_length);
    }
    var activeRow = data.profiles.filter(function (p) { return p && p.id === active; })[0];
    if (data.active_restricted === true || (activeRow && restrictedProfile(activeRow))) out.active_restricted = true;
    out._policy_rev = activeRow && typeof activeRow.policy_rev === "number" &&
      isFinite(activeRow.policy_rev) && activeRow.policy_rev >= 0
      ? Math.floor(activeRow.policy_rev) : 0;
    return out;
  }

  function pinLength(n) {
    return typeof n === "number" && n >= 4 && n <= 6 && Math.floor(n) === n ? n : 4;
  }

  // Mirrors velvet-proto `Profile::is_restricted`: kids, a maturity ceiling,
  // a non-default unrated policy, or any source/library limit.
  function restrictedProfile(p) {
    var sp = p.source_policy && typeof p.source_policy === "object" ? p.source_policy : null;
    return p.restricted === true || p.is_kids === true ||
      (typeof p.max_maturity === "string" && !!p.max_maturity) ||
      (typeof p.unrated_policy === "string" && p.unrated_policy !== "allow") ||
      (!!sp && (sp.allow_external_sources === false || sp.allow_catalog_search === false ||
        sp.allowed_local_libraries != null || sp.allowed_adapter_libraries != null));
  }

  // Maps a refused selection onto the engine's PIN reply. Never echoes the PIN.
  function pinFailure(err) {
    if (!err) return null;
    var code = err.code;
    var reply = null;
    if (err.status === 403 && code === "PIN_REQUIRED") reply = { pin_error: "required" };
    else if (err.status === 403 && code === "PIN_INVALID") reply = { pin_error: "invalid" };
    // Only Brain's tagged 429 locks the keypad; an untagged 423/429 (a proxy or
    // rate limiter) stays an ordinary failure, matching the Android shell.
    else if (err.status === 429 && code === "PIN_LOCKED") {
      reply = { pin_error: "locked", retry_after: err.retryAfter != null ? err.retryAfter : 30 };
    }
    if (!reply) return null;
    if (err.attemptsLeft != null) reply.attempts_left = err.attemptsLeft;
    if (err.pinLength != null) reply.pin_length = err.pinLength;
    return reply;
  }

  function suspendViewer() {
    clearServices();
    state.audienceKey = null;
    if (state.brain.viewer.id == null) return;
    clearViewer();
    state.brain.setViewer(null);
    historyAction({ action: "profiles", ok: false, reset: true });
  }

  function retryProfiles() {
    var delays = [750, 2000, 5000];
    if (state.profileRetry) return;
    if (state.profileFailures >= delays.length) {
      state.pendingPlay = null;
      return;
    }
    state.profileRetry = setTimeout(function () {
      state.profileRetry = 0;
      if (!state.profileBusy) syncProfiles();
    }, delays[state.profileFailures++]);
  }

  function profileConflict() {
    suspendViewer();
    // A broken endpoint returning 409 even after reconciliation must not
    // start an unbounded loop of Home → profiles → Home requests.
    var now = Date.now();
    var recent = now - state.profileConflictMs < 10000;
    state.profileConflictMs = now;
    if (state.profileBusy) state.profileQueued = true;
    else if (recent) retryProfiles();
    else syncProfiles();
  }

  // The server owns the active audience. A device-list change during a switch
  // queues one authoritative read rather than racing the selection response.
  function syncProfiles(cmd, reset, initial) {
    var brain = state.brain;
    if (!brain.connected) {
      if (cmd) historyAction({ action: "profiles", ok: false });
      return;
    }
    if (state.profileRetry) clearTimeout(state.profileRetry);
    state.profileRetry = 0;
    var seq = ++state.profileSeq;
    state.selectingViewer = cmd ? cmd.profile_id : null;
    state.profileBusy = true;
    state.profileQueued = false;
    function finish(reply) {
      if (seq !== state.profileSeq) return;
      if (state.profileQueued) return syncProfiles(null, reset, initial);
      state.profileBusy = false;
      state.selectingViewer = null;
      var changed = false;
      var contentPolicyChanged = false;
      var nextPolicyRev = typeof reply._policy_rev === "number" ? reply._policy_rev : 0;
      delete reply._policy_rev;
      var resolved = reply.ok || reply.reset;
      if (resolved) {
        var id = reply.ok ? reply.active_id : "";
        if (state.pendingAudience) {
          state.audienceKey = state.pendingAudience.id === id ? state.pendingAudience.key : null;
          state.pendingAudience = null;
        }
        changed = brain.viewer.id !== id || !!reset;
        if (changed) {
          clearViewer();
          brain.setViewer(id);
          if (cmd) state.audienceKey = null;
        } else if (reply.ok && !initial && state.policyRev != null && nextPolicyRev !== state.policyRev) {
          contentPolicyChanged = true;
        }
        state.policyRev = reply.ok ? nextPolicyRev : null;
      }
      if (reset) reply.reset = true;
      historyAction(reply);
      if (changed) {
        // Legacy Brains keep settings on this TV. Switching to one must
        // also discard the previous Brain's caption and playback defaults.
        if (!brain.viewer.id) {
          var local = loadLocalTvPrefs();
          state.confirmedPrefs = Object.assign({}, VIEWER_DEFAULTS);
          for (var key in VIEWER_FIELDS) {
            if (typeof local[key] === typeof VIEWER_DEFAULTS[key]) state.confirmedPrefs[key] = local[key];
          }
        }
        applyPlaybackPrefs({});
      }
      if (!resolved) {
        if (cmd) state.pendingPlay = null;
        return;
      }
      var loading;
      if (changed || initial) loading = loadViewer();
      else if (contentPolicyChanged) {
        // Active viewer's parental/source policy changed: advance savedRevision
        // and drop cached Home/feeds so delayed pre-edit GETs retry and deliver
        // fresh data instead of stranding in-flight series/search callbacks.
        brain.invalidateSaved();
        state.lastHomeRaw = "";
        state.radarHomeStale = false;
        if (persistentViewer(brain.viewer.id)) {
          if (state.policyChanged) {
            brain.getPlaybackPrefs().then(brain.forViewer(applyPlaybackPrefs)).catch(function () {});
          }
          syncRadar();
        }
        loadDiscovery().catch(function () {});
        loading = loadHome().catch(function () {});
      } else if (state.policyChanged && persistentViewer(brain.viewer.id)) {
        brain.getPlaybackPrefs().then(brain.forViewer(applyPlaybackPrefs)).catch(function () {});
        syncRadar();
        state.radarHomeStale = true;
      }
      state.policyChanged = false;
      var play = state.pendingPlay;
      state.pendingPlay = null;
      if (play && play.viewer_id === brain.viewer.id) executeCommand(play);
      return loading;
    }
    var request = cmd ? brain.selectProfile(cmd) : brain.getProfiles();
    return request.then(projectProfiles).then(finish, function (err) {
      if (seq !== state.profileSeq) return;
      var confirm = cmd && err.status === 409 && err.serverMessage === "playback_active";
      var pin = cmd ? pinFailure(err) : null;
      if (state.profileQueued) {
        // Settle the keypad (wrong PIN, lockout countdown) before the queued
        // roster read: that read never answers a pending PIN check.
        var settled = { action: "profiles", ok: false };
        if (confirm && brain.viewer.id === cmd.expected_profile_id) settled.confirm_stop = true;
        if (pin) for (var qk in pin) settled[qk] = pin[qk];
        if (settled.confirm_stop || pin) {
          historyAction(settled);
          state.pendingPlay = null;
        }
        return syncProfiles(null, reset, initial);
      }
      if (initial && !cmd && err.status === 404) {
        // Legacy Brain: keep all existing routes usable, with no profile headers.
        return finish({ action: "profiles", ok: false, reset: true });
      }
      if (cmd && err.status === 409 && err.serverMessage === "profile_changed") {
        suspendViewer();
        return syncProfiles();
      }
      var failed = { action: "profiles", ok: false };
      if (confirm) failed.confirm_stop = true;
      if (pin) {
        for (var pk in pin) failed[pk] = pin[pk];
        finish(failed);
        return;
      }
      finish(failed);
      if (!cmd && (initial || state.pendingAudience || state.policyChanged || brain.viewer.id == null)) retryProfiles();
    });
  }

  function connectBrain(url) {
    var msgEl = $("setup-message");
    if (msgEl) msgEl.textContent = "Connecting to Velvet Brain…";
    var brain = state.brain;
    var connection = ++state.connectionSeq;
    var targetChanged = !!url && root.VelvetBrain.normalizeBaseUrl(url) !== brain.baseUrl;
    var previousBrain = brain.brainId;
    state.profileSeq += 1;
    state.profileBusy = true;
    state.profileQueued = false;
    state.audienceKey = null;
    state.pendingPlay = state.pendingAudience = state.selectingViewer = null;
    if (state.profileRetry) clearTimeout(state.profileRetry);
    cancelDiscoveryRetry();
    state.profileRetry = state.profileFailures = state.profileConflictMs = 0;
    state.policyChanged = false;
    state.policyRev = null;
    brain.onProfileChanged = profileConflict;
    if (targetChanged && previousBrain) clearViewer();
    return brain.connect(url, state.deviceProfile)
      .then(function (res) {
        if (connection !== state.connectionSeq) return;
        if (!targetChanged && previousBrain && previousBrain !== brain.brainId) clearViewer();
        syncRuntimeToCore();
        if (res.needsPairing) {
          $("setup-overlay").hidden = false;
          $("setup-url").value = brain.baseUrl;
          $("setup-pair-row").hidden = false;
          if (msgEl) msgEl.textContent = "Enter the 8-digit TV enrollment code shown on your Velvet Brain.";
          $("setup-code").focus();
          return;
        }
        $("setup-overlay").hidden = true;
        $("setup-pair-row").hidden = true;
        return syncProfiles(null, targetChanged || previousBrain !== brain.brainId || brain.viewer.id == null, true)
          .then(function () {
            if (connection !== state.connectionSeq) return;
            requestFrame();
            scheduleBrainUpdateCheck();
            pushWsDeviceState();
          });
      })
      .catch(function (err) {
        if (connection !== state.connectionSeq || (err && err.code === "CONNECT_SUPERSEDED")) return;
        state.profileBusy = false;
        syncRuntimeToCore();
        $("setup-overlay").hidden = false;
        if (msgEl) {
          msgEl.textContent = (err && err.code === "IDENTITY_MISMATCH")
            ? "Brain identity changed — refusing to connect to an unverified host."
            : "Could not reach Velvet Brain. Enter its address or scan your home network.";
        }
        $("setup-url").focus();
      });
  }

  function pairTv(code) {
    return state.brain.enrollWithCode(code, state.deviceProfile)
      .then(function () {
        showToast("TV paired with Velvet Brain");
        return connectBrain(state.brain.baseUrl);
      })
      .catch(function () {
        showToast("Enrollment code was rejected");
      });
  }

  function discoverAndConnect() {
    var msgEl = $("setup-message");
    if (msgEl) msgEl.textContent = "Scanning your home network for Velvet Brain…";
    var ipPromise = (state.hwMeta && state.hwMeta.ipAddress)
      ? Promise.resolve(state.hwMeta.ipAddress)
      : Platform.getLocalIp().catch(function () { return ""; });

    return ipPromise.then(function (seedIp) {
      return state.brain.discoverLan(seedIp || "");
    }).then(function (found) {
      if (found && found.url) {
        $("setup-url").value = found.url;
        $("brain-url-input").value = found.url;
        return connectBrain(found.url);
      }
      $("setup-overlay").hidden = false;
      if (msgEl) msgEl.textContent = "No Velvet Brain found automatically. Enter its address below.";
      $("setup-url").focus();
    });
  }

  // ---------------- Inbound WebSocket Events (Canonical `ev.type` Parity) ----------------
  function syncDeviceAudience(devices) {
    if (!state.deviceProfile || !Array.isArray(devices) || state.brain.viewer.id === "") return;
    for (var i = 0; i < devices.length; i++) {
      if (devices[i].device_id !== state.deviceProfile.device_id) continue;
      var audience = devices[i].audience || {};
      // A playing TV also receives device_list on telemetry changes. Compare
      // only the audience on this screen, including legacy names and Guest.
      var key = JSON.stringify([audience.profile_id, audience.kind, audience.name]);
      if (!state.pendingAudience && key === state.audienceKey) return;
      if (state.pendingAudience && key === state.pendingAudience.key && state.profileBusy) return;
      var id = audience.profile_id || (audience.kind === "guest" ? "guest" :
        audience.kind === "viewer" ? "viewer:" + String(audience.name || "").trim().toLowerCase() : "household");
      if (state.selectingViewer && !state.pendingAudience && id === state.brain.viewer.id) return;
      // A hint is enough to retire the previous screen, never to enter the
      // new one. A failed roster read leaves the hint unacknowledged.
      state.pendingAudience = { key: key, id: id };
      if (state.pendingPlay && state.pendingPlay.viewer_id !== id) state.pendingPlay = null;
      if (id !== state.brain.viewer.id) suspendViewer();
      if (state.profileBusy) state.profileQueued = true;
      else syncProfiles();
      return;
    }
  }

  function handleWsEvent(ev) {
    var kind = ev && (ev.type || ev.event);
    if (!kind) return;
    if (ev.target_device_id && state.deviceProfile && ev.target_device_id !== state.deviceProfile.device_id) {
      return;
    }
    var FK = ABI.FeedKind;
    var brain = state.brain;
    if (kind === "device_list") return syncDeviceAudience(ev.devices);
    if (kind === "profiles_changed") {
      clearServices();
      // An unrelated rename also triggers this event. Cancel only a pending
      // automatic choice, preserving manual sources and live Up Next reads.
      if (state.automaticGen === state.playGen) {
        if (!state.toastTimer) hideToast();
        stopBetweenParts();
      }
      state.automaticGen = null;
      state.fallbackQueue = [];
      state.fallbackMeta = null;
      state.policyChanged = true;
      if (state.profileBusy) state.profileQueued = true;
      else syncProfiles();
      return;
    }
    if (kind === "play_media" && ev.media_id) {
      var play = Object.assign({}, ev, { cmd: "play_media", stream_id: ev.season_pick || ev.stream_id });
      if (play.season === 0 && play.display_season > 0 && /^(?:al|work):/.test(play.media_id)) play.season_is_spine = true;
      var expected = state.pendingAudience ? state.pendingAudience.id : state.selectingViewer;
      if (brain.viewer.id == null || (expected && expected !== brain.viewer.id)) {
        // Throws can follow device_list immediately. Queue only an explicit
        // identity and check it again after the authoritative roster arrives.
        if ((state.profileBusy || state.pendingAudience || state.profileRetry) && play.viewer_id &&
            playbackViewerMatches(play, { id: expected || play.viewer_id })) state.pendingPlay = play;
      } else executeCommand(play);
      return;
    }
    if ((kind === "stop" || (kind === "playback_control" && ev.action === "stop")) &&
        state.pendingPlay && (!ev.viewer_id || ev.viewer_id === state.pendingPlay.viewer_id)) state.pendingPlay = null;
    var personal = /^(saved_changed|playhead_moved|watch_progress|watched_changed|history_removed|home_updated|playback_prefs|radar_changed)$/.test(kind);
    if ((personal || ev.viewer_id) && (ev.viewer_id || "household") !== (brain.viewer.id || "household")) return;
    if (brain.viewer.id == null && (personal || kind === "search_text")) return;

    if (kind === "dpad" && typeof ev.action === "string") {
      var code = ABI.DpadAction[ev.action];
      if (ev.action === "back" && cancelSwitchOrRevert()) return;
      if (code !== undefined) {
        state.core.dpad(code, !!ev.repeat);
        requestFrame();
      }
    } else if (kind === "playback_control") {
      var act = ev.action || "";
      if (act === "play") playOrReclaim(false);
      else if (act === "pause") { if (!pauseRecoveryHold()) state.player.pause(); }
      else if (act === "toggle") playOrReclaim(true);
      else if (act === "stop") executeCommand({ cmd: "stop" });
      else if (act === "seek") {
        var seekTarget = resolvePlaybackControlSeek(ev, state.player.video ? state.player.video.currentTime : 0);
        if (seekTarget !== null) state.player.seekTo(seekTarget);
      }
      requestFrame();
    } else if (kind === "play_pause") {
      playOrReclaim(true);
      requestFrame();
    } else if (kind === "stop") {
      executeCommand({ cmd: "stop" });
    } else if (kind === "search_text" && typeof ev.query === "string") {
      state.core.feed(FK.search_query, ev.query, 0);
      if (ev.query.trim()) runSearch(ev.query.trim());
      requestFrame();
    } else if (kind === "wrestling_prefs" && typeof ev.enabled === "boolean") {
      state.wrestlingEnabled = ev.enabled;
      state.core.feed(FK.settings, JSON.stringify({ wrestling_enabled: ev.enabled }), 0);
      if (state.brain.connected) {
        loadDiscovery().catch(function () {});
      }
      requestFrame();
    } else if (kind === "household_prefs") {
      var hp = {};
      if (Object.prototype.hasOwnProperty.call(ev, "lights_out_mins")) hp.lights_out_mins = ev.lights_out_mins;
      state.core.feed(FK.settings, JSON.stringify(hp), 0);
      requestFrame();
    } else if (kind === "playback_prefs") {
      applyPlaybackPrefs(ev);
    } else if (kind === "radar_changed" && persistentViewer(brain.viewer.id)) {
      syncRadar();
      state.radarHomeStale = true;
      refreshRadarHome();
    } else if (kind === "saved_changed" && typeof ev.media_id === "string" && typeof ev.saved === "boolean") {
      invalidateSaved();
      historyAction({
        action: "external_saved",
        ok: true,
        media_id: ev.media_id,
        saved: ev.saved
      });
      syncRadar();
    } else if (kind === "brain_connectivity") {
      // Strictly never interrupt buffered playback, local movies, or browsing:
      // only wake an active held online playback when WAN returns.
      if (ev.wan_online === true && state.recoveryHold && state.recoveryHold.layer === "C") {
        runRecoveryCheck(state.recoveryHold);
      }
    } else if (kind === "playhead_moved") {
      var myId = state.deviceProfile ? state.deviceProfile.device_id : "";
      var player = state.player;
      if (player && player.detached) {
        // Between two sources there is no lease of ours to compare: any other screen that
        // takes this title has it.
        if (!samePlaybackUnit(ev, player) || (ev.owner_device && ev.owner_device === myId)) return;
        cancelRollback();
        if (typeof ev.position_secs === "number" && isFinite(ev.position_secs) && ev.position_secs >= 0) {
          brain.indexProgress({ media_id: player.mediaId, season: player.season, episode: player.episode,
            position_secs: ev.position_secs }, "catch");
        }
        showToast("Playback moved to another device");
        requestFrame();
        return;
      }
      if (!samePlaybackUnit(ev, player) || (ev.epoch && ev.epoch <= player.playheadEpoch)) return;
      if (ev.playback_id && ev.playback_id === player.playbackId) {
        // Undo returned this exact lease. Its next Play uses the same video.
        player.setYielded(false);
        player.playheadEpoch = ev.epoch || player.playheadEpoch;
      } else if (shouldYieldPlayhead(ev, myId, player)) {
        cancelRollback();
        clearRecoveryHold();
        player.playheadEpoch = ev.epoch || player.playheadEpoch;
        player.setYielded(true);
        if (typeof ev.position_secs === "number" && isFinite(ev.position_secs) && ev.position_secs >= 0) {
          brain.indexProgress({ media_id: player.mediaId, season: player.season, episode: player.episode,
            position_secs: ev.position_secs }, "catch");
        }
        requestFrame();
      }
    } else if (kind === "home_updated" || kind === "watch_progress" || kind === "watched_changed" || kind === "history_removed") {
      if (kind === "history_removed") {
        if (brain.historyRemoved(ev.media_id)) historyAction({ action: "external_remove", ok: true, media_id: ev.media_id });
      } else if (kind === "watched_changed") {
        brain.watchedChanged(ev);
        applyWatchedChangedToPlaybackQueue(ev);
        if (ev.season === 0 && ev.media_id && shownLists(ev.media_id, 0, ev.scope === "season" ? null : ev.episode, ev.work_id)) {
          state.staleShown = state.shownWork;
          // Behind the player it waits for the way back.
          if (!(state.player && state.player.active)) refreshShownSeason();
        }
        if (ev.scope === "title" && (ev.kind === "movie" || /^movie:/.test(ev.media_id || "")) && typeof ev.watched === "boolean") {
          historyAction({ action: "external_watched", ok: true, media_id: ev.media_id, scope: "title", watched: ev.watched });
        } else {
          historyAction({ action: "watch_changed", ok: true, media_id: ev.media_id });
        }
      } else if (kind === "watch_progress") {
        var progress = ev.progress || ev;
        var prevLive = progress && progress.media_id ? brain._liveProgress[brain._progressTitle(progress.media_id)] : null;
        var prevWatched = !!(prevLive && prevLive.progress && prevLive.progress.watched);
        var wasAt = brain.watchStateOf(progress);
        brain.indexProgress(progress);
        if (progress && (progress.kind === "movie" || /^movie:/.test(progress.media_id || "")) &&
            typeof progress.watched === "boolean" && progress.watched !== prevWatched) {
          historyAction({
            action: "external_watched",
            ok: true,
            media_id: progress.media_id,
            scope: "title",
            watched: progress.watched,
            latest_progress: progress
          });
        } else if (brain.watchStateOf(progress) !== wasAt) {
          // First heard of, started, finished or started over on another screen. Later reports only move the position.
          historyAction({ action: "watch_changed", ok: true, media_id: progress.media_id });
        }
        // The folder or extras on screen follow every report, whether or not a filter cares.
        if (brain.movedClip(progress)) {
          historyAction({ action: "clip_progress", ok: true, media_id: progress.media_id, latest_progress: progress });
        }
      }
      if (state.brain.connected && !(state.player && state.player.active)) {
        loadHome().catch(function () {});
      }
    }
  }

  function boot() {
    var core = new CoreHost(ABI, {
      onPanic: function (msg) { showToast("Engine reset: " + msg); }
    });
    var brain = new BrainClient();
    var captions = new CaptionsEngine({
      container: $("captions-layer"),
      topEl: $("caption-top"),
      bottomEl: $("caption-bottom"),
      fetcher: function (vttUrl, fromSecs, signal) {
        return brain.fetchDirectVtt(vttUrl, fromSecs, signal, state.player && state.player.viewer);
      }
    });
    state.core = core;
    state.brain = brain;
    state.captions = captions;

    brain.onEvent = handleWsEvent;
    brain.onStatus = function () {
      syncRuntimeToCore();
    };

    var tvPrefs = loadLocalTvPrefs();
    brain.ownedOnly = false; // Wait for this Brain’s library capabilities.
    applyPosterSize(tvPrefs.poster_size || "regular");
    var bootFlags = (tvPrefs.reduced_motion ? FLAG_REDUCED_MOTION : 0) | Platform.info.coreFlag;

    setText("setup-eyebrow", "VELVET FOR " + Platform.info.label.toUpperCase());

    var hwPromise = Platform.probeHardware().catch(function () { return null; });

    Promise.all([core.loadBrowser("wasm/", bootFlags), hwPromise]).then(function (results) {
      var hw = results[1];
      state.deviceProfile = hw ? hw.profile : Platform.info.fallbackProfile;
      state.hwMeta = hw ? hw.meta : null;

      var video = Platform.createVideo($("starfish-video"));
      state.player = new StarfishPlayer({
        video: video,
        brain: brain,
        core: core,
        captions: captions,
        onStateChange: playerChanged,
        onPlaybackError: function (info) {
          return diagnoseAndHandlePlaybackError(info);
        },
        onEnded: playbackEnded
      });

      bindInput();
      startWsStateHeartbeat();

      Platform.subscribeNetwork(function (net) {
        if (net && net.ipAddress && state.hwMeta) state.hwMeta.ipAddress = net.ipAddress;
        var lan = net && typeof net.lanUp === "boolean" ? net.lanUp : !!(net && net.online);
        state.lanUp = lan;
        if (lan && brain.baseUrl && !brain.connected && !state.recoveryHold) {
          connectBrain(brain.baseUrl);
        }
        if (lan && state.recoveryHold && state.recoveryHold.layer === "A") {
          runRecoveryCheck(state.recoveryHold);
        }
      });

      // Hydrate persisted TV preferences + hardware telemetry before first paint
      if (Object.keys(tvPrefs).length > 0) {
        if (typeof tvPrefs.wrestling_enabled === "boolean") state.wrestlingEnabled = tvPrefs.wrestling_enabled;
        core.feed(ABI.FeedKind.settings, JSON.stringify(tvPrefs), 0);
        captions.setAppearance({
          style: tvPrefs.sub_style,
          opacity: tvPrefs.sub_opacity,
          color: tvPrefs.sub_color,
          size: tvPrefs.sub_size,
          position: tvPrefs.sub_position,
          stream_styling: tvPrefs.sub_stream_styling,
          speaker_sfx: tvPrefs.sub_speaker_sfx,
          default_mode: tvPrefs.sub_default
        });
        if (tvPrefs.sub_lang) state.player.setPreferredSubLang(tvPrefs.sub_lang);
      }
      syncRuntimeToCore();

      if (NavSounds) {
        var bootSound = tvPrefs.nav_sound || "velvet_felt";
        var soundId = ABI.NavSound && ABI.NavSound[bootSound];
        if (soundId > 0) NavSounds.preload(soundId);
      }

      requestFrame();

      if (brain.baseUrl) {
        connectBrain(brain.baseUrl);
      } else {
        discoverAndConnect();
      }
    }).catch(function (err) {
      $("setup-overlay").hidden = false;
      $("setup-message").textContent = "Failed to initialize Velvet Core: " + (err && err.message ? err.message : "unknown");
    });
  }

  if (typeof module !== "undefined" && module.exports) {
    module.exports = {
      buildDeviceStatePayload: buildDeviceStatePayload,
      shouldYieldPlayhead: shouldYieldPlayhead,
      resolvePlaybackControlSeek: resolvePlaybackControlSeek,
      resolvePlaybackSeasonTarget: resolvePlaybackSeasonTarget,
      beginStreamResolve: beginStreamResolve,
      commitStreamResolve: commitStreamResolve,
      confirmsPrint: confirmsPrint,
      failStreamResolve: failStreamResolve,
      selectResolvedStream: selectResolvedStream,
      pickAutoPlayCandidates: pickAutoPlayCandidates,
      pruneFallbackQueue: pruneFallbackQueue,
      formatPlayError: formatPlayError,
      settleFailedPlay: settleFailedPlay
    };
  } else if (typeof document !== "undefined") {
    if (document.readyState === "loading") {
      document.addEventListener("DOMContentLoaded", boot);
    } else {
      boot();
    }
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
