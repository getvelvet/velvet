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
  var KEEP_BEHIND_SECS = 120;
  var MAX_CUE_TEXT_LEN = 512;
  var LOOKAHEAD_SECS = 28.0;
  // `complete=1` says nothing follows the window. Whether anything precedes it is up to `from`.
  var END_OF_TITLE = 1e9;
  var MAX_SWAP_RETRIES = 8;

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

  // What is left of the covered ranges between `from` and `until`.
  function clipCoveredRanges(ranges, from, until) {
    var kept = [];
    for (var i = 0; i < ranges.length; i++) {
      var lo = Math.max(ranges[i][0], from);
      var hi = Math.min(ranges[i][1], until);
      if (hi > lo) kept.push([lo, hi]);
    }
    return kept;
  }

  // The range a window answers for. Without a note it is a whole file; without either it is
  // no answer at all.
  function windowRange(parsed) {
    if (!parsed.meta) return parsed.cues.length ? [0, END_OF_TITLE] : null;
    var until = parsed.meta.complete ? END_OF_TITLE : parsed.meta.until;
    return until > parsed.meta.from ? [parsed.meta.from, until] : null;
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
    this.variant = null;
    // `useOriginalTiming` and `variant` describe the cues on screen. What the viewer asked
    // for, by track id, outlives them: a new lease or a trip through Off never changes it.
    this._wantsOriginal = {};
    this._swap = null; // the timing change still being loaded
    this._now = 0;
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
    this._dropSwap();
    this._cancelInFlight();
    this._wantsOriginal = {};
    this._now = 0;
    this.tracks = [];
    this.activeTrackId = null;
    this.userPinned = false;
    this.useOriginalTiming = false;
    this.variant = null;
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

  CaptionsEngine.prototype.prefersOriginal = function () {
    return !!this._wantsOriginal[this.activeTrackId];
  };

  CaptionsEngine.prototype._dropSwap = function () {
    var swap = this._swap;
    if (!swap) return;
    this._swap = null;
    clearTimeout(swap.timer);
    swap.done(false);
  };

  // Keep the current cues visible until a window that covers the playhead arrives. Resolves true
  // once it has, however many tries that takes, or false when another choice replaces it.
  CaptionsEngine.prototype.swapTiming = function (variant, original, t) {
    var self = this;
    this._dropSwap();
    if (!this.getActiveTrack() || !this.fetcher) return Promise.resolve(false);
    return new Promise(function (resolve) {
      self._swap = { variant: variant, original: !!original, tries: 0, timer: null, done: resolve };
      self._trySwap(t);
    });
  };

  // One try at the pending swap, at `t`. A seek calls this again for its new position.
  CaptionsEngine.prototype._trySwap = function (t) {
    var self = this;
    var swap = this._swap;
    var track = this.getActiveTrack();
    if (!track) {
      this._dropSwap();
      return Promise.resolve();
    }
    this._now = t;
    var generation = ++this._trackGen;
    this._cancelInFlight();
    clearTimeout(swap.timer);
    var url = track.vtt_url + (track.vtt_url.indexOf("?") >= 0 ? "&" : "?") +
      (swap.variant && !swap.original ? "v=" + encodeURIComponent(swap.variant) : "original=1");
    var ctrl = typeof AbortController !== "undefined" ? new AbortController() : null;
    this._abort = ctrl;
    var attempt = this.fetcher(url, t, ctrl ? ctrl.signal : undefined).then(function (raw) {
      if (!/^WEBVTT/.test(raw)) return null;
      var parsed = parseWebVtt(raw);
      var range = windowRange(parsed);
      // An answer for somewhere else would blank the line on screen, and so would one that ends
      // just before it: no margin here.
      var covers = range && range[0] <= self._now && self._now < range[1];
      return covers ? { raw: raw, parsed: parsed } : null;
    }).catch(function () { return null; }).then(function (loaded) {
      if (generation !== self._trackGen || self._swap !== swap || self._inFlight !== attempt) return;
      self._abort = null;
      self._inFlight = null;
      if (!loaded) {
        if (swap.tries >= MAX_SWAP_RETRIES) return; // the next seek asks again
        swap.timer = setTimeout(function () {
          if (self._swap === swap) self._trySwap(self._now);
        }, Math.min(8000, 1000 * Math.pow(2, swap.tries)));
        swap.tries += 1;
        return;
      }
      self._swap = null;
      self.cues = [];
      self.covered = [];
      self.complete = false;
      self.variant = swap.variant;
      self.useOriginalTiming = swap.variant ? swap.original : self.prefersOriginal();
      self._ingestVtt(loaded.raw, t, loaded.parsed);
      self.renderAt(self._now);
      swap.done(true);
    });
    this._inFlight = attempt;
    return attempt;
  };

  CaptionsEngine.prototype.setOriginalTiming = function (useOriginal, currentTimeSecs) {
    if (this.activeTrackId !== null) this._wantsOriginal[this.activeTrackId] = !!useOriginal;
    var variant = this._swap ? this._swap.variant : this.variant;
    if (variant) return this.swapTiming(variant, !!useOriginal, currentTimeSecs);
    return this.selectTrack(this.activeTrackId, currentTimeSecs, false);
  };

  // Apply Brain /tracks manifest (handles both Phase 1 embedded and Phase 2 externals).
  // Honors auto_subtitle including id === 0 and explicit null, unless user pinned a choice.
  CaptionsEngine.prototype.applyManifest = function (manifest, currentTimeSecs) {
    if (!manifest) return;
    var previous = this.getActiveTrack();
    this.tracks = Array.isArray(manifest.subtitles) ? manifest.subtitles : [];
    var active = this.getActiveTrack();
    if (previous && active && previous.sync_id !== active.sync_id) {
      // The same track id can acquire a new clock after an audio switch.
      this._trackGen += 1;
      this._dropSwap();
      this._cancelInFlight();
      if (this.variant && !this.useOriginalTiming) this.swapTiming(null, true, currentTimeSecs);
      else this.variant = null;
    }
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
    if (String(this.activeTrackId) !== String(trackId)) this.variant = null;
    this._trackGen += 1;
    this._dropSwap();
    this._cancelInFlight();
    this.cues = [];
    this.covered = [];
    this.complete = false;
    this._lastPokeSec = -999;
    this._clearDom();

    if (trackId === null || trackId === undefined || trackId === "off") {
      this.activeTrackId = null;
      this.useOriginalTiming = false;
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
      this.useOriginalTiming = false;
      return Promise.resolve();
    }
    this.activeTrackId = found.id;
    this.useOriginalTiming = this.prefersOriginal();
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
    this._now = t;
    // The replacement window has to cover where the viewer is now.
    if (this._swap && force) return this._trySwap(t);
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
    if (this.variant && !this.useOriginalTiming && vttUrl) {
      vttUrl += (vttUrl.indexOf("?") >= 0 ? "&" : "?") + "v=" + encodeURIComponent(this.variant);
    } else if (this.useOriginalTiming && vttUrl) {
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

  CaptionsEngine.prototype._ingestVtt = function (rawVtt, reqFrom, parsed) {
    parsed = parsed || parseWebVtt(rawVtt);
    var range = windowRange(parsed);
    if (range) this.covered = mergeCoveredRanges(this.covered, range[0], range[1]);
    this._updateComplete();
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
      // Forgetting cues forgets that their time was covered, so a seek there loads them again.
      var keepFrom = (typeof reqFrom === "number" ? reqFrom : 0) - KEEP_BEHIND_SECS;
      var keepUntil = END_OF_TITLE;
      var kept = combined.filter(function (c) { return c.end >= keepFrom; });
      if (kept.length === combined.length) keepFrom = 0;
      if (kept.length > MAX_CUES_RETAINED) {
        keepUntil = kept[MAX_CUES_RETAINED].start;
        kept = kept.slice(0, MAX_CUES_RETAINED);
      }
      combined = kept;
      this.covered = clipCoveredRanges(this.covered, keepFrom, keepUntil);
      this._updateComplete();
    }
    this.cues = combined;
    this._lastRenderedKey = "";
  };

  // Every second of the title is held, so nothing is left to ask for.
  CaptionsEngine.prototype._updateComplete = function () {
    this.complete = this.covered.length === 1 && this.covered[0][0] <= 0.5 && this.covered[0][1] >= END_OF_TITLE;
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
    this._now = t;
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
