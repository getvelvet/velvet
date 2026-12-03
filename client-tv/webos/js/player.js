// Velvet Starfish <video> Player Adapter for LG webOS (Path A2).
// Direct-plays 4K 10-bit HEVC/AV1/VP9 HDR10 + AC-3/E-AC-3 MKV with zero transcode,
// drives Brain's direct-play embedded MKV + external subtitle endpoints, feeds
// playback clock & tracks into the Wasm Zig core, and releases exact debrid leases.
(function (root) {
  "use strict";

  function StarfishPlayer(opts) {
    this.video = opts.video;
    this.brain = opts.brain;
    this.core = opts.core;
    this.captions = opts.captions;
    this.onStateChange = opts.onStateChange || function () {};

    this.active = false;
    this.sessionGen = 0;
    this.playbackId = "";
    this.leaseId = null;
    this.mediaId = "";
    this.season = null;
    this.episode = null;
    this.title = "";
    this.badge = "";
    this.manifest = null;
    this._tracksAbort = null;
    this._progressTimer = null;

    this._bindVideoEvents();
  }

  StarfishPlayer.prototype._bindVideoEvents = function () {
    var self = this;
    var v = this.video;
    if (!v) return;

    v.addEventListener("loadedmetadata", function () {
      if (!self.active) return;
      self._syncCoreClock();
      self._pushTracksToCore();
    });

    v.addEventListener("timeupdate", function () {
      if (!self.active) return;
      var t = v.currentTime || 0;
      self._syncCoreClock();
      if (self.captions) {
        self.captions.renderAt(t);
        self.captions.poke(t, false);
      }
    });

    v.addEventListener("seeked", function () {
      if (!self.active) return;
      var t = v.currentTime || 0;
      self._syncCoreClock();
      if (self.captions) {
        self.captions.renderAt(t);
        self.captions.poke(t, true);
      }
    });

    v.addEventListener("play", function () {
      if (!self.active) return;
      self._syncCoreClock();
    });

    v.addEventListener("pause", function () {
      if (!self.active) return;
      self._syncCoreClock();
      self._reportProgress(false);
    });

    v.addEventListener("ended", function () {
      if (!self.active) return;
      self._reportProgress(true);
      self.stop(true);
    });

    v.addEventListener("error", function () {
      if (!self.active) return;
      self.onStateChange({ error: "Playback could not start on this TV" });
      self.stop(false);
    });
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

    if (this.active) this.stop(false);

    this.sessionGen += 1;
    var gen = this.sessionGen;
    this.active = true;
    this.playbackId = String(opts.playbackId || "");
    this.leaseId = opts.leaseId || null;
    this.mediaId = String(opts.mediaId || "");
    this.season = opts.season != null ? opts.season : null;
    this.episode = opts.episode != null ? opts.episode : null;
    this.title = String(opts.title || "");
    this.badge = String(opts.badge || "");
    this.manifest = null;

    if (this.captions) this.captions.resetForPlayback();
    if (this.core) {
      this.core.setPlaybackMeta(this.title, this.badge);
      this.core.setPlaybackClock(true, false, opts.startSecs || 0, 0);
    }
    this.onStateChange({ active: true });

    var v = this.video;
    v.src = url;
    v.load();
    if (opts.startSecs && opts.startSecs > 1) {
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
      if (self.active && !self.video.paused) self._reportProgress(false);
    }, 15000);

    if (this.playbackId) {
      this._loadDirectTracks(gen, opts.startSecs || 0);
    }

    return Promise.resolve();
  };

  StarfishPlayer.prototype._loadDirectTracks = function (gen, startSecs, audioIndex) {
    var self = this;
    if (this._tracksAbort) {
      try { this._tracksAbort.abort(); } catch (_) {}
    }
    var ctrl = typeof AbortController !== "undefined" ? new AbortController() : null;
    this._tracksAbort = ctrl;

    this.brain
      .getDirectTracks(this.playbackId, {
        externals: false,
        start: startSecs,
        audioIndex: audioIndex,
        signal: ctrl ? ctrl.signal : undefined
      })
      .then(function (manifest) {
        if (gen !== self.sessionGen || !self.active) return;
        self.manifest = manifest;
        if (self.captions) {
          self.captions.applyManifest(manifest, self.video.currentTime || startSecs);
        }
        self._pushTracksToCore();

        if (manifest && manifest.externals_pending) {
          return self.brain
            .getDirectTracks(self.playbackId, {
              externals: true,
              start: self.video.currentTime || startSecs,
              audioIndex: audioIndex,
              signal: ctrl ? ctrl.signal : undefined
            })
            .then(function (full) {
              if (gen !== self.sessionGen || !self.active) return;
              self.manifest = full;
              if (self.captions) {
                self.captions.applyManifest(full, self.video.currentTime || startSecs);
              }
              self._pushTracksToCore();
            })
            .catch(function () {});
        }
      })
      .catch(function () {});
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
    var activeAudio = audioTracks.find(function (t) { return t.selected; }) || audioTracks[0];
    var subTracks = (this.manifest && Array.isArray(this.manifest.subtitles)) ? this.manifest.subtitles : [];
    var activeSubId = this.captions ? this.captions.activeTrackId : null;
    var activeSub = null;

    var mappedSubs = subTracks.map(function (s) {
      var sel = activeSubId !== null && s.id === activeSubId;
      if (sel) activeSub = s;
      return {
        id: String(s.id),
        label: s.label || "Subtitles",
        lang: s.lang || "",
        lang_name: s.label || "",
        detail: s.detail || (s.origin === "embedded" ? "Embedded MKV" : (s.origin === "local" ? "Local" : "Online")),
        format: "vtt",
        selected: sel,
        external: s.origin !== "embedded"
      };
    });

    var payload = {
      audio_label: activeAudio ? activeAudio.label : "Default Audio",
      subtitle_label: activeSub ? activeSub.label : "Off",
      text_disabled: activeSubId === null,
      preferred_lang_label: "English",
      external_status: (this.manifest && this.manifest.externals_pending) ? "loading" : "done",
      external_message: "",
      subtitle_tracks: mappedSubs,
      audio_tracks: audioTracks
    };
    this.core.feed(this.core.abi.FeedKind.playback_tracks, JSON.stringify(payload), 0);
  };

  StarfishPlayer.prototype.selectSubtitle = function (trackId) {
    var self = this;
    if (!this.captions) return;
    var cur = this.video ? (this.video.currentTime || 0) : 0;
    this.captions.selectTrack(trackId, cur, true).then(function () {
      self._pushTracksToCore();
    });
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
        this._loadDirectTracks(this.sessionGen, this.video.currentTime || 0, idx);
      } else {
        this._pushTracksToCore();
      }
    }
  };

  StarfishPlayer.prototype.togglePause = function () {
    if (!this.active || !this.video) return;
    if (this.video.paused) {
      var p = this.video.play();
      if (p && p.catch) p.catch(function () {});
    } else {
      this.video.pause();
    }
    this._syncCoreClock();
  };

  StarfishPlayer.prototype.seekTo = function (secs) {
    if (!this.active || !this.video) return;
    var dur = isFinite(this.video.duration) ? this.video.duration : 0;
    var target = Math.max(0, dur > 0 ? Math.min(secs, dur - 0.5) : secs);
    try {
      this.video.currentTime = target;
    } catch (_) {}
    this._syncCoreClock();
    if (this.captions) {
      this.captions.renderAt(target);
      this.captions.poke(target, true);
    }
  };

  StarfishPlayer.prototype._reportProgress = function (stopped) {
    if (!this.mediaId || !this.video) return;
    var pos = isFinite(this.video.currentTime) ? this.video.currentTime : 0;
    var dur = isFinite(this.video.duration) && this.video.duration > 0 ? this.video.duration : null;
    var pct = dur ? Math.min(100, (pos / dur) * 100) : 0;
    this.brain.postProgress({
      media_id: this.mediaId,
      season: this.season,
      episode: this.episode,
      position_secs: pos,
      duration_secs: dur,
      percent: pct,
      watched: pct >= 92,
      playback_id: this.playbackId || undefined,
      playback_stopped: !!stopped,
      lease_id: this.leaseId || undefined
    });
  };

  StarfishPlayer.prototype.stop = function (alreadyReported) {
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
      this._reportProgress(true);
    }
    this.leaseId = null;
    this.active = false;
    this.manifest = null;

    if (lease) {
      this.brain.releaseStream(lease);
    }
    if (this.captions) this.captions.resetForPlayback();
    if (this.video) {
      try {
        this.video.pause();
        this.video.removeAttribute("src");
        this.video.load();
      } catch (_) {}
    }
    if (this.core) {
      this.core.setPlaybackClock(false, false, 0, 0);
    }
    this.onStateChange({ active: false });
  };

  root.VelvetStarfishPlayer = StarfishPlayer;
})(typeof globalThis !== "undefined" ? globalThis : this);
