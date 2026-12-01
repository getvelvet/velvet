// Real-Debrid resolver.
//   check-cache: GET  /torrents/instantAvailability/<h1>/<h2>...
//   resolve:     POST /torrents/addMagnet -> GET /torrents/info/{id}
//                POST /torrents/selectFiles/{id} -> GET /torrents/info/{id}
//                POST /unrestrict/link
// The "realdebrid" auth slot makes the host add `Authorization: Bearer` for
// api.real-debrid.com only; this plugin never sees the token.

///|
let api = "https://api.real-debrid.com/rest/1.0"

///|
let batch = 40

///|
pub fn meta() -> @types.PluginMeta {
  {
    id: "realdebrid",
    name: "Real-Debrid",
    version: "0.1.0",
    roles: ["debrid"],
    allowed_hosts: ["api.real-debrid.com"],
  }
}

///|
fn rd(method_ : String, path : String, form : Array[(String, String)]) -> Result[Json, String] {
  // Five resolve requests plus cleanup fit under the host's 20-second guest budget.
  let res = if form.is_empty() {
    @common.fetch_json(method_, api + path, slot=Some("realdebrid"), timeout_ms=3000)
  } else {
    @common.post_form(api + path, form, slot=Some("realdebrid"), timeout_ms=3000)
  }
  match res {
    Ok(j) =>
      match @common.get_str(j, "error") {
        Some(e) => Err("real-debrid: " + e)
        None => Ok(j)
      }
    Err(e) => Err("real-debrid: " + e)
  }
}

///|
/// An entry is cached when it has at least one non-empty `rd` variant.
fn variant_cached(entry : Json) -> Bool {
  for v in @common.get_arr(entry, "rd") {
    match v {
      Object(m) => if m.length() > 0 { return true }
      _ => ()
    }
  }
  false
}

///|
/// None indicates that more requests to the cache endpoint would also fail.
fn cache_body(status : UInt, text : String) -> Result[Json?, String] {
  let body = @common.parse_json(text).unwrap_or(Json::null())
  let error = @common.get_str(body, "error").unwrap_or("")
  let code = @common.get_num(body, "error_code").unwrap_or(0.0)
  if status == 401U || code == 8.0 ||
    error == "bad_token" || error == "bad token" {
    return Err("real-debrid: bad token")
  }
  if code == 9.0 || code == 14.0 || code == 15.0 || error == "permission_denied" {
    return Err("real-debrid: permission denied")
  }
  if code == 37.0 || code == 34.0 || code == 5.0 || error == "disabled_endpoint" ||
    status == 404U || status == 410U || status == 429U {
    return Ok(None)
  }
  if status < 200U || status >= 300U || !error.is_empty() {
    return Ok(Some(Json::null()))
  }
  Ok(Some(body))
}

///|
test "cache errors are misses unless authentication fails" {
  for (status, body) in [
    (503U, "service unavailable"),
    (403U, "{\"error\":\"temporary_failure\"}"),
  ] {
    assert_true(cache_body(status, body) == Ok(Some(Json::null())))
  }
  assert_true(cache_body(403U, "{\"error_code\":37}") == Ok(None))
  assert_true(cache_body(200U, "{\"error\":\"disabled_endpoint\"}") == Ok(None))
  for (status, body) in [
    (401U, ""),
    (403U, "{\"error_code\":8}"),
    (200U, "{\"error\":\"bad_token\"}"),
  ] {
    assert_true(cache_body(status, body) == Err("real-debrid: bad token"))
  }
  assert_true(
    cache_body(403U, "{\"error\":\"permission_denied\",\"error_code\":9}") ==
    Err("real-debrid: permission denied"),
  )
}

