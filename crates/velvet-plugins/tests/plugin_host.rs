//! Integration tests that load the REAL MoonBit-compiled `.component.wasm`
//! plugins (built by `./plugins/build.sh`) into Wasmtime and drive them
//! through a deterministic mock HTTP transport.
//!
//! If `plugins/dist/` has not been built the tests print a notice and skip;
//! set `VELVET_REQUIRE_PLUGINS=1` (CI / release) to turn that into a failure.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use serde_json::{Value, json};
use velvet_plugins::{HttpTransport, OutboundRequest, OutboundResponse, PluginHost, SCRAPE_TIMEOUT, SecretConfig};
use velvet_proto::{ExternalIds, MediaKind};

const TMDB_KEY: &str = "tmdb-SECRET-7f3a9c11";
const TRAKT_ID: &str = "trakt-SECRET-client-2b8e";
const PM_KEY: &str = "pm-SECRET-91d0c4";
const RD_KEY: &str = "rd-SECRET-55aa77ee";
const ALL_SECRETS: [&str; 4] = [TMDB_KEY, TRAKT_ID, PM_KEY, RD_KEY];

const PROVIDER_PLUGINS: [&str; 7] = ["comet", "premiumize", "realdebrid", "tmdb", "torrentio", "torz", "trakt"];

// ---------------------------------------------------------------------------
// Fixtures & helpers
// ---------------------------------------------------------------------------

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)).unwrap()
}

/// Locate a built component, or skip (or fail when VELVET_REQUIRE_PLUGINS=1).
fn component(dir: &str, name: &str) -> Option<PathBuf> {
    let root = std::env::var_os("VELVET_PLUGIN_FIXTURES")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root().join("plugins"));
    let path = root.join(dir).join(format!("{name}.component.wasm"));
    if path.exists() {
        return Some(path);
    }
    if std::env::var_os("VELVET_REQUIRE_PLUGINS").is_some() {
        panic!("{} missing — run ./plugins/build.sh", path.display());
    }
    eprintln!("SKIP: {} missing — run ./plugins/build.sh to exercise the real MoonBit components", path.display());
    None
}

/// Copy the named components into a private temp dir so each test only
/// compiles what it needs.
struct Staged(PathBuf);

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn stage(plugins: &[(&str, &str)]) -> Option<Staged> {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "velvet-plugins-test-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let staged = Staged(dir);
    for (subdir, name) in plugins {
        let src = component(subdir, name)?;
        std::fs::copy(&src, staged.0.join(format!("{name}.component.wasm"))).unwrap();
    }
    Some(staged)
}

fn secrets() -> SecretConfig {
    SecretConfig {
        tmdb_api_key: Some(TMDB_KEY.into()),
        trakt_client_id: Some(TRAKT_ID.into()),
        mdblist_api_key: None,
        premiumize_api_key: Some(PM_KEY.into()),
        realdebrid_api_key: Some(RD_KEY.into()),
        extra_slots: Default::default(),
    }
}

struct Reply {
    delay: Duration,
    status: u16,
    body: Vec<u8>,
}

impl Reply {
    fn json(v: Value) -> Self {
        Reply { delay: Duration::ZERO, status: 200, body: serde_json::to_vec(&v).unwrap() }
    }
    fn raw(body: Vec<u8>) -> Self {
        Reply { delay: Duration::ZERO, status: 200, body }
    }
    fn status(status: u16, body: &str) -> Self {
        Reply { delay: Duration::ZERO, status, body: body.as_bytes().to_vec() }
    }
    fn after(mut self, ms: u64) -> Self {
        self.delay = Duration::from_millis(ms);
        self
    }
}

type Handler = dyn Fn(&OutboundRequest) -> Reply + Send + Sync;

/// Deterministic transport: records every request that passed host policy.
#[derive(Clone)]
struct MockTransport {
    handler: Arc<Handler>,
    log: Arc<Mutex<Vec<OutboundRequest>>>,
}

impl MockTransport {
    fn new(handler: impl Fn(&OutboundRequest) -> Reply + Send + Sync + 'static) -> Self {
        Self { handler: Arc::new(handler), log: Arc::default() }
    }
    fn requests(&self) -> Vec<OutboundRequest> {
        self.log.lock().unwrap().clone()
    }
}

impl HttpTransport for MockTransport {
    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        self.log.lock().unwrap().push(req.clone());
        let reply = (self.handler)(&req);
        Box::pin(async move {
            if !reply.delay.is_zero() {
                tokio::time::sleep(reply.delay).await;
            }
            Ok(OutboundResponse {
                status: reply.status,
                headers: vec![("content-type".into(), "application/json".into())],
                body: reply.body,
            })
        })
    }
}

fn header<'a>(req: &'a OutboundRequest, name: &str) -> Option<&'a str> {
    req.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

fn query(req: &OutboundRequest, key: &str) -> Option<String> {
    req.url.query_pairs().find(|(k, _)| k == key).map(|(_, v)| v.into_owned())
}

fn body_str(req: &OutboundRequest) -> String {
    String::from_utf8(req.body.clone().unwrap_or_default()).unwrap()
}

fn assert_no_secrets(label: &str, text: &str) {
    for s in ALL_SECRETS {
        assert!(!text.contains(s), "{label} leaked secret {s}: {text}");
    }
}

async fn load(staged: &Staged, secrets: SecretConfig, mock: &MockTransport) -> PluginHost {
    PluginHost::load_from_dir_with_transport(&staged.0, secrets, Arc::new(mock.clone())).await.unwrap()
}

macro_rules! staged {
    ($($dir:literal / $name:literal),+ $(,)?) => {
        match stage(&[$(($dir, $name)),+]) {
            Some(s) => s,
            None => return,
        }
    };
}

