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
    Ok(data) if @common.get(data, hash) is Some(pack) => {
      // Synthetic season inventories intentionally omit torrent indices,
      // like a cache endpoint that exposes only paths and lengths.
      // Existing single-file callers use the fixture's account identity.
      // The season test supplies a full or partial provider observation.
      guard @common.get_bool(pack, "complete") is Some(complete) else {
        return Ok({ cache: READY, files: [account_file], complete: true })
      }
      let files : Array[InventoryFile] = []
      for entry in @common.get_arr(pack, "files") {
        files.push({
          file_idx: None,
          file_path: @common.get_str(entry, "name").unwrap_or(""),
          byte_length: @common.get_u64(entry, "size").unwrap_or(0UL),
          provider_file_id: @common.get_str(entry, "provider_file_id"),
        })
      }
      Ok({ cache: READY, files, complete })
    }
    Ok(_) => Ok({ cache: UNAVAILABLE, files: [], complete: true })
    Err(error) => Err(error)
  }
}

///|
pub fn account_hashes(_cursor : String?) -> Result[HashPage, DebridError] {
  let data = match send(GET, "/mylist?offset=0&limit=100", ACCOUNT) {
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
fn download(selected~ : InventoryFile = account_file) -> Result[ResolvedFile, DebridError] {
  let data = match send(GET, "/requestdl?torrent_id=42&file_id=29&zip_link=false&redirect=false", RESOLVE) {
    Ok(value) => value
    Err(error) => return Err(error)
  }
  match @common.as_str(data) {
    Some(url) if !url.contains("TORRENT_NOT_DOWNLOADED") => Ok({
      direct_url: url,
      file: {
        file_idx: selected.file_idx,
        provider_file_id: selected.provider_file_id,
        file_path: Some(selected.file_path),
        filename: @common.basename(selected.file_path),
        byte_length: selected.byte_length,
      },
      expires_at_epoch: None,
      headers: [],
    })
    _ => Err(NotCached)
  }
}

///|
pub fn resolve(hash : String, selector : FileSelector, account_ref : String?) -> Result[ResolvedFile, DebridError] {
  let query = match account_ref { Some(id) => "?id=" + id + "&bypass_cache=true"; None => "" }
  let data = match send(GET, "/mylist" + query, RESOLVE) {
    Ok(value) => value
    Err(error) => return Err(error)
  }
  if @common.get_str(data, "selected_path") is Some(path) {
    let index = @common.get_uint(data, "selected_index")
    if @common.get_bool(data, "only_exact") == Some(true) {
      match selector {
        Exact(e) if e.file_idx == index &&
          (e.file_path == Some(path) || (index is Some(_) && e.file_path is None)) &&
          e.byte_length == @common.get_u64(data, "size") => ()
        _ => return Err(NoMatchingFile)
      }
    }
    return download(selected={
      file_idx: index, file_path: path,
      byte_length: @common.get_u64(data, "size").unwrap_or(0UL),
      provider_file_id: @common.get_str(data, "provider_file_id"),
    })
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
