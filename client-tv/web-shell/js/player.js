// Velvet player for web TVs (Path A2, strict ES5). `video` is Starfish's own <video> on webOS and
// client-tv/tizen/js/avplay-video.js, which wears the same surface, on Tizen.
// Direct-plays 4K 10-bit HEVC/AV1/VP9 HDR10 + AC-3/E-AC-3 MKV with zero transcode,
// drives Brain's direct-play embedded MKV + external subtitle endpoints, reports
// video geometry + VideoFitMemory, PlaybackOutcomePolicy, fenced progress with
// 120s Start Fresh bookmark protection, buffering state, and multi-source fallback.
(function (root) {
  "use strict";

  var VIDEO_FIT_KEY = "velvet_video_fit_v1";
  // The Brain marks an episode watched by percent alone, so an earlier part stays below that.
  var EARLIER_PART_MAX_PERCENT = 85;
  // An earlier part's bookmark never sits on its very end, where nothing is left to play.
  var EARLIER_PART_TAIL_SECS = 5;
  var BOOKMARK_PROTECT_SECS = 120;
  var DROP_STARTUP_GRACE_MS = 5000;
  var DROP_SETTLE_GRACE_MS = 5000;
  var DROP_MIN_STEADY_MS = 30000;
  var DROP_MAX_TICK_DELTA_MS = 5000;

  function readDroppedFrames(video) {
    if (!video || typeof video.getVideoPlaybackQuality !== "function") return null;
    try {
      var q = video.getVideoPlaybackQuality();
      if (!q || typeof q.droppedVideoFrames !== "number") return null;
      if (!isFinite(q.droppedVideoFrames) || q.droppedVideoFrames < 0) return null;
      return q.droppedVideoFrames;
    } catch (_) {
      return null;
    }
  }

  function SteadyDropRateTracker(opts) {
    opts = opts || {};
    this.startupGraceMs = typeof opts.startupGraceMs === "number" ? opts.startupGraceMs : DROP_STARTUP_GRACE_MS;
    this.settleGraceMs = typeof opts.settleGraceMs === "number" ? opts.settleGraceMs : DROP_SETTLE_GRACE_MS;
    this.minSteadyMs = typeof opts.minSteadyMs === "number" ? opts.minSteadyMs : DROP_MIN_STEADY_MS;
    this.maxTickDeltaMs = typeof opts.maxTickDeltaMs === "number" ? opts.maxTickDeltaMs : DROP_MAX_TICK_DELTA_MS;
    this.reset();
  }

  SteadyDropRateTracker.prototype.reset = function () {
    this._firstFrameAtMs = null;
    this._settleUntilMs = 0;
    this._seeking = false;
    this._needsResumeSettle = false;
    this._wasSteadyPlaying = false;
    this._lastSampleNowMs = null;
    this._lastDrops = null;
    this.steadyPlayingMs = 0;
    this.steadyDroppedFrames = 0;
  };

  SteadyDropRateTracker.prototype._extendSettle = function (untilMs) {
    if (untilMs > this._settleUntilMs) this._settleUntilMs = untilMs;
  };

  SteadyDropRateTracker.prototype._snap = function (drops) {
    if (drops !== null) this._lastDrops = drops;
  };

  SteadyDropRateTracker.prototype.onFirstFrame = function (nowMs, drops) {
    if (this._firstFrameAtMs === null) {
      this._firstFrameAtMs = nowMs;
      this._extendSettle(nowMs + this.startupGraceMs);
      this._wasSteadyPlaying = false;
      this._lastSampleNowMs = null;
    }
    this._snap(drops);
  };

  SteadyDropRateTracker.prototype.onSeekStart = function (nowMs, drops) {
    this._seeking = true;
    this._wasSteadyPlaying = false;
    this._lastSampleNowMs = null;
    this._extendSettle(nowMs + this.settleGraceMs);
    this._snap(drops);
  };

  SteadyDropRateTracker.prototype.onSeekSettled = function (nowMs, drops, isPlaying) {
    this._seeking = false;
    this._needsResumeSettle = !isPlaying;
    this._wasSteadyPlaying = false;
    this._lastSampleNowMs = null;
    this._extendSettle(nowMs + this.settleGraceMs);
    this._snap(drops);
  };

  SteadyDropRateTracker.prototype.onDiscontinuity = function (nowMs, drops) {
    this._wasSteadyPlaying = false;
    this._lastSampleNowMs = null;
    this._extendSettle(nowMs + this.settleGraceMs);
    this._snap(drops);
  };

  SteadyDropRateTracker.prototype.sample = function (nowMs, playing, drops) {
    if (typeof nowMs !== "number" || !isFinite(nowMs)) return;
    if (drops !== null && (typeof drops !== "number" || !isFinite(drops) || drops < 0)) {
      drops = null;
    }
    if (!playing || this._seeking) {
      if (this._firstFrameAtMs !== null) this._needsResumeSettle = true;
      this._wasSteadyPlaying = false;
      this._lastSampleNowMs = null;
      this._snap(drops);
      return;
    }
    if (this._firstFrameAtMs === null) {
      this._firstFrameAtMs = nowMs;
      this._extendSettle(nowMs + this.startupGraceMs);
    }
    if (this._needsResumeSettle) {
      this._needsResumeSettle = false;
      this._extendSettle(nowMs + this.settleGraceMs);
    }
    if (nowMs < this._settleUntilMs || drops === null) {
      this._wasSteadyPlaying = false;
      this._lastSampleNowMs = null;
      this._snap(drops);
      return;
    }
    if (!this._wasSteadyPlaying) {
      this._wasSteadyPlaying = true;
      this._lastSampleNowMs = nowMs;
      this._lastDrops = drops;
      return;
    }
    var deltaMs = nowMs - this._lastSampleNowMs;
    if (deltaMs < 0) deltaMs = 0;
    if (deltaMs > this.maxTickDeltaMs) deltaMs = this.maxTickDeltaMs;
    this.steadyPlayingMs += deltaMs;
    this._lastSampleNowMs = nowMs;
    if (this._lastDrops !== null && drops >= this._lastDrops) {
      this.steadyDroppedFrames += (drops - this._lastDrops);
    }
    this._lastDrops = drops;
  };

  SteadyDropRateTracker.prototype.dropsPerMinute = function () {
    if (this.steadyPlayingMs < this.minSteadyMs) return null;
    var rate = (this.steadyDroppedFrames * 60000) / this.steadyPlayingMs;
    if (!isFinite(rate) || rate < 0) return null;
    var rounded = Math.round(rate * 100) / 100;
    return rounded === 0 ? 0 : rounded;
  };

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
      default: return code && code !== "device_default" ? code.toUpperCase() : "Device default";
    }
  }

  // Starfish can expose BCP 47 tags or Matroska three-letter codes for the
  // same track. Do not guess a language from track order or from the title.
  var ISO_LANG = {
    eng: "en", jpn: "ja", spa: "es", fre: "fr", fra: "fr", deu: "de", ger: "de",
    chi: "zh", zho: "zh", por: "pt", ita: "it", kor: "ko", rus: "ru", ara: "ar",
    dut: "nl", nld: "nl", pol: "pl", tur: "tr", vie: "vi", tha: "th", heb: "he",
    gre: "el", ell: "el", swe: "sv", nor: "no", dan: "da", fin: "fi", ces: "cs",
    cze: "cs", ron: "ro", rum: "ro", hun: "hu", ukr: "uk", ind: "id", hin: "hi",
    slk: "sk", slo: "sk", bul: "bg", hrv: "hr", srp: "sr", yue: "yue"
  };
  function language(tag) {
    var code = typeof tag === "string" && tag.trim().toLowerCase().split(/[-_]/)[0];
    return /^[a-z]{2}$/.test(code) ? code : (/^[a-z]{3}$/.test(code) && ISO_LANG[code] || "");
  }

  function liveAudio(video) {
    try { return video && video.audioTracks; } catch (_) { return null; }
  }

  // Only borrow missing labels from Brain when both lists describe the same
  // tracks in the same order. A TV can hide codecs it cannot decode.
  function alignedAudio(list, manifest) {
    var audio = manifest && manifest.audio_tracks;
    if (!Array.isArray(audio) || !list || list.length !== audio.length) return [];
    for (var i = 0; i < list.length; i++) {
      var track = audio[i];
      if (!track || !list[i] || (track.index != null && track.index !== i)) return [];
      var live = language(list[i].language);
      if (live && language(track.lang) && live !== language(track.lang)) return [];
    }
    return audio;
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
    // Still showing playback, with the failed source gone and its replacement on the way.
    this.detached = false;
    // Detached because one part of a split episode is over and the next one is opening.
    this.betweenParts = false;
    this.buffering = false;
    this.sessionGen = 0;
    this._ownershipGen = 0;
    this.yielded = false;
    // What the viewer last asked for. The element says "paused" for other reasons too.
    this.playWhenReady = false;
    // Set while a source that stopped advancing is held without its loader: where it was.
    this.stalled = null;
    this.viewer = null;
    this.playbackId = "";
    // The Brain's newer lease for this same source, when a recovery got one it could not attach.
    this.unstartedId = "";
    this.leaseId = null;
    this.streamId = "";
    // Set while the file is one part of a split episode: { next: candidate id of the next one }.
    this.part = null;
    this._partBookmarks = {};
    this.mediaId = "";
    this.kind = "movie";
    this.season = null;
    this.episode = null;
    // The work a special belongs to, when the play named it.
    this.workId = 0;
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
    this._trackSeq = 0;
    this._progressTimer = null;
    this._eventSeq = 0;
    this._startMs = 0;
    this._firstFrameMs = 0;
    this._sustainedSecs = 0;
    this._lastTickPos = 0;
    this._outcomeSent = false;
    this._protectBookmarkUntil = 0;
    this._now = typeof opts.now === "function" ? opts.now : function () { return Date.now(); };
    this._dropTracker = new SteadyDropRateTracker();

    this._bindVideoEvents();
  }

  // Events count only while a source is attached. Detached or stalled, the element is empty and
  // its pause, error and clock say nothing about the title on screen.
  StarfishPlayer.prototype._live = function () {
    return this.active && !this.detached && !this.stalled;
  };

  StarfishPlayer.prototype._bindVideoEvents = function () {
    var self = this;
    var v = this.video;
    if (!v) return;

    v.addEventListener("loadedmetadata", function () {
      if (!self._live()) return;
      self._metadataReady = true;
      self._applyPreferredAudio();
      self._syncCoreClock();
      self._reportVideoGeometry();
      self._pushTracksToCore();
    });

    v.addEventListener("playing", function () {
      if (!self._live()) return;
      if (self.yielded) return self.pause();
      self._metadataReady = true;
      self._applyPreferredAudio();
      self._reportVideoGeometry();
      var nowMs = self._now();
      if (!self._firstFrameMs) {
        self._firstFrameMs = Math.max(1, nowMs - self._startMs);
      }
      if (self.buffering) {
        self.buffering = false;
        self.onStateChange({ buffering: false });
      }
      var drops = readDroppedFrames(v);
      if (!v.seeking && self._dropTracker._seeking) {
        self._dropTracker.onSeekSettled(nowMs, drops, !v.paused && !self.buffering);
      }
      self._dropTracker.onFirstFrame(nowMs, drops);
      self._dropTracker.sample(nowMs, !v.paused && !v.seeking && !self.buffering, drops);
      self._syncCoreClock();
    });

    var list = liveAudio(v);
    if (list && typeof list.addEventListener === "function") {
      list.addEventListener("addtrack", function () {
        if (self._live() && self._metadataReady) {
          self._applyPreferredAudio();
          self._pushTracksToCore();
        }
      });
    }

    v.addEventListener("canplay", function () {
      if (!self._live()) return;
      if (self.buffering) {
        self.buffering = false;
        self.onStateChange({ buffering: false });
      }
    });

    v.addEventListener("waiting", function () {
      if (!self._live()) return;
      self._dropTracker.sample(self._now(), false, readDroppedFrames(v));
      if (!self.buffering) {
        self.buffering = true;
        self.onStateChange({ buffering: true });
      }
    });

    v.addEventListener("seeking", function () {
      if (!self._live()) return;
      self._dropTracker.onSeekStart(self._now(), readDroppedFrames(v));
    });

    v.addEventListener("resize", function () {
      if (!self._live()) return;
      self._reportVideoGeometry();
    });

    v.addEventListener("stalled", function () {
      // webOS Starfish fires `stalled` even while buffered video continues advancing;
      // never flip `buffering` or trigger an outage notice from `stalled` alone.
    });

    v.addEventListener("timeupdate", function () {
      if (!self._live()) return;
      var t = isFinite(v.currentTime) ? v.currentTime : 0;
      var dur = isFinite(v.duration) && v.duration > 0 ? v.duration : 0;
      if (t > 0 && !v.seeking) self.lastGoodPos = t;
      var delta = t - self._lastTickPos;
      self._samplePlaybackTime(t);
      var activePlaying = !v.paused && !v.seeking && !self.buffering;
      var nowMs = self._now();
      var drops = readDroppedFrames(v);
      if (!activePlaying) {
        self._dropTracker.sample(nowMs, false, drops);
      } else if (delta < 0 || delta > 5) {
        self._dropTracker.onDiscontinuity(nowMs, drops);
      } else if (delta > 0) {
        self._dropTracker.sample(nowMs, true, drops);
      }
      if (activePlaying) self._maybeReportOkOutcome(dur);
      self._syncCoreClock();
      if (self.captions) {
        self.captions.renderAt(t);
        self.captions.poke(t, false);
      }
    });

    v.addEventListener("seeked", function () {
      if (!self._live()) return;
      var t = isFinite(v.currentTime) ? v.currentTime : 0;
      self._lastTickPos = t;
      self._dropTracker.onSeekSettled(self._now(), readDroppedFrames(v), !v.paused && !self.buffering);
      self._syncCoreClock();
      if (self.captions) {
        self.captions.renderAt(t);
        self.captions.poke(t, true);
      }
    });

    v.addEventListener("play", function () {
      if (!self._live()) return;
      self.playWhenReady = true;
      self._syncCoreClock();
      self.onStateChange({ paused: false });
    });

    v.addEventListener("pause", function () {
      if (!self._live()) return;
      // Late from the source before this one, an error or the end, it is nobody's wish.
      if (v.paused && !v.error && !v.ended) self.playWhenReady = false;
      self._dropTracker.sample(self._now(), false, readDroppedFrames(v));
      self._syncCoreClock();
      self.onStateChange({ paused: true });
      // AVPlay sends pause at the final position just before ended.
      if (!v.ended) self._reportProgress(false, false);
    });

    v.addEventListener("ended", function () {
      if (!self._live() || self.yielded) return;
      if (!self._hasVideoFrame()) return self.stop(false);
      // The end of an earlier part is not the end of the episode.
      var receipt = self._reportProgress(true, !(self.part && self.part.next));
      if (typeof self.onEnded === "function" && self.onEnded(receipt)) {
        // Caller kept playback/post-episode slate alive.
        return;
      }
      self.stop(true);
    });

    v.addEventListener("error", function () {
      if (!self._live() || self.yielded) return;
      var errCode = (v.error && v.error.code) || 0;
      var rawPos = isFinite(v.currentTime) ? v.currentTime : 0;
      var pos = rawPos > 0 ? rawPos : (self.lastGoodPos || 0);
      var bufferedAhead = 0;
      try {
        if (v.buffered && v.buffered.length) {
          for (var bi = 0; bi < v.buffered.length; bi++) {
            var bStart = v.buffered.start(bi);
            var bEnd = v.buffered.end(bi);
            if (pos >= bStart - 0.5 && pos <= bEnd) {
              bufferedAhead = Math.max(0, bEnd - pos);
              break;
            }
          }
        }
      } catch (_) {}
      // Let the shell classify TV/Brain/WAN/Source before reporting outcomes or
      // consuming fallback candidates. Never mislabel code 4 (ambiguous load/network)
      // as a fatal decoder_error before connectivity diagnosis.
      var legacyOutcome = errCode === 3 ? "decoder_error" : (errCode === 2 ? "network_error" : null);
      if (typeof self.onPlaybackError === "function" && self.onPlaybackError({
        code: errCode,
        expired: !!(v.error && v.error.expired),
        outcome: legacyOutcome,
        pos: pos,
        bufferedAhead: bufferedAhead,
        streamRoute: self.streamRoute || "unknown",
        playbackId: self.playbackId || ""
      })) {
        return;
      }
      if (legacyOutcome) self._sendOutcome(legacyOutcome);
      self.onStateChange({ error: "Playback could not start on this TV" });
      self.stop(false);
    });
  };

  // A Stop or Pause can fall between timeupdate events. Move the
  // baseline on every sample so a final tick can only be counted once.
  StarfishPlayer.prototype._samplePlaybackTime = function (position) {
    var v = this.video;
    var delta = position - this._lastTickPos;
    this._lastTickPos = position;
    if (this.active && !v.paused && !v.seeking && !this.buffering && delta > 0 && delta <= 5) {
      this._sustainedSecs += delta;
    }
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
    if (result === "ok") {
      var dropsPerMin = this._dropTracker.dropsPerMinute();
      if (dropsPerMin !== null && isFinite(dropsPerMin) && dropsPerMin >= 0) {
        payload.drops_per_min = dropsPerMin;
      }
    }
    if (this.season != null) payload.season = this.season;
    if (this.episode != null) payload.episode = this.episode;
    this.brain.postPlaybackOutcome(payload, this.viewer);
  };

  StarfishPlayer.prototype._reportVideoGeometry = function () {
    if (!this.video) return;
    var w = this.video.videoWidth || 0;
    var h = this.video.videoHeight || 0;
    var nextGeo = w + "x" + h;
    if (w <= 0 || h <= 0 || this._geometry === nextGeo) return;
    var changedMidPlayback = !!this._geometry;
    this._geometry = nextGeo;
    if (changedMidPlayback) {
      this._dropTracker.onDiscontinuity(this._now(), readDroppedFrames(this.video));
    }
    if (!this.core) return;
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
    if (!this.core || !this.video || this.detached || this.stalled) return;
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
    this.yielded = false;
    this.playheadEpoch = 0;
    this.viewer = opts.viewer || (this.brain && this.brain.viewer);
    this.languages = opts.languages || {};
    this._metadataReady = false;
    this._geometry = "";
    this._audioChosen = false;
    this._audioIndex = undefined;
    this.active = true;
    this.playWhenReady = true;
    this.buffering = true;
    this.playbackId = String(opts.playbackId || "");
    this.unstartedId = "";
    this.streamRoute = String(opts.streamRoute || "unknown");
    this.lastGoodPos = opts.startSecs > 0 ? opts.startSecs : 0;
    this.leaseId = opts.leaseId || null;
    this.streamId = String(opts.streamId || "");
    this.part = opts.part || null;
    this.mediaId = String(opts.mediaId || "");
    this.kind = String(opts.kind || "movie");
    this.season = opts.season != null ? opts.season : null;
    this.episode = opts.episode != null ? opts.episode : null;
    this.workId = opts.workId > 0 ? opts.workId : 0;
    this.title = String(opts.title || "");
    this.badge = String(opts.badge || "");
    this.manifest = null;
    this.syncAvailable = false;
    this._checkedSyncId = "";
    this.externalStatus = "idle";
    this.externalMessage = "";
    this._startMs = this._now();
    this._firstFrameMs = 0;
    this._sustainedSecs = 0;
    this._lastTickPos = opts.startSecs || 0;
    this._outcomeSent = false;
    this._protectBookmarkUntil = opts.protectBookmark ? (this._now() + BOOKMARK_PROTECT_SECS * 1000) : 0;
    this._dropTracker.reset();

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
      if (gen === self.sessionGen && self.active &&
          (!self.video.paused || (self.viewer && self.viewer.id === "guest"))) self._reportProgress(false, false);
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
    if (id === this._checkedSyncId) return;
    this._checkedSyncId = id;
    this.syncAvailable = false;
    var seq = this._syncSeq = (this._syncSeq || 0) + 1;
    if (!id || !this.brain || !this.brain.getSubtitleSync) return;
    function live() {
      return gen === self.sessionGen && self.active && seq === self._syncSeq && self._activeSyncId() === id;
    }
    function poll(left) {
      if (!live()) return;
      self.brain.getSubtitleSync(id).then(function (info) {
        if (!live() || !info) return;
        if (info.state === "pending" && left > 1) {
          // A busy Brain keeps the question open, so ask on, but rarely.
          setTimeout(function () { poll(left - 1); }, left > 18 ? 1000 : 10000);
          return;
        }
        var caps = self.captions;
        var cur = self.video.currentTime || 0;
        if (!caps.userPinned && info.auto_subtitle != null && String(caps.activeTrackId) !== String(info.auto_subtitle) &&
            caps.tracks.some(function (track) { return track.id === Number(info.auto_subtitle); })) {
          self.manifest.auto_subtitle = Number(info.auto_subtitle);
          caps.applyManifest(self.manifest, cur);
          self._checkSubtitleSync(gen, self._activeSyncId());
          self._pushTracksToCore();
          return;
        }
        if (info.state !== "timed" || !info.variant) return;
        caps.swapTiming(info.variant, caps.prefersOriginal(), cur).then(function (ok) {
          if (live() && ok) {
            self.syncAvailable = true;
            self._pushTracksToCore();
          }
        });
      }).catch(function () {});
    }
    poll(40);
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
    var seq = ++this._trackSeq;
    var subtitle = language(this.languages && this.languages.subtitle) || language(this.preferredSubLang) || undefined;
    if (audioIndex == null) audioIndex = this._audioIndex;
    if (this._tracksAbort) {
      try { this._tracksAbort.abort(); } catch (_) {}
    }
    var ctrl = typeof AbortController !== "undefined" ? new AbortController() : null;
    this._tracksAbort = ctrl;

    this.brain
      .getDirectTracks(this.playbackId, {
        viewer: this.viewer,
        externals: !!forceExternals,
        start: startSecs,
        audioIndex: audioIndex,
        preferredSubtitleLang: subtitle,
        signal: ctrl ? ctrl.signal : undefined
      })
      .then(function (manifest) {
        if (gen !== self.sessionGen || seq !== self._trackSeq || !self.active) return;
        self.manifest = manifest;
        self._applyPreferredAudio();
        if (seq !== self._trackSeq) return;
        // When the requested language was already enabled we could reuse
        // this first read. Only reconcile a conflicting Brain selection.
        if (audioIndex == null && self._audioIndex != null && manifest && manifest.audio_index != null &&
            manifest.audio_index !== self._audioIndex && self.captions) {
          self._loadDirectTracks(gen, self.video.currentTime || startSecs, self._audioIndex, forceExternals);
          return;
        }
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
              viewer: self.viewer,
              externals: true,
              start: self.video.currentTime || startSecs,
              audioIndex: audioIndex,
              preferredSubtitleLang: subtitle,
              signal: ctrl ? ctrl.signal : undefined
            })
            .then(function (full) {
              if (gen !== self.sessionGen || seq !== self._trackSeq || !self.active) return;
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
        if (gen !== self.sessionGen || seq !== self._trackSeq || !self.active) return;
        if (forceExternals) {
          self.externalStatus = "error";
          self.externalMessage = "Online search failed";
          self._pushTracksToCore();
        }
      });
  };

  StarfishPlayer.prototype._getStarfishAudioTracks = function () {
    var out = [];
    var list = liveAudio(this.video);
    var manifestAudio = (this.manifest && Array.isArray(this.manifest.audio_tracks))
      ? this.manifest.audio_tracks
      : [];
    if (list && list.length > 0) {
      manifestAudio = alignedAudio(list, this.manifest);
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
        detail: sel && this.syncAvailable ? (this.captions.useOriginalTiming ? "Original timing" : "Timed to this file") : s.detail || (s.origin === "embedded" ? "Embedded" : (s.origin === "local" ? "Local" : "Online")),
        format: "vtt",
        selected: sel,
        external: s.origin !== "embedded"
      });
    }

    var payload = {
      audio_label: activeAudio ? activeAudio.label : "Default Audio",
      subtitle_label: activeSub ? activeSub.label : "Off",
      text_disabled: activeSubId === null,
      preferred_lang_label: langLabelForCode(language(this.languages && this.languages.subtitle) || this.preferredSubLang),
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

  StarfishPlayer.prototype._applyPreferredAudio = function () {
    if (this._audioChosen || !this._metadataReady) return;
    var prefs = this.languages;
    var original = language(prefs.original);
    var target = language(prefs.audio);
    if (prefs.mode === "sub") target = original || target;
    else if (prefs.mode === "dub" || prefs.mode === "dual") target = target || language(prefs.subtitle) || "en";
    else target = target || original;
    var list = liveAudio(this.video);
    if (!target || !list || !list.length) return;
    var tracks = alignedAudio(list, this.manifest);
    var idx = -1;
    var best = 0;
    for (var i = 0; i < list.length; i++) {
      var track = list[i];
      var entry = tracks[i];
      // Samsung's list also names tracks the TV cannot decode, or has just refused to play.
      if (!track || track.decodable === false || track.refused) continue;
      var lang = language(track.language) || language(entry && entry.lang);
      var rank = lang === target ? 2 : (prefs.mode === "dual" && original && lang === original ? 1 : 0);
      if (!rank || rank < best) continue;
      if (/commentary|description/i.test([track.kind, track.label, entry && entry.label].join(" "))) continue;
      if (rank > best || track.enabled) idx = i;
      best = rank;
      if (rank === 2 && track.enabled) break;
    }
    if (idx >= 0) {
      this.selectAudio(idx);
      // A Dual source can qualify via its original and translated dialogue.
      // A late manifest may still identify the requested dub.
      if (best === 1) this._audioChosen = false;
    }
  };

  StarfishPlayer.prototype.selectAudio = function (trackId) {
    var idx = Number(trackId);
    var list = liveAudio(this.video);
    if (trackId == null || !Number.isSafeInteger(idx) || idx < 0 || !list || idx >= list.length) return;
    // A manual choice wins even if metadata or a caption response arrives
    // later. Enable first so a read-only implementation cannot mute playback.
    var before = [];
    try {
      for (var i = 0; i < list.length; i++) before.push(list[i].enabled);
      if (!before[idx]) list[idx].enabled = true;
      if (!list[idx].enabled) return;
      this._audioChosen = true;
      for (var j = 0; j < list.length; j++) {
        if (j !== idx && list[j].enabled) list[j].enabled = false;
      }
    } catch (_) {
      for (var k = 0; k < before.length; k++) {
        try { if (list[k].enabled !== before[k]) list[k].enabled = before[k]; } catch (ignored) {}
      }
      return;
    }
    var previous = this._audioIndex;
    this._audioIndex = idx;
    var refresh = previous != null ? previous !== idx :
      (this.manifest ? this.manifest.audio_index !== idx : !before[idx]);
    if (refresh && this._firstFrameMs > 0) {
      this._dropTracker.onDiscontinuity(this._now(), readDroppedFrames(this.video));
    }
    if (refresh && this.playbackId && this.captions) {
      // A pinned subtitle stays, but its timing was worked out for the other soundtrack.
      this._syncSeq = (this._syncSeq || 0) + 1;
      this._checkedSyncId = null;
      this.syncAvailable = false;
      this._loadDirectTracks(this.sessionGen, this.video.currentTime || 0, idx, false);
    }
    this._pushTracksToCore();
  };

  // Mark the session first. Some TVs fire pause synchronously, and the
  // relinquished playhead must never be written back on pause, Back or Stop.
  StarfishPlayer.prototype.setYielded = function (yielded) {
    this._ownershipGen++;
    this.yielded = yielded;
    if (yielded) {
      this.pause();
      this.onStateChange({ yielded: true });
    }
  };

  StarfishPlayer.prototype.play = function () {
    if (!this.active || !this.video || this.yielded) return;
    this.playWhenReady = true;
    if (!this._live()) return;
    if (this.video.paused) {
      var p = this.video.play();
      if (p && p.catch) p.catch(function () {});
    }
    this._syncCoreClock();
  };

  StarfishPlayer.prototype.pause = function () {
    if (!this.active || !this.video) return;
    this.playWhenReady = false;
    if (!this._live()) return;
    if (!this.video.paused) {
      this._samplePlaybackTime(this.video.currentTime);
      this.video.pause();
    }
    this._syncCoreClock();
  };

  StarfishPlayer.prototype.togglePause = function () {
    if (!this.active || !this.video) return;
    if (this._live() ? this.video.paused : !this.playWhenReady) this.play();
    else this.pause();
  };

  StarfishPlayer.prototype.seekTo = function (secs) {
    if (!this._live() || !this.video) return;
    var dur = isFinite(this.video.duration) ? this.video.duration : 0;
    var target = Math.max(0, dur > 0 ? Math.min(secs, dur - 0.5) : secs);
    try {
      this.video.currentTime = target;
    } catch (_) {}
    var seekDrops = readDroppedFrames(this.video);
    if (this.video.seeking) {
      this._dropTracker.onSeekStart(this._now(), seekDrops);
    } else {
      this._dropTracker.onSeekSettled(this._now(), seekDrops, !this.video.paused && !this.buffering);
    }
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

  StarfishPlayer.prototype.reportOutcome = function (result) {
    this._sendOutcome(result);
  };

  // Where the title is, also while its element is empty or failed.
  StarfishPlayer.prototype.position = function () {
    if (this.stalled) return this.stalled.pos;
    var pos = this.video && isFinite(this.video.currentTime) ? this.video.currentTime : 0;
    return pos > 0 ? pos : (this.lastGoodPos || 0);
  };

  StarfishPlayer.prototype._duration = function () {
    return isFinite(this.video.duration) && this.video.duration > 0 ? this.video.duration : null;
  };

  StarfishPlayer.prototype._hasVideoFrame = function () {
    // An audio-only element can fire playing. Require video dimensions for this source too.
    return this._firstFrameMs > 0 && !!this._geometry;
  };

  StarfishPlayer.prototype._reportProgress = function (stopped, force, keepalive) {
    if (!this.mediaId || !this.video || this.yielded || this.detached) return;
    var guest = this.viewer && this.viewer.id === "guest";
    if (!guest && !this._hasVideoFrame()) return;
    // A stalled source has nothing new to say until it stops.
    if (this.stalled && !stopped) return;
    var pos = this.position();
    var dur = this.stalled ? this.stalled.duration : this._duration();
    this._samplePlaybackTime(pos);
    // Never clobber an existing bookmark with 0s on error or immediate exit
    if (!guest && !force && pos < 5.0) return;
    // Start Fresh 120s bookmark protection
    if (!guest && !force && this._protectBookmarkUntil && Date.now() < this._protectBookmarkUntil && pos < BOOKMARK_PROTECT_SECS) {
      return;
    }
    var nextPart = this.part && this.part.next;
    if (nextPart && dur) pos = Math.min(pos, Math.max(0, dur - EARLIER_PART_TAIL_SECS));
    var pct = dur ? Math.min(nextPart ? EARLIER_PART_MAX_PERCENT : 100, (pos / dur) * 100) : (force ? 100 : 0);
    // Keep the episode above the Continue Watching cutoff (1%) as the next file starts.
    if (this.part && this.part.number > 1) pct = Math.max(2, pct);
    var watchedThreshold = this.kind === "anime" ? 88 : 90;
    var watched = !guest && (force || pct >= watchedThreshold);
    var bookmark = guest ? undefined : this._rememberPart(pos, watched);
    this._eventSeq += 1;
    var self = this;
    var session = this.sessionGen;
    var ownership = this._ownershipGen;
    var receipt = this.brain.postProgress({
      media_id: this.mediaId,
      kind: this.kind,
      title: this.title,
      season: this.season,
      episode: this.episode,
      position_secs: pos,
      part_bookmark: bookmark,
      duration_secs: dur,
      percent: guest ? 0 : pct,
      watched: watched,
      last_played: new Date().toISOString(),
      event_seq: this._eventSeq,
      playback_id: this.playbackId || undefined,
      playback_stopped: !!stopped,
      watched_secs: guest ? undefined : this._sustainedSecs,
      lease_id: this.leaseId || undefined
    }, !!keepalive, this.viewer);
    if (receipt && typeof receipt.then === "function") receipt.then(function (ack) {
      if (!self.active || self.sessionGen !== session || self._ownershipGen !== ownership) return;
      if (ack && ack.applied === false && ack.reason === "superseded") self.setYielded(true);
    });
    return receipt;
  };

  function partKey(viewer, mediaId, season, episode) {
    return [viewer && viewer.id, mediaId, season, episode].join("|");
  }

  // Keep the same file seek locally while the report is in flight or when playing on an older Brain.
  StarfishPlayer.prototype._rememberPart = function (pos, watched) {
    var key = partKey(this.viewer, this.mediaId, this.season, this.episode);
    delete this._partBookmarks[key];
    if (!this.part || watched) return;
    var done = this.video.ended && this.part.next;
    var saved = { at: pos, id: done || this.streamId, startSecs: done ? 0 : pos };
    this._partBookmarks[key] = saved;
    return { candidate_id: saved.id, start_secs: saved.startSecs };
  };

  // Where the saved position `at` really is: { id, startSecs }, or null when this TV did not save it.
  StarfishPlayer.prototype.partBookmark = function (viewer, mediaId, season, episode, at) {
    var saved = this._partBookmarks[partKey(viewer, mediaId, season, episode)];
    return saved && Math.abs(saved.at - at) < 1 ? saved : null;
  };

  // Orphans everything in flight for the current source.
  StarfishPlayer.prototype._endSession = function () {
    this.sessionGen += 1;
    if (this._progressTimer) {
      clearInterval(this._progressTimer);
      this._progressTimer = null;
    }
    if (this._tracksAbort) {
      try { this._tracksAbort.abort(); } catch (_) {}
      this._tracksAbort = null;
    }
  };

  StarfishPlayer.prototype._emptyVideo = function () {
    if (this.captions) this.captions.resetForPlayback();
    if (!this.video) return;
    try {
      this.video.pause();
      this.video.removeAttribute("src");
      this.video.load();
    } catch (_) {}
  };

  // Silences a source that is no longer advancing and drops its loader, so a late burst of data
  // can neither play behind the hold nor move its place. The play itself goes on: its lease,
  // place and playWhenReady stay until start() or stop().
  StarfishPlayer.prototype.holdStalled = function () {
    if (!this._live() || !this.video) return;
    this._dropTracker.sample(this._now(), false, null);
    this.stalled = { pos: this.position(), duration: this._duration() };
    this._emptyVideo();
  };

  // Drops a failed source and its lease but keeps playback on screen, ready for the previous
  // source. Nothing is reported for the failed one. Resolves once its lease is released, so a
  // provider that allows one stream at a time can take the next.
  StarfishPlayer.prototype.detachForRevert = function () {
    return this._detach();
  };

  // The same for a part that has played out and reported its end: while detached it reports
  // nothing more, and no key can start it again.
  StarfishPlayer.prototype.detachForNextPart = function () {
    this.betweenParts = true;
    return this._detach();
  };

  StarfishPlayer.prototype._detach = function () {
    this._endSession();
    this._dropTracker.reset();
    this.detached = true;
    this.stalled = null;
    this.buffering = false;
    var lease = this.leaseId;
    this.leaseId = null;
    this._emptyVideo();
    return Promise.resolve(lease ? this.brain.releaseStream(lease, false, this.viewer) : undefined);
  };

  StarfishPlayer.prototype.stop = function (alreadyReported, keepOverlay, keepalive) {
    this._endSession();
    var lease = this.leaseId;
    if (this.active && !alreadyReported) {
      this._reportProgress(true, false, !!keepalive);
    }
    this._dropTracker.reset();
    this.leaseId = null;
    this.active = false;
    this.detached = false;
    this.betweenParts = false;
    this.stalled = null;
    this.buffering = false;
    this.manifest = null;

    if (lease) {
      this.brain.releaseStream(lease, !!keepalive, this.viewer);
    }
    this._emptyVideo();
    if (!keepOverlay) {
      if (this.core) {
        this.core.setPlaybackClock(false, false, 0, 0);
      }
      this.onStateChange({ active: false, paused: false, buffering: false });
    }
  };

  if (typeof module !== "undefined" && module.exports) {
    module.exports = { StarfishPlayer: StarfishPlayer, SteadyDropRateTracker: SteadyDropRateTracker };
  } else {
    root.VelvetStarfishPlayer = StarfishPlayer;
    root.VelvetSteadyDropRateTracker = SteadyDropRateTracker;
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
