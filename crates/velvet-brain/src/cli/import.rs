use std::borrow::Cow;
use std::collections::{HashMap, hash_map::Entry};
use std::fs;
use std::io::{self, BufReader};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use reqwest::Method;
use rusqlite::{Connection as SqliteConnection, OpenFlags, types::ValueRef as Sql};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;
use velvet_proto::{MediaKind, WatchProgress};

use super::{BrainClient, Output, brain_target, response_json};
use crate::config::{self, CliOptions};

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Redlight,
    Json,
}

pub struct Options {
    pub(super) format: Format,
    pub(super) path: PathBuf,
    pub(super) brain: Option<Url>,
    pub(super) dry_run: bool,
    pub(super) batch_size: usize,
    pub(super) dump_json: Option<PathBuf>,
}

type ProgressKey = (String, Option<u16>, Option<u16>);

#[derive(Default)]
struct History {
    parsed: usize,
    skipped: usize,
    // The insertion index preserves input order for distinct rows with equal timestamps.
    merged: HashMap<ProgressKey, (usize, WatchProgress)>,
}

impl History {
    fn add(&mut self, item: Option<WatchProgress>) {
        self.parsed += 1;
        let Some(item) = item else {
            self.skipped += 1;
            return;
        };
        let key = (item.media_id.clone(), item.season, item.episode);
        match self.merged.entry(key) {
            Entry::Occupied(mut entry) => {
                let old = &mut entry.get_mut().1;
                if item.last_played > old.last_played
                    || (item.last_played == old.last_played && (item.watched || !old.watched))
                {
                    *old = item;
                }
            }
            Entry::Vacant(entry) => {
                entry.insert((self.parsed, item));
            }
        }
    }
}

#[derive(Serialize)]
struct Items<'a> {
    items: &'a [WatchProgress],
}

pub(super) async fn run(cli: &CliOptions, options: Options) -> Result<Output> {
    let history = match options.format {
        Format::Redlight => load_redlight(&options.path).await?,
        Format::Json => load_json(&options.path)?,
    };
    let mut rows: Vec<_> = history.merged.into_values().collect();
    rows.sort_unstable_by_key(|(index, item)| (item.last_played, *index));
    let rows: Vec<_> = rows.into_iter().map(|(_, row)| row).collect();

    let mut summary_to_stderr = false;
    if let Some(path) = &options.dump_json {
        if path == Path::new("-") {
            super::print(false, serde_json::to_value(Items { items: &rows })?, None)?;
            summary_to_stderr = true;
        } else {
            if path == &options.path
                || path
                    .canonicalize()
                    .ok()
                    .is_some_and(|path| options.path.canonicalize().ok().as_ref() == Some(&path))
            {
                bail!("choose a dump path different from the history input");
            }
            let mut bytes = serde_json::to_vec_pretty(&Items { items: &rows })?;
            bytes.push(b'\n');
            config::write_atomic(path, &bytes, false)?;
        }
    }

    let imported = if options.dry_run || rows.is_empty() {
        0
    } else {
        let (base, config) = brain_target(cli, options.brain)?;
        let client = BrainClient::new(base, config.as_ref())?;
        upload(&client, &rows, options.batch_size).await?
    };

    let mut output = Output::new(json!({
        "format": options.format,
        "parsed": history.parsed,
        "imported": imported,
        "skipped": history.skipped,
        "merged": rows.len(),
        "dry_run": options.dry_run,
    }))?;
    output.summary_to_stderr = summary_to_stderr;
    Ok(output)
}

async fn upload(client: &BrainClient, rows: &[WatchProgress], batch_size: usize) -> Result<usize> {
    #[derive(Deserialize)]
    struct Receipt {
        upserted: usize,
    }

    // Axum's JSON extractor defaults to 2 MiB. Respect both the body limit and
    // the item limit even when importing large, unusual titles.
    const LIMIT: usize = 2 * 1024 * 1024;
    const PREFIX: &[u8] = b"{\"items\":[";
    const SUFFIX: &[u8] = b"]}";
    let mut batch = Vec::new();
    let mut imported = 0;
    let mut remaining = rows.iter().peekable();
    let mut next = Vec::new();
    while remaining.peek().is_some() {
        batch.extend_from_slice(PREFIX);
        let mut count = 0;
        while count < batch_size {
            if next.is_empty() {
                let Some(item) = remaining.peek() else {
                    break;
                };
                serde_json::to_writer(&mut next, item)?;
            }
            if batch.len() + usize::from(count > 0) + next.len() + SUFFIX.len() > LIMIT {
                if count == 0 {
                    bail!(
                        "a history record exceeds the brain's request body limit (confirmed imports: {imported})"
                    );
                }
                break;
            }
            if count > 0 {
                batch.push(b',');
            }
            batch.extend_from_slice(&next);
            next.clear();
            remaining.next();
            count += 1;
        }
        batch.extend_from_slice(SUFFIX);
        let receipt: Receipt = async {
            let response = client.request(Method::POST, "/api/v1/progress/batch")
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(std::mem::take(&mut batch)).send().await
                .map_err(|_| {
                    super::CliError::runtime(
                        "brain_unreachable",
                        "could not reach the brain's progress batch endpoint",
                        Some("Start velvet-brain serve or verify --brain URL."),
                    )
                })?;
            let receipt: Receipt = response_json(response, "history import").await?;
            if receipt.upserted > count {
                bail!("invalid history import count");
            }
            Ok::<_, anyhow::Error>(receipt)
        }.await.with_context(|| format!("History import interrupted (confirmed imports: {imported}). Repeating the import is safe"))?;
        imported += receipt.upserted;
    }
    Ok(imported)
}

