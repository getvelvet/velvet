// TMDb catalog + metadata plugin.
//
// Feeds: trending_movies, popular_movies, trending_tv, popular_tv,
//        trending_anime (currently airing JP animation by popularity),
//        popular_anime (all-time by vote count), details:<movie|tv>:<tmdb-id>,
//        genre:<movie|tv|anime>:<genre-id>,
//        studio:movie:<company-id>[|<company-id>...] (Movies -> Studios) and
//        network:tv:<network-id>[|<network-id>...] (Series -> Networks), where
//        `|` is TMDb's OR (sent as %7C) and ids are validated digits (max 4).
// The first `enrich_top` items of every feed (the hero candidates) are
// enriched with runtime, certification, IMDb id, clearlogo and trailer key.
// The API key is never visible here: requests name the "tmdb" auth slot and
// the Velvet host injects the key for api.themoviedb.org only.

///|
let api = "https://api.themoviedb.org/3"

///|
let img = "https://image.tmdb.org/t/p"

///|
let enrich_top = 3

///|
pub fn meta() -> @types.PluginMeta {
  {
    id: "tmdb",
    name: "TMDb",
    // 0.2.0: studio:/network: shelf feeds (the Brain advertises them only from 0.2.0).
    version: "0.2.0",
    roles: ["catalog", "metadata"],
    allowed_hosts: ["api.themoviedb.org"],
  }
}

///|
const MIN_VOTE_COUNT = 50U

///|
// The guest has no clock. The HTTP Date header gives a conservative UTC
// cutoff for release dates (also when the upstream serves a cached reply).
fn response_date(header : String) -> String? {
  let fields = header.split(" ").map(fn(field) { field.to_owned() }).collect()
  if fields.length() != 6 || fields[1].length() != 2 || fields[3].length() != 4 {
    return None
  }
  let month = match fields[2] {
    "Jan" => "01"
    "Feb" => "02"
    "Mar" => "03"
    "Apr" => "04"
    "May" => "05"
    "Jun" => "06"
    "Jul" => "07"
    "Aug" => "08"
    "Sep" => "09"
    "Oct" => "10"
    "Nov" => "11"
    "Dec" => "12"
    _ => return None
  }
  Some(fields[3] + "-" + month + "-" + fields[1])
}

///|
fn tmdb_get(path : String) -> Result[(Json, String?), String] {
  let sep = if path.contains("?") { "&" } else { "?" }
  match @common.request("GET", api + path + sep + "language=en-US", slot=Some("tmdb")) {
    Ok(resp) if resp.status >= 200U && resp.status < 300U => {
      let mut today = None
      for header in resp.headers {
        if header.name.to_lower() == "date" {
          today = response_date(header.value)
        }
      }
      @common.parse_json(@common.body_text(resp)).map(fn(body) { (body, today) })
    }
    Ok(resp) => Err("tmdb: HTTP \{resp.status}")
    Err(e) => Err("tmdb: " + e)
  }
}

///|
fn genre_name(id : Int) -> String? {
  let name = match id {
    28 => "Action"
    12 => "Adventure"
    16 => "Animation"
    35 => "Comedy"
    80 => "Crime"
    99 => "Documentary"
    18 => "Drama"
    10751 => "Family"
    14 => "Fantasy"
    36 => "History"
    27 => "Horror"
    10402 => "Music"
    9648 => "Mystery"
    10749 => "Romance"
    878 => "Science Fiction"
    10770 => "TV Movie"
    53 => "Thriller"
    10752 => "War"
    37 => "Western"
    10759 => "Action & Adventure"
    10762 => "Kids"
    10763 => "News"
    10764 => "Reality"
    10765 => "Sci-Fi & Fantasy"
    10766 => "Soap"
    10767 => "Talk"
    10768 => "War & Politics"
    _ => ""
  }
  if name.is_empty() {
    None
  } else {
    Some(name)
  }
}

