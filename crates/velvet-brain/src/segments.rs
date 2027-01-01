//! File-local structural timelines with locally synced IntroDB snapshots and
//! separately cached AniSkip markers.
//! Contains data from IntroDB (introdb.app), available under the ODbL.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use chrono::{DateTime, Utc};
use flate2::read::MultiGzDecoder;
use reqwest::{StatusCode, header};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::time::{Instant, timeout_at};
use velvet_db::{EpisodeHint, Resolution};
use velvet_proto::timeline::{TimelineInput, TimelineMarker};
use velvet_proto::{
    AliasSpan, AliasState, EpisodeSegmentsResponse, SegmentKind, SegmentSource, SkipSegment,
};

use crate::local::overlay::EpisodeIdentity;
use crate::{BrainState, episode_map};

const INTRODB_DATA_ORIGIN: &str = "https://data.introdb.app";
const ANISKIP_ORIGIN: &str = "https://api.aniskip.com";
const INTRODB_MANIFEST_FILE: &str = "manifest.json";
const INTRODB_SEGMENTS_ENTRY: &str = "segments.csv.gz";
const INTRODB_SCHEMA_VERSION: u32 = 1;

const MAX_EPISODE_DURATION_MS: u64 = 86_400_000;
const _: () = assert!(MAX_EPISODE_DURATION_MS <= u32::MAX as u64);
const DURATION_GUARD_MS: u64 = 15_000;
const EOF_TOLERANCE_MS: u64 = 250;
const MAX_ANISKIP_PER_MINUTE: usize = 90;
const CACHE_SLOTS: u16 = 2048;
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(3);
const UPSTREAM_TIMEOUT: Duration = Duration::from_millis(2500);
const MANIFEST_TIMEOUT: Duration = Duration::from_secs(5);
const SNAPSHOT_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_BODY_BYTES: usize = 64 * 1024;
const MAX_MANIFEST_BYTES: usize = 64 * 1024;
const MAX_SNAPSHOT_GZIP_BYTES: usize = 16 * 1024 * 1024;
const MAX_SNAPSHOT_CSV_BYTES: usize = 128 * 1024 * 1024;
const MAX_SNAPSHOT_ROWS: usize = 2_000_000;
const MAX_CSV_LINE_BYTES: usize = 4 * 1024;
const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;
const SNAPSHOT_REFRESH_INTERVAL_SECS: u64 = DAY;
const SNAPSHOT_FAILURE_BACKOFF: Duration = Duration::from_secs(5 * 60);
const SNAPSHOT_BG_RETRY_DELAY: Duration = Duration::from_secs(15 * 60);
const FAILURE_BACKOFF: Duration = Duration::from_secs(30);
const DEFAULT_COOLDOWN: Duration = Duration::from_secs(60);
const MAX_COOLDOWN: Duration = Duration::from_secs(HOUR);
const MAX_EPISODE_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;

const KIND_RECAP: u8 = 0;
const KIND_INTRO: u8 = 1;
const KIND_CREDITS: u8 = 2;
const KIND_POST_CREDITS: u8 = 3;

type SegmentsFlightRx = watch::Receiver<Option<EpisodeSegmentsResponse>>;

pub(crate) struct SegmentService {
    aniskip_client: reqwest::Client,
    aniskip_origin: String,
    aniskip: Mutex<AniSkipState>,
    episode_in_flight: Mutex<HashMap<TmdbEpisode, SegmentsFlightRx>>,
    introdb: Arc<IntroDbStore>,
}

#[derive(Default)]
struct AniSkipState {
    in_flight: HashMap<String, SegmentsFlightRx>,
    failures: HashMap<String, Instant>,
    cooldown: Option<Instant>,
    starts: VecDeque<Instant>,
}

struct IntroDbStore {
    client: reqwest::Client,
    origin: String,
    cache_dir: PathBuf,
    state: RwLock<IntroDbState>,
    load_lock: tokio::sync::Mutex<()>,
    sync: Mutex<IntroDbSyncState>,
}

#[derive(Default)]
struct IntroDbState {
    loaded: bool,
    snapshot: Option<Arc<IntroDbSnapshot>>,
    checked_at: Option<DateTime<Utc>>,
}

#[derive(Default)]
struct IntroDbSyncState {
    in_flight: Option<watch::Receiver<Option<Result<SyncOutcome, SyncError>>>>,
    next_retry_at: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SyncOutcome {
    Updated,
    Unchanged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SyncError {
    Transient,
    RateLimited(Duration),
    InvalidData,
}

struct IntroDbSnapshot {
    manifest: CachedManifest,
    rows: Vec<SnapshotRow>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SnapshotRow {
    imdb_num: u64,
    start_ms: u32,
    end_ms: u32,
    season: u16,
    episode: u16,
    kind: u8,
    is_movie: bool,
}

impl SnapshotRow {
    fn sort_key(&self) -> (u64, bool, u16, u16, u8, u32, u32) {
        (
            self.imdb_num,
            self.is_movie,
            self.season,
            self.episode,
            self.kind,
            self.start_ms,
            self.end_ms,
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct CachedManifest {
    schema_version: u32,
    generated_at: String,
    checked_at: DateTime<Utc>,
    license: String,
    attribution: String,
    file_name: String,
    rows: u64,
    bytes: u64,
    sha256: String,
}

#[derive(Debug, Deserialize)]
struct RemoteManifest {
    schema_version: u32,
    generated_at: String,
    license: String,
    attribution: String,
    files: Vec<RemoteManifestFile>,
}

#[derive(Debug, Deserialize)]
struct RemoteManifestFile {
    name: String,
    rows: u64,
    bytes: u64,
    sha256: String,
}

struct ValidatedManifest {
    schema_version: u32,
    generated_at: String,
    license: String,
    attribution: String,
    rows: u64,
    bytes: u64,
    sha256: String,
}

impl ValidatedManifest {
    fn into_cached(self, checked_at: DateTime<Utc>) -> CachedManifest {
        CachedManifest {
            schema_version: self.schema_version,
            generated_at: self.generated_at,
            checked_at,
            license: self.license,
            attribution: self.attribution,
            file_name: INTRODB_SEGMENTS_ENTRY.to_owned(),
            rows: self.rows,
            bytes: self.bytes,
            sha256: self.sha256,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct CacheEntry {
    response: EpisodeSegmentsResponse,
    confirmed_absent: bool,
}

impl CacheEntry {
    fn ttl(&self) -> u64 {
        if self.is_positive() {
            7 * DAY
        } else if self.confirmed_absent {
            DAY
        } else {
            6 * HOUR
        }
    }

    fn can_serve_stale(&self, updated_at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
        self.is_positive() && velvet_db::is_fresh(updated_at, now, 30 * DAY)
    }

    fn is_positive(&self) -> bool {
        !self.response.segments.is_empty() || !self.response.timeline.is_empty()
    }
}

enum FetchError {
    Transient,
    RateLimited(Duration),
}

impl SegmentService {
    pub(crate) fn new(data_dir: &Path) -> reqwest::Result<Self> {
        Self::with_origins(data_dir, INTRODB_DATA_ORIGIN, ANISKIP_ORIGIN)
    }

    #[cfg(test)]
    fn with_origin(data_dir: &Path, origin: &str) -> reqwest::Result<Self> {
        Self::with_origins(data_dir, origin, origin)
    }

    fn with_origins(
        data_dir: &Path,
        introdb_origin: &str,
        aniskip_origin: &str,
    ) -> reqwest::Result<Self> {
        let aniskip_client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(UPSTREAM_TIMEOUT)
            .connect_timeout(Duration::from_secs(1))
            .user_agent(concat!("Velvet/", env!("VELVET_VERSION")))
            .build()?;
        let introdb_client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .user_agent(concat!("Velvet/", env!("VELVET_VERSION")))
            .build()?;
        let introdb = Arc::new(IntroDbStore {
            client: introdb_client,
            origin: introdb_origin.trim_end_matches('/').to_owned(),
            cache_dir: introdb_cache_dir(data_dir),
            state: RwLock::default(),
            load_lock: tokio::sync::Mutex::new(()),
            sync: Mutex::default(),
        });
        Ok(Self {
            aniskip_client,
            aniskip_origin: aniskip_origin.trim_end_matches('/').to_owned(),
            aniskip: Mutex::default(),
            episode_in_flight: Mutex::default(),
            introdb,
        })
    }

    /// Spawn the background IntroDB bulk snapshot refresher when online
    /// segment lookups are enabled.
    pub(crate) fn spawn_introdb_sync(&self, enabled: bool) -> Option<tokio::task::AbortHandle> {
        if !enabled {
            return None;
        }
        let store = Arc::clone(&self.introdb);
        Some(
            tokio::spawn(async move {
                store.ensure_loaded().await;
                loop {
                    let sleep_for = match store.fresh_remaining(Utc::now()) {
                        Some(remaining) => remaining.max(Duration::from_secs(60)),
                        None => match store.sync_now(false).await {
                            Ok(_) => Duration::from_secs(SNAPSHOT_REFRESH_INTERVAL_SECS),
                            Err(SyncError::RateLimited(delay)) => {
                                delay.clamp(Duration::from_secs(60), MAX_COOLDOWN)
                            }
                            Err(_) => SNAPSHOT_BG_RETRY_DELAY,
                        },
                    };
                    tokio::time::sleep(sleep_for).await;
                }
            })
            .abort_handle(),
        )
    }

    async fn fetch_aniskip(
        &self,
        mal_id: u64,
        episode: u32,
        seconds: u64,
    ) -> Result<CacheEntry, FetchError> {
        let response = self
            .aniskip_client
            .get(format!(
                "{}/v2/skip-times/{mal_id}/{episode}",
                self.aniskip_origin
            ))
            .query(&["op", "ed", "recap", "mixed-op", "mixed-ed"].map(|kind| ("types[]", kind)))
            .query(&[("episodeLength", seconds)])
            .send()
            .await
            .map_err(|_| FetchError::Transient)?;
        let absent = response.status() == StatusCode::NOT_FOUND;
        let body = upstream_body(response, absent, MAX_BODY_BYTES).await?;
        parse_aniskip(&body, absent).ok_or(FetchError::Transient)
    }

    fn refresh_aniskip(
        &self,
        key: String,
        refresh: impl FnOnce(watch::Sender<Option<EpisodeSegmentsResponse>>),
    ) -> Option<watch::Receiver<Option<EpisodeSegmentsResponse>>> {
        let mut aniskip = self.aniskip.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(active) = aniskip.in_flight.get(&key) {
            return Some(active.clone());
        }
        let now = Instant::now();
        aniskip.failures.retain(|_, until| *until > now);
        if aniskip.cooldown.is_some_and(|until| until > now)
            || aniskip.in_flight.len() >= 64
            || aniskip.failures.contains_key(&key)
        {
            return None;
        }
        while aniskip
            .starts
            .front()
            .is_some_and(|start| now - *start >= Duration::from_secs(60))
        {
            aniskip.starts.pop_front();
        }
        if aniskip.starts.len() == MAX_ANISKIP_PER_MINUTE {
            return None;
        }
        aniskip.starts.push_back(now);
        let (sender, receiver) = watch::channel(None);
        aniskip.in_flight.insert(key, receiver.clone());
        refresh(sender);
        Some(receiver)
    }

    fn finish_aniskip_refresh(&self, key: String, outcome: Result<(), FetchError>) {
        let mut aniskip = self.aniskip.lock().unwrap_or_else(|e| e.into_inner());
        aniskip.in_flight.remove(&key);
        let now = Instant::now();
        match outcome {
            Ok(()) => {}
            Err(FetchError::Transient) => {
                aniskip.failures.insert(key, now + FAILURE_BACKOFF);
            }
            Err(FetchError::RateLimited(delay)) => {
                let until = now + delay.min(MAX_COOLDOWN);
                aniskip.cooldown =
                    Some(aniskip.cooldown.map_or(until, |current| current.max(until)));
            }
        }
    }

    fn begin_episode(
        &self,
        key: TmdbEpisode,
        start: impl FnOnce(watch::Sender<Option<EpisodeSegmentsResponse>>),
    ) -> watch::Receiver<Option<EpisodeSegmentsResponse>> {
        let mut in_flight = self
            .episode_in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(active) = in_flight.get(&key) {
            return active.clone();
        }
        let (sender, receiver) = watch::channel(None);
        in_flight.insert(key, receiver.clone());
        start(sender);
        receiver
    }

    fn finish_episode(&self, key: &TmdbEpisode) {
        let mut in_flight = self
            .episode_in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        in_flight.remove(key);
    }
}

pub(crate) fn introdb_cache_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("cache").join("introdb")
}

fn snapshot_filename(sha256: &str) -> String {
    format!("segments-{sha256}.csv.gz")
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
    hex::encode(digest.as_ref())
}

fn normalize_sha256(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(trimmed.to_ascii_lowercase())
}

fn parse_imdb_num(imdb_id: &str) -> Option<u64> {
    if !episode_map::is_valid_imdb_id(imdb_id) {
        return None;
    }
    imdb_id.strip_prefix("tt")?.parse::<u64>().ok()
}

fn validate_remote_manifest(body: &[u8]) -> Option<ValidatedManifest> {
    let manifest: RemoteManifest = serde_json::from_slice(body).ok()?;
    if manifest.schema_version != INTRODB_SCHEMA_VERSION {
        return None;
    }
    DateTime::parse_from_rfc3339(manifest.generated_at.trim()).ok()?;
    if manifest.license.trim().is_empty() || manifest.attribution.trim().is_empty() {
        return None;
    }
    let mut matched = None;
    for file in manifest.files {
        if file.name == INTRODB_SEGMENTS_ENTRY {
            if matched.is_some() {
                return None;
            }
            matched = Some(file);
        }
    }
    let file = matched?;
    if file.bytes == 0
        || file.bytes > MAX_SNAPSHOT_GZIP_BYTES as u64
        || file.rows > MAX_SNAPSHOT_ROWS as u64
    {
        return None;
    }
    let sha256 = normalize_sha256(&file.sha256)?;
    Some(ValidatedManifest {
        schema_version: manifest.schema_version,
        generated_at: manifest.generated_at.trim().to_owned(),
        license: manifest.license.trim().to_owned(),
        attribution: manifest.attribution.trim().to_owned(),
        rows: file.rows,
        bytes: file.bytes,
        sha256,
    })
}

fn validate_cached_manifest(manifest: &CachedManifest) -> bool {
    manifest.schema_version == INTRODB_SCHEMA_VERSION
        && manifest.file_name == INTRODB_SEGMENTS_ENTRY
        && DateTime::parse_from_rfc3339(manifest.generated_at.trim()).is_ok()
        && !manifest.license.trim().is_empty()
        && !manifest.attribution.trim().is_empty()
        && manifest.bytes > 0
        && manifest.bytes <= MAX_SNAPSHOT_GZIP_BYTES as u64
        && manifest.rows <= MAX_SNAPSHOT_ROWS as u64
        && normalize_sha256(&manifest.sha256).as_deref() == Some(manifest.sha256.as_str())
}

struct LimitedReader<R> {
    inner: R,
    remaining: u64,
}

impl<R> LimitedReader<R> {
    fn new(inner: R, limit: usize) -> Self {
        Self {
            inner,
            remaining: limit as u64,
        }
    }
}

impl<R: Read> Read for LimitedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let max_read = (buf.len() as u64).min(self.remaining.saturating_add(1)) as usize;
        let n = self.inner.read(&mut buf[..max_read])?;
        if n as u64 > self.remaining {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "decompressed IntroDB snapshot exceeds byte cap",
            ));
        }
        self.remaining -= n as u64;
        Ok(n)
    }
}

fn read_bounded_line(
    reader: &mut impl BufRead,
    buf: &mut Vec<u8>,
    max_len: usize,
) -> io::Result<Option<String>> {
    buf.clear();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        let (take, done) = match available.iter().position(|&b| b == b'\n') {
            Some(pos) => (pos + 1, true),
            None => (available.len(), false),
        };
        if buf.len().saturating_add(take) > max_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "IntroDB CSV line exceeds length limit",
            ));
        }
        buf.extend_from_slice(&available[..take]);
        reader.consume(take);
        if done {
            break;
        }
    }
    let mut line = String::from_utf8(std::mem::take(buf)).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidData, "IntroDB CSV is not valid UTF-8")
    })?;
    while line.ends_with(['\n', '\r']) {
        line.pop();
    }
    Ok(Some(line))
}

