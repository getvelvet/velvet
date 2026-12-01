// Nyaa.si RSS anime scraper plugin (velvet:provider@0.2.0).
//
// Zero API key, zero IMDb dependency. Strictly gated to anime queries (never
// called for ordinary movies/TV). Queries Nyaa's English-translated anime RSS
// feed (`c=1_2`) with bounded title queries (at most 2 HTTP fetches per scrape)
// and parses items with a linear, bounded, zero-DTD XML tag scanner.

///|
let rss_base = "https://nyaa.si/?page=rss&c=1_2&f=0&q="

///|
let max_items = 40

///|
let max_inspected = 80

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
  [ANILIST, MAL, KITSU, ANIDB, TITLE_QUERY]
}

///|
fn matches_at(s : String, pos : Int, needle : String) -> Bool {
  let nlen = needle.length()
  if pos < 0 || pos + nlen > s.length() {
    return false
  }
  let mut j = 0
  while j < nlen {
    if s[pos + j] != needle[j] {
      return false
    }
    j = j + 1
  }
  true
}

///|
fn find_from(s : String, needle : String, start : Int, end_limit : Int) -> Int? {
  let nlen = needle.length()
  let lim = if end_limit < s.length() { end_limit } else { s.length() }
  if nlen == 0 || start < 0 || start + nlen > lim {
    return None
  }
  let first = needle[0]
  let mut i = start
  let last_start = lim - nlen
  while i <= last_start {
    if s[i] == first && matches_at(s, i, needle) {
      return Some(i)
    }
    i = i + 1
  }
  None
}

