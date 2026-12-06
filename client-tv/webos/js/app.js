// Velvet for LG webOS — Path A2 Shell (Wasm32 Core + Retained 60fps Composited DOM).
// `state.zig` (compiled to velvet_core{_simd}.wasm) is the single source of truth for
// focus, navigation, springs, WallClock Ends-at, Source Picker, OSD, Rail, and commands.
// Zero innerHTML on Brain/metadata strings; modality-latched Magic Remote + D-pad hybrid.
//
// 60 fps contract for the D-pad hot path: a key frame never reads layout (the focus lamp is
// placed from ABI.LAYOUT math), never rebuilds the wall (cards are reconciled per index),
// writes each DOM sink only when its value changed, and keeps focused artwork (backdrop,
// clearlogo) debounced and decoded off-screen ahead of the bounded poster prefetch queue.
(function (root) {
  "use strict";

  var ABI = root.VELVET_ABI;
  var CoreHost = root.VelvetCoreHost.CoreHost;
  var BrainClient = root.VelvetBrain.BrainClient;
  var CaptionsEngine = root.VelvetCaptions.CaptionsEngine;
  var StarfishPlayer = root.VelvetStarfishPlayer;
  var NavSounds = root.VelvetNavSounds;

  // Every id below is a static node from index.html, so lookups are memoized for the frame loop.
  var elCache = {};
  function $(id) {
    var el = elCache[id];
    if (!el) {
      el = document.getElementById(id);
      if (el) elCache[id] = el;
    }
    return el;
  }

  // Tunables for the scroll pipeline (swept with tests/scroll-burst.mjs; see README).
  var TUNE = {
    backdropDebounceMs: 160,
    backdropFadeMs: 280,
    artPrefetchConcurrency: 2,
    posterRowsAhead: 2,
    posterRowsBehind: 1,
    searchDebounceMs: 280,
    settleEpsilonPx: 0.15
  };

  // `.wall-track` content width (1920 - 2 * 88 px gutters); column pitch derives from it.
  var WALL_TRACK_W = 1744;
  var LAMP_PAD = 4;

  // Write-through memos: a sink owned by one of these helpers is only ever written through
  // it, so an unchanged value costs a property compare instead of a style/DOM write.
  var textMemo = {};
  var hiddenMemo = {};
  var transformMemo = {};
  var opacityMemo = {};

  function setText(id, text) {
    if (textMemo[id] !== text) {
      textMemo[id] = text;
      $(id).textContent = text;
    }
  }

  function setHidden(id, hidden) {
    if (hiddenMemo[id] !== hidden) {
      hiddenMemo[id] = hidden;
      $(id).hidden = hidden;
    }
  }

  function setTransform(id, value) {
    if (transformMemo[id] !== value) {
      transformMemo[id] = value;
      $(id).style.transform = value;
    }
  }

  function setOpacity(id, value) {
    if (opacityMemo[id] !== value) {
      opacityMemo[id] = value;
      $(id).style.opacity = value;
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

  function clearEl(el) {
    while (el && el.firstChild) el.removeChild(el.firstChild);
  }

  function makeEl(tag, cls, text) {
    var el = document.createElement(tag);
    if (cls) el.className = cls;
    if (text != null) el.textContent = String(text);
    return el;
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
    snapshots: {},
    okHoldTimer: 0,
    okHoldFired: false,
    cursorVisible: false,
    lastMouseX: -1,
    lastMouseY: -1,
    hoverTimer: 0,
    lastWheelMs: 0,
    lastClickMs: 0,
    toastTimer: 0,
    activeSeriesTmdb: 0,
    _drawerKey: "",
    _drawerActiveKey: "",
    _browseTabKey: "",
    _browseStripKey: "",
    _hintsKey: "",
    _searchResKey: "",
    // Retained wall: index -> card element / content signature / poster activation record.
    gridCards: [],
    gridSigs: [],
    gridArt: [],
    gridLandscape: false,
    focusCard: null,
    focusIdx: -1,
    focusScale: -1,
    focusScaleStr: "",
    lampPos: "",
    lampSize: "",
    scrollY: NaN,
    settingsRowEls: [],
    searchSeq: 0,
    searchTimer: 0,
    searchAbort: null
  };

  function showToast(msg) {
    var el = $("toast");
    if (!el || !msg) return;
    el.textContent = String(msg);
    el.hidden = false;
    if (state.toastTimer) clearTimeout(state.toastTimer);
    state.toastTimer = setTimeout(function () { el.hidden = true; }, 3400);
  }

  function requestFrame() {
    if (state.rafId) return;
    state.rafId = requestAnimationFrame(stepFrame);
  }

  function stepFrame(nowMs) {
    state.rafId = 0;
    var dt = state.lastFrameMs ? Math.min(0.1, Math.max(0.001, (nowMs - state.lastFrameMs) / 1000)) : 0.016;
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
        }, 250);
      }
    }
  }

  // ---------------- Command Executor (40+ canonical Zig commands) ----------------
  function drainAndExecuteCommands() {
    var cmds = state.core.drainCommands();
    for (var i = 0; i < cmds.length; i++) {
      executeCommand(cmds[i]);
    }
  }

  function executeCommand(cmd) {
    if (!cmd || !cmd.cmd) return;
    var brain = state.brain;
    var core = state.core;
    var FK = ABI.FeedKind;

    switch (cmd.cmd) {
      case "load_feed":
        if (!brain.connected) return;
        // `page` is 1-based; only an explicit `append` extends the wall (page 1 replaces it).
        brain.getFeedRaw(cmd.feed, cmd.page || 0)
          .then(function (raw) {
            core.feed(FK.feed, raw, cmd.append ? 1 : 0);
            requestFrame();
          })
          .catch(function () {
            core.feedFailed(FK.feed);
            requestFrame();
          });
        break;

      case "load_discovery":
        if (!brain.connected) return;
        brain.getDiscoveryRaw()
          .then(function (raw) { core.feed(FK.discovery, raw, 0); requestFrame(); })
          .catch(function () {});
        break;

      case "load_home":
      case "refresh_library":
        if (!brain.connected) return;
        brain.getHomeRaw()
          .then(function (raw) { core.feed(FK.home, raw, 0); requestFrame(); })
          .catch(function () {});
        break;

      case "load_series":
        if (!brain.connected || !cmd.tmdb_id) return;
        state.activeSeriesTmdb = cmd.tmdb_id;
        brain.getSeriesRaw(cmd.tmdb_id, cmd.season)
          .then(function (raw) { core.feed(FK.series, raw, 0); requestFrame(); })
          .catch(function () { core.feedFailed(FK.series); requestFrame(); });
        break;

      case "load_season":
        if (!brain.connected) return;
        var tid = cmd.tmdb_id || state.activeSeriesTmdb;
        if (!tid) return;
        brain.getSeasonRaw(tid, cmd.season || 1)
          .then(function (raw) { core.feed(FK.series, raw, 0); requestFrame(); })
          .catch(function () { core.feedFailed(FK.series); requestFrame(); });
        break;

      case "search":
        if (!brain.connected) return;
        var q = String(cmd.query || "").trim();
        if (!q) return;
        runSearch(q);
        break;

      case "load_connections":
        if (!brain.connected || !cmd.media_id) return;
        brain.getConnectionsRaw(cmd.media_id)
          .then(function (raw) { core.feed(FK.connections, raw, 0); requestFrame(); })
          .catch(function () {});
        break;

      case "load_connection_wall":
        if (!brain.connected || !cmd.kind || !cmd.id) return;
        brain.getConnectionWallRaw(cmd.kind, cmd.id)
          .then(function (raw) { core.feed(FK.connection_wall, raw, 0); requestFrame(); })
          .catch(function () {});
        break;

      case "fetch_streams":
        if (!brain.connected) return;
        brain.resolveStreamsRaw({
          media_id: cmd.media_id,
          season: cmd.season,
          episode: cmd.episode
        })
          .then(function (raw) {
            var parsed = JSON.parse(raw);
            if (cmd.request_id) parsed.request_id = cmd.request_id;
            core.feed(FK.streams, JSON.stringify(parsed), 0);
            requestFrame();
          })
          .catch(function () {
            core.feed(FK.streams, JSON.stringify({ candidates: [], request_id: cmd.request_id || 0 }), 0);
            requestFrame();
          });
        break;

      case "play_media":
        if (!brain.connected) return;
        showToast("Selecting best stream…");
        brain.resolveStreamsRaw({
          media_id: cmd.media_id,
          season: cmd.season,
          episode: cmd.episode
        })
          .then(function (raw) {
            var res = JSON.parse(raw);
            var list = res && Array.isArray(res.candidates) ? res.candidates : [];
            if (!list.length) {
              showToast("No playable streams found");
              return;
            }
            return launchStreamCandidate({
              candidate: list[0],
              mediaId: cmd.media_id,
              season: cmd.season,
              episode: cmd.episode,
              title: cmd.title || "",
              startSecs: cmd.start_secs || 0
            });
          })
          .catch(function () { showToast("Could not resolve stream"); });
        break;

      case "play_stream":
        launchStreamCandidate({
          streamId: cmd.stream_id,
          directUrl: cmd.url,
          mediaId: cmd.media_id,
          season: cmd.season,
          episode: cmd.episode,
          title: cmd.title || "",
          badge: cmd.badge || "",
          startSecs: cmd.start_secs || 0
        });
        break;

      case "toggle_pause":
        state.player.togglePause();
        requestFrame();
        break;

      case "seek":
        if (typeof cmd.position_secs === "number") {
          state.player.seekTo(cmd.position_secs);
        } else if (typeof cmd.delta_secs === "number" && state.player.video) {
          state.player.seekTo((state.player.video.currentTime || 0) + cmd.delta_secs);
        }
        requestFrame();
        break;

      case "stop_playback":
      case "stop":
        state.player.stop(false);
        requestFrame();
        break;

      case "select_subtitle":
        state.player.selectSubtitle(cmd.off ? null : cmd.id);
        requestFrame();
        break;

      case "select_audio":
        state.player.selectAudio(cmd.id);
        requestFrame();
        break;

      case "fetch_external_subtitles":
        if (state.player.active && state.player.playbackId) {
          state.player._loadDirectTracks(state.player.sessionGen, state.player.video.currentTime || 0);
        }
        break;

      case "open_pairing":
      case "refresh_pairing":
        if (!brain.connected) return;
        brain.getPairingRaw()
          .then(function (raw) { core.feed(FK.pairing, raw, 0); requestFrame(); })
          .catch(function () {});
        break;

      case "set_nav_sound":
        saveLocalTvPrefs({ nav_sound: cmd.sound || "velvet_felt" });
        if (NavSounds && ABI.NavSound && ABI.NavSound[cmd.sound] > 0) {
          NavSounds.preload(ABI.NavSound[cmd.sound]);
        }
        break;

      case "set_playback_settings":
        saveLocalTvPrefs({
          default_felt: cmd.default_felt || "oxblood",
          adaptive_color: cmd.adaptive_color === true,
          adaptive_color_v2: true,
          trailer_sound: cmd.trailer_sound !== false,
          reduced_motion: !!cmd.reduced_motion
        });
        break;

      case "reset_settings":
        resetLocalTvPrefs();
        break;

      case "set_subtitle_appearance":
      case "set_subtitle_style":
        if (state.captions) {
          state.captions.setAppearance(cmd.style, cmd.size, cmd.color);
        }
        break;

      case "set_saved":
        if (cmd.media_id && typeof cmd.saved === "boolean" && state.brain && state.brain.setSaved) {
          (function (c) {
            state.brain.setSaved(c.media_id, c.kind, c.title, c.saved, c.work_id)
              .then(function (res) {
                var ok = !!(res && res.ok !== false);
                state.core.feed(ABI.FeedKind.history_action, JSON.stringify({
                  action: "set_saved",
                  ok: ok,
                  media_id: c.media_id,
                  saved: c.saved
                }), 0);
                requestFrame();
              })
              .catch(function () {
                state.core.feed(ABI.FeedKind.history_action, JSON.stringify({
                  action: "set_saved",
                  ok: false,
                  media_id: c.media_id,
                  saved: c.saved
                }), 0);
                requestFrame();
              });
          })(cmd);
        }
        break;

      case "reconnect_brain":
        connectBrain(brain.baseUrl);
        break;

      default:
        break;
    }
  }

  // ---------------- Search (latest query wins) ----------------
  // A newer query aborts the in-flight request where AbortController exists; the sequence
  // guard drops any stale response that still arrives (or on runtimes without abort).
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
    state.brain.searchRaw(q, ctl ? ctl.signal : undefined)
      .then(function (raw) {
        if (seq !== state.searchSeq) return;
        state.searchAbort = null;
        state.core.feed(ABI.FeedKind.home, raw, 0);
        requestFrame();
      })
      .catch(function () {
        if (seq === state.searchSeq) state.searchAbort = null;
      });
  }

  function launchStreamCandidate(opts) {
    var brain = state.brain;
    var cand = opts.candidate || null;
    var req = {
      media_id: opts.mediaId,
      season: opts.season,
      episode: opts.episode,
      stream_id: cand ? cand.id : opts.streamId
    };
    if (cand) {
      req.candidate = cand;
      if (cand.info_hash) req.info_hash = cand.info_hash;
      if (cand.file_idx != null) req.file_idx = cand.file_idx;
      if (cand.debrid_provider) req.debrid_provider = cand.debrid_provider;
      if (cand.direct_url) req.direct_url = cand.direct_url;
    } else if (opts.directUrl) {
      req.direct_url = opts.directUrl;
    }
    if (opts.startSecs > 0) req.start_secs = opts.startSecs;
    return brain.playStream(req)
      .then(function (reply) {
        var url = (reply && (reply.url || reply.stream_url)) || opts.directUrl || (opts.candidate && opts.candidate.direct_url);
        if (!url) {
          showToast("Stream did not provide a playable URL");
          return;
        }
        var title = opts.title || (reply && reply.title) || "";
        var badge = opts.badge || (opts.candidate && opts.candidate.print) || "";
        return state.player.start({
          url: url,
          playbackId: reply && reply.playback_id ? reply.playback_id : "",
          leaseId: reply && reply.lease_id ? reply.lease_id : null,
          mediaId: opts.mediaId,
          season: opts.season,
          episode: opts.episode,
          title: title,
          badge: badge,
          startSecs: opts.startSecs || 0
        });
      })
      .catch(function () {
        showToast("Could not start playback");
      });
  }

  // ---------------- Retained DOM Reconcilers (Zero innerHTML) ----------------
  function applySnapshots(patch) {
    for (var k in patch) {
      if (Object.prototype.hasOwnProperty.call(patch, k)) {
        state.snapshots[k] = patch[k];
      }
    }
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

  // Load `url` into the (currently invisible) `slot.el` and call `done(ok)` once it can be
  // shown without a decode hitch. A newer call on the same slot supersedes the pending one,
  // whose `done(false)` fires first so callers always see exactly one completion.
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
          // Rejects for a superseded src (ignored by token) or a broken image.
          finish(img.complete && img.naturalWidth > 0);
        });
        return;
      }
    }
    img.onload = function () { finish(true); };
    img.onerror = function () { finish(false); };
    img.src = url;
  }

  // While focused artwork is decoding, speculative poster loads wait their turn. The
  // deadline keeps a hung request from starving the queue forever.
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

  // Debounced: a D-pad burst only pays for the backdrop the viewer lands on.
  function requestBackdrop(path) {
    var url = path ? state.brain.resolveArtUrl(path, "backdrop") : "";
    if (url === art.bdWant) return;
    art.bdWant = url;
    art.bdGen += 1;
    if (art.bdTimer) {
      clearTimeout(art.bdTimer);
      art.bdTimer = 0;
    }
    if (url === art.bdShown) return;
    var gen = art.bdGen;
    // Nothing on screen yet: paint the first backdrop as soon as it decodes. Otherwise wait
    // out the debounce and any crossfade still using the idle layer.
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
      // Stale generation, or the art failed: keep what is on screen rather than flash empty.
      if (gen !== art.bdGen || !ok) return;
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

  // The hero shows the title text until the focused title's own clearlogo has decoded, so a
  // burst never flashes the previous title's logo.
  function requestHeroLogo(path) {
    var url = path ? state.brain.resolveArtUrl(path, "clearlogo") : "";
    if (url === art.logoWant) return;
    artSlots();
    art.logoWant = url;
    art.logoGen += 1;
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
    art.logoTimer = setTimeout(function () {
      art.logoTimer = 0;
      if (gen !== art.logoGen) return;
      art.logoLoaded = "";
      holdPrefetch();
      decodeArt(art.logoSlot, url, function (ok) {
        releasePrefetch();
        if (gen !== art.logoGen || !ok) return;
        art.logoLoaded = url;
        markSeen(url);
        setHidden("hero-logo-wrap", false);
        setHidden("hero-title", true);
      });
    }, art.seen[url] ? 0 : TUNE.backdropDebounceMs);
  }

  function startPoster(rec, counted) {
    var img = rec.img;
    rec.state = 2;
    if (counted) {
      // A prefetch slot is released on load, on error, or by the watchdog, whichever is
      // first, so one hung request can never stall the queue.
      var open = true;
      var release = function () {
        if (!open) return;
        open = false;
        clearTimeout(watchdog);
        img.onload = img.onerror = null;
        art.inflight -= 1;
        pumpArtQueue();
      };
      var watchdog = setTimeout(release, 8000);
      art.inflight += 1;
      img.onload = img.onerror = release;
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

  // Posters only start loading inside a window around the focused row: on-screen rows at
  // once, the rows about to scroll in through the bounded queue (nearest first). A wall of
  // 120 cards therefore never queues ~120 requests ahead of the focused backdrop.
  function updateArtWindow(focusIdx, force) {
    var recs = state.gridArt;
    var n = recs.length;
    var cols = state.gridLandscape ? 3 : 6;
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

  function renderChrome(c) {
    if (!c) return;
    setText("section-label", c.section_label || "Movies");
    setText("clock-label", c.clock || "");
    setText("osd-clock", c.clock || "");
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
      for (i = 0; i < items.length; i++) {
        var d = items[i];
        var minor = d.id === ABI.Section.search || d.id === ABI.Section.settings;
        var el = makeEl("div", "drawer-item" + (minor ? " minor" : "") + (d.active ? " active" : ""), d.label);
        el.dataset.z = String(FZ.drawer);
        el.dataset.i = String(i);
        nav.appendChild(el);
      }
    } else {
      var navKids = nav.children;
      for (i = 0; i < items.length && i < navKids.length; i++) {
        navKids[i].classList.toggle("active", !!items[i].active);
      }
    }
    state._drawerKey = structKey;
    state._drawerActiveKey = activeKey;
  }

  // Hero meta is five retained value slots (each with its own "·" separator) instead of a
  // rebuilt span list, so a focus move changes text nodes and nothing else.
  var heroMetaSlots = null;

  function fillHeroMeta(parts, endsAt) {
    var i;
    if (!heroMetaSlots) {
      heroMetaSlots = [];
      var metaEl = $("hero-meta");
      clearEl(metaEl);
      for (i = 0; i < 5; i++) {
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

  // Region.hero: the focused title. This (plus chrome's backdrop key) is all a wall focus
  // move delivers, so it must stay a handful of text writes.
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
    fillHeroMeta(metaParts, h.ends_at);
    setText("hero-overview", hero.overview || "");
  }

  // Region.browse: tab bar, category strip and feed status. Never touches the cards.
  function renderBrowse(b) {
    if (!b) return;
    var FZ = ABI.FocusZone;

    // 6-Tab Bar (only rebuilt when the tab list changes)
    var tabBar = $("tab-bar");
    var tabs = b.tabs || [];
    var tabKey = tabs.map(function (t) { return t.id + ":" + t.label; }).join("|");
    if (tabKey !== state._browseTabKey) {
      state._browseTabKey = tabKey;
      clearEl(tabBar);
      for (var ti = 0; ti < tabs.length; ti++) {
        var t = tabs[ti];
        var tEl = makeEl("div", "tab-item" + (t.id === b.tab ? " active" : ""), t.label);
        tEl.dataset.z = String(FZ.top_tabs);
        tEl.dataset.i = String(ti);
        tabBar.appendChild(tEl);
      }
    } else {
      var tabKids = tabBar.children;
      for (var tj = 0; tj < tabs.length && tj < tabKids.length; tj++) {
        tabKids[tj].classList.toggle("active", tabs[tj].id === b.tab);
      }
    }

    // Category Strip (only rebuilt when strip labels change)
    var stripEl = $("category-strip");
    var vpEl = $("wall-viewport");
    var strip = b.strip || [];
    var stripKey = strip.map(function (sw) { return sw.label; }).join("|");
    if (stripKey !== state._browseStripKey) {
      state._browseStripKey = stripKey;
      clearEl(stripEl);
      if (strip.length > 0) {
        stripEl.hidden = false;
        vpEl.classList.add("has-strip");
        for (var si = 0; si < strip.length; si++) {
          var sw = makeEl("div", "strip-word" + (si === b.strip_idx ? " active" : ""), strip[si].label);
          sw.dataset.z = String(FZ.category_strip);
          sw.dataset.i = String(si);
          stripEl.appendChild(sw);
        }
      } else {
        stripEl.hidden = true;
        vpEl.classList.remove("has-strip");
      }
    } else if (strip.length > 0) {
      var stripKids = stripEl.children;
      for (var sj = 0; sj < strip.length && sj < stripKids.length; sj++) {
        stripKids[sj].classList.toggle("active", sj === b.strip_idx);
      }
    }

    updateWallEmpty();
  }

  // Empty / loading copy depends on both the feed status (browse) and the card count (grid).
  function updateWallEmpty() {
    var b = state.snapshots.browse;
    if (!b) return;
    if (state.gridCards.length > 0) {
      setHidden("wall-empty", true);
      return;
    }
    var title;
    var body;
    if (b.loading || !b.initial_loaded) {
      title = "Loading…";
      body = "Fetching titles from your Velvet Brain.";
    } else if (b.failed) {
      title = "Nothing came back";
      body = "Press OK to try again or check your Brain connection in Settings.";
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
    var artUrl = state.brain.resolveArtUrl(artPath, landscape ? "backdrop" : "poster");
    // state: 0 = not requested, 1 = queued for prefetch, 2 = src assigned
    var rec = { url: artUrl, img: null, state: 0 };
    if (artUrl) {
      var img = makeEl("img", "card-img");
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
        if (it.progress.season && it.progress.episode) sub.push("S" + it.progress.season + " · E" + it.progress.episode);
        if (it.progress.dur && it.progress.pos) {
          var leftMins = Math.max(1, Math.round((it.progress.dur - it.progress.pos) / 60));
          sub.push(leftMins + "m left");
        }
        if (sub.length) scrim.appendChild(makeEl("div", "card-sub", sub.join(" · ")));
      }
      card.appendChild(scrim);
    }
    if (it.progress && it.progress.percent > 1 && it.progress.percent < 98) {
      var pill = makeEl("div", "card-progress-pill");
      var fill = makeEl("div", "card-progress-fill");
      fill.style.transform = "scaleX(" + Math.min(1, Math.max(0, it.progress.percent / 100)).toFixed(3) + ")";
      pill.appendChild(fill);
      card.appendChild(pill);
    }
    card.dataset.z = String(FZ.content_grid);
    card.dataset.i = String(idx);
    state.gridArt[idx] = rec;
  }

  // Region.grid: reconcile the wall per index. A card whose slim payload is unchanged keeps
  // its DOM node (and its decoded poster); paging only appends; nothing is torn down for
  // focus moves or loading flips because those never dirty this region.
  function renderGrid(g) {
    if (!g) return; // Search / Settings: the wall is off screen, leave it as it was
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
    state.focusIdx = -1; // re-place the lamp against the new geometry on the next frame
    updateWallEmpty();
    updateArtWindow(state.core.u32("focused_index"), true);
  }

  function renderDetail(d) {
    if (!d || !d.item) return;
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
    if (it.genres && it.genres.length) meta.push(it.genres.slice(0, 3).join(", "));
    $("detail-meta").textContent = meta.join(" · ");
    $("detail-overview").textContent = it.overview || "";

    var stageArt = it.backdrop || it.landscape || it.poster;
    var stageImg = $("detail-stage-img");
    if (stageArt) stageImg.src = state.brain.resolveArtUrl(stageArt, "backdrop");

    var actsEl = $("detail-actions");
    clearEl(actsEl);
    var acts = d.actions || [];
    for (var i = 0; i < acts.length; i++) {
      var btn = makeEl("div", "action-btn", acts[i].label);
      btn.dataset.z = String(FZ.detail_actions);
      btn.dataset.i = String(i);
      actsEl.appendChild(btn);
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
  }

  function renderSeries(s) {
    if (!s) return;
    var FZ = ABI.FocusZone;
    $("series-title").textContent = s.item ? s.item.title : "";
    $("series-meta").textContent = s.item && s.item.year ? String(s.item.year) : "";

    var seasonsEl = $("series-seasons");
    clearEl(seasonsEl);
    var seasons = s.seasons || [];
    for (var i = 0; i < seasons.length; i++) {
      var sn = seasons[i];
      var row = makeEl("div", "season-row" + (i === s.season_idx ? " active" : ""));
      row.dataset.z = String(FZ.series_seasons);
      row.dataset.i = String(i);
      row.appendChild(makeEl("span", "season-name", sn.name || ("Season " + sn.number)));
      row.appendChild(makeEl("span", "season-count", (sn.episode_count || 0) + " ep"));
      seasonsEl.appendChild(row);
    }

    var epsEl = $("series-episodes");
    clearEl(epsEl);
    var eps = s.episodes || [];
    for (var j = 0; j < eps.length; j++) {
      var ep = eps[j];
      var er = makeEl("div", "episode-row");
      er.dataset.z = String(FZ.series_episodes);
      er.dataset.i = String(j);
      if (ep.still) {
        var st = makeEl("img", "ep-still");
        st.alt = "";
        st.src = state.brain.resolveArtUrl(ep.still, "backdrop");
        er.appendChild(st);
      }
      var info = makeEl("div", "ep-info");
      var numText = "E" + ep.episode + (ep.runtime_mins ? (" · " + ep.runtime_mins + "m") : "") + (ep.watched ? " · Watched" : "");
      info.appendChild(makeEl("div", "ep-num", numText));
      info.appendChild(makeEl("div", "ep-title", ep.title || ("Episode " + ep.episode)));
      if (ep.overview) info.appendChild(makeEl("div", "ep-overview", ep.overview));
      er.appendChild(info);
      epsEl.appendChild(er);
    }
  }

  function renderPicker(p) {
    var modal = $("modal-picker");
    if (!p) { modal.hidden = true; return; }
    modal.hidden = false;
    var FZ = ABI.FocusZone;
    $("picker-title").textContent = p.title || "Select a stream";
    $("picker-subtitle").textContent = p.loading ? "Searching cached prints…" : (p.subtitle || "");

    var list = $("picker-list");
    clearEl(list);
    var cands = p.candidates || [];
    for (var i = 0; i < cands.length; i++) {
      var c = cands[i];
      var row = makeEl("div", "picker-row" + (i === p.selected_idx ? " focused" : ""));
      row.dataset.z = String(FZ.source_picker);
      row.dataset.i = String(i);
      var resLabel = c.res >= 2000 ? "4K" : (c.res > 0 ? (c.res + "p") : "HD");
      row.appendChild(makeEl("div", "picker-res", resLabel));
      var specs = [c.hdr, c.codec, c.audio, c.channels, c.size].filter(Boolean).join(" · ") || c.title;
      row.appendChild(makeEl("div", "picker-specs", specs));
      var truth = makeEl("div", "picker-truth");
      truth.appendChild(makeEl("div", "picker-truth-top", (c.cached ? "Cached" : "Stream") + (c.provider ? (" · " + c.provider) : "")));
      truth.appendChild(makeEl("div", "picker-truth-sub", c.optical_badge || ""));
      row.appendChild(truth);
      list.appendChild(row);
    }
    var focused = cands[p.selected_idx];
    var printEl = $("picker-print");
    if (focused && (focused.print || focused.title)) {
      printEl.textContent = focused.print || focused.title;
      printEl.hidden = false;
    } else {
      printEl.hidden = true;
    }
  }

  function renderOverlays(o) {
    if (!o) return;
    var FZ = ABI.FocusZone;
    var rModal = $("modal-resume");
    if (o.resume) {
      rModal.hidden = false;
      $("resume-title").textContent = o.resume.title || "Resume watching?";
      $("resume-subtitle").textContent = o.resume.subtitle || ("At " + fmtTime(o.resume.pos));
      var rActs = $("resume-actions");
      clearEl(rActs);
      var labels = ["Resume", "Start Fresh"];
      for (var i = 0; i < labels.length; i++) {
        var b = makeEl("div", "action-btn" + (o.resume.choice === i ? " focused" : ""), labels[i]);
        b.dataset.z = String(FZ.resume_prompt);
        b.dataset.i = String(i);
        rActs.appendChild(b);
      }
    } else {
      rModal.hidden = true;
    }

    var pModal = $("modal-pairing");
    if (o.pairing) {
      pModal.hidden = false;
      $("pairing-code").textContent = o.pairing.pair_code || (o.pairing.loading ? "…" : "Open Brain");
      $("pairing-url").textContent = o.pairing.url || state.brain.baseUrl || "";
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

  function renderPlayback(pb) {
    var layer = $("playback-layer");
    if (!pb) { layer.hidden = true; return; }
    layer.hidden = false;
    var FZ = ABI.FocusZone;
    $("osd-title").textContent = pb.title || "";
    $("osd-badge").textContent = pb.badge || "";
    $("osd-ends-at").textContent = pb.ends_at ? ("Ends at " + pb.ends_at) : "";
    if (state.captions) state.captions.setAppearance(pb.sub_style, pb.sub_size, pb.sub_color);

    // OSD Control Pills
    var pills = $("osd-pills");
    clearEl(pills);
    var osdItems = [
      { idx: 1, label: "Play / Pause" },
      { idx: 2, label: "Subtitles · " + (pb.subtitle_label || "Off") },
      { idx: 3, label: "Audio · " + (pb.audio_label || "Default") },
      { idx: 4, label: "Sources" }
    ];
    var activeCtrl = state.core.u32("osd_control");
    for (var i = 0; i < osdItems.length; i++) {
      var pill = makeEl("div", "osd-pill" + (activeCtrl === osdItems[i].idx ? " focused" : ""), osdItems[i].label);
      pill.dataset.z = String(FZ.playback_osd);
      pill.dataset.i = String(osdItems[i].idx);
      pills.appendChild(pill);
    }

    // Skip chip & Up Next
    var skipEl = $("skip-chip");
    if (pb.skip_kind) {
      skipEl.textContent = pb.skip_kind === "recap" ? "Skip Recap" : "Skip Intro";
      skipEl.hidden = false;
    } else {
      skipEl.hidden = true;
    }
    var unEl = $("up-next-card");
    if (pb.up_next) {
      $("up-next-title").textContent = "S" + pb.up_next.season + " · E" + pb.up_next.episode;
      $("up-next-countdown").textContent = "Starting in " + Math.max(0, pb.up_next.countdown) + "s";
      unEl.hidden = false;
    } else {
      unEl.hidden = true;
    }

    // Projectionist Rail
    var railEl = $("rail");
    railEl.hidden = !pb.rail_open;
    if (pb.rail_open) {
      var rTabs = $("rail-tabs");
      clearEl(rTabs);
      var tabNames = ["Subtitles", "Audio", "Style"];
      for (var t = 0; t < tabNames.length; t++) {
        var rt = makeEl("div", "rail-tab" + (pb.rail_tab === t ? " active" : ""), tabNames[t]);
        rt.dataset.z = String(FZ.playback_rail_tabs);
        rt.dataset.i = String(t);
        rTabs.appendChild(rt);
      }
      var rList = $("rail-list");
      clearEl(rList);
      if (pb.rail_tab === 0) {
        var offRow = makeEl("div", "rail-row" + (pb.rail_idx === 0 ? " focused" : ""));
        offRow.dataset.z = String(FZ.playback_rail_list);
        offRow.dataset.i = "0";
        offRow.appendChild(makeEl("span", "rail-row-label", "Off"));
        offRow.appendChild(makeEl("span", "rail-row-detail", pb.subtitle_label === "Off" ? "Active" : ""));
        rList.appendChild(offRow);
        var subs = pb.sub_tracks || [];
        for (var s = 0; s < subs.length; s++) {
          var sr = makeEl("div", "rail-row" + (pb.rail_idx === s + 1 ? " focused" : ""));
          sr.dataset.z = String(FZ.playback_rail_list);
          sr.dataset.i = String(s + 1);
          sr.appendChild(makeEl("span", "rail-row-label", subs[s].label));
          sr.appendChild(makeEl("span", "rail-row-detail", subs[s].selected ? "Active" : subs[s].detail));
          rList.appendChild(sr);
        }
      } else if (pb.rail_tab === 1) {
        var aud = pb.audio_tracks || [];
        for (var a = 0; a < aud.length; a++) {
          var ar = makeEl("div", "rail-row" + (pb.rail_idx === a ? " focused" : ""));
          ar.dataset.z = String(FZ.playback_rail_list);
          ar.dataset.i = String(a);
          ar.appendChild(makeEl("span", "rail-row-label", aud[a].label));
          ar.appendChild(makeEl("span", "rail-row-detail", aud[a].selected ? "Active" : aud[a].detail));
          rList.appendChild(ar);
        }
      } else {
        var styles = ["Minimal", "Glass", "Cinema", "High Contrast"];
        for (var st = 0; st < styles.length; st++) {
          var str = makeEl("div", "rail-row" + (pb.rail_idx === st ? " focused" : ""));
          str.dataset.z = String(FZ.playback_rail_list);
          str.dataset.i = String(st);
          str.appendChild(makeEl("span", "rail-row-label", styles[st]));
          rList.appendChild(str);
        }
      }
    }
  }

  function renderSettings(st) {
    if (!st) return;
    var FZ = ABI.FocusZone;
    var tabsEl = $("settings-tabs");
    clearEl(tabsEl);
    var tabs = st.tabs || [];
    for (var i = 0; i < tabs.length; i++) {
      var el = makeEl("div", "tab-item" + (tabs[i].id === st.tab ? " active" : ""), tabs[i].label);
      el.dataset.z = String(FZ.settings_tabs);
      el.dataset.i = String(i);
      tabsEl.appendChild(el);
    }
    var rowsEl = $("settings-rows");
    clearEl(rowsEl);
    var rows = st.rows || [];
    var rowEls = [];
    var lastGroup = "";
    for (var r = 0; r < rows.length; r++) {
      if (rows[r].group && rows[r].group !== lastGroup) {
        lastGroup = rows[r].group;
        rowsEl.appendChild(makeEl("div", "settings-group", lastGroup));
      }
      var rowEl = makeEl("div", "settings-row");
      rowEl.dataset.z = String(FZ.settings_options);
      rowEl.dataset.i = String(r);
      rowEl.appendChild(makeEl("span", "", rows[r].label));
      rowEl.appendChild(makeEl("span", "settings-val", rows[r].value || ""));
      rowsEl.appendChild(rowEl);
      rowEls.push(rowEl);
    }
    // Group headers sit between rows, so focus is resolved by row index, not child index.
    state.settingsRowEls = rowEls;
    var urlInput = $("brain-url-input");
    if (urlInput && !urlInput.value && state.brain.baseUrl) urlInput.value = state.brain.baseUrl;
    var bu = st.brain_update || {};
    var statusEl = $("inspector-status");
    if (statusEl) {
      statusEl.textContent = state.brain.connected
        ? ("Connected to " + state.brain.brainName + (bu.current ? (" v" + bu.current) : "") + (state.hwMeta ? (" · " + state.hwMeta.model) : ""))
        : "Not connected";
    }
    // Quiet About notice: shown only when the core reports a newer Brain release.
    var updEl = $("inspector-update");
    if (updEl) {
      var latest = typeof bu.latest === "string" ? bu.latest : "";
      updEl.hidden = !latest;
      if (latest) $("inspector-update-version").textContent = "v" + latest;
    }
  }

  function renderSearch(sr) {
    if (!sr) return;
    var FZ = ABI.FocusZone;
    var inp = $("search-input");
    if (document.activeElement !== inp) inp.value = sr.query || "";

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

    // This region also carries the keyboard cursor, so the result cards are only rebuilt
    // when the results themselves change, not on every key move.
    var results = sr.results || [];
    var i;
    var resKey = "";
    for (i = 0; i < results.length; i++) {
      var r = results[i];
      resKey += (r ? (r.id + "\u0001" + (r.poster || r.backdrop || "")) : "") + "\u0002";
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
      grid.appendChild(sc);
    }
  }

  function renderWall(w) {
    if (!w) return;
    var FZ = ABI.FocusZone;
    $("wall-title").textContent = w.title || "";
    var container = $("wall-items");
    clearEl(container);
    var items = w.items || [];
    for (var i = 0; i < items.length; i++) {
      var card = makeEl("div", "card-poster");
      card.dataset.z = String(FZ.wall_grid);
      card.dataset.i = String(i);
      var url = state.brain.resolveArtUrl(items[i].poster || items[i].backdrop, "poster");
      if (url) {
        var img = makeEl("img", "card-img");
        img.alt = "";
        img.src = url;
        card.appendChild(img);
      }
      container.appendChild(card);
    }
  }

  function renderHints() {
    var fz = state.core.u32("focus_zone");
    var FZ = ABI.FocusZone;
    var playing = !!(state.player && state.player.active);
    var modeKey = playing ? "play" : (fz === FZ.content_grid ? "grid" : (fz === FZ.drawer ? "drawer" : "other"));
    if (modeKey === state._hintsKey) return;
    state._hintsKey = modeKey;

    var bar = $("hints-bar");
    clearEl(bar);
    var hints = [];
    if (playing) {
      hints = [["OK", "Pause / OSD"], ["Left / Right", "Seek"], ["Up", "Subtitles & Audio"], ["Back", "Stop"]];
    } else if (fz === FZ.content_grid) {
      hints = [["OK", "Play / Episodes"], ["Hold OK", "Details"], ["Left", "Sections"], ["Back", "Tabs"]];
    } else if (fz === FZ.drawer) {
      hints = [["OK", "Open Section"], ["Right / Back", "Close Drawer"]];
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
      if (parsed.adaptive_color === true && !parsed.adaptive_color_v2) {
        parsed.adaptive_color = false;
        parsed.adaptive_color_v2 = true;
        try { localStorage.setItem(LOCAL_TV_PREFS_KEY, JSON.stringify(parsed)); } catch (_) {}
      }
      return parsed;
    } catch (_) {
      return {};
    }
  }

  function saveLocalTvPrefs(patch) {
    try {
      var cur = loadLocalTvPrefs();
      var keys = Object.keys(patch || {});
      for (var i = 0; i < keys.length; i++) cur[keys[i]] = patch[keys[i]];
      localStorage.setItem(LOCAL_TV_PREFS_KEY, JSON.stringify(cur));
    } catch (_) {}
  }

  function resetLocalTvPrefs() {
    try { localStorage.removeItem(LOCAL_TV_PREFS_KEY); } catch (_) {}
  }

  var DYE_NAMES = [];
  var DYE_WITH = {
    oxblood: "#5c1420",
    bottle: "#245940",
    ochre: "#8f5614",
    rust: "#8a321c",
    teal: "#1a5263",
  };
  (function () {
    var keys = Object.keys(ABI.DyeId || {});
    for (var i = 0; i < keys.length; i++) {
      DYE_NAMES[ABI.DyeId[keys[i]]] = keys[i];
    }
    if (!DYE_NAMES.length) DYE_NAMES = ["oxblood", "bottle", "ochre", "rust", "teal"];
  })();
  var lastUiDye = "";
  var lastFloorColor = "";

  // ---------------- FrameBlock Fast Path (Composite-Only Transforms/Opacity) ----------------
  // Runs every animation frame. It reads the FrameBlock (plain typed-array loads) and never
  // reads layout: the focus lamp is placed from the same grid constants the CSS is built on.
  // `settled` is the last frame of an animation, where sub-epsilon springs snap to rest.
  function applyFrameBlock(settled) {
    var c = state.core;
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

    // View visibility
    var browsing = sm === SM.browse;
    var browseVisible = browsing && sec !== SEC.settings && sec !== SEC.search;
    setHidden("view-browse", !browseVisible);
    setHidden("view-detail", sm !== SM.detail);
    setHidden("view-series", sm !== SM.series_detail);
    setHidden("view-wall", sm !== SM.connection_wall);
    setHidden("view-settings", !(browsing && sec === SEC.settings));
    setHidden("view-search", !(browsing && sec === SEC.search));

    // Drawer slide transform
    var dt = c.f32("drawer_t");
    var drawerHidden = dt <= 0.002;
    setHidden("drawer", drawerHidden);
    if (!drawerHidden) {
      setTransform("drawer", "translate3d(" + (-450 * (1 - dt)).toFixed(1) + "px, 0, 0)");
    }

    // Wall scroll transform. Spring tails below the settle epsilon are invisible, so they
    // are not committed until the final frame.
    var eps = TUNE.settleEpsilonPx;
    var scrollY = c.f32("grid_scroll_y");
    if (settled || !(Math.abs(scrollY - state.scrollY) < eps)) {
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
      var cardW = land ? L.LANDSCAPE_W : L.POSTER_W;
      if (nextFocus !== state.focusIdx) {
        state.focusIdx = nextFocus;
        state.focusScale = -1;
        var cols = land ? 3 : 6;
        var cardH = land ? L.LANDSCAPE_H : L.POSTER_H;
        var pitchX = cardW + (WALL_TRACK_W - cols * cardW) / (cols - 1);
        var pitchY = land ? L.LANDSCAPE_ROW_PITCH : L.POSTER_ROW_PITCH;
        state.lampPos = "translate3d(" + ((nextFocus % cols) * pitchX - LAMP_PAD).toFixed(1) + "px, " +
          (Math.floor(nextFocus / cols) * pitchY - LAMP_PAD) + "px, 0) scale(";
        var lampSize = land ? "L" : "P";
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

    // Update focus classes on non-grid zones (one class flip per zone, only when it moves)
    syncZoneFocus("drawer-nav", fz === FZ.drawer, dIdx);
    syncZoneFocus("tab-bar", fz === FZ.top_tabs, c.u32("tab"));
    if (snaps.browse) syncZoneFocus("category-strip", fz === FZ.category_strip, snaps.browse.strip_idx);
    if (snaps.detail) {
      syncZoneFocus("detail-actions", fz === FZ.detail_actions, snaps.detail.action_idx);
      syncZoneFocus("detail-connections", fz === FZ.detail_connections, snaps.detail.conn_idx);
    }
    if (snaps.series) {
      syncZoneFocus("series-seasons", fz === FZ.series_seasons, snaps.series.season_idx);
      syncZoneFocus("series-episodes", fz === FZ.series_episodes, snaps.series.episode_idx);
      setTransform("series-episodes", "translate3d(0, " + (-c.f32("episode_scroll_y")).toFixed(1) + "px, 0)");
    }
    if (snaps.settings) {
      syncZoneFocus("settings-tabs", fz === FZ.settings_tabs, snaps.settings.tab);
      // Settings rows are the section's content grid; `settings_options` is the focused
      // row's own choice list, so the row stays lit in both zones.
      var rowLit = sec === SEC.settings && (fz === FZ.content_grid || fz === FZ.settings_options);
      setZoneFocus("settings-rows", rowLit ? (state.settingsRowEls[snaps.settings.row_idx] || null) : null);
    }
    if (snaps.search) {
      syncZoneFocus("search-filters", fz === FZ.search_filters, snaps.search.filter);
      syncZoneFocus("search-keyboard", fz === FZ.search_keyboard, snaps.search.key_idx);
      syncZoneFocus("search-grid", fz === FZ.search_results, fIdx);
    }

    // Playback OSD alpha + scrub scaleX + Projectionist Rail slide
    if (state.player && state.player.active) {
      var osdA = c.f32("osd_alpha");
      setOpacity("osd", osdA.toFixed(3));
      if (state.captions) state.captions.setOsdLift(osdA > 0.15);
      var pos = c.f32("playback_pos");
      var dur = c.f32("playback_dur");
      setText("osd-pos", fmtTime(pos));
      setText("osd-dur", fmtTime(dur));
      var frac = dur > 0 ? Math.min(1, Math.max(0, pos / dur)) : 0;
      setTransform("osd-scrub-fill", "scaleX(" + frac.toFixed(4) + ")");
      var rt = c.f32("rail_t");
      setTransform("rail", "translate3d(" + (600 * (1 - rt)).toFixed(1) + "px, 0, 0)");
    }
  }

  // Focus classes for the non-grid zones: each zone remembers its focused element, so a
  // frame costs one identity compare per zone instead of a class toggle per child.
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

  // ---------------- D-Pad + Hold-OK + Media Keys + Modality-Latched Magic Remote ----------------
  function setInputMode(mode) {
    if (document.body.getAttribute("data-input") !== mode) {
      document.body.setAttribute("data-input", mode);
    }
  }

  function bindInput() {
    var DA = ABI.DpadAction;
    var PK = ABI.PointerKind;

    document.addEventListener("keydown", function (ev) {
      if (document.activeElement && (document.activeElement.tagName === "INPUT" || document.activeElement.tagName === "TEXTAREA")) {
        if (ev.keyCode === 27 || ev.keyCode === 461) {
          document.activeElement.blur();
          ev.preventDefault();
        }
        return;
      }
      if (!$("setup-overlay").hidden) return;

      setInputMode("dpad");
      var kc = ev.keyCode;
      var rep = !!ev.repeat;

      // webOS Back = 461, Escape = 27, Backspace = 8
      if (kc === 461 || kc === 27 || kc === 8) {
        ev.preventDefault();
        state.core.dpad(DA.back, false);
        requestFrame();
        return;
      }
      if (kc === 38) { ev.preventDefault(); state.core.dpad(DA.up, rep); requestFrame(); return; }
      if (kc === 40) { ev.preventDefault(); state.core.dpad(DA.down, rep); requestFrame(); return; }
      if (kc === 37) { ev.preventDefault(); state.core.dpad(DA.left, rep); requestFrame(); return; }
      if (kc === 39) { ev.preventDefault(); state.core.dpad(DA.right, rep); requestFrame(); return; }

      // OK / Enter with Hold-OK (550ms -> long_select = Details)
      if (kc === 13) {
        ev.preventDefault();
        if (state.cursorVisible && Date.now() - state.lastClickMs < 80) return;
        if (!rep) {
          state.okHoldFired = false;
          state.okHoldTimer = setTimeout(function () {
            state.okHoldFired = true;
            state.core.dpad(DA.long_select, false);
            requestFrame();
          }, 550);
        }
        return;
      }

      // webOS media keys: Play=415, Pause=19, Stop=413, FF=417, RW=412
      if (kc === 415 || kc === 19 || kc === 179) { ev.preventDefault(); state.core.dpad(DA.play_pause, false); requestFrame(); return; }
      if (kc === 413) { ev.preventDefault(); state.player.stop(false); requestFrame(); return; }
      if (kc === 417) { ev.preventDefault(); state.core.seekInput(1, rep); requestFrame(); return; }
      if (kc === 412) { ev.preventDefault(); state.core.seekInput(-1, rep); requestFrame(); return; }
    });

    document.addEventListener("keyup", function (ev) {
      if (ev.keyCode === 13 && state.okHoldTimer) {
        clearTimeout(state.okHoldTimer);
        state.okHoldTimer = 0;
        if (!state.okHoldFired) {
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

    $("stage").addEventListener("mouseover", function (ev) {
      if (document.body.getAttribute("data-input") !== "pointer") return;
      var node = findZoneTarget(ev.target);
      if (!node) return;
      if (state.hoverTimer) clearTimeout(state.hoverTimer);
      state.hoverTimer = setTimeout(function () {
        if (state.core.pointer(PK.hover, node.z, node.i)) requestFrame();
      }, 120);
    });

    $("stage").addEventListener("click", function (ev) {
      var node = findZoneTarget(ev.target);
      if (!node) return;
      state.lastClickMs = Date.now();
      if (state.hoverTimer) { clearTimeout(state.hoverTimer); state.hoverTimer = 0; }
      if (state.core.pointer(PK.click, node.z, node.i)) requestFrame();
    });

    document.addEventListener("wheel", function (ev) {
      var now = Date.now();
      if (now - state.lastWheelMs < 120) return;
      state.lastWheelMs = now;
      if (state.core.pointer(ev.deltaY > 0 ? PK.wheel_down : PK.wheel_up, 0, 0)) requestFrame();
    }, { passive: true });

    // Drawer trigger crumb
    $("drawer-trigger").addEventListener("click", function () {
      state.core.dpad(ABI.DpadAction.left, false);
      requestFrame();
    });

    // Search system IME input bridge
    // Typed search (IME / Magic Remote keyboard). The core's query text follows every
    // committed keystroke; the Brain round-trip waits for a pause in typing.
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
      // Mid-composition text (pinyin, kana, hangul jamo) is not a query yet.
      if (composing || ev.isComposing) return;
      onSearchInput();
    });

    // Settings & Setup Brain connection buttons
    $("btn-brain-connect").addEventListener("click", function () {
      connectBrain($("brain-url-input").value);
    });
    $("btn-brain-discover").addEventListener("click", function () {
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
        connectBrain($("setup-url").value);
      }
    });
    $("setup-discover-btn").addEventListener("click", function () {
      discoverAndConnect();
    });

    window.addEventListener("beforeunload", function () {
      if (state.player && state.player.active) state.player.stop(false);
    });
  }

  function findZoneTarget(el) {
    var cur = el;
    while (cur && cur !== document.body) {
      if (cur.dataset && cur.dataset.z !== undefined && cur.dataset.i !== undefined) {
        return { z: parseInt(cur.dataset.z, 10), i: parseInt(cur.dataset.i, 10) };
      }
      cur = cur.parentElement;
    }
    return null;
  }

  // ---------------- Brain release status (Settings › About) ----------------
  // Deferred well past first paint and fed straight into the core; any failure clears the
  // notice silently. Never on the startup critical path, never a toast.
  var BRAIN_UPDATE_DELAY_MS = 12000;
  var BRAIN_UPDATE_TIMEOUT_MS = 4000;
  var brainUpdateTimer = null;
  function scheduleBrainUpdateCheck() {
    var kind = ABI.FeedKind.brain_update;
    if (kind === undefined || typeof state.brain.getUpdateStatusRaw !== "function") return;
    if (brainUpdateTimer) clearTimeout(brainUpdateTimer);
    brainUpdateTimer = setTimeout(function () {
      brainUpdateTimer = null;
      state.brain.getUpdateStatusRaw(BRAIN_UPDATE_TIMEOUT_MS)
        .then(function (raw) { state.core.feed(kind, raw, 0); },
          function () { state.core.feed(kind, "", 0); })
        .then(requestFrame, function () {});
    }, BRAIN_UPDATE_DELAY_MS);
  }

  // ---------------- Brain Connection & Startup ----------------
  function connectBrain(url) {
    var msgEl = $("setup-message");
    if (msgEl) msgEl.textContent = "Connecting to Velvet Brain…";
    return state.brain.connect(url, state.deviceProfile)
      .then(function (res) {
        if (res.needsPairing) {
          $("setup-overlay").hidden = false;
          $("setup-url").value = state.brain.baseUrl;
          $("setup-pair-row").hidden = false;
          if (msgEl) msgEl.textContent = "Enter the 6-character TV pair code shown on your Velvet Brain.";
          return;
        }
        $("setup-overlay").hidden = true;
        $("setup-pair-row").hidden = true;
        return Promise.all([
          state.brain.getDiscoveryRaw().then(function (r) { state.core.feed(ABI.FeedKind.discovery, r, 0); }).catch(function () {}),
          state.brain.getHomeRaw().then(function (r) { state.core.feed(ABI.FeedKind.home, r, 0); })
        ]).then(function () {
          requestFrame();
          scheduleBrainUpdateCheck();
        });
      })
      .catch(function () {
        $("setup-overlay").hidden = false;
        if (msgEl) msgEl.textContent = "Could not reach Velvet Brain. Enter its address or scan your home network.";
      });
  }

  function pairTv(code) {
    return state.brain.enrollWithCode(code, state.deviceProfile)
      .then(function () {
        showToast("TV paired with Velvet Brain");
        return connectBrain(state.brain.baseUrl);
      })
      .catch(function () {
        showToast("Pairing code was rejected");
      });
  }

  function discoverAndConnect() {
    var msgEl = $("setup-message");
    if (msgEl) msgEl.textContent = "Scanning your home network for Velvet Brain…";
    var seedIp = state.hwMeta && state.hwMeta.ipAddress ? state.hwMeta.ipAddress : "192.168.1.1";
    return state.brain.discoverLan(seedIp).then(function (found) {
      if (found && found.url) {
        $("setup-url").value = found.url;
        $("brain-url-input").value = found.url;
        return connectBrain(found.url);
      }
      $("setup-overlay").hidden = false;
      if (msgEl) msgEl.textContent = "No Velvet Brain found automatically. Enter its address below.";
    });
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
        return brain.fetchDirectVtt(vttUrl, fromSecs, signal);
      }
    });
    state.core = core;
    state.brain = brain;
    state.captions = captions;

    brain.onEvent = function (ev) {
      var kind = ev && (ev.type || ev.event);
      if (!kind) return;
      if (kind === "dpad" && typeof ev.action === "string") {
        var code = ABI.DpadAction[ev.action];
        if (code !== undefined) { state.core.dpad(code, false); requestFrame(); }
      } else if (kind === "play_pause") {
        state.player.togglePause();
        requestFrame();
      } else if (kind === "stop") {
        state.player.stop(false);
        requestFrame();
      } else if (kind === "wrestling_prefs" || kind === "household_prefs") {
        state.core.feed(ABI.FeedKind.settings, JSON.stringify(ev), 0);
        requestFrame();
      } else if (kind === "saved_changed" && typeof ev.media_id === "string" && typeof ev.saved === "boolean") {
        state.core.feed(ABI.FeedKind.history_action, JSON.stringify({
          action: "external_saved",
          ok: true,
          media_id: ev.media_id,
          saved: ev.saved
        }), 0);
        requestFrame();
      }
    };

    var hwPromise = root.VelvetLuna && root.VelvetLuna.probeHardware
      ? root.VelvetLuna.probeHardware().catch(function () { return null; })
      : Promise.resolve(null);

    Promise.all([core.loadBrowser("wasm/", 0), hwPromise]).then(function (results) {
      var hw = results[1];
      state.deviceProfile = hw ? hw.profile : {
        device_id: "lg-webos-tv",
        name: "LG webOS TV",
        model: "webOS",
        max_width: 3840,
        max_height: 2160,
        supports_hevc: true,
        supports_av1: true,
        supports_dolby_vision: false,
        supports_hdr10: true,
        audio_output: "tv_speaker",
        max_bitrate_mbps: 65,
        device_class: "tv",
        containers: ["mkv", "mp4", "hls_fmp4", "webm"]
      };
      state.hwMeta = hw ? hw.meta : null;

      state.player = new StarfishPlayer({
        video: $("starfish-video"),
        brain: brain,
        core: core,
        captions: captions,
        onStateChange: function (st) {
          if (st.error) showToast(st.error);
          if (st.active !== undefined) {
            document.body.classList.toggle("playing", !!st.active);
            $("starfish-video").hidden = !st.active;
          }
          requestFrame();
        }
      });

      bindInput();

      // Hydrate persisted TV appearance & nav-sound preferences before first paint.
      var tvPrefs = loadLocalTvPrefs();
      if (Object.keys(tvPrefs).length > 0) {
        core.feed(ABI.FeedKind.settings, JSON.stringify(tvPrefs), 0);
      }
      if (NavSounds) {
        var bootSound = tvPrefs.nav_sound || "velvet_felt";
        var soundId = ABI.NavSound && ABI.NavSound[bootSound];
        if (soundId > 0) NavSounds.preload(soundId);
      }

      // Instant boot paint from cached Home snapshot if available
      var cached = brain.getCachedHome();
      if (cached) {
        core.feed(ABI.FeedKind.home, cached, 0);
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

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", boot);
  } else {
    boot();
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
