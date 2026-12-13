// Velvet Starfish <video> Player Adapter for LG webOS (Path A2, strict ES5).
// Direct-plays 4K 10-bit HEVC/AV1/VP9 HDR10 + AC-3/E-AC-3 MKV with zero transcode,
// drives Brain's direct-play embedded MKV + external subtitle endpoints, reports
// video geometry + VideoFitMemory, PlaybackOutcomePolicy, fenced progress with
// 120s Start Fresh bookmark protection, buffering state, and multi-source fallback.
(function (root) {
  "use strict";

  var VIDEO_FIT_KEY = "velvet_video_fit_v1";
  var BOOKMARK_PROTECT_SECS = 120;

  function loadFitMemory() {
    try {
      var raw = localStorage.getItem(VIDEO_FIT_KEY);
      return raw ? JSON.parse(raw) : {};
    } catch (_) {
      return {};
    }
  }

  function saveFitMemory(mediaId, mode) {
    if (!mediaId) return;
    try {
      var map = loadFitMemory();
      map[String(mediaId)] = mode === "fill" ? "fill" : "fit";
      var keys = Object.keys(map);
      if (keys.length > 64) delete map[keys[0]];
      localStorage.setItem(VIDEO_FIT_KEY, JSON.stringify(map));
    } catch (_) {}
  }

  function getFitMemory(mediaId) {
    if (!mediaId) return null;
    var map = loadFitMemory();
    return map[String(mediaId)] || null;
  }

  function fitKey(player) {
    var viewer = player.viewer;
    if (!player.mediaId || (viewer && viewer.id === "guest")) return null;
    return viewer && viewer.id ? JSON.stringify([viewer.brainId, viewer.id, player.mediaId]) : player.mediaId;
  }

  function langLabelForCode(code) {
    switch (code) {
      case "en": return "English";
      case "ja": return "Japanese";
      case "es": return "Spanish";
      case "fr": return "French";
      default: return "English";
    }
  }

  function StarfishPlayer(opts) {
    this.video = opts.video;
    this.brain = opts.brain;
    this.core = opts.core;
    this.captions = opts.captions;
    this.onStateChange = opts.onStateChange || function () {};
    this.onPlaybackError = opts.onPlaybackError || null;
    this.onEnded = opts.onEnded || null;

    this.active = false;
    this.buffering = false;
    this.sessionGen = 0;
    this.viewer = null;
    this.playbackId = "";
    this.leaseId = null;
    this.streamId = "";
    this.mediaId = "";
    this.kind = "movie";
    this.season = null;
    this.episode = null;
    this.title = "";
    this.badge = "";
    this.videoFit = "fit";
    this.preferredSubLang = "device_default";
    this.manifest = null;
    this.syncAvailable = false;
    this._checkedSyncId = "";
    this.externalStatus = "idle";
    this.externalMessage = "";

    this._tracksAbort = null;
    this._progressTimer = null;
    this._eventSeq = 0;
    this._startMs = 0;
    this._firstFrameMs = 0;
    this._sustainedSecs = 0;
    this._lastTickPos = 0;
    this._outcomeSent = false;
    this._protectBookmarkUntil = 0;

    this._bindVideoEvents();
  }

  StarfishPlayer.prototype._bindVideoEvents = function () {
    var self = this;
    var v = this.video;
    if (!v) return;

    v.addEventListener("loadedmetadata", function () {
      if (!self.active) return;
      self._syncCoreClock();
      self._reportVideoGeometry();
      self._pushTracksToCore();
    });

    v.addEventListener("playing", function () {
      if (!self.active) return;
      if (!self._firstFrameMs && self._startMs) {
        self._firstFrameMs = Date.now() - self._startMs;
      }
      if (self.buffering) {
        self.buffering = false;
        self.onStateChange({ buffering: false });
      }
      self._syncCoreClock();
    });

    v.addEventListener("canplay", function () {
      if (!self.active) return;
      if (self.buffering) {
        self.buffering = false;
        self.onStateChange({ buffering: false });
      }
    });

    v.addEventListener("waiting", function () {
      if (!self.active) return;
      if (!self.buffering) {
        self.buffering = true;
        self.onStateChange({ buffering: true });
      }
    });

    v.addEventListener("stalled", function () {
      if (!self.active) return;
      if (!self.buffering) {
        self.buffering = true;
        self.onStateChange({ buffering: true });
      }
    });

    v.addEventListener("timeupdate", function () {
      if (!self.active) return;
      var t = isFinite(v.currentTime) ? v.currentTime : 0;
      var dur = isFinite(v.duration) && v.duration > 0 ? v.duration : 0;
      if (!v.paused && !self.buffering) {
        var delta = t - self._lastTickPos;
        if (delta > 0 && delta <= 5.0) {
          self._sustainedSecs += delta;
        }
        self._maybeReportOkOutcome(dur);
      }
      self._lastTickPos = t;
      self._syncCoreClock();
      if (self.captions) {
        self.captions.renderAt(t);
        self.captions.poke(t, false);
      }
    });

    v.addEventListener("seeked", function () {
      if (!self.active) return;
      var t = isFinite(v.currentTime) ? v.currentTime : 0;
      self._lastTickPos = t;
      self._syncCoreClock();
      if (self.captions) {
        self.captions.renderAt(t);
        self.captions.poke(t, true);
      }
    });

    v.addEventListener("play", function () {
      if (!self.active) return;
      self._syncCoreClock();
      self.onStateChange({ paused: false });
    });

    v.addEventListener("pause", function () {
      if (!self.active) return;
      self._syncCoreClock();
      self.onStateChange({ paused: true });
      self._reportProgress(false, false);
    });

    v.addEventListener("ended", function () {
      if (!self.active) return;
      self._reportProgress(true, true);
      if (typeof self.onEnded === "function" && self.onEnded()) {
        // Caller kept playback/post-episode slate alive.
        return;
      }
      self.stop(true);
    });

    v.addEventListener("error", function () {
      if (!self.active) return;
      var errCode = (v.error && v.error.code) || 0;
      var pos = isFinite(v.currentTime) ? v.currentTime : 0;
      var outcome = errCode === 2 ? "network_error" : "decoder_error";
      self._sendOutcome(outcome);
      if (typeof self.onPlaybackError === "function" && self.onPlaybackError({ code: errCode, outcome: outcome, pos: pos })) {
        return;
      }
      self.onStateChange({ error: "Playback could not start on this TV" });
      self.stop(false);
    });
  };

  StarfishPlayer.prototype._maybeReportOkOutcome = function (dur) {
    if (this._outcomeSent || !this.streamId) return;
    var threshold = dur > 0 ? Math.min(90, dur < 180 ? dur * 0.5 : dur * 0.25) : 90;
    if (this._sustainedSecs >= threshold) {
      this._sendOutcome("ok");
    }
  };

  StarfishPlayer.prototype._sendOutcome = function (result) {
    if (this._outcomeSent || !this.brain || !this.brain.postPlaybackOutcome) return;
    this._outcomeSent = true;
    var dur = this.video && isFinite(this.video.duration) && this.video.duration > 0 ? this.video.duration : undefined;
    var payload = {
      media_id: this.mediaId,
      playback_id: this.playbackId || undefined,
      lease_id: this.leaseId || undefined,
      result: result,
      ttff_ms: this._firstFrameMs || undefined,
      watched_secs: this._sustainedSecs > 0 ? this._sustainedSecs : undefined,
      duration_secs: dur
    };
    if (this.season != null) payload.season = this.season;
    if (this.episode != null) payload.episode = this.episode;
    this.brain.postPlaybackOutcome(payload, this.viewer);
  };

  StarfishPlayer.prototype._reportVideoGeometry = function () {
    if (!this.core || !this.video) return;
    var w = this.video.videoWidth || 0;
    var h = this.video.videoHeight || 0;
    if (w <= 0 || h <= 0) return;
    var savedFit = getFitMemory(fitKey(this)) || "fit";
    this.setVideoFit(savedFit, false);
    var aspect = Math.round((w / h) * 1000) / 1000;
    this.core.feed(this.core.abi.FeedKind.video_geometry, JSON.stringify({
      aspect: aspect,
      fit: savedFit
    }), 0);
  };

  StarfishPlayer.prototype.setVideoFit = function (mode, persist) {
    var next = mode === "fill" ? "fill" : "fit";
    this.videoFit = next;
    if (this.video) {
      this.video.style.objectFit = next === "fill" ? "cover" : "contain";
    }
    if (persist !== false && this.mediaId) {
      saveFitMemory(fitKey(this), next);
    }
  };

  StarfishPlayer.prototype.setPreferredSubLang = function (langCode) {
    this.preferredSubLang = langCode || "device_default";
  };

  StarfishPlayer.prototype._syncCoreClock = function () {
    if (!this.core || !this.video) return;
    var dur = isFinite(this.video.duration) ? this.video.duration : 0;
    var pos = isFinite(this.video.currentTime) ? this.video.currentTime : 0;
    this.core.setPlaybackClock(this.active, !!this.video.paused, pos, dur);
  };

  StarfishPlayer.prototype.start = function (opts) {
    var self = this;
    var url = opts && opts.url ? String(opts.url) : "";
    if (!url || !root.VelvetBrain.isSafeHttpUrl(url)) {
      return Promise.reject(new Error("Invalid stream URL"));
    }

    var keepOverlay = !!(opts && opts.isFallback);
    if (this.active) this.stop(false, keepOverlay);

    this.sessionGen += 1;
    var gen = this.sessionGen;
    this.viewer = opts.viewer || (this.brain && this.brain.viewer);
    this.active = true;
    this.buffering = true;
    this.playbackId = String(opts.playbackId || "");
    this.leaseId = opts.leaseId || null;
    this.streamId = String(opts.streamId || "");
    this.mediaId = String(opts.mediaId || "");
    this.kind = String(opts.kind || "movie");
    this.season = opts.season != null ? opts.season : null;
    this.episode = opts.episode != null ? opts.episode : null;
    this.title = String(opts.title || "");
    this.badge = String(opts.badge || "");
    this.manifest = null;
    this.syncAvailable = false;
    this._checkedSyncId = "";
    this.externalStatus = "idle";
    this.externalMessage = "";
    this._startMs = Date.now();
    this._firstFrameMs = 0;
    this._sustainedSecs = 0;
    this._lastTickPos = opts.startSecs || 0;
    this._outcomeSent = false;
    this._protectBookmarkUntil = opts.protectBookmark ? (Date.now() + BOOKMARK_PROTECT_SECS * 1000) : 0;

    if (this.captions) this.captions.resetForPlayback();
    var savedFit = getFitMemory(fitKey(this)) || "fit";
    this.setVideoFit(savedFit, false);

    if (this.core) {
      this.core.setPlaybackMeta(this.title, this.badge);
      this.core.setPlaybackClock(true, false, opts.startSecs || 0, 0);
    }
    this.onStateChange({ active: true, paused: false, buffering: true });

    var v = this.video;
    v.src = url;
    v.load();
    if (opts.startSecs > 0) {
      var seekOnce = function () {
        v.removeEventListener("loadedmetadata", seekOnce);
        if (gen !== self.sessionGen) return;
        try { v.currentTime = opts.startSecs; } catch (_) {}
      };
      v.addEventListener("loadedmetadata", seekOnce);
    }

    var playPromise = v.play();
    if (playPromise && typeof playPromise.catch === "function") {
      playPromise.catch(function () {});
    }

    this._progressTimer = setInterval(function () {
      if (gen === self.sessionGen && self.active && !self.video.paused) self._reportProgress(false, false);
    }, 15000);

    if (this.playbackId) {
      this._loadDirectTracks(gen, opts.startSecs || 0, undefined, false);
    }

    return Promise.resolve();
  };

  StarfishPlayer.prototype._activeSyncId = function () {
    if (!this.manifest) return "";
    if (this.manifest.sync_id) return String(this.manifest.sync_id);
    var activeSubId = this.captions ? this.captions.activeTrackId : null;
    var subs = Array.isArray(this.manifest.subtitles) ? this.manifest.subtitles : [];
    for (var i = 0; i < subs.length; i++) {
      if (subs[i] && subs[i].sync_id && activeSubId !== null && subs[i].id === activeSubId) {
        return String(subs[i].sync_id);
      }
    }
    return "";
  };

  StarfishPlayer.prototype._checkSubtitleSync = function (gen, syncId) {
    var self = this;
    var id = syncId ? String(syncId) : "";
    if (!id) {
      this.syncAvailable = false;
      this._checkedSyncId = "";
      return;
    }
    if (!this.brain || !this.brain.getSubtitleSync || id === this._checkedSyncId) return;
    this._checkedSyncId = id;
    this.brain.getSubtitleSync(id).then(function (info) {
      if (gen !== self.sessionGen || !self.active || !info) return;
      if (info.synced || info.available || typeof info.offset_ms === "number") {
        self.syncAvailable = true;
        self._pushTracksToCore();
      }
    });
  };

  StarfishPlayer.prototype.fetchExternalSubtitles = function () {
    if (!this.active || !this.playbackId) return;
    this.externalStatus = "loading";
    this.externalMessage = "Searching…";
    this._pushTracksToCore();
    this._loadDirectTracks(this.sessionGen, this.video ? (this.video.currentTime || 0) : 0, undefined, true);
  };

  StarfishPlayer.prototype.setSubtitleTiming = function (originalOrAction) {
    var self = this;
    var gen = this.sessionGen;
    if (!this.captions) return;
    var nextOrig = typeof originalOrAction === "boolean"
      ? originalOrAction
      : (originalOrAction === "original" ? true : (originalOrAction === "synced" ? false : !this.captions.useOriginalTiming));
    var cur = this.video ? (this.video.currentTime || 0) : 0;
    this.captions.setOriginalTiming(nextOrig, cur).then(function () {
      if (gen !== self.sessionGen) return;
      self._pushTracksToCore();
    });
    this._pushTracksToCore();
  };

  StarfishPlayer.prototype._loadDirectTracks = function (gen, startSecs, audioIndex, forceExternals) {
    var self = this;
    if (this._tracksAbort) {
      try { this._tracksAbort.abort(); } catch (_) {}
    }
    var ctrl = typeof AbortController !== "undefined" ? new AbortController() : null;
    this._tracksAbort = ctrl;

    this.brain
      .getDirectTracks(this.playbackId, {
        externals: !!forceExternals,
        start: startSecs,
        audioIndex: audioIndex,
        preferredSubtitleLang: this.preferredSubLang !== "device_default" ? this.preferredSubLang : undefined,
        signal: ctrl ? ctrl.signal : undefined
      })
      .then(function (manifest) {
        if (gen !== self.sessionGen || !self.active) return;
        self.manifest = manifest;
        if (forceExternals) {
          var extCount = 0;
          var subs = (manifest && Array.isArray(manifest.subtitles)) ? manifest.subtitles : [];
          for (var i = 0; i < subs.length; i++) {
            if (subs[i] && subs[i].origin !== "embedded") extCount += 1;
          }
          self.externalStatus = extCount > 0 ? "done" : "empty";
          self.externalMessage = extCount > 0 ? (extCount + " online found") : "No online subtitles found";
        } else {
          self.externalStatus = (manifest && manifest.externals_pending) ? "loading" : "done";
          self.externalMessage = "";
        }
        if (self.captions) {
          self.captions.applyManifest(manifest, self.video.currentTime || startSecs);
        }
        self._checkSubtitleSync(gen, self._activeSyncId());
        self._pushTracksToCore();

        if (!forceExternals && manifest && manifest.externals_pending) {
          return self.brain
            .getDirectTracks(self.playbackId, {
              externals: true,
              start: self.video.currentTime || startSecs,
              audioIndex: audioIndex,
              preferredSubtitleLang: self.preferredSubLang !== "device_default" ? self.preferredSubLang : undefined,
              signal: ctrl ? ctrl.signal : undefined
            })
            .then(function (full) {
              if (gen !== self.sessionGen || !self.active) return;
              self.manifest = full;
              self.externalStatus = "done";
              self.externalMessage = "";
              if (self.captions) {
                self.captions.applyManifest(full, self.video.currentTime || startSecs);
              }
              self._checkSubtitleSync(gen, self._activeSyncId());
              self._pushTracksToCore();
            })
            .catch(function () {});
        }
      })
      .catch(function () {
        if (gen !== self.sessionGen || !self.active) return;
        if (forceExternals) {
          self.externalStatus = "error";
          self.externalMessage = "Online search failed";
          self._pushTracksToCore();
        }
      });
  };

  StarfishPlayer.prototype._getStarfishAudioTracks = function () {
    var out = [];
    var list = this.video && this.video.audioTracks ? this.video.audioTracks : null;
    var manifestAudio = (this.manifest && Array.isArray(this.manifest.audio_tracks))
      ? this.manifest.audio_tracks
      : [];
    if (list && list.length > 0) {
      for (var i = 0; i < list.length; i++) {
        var t = list[i];
        var m = manifestAudio[i];
        out.push({
          id: String(i),
          label: (m && m.label) || t.label || (t.language ? t.language.toUpperCase() : ("Track " + (i + 1))),
          lang: (m && m.lang) || t.language || "",
          detail: m && m.codec ? String(m.codec).toUpperCase() : "",
          selected: !!t.enabled
        });
      }
      return out;
    }
    for (var j = 0; j < manifestAudio.length; j++) {
      var ma = manifestAudio[j];
      out.push({
        id: String(ma.index != null ? ma.index : j),
        label: ma.label || ("Audio " + (j + 1)),
        lang: ma.lang || "",
        detail: ma.codec ? String(ma.codec).toUpperCase() : "",
        selected: this.manifest && this.manifest.audio_index === ma.index
      });
    }
    return out;
  };

  StarfishPlayer.prototype._pushTracksToCore = function () {
    if (!this.core || !this.active) return;
    var audioTracks = this._getStarfishAudioTracks();
    var activeAudio = null;
    for (var ai = 0; ai < audioTracks.length; ai++) {
      if (audioTracks[ai].selected) { activeAudio = audioTracks[ai]; break; }
    }
    if (!activeAudio && audioTracks.length) activeAudio = audioTracks[0];

    var subTracks = (this.manifest && Array.isArray(this.manifest.subtitles)) ? this.manifest.subtitles : [];
    var activeSubId = this.captions ? this.captions.activeTrackId : null;
    var activeSub = null;

    var mappedSubs = [];
    for (var si = 0; si < subTracks.length; si++) {
      var s = subTracks[si];
      var sel = activeSubId !== null && s.id === activeSubId;
      if (sel) activeSub = s;
      mappedSubs.push({
        id: String(s.id),
        label: s.label || "Subtitles",
        lang: s.lang || "",
        lang_name: s.label || "",
        detail: s.detail || (s.origin === "embedded" ? "Embedded MKV" : (s.origin === "local" ? "Local" : "Online")),
        format: "vtt",
        selected: sel,
        external: s.origin !== "embedded"
      });
    }

    var payload = {
      audio_label: activeAudio ? activeAudio.label : "Default Audio",
      subtitle_label: activeSub ? activeSub.label : "Off",
      text_disabled: activeSubId === null,
      preferred_lang_label: langLabelForCode(this.preferredSubLang),
      external_status: this.externalStatus,
      external_message: this.externalMessage || "",
      sync_timing: {
        available: !!this.syncAvailable,
        original: !!(this.captions && this.captions.useOriginalTiming)
      },
      subtitle_tracks: mappedSubs,
      audio_tracks: audioTracks
    };
    this.core.feed(this.core.abi.FeedKind.playback_tracks, JSON.stringify(payload), 0);
  };

  StarfishPlayer.prototype.selectSubtitle = function (trackId) {
    var self = this;
    var gen = this.sessionGen;
    if (!this.captions) return;
    var cur = this.video ? (this.video.currentTime || 0) : 0;
    this.captions.selectTrack(trackId, cur, true).then(function () {
      if (gen !== self.sessionGen || !self.active) return;
      self._checkSubtitleSync(gen, self._activeSyncId());
      self._pushTracksToCore();
    });
    this._checkSubtitleSync(this.sessionGen, this._activeSyncId());
    this._pushTracksToCore();
  };

  StarfishPlayer.prototype.selectAudio = function (trackId) {
    var idx = parseInt(String(trackId), 10);
    if (!isFinite(idx) || idx < 0) return;
    var list = this.video && this.video.audioTracks ? this.video.audioTracks : null;
    if (list && idx < list.length) {
      for (var i = 0; i < list.length; i++) {
        list[i].enabled = (i === idx);
      }
      if (this.playbackId && this.captions && !this.captions.userPinned) {
        this._loadDirectTracks(this.sessionGen, this.video.currentTime || 0, idx, false);
      } else {
        this._pushTracksToCore();
      }
    }
  };

  StarfishPlayer.prototype.play = function () {
    if (!this.active || !this.video) return;
    if (this.video.paused) {
      var p = this.video.play();
      if (p && p.catch) p.catch(function () {});
    }
    this._syncCoreClock();
  };

  StarfishPlayer.prototype.pause = function () {
    if (!this.active || !this.video) return;
    if (!this.video.paused) this.video.pause();
    this._syncCoreClock();
  };

  StarfishPlayer.prototype.togglePause = function () {
    if (!this.active || !this.video) return;
    if (this.video.paused) this.play();
    else this.pause();
  };

  StarfishPlayer.prototype.seekTo = function (secs) {
    if (!this.active || !this.video) return;
    var dur = isFinite(this.video.duration) ? this.video.duration : 0;
    var target = Math.max(0, dur > 0 ? Math.min(secs, dur - 0.5) : secs);
    try {
      this.video.currentTime = target;
    } catch (_) {}
    this._lastTickPos = target;
    this._syncCoreClock();
    if (this.captions) {
      this.captions.renderAt(target);
      this.captions.poke(target, true);
    }
  };

  StarfishPlayer.prototype.getTelemetry = function () {
    var v = this.video;
    if (!v) return null;
    var q = typeof v.getVideoPlaybackQuality === "function" ? v.getVideoPlaybackQuality() : null;
    return {
      width: v.videoWidth || 0,
      height: v.videoHeight || 0,
      dropped_frames: q ? (q.droppedVideoFrames || 0) : 0
    };
  };

  StarfishPlayer.prototype._reportProgress = function (stopped, force, keepalive) {
    if (!this.mediaId || !this.video) return;
    var pos = isFinite(this.video.currentTime) ? this.video.currentTime : 0;
    var dur = isFinite(this.video.duration) && this.video.duration > 0 ? this.video.duration : null;
    // Never clobber an existing bookmark with 0s on error or immediate exit
    if (!force && pos < 5.0) return;
    // Start Fresh 120s bookmark protection
    if (!force && this._protectBookmarkUntil && Date.now() < this._protectBookmarkUntil && pos < BOOKMARK_PROTECT_SECS) {
      return;
    }
    var pct = dur ? Math.min(100, (pos / dur) * 100) : (force ? 100 : 0);
    var watchedThreshold = this.kind === "anime" ? 88 : 90;
    this._eventSeq += 1;
    this.brain.postProgress({
      media_id: this.mediaId,
      kind: this.kind,
      title: this.title,
      season: this.season,
      episode: this.episode,
      position_secs: pos,
      duration_secs: dur,
      percent: pct,
      watched: force ? true : (pct >= watchedThreshold),
      last_played: new Date().toISOString(),
      event_seq: this._eventSeq,
      playback_id: this.playbackId || undefined,
      playback_stopped: !!stopped,
      lease_id: this.leaseId || undefined
    }, !!keepalive, this.viewer);
  };

  StarfishPlayer.prototype.stop = function (alreadyReported, keepOverlay, keepalive) {
    this.sessionGen += 1;
    if (this._progressTimer) {
      clearInterval(this._progressTimer);
      this._progressTimer = null;
    }
    if (this._tracksAbort) {
      try { this._tracksAbort.abort(); } catch (_) {}
      this._tracksAbort = null;
    }
    var lease = this.leaseId;
    if (this.active && !alreadyReported) {
      this._reportProgress(true, false, !!keepalive);
    }
    this.leaseId = null;
    this.active = false;
    this.buffering = false;
    this.manifest = null;

    if (lease) {
      this.brain.releaseStream(lease, !!keepalive, this.viewer);
    }
    if (this.captions) this.captions.resetForPlayback();
    if (this.video) {
      try {
        this.video.pause();
        this.video.removeAttribute("src");
        this.video.load();
      } catch (_) {}
    }
    if (!keepOverlay) {
      if (this.core) {
        this.core.setPlaybackClock(false, false, 0, 0);
      }
      this.onStateChange({ active: false, paused: false, buffering: false });
    }
  };

  if (typeof module !== "undefined" && module.exports) {
    module.exports = { StarfishPlayer: StarfishPlayer };
  } else {
    root.VelvetStarfishPlayer = StarfishPlayer;
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
