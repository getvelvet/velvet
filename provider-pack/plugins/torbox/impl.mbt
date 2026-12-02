// TorBox keeps account torrent IDs and CDN links separate. The host adds the
// bearer credential (or requestdl token) and never exposes it to this guest.

///|
let api = "https://api.torbox.app/v1/api/torrents"

///|
let batch = 80

///|
let page_size = 100

///|
let boundary = "velvet-torbox-cache-only"

///|
pub fn meta() -> @types.PluginMeta {
  {
    id: "torbox",
    name: "TorBox",
    version: "0.2.0",
    roles: ["debrid"],
    allowed_hosts: ["api.torbox.app"],
  }
}

///|
pub fn capabilities() -> Array[DebridCapability] {
  [INSPECT, ACCOUNT_HASHES]
}

///|
fn classify(status : UInt, body : Json) -> DebridError {
  match @common.get_str(body, "error") {
    Some("BAD_TOKEN" | "AUTH_ERROR" | "NO_AUTH") => AuthFailed
    Some("ACTIVE_LIMIT" | "COOLDOWN_LIMIT" | "MONTHLY_LIMIT") => RateLimited(None)
    Some("PLAN_RESTRICTED_FEATURE") => Unsupported
    Some("DOWNLOAD_NOT_CACHED") => NotCached
    _ if status == 401U => AuthFailed
    _ if status == 429U => RateLimited(None)
    _ if status == 404U => NotCached
    _ => Upstream("torbox: HTTP \{status}")
  }
}

///|
fn response_data(reply : @common.JsonReply) -> Result[Json, DebridError] {
  if @common.is_success(reply.status) && @common.get_bool(reply.body, "success") == Some(true) {
    Ok(@common.get(reply.body, "data").unwrap_or(Json::null()))
  } else {
    Err(classify(reply.status, reply.body))
  }
}

///|
fn send(
  method_ : @http.Method,
  path : String,
  op : @http.OpTag,
  payload~ : String? = None,
  content_type~ : String = "application/json",
  timeout_ms~ : UInt = 2800U,
) -> Result[Json, DebridError] {
  let headers = if payload is Some(_) { [("content-type", content_type)] } else { [] }
  match @common.fetch_reply(
    method_, api + path, op~, slot=Some("torbox"), body=payload, headers~, timeout_ms~,
  ) {
    Ok(r) => response_data(r)
    Err(e) => Err(Upstream("torbox: " + e))
  }
}

///|
fn hash_of(row : Json) -> String {
  @common.get_str(row, "hash").unwrap_or("").to_lower()
}

///|
fn cached_row(data : Json, hash : String) -> Json? {
  let value = match @common.get(data, hash) {
    Some(row) => Some(row)
    None => @common.get(data, hash.to_upper())
  }
  match value {
    Some(row) if row is Object(_) => Some(row)
    _ => None
  }
}

///|
fn cache_answer(data : Json, hash : String) -> CacheState {
  match data {
    Object(_) => {
      if cached_row(data, hash) is Some(_) { return READY }
      if @common.get(data, hash) is Some(_) || @common.get(data, hash.to_upper()) is Some(_) {
        return UNKNOWN
      }
      UNAVAILABLE
    }
    _ => UNKNOWN
  }
}

///|
pub fn check_cache(info_hashes : Array[String]) -> Result[Array[CacheState], DebridError] {
  let count = info_hashes.length()
  let out : Array[CacheState] = Array::make(count, UNKNOWN)
  let chunks = (count + batch - 1) / batch
  let timeout_ms = (4000 / chunks.max(1)).clamp(min=1, max=2000).reinterpret_as_uint()
  let mut start = 0
  while start < count {
    let end = (start + batch).min(count)
    let hashes : Array[String] = []
    for i = start; i < end; i = i + 1 {
      hashes.push(@common.url_encode(info_hashes[i].to_lower()))
    }
    match send(GET, "/checkcached?format=object&hash=" + hashes.join(","), CACHE_CHECK, timeout_ms~) {
      Ok(data) => for i = start; i < end; i = i + 1 {
        out[i] = cache_answer(data, info_hashes[i].to_lower())
      }
      Err(AuthFailed) => return Err(AuthFailed)
      Err(RateLimited(s)) => if start == 0 { return Err(RateLimited(s)) } else { break }
      Err(_) => ()
    }
    start = end
  }
  Ok(out)
}

