use std::path::Path;
use std::sync::{Arc, LazyLock};

use regex::Regex;
use velvet_db::local::{LocalFile, LocalNfo, LocalUnit, VIDEO_KIND, push_label};
use velvet_db::{EpisodeHint, IdentityMatch, IdentityQuery};
use velvet_proto::MediaKind;

use super::{LocalLibraryKind, fs_safe, nfo};

static TMDB: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:\{tmdb-(\d+)\}|\[tmdbid-(\d+)\])").unwrap());
static IMDB: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:\{imdb-(tt\d+)\}|\[imdbid-(tt\d+)\])").unwrap());
/// `S01E02`, and the year seasons of archive shows (`S1930E01`).
static EPISODES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[^\p{L}\p{N}])S((?:19|20)\d{2}|\d{1,3})((?:E\d{1,4})+)(?:$|[^\p{L}\p{N}])",
    )
    .unwrap()
});
static SEASON: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^season[ ._-]*((?:19|20)\d{2}|\d{1,3})$").unwrap());
static SHORT_SEASON: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^s(\d{1,2})$").unwrap());
static SEASON_EPISODE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:E(?:p(?:isode)?)?[ ._-]*)?(\d{1,4})(?:[ ._\[\(-]|$)").unwrap()
});
/// Explicit episode marker inside a season folder (`Show.E01.1080p`,
/// `Show - Ep02`, `Show.Episode.03`, `Show.E01E02`, `Show.E01-E02`, `E01`).
/// Bare `E` requires digits immediately after so titles like `WALL-E 2` or
/// `Dolby E 5.1` cannot false-match; `Ep`/`Episode` allow separators.
static SEASON_E_MARKER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[ ._(\[-])(?:E(\d{1,4}(?:-?[Ee]\d{1,4})*)|Ep(?:isode)?[ ._-]*(\d{1,4}))(?:v\d+)?")
        .unwrap()
});
/// ` - 01`, `.-.01`, `_-_01v2`: a dash set off by separators, then a bare number.
/// [`absolute`] checks what follows, so a rejected candidate never consumes the
/// separators of the next one.
static ABSOLUTE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[ ._]+-[ ._]+(\d{1,4})(?:v\d+)?").unwrap());
/// Maximal digit runs; [`year`] keeps the four-digit ones bounded by separators.
static DIGITS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+").unwrap());
static TECH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[ ._\[(](?:\d{3,4}p|web[ ._-]?(?:dl|rip)|blu[ ._-]?ray|bdrip|remux|hdtv|x26[45]|hevc|av1|hdr10|dv)\b").unwrap()
});
static GROUP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\[[^\]]+\]\s*").unwrap());

pub struct Parsed {
    pub kind: MediaKind,
    pub title: String,
    pub year: Option<i64>,
    pub tmdb: Option<i64>,
    pub imdb: Option<String>,
    pub tvdb: Option<i64>,
    pub certification: Option<String>,
    pub units: Vec<LocalUnit>,
    pub nfo: LocalNfo,
    /// Out of a `videos` library: its own title, whatever it is called.
    pub video: bool,
}

impl Parsed {
    /// The `media_kind` of its inventory row.
    pub fn stored_kind(&self) -> &'static str {
        if self.video {
            VIDEO_KIND
        } else {
            self.kind.as_str()
        }
    }
}

fn field(raw: &str, re: &Regex) -> Option<String> {
    re.captures(raw)?
        .iter()
        .skip(1)
        .flatten()
        .next()
        .map(|m| m.as_str().to_ascii_lowercase())
}

fn positive(raw: &str) -> Option<i64> {
    raw.parse().ok().filter(|n| *n > 0)
}

fn year_shaped(digits: &str) -> bool {
    digits.len() == 4 && ["18", "19", "20"].iter().any(|p| digits.starts_with(p))
}

fn is_episode_boundary(ch: char) -> bool {
    matches!(ch, ' ' | '.' | '_' | '-' | '[' | '(' | ')' | ']')
}

/// Explicit episode marker inside a season folder (`Show.E01.1080p`,
/// `Show - Ep02`, `Show.Episode.03`, `Show.E01E02`), returning
/// `(byte offset of the match start, episodes)`.
/// Rejects year-shaped numbers (`E2020`) and unbounded tokens (`E1080p`, `E01x264`).
fn season_e_marker(raw: &str) -> Option<(usize, Vec<i64>)> {
    SEASON_E_MARKER.captures_iter(raw).find_map(|c| {
        let whole = c.get(0)?;
        let bounded = raw[whole.end()..]
            .chars()
            .next()
            .is_none_or(is_episode_boundary);
        if !bounded {
            return None;
        }
        let eps: Vec<i64> = if let Some(m) = c.get(1) {
            m.as_str()
                .split(['E', 'e', '-'])
                .filter(|part| !part.is_empty() && !year_shaped(part))
                .filter_map(positive)
                .collect()
        } else if let Some(m) = c.get(2) {
            (!year_shaped(m.as_str()))
                .then(|| positive(m.as_str()))
                .flatten()
                .into_iter()
                .collect()
        } else {
            Vec::new()
        };
        (!eps.is_empty()).then_some((whole.start(), eps))
    })
}

