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
static ABSOLUTE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s+-\s+(\d{1,4})(?:v\d+)?(?:[ ._\[]|$)").unwrap());
static YEAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[ ._(\[-])((?:18|19|20)\d{2})(?:[ ._)\]-]|$)").unwrap());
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

fn title(raw: &str) -> (String, Option<i64>) {
    let raw = TMDB.replace_all(raw, "");
    let raw = IMDB.replace_all(&raw, "");
    let raw = GROUP.replace(&raw, "");
    let boundary = [EPISODES.find(&raw), ABSOLUTE.find(&raw), TECH.find(&raw)]
        .into_iter()
        .flatten()
        .map(|m| m.start())
        .min()
        .unwrap_or(raw.len());
    let raw = &raw[..boundary];
    let year = YEAR
        .captures_iter(raw)
        .last()
        .filter(|c| c.get(0).is_some_and(|m| m.start() > 0));
    let (end, year) = year.map_or((raw.len(), None), |c| {
        (c.get(0).unwrap().start(), c[1].parse().ok())
    });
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
    if units.is_empty()
        && configured == LocalLibraryKind::Anime
        && let Some(episode) = ABSOLUTE.captures(stem).and_then(|c| positive(&c[1]))
    {
        units.push(LocalUnit {
            season: 1,
            episode,
            abs_episode: Some(episode),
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
