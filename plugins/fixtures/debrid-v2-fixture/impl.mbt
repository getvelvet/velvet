// Synthetic single-file account, using the TorBox slot and its create/delete
// protocol so the host exercises multi-IP routing and tracks guest mutations.
// The test transport owns all state, including the delayed create receipt.

///|
let api = "https://api.torbox.app/v1/api/torrents"

///|
let account_file : InventoryFile = {
  file_idx: None,
  file_path: "Pack/E01.mkv",
  byte_length: 500UL,
  provider_file_id: Some("29"),
}

///|
pub fn meta() -> @types.PluginMeta {
  {
    id: "torbox",
    name: "Debrid v2 fixture",
    version: "0.0.1",
    roles: ["debrid"],
    allowed_hosts: ["api.torbox.app"],
  }
}

///|
pub fn capabilities() -> Array[DebridCapability] {
  [INSPECT, ACCOUNT_HASHES]
}

///|
fn send(
  method_ : @http.Method,
  path : String,
  op : @http.OpTag,
  body~ : String? = None,
  content_type~ : String = "application/json",
) -> Result[Json, DebridError] {
  let headers = if body is Some(_) { [("content-type", content_type)] } else { [] }
  match @common.fetch_reply(method_, api + path, op~, slot=Some("torbox"), headers~, body~) {
    Ok(r) if @common.is_success(r.status) && @common.get_bool(r.body, "success") == Some(true) =>
      Ok(@common.get(r.body, "data").unwrap_or(Json::null()))
    Ok(r) if r.status == 404U => Err(NotCached)
    Ok(r) => Err(Upstream("fixture HTTP \{r.status}"))
    Err(e) => Err(Upstream(e))
  }
}

///|
pub fn check_cache(hashes : Array[String]) -> Result[Array[CacheState], DebridError] {
  let data = match send(GET, "/checkcached?format=object&hash=" + hashes.join(","), CACHE_CHECK) {
    Ok(value) => value
    Err(error) => return Err(error)
  }
  Ok(hashes.map(fn(hash) { if @common.get(data, hash) is Some(_) { READY } else { UNAVAILABLE } }))
}

///|
pub fn inspect(hash : String) -> Result[TorrentInventory, DebridError] {
  match send(GET, "/checkcached?format=object&list_files=true&hash=" + hash, INVENTORY) {
    Ok(data) if @common.get(data, hash) is Some(_) =>
      Ok({ cache: READY, files: [account_file], complete: true })
    Ok(_) => Ok({ cache: UNAVAILABLE, files: [], complete: true })
    Err(error) => Err(error)
  }
}

///|
pub fn account_hashes(_cursor : String?) -> Result[HashPage, DebridError] {
  let data = match send(GET, "/mylist", ACCOUNT) {
    Ok(value) => value
    Err(error) => return Err(error)
  }
  let hashes : Array[AccountHash] = []
  if data is Array(rows) {
    for row in rows {
      if @common.get_str(row, "hash") is Some(hash) {
        hashes.push({ info_hash: hash, state: READY, account_ref: Some("42") })
      }
    }
  }
  Ok({ hashes, has_more: false, next_cursor: None })
}

///|
fn download() -> Result[ResolvedFile, DebridError] {
  let data = match send(GET, "/requestdl?torrent_id=42&file_id=29&zip_link=false&redirect=false", RESOLVE) {
    Ok(value) => value
    Err(error) => return Err(error)
  }
  match @common.as_str(data) {
    Some(url) if !url.contains("TORRENT_NOT_DOWNLOADED") => Ok({
      direct_url: url,
      file: {
        file_idx: None,
        provider_file_id: account_file.provider_file_id,
        file_path: Some(account_file.file_path),
        filename: "E01.mkv",
        byte_length: account_file.byte_length,
      },
      expires_at_epoch: None,
      headers: [],
    })
    _ => Err(NotCached)
  }
}

///|
pub fn resolve(hash : String, _selector : FileSelector, account_ref : String?) -> Result[ResolvedFile, DebridError] {
  let query = match account_ref { Some(id) => "?id=" + id + "&bypass_cache=true"; None => "" }
  let data = match send(GET, "/mylist" + query, RESOLVE) {
    Ok(value) => value
    Err(error) => return Err(error)
  }
  if data is Array(rows) && !rows.is_empty() || @common.get_u64(data, "id") is Some(_) {
    return download()
  }
  let body = "--velvet-torbox-cache-only\r\nContent-Disposition: form-data; name=\"magnet\"\r\n\r\nmagnet:?xt=urn:btih:\{hash}\r\n--velvet-torbox-cache-only\r\nContent-Disposition: form-data; name=\"add_only_if_cached\"\r\n\r\ntrue\r\n--velvet-torbox-cache-only--\r\n"
  let created = match send(POST, "/createtorrent", RESOLVE, body=Some(body), content_type="multipart/form-data; boundary=velvet-torbox-cache-only") {
    Ok(value) => value
    Err(error) => return Err(error)
  }
  let id = @common.get_u64(created, "torrent_id").unwrap_or(0UL)
  let result = download()
  if result is Err(_) {
    let deletion = "{\"torrent_id\":\{id},\"operation\":\"delete\"}"
    for _ in 0..<2 {
      if send(POST, "/controltorrent", CLEANUP, body=Some(deletion)) is Ok(_) {
        break
      }
    }
  }
  result
}
