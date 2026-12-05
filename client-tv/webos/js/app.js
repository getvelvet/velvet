// Velvet for LG webOS — Path A2 Shell (Wasm32 Core + Retained 60fps Composited DOM).
// `state.zig` (compiled to velvet_core{_simd}.wasm) is the single source of truth for
// focus, navigation, springs, WallClock Ends-at, Source Picker, OSD, Rail, and commands.
// Zero innerHTML on Brain/metadata strings; modality-latched Magic Remote + D-pad hybrid.
(function (root) {
  "use strict";

  var ABI = root.VELVET_ABI;
  var CoreHost = root.VelvetCoreHost.CoreHost;
  var BrainClient = root.VelvetBrain.BrainClient;
  var CaptionsEngine = root.VelvetCaptions.CaptionsEngine;
  var StarfishPlayer = root.VelvetStarfishPlayer;
  var NavSounds = root.VelvetNavSounds;

  function $(id) { return document.getElementById(id); }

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
    backdropCurrUrl: "",
    backdropPrevUrl: "",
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
    _browseTabKey: "",
    _browseStripKey: "",
    _browseGridKey: "",
    _hintsKey: "",
    _prevFocusedIdx: -1,
    _lampCache: { gridKey: "", idx: -1, w: 0, h: 0, l: 0, t: 0 }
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
    drainAndExecuteCommands();

    var navSound = state.core.pollNavSound();
    if (navSound > 0 && NavSounds) NavSounds.play(navSound);

    var dirty = state.core.dirtyRegionMask();
    if (dirty) {
      var patch = state.core.readSnapshot(dirty);
      if (patch) applySnapshots(patch);
    }
    applyFrameBlock();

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
        brain.getFeedRaw(cmd.feed, cmd.page || 0)
          .then(function (raw) {
            core.feed(FK.feed, raw, (cmd.page || 0) > 0 ? 1 : 0);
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
        brain.searchRaw(q)
          .then(function (raw) { core.feed(FK.home, raw, 0); requestFrame(); })
          .catch(function () {});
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
          adaptive_color: cmd.adaptive_color !== false,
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

      case "reconnect_brain":
        connectBrain(brain.baseUrl);
        break;

      default:
        break;
    }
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

  function swapBackdrop(url) {
    var next = url ? state.brain.resolveArtUrl(url, "backdrop") : "";
    if (next === state.backdropCurrUrl) return;
    var prevEl = $("backdrop-prev");
    var currEl = $("backdrop-curr");
    state.backdropPrevUrl = state.backdropCurrUrl;
    state.backdropCurrUrl = next;
    if (state.backdropPrevUrl) {
      prevEl.src = state.backdropPrevUrl;
      prevEl.style.opacity = "1";
    } else {
      prevEl.style.opacity = "0";
    }
    if (!next) {
      currEl.removeAttribute("src");
      currEl.style.opacity = "0";
      return;
    }
    var loader = new Image();
    loader.onload = function () {
      if (state.backdropCurrUrl !== next) return;
      currEl.src = next;
      currEl.style.opacity = "1";
    };
    loader.src = next;
  }

  function renderChrome(c) {
    if (!c) return;
    $("section-label").textContent = c.section_label || "Movies";
    $("clock-label").textContent = c.clock || "";
    $("osd-clock").textContent = c.clock || "";
    swapBackdrop(c.backdrop);

    var nav = $("drawer-nav");
    var items = c.drawer_items || [];
    var FZ = ABI.FocusZone;
    var drawerKey = items.map(function (d) { return d.id + ":" + d.label; }).join("|");
    if (drawerKey !== state._drawerKey) {
      state._drawerKey = drawerKey;
      clearEl(nav);
      for (var i = 0; i < items.length; i++) {
        var d = items[i];
        var minor = d.id === ABI.Section.search || d.id === ABI.Section.settings;
        var el = makeEl("div", "drawer-item" + (minor ? " minor" : "") + (d.active ? " active" : ""), d.label);
        el.dataset.z = String(FZ.drawer);
        el.dataset.i = String(i);
        nav.appendChild(el);
      }
    } else {
      var navKids = nav.children;
      for (var j = 0; j < items.length && j < navKids.length; j++) {
        navKids[j].classList.toggle("active", !!items[j].active);
      }
    }
  }

  function browseItemsSignature(b) {
    var items = b.items || [];
    var parts = [
      b.landscape ? "L" : "P",
      b.loading ? "1" : "0",
      b.initial_loaded ? "1" : "0",
      b.failed ? "1" : "0",
      String(b.tab),
      String(items.length)
    ];
    for (var i = 0; i < items.length; i++) {
      var it = items[i];
      if (!it) { parts.push("-"); continue; }
      var p = it.progress;
      var pSig = p ? ((p.season || 0) + ":" + (p.episode || 0) + ":" + Math.round(p.percent || 0) + ":" + Math.round((p.dur || 0) - (p.pos || 0))) : "";
      parts.push((it.id || it.title || "") + "~" + (it.poster || "") + "~" + (it.landscape || it.backdrop || "") + "~" + (it.poster_has_title ? "1" : "0") + "~" + pSig);
    }
    return parts.join("|");
  }

  function renderBrowse(b) {
    if (!b) return;
    var FZ = ABI.FocusZone;

    // Hero
    var hero = b.hero;
    var logoWrap = $("hero-logo-wrap");
    var logoImg = $("hero-clearlogo");
    var titleEl = $("hero-title");
    var metaEl = $("hero-meta");
    var ovEl = $("hero-overview");
    clearEl(metaEl);

    if (hero) {
      if (hero.clearlogo) {
        var lu = state.brain.resolveArtUrl(hero.clearlogo, "clearlogo");
        if (lu) {
          if (logoImg.src !== lu) logoImg.src = lu;
          logoWrap.hidden = false;
          titleEl.hidden = true;
        }
      } else {
        logoWrap.hidden = true;
        titleEl.hidden = false;
        titleEl.textContent = hero.title || "";
      }
      var metaParts = [];
      if (hero.year) metaParts.push(String(hero.year));
      if (hero.certification) metaParts.push(hero.certification);
      if (hero.runtime_mins) {
        var h = Math.floor(hero.runtime_mins / 60);
        var m = hero.runtime_mins % 60;
        metaParts.push(h > 0 ? (h + "h " + m + "m") : (m + "m"));
      }
      if (hero.rating && hero.rating > 0.1) metaParts.push(hero.rating.toFixed(1));
      for (var mp = 0; mp < metaParts.length; mp++) {
        if (mp > 0) metaEl.appendChild(makeEl("span", "hero-meta-sep", "·"));
        metaEl.appendChild(makeEl("span", "", metaParts[mp]));
      }
      if (b.ends_at) {
        if (metaParts.length > 0) metaEl.appendChild(makeEl("span", "hero-meta-sep", "·"));
        metaEl.appendChild(makeEl("span", "hero-ends-at", "Ends at " + b.ends_at));
      }
      ovEl.textContent = hero.overview || "";
    } else {
      logoWrap.hidden = true;
      titleEl.hidden = false;
      titleEl.textContent = "";
      ovEl.textContent = "";
    }

    // 6-Tab Bar (retained across focus moves; only rebuilt when tab list changes)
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

    // Category Strip (retained across focus moves; only rebuilt when strip labels change)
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

    // Wall Grid (retained across hero/focus changes so D-pad scrolling never tears down cards)
    var gridKey = browseItemsSignature(b);
    if (gridKey === state._browseGridKey) return;
    state._browseGridKey = gridKey;
    state._prevFocusedIdx = -1;
    state._lampCache.idx = -1;

    var grid = $("wall-grid");
    var empty = $("wall-empty");
    clearEl(grid);
    var items = b.items || [];
    if (!items.length) {
      empty.hidden = false;
      if (b.loading || !b.initial_loaded) {
        $("empty-title").textContent = "Loading…";
        $("empty-body").textContent = "Fetching titles from your Velvet Brain.";
      } else if (b.failed) {
        $("empty-title").textContent = "Nothing came back";
        $("empty-body").textContent = "Press OK to try again or check your Brain connection in Settings.";
      } else {
        $("empty-title").textContent = b.tab === ABI.FilterTab.continue_watching ? "Nothing in progress" : "Nothing here yet";
        $("empty-body").textContent = b.tab === ABI.FilterTab.continue_watching
          ? "Start a film or episode and it will wait for you right here."
          : "Try another tab or section from the drawer.";
      }
      return;
    }
    empty.hidden = true;

    for (var i = 0; i < items.length; i++) {
      var it = items[i];
      if (!it) continue;
      var card = makeEl("div", b.landscape ? "card-landscape" : "card-poster");
      card.dataset.z = String(FZ.content_grid);
      card.dataset.i = String(i);

      var artPath = b.landscape ? (it.landscape || it.backdrop || it.poster) : (it.poster || it.backdrop);
      var artUrl = state.brain.resolveArtUrl(artPath, b.landscape ? "backdrop" : "poster");
      if (artUrl) {
        var img = makeEl("img", "card-img");
        img.alt = "";
        img.src = artUrl;
        card.appendChild(img);
      }
      if (b.landscape || !it.poster_has_title || !artUrl) {
        var scrim = makeEl("div", "card-title-scrim");
        scrim.appendChild(makeEl("div", "card-title", it.title));
        if (b.landscape && it.progress) {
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
      grid.appendChild(card);
    }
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
    }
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
    clearEl(filtEl);
    var fLabels = ["All", "Movies", "TV Shows", "Anime"];
    for (var f = 0; f < fLabels.length; f++) {
      var fp = makeEl("div", "filter-pill" + (sr.filter === f ? " active" : ""), fLabels[f]);
      fp.dataset.z = String(FZ.search_filters);
      fp.dataset.i = String(f);
      filtEl.appendChild(fp);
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

    var grid = $("search-grid");
    clearEl(grid);
    var results = sr.results || [];
    for (var i = 0; i < results.length; i++) {
      var it = results[i];
      if (!it) continue;
      var sc = makeEl("div", "search-card");
      sc.dataset.z = String(FZ.search_results);
      sc.dataset.i = String(i);
      var url = state.brain.resolveArtUrl(it.poster || it.backdrop, "poster");
      if (url) {
        var img = makeEl("img", "card-img");
        img.alt = "";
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
      return parsed && typeof parsed === "object" ? parsed : {};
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
  function applyFrameBlock() {
    var c = state.core;
    var sm = c.u32("screen_mode");
    var sec = c.u32("section");
    var fz = c.u32("focus_zone");
    var fIdx = c.u32("focused_index");
    var dIdx = c.u32("drawer_idx");
    var SM = ABI.ScreenMode;
    var SEC = ABI.Section;
    var FZ = ABI.FocusZone;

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

    // View visibility
    $("view-browse").hidden = !(sm === SM.browse && sec !== SEC.settings && sec !== SEC.search);
    $("view-detail").hidden = sm !== SM.detail;
    $("view-series").hidden = sm !== SM.series_detail;
    $("view-wall").hidden = sm !== SM.connection_wall;
    $("view-settings").hidden = !(sm === SM.browse && sec === SEC.settings);
    $("view-search").hidden = !(sm === SM.browse && sec === SEC.search);

    // Drawer slide transform
    var dt = c.f32("drawer_t");
    var drawerEl = $("drawer");
    drawerEl.hidden = dt <= 0.002;
    if (!drawerEl.hidden) {
      drawerEl.style.transform = "translate3d(" + (-450 * (1 - dt)).toFixed(1) + "px, 0, 0)";
    }

    // Wall scroll transform + single translated Quiet Champagne lamplight focus ring
    var scrollY = c.f32("grid_scroll_y");
    $("wall-track").style.transform = "translate3d(0, " + (-scrollY).toFixed(1) + "px, 0)";

    var grid = $("wall-grid");
    var lamp = $("wall-focus-lamp");
    var inGrid = fz === FZ.content_grid && !$("view-browse").hidden;
    var cards = grid.children;
    var nextFocus = inGrid && fIdx < cards.length ? fIdx : -1;
    if (state._prevFocusedIdx !== nextFocus) {
      if (state._prevFocusedIdx >= 0 && state._prevFocusedIdx < cards.length) {
        cards[state._prevFocusedIdx].classList.remove("focused");
        cards[state._prevFocusedIdx].style.transform = "";
      }
      if (nextFocus >= 0) {
        cards[nextFocus].classList.add("focused");
      }
      state._prevFocusedIdx = nextFocus;
    }
    if (nextFocus >= 0) {
      var fc = cards[nextFocus];
      var sc = c.f32At("card_scale", nextFocus % ABI.MAX_CARD_ANIM);
      fc.style.transform = "scale(" + sc.toFixed(4) + ")";
      var pad = 4;
      var lc = state._lampCache;
      if (lc.gridKey !== state._browseGridKey || lc.idx !== nextFocus || lc.w === 0 || lc.h === 0) {
        lc.gridKey = state._browseGridKey;
        lc.idx = nextFocus;
        lc.w = fc.offsetWidth;
        lc.h = fc.offsetHeight;
        lc.l = fc.offsetLeft;
        lc.t = fc.offsetTop;
        lamp.style.width = (lc.w + pad * 2) + "px";
        lamp.style.height = (lc.h + pad * 2) + "px";
      }
      lamp.hidden = false;
      lamp.style.transform = "translate3d(" + (lc.l - pad) + "px, " + (lc.t - pad) + "px, 0) scale(" + sc.toFixed(4) + ")";
    } else {
      lamp.hidden = true;
    }

    // Update focus classes on non-grid zones
    syncZoneFocus($("drawer-nav"), fz === FZ.drawer, dIdx);
    syncZoneFocus($("tab-bar"), fz === FZ.top_tabs, c.u32("tab"));
    if (state.snapshots.browse) syncZoneFocus($("category-strip"), fz === FZ.category_strip, state.snapshots.browse.strip_idx);
    if (state.snapshots.detail) {
      syncZoneFocus($("detail-actions"), fz === FZ.detail_actions, state.snapshots.detail.action_idx);
      syncZoneFocus($("detail-connections"), fz === FZ.detail_connections, state.snapshots.detail.conn_idx);
    }
    if (state.snapshots.series) {
      syncZoneFocus($("series-seasons"), fz === FZ.series_seasons, state.snapshots.series.season_idx);
      syncZoneFocus($("series-episodes"), fz === FZ.series_episodes, state.snapshots.series.episode_idx);
      $("series-episodes").style.transform = "translate3d(0, " + (-c.f32("episode_scroll_y")).toFixed(1) + "px, 0)";
    }
    if (state.snapshots.settings) {
      syncZoneFocus($("settings-tabs"), fz === FZ.settings_tabs, state.snapshots.settings.tab);
      syncDataIndexFocus($("settings-rows"), fz === FZ.settings_options, state.snapshots.settings.row_idx);
    }
    if (state.snapshots.search) {
      syncZoneFocus($("search-filters"), fz === FZ.search_filters, state.snapshots.search.filter);
      syncZoneFocus($("search-keyboard"), fz === FZ.search_keyboard, state.snapshots.search.key_idx);
      syncZoneFocus($("search-grid"), fz === FZ.search_results, fIdx);
    }

    // Playback OSD alpha + scrub scaleX + Projectionist Rail slide
    if (state.player && state.player.active) {
      var osdA = c.f32("osd_alpha");
      $("osd").style.opacity = osdA.toFixed(3);
      if (state.captions) state.captions.setOsdLift(osdA > 0.15);
      var pos = c.f32("playback_pos");
      var dur = c.f32("playback_dur");
      $("osd-pos").textContent = fmtTime(pos);
      $("osd-dur").textContent = fmtTime(dur);
      var frac = dur > 0 ? Math.min(1, Math.max(0, pos / dur)) : 0;
      $("osd-scrub-fill").style.transform = "scaleX(" + frac.toFixed(4) + ")";
      var rt = c.f32("rail_t");
      $("rail").style.transform = "translate3d(" + (600 * (1 - rt)).toFixed(1) + "px, 0, 0)";
    }
  }

  function syncZoneFocus(parent, active, idx) {
    if (!parent) return;
    var kids = parent.children;
    for (var i = 0; i < kids.length; i++) {
      kids[i].classList.toggle("focused", active && i === idx);
    }
  }

  function syncDataIndexFocus(parent, active, idx) {
    if (!parent) return;
    var kids = parent.children;
    for (var i = 0; i < kids.length; i++) {
      var di = kids[i].dataset.i;
      if (di === undefined) continue;
      kids[i].classList.toggle("focused", active && parseInt(di, 10) === idx);
    }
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
    $("search-input").addEventListener("input", function (ev) {
      var q = String(ev.target.value || "").trim();
      state.core.feed(ABI.FeedKind.search_query, q, 0);
      if (q.length >= 2 && state.brain.connected) {
        state.brain.searchRaw(q).then(function (raw) {
          state.core.feed(ABI.FeedKind.home, raw, 0);
          requestFrame();
        }).catch(function () {});
      }
      requestFrame();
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
      if (!ev || !ev.event) return;
      if (ev.event === "dpad" && typeof ev.action === "string") {
        var code = ABI.DpadAction[ev.action];
        if (code !== undefined) { state.core.dpad(code, false); requestFrame(); }
      } else if (ev.event === "play_pause") {
        state.player.togglePause();
        requestFrame();
      } else if (ev.event === "stop") {
        state.player.stop(false);
        requestFrame();
      } else if (ev.event === "wrestling_prefs" || ev.event === "household_prefs") {
        state.core.feed(ABI.FeedKind.settings, JSON.stringify(ev), 0);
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
