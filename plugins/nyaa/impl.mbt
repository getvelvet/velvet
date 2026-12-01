// Nyaa.si RSS anime scraper plugin (velvet:provider@0.2.0).
//
// Zero API key, zero IMDb dependency. Queries Nyaa's English-translated anime
// RSS feed (`c=1_2`) using bounded title queries (at most 2 HTTP fetches per
// scrape) and parses items with a bounded zero-DTD XML tag reader.

///|
let rss_base = "https://nyaa.si/?page=rss&c=1_2&f=0&q="

///|
let max_items = 40

///|
pub fn meta() -> @types.PluginMeta {
  {
    id: "nyaa",
    name: "Nyaa",
    version: "0.2.0",
    roles: ["scraper"],
    allowed_hosts: ["nyaa.si"],
  }
}

///|
pub fn accepted_keys() -> Array[KeyKind] {
  [TITLE_QUERY]
}

///|
fn decode_xml_entities(s : String) -> String {
  let out = StringBuilder::new()
  let mut i = 0
  let n = s.length()
  while i < n {
    if s.get_char(i) == Some('&') {
      let rest = s.substring(start=i)
      if rest.has_prefix("&amp;") {
        out.write_char('&')
        i = i + 5
        continue
      }
      if rest.has_prefix("&lt;") {
        out.write_char('<')
        i = i + 4
        continue
      }
      if rest.has_prefix("&gt;") {
        out.write_char('>')
        i = i + 4
        continue
      }
      if rest.has_prefix("&quot;") {
        out.write_char('"')
        i = i + 6
        continue
      }
      if rest.has_prefix("&apos;") || rest.has_prefix("&#39;") {
        out.write_char('\'')
        i = i + (if rest.has_prefix("&apos;") { 6 } else { 5 })
        continue
      }
    }
    match s.get_char(i) {
      Some(c) => out.write_char(c)
      None => ()
    }
    i = i + 1
  }
  out.to_string()
}

///|
fn xml_tag_text(block : String, tag : String) -> String? {
  let open = "<" + tag + ">"
  let close = "</" + tag + ">"
  let start = match block.find(open) {
    Some(p) => p + open.length()
    None => return None
  }
  let tail = block.substring(start=start)
  let end = match tail.find(close) {
    Some(p) => p
    None => return None
  }
  let mut raw = tail.substring(end=end).trim().to_string()
  if raw.has_prefix("<![CDATA[") && raw.has_suffix("]]>") && raw.length() >= 12 {
    raw = raw.substring(start=9, end=raw.length() - 3).trim().to_string()
  }
  let decoded = decode_xml_entities(raw)
  if decoded.is_empty() {
    None
  } else {
    Some(decoded)
  }
}

///|
fn parse_size_bytes(s : String) -> UInt64? {
  @common.size_after("S " + s.trim().to_string(), "S")
}

///|
fn parse_uint_str(s : String) -> UInt? {
  let t = s.trim().to_string()
  if t.is_empty() || t.length() > 10 {
    return None
  }
  let mut acc = 0U
  for c in t {
    if !c.is_ascii_digit() {
      return None
    }
    acc = acc * 10U + (c.to_int() - 48).reinterpret_as_uint()
  }
  Some(acc)
}

///|
fn valid_hash(h : String) -> String? {
  let s = h.trim().to_string().to_lower()
  if s.length() == 40 {
    for c in s {
      if !((c >= '0' && c <= '9') || (c >= 'a' && c <= 'f')) {
        return None
      }
    }
    return Some(s)
  }
  if s.length() == 32 {
    for c in s {
      if !((c >= 'a' && c <= 'z') || (c >= '2' && c <= '7')) {
        return None
      }
    }
    return Some(s)
  }
  None
}

///|
fn extract_group(title : String) -> String? {
  let t = title.trim().to_string()
  if !t.has_prefix("[") {
    return None
  }
  let end = match t.find("]") {
    Some(p) if p > 1 && p <= 40 => p
    _ => return None
  }
  let g = t.substring(start=1, end=end).trim().to_string()
  if g.is_empty() {
    None
  } else {
    Some(g)
  }
}

///|
fn looks_like_batch(title : String) -> Bool {
  let low = title.to_lower()
  low.contains("batch") ||
    low.contains("complete") ||
    low.contains("01-12") ||
    low.contains("01-13") ||
    low.contains("01-24") ||
    low.contains("01-25") ||
    low.contains("01-26") ||
    low.contains("01~") ||
    low.contains("season 1") ||
    low.contains("season 2") ||
    low.contains("s01 ") ||
    low.contains("s02 ")
}

