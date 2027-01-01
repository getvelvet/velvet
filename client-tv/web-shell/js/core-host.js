// Velvet Path A2 Wasm32 Core Host (classic script + CommonJS export for Node tests).
// Owns the Wasm instance, linear memory views, input arena, FrameBlock reads,
// dirty-region snapshots, and command draining. Zero i64 across JS boundary.
//
// Typed views are re-synced once after every export call that can grow linear memory, so
// the per-frame FrameBlock reads (`u32` / `f32` / `f32At`) are plain indexed loads.
(function (root) {
  "use strict";

  // Minimal 1-instruction wasm SIMD probe (v128.const) for Chromium 87+ / webOS 22+
  var SIMD_PROBE = new Uint8Array([
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
    0x01, 0x05, 0x01, 0x60, 0x00, 0x01, 0x7b,
    0x03, 0x02, 0x01, 0x00,
    0x0a, 0x0a, 0x01, 0x08, 0x00, 0x41, 0x00, 0xfd, 0x0f, 0xfd, 0x62, 0x0b
  ]);

  function supportsSimd() {
    try {
      return typeof WebAssembly !== "undefined" && WebAssembly.validate(SIMD_PROBE);
    } catch (_) {
      return false;
    }
  }

  function loadBytesBrowser(url) {
    return new Promise(function (resolve, reject) {
      // XMLHttpRequest works reliably for packaged file:// apps on LG webOS 5-25
      // where fetch("file://...") can fail on older Chromium builds.
      var xhr = new XMLHttpRequest();
      xhr.open("GET", url, true);
      xhr.responseType = "arraybuffer";
      xhr.onload = function () {
        if (xhr.status === 0 || (xhr.status >= 200 && xhr.status < 300)) {
          resolve(new Uint8Array(xhr.response));
        } else {
          reject(new Error("Wasm load failed (" + xhr.status + "): " + url));
        }
      };
      xhr.onerror = function () {
        reject(new Error("Wasm load network error: " + url));
      };
      xhr.send();
    });
  }

  var NO_COMMANDS = [];

  function CoreHost(abi, options) {
    this.abi = abi;
    this.opts = options || {};
    this.instance = null;
    this.exports = null;
    this.memory = null;
    this._buf = null;
    this._u8 = null;
    this._u32 = null;
    this._f32 = null;
    this._fbPtr = 0;
    this._idx = {};
    this._revIdx = 0;
    this._lastRevs = new Uint32Array(abi.REGION_COUNT);
    this._enc = typeof TextEncoder !== "undefined" ? new TextEncoder() : null;
    this._dec = typeof TextDecoder !== "undefined" ? new TextDecoder("utf-8") : null;
  }

  CoreHost.prototype._syncViews = function () {
    if (!this.memory) return;
    if (this._buf !== this.memory.buffer) {
      this._buf = this.memory.buffer;
      this._u8 = new Uint8Array(this._buf);
      this._u32 = new Uint32Array(this._buf);
      this._f32 = new Float32Array(this._buf);
    }
  };

  CoreHost.prototype._encodeUtf8 = function (str) {
    if (this._enc) return this._enc.encode(str);
    // Fallback UTF-8 encoder for older runtimes
    var out = [];
    for (var i = 0; i < str.length; i++) {
      var c = str.charCodeAt(i);
      if (c < 0x80) out.push(c);
      else if (c < 0x800) out.push(0xc0 | (c >> 6), 0x80 | (c & 0x3f));
      else out.push(0xe0 | (c >> 12), 0x80 | ((c >> 6) & 0x3f), 0x80 | (c & 0x3f));
    }
    return new Uint8Array(out);
  };

  CoreHost.prototype._decodeUtf8 = function (ptr, len) {
    this._syncViews();
    var slice = this._u8.subarray(ptr, ptr + len);
    if (this._dec) return this._dec.decode(slice);
    var s = "";
    for (var i = 0; i < slice.length; i++) s += String.fromCharCode(slice[i]);
    return s;
  };

  CoreHost.prototype.loadFromBytes = function (bytes, flags) {
    var self = this;
    var imports = {
      env: {
        velvet_host_now_unix: function () {
          if (typeof self.opts.nowUnix === "function") return self.opts.nowUnix();
          return Date.now() / 1000.0;
        },
        velvet_host_utc_offset_secs: function () {
          if (typeof self.opts.utcOffsetSecs === "function") return self.opts.utcOffsetSecs();
          return -new Date().getTimezoneOffset() * 60;
        },
        velvet_host_panic: function (ptr, len) {
          var msg = "Velvet Wasm panic";
          try {
            msg = self._decodeUtf8(ptr >>> 0, len >>> 0);
          } catch (_) {}
          if (typeof self.opts.onPanic === "function") self.opts.onPanic(msg);
          throw new Error(msg);
        }
      }
    };
    return WebAssembly.instantiate(bytes, imports).then(function (result) {
      self.instance = result.instance || result;
      self.exports = self.instance.exports;
      self.memory = self.exports.memory;
      var ver = self.exports.velvet_abi_version() >>> 0;
      if (ver !== self.abi.ABI_VERSION) {
        throw new Error("Velvet Wasm ABI mismatch: got " + ver + ", expected " + self.abi.ABI_VERSION);
      }
      var rc = self.exports.velvet_init(1920, 1080, flags || 0);
      if (rc !== 0) throw new Error("velvet_init failed: " + rc);
      self._fbPtr = self.exports.velvet_frame_block() >>> 0;
      // FrameBlock lives inside the heap-allocated core, so its word indices never move.
      self._idx = {};
      for (var field in self.abi.OFF) {
        if (Object.prototype.hasOwnProperty.call(self.abi.OFF, field)) {
          self._idx[field] = (self._fbPtr + self.abi.OFF[field]) >>> 2;
        }
      }
      self._revIdx = self._idx.region_rev;
      self._syncViews();
      for (var r = 0; r < self._lastRevs.length; r++) self._lastRevs[r] = 0;
      return self;
    });
  };

  CoreHost.prototype.loadBrowser = function (basePath, flags) {
    var self = this;
    var prefix = basePath || "wasm/";
    var primary = prefix + (supportsSimd() ? "velvet_core_simd.wasm" : "velvet_core.wasm");
    var fallback = prefix + "velvet_core.wasm";
    return loadBytesBrowser(primary)
      .catch(function () {
        return primary === fallback ? Promise.reject(new Error("MVP wasm load failed")) : loadBytesBrowser(fallback);
      })
      .then(function (bytes) {
        return self.loadFromBytes(bytes, flags);
      });
  };

  CoreHost.prototype.feed = function (kind, text, arg) {
    var bytes = this._encodeUtf8(String(text || ""));
    var ptr = this.exports.velvet_input_buffer(bytes.length) >>> 0;
    if (!ptr) return -1;
    this._syncViews();
    this._u8.set(bytes, ptr);
    var rc = this.exports.velvet_feed(kind >>> 0, bytes.length >>> 0, (arg || 0) >>> 0);
    this._syncViews();
    return rc;
  };

  CoreHost.prototype.feedFailed = function (kind, arg) {
    this.exports.velvet_feed_failed(kind >>> 0, (arg || 0) >>> 0);
    this._syncViews();
  };

  CoreHost.prototype.setPlaybackMeta = function (title, badge) {
    return this.feed(this.abi.FeedKind.playback_meta, (title || "") + "\0" + (badge || ""), 0);
  };

  CoreHost.prototype.setPlaybackClock = function (playing, paused, pos, dur) {
    var flags = (playing ? 1 : 0) | (paused ? 2 : 0);
    this.exports.velvet_playback_clock(flags, pos || 0, dur || 0);
    this._syncViews();
  };

  CoreHost.prototype.dpad = function (code, repeat) {
    this.exports.velvet_dpad(code | 0, repeat ? 1 : 0);
    this._syncViews();
  };

  CoreHost.prototype.seekInput = function (dir, repeat) {
    this.exports.velvet_seek_input(dir | 0, repeat ? 1 : 0);
    this._syncViews();
  };

  CoreHost.prototype.pointer = function (kind, zone, index) {
    var handled = (this.exports.velvet_pointer(kind >>> 0, zone >>> 0, index >>> 0) >>> 0) === 1;
    this._syncViews();
    return handled;
  };

  CoreHost.prototype.tick = function (dt) {
    var status = this.exports.velvet_tick(dt) >>> 0;
    this._syncViews();
    return status;
  };

  CoreHost.prototype.u32 = function (field) {
    return this._u32[this._idx[field]];
  };

  CoreHost.prototype.f32 = function (field) {
    return this._f32[this._idx[field]];
  };

  CoreHost.prototype.f32At = function (field, index) {
    return this._f32[this._idx[field] + index];
  };

  CoreHost.prototype.dirtyRegionMask = function () {
    var u32 = this._u32;
    var revs = this._lastRevs;
    var baseIdx = this._revIdx;
    var mask = 0;
    for (var i = 0; i < revs.length; i++) {
      var rev = u32[baseIdx + i];
      if (rev !== revs[i]) {
        revs[i] = rev;
        mask |= (1 << i);
      }
    }
    return mask;
  };

  CoreHost.prototype.readSnapshot = function (mask) {
    if (!mask) return null;
    var ptr = this.exports.velvet_snapshot(mask >>> 0) >>> 0;
    this._syncViews();
    if (!ptr) return null;
    var len = this._u32[ptr >>> 2];
    if (!len) return null;
    var json = this._decodeUtf8(ptr + 4, len);
    return JSON.parse(json);
  };

  CoreHost.prototype.drainCommands = function () {
    var ptr = this.exports.velvet_drain_commands() >>> 0;
    this._syncViews();
    if (!ptr) return NO_COMMANDS;
    var len = this._u32[ptr >>> 2];
    if (!len) return NO_COMMANDS;
    var raw = this._decodeUtf8(ptr + 4, len);
    var parts = raw.split("\0");
    var cmds = [];
    for (var i = 0; i < parts.length; i++) {
      if (!parts[i]) continue;
      try {
        cmds.push(JSON.parse(parts[i]));
      } catch (_) {}
    }
    return cmds;
  };

  CoreHost.prototype.pollNavSound = function () {
    return this.exports.velvet_poll_nav_sound() | 0;
  };

  var exported = { CoreHost: CoreHost, supportsSimd: supportsSimd };
  if (typeof module !== "undefined" && module.exports) {
    module.exports = exported;
  } else {
    root.VelvetCoreHost = exported;
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