fn season_leading_episode(raw: &str, allow_bare_with_year: bool) -> Option<i64> {
    let caps = SEASON_EPISODE.captures(raw)?;
    let digits = caps.get(1)?.as_str();
    if year_shaped(digits) {
        return None;
    }
    // Inside a bare `S1` folder in a `Mixed` library, a leading number on a
    // filename that also has a movie release year (`12 Angry Men (1957)`,
    // `300 (2006)`) is a movie title, not an episode number.
    let has_explicit_prefix = caps.get(0)?.as_str().starts_with(['E', 'e']);
    if !has_explicit_prefix && !allow_bare_with_year && year(raw).is_some() {
        return None;
    }
    positive(digits)
}

/// The first absolute episode number (` - 01`, `.-.01.-tag`, `_-_01_v2`) as
/// `(start of the dash run, episode)`. Year-shaped numbers (`Spider-Man - 2002`)
/// and resolutions (`Title - 1080p`) are never episodes.
fn absolute(raw: &str) -> Option<(usize, i64)> {
    ABSOLUTE.captures_iter(raw).find_map(|c| {
        let (whole, number) = (c.get(0)?, c.get(1)?);
        let bounded = raw[whole.end()..]
            .chars()
            .next()
            .is_none_or(|ch| matches!(ch, ' ' | '.' | '_' | '[' | '(' | '-'));
        (bounded && !year_shaped(number.as_str()))
            .then(|| positive(number.as_str()).map(|n| (whole.start(), n)))
            .flatten()
    })
}

/// The last separator-bounded year that does not open the name, as
/// `(byte offset of the separator before it, year)`. Adjacent years share one
/// separator, so `Blade.Runner.2049.2017` yields 2017 and `1917.2019` yields 2019.
fn year(raw: &str) -> Option<(usize, i64)> {
    let bytes = raw.as_bytes();
    DIGITS
        .find_iter(raw)
        .filter(|m| {
            year_shaped(m.as_str())
                && m.start() > 0
                && matches!(
                    bytes[m.start() - 1],
                    b' ' | b'.' | b'_' | b'(' | b'[' | b'-'
                )
                && bytes
                    .get(m.end())
                    .is_none_or(|b| matches!(b, b' ' | b'.' | b'_' | b')' | b']' | b'-'))
        })
        .last()
        .and_then(|m| Some((m.start() - 1, m.as_str().parse().ok()?)))
}

fn title(raw: &str) -> (String, Option<i64>) {
    title_with_season(raw, false)
}

fn title_with_season(raw: &str, strip_season_e: bool) -> (String, Option<i64>) {
    let raw = TMDB.replace_all(raw, "");
    let raw = IMDB.replace_all(&raw, "");
    let raw = GROUP.replace(&raw, "");
    let boundary = [
        EPISODES.find(&raw).map(|m| m.start()),
        strip_season_e
            .then(|| season_e_marker(&raw).map(|(start, _)| start))
            .flatten(),
        absolute(&raw).map(|(start, _)| start),
        TECH.find(&raw).map(|m| m.start()),
    ]
    .into_iter()
    .flatten()
    .min()
    .unwrap_or(raw.len());
    let raw = &raw[..boundary];
    let (end, year) = year(raw).map_or((raw.len(), None), |(end, y)| (end, Some(y)));
    (
        raw[..end]
            .replace(['.', '_'], " ")
            .trim_matches([' ', '-', '(', '['])
            .to_owned(),
        year,
    )
}

/// A folder or file name with an explicit `{tmdb-…}` / `{imdb-…}` tag.
pub(crate) fn has_provider_tag(name: &str) -> bool {
    TMDB.is_match(name) || IMDB.is_match(name)
}

/// The filename itself names an episode (`S01E02`), whatever folder it is in.
fn names_episode(path: &Path) -> bool {
    path.file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|stem| EPISODES.is_match(&fs_safe::normalize_display_text(stem)))
}

fn is_specials(name: &str) -> bool {
    name.trim().eq_ignore_ascii_case("specials")
}

/// The show folder a file belongs to: the one it is filed under or, for a file
/// that names an episode itself, a local-only show further up.
pub(crate) fn show_for<'a>(
    path: &Path,
    candidates: &'a nfo::FileNfoCandidates,
) -> Option<&'a Arc<nfo::ShowFolder>> {
    candidates.show.as_ref().or_else(|| {
        candidates.outer_show.as_ref().filter(|_| {
            names_episode(path)
                || candidates
                    .stem
                    .as_ref()
                    .is_some_and(|n| n.kind == nfo::NfoKind::Episode)
        })
    })
}

/// [`parse`] with what the `.nfo` files around the video say about it: in a
/// Mixed library they decide between a film and an episode.
pub(crate) fn parse_with_nfo(
    path: &Path,
    configured: LocalLibraryKind,
    candidates: &nfo::FileNfoCandidates,
) -> Parsed {
    let kind_of = |n: &Option<Arc<nfo::Nfo>>| n.as_ref().map(|n| n.kind);
    let own = kind_of(&candidates.stem).or_else(|| kind_of(&candidates.movie_folder));
    let in_show = match own {
        Some(nfo::NfoKind::Episode) => true,
        Some(nfo::NfoKind::Movie) => false,
        // Films can lie next to a `tvshow.nfo` at the root of a mixed library.
        _ => show_for(path, candidates).is_some_and(|show| show.rel_dir != "."),
    };
    let effective = if in_show && configured == LocalLibraryKind::Mixed {
        LocalLibraryKind::Series
    } else {
        configured
    };
    parse(path, effective)
}

