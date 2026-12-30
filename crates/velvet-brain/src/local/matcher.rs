use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use velvet_db::local::{LocalFile, LocalUnit};
use velvet_db::{EpisodeHint, IdentityMatch, IdentityQuery};
use velvet_proto::MediaKind;

use super::{LocalLibraryKind, fs_safe, nfo};

static TMDB: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:\{tmdb-(\d+)\}|\[tmdbid-(\d+)\])").unwrap());
static IMDB: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:\{imdb-(tt\d+)\}|\[imdbid-(tt\d+)\])").unwrap());
static EPISODES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[^\p{L}\p{N}])S(\d{1,3})((?:E\d{1,4})+)(?:$|[^\p{L}\p{N}])").unwrap()
});
static SEASON: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^season[ ._-]*(\d{1,3})$").unwrap());
static SEASON_EPISODE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:E(?:p(?:isode)?)?[ ._-]*)?(\d{1,4})(?:[ ._-]|$)").unwrap()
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
    pub certification: Option<String>,
    pub units: Vec<LocalUnit>,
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
    let raw = TMDB.replace_all(raw, "");
    let raw = IMDB.replace_all(&raw, "");
    let raw = GROUP.replace(&raw, "");
    let boundary = [
        EPISODES.find(&raw).map(|m| m.start()),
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

pub fn parse(path: &Path, configured: LocalLibraryKind) -> Parsed {
    let raw_stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let stem_owned = fs_safe::normalize_display_text(raw_stem);
    let stem = stem_owned.as_str();
    let parent_owned = path
        .parent()
        .and_then(Path::file_name)
        .and_then(|s| s.to_str())
        .map(fs_safe::normalize_display_text);
    let parent = parent_owned.as_deref();
    let season_folder = parent
        .and_then(|p| SEASON.captures(p))
        .and_then(|c| c[1].parse::<i64>().ok());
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
    let mut units = Vec::new();
    for caps in EPISODES.captures_iter(stem) {
        let Ok(season) = caps[1].parse() else {
            continue;
        };
        for episode in caps[2].split(['E', 'e']).filter_map(positive) {
            units.push(LocalUnit {
                season,
                episode,
                abs_episode: None,
            });
        }
    }
    if units.is_empty()
        && let Some(season) = season_folder
        && let Some(episode) = SEASON_EPISODE.captures(stem).and_then(|c| positive(&c[1]))
    {
        units.push(LocalUnit {
            season,
            episode,
            abs_episode: None,
        });
    }
    // Mixed libraries hold movies (`Movie - 2`), so only series/anime libraries
    // read a bare ` - 01` as an episode. A season folder pins a series episode.
    if units.is_empty()
        && matches!(
            configured,
            LocalLibraryKind::Anime | LocalLibraryKind::Series
        )
        && let Some((_, episode)) = absolute(&GROUP.replace(stem, ""))
    {
        units.push(match season_folder {
            Some(season) if configured == LocalLibraryKind::Series => LocalUnit {
                season,
                episode,
                abs_episode: None,
            },
            _ => LocalUnit {
                season: 1,
                episode,
                abs_episode: Some(episode),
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
    let (mut name, mut year) = title(stem);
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
        certification: None,
        units,
    }
}

pub(crate) fn is_season_folder(name: &str) -> bool {
    let normalized = fs_safe::normalize_display_text(name);
    SEASON.is_match(&normalized)
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct AppliedNfo<'a> {
    pub ids: Option<&'a nfo::NfoIds>,
    pub certification: Option<&'a str>,
}

/// Apply NFO sidecar provider IDs only when the filename/folder itself did not
/// supply explicit TMDb/IMDb tags. Explicit filename/folder tags always win.
/// Sidecar `<mpaa>` / `<certification>` ratings are imported independently, with
/// episode-level `.nfo` ratings taking precedence over inherited `tvshow.nfo`.
pub(crate) fn apply_nfo<'a>(
    parsed: &mut Parsed,
    candidates: &'a nfo::FileNfoCandidates,
) -> AppliedNfo<'a> {
    let ids = if parsed.tmdb.is_none() && parsed.imdb.is_none() {
        let chosen = match parsed.kind {
            MediaKind::Movie => candidates
                .stem
                .as_ref()
                .filter(|n| n.valid_for_movie() && n.has_ids())
                .or_else(|| {
                    candidates
                        .movie_folder
                        .as_ref()
                        .filter(|n| n.valid_for_movie() && n.has_ids())
                }),
            MediaKind::Series | MediaKind::Anime => candidates
                .tvshow
                .as_ref()
                .filter(|n| n.valid_for_series() && n.has_ids())
                .or_else(|| {
                    candidates
                        .stem
                        .as_ref()
                        .filter(|n| n.kind == nfo::NfoKind::TvShow && n.has_ids())
                }),
        };
        if let Some(found) = chosen {
            parsed.tmdb = found.tmdb;
            parsed.imdb.clone_from(&found.imdb);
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
                candidates
                    .tvshow
                    .as_ref()
                    .filter(|n| n.valid_for_series())
                    .and_then(|n| n.certification.as_deref())
            }),
    };
    if let Some(cert) = certification {
        parsed.certification = Some(cert.to_owned());
    }

    AppliedNfo { ids, certification }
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
        // Local files never carry TVDb ids.
        tvdb: None,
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
}
