// Premiumize resolver, velvet:provider@0.2.0.
//   check-cache  GET  /api/cache/check?items[]=<hash>...   read-only
//   resolve      POST /api/transfer/directdl  src=magnet:?xt=urn:btih:<hash>
// Premiumize offers no read-only file inventory and its transfer list has no
// info-hash field, so `inspect` and `account-hashes` are not advertised.
// File identity: directdl lists files without proving torrent order, so the
// 0-based index stays unset and the in-torrent path is the exact handle.
// The "premiumize" auth slot makes the host add the key for www.premiumize.me
// only; this plugin never sees it.

///|
let api = "https://www.premiumize.me/api"

///|
let batch = 100

///|
pub fn meta() -> @types.PluginMeta {
  {
    id: "premiumize",
    name: "Premiumize",
    version: "0.2.0",
    roles: ["debrid"],
    allowed_hosts: ["www.premiumize.me"],
  }
}

///|
pub fn capabilities() -> Array[DebridCapability] {
  []
}

///|
fn classify(status : UInt, body : Json) -> DebridError {
  let message = @common.get_str(body, "message").unwrap_or("")
  let lower = message.to_lower()
  if status == 401U ||
    lower.contains("not logged in") ||
    lower.contains("customer_id") ||
    lower.contains("apikey") {
    return AuthFailed
  }
  if status == 429U || lower.contains("too many") || lower.contains("rate limit") {
    // The host reads the answer's `Retry-After` itself.
    return RateLimited(None)
  }
  let what = if message.is_empty() { "HTTP \{status}" } else { message }
  Upstream("premiumize: " + what)
}

///|
fn succeeded(reply : @common.JsonReply) -> Bool {
  @common.is_success(reply.status) &&
  @common.get_str(reply.body, "status") == Some("success")
}

///|
/// One state per hash of this chunk, or `None` when the answer is not an
/// authoritative, well-formed list of booleans of exactly the chunk's length.
fn chunk_states(body : Json, expected : Int) -> Array[CacheState]? {
  let flags = @common.get_arr(body, "response")
  if flags.length() != expected {
    return None
  }
  let out : Array[CacheState] = []
  for f in flags {
    match f {
      True => out.push(READY)
      False => out.push(UNAVAILABLE)
      _ => return None
    }
  }
  Some(out)
}

///|
pub fn check_cache(info_hashes : Array[String]) -> Result[Array[CacheState], DebridError] {
  let count = info_hashes.length()
  let out : Array[CacheState] = Array::make(count, UNKNOWN)
  let mut start = 0
  while start < count {
    let end = (start + batch).min(count)
    let parts : Array[String] = []
    for i = start; i < end; i = i + 1 {
      // The host hands over canonical lowercase hex hashes.
      parts.push("items%5B%5D=" + info_hashes[i])
    }
    let url = api + "/cache/check?" + parts.join("&")
    match @common.fetch_reply(GET, url, op=CACHE_CHECK, slot=Some("premiumize")) {
      Ok(r) =>
        if succeeded(r) {
          match chunk_states(r.body, end - start) {
            Some(states) => for i, st in states { out[start + i] = st }
            // Malformed: this chunk stays unknown.
            None => ()
          }
        } else {
          match classify(r.status, r.body) {
            AuthFailed => return Err(AuthFailed)
            // Answers already read are kept; the host sees the 429 itself.
            RateLimited(s) => if start == 0 { return Err(RateLimited(s)) } else { break }
            _ => ()
          }
        }
      Err(_) => ()
    }
    start = end
  }
  Ok(out)
}

///|
pub fn inspect(info_hash : String) -> Result[TorrentInventory, DebridError] {
  ignore(info_hash)
  Err(Unsupported)
}

///|
pub fn account_hashes(cursor : String?) -> Result[HashPage, DebridError] {
  ignore(cursor)
  Err(Unsupported)
}

///|
fn normalize_path(raw : String) -> String {
  raw.replace_all(old="\\", new="/").split("/")
    .filter(fn(part) { !part.is_empty() && part != "." })
    .map(fn(part) { part.to_owned() }).collect().join("/")
}