fn split_csv_fields(line: &str, out: &mut Vec<String>) -> bool {
    out.clear();
    if !line.contains('"') {
        out.extend(line.split(',').map(str::to_owned));
        return true;
    }
    let bytes = line.as_bytes();
    let mut i = 0;
    loop {
        if i < bytes.len() && bytes[i] == b'"' {
            i += 1;
            let mut field = String::new();
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == b'"' {
                    if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                        field.push('"');
                        i += 2;
                    } else {
                        i += 1;
                        closed = true;
                        break;
                    }
                } else {
                    let ch = line[i..].chars().next().unwrap();
                    field.push(ch);
                    i += ch.len_utf8();
                }
            }
            if !closed {
                return false;
            }
            out.push(field);
            if i == bytes.len() {
                return true;
            }
            if bytes[i] != b',' {
                return false;
            }
            i += 1;
        } else {
            let start = i;
            while i < bytes.len() && bytes[i] != b',' {
                if bytes[i] == b'"' {
                    return false;
                }
                i += 1;
            }
            out.push(line[start..i].to_owned());
            if i == bytes.len() {
                return true;
            }
            i += 1;
        }
    }
}

struct CsvColumns {
    imdb_id: usize,
    is_movie: usize,
    season: usize,
    episode: usize,
    segment: usize,
    start_ms: usize,
    end_ms: usize,
    min_columns: usize,
}

fn parse_csv_header(raw_header: &str) -> Option<CsvColumns> {
    let header = raw_header.strip_prefix('\u{feff}').unwrap_or(raw_header);
    let mut fields = Vec::new();
    if !split_csv_fields(header, &mut fields) {
        return None;
    }
    let mut imdb_id = None;
    let mut is_movie = None;
    let mut season = None;
    let mut episode = None;
    let mut segment = None;
    let mut start_ms = None;
    let mut end_ms = None;
    for (idx, name) in fields.iter().enumerate() {
        let slot = match name.trim() {
            "imdb_id" => &mut imdb_id,
            "is_movie" => &mut is_movie,
            "season" => &mut season,
            "episode" => &mut episode,
            "segment" => &mut segment,
            "start_ms" => &mut start_ms,
            "end_ms" => &mut end_ms,
            _ => continue,
        };
        if slot.replace(idx).is_some() {
            return None;
        }
    }
    let cols = CsvColumns {
        imdb_id: imdb_id?,
        is_movie: is_movie?,
        season: season?,
        episode: episode?,
        segment: segment?,
        start_ms: start_ms?,
        end_ms: end_ms?,
        min_columns: 0,
    };
    let max_idx = [
        cols.imdb_id,
        cols.is_movie,
        cols.season,
        cols.episode,
        cols.segment,
        cols.start_ms,
        cols.end_ms,
    ]
    .into_iter()
    .max()?;
    Some(CsvColumns {
        min_columns: max_idx + 1,
        ..cols
    })
}

fn parse_bool_field(raw: &str) -> Option<bool> {
    match raw.trim() {
        "t" | "true" | "1" => Some(true),
        "f" | "false" | "0" => Some(false),
        _ => None,
    }
}

fn parse_segment_kind(raw: &str) -> Option<u8> {
    match raw.trim() {
        "recap" => Some(KIND_RECAP),
        "intro" => Some(KIND_INTRO),
        "outro" => Some(KIND_CREDITS),
        "post-credits" | "post_credits" => Some(KIND_POST_CREDITS),
        _ => None,
    }
}

fn parse_csv_row<'a>(
    fields: impl IntoIterator<Item = &'a str>,
    cols: &CsvColumns,
) -> Option<SnapshotRow> {
    let mut imdb_raw = None;
    let mut is_movie_raw = None;
    let mut season_raw = None;
    let mut episode_raw = None;
    let mut segment_raw = None;
    let mut start_raw = None;
    let mut end_raw = None;
    for (idx, field) in fields.into_iter().enumerate() {
        if idx == cols.imdb_id {
            imdb_raw = Some(field);
        } else if idx == cols.is_movie {
            is_movie_raw = Some(field);
        } else if idx == cols.season {
            season_raw = Some(field);
        } else if idx == cols.episode {
            episode_raw = Some(field);
        } else if idx == cols.segment {
            segment_raw = Some(field);
        } else if idx == cols.start_ms {
            start_raw = Some(field);
        } else if idx == cols.end_ms {
            end_raw = Some(field);
        }
        if idx + 1 >= cols.min_columns {
            break;
        }
    }
    let imdb_num = parse_imdb_num(imdb_raw?.trim())?;
    let is_movie = parse_bool_field(is_movie_raw?)?;
    let season = season_raw?.trim().parse::<u16>().ok()?;
    let episode = episode_raw?.trim().parse::<u16>().ok()?;
    if is_movie {
        if season != 0 || episode != 0 {
            return None;
        }
    } else if episode == 0 {
        return None;
    }
    let kind = parse_segment_kind(segment_raw?)?;
    let start_ms = start_raw?.trim().parse::<u64>().ok()?;
    if start_ms > MAX_EPISODE_DURATION_MS {
        return None;
    }
    let end_trimmed = end_raw?.trim();
    let end_ms = if end_trimmed.is_empty() {
        if kind == KIND_CREDITS && start_ms > 0 {
            start_ms
        } else {
            return None;
        }
    } else {
        let parsed = end_trimmed.parse::<u64>().ok()?;
        if parsed > MAX_EPISODE_DURATION_MS {
            return None;
        }
        if start_ms < parsed {
            parsed
        } else if kind == KIND_CREDITS && start_ms > 0 && start_ms == parsed {
            start_ms
        } else {
            return None;
        }
    };
    Some(SnapshotRow {
        imdb_num,
        start_ms: start_ms as u32,
        end_ms: end_ms as u32,
        season,
        episode,
        kind,
        is_movie,
    })
}

fn parse_snapshot_gzip(gz_bytes: &[u8], expected_rows: u64) -> Result<Vec<SnapshotRow>, SyncError> {
    parse_snapshot_gzip_with_limits(
        gz_bytes,
        expected_rows,
        MAX_SNAPSHOT_CSV_BYTES,
        MAX_SNAPSHOT_ROWS,
    )
}

fn parse_snapshot_gzip_with_limits(
    gz_bytes: &[u8],
    expected_rows: u64,
    max_csv_bytes: usize,
    max_rows: usize,
) -> Result<Vec<SnapshotRow>, SyncError> {
    if gz_bytes.len() < 2 || gz_bytes[0] != 0x1f || gz_bytes[1] != 0x8b {
        return Err(SyncError::InvalidData);
    }
    let decoder = MultiGzDecoder::new(gz_bytes);
    let limited = LimitedReader::new(decoder, max_csv_bytes);
    let mut reader = BufReader::new(limited);
    let mut line_buf = Vec::with_capacity(256);

    let Some(header_line) = read_bounded_line(&mut reader, &mut line_buf, MAX_CSV_LINE_BYTES)
        .map_err(|_| SyncError::InvalidData)?
    else {
        return Err(SyncError::InvalidData);
    };
    let cols = parse_csv_header(&header_line).ok_or(SyncError::InvalidData)?;

    let capacity = usize::try_from(expected_rows).unwrap_or(0).min(max_rows);
    let mut rows = Vec::with_capacity(capacity);
    let mut raw_data_lines = 0usize;
    let mut owned_fields = Vec::with_capacity(12);

    while let Some(line) = read_bounded_line(&mut reader, &mut line_buf, MAX_CSV_LINE_BYTES)
        .map_err(|_| SyncError::InvalidData)?
    {
        if line.trim().is_empty() {
            continue;
        }
        raw_data_lines += 1;
        if raw_data_lines > max_rows {
            return Err(SyncError::InvalidData);
        }
        let parsed = if !line.contains('"') {
            parse_csv_row(line.split(','), &cols)
        } else if split_csv_fields(&line, &mut owned_fields) {
            parse_csv_row(owned_fields.iter().map(String::as_str), &cols)
        } else {
            None
        };
        if let Some(row) = parsed {
            rows.push(row);
        }
    }
    if expected_rows > 0 && raw_data_lines == 0 {
        return Err(SyncError::InvalidData);
    }
    rows.sort_unstable_by_key(SnapshotRow::sort_key);
    rows.dedup();
    Ok(rows)
}

impl IntroDbSnapshot {
    fn contains_imdb(&self, imdb_id: &str) -> bool {
        let Some(imdb_num) = parse_imdb_num(imdb_id) else {
            return false;
        };
        let idx = self.rows.partition_point(|row| row.imdb_num < imdb_num);
        self.rows
            .get(idx)
            .is_some_and(|row| row.imdb_num == imdb_num)
    }

    fn lookup_episode(&self, imdb_id: &str, season: u16, episode: u16) -> EpisodeSegmentsResponse {
        self.lookup_key(imdb_id, false, season, episode)
    }

    #[cfg(test)]
    fn lookup_movie(&self, imdb_id: &str) -> EpisodeSegmentsResponse {
        self.lookup_key(imdb_id, true, 0, 0)
    }

    fn lookup_key(
        &self,
        imdb_id: &str,
        is_movie: bool,
        season: u16,
        episode: u16,
    ) -> EpisodeSegmentsResponse {
        let Some(imdb_num) = parse_imdb_num(imdb_id) else {
            return EpisodeSegmentsResponse::default();
        };
        let target = (imdb_num, is_movie, season, episode);
        let start = self
            .rows
            .partition_point(|row| (row.imdb_num, row.is_movie, row.season, row.episode) < target);
        let mut segments = Vec::new();
        let mut timeline = Vec::new();
        let mut outro_start_ms = None;
        let mut has_recap = false;
        let mut has_intro = false;

        for row in &self.rows[start..] {
            if (row.imdb_num, row.is_movie, row.season, row.episode) != target {
                break;
            }
            let start_ms = u64::from(row.start_ms);
            let end_ms = u64::from(row.end_ms);
            match row.kind {
                KIND_RECAP if start_ms < end_ms => {
                    if !has_recap {
                        has_recap = true;
                        segments.push(SkipSegment {
                            kind: SegmentKind::Recap,
                            source: SegmentSource::IntroDb,
                            start_ms,
                            end_ms,
                        });
                    } else {
                        timeline.push(marker(
                            SegmentKind::Recap,
                            SegmentSource::IntroDb,
                            start_ms,
                            end_ms,
                            None,
                            false,
                        ));
                    }
                }
                KIND_INTRO if start_ms < end_ms => {
                    if !has_intro {
                        has_intro = true;
                        segments.push(SkipSegment {
                            kind: SegmentKind::Intro,
                            source: SegmentSource::IntroDb,
                            start_ms,
                            end_ms,
                        });
                    } else {
                        timeline.push(marker(
                            SegmentKind::Intro,
                            SegmentSource::IntroDb,
                            start_ms,
                            end_ms,
                            None,
                            false,
                        ));
                    }
                }
                KIND_CREDITS => {
                    if start_ms < end_ms {
                        timeline.push(marker(
                            SegmentKind::Credits,
                            SegmentSource::IntroDb,
                            start_ms,
                            end_ms,
                            None,
                            false,
                        ));
                    } else if start_ms > 0 && outro_start_ms.is_none() {
                        outro_start_ms = Some(start_ms);
                    }
                }
                KIND_POST_CREDITS if start_ms < end_ms => {
                    timeline.push(marker(
                        SegmentKind::PostCredits,
                        SegmentSource::IntroDb,
                        start_ms,
                        end_ms,
                        None,
                        false,
                    ));
                }
                _ => {}
            }
        }
        EpisodeSegmentsResponse {
            segments,
            outro_start_ms,
            timeline,
            ..Default::default()
        }
    }
}

fn load_snapshot_from_disk(cache_dir: &Path) -> Option<IntroDbSnapshot> {
    let manifest_path = cache_dir.join(INTRODB_MANIFEST_FILE);
    let raw_manifest = match fs::read(&manifest_path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return None,
        Err(err) => {
            tracing::warn!(error = %err, path = %manifest_path.display(), "failed to read cached IntroDB manifest");
            return None;
        }
    };
    let manifest: CachedManifest = match serde_json::from_slice(&raw_manifest) {
        Ok(m) if validate_cached_manifest(&m) => m,
        _ => {
            tracing::warn!(path = %manifest_path.display(), "ignoring invalid cached IntroDB manifest");
            return None;
        }
    };
    let snapshot_path = cache_dir.join(snapshot_filename(&manifest.sha256));
    let meta = match fs::metadata(&snapshot_path) {
        Ok(meta) => meta,
        Err(err) => {
            tracing::warn!(error = %err, path = %snapshot_path.display(), "cached IntroDB snapshot file missing");
            return None;
        }
    };
    if meta.len() != manifest.bytes || meta.len() > MAX_SNAPSHOT_GZIP_BYTES as u64 {
        tracing::warn!(path = %snapshot_path.display(), "cached IntroDB snapshot size mismatch");
        return None;
    }
    let gz_bytes = match fs::read(&snapshot_path) {
        Ok(bytes) => bytes,
        Err(err) => {
            tracing::warn!(error = %err, path = %snapshot_path.display(), "failed to read cached IntroDB snapshot");
            return None;
        }
    };
    if gz_bytes.len() as u64 != manifest.bytes || sha256_hex(&gz_bytes) != manifest.sha256 {
        tracing::warn!(path = %snapshot_path.display(), "cached IntroDB snapshot SHA-256 mismatch");
        return None;
    }
    let rows = match parse_snapshot_gzip(&gz_bytes, manifest.rows) {
        Ok(rows) => rows,
        Err(_) => {
            tracing::warn!(path = %snapshot_path.display(), "cached IntroDB snapshot failed gzip/CSV validation");
            return None;
        }
    };
    cleanup_stale_cache_files(cache_dir, &manifest.sha256);
    Some(IntroDbSnapshot { manifest, rows })
}