///|
fn image(size : String, p : String?) -> String? {
  match p {
    Some(path) => Some(img + "/" + size + path)
    None => None
  }
}

///|
fn is_anime(j : Json) -> Bool {
  let animated = @common.get_arr(j, "genre_ids").iter().any(fn(g) {
    @common.as_num(g) == Some(16.0)
  }) ||
    @common.get_arr(j, "genres").iter().any(fn(g) {
      @common.get_num(g, "id") == Some(16.0)
    })
  animated && @common.get_str(j, "original_language") == Some("ja")
}

///|
fn eligible_rating(item : Json, release : String?, today : String?) -> Float? {
  match @common.get_str(item, "status") {
    Some("Rumored" | "Planned" | "In Production" | "Post Production" | "Pilot") => return None
    _ => ()
  }
  match (release, today) {
    (Some(date), Some(now)) if date.length() == 10 && date <= now => ()
    _ => return None
  }
  if @common.get_uint(item, "vote_count").unwrap_or(0U) < MIN_VOTE_COUNT {
    return None
  }
  @common.num_to_float(@common.get_num(item, "vote_average").filter(fn(score) { score > 0.0 && score <= 10.0 }))
}

///|
/// `media` is "movie" or "tv".
fn parse_item(j : Json, media : String, force_anime : Bool, today : String?) -> @types.CatalogItem? {
  let id = match @common.get_u64(j, "id") {
    Some(id) => id
    None => return None
  }
  let title = match
    @common.get_str(j, if media == "movie" { "title" } else { "name" }) {
    Some(t) => t
    None => return None
  }
  let kind : @types.MediaKind = if media == "movie" {
    MOVIE
  } else if force_anime || is_anime(j) {
    ANIME
  } else {
    SERIES
  }
  let date = @common.get_str(
    j,
    if media == "movie" { "release_date" } else { "first_air_date" },
  )
  let genres : Array[String] = []
  for g in @common.get_arr(j, "genre_ids") {
    match @common.as_num(g) {
      Some(n) =>
        match genre_name(n.to_int()) {
          Some(name) => genres.push(name)
          None => ()
        }
      None => ()
    }
  }
  for g in @common.get_arr(j, "genres") {
    match @common.get_str(g, "name") {
      Some(name) => genres.push(name)
      None => ()
    }
  }
  if (force_anime || is_anime(j)) && !genres.contains("Anime") {
    genres.push("Anime")
  }
  let original_language = match @common.get_str(j, "original_language") {
    Some(lang) if !lang.is_empty() => Some(lang)
    _ => if force_anime { Some("ja") } else { None }
  }
  Some({
    ids: { tmdb: Some(id), imdb: @common.get_str(j, "imdb_id"), trakt: None },
    kind,
    title,
    year: @common.year_of(date),
    overview: @common.get_str(j, "overview").unwrap_or(""),
    rating: eligible_rating(j, date, today),
    runtime_mins: None,
    certification: None,
    genres,
    poster_url: image("w500", @common.get_str(j, "poster_path")),
    backdrop_url: image("w1280", @common.get_str(j, "backdrop_path")),
    clearlogo_url: None,
    trailer_youtube_key: None,
    original_language,
  })
}

///|
fn pick_trailer(details : Json) -> String? {
  let videos = match @common.path(details, ["videos", "results"]) {
    Some(v) => @common.as_arr(v)
    None => []
  }
  let mut fallback : String? = None
  for want in ["Trailer", "Teaser"] {
    for v in videos {
      if @common.get_str(v, "site") != Some("YouTube") ||
        @common.get_str(v, "type") != Some(want) {
        continue
      }
      let key = @common.get_str(v, "key")
      if @common.get_bool(v, "official") == Some(true) {
        return key
      }
      if fallback is None {
        fallback = key
      }
    }
    if fallback is Some(_) {
      return fallback
    }
  }
  fallback
}