///|
fn clean_path(path : String) -> String {
  match path.strip_prefix("/") {
    Some(rest) => rest.to_string()
    None => path
  }
}

///|
fn placeholder(path : String) -> Bool {
  @common.basename(path).to_lower() == "torrent_not_downloaded.mp4"
}

///|
fn file_path(file : Json) -> String? {
  let path = match @common.get_str(file, "name") {
    Some(path) => Some(path)
    None => @common.get_str(file, "path")
  }
  path.map(clean_path)
}

///|
pub fn inspect(info_hash : String) -> Result[TorrentInventory, DebridError] {
  let hash = info_hash.to_lower()
  let data = match send(
    GET, "/checkcached?format=object&list_files=true&hash=" + @common.url_encode(hash), INVENTORY,
  ) {
    Ok(data) => data
    Err(e) => return Err(e)
  }
  match data {
    Object(_) => ()
    _ => return Err(Upstream("torbox: malformed cached inventory"))
  }
  let row = match cached_row(data, hash) {
    Some(row) => row
    None => return Ok({ cache: UNAVAILABLE, files: [], complete: true })
  }
  let files : Array[InventoryFile] = []
  let mut complete = true
  match @common.get(row, "files") {
    Some(Array(items)) => for file in items {
      match (file_path(file), @common.get_u64(file, "size")) {
        (Some(path), Some(size)) if !path.is_empty() && !placeholder(path) =>
          files.push({ file_idx: None, file_path: path, byte_length: size, provider_file_id: None })
        _ => complete = false
      }
    }
    _ => complete = false
  }
  Ok({ cache: READY, files, complete })
}

///|
fn account_list(query : String, op : @http.OpTag) -> Result[Array[Json], DebridError] {
  match send(GET, "/mylist?" + query, op) {
    Ok(Array(items)) => Ok(items)
    Ok(_) => Err(Upstream("torbox: malformed account list"))
    Err(e) => Err(e)
  }
}

///|
pub fn account_hashes(cursor : String?) -> Result[HashPage, DebridError] {
  let offset = match cursor {
    None => 0UL
    Some(s) => match @common.parse_u64(s) {
      Some(n) if n <= 1000000UL => n
      _ => return Err(Upstream("torbox: invalid account cursor"))
    }
  }
  let rows = match account_list("offset=\{offset}&limit=\{page_size}", ACCOUNT) {
    Ok(rows) => rows
    Err(e) => return Err(e)
  }
  let hashes : Array[AccountHash] = []
  for row in rows {
    let hash = hash_of(row)
    if !hash.is_empty() {
      hashes.push({
        info_hash: hash,
        state: if @common.get_bool(row, "download_finished") == Some(true) { READY } else { PENDING },
        account_ref: @common.get_u64(row, "id").map(fn(id) { id.to_string() }),
      })
    }
  }
  let more = rows.length() == page_size
  Ok({ hashes, has_more: more, next_cursor: if more { Some((offset + page_size.to_uint64()).to_string()) } else { None } })
}

///|
fn create_body(hash : String) -> String {
  "--\{boundary}\r\nContent-Disposition: form-data; name=\"magnet\"\r\n\r\nmagnet:?xt=urn:btih:\{hash}\r\n--\{boundary}\r\nContent-Disposition: form-data; name=\"add_only_if_cached\"\r\n\r\ntrue\r\n--\{boundary}--\r\n"
}

///|
fn discard(id : UInt64) -> Unit {
  let payload = "{\"torrent_id\":\{id},\"operation\":\"delete\"}"
  for attempt = 0; attempt < 2; attempt = attempt + 1 {
    match @common.fetch_reply(
      POST, api + "/controltorrent", op=CLEANUP, slot=Some("torbox"),
      body=Some(payload), headers=[("content-type", "application/json")], timeout_ms=1500U,
    ) {
      Ok(reply) => match response_data(reply) {
        Ok(_) => return
        Err(RateLimited(_)) => ()
        Err(_) if reply.status >= 500U => ()
        Err(_) => return
      }
      Err(_) => ()
    }
  }
}