/// A video's own name, as its maker wrote it. Dots and underscores only stand
/// for spaces in a name without any.
pub(crate) fn video_title(path: &Path) -> String {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let stem = fs_safe::normalize_display_text(stem);
    let name = if stem.contains(' ') {
        stem.trim().to_owned()
    } else {
        stem.replace(['.', '_'], " ").trim().to_owned()
    };
    if name.is_empty() { stem } else { name }
}

pub fn parse(path: &Path, configured: LocalLibraryKind) -> Parsed {
    if configured == LocalLibraryKind::Videos {
        // A date or "S01E02" in a clip's name must not send it anywhere.
        return Parsed {
            kind: MediaKind::Movie,
            title: video_title(path),
            year: None,
            tmdb: None,
            imdb: None,
            tvdb: None,
            certification: None,
            units: Vec::new(),
            nfo: LocalNfo::default(),
            video: true,
        };
    }
    let raw_stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let stem_owned = fs_safe::normalize_display_text(raw_stem);
    let stem = stem_owned.as_str();
    let ungrouped = GROUP.replace(stem, "");
    let clean_stem = if ungrouped.is_empty() {
        stem
    } else {
        ungrouped.as_ref()
    };
    let parent_owned = path
        .parent()
        .and_then(Path::file_name)
        .and_then(|s| s.to_str())
        .map(fs_safe::normalize_display_text);
    let parent = parent_owned.as_deref();
    let explicit_season = parent
        .and_then(|p| SEASON.captures(p))
        .and_then(|c| c[1].parse::<i64>().ok());
    let short_season = (configured != LocalLibraryKind::Movies)
        .then(|| {
            parent
                .and_then(|p| SHORT_SEASON.captures(p))
                .and_then(|c| c[1].parse::<i64>().ok())
        })
        .flatten();
    let specials = configured != LocalLibraryKind::Movies && parent.is_some_and(is_specials);
    let mut units = Vec::new();
    for caps in EPISODES.captures_iter(stem) {
        let Ok(season) = caps[1].parse::<u16>().map(i64::from) else {
            continue;
        };
        for episode in caps[2].split(['E', 'e']).filter_map(positive) {
            units.push(LocalUnit {
                season,
                episode,
                ..LocalUnit::default()
            });
        }
    }
    // In `Series` and `Anime`, bare `S1`/`S01` always names a season folder.
    // In `Mixed`, only treat bare `S1`/`S01` as a season folder when the
    // filename itself carries an episode signal so movies in an unrelated
    // `S1` directory never flip to `MediaKind::Series`.
    let candidate_season = explicit_season
        .or(short_season)
        .or_else(|| specials.then_some(0));
    let is_mixed_short = configured == LocalLibraryKind::Mixed
        && explicit_season.is_none()
        && (short_season.is_some() || specials);
    if units.is_empty()
        && let Some(season) = candidate_season
    {
        if let Some((_, episodes)) = season_e_marker(clean_stem) {
            for episode in episodes {
                units.push(LocalUnit {
                    season,
                    episode,
                    ..LocalUnit::default()
                });
            }
        } else if let Some(episode) = season_leading_episode(clean_stem, !is_mixed_short) {
            units.push(LocalUnit {
                season,
                episode,
                ..LocalUnit::default()
            });
        }
    }
    // A bonus clip in `Specials` without a number keeps its own title.
    let season_folder = if (is_mixed_short || specials) && units.is_empty() {
        None
    } else {
        candidate_season
    };
    let grandparent_owned = if season_folder.is_some() {
        path.parent()
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .and_then(|s| s.to_str())
            .map(fs_safe::normalize_display_text)
    } else {
        None
    };
    let parent_title = if season_folder.is_some() {
        grandparent_owned.as_deref()
    } else {
        parent
    };
    // Mixed libraries hold movies (`Movie - 2`), so only series/anime libraries
    // read a bare ` - 01` as an episode. A season folder pins a series episode.
    if units.is_empty()
        && matches!(
            configured,
            LocalLibraryKind::Anime | LocalLibraryKind::Series
        )
        && let Some((_, episode)) = absolute(clean_stem)
    {
        units.push(match season_folder {
            Some(season) if configured == LocalLibraryKind::Series => LocalUnit {
                season,
                episode,
                ..LocalUnit::default()
            },
            _ => LocalUnit {
                season: 1,
                episode,
                abs_episode: Some(episode),
                ..LocalUnit::default()
            },
        });
    }
    units.sort_by_key(|u| (u.season, u.episode));
    units.dedup_by_key(|u| (u.season, u.episode));
    let kind = match configured {
        LocalLibraryKind::Anime => MediaKind::Anime,
        LocalLibraryKind::Series => MediaKind::Series,
        LocalLibraryKind::Mixed if !units.is_empty() || season_folder.is_some() => {
            MediaKind::Series
        }
        _ => MediaKind::Movie,
    };
    let (mut name, mut year) = title_with_season(stem, season_folder.is_some());
    if let Some(parent) = parent_title {
        let (folder, folder_year) = title(parent);
        if !folder.is_empty()
            && (season_folder.is_some() || name.is_empty() || folder_year.is_some())
        {
            name = folder;
            year = folder_year.or(year);
        }
    }
    let parse_id = |re| field(stem, re).or_else(|| parent_title.and_then(|p| field(p, re)));
    Parsed {
        kind,
        title: if name.is_empty() {
            stem.to_owned()
        } else {
            name
        },
        year,
        tmdb: parse_id(&TMDB).as_deref().and_then(positive),
        imdb: parse_id(&IMDB),
        tvdb: None,
        certification: None,
        units,
        nfo: LocalNfo::default(),
        video: false,
    }
}