///|
fn decode_xml_entities(s : String) -> String {
  let out = StringBuilder::new()
  let mut i = 0
  let n = s.length()
  while i < n {
    if s[i] == '&' {
      if matches_at(s, i, "&amp;") {
        out.write_char('&')
        i = i + 5
        continue
      }
      if matches_at(s, i, "&lt;") {
        out.write_char('<')
        i = i + 4
        continue
      }
      if matches_at(s, i, "&gt;") {
        out.write_char('>')
        i = i + 4
        continue
      }
      if matches_at(s, i, "&quot;") {
        out.write_char('"')
        i = i + 6
        continue
      }
      if matches_at(s, i, "&apos;") {
        out.write_char('\'')
        i = i + 6
        continue
      }
      if matches_at(s, i, "&#39;") {
        out.write_char('\'')
        i = i + 5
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
/// Linear tag finder that skips over `<![CDATA[...]]>` spans so literal XML-like
/// markup inside a CDATA title can never match as an RSS element tag.
fn find_tag_outside_cdata(s : String, needle : String, start : Int, end_limit : Int) -> Int? {
  let nlen = needle.length()
  let lim = if end_limit < s.length() { end_limit } else { s.length() }
  if nlen == 0 || start < 0 || start + nlen > lim {
    return None
  }
  let first = needle[0]
  let mut i = start
  let last_start = lim - nlen
  while i <= last_start {
    if s[i] == '<' && matches_at(s, i, "<![CDATA[") {
      match find_from(s, "]]>", i + 9, lim) {
        Some(ce) => {
          i = ce + 3
          continue
        }
        None => return None
      }
    }
    if s[i] == first && matches_at(s, i, needle) {
      return Some(i)
    }
    i = i + 1
  }
  None
}

///|
fn xml_tag_text_range(xml : String, from : Int, to : Int, tag : String) -> String? {
  let open = "<" + tag + ">"
  let close = "</" + tag + ">"
  let start = match find_tag_outside_cdata(xml, open, from, to) {
    Some(p) => p + open.length()
    None => return None
  }
  // If tag body opens with CDATA, scan to `]]>` first so `</tag>` inside CDATA cannot truncate it,
  // and do NOT entity-decode literal CDATA payload.
  let mut p = start
  while p < to && (xml[p] == ' ' || xml[p] == '\t' || xml[p] == '\n' || xml[p] == '\r') {
    p = p + 1
  }
  if matches_at(xml, p, "<![CDATA[") {
    let cdata_start = p + 9
    let cdata_end = match find_from(xml, "]]>", cdata_start, to) {
      Some(ce) => ce
      None => return None
    }
    let raw = xml.substring(start=cdata_start, end=cdata_end).trim().to_string()
    return if raw.is_empty() { None } else { Some(raw) }
  }
  let end = match find_tag_outside_cdata(xml, close, start, to) {
    Some(ep) => ep
    None => return None
  }
  let raw = xml.substring(start=start, end=end).trim().to_string()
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
  let mut acc = 0UL
  for c in t {
    if !c.is_ascii_digit() {
      return None
    }
    acc = acc * 10UL + (c.to_int() - 48).to_uint64()
    if acc > 4294967295UL {
      return None
    }
  }
  Some(acc.to_uint())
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
fn is_ascii_digit_u16(c : UInt16) -> Bool {
  c >= '0' && c <= '9'
}

///|
fn read_ep_num(s : String, pos : Int) -> (UInt, Int)? {
  let n = s.length()
  let mut i = pos
  if i >= n || !is_ascii_digit_u16(s[i]) {
    return None
  }
  let mut acc = 0U
  let mut digits = 0
  while i < n && is_ascii_digit_u16(s[i]) && digits < 4 {
    acc = acc * 10U + (s[i].to_int() - 48).reinterpret_as_uint()
    i = i + 1
    digits = digits + 1
  }
  // Reject resolutions like 1080p / 720p / 2160p or years like 2024.
  if i < n && (s[i] == 'p' || s[i] == 'P' || s[i] == 'i' || s[i] == 'I') {
    return None
  }
  if digits == 4 && acc >= 1900U && acc <= 2100U {
    return None
  }
  if acc == 0U {
    return None
  }
  Some((acc, i))
}

///|
fn is_ep_sep(c : UInt16) -> Bool {
  c == ' ' || c == '.' || c == '_' || c == '[' || c == '(' || c == '-'
}

///|
fn is_ep_end(c : UInt16) -> Bool {
  c == ' ' || c == '.' || c == '_' || c == '[' || c == ']' || c == '(' || c == ')' || c == 'v' || c == 'V' || c == '-'
}

///|
fn matches_ascii_ci(s : String, pos : Int, lower_needle : String) -> Bool {
  let nlen = lower_needle.length()
  if pos < 0 || pos + nlen > s.length() {
    return false
  }
  let mut j = 0
  while j < nlen {
    let sc = s[pos + j]
    let lc = if sc >= 'A' && sc <= 'Z' { (sc.to_int() + 32).to_uint16() } else { sc }
    if lc != lower_needle[j] {
      return false
    }
    j = j + 1
  }
  true
}

///|
/// Extracts an explicit single-episode number from common anime release names
/// (`- 09`, `S01E09`, `EP09`, `Ep 09`, `Episode 9`). Returns `None` for batches/ranges
/// (`01-12`, `01~12`) or titles without an unambiguous single episode marker.
fn extract_single_episode(title : String) -> UInt? {
  let n = title.length()
  let mut i = 0
  while i < n {
    // Form 1: " - 08" (standard fansub / SubsPlease / Erai-raws separator)
    if i + 3 < n && title[i] == ' ' && title[i + 1] == '-' && title[i + 2] == ' ' {
      match read_ep_num(title, i + 3) {
        Some((ep, next)) => {
          // If followed by range `-` or `~` + digit, it's a batch range, not a single ep.
          if next + 1 < n && (title[next] == '-' || title[next] == '~') && is_ascii_digit_u16(title[next + 1]) {
            return None
          }
          if next >= n || is_ep_end(title[next]) {
            return Some(ep)
          }
        }
        None => ()
      }
    }
    // Form 2: "Episode 9" / "Episode.09"
    if (i == 0 || is_ep_sep(title[i - 1])) && matches_ascii_ci(title, i, "episode") {
      let mut p = i + 7
      if p < n && (title[p] == ' ' || title[p] == '.' || title[p] == '_' || title[p] == '-') {
        while p < n && (title[p] == ' ' || title[p] == '.' || title[p] == '_' || title[p] == '-') {
          p = p + 1
        }
        match read_ep_num(title, p) {
          Some((ep, next)) => {
            if next + 1 < n && (title[next] == '-' || title[next] == '~') && is_ascii_digit_u16(title[next + 1]) {
              return None
            }
            if next >= n || is_ep_end(title[next]) {
              return Some(ep)
            }
          }
          None => ()
        }
      }
    }
    // Form 3: "EP09" / "Ep 09" / "EP.09"
    if (i == 0 || is_ep_sep(title[i - 1])) && matches_ascii_ci(title, i, "ep") {
      let mut p = i + 2
      if p < n && (title[p] == ' ' || title[p] == '.' || title[p] == '_' || title[p] == '-') {
        p = p + 1
      }
      match read_ep_num(title, p) {
        Some((ep, next)) => {
          if next + 1 < n && (title[next] == '-' || title[next] == '~') && is_ascii_digit_u16(title[next + 1]) {
            return None
          }
          if next >= n || is_ep_end(title[next]) {
            return Some(ep)
          }
        }
        None => ()
      }
    }
    // Form 4: S01E08 / E08 (when preceded by digit or separator)
    if (title[i] == 'E' || title[i] == 'e') && i > 0 {
      let prev = title[i - 1]
      if is_ascii_digit_u16(prev) || is_ep_sep(prev) {
        match read_ep_num(title, i + 1) {
          Some((ep, next)) => {
            if next >= n || is_ep_end(title[next]) {
              if !(next + 1 < n && (title[next] == '-' || title[next] == '~') && is_ascii_digit_u16(title[next + 1])) {
                return Some(ep)
              }
            }
          }
          None => ()
        }
      }
    }
    i = i + 1
  }
  None
}

///|
fn fetch_rss(
  q : String,
  is_movie : Bool,
  wanted_ep : UInt?,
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
  let xml_len = xml.length()
  let mut pos = 0
  let mut inspected = 0
  let mut added = 0
  while out.length() < max_items && inspected < max_inspected && pos < xml_len {
    let start = match find_tag_outside_cdata(xml, "<item>", pos, xml_len) {
      Some(p) => p + 6
      None => break
    }
    let end = match find_tag_outside_cdata(xml, "</item>", start, xml_len) {
      Some(p) => p
      None => break
    }
    pos = end + 7
    inspected = inspected + 1
    let title = match xml_tag_text_range(xml, start, end, "title") {
      Some(t) => t
      None => continue
    }
    let is_batch = looks_like_batch(title)
    // Never let a single-file release for a DIFFERENT episode survive a sparse bare-title fallback.
    if !is_movie && !is_batch {
      match (wanted_ep, extract_single_episode(title)) {
        (Some(want), Some(got)) if got != want => continue
        _ => ()
      }
    }
    let hash = match xml_tag_text_range(xml, start, end, "nyaa:infoHash").bind(valid_hash) {
      Some(h) => h
      None => continue
    }
    if seen.contains(hash) {
      continue
    }
    seen.push(hash)
    let seeders = xml_tag_text_range(xml, start, end, "nyaa:seeders").bind(parse_uint_str)
    let size_bytes = xml_tag_text_range(xml, start, end, "nyaa:size").bind(parse_size_bytes)
    let size_scope : SizeScope = if is_batch {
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
  // Strictly gate to anime: never scrape nyaa.si for ordinary western Movies/TV.
  let mut is_anime = match query.kind {
    ANIME => true
    _ => false
  }
  let mut titles : Array[String] = []
  for key in query.keys {
    match key {
      Anilist(_) | Mal(_) | Kitsu(_) | Anidb(_) => is_anime = true
      TitleQuery(tq) => titles = tq.titles
      _ => ()
    }
  }
  if !is_anime || titles.is_empty() {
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
  let first = fetch_rss(q1, is_movie, ep, seen, out)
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
      // Fall back to a pack/batch search for the title (wrong single-ep hits are filtered out).
      Some(primary)
    } else {
      None
    }
    match q2 {
      Some(q) => ignore(fetch_rss(q, is_movie, ep, seen, out))
      None => ()
    }
  }
  match first {
    Err(e) if out.is_empty() => Err(e)
    _ => Ok(out)
  }
}
