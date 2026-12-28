// Velvet v3 (Nap × Oxblood) Interface Nav Sounds for LG webOS (48 kHz stereo WAV masters).
// Strict ES5 / Chromium 68 safe. Uses monotonic performance.now() and suspends AudioContext
// cleanly when backgrounded so LG TV audio focus is never held.
(function (root) {
  "use strict";

  var FILES = {
    1: "audio/nav_velvet_felt.wav",
    2: "audio/nav_projection_click.wav",
    3: "audio/nav_smoked_glass.wav",
    4: "audio/nav_warm_marimba.wav",
    5: "audio/nav_linen_brush.wav",
    6: "audio/nav_oxblood_kalimba.wav",
    7: "audio/nav_suede_tap.wav",
    8: "audio/nav_walnut_detent.wav",
    9: "audio/nav_felt_piano.wav",
    10: "audio/nav_amber_chime.wav"
  };

  var MASTER_GAIN = 0.46;
  var ORGANIC_RATES = [1.000, 0.992, 1.008, 0.995, 1.006, 0.991];
  var ORGANIC_GAINS = [1.00, 0.97, 1.02, 0.98, 0.96, 1.01];
  var KALIMBA_RATES = [1.0000, 1.1892, 1.3348, 1.4983, 1.3348, 1.1892];
  var PIANO_RATES = [1.0000, 1.1225, 1.2599, 1.4983, 1.2599, 1.1225];
  var MELODIC_GAINS = [1.00, 0.98, 1.00, 0.97, 0.99, 0.98];

  function monoNow() {
    if (root.performance && typeof root.performance.now === "function") {
      return root.performance.now();
    }
    return Date.now();
  }

  function stepFor(soundId, stepIdx) {
    if (soundId === 6 || soundId === 10) {
      var k = stepIdx % KALIMBA_RATES.length;
      return { rate: KALIMBA_RATES[k], gain: MELODIC_GAINS[k] };
    }
    if (soundId === 9) {
      var p = stepIdx % PIANO_RATES.length;
      return { rate: PIANO_RATES[p], gain: MELODIC_GAINS[p] };
    }
    var i = stepIdx % ORGANIC_RATES.length;
    return { rate: ORGANIC_RATES[i], gain: ORGANIC_GAINS[i] };
  }

  function NavSoundPlayer() {
    this.ctx = null;
    this.buffers = {};
    this.loading = {};
    this.pendingId = 0;
    this.lastSoundId = 0;
    this.lastAt = 0;
    this.step = 0;
  }

  NavSoundPlayer.prototype._ensureCtx = function () {
    if (this.ctx) return this.ctx;
    var AC = root.AudioContext || root.webkitAudioContext;
    if (!AC) return null;
    try {
      this.ctx = new AC();
    } catch (_) {
      this.ctx = null;
    }
    return this.ctx;
  };

  NavSoundPlayer.prototype._startBuffer = function (ctx, buf, st) {
    try {
      var src = ctx.createBufferSource();
      var gain = ctx.createGain();
      src.buffer = buf;
      src.playbackRate.value = st.rate;
      gain.gain.value = Math.min(1.0, Math.max(0.0, MASTER_GAIN * st.gain));
      src.connect(gain);
      gain.connect(ctx.destination);
      src.start(0);
    } catch (_) {}
  };

  NavSoundPlayer.prototype._playBuffer = function (soundId, buf) {
    var self = this;
    var now = monoNow();
    if (now - this.lastAt < 35) return;
    if (this.lastSoundId !== soundId) {
      this.step = 0;
      this.lastSoundId = soundId;
    }
    var st = stepFor(soundId, this.step++);
    this.lastAt = now;
    var ctx = this._ensureCtx();
    if (!ctx) return;
    if (ctx.state === "suspended" && typeof ctx.resume === "function") {
      try {
        var res = ctx.resume();
        if (res && typeof res.then === "function") {
          res.then(function () { self._startBuffer(ctx, buf, st); }).catch(function () {});
          return;
        }
      } catch (_) {}
    }
    this._startBuffer(ctx, buf, st);
  };

  NavSoundPlayer.prototype._load = function (id) {
    var self = this;
    if (this.buffers[id] || this.loading[id] || !FILES[id]) return;
    var ctx = this._ensureCtx();
    if (!ctx) return;
    this.loading[id] = true;
    var xhr = new XMLHttpRequest();
    xhr.open("GET", FILES[id], true);
    xhr.responseType = "arraybuffer";
    xhr.onload = function () {
      if (xhr.status === 0 || (xhr.status >= 200 && xhr.status < 300)) {
        ctx.decodeAudioData(xhr.response, function (buf) {
          self.buffers[id] = buf;
          delete self.loading[id];
          if (self.pendingId === id) {
            self.pendingId = 0;
            self._playBuffer(id, buf);
          }
        }, function () {
          delete self.loading[id];
        });
      } else {
        delete self.loading[id];
      }
    };
    xhr.onerror = function () { delete self.loading[id]; };
    xhr.send();
  };

  NavSoundPlayer.prototype.preload = function (soundId) {
    if (!soundId || !FILES[soundId]) return;
    this._load(soundId);
  };

  NavSoundPlayer.prototype.play = function (soundId) {
    if (!soundId || !FILES[soundId]) return;
    var buf = this.buffers[soundId];
    if (!buf) {
      this.pendingId = soundId;
      this._load(soundId);
      return;
    }
    this.pendingId = 0;
    this._playBuffer(soundId, buf);
  };

  NavSoundPlayer.prototype.suspend = function () {
    if (this.ctx && this.ctx.state === "running" && typeof this.ctx.suspend === "function") {
      try { this.ctx.suspend(); } catch (_) {}
    }
  };

  NavSoundPlayer.prototype.resume = function () {
    if (this.ctx && this.ctx.state === "suspended" && typeof this.ctx.resume === "function") {
      try { this.ctx.resume(); } catch (_) {}
    }
  };

  root.VelvetNavSounds = new NavSoundPlayer();
})(typeof globalThis !== "undefined" ? globalThis : this);
