// Velvet Windowed WebVTT Caption Engine for Direct-Play Smart TVs (LG webOS / Tizen).
// - Strict ES5 / Chromium 68 safe.
// - Parses NOTE velvet from= until= complete= windowed ranges & merges covered spans.
// - Playback/track/seek generations + AbortController prevent stale overwrites.
// - Overlap-aware active cue selection keeps top signs (line:6%) visible alongside dialogue.
// - Zero innerHTML: renders <i>, <b>, <u>, [SFX] cues, and per-line spans safely.
// - Supports all Android TV Projection Glass styles, opacity, color, size, position,
//   speaker/SFX cues, Cue-Clock original timing toggle, and Zig caption_safe_rect.
(function (root) {
  "use strict";

  var MAX_CUES_RETAINED = 1500;
  var MAX_CUE_TEXT_LEN = 512;
  var LOOKAHEAD_SECS = 28.0;

  function parseVttTime(s) {
    var m = String(s || "").trim().match(/^(?:(\d+):)?(\d{1,2}):(\d{2})(?:[.,](\d{1,3}))?/);
    if (!m) return NaN;
    var h = m[1] ? parseInt(m[1], 10) : 0;
    var min = parseInt(m[2], 10);
    var sec = parseInt(m[3], 10);
    var ms = m[4] ? parseInt((m[4] + "00").slice(0, 3), 10) : 0;
    return h * 3600 + min * 60 + sec + ms / 1000;
  }

  function parseWebVtt(raw) {
    var text = String(raw || "").replace(/^\uFEFF/, "").replace(/\r\n?/g, "\n");
    var blocks = text.split(/\n{2,}/);
    var meta = null;
    var cues = [];

    for (var i = 0; i < blocks.length; i++) {
      var block = blocks[i].trim();
      if (!block) continue;
      if (block.indexOf("WEBVTT") === 0) {
        var noteLine = block.match(/NOTE\s+velvet\s+([^\n]+)/);
        if (noteLine) meta = parseVelvetNote(noteLine[1]);
        continue;
      }
      if (block.indexOf("NOTE") === 0) {
        var mNote = block.match(/NOTE\s+velvet\s+([^\n]+)/);
        if (mNote) meta = parseVelvetNote(mNote[1]);
        continue;
      }
      var lines = block.split("\n");
      var timeIdx = -1;
      for (var j = 0; j < lines.length; j++) {
        if (lines[j].indexOf("-->") >= 0) {
          timeIdx = j;
          break;
        }
      }
      if (timeIdx < 0) continue;
      var parts = lines[timeIdx].split("-->");
      if (parts.length < 2) continue;
      var start = parseVttTime(parts[0]);
      var rightTokens = parts[1].trim().split(/\s+/);
      var end = parseVttTime(rightTokens[0]);
      if (!isFinite(start) || !isFinite(end) || end <= start) continue;

      var top = false;
      for (var k = 1; k < rightTokens.length; k++) {
        var lm = rightTokens[k].match(/^line:(\d+(?:\.\d+)?)%?$/);
        if (lm && parseFloat(lm[1]) <= 25) top = true;
      }
      var body = lines.slice(timeIdx + 1).join("\n").trim();
      if (!body) continue;
      if (body.length > MAX_CUE_TEXT_LEN) body = body.slice(0, MAX_CUE_TEXT_LEN);
      cues.push({ start: start, end: end, text: body, top: top });
    }
    return { meta: meta, cues: cues };
  }

  function parseVelvetNote(line) {
    var fromM = line.match(/from=([0-9.]+)/);
    var untilM = line.match(/until=([0-9.]+)/);
    var compM = line.match(/complete=([01])/);
    if (!fromM || !untilM) return null;
    return {
      from: parseFloat(fromM[1]),
      until: parseFloat(untilM[1]),
      complete: compM ? compM[1] === "1" : false
    };
  }

  function mergeCoveredRanges(ranges, from, until) {
    if (!isFinite(from) || !isFinite(until) || until <= from) return ranges.slice();
    var next = ranges.concat([[from, until]]).sort(function (a, b) { return a[0] - b[0]; });
    var merged = [];
    for (var i = 0; i < next.length; i++) {
      var cur = next[i];
      if (!merged.length || cur[0] > merged[merged.length - 1][1] + 0.5) {
        merged.push([cur[0], cur[1]]);
      } else if (cur[1] > merged[merged.length - 1][1]) {
        merged[merged.length - 1][1] = cur[1];
      }
    }
    return merged;
  }

  function isTimeCovered(ranges, t) {
    for (var i = 0; i < ranges.length; i++) {
      if (t >= ranges[i][0] - 0.1 && t <= ranges[i][1] + 0.1) return true;
    }
    return false;
  }

  function activeCuesAt(cues, t) {
    var active = [];
    for (var i = 0; i < cues.length; i++) {
      var c = cues[i];
      if (c.start <= t && t < c.end) {
        active.push(c);
        if (active.length >= 4) break;
      }
    }
    return active;
  }

  function isSfxLine(text) {
    var trimmed = String(text || "").replace(/<[^>]+>/g, "").trim();
    if (!trimmed) return false;
    return (/^\[.*\]$/.test(trimmed) || /^\(.*\)$/.test(trimmed) || /^♪.*♪$/.test(trimmed));
  }

  // Safe DOM renderer supporting <i>, <b>, <u>, [SFX] styling, and per-line spans (zero innerHTML).
  function renderCueTextInto(doc, el, rawText, speakerSfx) {
    while (el.firstChild) el.removeChild(el.firstChild);
    var lines = String(rawText || "").split("\n");
    for (var li = 0; li < lines.length; li++) {
      var lineText = lines[li];
      var lineWrap = doc.createElement("div");
      lineWrap.className = "caption-line-row";
      var lineSpan = doc.createElement("span");
      lineSpan.className = "caption-line" + (speakerSfx && isSfxLine(lineText) ? " caption-sfx" : "");

      var segs = lineText.split(/(<\/?(?:i|b|u)>)/gi);
      var italic = false;
      var bold = false;
      var under = false;
      for (var si = 0; si < segs.length; si++) {
        var tok = segs[si];
        if (!tok) continue;
        var low = tok.toLowerCase();
        if (low === "<i>") { italic = true; continue; }
        if (low === "</i>") { italic = false; continue; }
        if (low === "<b>") { bold = true; continue; }
        if (low === "</b>") { bold = false; continue; }
        if (low === "<u>") { under = true; continue; }
        if (low === "</u>") { under = false; continue; }
        var clean = tok.replace(/<[^>]+>/g, "");
        if (!clean) continue;
        if (italic || bold || under) {
          var node = doc.createElement(italic ? "em" : (bold ? "strong" : "span"));
          if (bold && italic) node.style.fontWeight = "700";
          if (under) node.style.textDecoration = "underline";
          node.textContent = clean;
          lineSpan.appendChild(node);
        } else {
          lineSpan.appendChild(doc.createTextNode(clean));
        }
      }
      lineWrap.appendChild(lineSpan);
      el.appendChild(lineWrap);
    }
  }

  function CaptionsEngine(opts) {
    this.opts = opts || {};
    this.container = opts && opts.container ? opts.container : null;
    this.topEl = opts && opts.topEl ? opts.topEl : null;
    this.bottomEl = opts && opts.bottomEl ? opts.bottomEl : null;
    this.fetcher = opts && opts.fetcher ? opts.fetcher : null;

    this.tracks = [];
    this.activeTrackId = null; // null = Off; number 0..N = track id
    this.userPinned = false;
    this.useOriginalTiming = false;
    this.cues = [];
    this.covered = [];
    this.complete = false;
    this._playGen = 0;
    this._trackGen = 0;
    this._inFlight = null;
    this._abort = null;
    this._lastRenderedKey = "";
    this._lastPokeSec = -999;

    this.style = "cinema";
    this.opacity = "default";
    this.size = "default";
    this.color = "white";
    this.position = "default";
    this.streamStyling = "velvet";
    this.speakerSfx = true;
    this.defaultMode = "on";
    this._safeRect = null;
    this._applyAttrs();
  }

  CaptionsEngine.prototype._applyAttrs = function () {
    if (!this.container) return;
    this.container.setAttribute("data-style", this.style);
    this.container.setAttribute("data-opacity", this.opacity);
    this.container.setAttribute("data-size", this.size);
    this.container.setAttribute("data-color", this.color);
    this.container.setAttribute("data-position", this.position);
    this.container.setAttribute("data-stream-styling", this.streamStyling);
    this.container.setAttribute("data-speaker-sfx", this.speakerSfx ? "on" : "off");
  };

  CaptionsEngine.prototype.resetForPlayback = function () {
    this._playGen += 1;
    this._trackGen += 1;
    this._cancelInFlight();
    this.tracks = [];
    this.activeTrackId = null;
    this.userPinned = false;
    this.useOriginalTiming = false;
    this.cues = [];
    this.covered = [];
    this.complete = false;
    this._lastPokeSec = -999;
    this._safeRect = null;
    if (this.container) {
      this.container.style.left = "";
      this.container.style.right = "";
      this.container.style.bottom = "";
      this.container.style.visibility = "";
    }
    this._clearDom();
  };

  CaptionsEngine.prototype._cancelInFlight = function () {
    if (this._abort) {
      try { this._abort.abort(); } catch (_) {}
      this._abort = null;
    }
    this._inFlight = null;
  };

  CaptionsEngine.prototype.setAppearance = function (styleOrObj, size, color) {
    if (styleOrObj && typeof styleOrObj === "object") {
      var o = styleOrObj;
      if (o.style) this.style = o.style;
      if (o.opacity) this.opacity = o.opacity;
      if (o.size) this.size = o.size === "medium" ? "default" : o.size;
      if (o.color) this.color = o.color;
      if (o.position) this.position = o.position;
      if (o.stream_styling) this.streamStyling = o.stream_styling;
      if (typeof o.speaker_sfx === "boolean") this.speakerSfx = o.speaker_sfx;
      if (o.default_mode) this.defaultMode = o.default_mode;
    } else {
      if (styleOrObj) this.style = styleOrObj;
      if (size) this.size = size === "medium" ? "default" : size;
      if (color) this.color = color;
    }
    this._applyAttrs();
    this._lastRenderedKey = "";
  };

  CaptionsEngine.prototype.setOsdLift = function (lifted) {
    if (this.container) {
      this.container.classList.toggle("osd-lifted", !!lifted);
    }
  };

  // Honor Zig's canonical `caption_safe_rect` (`{left, top, right, bottom, osd_visible, hidden}` in 1920x1080 px).
  CaptionsEngine.prototype.setSafeRect = function (rect) {
    this._safeRect = rect || null;
    if (!this.container) return;
    if (!rect) {
      this.container.style.left = "";
      this.container.style.right = "";
      this.container.style.bottom = "";
      this.container.style.visibility = "";
      return;
    }
    this.container.style.visibility = rect.hidden === true ? "hidden" : "";
    if (typeof rect.left === "number" && isFinite(rect.left)) {
      this.container.style.left = Math.max(0, Math.round(rect.left)) + "px";
    }
    if (typeof rect.right === "number" && isFinite(rect.right)) {
      var rightInset = Math.max(0, Math.round(1920 - rect.right));
      this.container.style.right = rightInset + "px";
    }
    if (typeof rect.bottom === "number" && isFinite(rect.bottom)) {
      var bottomInset = Math.max(0, Math.round(1080 - rect.bottom));
      this.container.style.bottom = bottomInset + "px";
    }
  };

  CaptionsEngine.prototype.setOriginalTiming = function (useOriginal, currentTimeSecs) {
    var next = !!useOriginal;
    if (next === this.useOriginalTiming) return Promise.resolve();
    this.useOriginalTiming = next;
    if (this.activeTrackId === null) return Promise.resolve();
    return this.selectTrack(this.activeTrackId, currentTimeSecs, false);
  };

  // Apply Brain /tracks manifest (handles both Phase 1 embedded and Phase 2 externals).
  // Honors auto_subtitle including id === 0 and explicit null, unless user pinned a choice.
  CaptionsEngine.prototype.applyManifest = function (manifest, currentTimeSecs) {
    if (!manifest) return;
    this.tracks = Array.isArray(manifest.subtitles) ? manifest.subtitles : [];
    if (!this.userPinned) {
      if (this.defaultMode === "off") {
        if (this.activeTrackId !== null) this.selectTrack(null, currentTimeSecs, false);
        return;
      }
      if (Object.prototype.hasOwnProperty.call(manifest, "auto_subtitle")) {
        var nextAuto = manifest.auto_subtitle;
        if (this.defaultMode === "forced_only" && nextAuto !== null) {
          // Only auto-select forced/signs tracks when user chose Forced Only
          var forcedId = null;
          for (var i = 0; i < this.tracks.length; i++) {
            var tr = this.tracks[i];
            if (tr && (tr.forced || /forced|signs/i.test(String(tr.label || "")))) {
              forcedId = tr.id;
              break;
            }
          }
          nextAuto = forcedId;
        }
        if (nextAuto !== this.activeTrackId) {
          this.selectTrack(nextAuto, currentTimeSecs, false);
        }
      }
    }
  };

  CaptionsEngine.prototype.selectTrack = function (trackId, currentTimeSecs, isUserChoice) {
    if (isUserChoice) this.userPinned = true;
    this._trackGen += 1;
    this._cancelInFlight();
    this.cues = [];
    this.covered = [];
    this.complete = false;
    this._lastPokeSec = -999;
    this._clearDom();

    if (trackId === null || trackId === undefined || trackId === "off") {
      this.activeTrackId = null;
      return Promise.resolve();
    }
    var numId = typeof trackId === "number" ? trackId : parseInt(String(trackId), 10);
    var found = null;
    for (var i = 0; i < this.tracks.length; i++) {
      if (this.tracks[i].id === numId || String(this.tracks[i].id) === String(trackId)) {
        found = this.tracks[i];
        break;
      }
    }
    if (!found) {
      this.activeTrackId = null;
      return Promise.resolve();
    }
    this.activeTrackId = found.id;
    return this.poke(typeof currentTimeSecs === "number" ? currentTimeSecs : 0, true);
  };

  CaptionsEngine.prototype.getActiveTrack = function () {
    if (this.activeTrackId === null) return null;
    for (var i = 0; i < this.tracks.length; i++) {
      if (this.tracks[i].id === this.activeTrackId) return this.tracks[i];
    }
    return null;
  };

  CaptionsEngine.prototype.poke = function (currentTimeSecs, force) {
    var track = this.getActiveTrack();
    if (!track || !this.fetcher) return Promise.resolve();
    var t = Math.max(0, isFinite(currentTimeSecs) ? currentTimeSecs : 0);
    if (this.complete) return Promise.resolve();
    if (!force && Math.abs(t - this._lastPokeSec) < 0.9) return Promise.resolve();
    this._lastPokeSec = t;

    var needNow = !isTimeCovered(this.covered, t);
    var needAhead = !isTimeCovered(this.covered, t + LOOKAHEAD_SECS);
    if (!needNow && !needAhead) return Promise.resolve();
    if (this._inFlight) {
      if (!force) return this._inFlight;
      this._cancelInFlight();
    }

    var reqFrom = needNow ? t : (t + LOOKAHEAD_SECS);
    var playGen = this._playGen;
    var trackGen = this._trackGen;
    var ctrl = typeof AbortController !== "undefined" ? new AbortController() : null;
    this._abort = ctrl;
    var self = this;

    var vttUrl = track.vtt_url;
    if (this.useOriginalTiming && vttUrl) {
      vttUrl += (vttUrl.indexOf("?") >= 0 ? "&" : "?") + "original=1";
    }

    var p = Promise.resolve()
      .then(function () {
        return self.fetcher(vttUrl, reqFrom, ctrl ? ctrl.signal : undefined);
      })
      .then(function (rawVtt) {
        if (playGen !== self._playGen || trackGen !== self._trackGen) return;
        self._ingestVtt(rawVtt, reqFrom);
        self.renderAt(t);
      })
      .catch(function () {})
      .then(function () {
        if (self._abort === ctrl) self._abort = null;
        if (self._inFlight === p) self._inFlight = null;
      });
    this._inFlight = p;
    return p;
  };

  CaptionsEngine.prototype._ingestVtt = function (rawVtt, reqFrom) {
    var parsed = parseWebVtt(rawVtt);
    if (parsed.meta) {
      if (parsed.meta.complete) this.complete = true;
      if (parsed.meta.until > parsed.meta.from) {
        this.covered = mergeCoveredRanges(this.covered, parsed.meta.from, parsed.meta.until);
      }
    } else if (parsed.cues.length > 0) {
      this.complete = true;
    }
    if (!parsed.cues.length) return;

    var seen = {};
    var combined = [];
    var all = this.cues.concat(parsed.cues);
    for (var i = 0; i < all.length; i++) {
      var c = all[i];
      var key = c.start.toFixed(3) + "|" + c.end.toFixed(3) + "|" + (c.top ? "T" : "B") + "|" + c.text;
      if (seen[key]) continue;
      seen[key] = true;
      combined.push(c);
    }
    combined.sort(function (a, b) { return a.start - b.start; });
    if (combined.length > MAX_CUES_RETAINED) {
      var anchor = typeof reqFrom === "number" ? reqFrom : 0;
      var pruned = combined.filter(function (c) { return c.end >= anchor - 120; });
      combined = pruned.length > MAX_CUES_RETAINED ? pruned.slice(0, MAX_CUES_RETAINED) : pruned;
    }
    this.cues = combined;
    this._lastRenderedKey = "";
  };

  CaptionsEngine.prototype._clearDom = function () {
    this._lastRenderedKey = "";
    if (this.topEl) {
      while (this.topEl.firstChild) this.topEl.removeChild(this.topEl.firstChild);
      this.topEl.hidden = true;
    }
    if (this.bottomEl) {
      while (this.bottomEl.firstChild) this.bottomEl.removeChild(this.bottomEl.firstChild);
      this.bottomEl.hidden = true;
    }
  };

  CaptionsEngine.prototype.renderAt = function (t) {
    var active = this.activeTrackId === null ? [] : activeCuesAt(this.cues, t);
    var topLines = [];
    var bottomLines = [];
    for (var i = 0; i < active.length; i++) {
      if (active[i].top) topLines.push(active[i].text);
      else bottomLines.push(active[i].text);
    }
    var key = topLines.join("\n") + "\u0000" + bottomLines.join("\n");
    if (key !== this._lastRenderedKey) {
      this._lastRenderedKey = key;
      var doc = this.container ? this.container.ownerDocument : (typeof document !== "undefined" ? document : null);
      if (doc && this.topEl) {
        if (topLines.length) {
          renderCueTextInto(doc, this.topEl, topLines.join("\n"), this.speakerSfx);
          this.topEl.hidden = false;
        } else {
          this.topEl.hidden = true;
        }
      }
      if (doc && this.bottomEl) {
        if (bottomLines.length) {
          renderCueTextInto(doc, this.bottomEl, bottomLines.join("\n"), this.speakerSfx);
          this.bottomEl.hidden = false;
        } else {
          this.bottomEl.hidden = true;
        }
      }
    }
    return { top: topLines, bottom: bottomLines };
  };

  var exported = {
    CaptionsEngine: CaptionsEngine,
    parseWebVtt: parseWebVtt,
    mergeCoveredRanges: mergeCoveredRanges,
    activeCuesAt: activeCuesAt
  };
  if (typeof module !== "undefined" && module.exports) {
    module.exports = exported;
  } else {
    root.VelvetCaptions = exported;
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
