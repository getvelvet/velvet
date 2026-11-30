// Trakt public catalog plugin (trending / popular movies, shows, anime).
// Requests name the "trakt" auth slot; the host injects `trakt-api-key` and
// `trakt-api-version: 2` for api.trakt.tv only.

///|
let api = "https://api.trakt.tv"

///|
pub fn meta() -> @types.PluginMeta {
  {
    id: "trakt",
    name: "Trakt",
    version: "0.1.0",
    roles: ["catalog"],
    allowed_hosts: ["api.trakt.tv"],
  }
}

///|
fn trakt_get(path : String) -> Result[Json, String] {
  match
    @common.get_json(api + path, slot=Some("trakt"), headers=[
      ("content-type", "application/json"),
    ]) {
    Ok(j) => Ok(j)
    Err(e) => Err("trakt: " + e)
  }
}

///|
fn first_image(j : Json, key : String) -> String? {
  match @common.path(j, ["images", key]) {
    Some(Array([first, ..])) =>
      match @common.as_str(first) {
        Some(u) =>
          if u.has_prefix("http") {
            Some(u)
          } else {
            Some("https://" + u)
          }
        None => None
      }
    _ => None
  }
}

///|
/// Android's BitmapFactory cannot decode SVG.
fn is_svg(u : String) -> Bool {
  u.to_lower().has_suffix(".svg")
}

///|
fn parse_media(m : Json, is_movie : Bool, force_anime : Bool) -> @types.CatalogItem? {
  let title = match @common.get_str(m, "title") {
    Some(t) => t
    None => return None
  }
  let ids = @common.get(m, "ids").unwrap_or(Json::null())
  let genres = @common.get_arr(m, "genres").filter_map(@common.as_str)
  let anime = force_anime || genres.contains("anime")
  let kind : @types.MediaKind = if is_movie {
    if anime {
      ANIME
    } else {
      MOVIE
    }
  } else if anime {
    ANIME
  } else {
    SERIES
  }
  let original_language = match @common.get_str(m, "language") {
    Some(lang) if !lang.is_empty() => Some(lang)
    _ => if anime { Some("ja") } else { None }
  }
  Some({
    ids: {
      tmdb: @common.get_u64(ids, "tmdb"),
      imdb: @common.get_str(ids, "imdb"),
      trakt: @common.get_u64(ids, "trakt"),
    },
    kind,
    title,
    year: @common.get_uint(m, "year"),
    overview: @common.get_str(m, "overview").unwrap_or(""),
    rating: @common.num_to_float(@common.get_num(m, "rating")),
    runtime_mins: @common.get_uint(m, "runtime"),
    certification: @common.get_str(m, "certification"),
    genres: genres.map(@common.title_case),
    poster_url: first_image(m, "poster"),
    backdrop_url: first_image(m, "fanart"),
    // `images.logo` is the title wordmark (`clearart` is character art).
    clearlogo_url: match first_image(m, "logo") {
      Some(u) => if is_svg(u) { None } else { Some(u) }
      None => None
    },
    trailer_youtube_key: @common.youtube_key(@common.get_str(m, "trailer")),
    original_language,
  })
}

///|
/// Trending/search entries wrap the media (`{watchers, movie}`); popular
/// entries are the media object itself.
fn parse_entry(e : Json, is_movie : Bool, force_anime : Bool) -> @types.CatalogItem? {
  match @common.get(e, "movie") {
    Some(m) => parse_media(m, true, force_anime)
    None =>
      match @common.get(e, "show") {
        Some(s) => parse_media(s, false, force_anime)
        None => parse_media(e, is_movie, force_anime)
      }
  }
}

///|
pub fn fetch_feed(
  feed : String,
  page : UInt,
) -> Result[Array[@types.CatalogItem], String] {
  let p = if page == 0U { 1U } else { page }
  let q = "page=\{p}&limit=20&extended=full,images"
  let (path, is_movie, anime) = match feed {
    "trending_movies" => ("/movies/trending?\{q}", true, false)
    "popular_movies" => ("/movies/popular?\{q}", true, false)
    "boxoffice_movies" => ("/movies/boxoffice?extended=full,images", true, false)
    "anticipated_movies" => ("/movies/anticipated?\{q}", true, false)
    "trending_tv" => ("/shows/trending?\{q}", false, false)
    "popular_tv" => ("/shows/popular?\{q}", false, false)
    "anticipated_tv" => ("/shows/anticipated?\{q}", false, false)
    "trending_anime" => ("/shows/trending?genres=anime&\{q}", false, true)
    "popular_anime" => ("/shows/popular?genres=anime&\{q}", false, true)
    _ => return Err("trakt: unknown feed '\{feed}'")
  }
  match trakt_get(path) {
    Ok(body) => Ok(@common.as_arr(body).filter_map(fn(e) { parse_entry(e, is_movie, anime) }))
    Err(e) => Err(e)
  }
}

///|
pub fn search(
  query : String,
  kind : @types.MediaKind?,
) -> Result[Array[@types.CatalogItem], String] {
  let types = match kind {
    Some(MOVIE) => "movie"
    Some(_) => "show"
    None => "movie,show"
  }
  let path = "/search/\{types}?query=\{@common.url_encode(query)}&extended=full,images&limit=20"
  match trakt_get(path) {
    Ok(body) => {
      let items = @common.as_arr(body).filter_map(fn(e) { parse_entry(e, false, false) })
      match kind {
        Some(ANIME) =>
          Ok(
            items.filter(fn(it) {
              match it.kind {
                ANIME => true
                _ => false
              }
            }),
          )
        _ => Ok(items)
      }
    }
    Err(e) => Err(e)
  }
}