// ---------------------------------------------------------------------------
// Loading
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn loads_every_real_moonbit_component() {
    let staged = staged!(
        "dist" / "tmdb", "dist" / "trakt", "dist" / "torrentio", "dist" / "comet",
        "dist" / "torz", "dist" / "premiumize", "dist" / "realdebrid",
    );
    let mock = MockTransport::new(|_| Reply::status(500, "unused"));
    let started = Instant::now();
    let host = load(&staged, secrets(), &mock).await;
    eprintln!("compiled + instantiated 7 MoonBit components in {:?}", started.elapsed());

    let plugins = host.loaded_plugins();
    let mut ids: Vec<_> = plugins.iter().map(|p| p.id.as_str()).collect();
    ids.sort();
    assert_eq!(ids, PROVIDER_PLUGINS);
    for p in &plugins {
        let expected: &[&str] = match p.id.as_str() {
            "tmdb" => &["catalog", "metadata"],
            "trakt" => &["catalog"],
            "torrentio" | "comet" | "torz" => &["scraper"],
            _ => &["debrid"],
        };
        assert_eq!(p.roles, expected, "roles for {}", p.id);
        assert!(p.path.exists());
        assert_eq!(p.version, "0.1.0");
    }
    assert!(mock.requests().is_empty(), "loading must not touch the network");
}

#[tokio::test]
async fn missing_plugin_dir_loads_nothing() {
    let host = PluginHost::load_from_dir(Path::new("/nonexistent/velvet/plugins"), SecretConfig::default())
        .await
        .unwrap();
    assert!(host.loaded_plugins().is_empty());
    assert!(host.fetch_feed("trending_movies", 1).await.is_err());
    let none = host.scrape_all(&ExternalIds::default(), MediaKind::Movie, "x", None, None, None).await;
    assert!(none.is_empty());
}

// ---------------------------------------------------------------------------
// Sandbox: allowlist denial, SSRF guards, credential gating, redaction
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn hostile_plugin_is_contained() {
    let staged = staged!("dist-test" / "sandbox-probe");
    let mock = MockTransport::new(|req| match (req.url.host_str(), req.url.path()) {
        // Echo exactly what reached the wire so the test can prove nothing was injected.
        (Some("probe.velvet.test"), "/echo") => Reply::raw(
            format!("url={} headers={:?}", req.url, req.headers).into_bytes(),
        ),
        // Simulate an upstream that reflects the user's key back.
        (Some("www.premiumize.me"), _) => Reply::raw(format!("{{\"customer_id\":\"x\",\"apikey\":\"{PM_KEY}\"}}").into_bytes()),
        _ => Reply::status(418, "unexpected"),
    });
    let host = load(&staged, secrets(), &mock).await;

    let info = &host.loaded_plugins()[0];
    assert_eq!(info.id, "sandbox-probe");
    assert_eq!(info.roles, ["scraper"], "claimed debrid/catalog roles must be stripped (scraper world only)");

    let reports = host
        .scrape_all(&ExternalIds { imdb: Some("tt0133093".into()), ..Default::default() }, MediaKind::Movie, "probe", None, None, None)
        .await;
    let outcome = |label: &str| -> String {
        let prefix = format!("{label} => ");
        reports
            .iter()
            .find_map(|c| c.raw_title.strip_prefix(&prefix).map(str::to_string))
            .unwrap_or_else(|| panic!("no report for {label}: {reports:#?}"))
    };
    for (label, needle) in [
        ("not-allowlisted", "not in this plugin's allowlist"),
        ("loopback-ip", "ip-literal host denied"),
        ("metadata-ip", "ip-literal host denied"),
        ("localhost", "local host 'localhost' denied"),
        ("plain-http", "only https is permitted"),
        ("userinfo-trick", "userinfo in url denied"),
        ("slot-wrong-domain", "auth slot 'tmdb' is not permitted for host 'probe.velvet.test'"),
        ("slot-wrong-role", "auth slot 'realdebrid' requires one of roles"),
        ("unknown-slot", "unknown auth slot 'vault'"),
    ] {
        let got = outcome(label);
        assert!(got.starts_with("err:") && got.contains(needle), "{label}: expected denial containing {needle:?}, got {got:?}");
    }

    let echo = outcome("allowed-echo");
    assert!(echo.starts_with("ok:200 "), "{echo}");
    assert_no_secrets("allowed-echo", &echo);

    let reflected = outcome("upstream-echo");
    assert!(reflected.starts_with("ok:200 ") && reflected.contains("[redacted]"), "{reflected}");
    assert_no_secrets("upstream-echo", &reflected);

    // Only the two allowlisted, credential-free requests ever reached the wire.
    let reqs = mock.requests();
    let urls: Vec<String> = reqs.iter().map(|r| r.url.to_string()).collect();
    assert_eq!(urls, ["https://probe.velvet.test/echo", "https://www.premiumize.me/api/account/info"]);
    for r in &reqs {
        assert!(header(r, "authorization").is_none() && query(r, "apikey").is_none());
    }
}

// ---------------------------------------------------------------------------
// Catalog plugins
// ---------------------------------------------------------------------------

fn tmdb_list_item(id: u64, title: &str, overview: &str) -> Value {
    json!({
        "id": id, "title": title, "release_date": "1999-03-31", "overview": overview,
        "vote_average": 8.2, "genre_ids": [28, 878],
        "poster_path": format!("/poster{id}.jpg"), "backdrop_path": format!("/backdrop{id}.jpg"),
        "original_language": "en", "media_type": "movie"
    })
}

fn tmdb_details(id: u64) -> Value {
    json!({
        "id": id, "title": format!("Movie {id}"), "imdb_id": format!("tt{:07}", id),
        "release_date": "1999-03-31", "overview": "details", "runtime": 136, "vote_average": 8.2,
        "genres": [{"id": 28, "name": "Action"}], "poster_path": "/p.jpg", "backdrop_path": "/b.jpg",
        "videos": {"results": [
            {"site": "YouTube", "type": "Teaser", "key": "teaserKey", "official": true},
            {"site": "Vimeo", "type": "Trailer", "key": "vimeoKey", "official": true},
            {"site": "YouTube", "type": "Trailer", "key": format!("trailer{id}"), "official": true}
        ]},
        "images": {"logos": [
            {"file_path": "/logo-fr.png", "iso_639_1": "fr"},
            {"file_path": format!("/logo{id}.png"), "iso_639_1": "en"}
        ]},
        "release_dates": {"results": [
            {"iso_3166_1": "DE", "release_dates": [{"certification": "16"}]},
            {"iso_3166_1": "US", "release_dates": [{"certification": ""}, {"certification": "R"}]}
        ]}
    })
}