///|
fn pick_logo(details : Json) -> String? {
  let logos = match @common.path(details, ["images", "logos"]) {
    Some(v) => @common.as_arr(v)
    None => []
  }
  let mut any : String? = None
  for l in logos {
    let fp = @common.get_str(l, "file_path")
    // Android's BitmapFactory cannot decode SVG: PNG/WebP logos only.
    match fp {
      Some(path) if path.to_lower().has_suffix(".svg") => continue
      None => continue
      _ => ()
    }
    if @common.get_str(l, "iso_639_1") == Some("en") {
      return image("w500", fp)
    }
    if any is None {
      any = image("w500", fp)
    }
  }
  any
}

///|
fn pick_certification(details : Json, media : String) -> String? {
  if media == "movie" {
    let results = match @common.path(details, ["release_dates", "results"]) {
      Some(v) => @common.as_arr(v)
      None => []
    }
    for r in results {
      if @common.get_str(r, "iso_3166_1") == Some("US") {
        for d in @common.get_arr(r, "release_dates") {
          match @common.get_str(d, "certification") {
            Some(c) => return Some(c)
            None => ()
          }
        }
      }
    }
    None
  } else {
    let results = match @common.path(details, ["content_ratings", "results"]) {
      Some(v) => @common.as_arr(v)
      None => []
    }
    for r in results {
      if @common.get_str(r, "iso_3166_1") == Some("US") {
        return @common.get_str(r, "rating")
      }
    }
    None
  }
}

///|
fn fetch_details(
  media : String,
  id : UInt64,
  force_anime : Bool,
) -> Result[@types.CatalogItem, String] {
  let extra = if media == "movie" {
    "videos,images,release_dates"
  } else {
    "videos,images,content_ratings,external_ids"
  }
  let (details, today) = match
    tmdb_get(
      "/\{media}/\{id}?append_to_response=\{extra}&include_image_language=en,null",
    ) {
    Ok(d) => d
    Err(e) => return Err(e)
  }
  let base = match parse_item(details, media, force_anime, today) {
    Some(b) => b
    None => return Err("tmdb: malformed details for \{media}/\{id}")
  }
  let runtime = match @common.get_uint(details, "runtime") {
    Some(r) => Some(r)
    None =>
      match @common.get_arr(details, "episode_run_time") {
        [first, ..] => @common.as_num(first).map(fn(n) { n.to_uint() })
        _ => None
      }
  }
  let imdb = match base.ids.imdb {
    Some(i) => Some(i)
    None =>
      match @common.path(details, ["external_ids", "imdb_id"]) {
        Some(v) => @common.as_str(v)
        None => None
      }
  }
  Ok({
    ..base,
    ids: { ..base.ids, imdb, },
    runtime_mins: runtime,
    certification: pick_certification(details, media),
    clearlogo_url: pick_logo(details),
    trailer_youtube_key: pick_trailer(details),
  })
}

///|
/// Most ids one studio / network shelf may OR together (BBC One|Two|Three|Four).
let max_union_ids = 4

///|
/// True for a non-empty run of ASCII digits with no leading zero (a TMDb id).
fn is_tmdb_id(s : String) -> Bool {
  if s.is_empty() || s.length() > 9 {
    return false
  }
  for i = 0; i < s.length(); i = i + 1 {
    let c = s[i]
    if c < '0' || c > '9' {
      return false
    }
  }
  s[0] != '0'
}

///|
/// `41077` / `127929|43` -> the TMDb OR-union `41077` / `127929%7C43`. Anything
/// else (empty ids, a stray `&`, leading zeros, more than `max_union_ids`) is
/// refused so a feed key can never smuggle extra query parameters to TMDb.
fn id_union(raw : String) -> String? {
  let parts : Array[String] = raw.split("|").map(fn(s) { s.to_string() }).collect()
  if parts.length() == 0 || parts.length() > max_union_ids {
    return None
  }
  for part in parts {
    if !is_tmdb_id(part) {
      return None
    }
  }
  Some(parts.join("%7C"))
}

