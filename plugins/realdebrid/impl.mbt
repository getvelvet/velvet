// Real-Debrid resolver, velvet:provider@0.2.0.
//   check-cache     GET  /torrents/instantAvailability/<h1>/<h2>...      read-only
//   inspect         GET  /torrents (the user's own list) -> /torrents/info/{id},
//                   else instantAvailability variants                    read-only
//   account-hashes  GET  /torrents?page=N&limit=500                      read-only
//   resolve         POST /torrents/addMagnet -> GET /torrents/info/{id}
//                   POST /torrents/selectFiles/{id} -> GET /torrents/info/{id}
//                   POST /unrestrict/link (DELETE /torrents/delete/{id} on failure)
// Read-only calls never add a magnet: the host refuses any credentialed
// request outside Real-Debrid's read-only routes while they run. The
// "realdebrid" auth slot makes the host add `Authorization: Bearer` for
// api.real-debrid.com only; this plugin never sees the token.

///|
let api = "https://api.real-debrid.com/rest/1.0"

///|
let batch = 40

///|
let page_size = 500

///|
/// Pages of the user's own torrent list `inspect` looks through.
let inspect_pages = 2

///|
pub fn meta() -> @types.PluginMeta {
  {
    id: "realdebrid",
    name: "Real-Debrid",
    version: "0.2.0",
    roles: ["debrid"],
    allowed_hosts: ["api.real-debrid.com"],
  }
}

///|
pub fn capabilities() -> Array[DebridCapability] {
  [INSPECT, ACCOUNT_HASHES]
}

///|
/// Classify an error answer. Authentication failures and rate limits are
/// typed so the brain never has to parse message text.
fn classify(status : UInt, body : Json) -> DebridError {
  let error = @common.get_str(body, "error").unwrap_or("")
  let code = @common.get_num(body, "error_code").unwrap_or(0.0)
  if status == 401U || code == 8.0 || error == "bad_token" || error == "bad token" {
    return AuthFailed
  }
  if code == 9.0 || code == 14.0 || code == 15.0 || error == "permission_denied" {
    return AuthFailed
  }
  if status == 429U || code == 34.0 || code == 5.0 {
    return RateLimited(None)
  }
  let what = if error.is_empty() { "HTTP \{status}" } else { error }
  Upstream("real-debrid: " + what)
}

///|
fn failed(reply : @common.JsonReply) -> Bool {
  !@common.is_success(reply.status) ||
  (@common.get_str(reply.body, "error") is Some(_))
}

///|
fn rd(
  method_ : @http.Method,
  path : String,
  op : @http.OpTag,
  form~ : Array[(String, String)] = [],
) -> Result[Json, DebridError] {
  // Five resolve requests plus cleanup fit under the host's 20-second budget.
  let reply = if form.is_empty() {
    @common.fetch_reply(method_, api + path, op~, slot=Some("realdebrid"), timeout_ms=3000)
  } else {
    @common.form_reply(api + path, form, op~, slot=Some("realdebrid"), timeout_ms=3000)
  }
  match reply {
    Ok(r) => if failed(r) { Err(classify(r.status, r.body)) } else { Ok(r.body) }
    Err(e) => Err(Upstream("real-debrid: " + e))
  }
}

///|
/// True when every later cache request would fail the same way.
fn endpoint_closed(status : UInt, body : Json) -> Bool {
  let code = @common.get_num(body, "error_code").unwrap_or(0.0)
  code == 37.0 ||
  @common.get_str(body, "error") == Some("disabled_endpoint") ||
  status == 404U ||
  status == 410U
}

///|
fn variant_files(entry : Json) -> Array[@common.TorrentFile] {
  let files : Array[@common.TorrentFile] = []
  for v in @common.get_arr(entry, "rd") {
    match v {
      Object(m) =>
        for id, f in m {
          match @common.parse_u64(id) {
            Some(n) if n >= 1UL && n <= 1000000UL => {
              let key = n.to_int()
              if !files.iter().any(fn(x) { x.key == key }) {
                files.push({
                  key,
                  path: @common.get_str(f, "filename").unwrap_or(""),
                  size: @common.get_u64(f, "filesize").unwrap_or(0),
                })
              }
            }
            _ => ()
          }
        }
      _ => ()
    }
  }
  files
}

///|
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
fn availability_entry(body : Json, hash : String) -> Json? {
  match @common.get(body, hash.to_lower()) {
    Some(e) => Some(e)
    None => @common.get(body, hash.to_upper())
  }
}

///|
/// A present entry is a definitive answer; an absent one proves nothing.
fn availability(body : Json, hash : String) -> CacheState {
  match availability_entry(body, hash) {
    Some(e) => if variant_cached(e) { READY } else { UNAVAILABLE }
    None => UNKNOWN
  }
}

