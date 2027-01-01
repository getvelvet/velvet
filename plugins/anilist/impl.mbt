// AniList public GraphQL metadata & evidence plugin (velvet:provider@0.2.0).
//
// Zero API key required. Emits typed works, aliases, spoiler-flagged weighted
// tags, schedules, studio/staff credits, and anime relation graphs directly
// into Velvet's Foundation 1/3B evidence importer. Every work page (lenses,
// search, lookup) also carries each work's main animation studio as a
// `studio` credit, so the Anime `Studios` tab fills from ordinary lens warms.

///|
let api_url = "https://graphql.anilist.co"

///|
let max_overview_chars = 2000

///|
let max_tags_per_work = 32

///|
let max_synonyms_per_work = 8

///|
let work_fields = "id idMal format status title{english romaji native} synonyms startDate{year} season seasonYear episodes duration nextAiringEpisode{airingAt episode} genres tags{name category rank isGeneralSpoiler isMediaSpoiler} averageScore popularity coverImage{extraLarge large} bannerImage trailer{id site} studios(isMain:true){nodes{id name isAnimationStudio}}"

///|
let max_main_studios_per_work = 3

///|
let max_streaming_episodes = 200

///|
pub fn meta() -> @types.PluginMeta {
  {
    id: "anilist",
    name: "AniList",
    version: "0.2.0",
    roles: ["metadata"],
    allowed_hosts: ["graphql.anilist.co"],
  }
}

///|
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
fn json_escape(s : String) -> String {
  let sb = StringBuilder::new()
  for c in s {
    match c {
      '"' => sb.write_string("\\\"")
      '\\' => sb.write_string("\\\\")
      '\n' => sb.write_string("\\n")
      '\r' => sb.write_string("\\r")
      '\t' => sb.write_string("\\t")
      _ => {
        let code = c.to_int()
        if code >= 0x20 {
          sb.write_char(c)
        }
      }
    }
  }
  sb.to_string()
}

///|
fn parse_u64_str(s : String) -> UInt64? {
  let t = s.trim().to_string()
  if t.is_empty() || t.length() > 19 {
    return None
  }
  let mut acc : UInt64 = 0UL
  for c in t {
    if !c.is_ascii_digit() {
      return None
    }
    acc = acc * 10UL + (c.to_int() - 48).to_uint64()
  }
  if acc == 0UL {
    None
  } else {
    Some(acc)
  }
}

///|
fn parse_page_cursor(cursor : String?) -> Int {
  match cursor {
    Some(c) =>
      match c.strip_prefix("p") {
        Some(rest) =>
          match parse_u64_str(rest.to_string()) {
            Some(n) if n >= 1UL && n <= 500UL => n.to_int()
            _ => 1
          }
        None => 1
      }
    None => 1
  }
}

///|
fn retry_after_secs(reply : @common.JsonReply) -> UInt? {
  match reply.header("retry-after") {
    Some(v) =>
      match parse_u64_str(v) {
        Some(s) => Some(if s > 600UL { 600U } else { s.to_uint() })
        None => None
      }
    None => None
  }
}

///|
fn gql_post(
  query : String,
  variables_json : String,
  op : @http.OpTag,
) -> Result[Json, ProviderError] {
  let body = "{\"query\":\"" +
    json_escape(query) +
    "\",\"variables\":" +
    variables_json +
    "}"
  let reply = match
    @common.fetch_reply(
      POST,
      api_url,
      op~,
      headers=[("content-type", "application/json")],
      body=Some(body),
      timeout_ms=6000U,
    ) {
    Ok(r) => r
    Err(e) => return Err(Upstream("anilist: " + e))
  }
  if reply.status == 429U {
    return Err(RateLimited(retry_after_secs(reply)))
  }
  if reply.status == 404U {
    return Err(NotFound)
  }
  if reply.status == 401U || reply.status == 403U {
    return Err(AuthFailed)
  }
  if !@common.is_success(reply.status) {
    return Err(Upstream("anilist: HTTP " + reply.status.to_string()))
  }
  let errs = @common.get_arr(reply.body, "errors")
  if !errs.is_empty() {
    let first = errs[0]
    if @common.get_uint(first, "status") == Some(429U) {
      return Err(RateLimited(retry_after_secs(reply)))
    }
    if @common.get_uint(first, "status") == Some(404U) {
      return Err(NotFound)
    }
    let msg = @common.get_str(first, "message").unwrap_or("graphql error")
    return Err(Upstream("anilist: " + msg))
  }
  match @common.get(reply.body, "data") {
    Some(d) => Ok(d)
    None => Err(Upstream("anilist: missing data"))
  }
}

///|
fn map_entity_kind(format : String?) -> EntityKind {
  match format {
    Some("MOVIE") => MOVIE
    Some("OVA") => OVA
    Some("ONA") => ONA
    Some("SPECIAL") => SPECIAL
    Some("TV_SHORT") => SHORT
    Some("MUSIC") => EXTRA
    _ => COUR
  }
}

///|
fn map_status(status : String?) -> WorkStatus? {
  match status {
    Some("RELEASING") => Some(RELEASING)
    Some("FINISHED") => Some(FINISHED)
    Some("NOT_YET_RELEASED") => Some(UPCOMING)
    Some("CANCELLED") => Some(CANCELLED)
    _ => None
  }
}

///|
fn map_season(season : String?) -> AnimeSeason? {
  match season {
    Some("WINTER") => Some(WINTER)
    Some("SPRING") => Some(SPRING)
    Some("SUMMER") => Some(SUMMER)
    Some("FALL") => Some(FALL)
    _ => None
  }
}