///|
/// Studio shelves read like a cinema shelf: features only (>= 60 min, no TV
/// movies), a vote floor that hides unreleased placeholders, newest-popular first.
fn studio_path(union : String, p : UInt) -> String {
  "/discover/movie?with_companies=\{union}&without_genres=10770&with_runtime.gte=60&vote_count.gte=100&sort_by=popularity.desc&include_adult=false&page=\{p}"
}

///|
/// Network shelves keep scripted, animated and documentary series: Kids, News,
/// Reality, Soap and Talk are excluded. The Brain drops Japanese anime from the
/// final page (so `has_more` still sees TMDb's full page); TMDb's "anime"
/// keyword is not used because it also tags English-language series Velvet
/// files under Series (Cyberpunk: Edgerunners, Blood of Zeus, Lazarus).
fn network_path(union : String, p : UInt) -> String {
  "/discover/tv?with_networks=\{union}&without_genres=10762%7C10763%7C10764%7C10766%7C10767&vote_count.gte=100&sort_by=popularity.desc&include_adult=false&page=\{p}"
}

///|
fn feed_path(feed : String, page : UInt) -> (String, String, Bool)? {
  let p = if page == 0U { 1U } else { page }
  match feed.strip_prefix("studio:movie:") {
    Some(ids) =>
      return match id_union(ids.to_string()) {
        Some(union) => Some((studio_path(union, p), "movie", false))
        None => None
      }
    None => ()
  }
  match feed.strip_prefix("network:tv:") {
    Some(ids) =>
      return match id_union(ids.to_string()) {
        Some(union) => Some((network_path(union, p), "tv", false))
        None => None
      }
    None => ()
  }
  match feed.strip_prefix("genre:movie:") {
    Some(gid) if is_tmdb_id(gid.to_string()) =>
      return Some(
        (
          "/discover/movie?with_genres=\{gid}&sort_by=popularity.desc&vote_count.gte=25&page=\{p}",
          "movie", false,
        ),
      )
    _ => ()
  }
  match feed.strip_prefix("genre:tv:") {
    Some(gid) if is_tmdb_id(gid.to_string()) =>
      return Some(
        (
          "/discover/tv?with_genres=\{gid}&sort_by=popularity.desc&vote_count.gte=25&page=\{p}",
          "tv", false,
        ),
      )
    _ => ()
  }
  match feed.strip_prefix("genre:anime:") {
    Some(gid) if is_tmdb_id(gid.to_string()) =>
      return Some(
        (
          "/discover/tv?with_genres=16,\{gid}&with_original_language=ja&sort_by=popularity.desc&page=\{p}",
          "tv", true,
        ),
      )
    _ => ()
  }
  match feed {
    "trending_movies" => Some(("/trending/movie/week?page=\{p}", "movie", false))
    "popular_movies" => Some(("/movie/popular?page=\{p}", "movie", false))
    "top_rated_movies" => Some(("/movie/top_rated?page=\{p}", "movie", false))
    "now_playing_movies" => Some(("/movie/now_playing?page=\{p}", "movie", false))
    "blockbusters" =>
      Some(
        (
          "/discover/movie?sort_by=revenue.desc&vote_count.gte=500&page=\{p}",
          "movie", false,
        ),
      )
    "hidden_gems" =>
      Some(
        (
          "/discover/movie?sort_by=vote_average.desc&vote_count.gte=250&vote_count.lte=2500&page=\{p}",
          "movie", false,
        ),
      )
    "trending_tv" => Some(("/trending/tv/week?page=\{p}", "tv", false))
    "popular_tv" => Some(("/tv/popular?page=\{p}", "tv", false))
    "top_rated_tv" => Some(("/tv/top_rated?page=\{p}", "tv", false))
    "on_the_air_tv" => Some(("/tv/on_the_air?page=\{p}", "tv", false))
    "trending_anime" =>
      Some(
        (
          "/discover/tv?with_genres=16&with_original_language=ja&with_status=0%7C2&sort_by=popularity.desc&page=\{p}",
          "tv", true,
        ),
      )
    "popular_anime" =>
      Some(
        (
          "/discover/tv?with_genres=16&with_original_language=ja&sort_by=vote_count.desc&page=\{p}",
          "tv", true,
        ),
      )
    _ => None
  }
}

