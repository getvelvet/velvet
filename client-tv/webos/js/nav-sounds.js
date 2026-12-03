// Velvet Interface Nav Sounds for LG webOS (decoded Android TV WAV samples).
// Fires only when Zig core emits a non-zero pollNavSound() (D-pad focus changes only;
// Magic Remote pointer hover stays silent).
(function (root) {
  "use strict";

  var FILES = {
    1: "audio/nav_projection_click.wav",
    2: "audio/nav_velvet_felt.wav",
    3: "audio/nav_champagne_pluck.wav",
    4: "audio/nav_smoked_glass.wav",
    5: "audio/nav_warm_marimba.wav",
    6: "audio/nav_curtain_whisper.wav"
  };

  var PITCH_CONTOUR = [1.0, 1.022, 1.044, 1.022, 0.99, 1.012];

  function NavSoundPlayer() {
    this.ctx = null;
    this.buffers = {};
    this.loading = {};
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

  NavSoundPlayer.prototype.play = function (soundId) {
    if (!soundId || !FILES[soundId]) return;
    var now = Date.now();
    if (now - this.lastAt < 35) return;
    this.lastAt = now;
    var ctx = this._ensureCtx();
    if (!ctx) return;
    if (ctx.state === "suspended") {
      try { ctx.resume(); } catch (_) {}
    }
    var buf = this.buffers[soundId];
    if (!buf) {
      this._load(soundId);
      return;
    }
    try {
      var src = ctx.createBufferSource();
      var gain = ctx.createGain();
      src.buffer = buf;
      src.playbackRate.value = PITCH_CONTOUR[this.step % PITCH_CONTOUR.length];
      this.step = (this.step + 1) % PITCH_CONTOUR.length;
      gain.gain.value = 0.58;
      src.connect(gain);
      gain.connect(ctx.destination);
      src.start(0);
    } catch (_) {}
  };

  root.VelvetNavSounds = new NavSoundPlayer();
})(typeof globalThis !== "undefined" ? globalThis : this);