pub(crate) fn is_season_folder(name: &str, configured: LocalLibraryKind) -> bool {
    let normalized = fs_safe::normalize_display_text(name);
    SEASON.is_match(&normalized)
        || (configured != LocalLibraryKind::Movies
            && (SHORT_SEASON.is_match(&normalized) || is_specials(&normalized)))
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct AppliedNfo<'a> {
    pub ids: Option<&'a nfo::Nfo>,
    pub certification: Option<&'a str>,
}

/// Apply NFO sidecar provider IDs only when the filename/folder itself did not
/// supply explicit TMDb/IMDb tags. Explicit filename/folder tags always win.
/// Sidecar `<mpaa>` / `<certification>` ratings are imported independently, with
/// episode-level `.nfo` ratings taking precedence over inherited `tvshow.nfo`.
pub(crate) fn apply_nfo<'a>(
    path: &Path,
    parsed: &mut Parsed,
    candidates: &'a nfo::FileNfoCandidates,
) -> AppliedNfo<'a> {
    let ids = if !parsed.video && parsed.tmdb.is_none() && parsed.imdb.is_none() {
        let chosen = match parsed.kind {
            MediaKind::Movie => candidates
                .stem
                .as_deref()
                .filter(|n| n.valid_for_movie() && n.has_ids())
                .or_else(|| {
                    candidates
                        .movie_folder
                        .as_deref()
                        .filter(|n| n.valid_for_movie() && n.has_ids())
                }),
            MediaKind::Series | MediaKind::Anime => candidates
                .show
                .as_ref()
                .map(|show| &show.nfo)
                .filter(|n| n.has_ids())
                .or_else(|| {
                    candidates
                        .stem
                        .as_deref()
                        .filter(|n| n.kind == nfo::NfoKind::TvShow && n.has_ids())
                }),
        };
        if let Some(found) = chosen {
            parsed.tmdb = found.tmdb;
            parsed.imdb.clone_from(&found.imdb);
            parsed.tvdb = found.tvdb;
        }
        chosen
    } else {
        None
    };

    let certification = match parsed.kind {
        MediaKind::Movie => candidates
            .stem
            .as_ref()
            .filter(|n| n.valid_for_movie())
            .and_then(|n| n.certification.as_deref())
            .or_else(|| {
                candidates
                    .movie_folder
                    .as_ref()
                    .filter(|n| n.valid_for_movie())
                    .and_then(|n| n.certification.as_deref())
            }),
        MediaKind::Series | MediaKind::Anime => candidates
            .stem
            .as_ref()
            .filter(|n| n.valid_for_episode_certification())
            .and_then(|n| n.certification.as_deref())
            .or_else(|| {
                show_for(path, candidates).and_then(|show| show.nfo.certification.as_deref())
            }),
    };
    if let Some(cert) = certification {
        parsed.certification = Some(cert.to_owned());
    }

    AppliedNfo { ids, certification }
}