///|
pub fn fetch_feed(
  feed : String,
  page : UInt,
) -> Result[Array[@types.CatalogItem], String] {
  // details:<movie|tv>:<id> -> single fully enriched item.
  match feed.strip_prefix("details:") {
    Some(rest) => {
      let parts = rest.split(":").map(fn(s) { s.to_string() }).collect()
      if parts.length() != 2 {
        return Err("tmdb: expected details:<movie|tv>:<id>")
      }
      let media = if parts[0] == "movie" { "movie" } else { "tv" }
      let id = match @common.parse_u64(parts[1]) {
        Some(id) => id
        None => return Err("tmdb: invalid id \{parts[1]}")
      }
      return match fetch_details(media, id, parts[0] == "anime") {
        Ok(item) => Ok([item])
        Err(e) => Err(e)
      }
    }
    None => ()
  }
  let (path, media, anime) = match feed_path(feed, page) {
    Some(t) => t
    None => return Err("tmdb: unknown feed '\{feed}'")
  }
  let (body, today) = match tmdb_get(path) {
    Ok(b) => b
    Err(e) => return Err(e)
  }
  let results = match @common.get(body, "results") {
    Some(Json::Array(arr)) => arr
    _ => return Err("tmdb: response missing results array")
  }
  let items : Array[@types.CatalogItem] = []
  for r in results {
    match parse_item(r, media, anime, today) {
      Some(it) => items.push(it)
      None => ()
    }
  }
  // Enrich hero candidates; enrichment failures keep the basic item.
  for i = 0; i < items.length() && i < enrich_top; i = i + 1 {
    match items[i].ids.tmdb {
      Some(id) =>
        match fetch_details(media, id, anime) {
          Ok(rich) => items[i] = rich
          Err(_) => ()
        }
      None => ()
    }
  }
  Ok(items)
}

///|
pub fn search(
  query : String,
  kind : @types.MediaKind?,
) -> Result[Array[@types.CatalogItem], String] {
  let q = @common.url_encode(query)
  let path = match kind {
    Some(MOVIE) => "/search/movie?query=\{q}&include_adult=false"
    Some(_) => "/search/tv?query=\{q}&include_adult=false"
    None => "/search/multi?query=\{q}&include_adult=false"
  }
  let (body, today) = match tmdb_get(path) {
    Ok(b) => b
    Err(e) => return Err(e)
  }
  let items : Array[@types.CatalogItem] = []
  for r in @common.get_arr(body, "results") {
    let media = match kind {
      Some(MOVIE) => "movie"
      Some(_) => "tv"
      None => @common.get_str(r, "media_type").unwrap_or("")
    }
    if media != "movie" && media != "tv" {
      continue
    }
    match parse_item(r, media, false, today) {
      Some(it) =>
        match kind {
          Some(ANIME) =>
            match it.kind {
              ANIME => items.push(it)
              _ => ()
            }
          _ => items.push(it)
        }
      None => ()
    }
  }
  Ok(items)
}


///|
test "TMDb score requires a released title and fifty votes" {
  let today = response_date("Tue, 01 Dec 2026 02:30:00 GMT")
  assert_eq(today, Some("2026-12-01"))
  let item = fn(votes) { @common.parse_json("{\"vote_count\":\{votes},\"vote_average\":8.6}").unwrap() }
  assert_true(eligible_rating(item(49), Some("2026-12-01"), today) is None)
  assert_true(eligible_rating(item(50), Some("2026-12-01"), today) is Some(_))
  assert_true(eligible_rating(item(500), Some("2026-12-02"), today) is None)
  assert_true(eligible_rating(item(500), None, today) is None)
}
