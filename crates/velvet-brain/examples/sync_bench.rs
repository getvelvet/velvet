//! End-to-end media-server sync + local NAS rescan + DB contention benchmark.
//!
//! ```sh
//! CARGO_BUILD_JOBS=6 nice -n 10 cargo run -q --release -p velvet-brain --example sync_bench [-- --holdout]
//! ```
//!
//! Drives the REAL production paths (`sync_adapter` identity/artwork/generation-
//! fenced atomic publish, and the periodic non-forced local scan) against local
//! mock servers with a fixed 5 ms LAN RTT per request:
//!
//! * Jellyfin: 200 series + 2,000 movies + 8,000 episodes (`PAGE_SIZE=500`),
//!   `ImageTags.Primary` posters drawn from 200 unique 16x24 PNGs. By default
//!   the two views fully overlap. Add `--split-jellyfin` for separate movie
//!   and show libraries with the same number of unique titles.
//! * Plex: 3 sections — 2,000 movies; 80 shows / 4,000 episodes via section
//!   `allLeaves`; 200 shows / 4,000 episodes whose section `allLeaves` 404s
//!   (per-show fallback) — plus thumbs.
//! * WebDAV: 10,000 videos across ~820 nested Depth-1 `207` directories with an
//!   `.srt` beside every 10th video.
//! * Local: 2,000 sparse 1 MiB Matroska files (50 dirs x 40) with real
//!   head probes, then a 1% delta (10 rewrites + 10 adds in 2 new dirs);
//!   `--holdout` uses a disjoint delta.
//!
//! While syncs and rescans run, a foreground task resolves streams every 50 ms
//! round-robin over 1,024 distinct `movie:{tmdb}` ids (beats the 45 s resolve
//! cache, so every call reaches `velvet-db`). Before any timing, a rollback gate
//! injects mid-transaction failures into both bulk publishers on a throwaway DB
//! and exits non-zero (with no `METRIC` lines) unless the old snapshot survives.
//!
//! `METRIC composite = sync_wall_ms + 10 * resolve_p95_ms + 2 * peak_rss_mib`,
//! where `sync_wall_ms = jellyfin_sync_ms + plex_sync_ms + webdav_crawl_ms +
//! local_rescan_ms + delta_rescan_ms + db_publish_ms` (each `*_sync_ms` /
//! `webdav_crawl_ms` is the full `sync_adapter` wall time; `db_publish_ms`,
//! also emitted as `turso_publish_ms` for baseline compatibility, sums every
//! adapter and local publish phase).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path as AxPath, Query, State};
use axum::http::{HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use velvet_artwork::image::{ImageBuffer, Rgb};
use velvet_brain::BrainState;
use velvet_brain::config::{
    BrainConfig, LocalLibraryConfig, LocalLibraryKind, write_secrets_atomic,
};
use velvet_db::VelvetDb;
use velvet_db::adapters::{
    AdapterItem, AdapterItemUpdate, AdapterScope, AdapterSidecar, AdapterUnit, AdapterVariant,
    AdapterVariantUpdate,
};
use velvet_db::local::{FileRevision, LocalFile, LocalFileUpdate, LocalLibrary, LocalUnit};
use velvet_plugins::{AdapterSecret, SecretConfig};
use velvet_proto::{
    AdapterKind, AdapterSyncState, DeviceProfile, ExternalIds, MediaKind, StreamResolveRequest,
};

const RTT: Duration = Duration::from_millis(5);
const RESOLVE_EVERY: Duration = Duration::from_millis(50);
const RESOLVE_IDS: u64 = 1_024;
const MOVIE_TMDB_BASE: i64 = 200_000;
const SHOW_TMDB_BASE: i64 = 100_000;
const POSTERS: usize = 200;
const ART_PROBES_PER_ADAPTER: usize = 48;

const JF_SERIES: usize = 200;
const JF_MOVIES: usize = 2_000;
const JF_EPISODES: usize = 8_000;

const PLEX_MOVIES: usize = 2_000;
const PLEX_S2_SHOWS: usize = 80;
const PLEX_S2_EPS_PER_SHOW: usize = 50;
const PLEX_S3_SHOWS: usize = 200;
const PLEX_S3_EPS_PER_SHOW: usize = 20;
const PLEX_PAGE: usize = 500;

const DAV_GROUPS: usize = 25;
const DAV_MOVIE_DIRS_PER_GROUP: usize = 16;
const DAV_FILES_PER_MOVIE_DIR: usize = 5;
const DAV_SHOWS: usize = 80;
const DAV_SEASONS: usize = 4;
const DAV_EPS_PER_SEASON: usize = 25;

const LOCAL_DIRS: usize = 50;
const LOCAL_FILES_PER_DIR: usize = 40;
const LOCAL_FILE_SIZE: u64 = 1024 * 1024;

// ---------------------------------------------------------------------------
// Shared mock plumbing
// ---------------------------------------------------------------------------

fn png(index: usize) -> Vec<u8> {
    let seed = index as u32;
    let img: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_fn(16, 24, |x, y| {
        Rgb([
            (x * 12 + seed) as u8,
            (y * 9 + seed * 7) as u8,
            (seed * 13 + 40) as u8,
        ])
    });
    let mut out = Vec::new();
    img.write_to(
        &mut std::io::Cursor::new(&mut out),
        velvet_artwork::image::ImageFormat::Png,
    )
    .expect("encode png");
    out
}

#[derive(Clone)]
struct Mock {
    posters: Arc<Vec<Bytes>>,
    /// Bumped to change 1% of items (warm resync trace).
    version: Arc<AtomicU32>,
}

impl Mock {
    fn new() -> Self {
        Self {
            posters: Arc::new((0..POSTERS).map(|i| Bytes::from(png(i))).collect()),
            version: Arc::new(AtomicU32::new(0)),
        }
    }

    fn poster(&self, key: &str) -> Bytes {
        let h = key
            .bytes()
            .fold(0usize, |a, b| a.wrapping_mul(31).wrapping_add(b as usize));
        self.posters[h % POSTERS].clone()
    }

    fn etag(&self, index: usize) -> String {
        let v = self.version.load(Ordering::Relaxed);
        if v > 0 && index.is_multiple_of(100) {
            format!("v{v}")
        } else {
            "v0".into()
        }
    }
}

fn json_response(body: &Value) -> Response {
    let mut resp = (StatusCode::OK, serde_json::to_vec(body).unwrap()).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    resp
}

fn png_response(bytes: Bytes) -> Response {
    let mut resp = (StatusCode::OK, bytes).into_response();
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("image/png"));
    resp
}

async fn spawn(app: Router) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    addr
}