///|
fn slugify_tag(raw : String) -> String? {
  let sb = StringBuilder::new()
  let mut last_sep = true
  let mut count = 0
  for c in raw.to_lower() {
    if count >= 64 {
      break
    }
    let ok = (c >= 'a' && c <= 'z') || (c >= '0' && c <= '9')
    if ok {
      sb.write_char(c)
      last_sep = false
      count = count + 1
    } else if !last_sep && (c == ' ' || c == '-' || c == '_' || c == '/' || c == '&') {
      sb.write_char('-')
      last_sep = true
      count = count + 1
    }
  }
  let mut out = sb.to_string()
  while out.has_suffix("-") {
    out = out.substring(end=out.length() - 1)
  }
  if out.is_empty() {
    None
  } else {
    Some(out)
  }
}

///|
fn clean_overview(raw : String?) -> String? {
  let s = match raw {
    Some(v) => v
    None => return None
  }
  let sb = StringBuilder::new()
  let mut in_tag = false
  let mut written = 0
  let mut last_space = true
  for c in s {
    if written >= max_overview_chars {
      break
    }
    if c == '<' {
      in_tag = true
      continue
    }
    if c == '>' {
      in_tag = false
      if !last_space {
        sb.write_char(' ')
        last_space = true
        written = written + 1
      }
      continue
    }
    if in_tag {
      continue
    }
    if c == '\n' || c == '\r' || c == '\t' || c == ' ' {
      if !last_space {
        sb.write_char(' ')
        last_space = true
        written = written + 1
      }
    } else {
      sb.write_char(c)
      last_space = false
      written = written + 1
    }
  }
  let out = sb.to_string().trim().to_string()
  if out.is_empty() {
    None
  } else {
    Some(out)
  }
}

///|
fn parse_work(m : Json) -> WorkAssertion? {
  let id = match @common.get_u64(m, "id") {
    Some(v) if v > 0UL => v
    _ => return None
  }
  let mal = @common.get_u64(m, "idMal").filter(fn(v) { v > 0UL })
  let t_obj = @common.get(m, "title").unwrap_or(Json::null())
  let t_en = @common.get_str(t_obj, "english")
  let t_romaji = @common.get_str(t_obj, "romaji")
  let t_native = @common.get_str(t_obj, "native")
  // Latin-safe display title first (Zig TV font atlas is Latin-only).
  let primary_title = match t_en {
    Some(s) => s
    None =>
      match t_romaji {
        Some(s) => s
        None =>
          match t_native {
            Some(s) => s
            None => return None
          }
      }
  }
  let titles : Array[TitleAssertion] = []
  match t_en {
    Some(s) => titles.push({ kind: EN, lang: Some("en"), title: s })
    None => ()
  }
  match t_romaji {
    Some(s) => titles.push({ kind: ROMAJI, lang: Some("ja-Latn"), title: s })
    None => ()
  }
  match t_native {
    Some(s) => titles.push({ kind: NATIVE, lang: Some("ja"), title: s })
    None => ()
  }
  let mut syn_count = 0
  for s_json in @common.get_arr(m, "synonyms") {
    if syn_count >= max_synonyms_per_work {
      break
    }
    match @common.as_str(s_json) {
      Some(s) => {
        titles.push({ kind: SYNONYM, lang: None, title: s })
        syn_count = syn_count + 1
      }
      None => ()
    }
  }
  let genres : Array[String] = []
  let tags : Array[TagAssertion] = []
  let seen_slugs : Array[String] = []
  for g_json in @common.get_arr(m, "genres") {
    match @common.as_str(g_json) {
      Some(g) => {
        genres.push(g)
        match slugify_tag(g) {
          Some(slug) if !seen_slugs.contains(slug) && tags.length() < max_tags_per_work => {
            seen_slugs.push(slug)
            tags.push({
              slug,
              name: g,
              category: Some("genre"),
              rank: (95).to_byte(),
              spoiler: false,
            })
          }
          _ => ()
        }
      }
      None => ()
    }
  }
  for t_json in @common.get_arr(m, "tags") {
    if tags.length() >= max_tags_per_work {
      break
    }
    let name = match @common.get_str(t_json, "name") {
      Some(n) => n
      None => continue
    }
    let slug = match slugify_tag(name) {
      Some(s) => s
      None => continue
    }
    if seen_slugs.contains(slug) {
      continue
    }
    seen_slugs.push(slug)
    let raw_rank = @common.get_uint(t_json, "rank").unwrap_or(50U)
    let rank_int = if raw_rank > 100U { 100 } else { raw_rank.reinterpret_as_int() }
    let spoiler = @common.get_bool(t_json, "isGeneralSpoiler").unwrap_or(false) ||
      @common.get_bool(t_json, "isMediaSpoiler").unwrap_or(false)
    tags.push({
      slug,
      name,
      category: @common.get_str(t_json, "category"),
      rank: rank_int.to_byte(),
      spoiler,
    })
  }
  let start_year = match @common.path(m, ["startDate", "year"]) {
    Some(v) =>
      match @common.as_num(v) {
        Some(n) if n >= 1900.0 && n <= 2100.0 => Some(n.to_uint())
        _ => None
      }
    None => None
  }
  let season_year = @common.get_uint(m, "seasonYear").filter(fn(y) { y >= 1900U && y <= 2100U })
  let year = match start_year {
    Some(y) => Some(y)
    None => season_year
  }
  let runtime_mins = @common.get_uint(m, "duration").filter(fn(d) { d > 0U && d <= 1000U })
  let episode_count = @common.get_uint(m, "episodes").filter(fn(e) { e > 0U })
  let next_obj = @common.get(m, "nextAiringEpisode").unwrap_or(Json::null())
  let next_airing_at = @common.get_u64(next_obj, "airingAt").filter(fn(t) {
    t >= 946684800UL && t <= 4102444800UL
  })
  let next_airing_episode = @common.get_uint(next_obj, "episode").filter(fn(e) { e > 0U })
  let (next_at, next_ep) = match (next_airing_at, next_airing_episode) {
    (Some(at), Some(ep)) => (Some(at), Some(ep))
    _ => (None, None)
  }
  let cover = @common.get(m, "coverImage").unwrap_or(Json::null())
  let poster_url = match @common.get_str(cover, "extraLarge") {
    Some(u) => Some(u)
    None => @common.get_str(cover, "large")
  }
  let backdrop_url = @common.get_str(m, "bannerImage")
  let rating = eligible_rating(m)
  let trailer_youtube_key = match @common.get(m, "trailer") {
    Some(tr) if @common.get_str(tr, "site") == Some("youtube") => @common.get_str(tr, "id")
    _ => None
  }
  Some({
    ids: { ..no_ids(), anilist: Some(id), mal },
    kind: map_entity_kind(@common.get_str(m, "format")),
    domain: ANIME,
    title: primary_title,
    titles,
    year,
    runtime_mins,
    episode_count,
    status: map_status(@common.get_str(m, "status")),
    season: map_season(@common.get_str(m, "season")),
    season_year,
    next_airing_at: next_at,
    next_airing_episode: next_ep,
    original_language: Some("ja"),
    overview: clean_overview(@common.get_str(m, "description")),
    genres,
    tags,
    rating,
    certification: None,
    poster_url,
    backdrop_url,
    clearlogo_url: None,
    trailer_youtube_key,
    aliases: [],
    confidence: 1.0,
  })
}

