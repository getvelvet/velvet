// Premiumize debrid resolver.
//   check-cache: GET  /api/cache/check?items[]=<hash>...
//   resolve:     POST /api/transfer/directdl  src=magnet:?xt=urn:btih:<hash>
// The "premiumize" auth slot makes the host append `apikey` for
// www.premiumize.me only; this plugin never sees the key.

///|
let api = "https://www.premiumize.me/api"

///|
let batch = 100

///|
pub fn meta() -> @types.PluginMeta {
  {
    id: "premiumize",
    name: "Premiumize",
    version: "0.1.0",
    roles: ["debrid"],
    allowed_hosts: ["www.premiumize.me"],
  }
}

///|
fn check_status(body : Json) -> Result[Json, String] {
  match @common.get_str(body, "status") {
    Some("success") => Ok(body)
    _ =>
      Err(
        "premiumize: " +
        @common.get_str(body, "message").unwrap_or("unexpected response"),
      )
  }
}

///|
pub fn check_cache(info_hashes : Array[String]) -> Result[Array[Bool], String] {
  let out : Array[Bool] = []
  let mut start = 0
  while start < info_hashes.length() {
    let end = if start + batch < info_hashes.length() {
      start + batch
    } else {
      info_hashes.length()
    }
    let parts : Array[String] = []
    for i = start; i < end; i = i + 1 {
      parts.push("items%5B%5D=" + @common.url_encode(info_hashes[i].to_lower()))
    }
    let url = api + "/cache/check?" + parts.join("&")
    let body = match @common.get_json(url, slot=Some("premiumize")) {
      Ok(b) =>
        match check_status(b) {
          Ok(b) => b
          Err(e) => return Err(e)
        }
      Err(e) => return Err("premiumize: " + e)
    }
    let flags = @common.get_arr(body, "response")
    for i = 0; i < end - start; i = i + 1 {
      out.push(
        match flags.get(i) {
          Some(True) => true
          _ => false
        },
      )
    }
    start = end
  }
  Ok(out)
}

///|
pub fn resolve(
  info_hash : String,
  file_idx : UInt?,
  season : UInt?,
  episode : UInt?,
) -> Result[@types.ResolvedStream, String] {
  let magnet = "magnet:?xt=urn:btih:" + info_hash.to_lower()
  let body = match
    @common.post_form(
      api + "/transfer/directdl",
      [("src", magnet)],
      slot=Some("premiumize"),
      timeout_ms=8000,
    ) {
    Ok(b) =>
      match check_status(b) {
        Ok(b) => b
        Err(e) => return Err(e)
      }
    Err(e) => return Err("premiumize: " + e)
  }
  let content = @common.get_arr(body, "content")
  let files : Array[@common.TorrentFile] = []
  for i, c in content {
    match (@common.get_str(c, "path"), @common.get_str(c, "link")) {
      (Some(p), Some(_)) =>
        files.push({ key: i, path: p, size: @common.get_u64(c, "size").unwrap_or(0) })
      _ => ()
    }
  }
  if files.is_empty() {
    return Err("premiumize: torrent is not cached")
  }
  let chosen = match @common.select_file(files, file_idx, season, episode) {
    Some(f) => f
    None =>
      return Err(
        match episode {
          Some(_) => "premiumize: no file matches the requested episode"
          None => "premiumize: no playable video file in torrent"
        },
      )
  }
  let entry = content[chosen.key]
  let link = @common.get_str(entry, "link").unwrap_or("")
  Ok({
    direct_url: link,
    filename: Some(@common.basename(chosen.path)),
    size_bytes: Some(chosen.size),
    expires_at_epoch: None,
    headers: [],
  })
}