///|
fn choose(
  files : Array[@common.TorrentFile],
  selector : FileSelector,
) -> Result[@common.TorrentFile, DebridError] {
  let found = match selector {
    Exact({ file_idx: Some(_), .. }) => return Err(Unsupported)
    // The in-torrent path is the exact handle when no stable order is known.
    Exact({ provider_file_id, file_path, byte_length, .. }) =>
      match (file_path, provider_file_id) {
        (Some(path), _) | (None, Some(path)) => {
          let want = normalize_path(path)
          let matches = files.filter(fn(f) { f.path == want })
          match matches {
            [f] if @common.is_video(f.path) &&
              (provider_file_id is None || provider_file_id.map(normalize_path) == Some(f.path)) &&
              (byte_length is None || byte_length == Some(f.size)) => Some(f)
            _ => None
          }
        }
        _ => None
      }
    Episode(h) => @common.select_file(files, h.file_idx_hint, h.season, Some(h.episode))
    Best(hint) => @common.select_file(files, hint, None, None)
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
  ignore(account_ref)
  // Refused before `directdl`: torrent order is never established here.
  if selector is Exact({ file_idx: Some(_), .. }) {
    return Err(Unsupported)
  }
  let magnet = "magnet:?xt=urn:btih:" + info_hash
  let reply = match
    @common.form_reply(
      api + "/transfer/directdl",
      [("src", magnet)],
      op=RESOLVE,
      slot=Some("premiumize"),
      timeout_ms=8000,
    ) {
    Ok(r) => r
    Err(e) => return Err(Upstream("premiumize: " + e))
  }
  if !succeeded(reply) {
    return Err(classify(reply.status, reply.body))
  }
  let content = @common.get_arr(reply.body, "content")
  let files : Array[@common.TorrentFile] = []
  for i, c in content {
    match @common.get_str(c, "path") {
      Some(p) =>
        files.push({ key: i, path: normalize_path(p), size: @common.get_u64(c, "size").unwrap_or(0) })
      _ => ()
    }
  }
  if files.is_empty() {
    return Err(NotCached)
  }
  let chosen = match choose(files, selector) {
    Ok(f) => f
    Err(e) => return Err(e)
  }
  let link = match @common.get_str(content[chosen.key], "link") {
    Some(link) => link
    None => return Err(NoMatchingFile)
  }
  Ok({
    direct_url: link,
    file: {
      file_idx: None,
      provider_file_id: Some(chosen.path),
      file_path: Some(chosen.path),
      filename: @common.basename(chosen.path),
      byte_length: chosen.size,
    },
    expires_at_epoch: None,
    headers: [],
  })
}

///|
test "cache answers are authoritative only when well formed" {
  let ok = @common.parse_json("{\"status\":\"success\",\"response\":[true,false]}").unwrap()
  assert_true(chunk_states(ok, 2) is Some([READY, UNAVAILABLE]))
  assert_true(chunk_states(ok, 3) is None)
  let bad = @common.parse_json("{\"status\":\"success\",\"response\":[true,\"x\"]}").unwrap()
  assert_true(chunk_states(bad, 2) is None)
}

///|
test "exact selection goes by path and never by index" {
  let files : Array[@common.TorrentFile] = [
    { key: 0, path: "Show/E01.mkv", size: 10 },
    { key: 1, path: "Show/E02.mkv", size: 20 },
  ]
  let exact = fn(idx : UInt?, id : String?, len : UInt64?) {
    Exact({ file_idx: idx, provider_file_id: id, file_path: None, byte_length: len })
  }
  assert_true(choose(files, exact(Some(0U), None, None)) is Err(Unsupported))
  assert_true(choose(files, exact(None, Some("Show/E02.mkv"), Some(20UL))) is Ok({ key: 1, .. }))
  assert_true(choose(files, exact(None, Some("Show/E02.mkv"), Some(21UL))) is Err(NoMatchingFile))
  assert_true(choose(files, Exact({
    file_idx: None, provider_file_id: Some("/Show/E02.mkv"),
    file_path: Some("\\Show\\E02.mkv"), byte_length: Some(20UL),
  })) is Ok({ key: 1, .. }))
  assert_true(classify(401U, Json::null()) is AuthFailed)
  assert_true(classify(429U, Json::null()) is RateLimited(None))
}