///|
/// Append `studio` credits for a work's main animation studios (from the
/// `studios(isMain:true)` selection in `work_fields`) after its work item.
/// `ensure` (a studio lens's own studio) is always credited, even past the cap.
fn push_main_studio_credits(
  m : Json,
  out : Array[Evidence],
  ensure : (UInt64, String)?,
) -> Unit {
  let id = match @common.get_u64(m, "id") {
    Some(v) if v > 0UL => v
    _ => return
  }
  let nodes = match @common.path(m, ["studios", "nodes"]) {
    Some(v) => @common.as_arr(v)
    None => []
  }
  if nodes.is_empty() && ensure.is_empty() {
    return
  }
  let subj = work_ref(
    id,
    @common.get_u64(m, "idMal").filter(fn(v) { v > 0UL }),
    @common.get_str(m, "format"),
  )
  let mut ord = 0U
  let mut ensured = false
  for node in nodes {
    if ord.reinterpret_as_int() >= max_main_studios_per_work {
      break
    }
    if @common.get_bool(node, "isAnimationStudio") == Some(false) {
      continue
    }
    let sid = match @common.get_u64(node, "id") {
      Some(v) if v > 0UL => v
      _ => continue
    }
    let name = match @common.get_str(node, "name") {
      Some(n) => n
      None => continue
    }
    match ensure {
      Some((want, _)) if want == sid => ensured = true
      _ => ()
    }
    out.push(
      Credit({
        subject: subj,
        role: STUDIO,
        entity_id: "anilist:studio:" + sid.to_string(),
        name,
        character: None,
        ordinal: Some(ord),
      }),
    )
    ord = ord + 1U
  }
  match ensure {
    Some((want, name)) if !ensured =>
      out.push(
        Credit({
          subject: subj,
          role: STUDIO,
          entity_id: "anilist:studio:" + want.to_string(),
          name,
          character: None,
          ordinal: Some(ord),
        }),
      )
    _ => ()
  }
}

///|
/// One media node: its work assertion followed by its main-studio credits.
fn push_work_with_studios(
  m : Json,
  out : Array[Evidence],
  ensure~ : (UInt64, String)? = None,
) -> Unit {
  match parse_work(m) {
    Some(w) => {
      out.push(Work(w))
      push_main_studio_credits(m, out, ensure)
    }
    None => ()
  }
}

///|
fn parse_page_works(data : Json, page_num : Int) -> PageResult {
  let page_obj = @common.get(data, "Page").unwrap_or(Json::null())
  let has_next = match @common.path(page_obj, ["pageInfo", "hasNextPage"]) {
    Some(True) => true
    _ => false
  }
  let items : Array[Evidence] = []
  for m in @common.get_arr(page_obj, "media") {
    push_work_with_studios(m, items)
  }
  let next_cursor = if has_next {
    Some("p" + (page_num + 1).to_string())
  } else {
    None
  }
  {
    items,
    has_more: has_next,
    next_cursor,
    etag: None,
    not_modified: false,
  }
}

///|
fn anilist_genre_name(slug : String) -> String? {
  match slug {
    "action" => Some("Action")
    "adventure" => Some("Adventure")
    "comedy" => Some("Comedy")
    "drama" => Some("Drama")
    "fantasy" => Some("Fantasy")
    "horror" => Some("Horror")
    "mahou-shoujo" => Some("Mahou Shoujo")
    "mecha" => Some("Mecha")
    "music" => Some("Music")
    "mystery" => Some("Mystery")
    "psychological" => Some("Psychological")
    "romance" => Some("Romance")
    "sci-fi" => Some("Sci-Fi")
    "slice-of-life" => Some("Slice of Life")
    "sports" => Some("Sports")
    "supernatural" => Some("Supernatural")
    "thriller" => Some("Thriller")
    _ => None
  }
}

///|
fn anilist_tag_name(slug : String) -> String? {
  match slug {
    "shounen" => Some("Shounen")
    "seinen" => Some("Seinen")
    "shoujo" => Some("Shoujo")
    "josei" => Some("Josei")
    "isekai" => Some("Isekai")
    "iyashikei" => Some("Iyashikei")
    "cyberpunk" => Some("Cyberpunk")
    "dark-fantasy" => Some("Dark Fantasy")
    "space-opera" => Some("Space Opera")
    "martial-arts" => Some("Martial Arts")
    "time-manipulation" => Some("Time Manipulation")
    "historical" => Some("Historical")
    _ => None
  }
}