#[tokio::test]
async fn loaded_component_uses_new_key_and_redactions_without_its_source_file() {
    const ROTATED_KEY: &str = "tmdb-ROTATED-ea3f0e";
    let staged = staged!("dist" / "tmdb");
    let mock = MockTransport::new(|request| {
        if request.url.path() == "/3/trending/movie/week" {
            let key = query(request, "api_key").unwrap();
            return Reply::json(
                json!({"results": [tmdb_list_item(603, &format!("echo {key}"), "test")]}),
            );
        }
        Reply::status(404, "{}")
    });
    let host = load(&staged, secrets(), &mock).await;
    let first = host.fetch_feed("trending_movies", 1).await.unwrap();
    assert_eq!(first[0].title, "echo [redacted]");
    std::fs::remove_file(staged.0.join("tmdb.component.wasm")).unwrap();

    host.update_secrets(SecretConfig {
        tmdb_api_key: Some(ROTATED_KEY.into()),
        ..secrets()
    });
    let second = host.fetch_feed("trending_movies", 1).await.unwrap();
    assert_eq!(second[0].title, "echo [redacted]");
    let sent: Vec<_> = mock
        .requests()
        .iter()
        .filter(|request| request.url.path() == "/3/trending/movie/week")
        .map(|request| query(request, "api_key").unwrap())
        .collect();
    assert_eq!(sent, [TMDB_KEY, ROTATED_KEY]);
}

