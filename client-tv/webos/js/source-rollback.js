// Remembers the source a manual switch replaced until the new one proves itself, and decides
// when to go back to it (strict ES5). Pure state: app.js samples the player into tick(),
// reports failures and acts on the returned effect. SourceRollback.kt is the same machine;
// both replay testdata/contract/source_rollback.json.
//
// One revert at most: the restored source is never armed.
(function (root) {
  "use strict";

  var TICK_MS = 500;
  var PROVE_MS = 5000;
  var STALL_MS = 25000;
  // A sampling gap longer than this was the TV sleeping, not the source stalling.
  var MAX_GAP_MS = 2000;
  var SEEK_SLACK_MS = 1000;
  var SEASON_OFFER = ["season_choice", "season_pin", "season_revision", "season_work", "season_pick"];

  var NOTICES = {
    decode: "That source couldn't play. Back to your previous one.",
    start: "That source didn't start. Back to your previous one.",
    failed: "Couldn't restore your previous source. Hold OK for other sources."
  };

  function SourceRollback() {
    this.state = "idle"; // idle | starting | proving | suspended | reverting
    this.saved = null;
    this.reason = "start";
    // Changes at every arm and end, so a late reply can tell it is no longer wanted.
    this.token = 0;
    this._savedLocal = false;
    this._restarted = false;
    this._lastNow = 0;
    this._lastPos = 0;
    this._idle = 0;
    this._proved = 0;
  }

  SourceRollback.prototype.armed = function () {
    return this.state === "starting" || this.state === "proving" || this.state === "suspended";
  };

  SourceRollback.prototype.active = function () {
    return this.state !== "idle";
  };

  // The new source starts now. `local`: `saved` plays without the internet.
  SourceRollback.prototype.arm = function (saved, local, nowMs) {
    this.token += 1;
    this.saved = saved;
    this._savedLocal = !!local;
    this._restarted = false;
    this._start(nowMs);
  };

  SourceRollback.prototype._start = function (nowMs) {
    this.state = "starting";
    this._lastNow = nowMs;
    this._idle = 0;
    this._proved = 0;
  };

  // One player sample. `frame`: the current item has shown video. `playing`: it is meant to
  // be advancing (not paused, not hidden); both clocks freeze otherwise.
  SourceRollback.prototype.tick = function (nowMs, positionMs, frame, playing) {
    var elapsed = Math.max(0, Math.min(MAX_GAP_MS, nowMs - this._lastNow));
    var moved = positionMs - this._lastPos;
    this._lastNow = nowMs;
    this._lastPos = positionMs;
    if (this.state === "reverting" && this._restarted) {
      if (playing) this._idle += elapsed;
      if (!frame && this._idle < STALL_MS) return "none";
      this._end();
      return frame ? "restored" : "failed";
    }
    if (!playing || (this.state !== "starting" && this.state !== "proving")) return "none";
    if (this.state === "starting" && frame) {
      this.state = "proving";
      this._idle = 0;
      return "none";
    }
    if (this.state === "proving" && moved !== 0) {
      this._idle = 0;
      // A seek moves the position too, by more than the clock did.
      if (moved > 0 && moved <= elapsed + SEEK_SLACK_MS) this._proved += Math.min(moved, elapsed);
      if (this._proved >= PROVE_MS) this._end();
      return "none";
    }
    this._idle += elapsed;
    if (this._idle < STALL_MS) return "none";
    this.state = "suspended";
    return "check_outage";
  };

  // The outage classifier holds the player: nothing is on trial until it answers.
  SourceRollback.prototype.suspend = function () {
    if (this.armed()) this.state = "suspended";
  };

  // The held source plays again, from the start of its trial, or of its wait for a picture.
  SourceRollback.prototype.resume = function (nowMs) {
    if (this.state === "suspended") this._start(nowMs);
    else this._idle = 0;
  };

  // A real outage. Only a local source is worth going back to without the internet.
  SourceRollback.prototype.outage = function (noInternet) {
    return this.state === "suspended" && noInternet && this._savedLocal ? this._revert("start") : "none";
  };

  // The source itself failed.
  SourceRollback.prototype.fail = function (reason) {
    if (this.armed()) return this._revert(reason);
    if (this.state !== "reverting") return "none";
    this._end();
    return "failed";
  };

  SourceRollback.prototype._revert = function (reason) {
    this.state = "reverting";
    this.reason = reason;
    return "revert";
  };

  // `saved` is in the player and has yet to show a frame. It gets as long as the source it
  // stands in for did.
  SourceRollback.prototype.restarting = function () {
    if (this.state !== "reverting") return;
    this._restarted = true;
    this._idle = 0;
  };

  // Back, Stop, another pick, title or viewer, or another screen: nothing is owed any more.
  SourceRollback.prototype.cancel = function () {
    if (this.active()) this._end();
  };

  SourceRollback.prototype._end = function () {
    this.token += 1;
    this.state = "idle";
    this.saved = null;
    this._restarted = false;
  };

  // Would both candidates open the same file? Unknown is never "same".
  function sameSource(a, b) {
    function text(c, key) {
      return c && typeof c[key] === "string" ? c[key].trim().toLowerCase() : "";
    }
    var hashA = text(a, "info_hash");
    var hashB = text(b, "info_hash");
    if (hashA && hashB) {
      var fileA = a.file_idx == null ? null : a.file_idx;
      var fileB = b.file_idx == null ? null : b.file_idx;
      return hashA === hashB && fileA === fileB &&
        (text(a, "debrid_provider") || text(a, "provider")) === (text(b, "debrid_provider") || text(b, "provider"));
    }
    var idA = a && (a.id || a.direct_url);
    return !!idA && idA === (b && (b.id || b.direct_url));
  }

  function canArm(rendered, replayable, sameUnit, isSameSource) {
    return !!rendered && !!replayable && !!sameUnit && !isSameSource;
  }

  // A season offer lapses minutes after its list was made; the file it chose does not.
  function savedCandidate(candidate) {
    if (!candidate) return null;
    var out = {};
    Object.keys(candidate).forEach(function (key) {
      if (SEASON_OFFER.indexOf(key) < 0) out[key] = candidate[key];
    });
    return out;
  }

  SourceRollback.TICK_MS = TICK_MS;
  SourceRollback.PROVE_MS = PROVE_MS;
  SourceRollback.STALL_MS = STALL_MS;
  SourceRollback.MAX_GAP_MS = MAX_GAP_MS;
  SourceRollback.NOTICES = NOTICES;
  SourceRollback.sameSource = sameSource;
  SourceRollback.canArm = canArm;
  SourceRollback.savedCandidate = savedCandidate;

  root.VelvetSourceRollback = SourceRollback;
  if (typeof module !== "undefined" && module.exports) module.exports = SourceRollback;
})(typeof globalThis !== "undefined" ? globalThis : this);