fn persist_snapshot_atomic(
    cache_dir: &Path,
    manifest: &CachedManifest,
    gz_bytes: &[u8],
) -> anyhow::Result<()> {
    let manifest_bytes = serde_json::to_vec(manifest)?;
    // Publish content-addressed gzip payload first, then atomically swap the
    // manifest pointer so a crash at any point leaves a valid snapshot on disk.
    let snapshot_path = cache_dir.join(snapshot_filename(&manifest.sha256));
    crate::config::write_atomic(&snapshot_path, gz_bytes, false)?;
    let manifest_path = cache_dir.join(INTRODB_MANIFEST_FILE);
    crate::config::write_atomic(&manifest_path, &manifest_bytes, false)?;
    cleanup_stale_cache_files(cache_dir, &manifest.sha256);
    Ok(())
}

fn persist_manifest_only_atomic(cache_dir: &Path, manifest: &CachedManifest) -> anyhow::Result<()> {
    let manifest_bytes = serde_json::to_vec(manifest)?;
    let manifest_path = cache_dir.join(INTRODB_MANIFEST_FILE);
    crate::config::write_atomic(&manifest_path, &manifest_bytes, false)?;
    Ok(())
}

fn cleanup_stale_cache_files(cache_dir: &Path, active_sha256: &str) {
    let keep = snapshot_filename(active_sha256);
    let Ok(entries) = fs::read_dir(cache_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let is_old_snapshot =
            name.starts_with("segments-") && name.ends_with(".csv.gz") && name != keep;
        let is_temp = name.starts_with(".velvet-") && name.ends_with(".tmp");
        if is_old_snapshot || is_temp {
            let _ = fs::remove_file(entry.path());
        }
    }
}

struct SyncFlightGuard {
    store: Arc<IntroDbStore>,
    outcome: Option<Result<SyncOutcome, SyncError>>,
    sender: watch::Sender<Option<Result<SyncOutcome, SyncError>>>,
}

impl SyncFlightGuard {
    fn finish(mut self, outcome: Result<SyncOutcome, SyncError>) {
        self.outcome = Some(outcome);
    }
}

impl Drop for SyncFlightGuard {
    fn drop(&mut self) {
        let outcome = self.outcome.take().unwrap_or(Err(SyncError::Transient));
        self.store.finish_sync(outcome);
        let _ = self.sender.send(Some(outcome));
    }
}

impl IntroDbStore {
    fn current_snapshot(&self) -> (bool, Option<Arc<IntroDbSnapshot>>, Option<DateTime<Utc>>) {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        (guard.loaded, guard.snapshot.clone(), guard.checked_at)
    }

    fn fresh_remaining(&self, now: DateTime<Utc>) -> Option<Duration> {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        let checked_at = guard.checked_at?;
        let _ = guard.snapshot.as_ref()?;
        let age = now.signed_duration_since(checked_at).num_seconds();
        if age < 0 || (age as u64) >= SNAPSHOT_REFRESH_INTERVAL_SECS {
            return None;
        }
        Some(Duration::from_secs(
            SNAPSHOT_REFRESH_INTERVAL_SECS - age as u64,
        ))
    }

    async fn ensure_loaded(&self) -> Option<Arc<IntroDbSnapshot>> {
        let (loaded, snapshot, _) = self.current_snapshot();
        if loaded {
            return snapshot;
        }
        let _load_guard = self.load_lock.lock().await;
        let (loaded, snapshot, _) = self.current_snapshot();
        if loaded {
            return snapshot;
        }
        let cache_dir = self.cache_dir.clone();
        let disk = tokio::task::spawn_blocking(move || load_snapshot_from_disk(&cache_dir))
            .await
            .ok()
            .flatten();
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        guard.loaded = true;
        if guard.snapshot.is_none()
            && let Some(snap) = disk
        {
            guard.checked_at = Some(snap.manifest.checked_at);
            guard.snapshot = Some(Arc::new(snap));
        }
        guard.snapshot.clone()
    }

    async fn snapshot_for_lookup(
        self: &Arc<Self>,
        deadline: Instant,
    ) -> Option<Arc<IntroDbSnapshot>> {
        let (loaded, snapshot, checked_at) = self.current_snapshot();
        let (snapshot, checked_at) = if loaded {
            (snapshot, checked_at)
        } else {
            let _ = timeout_at(deadline, self.ensure_loaded()).await;
            let (_, snapshot, checked_at) = self.current_snapshot();
            (snapshot, checked_at)
        };
        if let Some(snap) = snapshot {
            let fresh = checked_at.is_some_and(|at| {
                velvet_db::is_fresh(at, Utc::now(), SNAPSHOT_REFRESH_INTERVAL_SECS)
            });
            if !fresh {
                // Serve the existing snapshot immediately and refresh in the background.
                let _ = self.start_sync(false);
            }
            return Some(snap);
        }
        // First-ever lookup with no local snapshot: coalesce a single bulk
        // download and wait up to the caller deadline.
        if let Some(mut rx) = self.start_sync(false)
            && rx.borrow().is_none()
        {
            let _ = timeout_at(deadline, rx.changed()).await;
        }
        self.current_snapshot().1
    }

    fn start_sync(
        self: &Arc<Self>,
        force: bool,
    ) -> Option<watch::Receiver<Option<Result<SyncOutcome, SyncError>>>> {
        let mut sync = self.sync.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(active) = &sync.in_flight {
            return Some(active.clone());
        }
        if !force
            && sync
                .next_retry_at
                .is_some_and(|until| until > Instant::now())
        {
            return None;
        }
        let (sender, receiver) = watch::channel(None);
        sync.in_flight = Some(receiver.clone());
        let store = Arc::clone(self);
        tokio::spawn(async move {
            let guard = SyncFlightGuard {
                store: Arc::clone(&store),
                outcome: None,
                sender,
            };
            let outcome = store.execute_sync().await;
            guard.finish(outcome);
        });
        Some(receiver)
    }

    async fn sync_now(self: &Arc<Self>, force: bool) -> Result<SyncOutcome, SyncError> {
        let Some(mut rx) = self.start_sync(force) else {
            return Err(SyncError::Transient);
        };
        if let Some(result) = *rx.borrow() {
            return result;
        }
        if rx.changed().await.is_ok()
            && let Some(result) = *rx.borrow()
        {
            return result;
        }
        Err(SyncError::Transient)
    }

    fn finish_sync(&self, outcome: Result<SyncOutcome, SyncError>) {
        let mut sync = self.sync.lock().unwrap_or_else(|e| e.into_inner());
        sync.in_flight = None;
        let now = Instant::now();
        match outcome {
            Ok(_) => {
                sync.next_retry_at = None;
            }
            Err(SyncError::RateLimited(delay)) => {
                let until = now + delay.min(MAX_COOLDOWN);
                sync.next_retry_at = Some(
                    sync.next_retry_at
                        .map_or(until, |current| current.max(until)),
                );
            }
            Err(SyncError::Transient | SyncError::InvalidData) => {
                sync.next_retry_at = Some(now + SNAPSHOT_FAILURE_BACKOFF);
            }
        }
    }

    async fn execute_sync(&self) -> Result<SyncOutcome, SyncError> {
        let existing = self.ensure_loaded().await;

        let manifest_url = format!("{}/latest/{INTRODB_MANIFEST_FILE}", self.origin);
        let manifest_resp = self
            .client
            .get(&manifest_url)
            .timeout(MANIFEST_TIMEOUT)
            .send()
            .await
            .map_err(|_| SyncError::Transient)?;
        let manifest_bytes = upstream_body(manifest_resp, false, MAX_MANIFEST_BYTES)
            .await
            .map_err(SyncError::from)?;
        let validated = validate_remote_manifest(&manifest_bytes).ok_or(SyncError::InvalidData)?;
        let now = Utc::now();

        if let Some(current) = existing.as_ref()
            && current.manifest.sha256 == validated.sha256
            && current.manifest.bytes == validated.bytes
        {
            let refreshed = validated.into_cached(now);
            let cache_dir = self.cache_dir.clone();
            let refreshed_for_disk = refreshed.clone();
            if let Ok(Err(err)) = tokio::task::spawn_blocking(move || {
                persist_manifest_only_atomic(&cache_dir, &refreshed_for_disk)
            })
            .await
            {
                tracing::warn!(error = %err, "failed to refresh cached IntroDB manifest timestamp");
            }
            let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
            guard.checked_at = Some(now);
            return Ok(SyncOutcome::Unchanged);
        }

        let snapshot_url = format!("{}/latest/{INTRODB_SEGMENTS_ENTRY}", self.origin);
        let snapshot_resp = self
            .client
            .get(&snapshot_url)
            .timeout(SNAPSHOT_DOWNLOAD_TIMEOUT)
            .send()
            .await
            .map_err(|_| SyncError::Transient)?;
        let max_bytes = usize::try_from(validated.bytes)
            .unwrap_or(MAX_SNAPSHOT_GZIP_BYTES)
            .min(MAX_SNAPSHOT_GZIP_BYTES);
        let gz_bytes = upstream_body(snapshot_resp, false, max_bytes)
            .await
            .map_err(SyncError::from)?;

        if gz_bytes.len() as u64 != validated.bytes {
            tracing::warn!(
                expected = validated.bytes,
                actual = gz_bytes.len(),
                "IntroDB snapshot byte length mismatch; keeping previous snapshot"
            );
            return Err(SyncError::InvalidData);
        }

        let cache_dir = self.cache_dir.clone();
        let cached_manifest = validated.into_cached(now);
        let built = tokio::task::spawn_blocking(move || -> Result<IntroDbSnapshot, SyncError> {
            let actual_sha = sha256_hex(&gz_bytes);
            if actual_sha != cached_manifest.sha256 {
                tracing::warn!(
                    expected = %cached_manifest.sha256,
                    actual = %actual_sha,
                    "IntroDB snapshot SHA-256 mismatch; keeping previous snapshot"
                );
                return Err(SyncError::InvalidData);
            }
            let rows = parse_snapshot_gzip(&gz_bytes, cached_manifest.rows)?;
            if let Err(err) = persist_snapshot_atomic(&cache_dir, &cached_manifest, &gz_bytes) {
                tracing::warn!(error = %err, "failed to persist verified IntroDB snapshot");
                return Err(SyncError::Transient);
            }
            Ok(IntroDbSnapshot {
                manifest: cached_manifest,
                rows,
            })
        })
        .await
        .map_err(|_| SyncError::Transient)??;

        let row_count = built.rows.len();
        let sha_prefix: String = built.manifest.sha256.chars().take(12).collect();
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        guard.loaded = true;
        guard.checked_at = Some(now);
        guard.snapshot = Some(Arc::new(built));
        tracing::info!(
            rows = row_count,
            sha256 = %sha_prefix,
            "synced IntroDB bulk segment snapshot"
        );
        Ok(SyncOutcome::Updated)
    }
}

impl From<FetchError> for SyncError {
    fn from(err: FetchError) -> Self {
        match err {
            FetchError::Transient => Self::Transient,
            FetchError::RateLimited(delay) => Self::RateLimited(delay),
        }
    }
}

/// An episode by TMDb's numbers, and what the viewer's own `.nfo` says it is.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct TmdbEpisode {
    pub tmdb_id: u64,
    pub season: u16,
    pub episode: u16,
    pub identity: Option<EpisodeIdentity>,
}

/// What the viewer's locked or preferred `.nfo` files say an episode is.
pub(crate) async fn local_identity(
    state: &BrainState,
    tmdb_id: u64,
    season: u16,
    episode: u16,
) -> Option<EpisodeIdentity> {
    let profile = state.content_profile().await.ok()?;
    let show = velvet_db::local::LocalShowKey::Tmdb(i64::try_from(tmdb_id).ok()?);
    let rows = crate::series::permitted_local_units(state, &profile, show, Some(season))
        .await
        .ok()?;
    let copies = rows
        .iter()
        .filter(|(_, unit)| unit.episode == i64::from(episode))
        .map(|(file, unit)| (file, unit));
    EpisodeIdentity::of(state, copies)
}

async fn intro_segments(state: &Arc<BrainState>, target: TmdbEpisode) -> EpisodeSegmentsResponse {
    if !state.config.segments_online {
        return EpisodeSegmentsResponse::default();
    }
    let deadline = Instant::now() + LOOKUP_TIMEOUT;
    let worker = state.clone();
    // Coalesce concurrent cold lookups of one episode before TMDb
    // external_ids and Cinemeta episode mapping run. Viewers whose files
    // disagree about what the episode is never share an answer.
    let mut rx = state.segments.begin_episode(target.clone(), |sender| {
        tokio::spawn(async move {
            struct EpisodeFlightGuard {
                state: Arc<BrainState>,
                key: TmdbEpisode,
            }
            impl Drop for EpisodeFlightGuard {
                fn drop(&mut self) {
                    self.state.segments.finish_episode(&self.key);
                }
            }
            let _guard = EpisodeFlightGuard {
                state: worker.clone(),
                key: target.clone(),
            };
            let result = async {
                let (imdb_id, snapshot) = tokio::join!(
                    timeout_at(deadline, series_imdb_id(&worker, target.tmdb_id)),
                    worker.segments.introdb.snapshot_for_lookup(deadline),
                );
                let Ok(Some(imdb_id)) = imdb_id else {
                    return EpisodeSegmentsResponse::default();
                };
                let Some(snapshot) = snapshot else {
                    return EpisodeSegmentsResponse::default();
                };
                // Skip TMDb/Cinemeta episode-alignment work when the local
                // snapshot has no rows for this show at all.
                if !snapshot.contains_imdb(&imdb_id) {
                    return EpisodeSegmentsResponse::default();
                }
                let Ok(Some(mapped)) = timeout_at(
                    deadline,
                    episode_map::resolve_episode_for_segments(&worker, &imdb_id, &target),
                )
                .await
                else {
                    return EpisodeSegmentsResponse::default();
                };
                snapshot.lookup_episode(&imdb_id, mapped.season, mapped.episode)
            }
            .await;
            let _ = sender.send(Some(result));
        });
    });
    if let Some(existing) = rx.borrow().clone() {
        return existing;
    }
    let _ = timeout_at(deadline, rx.changed()).await;
    rx.borrow().clone().unwrap_or_default()
}