///|
pub fn check_cache(info_hashes : Array[String]) -> Result[Array[Bool], String] {
  let count = info_hashes.length()
  let out = Array::make(count, false)
  if count == 0 { return Ok(out) }
  let chunks = (count - 1) / batch + 1
  // Leave time for host overhead within the five-second guest budget.
  let timeout = 4000 / chunks
  let timeout_ms = timeout.clamp(min=1, max=2000).reinterpret_as_uint()
  let mut start = 0
  while start < count {
    let end = (start + batch).min(count)
    let parts : Array[String] = []
    for i = start; i < end; i = i + 1 {
      parts.push(@common.url_encode(info_hashes[i].to_lower()))
    }
    let body = match @common.request(
      "GET",
      api + "/torrents/instantAvailability/" + parts.join("/"),
      slot=Some("realdebrid"),
      timeout_ms~,
    ) {
      Ok(response) =>
        match cache_body(response.status, @common.body_text(response)) {
          Ok(Some(b)) => b
          Ok(None) => break
          Err(e) => return Err(e)
        }
      // Cache availability is advisory. Keep processing the remaining chunks.
      Err(_) => Json::null()
    }
    for i = start; i < end; i = i + 1 {
      let h = info_hashes[i]
      let entry = match @common.get(body, h.to_lower()) {
        Some(e) => Some(e)
        None => @common.get(body, h.to_upper())
      }
      if entry is Some(e) { out[i] = variant_cached(e) }
    }
    start = end
  }
  Ok(out)
}

///|
fn torrent_files(info : Json) -> Array[@common.TorrentFile] {
  let files : Array[@common.TorrentFile] = []
  for f in @common.get_arr(info, "files") {
    match (@common.get_num(f, "id"), @common.get_str(f, "path")) {
      (Some(id), Some(p)) =>
        files.push({ key: id.to_int(), path: p, size: @common.get_u64(f, "bytes").unwrap_or(0) })
      _ => ()
    }
  }
  files
}

///|
fn discard(id : String) -> Unit {
  ignore(@common.request("DELETE", api + "/torrents/delete/" + id, slot=Some("realdebrid")))
}

///|
pub fn resolve(
  info_hash : String,
  file_idx : UInt?,
  season : UInt?,
  episode : UInt?,
) -> Result[@types.ResolvedStream, String] {
  let magnet = "magnet:?xt=urn:btih:" + info_hash.to_lower()
  let added = match rd("POST", "/torrents/addMagnet", [("magnet", magnet)]) {
    Ok(j) => j
    Err(e) => return Err(e)
  }
  let id = match @common.get_str(added, "id") {
    Some(id) => id
    None => return Err("real-debrid: addMagnet returned no torrent id")
  }
  let result = resolve_added(id, file_idx, season, episode)
  if result is Err(_) {
    discard(id)
  }
  result
}

///|
fn resolve_added(
  id : String,
  file_idx : UInt?,
  season : UInt?,
  episode : UInt?,
) -> Result[@types.ResolvedStream, String] {
  let info = match rd("GET", "/torrents/info/" + id, []) {
    Ok(j) => j
    Err(e) => return Err(e)
  }
  let files = torrent_files(info)
  // Real-Debrid file ids are 1-based in torrent order; Stremio fileIdx is 0-based.
  let rd_hint = match file_idx {
    Some(i) => Some(i + 1U)
    None => None
  }
  let chosen = match @common.select_file(files, rd_hint, season, episode) {
    Some(f) => f
    None => {
      return Err(
        match episode {
          Some(_) => "real-debrid: no file matches the requested episode"
          None => "real-debrid: no playable video file in torrent"
        },
      )
    }
  }
  match rd("POST", "/torrents/selectFiles/" + id, [("files", chosen.key.to_string())]) {
    Ok(_) => ()
    Err(e) => return Err(e)
  }
  let ready = match rd("GET", "/torrents/info/" + id, []) {
    Ok(j) => j
    Err(e) => return Err(e)
  }
  let status = @common.get_str(ready, "status").unwrap_or("unknown")
  let link = match @common.get_arr(ready, "links") {
    [first, ..] => @common.as_str(first)
    _ => None
  }
  let link = match (status, link) {
    ("downloaded", Some(l)) => l
    _ => {
      return Err("real-debrid: torrent is not cached (status: \{status})")
    }
  }
  let un = match rd("POST", "/unrestrict/link", [("link", link)]) {
    Ok(j) => j
    Err(e) => return Err(e)
  }
  let direct = match @common.get_str(un, "download") {
    Some(d) => d
    None => return Err("real-debrid: unrestrict returned no download url")
  }
  Ok({
    direct_url: direct,
    filename: match @common.get_str(un, "filename") {
      Some(f) => Some(f)
      None => Some(@common.basename(chosen.path))
    },
    size_bytes: match @common.get_u64(un, "filesize") {
      Some(s) => Some(s)
      None => Some(chosen.size)
    },
    expires_at_epoch: None,
    headers: [],
  })
}
