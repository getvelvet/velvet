// Velvet Brain REST + WebSocket client for web TVs (strict ES5 / Chromium 68 safe).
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
  var KEY_IDENTITY_PINS = "velvet_identity_pins_v1";
  var KEY_HOME_CACHE = "velvet_home_cache_v2";
  var RESPONSE_CACHE_MAX = 20;
  var RESPONSE_CACHE_TTL_MS = 90000;
  var IDENTITY_CONTEXT = "velvet-brain-identity-v1\0";
  // SubjectPublicKeyInfo prefix for id-ecPublicKey/prime256v1 + 65-byte uncompressed SEC1 point.
  var P256_SPKI_PREFIX_HEX = "3059301306072a8648ce3d020106082a8648ce3d030107034200";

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

  function hexToBytes(hex) {
    var s = String(hex || "");
    if (!s || (s.length % 2) !== 0 || !/^[0-9a-fA-F]+$/.test(s)) {
      throw new Error("Invalid hex encoding");
    }
    var out = new Uint8Array(s.length / 2);
    for (var i = 0; i < out.length; i++) {
      out[i] = parseInt(s.slice(i * 2, i * 2 + 2), 16);
    }
    return out;
  }

  function bytesToHex(bytes) {
    var out = "";
    for (var i = 0; i < bytes.length; i++) {
      var b = bytes[i] & 0xff;
      out += (b < 16 ? "0" : "") + b.toString(16);
    }
    return out;
  }

  function asciiToBytes(str) {
    var out = new Uint8Array(str.length);
    for (var i = 0; i < str.length; i++) {
      out[i] = str.charCodeAt(i) & 0xff;
    }
    return out;
  }

  // Convert an ASN.1 DER-encoded ECDSA signature (`SEQUENCE { INTEGER r, INTEGER s }`)
  // into the fixed-width IEEE P1363 `(r || s)` format required by WebCrypto ECDSA verify.
  function derEcdsaToP1363(der, coordLen) {
    var size = coordLen || 32;
    if (!(der instanceof Uint8Array) || der.length < 8 || der[0] !== 0x30) {
      throw new Error("Invalid DER ECDSA signature");
    }
    var offset = 1;
    var seqLen = der[offset++];
    if ((seqLen & 0x80) !== 0) {
      var lenBytes = seqLen & 0x7f;
      if (lenBytes === 0 || lenBytes > 2 || offset + lenBytes > der.length) {
        throw new Error("Invalid DER sequence length");
      }
      seqLen = 0;
      for (var lb = 0; lb < lenBytes; lb++) {
        seqLen = (seqLen << 8) | der[offset++];
      }
    }
    if (offset + seqLen !== der.length) {
      throw new Error("DER signature length mismatch");
    }

    function readInteger() {
      if (offset >= der.length || der[offset++] !== 0x02) {
        throw new Error("Expected DER integer");
      }
      if (offset >= der.length) throw new Error("Truncated DER integer");
      var intLen = der[offset++];
      if (intLen === 0 || (intLen & 0x80) !== 0 || offset + intLen > der.length) {
        throw new Error("Invalid DER integer length");
      }
      var start = offset;
      offset += intLen;
      if ((der[start] & 0x80) !== 0) {
        throw new Error("Negative DER integer");
      }
      if (der[start] === 0x00) {
        if (intLen > 1 && (der[start + 1] & 0x80) === 0) {
          throw new Error("Non-minimal DER integer");
        }
        start += 1;
        intLen -= 1;
      }
      if (intLen > size) {
        throw new Error("DER integer exceeds coordinate size");
      }
      return der.subarray(start, start + intLen);
    }

    var r = readInteger();
    var s = readInteger();
    if (offset !== der.length) {
      throw new Error("Trailing bytes in DER signature");
    }
    var raw = new Uint8Array(size * 2);
    raw.set(r, size - r.length);
    raw.set(s, size * 2 - s.length);
    return raw;
  }

  function resolveWebCrypto(cryptoOverride) {
    var c = cryptoOverride || (typeof crypto !== "undefined" ? crypto : (root && root.crypto));
    if (!c || !c.subtle || typeof c.getRandomValues !== "function") {
      return null;
    }
    return c;
  }

  function importP256PublicKey(subtle, publicKeyBytes) {
    var rawCopy = new Uint8Array(publicKeyBytes.length);
    rawCopy.set(publicKeyBytes);
    return subtle.importKey(
      "raw",
      rawCopy,
      { name: "ECDSA", namedCurve: "P-256" },
      false,
      ["verify"]
    ).catch(function () {
      var prefix = hexToBytes(P256_SPKI_PREFIX_HEX);
      var spki = new Uint8Array(prefix.length + rawCopy.length);
      spki.set(prefix, 0);
      spki.set(rawCopy, prefix.length);
      return subtle.importKey(
        "spki",
        spki,
        { name: "ECDSA", namedCurve: "P-256" },
        false,
        ["verify"]
      );
    });
  }

  // Verify Brain's `/api/v1/identity/challenge` P-256 ECDSA proof matching
  // `crates/velvet-brain/src/identity.rs` and Android `BrainIdentity.kt`.
  function verifyIdentityProof(nonceBytes, proof, cryptoOverride) {
    var c = resolveWebCrypto(cryptoOverride);
    if (!c) {
      return Promise.reject(new Error("WebCrypto unavailable for Brain identity verification"));
    }
    var publicKeyBytes;
    var rawSig;
    var requireAuth;
    try {
      if (!(nonceBytes instanceof Uint8Array) || nonceBytes.length !== 32) {
        throw new Error("Invalid identity nonce");
      }
      if (!proof || typeof proof !== "object" || typeof proof.require_auth !== "boolean") {
        throw new Error("Invalid Brain identity proof");
      }
      publicKeyBytes = hexToBytes(proof.public_key);
      if (publicKeyBytes.length !== 65 || publicKeyBytes[0] !== 0x04) {
        throw new Error("Invalid Brain identity public key");
      }
      var derSig = hexToBytes(proof.signature);
      rawSig = derEcdsaToP1363(derSig, 32);
      requireAuth = proof.require_auth;
    } catch (err) {
      return Promise.reject(err);
    }

    var ctx = asciiToBytes(IDENTITY_CONTEXT);
    var message = new Uint8Array(ctx.length + nonceBytes.length + 1);
    message.set(ctx, 0);
    message.set(nonceBytes, ctx.length);
    message[ctx.length + nonceBytes.length] = requireAuth ? 1 : 0;

    return importP256PublicKey(c.subtle, publicKeyBytes).then(function (key) {
      return c.subtle.verify(
        { name: "ECDSA", hash: { name: "SHA-256" } },
        key,
        rawSig,
        message
      );
    }).then(function (ok) {
      if (!ok) {
        throw new Error("Invalid Brain identity signature");
      }
      var pubCopy = new Uint8Array(publicKeyBytes.length);
      pubCopy.set(publicKeyBytes);
      return c.subtle.digest("SHA-256", pubCopy);
    }).then(function (digestBuf) {
      return {
        fingerprint: bytesToHex(new Uint8Array(digestBuf)),
        requireAuth: requireAuth
      };
    });
  }

  function BrainClient(opts) {
    this.opts = opts || {};
    this._crypto = this.opts.crypto || null;
    this.baseUrl = normalizeBaseUrl(localStorage.getItem(KEY_URL) || "");
    this.brainId = localStorage.getItem(KEY_BRAIN_ID) || "";
    this.brainName = "";
    this.verifiedBrainId = "";
    this.verifiedFingerprint = "";
    this._connectGen = 0;
    this.deviceProfile = null;
    // A fresh object for every switch, even when A → B → A returns to the same ID.
    // null is unresolved. The empty ID is a Brain without the profiles API.
    this.viewer = { id: null };
    this._homeSeq = 0;
    this._progressRevision = 0;
    this._wsOpenRevision = 0;
    this._pendingProgress = Object.create(null);
    this._progressWrites = [];
    this._historyRemovals = Object.create(null);
    this._liveProgress = Object.create(null);
    // Folder videos and extras seen so far, each with the revision of the newest read that listed it.
    this._clips = Object.create(null);
    this._nativeParts = Object.create(null);
    this.ws = null;
    this._wsGen = 0;
    this._wsTimer = null;
    this._wsAttempt = 0;
    this.connected = false;
    this.wsConnected = false;
    this.requireAuth = false;
    this.onEvent = null;
    this.onProfileChanged = null;
    this.savedRevision = 0;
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
    if (req.work_id > 0) {
      payload.work_id = req.work_id;
      if (req.episode != null) payload.unit = req.episode;
    }
    if (deviceId) payload.device_id = deviceId;
    if (req.original_language || meta.original_language) payload.original_language = req.original_language || meta.original_language;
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
        if (parsed && parsed.addon_catalogs_warming === true) out.addon_catalogs_warming = true;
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
        if (r && r.section !== "search" && r.id !== "search" && r.id !== "search_results") {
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

    var hops = [];
    try {
      var rc = recallRaw ? JSON.parse(recallRaw) : null;
      if (rc && Array.isArray(rc.connections)) hops = rc.connections;
      else if (rc && Array.isArray(rc.hops)) hops = rc.hops;
      else if (rc && Array.isArray(rc.entities)) hops = rc.entities;
    } catch (_) {}

    var searchRail = {
      id: "search",
      section: "search",
      title: "Search Results",
      card_style: "poster",
      items: items
    };
    if (hops.length) searchRail.entities = hops;
    rails.push(searchRail);

    return JSON.stringify({
      generated_at: (home && home.generated_at) || new Date().toISOString(),
      brain_name: (home && home.brain_name) || "Velvet Brain",
      rails: rails
    });
  }

  // Standalone AniList SPECIAL parts have their own season-one history. Only attached
  // specials use season zero inside a cour.
  function isAttachedSpecial(unit, entityKind) {
    return unit.season === 0 || (unit.unit_kind === "special" &&
      (entityKind !== "special" || unit.display_season != null));
  }

  // `hostWorkId` is the work the units were listed for. An attached special names its own.
  // In the Specials list (season zero) every unit is one.
  function mapWorkUnitsToEpisodes(rawEps, defaultSeason, forceSeason, entityKind, hostWorkId) {
    var episodes = [];
    for (var i = 0; i < rawEps.length; i++) {
      var ep = rawEps[i];
      var epNum = ep.unit != null ? ep.unit : (ep.episode != null ? ep.episode : (ep.number != null ? ep.number : (i + 1)));
      var special = defaultSeason === 0 || isAttachedSpecial(ep, entityKind);
      episodes.push({
        season: special ? 0 : ((!forceSeason && ep.season != null && ep.unit_kind !== "special") ? ep.season : defaultSeason),
        unit_kind: ep.unit_kind,
        display_season: ep.display_season != null ? ep.display_season : (special ? defaultSeason : undefined),
        work_id: special ? (ep.work_id || hostWorkId || undefined) : undefined,
        episode: epNum,
        title: ep.title || unitName(special ? 0 : 1, epNum),
        overview: ep.overview || "",
        air_date: ep.is_aired === false ? "2999-12-31" : (ep.air_date || null),
        runtime_mins: ep.runtime_mins != null ? ep.runtime_mins : null,
        rating: ep.rating != null ? ep.rating : null,
        still_path: ep.still_path || null,
        progress: special && ep.progress
          ? Object.assign({}, ep.progress, { season: 0, episode: epNum }) : ep.progress || null
      });
    }
    return episodes;
  }

  // An anime work's second show numbers its specials from 10001, its third from 20001.
  // From 60000 up are files the Brain could not match. Their titles have the real number.
  function unitName(season, unit) {
    if (season === 0) return "Special " + unit % 10000;
    return unit >= 60000 ? "Episode" : "Episode " + unit;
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
    } else if (!(work.total_units === 0 && work.specials_count > 0)) {
      seasonIndexByWorkId[String(activeWorkId)] = 1;
      var fallbackEps = Array.isArray(work.units) ? work.units.length : 0;
      seasons.push({
        season_number: 1,
        work_id: activeWorkId,
        media_id: item.id,
        entity_kind: work.entity_kind || (item.kind === "movie" ? "movie" : "cour"),
        name: item.title || "Season 1",
        overview: "",
        episode_count: work.total_units != null ? work.total_units : fallbackEps,
        poster_path: item.poster_path || null,
        watched_count: 0,
        in_progress_episode: null
      });
    }
    // Older Brains send no count, and keep every special between the episodes. The tab is no part
    // of the franchise, so it has no work of its own, only the one to ask for the list.
    if (work.specials_count > 0) {
      seasons.push({
        season_number: 0,
        listed_by: activeWorkId,
        name: "Specials",
        overview: "",
        episode_count: work.specials_count,
        watched_count: null
      });
      if (work.total_units === 0) activeSeason = 0;
    }

    var rawEps = Array.isArray(units) ? units
      : ((units && Array.isArray(units.episodes)) ? units.episodes
      : ((units && Array.isArray(units.units)) ? units.units
      : (Array.isArray(work.units) ? work.units : (Array.isArray(work.episodes) ? work.episodes : []))));
    var activePart = seasons[activeSeason - 1];
    var episodes = mapWorkUnitsToEpisodes(rawEps, activeSeason, false, activePart && activePart.entity_kind, activeWorkId);

    var out = {
      item: item,
      seasons: seasons,
      active_season: activeSeason,
      episodes: episodes,
      work_native: true
    };
    if (fallbackMediaId) out.request_media_id = fallbackMediaId;
    if (Array.isArray(work.extras)) out.extras = work.extras;
    if (work.next_up && typeof work.next_up === "object") {
      var nu = work.next_up;
      var nuWorkId = nu.work_id != null ? nu.work_id : activeWorkId;
      var nuSeason = seasonIndexByWorkId[String(nuWorkId)] || activeSeason;
      var nuUnit = Math.max(1, nu.unit || 1);
      var nextPart = seasons[nuSeason - 1];
      var special = nuSeason === 0 || isAttachedSpecial(nu, nextPart && nextPart.entity_kind);
      out.next_up = {
        season: special ? 0 : nuSeason,
        display_season: nu.display_season != null ? nu.display_season : (special ? nuSeason : undefined),
        work_id: special ? nuWorkId : undefined,
        episode: nuUnit,
        title: nu.title || unitName(special ? 0 : 1, nuUnit),
        resume_secs: nu.resume_secs != null ? nu.resume_secs : 0,
        is_resume: !!nu.is_resume
      };
    }
    return JSON.stringify(out);
  }

  // Adapt paginated `/api/v1/works/{work_id}/units` rows into the canonical `SeasonEpisodesResponse` shape.
  // Season zero is the Specials list, whichever works its units belong to.
  function adaptWorkUnitsToSeason(unitsJson, seasonNumber, rootMediaId, partName, entityKind, workId) {
    var parsed = null;
    try { parsed = typeof unitsJson === "string" ? JSON.parse(unitsJson) : unitsJson; } catch (_) { parsed = null; }
    var rawEps = Array.isArray(parsed) ? parsed
      : ((parsed && Array.isArray(parsed.units)) ? parsed.units
      : ((parsed && Array.isArray(parsed.episodes)) ? parsed.episodes : []));
    var sn = workSeasonNumber(seasonNumber);
    return JSON.stringify({
      media_id: rootMediaId || "",
      tmdb_id: 0,
      season: sn,
      season_number: sn,
      name: partName || (sn === 0 ? "Specials" : "Part " + sn),
      overview: "",
      episodes: mapWorkUnitsToEpisodes(rawEps, sn, true, entityKind, workId)
    });
  }

  function workSeasonNumber(value) {
    return value === 0 || Number(value) > 0 ? Number(value) : 1;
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

  BrainClient.prototype.invalidateSaved = function () {
    this.savedRevision++;
    this.clearCachedHome();
  };

  // Legacy Tonight IDs are names. Encode just the header for Unicode
  // names and keep the original identity in JSON, caches and socket events.
  function profileHeader(id) {
    if (typeof id !== "string" || !id || id.length > 128 || id.trim() !== id ||
        id === "viewer:" || /[\x00-\x1f\x7f-\x9f]/.test(id)) return null;
    if (!/[^ -~]/.test(id)) return id;
    if (id.indexOf("viewer:") !== 0) return null;
    try {
      var encoded = encodeURIComponent(id);
      if (encoded.replace(/%../g, "x").length <= 128) return "utf8:" + encoded;
    } catch (_) {}
    return null;
  }

  BrainClient.prototype.setViewer = function (id) {
    this.viewer = {
      id: id,
      deviceId: this.deviceProfile && this.deviceProfile.device_id,
      brainId: this.verifiedBrainId,
      baseUrl: this.baseUrl
    };
    this._mediaIndex = Object.create(null);
    this._pendingProgress = Object.create(null);
    this._progressWrites = [];
    this._historyRemovals = Object.create(null);
    this._liveProgress = Object.create(null);
    this._clips = Object.create(null);
    this._nativeParts = Object.create(null);
    this._progressRevision = 0;
    this._wsOpenRevision = 0;
    this.clearResponseCache();
  };

  // Guard the side effect itself, including callbacks on cache hits or failed requests.
  BrainClient.prototype.forViewer = function (callback) {
    var self = this;
    var viewer = this.viewer;
    return function (value) {
      if (viewer === self.viewer) return callback(value);
    };
  };

  // Catalogue metadata stays under its original spelling. The playhead
  // belongs to one title, whether opened via TV, Series or Anime.
  BrainClient.prototype._progressTitle = function (mediaId) {
    var part = this._nativeParts[mediaId];
    return part ? part.key : String(mediaId).replace(/^(?:tv|anime|show):(\d+)$/, "series:$1");
  };

  BrainClient.prototype._rememberPart = function (part) {
    if (!part || !(part.work_id > 0)) return;
    var work = "work:" + part.work_id;
    var id = part.media_id || (part.anilist_id ? "al:" + part.anilist_id : work);
    if (id !== work && !/^al:\d+$/.test(id)) return;
    var previous = this._nativeParts[work];
    if (previous && id === work) return;
    var key = previous ? previous.key : (this._liveProgress[work] ? work : id);
    this._nativeParts[work] = this._nativeParts[id] = { key: key, media_id: id, film: part.entity_kind === "movie", entity_kind: part.entity_kind };
  };

  function indexedPosition(live, season, episode) {
    if (!live) return null;
    if (season == null || episode == null) return live.progress || null;
    var rows = live.episodes && live.episodes[season];
    return (rows && rows[episode]) || null;
  }

  function progressUnit(season, episode) {
    return (season == null ? "*" : season) + "/" + (episode == null ? "*" : episode);
  }

  function progressEdit(live, season, episode) {
    var edits = live && live.edits;
    return edits && (edits[progressUnit(season, episode)] || edits[progressUnit(season, null)] || edits["*/*"]);
  }

  function progressReceipt(live, season, episode) {
    var receipt = live && live[progressUnit(season, episode)];
    if (receipt && receipt.row) return receipt;
    var row = indexedPosition(live, season, episode);
    return row && { row: row };
  }

  // Order snapshots by request start. An earlier request can still carry
  // a newer Brain timestamp, but must never roll a live revision back.
  // A later read can confirm the position without changing it.
  function recordProgress(live, key, receipt, revision) {
    var previous = live[key];
    receipt.revision = previous ? Math.max(previous.revision, revision) : revision;
    receipt.confirmed = previous ? Math.max(previous.confirmed, revision) : revision;
    // A null row is a clear. An absent row is a provisional position.
    // Retain the clear across Undo, which can restore an earlier clock.
    receipt.cleared = previous && previous.cleared;
    receipt.retired = previous && previous.retired;
    if (receipt.row === null) {
      receipt.cleared = revision;
      if (previous && previous.row !== null) {
        receipt.retired = { revision: previous.revision, at: previous.row && previous.row.last_played };
      }
    }
    live[key] = receipt;
  }

  function receiptTime(receipt) {
    return receipt && (receipt.after || receipt.row.last_played);
  }

  // Date.parse handles offsets but truncates Brain's RFC 3339 fractions
  // to milliseconds. Distinct writes can still arrive in that interval.
  function compareReceiptTimes(a, b) {
    var delta = Date.parse(a) - Date.parse(b);
    if (delta !== 0 || a === b) return delta;
    function subMillis(value) {
      var fraction = /\.(\d+)/.exec(value);
      return fraction ? Number((fraction[1] + "000000000").slice(3, 9)) : 0;
    }
    return subMillis(a) - subMillis(b);
  }

  function sameDatedReceipt(a, b) {
    return a && b && compareReceiptTimes(a.last_played, b.last_played) === 0;
  }

  // A legacy acknowledgement is strictly after the receipt it replaced,
  // but has no timestamp of its own. Keep that bound off the wire. Only
  // two projections of the same dated receipt can tie on completion (a
  // season can normalize anime to watched at 88% before a phone does).
  function compareProgress(next, current) {
    var delta = compareReceiptTimes(receiptTime(next), receiptTime(current));
    if (delta !== 0) return delta; // NaN when either receipt is undated.
    if (next.after || current.after) return (next.after ? 1 : 0) - (current.after ? 1 : 0);
    return (next.row.watched ? 1 : 0) - (current.row.watched ? 1 : 0);
  }

  // Brain broadcasts before replying to Stop and Undo. A clear retires
  // that receipt but a newer Stop may still be in flight. Without a
  // server clock, check whether the cleared row changed during the POST.
  function replyWasCleared(live, progress, sent, at) {
    var unit = live && progress && live[progressUnit(progress.season, progress.episode)];
    var retired = unit && unit.retired;
    if (!retired || sent >= retired.revision) return false;
    var order = compareReceiptTimes(at, retired.at);
    return !isFinite(order) || order <= 0;
  }

  BrainClient.prototype._progressRead = function (source, workId) {
    var read = { revision: ++this._progressRevision, source: source, workId: workId };
    var self = this;
    return this.forViewer(function (raw) { return self._indexMediaFromRaw(raw, read); });
  };

  // A Home, search or season response may contain an older snapshot even
  // when requested after the socket update. Only Brain's receipt times can
  // order them. A lower position can be a real seek, completion or restart.
  BrainClient.prototype._snapshotProgress = function (mediaId, season, episode, incoming, read) {
    var live = this._liveProgress[this._progressTitle(mediaId)];
    if (!live) return incoming;
    var key = progressUnit(season, episode);
    var current = live[key];
    var edit = progressEdit(live, season, episode);
    var authoritative = read && (read.source === "home" || read.source === "detail");
    var boundary = current && (incoming === null ? current.confirmed : current.cleared);
    if ((boundary && (!read || read.revision < boundary)) ||
        (current && incoming === null && (!authoritative || read.revision < this._wsOpenRevision)) ||
        (edit && read && read.revision < edit.revision)) {
      return current && current.row !== undefined ? current.row : indexedPosition(live, season, episode);
    }
    if (edit && read) {
      // An aggregate rail can still be stale after a removal. A fresh
      // detail read or the next live receipt reconciles the affected scope.
      if (read.source === "detail" || !incoming || compareReceiptTimes(incoming.last_played, edit.clearedAt) > 0) edit.pending = false;
      if (edit.pending && !(current && current.row)) return null;
    }
    // A removal missed on the socket has no receipt time. Only explicit
    // nulls from live Home or detail requests started after the last
    // connection can clear a bookmark, including a provisional one.
    if (current && incoming === null) {
      if (current.row !== null) this.clearCachedHome();
      recordProgress(live, key, { row: null }, read.revision);
      return null;
    }
    var next = incoming && { row: incoming };
    if (!current || !current.row) {
      if (current && current.row === null && !authoritative) return null;
      var stored = progressReceipt(live, season, episode);
      if (next && stored && compareProgress(stored, next) > 0) return stored.row;
      if (current && next && authoritative) {
        recordProgress(live, key, isFinite(Date.parse(receiptTime(next))) ? next : {}, read.revision);
      }
      return incoming;
    }
    // A fresh read confirms this receipt even if another projection
    // already normalized the same timestamp to watched.
    var same = sameDatedReceipt(incoming, current.row);
    if (same && authoritative) current.confirmed = Math.max(current.confirmed, read.revision);
    if (next && compareProgress(next, current) > 0) {
      recordProgress(live, key, next, read && !same ? read.revision : current.revision);
      return incoming;
    }
    return current.row;
  };

  BrainClient.prototype._indexMediaItem = function (item, read, target) {
    if (!item || typeof item !== "object" || !item.id) return;
    var incoming = item.progress;
    if (incoming !== undefined) {
      var owner = incoming && /^(?:al|work):/.test(incoming.media_id) ? incoming.media_id : item.id;
      var id = this._progressTitle(owner);
      var season = target ? target.season : incoming && incoming.season;
      var episode = target ? target.episode : incoming && incoming.episode;
      item.progress = this._snapshotProgress(owner, season, episode, incoming, read);
      if (target) {
        // An arrival describes this episode alone. A null bookmark clears
        // that episode without replacing a different Continue Watching row.
        this.indexEpisode(owner, season, episode, item.progress);
      } else if (item.progress || this._liveProgress[id]) {
        var live = this._liveProgress[id] || (this._liveProgress[id] = Object.create(null));
        live.progress = item.progress;
        var p = item.progress;
        if (p && p.season != null && p.episode != null) this.indexEpisode(owner, p.season, p.episode, p);
      }
    }
    var existing = this._mediaIndex[String(item.id)];
    this._mediaIndex[String(item.id)] = {
      id: String(item.id),
      ids: item.ids || (existing && existing.ids) || inferIdsFromMediaId(item.id),
      kind: item.kind || (existing && existing.kind) || inferKindFromMediaId(item.id),
      title: item.title || (existing && existing.title) || "",
      original_language: item.original_language || (existing && existing.original_language),
      year: item.year != null ? item.year : (existing ? existing.year : undefined),
      runtime_mins: item.runtime_mins != null ? item.runtime_mins : (existing ? existing.runtime_mins : null)
    };
    return item.progress !== incoming;
  };

  // An extra, or a video of a folder card: it plays and reports under its own id, as a film.
  BrainClient.prototype._indexClip = function (id, clip, read) {
    if (!id) return false;
    // Folders, extras, shows and works all list clips. Whichever was asked for last knows best, and
    // an older answer that comes after it takes the bookmark already known.
    if (this._clips[id] > read.revision) {
      var live = this._liveProgress[this._progressTitle(id)];
      var known = live && live.progress || null;
      if (known === (clip.progress || null)) return false;
      clip.progress = known;
      return true;
    }
    this._clips[id] = read.revision;
    var item = {
      id: id, kind: "movie", title: clip.title || clip.filename,
      runtime_mins: clip.duration_secs > 0 ? Math.ceil(clip.duration_secs / 60) : null,
      // The Brain leaves out what the viewer never started.
      progress: clip.progress || null
    };
    this._indexMediaItem(item, read);
    if (item.progress === (clip.progress || null)) return false;
    clip.progress = item.progress;
    return true;
  };

  // A clip another screen reported on, if that report is now the last one known. Older ones are not.
  BrainClient.prototype.movedClip = function (progress) {
    if (!progress || !this._clips[progress.media_id]) return false;
    var live = this._liveProgress[this._progressTitle(progress.media_id)];
    return !!live && live.progress === progress;
  };

  BrainClient.prototype.getIndexedMedia = function (mediaId) {
    if (!mediaId) return null;
    var live = this._liveProgress[this._progressTitle(mediaId)];
    if (!this._mediaIndex[mediaId] && live && (live.progress || live.episodes)) this._indexMediaItem({ id: mediaId });
    var meta = this._mediaIndex[mediaId];
    if (!meta) return null;
    meta.progress = live && live.progress || null;
    meta.episodes = live && live.episodes;
    return meta;
  };

  BrainClient.prototype.indexEpisode = function (mediaId, season, episode, progress) {
    if (!mediaId || season == null || episode == null) return;
    var id = this._progressTitle(mediaId);
    var live = this._liveProgress[id] || (this._liveProgress[id] = Object.create(null));
    var episodes = live.episodes || (live.episodes = Object.create(null));
    if (!episodes[season]) episodes[season] = Object.create(null);
    episodes[season][episode] = progress || null;
    if (live.progress && live.progress.season === season && live.progress.episode === episode) live.progress = progress || null;
  };

  BrainClient.prototype.indexProgress = function (progress, source, previous) {
    if (!progress || !progress.media_id || this.viewer.id === "guest") return;
    var id = this._progressTitle(progress.media_id);
    var key = progressUnit(progress.season, progress.episode);
    var live = this._liveProgress[id] || (this._liveProgress[id] = Object.create(null));
    var current = progressReceipt(live, progress.season, progress.episode);
    // Catch supplies only a position. It cannot reopen a completed
    // episode already confirmed by a timestamped season receipt. A later
    // dated playback report can still establish a genuine rewatch.
    if (source === "catch") {
      delete this._pendingProgress[id];
      if (current && current.row.watched && isFinite(Date.parse(receiptTime(current)))) return;
    }
    var next = { row: progress };
    if (source === "local" && !progress.last_played) {
      var prior = receiptTime(previous);
      if (isFinite(Date.parse(prior))) next.after = prior;
    }
    // Receiving the same dated write twice cannot move it past a
    // read already in flight. Keep a stronger watched projection.
    var echo = current && current.revision && sameDatedReceipt(progress, current.row);
    if (current) {
      var order = compareProgress(next, current);
      if (order < 0 || (echo && order === 0)) return;
      // Without comparable dates a delayed POST cannot displace a row
      // that changed while the write was in flight.
      if (source === "local" && !isFinite(order) && (!previous || current.row !== previous.row)) return;
    }
    recordProgress(live, key, next, echo ? current.revision : ++this._progressRevision);
    var edit = progressEdit(live, progress.season, progress.episode);
    if (edit && edit.awaitingProgress) {
      // Undo on another screen broadcasts just the latest restored row.
      // Reads started during removal cannot erase the other episodes.
      edit.pending = false;
      edit.awaitingProgress = false;
      edit.revision = next.revision;
    }
    this._indexMediaItem({ id: progress.media_id, progress: progress });
    // Position-only Catch, a representative mark and an acknowledgement
    // with no clock or lower bound can be filled in by a fresh snapshot.
    // Keep the revision so a null already in flight can't erase them.
    if (source === "catch" || source === "mark" || (source === "local" && !receiptTime(next))) delete next.row;
  };

  BrainClient.prototype.watchedChanged = function (event) {
    // Brain identifies a season edit by one representative episode, after
    // sending its progress. Preserve that mark but invalidate the full scope.
    var season = event.scope === "title" ? null : event.season;
    var episode = event.scope === "season" || event.scope === "title" ? null : event.episode;
    var live = this._liveProgress[this._progressTitle(event.media_id)];
    var receipt = live && live[progressUnit(event.season, event.episode)];
    var marked = receipt && receipt.row;
    this.clearProgress(event.media_id, season, episode, event.watched, marked && marked.last_played);
    if (event.watched && marked && marked.watched) this.indexProgress(marked, "mark");
  };

  BrainClient.prototype.clearProgress = function (mediaId, season, episode, watched, lastPlayed) {
    if (!mediaId || this.viewer.id === "guest") return;
    function affected(row) {
      return row && (season == null || (row.season === season && (episode == null || row.episode === episode)));
    }
    var id = this._progressTitle(mediaId);
    var live = this._liveProgress[id];
    if (!live || season == null) live = this._liveProgress[id] = Object.create(null);
    var edits = live.edits || (live.edits = Object.create(null));
    if (season != null && episode == null) {
      for (var unit in live) if (unit.indexOf(season + "/") === 0) delete live[unit];
      for (var changed in edits) if (changed.indexOf(season + "/") === 0) delete edits[changed];
    }
    var key = progressUnit(season, episode);
    delete live[key];
    var revision = ++this._progressRevision;
    edits[key] = { revision: revision, written: revision, pending: !watched,
      awaitingProgress: !watched, clearedAt: lastPlayed };
    this.clearCachedHome();
    if (affected(this._pendingProgress[id])) delete this._pendingProgress[id];
    if (affected(live.progress)) live.progress = null;
    if (season != null && episode == null && live.episodes) delete live.episodes[season];
    if (episode != null) this.indexEpisode(mediaId, season, episode, null);
    return edits[key];
  };

  // Where the last known report leaves its episode or film, as Library's watch filters see it.
  // A resume point starts where the Brain's does (`has_resume_point`), not at the first second.
  // Null is unknown, as after a removal: unlike "", the Brain may have it anywhere.
  BrainClient.prototype.watchStateOf = function (progress) {
    if (!progress || !progress.media_id) return null;
    var receipt = progressReceipt(this._liveProgress[this._progressTitle(progress.media_id)], progress.season, progress.episode);
    if (!receipt) return null;
    var row = receipt.row;
    if (row.watched) return "watched";
    return row.percent > 1 || (row.duration_secs == null && !row.percent && row.position_secs > 0) ? "started" : "";
  };

  // Returns whether another screen removed it: this TV's own removals are answered over HTTP.
  BrainClient.prototype.historyRemoved = function (mediaId) {
    var title = this._progressTitle(mediaId);
    var edit = progressEdit(this._liveProgress[title]);
    // A removal acknowledged over HTTP can still be queued on the same
    // socket when Undo starts. Its echo is the same edit, exactly once.
    if (edit && edit.echoGeneration === this._wsGen && edit.awaitingProgress) {
      delete edit.echoGeneration;
      return false;
    }
    this.clearProgress(mediaId);
    return !this._historyRemovals[title];
  };

  BrainClient.prototype._indexMediaFromRaw = function (rawJson, read) {
    if (!rawJson) return rawJson;
    var self = this;
    var changed = false;
    function index(item, target) {
      if (self._indexMediaItem(item, read, target)) changed = true;
    }
    try {
      var data = JSON.parse(rawJson);
      if (!data || typeof data !== "object") return rawJson;
      var parts = data.work_native ? data.seasons : data.spine;
      var activePart = read && read.workId ? this._nativeParts["work:" + read.workId] ||
        { media_id: "work:" + read.workId } : null;
      if (Array.isArray(parts)) {
        for (var s = 0; s < parts.length; s++) {
          var part = parts[s];
          this._rememberPart(part);
          if (data.work_native && part.season_number === data.active_season) activePart = this._nativeParts["work:" + part.work_id];
        }
      }
      if (Array.isArray(data)) {
        for (var a = 0; a < data.length; a++) index(data[a]);
      }
      if (Array.isArray(data.rails)) {
        for (var r = 0; r < data.rails.length; r++) {
          var railItems = data.rails[r] && data.rails[r].items;
          if (Array.isArray(railItems)) {
            var arrival = /^newly_ready_/.test(data.rails[r].id);
            for (var i = 0; i < railItems.length; i++) {
              var card = railItems[i];
              index(card, arrival && card && card.up_next);
            }
          }
        }
      }
      if (Array.isArray(data.items)) {
        for (var j = 0; j < data.items.length; j++) index(data.items[j]);
      }
      if (Array.isArray(data.results)) {
        for (var k = 0; k < data.results.length; k++) index(data.results[k]);
      }
      if (Array.isArray(data.extras)) {
        data.extras.forEach(function (extra) { if (extra && self._indexClip(extra.id, extra, read)) changed = true; });
      }
      if (Array.isArray(data.items)) {
        data.items.forEach(function (video) { if (video && self._indexClip(video.media_id, video, read)) changed = true; });
      }
      if (data.show && data.show.id) index(data.show);
      if (data.item && data.item.id) index(data.item);
      if (data.media && data.media.id) index(data.media);
      if (data.id && data.ids) index(data);
      var mediaId = data.media_id || (data.item && data.item.id);
      if (mediaId && Array.isArray(data.episodes)) {
        for (var e = 0; e < data.episodes.length; e++) {
          var ep = data.episodes[e];
          if (!ep) continue;
          // Keep the display season for Zig. History belongs to the selected
          // work at local season 1 (season 0 for specials), even under another hero.
          // A special is its own work's, whatever list it is in.
          var host = ep.season === 0 && ep.work_id > 0
            ? this._nativeParts["work:" + ep.work_id] || { media_id: "work:" + ep.work_id } : activePart;
          var owner = host ? host.media_id : mediaId;
          var season = host ? (host.film ? null : (ep.season === 0 ? 0 : 1)) : ep.season;
          var episode = host && host.film ? null : ep.episode;
          var progress = this._snapshotProgress(owner, season, episode, ep.progress, read);
          if (progress !== ep.progress) {
            ep.progress = progress;
            changed = true;
          }
          if (host && host.film) this._indexMediaItem({ id: owner, progress: progress }, read);
          else this.indexEpisode(owner, season, episode, progress);
        }
      }
      if (changed) return JSON.stringify(data);
    } catch (_) {}
    return rawJson;
  };

  BrainClient.prototype._tokenMap = function () {
    return readJson(KEY_TOKENS, {});
  };

  BrainClient.prototype._pinMap = function () {
    return readJson(KEY_IDENTITY_PINS, {});
  };

  BrainClient.prototype.getPinnedFingerprint = function (brainId) {
    var id = brainId || this.brainId;
    if (!id) return "";
    var map = this._pinMap();
    return typeof map[id] === "string" ? map[id] : "";
  };

  BrainClient.prototype.savePinnedFingerprint = function (brainId, fingerprint) {
    if (!brainId || !fingerprint) return;
    var map = this._pinMap();
    map[brainId] = String(fingerprint);
    writeJson(KEY_IDENTITY_PINS, map);
  };

  BrainClient.prototype.getBearerForVerifiedBrain = function () {
    if (!this.verifiedBrainId || !this.verifiedFingerprint) return "";
    var map = this._tokenMap();
    var entry = map[this.verifiedBrainId];
    if (entry && typeof entry === "object") {
      return (entry.fingerprint === this.verifiedFingerprint && typeof entry.token === "string")
        ? entry.token
        : "";
    }
    // Legacy string token (pre-pinning): only honor once the brain's pin matches.
    if (typeof entry === "string" && this.getPinnedFingerprint(this.verifiedBrainId) === this.verifiedFingerprint) {
      return entry;
    }
    return "";
  };

  BrainClient.prototype.saveBearer = function (brainId, token, fingerprint) {
    if (!brainId || !token) return;
    var fp = fingerprint || this.verifiedFingerprint || this.getPinnedFingerprint(brainId);
    if (!fp) return;
    this.savePinnedFingerprint(brainId, fp);
    var map = this._tokenMap();
    map[brainId] = { token: String(token), fingerprint: String(fp) };
    writeJson(KEY_TOKENS, map);
  };

  // Arrivals are screen-specific, expiring judgements. Render them from
  // live Home only, including after upgrading from an older cache format.
  function offlineHome(raw) {
    if (typeof raw !== "string") return null;
    if (raw.indexOf("newly_ready") < 0) return raw;
    try {
      var home = JSON.parse(raw);
      if (!home || !Array.isArray(home.rails)) return null;
      home.rails = home.rails.filter(function (rail) {
        return rail && !/^newly_ready(?:_|$)/.test(rail.id);
      });
      return JSON.stringify(home);
    } catch (_) { return null; }
  }

  BrainClient.prototype.getCachedHome = function () {
    if (!this.verifiedBrainId || this.viewer.id == null || this.viewer.id === "guest") return null;
    var cache = readJson(KEY_HOME_CACHE, null);
    if (!cache || cache.brainId !== this.verifiedBrainId || cache.viewerId !== this.viewer.id || !cache.raw) return null;
    var raw = offlineHome(cache.raw);
    return this._indexMediaFromRaw(raw);
  };

  BrainClient.prototype.saveCachedHome = function (rawJson) {
    if (!this.verifiedBrainId || this.viewer.id == null || this.viewer.id === "guest" || !rawJson) return;
    var raw = offlineHome(rawJson);
    if (raw) writeJson(KEY_HOME_CACHE, { brainId: this.verifiedBrainId, viewerId: this.viewer.id, raw: raw, ts: Date.now() });
  };

  BrainClient.prototype.clearCachedHome = function () {
    try { localStorage.removeItem(KEY_HOME_CACHE); } catch (_) {}
    this.clearResponseCache();
  };

  BrainClient.prototype.setBaseUrl = function (rawUrl) {
    var norm = normalizeBaseUrl(rawUrl);
    var changed = this.baseUrl !== norm;
    this._connectGen += 1;
    this.disconnectWs();
    this.connected = false;
    this.verifiedBrainId = "";
    this.verifiedFingerprint = "";
    this.baseUrl = norm;
    if (changed) this.setViewer(null);
    else this.clearResponseCache();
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

  BrainClient.prototype._fetchWithTimeout = function (url, fetchOpts, timeoutMs, errPrefix, readBody) {
    var ctrl = typeof AbortController !== "undefined" ? new AbortController() : null;
    var timer = ctrl ? setTimeout(function () { ctrl.abort(); }, timeoutMs) : null;
    function done() { if (timer) clearTimeout(timer); }
    var reqOpts = extend(fetchOpts, ctrl ? { signal: ctrl.signal } : null);
    return fetch(url, reqOpts).then(function (r) {
      if (!r.ok) {
        done();
        var err = new Error((errPrefix || "HTTP") + " " + r.status);
        err.status = r.status;
        throw err;
      }
      return readBody(r).then(function (val) { done(); return val; }, function (err) { done(); throw err; });
    }, function (err) {
      done();
      throw err;
    });
  };

  // Unauthenticated /health probe: verifies brain_id BEFORE any bearer is ever sent.
  BrainClient.prototype.probeHealth = function (candidateUrl, timeoutMs, checkWan) {
    var norm = normalizeBaseUrl(candidateUrl || this.baseUrl);
    if (!norm) return Promise.reject(new Error("Invalid Brain address"));
    var healthUrl = norm + (checkWan ? "/health?check_wan=1" : "/health");
    return this._fetchWithTimeout(healthUrl, { method: "GET" }, timeoutMs || 3500, "Health HTTP", function (r) {
      return r.json();
    }).then(function (info) {
      if (!info || info.status !== "ok" || !info.brain_id) {
        throw new Error("Not a Velvet Brain");
      }
      return { url: norm, info: info };
    });
  };

  // Unauthenticated `/api/v1/identity/challenge`: proves Brain P-256 identity BEFORE any bearer is sent.
  BrainClient.prototype.verifyIdentity = function (candidateUrl, timeoutMs) {
    var self = this;
    var norm = normalizeBaseUrl(candidateUrl || this.baseUrl);
    if (!norm) return Promise.reject(new Error("Invalid Brain address"));
    var c = resolveWebCrypto(this._crypto);
    if (!c) return Promise.reject(new Error("WebCrypto unavailable for Brain identity verification"));
    var nonce = new Uint8Array(32);
    c.getRandomValues(nonce);

    return this._fetchWithTimeout(
      norm + "/api/v1/identity/challenge",
      { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ nonce: bytesToHex(nonce) }) },
      timeoutMs || 4500,
      "Identity challenge HTTP",
      function (r) { return r.json(); }
    ).then(function (proof) {
      return verifyIdentityProof(nonce, proof, self._crypto);
    });
  };

  BrainClient.prototype.connect = function (urlOverride, deviceProfile) {
    var self = this;
    if (deviceProfile) this.deviceProfile = deviceProfile;
    if (urlOverride) this.setBaseUrl(urlOverride);
    if (!this.baseUrl) return Promise.reject(new Error("No Brain address set"));

    var gen = ++this._connectGen;
    var targetUrl = this.baseUrl;
    function ensureCurrent() {
      if (gen !== self._connectGen || self.baseUrl !== targetUrl) {
        var stale = new Error("Connection superseded");
        stale.code = "CONNECT_SUPERSEDED";
        throw stale;
      }
    }

    return this.probeHealth(targetUrl, 4500).then(function (res) {
      ensureCurrent();
      return self.verifyIdentity(targetUrl, 4500).then(function (proof) {
        ensureCurrent();
        var brainId = String(res.info.brain_id);
        var pinned = self.getPinnedFingerprint(brainId);
        if (pinned && pinned !== proof.fingerprint) {
          self.connected = false;
          self.verifiedBrainId = "";
          self.verifiedFingerprint = "";
          self._emitStatus();
          var mismatch = new Error("Brain identity mismatch");
          mismatch.code = "IDENTITY_MISMATCH";
          throw mismatch;
        }
        if (!pinned && !proof.requireAuth) {
          self.savePinnedFingerprint(brainId, proof.fingerprint);
        }
        self.verifiedBrainId = brainId;
        self.verifiedFingerprint = proof.fingerprint;
        if (self.brainId !== brainId) self.setViewer(null);
        self.brainId = brainId;
        self.brainName = String(res.info.brain_name || "Velvet Brain");
        self.connected = true;
        self.requireAuth = false;
        try {
          localStorage.setItem(KEY_BRAIN_ID, self.verifiedBrainId);
        } catch (_) {}

        if (proof.requireAuth && !self.getBearerForVerifiedBrain()) {
          self.requireAuth = true;
          self._emitStatus();
          return { health: res.info, needsPairing: true, fingerprint: proof.fingerprint };
        }

        self._emitStatus();
        return self.registerDevice().catch(function (err) {
          ensureCurrent();
          if (err && err.status === 401) {
            self.requireAuth = true;
            self._emitStatus();
            return { needsPairing: true, health: res.info };
          }
          return { needsPairing: false, health: res.info };
        }).then(function (reg) {
          ensureCurrent();
          if (!reg || !reg.needsPairing) {
            self.connectWs();
          }
          return {
            health: res.info,
            needsPairing: !!(reg && reg.needsPairing),
            fingerprint: proof.fingerprint
          };
        });
      });
    });
  };

  // The play request waits on the brain's own 40 s addon deadline, so it gets a little longer.
  var PLAY_TIMEOUT_MS = 50000;
  var MAX_ERROR_BODY_CHARS = 4096;

  function cleanErrorText(value) {
    if (typeof value !== "string") return null;
    var text = value.replace(/[\u0000-\u001f\u007f-\u009f\u200b-\u200f\u2028-\u202e\u2060-\u2064\ufeff]/g, function (ch) {
      return /\s/.test(ch) ? " " : "";
    }).replace(/\s+/g, " ").trim();
    if (text.length > 240) text = text.slice(0, 240).trim();
    return text || null;
  }

  // Copies the brain's `{ code, error, hint }` onto a failed request's error. `message` and
  // `status` stay as they were, so callers that only look at those see no change.
  function readBrainError(err, body) {
    var parsed = null;
    if (typeof body === "string" && body && body.length <= MAX_ERROR_BODY_CHARS) {
      try { parsed = JSON.parse(body); } catch (_) { parsed = null; }
    }
    if (!parsed || typeof parsed !== "object") return err;
    if (typeof parsed.code === "string" && /^[A-Z0-9_]{1,64}$/.test(parsed.code)) err.code = parsed.code;
    if (typeof parsed.provider === "string" && /^(premiumize|realdebrid|alldebrid|torbox)$/.test(parsed.provider)) err.provider = parsed.provider;
    err.skipProvider = parsed.skip_provider === true && /^(UPSTREAM_ERROR|PROVIDER_(TIMEOUT|AUTH_FAILED|EXPIRED|RATE_LIMITED|QUOTA|UNREACHABLE)|TORBOX_MONTHLY_LIMIT)$/.test(err.code);
    var message = cleanErrorText(parsed.error);
    var hint = cleanErrorText(parsed.hint);
    if (message) err.serverMessage = message;
    if (hint) err.hint = hint;
    // PIN replies: counts only. A body value never overrides the Retry-After header.
    var attempts = boundedInt(parsed.attempts_left, 0, 255);
    if (attempts != null) err.attemptsLeft = attempts;
    var pinLength = boundedInt(parsed.pin_length, 4, 6);
    if (pinLength != null) err.pinLength = pinLength;
    var retry = boundedInt(parsed.retry_after, 0, 86400);
    if (retry != null && err.retryAfter == null) err.retryAfter = retry;
    return err;
  }

  function boundedInt(value, min, max) {
    if (typeof value !== "number" || !isFinite(value) || Math.floor(value) !== value) return null;
    return value < min || value > max ? null : value;
  }

  // Retry-After is delta-seconds or an HTTP date. Returns whole seconds, or null.
  function parseRetryAfter(value, nowMs) {
    if (typeof value !== "string" || !value.trim()) return null;
    var text = value.trim();
    if (/^\d{1,6}$/.test(text)) return Math.min(86400, parseInt(text, 10));
    var at = Date.parse(text);
    if (!isFinite(at)) return null;
    return Math.max(0, Math.min(86400, Math.ceil((at - (nowMs == null ? Date.now() : nowMs)) / 1000)));
  }

  // Rejects with `err.timeout = true` after `timeoutMs`, aborting the fetch where the TV can.
  function withTimeout(promise, timeoutMs, ctrl) {
    return new Promise(function (resolve, reject) {
      var timer = setTimeout(function () {
        if (ctrl) {
          try { ctrl.abort(); } catch (_) {}
        }
        var err = new Error("Brain request timed out");
        err.timeout = true;
        reject(err);
      }, timeoutMs);
      promise.then(function (val) {
        clearTimeout(timer);
        resolve(val);
      }, function (err) {
        clearTimeout(timer);
        reject(err);
      });
    });
  }

  // Only Brain endpoints that read or mutate a viewer's data (including discovery,
  // whose `library` summary is profile-scoped). Artwork, subtitles, pairing, device
  // registration and external URLs stay untagged.
  var PERSONAL_API = /^\/api\/v1\/(?:system\/status|library\/(?:facets|collection)|home|discovery|anime\/discovery|feed|search|recall|media|series|works|connections|history|saved|watched|progress|playback|pins|radar|profiles|streams\/(?:resolve|play|release|[^/]+\/(?:tracks|subs)))(?:\/|$)/;

  var LIBRARY_FILTERS = ["watch", "genre", "tag", "source"];

  // The connection failed, before the reply or part way through its body.
  function networkFailed(err) {
    if (err && typeof err === "object" && !err.status) err.networkError = true;
    throw err;
  }

  BrainClient.prototype.requestRaw = function (path, opts) {
    var self = this;
    if (!this.baseUrl) {
      var noBrain = new Error("Brain not connected");
      noBrain.networkError = true;
      return Promise.reject(noBrain);
    }
    var o = opts || {};
    var resolved;
    var baseOrigin;
    try {
      baseOrigin = new URL(this.baseUrl).origin;
      resolved = new URL(String(path || ""), this.baseUrl);
    } catch (_) {
      return Promise.reject(new Error("Invalid request URL"));
    }
    if (!isSafeHttpUrl(resolved.href)) {
      return Promise.reject(new Error("Unsafe request URL"));
    }
    var sameOrigin = resolved.origin === baseOrigin;
    var viewer = o.viewer || this.viewer;
    // Reconnecting to the same address also suspends writes until we know
    // it is still the same Brain, even if playback hasn't stopped yet.
    if ((viewer.id != null || viewer !== this.viewer) &&
        (viewer.baseUrl !== this.baseUrl || viewer.brainId !== this.verifiedBrainId)) {
      // Nothing was sent. Like an outage, it passes once the reconnect has checked the Brain.
      var unverified = new Error("Brain changed");
      unverified.networkError = true;
      return Promise.reject(unverified);
    }
    var extraHeaders = o.headers;
    if (extraHeaders) {
      var filtered = {};
      for (var hk in extraHeaders) {
        if (Object.prototype.hasOwnProperty.call(extraHeaders, hk) && !/^x-velvet-(device|profile)$/i.test(hk) &&
            (sameOrigin || hk.toLowerCase() !== "authorization")) {
          filtered[hk] = extraHeaders[hk];
        }
      }
      extraHeaders = filtered;
    }
    var fetchOpts = {
      method: o.method || "GET",
      headers: this._headers(extraHeaders, o.auth !== false && sameOrigin),
      body: o.body,
      signal: o.signal
    };
    if (o.cache) fetchOpts.cache = o.cache;
    if (sameOrigin && o.auth !== false && viewer.id && PERSONAL_API.test(resolved.pathname)) {
      var profile = profileHeader(viewer.id);
      if (!profile) return Promise.reject(new Error("Invalid viewer"));
      fetchOpts.headers["X-Velvet-Device"] = viewer.deviceId;
      // Lease cleanup is device-owned and can finish after the viewer has
      // switched. A stale profile header would reject the release.
      if (resolved.pathname !== "/api/v1/streams/release") fetchOpts.headers["X-Velvet-Profile"] = profile;
      // Fetch otherwise forwards custom headers across redirects.
      fetchOpts.redirect = "error";
      fetchOpts.cache = "no-store";
    }
    if (o.keepalive) fetchOpts.keepalive = true;
    var timeoutMs = o.timeoutMs > 0 ? o.timeoutMs : 0;
    var ctrl = timeoutMs && !o.signal && typeof AbortController !== "undefined" ? new AbortController() : null;
    if (ctrl) fetchOpts.signal = ctrl.signal;
    var savedRevision = this.savedRevision;
    var isPolicyRead = sameOrigin && fetchOpts.method === "GET" &&
      /^\/api\/v1\/(home|feed|library|media|search|recall|series|works|connections)(\/|$)/.test(resolved.pathname);
    var pending = fetch(resolved.href, fetchOpts).then(function (r) {
      if (r.status === 401 && sameOrigin && viewer === self.viewer) {
        self.requireAuth = true;
        self._emitStatus();
      }
      if (!r.ok) {
        if (r.status === 403 && savedRevision !== self.savedRevision && viewer === self.viewer && isPolicyRead) {
          return self.requestRaw(path, opts);
        }
        var err = new Error("HTTP " + r.status);
        err.status = r.status;
        var retryAfter = r.headers && typeof r.headers.get === "function" ? parseRetryAfter(r.headers.get("Retry-After")) : null;
        if (retryAfter != null) err.retryAfter = retryAfter;
        return r.text().then(function (body) {
          readBrainError(err, body);
          if (r.status === 409 && err.serverMessage === "profile_changed" && viewer === self.viewer &&
              fetchOpts.headers["X-Velvet-Profile"] && resolved.pathname.indexOf("/api/v1/profiles") !== 0 &&
              self.onProfileChanged) self.onProfileChanged();
          throw err;
        }, function () {
          throw err;
        });
      }
      return r.text().then(function (raw) {
        // The response can outlive a Saved mutation or same-viewer policy edit.
        // Do not let it overwrite the new state or refill the raw cache with the previous value.
        if (savedRevision !== self.savedRevision && viewer === self.viewer && isPolicyRead) {
          return self.requestRaw(path, opts);
        }
        return raw;
      }, networkFailed);
    }, networkFailed);
    return timeoutMs ? withTimeout(pending, timeoutMs, ctrl) : pending;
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

  BrainClient.prototype.getProfiles = function () {
    return this.requestJson("/api/v1/profiles?device_id=" + encodeURIComponent(this.deviceProfile.device_id),
      { timeoutMs: 10000, cache: "no-store" });
  };

  // `cmd.pin` (4–6 digits) is sent only when the TV keypad supplied one.
  // It is never logged or kept on the client.
  BrainClient.prototype.selectProfile = function (cmd) {
    var body = {
      device_id: this.deviceProfile.device_id,
      profile_id: cmd.profile_id,
      expected_profile_id: cmd.expected_profile_id,
      stop_playback: !!cmd.stop_playback
    };
    if (typeof cmd.pin === "string" && /^[0-9]{4,6}$/.test(cmd.pin)) body.pin = cmd.pin;
    return this.postJson("/api/v1/profiles/select", body, { timeoutMs: 10000 });
  };

  BrainClient.prototype.getRadar = function () {
    return this.requestJson("/api/v1/radar", { timeoutMs: 10000 });
  };

  BrainClient.prototype.setRadar = function (cmd) {
    var body = extend(cmd);
    delete body.cmd;
    return this.postJson("/api/v1/radar", body, { timeoutMs: 10000 });
  };

  BrainClient.prototype.getPlaybackPrefs = function () {
    return this.requestJson("/api/v1/playback/prefs", { timeoutMs: 10000 });
  };

  BrainClient.prototype.setPlaybackPrefs = function (patch) {
    return this.postJson("/api/v1/playback/prefs", patch, { timeoutMs: 10000 });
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
        device_name: prof.name || root.VelvetPlatform.info.fallbackProfile.name
      })
    }).then(function (res) {
      if (!res || !res.token) throw new Error("Enrollment returned no token");
      self.saveBearer(self.verifiedBrainId, res.token, self.verifiedFingerprint);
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
    var seq = ++this._homeSeq;
    var index = this._progressRead("home");
    return this.requestRaw("/api/v1/home").then(this.forViewer(function (txt) {
      if (seq !== self._homeSeq) return null;
      txt = index(txt);
      self.saveCachedHome(txt);
      return txt;
    }));
  };

  // `filters` narrows a `library:*` feed: any of watch, genre, tag and source, each only when set.
  BrainClient.prototype.getFeedRaw = function (feedKey, page, filters) {
    var self = this;
    var index = this._progressRead();
    var q = page > 0 ? ("?page=" + encodeURIComponent(String(page))) : "";
    if (/^library:/.test(feedKey) && filters) {
      var params = new URLSearchParams(q);
      LIBRARY_FILTERS.forEach(function (key) {
        if (typeof filters[key] === "string" && filters[key]) params.set(key, filters[key]);
      });
      q = params.toString() && "?" + params.toString();
    }
    var cacheKey = "feed:" + feedKey + ":" + String(page || 0);
    var cacheable = !/^(?:(?:history|saved|radar|newly_ready)(?:_|$)|library:)/.test(feedKey);
    if (cacheable) {
      var hit = this._cacheGet(cacheKey);
      if (hit) {
        var revision = this.savedRevision;
        return Promise.resolve(hit).then(this.forViewer(function (txt) {
          return revision === self.savedRevision ? txt : self.getFeedRaw(feedKey, page, filters);
        }));
      }
    }
    return this.requestRaw("/api/v1/feed/" + encodeURIComponent(feedKey) + q).then(this.forViewer(function (txt) {
      txt = index(txt);
      if (cacheable) self._cacheSet(cacheKey, txt);
      return txt;
    }));
  };

  // What one Library tab can be filtered by. Only for the viewer asking: see PERSONAL_API.
  BrainClient.prototype.getLibraryFacetsRaw = function (section) {
    return this.requestRaw("/api/v1/library/facets?section=" + encodeURIComponent(section),
      { cache: "no-store", timeoutMs: 10000 });
  };

  // The videos behind a `collection:*` card. Only for the viewer asking: see PERSONAL_API.
  // `ifNewest` drops the answer to a request that is not the newest: it knows older bookmarks.
  BrainClient.prototype.getCollectionRaw = function (id, ifNewest) {
    return this.requestRaw("/api/v1/library/collection/" + encodeURIComponent(id), { cache: "no-store", timeoutMs: 10000 })
      .then(ifNewest(this._progressRead("detail")));
  };

  // The extras of a title, from whichever detail lists them: a show by its number, a work of
  // anime by its own id, anything else by its card's. `ifNewest` as above.
  BrainClient.prototype.getExtrasRaw = function (opts, ifNewest) {
    var path = opts.show_id ? "series/" + encodeURIComponent(opts.show_id)
      : opts.work_id ? "works/" + encodeURIComponent(String(opts.work_id))
      : /^(?:al|work):/.test(opts.media_id) ? "works/by-media/" + encodeURIComponent(opts.media_id)
      : "media/" + encodeURIComponent(opts.media_id);
    var index = this._progressRead("detail");
    return this.requestRaw("/api/v1/" + path, { cache: "no-store", timeoutMs: 10000 }).then(ifNewest(function (raw) {
      return index(JSON.stringify({ extras: JSON.parse(raw).extras || [] }));
    }));
  };

  // Settles once every progress report this viewer has on its way is answered or has failed.
  BrainClient.prototype.progressSettled = function () {
    return Promise.all(this._progressWrites);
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

  // What every entry of a discovery catalog carries.
  function isDiscoveryCategory(c) {
    return !!c && [c.id, c.section, c.label].every(function (text) {
      return typeof text === "string" && text !== "";
    });
  }

  // The base catalog has every section, so without it, or with one that cannot
  // be read down to its last entry, there is no catalog to show: the failure is
  // the caller's, who keeps the shelves on screen. Resolves with that catalog as the Brain sent it,
  // and with all of them merged.
  BrainClient.prototype.getMergedDiscovery = function (wrestlingEnabled) {
    var baseP = this.getDiscoveryRaw().then(function (raw) {
      var base = JSON.parse(raw);
      if (!base || !Array.isArray(base.categories) || !base.categories.every(isDiscoveryCategory)) {
        throw new Error("Unreadable discovery");
      }
      return raw;
    });
    var animeP = this.getAnimeDiscoveryRaw().catch(function () { return null; });
    var wrestP = wrestlingEnabled ? this.getWrestlingDiscoveryRaw().catch(function () { return null; }) : Promise.resolve(null);
    return Promise.all([baseP, animeP, wrestP]).then(function (parts) {
      return { base: parts[0], merged: mergeDiscoveryPayloads(parts[0], parts[1], parts[2]) };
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

  var SPECIALS_QUERY = "?scope=specials";

  // Specials an `.nfo` places stay between the episodes of a work. All of them are in the Specials list.
  BrainClient.prototype.workQuery = function () {
    return "?inline_specials=1&split_specials=1" + (this.ownedOnly ? "&owned_only=1" : "");
  };

  // `showId` is a TMDb id, or the `tt…` of a show no TMDb id is known for.
  BrainClient.prototype.episodeQuery = function () {
    return "?inline_specials=1" + (this.ownedOnly ? "&owned_only=1" : "");
  };

  BrainClient.prototype.getSeriesRaw = function (showId) {
    var index = this._progressRead("detail");
    return this.requestRaw("/api/v1/series/" + encodeURIComponent(String(showId)) + this.episodeQuery()).then(index);
  };

  BrainClient.prototype.getSeasonRaw = function (showId, season) {
    var index = this._progressRead("detail");
    return this.requestRaw("/api/v1/series/" + encodeURIComponent(String(showId)) + "/season/" +
      encodeURIComponent(String(season)) + this.episodeQuery()).then(index);
  };

  BrainClient.prototype._fetchAllWorkUnits = function (workId, expectedTotal, query) {
    var self = this;
    var all = [];
    var pageLimit = 100;
    var maxPages = 20;
    var total = expectedTotal || 0;

    function fetchPage(from, pageNum) {
      if (pageNum >= maxPages) return Promise.resolve(all);
      var url = "/api/v1/works/" + encodeURIComponent(String(workId)) +
        "/units" + query + "&from=" + encodeURIComponent(String(from)) +
        "&limit=" + encodeURIComponent(String(pageLimit));
      return self.requestJson(url).then(self.forViewer(function (pageJson) {
        var units = pageJson && Array.isArray(pageJson.units) ? pageJson.units : [];
        for (var i = 0; i < units.length; i++) all.push(units[i]);
        if (pageJson && typeof pageJson.total === "number" && pageJson.total > total) {
          total = pageJson.total;
        }
        if (units.length === 0 || all.length >= total || units.length < pageLimit) {
          return all;
        }
        return fetchPage(from + units.length, pageNum + 1);
      }));
    }

    return fetchPage(1, 0);
  };

  BrainClient.prototype.getWorkRaw = function (workIdOrOpts, fallbackMediaId) {
    var self = this;
    var index = this._progressRead("detail");
    var workId = 0;
    var mediaId = "";
    if (workIdOrOpts && typeof workIdOrOpts === "object") {
      workId = Number(workIdOrOpts.workId || workIdOrOpts.work_id || 0);
      mediaId = String(workIdOrOpts.mediaId || workIdOrOpts.media_id || "");
    } else {
      workId = Number(workIdOrOpts || 0);
      mediaId = typeof fallbackMediaId === "string" ? fallbackMediaId : "";
    }
    var path;
    if (workId > 0) {
      path = "/api/v1/works/" + encodeURIComponent(String(workId));
    } else if (mediaId) {
      path = "/api/v1/works/by-media/" + encodeURIComponent(mediaId);
    } else {
      return Promise.reject(new Error("Missing work_id and media_id"));
    }
    var query = this.workQuery();
    return this.requestRaw(path + query).then(this.forViewer(function (workTxt) {
      var revision = self.savedRevision;
      workTxt = index(workTxt);
      var parsed = null;
      try { parsed = JSON.parse(workTxt); } catch (_) { parsed = null; }
      var activeWorkId = parsed && (parsed.active_work_id || parsed.work_id || 0);
      var totalUnits = parsed && typeof parsed.total_units === "number" ? parsed.total_units : 0;
      var inlineCount = parsed && Array.isArray(parsed.units) ? parsed.units.length : 0;
      var specials = parsed && parsed.total_units === 0 ? parsed.specials_count : 0;
      // With nothing else to list, a failure to read the specials is the page's.
      var unitsPromise = activeWorkId > 0 && specials > 0
        ? self._fetchAllWorkUnits(activeWorkId, specials, SPECIALS_QUERY)
        : (activeWorkId > 0 && totalUnits > inlineCount)
        ? self._fetchAllWorkUnits(activeWorkId, totalUnits, query).catch(function () { return null; })
        : Promise.resolve(null);
      return unitsPromise.then(self.forViewer(function (fullUnits) {
        if (revision !== self.savedRevision) return self.getWorkRaw(workIdOrOpts, fallbackMediaId);
        var adapted = adaptWorkDetailToSeries(parsed || workTxt, fullUnits, mediaId || undefined);
        return adapted ? index(adapted) : workTxt;
      }));
    }));
  };

  BrainClient.prototype.getWorkSeasonRaw = function (workId, seasonNumber, rootMediaId, partName) {
    var self = this;
    var index = this._progressRead("detail", workId);
    var wid = Number(workId || 0);
    if (wid <= 0) return Promise.reject(new Error("Invalid work_id"));
    var sn = workSeasonNumber(seasonNumber);
    var revision = this.savedRevision;
    return this._fetchAllWorkUnits(wid, 0, sn === 0 ? SPECIALS_QUERY : this.workQuery()).then(this.forViewer(function (allUnits) {
      if (revision !== self.savedRevision) return self.getWorkSeasonRaw(workId, seasonNumber, rootMediaId, partName);
      var part = self._nativeParts["work:" + wid];
      var adapted = adaptWorkUnitsToSeason(allUnits, sn, rootMediaId || ("work:" + wid), partName, part && part.entity_kind, wid);
      return index(adapted);
    }));
  };

  // `signal` (optional AbortSignal) lets the caller drop a superseded query mid-flight.
  BrainClient.prototype.searchRaw = function (query, signal) {
    var index = this._progressRead();
    return this.requestRaw("/api/v1/search?q=" + encodeURIComponent(query), { signal: signal }).then(index);
  };

  BrainClient.prototype.recallRaw = function (query, signal) {
    return this.requestRaw("/api/v1/recall?q=" + encodeURIComponent(query), { signal: signal });
  };

  BrainClient.prototype.getMedia = function (mediaId) {
    var self = this;
    var read = { revision: ++this._progressRevision, source: "detail" };
    return this.requestJson("/api/v1/media/" + encodeURIComponent(mediaId)).then(this.forViewer(function (data) {
      var item = (data && (data.item || data.media)) || data;
      self._indexMediaItem(item, read);
      return item;
    }));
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
    var r = req || {};
    var kind = r.kind || inferKindFromMediaId(r.media_id, r.season, r.episode);
    var scope = r.scope || (r.episode != null ? "episode" : (r.season != null ? "season" : "title"));
    var body = {
      media_id: r.media_id,
      kind: kind,
      title: r.title || "",
      watched: !!r.watched,
      scope: scope
    };
    if (r.season != null) body.season = r.season;
    if (r.episode != null) body.episode = r.episode;
    if (r.work_id != null && r.work_id > 0) body.work_id = r.work_id;
    var self = this;
    var revision = this._progressRevision;
    return this.postJson("/api/v1/watched", body).then(this.forViewer(function (result) {
      // The socket carries the representative episode. An HTTP reply that
      // arrives second must not clear that richer update (or a later Undo).
      var edit = progressEdit(self._liveProgress[self._progressTitle(body.media_id)], body.season, body.episode);
      if ((!edit || edit.revision <= revision) && result && result.ok !== false && result.updated !== 0) {
        self.watchedChanged(body);
      }
      return result;
    }));
  };

  BrainClient.prototype.removeHistory = function (mediaId) {
    var self = this;
    var revision = this._progressRevision;
    var generation = this._wsGen;
    var removals = this._historyRemovals;
    var title = this._progressTitle(mediaId);
    removals[title] = (removals[title] || 0) + 1;
    var settled = function () { removals[title] -= 1; };
    var request = this.postJson("/api/v1/history/remove", { media_id: mediaId });
    request.then(settled, settled);
    return request.then(this.forViewer(function (result) {
      var edit = progressEdit(self._liveProgress[self._progressTitle(mediaId)]);
      if (!edit || edit.revision <= revision) {
        var cleared = self.clearProgress(mediaId);
        if (cleared && result && result.removal_id) cleared.echoGeneration = generation;
      }
      return result;
    }));
  };

  BrainClient.prototype.restoreHistory = function (removalId) {
    var self = this;
    var revision = this._progressRevision;
    return this.postJson("/api/v1/history/restore", { removal_id: removalId }).then(this.forViewer(function (result) {
      if (result && result.media_id && result.restored_rows > 0) {
        var progress = result.latest_progress;
        var live = self._liveProgress[self._progressTitle(result.media_id)];
        var edit = progressEdit(live, progress && progress.season, progress && progress.episode);
        // Its own broadcast may arrive first. Only a subsequent edit
        // supersedes this Undo, for both the resume cache and Zig.
        if ((edit && edit.written > revision) ||
            replyWasCleared(live, progress, revision, progress && progress.last_played)) return { ok: false };
        self.indexProgress(progress);
      }
      return result;
    }));
  };

  BrainClient.prototype.getSegments = function (mediaId, season, episode, workId) {
    var sn = Number(season || 0);
    var ep = Number(episode || 0);
    // Work timelines are keyed by unit number alone. Avoid regular episode N for special N.
    if (season === 0) return Promise.resolve(null);
    if (workId && Number(workId) > 0 && ep > 0) {
      return this.requestJson(
        "/api/v1/works/" + encodeURIComponent(String(workId)) +
        "/units/" + encodeURIComponent(String(ep)) + "/timeline"
      ).catch(function () { return null; });
    }
    var m = /^(?:series|tv|anime):(\d+)$/.exec(String(mediaId || ""));
    if (!m || sn <= 0 || ep <= 0) return Promise.resolve(null);
    return this.requestJson(
      "/api/v1/series/" + encodeURIComponent(m[1]) +
      "/season/" + encodeURIComponent(String(sn)) +
      "/episode/" + encodeURIComponent(String(ep)) + "/segments"
    ).catch(function () { return null; });
  };

  BrainClient.prototype.getTrailer = function (kind, tmdbId) {
    if (!tmdbId) return Promise.resolve(null);
    var k = kind === "movie" ? "movie" : "tv";
    return this.requestJson("/api/v1/trailer/" + encodeURIComponent(k) + "/" + encodeURIComponent(String(tmdbId)))
      .catch(function () { return null; });
  };

  BrainClient.prototype.postPlaybackOutcome = function (payload, viewer) {
    viewer = viewer || this.viewer;
    if (viewer.id === "guest") return Promise.resolve();
    var body = extend(payload, {
      device_id: viewer.deviceId || (this.deviceProfile && this.deviceProfile.device_id)
    });
    if (viewer.id) body.viewer_id = viewer.id;
    if (!body.result && body.status) {
      body.result = body.status;
    }
    delete body.status;
    return this.postJson("/api/v1/playback/outcome", body, { viewer: viewer }).catch(function () {});
  };

  BrainClient.prototype.getSubtitleSync = function (syncId) {
    if (!syncId) return Promise.resolve(null);
    return this.requestJson("/api/v1/subtitles/sync?id=" + encodeURIComponent(String(syncId)))
      .catch(function () { return null; });
  };

  // Lazy Brain release status (`GET /api/v1/system/update`, a cache-only read on the Brain).
  BrainClient.prototype.getUpdateStatusRaw = function (timeoutMs) {
    if (!this.baseUrl || !this.connected) return Promise.reject(new Error("Brain not connected"));
    return this._fetchWithTimeout(
      this.baseUrl + "/api/v1/system/update",
      { method: "GET", headers: this._headers(), cache: "no-store" },
      timeoutMs || 4000,
      "HTTP",
      function (r) { return r.text(); }
    );
  };

  BrainClient.prototype.getServiceStatusRaw = function (timeoutMs) {
    if (!this.baseUrl || !this.connected) return Promise.reject(new Error("Brain not connected"));
    if (!this.viewer || !this.viewer.id) return Promise.reject(new Error("No viewer"));
    return this.requestRaw("/api/v1/system/status", { cache: "no-store", timeoutMs: timeoutMs || 4000 });
  };

  BrainClient.prototype.resolveStreamsRaw = function (req, picker) {
    var self = this;
    var deviceId = this.deviceProfile ? this.deviceProfile.device_id : undefined;
    var mediaId = req && req.media_id ? String(req.media_id) : "";
    var cached = mediaId ? this._mediaIndex[mediaId] : null;
    var hasMeta = Boolean(req && req.ids && req.kind && req.title) || Boolean(cached && cached.ids && cached.title);
    var metaPromise = hasMeta || !mediaId
      ? Promise.resolve(cached)
      : this.getMedia(mediaId).catch(function () { return cached; });

    return metaPromise.then(this.forViewer(function (meta) {
      var payload = buildStreamResolvePayload(req || {}, meta, deviceId);
      var headers = { "Content-Type": "application/json" };
      if (picker) headers["X-Velvet-Picker"] = "1";
      return self.requestRaw("/api/v1/streams/resolve", {
        method: "POST",
        headers: headers,
        body: JSON.stringify(payload)
      });
    }));
  };

  BrainClient.prototype.forgetPrint = function (pin) {
    return this.postJson("/api/v1/pins/" + pin.work + "/clear", {
      cut: "default", expected: { pin_id: pin.id, revision: pin.revision }
    });
  };

  BrainClient.prototype.playStream = function (req) {
    var payload = extend(req, {
      device_id: this.deviceProfile ? this.deviceProfile.device_id : undefined
    });
    return this.postJson("/api/v1/streams/play", payload, { timeoutMs: PLAY_TIMEOUT_MS });
  };

  // `abandonedPlaybackId`: a source switch dropped before it started. The Brain gives the
  // playhead back to the play this TV never left.
  BrainClient.prototype.releaseStream = function (leaseId, keepalive, viewer, abandonedPlaybackId) {
    if (!leaseId && !abandonedPlaybackId) return Promise.resolve();
    var body = { lease_id: leaseId || undefined };
    if (abandonedPlaybackId) {
      body.abandoned_playback_id = abandonedPlaybackId;
      body.device_id = (viewer && viewer.deviceId) || (this.deviceProfile && this.deviceProfile.device_id);
    }
    return this.requestRaw("/api/v1/streams/release", {
      viewer: viewer,
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
      keepalive: !!keepalive
    }).catch(function () {});
  };

  BrainClient.prototype.postProgress = function (payload, keepalive, viewer) {
    var self = this;
    viewer = viewer || this.viewer;
    if (viewer.id === "guest" && !(payload.lease_id || payload.playback_id)) return Promise.resolve(null);
    var body = extend(payload, {
      device_id: viewer.deviceId || (this.deviceProfile && this.deviceProfile.device_id)
    });
    if (viewer.id) body.viewer_id = viewer.id;
    var key = self._progressTitle(body.media_id);
    var previous = progressReceipt(self._liveProgress[key], body.season, body.episode);
    var revision = self._progressRevision;
    if (viewer === self.viewer && viewer.id !== "guest") self._pendingProgress[key] = body;
    var write = this.requestJson("/api/v1/progress", {
      viewer: viewer,
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
      keepalive: !!keepalive
    }).catch(function () { return null; }).then(function (ack) {
      // A later report, edit or handoff retires this write. Reads don't:
      // Stop requests Home concurrently and either response can arrive first.
      if (viewer !== self.viewer || self._pendingProgress[key] !== body) return ack;
      delete self._pendingProgress[key];
      if (ack && ack.applied === true && !replyWasCleared(self._liveProgress[key], body, revision, ack.receipt_at)) {
        self.indexProgress({ media_id: body.media_id, season: body.season, episode: body.episode,
          kind: body.kind, title: body.title, duration_secs: body.duration_secs,
          last_played: isFinite(Date.parse(ack.receipt_at)) ? ack.receipt_at : undefined,
          position_secs: body.position_secs, percent: body.percent, watched: body.watched }, "local", previous);
      } else if (ack === null && viewer === self.viewer && viewer.id !== "guest" && body.playback_id &&
          !self._replaced(body)) {
        // Queue the latest failed fenced bookmark so it flushes once Brain reconnects.
        self._queuedFinalProgress = { viewer: viewer, body: body };
      }
      return ack;
    });
    // A film the previous viewer left still reports as them. Nobody here waits for that.
    if (viewer === this.viewer) {
      var writes = this._progressWrites;
      var settled = function () { writes.splice(writes.indexOf(write), 1); };
      writes.push(write);
      write.then(settled, settled);
    }
    return write;
  };

  // `playbackId` now plays this unit. What an older play of it has queued, or fails to send from
  // here on, is out of date: flushed later, it could take the unit back.
  BrainClient.prototype.unitStarted = function (mediaId, season, episode, playbackId) {
    this._startedUnit = { key: this._progressTitle(mediaId), unit: progressUnit(season, episode), playbackId: playbackId };
    var queued = this._queuedFinalProgress;
    if (queued && this._replaced(queued.body)) this._queuedFinalProgress = null;
  };

  BrainClient.prototype._replaced = function (body) {
    var started = this._startedUnit;
    return !!started && body.playback_id !== started.playbackId &&
      this._progressTitle(body.media_id) === started.key && progressUnit(body.season, body.episode) === started.unit;
  };

  BrainClient.prototype.flushQueuedProgress = function () {
    var queued = this._queuedFinalProgress;
    if (!queued || queued.viewer !== this.viewer) return;
    this._queuedFinalProgress = null;
    this.postProgress(queued.body, false, queued.viewer);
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
      viewer: o.viewer,
      signal: o.signal
    });
  };

  BrainClient.prototype.fetchDirectVtt = function (vttPath, fromSecs, signal, viewer) {
    var sep = vttPath.indexOf("?") >= 0 ? "&" : "?";
    var url = vttPath + (typeof fromSecs === "number" && isFinite(fromSecs) ? (sep + "from=" + fromSecs.toFixed(3)) : "");
    return this.requestRaw(url, { signal: signal, viewer: viewer });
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
      var connectTimer = setTimeout(function () {
        if (gen !== self._wsGen || self.ws !== ws) return;
        if (ws.readyState === 0) {
          try { ws.close(); } catch (_) {}
        }
      }, 6000);
      ws.onopen = function () {
        clearTimeout(connectTimer);
        if (gen !== self._wsGen) { ws.close(); return; }
        self.wsConnected = true;
        self._wsOpenRevision = ++self._progressRevision;
        self._wsAttempt = 0;
        if (self.deviceProfile) {
          self.sendWsEvent({ type: "register_device", profile: self.deviceProfile });
        }
        self.flushQueuedProgress();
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
        clearTimeout(connectTimer);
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

  // The Brain validated this against the viewer's progress, which may not be indexed on this TV yet.
  function resumePart(res) {
    var saved = res && res.resume_part;
    if (!saved || typeof saved.candidate_id !== "string" || !saved.candidate_id.trim() ||
        !Number.isFinite(saved.bookmark_secs) || saved.bookmark_secs < 0 ||
        !Number.isFinite(saved.start_secs) || saved.start_secs < 0) return null;
    return { at: saved.bookmark_secs, id: saved.candidate_id, startSecs: saved.start_secs };
  }

  // The split copy of an episode (`episode_parts`) that candidate `id` belongs to, at that file.
  // Null for an ordinary source.
  function episodePart(res, id) {
    var copies = res && Array.isArray(res.episode_parts) ? res.episode_parts : [];
    var candidates = res && Array.isArray(res.candidates) ? res.candidates : [];
    for (var i = 0; i < copies.length; i++) {
      var files = [];
      var parts = copies[i] && Array.isArray(copies[i].parts) ? copies[i].parts : [];
      parts.forEach(function (part) {
        if (!part || !part.candidate_id || !(part.part > 0)) return;
        var rows = candidates.filter(function (c) { return c && c.id === part.candidate_id; });
        if (rows.length === 1) files.push({ number: part.part, candidate: rows[0] });
      });
      if (files.length < 2) continue;
      var total = Math.max(copies[i].total || 0, files[files.length - 1].number);
      var at = partAt({ total: total, files: files }, id);
      if (at) return at;
    }
    return null;
  }

  // The same copy at the file `id`, or null when that is not one of its files.
  function partAt(part, id) {
    for (var i = 0; i < part.files.length; i++) {
      var file = part.files[i];
      if (file.candidate.id === id) {
        return { total: part.total, files: part.files, index: i, number: file.number, candidate: file.candidate };
      }
    }
    return null;
  }

  function nextPart(part) {
    var file = part && part.files[part.index + 1];
    return file ? partAt(part, file.candidate.id) : null;
  }

  var exported = {
    episodePart: episodePart,
    resumePart: resumePart,
    partAt: partAt,
    nextPart: nextPart,
    BrainClient: BrainClient,
    profileHeader: profileHeader,
    buildStreamResolvePayload: buildStreamResolvePayload,
    mergeDiscoveryPayloads: mergeDiscoveryPayloads,
    composeSearchHomeSnapshot: composeSearchHomeSnapshot,
    adaptWorkDetailToSeries: adaptWorkDetailToSeries,
    adaptWorkUnitsToSeason: adaptWorkUnitsToSeason,
    unitName: unitName,
    normalizeBaseUrl: normalizeBaseUrl,
    isSafeHttpUrl: isSafeHttpUrl,
    hexToBytes: hexToBytes,
    bytesToHex: bytesToHex,
    derEcdsaToP1363: derEcdsaToP1363,
    verifyIdentityProof: verifyIdentityProof,
    parseRetryAfter: parseRetryAfter
  };
  if (typeof module !== "undefined" && module.exports) {
    module.exports = exported;
  } else {
    root.VelvetBrain = exported;
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
