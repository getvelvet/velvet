// TEST FIXTURE ONLY: a deterministic velvet:provider@0.2.0 evidence
// provider. It walks a three-page lens with opaque cursors, revalidates the
// first page with an ETag (a `304` through the host), returns typed work,
// credit and relation assertions rich enough for an end-to-end lens import,
// and has a few hostile lenses the host must refuse. Built into
// plugins/dist-test/, never dist/.

///|
let upstream = "https://evidence.velvet.test"

///|
pub fn meta() -> @types.PluginMeta {
  {
    id: "evidence-v2",
    name: "Evidence v2 fixture",
    version: "0.2.0",
    roles: ["metadata"],
    allowed_hosts: ["evidence.velvet.test"],
  }
}

///|
/// `changes` is deliberately not advertised: the host must refuse it.
pub fn capabilities() -> Array[Capability] {
  [LOOKUP, SEARCH, READ_LENS, CREDITS, RELATIONS]
}

///|
fn no_ids() -> @types.ExternalIds {
  {
    tmdb: None,
    imdb: None,
    trakt: None,
    tvdb: None,
    anilist: None,
    mal: None,
    anidb: None,
    kitsu: None,
    wikidata: None,
    others: [],
  }
}

///|
fn anilist_ids(id : UInt64) -> @types.ExternalIds {
  { ..no_ids(), anilist: Some(id) }
}

///|
fn tag(slug : String, rank : Byte, spoiler : Bool) -> TagAssertion {
  { slug, name: slug, category: Some("theme"), rank, spoiler }
}

///|
fn work(n : Int, title : String) -> WorkAssertion {
  let id = n.to_uint64()
  {
    ids: { ..anilist_ids(id), mal: Some(id + 1000UL) },
    kind: COUR,
    domain: ANIME,
    title,
    titles: [{ kind: ROMAJI, lang: Some("ja"), title: title + " (romaji)" }],
    year: Some(2023),
    runtime_mins: Some(24),
    episode_count: Some(28),
    status: Some(RELEASING),
    season: Some(FALL),
    season_year: Some(2023),
    next_airing_at: Some(1_900_000_000UL + id),
    next_airing_episode: Some(12),
    original_language: Some("ja"),
    overview: Some("fixture"),
    genres: ["Adventure"],
    tags: [
      tag("fantasy", b'\x5a', false),
      tag("travel", b'\x50', false),
      tag("major-character-death", b'\x46', true),
    ],
    rating: Some(8.9),
    certification: None,
    poster_url: None,
    backdrop_url: None,
    clearlogo_url: None,
    trailer_youtube_key: None,
    aliases: [
      {
        namespace_: "tmdb",
        kind: "tv",
        id: (209867 + n).to_string(),
        span: Some({ season: Some(1), ep_start: Some(1), ep_end: Some(28), work_ep_start: None }),
        confidence: 0.9,
      },
    ],
    confidence: 1.0,
  }
}

///|
fn page(items : Array[Evidence], more : Bool, cursor : String?, etag : String?) -> PageResult {
  { items, has_more: more, next_cursor: cursor, etag, not_modified: false }
}

///|
fn trending(p : PageRequest) -> Result[PageResult, ProviderError] {
  match p.cursor {
    None => {
      // Page one revalidates through the host's typed conditional request.
      let conditional : @http.Conditional? = match p.if_none_match {
        Some(tag) => Some({ if_none_match: Some(tag), if_modified_since: None })
        None => None
      }
      match @common.request(GET, upstream + "/lens/trending", op=READ_LENS, conditional~) {
        Ok(r) =>
          if r.not_modified {
            Ok({ items: [], has_more: false, next_cursor: None, etag: r.etag, not_modified: true })
          } else {
            Ok(page([Work(work(1, "Frieren")), Work(work(2, "Apothecary"))], true, Some("p2"), r.etag))
          }
        Err(e) => Err(Upstream(e))
      }
    }
    Some("p2") => Ok(page([Work(work(3, "Dandadan")), Work(work(4, "Dungeon Meshi"))], true, Some("p3"), None))
    Some("p3") => Ok(page([Work(work(5, "Solo Leveling"))], false, None, None))
    Some(_) => Err(Upstream("unknown cursor"))
  }
}

