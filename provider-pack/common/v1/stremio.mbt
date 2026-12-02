// Stremio addon protocol helpers shared by Torrentio, Comet, and Torz.

///|
/// Shared Stremio addon scrape flow: build the stream path, fetch JSON, and
/// parse raw streams with consistent provider-prefixed errors.
pub fn scrape_stremio(
  provider : String,
  base_url : String,
  query : @types.ScrapeQuery,
) -> Result[Array[@types.RawStream], String] {
  let path = match stremio_path(query) {
    Ok(p) => p
    Err(e) => return Err(e)
  }
  match get_json("\{base_url}/stream/\{path}") {
    Ok(body) => Ok(parse_streams(provider, body, query.episode is Some(_)))
    Err(e) => Err("\{provider}: " + e)
  }
}

///|
/// `movie/tt0133093.json` or `series/tt0944947:1:2.json`.
pub fn stremio_path(q : @types.ScrapeQuery) -> Result[String, String] {
  let imdb = match q.ids.imdb {
    Some(id) if id.has_prefix("tt") => id
    _ => return Err("IMDb id required for Stremio scrapers")
  }
  match q.episode {
    Some(ep) => Ok("series/\{imdb}:\{ep.season}:\{ep.episode}.json")
    None =>
      match q.kind {
        MOVIE => Ok("movie/\{imdb}.json")
        _ => Err("series/anime scrape requires an episode reference")
      }
  }
}

///|
fn line_with(text : String, marker : String) -> String? {
  for line in split_lines(text) {
    match line.strip_prefix(marker) {
      Some(rest) => {
        let t = rest.trim().to_string()
        if !t.is_empty() {
          return Some(t)
        }
      }
      None => ()
    }
  }
  None
}

///|
fn or_else(a : String?, b : String?) -> String? {
  match a {
    Some(_) => a
    None => b
  }
}

///|
/// Parse a Stremio `{ "streams": [...] }` response into Velvet raw streams,
/// dropping url-only entries (addon notices, playback proxies) without an infoHash.
pub fn parse_streams(
  provider : String,
  body : Json,
  episode : Bool,
) -> Array[@types.RawStream] {
  let out : Array[@types.RawStream] = []
  for s in get_arr(body, "streams") {
    let info_hash = match get_str(s, "infoHash") {
      Some(h) => Some(h.to_lower())
      None => None
    }
    let direct_url = get_str(s, "url")
    if info_hash is None {
      continue
    }
    let name = get_str(s, "name").unwrap_or("")
    let title_field = get_str(s, "title")
    let desc_field = get_str(s, "description")
    let text = title_field.unwrap_or("") + "\n" + desc_field.unwrap_or("")
    let hints = get(s, "behaviorHints").unwrap_or(Json::null())
    let filename = or_else(get_str(hints, "filename"), line_with(text, "📄"))
    let release = match line_with(text, "📄") {
      Some(r) => Some(r)
      None =>
        match title_field {
          Some(t) => first_line(t)
          None => or_else(filename, first_line(desc_field.unwrap_or("")))
        }
    }
    let size = match get_u64(hints, "videoSize") {
      Some(v) => Some(v)
      None =>
        match size_after(text, "💾") {
          None if !episode => size_after(text, "📦")
          file_size => file_size
        }
    }
    let seeders = match number_after(text, "👤") {
      Some(n) => Some(n.to_uint())
      None => None
    }
    let file_idx = get_uint(s, "fileIdx")
    let lname = name.to_lower()
    let cached_hint = if name.contains("+]") || name.contains("⚡") {
      Some(true)
    } else if lname.contains("download") {
      Some(false)
    } else {
      None
    }
    let sources = get_arr(s, "sources").filter_map(as_str)
    let base_title = release.unwrap_or(first_line(name).unwrap_or(provider))
    out.push({
      provider,
      title: base_title + lang_suffix(title_field, desc_field) + tag_suffix(name),
      filename,
      info_hash,
      file_idx,
      direct_url,
      size_bytes: size,
      seeders,
      cached_hint,
      sources,
    })
  }
  out
}