/// Take episode numbers and display metadata from the file's own `.nfo`.
///
/// Numbers in the filename stand unless `nfo_wins`: nothing else describes the
/// show, or its owner marked the file as deliberate. An `.nfo` that lists only
/// some of the file's episodes never drops the others.
pub(crate) fn apply_metadata(
    path: &Path,
    parsed: &mut Parsed,
    candidates: &nfo::FileNfoCandidates,
    nfo_wins: bool,
) {
    if parsed.kind == MediaKind::Movie {
        let nfos = || {
            [&candidates.stem, &candidates.movie_folder]
                .into_iter()
                .flatten()
                .filter(|n| n.valid_for_movie())
        };
        // Labels don't go by which file describes the film. Its tags are the
        // user's own, so those of both files count. The genres and countries
        // come from the first file that has any.
        for label in nfos().flat_map(|n| &n.tags) {
            push_label(&mut parsed.nfo.tags, label);
        }
        if let Some(n) = nfos().find(|n| !n.genres.is_empty()) {
            parsed.nfo.genres.clone_from(&n.genres);
        }
        if let Some(n) = nfos().find(|n| !n.countries.is_empty()) {
            parsed.nfo.countries.clone_from(&n.countries);
        }
        let Some(movie) = nfos().find(|n| n.describes_movie()) else {
            return;
        };
        let premiered_year = || movie.premiered.as_deref()?.get(..4)?.parse().ok();
        parsed.year = parsed.year.or(movie.year).or_else(premiered_year);
        parsed.nfo = LocalNfo {
            locked: movie.locked,
            title: movie.title.clone(),
            sort_title: movie.sort_title.clone(),
            overview: movie.overview.clone(),
            aired: movie.premiered.clone(),
            runtime_mins: movie.runtime_mins,
            set_name: movie.set_name.clone(),
            year: movie.year,
            ..std::mem::take(&mut parsed.nfo)
        };
        return;
    }
    // Like the rating, a show's labels go on each of its files, with the lock
    // that covers them. They hold for a file whatever it is matched to, and
    // browsing finds them on the row. An episode's own lock is on its unit.
    if let Some(show) = show_for(path, candidates) {
        parsed.nfo.locked = show.nfo.locked;
        parsed.nfo.tags.clone_from(&show.nfo.tags);
        parsed.nfo.genres.clone_from(&show.nfo.genres);
        parsed.nfo.countries.clone_from(&show.nfo.countries);
    }
    let Some(nfo) = candidates
        .stem
        .as_ref()
        .filter(|n| n.kind == nfo::NfoKind::Episode && !n.episodes.is_empty())
    else {
        return;
    };
    let listed: Vec<_> = nfo
        .episodes
        .iter()
        .filter_map(|e| Some((e.coordinates()?, e)))
        .collect();
    let named =
        |units: &[LocalUnit], at: (i64, i64)| units.iter().any(|u| (u.season, u.episode) == at);
    let covered = listed.iter().all(|(at, _)| named(&parsed.units, *at));
    if !listed.is_empty() && (parsed.units.is_empty() || (!covered && (nfo_wins || nfo.locked))) {
        parsed.units.clear();
        for ((season, episode), _) in &listed {
            if !named(&parsed.units, (*season, *episode)) {
                parsed.units.push(LocalUnit {
                    season: *season,
                    episode: *episode,
                    from_nfo: true,
                    ..LocalUnit::default()
                });
            }
        }
        parsed.units.sort_by_key(|u| (u.season, u.episode));
    }
    let only = match nfo.episodes.as_slice() {
        [one] if parsed.units.len() <= 1 => Some(one),
        _ => None,
    };
    for unit in &mut parsed.units {
        let block = listed
            .iter()
            .find(|(at, _)| *at == (unit.season, unit.episode))
            .map(|(_, e)| *e)
            .or(only);
        let Some(block) = block else {
            continue;
        };
        // An explicit sidecar coordinate confirms even an absolute
        // filename's inferred S01 number. A title alone cannot do that.
        if block.coordinates() == Some((unit.season, unit.episode)) {
            unit.abs_episode = None;
            unit.from_nfo = true;
        }
        unit.title.clone_from(&block.title);
        unit.overview.clone_from(&block.overview);
        unit.aired.clone_from(&block.aired);
        unit.runtime_mins = block.runtime_mins;
        unit.locked = block.locked;
        unit.airs_before_season = block.airs_before_season.map(i64::from);
        unit.airs_before_episode = block.airs_before_episode.map(i64::from);
        unit.airs_after_season = block.airs_after_season.map(i64::from);
    }
    let first = &nfo.episodes[0];
    parsed.nfo = LocalNfo {
        title: first.title.clone(),
        sort_title: None,
        overview: first.overview.clone(),
        aired: first.aired.clone(),
        runtime_mins: first.runtime_mins,
        set_name: None,
        year: None,
        ..std::mem::take(&mut parsed.nfo)
    };
}

/// The canonical-identity lookup for one parsed local file.
pub fn identity_query(parsed: &Parsed) -> IdentityQuery {
    let (domain, entity) = match parsed.kind {
        MediaKind::Movie => ("movie", "movie"),
        MediaKind::Series => ("tv", "tv"),
        MediaKind::Anime => ("anime", "tv"),
    };
    IdentityQuery {
        entity,
        domain,
        tmdb: parsed.tmdb,
        imdb: parsed.imdb.clone(),
        tvdb: parsed.tvdb,
        title: parsed.title.clone(),
        year: parsed.year,
        hint: parsed.units.first().and_then(|u| {
            Some(EpisodeHint {
                season: Some(u16::try_from(u.season).ok()?),
                episode: Some(u32::try_from(u.episode).ok()?),
            })
        }),
    }
}