async fn series_imdb_id(state: &BrainState, tmdb_id: u64) -> Option<String> {
    let (imdb_id, _) = state
        .imdb_and_tmdb_for_media(&format!("series:{tmdb_id}"))
        .await;
    if let Some(imdb_id) = imdb_id
        .map(|id| id.trim().to_owned())
        .filter(|id| episode_map::is_valid_imdb_id(id))
    {
        return Some(imdb_id);
    }
    let key = format!("segments:v1:external-id:tmdb:{tmdb_id}");
    if let Ok(Some((id, updated_at))) = state.db.kv_get_with_updated_at(&key).await
        && velvet_db::is_fresh(updated_at, Utc::now(), 7 * DAY)
        && episode_map::is_valid_imdb_id(&id)
    {
        return Some(id);
    }
    #[derive(Deserialize)]
    struct ExternalIds {
        imdb_id: Option<String>,
    }
    let raw = state
        .tmdb_get_text(&format!("/tv/{tmdb_id}/external_ids"), &[])
        .await
        .ok()?;
    let imdb_id = serde_json::from_str::<ExternalIds>(&raw).ok()?.imdb_id?;
    if !episode_map::is_valid_imdb_id(&imdb_id) {
        return None;
    }
    let _ = state.db.kv_set(&key, &imdb_id).await;
    Some(imdb_id)
}

#[derive(Serialize, Deserialize)]
struct CacheSlot<T> {
    key: String,
    entry: T,
}

pub(crate) fn segment_cache_slot(key: &str) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, key.as_bytes());
    let slot = u16::from_be_bytes(digest.as_ref()[..2].try_into().unwrap()) % CACHE_SLOTS;
    format!("segments:v2:slots:aniskip:{slot}")
}

async fn read_cache(state: &BrainState, key: &str) -> Option<(CacheEntry, DateTime<Utc>)> {
    let (raw, updated_at) = state
        .db
        .kv_get_with_updated_at(&segment_cache_slot(key))
        .await
        .ok()??;
    let slot: CacheSlot<CacheEntry> = serde_json::from_str(&raw).ok()?;
    (slot.key == key).then_some((slot.entry, updated_at))
}

async fn store_cache(state: &BrainState, key: &str, entry: &CacheEntry) {
    let slot = CacheSlot {
        key: key.to_owned(),
        entry,
    };
    if let Ok(raw) = serde_json::to_string(&slot) {
        let _ = state.db.kv_set(&segment_cache_slot(key), &raw).await;
    }
}

struct AniSkipRefreshFlight {
    state: Arc<BrainState>,
    key: String,
    outcome: Result<(), FetchError>,
}

impl AniSkipRefreshFlight {
    fn finish(mut self, outcome: Result<(), FetchError>) {
        self.outcome = outcome;
    }
}

impl Drop for AniSkipRefreshFlight {
    fn drop(&mut self) {
        self.state.segments.finish_aniskip_refresh(
            std::mem::take(&mut self.key),
            std::mem::replace(&mut self.outcome, Ok(())),
        );
    }
}

async fn cached_aniskip(
    state: &Arc<BrainState>,
    mal_id: u64,
    episode: u32,
    seconds: u64,
    deadline: Instant,
) -> EpisodeSegmentsResponse {
    let key = format!("segments:v1:aniskip:mal:{mal_id}:{episode}:{seconds}");
    let mut fallback = EpisodeSegmentsResponse::default();
    if let Ok(Some((entry, updated_at))) = timeout_at(deadline, read_cache(state, &key)).await {
        let now = Utc::now();
        if velvet_db::is_fresh(updated_at, now, entry.ttl()) {
            return entry.response;
        }
        if entry.can_serve_stale(updated_at, now) {
            fallback = entry.response;
        }
    }

    if Instant::now() >= deadline {
        return fallback;
    }
    let Some(mut result) = state.segments.refresh_aniskip(key.clone(), |sender| {
        let flight = AniSkipRefreshFlight {
            state: state.clone(),
            key,
            outcome: Err(FetchError::Transient),
        };
        // Keep the shared fetch alive even if its first HTTP caller disconnects.
        tokio::spawn(async move {
            let worker = &flight.state;
            let key = &flight.key;
            let fetched = timeout_at(deadline, async {
                // A previous refresh can complete between the initial cache
                // read and this worker acquiring the in-flight slot.
                if let Some((entry, updated_at)) = read_cache(worker, key).await
                    && velvet_db::is_fresh(updated_at, Utc::now(), entry.ttl())
                {
                    return Ok((entry, false));
                }
                worker
                    .segments
                    .fetch_aniskip(mal_id, episode, seconds)
                    .await
                    .map(|entry| (entry, true))
            })
            .await
            .unwrap_or(Err(FetchError::Transient));
            let outcome = match fetched {
                Ok((entry, from_upstream)) => {
                    // Publish the fetched response to waiting callers before
                    // persisting to SQLite so DB lock contention cannot push
                    // an already-resolved lookup past the caller deadline.
                    let response = entry.response.clone();
                    let _ = sender.send(Some(response));
                    if from_upstream {
                        store_cache(worker, key, &entry).await;
                    }
                    Ok(())
                }
                Err(error) => Err(error),
            };
            flight.finish(outcome);
        });
    }) else {
        return fallback;
    };

    // Listen until the shared fetch completes or our own lookup budget expires.
    // On expiry, still return any previous positive cache entry.
    let _ = timeout_at(deadline, result.changed()).await;
    result.borrow().clone().unwrap_or(fallback)
}

fn retry_after(value: &str) -> Option<Duration> {
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let date = DateTime::parse_from_rfc2822(value).ok()?;
    Some((date.to_utc() - Utc::now()).to_std().unwrap_or_default())
}

fn timestamp(ms: Option<f64>, seconds: Option<f64>) -> Option<u64> {
    let millis = ms.or_else(|| seconds.map(|value| value * 1000.0))?;
    (0.0..=MAX_EPISODE_MS)
        .contains(&millis)
        .then(|| millis.round() as u64)
}

