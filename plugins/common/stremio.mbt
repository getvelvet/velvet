// Stremio addon protocol helpers shared by Torrentio, Comet, and Torz.

///|
/// Shared Stremio addon scrape flow: build the stream path, fetch JSON, and
/// parse raw streams with consistent provider-prefixed errors.
pub fn scrape_stremio(
  provider : String,
  base_url : String,
  query : @types.ScrapeQuery,
  require_hash~ : Bool = true,
) -> Result[Array[@types.RawStream], String] {
  let path = match stremio_path(query) {
    Ok(p) => p
    Err(e) => return Err(e)
  }
  match get_json("\{base_url}/stream/\{path}") {
    Ok(body) => Ok(parse_streams(provider, body, require_hash~))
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
/// Parse a Stremio `{ "streams": [...] }` response into Velvet raw streams.
/// `require_hash` drops url-only entries (addon notices, playback proxies).
pub fn parse_streams(
  provider : String,
  body : Json,
  require_hash~ : Bool = true,
) -> Array[@types.RawStream] {
  let out : Array[@types.RawStream] = []
  for s in get_arr(body, "streams") {
    let info_hash = match get_str(s, "infoHash") {
      Some(h) => Some(h.to_lower())
      None => None
    }
    let direct_url = get_str(s, "url")
    if info_hash is None && (require_hash || direct_url is None) {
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
      None => or_size(size_after(text, "💾"), size_after(text, "📦"))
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
    out.push({
      provider,
      title: release.unwrap_or(first_line(name).unwrap_or(provider)) + tag_suffix(name),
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
fn or_size(a : UInt64?, b : UInt64?) -> UInt64? {
  match a {
    Some(_) => a
    None => b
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