fn qnum(q: &HashMap<String, String>, key: &str) -> usize {
    q.get(key).and_then(|v| v.parse().ok()).unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Jellyfin
// ---------------------------------------------------------------------------

fn jf_media_source(id: &str, path: &str, etag: &str) -> Value {
    json!({
        "Id": id, "Path": path, "Container": "mkv", "Size": 4_000_000_000i64,
        "Bitrate": 12_000_000, "RunTimeTicks": 72_000_000_000i64, "ETag": etag,
        "SupportsDirectStream": true, "IsInfiniteStream": false,
        "MediaStreams": [
            {"Type": "Video", "Index": 0, "Codec": "hevc", "Width": 3840, "Height": 2160,
             "BitDepth": 10, "VideoRange": "HDR", "VideoRangeType": "HDR10"},
            {"Type": "Audio", "Index": 1, "Codec": "eac3", "Channels": 6, "Language": "eng",
             "IsDefault": true},
            {"Type": "Subtitle", "Index": 2, "Codec": "subrip", "Language": "eng"}
        ]
    })
}

fn jf_items(m: &Mock, types: &str, start: usize, limit: usize, parent: Option<&str>) -> Value {
    if types == "Series" {
        if parent == Some("lib1") {
            return json!({"Items": [], "TotalRecordCount": 0});
        }
        let items: Vec<Value> = (start..JF_SERIES.min(start + limit))
            .map(|i| {
                json!({
                    "Id": format!("s{i:04}"), "Name": format!("Bench Show {i:04}"), "Type": "Series",
                    "ProviderIds": {"Tmdb": (SHOW_TMDB_BASE + i as i64).to_string(),
                                    "Tvdb": (300_000 + i).to_string()},
                    "Genres": ["Drama"]
                })
            })
            .collect();
        return json!({"Items": items, "TotalRecordCount": JF_SERIES});
    }
    let (offset, total) = match parent {
        Some("lib1") => (0, JF_MOVIES),
        Some("lib2") => (JF_MOVIES, JF_EPISODES),
        None => (0, JF_MOVIES + JF_EPISODES),
        Some(_) => panic!("unexpected Jellyfin view"),
    };
    let items: Vec<Value> = (start..total.min(start + limit))
        .map(|position| {
            let i = offset + position;
            let etag = m.etag(i);
            if i < JF_MOVIES {
                let id = format!("m{i:05}");
                json!({
                    "Id": id, "Name": format!("Bench Movie {i:05}"), "Type": "Movie",
                    "ProductionYear": 1990 + (i % 30) as i64, "Overview": "A benchmark film.",
                    "Genres": ["Action"], "RunTimeTicks": 72_000_000_000i64,
                    "DateCreated": "2024-01-01T00:00:00Z",
                    "Path": format!("/media/movies/Bench Movie {i:05}.mkv"),
                    "ProviderIds": {"Tmdb": (MOVIE_TMDB_BASE + i as i64).to_string(),
                                    "Imdb": format!("tt{:07}", 1_000_000 + i)},
                    "ImageTags": {"Primary": format!("p{i}{etag}")},
                    "MediaSources": [jf_media_source(&id, &format!("/media/movies/Bench Movie {i:05}.mkv"), &etag)]
                })
            } else {
                let e = i - JF_MOVIES;
                let show = e / (JF_EPISODES / JF_SERIES);
                let ep = e % (JF_EPISODES / JF_SERIES) + 1;
                let id = format!("e{e:05}");
                let path = format!("/media/tv/Bench Show {show:04}/S01E{ep:02}.mkv");
                json!({
                    "Id": id, "Name": format!("Episode {ep}"), "Type": "Episode",
                    "SeriesId": format!("s{show:04}"), "SeriesName": format!("Bench Show {show:04}"),
                    "ParentIndexNumber": 1, "IndexNumber": ep,
                    "RunTimeTicks": 27_000_000_000i64, "DateCreated": "2024-02-01T00:00:00Z",
                    "Path": path, "ProviderIds": {"Tmdb": "999"},
                    "ImageTags": {"Primary": format!("p{i}{etag}")},
                    "MediaSources": [jf_media_source(&id, &path, &etag)]
                })
            }
        })
        .collect();
    json!({"Items": items, "TotalRecordCount": total})
}

async fn spawn_jellyfin(m: Mock, split: bool) -> SocketAddr {
    let app = Router::new()
        .route(
            "/System/Info",
            get(|| async {
                tokio::time::sleep(RTT).await;
                json_response(&json!({"Id": "bench-jf", "ServerName": "Bench Jellyfin", "Version": "10.10.3"}))
            }),
        )
        .route(
            "/Users/Me",
            get(|| async {
                tokio::time::sleep(RTT).await;
                json_response(&json!({"Id": "user", "Policy": {"IsDisabled": false}}))
            }),
        )
        .route(
            "/Users/user/Views",
            get(|| async {
                tokio::time::sleep(RTT).await;
                json_response(&json!({"Items": [
                    {"Id": "lib1", "Name": "Movies", "Type": "CollectionFolder"},
                    {"Id": "lib2", "Name": "Shows", "Type": "CollectionFolder"}
                ], "TotalRecordCount": 2}))
            }),
        )
        .route(
            "/Users/user/Items",
            get(move |State(m): State<Mock>, Query(q): Query<HashMap<String, String>>| async move {
                tokio::time::sleep(RTT).await;
                let parent = split.then(|| q["ParentId"].as_str());
                json_response(&jf_items(&m, &q["IncludeItemTypes"], qnum(&q, "StartIndex"), qnum(&q, "Limit").max(1), parent))
            }),
        )
        .route(
            "/Items/{id}/Images/{kind}",
            get(|State(m): State<Mock>, AxPath((id, _kind)): AxPath<(String, String)>| async move {
                tokio::time::sleep(RTT).await;
                png_response(m.poster(&id))
            }),
        )
        .with_state(m);
    spawn(app).await
}

// ---------------------------------------------------------------------------
// Plex
// ---------------------------------------------------------------------------

fn plex_media(part_id: usize, file: &str) -> Value {
    json!([{
        "id": part_id, "duration": 7_200_000, "bitrate": 12_000, "width": 3840, "height": 2160,
        "videoCodec": "hevc", "audioCodec": "eac3", "audioChannels": 6, "container": "mkv",
        "Part": [{
            "id": part_id, "key": format!("/library/parts/{part_id}/1700000000/file.mkv"),
            "file": file, "size": 4_000_000_000i64, "duration": 7_200_000, "container": "mkv",
            "Stream": [
                {"id": 1, "streamType": 1, "codec": "hevc", "width": 3840, "height": 2160, "bitDepth": 10},
                {"id": 2, "streamType": 2, "codec": "eac3", "channels": 6, "languageCode": "eng", "default": 1}
            ]
        }]
    }])
}

/// Rating keys: movies 10_000+, s2 shows 20_000+, s3 shows 30_000+, episodes 40_000+.
fn plex_movie(m: &Mock, i: usize) -> Value {
    let key = 10_000 + i;
    json!({
        "ratingKey": key.to_string(), "type": "movie", "title": format!("Plex Movie {i:05}"),
        "year": 1990 + (i % 30), "summary": "A benchmark film.", "duration": 7_200_000,
        "guid": format!("plex://movie/{key}"), "addedAt": 1_700_000_000 + i,
        "thumb": format!("/library/metadata/{key}/thumb/{}", m.etag(i)),
        "Guid": [{"id": format!("tmdb://{}", MOVIE_TMDB_BASE + i as i64)},
                 {"id": format!("imdb://tt{:07}", 1_000_000 + i)}],
        "Genre": [{"tag": "Action"}],
        "Media": plex_media(key, &format!("/data/movies/Plex Movie {i:05}.mkv"))
    })
}

fn plex_show(key: usize, n: usize) -> Value {
    json!({
        "ratingKey": key.to_string(), "type": "show", "title": format!("Plex Show {n:04}"),
        "guid": format!("plex://show/{key}"),
        "thumb": format!("/library/metadata/{key}/thumb/1"),
        "Guid": [{"id": format!("tmdb://{}", SHOW_TMDB_BASE + n as i64)}],
        "Genre": [{"tag": "Drama"}]
    })
}

fn plex_episode(m: &Mock, show_key: usize, show_n: usize, ep: usize, global: usize) -> Value {
    let key = 40_000 + global;
    json!({
        "ratingKey": key.to_string(), "type": "episode", "title": format!("Episode {ep}"),
        "grandparentRatingKey": show_key.to_string(), "grandparentTitle": format!("Plex Show {show_n:04}"),
        "parentIndex": 1, "index": ep, "duration": 2_700_000, "addedAt": 1_700_100_000 + global,
        "thumb": format!("/library/metadata/{key}/thumb/{}", m.etag(global)),
        "Media": plex_media(key, &format!("/data/tv/Plex Show {show_n:04}/S01E{ep:02}.mkv"))
    })
}

/// Global episode index ranges: s2 = 0..4000, s3 = 4000..8000.
fn plex_s2_episode(m: &Mock, g: usize) -> Value {
    let show = g / PLEX_S2_EPS_PER_SHOW;
    plex_episode(m, 20_000 + show, show, g % PLEX_S2_EPS_PER_SHOW + 1, g)
}

fn plex_page(items: Vec<Value>, start: usize, total: usize) -> Response {
    let mut resp = json_response(
        &json!({"MediaContainer": {"totalSize": total, "size": items.len(), "Metadata": items}}),
    );
    let h = resp.headers_mut();
    h.insert(
        "X-Plex-Container-Start",
        HeaderValue::from_str(&start.to_string()).unwrap(),
    );
    h.insert(
        "X-Plex-Container-Total-Size",
        HeaderValue::from_str(&total.to_string()).unwrap(),
    );
    resp
}

fn paged<F: Fn(usize) -> Value>(q: &HashMap<String, String>, total: usize, f: F) -> Response {
    let start = qnum(q, "X-Plex-Container-Start");
    let size = qnum(q, "X-Plex-Container-Size").clamp(1, PLEX_PAGE);
    let items = (start..total.min(start + size)).map(f).collect();
    plex_page(items, start, total)
}

async fn plex_section(
    State(m): State<Mock>,
    AxPath((section, what)): AxPath<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    tokio::time::sleep(RTT).await;
    match (section.as_str(), what.as_str()) {
        ("1", "all") => paged(&q, PLEX_MOVIES, |i| plex_movie(&m, i)),
        ("2", "all") => paged(&q, PLEX_S2_SHOWS, |i| plex_show(20_000 + i, i)),
        ("2", "allLeaves") => paged(&q, PLEX_S2_SHOWS * PLEX_S2_EPS_PER_SHOW, |g| {
            plex_s2_episode(&m, g)
        }),
        ("3", "all") => paged(&q, PLEX_S3_SHOWS, |i| {
            plex_show(30_000 + i, PLEX_S2_SHOWS + i)
        }),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn plex_metadata(
    State(m): State<Mock>,
    AxPath((key, what)): AxPath<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    tokio::time::sleep(RTT).await;
    let Ok(k) = key.parse::<usize>() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match what.as_str() {
        "allLeaves" if (30_000..30_000 + PLEX_S3_SHOWS).contains(&k) => {
            let show = k - 30_000;
            paged(&q, PLEX_S3_EPS_PER_SHOW, |e| {
                let g = PLEX_S2_SHOWS * PLEX_S2_EPS_PER_SHOW + show * PLEX_S3_EPS_PER_SHOW + e;
                plex_episode(&m, k, PLEX_S2_SHOWS + show, e + 1, g)
            })
        }
        "thumb" | "art" => png_response(m.poster(&key)),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn spawn_plex(m: Mock) -> SocketAddr {
    let app = Router::new()
        .route(
            "/",
            get(|| async {
                tokio::time::sleep(RTT).await;
                json_response(&json!({"MediaContainer": {
                    "friendlyName": "Bench Plex", "version": "1.40.0", "machineIdentifier": "bench-plex"
                }}))
            }),
        )
        .route(
            "/library/sections",
            get(|| async {
                tokio::time::sleep(RTT).await;
                json_response(&json!({"MediaContainer": {"Directory": [
                    {"key": "1", "title": "Movies", "type": "movie"},
                    {"key": "2", "title": "Shows", "type": "show"},
                    {"key": "3", "title": "Archive Shows", "type": "show"}
                ]}}))
            }),
        )
        .route("/library/sections/{section}/{what}", get(plex_section))
        .route("/library/metadata/{key}/{what}", get(plex_metadata))
        .route(
            "/library/metadata/{key}/{what}/{tag}",
            get(|State(m): State<Mock>, AxPath((key, _w, _t)): AxPath<(String, String, String)>| async move {
                tokio::time::sleep(RTT).await;
                png_response(m.poster(&key))
            }),
        )
        .with_state(m);
    spawn(app).await
}

// ---------------------------------------------------------------------------
// WebDAV
// ---------------------------------------------------------------------------

enum DavNode {
    Dir(Vec<(String, bool, usize)>),
    Missing,
}

/// Children of a directory: `(name, is_collection, global_video_index)`.
fn dav_list(segs: &[String]) -> DavNode {
    let s: Vec<&str> = segs.iter().map(String::as_str).collect();
    let dirs = |names: Vec<String>| DavNode::Dir(names.into_iter().map(|n| (n, true, 0)).collect());
    match s.as_slice() {
        [] => dirs(vec!["Movies".into(), "Shows".into()]),
        ["Movies"] => dirs((0..DAV_GROUPS).map(|g| format!("G{g:02}")).collect()),
        ["Movies", g] => {
            let Some(g) = g.strip_prefix('G').and_then(|n| n.parse::<usize>().ok()) else {
                return DavNode::Missing;
            };
            dirs(
                (0..DAV_MOVIE_DIRS_PER_GROUP)
                    .map(|d| {
                        let n = g * DAV_MOVIE_DIRS_PER_GROUP + d;
                        format!("Dav.Film.{n:04}.{}", 1980 + n % 40)
                    })
                    .collect(),
            )
        }
        ["Movies", _, dir] => {
            let Some(n) = dir.split('.').nth(2).and_then(|n| n.parse::<usize>().ok()) else {
                return DavNode::Missing;
            };
            let mut out = Vec::new();
            for (f, q) in ["2160p", "1080p", "720p", "576p", "480p"]
                .iter()
                .enumerate()
            {
                let idx = n * DAV_FILES_PER_MOVIE_DIR + f;
                let stem = format!("{dir}.{q}");
                out.push((format!("{stem}.mkv"), false, idx));
                if idx.is_multiple_of(10) {
                    out.push((format!("{stem}.en.srt"), false, idx));
                }
            }
            DavNode::Dir(out)
        }
        ["Shows"] => dirs((0..DAV_SHOWS).map(|n| format!("Dav.Show.{n:03}")).collect()),
        ["Shows", _] => dirs((1..=DAV_SEASONS).map(|k| format!("Season.{k}")).collect()),
        ["Shows", show, season] => {
            let (Some(n), Some(k)) = (
                show.rsplit('.')
                    .next()
                    .and_then(|n| n.parse::<usize>().ok()),
                season
                    .strip_prefix("Season.")
                    .and_then(|k| k.parse::<usize>().ok()),
            ) else {
                return DavNode::Missing;
            };
            let mut out = Vec::new();
            for e in 1..=DAV_EPS_PER_SEASON {
                let idx = 2_000 + (n * DAV_SEASONS + (k - 1)) * DAV_EPS_PER_SEASON + (e - 1);
                let stem = format!("{show}.S{k:02}E{e:02}");
                out.push((format!("{stem}.mkv"), false, idx));
                if idx.is_multiple_of(10) {
                    out.push((format!("{stem}.en.srt"), false, idx));
                }
            }
            DavNode::Dir(out)
        }
        _ => DavNode::Missing,
    }
}

fn dav_response(href: &str, collection: bool, size: u64, etag: &str) -> String {
    let rt = if collection {
        "<d:resourcetype><d:collection/></d:resourcetype>"
    } else {
        "<d:resourcetype/>"
    };
    format!(
        "<d:response><d:href>{href}</d:href><d:propstat><d:prop>{rt}\
         <d:getetag>\"{etag}\"</d:getetag><d:getlastmodified>Mon, 01 Jan 2024 00:00:00 GMT</d:getlastmodified>\
         <d:getcontentlength>{size}</d:getcontentlength></d:prop><d:status>HTTP/1.1 200 OK</d:status>\
         </d:propstat></d:response>"
    )
}

async fn dav_handler(State(m): State<Mock>, method: Method, uri: Uri) -> Response {
    tokio::time::sleep(RTT).await;
    if method.as_str() != "PROPFIND" {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let path = uri.path();
    let Some(rest) = path.strip_prefix("/dav") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let segs: Vec<String> = rest
        .split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let DavNode::Dir(children) = dav_list(&segs) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let base = if segs.is_empty() {
        "/dav/".to_owned()
    } else {
        format!("/dav/{}/", segs.join("/"))
    };
    let mut body = String::with_capacity(256 + children.len() * 420);
    body.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?><d:multistatus xmlns:d=\"DAV:\">");
    body.push_str(&dav_response(&base, true, 0, "dir"));
    for (name, collection, idx) in children {
        if collection {
            body.push_str(&dav_response(&format!("{base}{name}/"), true, 0, "dir"));
        } else {
            let size = if name.ends_with(".srt") {
                40_000
            } else {
                2_000_000_000
            };
            body.push_str(&dav_response(
                &format!("{base}{name}"),
                false,
                size,
                &m.etag(idx),
            ));
        }
    }
    body.push_str("</d:multistatus>");
    let mut resp = (StatusCode::from_u16(207).unwrap(), body).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    resp
}

async fn spawn_webdav(m: Mock) -> SocketAddr {
    let app = Router::new()
        .route("/dav", any(dav_handler))
        .route("/dav/", any(dav_handler))
        .route("/dav/{*rest}", any(dav_handler))
        .with_state(m);
    spawn(app).await
}

// ---------------------------------------------------------------------------
// Sparse Matroska fixture (valid EBML/Segment layout; probe + oshash succeed)
// ---------------------------------------------------------------------------

fn id_bytes(id: u32) -> Vec<u8> {
    let b = id.to_be_bytes();
    let skip = b.iter().position(|&x| x != 0).unwrap_or(3);
    b[skip..].to_vec()
}

fn size8(len: u64) -> [u8; 8] {
    let mut out = len.to_be_bytes();
    out[0] = 0x01;
    out
}

fn el(id: u32, body: &[u8]) -> Vec<u8> {
    let mut out = id_bytes(id);
    out.extend_from_slice(&size8(body.len() as u64));
    out.extend_from_slice(body);
    out
}

fn uint(id: u32, v: u64) -> Vec<u8> {
    el(id, &v.to_be_bytes())
}

fn text(id: u32, v: &str) -> Vec<u8> {
    el(id, v.as_bytes())
}

const SEGMENT: u32 = 0x1853_8067;
const SEEK_HEAD: u32 = 0x114D_9B74;
const INFO: u32 = 0x1549_A966;
const TRACKS: u32 = 0x1654_AE6B;
const CUES: u32 = 0x1C53_BB6B;
const CLUSTER: u32 = 0x1F43_B675;
const VOID: u32 = 0xEC;

/// `(head, tail)` byte runs of a `LOCAL_FILE_SIZE` Matroska file; the gap
/// between them is the (sparse, zero) Cluster payload. `tail_gen` changes
/// the tail bytes (and so the OpenSubtitles hash) without changing the size.
fn mkv_parts(index: usize, tail_gen: u32) -> (Vec<u8>, Vec<u8>) {
    let ebml = el(
        0x1A45_DFA3,
        &[
            uint(0x4286, 1),
            uint(0x42F7, 1),
            text(0x4282, "matroska"),
            uint(0x4287, 4),
            uint(0x4285, 2),
        ]
        .concat(),
    );
    let info = el(
        INFO,
        &[
            uint(0x2AD7B1, 1_000_000),
            el(0x4489, &1_380_000.0f64.to_be_bytes()),
            text(0x7BA9, &format!("velvet bench local {index:05}")),
        ]
        .concat(),
    );
    let track = |n: u64, kind: u64, codec: &str, extra: Vec<u8>| {
        el(
            0xAE,
            &[
                uint(0xD7, n),
                uint(0x73C5, n),
                uint(0x83, kind),
                text(0x86, codec),
                extra,
            ]
            .concat(),
        )
    };
    let tracks = el(
        TRACKS,
        &[
            track(
                1,
                1,
                "V_MPEG4/ISO/AVC",
                el(0xE0, &[uint(0xB0, 1920), uint(0xBA, 1080)].concat()),
            ),
            track(
                2,
                2,
                "A_AAC",
                [text(0x22B59C, "eng"), el(0xE1, &uint(0x9F, 2))].concat(),
            ),
        ]
        .concat(),
    );
    let void = el(VOID, format!("tail-{index:05}-{tail_gen:08}").as_bytes());
    let cues = el(CUES, &[0u8; 512]);
    let seek = |target: u32, pos: u64| {
        el(
            0x4DBB,
            &[el(0x53AB, &id_bytes(target)), uint(0x53AC, pos)].concat(),
        )
    };
    let seek_len = el(
        SEEK_HEAD,
        &[seek(INFO, 0), seek(TRACKS, 0), seek(CUES, 0)].concat(),
    )
    .len() as u64;
    let seg_header_len = 4 + 8;
    let seg_len = LOCAL_FILE_SIZE - ebml.len() as u64 - seg_header_len;
    let tail_len = (void.len() + cues.len()) as u64;
    let info_pos = seek_len;
    let tracks_pos = info_pos + info.len() as u64;
    let cluster_pos = tracks_pos + tracks.len() as u64;
    let cluster_payload = seg_len - cluster_pos - 12 - tail_len;
    let cues_pos = seg_len - cues.len() as u64;
    let seek_head = el(
        SEEK_HEAD,
        &[
            seek(INFO, info_pos),
            seek(TRACKS, tracks_pos),
            seek(CUES, cues_pos),
        ]
        .concat(),
    );
    let mut cluster_header = id_bytes(CLUSTER);
    cluster_header.extend_from_slice(&size8(cluster_payload));
    let mut head = ebml;
    head.extend_from_slice(&id_bytes(SEGMENT));
    head.extend_from_slice(&size8(seg_len));
    head.extend(seek_head);
    head.extend(info);
    head.extend(tracks);
    head.extend(cluster_header);
    let mut tail = void;
    tail.extend(cues);
    (head, tail)
}

fn write_mkv(path: &Path, index: usize, tail_gen: u32, bump: u64) {
    use std::io::{Seek, SeekFrom, Write};
    let (head, tail) = mkv_parts(index, tail_gen);
    let mut file = File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)
        .unwrap();
    file.set_len(LOCAL_FILE_SIZE).unwrap();
    file.write_all(&head).unwrap();
    file.seek(SeekFrom::Start(LOCAL_FILE_SIZE - tail.len() as u64))
        .unwrap();
    file.write_all(&tail).unwrap();
    file.set_modified(SystemTime::now() + Duration::from_secs(bump))
        .unwrap();
}

fn local_path(root: &Path, dir: &str, index: usize) -> PathBuf {
    root.join(dir).join(format!(
        "Local.Show.{dir}.S01E{:02}.mkv",
        index % LOCAL_FILES_PER_DIR + 1
    ))
}

fn build_local_tree(root: &Path) -> Vec<PathBuf> {
    fs::create_dir_all(root).unwrap();
    fs::write(root.join(".mounted"), b"").unwrap();
    let mut out = Vec::new();
    for d in 0..LOCAL_DIRS {
        let dir = format!("Show{d:02}");
        fs::create_dir_all(root.join(&dir)).unwrap();
        for f in 0..LOCAL_FILES_PER_DIR {
            let index = d * LOCAL_FILES_PER_DIR + f;
            let path = local_path(root, &dir, index);
            write_mkv(&path, index, 0, 0);
            out.push(path);
        }
    }
    out
}

/// Apply a 1% delta: 10 tail rewrites + 10 new files in 2 new dirs.
fn apply_delta(root: &Path, files: &[PathBuf], holdout: bool) -> Vec<String> {
    let offset = if holdout { 100 } else { 0 };
    let mut rewritten = Vec::new();
    for k in 0..10 {
        let index = offset + k * 200;
        write_mkv(&files[index], index, 1, 5);
        rewritten.push(
            files[index]
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        );
    }
    for d in 0..2 {
        let dir = if holdout {
            format!("Holdout{d}")
        } else {
            format!("Added{d}")
        };
        fs::create_dir_all(root.join(&dir)).unwrap();
        for f in 0..5 {
            let index = 10_000 + offset + d * 5 + f;
            write_mkv(&local_path(root, &dir, f), index, 0, 5);
        }
    }
    rewritten
}

// ---------------------------------------------------------------------------
// Rollback atomicity gate
// ---------------------------------------------------------------------------

fn gate_item(i: usize, label: &str) -> AdapterItemUpdate {
    let uid = format!("bench-item-{i:04}");
    let vuid = format!("bench-var-{i:04}");
    AdapterItemUpdate {
        item: AdapterItem {
            certification: None,
            library_keys: vec![],
            videos: Vec::new(),
            item_uid: uid.clone(),
            adapter_id: "gate".into(),
            upstream_id: format!("up{i}"),
            parent_upstream_id: None,
            media_kind: "series".into(),
            title: format!("{label} {i}"),
            norm_title: format!("{label} {i}").to_lowercase(),
            year: Some(2000),
            overview: String::new(),
            genres: vec![],
            runtime_mins: None,
            tmdb_id: Some(i as i64 + 1),
            imdb_id: None,
            tvdb_id: None,
            work_id: None,
            match_state: 1,
            poster_path: Some(format!("/p/{label}/{i}")),
            backdrop_path: None,
            landscape_path: None,
            clearlogo_path: None,
            poster_has_title: true,
            art_tag: Some(label.into()),
            date_added: None,
            missing_since: None,
        },
        units: vec![AdapterUnit {
            season: 1,
            episode: i as i64 + 1,
            abs_episode: None,
        }],
        variants: vec![AdapterVariantUpdate {
            variant: AdapterVariant {
                variant_uid: vuid,
                item_uid: uid,
                adapter_id: "gate".into(),
                locator_kind: "webdav_path".into(),
                locator_value: format!("dir/{i}.mkv"),
                filename: format!("{i}.mkv"),
                container: Some("mkv".into()),
                size_bytes: 1,
                duration_ms: None,
                bitrate_bps: None,
                revision: label.into(),
                facts_hash: format!("h{i}{label}"),
                missing_since: None,
            },
            sidecars: vec![AdapterSidecar {
                idx: 0,
                locator_value: format!("dir/{i}.{label}.srt"),
                format: "srt".into(),
                lang: Some("en".into()),
                forced: false,
                sdh: false,
                is_default: false,
                revision: label.into(),
            }],
            facts: None,
        }],
    }
}

fn gate_scope(count: usize) -> AdapterScope {
    AdapterScope {
        library_entries: vec![],
        adapter_id: "gate".into(),
        kind: "webdav".into(),
        server_id: None,
        server_name: None,
        server_version: None,
        status: "ok".into(),
        last_sync_at: None,
        sync_ms: None,
        item_count: count as i64,
        matched_count: count as i64,
        unmatched_count: 0,
        libraries: vec![],
        last_error: None,
        scope_key: String::new(),
    }
}

fn gate_file(i: usize, label: &str) -> LocalFileUpdate {
    LocalFileUpdate {
        file: LocalFile {
            certification: None,
            file_id: format!("gatefile{i:04}"),
            uid: format!("loc:gate{i:04}"),
            library_id: "gatelib".into(),
            rel_path: format!("{label}/{i}.mkv"),
            revision: FileRevision {
                dev: 1,
                ino: i as i64 + 1,
                size_bytes: 1 << 20,
                mtime_ns: 1,
            },
            os_hash: Some(format!("{label}{i:012}")),
            probed_fp: 1,
            media_kind: "series".into(),
            title: format!("{label} {i}"),
            year: None,
            tmdb_id: None,
            imdb_id: None,
            work_id: None,
            match_state: 0,
            missing_since: None,
            ..Default::default()
        },
        units: vec![LocalUnit {
            season: 1,
            episode: i as i64 + 1,
            abs_episode: None,
            ..Default::default()
        }],
        sidecars: vec![],
        facts: None,
    }
}

async fn adapter_snapshot(db: &VelvetDb) -> Vec<(String, String, Option<String>, Vec<String>)> {
    let mut out = Vec::new();
    for item in db.adapter_feed(None, 10_000, 0).await.unwrap() {
        let mut sidecars = Vec::new();
        for row in db
            .adapter_candidates_for_item(&item.item_uid)
            .await
            .unwrap()
        {
            for s in db.adapter_sidecars(&row.variant.variant_uid).await.unwrap() {
                sidecars.push(s.locator_value);
            }
            sidecars.push(row.variant.revision);
        }
        out.push((item.item_uid, item.title, item.poster_path, sidecars));
    }
    out.sort();
    out
}

async fn local_snapshot(db: &VelvetDb) -> Vec<(String, String, Option<String>, Option<String>)> {
    let mut out: Vec<_> = db
        .local_inventory()
        .await
        .unwrap()
        .into_iter()
        .map(|f| (f.file_id, f.rel_path, f.os_hash, f.missing_since))
        .collect();
    out.sort();
    out
}

async fn rollback_gate() -> Result<(), String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let db = VelvetDb::open(dir.path().join("gate.db"))
        .await
        .map_err(|e| e.to_string())?;
    let old: Vec<_> = (0..100).map(|i| gate_item(i, "old")).collect();
    let seen = |u: &[AdapterItemUpdate]| {
        (
            u.iter()
                .map(|x| x.item.item_uid.clone())
                .collect::<HashSet<_>>(),
            u.iter()
                .map(|x| x.variants[0].variant.variant_uid.clone())
                .collect::<HashSet<_>>(),
        )
    };
    let (si, sv) = seen(&old);
    db.publish_adapter_sync(&gate_scope(100), &old, &si, &sv, true)
        .await
        .map_err(|e| format!("seed adapter snapshot: {e:#}"))?;
    let before = adapter_snapshot(&db).await;
    let scope_before = db
        .adapter_scope("gate")
        .await
        .unwrap()
        .map(|s| s.item_count);
    let new: Vec<_> = (50..170).map(|i| gate_item(i, "new")).collect();
    let (ni, nv) = seen(&new);
    for fail_after in [32, 64] {
        db.set_adapter_sync_failpoint(Some(fail_after));
        let res = db
            .publish_adapter_sync(&gate_scope(120), &new, &ni, &nv, true)
            .await;
        db.set_adapter_sync_failpoint(None);
        if res.is_ok() {
            return Err(format!("adapter failpoint {fail_after} did not fire"));
        }
        if adapter_snapshot(&db).await != before
            || db
                .adapter_scope("gate")
                .await
                .unwrap()
                .map(|s| s.item_count)
                != scope_before
        {
            return Err(format!(
                "adapter snapshot changed after failure at row {fail_after}"
            ));
        }
    }

    let lib = LocalLibrary {
        library_id: "gatelib".into(),
        root_path: "/gate".into(),
        kind: "series".into(),
        root: Some((1, 1)),
        sentinel_stamp: None,
        status: "online".into(),
        last_scan_at: None,
        scan_ms: None,
    };
    let files: Vec<_> = (0..100).map(|i| gate_file(i, "old")).collect();
    db.apply_local_scan(std::slice::from_ref(&lib), &files, &[])
        .await
        .map_err(|e| format!("seed local snapshot: {e:#}"))?;
    let before = local_snapshot(&db).await;
    let changed: Vec<_> = (0..120).map(|i| gate_file(i, "new")).collect();
    let missing: Vec<String> = (0..10).map(|i| format!("gatefile{i:04}")).collect();
    for fail_after in [32, 64] {
        db.set_local_scan_failpoint(Some(fail_after));
        let res = db
            .apply_local_scan(std::slice::from_ref(&lib), &changed, &missing)
            .await;
        db.set_local_scan_failpoint(None);
        if res.is_ok() {
            return Err(format!("local failpoint {fail_after} did not fire"));
        }
        if local_snapshot(&db).await != before {
            return Err(format!(
                "local snapshot changed after failure at row {fail_after}"
            ));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

fn peak_rss_mib() -> f64 {
    if let Ok(status) = fs::read_to_string("/proc/self/status")
        && let Some(line) = status.lines().find(|l| l.starts_with("VmHWM:"))
        && let Some(kb) = line
            .split_whitespace()
            .nth(1)
            .and_then(|v| v.parse::<f64>().ok())
    {
        return kb / 1024.0;
    }
    // getrusage fallback (ru_maxrss: KiB on Linux, bytes on macOS).
    #[cfg(unix)]
    {
        // SAFETY: an all-zero `rusage` is valid storage for getrusage to fill.
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        // SAFETY: `usage` is valid writable storage for `rusage`.
        if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) } == 0 {
            let raw = usage.ru_maxrss as f64;
            return if cfg!(target_os = "macos") {
                raw / 1024.0 / 1024.0
            } else {
                raw / 1024.0
            };
        }
    }
    0.0
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[rank.min(sorted.len() - 1)]
}

struct Resolver {
    stop: Arc<AtomicBool>,
    samples: Arc<Mutex<Vec<f64>>>,
    task: tokio::task::JoinHandle<()>,
}

/// Fire one resolve every 50 ms regardless of whether earlier ones finished
/// (open-loop, so a call stuck behind a long write transaction does not hide
/// the requests that would have queued behind it), timing each from its tick.
fn spawn_resolver(state: Arc<BrainState>) -> Resolver {
    let stop = Arc::new(AtomicBool::new(false));
    let samples = Arc::new(Mutex::new(Vec::new()));
    let (stop2, samples2) = (stop.clone(), samples.clone());
    let task = tokio::spawn(async move {
        let mut tick = tokio::time::interval(RESOLVE_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut inflight = tokio::task::JoinSet::new();
        let mut n = 0u64;
        while !stop2.load(Ordering::Relaxed) {
            tick.tick().await;
            let i = n % RESOLVE_IDS;
            n += 1;
            let tmdb = MOVIE_TMDB_BASE as u64 + i;
            let req = StreamResolveRequest {
                media_id: format!("movie:{tmdb}"),
                ids: ExternalIds {
                    tmdb: Some(tmdb),
                    imdb: None,
                    trakt: None,
                },
                kind: MediaKind::Movie,
                title: format!("Bench Movie {i:05}"),
                year: Some(1990 + (i % 30) as u16),
                season: None,
                episode: None,
                device_id: Some("bench-tv".into()),
                preferred_audio_lang: Some("en".into()),
                preferred_subtitle_lang: None,
                original_language: Some("en".into()),
                work_id: None,
                unit: None,
                audio_mode: None,
                screen: None,
            };
            let (state, samples) = (state.clone(), samples2.clone());
            let started = Instant::now();
            inflight.spawn(async move {
                let _ = state.resolve_streams(req).await;
                samples
                    .lock()
                    .unwrap()
                    .push(started.elapsed().as_secs_f64() * 1000.0);
            });
            while inflight.try_join_next().is_some() {}
        }
        while inflight.join_next().await.is_some() {}
    });
    Resolver {
        stop,
        samples,
        task,
    }
}

async fn art_hits(
    state: &BrainState,
    client: &reqwest::Client,
    base: &str,
    adapter_id: &str,
) -> usize {
    let items = state.db.adapter_feed(None, 50_000, 0).await.unwrap();
    let urls: Vec<String> = items
        .into_iter()
        .filter(|i| i.adapter_id == adapter_id)
        .filter_map(|i| i.poster_path)
        .take(ART_PROBES_PER_ADAPTER)
        .collect();
    let mut hits = 0;
    for url in urls {
        if let Ok(resp) = client.get(format!("{base}{url}")).send().await
            && resp.status() == StatusCode::OK
            && resp.bytes().await.is_ok_and(|b| !b.is_empty())
        {
            hits += 1;
        }
    }
    hits
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

fn secret(kind: AdapterKind, url: String, token: Option<&str>) -> AdapterSecret {
    AdapterSecret {
        kind,
        url,
        name: Some(format!("Bench {}", kind.as_str())),
        token: token.map(str::to_owned),
        allow_private_network: true,
        timeout_ms: Some(30_000),
        enabled: true,
        ..Default::default()
    }
}

async fn sync(
    state: &BrainState,
    id: &str,
) -> (f64, velvet_brain::adapters::sync::SyncPhaseTimes, u64) {
    let started = Instant::now();
    let (receipt, phases) = state
        .sync_adapter_bench(id)
        .await
        .unwrap_or_else(|e| panic!("{id} sync failed: {e}"));
    let wall = ms(started);
    assert_eq!(receipt.state, AdapterSyncState::Ok, "{id} receipt");
    (wall, phases, receipt.scanned)
}

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let holdout = std::env::args().any(|a| a == "--holdout");

    if let Err(why) = rollback_gate().await {
        eprintln!("ROLLBACK GATE FAILED: {why}");
        std::process::exit(1);
    }
    eprintln!("rollback gate: ok (adapter + local, fail after 32/64 rows)");

    let mock = Mock::new();
    let split = std::env::args().any(|a| a == "--split-jellyfin");
    let jf = spawn_jellyfin(mock.clone(), split).await;
    let plex = spawn_plex(mock.clone()).await;
    let dav = spawn_webdav(mock.clone()).await;

    let dir = tempfile::tempdir().unwrap();
    let library_root = dir.path().join("library");
    let files = build_local_tree(&library_root);

    let data_dir = dir.path().join("data");
    let plugins_dir = dir.path().join("plugins");
    let secrets_path = dir.path().join("secrets.toml");
    fs::create_dir_all(&plugins_dir).unwrap();
    let mut adapters = BTreeMap::new();
    adapters.insert(
        "bench-jf".to_owned(),
        secret(
            AdapterKind::Jellyfin,
            format!("http://{jf}"),
            Some("bench-jf-token"),
        ),
    );
    adapters.insert(
        "bench-plex".to_owned(),
        secret(
            AdapterKind::Plex,
            format!("http://{plex}"),
            Some("bench-plex-token"),
        ),
    );
    adapters.insert(
        "bench-dav".to_owned(),
        secret(
            AdapterKind::Webdav,
            format!("http://{dav}/dav/"),
            Some("bench-dav-token"),
        ),
    );
    let secrets = SecretConfig {
        adapters,
        ..Default::default()
    };
    write_secrets_atomic(&secrets_path, &secrets).unwrap();
    let config = BrainConfig {
        name: "Bench Brain".into(),
        bind_addr: "127.0.0.1:0".into(),
        data_dir,
        plugins_dir,
        enable_web_remote: false,
        secrets_path,
        update_check: false,
        segments_online: false,
        builtin_scrapers: false,
        local_libraries: vec![LocalLibraryConfig {
            id: "bench".into(),
            name: "Bench NAS".into(),
            path: library_root.clone(),
            kind: LocalLibraryKind::Series,
            enabled: true,
            removable: false,
            sentinel: Some(".mounted".into()),
            nfo_precedence: Default::default(),
            own_tab: false,
        }],
        ..Default::default()
    };
    let state = Arc::new(BrainState::new(config, secrets).await.unwrap());
    state
        .db
        .register_device(&DeviceProfile::fire_tv_aftdct31("bench-tv"))
        .await
        .unwrap();
    let router = velvet_brain::http::create_router(state.clone());
    let brain_addr = spawn(router).await;
    state.note_bound_addr(brain_addr);
    let base = format!("http://{brain_addr}");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let resolver = spawn_resolver(state.clone());

    let (jellyfin_sync_ms, jf_phases, jf_scanned) = sync(&state, "bench-jf").await;
    let jf_hits = art_hits(&state, &client, &base, "bench-jf").await;
    let (plex_sync_ms, plex_phases, plex_scanned) = sync(&state, "bench-plex").await;
    let plex_hits = art_hits(&state, &client, &base, "bench-plex").await;
    let (webdav_crawl_ms, dav_phases, dav_scanned) = sync(&state, "bench-dav").await;

    let started = Instant::now();
    let full_phases = state.scan_local_libraries_bench().await.unwrap();
    let local_rescan_ms = ms(started);
    let live_after_full = state
        .db
        .local_inventory()
        .await
        .unwrap()
        .iter()
        .filter(|f| f.missing_since.is_none())
        .count();

    let before_revisions: HashMap<_, _> = state
        .db
        .local_inventory()
        .await
        .unwrap()
        .into_iter()
        .map(|f| (f.rel_path, f.revision))
        .collect();
    if holdout {
        // The holdout trace runs on top of the (untimed) tune trace, so its
        // rewrites and adds are disjoint from everything tuned against.
        apply_delta(&library_root, &files, false);
        state.scan_local_libraries_bench().await.unwrap();
    }
    let rewritten = apply_delta(&library_root, &files, holdout);
    let started = Instant::now();
    let delta_phases = state.scan_local_libraries_bench().await.unwrap();
    let delta_rescan_ms = ms(started);

    resolver.stop.store(true, Ordering::Relaxed);
    let _ = resolver.task.await;
    let mut samples = resolver.samples.lock().unwrap().clone();
    samples.sort_by(f64::total_cmp);

    // Correctness assertions (fail loudly instead of reporting a broken run).
    assert_eq!(
        jf_scanned as usize,
        JF_MOVIES + JF_EPISODES,
        "jellyfin scanned"
    );
    assert_eq!(
        plex_scanned as usize,
        PLEX_MOVIES + PLEX_S2_SHOWS * PLEX_S2_EPS_PER_SHOW + PLEX_S3_SHOWS * PLEX_S3_EPS_PER_SHOW,
        "plex scanned"
    );
    let dav_expected = DAV_GROUPS * DAV_MOVIE_DIRS_PER_GROUP * DAV_FILES_PER_MOVIE_DIR
        + DAV_SHOWS * DAV_SEASONS * DAV_EPS_PER_SEASON;
    assert_eq!(dav_scanned as usize, dav_expected, "webdav scanned");
    assert_eq!(
        live_after_full,
        LOCAL_DIRS * LOCAL_FILES_PER_DIR,
        "local files probed + indexed"
    );
    let inventory = state.db.local_inventory().await.unwrap();
    let live = inventory
        .iter()
        .filter(|f| f.missing_since.is_none())
        .count();
    assert_eq!(
        live,
        LOCAL_DIRS * LOCAL_FILES_PER_DIR + if holdout { 20 } else { 10 },
        "live count after delta"
    );
    for rel in &rewritten {
        let now = inventory
            .iter()
            .find(|f| &f.rel_path == rel && f.missing_since.is_none())
            .map(|f| f.revision);
        let was = before_revisions.get(rel).copied();
        assert!(
            was.is_some() && now.is_some() && now != was,
            "rewritten {rel} must get a new revision"
        );
    }
    assert!(
        samples.len() >= 50,
        "need >= 50 resolve samples, got {}",
        samples.len()
    );

    // Warm adapter resync: 1% of items changed upstream (not in composite).
    mock.version.store(1, Ordering::Relaxed);
    let (warm_jf, _, warm_scanned) = sync(&state, "bench-jf").await;
    assert_eq!(warm_scanned, jf_scanned, "warm Jellyfin inventory");
    eprintln!("Jellyfin split={split} warm={warm_jf:.1}ms");
    let (warm_plex, _, _) = sync(&state, "bench-plex").await;
    let warm_adapter_sync_ms = warm_jf + warm_plex;

    let resolve_p95_ms = percentile(&samples, 0.95);
    let adapter_publish_ms = jf_phases.publish_ms + plex_phases.publish_ms + dav_phases.publish_ms;
    let db_publish_ms = adapter_publish_ms + full_phases.publish_ms + delta_phases.publish_ms;
    let sync_wall_ms = jellyfin_sync_ms
        + plex_sync_ms
        + webdav_crawl_ms
        + local_rescan_ms
        + delta_rescan_ms
        + db_publish_ms;
    let adapter_sync_ms = jellyfin_sync_ms + plex_sync_ms + webdav_crawl_ms + adapter_publish_ms;
    let first_render_art_hit_pct =
        100.0 * (jf_hits + plex_hits) as f64 / (2 * ART_PROBES_PER_ADAPTER) as f64;
    let peak_rss_mib = peak_rss_mib();
    let composite = sync_wall_ms + 10.0 * resolve_p95_ms + 2.0 * peak_rss_mib;

    eprintln!(
        "phases: jf crawl={:.0} identity={:.0} art={:.0} publish={:.0} | plex crawl={:.0} identity={:.0} art={:.0} publish={:.0} | dav crawl={:.0} identity={:.0} publish={:.0}",
        jf_phases.crawl_ms,
        jf_phases.identity_ms,
        jf_phases.art_ms,
        jf_phases.publish_ms,
        plex_phases.crawl_ms,
        plex_phases.identity_ms,
        plex_phases.art_ms,
        plex_phases.publish_ms,
        dav_phases.crawl_ms,
        dav_phases.identity_ms,
        dav_phases.publish_ms,
    );
    eprintln!(
        "local: full walk_probe={:.0} publish={:.0} | delta walk_probe={:.0} publish={:.0} | resolve n={} p50={:.1} max={:.1} | holdout={holdout}",
        full_phases.walk_probe_ms,
        full_phases.publish_ms,
        delta_phases.walk_probe_ms,
        delta_phases.publish_ms,
        samples.len(),
        percentile(&samples, 0.5),
        samples.last().copied().unwrap_or(0.0),
    );

    println!("METRIC composite={composite:.1}");
    println!("METRIC sync_wall_ms={sync_wall_ms:.1}");
    println!("METRIC adapter_sync_ms={adapter_sync_ms:.1}");
    println!("METRIC jellyfin_sync_ms={jellyfin_sync_ms:.1}");
    println!("METRIC plex_sync_ms={plex_sync_ms:.1}");
    println!("METRIC webdav_crawl_ms={webdav_crawl_ms:.1}");
    println!("METRIC local_rescan_ms={local_rescan_ms:.1}");
    println!("METRIC delta_rescan_ms={delta_rescan_ms:.1}");
    println!("METRIC db_publish_ms={db_publish_ms:.1}");
    println!("METRIC turso_publish_ms={db_publish_ms:.1}");
    println!("METRIC resolve_p95_ms={resolve_p95_ms:.2}");
    println!("METRIC first_render_art_hit_pct={first_render_art_hit_pct:.1}");
    println!("METRIC peak_rss_mib={peak_rss_mib:.1}");
    println!("METRIC warm_adapter_sync_ms={warm_adapter_sync_ms:.1}");
}