///|
pub fn read_lens(lens : String, p : PageRequest) -> Result[PageResult, ProviderError] {
  match lens {
    "trending" => trending(p)
    "huge-cursor" => Ok(page([Work(work(9, "x"))], true, Some("c".repeat(2000)), None))
    "wrong-variant" => Ok(page([Change({ ids: anilist_ids(1UL), kind: None, changed_at: 1UL }), Work(work(1, "Frieren"))], false, None, None))
    // Work pages may carry their own works' studio credits; relations still drop.
    "with-studio" =>
      Ok(
        page(
          [
            Work(work(1, "Frieren")),
            Credit({ subject: subject(1UL), role: STUDIO, entity_id: "anilist:studio:11", name: "Madhouse", character: None, ordinal: Some(0) }),
            Relation({ subject: subject(1UL), kind: SEQUEL, target: subject(2UL), target_title: None }),
          ],
          false,
          None,
          None,
        ),
      )
    "lying-not-modified" =>
      Ok({ items: [Work(work(1, "Frieren"))], has_more: false, next_cursor: None, etag: None, not_modified: true })
    "rate-limited" => Err(RateLimited(Some(7U)))
    // Far more than the host's per-call lift allowance: the host must trap
    // at the return boundary (hostcall fuel) instead of materializing it.
    "flood" => {
      let items : Array[Evidence] = []
      let title = "flood".repeat(40)
      for i = 0; i < 30000; i = i + 1 {
        items.push(Work(work(i, title)))
      }
      Ok(page(items, false, None, None))
    }
    _ => Err(NotFound)
  }
}

///|
pub fn lookup_work(
  ids : @types.ExternalIds,
  kind : @types.MediaKind?,
  p : PageRequest,
) -> Result[PageResult, ProviderError] {
  ignore(kind)
  ignore(p)
  match ids.anilist {
    Some(id) => Ok(page([Work(work(id.to_int(), "Lookup"))], false, None, None))
    None => Err(NotFound)
  }
}

///|
pub fn search(query : String, kind : @types.MediaKind?, p : PageRequest) -> Result[PageResult, ProviderError] {
  ignore(kind)
  ignore(p)
  Ok(page([Work(work(1, query))], false, None, None))
}

///|
fn subject(id : UInt64) -> WorkRef {
  {
    primary: { namespace_: "anilist", kind: "anime", id: id.to_string(), span: None, confidence: 1.0 },
    corroborating: { ..no_ids(), mal: Some(id + 1000UL) },
    kind: Some(COUR),
  }
}

///|
pub fn credits(ids : @types.ExternalIds, kind : @types.MediaKind?, p : PageRequest) -> Result[PageResult, ProviderError] {
  ignore(kind)
  ignore(p)
  let id = ids.anilist.unwrap_or(1UL)
  Ok(
    page(
      [
        Credit({ subject: subject(id), role: STUDIO, entity_id: "anilist:studio:11", name: "Madhouse", character: None, ordinal: Some(0) }),
        Credit({ subject: subject(id), role: DIRECTOR, entity_id: "anilist:staff:100", name: "Keiichiro Saito", character: None, ordinal: Some(0) }),
        Credit({ subject: subject(id), role: CAST, entity_id: "anilist:staff:200", name: "Atsumi Tanezaki", character: Some("Frieren"), ordinal: Some(1) }),
      ],
      false,
      None,
      None,
    ),
  )
}

///|
pub fn relations(ids : @types.ExternalIds, kind : @types.MediaKind?, p : PageRequest) -> Result[PageResult, ProviderError] {
  ignore(kind)
  ignore(p)
  let id = ids.anilist.unwrap_or(1UL)
  Ok(page([Relation({ subject: subject(id), kind: SEQUEL, target: subject(id + 1UL), target_title: Some("Next") })], false, None, None))
}

///|
pub fn changes(since : UInt64, p : PageRequest) -> Result[PageResult, ProviderError] {
  ignore(since)
  ignore(p)
  Err(Unsupported)
}
