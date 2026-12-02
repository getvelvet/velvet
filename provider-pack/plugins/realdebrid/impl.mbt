// Real-Debrid resolver, velvet:provider@0.2.0.
//   check-cache     GET  /torrents/instantAvailability/<h1>/<h2>...      read-only
//   inspect         GET  /torrents (the user's own list) -> /torrents/info/{id}  read-only
//   account-hashes  GET  /torrents?page=N&limit=500                      read-only
//   resolve         GET  /torrents/info/{account-ref} -> POST /unrestrict/link when the
//                   user's existing torrent already serves exactly the chosen file;
//                   otherwise POST /torrents/addMagnet -> GET /torrents/info/{id}
//                   POST /torrents/selectFiles/{id} -> GET /torrents/info/{id}
//                   POST /unrestrict/link (DELETE /torrents/delete/{id} on failure)
// File identity: Real-Debrid file ids enumerate the torrent's files, and
// `id - 1` has always matched scrapers' 0-based fileIdx; that mapping is only
// used for heuristic hints. Exact selection goes by the RD file id
// (provider-file-id), so `file-idx` is reported as `none`.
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
    // The host reads the answer's `Retry-After` itself.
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
  // The worst-case resolve (account probe, five add-flow requests and the
  // cleanup) fits under the host's 20-second budget.
  let reply = if form.is_empty() {
    @common.fetch_reply(method_, api + path, op~, slot=Some("realdebrid"), timeout_ms=2500)
  } else {
    @common.form_reply(api + path, form, op~, slot=Some("realdebrid"), timeout_ms=2500)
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
/// Only a positive answer is trusted: instantAvailability is no longer part
/// of Real-Debrid's public API, so an empty or missing entry proves nothing.
fn availability(body : Json, hash : String) -> CacheState {
  match availability_entry(body, hash) {
    Some(e) => if variant_cached(e) { READY } else { UNKNOWN }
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
            // Every later chunk would be refused too. With nothing answered
            // yet the limit is the answer; otherwise the answers read so far
            // are kept (the host sees the 429 itself and backs off).
            RateLimited(s) => if start == 0 { return Err(RateLimited(s)) } else { break }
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
  if h.length() != 40 {
    return false
  }
  for c in h {
    if !((c >= '0' && c <= '9') || (c >= 'a' && c <= 'f')) {
      return false
    }
  }
  true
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
fn lower_str(j : Json, key : String) -> String? {
  match @common.get_str(j, key) {
    Some(v) => Some(v.to_lower())
    None => None
  }
}

///|
fn strip_slash(p : String) -> String {
  match p.strip_prefix("/") {
    Some(rest) => rest.to_string()
    None => p
  }
}

///|
/// Real-Debrid cannot prove torrent order, so the 0-based index stays unset;
/// the RD file id is the exact handle.
fn inventory(files : Array[@common.TorrentFile]) -> Array[InventoryFile] {
  let out : Array[InventoryFile] = []
  for f in files {
    out.push({
      file_idx: None,
      file_path: strip_slash(f.path),
      byte_length: f.size,
      provider_file_id: Some(f.key.to_string()),
    })
  }
  out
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
          if lower_str(t, "hash") == Some(hash) {
            match @common.get_str(t, "id") {
              Some(id) =>
                match rd(GET, "/torrents/info/" + @common.url_encode(id), INVENTORY) {
                  Ok(info) => {
                    let state = state_of(@common.get_str(info, "status").unwrap_or(""))
                    return Ok({ cache: state, files: inventory(torrent_files(info)), complete: true })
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
  // Not in the account: no read-only source of the file list remains
  // (instantAvailability is gone from Real-Debrid's public API).
  Ok({ cache: UNKNOWN, files: [], complete: false })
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
          hashes.push({
            info_hash: h,
            state: state_of(@common.get_str(t, "status").unwrap_or("")),
            account_ref: @common.get_str(t, "id"),
          })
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
      timeout_ms=2500,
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
    Exact({ file_idx: Some(_), .. }) => return Err(Unsupported)
    // RD file ids are scoped to one torrent record, and resolve may select
    // on a new one: the in-torrent path must confirm the file.
    Exact({ file_path: None, .. }) => return Err(Unsupported)
    Exact({ provider_file_id, file_path: Some(path), byte_length, .. }) => {
      // The path must name exactly one file of this record.
      let want = strip_slash(path)
      let mut hit : @common.TorrentFile? = None
      let mut same_path = 0
      for f in files {
        if strip_slash(f.path) == want {
          same_path = same_path + 1
          let size_ok = match byte_length {
            Some(len) => f.size == len
            None => true
          }
          if (provider_file_id is None || provider_file_id == Some(f.key.to_string())) && size_ok && @common.is_video(f.path) {
            hit = Some(f)
          }
        }
      }
      if same_path == 1 {
        hit
      } else {
        None
      }
    }
    Episode(h) => @common.select_file(files, plus_one(h.file_idx_hint), h.season, Some(h.episode))
    Best(hint) => @common.select_file(files, plus_one(hint), None, None)
  }
  match found {
    Some(f) => Ok(f)
    None => Err(NoMatchingFile)
  }
}

///|
pub fn resolve(
  info_hash : String,
  selector : FileSelector,
  account_ref : String?,
) -> Result[ResolvedFile, DebridError] {
  // A selector this provider can never honour is refused before any
  // request: no account probe, no magnet added and removed.
  match selector {
    Exact({ file_idx: Some(_), .. }) | Exact({ file_path: None, .. }) => return Err(Unsupported)
    _ => ()
  }
  match account_ref {
    Some(r) =>
      match from_account(r, info_hash, selector) {
        Ok(Some(file)) => return Ok(file)
        Ok(None) => ()
        Err(e) => return Err(e)
      }
    None => ()
  }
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
/// Serve the play from the user's existing torrent when it provably holds
/// exactly the chosen file: the same hash, downloaded, one selected file
/// which is the chosen one, and one link. Anything else returns `None` and
/// the add flow runs instead.
fn from_account(
  account_ref : String,
  info_hash : String,
  selector : FileSelector,
) -> Result[ResolvedFile?, DebridError] {
  let info = match rd(GET, "/torrents/info/" + @common.url_encode(account_ref), RESOLVE) {
    Ok(j) => j
    Err(AuthFailed) => return Err(AuthFailed)
    Err(RateLimited(s)) => return Err(RateLimited(s))
    Err(_) => return Ok(None)
  }
  if lower_str(info, "hash") != Some(info_hash.to_lower()) ||
    @common.get_str(info, "status") != Some("downloaded") {
    return Ok(None)
  }
  let files = torrent_files(info)
  let mut selected : Json? = None
  let mut picked = 0
  for f in @common.get_arr(info, "files") {
    if @common.get_num(f, "selected") == Some(1.0) {
      selected = Some(f)
      picked = picked + 1
    }
  }
  let links = @common.get_arr(info, "links")
  let selected = match selected {
    Some(f) if picked == 1 && links.length() == 1 => f
    _ => return Ok(None)
  }
  let chosen = match choose(files, selector) {
    Ok(f) => f
    Err(Unsupported) => return Err(Unsupported)
    Err(_) => return Ok(None)
  }
  match @common.get_num(selected, "id") {
    Some(n) if n.to_int() == chosen.key => ()
    _ => return Ok(None)
  }
  let link = match @common.as_str(links[0]) {
    Some(l) => l
    None => return Ok(None)
  }
  // Once the account's link was tried, the add flow and its cleanup no
  // longer fit the call's request allowance: the failure is the answer.
  match unrestrict(link, chosen) {
    Ok(file) => Ok(Some(file))
    Err(e) => Err(e)
  }
}

///|
/// True when `info` has exactly one selected file, with id `key`, and
/// exactly one link (so that link is that file's).
fn only_selected(info : Json, key : Int) -> Bool {
  let mut picked = 0
  let mut id = -1
  for f in @common.get_arr(info, "files") {
    if @common.get_num(f, "selected") == Some(1.0) {
      picked = picked + 1
      id = @common.get_num(f, "id").unwrap_or(-1.0).to_int()
    }
  }
  picked == 1 && id == key && @common.get_arr(info, "links").length() == 1
}

///|
fn unrestrict(link : String, chosen : @common.TorrentFile) -> Result[ResolvedFile, DebridError] {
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
      file_idx: None,
      provider_file_id: Some(chosen.key.to_string()),
      file_path: Some(strip_slash(chosen.path)),
      filename: @common.get_str(un, "filename").unwrap_or(@common.basename(chosen.path)),
      byte_length: @common.get_u64(un, "filesize").unwrap_or(chosen.size),
    },
    expires_at_epoch: None,
    headers: [],
  })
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
  // An exact selection only plays when the record's one selected file is
  // the chosen one and it has exactly one link.
  if selector is Exact(_) && !only_selected(ready, chosen.key) {
    return Err(NoMatchingFile)
  }
  unrestrict(link, chosen)
}

///|
test "cache answers are typed: present entries are definitive, absent ones unknown" {
  let body = @common.parse_json(
    "{\"aaaa\":{\"rd\":[{\"1\":{\"filename\":\"a.mkv\",\"filesize\":10}}]},\"bbbb\":[],\"cccc\":{\"rd\":[]}}",
  ).unwrap()
  assert_true(availability(body, "AAAA") is READY)
  assert_true(availability(body, "bbbb") is UNKNOWN)
  assert_true(availability(body, "cccc") is UNKNOWN)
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
  let exact = fn(idx : UInt?, id : String?, len : UInt64?) {
    Exact({ file_idx: idx, provider_file_id: id, file_path: None, byte_length: len })
  }
  assert_true(choose(files, exact(Some(1U), None, None)) is Err(Unsupported))
  // A bare RD file id cannot be trusted on another torrent record.
  assert_true(choose(files, exact(None, Some("1"), None)) is Err(Unsupported))
  assert_true(
    choose(files, Exact({ file_idx: None, provider_file_id: Some("1"), file_path: Some("Show.S01E01.mkv"), byte_length: None })) is
    Ok({ key: 1, .. }),
  )
  assert_true(
    choose(files, Exact({ file_idx: None, provider_file_id: Some("1"), file_path: Some("Other.mkv"), byte_length: None })) is
    Err(NoMatchingFile),
  )
  // A size alone cannot tell two equally sized files apart.
  assert_true(choose(files, exact(None, Some("1"), Some(100UL))) is Err(Unsupported))
  let with_path = fn(id : String, path : String, len : UInt64?) {
    Exact({ file_idx: None, provider_file_id: Some(id), file_path: Some(path), byte_length: len })
  }
  assert_true(choose(files, with_path("2", "/Show.S01E02.mkv", Some(200UL))) is Ok({ key: 2, .. }))
  assert_true(choose(files, with_path("2", "Show.S01E02.mkv", Some(201UL))) is Err(NoMatchingFile))
  assert_true(choose(files, with_path("9", "Show.S01E02.mkv", None)) is Err(NoMatchingFile))
  assert_true(
    choose(files, Episode({ season: Some(1U), episode: 1U, file_idx_hint: Some(1U) })) is Ok({ key: 1, .. }),
  )
  assert_true(choose(files, Best(None)) is Ok({ key: 2, .. }))
  let inv = inventory(files)
  assert_true(inv[0].file_idx is None && inv[0].file_path == "Show.S01E01.mkv")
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