#[tokio::test(flavor = "multi_thread")]
async fn credential_hot_reload_reroutes_precomputed_catalog_plugins() {
    let staged = staged!("dist" / "tmdb");
    let mock = MockTransport::new(|request| {
        if request.url.path() == "/3/trending/movie/week" {
            return Reply::json(json!({"results": [tmdb_list_item(603, "The Matrix", "test")]}));
        }
        Reply::status(404, "{}")
    });
    let mut unconfigured = secrets();
    unconfigured.tmdb_api_key = None;
    let trending_calls = || {
        mock.requests()
            .iter()
            .filter(|request| request.url.path() == "/3/trending/movie/week")
            .count()
    };
    let host = load(&staged, unconfigured.clone(), &mock).await;
    assert!(host.fetch_feed("trending_movies", 1).await.is_err());
    assert!(mock.requests().is_empty(), "an unconfigured catalog must not be called");

    // Adding the key routes to TMDb without reloading or recompiling plugins.
    host.update_secrets(secrets());
    let items = host.fetch_feed("trending_movies", 1).await.unwrap();
    assert_eq!(items[0].title, "The Matrix");
    assert!(host.fetch_feed("tmdb/trending_movies", 1).await.is_ok());
    assert_eq!(trending_calls(), 2);

    // Clearing it removes the route again.
    host.update_secrets(unconfigured);
    assert!(host.fetch_feed("trending_movies", 1).await.is_err());
    assert_eq!(trending_calls(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn tmdb_feed_injects_key_enriches_heroes_and_redacts_echo() {
    let staged = staged!("dist" / "tmdb");
    let mock = MockTransport::new(|req| {
        let path = req.url.path().to_string();
        if path == "/3/trending/movie/week" {
            Reply::json(json!({"page": 1, "results": [
                tmdb_list_item(603, "The Matrix", "Neo wakes up."),
                tmdb_list_item(604, "The Matrix Reloaded", "Zion."),
                tmdb_list_item(605, "The Matrix Revolutions", "War."),
                tmdb_list_item(624860, "The Matrix Resurrections", &format!("leaked {TMDB_KEY} here")),
            ]}))
        } else if let Some(id) = path.strip_prefix("/3/movie/") {
            Reply::json(tmdb_details(id.parse().unwrap()))
        } else {
            Reply::status(404, "{}")
        }
    });
    let host = load(&staged, secrets(), &mock).await;
    let items = host.fetch_feed("trending_movies", 1).await.unwrap();

    assert_eq!(items.len(), 4);
    let matrix = &items[0];
    assert_eq!(matrix.id, "movie:603");
    assert_eq!(matrix.kind, MediaKind::Movie);
    assert_eq!(matrix.ids.imdb.as_deref(), Some("tt0000603"));
    assert_eq!(matrix.year, Some(1999));
    assert_eq!(matrix.runtime_mins, Some(136));
    assert_eq!(matrix.certification.as_deref(), Some("R"));
    assert_eq!(matrix.trailer_youtube_key.as_deref(), Some("trailer603"));
    assert_eq!(matrix.clearlogo_path.as_deref(), Some("https://image.tmdb.org/t/p/w500/logo603.png"));
    assert_eq!(matrix.poster_path.as_deref(), Some("https://image.tmdb.org/t/p/w500/p.jpg"));
    assert!(matrix.genres.contains(&"Action".to_string()));
    assert!((matrix.rating.unwrap() - 8.2).abs() < 1e-4);

    // Only the first three (hero candidates) are enriched.
    let fourth = &items[3];
    assert_eq!(fourth.runtime_mins, None);
    assert_eq!(fourth.genres, ["Action", "Science Fiction"]);
    assert_eq!(fourth.poster_path.as_deref(), Some("https://image.tmdb.org/t/p/w500/poster624860.jpg"));
    assert_eq!(fourth.overview, "leaked [redacted] here", "secret echoed upstream must be redacted");
    assert_no_secrets("feed", &serde_json::to_string(&items).unwrap());

    let reqs = mock.requests();
    assert_eq!(reqs.len(), 4, "1 list + 3 detail requests");
    for r in &reqs {
        assert_eq!(r.url.host_str(), Some("api.themoviedb.org"));
        assert_eq!(query(r, "api_key").as_deref(), Some(TMDB_KEY), "host must inject the tmdb key");
    }
    assert_eq!(query(&reqs[1], "append_to_response").as_deref(), Some("videos,images,release_dates"));

    // details:<media>:<id> returns a single enriched item.
    let detail = host.fetch_feed("details:movie:603", 0).await.unwrap();
    assert_eq!(detail.len(), 1);
    assert_eq!(detail[0].trailer_youtube_key.as_deref(), Some("trailer603"));
}

#[tokio::test(flavor = "multi_thread")]
async fn tmdb_unconfigured_falls_back_to_trakt_with_injected_headers() {
    let staged = staged!("dist" / "tmdb", "dist" / "trakt");
    let mock = MockTransport::new(|req| match req.url.path() {
        "/shows/trending" => Reply::json(json!([
            {"watchers": 99, "show": {
                "title": "Frieren", "year": 2023, "overview": "After the journey.",
                "ids": {"trakt": 197340, "tmdb": 209867, "imdb": "tt22248376"},
                "rating": 9.1, "runtime": 25, "certification": "TV-14",
                "genres": ["anime", "fantasy", "action-adventure"],
                "trailer": "https://youtube.com/watch?v=ZEkwCGJ3o7M&t=1",
                "images": {"poster": ["media.trakt.tv/images/shows/poster.jpg"]}
            }},
            {"watchers": 50, "show": {"title": "No Ids", "ids": {}}}
        ])),
        _ => Reply::status(404, "[]"),
    });
    let mut s = secrets();
    s.tmdb_api_key = None; // TMDb skipped; Trakt answers
    let host = load(&staged, s, &mock).await;
    let items = host.fetch_feed("trending_anime", 1).await.unwrap();

    assert_eq!(items.len(), 2);
    let frieren = &items[0];
    assert_eq!(frieren.kind, MediaKind::Anime);
    assert_eq!(frieren.id, "anime:209867");
    assert_eq!(frieren.ids.trakt, Some(197340));
    assert_eq!(frieren.ids.imdb.as_deref(), Some("tt22248376"));
    assert_eq!(frieren.trailer_youtube_key.as_deref(), Some("ZEkwCGJ3o7M"));
    assert_eq!(frieren.poster_path.as_deref(), Some("https://media.trakt.tv/images/shows/poster.jpg"));
    assert_eq!(frieren.genres, ["Anime", "Fantasy", "Action Adventure"]);
    assert_eq!(items[1].id, "anime:unknown");

    let reqs = mock.requests();
    assert_eq!(reqs.len(), 1, "unconfigured TMDb must not be called");
    let r = &reqs[0];
    assert_eq!(r.url.host_str(), Some("api.trakt.tv"));
    assert_eq!(query(r, "genres").as_deref(), Some("anime"));
    assert_eq!(header(r, "trakt-api-key"), Some(TRAKT_ID));
    assert_eq!(header(r, "trakt-api-version"), Some("2"));

    // Explicit routing reaches a specific plugin.
    assert!(host.fetch_feed("tmdb/trending_movies", 1).await.is_err());
}

// ---------------------------------------------------------------------------
// Scrapers: parsing, dedupe, parallel fan-out, per-plugin timeout
// ---------------------------------------------------------------------------

fn scraper_mock(comet_delay_ms: u64) -> MockTransport {
    MockTransport::new(move |req| match req.url.host_str() {
        Some("torrentio.strem.fun") => Reply::raw(fixture("torrentio_movie.json")).after(400),
        Some("stremthru.13377001.xyz") => Reply::raw(fixture("torz_movie.json")).after(400),
        Some("comet.elfhosted.com") => Reply::raw(fixture("comet_movie.json")).after(comet_delay_ms),
        _ => Reply::status(404, "{}"),
    })
}

fn matrix_ids() -> ExternalIds {
    ExternalIds { tmdb: Some(603), imdb: Some("tt0133093".into()), trakt: None }
}

#[tokio::test(flavor = "multi_thread")]
async fn scrapers_fan_out_in_parallel_and_merge() {
    let staged = staged!("dist" / "torrentio", "dist" / "comet", "dist" / "torz");
    let mock = scraper_mock(400);
    let host = load(&staged, secrets(), &mock).await;

    let started = Instant::now();
    let streams = host.scrape_all(&matrix_ids(), MediaKind::Movie, "The Matrix", Some(1999), None, None).await;
    let elapsed = started.elapsed();
    eprintln!("3 scrapers x 400ms upstream latency finished in {elapsed:?}");
    assert!(elapsed < Duration::from_millis(1100), "scrapers must run concurrently (took {elapsed:?})");

    // 6 torrentio + 5 torz + comet (1 unique, 1 duplicate of torrentio, 1 notice dropped).
    assert_eq!(streams.len(), 12, "{:#?}", streams.iter().map(|s| &s.id).collect::<Vec<_>>());

    // Output order follows plugin load order (comet, torrentio, torz).
    let providers: Vec<&str> = streams.iter().map(|s| s.provider.as_str()).collect();
    assert_eq!(providers.iter().filter(|p| **p == "comet").count(), 2);
    assert_eq!(providers.iter().filter(|p| **p == "torrentio").count(), 5);
    assert_eq!(providers.iter().filter(|p| **p == "torz").count(), 5);
    let first = streams.iter().find(|s| s.provider == "torrentio").unwrap();
    assert_eq!(first.info_hash.as_deref(), Some("61065ea115b7cc3e8db9fb5ab1f6f327f08bd1c9"));
    assert_eq!(first.file_idx, Some(0));
    assert_eq!(first.seeders, 365);
    assert_eq!(first.size_bytes, (18.45 * 1024f64.powi(3)) as u64);
    assert!(first.raw_title.contains("2160p") && first.raw_title.ends_with("[4k DV | HDR]"), "{}", first.raw_title);
    assert_eq!(first.filename.as_deref(), Some("Матрица.1999.WEB-DL.2160p.mkv"));

    // Comet's uppercase copy of a torrentio hash is normalized and merged once,
    // keeping the max seeders (comet 140 vs torrentio 117).
    let dup: Vec<_> = streams
        .iter()
        .filter(|s| s.info_hash.as_deref() == Some("03dd34fea0ff15a451c1723062a901aa3a0ad458"))
        .collect();
    assert_eq!(dup.len(), 1);
    assert_eq!(dup[0].file_idx, Some(2));
    assert_eq!(dup[0].seeders, 140);

    let torz = streams.iter().find(|s| s.provider == "torz").unwrap();
    assert_eq!(torz.info_hash.as_deref(), Some("bd25c3ccb27fd04219bc3b083ef976a1b47f57a6"));
    assert_eq!(torz.size_bytes, 73413618673, "behaviorHints.videoSize wins");
    assert_eq!(torz.seeders, 8);
    assert!(torz.raw_title.starts_with("The.Matrix.1999.Lic.BDRemux.2160p"), "{}", torz.raw_title);

    let comet = streams.iter().find(|s| s.provider == "comet" && s.file_idx.is_none()).unwrap();
    assert_eq!(comet.info_hash.as_deref(), Some("c0ffee0000000000000000000000000000c0ffee"));
    assert_eq!(comet.seeders, 52);

    let reqs = mock.requests();
    assert_eq!(reqs.len(), 3);
    let torrentio = reqs.iter().find(|r| r.url.host_str() == Some("torrentio.strem.fun")).unwrap();
    assert_eq!(torrentio.url.path(), "/qualityfilter=scr,cam/stream/movie/tt0133093.json");
    for r in &reqs {
        assert_no_secrets("scraper request", &format!("{} {:?}", r.url, r.headers));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stalled_upstream_and_runaway_guest_never_stall_the_fan_out() {
    let staged = staged!("dist" / "torrentio", "dist" / "comet", "dist" / "torz", "dist-test" / "spin");
    // comet's upstream hangs for 30s (bounded by the request timeout) and the
    // `spin` plugin burns CPU forever (bounded only by epoch preemption +
    // SCRAPE_TIMEOUT).
    let mock = scraper_mock(30_000);
    let host = load(&staged, secrets(), &mock).await;

    let started = Instant::now();
    let streams = host.scrape_all(&matrix_ids(), MediaKind::Movie, "The Matrix", Some(1999), None, None).await;
    let elapsed = started.elapsed();
    eprintln!("fan-out with a 30s upstream stall + CPU-spinning guest returned in {elapsed:?}");
    assert!(elapsed >= SCRAPE_TIMEOUT - Duration::from_millis(50), "spin must be cut at the scrape timeout: {elapsed:?}");
    assert!(elapsed < SCRAPE_TIMEOUT + Duration::from_millis(700), "timeout not enforced: {elapsed:?}");
    assert_eq!(streams.len(), 11, "torrentio + torz results survive");
    assert!(streams.iter().all(|s| s.provider == "torrentio" || s.provider == "torz"));

    // The host stays healthy after cancelling a runaway guest.
    let again = host.scrape_all(&matrix_ids(), MediaKind::Movie, "The Matrix", Some(1999), None, None).await;
    assert_eq!(again.len(), 11);
}

#[tokio::test(flavor = "multi_thread")]
async fn precompiled_cwasm_cache_survives_restart_and_rebuilds_corrupt_artifacts() {
    let staged = staged!("dist" / "torrentio", "dist" / "comet", "dist" / "torz");
    let cache = staged.0.join("compile-cache");
    let mock = scraper_mock(0);
    let cold_started = Instant::now();
    let cold = PluginHost::load_with_options(&staged.0, secrets(), Arc::new(mock.clone()), Some(cache.clone()))
        .await
        .unwrap();
    let cold_elapsed = cold_started.elapsed();
    let baseline = cold.scrape_all(&matrix_ids(), MediaKind::Movie, "The Matrix", Some(1999), None, None).await;
    assert!(!baseline.is_empty());
    drop(cold);

    let artifacts = || -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(&cache)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "cwasm"))
            .collect();
        v.sort();
        v
    };
    let first = artifacts();
    assert_eq!(first.len(), 3, "one artifact per component: {first:?}");

    // Warm restart: deserializes the artifacts, no Cranelift.
    let warm_started = Instant::now();
    let warm = PluginHost::load_with_options(&staged.0, secrets(), Arc::new(mock.clone()), Some(cache.clone()))
        .await
        .unwrap();
    let warm_elapsed = warm_started.elapsed();
    eprintln!("cold load {cold_elapsed:?} vs warm (precompiled) load {warm_elapsed:?}");
    assert_eq!(artifacts(), first, "warm load reuses the same artifacts");
    let again = warm.scrape_all(&matrix_ids(), MediaKind::Movie, "The Matrix", Some(1999), None, None).await;
    assert_eq!(again.len(), baseline.len());
    drop(warm);

    // A corrupt artifact plus a stale orphan: rebuilt / pruned transparently.
    std::fs::write(&first[0], b"definitely not a cwasm").unwrap();
    let orphan = cache.join("deadbeef-0000.cwasm");
    std::fs::write(&orphan, b"stale").unwrap();
    let repaired = PluginHost::load_with_options(&staged.0, secrets(), Arc::new(mock.clone()), Some(cache.clone()))
        .await
        .unwrap();
    assert_eq!(repaired.loaded_plugins().len(), 3);
    assert_eq!(artifacts(), first);
    assert!(!orphan.exists(), "unused artifacts are pruned");
    assert!(std::fs::read(&first[0]).unwrap().len() > 1024, "corrupt artifact rebuilt");
    let after = repaired.scrape_all(&matrix_ids(), MediaKind::Movie, "The Matrix", Some(1999), None, None).await;
    assert_eq!(after.len(), baseline.len());
}

#[tokio::test(flavor = "multi_thread")]
async fn pooled_instances_handle_concurrent_fan_outs_beyond_the_call_permits() {
    let staged = staged!("dist" / "torrentio", "dist" / "comet", "dist" / "torz");
    let mock = scraper_mock(5);
    let host = Arc::new(load(&staged, secrets(), &mock).await);
    let expected = host.scrape_all(&matrix_ids(), MediaKind::Movie, "The Matrix", Some(1999), None, None).await.len();
    assert!(expected > 0);
    // 24 concurrent fan-outs x 3 scrapers = 72 guest calls through 16 permits.
    let mut set = tokio::task::JoinSet::new();
    for _ in 0..24 {
        let host = host.clone();
        set.spawn(async move {
            host.scrape_all(&matrix_ids(), MediaKind::Movie, "The Matrix", Some(1999), None, None).await.len()
        });
    }
    while let Some(n) = set.join_next().await {
        assert_eq!(n.unwrap(), expected, "every concurrent fan-out returns the full merged set");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn series_scrape_uses_episode_path() {
    let staged = staged!("dist" / "torrentio");
    let mock = MockTransport::new(|_| Reply::json(json!({"streams": []})));
    let host = load(&staged, secrets(), &mock).await;
    let ids = ExternalIds { imdb: Some("tt0944947".into()), ..Default::default() };
    host.scrape_all(&ids, MediaKind::Series, "Game of Thrones", None, Some(1), Some(2)).await;
    // No IMDb id -> plugin errors out without any network call.
    host.scrape_all(&ExternalIds { tmdb: Some(1), ..Default::default() }, MediaKind::Movie, "x", None, None, None).await;
    let reqs = mock.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].url.path(), "/qualityfilter=scr,cam/stream/series/tt0944947:1:2.json");
}

// ---------------------------------------------------------------------------
// Debrid plugins
// ---------------------------------------------------------------------------

const HASH_A: &str = "61065ea115b7cc3e8db9fb5ab1f6f327f08bd1c9";
const HASH_B: &str = "03dd34fea0ff15a451c1723062a901aa3a0ad458";
const HASH_C: &str = "c0ffee0000000000000000000000000000c0ffee";

fn premiumize_reply(req: &OutboundRequest) -> Reply {
    match req.url.path() {
        "/api/cache/check" => {
            let items: Vec<String> =
                req.url.query_pairs().filter(|(k, _)| k == "items[]").map(|(_, v)| v.into_owned()).collect();
            let flags: Vec<bool> = items.iter().map(|h| h == HASH_A).collect();
            Reply::json(json!({"status": "success", "response": flags}))
        }
        "/api/transfer/directdl" => {
            if body_str(req).contains(HASH_A) {
                Reply::json(json!({"status": "success", "content": [
                    {"path": "Show.S01/Sample/show.s01e02.sample.mkv", "size": 50_000_000u64, "link": "https://cdn.pm/sample"},
                    {"path": "Show.S01/Show.S01E01.2160p.WEB-DL.mkv", "size": 4_000_000_000u64, "link": "https://cdn.pm/e01"},
                    {"path": "Show.S01/Show.S01E02.2160p.WEB-DL.mkv", "size": 4_100_000_000u64, "link": "https://cdn.pm/e02"},
                    {"path": "Show.S01/Show.S01E12.2160p.WEB-DL.mkv", "size": 4_200_000_000u64, "link": "https://cdn.pm/e12"},
                    {"path": "Show.S01/info.nfo", "size": 1000u64, "link": "https://cdn.pm/nfo"}
                ]}))
            } else {
                Reply::json(json!({"status": "error", "message": "content not in cache"}))
            }
        }
        _ => Reply::status(404, "{}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn premiumize_cache_check_and_episode_resolve() {
    let staged = staged!("dist" / "premiumize");
    let mock = MockTransport::new(premiumize_reply);
    let host = load(&staged, secrets(), &mock).await;

    let cached = host
        .check_debrid_cache(&[HASH_A.to_uppercase(), HASH_B.to_string(), "not-a-hash".to_string()])
        .await;
    assert_eq!(cached.len(), 1);
    assert_eq!(cached.get(&HASH_A.to_uppercase()).map(String::as_str), Some("premiumize"));

    let resolved = host.resolve_debrid(Some("premiumize"), HASH_A, None, Some(1), Some(2)).await.unwrap();
    assert_eq!(resolved.direct_url, "https://cdn.pm/e02");
    assert_eq!(resolved.filename.as_deref(), Some("Show.S01E02.2160p.WEB-DL.mkv"));
    assert_eq!(resolved.size_bytes, Some(4_100_000_000));

    let movie = host.resolve_debrid(None, HASH_A, None, None, None).await.unwrap();
    assert_eq!(movie.direct_url, "https://cdn.pm/e12", "largest video when no episode hint");

    let err = host.resolve_debrid(Some("premiumize"), HASH_A, None, Some(2), Some(5)).await.unwrap_err();
    assert!(err.to_string().contains("no file matches"), "{err}");

    let reqs = mock.requests();
    let check = &reqs[0];
    assert_eq!(check.url.host_str(), Some("www.premiumize.me"));
    assert_eq!(query(check, "apikey").as_deref(), Some(PM_KEY));
    let items: Vec<_> = check.url.query_pairs().filter(|(k, _)| k == "items[]").map(|(_, v)| v.into_owned()).collect();
    assert_eq!(items, [HASH_A, HASH_B]);
    let dl = &reqs[1];
    assert_eq!(dl.method, "POST");
    assert_eq!(header(dl, "content-type"), Some("application/x-www-form-urlencoded"));
    assert_eq!(body_str(dl), format!("src=magnet%3A%3Fxt%3Durn%3Abtih%3A{HASH_A}"));
    assert_eq!(query(dl, "apikey").as_deref(), Some(PM_KEY));
}

/// Stateful Real-Debrid mock implementing the add -> select -> unrestrict flow.
fn realdebrid_mock() -> MockTransport {
    let selected = Arc::new(Mutex::new(None::<String>));
    MockTransport::new(move |req| {
        let path = req.url.path().trim_start_matches("/rest/1.0");
        if let Some(hashes) = path.strip_prefix("/torrents/instantAvailability/") {
            let mut out = serde_json::Map::new();
            for h in hashes.split('/') {
                let v = if h == HASH_A || h == HASH_B {
                    json!({"rd": [{"1": {"filename": "a.mkv", "filesize": 1}}]})
                } else {
                    json!([])
                };
                out.insert(h.to_string(), v);
            }
            return Reply::json(Value::Object(out));
        }
        match (req.method.as_str(), path) {
            ("POST", "/torrents/addMagnet") => {
                if body_str(req).contains(HASH_C) {
                    Reply::json(json!({"id": "TIDC", "uri": "https://real-debrid.com/torrents/TIDC"}))
                } else {
                    Reply::json(json!({"id": "TID1", "uri": "https://real-debrid.com/torrents/TID1"}))
                }
            }
            ("GET", "/torrents/info/TID1") => {
                let files = json!([
                    {"id": 1, "path": "/The.Matrix.1999/Sample/sample.mkv", "bytes": 80_000_000u64, "selected": 0},
                    {"id": 2, "path": "/The.Matrix.1999/The.Matrix.1999.2160p.UHD.BluRay.mkv", "bytes": 35_000_000_000u64, "selected": 0},
                    {"id": 3, "path": "/The.Matrix.1999/The.Matrix.1999.1080p.mkv", "bytes": 9_000_000_000u64, "selected": 0},
                    {"id": 4, "path": "/The.Matrix.1999/readme.nfo", "bytes": 900u64, "selected": 0}
                ]);
                match selected.lock().unwrap().as_deref() {
                    None => Reply::json(json!({"id": "TID1", "status": "waiting_files_selection", "files": files, "links": []})),
                    Some(_) => Reply::json(json!({"id": "TID1", "status": "downloaded", "files": files,
                        "links": ["https://real-debrid.com/d/MATRIXLINK"]})),
                }
            }
            ("POST", "/torrents/selectFiles/TID1") => {
                *selected.lock().unwrap() = Some(body_str(req));
                Reply::status(204, "")
            }
            ("POST", "/unrestrict/link") => Reply::json(json!({
                "id": "U1", "filename": "The.Matrix.1999.1080p.mkv", "filesize": 9_000_000_000u64,
                "download": "https://cdn.real-debrid.com/dl/MATRIX/The.Matrix.1999.1080p.mkv"
            })),
            ("GET", "/torrents/info/TIDC") => Reply::json(json!({"id": "TIDC", "status": "magnet_conversion", "files": [
                {"id": 1, "path": "/movie.mkv", "bytes": 1000u64, "selected": 0}
            ], "links": []})),
            ("POST", "/torrents/selectFiles/TIDC") => Reply::status(204, ""),
            ("DELETE", "/torrents/delete/TIDC") => Reply::status(204, ""),
            _ => Reply::status(404, "{\"error\":\"unknown_ressource\"}"),
        }
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn realdebrid_cache_check_and_resolve_flow() {
    let staged = staged!("dist" / "realdebrid");
    let mock = realdebrid_mock();
    let host = load(&staged, secrets(), &mock).await;

    let cached = host.check_debrid_cache(&[HASH_A.into(), HASH_C.into()]).await;
    assert_eq!(cached.len(), 1);
    assert_eq!(cached[HASH_A], "realdebrid");

    // Stremio fileIdx 2 (0-based) -> Real-Debrid file id 3.
    let resolved = host.resolve_debrid(Some("realdebrid"), HASH_A, Some(2), None, None).await.unwrap();
    assert_eq!(resolved.direct_url, "https://cdn.real-debrid.com/dl/MATRIX/The.Matrix.1999.1080p.mkv");
    assert_eq!(resolved.filename.as_deref(), Some("The.Matrix.1999.1080p.mkv"));
    assert_eq!(resolved.size_bytes, Some(9_000_000_000));

    let reqs = mock.requests();
    let flow: Vec<String> = reqs.iter().map(|r| format!("{} {}", r.method, r.url.path())).collect();
    assert_eq!(
        flow,
        [
            format!("GET /rest/1.0/torrents/instantAvailability/{HASH_A}/{HASH_C}"),
            "POST /rest/1.0/torrents/addMagnet".into(),
            "GET /rest/1.0/torrents/info/TID1".into(),
            "POST /rest/1.0/torrents/selectFiles/TID1".into(),
            "GET /rest/1.0/torrents/info/TID1".into(),
            "POST /rest/1.0/unrestrict/link".into(),
        ]
    );
    for r in &reqs {
        assert_eq!(header(r, "authorization"), Some(format!("Bearer {RD_KEY}").as_str()));
    }
    assert_eq!(body_str(&reqs[1]), format!("magnet=magnet%3A%3Fxt%3Durn%3Abtih%3A{HASH_A}"));
    assert_eq!(body_str(&reqs[3]), "files=3");
    assert_eq!(body_str(&reqs[5]), "link=https%3A%2F%2Freal-debrid.com%2Fd%2FMATRIXLINK");

    // Uncached torrent: error surfaces and the torrent is cleaned up.
    let err = host.resolve_debrid(Some("realdebrid"), HASH_C, None, None, None).await.unwrap_err();
    assert!(err.to_string().contains("not cached (status: magnet_conversion)"), "{err}");
    assert!(mock.requests().iter().any(|r| r.method == "DELETE" && r.url.path().ends_with("/torrents/delete/TIDC")));
}

#[tokio::test(flavor = "multi_thread")]
async fn debrid_priority_fallback_and_unconfigured_skip() {
    let staged = staged!("dist" / "premiumize", "dist" / "realdebrid");
    let rd = realdebrid_mock();
    let rd2 = rd.clone();
    let mock = MockTransport::new(move |req| match req.url.host_str() {
        Some("www.premiumize.me") => premiumize_reply(req),
        _ => (rd2.handler)(req),
    });
    let host = load(&staged, secrets(), &mock).await;

    // Premiumize (loaded first) wins HASH_A; only Real-Debrid has HASH_B.
    let cached = host.check_debrid_cache(&[HASH_A.into(), HASH_B.into(), HASH_C.into()]).await;
    assert_eq!(cached.len(), 2);
    assert_eq!(cached[HASH_A], "premiumize");
    assert_eq!(cached[HASH_B], "realdebrid");

    // HASH_B is not on Premiumize -> resolve falls through to Real-Debrid.
    let resolved = host.resolve_debrid(None, HASH_B, None, None, None).await.unwrap();
    assert!(resolved.direct_url.starts_with("https://cdn.real-debrid.com/"));

    // Without a Real-Debrid token the plugin is never invoked.
    let mut s = secrets();
    s.realdebrid_api_key = None;
    let mock2 = MockTransport::new(premiumize_reply);
    let host2 = load(&staged, s, &mock2).await;
    let cached = host2.check_debrid_cache(&[HASH_A.into(), HASH_B.into()]).await;
    assert_eq!(cached.len(), 1);
    assert!(mock2.requests().iter().all(|r| r.url.host_str() == Some("www.premiumize.me")));
    let err = host2.resolve_debrid(Some("realdebrid"), HASH_B, None, None, None).await.unwrap_err();
    assert!(err.to_string().contains("no credential configured"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn anime_episode_file_selection_handles_fansub_packs_file_idx_and_single_files() {
    const HASH_S3_PACK: &str = "1111111111111111111111111111111111111111";
    const HASH_ABS_BATCH: &str = "2222222222222222222222222222222222222222";
    const HASH_SINGLE: &str = "3333333333333333333333333333333333333333";
    const HASH_WRONG_S01: &str = "4444444444444444444444444444444444444444";

    let staged = staged!("dist" / "premiumize");
    let mock = MockTransport::new(|req| match req.url.path() {
        "/api/transfer/directdl" => {
            let body = body_str(req);
            if body.contains(HASH_S3_PACK) {
                Reply::json(json!({"status": "success", "content": [
                    {"path": "JJK/[BudLightSubs] Jujutsu Kaisen S3 - 11 [1080p].mkv", "size": 1_200_000_000u64, "link": "https://cdn.pm/s3e11"},
                    {"path": "JJK/[BudLightSubs] Jujutsu Kaisen S3 - 12 [1080p].mkv", "size": 1_300_000_000u64, "link": "https://cdn.pm/s3e12"},
                    {"path": "JJK/[Almighty] Jujutsu Kaisen S3 - 12 [BD 1920x1080 x264 FLAC].mkv", "size": 2_400_000_000u64, "link": "https://cdn.pm/s3e12bd"}
                ]}))
            } else if body.contains(HASH_ABS_BATCH) {
                Reply::json(json!({"status": "success", "content": [
                    {"path": "Batch/[SubsPlease] Jujutsu Kaisen - 58 (1080p) [AAA].mkv", "size": 1_400_000_000u64, "link": "https://cdn.pm/e58"},
                    {"path": "Batch/[SubsPlease] Jujutsu Kaisen - 59 (1080p) [EC8F1EBF].mkv", "size": 1_450_000_000u64, "link": "https://cdn.pm/e59"}
                ]}))
            } else if body.contains(HASH_SINGLE) {
                Reply::json(json!({"status": "success", "content": [
                    {"path": "[SubsPlease] Jujutsu Kaisen - 59 (1080p) [EC8F1EBF].mkv", "size": 1_450_000_000u64, "link": "https://cdn.pm/single59"}
                ]}))
            } else if body.contains(HASH_WRONG_S01) {
                Reply::json(json!({"status": "success", "content": [
                    {"path": "Jujutsu.Kaisen.S01E01.1080p.mkv", "size": 1_450_000_000u64, "link": "https://cdn.pm/wrong"}
                ]}))
            } else {
                Reply::json(json!({"status": "error", "message": "not cached"}))
            }
        }
        _ => Reply::status(404, "{}"),
    });
    let host = load(&staged, secrets(), &mock).await;

    // 1. Season pack using anime "S3 - 12" (with 1920x1080 in filename) matches largest episode 12.
    let s3 = host.resolve_debrid(Some("premiumize"), HASH_S3_PACK, None, Some(3), Some(12)).await.unwrap();
    assert_eq!(s3.direct_url, "https://cdn.pm/s3e12bd");

    // 2. Absolute-numbered batch pack with file_idx picks the hinted file even when season=3, ep=12.
    let by_idx = host.resolve_debrid(Some("premiumize"), HASH_ABS_BATCH, Some(1), Some(3), Some(12)).await.unwrap();
    assert_eq!(by_idx.direct_url, "https://cdn.pm/e59");

    // 3. Absolute-numbered batch pack without file_idx resolves via absolute retry (season=None, ep=59).
    let by_abs = host.resolve_debrid(Some("premiumize"), HASH_ABS_BATCH, None, None, Some(59)).await.unwrap();
    assert_eq!(by_abs.direct_url, "https://cdn.pm/e59");

    // 4. Standalone single-video anime file with absolute number resolves under season=3, ep=12.
    let single = host.resolve_debrid(Some("premiumize"), HASH_SINGLE, None, Some(3), Some(12)).await.unwrap();
    assert_eq!(single.direct_url, "https://cdn.pm/single59");

    // 5. File explicitly naming a conflicting S01E01 is still rejected even with file_idx=0 or single file.
    let err = host.resolve_debrid(Some("premiumize"), HASH_WRONG_S01, Some(0), Some(3), Some(12)).await.unwrap_err();
    assert!(err.to_string().contains("no file matches"), "{err}");
}

// ---------------------------------------------------------------------------
// Live smoke test (network): `cargo test -p velvet-plugins -- --ignored live_`
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
#[ignore = "hits public Stremio addons over the network"]
async fn live_public_scrapers_via_reqwest_transport() {
    let staged = staged!("dist" / "torrentio", "dist" / "torz");
    let host = PluginHost::load_from_dir(&staged.0, SecretConfig::default()).await.unwrap();
    let started = Instant::now();
    let streams = host.scrape_all(&matrix_ids(), MediaKind::Movie, "The Matrix", Some(1999), None, None).await;
    eprintln!("live scrape: {} streams in {:?}", streams.len(), started.elapsed());
    for s in streams.iter().take(5) {
        eprintln!("  [{}] {} | {} seeders | {} bytes", s.provider, s.raw_title, s.seeders, s.size_bytes);
    }
    assert!(!streams.is_empty());
}
