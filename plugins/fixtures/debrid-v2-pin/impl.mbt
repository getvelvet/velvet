// Read a synthetic file list and return one exact match. The known slot
// exercises the host's pinned-playback route and credential checks.

///|
pub fn meta() -> @types.PluginMeta {
  {
    id: "premiumize",
    name: "Exact file fixture",
    version: "0.0.1",
    roles: ["debrid"],
    allowed_hosts: ["www.premiumize.me"],
  }
}

///|
pub fn capabilities() -> Array[DebridCapability] {
  []
}

///|
pub fn check_cache(hashes : Array[String]) -> Result[Array[CacheState], DebridError] {
  Ok(Array::make(hashes.length(), UNKNOWN))
}

///|
pub fn inspect(_hash : String) -> Result[TorrentInventory, DebridError] {
  Err(Unsupported)
}

///|
pub fn account_hashes(_cursor : String?) -> Result[HashPage, DebridError] {
  Err(Unsupported)
}

///|
pub fn resolve(hash : String, selector : FileSelector, _account_ref : String?) -> Result[ResolvedFile, DebridError] {
  let exact = match selector {
    Exact(exact) if exact.file_idx is None => exact
    _ => return Err(Unsupported)
  }
  let response = match @common.form_reply(
    "https://www.premiumize.me/api/transfer/directdl",
    [("src", "magnet:?xt=urn:btih:" + hash)],
    op=RESOLVE,
    slot=Some("premiumize"),
  ) {
    Ok(reply) => reply
    Err(error) => return Err(Upstream(error))
  }
  for entry in @common.get_arr(response.body, "content") {
    let path = @common.get_str(entry, "path").unwrap_or("").replace_all(old="\\", new="/")
      .split("/").filter(fn(p) { !p.is_empty() && p != "." }).map(fn(p) { p.to_owned() }).collect().join("/")
    let size = @common.get_u64(entry, "size").unwrap_or(0UL)
    if exact.file_path == Some(path) && exact.byte_length == Some(size) {
      if @common.get_str(entry, "link") is Some(link) {
        return Ok({
          direct_url: link,
          file: { file_idx: None, provider_file_id: Some(path), file_path: Some(path), filename: @common.basename(path), byte_length: size },
          expires_at_epoch: None,
          headers: [],
        })
      }
    }
  }
  Err(NoMatchingFile)
}