///|
test "episode sizes exclude whole-pack bytes" {
  let body = parse_json(
    #|{"streams":[
    #|  {"infoHash":"aa","title":"Show\n📦 60 GiB"},
    #|  {"infoHash":"bb","title":"Show\n💾 1 GiB 📦 60 GiB"},
    #|  {"infoHash":"cc","title":"Show\n💾 1 GiB 📦 60 GiB","behaviorHints":{"videoSize":1234}}
    #|]}
  ).unwrap()
  let movies = parse_streams("test", body, false)
  let episodes = parse_streams("test", body, true)
  assert_eq(movies[0].size_bytes, Some(64424509440UL))
  assert_eq(episodes[0].size_bytes, None)
  assert_eq(episodes[1].size_bytes, Some(1073741824UL))
  assert_eq(episodes[2].size_bytes, Some(1234UL))
}

///|
/// Preserve compact ASCII language tags from scraper metadata lines (flag
/// emojis on lines 2+ of `title`/`description`, or Torz's `🎙️` audio line)
/// so the Brain ranker can avoid picking foreign-only encodes over the
/// viewer's preferred language, while keeping Latin-only TV UI text clean.
fn lang_suffix(title_field : String?, desc_field : String?) -> String {
  let meta_parts : Array[String] = []
  match title_field {
    Some(t) => {
      let lines = split_lines(t)
      if lines.length() > 1 {
        meta_parts.push(lines.view(start=1).to_array().join(" "))
      }
    }
    None => ()
  }
  match desc_field {
    Some(d) =>
      match line_with(d, "🎙️") {
        Some(audio_line) => meta_parts.push(audio_line)
        None => {
          let lines = split_lines(d)
          if lines.length() > 1 {
            meta_parts.push(lines.view(start=1).to_array().join(" "))
          }
        }
      }
    None => ()
  }
  if meta_parts.is_empty() {
    return ""
  }
  let meta = meta_parts.join(" ")
  let lower = meta.to_lower()
  if lower.contains("multi audio") || lower.contains("dual audio") || meta.contains("🌐") {
    return " [MULTI]"
  }
  let langs : Array[String] = []
  if meta.contains("🇬🇧") || meta.contains("🇺🇸") || meta.contains("🇦🇺") || meta.contains("🇨🇦") {
    langs.push("en")
  }
  if meta.contains("🇨🇳") || meta.contains("🇹🇼") || meta.contains("🇭🇰") {
    langs.push("zh")
  }
  if meta.contains("🇯🇵") {
    langs.push("ja")
  }
  if meta.contains("🇰🇷") {
    langs.push("ko")
  }
  if meta.contains("🇷🇺") {
    langs.push("ru")
  }
  if meta.contains("🇫🇷") {
    langs.push("fr")
  }
  if meta.contains("🇪🇸") || meta.contains("🇲🇽") {
    langs.push("es")
  }
  if meta.contains("🇮🇹") {
    langs.push("it")
  }
  if meta.contains("🇩🇪") {
    langs.push("de")
  }
  if meta.contains("🇵🇹") || meta.contains("🇧🇷") {
    langs.push("pt")
  }
  if meta.contains("🇵🇱") {
    langs.push("pl")
  }
  if meta.contains("🇮🇳") {
    langs.push("hi")
  }
  if langs.is_empty() {
    ""
  } else {
    " [LANG:" + langs.join(",") + "]"
  }
}

///|
/// Addon names carry resolution/HDR tags on lines after the addon name
/// (`Torrentio\n4k DV | HDR`). Keep them so the ranker can see them even if
/// the release name omits them.
fn tag_suffix(name : String) -> String {
  let lines = split_lines(name)
  if lines.length() <= 1 {
    return ""
  }
  let tags = lines.view(start=1).to_array().join(" ")
  if tags.is_empty() {
    ""
  } else {
    " [" + tags + "]"
  }
}