///|
fn select(row : Json, selector : FileSelector) -> Result[@common.TorrentFile, DebridError] {
  let files : Array[@common.TorrentFile] = []
  let items = @common.get_arr(row, "files")
  for file in items {
    if file_path(file) is Some(path) && placeholder(path) {
      return Err(NotCached)
    }
    match (file_path(file), @common.get_num(file, "id"), @common.get_u64(file, "size")) {
      (Some(path), Some(id), Some(size)) if id >= 0.0 && id <= 2147483647.0 && id == Double::from_int(id.to_int()) =>
        files.push({ key: id.to_int(), path, size })
      _ => ()
    }
  }
  if files.is_empty() {
    return Err(NotCached)
  }
  let found = match selector {
    Exact({ file_idx: Some(_), .. }) => return Err(Unsupported)
    Exact({ file_path: Some(path), byte_length, provider_file_id, .. }) => {
      let want = clean_path(path)
      if items.filter(fn(file) { file_path(file) == Some(want) }).length() != 1 {
        return Err(NoMatchingFile)
      }
      let matches = files.filter(fn(f) { f.path == want })
      match matches {
        [f] if @common.is_video(f.path) &&
          (byte_length is None || byte_length == Some(f.size)) &&
          (provider_file_id is None || provider_file_id == Some(f.key.to_string())) => Some(f)
        _ => None
      }
    }
    Exact(_) => return Err(Unsupported)
    Episode(h) => @common.select_file(files, None, h.season, Some(h.episode))
    Best(Some(_)) if items.filter(fn(file) {
      file_path(file).map(@common.is_video).unwrap_or(false)
    }).length() > 1 => return Err(NoMatchingFile)
    Best(_) => @common.select_file(files, None, None, None)
  }
  match found {
    Some(f) if files.filter(fn(other) { other.key == f.key }).length() == 1 => Ok(f)
    _ => Err(NoMatchingFile)
  }
}

///|
fn verified(row : Json, hash : String, id : UInt64) -> Result[Json, DebridError] {
  if hash_of(row) != hash || @common.get_u64(row, "id") != Some(id) {
    return Err(Upstream("torbox: account torrent does not match requested hash"))
  }
  Ok(row)
}

///|
// TorBox returns the URL alone. Its HTTP Date anchors the conservative
// one-hour start window without requiring a clock import in the guest.
fn expires_at(date : String) -> UInt64? {
  let parts = date.split(" ").map(fn(s) { s.to_owned() }).collect()
  if parts.length() != 6 || parts[5] != "GMT" {
    return None
  }
  let months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"]
  let mut month = 0
  while month < months.length() && months[month] != parts[2] {
    month += 1
  }
  if month == months.length() { return None }
  let clock = parts[4].split(":").map(fn(s) { s.to_owned() }).collect()
  if clock.length() != 3 { return None }
  match (
    @common.parse_u64(parts[3]), @common.parse_u64(parts[1]),
    @common.parse_u64(clock[0]), @common.parse_u64(clock[1]), @common.parse_u64(clock[2]),
  ) {
    (Some(year), Some(day), Some(hour), Some(minute), Some(second)) if year >= 1970UL && year <= 9999UL && day >= 1UL && day <= 31UL &&
        hour <= 23UL && minute <= 59UL && second <= 60UL => {
      let year_before = year - 1UL
      let leaps = (year_before / 4UL - year_before / 100UL + year_before / 400UL) -
        (1969UL / 4UL - 1969UL / 100UL + 1969UL / 400UL)
      let leap_day = if month >= 2 && year % 4UL == 0UL && (year % 100UL != 0UL || year % 400UL == 0UL) { 1UL } else { 0UL }
      let month_days = [0UL, 31UL, 59UL, 90UL, 120UL, 151UL, 181UL, 212UL, 243UL, 273UL, 304UL, 334UL]
      let days = (year - 1970UL) * 365UL + leaps + month_days[month] + leap_day + day - 1UL
      Some(days * 86400UL + hour * 3600UL + minute * 60UL + second + 3600UL)
    }
    _ => None
  }
}