///|
pub fn check_cache(info_hashes : Array[String]) -> Result[Array[CacheState], DebridError] {
  let count = info_hashes.length()
  let out : Array[CacheState] = Array::make(count, UNKNOWN)
  if count == 0 {
    return Ok(out)
  }
  let chunks = (count - 1) / batch + 1
  // Leave time for host overhead within the five-second guest budget.
  let timeout_ms = (4000 / chunks).clamp(min=1, max=2000).reinterpret_as_uint()
  let mut start = 0
  while start < count {
    let end = (start + batch).min(count)
    let parts : Array[String] = []
    for i = start; i < end; i = i + 1 {
      parts.push(@common.url_encode(info_hashes[i].to_lower()))
    }
    let url = api + "/torrents/instantAvailability/" + parts.join("/")
    match @common.fetch_reply(GET, url, op=CACHE_CHECK, slot=Some("realdebrid"), timeout_ms~) {
      Ok(r) =>
        if failed(r) {
          match classify(r.status, r.body) {
            AuthFailed => return Err(AuthFailed)
            // Every later chunk would be refused too.
            RateLimited(_) => break
            _ => if endpoint_closed(r.status, r.body) { break }
          }
        } else {
          for i = start; i < end; i = i + 1 {
            out[i] = availability(r.body, info_hashes[i])
          }
        }
      // Advisory: a failed chunk leaves its hashes unknown.
      Err(_) => ()
    }
    start = end
  }
  Ok(out)
}

///|
fn state_of(status : String) -> CacheState {
  match status {
    "downloaded" => READY
    "magnet_error" | "error" | "virus" | "dead" => UNAVAILABLE
    "magnet_conversion" | "waiting_files_selection" | "queued" | "downloading" | "compressing" | "uploading" =>
      PENDING
    _ => UNKNOWN
  }
}

///|
fn is_btih(h : String) -> Bool {
  h.length() == 40 &&
  h.iter().all(fn(c) { (c >= '0' && c <= '9') || (c >= 'a' && c <= 'f') })
}

///|
fn torrent_files(info : Json) -> Array[@common.TorrentFile] {
  let files : Array[@common.TorrentFile] = []
  for f in @common.get_arr(info, "files") {
    match (@common.get_num(f, "id"), @common.get_str(f, "path")) {
      (Some(id), Some(p)) if id >= 1.0 =>
        files.push({ key: id.to_int(), path: p, size: @common.get_u64(f, "bytes").unwrap_or(0) })
      _ => ()
    }
  }
  files
}

///|
fn strip_slash(p : String) -> String {
  match p.strip_prefix("/") {
    Some(rest) => rest.to_string()
    None => p
  }
}

///|
/// Real-Debrid file ids are 1-based in torrent order; Stremio `fileIdx` is 0-based.
fn inventory(files : Array[@common.TorrentFile]) -> Array[InventoryFile] {
  files.map(fn(f) {
    {
      file_idx: (f.key - 1).reinterpret_as_uint(),
      file_path: strip_slash(f.path),
      byte_length: f.size,
      provider_file_id: Some(f.key.to_string()),
    }
  })
}

///|
/// One page of the user's own torrents (`page` is 1-based).
fn torrent_page(page : Int, op : @http.OpTag) -> Result[(Array[Json], Bool), DebridError] {
  let url = api + "/torrents?page=\{page}&limit=\{page_size}"
  let r = match @common.fetch_reply(GET, url, op~, slot=Some("realdebrid"), timeout_ms=3000) {
    Ok(r) => r
    Err(e) => return Err(Upstream("real-debrid: " + e))
  }
  // 204 No Content past the last page.
  if r.status == 204U {
    return Ok(([], false))
  }
  if failed(r) {
    return Err(classify(r.status, r.body))
  }
  let items = @common.as_arr(r.body)
  // `X-Total-Count` is authoritative; the page length is only a fallback.
  let more = match r.header("x-total-count") {
    Some(t) =>
      match @common.parse_u64(t.trim().to_string()) {
        Some(total) => (page * page_size).to_uint64() < total
        None => items.length() == page_size
      }
    None => items.length() == page_size
  }
  Ok((items, more))
}