/// Apply a resolved identity to a file whose title/year/kind came from its
/// parse (a TMDb/IMDb conflict quarantines it).
pub fn apply_identity_fields(file: &mut LocalFile, found: &IdentityMatch) {
    if found.conflict {
        file.match_state = 0;
        file.work_id = None;
        return;
    }
    file.tmdb_id = found.tmdb;
    file.imdb_id.clone_from(&found.imdb);
    file.work_id = found.work_id;
    file.match_state = i64::from(found.matched());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(path: &str, kind: LocalLibraryKind) -> Parsed {
        parse(Path::new(path), kind)
    }

    fn units(path: &str, kind: LocalLibraryKind) -> Vec<(i64, i64, Option<i64>)> {
        parsed(path, kind)
            .units
            .iter()
            .map(|u| (u.season, u.episode, u.abs_episode))
            .collect()
    }

    #[test]
    fn numeric_titles_keep_their_number_and_take_the_last_year() {
        for (raw, want, year) in [
            (
                "Blade.Runner.2049.2017.1080p",
                "Blade Runner 2049",
                Some(2017),
            ),
            (
                "Wonder.Woman.1984.2020.1080p",
                "Wonder Woman 1984",
                Some(2020),
            ),
            ("1917.2019.1080p", "1917", Some(2019)),
            (
                "2001.A.Space.Odyssey.1968.2160p",
                "2001 A Space Odyssey",
                Some(1968),
            ),
            ("Blade Runner 2049 (2017)", "Blade Runner 2049", Some(2017)),
            ("Blade Runner 2049 [2017]", "Blade Runner 2049", Some(2017)),
            ("Blade_Runner_2049_2017", "Blade Runner 2049", Some(2017)),
            ("1917.1080p", "1917", None),
            ("1917", "1917", None),
            ("Movie.12017.1080p", "Movie 12017", None),
            ("Feature (2025) {tmdb-321}", "Feature", Some(2025)),
        ] {
            assert_eq!(title(raw), (want.to_owned(), year), "{raw}");
        }
    }

    #[test]
    fn folder_year_wins_over_a_numeric_title() {
        let p = parsed(
            "Blade.Runner.2049.2017.1080p/Blade Runner 2049 (2017).mkv",
            LocalLibraryKind::Movies,
        );
        assert_eq!(
            (p.kind, p.title.as_str(), p.year),
            (MediaKind::Movie, "Blade Runner 2049", Some(2017))
        );
    }

    #[test]
    fn absolute_episodes_parse_in_series_and_anime_libraries() {
        for kind in [LocalLibraryKind::Series, LocalLibraryKind::Anime] {
            for (path, episode) in [
                ("Show.Name.-.01.-tag.mp4", 1),
                ("Show.Name.-.01.mp4", 1),
                ("Show_Name_-_01_v2.mkv", 1),
                ("Show_Name_-_07v2.mkv", 7),
                ("[Group] Show Name - 01 [1080p].mkv", 1),
                ("[Group] Show Name (2019) - 12 (1080p).mkv", 12),
                ("One Piece - 1001.mkv", 1001),
            ] {
                assert_eq!(
                    units(path, kind),
                    [(1, episode, Some(episode))],
                    "{kind:?} {path}"
                );
            }
            for (path, want, year) in [
                ("Show.Name.-.01.-tag.mp4", "Show Name", None),
                ("Show_Name_-_01_v2.mkv", "Show Name", None),
                ("[Group] Show Name - 01 [1080p].mkv", "Show Name", None),
                (
                    "[Group] Show Name (2019) - 12 (1080p).mkv",
                    "Show Name",
                    Some(2019),
                ),
            ] {
                let p = parsed(path, kind);
                assert_eq!((p.title.as_str(), p.year), (want, year), "{kind:?} {path}");
            }
        }
        // A season folder pins a series episode; anime keeps absolute numbering.
        assert_eq!(
            units("Show/Season 02/Show - 05.mkv", LocalLibraryKind::Series),
            [(2, 5, None)]
        );
        assert_eq!(
            units("Show/Season 02/Show - 05.mkv", LocalLibraryKind::Anime),
            [(1, 5, Some(5))]
        );
        // SxxEyy still wins over a trailing dash number.
        assert_eq!(
            units("Show - S01E02 - 03.mkv", LocalLibraryKind::Series),
            [(1, 2, None)]
        );
    }

    #[test]
    fn years_resolutions_and_movies_are_not_absolute_episodes() {
        for kind in [LocalLibraryKind::Series, LocalLibraryKind::Anime] {
            for path in [
                "Spider-Man - 2002.mkv",
                "Title - 1080p.mkv",
                "Title - 720p.mkv",
                "Title.-.2160p.mkv",
                "Title - 00.mkv",
                "Title - 12345.mkv",
                "Title - 2x05.mkv",
                "Spider-Man 2.mkv",
                "Show-01.mkv",
            ] {
                assert!(units(path, kind).is_empty(), "{kind:?} {path}");
            }
        }
        let p = parsed("Spider-Man - 2002.mkv", LocalLibraryKind::Movies);
        assert_eq!(
            (p.kind, p.title.as_str(), p.year),
            (MediaKind::Movie, "Spider-Man", Some(2002))
        );
        // Mixed libraries hold movies: `Movie - 2` stays a movie.
        for path in ["Movie - 2.mkv", "Movie.-.02.mkv"] {
            let p = parsed(path, LocalLibraryKind::Mixed);
            assert!(p.units.is_empty() && p.kind == MediaKind::Movie, "{path}");
        }
        assert!(units("Movie - 2.mkv", LocalLibraryKind::Movies).is_empty());
    }

    #[test]
    fn short_season_folders_and_prefixed_e_markers_parse_in_series_and_anime() {
        for (kind, want_kind) in [
            (LocalLibraryKind::Series, MediaKind::Series),
            (LocalLibraryKind::Anime, MediaKind::Anime),
        ] {
            let p = parsed("Show/S1/Show.E01.1080p.mkv", kind);
            assert_eq!(
                (p.kind, p.title.as_str(), p.year),
                (want_kind, "Show", None),
                "{kind:?}"
            );
            assert_eq!(
                units("Show/S1/Show.E01.1080p.mkv", kind),
                [(1, 1, None)],
                "{kind:?}"
            );

            for (path, want_title, want_units) in [
                ("Show/S1/Show.E01.mkv", "Show", vec![(1, 1, None)]),
                ("Show/S02/05.mkv", "Show", vec![(2, 5, None)]),
                ("Show/s2/Show - E03.mkv", "Show", vec![(2, 3, None)]),
                ("Show/S12/Show.Ep04.720p.mkv", "Show", vec![(12, 4, None)]),
                ("Show/S01/Show.Episode.07.mkv", "Show", vec![(1, 7, None)]),
                (
                    "Show/S1/Show.E01E02.1080p.mkv",
                    "Show",
                    vec![(1, 1, None), (1, 2, None)],
                ),
                (
                    "Show/S1/Show.E01-E02.1080p.mkv",
                    "Show",
                    vec![(1, 1, None), (1, 2, None)],
                ),
                (
                    "Show/Season 01/Show.E09.1080p.mkv",
                    "Show",
                    vec![(1, 9, None)],
                ),
                (
                    "Show/S01/[Group] Show.E06 [1080p].mkv",
                    "Show",
                    vec![(1, 6, None)],
                ),
                ("S1/Show.E01.1080p.mkv", "Show", vec![(1, 1, None)]),
                ("Show/S00/Show.E01.mkv", "Show", vec![(0, 1, None)]),
            ] {
                let p = parsed(path, kind);
                assert_eq!(
                    (p.kind, p.title.as_str()),
                    (want_kind, want_title),
                    "{kind:?} {path}"
                );
                assert_eq!(units(path, kind), want_units, "{kind:?} {path}");
            }

            // Years, resolutions, and 3-digit S-folders are rejected.
            for path in [
                "Show/S1/Show.E1080p.mkv",
                "Show/S1/Show.E2024.1080p.mkv",
                "Show/S1/Show.E00.mkv",
                "Show/S1/Show.E01x264.mkv",
                "Show/S1/Show.TypeE01.mkv",
                "Show/S1/1917.mkv",
                "Show/S100/Show.E01.mkv",
            ] {
                assert!(units(path, kind).is_empty(), "{kind:?} {path}");
            }
        }

        // Dash-separated numbers inside S02 follow the same series vs anime rule as `Season 02`.
        assert_eq!(
            units("Show/S02/Show - 05.mkv", LocalLibraryKind::Series),
            [(2, 5, None)]
        );
        assert_eq!(
            units("Show/S02/Show - 05.mkv", LocalLibraryKind::Anime),
            [(1, 5, Some(5))]
        );
    }

    #[test]
    fn short_season_folders_stay_guarded_in_movies_and_mixed_libraries() {
        // Movies libraries never treat bare `S\d{1,2}` as a season folder.
        for (path, want_title, want_year) in [
            ("Movies/S1/Movie (2020).mkv", "Movie", Some(2020)),
            ("Movies/S02/05.mkv", "05", None),
            ("Movies/S1/Show.E01.mkv", "Show E01", None),
        ] {
            let p = parsed(path, LocalLibraryKind::Movies);
            assert_eq!(
                (p.kind, p.title.as_str(), p.year),
                (MediaKind::Movie, want_title, want_year),
                "{path}"
            );
            assert!(p.units.is_empty(), "{path}");
        }
        assert!(!is_season_folder("S1", LocalLibraryKind::Movies));
        assert!(is_season_folder("S1", LocalLibraryKind::Series));
        assert!(is_season_folder("s02", LocalLibraryKind::Anime));
        assert!(is_season_folder("S12", LocalLibraryKind::Mixed));
        assert!(!is_season_folder("S100", LocalLibraryKind::Series));

        // Mixed libraries keep movies in an unrelated `S1` folder as movies.
        for (path, want_title, want_year) in [
            ("Mixed/S1/Movie (2020).mkv", "Movie", Some(2020)),
            ("Mixed/S1/1917 (2019).mkv", "1917", Some(2019)),
            ("Mixed/S1/300 (2006).mkv", "300", Some(2006)),
            (
                "Mixed/S1/12 Angry Men (1957).mkv",
                "12 Angry Men",
                Some(1957),
            ),
            ("Mixed/S1/Movie - 2.mkv", "Movie", None),
        ] {
            let p = parsed(path, LocalLibraryKind::Mixed);
            assert_eq!(
                (p.kind, p.title.as_str(), p.year),
                (MediaKind::Movie, want_title, want_year),
                "{path}"
            );
            assert!(p.units.is_empty(), "{path}");
        }

        // Mixed libraries DO treat `S1`/`S02` as a season folder when the filename carries an episode signal.
        let p = parsed("Mixed/S1/Show.E01.mkv", LocalLibraryKind::Mixed);
        assert_eq!(p.kind, MediaKind::Series);
        assert_eq!(
            units("Mixed/S1/Show.E01.mkv", LocalLibraryKind::Mixed),
            [(1, 1, None)]
        );

        for (path, want_title, want_units) in [
            ("Show/S1/Show.E01.1080p.mkv", "Show", vec![(1, 1, None)]),
            ("Show/S02/05.mkv", "Show", vec![(2, 5, None)]),
            ("Show/S1/Show.S01E04.mkv", "Show", vec![(1, 4, None)]),
            ("Show/S1/Show (2020) - E01.mkv", "Show", vec![(1, 1, None)]),
        ] {
            let p = parsed(path, LocalLibraryKind::Mixed);
            assert_eq!(
                (p.kind, p.title.as_str()),
                (MediaKind::Series, want_title),
                "{path}"
            );
            assert_eq!(units(path, LocalLibraryKind::Mixed), want_units, "{path}");
        }
    }
    #[test]
    fn year_seasons_and_specials_folders() {
        use LocalLibraryKind::{Mixed, Movies, Series};
        for (path, kind, want) in [
            (
                "Show/Season 1930/Show S1930E02.mkv",
                Series,
                vec![(1930, 2, None)],
            ),
            ("Show/Season 1932/E03.mkv", Series, vec![(1932, 3, None)]),
            ("Show/Specials/E03.mkv", Series, vec![(0, 3, None)]),
            ("Show/specials/Show S00E04.mkv", Mixed, vec![(0, 4, None)]),
        ] {
            assert_eq!(units(path, kind), want, "{path}");
        }
        for name in ["Season 1930", "Specials", "SPECIALS", "S01"] {
            assert!(is_season_folder(name, Series), "{name}");
        }
        for name in ["Specials 2", "Shorts", "1930", "The Specials"] {
            assert!(!is_season_folder(name, Series), "{name}");
        }
        assert!(!is_season_folder("Specials", Movies));
        let film = parsed("Specials/Heat (1995).mkv", Mixed);
        assert_eq!((film.kind, film.units.len()), (MediaKind::Movie, 0));
    }

    #[test]
    fn nfo_files_decide_what_a_mixed_library_holds() {
        let nfo = |raw: &str| nfo::parse_nfo_str(raw).map(Arc::new);
        let path = Path::new("Show/Pilot (2001).mkv");
        let kind = |candidates: &nfo::FileNfoCandidates| {
            parse_with_nfo(path, LocalLibraryKind::Mixed, candidates).kind
        };
        let episode = nfo("<episodedetails><title>Pilot</title></episodedetails>");
        let film = nfo("<movie><title>Pilot</title></movie>");
        let folder = |rel_dir: &str| {
            Some(Arc::new(nfo::ShowFolder {
                nfo: nfo::parse_nfo_str("<tvshow><title>Show</title></tvshow>").unwrap(),
                rel_dir: rel_dir.into(),
                art: Default::default(),
                tagged: false,
            }))
        };
        let with = |stem: &Option<Arc<nfo::Nfo>>, show| nfo::FileNfoCandidates {
            stem: stem.clone(),
            show,
            ..Default::default()
        };
        assert_eq!(kind(&with(&None, None)), MediaKind::Movie);
        assert_eq!(kind(&with(&episode, None)), MediaKind::Series);
        assert_eq!(kind(&with(&None, folder("Show"))), MediaKind::Series);
        assert_eq!(kind(&with(&film, folder("Show"))), MediaKind::Movie);
        // Films next to a `tvshow.nfo` at the library root stay films.
        assert_eq!(kind(&with(&None, folder("."))), MediaKind::Movie);
    }

    #[test]
    fn a_film_s_labels_and_its_description_can_come_from_two_files() {
        let path = Path::new("Film (2001)/Film (2001).mkv");
        let read = |stem: &str, folder: &str| {
            let nfo = |raw: &str| nfo::parse_nfo_str(raw).map(Arc::new);
            let candidates = nfo::FileNfoCandidates {
                stem: nfo(stem),
                movie_folder: nfo(folder),
                ..Default::default()
            };
            let mut parsed = parse(path, LocalLibraryKind::Movies);
            apply_metadata(path, &mut parsed, &candidates, false);
            parsed.nfo
        };
        let tags = "<movie><tag>Keep</tag><tag>Night</tag></movie>";
        let full = "<movie><title>Real</title><plot>Plot.</plot><lockdata>true</lockdata>\
                    <genre>Drama</genre><country>France</country><tag>KEEP</tag><tag>Old</tag></movie>";
        for (stem, folder, want) in [
            (tags, full, ["Keep", "Night", "Old"]),
            (full, tags, ["KEEP", "Old", "Night"]),
        ] {
            let found = read(stem, folder);
            assert_eq!(found.title.as_deref(), Some("Real"));
            assert_eq!(found.overview.as_deref(), Some("Plot."));
            assert!(found.locked);
            assert_eq!(found.tags, want);
            assert_eq!(found.genres, ["Drama"]);
            assert_eq!(found.countries, ["France"]);
        }
        // Tags are all there is to say.
        assert_eq!(read(tags, "").tags, ["Keep", "Night"]);
        // Two full descriptions are never mixed: the film's own file wins.
        let own = read("<movie><title>Own</title><genre>Noir</genre></movie>", full);
        assert_eq!((own.title.as_deref(), own.overview), (Some("Own"), None));
        assert!(!own.locked);
        assert_eq!(own.genres, ["Noir"]);
        assert_eq!(own.tags, ["KEEP", "Old"]);
    }
}
