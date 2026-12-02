// Synthetic cache and playback responses. Use a known auth slot to exercise
// the host's credential injection on the frozen ABI.

///|
let api = "https://www.premiumize.me/api"

///|
pub fn meta() -> @types.PluginMeta {
  {
    id: "premiumize",
    name: "Debrid v1 fixture",
    version: "0.0.1",
    roles: ["debrid"],
    allowed_hosts: ["www.premiumize.me"],
  }
}

///|
pub fn check_cache(hashes : Array[String]) -> Result[Array[Bool], String] {
  let items = hashes.map(fn(h) { "items%5B%5D=" + @common.url_encode(h) }).join("&")
  let body = match @common.get_json(api + "/cache/check?" + items, slot=Some("premiumize")) {
    Ok(value) => value
    Err(error) => return Err(error)
  }
  let flags = @common.get_arr(body, "response")
  Ok(hashes.mapi(fn(i, _) { flags.get(i) is Some(True) }))
}

///|
pub fn resolve(
  hash : String,
  file_idx : UInt?,
  season : UInt?,
  episode : UInt?,
) -> Result[@types.ResolvedStream, String] {
  let body = match @common.post_form(
    api + "/transfer/directdl",
    [("src", "magnet:?xt=urn:btih:" + hash)],
    slot=Some("premiumize"),
  ) {
    Ok(value) => value
    Err(error) => return Err(error)
  }
  let content = @common.get_arr(body, "content")
  let files : Array[@common.TorrentFile] = []
  for i, entry in content {
    if @common.get_str(entry, "path") is Some(path) {
      files.push({ key: i, path, size: @common.get_u64(entry, "size").unwrap_or(0UL) })
    }
  }
  match @common.select_file(files, file_idx, season, episode) {
    Some(file) => Ok({
      direct_url: @common.get_str(content[file.key], "link").unwrap_or(""),
      filename: Some(@common.basename(file.path)),
      size_bytes: Some(file.size),
      expires_at_epoch: None,
      headers: [],
    })
    None => Err("fixture cache miss")
  }
}