///|
fn placeholder_link(url : String) -> Bool {
  let rest = match url.strip_prefix("https://") {
    Some(rest) => rest
    None => match url.strip_prefix("http://") {
      Some(rest) => rest
      None => return false
    }
  }
  let address = rest.to_owned().split("?").next().unwrap_or(rest).to_owned()
  let path = address.split("#").next().unwrap_or(rest).to_owned()
  path.contains("/") && placeholder(path)
}

///|
fn link(row : Json, id : UInt64, selector : FileSelector) -> Result[ResolvedFile, DebridError] {
  if @common.get_bool(row, "download_finished") == Some(false) {
    return Err(NotCached)
  }
  let chosen = match select(row, selector) {
    Ok(file) => file
    Err(e) => return Err(e)
  }
  let reply = match @common.fetch_reply(
    GET, api + "/requestdl?torrent_id=\{id}&file_id=\{chosen.key}&zip_link=false&redirect=false",
    op=RESOLVE, slot=Some("torbox"),
  ) {
    Ok(reply) => reply
    Err(err) => return Err(Upstream("torbox: " + err))
  }
  let data = match response_data(reply) {
    Ok(data) => data
    Err(err) => return Err(err)
  }
  let direct_url = match @common.as_str(data) {
    Some(url) if placeholder_link(url) => return Err(NotCached)
    Some(url) => url
    None => return Err(Upstream("torbox: missing download link"))
  }
  Ok({
    direct_url,
    file: {
      file_idx: None,
      provider_file_id: Some(chosen.key.to_string()),
      file_path: Some(chosen.path),
      filename: @common.basename(chosen.path),
      byte_length: chosen.size,
    },
    expires_at_epoch: reply.header("date").bind(expires_at),
    headers: [],
  })
}

///|
pub fn resolve(info_hash : String, selector : FileSelector, account_ref : String?) -> Result[ResolvedFile, DebridError] {
  if selector is Exact({ file_idx: Some(_), .. }) || selector is Exact({ file_path: None, .. }) {
    return Err(Unsupported)
  }
  let hash = info_hash.to_lower()
  if account_ref.bind(@common.parse_u64) is Some(id) {
    match send(GET, "/mylist?id=\{id}&bypass_cache=true", RESOLVE) {
      Ok(Null) => ()
      Ok(row) => return verified(row, hash, id).bind(fn(row) { link(row, id, selector) })
      Err(NotCached) => ()
      Err(e) => return Err(e)
    }
  } else {
    let rows = match account_list("bypass_cache=true", RESOLVE) {
      Ok(rows) => rows
      Err(e) => return Err(e)
    }
    for row in rows {
      if hash_of(row) == hash {
        match @common.get_u64(row, "id") {
          Some(id) => return link(row, id, selector)
          None => return Err(Upstream("torbox: missing account torrent ID"))
        }
      }
    }
  }
  let added = match send(
    POST, "/createtorrent", RESOLVE,
    payload=Some(create_body(hash)),
    content_type="multipart/form-data; boundary=\{boundary}",
  ) {
    Ok(data) => data
    Err(e) => return Err(e)
  }
  let id = match @common.get_u64(added, "torrent_id") {
    Some(id) => id
    None => return Err(Upstream("torbox: missing created torrent ID"))
  }
  let result = match send(GET, "/mylist?id=\{id}&bypass_cache=true", RESOLVE) {
    Ok(row) => match verified(row, hash, id) {
      Ok(row) => link(row, id, selector)
      Err(e) => Err(e)
    }
    Err(e) => Err(e)
  }
  if result is Err(_) {
    discard(id)
  }
  result
}

