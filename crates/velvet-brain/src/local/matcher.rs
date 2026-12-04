use std::path::Path;
use std::sync::LazyLock;

use anyhow::Result;
use regex::Regex;
use velvet_db::EpisodeHint;
use velvet_db::{
    VelvetDb,
    local::{LocalFile, LocalUnit},
};
use velvet_proto::MediaKind;

use super::{LocalLibraryKind, fs_safe};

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
        units,
    }
}

pub async fn match_file(db: &VelvetDb, file: &mut LocalFile, parsed: &Parsed) -> Result<()> {
    let domain = match parsed.kind {
        MediaKind::Movie => "movie",
        MediaKind::Series => "tv",
        MediaKind::Anime => "anime",
    };
    let entity = if parsed.kind == MediaKind::Movie {
        "movie"
    } else {
        "tv"
    };
    let hint = parsed.units.first().and_then(|u| {
        Some(EpisodeHint {
            season: Some(u16::try_from(u.season).ok()?),
            episode: Some(u32::try_from(u.episode).ok()?),
        })
    });
    let mut work = None;
    if let Some(tmdb) = parsed.tmdb {
        work = db
            .resolve_work_id("tmdb", entity, &tmdb.to_string(), hint)
            .await?;
    }
    if let Some(imdb) = &parsed.imdb {
        let imdb_work = db.resolve_work_id("imdb", entity, imdb, hint).await?;
        if work.is_some() && imdb_work.is_some() && work != imdb_work {
            file.match_state = 0;
            file.work_id = None;
            return Ok(());
        }
        work = work.or(imdb_work);
    }
    if parsed.tmdb.is_none()
        && parsed.imdb.is_none()
        && let [id] = db
            .local_title_works(&parsed.title, domain, parsed.year)
            .await?
            .as_slice()
    {
        work = Some(*id);
    }
    file.title.clone_from(&parsed.title);
    file.year = parsed.year;
    file.media_kind = parsed.kind.as_str().into();
    file.tmdb_id = parsed.tmdb;
    file.imdb_id.clone_from(&parsed.imdb);
    file.work_id = work;
    if let Some(work_id) = work {
        let aliases = db.get_aliases_for_work(work_id).await?;
        let unambiguous = |namespace| {
            let mut ids = aliases
                .iter()
                .filter(|alias| {
                    alias.namespace == namespace
                        && alias.entity_kind == entity
                        && alias.span.is_none()
                        && alias.state == velvet_proto::works::AliasState::Confirmed
                })
                .map(|alias| alias.external_id.as_str());
            let first = ids.next()?;
            ids.all(|id| id == first).then_some(first)
        };
        file.tmdb_id = file
            .tmdb_id
            .or_else(|| unambiguous("tmdb").and_then(positive));
        if file.imdb_id.is_none() {
            file.imdb_id = unambiguous("imdb").map(str::to_owned);
        }
    }
    file.match_state = i64::from(work.is_some() || parsed.tmdb.is_some() || parsed.imdb.is_some());
    Ok(())
}