///|
pub fn inspect(info_hash : String) -> Result[TorrentInventory, DebridError] {
  let hash = info_hash.to_lower()
  // 1) The user's own torrents give the exact file list without any mutation.
  let mut page = 1
  while page <= inspect_pages {
    match torrent_page(page, INVENTORY) {
      Ok((items, more)) => {
        for t in items {
          if @common.get_str(t, "hash").map(fn(h) { h.to_lower() }) == Some(hash) {
            match @common.get_str(t, "id") {
              Some(id) =>
                match rd(GET, "/torrents/info/" + @common.url_encode(id), INVENTORY) {
                  Ok(info) => {
                    let state = state_of(@common.get_str(info, "status").unwrap_or(""))
                    return Ok({ cache: state, files: inventory(torrent_files(info)) })
                  }
                  Err(AuthFailed) => return Err(AuthFailed)
                  Err(RateLimited(s)) => return Err(RateLimited(s))
                  Err(_) => ()
                }
              None => ()
            }
          }
        }
        if !more {
          break
        }
      }
      Err(AuthFailed) => return Err(AuthFailed)
      Err(RateLimited(s)) => return Err(RateLimited(s))
      Err(_) => break
    }
    page = page + 1
  }
  // 2) Instant availability variants, where the endpoint still answers.
  let url = api + "/torrents/instantAvailability/" + @common.url_encode(hash)
  match @common.fetch_reply(GET, url, op=INVENTORY, slot=Some("realdebrid"), timeout_ms=3000) {
    Ok(r) =>
      if failed(r) {
        match classify(r.status, r.body) {
          AuthFailed => Err(AuthFailed)
          RateLimited(s) => Err(RateLimited(s))
          _ => Ok({ cache: UNKNOWN, files: [] })
        }
      } else {
        match availability_entry(r.body, hash) {
          Some(e) => {
            let files = variant_files(e)
            if files.is_empty() {
              Ok({ cache: UNAVAILABLE, files: [] })
            } else {
              files.sort_by_key(fn(f) { f.key })
              Ok({ cache: READY, files: inventory(files) })
            }
          }
          None => Ok({ cache: UNKNOWN, files: [] })
        }
      }
    Err(_) => Ok({ cache: UNKNOWN, files: [] })
  }
}

///|
pub fn account_hashes(cursor : String?) -> Result[HashPage, DebridError] {
  let page = match cursor {
    None => 1
    Some(c) =>
      match @common.parse_u64(c) {
        Some(n) if n >= 1UL && n <= 1000UL => n.to_int()
        _ => return Err(Upstream("real-debrid: invalid cursor"))
      }
  }
  let (items, more) = match torrent_page(page, ACCOUNT) {
    Ok(p) => p
    Err(e) => return Err(e)
  }
  let hashes : Array[AccountHash] = []
  for t in items {
    match @common.get_str(t, "hash") {
      Some(h) => {
        let h = h.to_lower()
        if is_btih(h) {
          hashes.push({ info_hash: h, state: state_of(@common.get_str(t, "status").unwrap_or("")) })
        }
      }
      None => ()
    }
  }
  Ok({
    hashes,
    has_more: more,
    next_cursor: if more { Some((page + 1).to_string()) } else { None },
  })
}

///|
fn discard(id : String) -> Unit {
  ignore(
    @common.fetch_reply(
      DELETE,
      api + "/torrents/delete/" + @common.url_encode(id),
      op=CLEANUP,
      slot=Some("realdebrid"),
    ),
  )
}

///|
fn plus_one(hint : UInt?) -> UInt? {
  match hint {
    Some(i) => Some(i + 1U)
    None => None
  }
}

///|
/// Exact selectors pick exactly one file or fail; episode and best keep the
/// shared heuristics, where a scraper's `fileIdx` is only a hint.
fn choose(
  files : Array[@common.TorrentFile],
  selector : FileSelector,
) -> Result[@common.TorrentFile, DebridError] {
  let found = match selector {
    FileIdx(i) => {
      let key = i.reinterpret_as_int() + 1
      files.iter().find_first(fn(f) { f.key == key })
    }
    ProviderFileId(id) => files.iter().find_first(fn(f) { f.key.to_string() == id })
    Episode(h) => @common.select_file(files, plus_one(h.file_idx_hint), h.season, Some(h.episode))
    Best(hint) => @common.select_file(files, plus_one(hint), None, None)
  }
  match found {
    Some(f) => Ok(f)
    None => Err(NoMatchingFile)
  }
}

///|
pub fn resolve(info_hash : String, selector : FileSelector) -> Result[ResolvedFile, DebridError] {
  let magnet = "magnet:?xt=urn:btih:" + info_hash.to_lower()
  let added = match rd(POST, "/torrents/addMagnet", RESOLVE, form=[("magnet", magnet)]) {
    Ok(j) => j
    Err(e) => return Err(e)
  }
  let id = match @common.get_str(added, "id") {
    Some(id) => id
    None => return Err(Upstream("real-debrid: addMagnet returned no torrent id"))
  }
  let result = resolve_added(id, selector)
  if result is Err(_) {
    discard(id)
  }
  result
}