fn load_json(path: &Path) -> Result<History> {
    let value: Value = if path == Path::new("-") {
        serde_json::from_reader(io::stdin().lock())
    } else {
        let file = fs::File::open(path).context("could not open JSON history")?;
        serde_json::from_reader(BufReader::new(file))
    }
    .context("could not parse JSON history")?;
    let items = match value {
        Value::Array(items) => items,
        Value::Object(mut object) => match object.remove("items") {
            Some(Value::Array(items)) => items,
            _ => bail!("JSON history must contain an items array"),
        },
        _ => bail!("JSON history must be an array or an object with an items array"),
    };
    let mut history = History::default();
    for record in items {
        history.add(json_item(&record));
    }
    Ok(history)
}

fn json_item(record: &Value) -> Option<WatchProgress> {
    let entry = record.as_object()?;
    let raw_id = entry.get("media_id").map(json_text)?;
    let id = raw_id.trim();
    if id.is_empty() {
        return None;
    }
    let kind = match entry
        .get("kind")?
        .as_str()?
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "movie" => MediaKind::Movie,
        "series" => MediaKind::Series,
        "anime" => MediaKind::Anime,
        _ => return None,
    };
    let watched = json_truthy(&record["watched"]);
    let percent = json_number(&record["percent"]).unwrap_or(if watched { 100.0 } else { 0.0 });
    let title = if json_truthy(&record["title"]) {
        json_text(&record["title"])
    } else {
        Cow::Borrowed(id)
    };
    let title = if title.trim().is_empty() {
        id
    } else {
        title.trim()
    };
    Some(WatchProgress {
        media_id: media_id(kind, id),
        kind,
        title: title.to_owned(),
        season: (kind != MediaKind::Movie)
            .then(|| json_index(&record["season"]))
            .flatten(),
        episode: (kind != MediaKind::Movie)
            .then(|| json_index(&record["episode"]))
            .flatten(),
        position_secs: json_number(&record["position_secs"]).unwrap_or_default(),
        duration_secs: json_number(&record["duration_secs"]),
        percent: percent.clamp(0.0, 100.0) as f32,
        watched: watched || percent >= 95.0,
        last_played: if let Some(raw) = record["last_played"].as_str() {
            text_timestamp(raw)
        } else {
            json_number(&record["last_played"]).map_or(DateTime::UNIX_EPOCH, |n| epoch(n as i64))
        },
    })
}

async fn load_redlight(path: &Path) -> Result<History> {
    let path = path
        .canonicalize()
        .context("could not locate Red Light watched.db")?;
    if !path.is_file() {
        bail!("Red Light watched.db must be a regular file");
    }
    let path = path
        .to_str()
        .context("Red Light database path must be UTF-8")?;
    let conn = SqliteConnection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .context("could not open Red Light database read-only")?;
    let mut history = History::default();
    const QUERIES: [(bool, &str); 2] = [
        (
            true,
            "SELECT db_type, media_id, season, episode, last_played, title, NULL, NULL FROM watched",
        ),
        (
            false,
            "SELECT db_type, media_id, season, episode, last_played, title, resume_point, curr_time FROM progress",
        ),
    ];
    for (watched, query) in QUERIES {
        let mut stmt = conn
            .prepare(query)
            .context("could not read Red Light tables")?;
        let mut rows = stmt.query([]).context("could not read Red Light tables")?;
        while let Some(row) = rows.next().context("could not read Red Light row")? {
            history.add(redlight_item(row, watched)?);
        }
    }
    Ok(history)
}

fn redlight_item(row: &rusqlite::Row<'_>, watched: bool) -> Result<Option<WatchProgress>> {
    let db_type = sql_text(row.get_ref(0)?);
    let kind = match db_type.as_deref() {
        Some("movie") => MediaKind::Movie,
        Some("episode" | "tvshow") => MediaKind::Series,
        _ => return Ok(None),
    };
    let Some(id) = sql_text(row.get_ref(1)?).filter(|id| !id.trim().is_empty()) else {
        return Ok(None);
    };
    let title = sql_text(row.get_ref(5)?).filter(|title| !title.trim().is_empty());
    let (season, episode) = if kind == MediaKind::Movie {
        (None, None)
    } else {
        (sql_index(row.get_ref(2)?), sql_index(row.get_ref(3)?))
    };
    let percent = if watched {
        100.0
    } else {
        let raw = sql_number(row.get_ref(6)?).unwrap_or_default();
        if 0.0 < raw && raw <= 1.0 {
            raw * 100.0
        } else {
            raw
        }
    };
    let last_played =
        sql_text(row.get_ref(4)?).map_or(DateTime::UNIX_EPOCH, |ts| text_timestamp(&ts));
    Ok(Some(WatchProgress {
        media_id: media_id(kind, id.trim()),
        kind,
        title: title.unwrap_or(id),
        season,
        episode,
        position_secs: sql_number(row.get_ref(7)?).unwrap_or_default(),
        duration_secs: None,
        percent: percent.clamp(0.0, 100.0) as f32,
        watched: watched || percent >= 95.0,
        last_played,
    }))
}

