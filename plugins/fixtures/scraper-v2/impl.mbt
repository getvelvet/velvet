// TEST FIXTURE ONLY: a deterministic velvet:provider@0.2.0 scraper that
// reports which key and coordinates it received, with one stream per
// size-scope. Built into plugins/dist-test/, never dist/.

///|
pub fn meta() -> @types.PluginMeta {
  {
    id: "scraper-v2",
    name: "Scraper v2 fixture",
    version: "0.2.0",
    roles: ["scraper"],
    allowed_hosts: [],
  }
}

///|
pub fn accepted_keys() -> Array[KeyKind] {
  [KITSU, ANILIST, TITLE_QUERY]
}

///|
fn describe(key : ScrapeKey) -> (String, KeyKind)? {
  match key {
    Kitsu(id) => Some(("kitsu:" + id.to_string(), KITSU))
    Anilist(id) => Some(("anilist:" + id.to_string(), ANILIST))
    TitleQuery(q) => Some(("title:" + q.titles.join("|"), TITLE_QUERY))
    _ => None
  }
}

///|
fn opt(n : UInt?) -> String {
  match n {
    Some(v) => v.to_string()
    None => "-"
  }
}

///|
fn stream(
  n : Int,
  title : String,
  size : UInt64,
  scope : SizeScope,
  matched : KeyKind,
) -> RawStream {
  {
    provider: "scraper-v2",
    title,
    filename: Some("fixture." + n.to_string() + ".mkv"),
    info_hash: Some("b".repeat(39) + n.to_string()),
    file_idx: Some(n.reinterpret_as_uint()),
    direct_url: None,
    size_bytes: Some(size),
    size_scope: scope,
    seeders: Some(10U),
    cached_hint: None,
    sources: [],
    release_group: Some("GRP"),
    sub_langs: ["en", "ja"],
    curation_hint: None,
    matched_key: Some(matched),
  }
}

///|
pub fn scrape(query : ScrapeQuery) -> Result[Array[RawStream], String] {
  // A title query for "flood" returns far more than the host's per-call lift
  // allowance: the host must trap the call instead of allocating it.
  for key in query.keys {
    match key {
      TitleQuery(q) if q.titles.contains("flood") => {
        let out : Array[RawStream] = []
        for i = 0; i < 60000; i = i + 1 {
          out.push(stream(i % 10, "flood", 1UL, FILE, TITLE_QUERY))
        }
        return Ok(out)
      }
      _ => ()
    }
  }
  let mut picked : (String, KeyKind)? = None
  for key in query.keys {
    match describe(key) {
      Some(d) => {
        picked = Some(d)
        break
      }
      None => ()
    }
  }
  let (key, kind) = match picked {
    Some(p) => p
    None => return Err("no accepted key")
  }
  let episode = match query.episode {
    Some(e) => e.season.to_string() + "x" + e.episode.to_string()
    None => "-"
  }
  let label = "key=" + key + " ep=" + episode + " rel=" + opt(query.relative_episode) +
    " abs=" + opt(query.absolute_episode)
  Ok([
    stream(1, label + " scope=file", 1000UL, FILE, kind),
    stream(2, label + " scope=pack", 50000UL, PACK, kind),
    stream(3, label + " scope=unknown", 777UL, UNKNOWN, kind),
  ])
}