async fn upstream_body(
    mut response: reqwest::Response,
    allow_not_found: bool,
    max_bytes: usize,
) -> Result<Vec<u8>, FetchError> {
    match response.status() {
        StatusCode::TOO_MANY_REQUESTS => {
            let delay = response
                .headers()
                .get(header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(retry_after)
                .unwrap_or(DEFAULT_COOLDOWN);
            return Err(FetchError::RateLimited(delay));
        }
        StatusCode::NOT_FOUND if allow_not_found => {}
        status if status.is_success() => {}
        _ => return Err(FetchError::Transient),
    }
    if response
        .content_length()
        .is_some_and(|len| len > max_bytes as u64)
    {
        return Err(FetchError::Transient);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| FetchError::Transient)? {
        if chunk.len() > max_bytes.saturating_sub(body.len()) {
            return Err(FetchError::Transient);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[derive(Deserialize)]
struct AniSkipPayload {
    found: bool,
    results: Vec<AniSkipResult>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AniSkipResult {
    skip_type: String,
    interval: AniSkipInterval,
    episode_length: Option<f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AniSkipInterval {
    start_time: f64,
    end_time: f64,
}

fn parse_aniskip(body: &[u8], absent: bool) -> Option<CacheEntry> {
    let payload: AniSkipPayload = serde_json::from_slice(body).ok()?;
    if absent == payload.found || payload.found == payload.results.is_empty() {
        return None;
    }
    let timeline = payload
        .results
        .into_iter()
        .filter_map(|result| {
            let kind = match result.skip_type.as_str() {
                "op" | "mixed-op" => SegmentKind::Intro,
                "ed" | "mixed-ed" => SegmentKind::Credits,
                "recap" => SegmentKind::Recap,
                _ => return None,
            };
            let start = timestamp(None, Some(result.interval.start_time))?;
            let end = timestamp(None, Some(result.interval.end_time))?;
            let reference = timestamp(None, result.episode_length).filter(|value| *value > 0);
            (start < end).then(|| {
                marker(
                    kind,
                    SegmentSource::AniSkip,
                    start,
                    end,
                    reference,
                    result.skip_type.starts_with("mixed-"),
                )
            })
        })
        .collect();
    Some(CacheEntry {
        response: EpisodeSegmentsResponse {
            timeline,
            ..Default::default()
        },
        confirmed_absent: absent,
    })
}

fn marker(
    kind: SegmentKind,
    source: SegmentSource,
    start_ms: u64,
    end_ms: u64,
    reference_duration_ms: Option<u64>,
    display_only: bool,
) -> TimelineMarker {
    TimelineMarker {
        interval: SkipSegment {
            kind,
            source,
            start_ms,
            end_ms,
        },
        reference_duration_ms,
        display_only,
    }
}

#[derive(Default, Deserialize)]
pub(crate) struct TimelineQuery {
    pub actual_duration_ms: Option<u64>,
    pub mal_id: Option<u64>,
    pub mal_episode: Option<u32>,
}

impl TimelineQuery {
    pub(crate) fn valid(&self) -> bool {
        self.actual_duration_ms
            .is_none_or(|value| (1..=MAX_EPISODE_DURATION_MS).contains(&value))
            && matches!(
                (self.mal_id, self.mal_episode),
                (None, None) | (Some(1..), Some(1..))
            )
    }
}

pub(crate) fn valid_input(input: &TimelineInput) -> bool {
    input.chapters.len() <= 256
        && input.user_markers.len() <= 64
        && input.chapters.iter().all(|chapter| {
            chapter.title.len() <= 256 && !chapter.title.chars().any(char::is_control)
        })
}

pub(crate) async fn episode_timeline(
    state: &Arc<BrainState>,
    (tmdb_id, season, episode): (u64, u16, u16),
    query: TimelineQuery,
    input: TimelineInput,
) -> EpisodeSegmentsResponse {
    if crate::wrestling::weekly_show_by_tmdb(tmdb_id).is_some() {
        // No intro / skip databases cover wrestling: local markers only, and
        // never an Up Next card.
        return wrestling_guard(merge_timeline(
            EpisodeSegmentsResponse::default(),
            EpisodeSegmentsResponse::default(),
            input,
            query.actual_duration_ms,
        ));
    }
    let deadline = Instant::now() + LOOKUP_TIMEOUT;
    let (intro, ani) = if state.config.segments_online {
        let target = TmdbEpisode {
            tmdb_id,
            season,
            episode,
            identity: local_identity(state, tmdb_id, season, episode).await,
        };
        tokio::join!(intro_segments(state, target), async {
            let Some(duration) = query.actual_duration_ms else {
                return EpisodeSegmentsResponse::default();
            };
            let coordinates = if let Some(explicit) = query.mal_id.zip(query.mal_episode) {
                Some(explicit)
            } else {
                timeout_at(deadline, mal_coordinates(state, tmdb_id, season, episode))
                    .await
                    .ok()
                    .flatten()
            };
            let Some((id, episode)) = coordinates else {
                return EpisodeSegmentsResponse::default();
            };
            let seconds = (((duration + 2500) / 5000) * 5).max(1);
            cached_aniskip(state, id, episode, seconds, deadline).await
        })
    } else {
        Default::default()
    };
    merge_timeline(intro, ani, input, query.actual_duration_ms)
}

/// Work-native timeline composer for `GET|POST /api/v1/works/{work_id}/units/{unit}/timeline`.
/// Runs AniSkip directly via a confirmed MAL alias (zero TMDb required), runs
/// IntroDB only when a confirmed TMDb coordinate exists, and merges local
/// chapters + user markers through the exact same ±15s duration guard and
/// `suppress_up_next` post-credits logic as [`episode_timeline`].
pub(crate) async fn work_timeline(
    state: &Arc<BrainState>,
    mal_coords: Option<(u64, u32)>,
    tmdb_fallback: Option<TmdbEpisode>,
    query: TimelineQuery,
    input: TimelineInput,
) -> EpisodeSegmentsResponse {
    let deadline = Instant::now() + LOOKUP_TIMEOUT;
    let (intro, ani) = if state.config.segments_online {
        tokio::join!(
            async {
                match tmdb_fallback {
                    Some(at) if at.tmdb_id > 0 && at.season > 0 && at.episode > 0 => {
                        intro_segments(state, at).await
                    }
                    _ => EpisodeSegmentsResponse::default(),
                }
            },
            async {
                let Some(duration) = query.actual_duration_ms else {
                    return EpisodeSegmentsResponse::default();
                };
                let Some((id, episode)) = query.mal_id.zip(query.mal_episode).or(mal_coords) else {
                    return EpisodeSegmentsResponse::default();
                };
                let seconds = (((duration + 2500) / 5000) * 5).max(1);
                cached_aniskip(state, id, episode, seconds, deadline).await
            }
        )
    } else {
        Default::default()
    };
    merge_timeline(intro, ani, input, query.actual_duration_ms)
}

/// Every wrestling timeline suppresses Up Next: its "credits" are a
/// main-event finish or a post-match angle, never something to slide a
/// next-episode card over.
pub(crate) fn wrestling_guard(mut timeline: EpisodeSegmentsResponse) -> EpisodeSegmentsResponse {
    timeline.suppress_up_next = true;
    timeline.outro_start_ms = None;
    timeline
}

fn from_work(span: Option<AliasSpan>, unit: u32) -> Option<u32> {
    let Some(span) = span else { return Some(unit) };
    let start = span.ep_start.unwrap_or(1);
    let offset = unit.checked_sub(span.work_ep_start.unwrap_or(1))?;
    let translated = start.checked_add(offset)?;
    (translated > 0 && span.ep_end.is_none_or(|end| translated <= end)).then_some(translated)
}

async fn mal_coordinates(
    state: &BrainState,
    tmdb: u64,
    season: u16,
    episode: u16,
) -> Option<(u64, u32)> {
    let number = u32::from(episode);
    let Resolution::Resolved(resolved) = state
        .db
        .resolve_work(
            "tmdb",
            "tv",
            &tmdb.to_string(),
            Some(EpisodeHint::new(Some(season), Some(number))),
        )
        .await
        .ok()?
    else {
        return None;
    };
    if resolved.alias.state != AliasState::Confirmed {
        return None;
    }
    let span = resolved.alias.span?;
    if !span.covers(Some(season), Some(number)) {
        return None;
    }
    let relative = match (span.ep_start, span.season, span.work_ep_start) {
        (Some(_), _, _) => span.relative_episode(number)?,
        (None, Some(s), None) if s == season => number,
        _ => return None,
    };
    let mut coordinates = None;
    for alias in state.db.get_aliases_for_work(resolved.work_id).await.ok()? {
        if alias.namespace != "mal" {
            continue;
        }
        let Some(episode) = from_work(alias.span, relative) else {
            continue;
        };
        if alias.state == AliasState::Contested {
            return None;
        }
        if alias.state != AliasState::Confirmed {
            continue;
        }
        let id = alias.external_id.parse::<u64>().ok().filter(|id| *id > 0)?;
        let pair = (id, episode);
        if coordinates.is_some_and(|existing| existing != pair) {
            return None;
        }
        coordinates = Some(pair);
    }
    coordinates
}

fn source_order(source: SegmentSource) -> u8 {
    match source {
        SegmentSource::User => 0,
        SegmentSource::Chapter => 1,
        SegmentSource::IntroDb => 2,
        SegmentSource::AniSkip => 3,
    }
}

fn duration_mismatch(reference: Option<u64>, actual: Option<u64>) -> bool {
    reference
        .zip(actual)
        .is_some_and(|(reference, actual)| reference.abs_diff(actual) > DURATION_GUARD_MS)
}

fn outro_in_window(start: u64, actual: Option<u64>) -> bool {
    start > 0
        && actual.is_none_or(|duration| {
            start.saturating_mul(100) >= duration * 55
                && duration
                    .checked_sub(start)
                    .is_some_and(|tail| (15_000..=300_000).contains(&tail))
        })
}

fn merge_timeline(
    intro: EpisodeSegmentsResponse,
    ani: EpisodeSegmentsResponse,
    mut input: TimelineInput,
    actual: Option<u64>,
) -> EpisodeSegmentsResponse {
    let limit = actual.unwrap_or(MAX_EPISODE_DURATION_MS);
    let fit = |start: u64, end: &mut u64| {
        if *end > limit && actual.is_some() && *end - limit <= EOF_TOLERANCE_MS {
            *end = limit;
        }
        start < *end && *end <= limit
    };
    input
        .chapters
        .retain_mut(|chapter| fit(chapter.start_ms, &mut chapter.end_ms));
    input
        .chapters
        .sort_by_key(|chapter| (chapter.start_ms, chapter.end_ms, chapter.index));
    let mut rejected_sources = Vec::new();
    let mut candidates = intro.timeline;
    let mut intro_segments = intro.segments;
    // IntroDB sometimes gives the recap and intro a partial overlap.
    // Shorten the recap so legacy clients keep both skip actions without
    // extending either interval or sending overlapping output.
    if let [recap, opening] = intro_segments.as_mut_slice()
        && recap.kind == SegmentKind::Recap
        && opening.kind == SegmentKind::Intro
        && recap.start_ms < opening.start_ms
        && recap.end_ms < opening.end_ms
        && recap.end_ms > opening.start_ms
        && fit(opening.start_ms, &mut opening.end_ms)
    {
        recap.end_ms = opening.start_ms;
    }
    candidates.extend(intro_segments.into_iter().map(|interval| TimelineMarker {
        interval,
        reference_duration_ms: intro.reference_duration_ms,
        display_only: false,
    }));
    candidates.extend(ani.timeline);
    candidates.retain_mut(|candidate| {
        if duration_mismatch(candidate.reference_duration_ms, actual) {
            if !rejected_sources.contains(&candidate.interval.source) {
                rejected_sources.push(candidate.interval.source);
            }
            return false;
        }
        fit(candidate.interval.start_ms, &mut candidate.interval.end_ms)
    });
    let raw_outro = if intro.outro_start_ms.is_some()
        && duration_mismatch(intro.reference_duration_ms, actual)
    {
        if !rejected_sources.contains(&SegmentSource::IntroDb) {
            rejected_sources.push(SegmentSource::IntroDb);
        }
        None
    } else {
        intro
            .outro_start_ms
            .filter(|start| outro_in_window(*start, actual))
    };
    rejected_sources.sort_by_key(|source| source_order(*source));

    let mixed: std::collections::HashSet<_> = candidates
        .iter()
        .filter(|candidate| candidate.display_only)
        .map(|candidate| {
            (
                candidate.interval.kind,
                candidate.interval.start_ms,
                candidate.interval.end_ms,
            )
        })
        .collect();
    for candidate in &mut candidates {
        let interval = &candidate.interval;
        if interval.source == SegmentSource::AniSkip
            && mixed.contains(&(interval.kind, interval.start_ms, interval.end_ms))
        {
            candidate.display_only = true;
        }
    }
    candidates.extend(input.chapters.iter().filter_map(|chapter| {
        let kind = chapter.kind?;
        Some(marker(
            kind,
            SegmentSource::Chapter,
            chapter.start_ms,
            chapter.end_ms,
            None,
            kind == SegmentKind::Scene,
        ))
    }));
    candidates.extend(input.user_markers.into_iter().filter_map(|mut item| {
        fit(item.start_ms, &mut item.end_ms).then(|| {
            marker(
                item.kind,
                SegmentSource::User,
                item.start_ms,
                item.end_ms,
                None,
                item.kind == SegmentKind::Scene,
            )
        })
    }));
    // Structural overlap can hide an interval in the rendered timeline, but
    // validated narrative after the credits still stops automatic advance.
    let has_post_credits = candidates.iter().any(|candidate| {
        !candidate.display_only && candidate.interval.kind == SegmentKind::PostCredits
    });
    let latest_preview = candidates
        .iter()
        .filter(|candidate| {
            !candidate.display_only && candidate.interval.kind == SegmentKind::Preview
        })
        .map(|candidate| candidate.interval.start_ms)
        .max();
    candidates.sort_by_key(|candidate| {
        let interval = &candidate.interval;
        let drift = actual.map_or(0, |duration| {
            candidate
                .reference_duration_ms
                .map_or(u64::MAX, |reference| reference.abs_diff(duration))
        });
        (
            candidate.display_only,
            source_order(interval.source),
            drift,
            interval.start_ms,
            std::cmp::Reverse(interval.end_ms - interval.start_ms),
            interval.kind,
            candidate.reference_duration_ms,
        )
    });

    let mut selected: Vec<TimelineMarker> = Vec::new();
    let mut winning_source = HashMap::new();
    for candidate in candidates {
        let interval = &candidate.interval;
        if winning_source
            .get(&interval.kind)
            .is_some_and(|source| *source != interval.source)
            || selected.iter().any(|other| {
                interval.start_ms < other.interval.end_ms
                    && other.interval.start_ms < interval.end_ms
            })
        {
            continue;
        }
        winning_source.insert(interval.kind, interval.source);
        selected.push(candidate);
    }
    selected.sort_by_key(|candidate| {
        (
            candidate.interval.start_ms,
            candidate.interval.end_ms,
            candidate.interval.kind,
        )
    });
    let latest_credits = selected
        .iter()
        .filter(|marker| !marker.display_only && marker.interval.kind == SegmentKind::Credits)
        .map(|marker| &marker.interval)
        .max_by_key(|interval| interval.end_ms);
    let credits_end = latest_credits.map(|interval| interval.end_ms).or(raw_outro);
    let suppress_up_next = has_post_credits
        || latest_preview
            .zip(credits_end)
            .is_some_and(|(start, end)| start >= end)
        || latest_credits
            .zip(actual)
            .is_some_and(|(credits, duration)| duration - credits.end_ms > DURATION_GUARD_MS);
    let outro_start_ms = if suppress_up_next {
        None
    } else {
        match latest_credits {
            Some(credits) => outro_in_window(credits.start_ms, actual).then_some(credits.start_ms),
            None => raw_outro,
        }
    };
    let mut segments = Vec::new();
    for kind in [SegmentKind::Recap, SegmentKind::Intro] {
        if let Some(marker) = selected
            .iter()
            .find(|marker| !marker.display_only && marker.interval.kind == kind)
        {
            segments.push(marker.interval.clone());
        }
    }
    segments.sort_by_key(|interval| interval.start_ms);
    let mut references = selected
        .iter()
        .filter_map(|marker| marker.reference_duration_ms);
    let reference_duration_ms = references
        .next()
        .filter(|first| references.all(|candidate| candidate == *first));
    EpisodeSegmentsResponse {
        segments,
        outro_start_ms,
        chapters: input.chapters,
        timeline: selected,
        reference_duration_ms,
        rejected_sources,
        suppress_up_next,
    }
}

#[cfg(test)]
pub(crate) fn seed_introdb_snapshot_for_test(
    data_dir: &Path,
    csv: &str,
    checked_at: DateTime<Utc>,
) {
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::io::Write;

    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(csv.as_bytes()).unwrap();
    let gz_bytes = encoder.finish().unwrap();
    let rows = csv.lines().skip(1).filter(|l| !l.trim().is_empty()).count() as u64;
    let manifest = CachedManifest {
        schema_version: INTRODB_SCHEMA_VERSION,
        generated_at: checked_at.to_rfc3339(),
        checked_at,
        license: "ODbL-1.0".into(),
        attribution: "Contains data from IntroDB (introdb.app), available under the ODbL.".into(),
        file_name: INTRODB_SEGMENTS_ENTRY.into(),
        rows,
        bytes: gz_bytes.len() as u64,
        sha256: sha256_hex(&gz_bytes),
    };
    persist_snapshot_atomic(&introdb_cache_dir(data_dir), &manifest, &gz_bytes).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::body::{Body, Bytes};
    use axum::extract::Request;
    use axum::response::Response;
    use axum::{Router, routing::get};
    use flate2::Compression;
    use flate2::write::GzEncoder;

    const IMDB: &str = "tt1234567";
    const CSV_HEADER: &str = "imdb_id,is_movie,season,episode,segment,start_ms,end_ms,confidence,submission_count,updated_at";
    const SAMPLE_CSV: &str = concat!(
        "imdb_id,is_movie,season,episode,segment,start_ms,end_ms,confidence,submission_count,updated_at\n",
        "tt1234567,f,1,1,recap,0,22400,1.000,3,2026-12-20T00:00:00Z\n",
        "tt1234567,f,1,1,intro,24500,58000,0.980,5,2026-12-20T00:00:00Z\n",
        "tt1234567,f,1,1,outro,3395000,3420000,0.950,2,2026-12-20T00:00:00Z\n",
        "tt1234567,f,1,1,post-credits,3425000,3450000,0.900,1,2026-12-20T00:00:00Z\n",
        "tt1234567,f,1,2,outro,540000,,0.800,1,2026-12-20T00:00:00Z\n",
        "tt0020821,t,0,0,outro,4341718,4348576,1.000,1,2026-09-24T12:12:20Z\n",
        "tt0020821,t,0,0,post-credits,4350000,4380000,1.000,1,2026-09-24T12:12:20Z\n",
    );

    fn show_42(season: u16, episode: u16) -> TmdbEpisode {
        TmdbEpisode {
            tmdb_id: 42,
            season,
            episode,
            identity: None,
        }
    }

    fn gzip_bytes(raw: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(raw).unwrap();
        encoder.finish().unwrap()
    }

    fn manifest_json_for(gz: &[u8], rows: u64) -> String {
        manifest_json_with_sha(gz.len() as u64, rows, &sha256_hex(gz))
    }

    fn manifest_json_with_sha(bytes: u64, rows: u64, sha256: &str) -> String {
        serde_json::json!({
            "schema_version": 1,
            "generated_at": "2026-12-27T06:14:32Z",
            "license": "ODbL-1.0",
            "license_url": "https://opendatacommons.org/licenses/odbl/1-0/",
            "attribution": "Contains data from IntroDB (introdb.app), available under the ODbL.",
            "files": [
                {
                    "name": "segments.csv.gz",
                    "rows": rows,
                    "bytes": bytes,
                    "sha256": sha256
                }
            ]
        })
        .to_string()
    }

    fn snapshot_from_csv(csv: &str) -> IntroDbSnapshot {
        let gz = gzip_bytes(csv.as_bytes());
        let row_count = csv.lines().skip(1).filter(|l| !l.trim().is_empty()).count() as u64;
        let rows = parse_snapshot_gzip(&gz, row_count).unwrap();
        IntroDbSnapshot {
            manifest: CachedManifest {
                schema_version: 1,
                generated_at: "2026-12-27T06:14:32Z".into(),
                checked_at: Utc::now(),
                license: "ODbL-1.0".into(),
                attribution: "Contains data from IntroDB (introdb.app), available under the ODbL."
                    .into(),
                file_name: INTRODB_SEGMENTS_ENTRY.into(),
                rows: row_count,
                bytes: gz.len() as u64,
                sha256: sha256_hex(&gz),
            },
            rows,
        }
    }

    fn intro_fixture(
        recap: Option<(u64, u64)>,
        intro: Option<(u64, u64)>,
        credits: Option<(u64, u64)>,
        post_credits: Option<(u64, u64)>,
        outro_start_ms: Option<u64>,
        reference_duration_ms: Option<u64>,
    ) -> EpisodeSegmentsResponse {
        let mut segments = Vec::new();
        if let Some((start_ms, end_ms)) = recap {
            segments.push(SkipSegment {
                kind: SegmentKind::Recap,
                source: SegmentSource::IntroDb,
                start_ms,
                end_ms,
            });
        }
        if let Some((start_ms, end_ms)) = intro {
            segments.push(SkipSegment {
                kind: SegmentKind::Intro,
                source: SegmentSource::IntroDb,
                start_ms,
                end_ms,
            });
        }
        let mut timeline = Vec::new();
        if let Some((start_ms, end_ms)) = credits {
            timeline.push(marker(
                SegmentKind::Credits,
                SegmentSource::IntroDb,
                start_ms,
                end_ms,
                reference_duration_ms,
                false,
            ));
        }
        if let Some((start_ms, end_ms)) = post_credits {
            timeline.push(marker(
                SegmentKind::PostCredits,
                SegmentSource::IntroDb,
                start_ms,
                end_ms,
                reference_duration_ms,
                false,
            ));
        }
        EpisodeSegmentsResponse {
            segments,
            outro_start_ms,
            timeline,
            reference_duration_ms,
            ..Default::default()
        }
    }

    async fn start_mock(app: Router) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (origin, server)
    }

    async fn test_brain(dir: &std::path::Path, origin: &str) -> Arc<BrainState> {
        test_brain_with(dir, origin, |_| {}).await
    }

    async fn test_brain_with(
        dir: &std::path::Path,
        origin: &str,
        configure: impl FnOnce(&mut crate::config::BrainConfig),
    ) -> Arc<BrainState> {
        let mut config = crate::config::BrainConfig {
            data_dir: dir.to_owned(),
            plugins_dir: dir.join("plugins"),
            secrets_path: dir.join("secrets.toml"),
            ..Default::default()
        };
        configure(&mut config);
        let mut brain = BrainState::new(config, velvet_plugins::SecretConfig::default())
            .await
            .unwrap();
        brain.segments = SegmentService::with_origin(dir, origin).unwrap();
        brain
            .db
            .kv_set("segments:v1:external-id:tmdb:42", IMDB)
            .await
            .unwrap();
        brain
            .db
            .kv_set(
                "cinemeta:series:tt1234567",
                r#"[{"s":1,"e":1},{"s":1,"e":2},{"s":2,"e":1}]"#,
            )
            .await
            .unwrap();
        Arc::new(brain)
    }

    #[test]
    fn parses_all_four_segment_kinds_movies_and_drops_invalid_rows() {
        let csv = format!(
            "\u{feff}{CSV_HEADER}\n\
            tt1234567,f,1,1,recap,0,22400,1.0,1,2026-12-01T00:00:00Z\n\
            tt1234567,f,1,1,intro,24500,58000,1.0,1,2026-12-01T00:00:00Z\n\
            tt1234567,f,1,1,outro,3395000,3420000,1.0,1,2026-12-01T00:00:00Z\n\
            tt1234567,f,1,1,post-credits,3425000,3450000,1.0,1,2026-12-01T00:00:00Z\n\
            tt1234567,f,1,2,outro,540000,,1.0,1,2026-12-01T00:00:00Z\n\
            tt1234567,f,1,3,outro,540000,540000,1.0,1,2026-12-01T00:00:00Z\n\
            tt0020821,t,0,0,outro,4341718,4348576,1.0,1,2026-09-24T12:12:20Z\n\
            \"tt0020821\",\"true\",\"0\",\"0\",\"post-credits\",\"4350000\",\"4380000\",\"1.0\",\"1\",\"2026-09-24T12:12:20Z\"\n\
            tt1234567,f,2,1,intro,-1,4000,1.0,1,2026-12-01T00:00:00Z\n\
            tt1234567,f,2,1,recap,3000,3000,1.0,1,2026-12-01T00:00:00Z\n\
            tt1234567,f,2,1,intro,5000,4000,1.0,1,2026-12-01T00:00:00Z\n\
            tt1234567,f,2,1,intro,3000,86400001,1.0,1,2026-12-01T00:00:00Z\n\
            tt1234567,f,2,1,outro,0,,1.0,1,2026-12-01T00:00:00Z\n\
            tt1234567,f,2,1,future-kind,1000,5000,1.0,1,2026-12-01T00:00:00Z\n\
            tt1234567,t,1,1,intro,1000,5000,1.0,1,2026-12-01T00:00:00Z\n\
            not_imdb,f,1,1,intro,1000,5000,1.0,1,2026-12-01T00:00:00Z\n"
        );
        let snap = snapshot_from_csv(&csv);
        let ep1 = snap.lookup_episode(IMDB, 1, 1);
        assert_eq!(
            ep1.segments,
            [
                SkipSegment {
                    kind: SegmentKind::Recap,
                    source: SegmentSource::IntroDb,
                    start_ms: 0,
                    end_ms: 22400,
                },
                SkipSegment {
                    kind: SegmentKind::Intro,
                    source: SegmentSource::IntroDb,
                    start_ms: 24500,
                    end_ms: 58000,
                },
            ]
        );
        assert_eq!(ep1.timeline.len(), 2);
        assert_eq!(ep1.timeline[0].interval.kind, SegmentKind::Credits);
        assert_eq!(ep1.timeline[0].interval.start_ms, 3395000);
        assert_eq!(ep1.timeline[0].interval.end_ms, 3420000);
        assert_eq!(ep1.timeline[1].interval.kind, SegmentKind::PostCredits);
        assert_eq!(ep1.timeline[1].interval.start_ms, 3425000);
        assert_eq!(ep1.timeline[1].interval.end_ms, 3450000);
        assert_eq!(ep1.outro_start_ms, None);

        // Start-only outro hints (empty end_ms and start==end).
        assert_eq!(
            snap.lookup_episode(IMDB, 1, 2).outro_start_ms,
            Some(540_000)
        );
        assert_eq!(
            snap.lookup_episode(IMDB, 1, 3).outro_start_ms,
            Some(540_000)
        );

        // Invalid rows dropped cleanly.
        assert_eq!(
            snap.lookup_episode(IMDB, 2, 1),
            EpisodeSegmentsResponse::default()
        );

        // Movies stay isolated from episodes and preserve bounded outro + post-credits.
        let movie = snap.lookup_movie("tt0020821");
        assert_eq!(movie.timeline.len(), 2);
        assert_eq!(movie.timeline[0].interval.kind, SegmentKind::Credits);
        assert_eq!(movie.timeline[1].interval.kind, SegmentKind::PostCredits);
        assert_eq!(
            snap.lookup_episode("tt0020821", 0, 0),
            EpisodeSegmentsResponse::default()
        );
    }

    #[test]
    fn validates_manifest_schema_and_rejects_corrupt_or_oversize_gzip() {
        let gz = gzip_bytes(SAMPLE_CSV.as_bytes());
        let valid_sha = sha256_hex(&gz);
        assert!(validate_remote_manifest(manifest_json_for(&gz, 7).as_bytes()).is_some());

        // Reject unsupported schema_version, missing segments.csv.gz, bad sha256,
        // oversize byte count, empty attribution, and invalid timestamp.
        for bad in [
            serde_json::json!({
                "schema_version": 2,
                "generated_at": "2026-12-27T06:14:32Z",
                "license": "ODbL-1.0",
                "attribution": "IntroDB",
                "files": [{"name": "segments.csv.gz", "rows": 1, "bytes": 100, "sha256": valid_sha}]
            }),
            serde_json::json!({
                "schema_version": 1,
                "generated_at": "2026-12-27T06:14:32Z",
                "license": "ODbL-1.0",
                "attribution": "IntroDB",
                "files": [{"name": "segmentless.csv.gz", "rows": 1, "bytes": 100, "sha256": valid_sha}]
            }),
            serde_json::json!({
                "schema_version": 1,
                "generated_at": "2026-12-27T06:14:32Z",
                "license": "ODbL-1.0",
                "attribution": "IntroDB",
                "files": [{"name": "segments.csv.gz", "rows": 1, "bytes": 100, "sha256": "not-a-sha"}]
            }),
            serde_json::json!({
                "schema_version": 1,
                "generated_at": "2026-12-27T06:14:32Z",
                "license": "ODbL-1.0",
                "attribution": "IntroDB",
                "files": [{"name": "segments.csv.gz", "rows": 1, "bytes": MAX_SNAPSHOT_GZIP_BYTES + 1, "sha256": valid_sha}]
            }),
            serde_json::json!({
                "schema_version": 1,
                "generated_at": "not-a-date",
                "license": "ODbL-1.0",
                "attribution": "IntroDB",
                "files": [{"name": "segments.csv.gz", "rows": 1, "bytes": 100, "sha256": valid_sha}]
            }),
            serde_json::json!({
                "schema_version": 1,
                "generated_at": "2026-12-27T06:14:32Z",
                "license": "ODbL-1.0",
                "attribution": "   ",
                "files": [{"name": "segments.csv.gz", "rows": 1, "bytes": 100, "sha256": valid_sha}]
            }),
        ] {
            assert!(
                validate_remote_manifest(bad.to_string().as_bytes()).is_none(),
                "should reject manifest: {bad}"
            );
        }

        // Corrupted / truncated / non-gzip / bad-header payloads are rejected.
        assert_eq!(
            parse_snapshot_gzip(b"not gzip at all", 1),
            Err(SyncError::InvalidData)
        );
        assert_eq!(
            parse_snapshot_gzip(&gz[..gz.len() - 4], 7),
            Err(SyncError::InvalidData)
        );
        let mut flipped = gz.clone();
        let mid = flipped.len() / 2;
        flipped[mid] ^= 0xff;
        assert_eq!(
            parse_snapshot_gzip(&flipped, 7),
            Err(SyncError::InvalidData)
        );
        let bad_header = gzip_bytes(b"wrong,columns\n1,2\n");
        assert_eq!(
            parse_snapshot_gzip(&bad_header, 1),
            Err(SyncError::InvalidData)
        );

        // Gzip bomb exceeding MAX_SNAPSHOT_CSV_BYTES is rejected cleanly without OOM.
        let mut bomb_encoder = GzEncoder::new(Vec::new(), Compression::fast());
        bomb_encoder
            .write_all(format!("{CSV_HEADER}\n").as_bytes())
            .unwrap();
        let repeated = "tt1234567,f,1,1,intro,0,30000,1.0,1,2026-12-01T00:00:00Z\n".repeat(1024);
        let mut written = CSV_HEADER.len() + 1;
        while written <= MAX_SNAPSHOT_CSV_BYTES {
            bomb_encoder.write_all(repeated.as_bytes()).unwrap();
            written += repeated.len();
        }
        let bomb_gz = bomb_encoder.finish().unwrap();
        assert!(bomb_gz.len() < MAX_SNAPSHOT_GZIP_BYTES);
        assert_eq!(
            parse_snapshot_gzip(&bomb_gz, 1),
            Err(SyncError::InvalidData)
        );
    }

    #[tokio::test]
    async fn syncs_bulk_snapshot_once_with_zero_per_episode_introdb_requests() {
        let gz = Arc::new(gzip_bytes(SAMPLE_CSV.as_bytes()));
        let manifest = Arc::new(manifest_json_for(&gz, 7));
        let manifest_hits = Arc::new(AtomicUsize::new(0));
        let snapshot_hits = Arc::new(AtomicUsize::new(0));
        let legacy_hits = Arc::new(AtomicUsize::new(0));

        let (m_hits, s_hits, l_hits) = (
            manifest_hits.clone(),
            snapshot_hits.clone(),
            legacy_hits.clone(),
        );
        let (m_body, s_body) = (manifest.clone(), gz.clone());
        let app = Router::new()
            .route(
                "/latest/manifest.json",
                get(move |req: Request| {
                    let hits = m_hits.clone();
                    let body = m_body.clone();
                    async move {
                        hits.fetch_add(1, Ordering::Relaxed);
                        assert!(
                            req.headers()[header::USER_AGENT]
                                .to_str()
                                .unwrap()
                                .starts_with("Velvet/")
                        );
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        (*body).clone()
                    }
                }),
            )
            .route(
                "/latest/segments.csv.gz",
                get(move || {
                    let hits = s_hits.clone();
                    let body = s_body.clone();
                    async move {
                        hits.fetch_add(1, Ordering::Relaxed);
                        (*body).clone()
                    }
                }),
            )
            .route(
                "/segments",
                get(move || {
                    let hits = l_hits.clone();
                    async move {
                        hits.fetch_add(1, Ordering::Relaxed);
                        StatusCode::INTERNAL_SERVER_ERROR
                    }
                }),
            );
        let (origin, server) = start_mock(app).await;
        let dir = tempfile::tempdir().unwrap();
        let state = test_brain(dir.path(), &origin).await;

        let (a, b, c) = tokio::join!(
            intro_segments(&state, show_42(1, 1)),
            intro_segments(&state, show_42(1, 1)),
            intro_segments(&state, show_42(1, 2)),
        );
        assert_eq!(a.segments.len(), 2);
        assert_eq!(a, b);
        assert_eq!(a.timeline.len(), 2);
        assert_eq!(a.timeline[1].interval.kind, SegmentKind::PostCredits);
        assert_eq!(c.outro_start_ms, Some(540_000));
        assert_eq!(
            intro_segments(&state, show_42(2, 1)).await,
            EpisodeSegmentsResponse::default()
        );
        assert_eq!(manifest_hits.load(Ordering::Relaxed), 1);
        assert_eq!(snapshot_hits.load(Ordering::Relaxed), 1);
        assert_eq!(legacy_hits.load(Ordering::Relaxed), 0);

        // Forced re-sync with identical SHA-256 re-checks manifest only and skips
        // re-downloading segments.csv.gz.
        assert_eq!(
            state.segments.introdb.sync_now(true).await,
            Ok(SyncOutcome::Unchanged)
        );
        assert_eq!(manifest_hits.load(Ordering::Relaxed), 2);
        assert_eq!(snapshot_hits.load(Ordering::Relaxed), 1);

        // Restart offline: verified snapshot loads from disk with zero network calls.
        drop(state);
        server.abort();
        let restarted = test_brain(dir.path(), &origin).await;
        let offline = intro_segments(&restarted, show_42(1, 1)).await;
        assert_eq!(offline, a);
        assert_eq!(manifest_hits.load(Ordering::Relaxed), 2);
        assert_eq!(snapshot_hits.load(Ordering::Relaxed), 1);
        assert_eq!(legacy_hits.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn preserves_stale_snapshot_on_refresh_errors_hash_mismatch_and_rate_limit() {
        let dir = tempfile::tempdir().unwrap();
        // Seed a stale snapshot checked 2 days ago.
        seed_introdb_snapshot_for_test(
            dir.path(),
            SAMPLE_CSV,
            Utc::now() - chrono::Duration::days(2),
        );

        let mode = Arc::new(AtomicUsize::new(0));
        let manifest_hits = Arc::new(AtomicUsize::new(0));
        let (m_mode, s_mode, m_hits) = (mode.clone(), mode.clone(), manifest_hits.clone());
        let updated_gz = Arc::new(gzip_bytes(
            format!("{CSV_HEADER}\ntt1234567,f,1,1,intro,1000,9000,1.0,1,2026-12-27T00:00:00Z\n")
                .as_bytes(),
        ));
        let corrupt_gz = Arc::new(b"not-valid-gzip-bytes".to_vec());
        let (gz_for_manifest, gz_for_body, corrupt_for_manifest, corrupt_for_body) = (
            updated_gz.clone(),
            updated_gz.clone(),
            corrupt_gz.clone(),
            corrupt_gz.clone(),
        );
        let app = Router::new()
            .route(
                "/latest/manifest.json",
                get(move || {
                    let mode = m_mode.clone();
                    let hits = m_hits.clone();
                    let gz = gz_for_manifest.clone();
                    let corrupt = corrupt_for_manifest.clone();
                    async move {
                        hits.fetch_add(1, Ordering::Relaxed);
                        match mode.load(Ordering::Relaxed) {
                            // Mode 0: 503 upstream failure
                            0 => Response::builder().status(503).body(Body::empty()).unwrap(),
                            // Mode 1: SHA-256 mismatch
                            1 => Response::new(Body::from(manifest_json_with_sha(
                                gz.len() as u64,
                                1,
                                &"0".repeat(64),
                            ))),
                            // Mode 2: matching SHA-256 of corrupt gzip
                            2 => Response::new(Body::from(manifest_json_for(&corrupt, 1))),
                            // Mode 3: 429 rate limited
                            3 => Response::builder()
                                .status(429)
                                .header("retry-after", "120")
                                .body(Body::empty())
                                .unwrap(),
                            // Mode 4: valid updated snapshot
                            _ => Response::new(Body::from(manifest_json_for(&gz, 1))),
                        }
                    }
                }),
            )
            .route(
                "/latest/segments.csv.gz",
                get(move || {
                    let mode = s_mode.clone();
                    let gz = gz_for_body.clone();
                    let corrupt = corrupt_for_body.clone();
                    async move {
                        if mode.load(Ordering::Relaxed) == 2 {
                            (*corrupt).clone()
                        } else {
                            (*gz).clone()
                        }
                    }
                }),
            );

        let (origin, server) = start_mock(app).await;
        let state = test_brain(dir.path(), &origin).await;

        // Mode 0 (503): sync fails, last good snapshot remains active and backoff engages.
        assert_eq!(
            state.segments.introdb.sync_now(true).await,
            Err(SyncError::Transient)
        );
        assert_eq!(manifest_hits.load(Ordering::Relaxed), 1);
        let ep1 = intro_segments(&state, show_42(1, 1)).await;
        assert_eq!(ep1.segments.len(), 2);
        assert_eq!(ep1.segments[1].end_ms, 58_000);
        // Backoff prevents hammering manifest on immediate lookup.
        assert_eq!(manifest_hits.load(Ordering::Relaxed), 1);

        // Mode 1 (SHA-256 mismatch): rejected before swap, old snapshot intact.
        mode.store(1, Ordering::Relaxed);
        assert_eq!(
            state.segments.introdb.sync_now(true).await,
            Err(SyncError::InvalidData)
        );
        assert_eq!(
            intro_segments(&state, show_42(1, 1)).await.segments[1].end_ms,
            58_000
        );

        // Mode 2 (corrupt gzip with matching SHA-256): rejected before swap, old snapshot intact.
        mode.store(2, Ordering::Relaxed);
        assert_eq!(
            state.segments.introdb.sync_now(true).await,
            Err(SyncError::InvalidData)
        );
        assert_eq!(
            intro_segments(&state, show_42(1, 1)).await.segments[1].end_ms,
            58_000
        );

        // Mode 3 (429 Retry-After): cooldown honored, old snapshot intact.
        mode.store(3, Ordering::Relaxed);
        assert!(matches!(
            state.segments.introdb.sync_now(true).await,
            Err(SyncError::RateLimited(delay)) if delay == Duration::from_secs(120)
        ));
        {
            let sync = state.segments.introdb.sync.lock().unwrap();
            assert!(sync.next_retry_at.unwrap() > Instant::now() + Duration::from_secs(90));
        }
        assert_eq!(
            intro_segments(&state, show_42(1, 1)).await.segments[1].end_ms,
            58_000
        );

        // Reopening from disk still recovers the original good snapshot.
        let reloaded = load_snapshot_from_disk(&introdb_cache_dir(dir.path())).unwrap();
        assert_eq!(
            reloaded.lookup_episode(IMDB, 1, 1).segments[1].end_ms,
            58_000
        );

        // Tampered on-disk snapshot is rejected by SHA-256 on cold load.
        let tampered_dir = tempfile::tempdir().unwrap();
        seed_introdb_snapshot_for_test(tampered_dir.path(), SAMPLE_CSV, Utc::now());
        let tampered_cache = introdb_cache_dir(tampered_dir.path());
        let gz_path = fs::read_dir(&tampered_cache)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|p| p.to_string_lossy().ends_with(".csv.gz"))
            .unwrap();
        let mut tampered_bytes = fs::read(&gz_path).unwrap();
        tampered_bytes[0] ^= 0xff;
        fs::write(&gz_path, &tampered_bytes).unwrap();
        assert!(load_snapshot_from_disk(&tampered_cache).is_none());

        // Mode 4 (valid new snapshot): atomically swaps in and cleans up old snapshot file.
        mode.store(4, Ordering::Relaxed);
        assert_eq!(
            state.segments.introdb.sync_now(true).await,
            Ok(SyncOutcome::Updated)
        );
        let updated = intro_segments(&state, show_42(1, 1)).await;
        assert_eq!(updated.segments.len(), 1);
        assert_eq!(updated.segments[0].start_ms, 1_000);
        assert_eq!(updated.segments[0].end_ms, 9_000);
        let gz_files: Vec<_> = fs::read_dir(introdb_cache_dir(dir.path()))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".csv.gz"))
            .collect();
        assert_eq!(gz_files.len(), 1);

        server.abort();
    }

    #[tokio::test]
    async fn rejects_redirects_and_enforces_the_cap_without_content_length() {
        let mode = Arc::new(AtomicUsize::new(0));
        let m_mode = mode.clone();
        let s_mode = mode.clone();
        let valid_gz = Arc::new(gzip_bytes(SAMPLE_CSV.as_bytes()));
        let gz_for_manifest = valid_gz.clone();
        let app = Router::new()
            .route(
                "/latest/manifest.json",
                get(move || {
                    let mode = m_mode.clone();
                    let gz = gz_for_manifest.clone();
                    async move {
                        match mode.load(Ordering::Relaxed) {
                            0 => Response::builder()
                                .status(302)
                                .header("location", "/redirected")
                                .body(Body::empty())
                                .unwrap(),
                            1 => {
                                let chunk = Bytes::from(vec![b' '; MAX_MANIFEST_BYTES / 2]);
                                let chunks = [
                                    Ok::<_, std::io::Error>(chunk.clone()),
                                    Ok(chunk),
                                    Ok(Bytes::from_static(b"{}")),
                                ];
                                Response::new(Body::from_stream(futures::stream::iter(chunks)))
                            }
                            _ => Response::new(Body::from(manifest_json_for(&gz, 7))),
                        }
                    }
                }),
            )
            .route(
                "/latest/segments.csv.gz",
                get(move || {
                    let mode = s_mode.clone();
                    async move {
                        match mode.load(Ordering::Relaxed) {
                            2 => Response::builder()
                                .status(302)
                                .header("location", "/redirected")
                                .body(Body::empty())
                                .unwrap(),
                            _ => {
                                // Stream more bytes than manifest declared without Content-Length.
                                let chunk = Bytes::from(vec![b'x'; 4096]);
                                let chunks = [Ok::<_, std::io::Error>(chunk.clone()), Ok(chunk)];
                                Response::new(Body::from_stream(futures::stream::iter(chunks)))
                            }
                        }
                    }
                }),
            )
            .route("/redirected", get(|| async { "{}" }));
        let (origin, server) = start_mock(app).await;
        let dir = tempfile::tempdir().unwrap();
        let service = SegmentService::with_origin(dir.path(), &origin).unwrap();

        // Manifest redirect rejected.
        assert_eq!(
            service.introdb.sync_now(true).await,
            Err(SyncError::Transient)
        );
        // Oversize streamed manifest without Content-Length rejected.
        mode.store(1, Ordering::Relaxed);
        assert_eq!(
            service.introdb.sync_now(true).await,
            Err(SyncError::Transient)
        );
        // Snapshot redirect rejected.
        mode.store(2, Ordering::Relaxed);
        assert_eq!(
            service.introdb.sync_now(true).await,
            Err(SyncError::Transient)
        );
        // Oversize streamed snapshot without Content-Length rejected.
        mode.store(3, Ordering::Relaxed);
        assert_eq!(
            service.introdb.sync_now(true).await,
            Err(SyncError::Transient)
        );
        server.abort();
    }

    #[tokio::test]
    async fn segments_online_false_makes_zero_network_calls_and_serves_no_cached_introdb() {
        let hits = Arc::new(AtomicUsize::new(0));
        let mock_hits = hits.clone();
        let app = Router::new().fallback(get(move || {
            let hits = mock_hits.clone();
            async move {
                hits.fetch_add(1, Ordering::Relaxed);
                StatusCode::INTERNAL_SERVER_ERROR
            }
        }));
        let (origin, server) = start_mock(app).await;
        let dir = tempfile::tempdir().unwrap();
        seed_introdb_snapshot_for_test(dir.path(), SAMPLE_CSV, Utc::now());

        let state = test_brain_with(dir.path(), &origin, |cfg| {
            cfg.segments_online = false;
        })
        .await;
        assert!(state.spawn_introdb_sync().is_none());
        assert_eq!(
            intro_segments(&state, show_42(1, 1)).await,
            EpisodeSegmentsResponse::default()
        );
        let merged = episode_timeline(
            &state,
            (42, 1, 1),
            TimelineQuery {
                actual_duration_ms: Some(600_000),
                mal_id: Some(778),
                mal_episode: Some(1),
            },
            TimelineInput::default(),
        )
        .await;
        assert_eq!(merged, EpisodeSegmentsResponse::default());
        assert_eq!(hits.load(Ordering::Relaxed), 0);
        server.abort();
    }

    #[test]
    fn guards_external_lengths_at_both_boundaries_without_retiming_local_markers() {
        use velvet_proto::timeline::{ChapterMarker, UserMarker};

        let actual = 1_400_000_u64;
        for difference in [14_999_i64, 15_000, 15_001, -14_999, -15_000, -15_001] {
            let reference = actual.checked_add_signed(difference).unwrap();
            let intro = intro_fixture(
                None,
                Some((10_000, 40_000)),
                None,
                None,
                Some(1_330_000),
                Some(reference),
            );
            let aniskip = EpisodeSegmentsResponse {
                timeline: vec![marker(
                    SegmentKind::Recap,
                    SegmentSource::AniSkip,
                    0,
                    9_000,
                    Some(reference),
                    false,
                )],
                ..Default::default()
            };
            let merged = merge_timeline(
                intro.clone(),
                aniskip.clone(),
                TimelineInput {
                    chapters: vec![ChapterMarker {
                        index: 2,
                        title: "Scene".into(),
                        start_ms: 60_000,
                        end_ms: 90_000,
                        kind: Some(SegmentKind::Scene),
                    }],
                    user_markers: vec![UserMarker {
                        kind: SegmentKind::Preview,
                        start_ms: 1_370_000,
                        end_ms: 1_390_000,
                    }],
                },
                Some(actual),
            );
            let rejected = difference.unsigned_abs() > 15_000;
            assert_eq!(merged.segments.len(), if rejected { 0 } else { 2 });
            assert_eq!(
                merged.rejected_sources,
                if rejected {
                    vec![SegmentSource::IntroDb, SegmentSource::AniSkip]
                } else {
                    vec![]
                }
            );
            assert_eq!(merged.chapters.len(), 1);
            assert_eq!(merged.suppress_up_next, !rejected);
            assert_eq!(
                merge_timeline(intro, aniskip, TimelineInput::default(), None)
                    .segments
                    .len(),
                2
            );
        }
    }

    #[test]
    fn preserves_chapters_and_prioritizes_user_and_chapter_with_touching_bounds() {
        use velvet_proto::timeline::{ChapterMarker, UserMarker};
        let chapter = |index, title: &str, start_ms, end_ms, kind| ChapterMarker {
            index,
            title: title.into(),
            start_ms,
            end_ms,
            kind,
        };
        let intro = intro_fixture(
            Some((0, 20_000)),
            Some((25_000, 70_000)),
            None,
            None,
            None,
            None,
        );
        let ani = EpisodeSegmentsResponse {
            timeline: vec![marker(
                SegmentKind::Intro,
                SegmentSource::AniSkip,
                100_000,
                140_000,
                Some(600_000),
                false,
            )],
            ..Default::default()
        };
        let result = merge_timeline(
            intro,
            ani,
            TimelineInput {
                chapters: vec![
                    chapter(3, "Unlabeled scene", 91_000, 200_000, None),
                    chapter(1, "Opening", 30_000, 90_000, Some(SegmentKind::Intro)),
                    chapter(0, "Recap", 0, 30_000, Some(SegmentKind::Recap)),
                    chapter(5, "Past EOF", 600_001, 650_000, None),
                ],
                user_markers: vec![UserMarker {
                    kind: SegmentKind::Recap,
                    start_ms: 0,
                    end_ms: 30_000,
                }],
            },
            Some(600_000),
        );
        assert_eq!(
            result
                .segments
                .iter()
                .map(|segment| (segment.kind, segment.source))
                .collect::<Vec<_>>(),
            [
                (SegmentKind::Recap, SegmentSource::User),
                (SegmentKind::Intro, SegmentSource::Chapter)
            ]
        );
        assert_eq!(
            result
                .chapters
                .iter()
                .map(|chapter| chapter.index)
                .collect::<Vec<_>>(),
            [0, 1, 3]
        );
        assert_eq!(result.timeline.len(), 2);
    }

    #[test]
    fn suppression_uses_latest_actionable_credits_and_ignores_mixed_endings() {
        use velvet_proto::timeline::UserMarker;
        let actual = 600_000;
        let credits = |end| UserMarker {
            kind: SegmentKind::Credits,
            start_ms: 540_000,
            end_ms: end,
        };
        for ending in [584_999, 585_000, 585_001, 600_000] {
            let timeline = merge_timeline(
                Default::default(),
                Default::default(),
                TimelineInput {
                    user_markers: vec![
                        UserMarker {
                            kind: SegmentKind::Credits,
                            start_ms: 260_000,
                            end_ms: 290_000,
                        },
                        credits(ending),
                    ],
                    ..Default::default()
                },
                Some(actual),
            );
            assert_eq!(timeline.suppress_up_next, ending == 584_999);
            assert_eq!(
                timeline.outro_start_ms,
                (ending >= 585_000).then_some(540_000)
            );
        }
        let mixed = EpisodeSegmentsResponse {
            timeline: vec![
                marker(
                    SegmentKind::Credits,
                    SegmentSource::AniSkip,
                    540_000,
                    570_000,
                    Some(actual),
                    true,
                ),
                marker(
                    SegmentKind::Credits,
                    SegmentSource::AniSkip,
                    540_000,
                    570_000,
                    Some(actual),
                    false,
                ),
            ],
            ..Default::default()
        };
        let preview = TimelineInput {
            user_markers: vec![UserMarker {
                kind: SegmentKind::Preview,
                start_ms: 575_000,
                end_ms: 587_000,
            }],
            ..Default::default()
        };
        let result = merge_timeline(Default::default(), mixed.clone(), preview, Some(actual));
        assert!(!result.suppress_up_next);
        assert!(result.timeline[0].display_only);
        let intro = intro_fixture(None, None, None, None, Some(540_000), None);
        let result = merge_timeline(intro, mixed, Default::default(), Some(actual));
        assert_eq!(result.outro_start_ms, Some(540_000));
        let post = snapshot_from_csv(&format!(
            "{CSV_HEADER}\n\
            tt1234567,f,1,1,outro,540000,570000,1.0,1,2026-12-01T00:00:00Z\n\
            tt1234567,f,1,1,post-credits,575000,580000,1.0,1,2026-12-01T00:00:00Z\n"
        ))
        .lookup_episode(IMDB, 1, 1);
        let result = merge_timeline(post, Default::default(), Default::default(), None);
        assert!(result.suppress_up_next);
        assert_eq!(result.outro_start_ms, None);
    }

    #[test]
    fn legacy_intro_and_recap_survive_partial_overlap_without_duration() {
        for recap_end in [25_000, 26_000, 30_000] {
            let intro = snapshot_from_csv(&format!(
                "{CSV_HEADER}\n\
                tt1234567,f,1,1,recap,0,{recap_end},1.0,1,2026-12-01T00:00:00Z\n\
                tt1234567,f,1,1,intro,24000,80000,1.0,1,2026-12-01T00:00:00Z\n"
            ))
            .lookup_episode(IMDB, 1, 1);
            let result = merge_timeline(intro, Default::default(), Default::default(), None);
            assert_eq!(result.segments.len(), 2);
            assert_eq!(result.segments[0].kind, SegmentKind::Recap);
            assert_eq!(result.segments[0].end_ms, 24_000);
            assert_eq!(result.segments[1].kind, SegmentKind::Intro);
            assert_eq!(result.segments[1].start_ms, 24_000);
            assert_eq!(result.segments[1].end_ms, 80_000);
        }
    }

    #[test]
    fn out_of_bounds_intro_does_not_shorten_the_recap() {
        let intro = snapshot_from_csv(&format!(
            "{CSV_HEADER}\n\
            tt1234567,f,1,1,recap,0,30000,1.0,1,2026-12-01T00:00:00Z\n\
            tt1234567,f,1,1,intro,24000,80000,1.0,1,2026-12-01T00:00:00Z\n"
        ))
        .lookup_episode(IMDB, 1, 1);
        let result = merge_timeline(intro, Default::default(), Default::default(), Some(60_000));
        assert_eq!(result.segments.len(), 1);
        assert_eq!(result.segments[0].kind, SegmentKind::Recap);
        assert_eq!(result.segments[0].end_ms, 30_000);
    }

    #[test]
    fn legacy_adjacent_skips_and_near_eof_chapters_survive_rounding() {
        use velvet_proto::timeline::ChapterMarker;
        let intro = snapshot_from_csv(&format!(
            "{CSV_HEADER}\n\
            tt1234567,f,1,1,recap,0,25000,1.0,1,2026-12-01T00:00:00Z\n\
            tt1234567,f,1,1,intro,24000,80000,1.0,1,2026-12-01T00:00:00Z\n\
            tt1234567,f,1,1,outro,540000,540000,1.0,1,2026-12-01T00:00:00Z\n"
        ))
        .lookup_episode(IMDB, 1, 1);
        let result = merge_timeline(
            intro,
            Default::default(),
            TimelineInput {
                chapters: vec![ChapterMarker {
                    index: 0,
                    title: "Final scene".into(),
                    start_ms: 580_000,
                    end_ms: 600_024,
                    kind: None,
                }],
                ..Default::default()
            },
            Some(600_000),
        );
        assert_eq!(result.segments.len(), 2);
        assert_eq!(result.segments[0].end_ms, result.segments[1].start_ms);
        assert_eq!(result.outro_start_ms, Some(540_000));
        assert_eq!(result.chapters[0].end_ms, 600_000);
    }

    #[test]
    fn post_credits_survive_an_overlapping_outline_for_suppression_only() {
        use velvet_proto::timeline::UserMarker;
        let intro = snapshot_from_csv(&format!(
            "{CSV_HEADER}\n\
            tt1234567,f,1,1,post-credits,580000,590000,1.0,1,2026-12-01T00:00:00Z\n"
        ))
        .lookup_episode(IMDB, 1, 1);
        let result = merge_timeline(
            intro,
            Default::default(),
            TimelineInput {
                user_markers: vec![UserMarker {
                    kind: SegmentKind::Credits,
                    start_ms: 540_000,
                    end_ms: 600_000,
                }],
                ..Default::default()
            },
            Some(600_000),
        );
        assert_eq!(result.timeline.len(), 1);
        assert_eq!(result.timeline[0].interval.kind, SegmentKind::Credits);
        assert!(result.suppress_up_next);
        assert_eq!(result.outro_start_ms, None);
    }

    #[test]
    fn bounded_actionable_markers_win_over_mixed_and_outro_hints() {
        use velvet_proto::timeline::UserMarker;
        let mut intro = intro_fixture(None, None, None, None, Some(540_000), None);
        let ani = EpisodeSegmentsResponse {
            timeline: vec![
                marker(
                    SegmentKind::Intro,
                    SegmentSource::AniSkip,
                    130_000,
                    180_000,
                    Some(600_000),
                    true,
                ),
                marker(
                    SegmentKind::Credits,
                    SegmentSource::AniSkip,
                    510_000,
                    535_000,
                    Some(600_000),
                    true,
                ),
            ],
            ..Default::default()
        };
        let result = merge_timeline(
            intro.clone(),
            ani,
            TimelineInput {
                user_markers: vec![
                    UserMarker {
                        kind: SegmentKind::Intro,
                        start_ms: 30_000,
                        end_ms: 120_000,
                    },
                    UserMarker {
                        kind: SegmentKind::Credits,
                        start_ms: 586_000,
                        end_ms: 600_000,
                    },
                ],
                ..Default::default()
            },
            Some(600_000),
        );
        assert_eq!(result.timeline.len(), 2);
        assert_eq!(result.outro_start_ms, None);
        assert!(!result.suppress_up_next);
        intro.outro_start_ms = Some(598_000);
        intro.reference_duration_ms = Some(620_000);
        let guarded = merge_timeline(intro, Default::default(), Default::default(), Some(600_000));
        assert_eq!(guarded.rejected_sources, [SegmentSource::IntroDb]);
    }

    #[tokio::test]
    async fn bulk_introdb_and_aniskip_merge_different_file_cuts_with_zero_per_episode_introdb() {
        let csv =
            format!("{CSV_HEADER}\ntt1234567,f,1,1,intro,30000,80000,1.0,1,2026-12-01T00:00:00Z\n");
        let gz = Arc::new(gzip_bytes(csv.as_bytes()));
        let manifest = Arc::new(manifest_json_for(&gz, 1));
        let manifest_hits = Arc::new(AtomicUsize::new(0));
        let legacy_intro_hits = Arc::new(AtomicUsize::new(0));
        let ani_hits = Arc::new(AtomicUsize::new(0));
        let (m_calls, legacy_calls, ani_calls) = (
            manifest_hits.clone(),
            legacy_intro_hits.clone(),
            ani_hits.clone(),
        );
        let (m_body, s_body) = (manifest.clone(), gz.clone());
        let (origin, mock) = start_mock(
            Router::new()
                .route(
                    "/latest/manifest.json",
                    get(move || {
                        let calls = m_calls.clone();
                        let body = m_body.clone();
                        async move {
                            calls.fetch_add(1, Ordering::Relaxed);
                            (*body).clone()
                        }
                    }),
                )
                .route(
                    "/latest/segments.csv.gz",
                    get(move || {
                        let body = s_body.clone();
                        async move { (*body).clone() }
                    }),
                )
                .route(
                    "/segments",
                    get(move || {
                        let calls = legacy_calls.clone();
                        async move {
                            calls.fetch_add(1, Ordering::Relaxed);
                            StatusCode::INTERNAL_SERVER_ERROR
                        }
                    }),
                )
                .route(
                    "/v2/skip-times/778/6",
                    get(move |req: Request| {
                        let calls = ani_calls.clone();
                        async move {
                            let query = req.uri().query().unwrap();
                            let values: Vec<_> =
                                url::form_urlencoded::parse(query.as_bytes()).collect();
                            assert_eq!(values.iter().filter(|(key, _)| key == "types[]").count(), 5);
                            assert!(
                                values
                                    .iter()
                                    .any(|(key, value)| key == "episodeLength" && value == "1440")
                            );
                            calls.fetch_add(1, Ordering::Relaxed);
                            r#"{"found":true,"results":[
                                {"skipType":"recap","interval":{"startTime":0,"endTime":25},"episodeLength":1425},
                                {"skipType":"mixed-ed","interval":{"startTime":1390,"endTime":1410},"episodeLength":1425}
                            ]}"#
                        }
                    }),
                ),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let state = test_brain(dir.path(), &origin).await;
        let (api, server) = start_mock(crate::http::create_router(state)).await;
        let client = reqwest::Client::new();
        let url = |duration| {
            format!(
                "{api}/api/v1/series/42/season/1/episode/1/segments?mal_id=778&mal_episode=6&actual_duration_ms={duration}"
            )
        };
        let a = client.get(url(1_440_000)).send();
        let b = client
            .post(url(1_440_001))
            .json(&serde_json::json!({
                "chapters":[{"index":0,"title":"Opening","start_ms":32000,"end_ms":82000,"kind":"intro"}]
            }))
            .send();
        let (a, b) = tokio::join!(a, b);
        let a: EpisodeSegmentsResponse = a.unwrap().json().await.unwrap();
        let b: EpisodeSegmentsResponse = b.unwrap().json().await.unwrap();
        assert_eq!(a.segments.len(), 2);
        assert_eq!(a.timeline.len(), 3);
        assert!(a.timeline[2].display_only);
        assert!(!a.suppress_up_next);
        assert_eq!(b.segments.len(), 1);
        assert_eq!(b.segments[0].source, SegmentSource::Chapter);
        assert_eq!(b.chapters.len(), 1);
        // AniSkip (1,425s ref vs 1,440.001s actual -> 15,001 ms drift) is rejected;
        // IntroDB has no reference duration so its intro loses only to the higher-priority Chapter.
        assert_eq!(b.rejected_sources, [SegmentSource::AniSkip]);
        assert_eq!(manifest_hits.load(Ordering::Relaxed), 1);
        assert_eq!(legacy_intro_hits.load(Ordering::Relaxed), 0);
        assert_eq!(ani_hits.load(Ordering::Relaxed), 1);
        assert_eq!(
            client
                .get(format!(
                    "{api}/api/v1/series/42/season/1/episode/1/segments?mal_id=778"
                ))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
        server.abort();
        mock.abort();
    }

    #[tokio::test]
    async fn a_collision_in_the_bounded_cache_cannot_leak_another_episode() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_brain(dir.path(), "http://127.0.0.1:1").await;
        let key = "segments:v1:aniskip:mal:778:1:1440";
        let slot = segment_cache_slot(key);
        let collision = (2..200_000)
            .map(|episode| format!("segments:v1:aniskip:mal:778:{episode}:1440"))
            .find(|key| segment_cache_slot(key) == slot)
            .unwrap();
        let entry = CacheEntry {
            response: intro_fixture(None, Some((1000, 5000)), None, None, None, None),
            confirmed_absent: false,
        };
        store_cache(&state, key, &entry).await;
        assert!(read_cache(&state, key).await.is_some());
        assert!(read_cache(&state, &collision).await.is_none());
    }

    #[tokio::test]
    async fn aniskip_negative_cache_and_rate_limit_are_provider_local() {
        let gz = Arc::new(gzip_bytes(SAMPLE_CSV.as_bytes()));
        let manifest = Arc::new(manifest_json_for(&gz, 7));
        let calls = Arc::new(AtomicUsize::new(0));
        let mock_calls = calls.clone();
        let (m_body, s_body) = (manifest.clone(), gz.clone());
        let (origin, server) = start_mock(
            Router::new()
                .route(
                    "/latest/manifest.json",
                    get(move || {
                        let body = m_body.clone();
                        async move { (*body).clone() }
                    }),
                )
                .route(
                    "/latest/segments.csv.gz",
                    get(move || {
                        let body = s_body.clone();
                        async move { (*body).clone() }
                    }),
                )
                .route(
                    "/v2/skip-times/778/{episode}",
                    get(
                        move |axum::extract::Path(episode): axum::extract::Path<u32>| {
                            let calls = mock_calls.clone();
                            async move {
                                calls.fetch_add(1, Ordering::Relaxed);
                                match episode {
                                    1 => Response::builder()
                                        .status(404)
                                        .body(Body::from(r#"{"found":false,"results":[]}"#))
                                        .unwrap(),
                                    2 => Response::builder()
                                        .status(404)
                                        .body(Body::from("not upstream JSON"))
                                        .unwrap(),
                                    _ => Response::builder()
                                        .status(429)
                                        .header("retry-after", "999999999")
                                        .body(Body::empty())
                                        .unwrap(),
                                }
                            }
                        },
                    ),
                ),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let state = test_brain(dir.path(), &origin).await;
        let deadline = || Instant::now() + LOOKUP_TIMEOUT;
        for episode in [1, 1, 2, 2, 3, 4] {
            let response = cached_aniskip(&state, 778, episode, 1440, deadline()).await;
            assert!(response.timeline.is_empty());
        }
        assert_eq!(calls.load(Ordering::Relaxed), 3);
        let good = read_cache(&state, "segments:v1:aniskip:mal:778:1:1440")
            .await
            .unwrap()
            .0;
        assert!(good.confirmed_absent);
        assert!(
            read_cache(&state, "segments:v1:aniskip:mal:778:2:1440")
                .await
                .is_none()
        );
        {
            let aniskip = state.segments.aniskip.lock().unwrap();
            assert!(
                aniskip
                    .cooldown
                    .is_some_and(|until| until <= Instant::now() + MAX_COOLDOWN)
            );
            let sync = state.segments.introdb.sync.lock().unwrap();
            assert!(sync.next_retry_at.is_none());
        }
        let result = intro_segments(&state, show_42(1, 1)).await;
        assert_eq!(result.segments.len(), 2);
        server.abort();
    }

    #[tokio::test]
    async fn mal_alias_translation_resolves_later_cours_and_rejects_ambiguity() {
        use velvet_proto::{EntityAlias, EntityKind, WorkDomain, WorkRecord};

        let dir = tempfile::tempdir().unwrap();
        let state = test_brain(dir.path(), "http://127.0.0.1:1").await;
        let work = state
            .db
            .create_work(&WorkRecord::new(
                EntityKind::Cour,
                WorkDomain::Anime,
                "Cour Two",
            ))
            .await
            .unwrap();
        let mut tmdb = EntityAlias::new("tmdb", "tv", "900", work);
        tmdb.span = Some(AliasSpan {
            season: Some(2),
            ep_start: Some(13),
            ep_end: Some(24),
            work_ep_start: None,
        });
        state.db.upsert_alias(&tmdb).await.unwrap();
        let mal = EntityAlias::new("mal", "anime", "778", work);
        state.db.upsert_alias(&mal).await.unwrap();
        assert_eq!(mal_coordinates(&state, 900, 2, 18).await, Some((778, 6)));
        assert_eq!(mal_coordinates(&state, 900, 2, 25).await, None);
        assert_eq!(mal_coordinates(&state, 900, 1, 18).await, None);
        let other = EntityAlias::new("mal", "anime", "779", work);
        state.db.upsert_alias(&other).await.unwrap();
        assert_eq!(mal_coordinates(&state, 900, 2, 18).await, None);
        let ranged = AliasSpan {
            season: None,
            ep_start: Some(20),
            ep_end: Some(31),
            work_ep_start: Some(50),
        };
        for episode in 20..=31 {
            assert_eq!(
                from_work(Some(ranged), ranged.relative_episode(episode).unwrap()),
                Some(episode)
            );
        }
        assert_eq!(from_work(Some(ranged), 62), None);
        assert_eq!(from_work(Some(ranged), 49), None);
    }
}
