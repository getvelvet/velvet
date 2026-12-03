// Velvet Windowed WebVTT Caption Engine for Direct-Play Smart TVs (LG webOS / Tizen).
// - Parses NOTE velvet from= until= complete= windowed ranges & merges covered spans.
// - Playback/track/seek generations + AbortController prevent stale overwrites.
// - Overlap-aware active cue selection keeps top signs (line:6%) visible alongside dialogue.
// - Zero innerHTML: renders italics and line breaks using safe DOM nodes.
// - Supports all 4 Android TV Projection Glass styles (minimal default, glass, cinema, high_contrast).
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

  // Safe DOM renderer supporting <i>...</i> and newlines without ever touching innerHTML.
  function renderCueTextInto(doc, el, rawText) {
    while (el.firstChild) el.removeChild(el.firstChild);
    var lines = String(rawText || "").split("\n");
    for (var li = 0; li < lines.length; li++) {
      if (li > 0) el.appendChild(doc.createElement("br"));
      var segs = lines[li].split(/(<\/?i>)/gi);
      var italic = false;
      for (var si = 0; si < segs.length; si++) {
        var tok = segs[si];
        if (!tok) continue;
        if (/^<i>$/i.test(tok)) { italic = true; continue; }
        if (/^<\/i>$/i.test(tok)) { italic = false; continue; }
        var clean = tok.replace(/<[^>]+>/g, "");
        if (!clean) continue;
        if (italic) {
          var em = doc.createElement("em");
          em.textContent = clean;
          el.appendChild(em);
        } else {
          el.appendChild(doc.createTextNode(clean));
        }
      }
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
    this.cues = [];
    this.covered = [];
    this.complete = false;
    this._playGen = 0;
    this._trackGen = 0;
    this._inFlight = null;
    this._abort = null;
    this._lastRenderedKey = "";
    this._lastPokeSec = -999;
    this.style = "minimal";
    this.size = "medium";
    this.color = "white";
  }

  CaptionsEngine.prototype.resetForPlayback = function () {
    this._playGen += 1;
    this._trackGen += 1;
    this._cancelInFlight();
    this.tracks = [];
    this.activeTrackId = null;
    this.userPinned = false;
    this.cues = [];
    this.covered = [];
    this.complete = false;
    this._lastPokeSec = -999;
    this._clearDom();
  };

  CaptionsEngine.prototype._cancelInFlight = function () {
    if (this._abort) {
      try { this._abort.abort(); } catch (_) {}
      this._abort = null;
    }
    this._inFlight = null;
  };

  CaptionsEngine.prototype.setAppearance = function (style, size, color) {
    if (style) this.style = style;
    if (size) this.size = size;
    if (color) this.color = color;
    if (this.container) {
      this.container.setAttribute("data-style", this.style);
      this.container.setAttribute("data-size", this.size);
      this.container.setAttribute("data-color", this.color);
    }
  };

  CaptionsEngine.prototype.setOsdLift = function (lifted) {
    if (this.container) {
      this.container.classList.toggle("osd-lifted", !!lifted);
    }
  };

  // Apply Brain /tracks manifest (handles both Phase 1 embedded and Phase 2 externals).
  // Honors auto_subtitle including id === 0 and explicit null, unless user pinned a choice.
  CaptionsEngine.prototype.applyManifest = function (manifest, currentTimeSecs) {
    if (!manifest) return;
    this.tracks = Array.isArray(manifest.subtitles) ? manifest.subtitles : [];
    if (!this.userPinned && Object.prototype.hasOwnProperty.call(manifest, "auto_subtitle")) {
      var nextAuto = manifest.auto_subtitle;
      if (nextAuto !== this.activeTrackId) {
        this.selectTrack(nextAuto, currentTimeSecs, false);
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
      if (this.tracks[i].id === numId) {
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

    var p = Promise.resolve()
      .then(function () {
        return self.fetcher(track.vtt_url, reqFrom, ctrl ? ctrl.signal : undefined);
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
    combined.sort(function (a, b) { return a.start - b.start || a.end - b.end; });
    if (combined.length > MAX_CUES_RETAINED) {
      // Retain window closest to reqFrom so long movies never grow unboundedly on 1.2 GB TVs.
      var keepFrom = Math.max(0, reqFrom - 120);
      combined = combined.filter(function (c) { return c.end >= keepFrom; }).slice(0, MAX_CUES_RETAINED);
    }
    this.cues = combined;
  };

  CaptionsEngine.prototype._clearDom = function () {
    this._lastRenderedKey = "";
    if (this.topEl) {
      this.topEl.textContent = "";
      this.topEl.hidden = true;
    }
    if (this.bottomEl) {
      this.bottomEl.textContent = "";
      this.bottomEl.hidden = true;
    }
  };

  CaptionsEngine.prototype.renderAt = function (t) {
    if (this.activeTrackId === null) {
      this._clearDom();
      return { top: [], bottom: [] };
    }
    var active = activeCuesAt(this.cues, t);
    var top = [];
    var bottom = [];
    for (var i = 0; i < active.length; i++) {
      if (active[i].top) top.push(active[i].text);
      else bottom.push(active[i].text);
    }
    var key = top.join("\n") + "||" + bottom.join("\n");
    if (key !== this._lastRenderedKey) {
      this._lastRenderedKey = key;
      var doc = this.container ? this.container.ownerDocument : null;
      if (doc && this.topEl) {
        if (top.length) {
          renderCueTextInto(doc, this.topEl, top.join("\n"));
          this.topEl.hidden = false;
        } else {
          this.topEl.textContent = "";
          this.topEl.hidden = true;
        }
      }
      if (doc && this.bottomEl) {
        if (bottom.length) {
          renderCueTextInto(doc, this.bottomEl, bottom.join("\n"));
          this.bottomEl.hidden = false;
        } else {
          this.bottomEl.textContent = "";
          this.bottomEl.hidden = true;
        }
      }
    }
    return { top: top, bottom: bottom };
  };

  var exported = {
    CaptionsEngine: CaptionsEngine,
    parseWebVtt: parseWebVtt,
    mergeCoveredRanges: mergeCoveredRanges,
    isTimeCovered: isTimeCovered,
    activeCuesAt: activeCuesAt
  };
  if (typeof module !== "undefined" && module.exports) {
    module.exports = exported;
  } else {
    root.VelvetCaptions = exported;
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
