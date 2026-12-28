// Samsung AVPlay behind the part of HTMLVideoElement that js/player.js and js/app.js use, so the
// shared player, its rollback and its outage recovery run unchanged (strict ES5 / Chromium 69).
//
// AVPlay accepts no other call until a pending prepare, seek or restore has settled. Everything
// here therefore only records what is wanted; _pump() is the one place that drives the TV toward
// it, and it waits while an operation is in flight. The operation keeps the player until its
// callback comes or a close went through, also when nobody wants its source any more.
(function (root) {
  "use strict";

  var TICK_MS = 250;
  // An operation this old will never answer, so its source is given up and closed. That is longer
  // than the 25 s the shell gives a manual switch, which decides about its own trial first. For
  // the source that waits behind it, `held` stops that clock.
  var ANSWER_MS = 40000;
  // How soon to close after AVPlay reported an error but left an operation pending, and how often
  // to ask again when it refuses to close.
  var RELEASE_MS = 3000;
  // AVPlay cannot seek to the very start or end.
  var SEEK_EDGE_MS = 1000;
  // Ticks to wait for track info, for a picture among the tracks, or after a restore for the
  // track that plays, before judging without it.
  var TRACK_TRIES = 8;
  // No Samsung TV since 2020 decodes these.
  var UNDECODABLE = /^\s*(?:a_)?(dts|dca|mlp|trhd|truehd)/i;

  // MediaError codes, as js/app.js reads them: 2 network, 3 decode, 4 cannot open (ambiguous).
  function errorCode(err, proved) {
    var text = err && typeof err === "object" ? String(err.name) + " " + String(err.message) : String(err);
    if (/CONNECTION_FAILED|NO_SUCH_FILE/.test(text)) return 2;
    if (/NOT_SUPPORTED_(FILE|FORMAT)/.test(text)) return proved ? 3 : 4;
    return 4;
  }

  function Emitter() {
    this._listeners = {};
  }
  Emitter.prototype.addEventListener = function (name, fn) {
    (this._listeners[name] = this._listeners[name] || []).push(fn);
  };
  Emitter.prototype.removeEventListener = function (name, fn) {
    this._listeners[name] = (this._listeners[name] || []).filter(function (f) { return f !== fn; });
  };
  Emitter.prototype._fire = function (name) {
    (this._listeners[name] || []).slice().forEach(function (fn) { fn({ type: name }); });
  };

  // An AudioTrackList: indexed by position among the audio tracks, which is how the shell and
  // the Brain's manifest count them. AVPlay's own index is private to each track.
  function trackList() {
    var list = [];
    list._listeners = {};
    list.addEventListener = Emitter.prototype.addEventListener;
    list.removeEventListener = Emitter.prototype.removeEventListener;
    list._fire = Emitter.prototype._fire;
    return list;
  }

  function parseInfo(raw) {
    if (raw && typeof raw === "object") return raw;
    try {
      return JSON.parse(raw) || {};
    } catch (_) {
      return {};
    }
  }

  function AvplayVideo(avplay, element, doc) {
    var self = this;
    Emitter.call(this);
    this._av = avplay;
    this._element = element;
    this._doc = doc;
    this._src = "";
    // Bumped by load(): events and results of an earlier source never reach the next one.
    this._gen = 0;
    // Bumped whenever the native player closes, also when the same source will open again.
    this._life = 0;
    // Who has the native player: an unsettled operation, or a close AVPlay has yet to accept.
    this._op = null;
    // What is open is no longer wanted. Nothing opens before it has closed.
    this._stale = false;
    this._fit = "contain";
    this.style = Object.defineProperty({}, "objectFit", {
      get: function () { return self._fit; },
      set: function (value) {
        self._fit = value === "cover" ? "cover" : "contain";
        self._pump();
      }
    });
    this.audioTracks = trackList();
    // AVPlay does not say how much it has buffered.
    this.buffered = { length: 0 };
    this._resetNative();
    this._resetMedia();
  }

  AvplayVideo.prototype = Object.create(Emitter.prototype);
  AvplayVideo.prototype.constructor = AvplayVideo;

  Object.defineProperties(AvplayVideo.prototype, {
    src: {
      get: function () { return this._src; },
      set: function (url) { this._src = String(url || ""); }
    },
    hidden: {
      get: function () { return this._element.hidden; },
      set: function (value) { this._element.hidden = !!value; }
    },
    // The viewer's wish. True play may lag behind it, and a source stuck in prepare must still
    // count as one that should be advancing.
    paused: { get: function () { return !this._wantPlay; } },
    // Not on a media element: an earlier source still has AVPlay, so this one cannot even open.
    held: { get: function () { return !!this._op && this._stale; } },
    currentTime: {
      // While seeking, where it is going: the next relative seek adds to that.
      get: function () {
        if (this._target !== null) return this._target;
        return this._flight !== null ? this._flight : this._position;
      },
      set: function (secs) {
        if (!isFinite(secs) || !this._loaded || this._failed) return;
        this.ended = false;
        this.seeking = true;
        this._target = Math.max(0, Number(secs));
        this._pump();
      }
    }
  });

  AvplayVideo.prototype.removeAttribute = function (name) {
    if (name === "src") this._src = "";
  };

  AvplayVideo.prototype._resetNative = function () {
    this._opened = false;
    this._prepared = false;
    this._playing = false;
    // play() has run, so AVPlay is PLAYING or PAUSED and can be suspended.
    this._started = false;
    this._suspended = false;
    this._fitApplied = "";
    this._proved = false;
    this._clock = -1;
    this._buffering = false;
    this._tracksRead = false;
    this._trackTries = 0;
    this._sawAudioOnly = false;
    this._audioApplied = -1;
    // What AVPlay chose by itself: the best guess after a restore, until it says.
    this._audioDefault = -1;
    // Restored, and AVPlay has yet to say which track it came back with.
    this._audioUnsure = false;
    this._audioTries = 0;
  };

  AvplayVideo.prototype._resetMedia = function () {
    this._wantPlay = false;
    this._loaded = false;
    this._failed = false;
    this._position = 0;
    this._target = null;
    this._flight = null;
    this._seekRetried = false;
    this._seekOncePlaying = false;
    this._audioPick = -1;
    // The last track known to play: what to go back to after Home or a refused pick.
    this._audioHeard = -1;
    this.audioTracks.length = 0;
    this.error = null;
    this.ended = false;
    this.seeking = false;
    this.readyState = 0;
    this.duration = NaN;
    this.videoWidth = 0;
    this.videoHeight = 0;
  };

  AvplayVideo.prototype.load = function () {
    this._gen += 1;
    this._stopTicking();
    this._stale = this._opened;
    this._resetMedia();
    this._loaded = !!this._src;
    this._pump();
  };

  AvplayVideo.prototype.play = function () {
    if (this._loaded && !this._failed && !this._wantPlay) {
      if (this.ended) this.currentTime = 0;
      this._wantPlay = true;
      this._emit("play");
      this._pump();
    }
    return Promise.resolve();
  };

  AvplayVideo.prototype.pause = function () {
    if (!this._wantPlay) return;
    this._wantPlay = false;
    this._emit("pause");
    this._pump();
  };

  // The app went behind another one, or came back: _pump() reads document.hidden. The TV may have
  // frozen the app meanwhile, so an operation still pending gets its full time again.
  AvplayVideo.prototype.visibilityChanged = function () {
    if (this._op && !this._doc.hidden) this._watch(this._op.waitMs);
    this._pump();
  };

  // The app is exiting: leaves nothing playing, whatever is in flight.
  AvplayVideo.prototype.destroy = function () {
    this._gen += 1;
    this._resetMedia();
    this._release();
  };

  // Like a media element's: after the caller is done, in order, and only for this source.
  AvplayVideo.prototype._emit = function (name) {
    this._later(function () { this._fire(name); });
  };

  AvplayVideo.prototype._later = function (fn) {
    var self = this;
    var gen = this._gen;
    setTimeout(function () {
      if (gen === self._gen) fn.call(self);
    }, 0);
  };

  // `expired`: the source itself was fine, only its link did not survive the time away.
  AvplayVideo.prototype._fail = function (code, expired) {
    if (this._failed) return;
    this._failed = true;
    this._stopTicking();
    // Free the decoder now. The place stays readable for whoever picks up from here.
    this._stale = this._opened;
    this._later(function () {
      this.error = { code: code, expired: !!expired };
      this._fire("error");
    });
    this._pump();
  };

  // ---------------- Driving AVPlay ----------------

  AvplayVideo.prototype._pump = function () {
    if (this._op) return;
    if (this._stale) return this._release();
    if (!this._loaded || this._failed || this.ended) return;
    if (this._doc.hidden) this._park();
    else if (!this._opened) this._open();
    else if (this._suspended) this._restore();
    else if (this._prepared) {
      this._applyFit();
      if (this._target !== null && (this._playing || !this._seekOncePlaying)) this._seek();
      else {
        this._applyPlay();
        this._applyAudio();
      }
    }
  };

  // Runs one asynchronous operation. Its result counts only for the source that asked, and only
  // while that source is wanted. `silent`: no answer came in time; has to give the source up.
  AvplayVideo.prototype._run = function (start, done, failed, silent) {
    var self = this;
    var gen = this._gen;
    var op = this._op = { timer: 0, waitMs: 0, silent: silent };
    function settle(handler) {
      return function (arg) {
        if (self._op !== op) return;
        self._dropOp();
        if (gen === self._gen && !self._stale) handler.call(self, arg);
        self._pump();
      };
    }
    this._watch(ANSWER_MS);
    try {
      start(settle(done), settle(failed));
    } catch (err) {
      settle(failed)(err);
    }
  };

  // Gives whatever holds the player this long, then takes the player back. A late callback still
  // counts as settled until that has worked.
  AvplayVideo.prototype._watch = function (ms) {
    var self = this;
    var op = this._op;
    clearTimeout(op.timer);
    op.waitMs = ms;
    op.timer = setTimeout(function () {
      // Behind another app neither AVPlay nor this timer can be relied on.
      if (self._doc.hidden) return self._watch(ms);
      if (!self._stale) op.silent.call(self);
      self._release();
    }, ms);
  };

  AvplayVideo.prototype._dropOp = function () {
    if (this._op) clearTimeout(this._op.timer);
    this._op = null;
  };

  // Closes the player and moves on, or keeps everything waiting until AVPlay does let go.
  AvplayVideo.prototype._release = function () {
    this._stale = true;
    if (this._close()) {
      this._dropOp();
      this._pump();
      return;
    }
    if (!this._op) this._op = { timer: 0, waitMs: 0 };
    this._watch(RELEASE_MS);
  };

  // Whether nothing is open any more. A refused close leaves the source open and stale.
  AvplayVideo.prototype._close = function () {
    this._life += 1;
    this._stopTicking();
    if (this._opened) {
      this._resetNative();
      try { this._av.stop(); } catch (_) {}
      try {
        this._av.close();
      } catch (_) {
        this._opened = true;
        return false;
      }
    }
    this._stale = false;
    return true;
  };

  AvplayVideo.prototype._open = function () {
    var self = this;
    this._opened = true;
    try {
      this._av.open(this._src);
      this._av.setListener(this._listener());
      this._av.setDisplayRect(0, 0, 1920, 1080);
      this._applyFit();
    } catch (err) {
      this._fail(errorCode(err, false));
      return;
    }
    // Captions come from the Brain. Older sets may refuse this here; then nothing listens anyway.
    try { this._av.setSilentSubtitle(true); } catch (_) {}
    this._run(function (ok, no) {
      self._av.prepareAsync(ok, no);
    }, this._onPrepared, function (err) {
      this._fail(errorCode(err, false));
    }, function () {
      this._fail(2);
    });
  };

  AvplayVideo.prototype._onPrepared = function () {
    var life = this._life;
    // A listener may still seek or pause on `loadedmetadata`; only then does anything start.
    this._later(function () {
      if (life !== this._life || this._failed) return;
      var ms = 0;
      try { ms = this._av.getDuration(); } catch (_) {}
      this.duration = ms > 0 ? ms / 1000 : NaN;
      if (this.readyState < 1) this.readyState = 1;
      this._fire("loadedmetadata");
      if (life !== this._life) return;
      this._prepared = true;
      this._pump();
    });
  };

  // Behind another app. AVPlay saves a source it has started; any other opens again on return.
  AvplayVideo.prototype._park = function () {
    if (!this._opened || this._suspended) return;
    // So that it also comes back paused.
    if (!this._wantPlay) this._applyPlay();
    this._stopTicking();
    if (this._started) {
      try {
        this._av.suspend();
        this._suspended = true;
        this._playing = false;
        return;
      } catch (_) {}
    }
    if (this._target === null && this._position > 0) {
      this._target = this._position;
      this.seeking = true;
    }
    this._release();
  };

  AvplayVideo.prototype._restore = function () {
    var self = this;
    // Links expire while the app is away. The shell asks the Brain for a new one.
    function lapsed() { this._fail(2, true); }
    this._run(function (ok, no) {
      self._av.restoreAsync(self._src, Math.round(self._position * 1000), false, ok, no);
    }, function () {
      this._suspended = false;
      this._clock = -1;
      // AVPlay decides what it comes back as; _applyPlay() then holds it to the viewer's wish.
      try { this._playing = this._av.getState() === "PLAYING"; } catch (_) {}
      if (this._playing) this._startTicking();
      // It may come back with its own defaults. _pump() sets the picture and the language again.
      this._fitApplied = "";
      this._audioApplied = this._audioDefault;
      this._audioUnsure = true;
      this._audioTries = 0;
      try { this._av.setSilentSubtitle(true); } catch (_) {}
      // The end of a wait from before may never be reported.
      if (this._buffering) {
        this._buffering = false;
        this._emit("canplay");
      }
    }, lapsed, lapsed);
  };

  AvplayVideo.prototype._seek = function () {
    var self = this;
    var target = this._target;
    var ms = Math.round(target * 1000);
    if (this.duration > 0) ms = Math.min(ms, Math.round(this.duration * 1000) - SEEK_EDGE_MS);
    ms = Math.max(SEEK_EDGE_MS, ms);
    this._target = null;
    this._flight = target;
    this._seekOncePlaying = false;
    this._run(function (ok, no) {
      self._av.seekTo(ms, ok, no);
    }, function () {
      this._flight = null;
      this._position = target;
      this._seekSettled();
    }, function () {
      this._flight = null;
      if (!this._proved) {
        // Resuming. Starting over instead would overwrite the viewer's bookmark, so try once more
        // with the source running, then give it up.
        if (this._seekRetried) {
          this._position = target;
          return this._fail(4);
        }
        this._seekRetried = this._seekOncePlaying = true;
        if (this._target === null) this._target = target;
        return;
      }
      // It keeps playing where it was, and the clock below says where that is.
      this._seekSettled();
    }, function () {
      // The target stays its place, for the shell to open the source there again.
      this._fail(4);
    });
  };

  AvplayVideo.prototype._seekSettled = function () {
    this._clock = -1;
    if (this._target !== null) return;
    this.seeking = false;
    this._emit("seeked");
  };

  AvplayVideo.prototype._applyPlay = function () {
    if (this._wantPlay === this._playing) return;
    if (this._wantPlay) {
      try {
        this._av.play();
      } catch (err) {
        this._fail(errorCode(err, this._proved));
        return;
      }
      this._playing = this._started = true;
      this._startTicking();
      return;
    }
    // If the TV refuses, the next tick asks again: sound must not go on behind a paused screen.
    try {
      this._av.pause();
      this._playing = false;
      this._stopTicking();
    } catch (_) {}
  };

  // Fill crops to the edges. Samsung's web documentation lists no such mode, so a TV may refuse it;
  // the picture then stays letterboxed rather than stretched.
  AvplayVideo.prototype._applyFit = function () {
    if (this._fitApplied === this._fit) return;
    this._fitApplied = this._fit;
    if (this._fit === "cover") {
      try {
        this._av.setDisplayMethod("PLAYER_DISPLAY_MODE_CROPPED_FULL");
        return;
      } catch (_) {}
    }
    try { this._av.setDisplayMethod("PLAYER_DISPLAY_MODE_LETTER_BOX"); } catch (_) {}
  };

  AvplayVideo.prototype._listener = function () {
    var self = this;
    var gen = this._gen;
    var life = this._life;
    function live(fn) {
      return function (arg) {
        if (gen === self._gen && life === self._life && !self._failed && !self.ended) fn.call(self, arg);
      };
    }
    return {
      onbufferingstart: live(function () {
        this._buffering = true;
        // Only progress from here on says that it is over.
        this._clock = -1;
        this._emit("waiting");
      }),
      onbufferingcomplete: live(function () {
        this._buffering = false;
        this._emit("canplay");
      }),
      onstreamcompleted: live(function () {
        this.ended = true;
        this.seeking = false;
        this._target = this._flight = null;
        this._wantPlay = false;
        if (this.duration > 0) this._position = this.duration;
        this._stopTicking();
        this._emit("pause");
        this._emit("ended");
        // Frees the decoder. Playing or seeking from here opens the source again.
        this._stale = true;
        this._pump();
      }),
      // Not only while live: a source nobody wants any more may still hold AVPlay.
      onerror: function (type) {
        // The seek's own callback decides about that one.
        if (life !== self._life || /SEEK_FAILED/.test(String(type))) return;
        if (gen === self._gen && !self._failed && !self.ended) {
          // Suspended, or being restored, it is the link that lapsed. AVPlay may say so here before
          // the restore's own callback does.
          if (self._suspended) self._fail(2, true);
          else self._fail(errorCode(type, self._proved));
        }
        // The callback of whatever is pending normally follows. It must not hold up the next
        // source, and saying it again must not buy it more time.
        if (self._op && self._op.waitMs > RELEASE_MS) self._watch(RELEASE_MS);
      }
    };
  };

  // ---------------- Clock, first frame and tracks ----------------

  AvplayVideo.prototype._startTicking = function () {
    var self = this;
    if (!this._ticker) this._ticker = setInterval(function () { self._tick(); }, TICK_MS);
  };

  AvplayVideo.prototype._stopTicking = function () {
    if (this._ticker) clearInterval(this._ticker);
    this._ticker = 0;
  };

  AvplayVideo.prototype._tick = function () {
    this._pump();
    if (this._op || !this._playing || this._failed) return;
    var ms;
    try { ms = this._av.getCurrentTime(); } catch (_) { return; }
    if (!this._tracksRead) this._readTracks();
    else if (this._audioUnsure) this._audioTries += 1;
    if (this._failed) return;
    var step = this._clock < 0 ? 0 : ms - this._clock;
    this._clock = ms;
    // After Home it may take a moment to know whether there is sound. Until then nothing "plays".
    var track = this.audioTracks[this._audioApplied];
    var unheard = !!track && (!track.decodable || (this._audioUnsure && this._audioTries < TRACK_TRIES));
    if (!this._proved) {
      // Prepared, or even playing, does not yet mean a picture: only a clock that runs does. A
      // jump is AVPlay reaching the start position.
      if (!this._tracksRead || unheard || step <= 0 || step > 8 * TICK_MS) return;
      this._proved = true;
      this._position = ms / 1000;
      this.readyState = 4;
      this.videoWidth = this._size.width;
      this.videoHeight = this._size.height;
      this._fire("playing");
      this.audioTracks._fire("addtrack");
      return;
    }
    if (this.seeking) return;
    this._position = ms / 1000;
    if (this._buffering && !unheard && step > 0) {
      // It plays, whether or not AVPlay said that buffering ended.
      this._buffering = false;
      this._fire("playing");
      return;
    }
    this._fire("timeupdate");
  };

  // AVPlay lists tracks only once it plays. Fails a source that has sound but no picture.
  AvplayVideo.prototype._readTracks = function () {
    var found = [];
    try { found = this._av.getTotalTrackInfo() || []; } catch (_) {}
    var size = null;
    var audio = [];
    for (var i = 0; i < found.length; i++) {
      if (!found[i]) continue;
      var info = parseInfo(found[i].extra_info);
      if (found[i].type === "VIDEO") {
        size = { width: parseInt(info.Width, 10) || 1920, height: parseInt(info.Height, 10) || 1080 };
      } else if (found[i].type === "AUDIO" && Number(found[i].index) >= 0) {
        audio.push({ native: Number(found[i].index), language: String(info.language || ""), decodable: !UNDECODABLE.test(String(info.fourCC || "")) });
      }
    }
    if (!size) {
      // The last list may be empty again. What an earlier one showed still counts.
      if (audio.length) this._sawAudioOnly = true;
      if (++this._trackTries < TRACK_TRIES) return;
      if (this._sawAudioOnly) return this._fail(3);
      // Nothing but a clock to go by: call it the plain 16:9 picture it most likely is.
      size = { width: 1920, height: 1080 };
    }
    this._tracksRead = true;
    this._size = size;
    this.audioTracks.length = 0;
    for (var j = 0; j < audio.length; j++) this.audioTracks.push(this._audioTrack(j, audio[j]));
    if (audio.length) this._audioApplied = this._audioDefault = Math.max(0, this._activeAudio());
    this._applyAudio();
  };

  // The position of the track AVPlay says it plays, or -1 while it does not say.
  AvplayVideo.prototype._activeAudio = function () {
    var tracks = this.audioTracks;
    var active = -1;
    try {
      (this._av.getCurrentStreamInfo() || []).forEach(function (stream) {
        if (!stream || stream.type !== "AUDIO") return;
        for (var i = 0; i < tracks.length; i++) if (tracks[i].native === Number(stream.index)) active = i;
      });
    } catch (_) {}
    return active;
  };

  AvplayVideo.prototype._audioTrack = function (position, info) {
    var self = this;
    return Object.defineProperty({
      language: info.language, label: "", kind: "", native: info.native, decodable: info.decodable,
      // AVPlay turned it down. The viewer may ask for it again; the shell does not on its own.
      refused: false
    }, "enabled", {
      enumerable: true,
      // A pick made while paused counts at once; AVPlay takes it when playback continues.
      get: function () { return (self._audioPick >= 0 ? self._audioPick : self._audioApplied) === position; },
      // Only one track plays, so turning one off is what turning on another does.
      set: function (on) {
        if (!on || !info.decodable) return;
        this.refused = false;
        self._audioPick = position;
        if (!self._op) self._applyAudio();
      }
    });
  };

  // Brings AVPlay to the picked track, or back to the one heard before when it refuses. What plays
  // must be a track that can be decoded: AVPlay itself would go on in silence. Fails the source
  // when there is none.
  AvplayVideo.prototype._applyAudio = function () {
    var tracks = this.audioTracks;
    if (!this._playing || !this._tracksRead || !tracks.length) return;
    if (this._audioUnsure) {
      // Until it says, this asks again on every tick.
      var active = this._activeAudio();
      if (active >= 0) {
        this._audioApplied = active;
        this._audioUnsure = false;
        tracks[active].refused = false;
      }
    }
    var asked = this._audioPick;
    var heard = this._audioHeard;
    var pick = -1;
    if (this._takesTrack(asked)) pick = asked;
    else if (heard !== asked && this._takesTrack(heard)) pick = heard;
    else {
      var audible = tracks[this._audioApplied].decodable;
      if (this._audioUnsure && (audible || this._audioTries < TRACK_TRIES)) {
        // _audioApplied is only a guess, neither a track to go back to nor proof of silence: the
        // one heard before may well be playing.
        pick = heard;
      } else if (audible) {
        // Whatever plays, plays on.
        pick = this._audioApplied;
      } else {
        for (var i = 0; i < tracks.length && pick < 0; i++) {
          if (i !== asked && i !== heard && tracks[i].decodable && this._selectTrack(i)) pick = i;
        }
        if (pick < 0) return this._fail(3);
      }
    }
    this._audioPick = pick;
    if (!this._audioUnsure) this._audioHeard = pick;
    // The track menu shows what became of the pick.
    if (asked >= 0 && pick !== asked) this._later(function () { this.audioTracks._fire("addtrack"); });
  };

  // Whether AVPlay plays this track, as far as known, or now agrees to. While it does not say what
  // it plays, a track it keeps refusing is asked for only so often.
  AvplayVideo.prototype._takesTrack = function (position) {
    var track = this.audioTracks[position];
    if (!track || !track.decodable) return false;
    if (position === this._audioApplied) return true;
    if (track.refused && this._audioUnsure && this._audioTries >= TRACK_TRIES) return false;
    return this._selectTrack(position);
  };

  AvplayVideo.prototype._selectTrack = function (position) {
    var track = this.audioTracks[position];
    try {
      this._av.setSelectTrack("AUDIO", track.native);
      this._audioApplied = position;
      this._audioUnsure = false;
      track.refused = false;
    } catch (_) {
      track.refused = true;
    }
    return !track.refused;
  };

  root.VelvetAvplayVideo = AvplayVideo;
  if (typeof module !== "undefined" && module.exports) module.exports = AvplayVideo;
})(typeof globalThis !== "undefined" ? globalThis : this);