///|
fn fetch_rss(
  q : String,
  is_movie : Bool,
  seen : Array[String],
  out : Array[RawStream],
) -> Result[Int, String] {
  let url = rss_base + @common.url_encode(q)
  let resp = match
    @common.request(
      GET,
      url,
      op=SEARCH,
      headers=[("accept", "application/rss+xml, application/xml, text/xml")],
      timeout_ms=2200U,
    ) {
    Ok(r) => r
    Err(e) => return Err("nyaa: " + e)
  }
  if !@common.is_success(resp.status) {
    return Err("nyaa: HTTP " + resp.status.to_string())
  }
  let xml = @common.body_text(resp)
  // Reject DTD / entity declarations outright.
  if xml.contains("<!DOCTYPE") || xml.contains("<!ENTITY") {
    return Err("nyaa: unexpected DTD in RSS")
  }
  let mut cursor = xml
  let mut added = 0
  while out.length() < max_items {
    let start = match cursor.find("<item>") {
      Some(p) => p + 6
      None => break
    }
    let after = cursor.substring(start=start)
    let end = match after.find("</item>") {
      Some(p) => p
      None => break
    }
    let block = after.substring(end=end)
    cursor = after.substring(start=end + 7)
    let title = match xml_tag_text(block, "title") {
      Some(t) => t
      None => continue
    }
    let hash = match xml_tag_text(block, "nyaa:infoHash").bind(valid_hash) {
      Some(h) => h
      None => continue
    }
    if seen.contains(hash) {
      continue
    }
    seen.push(hash)
    let seeders = xml_tag_text(block, "nyaa:seeders").bind(parse_uint_str)
    let size_bytes = xml_tag_text(block, "nyaa:size").bind(parse_size_bytes)
    let size_scope : SizeScope = if looks_like_batch(title) {
      PACK
    } else if is_movie {
      FILE
    } else {
      UNKNOWN
    }
    out.push({
      provider: "nyaa",
      title,
      filename: None,
      info_hash: Some(hash),
      file_idx: None,
      direct_url: None,
      size_bytes,
      size_scope,
      seeders,
      cached_hint: None,
      sources: [],
      release_group: extract_group(title),
      sub_langs: ["en"],
      curation_hint: None,
      matched_key: Some(TITLE_QUERY),
    })
    added = added + 1
  }
  Ok(added)
}

///|
fn pad_ep(ep : UInt) -> String {
  if ep < 10U {
    "0" + ep.to_string()
  } else {
    ep.to_string()
  }
}

///|
pub fn scrape(query : ScrapeQuery) -> Result[Array[RawStream], String] {
  let mut titles : Array[String] = []
  for key in query.keys {
    match key {
      TitleQuery(tq) => {
        titles = tq.titles
        break
      }
      _ => ()
    }
  }
  if titles.is_empty() {
    return Ok([])
  }
  let is_movie = match query.kind {
    MOVIE => true
    _ => false
  }
  let ep = match query.relative_episode {
    Some(e) if e > 0U => Some(e)
    _ =>
      match query.absolute_episode {
        Some(e) if e > 0U => Some(e)
        _ =>
          match query.episode {
            Some(er) if er.episode > 0U => Some(er.episode)
            _ => None
          }
      }
  }
  let primary = titles[0]
  let q1 = match ep {
    Some(e) if !is_movie => primary + " " + pad_ep(e)
    _ => primary
  }
  let out : Array[RawStream] = []
  let seen : Array[String] = []
  let first = fetch_rss(q1, is_movie, seen, out)
  // Second query (within our 2-request budget) catches season packs or an
  // alternate romaji/English title when the episode-specific query is sparse.
  let need_second = match first {
    Ok(n) => n < 5
    Err(_) => false
  }
  if need_second && out.length() < max_items {
    let q2 : String? = if titles.length() > 1 && titles[1] != primary {
      match ep {
        Some(e) if !is_movie => Some(titles[1] + " " + pad_ep(e))
        _ => Some(titles[1])
      }
    } else if ep is Some(_) && !is_movie {
      // Fall back to a pack/batch search for the title.
      Some(primary)
    } else {
      None
    }
    match q2 {
      Some(q) => ignore(fetch_rss(q, is_movie, seen, out))
      None => ()
    }
  }
  match first {
    Err(e) if out.is_empty() => Err(e)
    _ => Ok(out)
  }
}