///|
test "only object-form cache answers establish truth" {
  let data = @common.parse_json("{\"AA\":{\"hash\":\"aa\"}}").unwrap()
  assert_true(cache_answer(data, "aa") is READY)
  assert_true(cache_answer(data, "bb") is UNAVAILABLE)
  assert_true(cache_answer(Json::null(), "bb") is UNKNOWN)
}

///|
test "TorBox errors keep their typed meaning" {
  let error = fn(code : String) { @common.parse_json("{\"error\":\"\{code}\"}").unwrap() }
  assert_true(classify(400U, error("BAD_TOKEN")) is AuthFailed)
  assert_true(classify(403U, error("NO_AUTH")) is AuthFailed)
  assert_true(classify(409U, error("ACTIVE_LIMIT")) is RateLimited(None))
  assert_true(classify(403U, error("MONTHLY_LIMIT")) is RateLimited(None))
  assert_true(classify(400U, error("PLAN_RESTRICTED_FEATURE")) is Unsupported)
  assert_true(classify(400U, error("DOWNLOAD_NOT_CACHED")) is NotCached)
  assert_true(classify(404U, Json::null()) is NotCached)
}

///|
test "resolve verifies the account row and exact path before trusting file IDs" {
  let row = @common.parse_json("{\"id\":3,\"hash\":\"aa\",\"files\":[{\"id\":29,\"name\":\"Dir/E02.mkv\",\"size\":20},{\"id\":0,\"name\":\"Dir/E01.mkv\",\"size\":10}]}").unwrap()
  let exact = fn(path, size) { Exact({ file_idx: None, provider_file_id: None, file_path: Some(path), byte_length: Some(size) }) }
  assert_true(verified(row, "aa", 3UL) is Ok(_))
  assert_true(verified(row, "bb", 3UL) is Err(Upstream(_)))
  assert_true(verified(row, "aa", 4UL) is Err(Upstream(_)))
  assert_true(select(row, exact("Dir/E02.mkv", 20UL)) is Ok({ key: 29, .. }))
  assert_true(select(row, exact("E02.mkv", 20UL)) is Err(NoMatchingFile))
  assert_true(select(row, exact("Dir/E02.mkv", 19UL)) is Err(NoMatchingFile))
  let pending = @common.parse_json("{\"files\":[{\"id\":0,\"name\":\"torrent_not_downloaded.mp4\",\"size\":10}]}").unwrap()
  assert_true(select(pending, Best(None)) is Err(NotCached))
  assert_true(create_body("aa").contains("name=\"add_only_if_cached\"\r\n\r\ntrue\r\n"))
}


///|
test "download-link validity uses HTTP Date and the shorter documented window" {
  assert_eq(expires_at("Thu, 01 Jan 1970 00:00:00 GMT"), Some(3600UL))
  assert_eq(expires_at("Tue, 29 Feb 2000 00:00:00 GMT"), Some(951786000UL))
  assert_eq(expires_at("Sat, 01 Foo 2026 16:00:00 GMT"), None)
}


///|
test "an index hint cannot choose between two films with unordered IDs" {
  let row = @common.parse_json("{\"files\":[{\"id\":29,\"name\":\"Trilogy/Film I.mkv\",\"size\":200},{\"id\":17,\"name\":\"Trilogy/Film II.mkv\",\"size\":100}]}").unwrap()
  assert_true(select(row, Best(Some(1U))) is Err(NoMatchingFile))
  assert_true(select(row, Best(None)) is Ok({ key: 29, .. }))
  let single = @common.parse_json("{\"files\":[{\"id\":17,\"name\":\"Film II.mkv\",\"size\":100}]}").unwrap()
  assert_true(select(single, Best(Some(1U))) is Ok({ key: 17, .. }))
}

///|
test "requestdl placeholder detection reads the path case insensitively" {
  assert_true(placeholder_link("https://cdn.torbox.app/a/TORRENT_NOT_DOWNLOADED.MP4?token=abc#fragment"))
  assert_true(!placeholder_link("https://cdn.torbox.app/film.mkv?name=torrent_not_downloaded.mp4"))
  assert_true(!placeholder_link("https://torrent_not_downloaded.mp4"))
}