///|
fn resolve_added(id : String, selector : FileSelector) -> Result[ResolvedFile, DebridError] {
  let path_id = @common.url_encode(id)
  let info = match rd(GET, "/torrents/info/" + path_id, RESOLVE) {
    Ok(j) => j
    Err(e) => return Err(e)
  }
  let chosen = match choose(torrent_files(info), selector) {
    Ok(f) => f
    Err(e) => return Err(e)
  }
  match rd(POST, "/torrents/selectFiles/" + path_id, RESOLVE, form=[("files", chosen.key.to_string())]) {
    Ok(_) => ()
    Err(e) => return Err(e)
  }
  let ready = match rd(GET, "/torrents/info/" + path_id, RESOLVE) {
    Ok(j) => j
    Err(e) => return Err(e)
  }
  let link = match @common.get_arr(ready, "links") {
    [first, ..] => @common.as_str(first)
    _ => None
  }
  let link = match (@common.get_str(ready, "status"), link) {
    (Some("downloaded"), Some(l)) => l
    _ => return Err(NotCached)
  }
  let un = match rd(POST, "/unrestrict/link", UNRESTRICT, form=[("link", link)]) {
    Ok(j) => j
    Err(e) => return Err(e)
  }
  let direct = match @common.get_str(un, "download") {
    Some(d) => d
    None => return Err(Upstream("real-debrid: unrestrict returned no download url"))
  }
  Ok({
    direct_url: direct,
    file: {
      file_idx: (chosen.key - 1).reinterpret_as_uint(),
      provider_file_id: Some(chosen.key.to_string()),
      filename: @common.get_str(un, "filename").unwrap_or(@common.basename(chosen.path)),
      byte_length: @common.get_u64(un, "filesize").unwrap_or(chosen.size),
    },
    expires_at_epoch: None,
    headers: [],
  })
}

///|
test "cache answers are typed: present entries are definitive, absent ones unknown" {
  let body = @common.parse_json(
    "{\"aaaa\":{\"rd\":[{\"1\":{\"filename\":\"a.mkv\",\"filesize\":10}}]},\"bbbb\":[],\"cccc\":{\"rd\":[]}}",
  ).unwrap()
  assert_true(availability(body, "AAAA") is READY)
  assert_true(availability(body, "bbbb") is UNAVAILABLE)
  assert_true(availability(body, "cccc") is UNAVAILABLE)
  assert_true(availability(body, "dddd") is UNKNOWN)
}

///|
test "errors classify auth and rate limits without message parsing" {
  assert_true(classify(401U, Json::null()) is AuthFailed)
  assert_true(classify(403U, @common.parse_json("{\"error_code\":8}").unwrap()) is AuthFailed)
  assert_true(classify(429U, Json::null()) is RateLimited(None))
  assert_true(classify(503U, @common.parse_json("{\"error_code\":34}").unwrap()) is RateLimited(_))
  assert_true(classify(503U, Json::null()) is Upstream(_))
  assert_true(endpoint_closed(403U, @common.parse_json("{\"error_code\":37}").unwrap()))
  assert_true(!endpoint_closed(503U, Json::null()))
}

///|
test "exact selectors never fall back to heuristics" {
  let files : Array[@common.TorrentFile] = [
    { key: 1, path: "/Show.S01E01.mkv", size: 100 },
    { key: 2, path: "/Show.S01E02.mkv", size: 200 },
  ]
  assert_true(choose(files, FileIdx(1U)) is Ok({ key: 2, .. }))
  assert_true(choose(files, FileIdx(5U)) is Err(NoMatchingFile))
  assert_true(choose(files, ProviderFileId("1")) is Ok({ key: 1, .. }))
  assert_true(choose(files, ProviderFileId("9")) is Err(NoMatchingFile))
  assert_true(
    choose(files, Episode({ season: Some(1U), episode: 1U, file_idx_hint: Some(1U) })) is Ok({ key: 1, .. }),
  )
  assert_true(choose(files, Best(None)) is Ok({ key: 2, .. }))
  let inv = inventory(files)
  assert_true(inv[0].file_idx == 0U && inv[0].file_path == "Show.S01E01.mkv")
  assert_true(inv[1].provider_file_id == Some("2"))
}

///|
test "torrent statuses map to cache states" {
  assert_true(state_of("downloaded") is READY)
  assert_true(state_of("downloading") is PENDING)
  assert_true(state_of("dead") is UNAVAILABLE)
  assert_true(state_of("???") is UNKNOWN)
  assert_true(is_btih("0123456789abcdef0123456789abcdef01234567"))
  assert_true(!is_btih("0123456789ABCDEF0123456789abcdef01234567"))
}
