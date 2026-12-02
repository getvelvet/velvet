// SeaDex (seadex.moe) curated anime release oracle (velvet:provider@0.2.0).
//
// Keyed 1:1 by AniList id (`alID`) over SeaDex's public PocketBase REST API.
// Zero API key required. Emits only hash-bearing public-tracker releases with
// verified `alID` match and `seadex:best` / `seadex:alt` curation hints (plus
// `;dual` when dualAudio), never fabricating resolution, source, or sub langs.

///|
let base_url = "https://seadex.moe/api/collections/entries/records"

///|
let fields_param = "alID,expand.trs.id,expand.trs.infoHash,expand.trs.releaseGroup,expand.trs.isBest,expand.trs.dualAudio,expand.trs.tracker,expand.trs.tags"

///|
pub fn meta() -> @types.PluginMeta {
  {
    id: "seadex",
    name: "SeaDex",
    version: "0.2.0",
    roles: ["scraper"],
    allowed_hosts: ["seadex.moe"],
  }
}

///|
pub fn accepted_keys() -> Array[KeyKind] {
  [ANILIST]
}

///|
fn valid_hash(h : String) -> String? {
  let s = h.trim().to_string().to_lower()
  if s.length() == 40 {
    for c in s {
      let hex = (c >= '0' && c <= '9') || (c >= 'a' && c <= 'f')
      if !hex {
        return None
      }
    }
    return Some(s)
  }
  if s.length() == 32 {
    for c in s {
      let b32 = (c >= 'a' && c <= 'z') || (c >= '2' && c <= '7')
      if !b32 {
        return None
      }
    }
    return Some(s)
  }
  None
}

///|
fn is_public_tracker(tracker : String?) -> Bool {
  match tracker {
    None => false
    Some(t) => {
      let lower = t.trim().to_string().to_lower()
      lower == "nyaa" ||
      lower == "animetosho" ||
      lower == "anidex" ||
      lower == "tokyotosho" ||
      lower == "public"
    }
  }
}

///|
fn build_label(group : String?, dual : Bool, is_best : Bool, tags : Array[String]) -> String {
  let parts : Array[String] = []
  match group {
    Some(g) => parts.push("[" + g + "]")
    None => parts.push("[SeaDex]")
  }
  for tag in tags {
    let low = tag.trim().to_string().to_lower()
    if low == "web" || low == "web-dl" {
      parts.push("WEB-DL")
      break
    }
    if low == "remux" {
      parts.push("Remux")
      break
    }
    if low == "bd" || low == "bluray" || low == "bdrip" {
      parts.push("BluRay")
      break
    }
  }
  if dual {
    parts.push("Dual Audio")
  }
  if is_best {
    parts.push("Best")
  }
  parts.join(" ")
}

///|
pub fn scrape(query : ScrapeQuery) -> Result[Array[RawStream], String] {
  let mut al_id : UInt64? = None
  for key in query.keys {
    match key {
      Anilist(id) if id > 0UL => {
        al_id = Some(id)
        break
      }
      _ => ()
    }
  }
  let id = match al_id {
    Some(v) => v
    None => return Ok([])
  }
  let url = base_url +
    "?filter=alID%3D" +
    id.to_string() +
    "&perPage=1&skipTotal=true&expand=trs&fields=" +
    fields_param
  let reply = match @common.fetch_reply(GET, url, op=SEARCH, timeout_ms=2500U) {
    Ok(r) => r
    Err(e) => return Err("seadex: " + e)
  }
  if reply.status == 404U {
    return Ok([])
  }
  if !@common.is_success(reply.status) {
    return Err("seadex: HTTP " + reply.status.to_string())
  }
  let entries = @common.get_arr(reply.body, "items")
  if entries.is_empty() {
    return Ok([])
  }
  // Verify PocketBase returned the exact integer AniList entry we asked for (reject fractional numbers like 42.9).
  match @common.get_num(entries[0], "alID") {
    Some(n) if n >= 0.0 && n <= 9007199254740991.0 && n.floor() == n && n.to_uint64() == id => ()
    _ => return Ok([])
  }
  let trs = match @common.path(entries[0], ["expand", "trs"]) {
    Some(v) => @common.as_arr(v)
    None => []
  }
  let out : Array[RawStream] = []
  let seen : Array[String] = []
  for tr in trs {
    if !is_public_tracker(@common.get_str(tr, "tracker")) {
      continue
    }
    let hash = match @common.get_str(tr, "infoHash").bind(valid_hash) {
      Some(h) => h
      None => continue
    }
    if seen.contains(hash) {
      continue
    }
    seen.push(hash)
    let group = @common.get_str(tr, "releaseGroup")
    let is_best = @common.get_bool(tr, "isBest").unwrap_or(false)
    let dual = @common.get_bool(tr, "dualAudio").unwrap_or(false)
    let tags : Array[String] = []
    for t in @common.get_arr(tr, "tags") {
      match @common.as_str(t) {
        Some(s) => tags.push(s)
        None => ()
      }
    }
    let hint = if is_best {
      if dual { "seadex:best;dual" } else { "seadex:best" }
    } else if dual {
      "seadex:alt;dual"
    } else {
      "seadex:alt"
    }
    out.push({
      provider: "seadex",
      title: build_label(group, dual, is_best, tags),
      filename: None,
      info_hash: Some(hash),
      file_idx: None,
      direct_url: None,
      size_bytes: None,
      size_scope: UNKNOWN,
      seeders: None,
      cached_hint: None,
      sources: [],
      release_group: group,
      sub_langs: [],
      curation_hint: Some(hint),
      matched_key: Some(ANILIST),
    })
  }
  Ok(out)
}
