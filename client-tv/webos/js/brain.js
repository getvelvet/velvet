// Velvet Brain REST + WebSocket client for LG webOS (strict ES5 / Chromium 68 safe).
// - Probes /health WITHOUT credentials before attaching any stored bearer token.
// - Scopes stored TV bearer tokens and cached Home snapshots per verified brain_id.
// - Single monotonic WS generation with exponential backoff & canonical "type" tagging.
// - Full Android TV API parity: Saved, History/Watched, Works (Anime), Wrestling,
//   Household Prefs, Recall, Connections, Trailers, Segments, Outcome & Direct Tracks.
(function (root) {
  "use strict";

  var KEY_URL = "velvet_brain_url_v2";
  var KEY_BRAIN_ID = "velvet_brain_id_v2";
  var KEY_TOKENS = "velvet_tokens_by_brain_v2";
  var KEY_HOME_CACHE = "velvet_home_cache_v2";
  var RESPONSE_CACHE_MAX = 20;
  var RESPONSE_CACHE_TTL_MS = 90000;

  function extend(a, b) {
    var out = {};
    var k;
    if (a) {
      for (k in a) {
        if (Object.prototype.hasOwnProperty.call(a, k)) out[k] = a[k];
      }
    }
    if (b) {
      for (k in b) {
        if (Object.prototype.hasOwnProperty.call(b, k)) out[k] = b[k];
      }
    }
    return out;
  }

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
    this._wsAttempt = 0;
    this.connected = false;
    this.wsConnected = false;
    this.requireAuth = false;
    this.onEvent = null;
    this.onStatus = null;
    this._mediaIndex = Object.create(null);
    this._cache = Object.create(null);
    this._cacheKeys = [];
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
    var al = /^al:(\d+)$/.exec(s);
    if (al) return { anilist: parseInt(al[1], 10) };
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
    if (req.season_is_spine) payload.season_is_spine = true;
    if (deviceId) payload.device_id = deviceId;
    if (req.preferred_audio_lang) payload.preferred_audio_lang = req.preferred_audio_lang;
    if (req.preferred_subtitle_lang) payload.preferred_subtitle_lang = req.preferred_subtitle_lang;
    if (req.audio_mode) payload.audio_mode = req.audio_mode;
    return payload;
  }

  // Merge Brain `/api/v1/discovery` with optional `/api/v1/anime/discovery` and `/api/v1/wrestling/discovery`.
  function mergeDiscoveryPayloads(baseRaw, animeRaw, wrestlingRaw) {
    var base = null;
    try { base = baseRaw ? JSON.parse(baseRaw) : null; } catch (_) { base = null; }
    if (!base || typeof base !== "object") base = { categories: [] };
    var out = extend(base, {});
    var seen = Object.create(null);
    var merged = [];

    function pushList(list) {
      if (!Array.isArray(list)) return;
      for (var i = 0; i < list.length; i++) {
        var c = list[i];
        if (!c || !c.id) continue;
        var key = String(c.section || "") + "|" + String(c.group || "") + "|" + String(c.id);
        if (seen[key]) continue;
        seen[key] = true;
        merged.push(c);
      }
    }

    pushList(base.categories);
    var extras = [animeRaw, wrestlingRaw];
    for (var e = 0; e < extras.length; e++) {
      if (!extras[e]) continue;
      try {
        var parsed = JSON.parse(extras[e]);
        if (parsed && Array.isArray(parsed.categories)) {
          pushList(parsed.categories);
        } else if (Array.isArray(parsed)) {
          pushList(parsed);
        }
      } catch (_) {}
    }
    out.categories = merged;
    return JSON.stringify(out);
  }

  // Compose Search results (plus optional /api/v1/recall entity hops) into a HomeSnapshot
  // preserving existing Browse rails so FeedKind.home never wipes Continue Watching / Home.
  function composeSearchHomeSnapshot(cachedHomeRaw, searchRaw, recallRaw) {
    var home = null;
    try { home = cachedHomeRaw ? JSON.parse(cachedHomeRaw) : null; } catch (_) { home = null; }
    var rails = [];
    if (home && Array.isArray(home.rails)) {
      for (var i = 0; i < home.rails.length; i++) {
        var r = home.rails[i];
        if (r && r.section !== "search" && r.id !== "search_results") {
          rails.push(r);
        }
      }
    }
    var items = [];
    try {
      var sr = searchRaw ? JSON.parse(searchRaw) : null;
      if (Array.isArray(sr)) items = sr;
      else if (sr && Array.isArray(sr.items)) items = sr.items;
      else if (sr && Array.isArray(sr.results)) items = sr.results;
    } catch (_) {}

    rails.push({
      id: "search_results",
      section: "search",
      title: "Search Results",
      card_style: "poster",
      items: items
    });

    var hops = [];
    try {
      var rc = recallRaw ? JSON.parse(recallRaw) : null;
      if (rc && Array.isArray(rc.connections)) hops = rc.connections;
      else if (rc && Array.isArray(rc.hops)) hops = rc.hops;
      else if (rc && Array.isArray(rc.entities)) hops = rc.entities;
    } catch (_) {}

    var snapshot = {
      generated_at: (home && home.generated_at) || new Date().toISOString(),
      brain_name: (home && home.brain_name) || "Velvet Brain",
      rails: rails
    };
    if (hops.length) snapshot.search_hops = hops;
    return JSON.stringify(snapshot);
  }

  // Adapt Brain `/api/v1/works/{id}` (`WorkDetailResponse`) into the canonical `SeriesDetail` shape expected by Zig.
  function adaptWorkDetailToSeries(workJson, unitsJson, fallbackMediaId) {
    var work = null;
    try { work = typeof workJson === "string" ? JSON.parse(workJson) : workJson; } catch (_) { return null; }
    if (!work || typeof work !== "object") return null;
    // Already in SeriesDetail shape
    if (work.item && Array.isArray(work.seasons) && Array.isArray(work.episodes)) {
      return JSON.stringify(work);
    }
    var units = null;
    try { units = typeof unitsJson === "string" ? JSON.parse(unitsJson) : unitsJson; } catch (_) { units = null; }

    var workId = work.work_id != null ? work.work_id : (work.id != null ? Number(work.id) || 0 : 0);
    var activeWorkId = work.active_work_id != null ? work.active_work_id : workId;
    var item = work.item ? extend(work.item, {}) : {
      id: work.media_id || (work.anilist_id ? ("al:" + work.anilist_id) : (workId ? ("work:" + workId) : "")),
      kind: "anime",
      title: work.title || "",
      year: work.year != null ? work.year : null,
      overview: work.overview || "",
      rating: work.rating != null ? work.rating : null,
      poster_path: work.poster_path || null,
      backdrop_path: work.backdrop_path || null,
      clearlogo_path: work.clearlogo_path || null,
      saved: !!work.saved
    };
    if (fallbackMediaId && (fallbackMediaId.indexOf("al:") === 0 || fallbackMediaId.indexOf("work:") === 0)) {
      item.id = fallbackMediaId;
    } else if (!item.id) {
      item.id = fallbackMediaId || (work.anilist_id ? ("al:" + work.anilist_id) : ("work:" + workId));
    }
    if (workId > 0) item.work_id = workId;
    if (!item.kind) item.kind = "anime";

    var seasons = [];
    var seasonIndexByWorkId = Object.create(null);
    var activeSeason = work.active_season || 1;
    var rawSpine = Array.isArray(work.spine) ? work.spine
      : (Array.isArray(work.seasons) ? work.seasons : (Array.isArray(work.parts) ? work.parts : []));

    if (rawSpine.length) {
      for (var i = 0; i < rawSpine.length; i++) {
        var entry = rawSpine[i];
        var seasonNum = i + 1;
        var entryWorkId = entry.work_id != null ? entry.work_id : workId;
        seasonIndexByWorkId[String(entryWorkId)] = seasonNum;
        if (entryWorkId === activeWorkId) activeSeason = seasonNum;
        var entryMediaId = entry.media_id || (entry.anilist_id ? ("al:" + entry.anilist_id) : ("work:" + entryWorkId));
        var epCount = entry.episode_count != null ? entry.episode_count
          : (entryWorkId === activeWorkId ? (work.total_units || 0) : 0);
        seasons.push({
          season_number: seasonNum,
          work_id: entryWorkId,
          media_id: entryMediaId,
          entity_kind: entry.entity_kind || "cour",
          name: entry.label || entry.name || entry.title || ("Part " + seasonNum),
          work_title: entry.title || null,
          overview: entry.overview || "",
          episode_count: epCount,
          rating: entry.rating != null ? entry.rating : null,
          poster_path: entry.poster_path || null,
          watched_count: entry.watched_count || 0,
          in_progress_episode: entry.in_progress_unit != null ? entry.in_progress_unit : null,
          is_optional: !!entry.is_optional
        });
      }
    } else {
      seasonIndexByWorkId[String(activeWorkId)] = 1;
      var fallbackEps = Array.isArray(work.units) ? work.units.length : 0;
      seasons.push({
        season_number: 1,
        work_id: activeWorkId,
        media_id: item.id,
        entity_kind: item.kind === "movie" ? "movie" : "cour",
        name: item.title || "Season 1",
        overview: "",
        episode_count: work.total_units != null ? work.total_units : fallbackEps,
        poster_path: item.poster_path || null,
        watched_count: 0,
        in_progress_episode: null
      });
    }

    var rawEps = (units && Array.isArray(units.episodes)) ? units.episodes
      : ((units && Array.isArray(units.units)) ? units.units
      : (Array.isArray(work.units) ? work.units : (Array.isArray(work.episodes) ? work.episodes : [])));
    var episodes = [];
    for (var j = 0; j < rawEps.length; j++) {
      var ep = rawEps[j];
      var epNum = ep.unit != null ? ep.unit : (ep.episode != null ? ep.episode : (ep.number != null ? ep.number : (j + 1)));
      episodes.push({
        season: ep.season != null ? ep.season : activeSeason,
        episode: epNum,
        title: ep.title || ("Episode " + epNum),
        overview: ep.overview || "",
        air_date: ep.is_aired === false ? "2999-12-31" : (ep.air_date || null),
        runtime_mins: ep.runtime_mins != null ? ep.runtime_mins : null,
        rating: ep.rating != null ? ep.rating : null,
        still_path: ep.still_path || null,
        progress: ep.progress || null
      });
    }

    var out = {
      item: item,
      seasons: seasons,
      active_season: activeSeason,
      episodes: episodes,
      work_native: true
    };
    if (fallbackMediaId) out.request_media_id = fallbackMediaId;
    if (work.next_up && typeof work.next_up === "object") {
      var nu = work.next_up;
      var nuWorkId = nu.work_id != null ? nu.work_id : activeWorkId;
      var nuSeason = seasonIndexByWorkId[String(nuWorkId)] || activeSeason;
      var nuUnit = Math.max(1, nu.unit || 1);
      out.next_up = {
        season: nuSeason,
        episode: nuUnit,
        title: nu.title || ("Episode " + nuUnit),
        resume_secs: nu.resume_secs != null ? nu.resume_secs : 0,
        is_resume: !!nu.is_resume
      };
    }
    return JSON.stringify(out);
  }

  BrainClient.prototype._cacheGet = function (key) {
    var ent = this._cache[key];
    if (!ent) return null;
    if (Date.now() - ent.ts > RESPONSE_CACHE_TTL_MS) {
      delete this._cache[key];
      return null;
    }
    return ent.raw;
  };

  BrainClient.prototype._cacheSet = function (key, raw) {
    if (!key || !raw) return;
    if (!this._cache[key]) {
      this._cacheKeys.push(key);
      if (this._cacheKeys.length > RESPONSE_CACHE_MAX) {
        var old = this._cacheKeys.shift();
        delete this._cache[old];
      }
    }
    this._cache[key] = { raw: raw, ts: Date.now() };
  };

  BrainClient.prototype.clearResponseCache = function () {
    this._cache = Object.create(null);
    this._cacheKeys = [];
  };

  BrainClient.prototype._indexMediaItem = function (item) {
    if (!item || typeof item !== "object" || !item.id) return;
    var existing = this._mediaIndex[String(item.id)];
    this._mediaIndex[String(item.id)] = {
      id: String(item.id),
      ids: item.ids || (existing && existing.ids) || inferIdsFromMediaId(item.id),
      kind: item.kind || (existing && existing.kind) || inferKindFromMediaId(item.id),
      title: item.title || (existing && existing.title) || "",
      year: item.year != null ? item.year : (existing ? existing.year : undefined),
      progress: item.progress !== undefined ? item.progress : (existing ? existing.progress : null),
      runtime_mins: item.runtime_mins != null ? item.runtime_mins : (existing ? existing.runtime_mins : null)
    };
  };

  BrainClient.prototype.getIndexedMedia = function (mediaId) {
    if (!mediaId) return null;
    return this._mediaIndex[String(mediaId)] || null;
  };

  BrainClient.prototype._indexMediaFromRaw = function (rawJson) {
    if (!rawJson) return;
    try {
      var data = JSON.parse(rawJson);
      if (!data) return;
      if (Array.isArray(data)) {
        for (var a = 0; a < data.length; a++) this._indexMediaItem(data[a]);
        return;
      }
      if (typeof data !== "object") return;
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

  BrainClient.prototype.clearCachedHome = function () {
    try { localStorage.removeItem(KEY_HOME_CACHE); } catch (_) {}
    this.clearResponseCache();
  };

  BrainClient.prototype.setBaseUrl = function (rawUrl) {
    var norm = normalizeBaseUrl(rawUrl);
    this.disconnectWs();
    this.connected = false;
    this.verifiedBrainId = "";
    this.baseUrl = norm;
    this.clearResponseCache();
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
    var h = extend(extra, null);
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
      self.requireAuth = false;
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
    var fetchOpts = {
      method: o.method || "GET",
      headers: this._headers(o.headers, o.auth !== false),
      body: o.body,
      signal: o.signal
    };
    if (o.keepalive) fetchOpts.keepalive = true;
    return fetch(url, fetchOpts).then(function (r) {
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
      return txt ? JSON.parse(txt) : {};
    });
  };

  BrainClient.prototype.postJson = function (path, obj, opts) {
    var o = extend(opts, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(obj || {})
    });
    return this.requestJson(path, o);
  };

  BrainClient.prototype.registerDevice = function () {
    if (!this.deviceProfile) return Promise.resolve();
    return this.postJson("/api/v1/devices/register", this.deviceProfile);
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
        code: String(pairCode || "").replace(/\s+/g, "").trim(),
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
    var cacheKey = "feed:" + feedKey + ":" + String(page || 0);
    if (feedKey !== "history" && feedKey !== "saved") {
      var hit = this._cacheGet(cacheKey);
      if (hit) return Promise.resolve(hit);
    }
    return this.requestRaw("/api/v1/feed/" + encodeURIComponent(feedKey) + q).then(function (txt) {
      self._indexMediaFromRaw(txt);
      if (feedKey !== "history" && feedKey !== "saved") self._cacheSet(cacheKey, txt);
      return txt;
    });
  };

  BrainClient.prototype.getDiscoveryRaw = function () {
    return this.requestRaw("/api/v1/discovery");
  };

  BrainClient.prototype.getAnimeDiscoveryRaw = function () {
    return this.requestRaw("/api/v1/anime/discovery");
  };

  BrainClient.prototype.getWrestlingDiscoveryRaw = function () {
    return this.requestRaw("/api/v1/wrestling/discovery");
  };

  BrainClient.prototype.getMergedDiscoveryRaw = function (wrestlingEnabled) {
    var self = this;
    var baseP = this.getDiscoveryRaw().catch(function () { return null; });
    var animeP = this.getAnimeDiscoveryRaw().catch(function () { return null; });
    var wrestP = wrestlingEnabled ? this.getWrestlingDiscoveryRaw().catch(function () { return null; }) : Promise.resolve(null);
    return Promise.all([baseP, animeP, wrestP]).then(function (parts) {
      if (!parts[0] && !parts[1] && !parts[2]) throw new Error("Discovery unavailable");
      return mergeDiscoveryPayloads(parts[0], parts[1], parts[2]);
    });
  };

  BrainClient.prototype.getHouseholdPrefs = function () {
    return this.requestJson("/api/v1/household/prefs");
  };

  BrainClient.prototype.setLightsOut = function (mins) {
    return this.postJson("/api/v1/household/prefs", { lights_out_mins: mins == null ? null : mins });
  };

  BrainClient.prototype.getWrestlingSettings = function () {
    return this.requestJson("/api/v1/wrestling/settings");
  };

  BrainClient.prototype.setWrestlingEnabled = function (enabled) {
    return this.postJson("/api/v1/wrestling/settings", { enabled: !!enabled });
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
    var self = this;
    return this.requestRaw("/api/v1/series/" + encodeURIComponent(String(tmdbId)) + "/season/" + encodeURIComponent(String(season))).then(function (txt) {
      self._indexMediaFromRaw(txt);
      return txt;
    });
  };

  BrainClient.prototype.getWorkRaw = function (workId, season) {
    var self = this;
    var q = season ? ("?season=" + encodeURIComponent(String(season))) : "";
    var base = "/api/v1/works/" + encodeURIComponent(String(workId));
    return this.requestRaw(base + q).then(function (workTxt) {
      self._indexMediaFromRaw(workTxt);
      var adapted = adaptWorkDetailToSeries(workTxt, null);
      return adapted || workTxt;
    });
  };

  BrainClient.prototype.getWorkSeasonRaw = function (workId, season) {
    var self = this;
    var base = "/api/v1/works/" + encodeURIComponent(String(workId));
    return Promise.all([
      this.requestRaw(base),
      this.requestRaw(base + "/units?season=" + encodeURIComponent(String(season || 1))).catch(function () { return null; })
    ]).then(function (parts) {
      var adapted = adaptWorkDetailToSeries(parts[0], parts[1]);
      if (adapted) self._indexMediaFromRaw(adapted);
      return adapted || parts[0];
    });
  };

  // `signal` (optional AbortSignal) lets the caller drop a superseded query mid-flight.
  BrainClient.prototype.searchRaw = function (query, signal) {
    var self = this;
    return this.requestRaw("/api/v1/search?q=" + encodeURIComponent(query), { signal: signal }).then(function (txt) {
      self._indexMediaFromRaw(txt);
      return txt;
    });
  };

  BrainClient.prototype.recallRaw = function (query, signal) {
    return this.requestRaw("/api/v1/recall?q=" + encodeURIComponent(query), { signal: signal });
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

  BrainClient.prototype.getConnectionWallRaw = function (kind, id, role, localOnly) {
    var params = [];
    if (role) params.push("role=" + encodeURIComponent(String(role)));
    if (localOnly) params.push("local=1");
    var q = params.length ? ("?" + params.join("&")) : "";
    return this.requestRaw("/api/v1/connections/" + encodeURIComponent(kind) + "/" + encodeURIComponent(id) + q);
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
    return this.postJson("/api/v1/saved", body);
  };

  BrainClient.prototype.markWatched = function (req) {
    var body = {
      media_id: req.media_id,
      watched: !!req.watched
    };
    if (req.season != null) body.season = req.season;
    if (req.episode != null) body.episode = req.episode;
    if (req.scope) body.scope = req.scope;
    return this.postJson("/api/v1/watched", body);
  };

  BrainClient.prototype.removeHistory = function (mediaId) {
    return this.postJson("/api/v1/history/remove", { media_id: mediaId });
  };

  BrainClient.prototype.restoreHistory = function (mediaId) {
    return this.postJson("/api/v1/history/restore", { media_id: mediaId });
  };

  BrainClient.prototype.getSegments = function (mediaId, season, episode) {
    var m = /^(?:series|tv|anime):(\d+)$/.exec(String(mediaId || ""));
    if (!m) return Promise.resolve(null);
    return this.requestJson(
      "/api/v1/series/" + encodeURIComponent(m[1]) + "/segments?season=" + encodeURIComponent(String(season || 1)) +
      "&episode=" + encodeURIComponent(String(episode || 1))
    ).catch(function () { return null; });
  };

  BrainClient.prototype.getTrailer = function (kind, tmdbId) {
    if (!tmdbId) return Promise.resolve(null);
    var k = kind === "movie" ? "movie" : "tv";
    return this.requestJson("/api/v1/trailer/" + encodeURIComponent(k) + "/" + encodeURIComponent(String(tmdbId)))
      .catch(function () { return null; });
  };

  BrainClient.prototype.postPlaybackOutcome = function (payload) {
    var body = extend(payload, {
      device_id: this.deviceProfile ? this.deviceProfile.device_id : undefined
    });
    return this.postJson("/api/v1/playback/outcome", body).catch(function () {});
  };

  BrainClient.prototype.getSubtitleSync = function (playbackId) {
    if (!playbackId) return Promise.resolve(null);
    return this.requestJson("/api/v1/subtitles/sync?playback_id=" + encodeURIComponent(String(playbackId)))
      .catch(function () { return null; });
  };

  // Lazy Brain release status (`GET /api/v1/system/update`, a cache-only read on the Brain).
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
    var payload = extend(req, {
      device_id: this.deviceProfile ? this.deviceProfile.device_id : undefined
    });
    return this.postJson("/api/v1/streams/play", payload);
  };

  BrainClient.prototype.releaseStream = function (leaseId, keepalive) {
    if (!leaseId) return Promise.resolve();
    return this.requestRaw("/api/v1/streams/release", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ lease_id: leaseId }),
      keepalive: !!keepalive
    }).catch(function () {});
  };

  BrainClient.prototype.postProgress = function (payload, keepalive) {
    var body = extend(payload, {
      device_id: this.deviceProfile ? this.deviceProfile.device_id : undefined
    });
    return this.requestJson("/api/v1/progress", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
      keepalive: !!keepalive
    }).catch(function () { return null; });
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
    if (o.preferredSubtitleLang) {
      params.push("preferred_subtitle_lang=" + encodeURIComponent(String(o.preferredSubtitleLang)));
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
    candidates.push("http://velvet.local:7420");
    if (seedIp && /^\d+\.\d+\.\d+\.\d+$/.test(seedIp)) {
      var prefix = seedIp.split(".").slice(0, 3).join(".");
      var priority = [1, 2, 10, 20, 50, 65, 100, 150, 200];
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

  BrainClient.prototype.sendWsEvent = function (payload) {
    if (!this.ws || !this.wsConnected || this.ws.readyState !== 1) return false;
    try {
      this.ws.send(JSON.stringify(payload));
      return true;
    } catch (_) {
      return false;
    }
  };

  BrainClient.prototype.connectWs = function () {
    var self = this;
    if (!this.baseUrl || !this.verifiedBrainId || this.requireAuth) return;
    this.disconnectWs();
    var gen = this._wsGen;
    var tok = this.getBearerForVerifiedBrain();

    var ticketPromise = tok
      ? this.requestJson("/api/v1/ws/ticket", { method: "POST" }).then(function (r) { return r.ticket; })
      : Promise.resolve(null);

    function scheduleRetry() {
      if (gen !== self._wsGen || !self.connected || self.requireAuth) return;
      var delay = Math.min(15000, 1500 * Math.pow(2, Math.min(self._wsAttempt, 4)));
      self._wsAttempt += 1;
      self._wsTimer = setTimeout(function () {
        if (gen === self._wsGen && self.connected && !self.requireAuth) self.connectWs();
      }, delay);
    }

    ticketPromise.then(function (ticket) {
      if (gen !== self._wsGen) return;
      var wsBase = self.baseUrl.replace(/^http/i, "ws") + "/ws/remote";
      var wsUrl = ticket ? (wsBase + "?ticket=" + encodeURIComponent(ticket)) : wsBase;
      var ws = new WebSocket(wsUrl);
      self.ws = ws;
      ws.onopen = function () {
        if (gen !== self._wsGen) { ws.close(); return; }
        self.wsConnected = true;
        self._wsAttempt = 0;
        if (self.deviceProfile) {
          self.sendWsEvent({ type: "register_device", profile: self.deviceProfile });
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
        scheduleRetry();
      };
      ws.onerror = function () {};
    }).catch(function (err) {
      if (gen !== self._wsGen) return;
      if (err && err.status === 401) {
        self.requireAuth = true;
        self._emitStatus();
        return;
      }
      scheduleRetry();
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
    mergeDiscoveryPayloads: mergeDiscoveryPayloads,
    composeSearchHomeSnapshot: composeSearchHomeSnapshot,
    adaptWorkDetailToSeries: adaptWorkDetailToSeries,
    normalizeBaseUrl: normalizeBaseUrl,
    isSafeHttpUrl: isSafeHttpUrl
  };
  if (typeof module !== "undefined" && module.exports) {
    module.exports = exported;
  } else {
    root.VelvetBrain = exported;
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