fn media_id(kind: MediaKind, raw: &str) -> String {
    if raw.contains(':') {
        return raw.to_owned();
    }
    let prefix = if kind == MediaKind::Movie {
        "movie"
    } else {
        "series"
    };
    format!("{prefix}:{raw}")
}

fn json_text(value: &Value) -> Cow<'_, str> {
    match value {
        Value::String(text) => Cow::Borrowed(text),
        Value::Null => Cow::Borrowed("None"),
        Value::Bool(true) => Cow::Borrowed("True"),
        Value::Bool(false) => Cow::Borrowed("False"),
        value => Cow::Owned(value.to_string()),
    }
}

fn json_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64().is_some_and(|n| n != 0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
    }
}

fn sql_text(value: Sql<'_>) -> Option<String> {
    match value {
        Sql::Text(bytes) => std::str::from_utf8(bytes).ok().map(str::to_owned),
        Sql::Integer(value) => Some(value.to_string()),
        Sql::Real(value) => Some(format!("{value:?}")),
        _ => None,
    }
}

fn json_number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|value| value.is_finite())
}

fn sql_number(value: Sql<'_>) -> Option<f64> {
    match value {
        Sql::Real(value) => Some(value),
        Sql::Integer(value) => Some(value as f64),
        Sql::Text(bytes) => std::str::from_utf8(bytes).ok()?.trim().parse().ok(),
        _ => None,
    }
    .filter(|value| value.is_finite())
}

fn json_index(value: &Value) -> Option<u16> {
    match value {
        Value::String(value) => value.trim().parse().ok(),
        Value::Number(value) => rounded_index(value.as_f64()?),
        _ => None,
    }
}

fn sql_index(value: Sql<'_>) -> Option<u16> {
    match value {
        Sql::Text(bytes) => std::str::from_utf8(bytes).ok()?.trim().parse().ok(),
        Sql::Integer(value) => value.try_into().ok(),
        Sql::Real(value) => rounded_index(value),
        _ => None,
    }
}

fn rounded_index(value: f64) -> Option<u16> {
    let rounded = value.round_ties_even();
    (value >= 0.0 && rounded <= f64::from(u16::MAX)).then_some(rounded as u16)
}

fn text_timestamp(raw: &str) -> DateTime<Utc> {
    let raw = raw.trim();
    if let Ok(date) = DateTime::parse_from_rfc3339(raw) {
        return date.to_utc();
    }
    for pattern in ["%Y-%m-%dT%H:%M:%S%.f%#z", "%Y-%m-%d %H:%M:%S%.f%#z"] {
        if let Ok(date) = DateTime::parse_from_str(raw, pattern) {
            return date.to_utc();
        }
    }
    for pattern in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f"] {
        if let Ok(date) = NaiveDateTime::parse_from_str(raw, pattern) {
            return date.and_utc();
        }
    }
    if let Ok(date) = NaiveDate::parse_from_str(raw, "%Y-%m-%d")
        && let Some(midnight) = date.and_hms_opt(0, 0, 0)
    {
        return midnight.and_utc();
    }
    raw.parse::<i64>().map_or(DateTime::UNIX_EPOCH, epoch)
}

fn epoch(secs: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(secs, 0).unwrap_or(DateTime::UNIX_EPOCH)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_legacy_dates_and_defaults_to_the_epoch() {
        for value in [
            "1704067200",
            "2024-01-01",
            "2024-01-01 00:00:00",
            "2024-01-01T02:00:00+02:00",
        ] {
            assert_eq!(
                text_timestamp(value).to_rfc3339(),
                "2024-01-01T00:00:00+00:00"
            );
        }
        assert_eq!(text_timestamp("invalid"), DateTime::UNIX_EPOCH);
    }

    #[test]
    fn newest_record_wins_even_after_a_watched_record() {
        let mut history = History::default();
        for (title, last_played, watched) in [
            ("First", 2, true),
            ("Older", 1, true),
            ("New resume", 3, false),
        ] {
            history.add(json_item(&json!({
                "kind": "series", "media_id": "one", "season": 1, "episode": 2,
                "title": title, "last_played": last_played, "watched": watched,
                "position_secs": "7", "duration_secs": 90,
            })));
        }
        let (_, item) = history.merged.values().next().unwrap();
        assert_eq!(history.merged.len(), 1);
        assert_eq!(item.title, "New resume");
        assert_eq!(item.duration_secs, Some(90.0));
        assert_eq!(item.position_secs, 7.0);
        assert!(!item.watched);
    }
}
