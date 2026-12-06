// Velvet Brain REST + WebSocket client for LG webOS (Sol 6.2 P1-hardened).
// - Probes /health WITHOUT credentials before attaching any stored bearer token.
// - Scopes stored TV bearer tokens and cached Home snapshots per verified brain_id.
// - Single monotonic WS generation prevents stale sockets/tickets from reviving old links.
// - Supports direct-play embedded MKV subtitle routes (/api/v1/streams/{pid}/tracks & /subs/{id}.vtt).
(function (root) {
  "use strict";

  var KEY_URL = "velvet_brain_url_v2";
  var KEY_BRAIN_ID = "velvet_brain_id_v2";
  var KEY_TOKENS = "velvet_tokens_by_brain_v2";
  var KEY_HOME_CACHE = "velvet_home_cache_v2";

  function readJson(key, fallback) {
    try {
      var raw = localStorage.getItem(key);
      return raw ? JSON.parse(raw) : fallback;
    } catch (_) {
      return fallback;
    }
  }

  function writeJson(key, value) {
    try {
      localStorage.setItem(key, JSON.stringify(value));
    } catch (_) {}
  }

  function normalizeBaseUrl(raw) {
    var s = String(raw || "").trim();
    if (!s) return "";
    if (!/^https?:\/\//i.test(s)) s = "http://" + s;
    s = s.replace(/\/+$/, "");
    try {
      var u = new URL(s);
      if (u.protocol !== "http:" && u.protocol !== "https:") return "";
      if (u.username || u.password) return "";
      return u.origin;
    } catch (_) {
      return "";
    }
  }

  function isSafeHttpUrl(raw) {
    try {
      var u = new URL(String(raw || ""));
      return (u.protocol === "http:" || u.protocol === "https:") && !u.username && !u.password;
    } catch (_) {
      return false;
    }
  }

  function BrainClient(opts) {
    this.opts = opts || {};
    this.baseUrl = normalizeBaseUrl(localStorage.getItem(KEY_URL) || "");
    this.brainId = localStorage.getItem(KEY_BRAIN_ID) || "";
    this.brainName = "";
    this.verifiedBrainId = "";
    this.deviceProfile = null;
    this.ws = null;
    this._wsGen = 0;
    this._wsTimer = null;
    this.connected = false;
    this.wsConnected = false;
    this.requireAuth = false;
    this.onEvent = null;
    this.onStatus = null;
    this._mediaIndex = Object.create(null);
  }

  function inferKindFromMediaId(mediaId, season, episode) {
    var s = String(mediaId || "");
    if (s.indexOf("movie:") === 0) return "movie";
    if (s.indexOf("anime:") === 0 || s.indexOf("al:") === 0 || s.indexOf("work:") === 0) return "anime";
    if (s.indexOf("series:") === 0 || s.indexOf("tv:") === 0 || season != null || episode != null) return "series";
    return "movie";
  }

  function inferIdsFromMediaId(mediaId) {
    var s = String(mediaId || "");
    var m = /^(?:movie|series|tv|anime):(\d+)$/.exec(s);
    if (m) return { tmdb: parseInt(m[1], 10) };
    if (/^tt\d+$/.test(s)) return { imdb: s };
    return {};
  }

  function buildStreamResolvePayload(req, mediaMeta, deviceId) {
    var meta = mediaMeta || {};
    var mediaId = req.media_id || meta.id || "";
    var ids = req.ids || meta.ids || inferIdsFromMediaId(mediaId);
    var kind = req.kind || meta.kind || inferKindFromMediaId(mediaId, req.season, req.episode);
    var title = req.title || meta.title || "";
    var payload = {
      media_id: mediaId,
      ids: ids,
      kind: kind,
      title: title
    };
    var year = req.year != null ? req.year : meta.year;
    if (year != null) payload.year = year;
    if (req.season != null) payload.season = req.season;
    if (req.episode != null) payload.episode = req.episode;
    if (deviceId) payload.device_id = deviceId;
    if (req.preferred_audio_lang) payload.preferred_audio_lang = req.preferred_audio_lang;
    if (req.preferred_subtitle_lang) payload.preferred_subtitle_lang = req.preferred_subtitle_lang;
    if (req.audio_mode) payload.audio_mode = req.audio_mode;
    return payload;
  }

  BrainClient.prototype._indexMediaItem = function (item) {
    if (!item || typeof item !== "object" || !item.id) return;
    this._mediaIndex[String(item.id)] = {
      id: String(item.id),
      ids: item.ids || inferIdsFromMediaId(item.id),
      kind: item.kind || inferKindFromMediaId(item.id),
      title: item.title || "",
      year: item.year != null ? item.year : undefined
    };
  };

  BrainClient.prototype._indexMediaFromRaw = function (rawJson) {
    if (!rawJson) return;
    try {
      var data = JSON.parse(rawJson);
      if (!data || typeof data !== "object") return;
      if (Array.isArray(data.rails)) {
        for (var r = 0; r < data.rails.length; r++) {
          var railItems = data.rails[r] && data.rails[r].items;
          if (Array.isArray(railItems)) {
            for (var i = 0; i < railItems.length; i++) this._indexMediaItem(railItems[i]);
          }
        }
      }
      if (Array.isArray(data.items)) {
        for (var j = 0; j < data.items.length; j++) this._indexMediaItem(data.items[j]);
      }
      if (Array.isArray(data.results)) {
        for (var k = 0; k < data.results.length; k++) this._indexMediaItem(data.results[k]);
      }
      if (data.show && data.show.id) this._indexMediaItem(data.show);
      if (data.item && data.item.id) this._indexMediaItem(data.item);
      if (data.media && data.media.id) this._indexMediaItem(data.media);
      if (data.id && data.ids) this._indexMediaItem(data);
    } catch (_) {}
  };

  BrainClient.prototype._tokenMap = function () {
    return readJson(KEY_TOKENS, {});
  };

  BrainClient.prototype.getBearerForVerifiedBrain = function () {
    if (!this.verifiedBrainId) return "";
    var map = this._tokenMap();
    return typeof map[this.verifiedBrainId] === "string" ? map[this.verifiedBrainId] : "";
  };

  BrainClient.prototype.saveBearer = function (brainId, token) {
    if (!brainId || !token) return;
    var map = this._tokenMap();
    map[brainId] = String(token);
    writeJson(KEY_TOKENS, map);
  };

  BrainClient.prototype.clearBearer = function (brainId) {
    var id = brainId || this.verifiedBrainId || this.brainId;
    if (!id) return;
    var map = this._tokenMap();
    delete map[id];
    writeJson(KEY_TOKENS, map);
  };

  BrainClient.prototype.getCachedHome = function () {
    if (!this.brainId) return null;
    var cache = readJson(KEY_HOME_CACHE, null);
    if (!cache || cache.brainId !== this.brainId || !cache.raw) return null;
    this._indexMediaFromRaw(cache.raw);
    return cache.raw;
  };

  BrainClient.prototype.saveCachedHome = function (rawJson) {
    if (!this.verifiedBrainId || !rawJson) return;
    writeJson(KEY_HOME_CACHE, { brainId: this.verifiedBrainId, raw: rawJson, ts: Date.now() });
  };

  BrainClient.prototype.setBaseUrl = function (rawUrl) {
    var norm = normalizeBaseUrl(rawUrl);
    this.disconnectWs();
    this.connected = false;
    this.verifiedBrainId = "";
    this.baseUrl = norm;
    try {
      if (norm) localStorage.setItem(KEY_URL, norm);
      else localStorage.removeItem(KEY_URL);
    } catch (_) {}
  };

  BrainClient.prototype.resolveArtUrl = function (path, variant) {
    if (!path || !this.baseUrl) return "";
    var s = String(path).trim();
    if (!s) return "";
    if (/^https?:\/\//i.test(s)) return isSafeHttpUrl(s) ? s : "";
    if (s.indexOf("/api/v1/artwork/") === 0) return this.baseUrl + s;
    if (s.charAt(0) === "/") {
      var v = variant || "poster";
      var clean = s.replace(/^\/+/, "");
      return this.baseUrl + "/api/v1/artwork/" + encodeURIComponent(v) + "/" + encodeURIComponent(clean);
    }
    return this.baseUrl + "/api/v1/artwork/" + encodeURIComponent(variant || "poster") + "/" + encodeURIComponent(s);
  };

  BrainClient.prototype._headers = function (extra, attachAuth) {
    var h = Object.assign({}, extra || {});
    if (attachAuth !== false) {
      var tok = this.getBearerForVerifiedBrain();
      if (tok) h.Authorization = "Bearer " + tok;
    }
    return h;
  };

  // Unauthenticated /health probe: verifies brain_id BEFORE any bearer is ever sent.
  BrainClient.prototype.probeHealth = function (candidateUrl, timeoutMs) {
    var norm = normalizeBaseUrl(candidateUrl || this.baseUrl);
    if (!norm) return Promise.reject(new Error("Invalid Brain address"));
    var ctrl = typeof AbortController !== "undefined" ? new AbortController() : null;
    var timer = ctrl ? setTimeout(function () { ctrl.abort(); }, timeoutMs || 3500) : null;
    return fetch(norm + "/health", {
      method: "GET",
      signal: ctrl ? ctrl.signal : undefined
    })
      .then(function (r) {
        if (timer) clearTimeout(timer);
        if (!r.ok) throw new Error("Health HTTP " + r.status);
        return r.json();
      })
      .then(function (info) {
        if (!info || info.status !== "ok" || !info.brain_id) {
          throw new Error("Not a Velvet Brain");
        }
        return { url: norm, info: info };
      })
      .catch(function (err) {
        if (timer) clearTimeout(timer);
        throw err;
      });
  };

  BrainClient.prototype.connect = function (urlOverride, deviceProfile) {
    var self = this;
    if (deviceProfile) this.deviceProfile = deviceProfile;
    if (urlOverride) this.setBaseUrl(urlOverride);
    if (!this.baseUrl) return Promise.reject(new Error("No Brain address set"));

    return this.probeHealth(this.baseUrl, 4500).then(function (res) {
      self.verifiedBrainId = String(res.info.brain_id);
      self.brainId = self.verifiedBrainId;
      self.brainName = String(res.info.brain_name || "Velvet Brain");
      self.connected = true;
      try {
        localStorage.setItem(KEY_BRAIN_ID, self.verifiedBrainId);
      } catch (_) {}
      self._emitStatus();
      return self.registerDevice().catch(function (err) {
        if (err && err.status === 401) {
          self.requireAuth = true;
          self._emitStatus();
          return { needsPairing: true, health: res.info };
        }
        return { needsPairing: false, health: res.info };
      }).then(function (reg) {
        if (!reg || !reg.needsPairing) {
          self.connectWs();
        }
        return { health: res.info, needsPairing: !!(reg && reg.needsPairing) };
      });
    });
  };

  BrainClient.prototype.requestRaw = function (path, opts) {
    var self = this;
    if (!this.baseUrl) return Promise.reject(new Error("Brain not connected"));
    var o = opts || {};
    var url = path.indexOf("http") === 0 ? path : (this.baseUrl + path);
    return fetch(url, {
      method: o.method || "GET",
      headers: this._headers(o.headers, o.auth !== false),
      body: o.body,
      signal: o.signal
    }).then(function (r) {
      if (r.status === 401) {
        self.requireAuth = true;
        self._emitStatus();
      }
      if (!r.ok) {
        var err = new Error("HTTP " + r.status);
        err.status = r.status;
        throw err;
      }
      return r.text();
    });
  };

  BrainClient.prototype.requestJson = function (path, opts) {
    return this.requestRaw(path, opts).then(function (txt) {
      return JSON.parse(txt);
    });
  };

  BrainClient.prototype.registerDevice = function () {
    if (!this.deviceProfile) return Promise.resolve();
    return this.requestJson("/api/v1/devices/register", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(this.deviceProfile)
    });
  };

  BrainClient.prototype.enrollWithCode = function (pairCode, deviceProfile) {
    var self = this;
    var prof = deviceProfile || this.deviceProfile;
    if (!prof || !prof.device_id) return Promise.reject(new Error("Device profile missing"));
    return this.requestJson("/api/v1/pairing/exchange", {
      method: "POST",
      auth: false,
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        code: String(pairCode || "").trim(),
        role: "tv",
        device_id: prof.device_id,
        device_name: prof.name || "LG webOS TV"
      })
    }).then(function (res) {
      if (!res || !res.token) throw new Error("Enrollment returned no token");
      self.saveBearer(self.verifiedBrainId, res.token);
      self.requireAuth = false;
      return self.registerDevice().then(function () {
        self.connectWs();
        self._emitStatus();
        return res;
      });
    });
  };

  BrainClient.prototype.getHomeRaw = function () {
    var self = this;
    return this.requestRaw("/api/v1/home").then(function (txt) {
      self._indexMediaFromRaw(txt);
      self.saveCachedHome(txt);
      return txt;
    });
  };

  BrainClient.prototype.getFeedRaw = function (feedKey, page) {
    var self = this;
    var q = page > 0 ? ("?page=" + encodeURIComponent(String(page))) : "";
    return this.requestRaw("/api/v1/feed/" + encodeURIComponent(feedKey) + q).then(function (txt) {
      self._indexMediaFromRaw(txt);
      return txt;
    });
  };

  BrainClient.prototype.getDiscoveryRaw = function () {
    return this.requestRaw("/api/v1/discovery");
  };

  BrainClient.prototype.getSeriesRaw = function (tmdbId, season) {
    var self = this;
    var q = season ? ("?season=" + encodeURIComponent(String(season))) : "";
    return this.requestRaw("/api/v1/series/" + encodeURIComponent(String(tmdbId)) + q).then(function (txt) {
      self._indexMediaFromRaw(txt);
      return txt;
    });
  };

  BrainClient.prototype.getSeasonRaw = function (tmdbId, season) {
    return this.requestRaw("/api/v1/series/" + encodeURIComponent(String(tmdbId)) + "/season/" + encodeURIComponent(String(season)));
  };

  // `signal` (optional AbortSignal) lets the caller drop a superseded query mid-flight.
  BrainClient.prototype.searchRaw = function (query, signal) {
    var self = this;
    return this.requestRaw("/api/v1/search?q=" + encodeURIComponent(query), { signal: signal }).then(function (txt) {
      self._indexMediaFromRaw(txt);
      return txt;
    });
  };

  BrainClient.prototype.getMedia = function (mediaId) {
    var self = this;
    return this.requestJson("/api/v1/media/" + encodeURIComponent(mediaId)).then(function (data) {
      var item = (data && (data.item || data.media)) || data;
      self._indexMediaItem(item);
      return item;
    });
  };

  BrainClient.prototype.getConnectionsRaw = function (mediaId) {
    return this.requestRaw("/api/v1/media/" + encodeURIComponent(mediaId) + "/connections");
  };

  BrainClient.prototype.getConnectionWallRaw = function (kind, id) {
    return this.requestRaw("/api/v1/connections/" + encodeURIComponent(kind) + "/" + encodeURIComponent(id));
  };

  BrainClient.prototype.getPairingRaw = function () {
    return this.requestRaw("/api/v1/pairing");
  };

  BrainClient.prototype.setSaved = function (mediaId, kind, title, saved, workId) {
    var body = {
      media_id: mediaId,
      kind: kind || "movie",
      title: title || "",
      saved: !!saved
    };
    if (workId && workId > 0) body.work_id = workId;
    return this.requestJson("/api/v1/saved", { method: "POST", body: body });
  };

  // Lazy Brain release status (`GET /api/v1/system/update`, a cache-only read on the Brain).
  // Strict timeout, and deliberately NOT routed through requestRaw: a 401/404/offline answer
  // must never flip requireAuth or emit status, so failures stay invisible.
  BrainClient.prototype.getUpdateStatusRaw = function (timeoutMs) {
    if (!this.baseUrl || !this.connected) return Promise.reject(new Error("Brain not connected"));
    var ctrl = typeof AbortController !== "undefined" ? new AbortController() : null;
    var timer = ctrl ? setTimeout(function () { ctrl.abort(); }, timeoutMs || 4000) : null;
    function done() { if (timer) clearTimeout(timer); }
    return fetch(this.baseUrl + "/api/v1/system/update", {
      method: "GET",
      headers: this._headers(),
      cache: "no-store",
      signal: ctrl ? ctrl.signal : undefined
    }).then(function (r) {
      if (!r.ok) {
        done();
        throw new Error("HTTP " + r.status);
      }
      return r.text().then(function (txt) { done(); return txt; });
    }, function (err) {
      done();
      throw err;
    });
  };

  BrainClient.prototype.resolveStreamsRaw = function (req) {
    var self = this;
    var deviceId = this.deviceProfile ? this.deviceProfile.device_id : undefined;
    var mediaId = req && req.media_id ? String(req.media_id) : "";
    var cached = mediaId ? this._mediaIndex[mediaId] : null;
    var hasMeta = Boolean(req && req.ids && req.kind && req.title) || Boolean(cached && cached.ids && cached.title);
    var metaPromise = hasMeta || !mediaId
      ? Promise.resolve(cached)
      : this.getMedia(mediaId).catch(function () { return cached; });

    return metaPromise.then(function (meta) {
      var payload = buildStreamResolvePayload(req || {}, meta, deviceId);
      return self.requestRaw("/api/v1/streams/resolve", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(payload)
      });
    });
  };

  BrainClient.prototype.playStream = function (req) {
    var payload = Object.assign({}, req, {
      device_id: this.deviceProfile ? this.deviceProfile.device_id : undefined
    });
    return this.requestJson("/api/v1/streams/play", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(payload)
    });
  };

  BrainClient.prototype.releaseStream = function (leaseId) {
    if (!leaseId) return Promise.resolve();
    return this.requestRaw("/api/v1/streams/release", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ lease_id: leaseId })
    }).catch(function () {});
  };

  BrainClient.prototype.postProgress = function (payload) {
    var body = Object.assign({}, payload, {
      device_id: this.deviceProfile ? this.deviceProfile.device_id : undefined
    });
    return this.requestRaw("/api/v1/progress", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body)
    }).catch(function () {});
  };

  BrainClient.prototype.getDirectTracks = function (playbackId, opts) {
    var o = opts || {};
    var params = [];
    if (o.externals) params.push("externals=1");
    if (typeof o.start === "number" && isFinite(o.start) && o.start >= 0) {
      params.push("start=" + encodeURIComponent(o.start.toFixed(1)));
    }
    if (typeof o.audioIndex === "number" && o.audioIndex >= 0) {
      params.push("audio_index=" + encodeURIComponent(String(o.audioIndex)));
    }
    var q = params.length ? ("?" + params.join("&")) : "";
    return this.requestJson("/api/v1/streams/" + encodeURIComponent(playbackId) + "/tracks" + q, {
      signal: o.signal
    });
  };

  BrainClient.prototype.fetchDirectVtt = function (vttPath, fromSecs, signal) {
    var sep = vttPath.indexOf("?") >= 0 ? "&" : "?";
    var url = vttPath + (typeof fromSecs === "number" && isFinite(fromSecs) ? (sep + "from=" + fromSecs.toFixed(3)) : "");
    return this.requestRaw(url, { signal: signal });
  };

  // Discover Brain on common LAN /24 candidates without sending any bearer token.
  BrainClient.prototype.discoverLan = function (seedIp) {
    var self = this;
    var candidates = [];
    if (this.baseUrl) candidates.push(this.baseUrl);
    if (seedIp && /^\d+\.\d+\.\d+\.\d+$/.test(seedIp)) {
      var prefix = seedIp.split(".").slice(0, 3).join(".");
      // Scan common server IPs first, then full subnet in bounded waves.
      var priority = [65, 1, 2, 10, 50, 100, 150, 200];
      for (var p = 0; p < priority.length; p++) {
        candidates.push("http://" + prefix + "." + priority[p] + ":7420");
      }
      for (var i = 1; i <= 254; i++) {
        if (priority.indexOf(i) >= 0) continue;
        candidates.push("http://" + prefix + "." + i + ":7420");
      }
    }
    var seen = {};
    var unique = candidates.filter(function (c) {
      if (!c || seen[c]) return false;
      seen[c] = true;
      return true;
    });
    var idx = 0;
    function nextBatch() {
      if (idx >= unique.length) return Promise.resolve(null);
      var slice = unique.slice(idx, idx + 24);
      idx += 24;
      var found = null;
      return Promise.all(slice.map(function (u) {
        return self.probeHealth(u, 900).then(function (r) {
          if (!found) found = r;
        }).catch(function () {});
      })).then(function () {
        return found || nextBatch();
      });
    }
    return nextBatch();
  };

  BrainClient.prototype.disconnectWs = function () {
    this._wsGen += 1;
    if (this._wsTimer) {
      clearTimeout(this._wsTimer);
      this._wsTimer = null;
    }
    if (this.ws) {
      try {
        this.ws.onopen = this.ws.onmessage = this.ws.onclose = this.ws.onerror = null;
        this.ws.close();
      } catch (_) {}
      this.ws = null;
    }
    this.wsConnected = false;
  };

  BrainClient.prototype.connectWs = function () {
    var self = this;
    if (!this.baseUrl || !this.verifiedBrainId) return;
    this.disconnectWs();
    var gen = this._wsGen;
    var tok = this.getBearerForVerifiedBrain();

    var ticketPromise = tok
      ? this.requestJson("/api/v1/ws/ticket", { method: "POST" }).then(function (r) { return r.ticket; })
      : Promise.resolve(null);

    ticketPromise.then(function (ticket) {
      if (gen !== self._wsGen) return;
      var wsBase = self.baseUrl.replace(/^http/i, "ws") + "/ws/remote";
      var wsUrl = ticket ? (wsBase + "?ticket=" + encodeURIComponent(ticket)) : wsBase;
      var ws = new WebSocket(wsUrl);
      self.ws = ws;
      ws.onopen = function () {
        if (gen !== self._wsGen) { ws.close(); return; }
        self.wsConnected = true;
        if (self.deviceProfile) {
          try {
            ws.send(JSON.stringify({ event: "register_device", profile: self.deviceProfile }));
          } catch (_) {}
        }
        self._emitStatus();
      };
      ws.onmessage = function (ev) {
        if (gen !== self._wsGen) return;
        try {
          var msg = JSON.parse(ev.data);
          if (typeof self.onEvent === "function") self.onEvent(msg);
        } catch (_) {}
      };
      ws.onclose = function () {
        if (gen !== self._wsGen) return;
        self.wsConnected = false;
        self._emitStatus();
        self._wsTimer = setTimeout(function () {
          if (gen === self._wsGen && self.connected) self.connectWs();
        }, 4000);
      };
      ws.onerror = function () {};
    }).catch(function () {
      if (gen !== self._wsGen) return;
      self._wsTimer = setTimeout(function () {
        if (gen === self._wsGen && self.connected) self.connectWs();
      }, 6000);
    });
  };

  BrainClient.prototype._emitStatus = function () {
    if (typeof this.onStatus === "function") {
      this.onStatus({
        connected: this.connected,
        wsConnected: this.wsConnected,
        requireAuth: this.requireAuth,
        brainName: this.brainName,
        brainId: this.verifiedBrainId,
        baseUrl: this.baseUrl
      });
    }
  };

  var exported = {
    BrainClient: BrainClient,
    buildStreamResolvePayload: buildStreamResolvePayload,
    normalizeBaseUrl: normalizeBaseUrl,
    isSafeHttpUrl: isSafeHttpUrl
  };
  if (typeof module !== "undefined" && module.exports) {
    module.exports = exported;
  } else {
    root.VelvetBrain = exported;
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