///|
fn parse_season_token(tok : String) -> String? {
  match tok.to_lower() {
    "winter" => Some("WINTER")
    "spring" => Some("SPRING")
    "summer" => Some("SUMMER")
    "fall" => Some("FALL")
    _ => None
  }
}

///|
/// `Studio(id).media` page: anime (never adult) works plus their studios,
/// each always credited to the queried studio.
fn parse_studio_works(sid : UInt64, data : Json, page_num : Int) -> PageResult {
  let studio = @common.get(data, "Studio").unwrap_or(Json::null())
  let studio_name = @common.get_str(studio, "name").unwrap_or("Studio " + sid.to_string())
  let media_obj = match @common.get(studio, "media") {
    Some(v) => v
    None => Json::null()
  }
  let has_next = match @common.path(media_obj, ["pageInfo", "hasNextPage"]) {
    Some(True) => true
    _ => false
  }
  let items : Array[Evidence] = []
  for m in @common.get_arr(media_obj, "nodes") {
    if @common.get_str(m, "type") != Some("ANIME") ||
      @common.get_bool(m, "isAdult") == Some(true) {
      continue
    }
    push_work_with_studios(m, items, ensure=Some((sid, studio_name)))
  }
  let next_cursor = if has_next {
    Some("p" + (page_num + 1).to_string())
  } else {
    None
  }
  { items, has_more: has_next, next_cursor, etag: None, not_modified: false }
}

///|
/// `Media(id).recommendations` page ("More like this"): the recommended
/// anime in AniList's community-rating order, dropping unrated (or
/// down-voted) recommendations, adult titles, non-anime and the origin.
fn parse_recommendations(origin : UInt64, data : Json) -> PageResult {
  let media = @common.get(data, "Media").unwrap_or(Json::null())
  let recs = @common.get(media, "recommendations").unwrap_or(Json::null())
  let items : Array[Evidence] = []
  for node in @common.get_arr(recs, "nodes") {
    match @common.get_num(node, "rating") {
      Some(r) if r > 0.0 => ()
      _ => continue
    }
    let m = match @common.get(node, "mediaRecommendation") {
      Some(m) => m
      None => continue
    }
    if @common.get_str(m, "type") != Some("ANIME") ||
      @common.get_bool(m, "isAdult") == Some(true) ||
      @common.get_u64(m, "id") == Some(origin) {
      continue
    }
    push_work_with_studios(m, items)
  }
  { items, has_more: false, next_cursor: None, etag: None, not_modified: false }
}

///|
/// Split an AniList streaming title (`"Episode 12 - The Title"`) into its
/// episode number and display title.
fn split_streaming_title(raw : String) -> (UInt?, String) {
  let t = raw.trim().to_string()
  let rest = match t.strip_prefix("Episode ") {
    Some(r) => r.to_string()
    None => return (None, t)
  }
  let digits = StringBuilder::new()
  let tail = StringBuilder::new()
  let mut in_digits = true
  let mut count = 0
  for c in rest {
    if in_digits && c.is_ascii_digit() && count < 6 {
      digits.write_char(c)
      count = count + 1
    } else {
      in_digits = false
      tail.write_char(c)
    }
  }
  let number = match parse_u64_str(digits.to_string()) {
    Some(n) if n <= 100000UL => Some(n.to_uint())
    _ => None
  }
  let mut title = tail.to_string().trim().to_string()
  match title.strip_prefix("-") {
    Some(r) => title = r.to_string().trim().to_string()
    None => ()
  }
  (number, title)
}

///|
/// Brain-private `episodes:<anilist id>`: one `extra` work assertion per
/// `streamingEpisodes` entry (title + thumbnail), numbered by an
/// `anilist_episode` alias span. Velvet reads these for zero-TMDb episode
/// stills and titles; they are never imported as works.
fn parse_streaming_episodes(anilist_id : UInt64, data : Json) -> PageResult {
  let media = @common.get(data, "Media").unwrap_or(Json::null())
  let items : Array[Evidence] = []
  let mut idx = 0U
  for ep in @common.get_arr(media, "streamingEpisodes") {
    if items.length() >= max_streaming_episodes {
      break
    }
    idx = idx + 1U
    let raw_title = @common.get_str(ep, "title").unwrap_or("")
    let (parsed, title) = split_streaming_title(raw_title)
    let number = match parsed {
      Some(n) if n > 0U => n
      _ => idx
    }
    let display = if title.is_empty() {
      "Episode " + number.to_string()
    } else {
      title
    }
    let thumbnail = @common.get_str(ep, "thumbnail").filter(fn(u) {
      u.has_prefix("https://")
    })
    items.push(
      Work({
        ids: { ..no_ids(), anilist: Some(anilist_id) },
        kind: EXTRA,
        domain: ANIME,
        title: display,
        titles: [],
        year: None,
        runtime_mins: None,
        episode_count: None,
        status: None,
        season: None,
        season_year: None,
        next_airing_at: None,
        next_airing_episode: None,
        original_language: None,
        overview: None,
        genres: [],
        tags: [],
        rating: None,
        certification: None,
        poster_url: thumbnail,
        backdrop_url: None,
        clearlogo_url: None,
        trailer_youtube_key: None,
        aliases: [
          {
            namespace_: "anilist_episode",
            kind: "anime",
            id: anilist_id.to_string(),
            span: Some({
              season: None,
              ep_start: Some(number),
              ep_end: Some(number),
              work_ep_start: None,
            }),
            confidence: 1.0,
          },
        ],
        confidence: 1.0,
      }),
    )
  }
  { items, has_more: false, next_cursor: None, etag: None, not_modified: false }
}

///|
pub fn read_lens(lens : String, p : PageRequest) -> Result[PageResult, ProviderError] {
  let page_num = parse_page_cursor(p.cursor)
  // Studio catalog: `studio:<anilist studio id>` (main-studio works, most popular first).
  match lens.strip_prefix("studio:") {
    Some(rest) => {
      let sid = match parse_u64_str(rest.to_string()) {
        Some(v) => v
        None => return Err(NotFound)
      }
      let q = "query($p:Int,$id:Int){Studio(id:$id){name media(sort:[POPULARITY_DESC,ID],isMain:true,page:$p,perPage:24){pageInfo{hasNextPage}nodes{type isAdult " +
        work_fields +
        "}}}}"
      let vars = "{\"p\":" + page_num.to_string() + ",\"id\":" + sid.to_string() + "}"
      return match gql_post(q, vars, READ_LENS) {
        Ok(data) => Ok(parse_studio_works(sid, data, page_num))
        Err(e) => Err(e)
      }
    }
    None => ()
  }
  // "More like this": `recommendations:<anilist id>` (top 24 by rating).
  match lens.strip_prefix("recommendations:") {
    Some(rest) => {
      let id = match parse_u64_str(rest.to_string()) {
        Some(v) if v > 0UL => v
        _ => return Err(NotFound)
      }
      let q = "query($id:Int){Media(id:$id,type:ANIME){id recommendations(sort:[RATING_DESC,ID],perPage:24){nodes{rating mediaRecommendation{type isAdult " +
        work_fields +
        "}}}}}"
      let vars = "{\"id\":" + id.to_string() + "}"
      return match gql_post(q, vars, READ_LENS) {
        Ok(data) => Ok(parse_recommendations(id, data))
        Err(e) => Err(e)
      }
    }
    None => ()
  }
  // Brain-private streaming episodes: `episodes:<anilist id>`.
  match lens.strip_prefix("episodes:") {
    Some(rest) => {
      let id = match parse_u64_str(rest.to_string()) {
        Some(v) => v
        None => return Err(NotFound)
      }
      let q = "query($id:Int){Media(id:$id,type:ANIME){id streamingEpisodes{title thumbnail}}}"
      let vars = "{\"id\":" + id.to_string() + "}"
      return match gql_post(q, vars, READ_LENS) {
        Ok(data) => Ok(parse_streaming_episodes(id, data))
        Err(e) => Err(e)
      }
    }
    None => ()
  }
  // Brain-private batch hydration: `ids:<id1>:<id2>:...` (up to 5 AniList IDs).
  match lens.strip_prefix("ids:") {
    Some(rest) => {
      let id_parts : Array[String] = []
      for part in rest.to_string().split(":") {
        if id_parts.length() >= 5 {
          break
        }
        match parse_u64_str(part.to_string()) {
          Some(id) => id_parts.push(id.to_string())
          None => return Err(NotFound)
        }
      }
      if id_parts.is_empty() {
        return Err(NotFound)
      }
      let q = "query($ids:[Int]){Page(page:1,perPage:5){pageInfo{hasNextPage}media(id_in:$ids,type:ANIME,isAdult:false){" +
        work_fields +
        "}}}"
      let vars = "{\"ids\":[" + id_parts.join(",") + "]}"
      return match gql_post(q, vars, READ_LENS) {
        Ok(data) => Ok({ ..parse_page_works(data, 1), has_more: false, next_cursor: None })
        Err(e) => Err(e)
      }
    }
    None => ()
  }
  // Seasonal lens: `seasonal:<year>:<season>` (e.g. `seasonal:2026:fall`).
  match lens.strip_prefix("seasonal:") {
    Some(rest) => {
      let parts = rest.to_string().split(":").map(fn(s) { s.to_string() }).collect()
      if parts.length() != 2 {
        return Err(NotFound)
      }
      let year = match parse_u64_str(parts[0]) {
        Some(y) if y >= 1900UL && y <= 2100UL => y
        _ => return Err(NotFound)
      }
      let season = match parse_season_token(parts[1]) {
        Some(s) => s
        None => return Err(NotFound)
      }
      let q = "query($p:Int,$y:Int,$s:MediaSeason){Page(page:$p,perPage:24){pageInfo{hasNextPage}media(type:ANIME,isAdult:false,season:$s,seasonYear:$y,sort:[POPULARITY_DESC,ID]){" +
        work_fields +
        "}}}"
      let vars = "{\"p\":" +
        page_num.to_string() +
        ",\"y\":" +
        year.to_string() +
        ",\"s\":\"" +
        season +
        "\"}"
      return match gql_post(q, vars, READ_LENS) {
        Ok(data) => Ok(parse_page_works(data, page_num))
        Err(e) => Err(e)
      }
    }
    None => ()
  }
  match lens.strip_prefix("genre:") {
    Some(slug) => {
      let genre = match anilist_genre_name(slug.to_string()) {
        Some(g) => g
        None => return Err(NotFound)
      }
      let q = "query($p:Int,$g:String){Page(page:$p,perPage:24){pageInfo{hasNextPage}media(type:ANIME,isAdult:false,genre:$g,sort:[POPULARITY_DESC,ID]){" +
        work_fields +
        "}}}"
      let vars = "{\"p\":" + page_num.to_string() + ",\"g\":\"" + json_escape(genre) + "\"}"
      return match gql_post(q, vars, READ_LENS) {
        Ok(data) => Ok(parse_page_works(data, page_num))
        Err(e) => Err(e)
      }
    }
    None => ()
  }
  match lens.strip_prefix("tag:") {
    Some(slug) => {
      let tag = match anilist_tag_name(slug.to_string()) {
        Some(t) => t
        None => return Err(NotFound)
      }
      let q = "query($p:Int,$t:String){Page(page:$p,perPage:24){pageInfo{hasNextPage}media(type:ANIME,isAdult:false,tag:$t,minimumTagRank:60,sort:[POPULARITY_DESC,ID]){" +
        work_fields +
        "}}}"
      let vars = "{\"p\":" + page_num.to_string() + ",\"t\":\"" + json_escape(tag) + "\"}"
      return match gql_post(q, vars, READ_LENS) {
        Ok(data) => Ok(parse_page_works(data, page_num))
        Err(e) => Err(e)
      }
    }
    None => ()
  }
  let filter = match lens {
    "airing" => "status:RELEASING,sort:[POPULARITY_DESC,ID]"
    "trending" => "sort:[TRENDING_DESC,ID]"
    "popular" => "sort:[POPULARITY_DESC,ID]"
    "films" => "format:MOVIE,sort:[POPULARITY_DESC,ID]"
    "ova" => "format_in:[OVA,ONA,SPECIAL],sort:[POPULARITY_DESC,ID]"
    _ => return Err(NotFound)
  }
  let q = "query($p:Int){Page(page:$p,perPage:24){pageInfo{hasNextPage}media(type:ANIME,isAdult:false," +
    filter +
    "){" +
    work_fields +
    "}}}"
  let vars = "{\"p\":" + page_num.to_string() + "}"
  match gql_post(q, vars, READ_LENS) {
    Ok(data) => Ok(parse_page_works(data, page_num))
    Err(e) => Err(e)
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
  let (arg, val) = match ids.anilist {
    Some(id) if id > 0UL => ("id", id)
    _ =>
      match ids.mal {
        Some(id) if id > 0UL => ("idMal", id)
        _ => return Err(NotFound)
      }
  }
  let q = "query($id:Int){Media(" +
    arg +
    ":$id,type:ANIME){" +
    work_fields +
    " description(asHtml:false)}}"
  let vars = "{\"id\":" + val.to_string() + "}"
  match gql_post(q, vars, LOOKUP) {
    Ok(data) =>
      match @common.get(data, "Media") {
        Some(m) => {
          let items : Array[Evidence] = []
          push_work_with_studios(m, items)
          if items.is_empty() {
            Err(NotFound)
          } else {
            Ok({
              items,
              has_more: false,
              next_cursor: None,
              etag: None,
              not_modified: false,
            })
          }
        }
        None => Err(NotFound)
      }
    Err(e) => Err(e)
  }
}

///|
pub fn search(
  query : String,
  kind : @types.MediaKind?,
  p : PageRequest,
) -> Result[PageResult, ProviderError] {
  ignore(kind)
  let trimmed = query.trim().to_string()
  if trimmed.is_empty() {
    return Ok({
      items: [],
      has_more: false,
      next_cursor: None,
      etag: None,
      not_modified: false,
    })
  }
  let page_num = parse_page_cursor(p.cursor)
  let q = "query($p:Int,$q:String){Page(page:$p,perPage:16){pageInfo{hasNextPage}media(search:$q,type:ANIME,isAdult:false,sort:[SEARCH_MATCH,POPULARITY_DESC]){" +
    work_fields +
    "}}}"
  let vars = "{\"p\":" + page_num.to_string() + ",\"q\":\"" + json_escape(trimmed) + "\"}"
  match gql_post(q, vars, SEARCH) {
    Ok(data) => Ok(parse_page_works(data, page_num))
    Err(e) => Err(e)
  }
}

///|
fn work_ref(id : UInt64, mal : UInt64?, format : String?) -> WorkRef {
  {
    primary: {
      namespace_: "anilist",
      kind: "anime",
      id: id.to_string(),
      span: None,
      confidence: 1.0,
    },
    corroborating: { ..no_ids(), mal },
    kind: Some(map_entity_kind(format)),
  }
}

///|
fn map_relation_kind(raw : String?) -> RelationKind? {
  match raw {
    Some("SEQUEL") => Some(SEQUEL)
    Some("PREQUEL") => Some(PREQUEL)
    Some("SIDE_STORY") => Some(SIDE_STORY)
    Some("SPIN_OFF") => Some(SPIN_OFF)
    Some("ALTERNATIVE") => Some(ALTERNATIVE)
    Some("SUMMARY") => Some(SUMMARY)
    Some("COMPILATION") => Some(COMPILATION)
    _ => None
  }
}

///|
pub fn relations(
  ids : @types.ExternalIds,
  kind : @types.MediaKind?,
  p : PageRequest,
) -> Result[PageResult, ProviderError] {
  ignore(kind)
  ignore(p)
  let id = match ids.anilist {
    Some(v) if v > 0UL => v
    _ => return Err(NotFound)
  }
  let vars = "{\"id\":" + id.to_string() + "}"
  let data = match gql_post(relations_query(), vars, RELATIONS) {
    Ok(d) => d
    Err(e) => return Err(e)
  }
  let media = match @common.get(data, "Media") {
    Some(m) => m
    None => return Err(NotFound)
  }
  let out : Array[Evidence] = []
  push_relations(out, media, id, true)
  Ok({
    items: out,
    has_more: false,
    next_cursor: None,
    etag: None,
    not_modified: false,
  })
}

///|
/// Later seasons often hang off a special or an OVA (Hajime no Ippo: TV, TV
/// special, OVA, TV), so one query reads two hops. AniList leaves anything
/// nested deeper empty.
fn relations_query() -> String {
  let hop = " relations{edges{relationType node{id idMal type format title{english romaji}"
  let hops = 2
  "query($id:Int){Media(id:$id,type:ANIME){id idMal format" +
  hop.repeat(hops) +
  "}}}".repeat(hops) +
  "}}"
}

///|
/// `media`'s relations, then those of its prequels and sequels. Beyond the
/// title asked for, only the prequel/sequel chain matters.
fn push_relations(
  out : Array[Evidence],
  media : Json,
  id : UInt64,
  all_kinds : Bool,
) -> Unit {
  let edges = match @common.path(media, ["relations", "edges"]) {
    Some(v) => @common.as_arr(v)
    None => return
  }
  let subj = work_ref(
    id,
    @common.get_u64(media, "idMal").filter(fn(v) { v > 0UL }),
    @common.get_str(media, "format"),
  )
  for edge in edges {
    let rel_kind = match map_relation_kind(@common.get_str(edge, "relationType")) {
      Some(k) => k
      None => continue
    }
    let chain = match rel_kind {
      SEQUEL | PREQUEL => true
      _ => false
    }
    let node = match @common.get(edge, "node") {
      Some(n) => n
      None => continue
    }
    if @common.get_str(node, "type") != Some("ANIME") || !(chain || all_kinds) {
      continue
    }
    let tid = match @common.get_u64(node, "id") {
      Some(v) if v > 0UL => v
      _ => continue
    }
    let t_obj = @common.get(node, "title").unwrap_or(Json::null())
    let target_title = match @common.get_str(t_obj, "english") {
      Some(s) => Some(s)
      None => @common.get_str(t_obj, "romaji")
    }
    let target = work_ref(
      tid,
      @common.get_u64(node, "idMal").filter(fn(v) { v > 0UL }),
      @common.get_str(node, "format"),
    )
    out.push(Relation({ subject: subj, kind: rel_kind, target, target_title }))
    if chain {
      push_relations(out, node, tid, false)
    }
  }
}

///|
fn map_staff_role(raw : String) -> CreditRole? {
  let r = raw.to_lower()
  if r == "director" || r == "chief director" || r == "series director" {
    Some(DIRECTOR)
  } else if r == "music" || r == "composer" {
    Some(COMPOSER)
  } else if r == "series composition" || r == "script" || r == "original creator" {
    Some(WRITER)
  } else {
    None
  }
}

///|
/// `StudioSort` has no `IS_MAIN`: AniList answers the whole query with HTTP
/// 400. Main studios are put first by [studios_main_first] instead.
const CREDITS_QUERY = "query($id:Int){Media(id:$id,type:ANIME){id idMal format studios(sort:[FAVOURITES_DESC]){edges{isMain node{id name isAnimationStudio}}} staff(page:1,perPage:16,sort:[RELEVANCE]){edges{role node{id name{full}}}}}}"

///|
/// Studio edges with the main ones first, otherwise in AniList's order.
fn studios_main_first(media : Json) -> Array[Json] {
  let edges = match @common.path(media, ["studios", "edges"]) {
    Some(v) => @common.as_arr(v)
    None => []
  }
  let main = fn(edge) { @common.get_bool(edge, "isMain") == Some(true) }
  let out = edges.filter(main)
  out.append(edges.filter(fn(edge) { !main(edge) }))
  out
}

///|
pub fn credits(
  ids : @types.ExternalIds,
  kind : @types.MediaKind?,
  p : PageRequest,
) -> Result[PageResult, ProviderError] {
  ignore(kind)
  ignore(p)
  let id = match ids.anilist {
    Some(v) if v > 0UL => v
    _ => return Err(NotFound)
  }
  let vars = "{\"id\":" + id.to_string() + "}"
  let data = match gql_post(CREDITS_QUERY, vars, CREDITS) {
    Ok(d) => d
    Err(e) => return Err(e)
  }
  let media = match @common.get(data, "Media") {
    Some(m) => m
    None => return Err(NotFound)
  }
  let subj = work_ref(
    id,
    @common.get_u64(media, "idMal").filter(fn(v) { v > 0UL }),
    @common.get_str(media, "format"),
  )
  let out : Array[Evidence] = []
  let mut studio_ord = 1U
  for edge in studios_main_first(media) {
    let node = match @common.get(edge, "node") {
      Some(n) => n
      None => continue
    }
    if @common.get_bool(node, "isAnimationStudio") == Some(false) {
      continue
    }
    let sid = match @common.get_u64(node, "id") {
      Some(v) if v > 0UL => v
      _ => continue
    }
    let name = match @common.get_str(node, "name") {
      Some(n) => n
      None => continue
    }
    let is_main = @common.get_bool(edge, "isMain").unwrap_or(false)
    let ord = if is_main {
      0U
    } else {
      let cur = studio_ord
      studio_ord = studio_ord + 1U
      cur
    }
    out.push(
      Credit({
        subject: subj,
        role: STUDIO,
        entity_id: "anilist:studio:" + sid.to_string(),
        name,
        character: None,
        ordinal: Some(ord),
      }),
    )
  }
  let staff_edges = match @common.path(media, ["staff", "edges"]) {
    Some(v) => @common.as_arr(v)
    None => []
  }
  let mut staff_ord = 0U
  for edge in staff_edges {
    let role_str = match @common.get_str(edge, "role") {
      Some(r) => r
      None => continue
    }
    let role = match map_staff_role(role_str) {
      Some(r) => r
      None => continue
    }
    let node = match @common.get(edge, "node") {
      Some(n) => n
      None => continue
    }
    let pid = match @common.get_u64(node, "id") {
      Some(v) if v > 0UL => v
      _ => continue
    }
    let name = match @common.path(node, ["name", "full"]) {
      Some(v) =>
        match @common.as_str(v) {
          Some(n) => n
          None => continue
        }
      None => continue
    }
    out.push(
      Credit({
        subject: subj,
        role,
        entity_id: "anilist:staff:" + pid.to_string(),
        name,
        character: None,
        ordinal: Some(staff_ord),
      }),
    )
    staff_ord = staff_ord + 1U
  }
  Ok({
    items: out,
    has_more: false,
    next_cursor: None,
    etag: None,
    not_modified: false,
  })
}

///|
pub fn changes(since : UInt64, p : PageRequest) -> Result[PageResult, ProviderError] {
  ignore(since)
  ignore(p)
  Err(Unsupported)
}


///|
const MIN_POPULARITY = 500U

///|
fn eligible_rating(media : Json) -> Float? {
  if @common.get_str(media, "status") == Some("NOT_YET_RELEASED") ||
    @common.get_uint(media, "popularity").unwrap_or(0U) < MIN_POPULARITY {
    return None
  }
  match @common.get_num(media, "averageScore") {
    Some(score) if score > 0.0 && score <= 100.0 => Some(Float::from_double(score / 10.0))
    _ => None
  }
}

///|
test "AniList score requires a released title and slate of viewers" {
  let media = fn(popularity, status) {
    @common.parse_json("{\"status\":\"\{status}\",\"popularity\":\{popularity},\"averageScore\":86}").unwrap()
  }
  assert_eq(eligible_rating(media(499, "FINISHED")), None)
  assert_eq(eligible_rating(media(500, "RELEASING")), Some(8.6F))
  assert_eq(eligible_rating(media(2000, "NOT_YET_RELEASED")), None)
}

///|
test "recommendations keep rated anime in order and drop adult, manga and the origin" {
  let data = @common.parse_json(
    "{\"Media\":{\"id\":1,\"recommendations\":{\"nodes\":[" +
    "{\"rating\":120,\"mediaRecommendation\":{\"id\":20,\"type\":\"ANIME\",\"isAdult\":false,\"format\":\"TV\",\"title\":{\"romaji\":\"Second\"}}}," +
    "{\"rating\":0,\"mediaRecommendation\":{\"id\":21,\"type\":\"ANIME\",\"isAdult\":false,\"format\":\"TV\",\"title\":{\"romaji\":\"Unrated\"}}}," +
    "{\"rating\":-3,\"mediaRecommendation\":{\"id\":22,\"type\":\"ANIME\",\"isAdult\":false,\"format\":\"TV\",\"title\":{\"romaji\":\"Downvoted\"}}}," +
    "{\"rating\":90,\"mediaRecommendation\":{\"id\":23,\"type\":\"ANIME\",\"isAdult\":true,\"format\":\"TV\",\"title\":{\"romaji\":\"Adult\"}}}," +
    "{\"rating\":80,\"mediaRecommendation\":{\"id\":24,\"type\":\"MANGA\",\"isAdult\":false,\"format\":\"MANGA\",\"title\":{\"romaji\":\"Manga\"}}}," +
    "{\"rating\":70,\"mediaRecommendation\":null}," +
    "{\"rating\":60,\"mediaRecommendation\":{\"id\":1,\"type\":\"ANIME\",\"isAdult\":false,\"format\":\"TV\",\"title\":{\"romaji\":\"Origin\"}}}," +
    "{\"rating\":50,\"mediaRecommendation\":{\"id\":25,\"type\":\"ANIME\",\"isAdult\":false,\"format\":\"MOVIE\",\"title\":{\"romaji\":\"Third\"}}}" +
    "]}}}",
  ).unwrap()
  let page = parse_recommendations(1UL, data)
  let ids : Array[UInt64] = []
  for e in page.items {
    match e {
      Work(w) => ids.push(w.ids.anilist.unwrap_or(0UL))
      _ => ()
    }
  }
  assert_eq(ids, [20UL, 25UL])
  assert_eq(page.has_more, false)
}

///|
test "credits never sort studios by a value AniList does not have" {
  assert_eq(CREDITS_QUERY.contains("IS_MAIN"), false)
  assert_eq(CREDITS_QUERY.contains("studios(sort:[FAVOURITES_DESC])"), true)
  let media = @common.parse_json(
    "{\"studios\":{\"edges\":[{\"isMain\":false,\"node\":{\"id\":1}},{\"isMain\":true,\"node\":{\"id\":2}},{\"node\":{\"id\":3}}]}}",
  ).unwrap()
  let ids = studios_main_first(media).map(fn(edge) {
    @common.get_u64(@common.get(edge, "node").unwrap(), "id").unwrap()
  })
  assert_eq(ids, [2UL, 1UL, 3UL])
}

///|
test "relations follow prequels and sequels through specials, and only those" {
  let node = fn(id, format, rels) {
    "{\"id\":\{id},\"type\":\"ANIME\",\"format\":\"\{format}\",\"relations\":{\"edges\":[\{rels}]}}"
  }
  let edge = fn(kind, node) { "{\"relationType\":\"\{kind}\",\"node\":\{node}}" }
  let side = edge("SIDE_STORY", node(9, "OVA", edge("SEQUEL", node(10, "OVA", ""))))
  let special = node(264, "SPECIAL", edge("SEQUEL", node(265, "OVA", "")) + "," + side)
  let media = @common.parse_json(
    node(263, "TV", edge("SEQUEL", special) + "," + side),
  ).unwrap()
  let query = relations_query()
  assert_eq(query.split("{").count(), query.split("}").count())
  let out : Array[Evidence] = []
  push_relations(out, media, 263UL, true)
  let pairs : Array[String] = []
  for e in out {
    match e {
      Relation(r) => pairs.push(r.subject.primary.id + ">" + r.target.primary.id)
      _ => ()
    }
  }
  assert_eq(pairs, ["263>264", "264>265", "263>9"])
}
