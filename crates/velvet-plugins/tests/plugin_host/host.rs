//! Integration tests that load the REAL MoonBit-compiled `.component.wasm`
//! plugins (built by `./plugins/build.sh`) into Wasmtime and drive them
//! through a deterministic mock HTTP transport.
//!
//! Missing components FAIL by default so CI/local runs can never report a
//! silent false green. Set `VELVET_SKIP_PLUGINS=1` to explicitly opt out on a
//! checkout where `./plugins/build.sh` has not been run yet.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use serde_json::{Value, json};
use velvet_plugins::{
    AddonSecret, HttpTransport, OutboundRequest, OutboundResponse, PluginHost, SCRAPE_TIMEOUT,
    ScrapeTarget, SecretConfig,
};
use velvet_proto::{ExternalIds, MediaKind, ProviderStatus, StreamCandidate};

const TMDB_KEY: &str = "tmdb-SECRET-7f3a9c11";
const TRAKT_ID: &str = "trakt-SECRET-client-2b8e";
const PM_KEY: &str = "pm-SECRET-91d0c4";
const RD_KEY: &str = "rd-SECRET-55aa77ee";
const ALL_SECRETS: [&str; 4] = [TMDB_KEY, TRAKT_ID, PM_KEY, RD_KEY];

const PROVIDER_PLUGINS: [&str; 11] = [
    "anilist",
    "comet",
    "nyaa",
    "premiumize",
    "realdebrid",
    "seadex",
    "tmdb",
    "torbox",
    "torrentio",
    "torz",
    "trakt",
];

// ---------------------------------------------------------------------------
// Fixtures & helpers
// ---------------------------------------------------------------------------

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name),
    )
    .unwrap()
}

use crate::plugin_components::component;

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
        addons: Default::default(),
        adapters: Default::default(),
    }
}

struct Reply {
    delay: Duration,
    status: u16,
    body: Vec<u8>,
    location: Option<String>,
    headers: Vec<(String, String)>,
}

impl Reply {
    fn json(v: Value) -> Self {
        Reply {
            delay: Duration::ZERO,
            status: 200,
            body: serde_json::to_vec(&v).unwrap(),
            location: None,
            headers: Vec::new(),
        }
    }
    fn raw(body: Vec<u8>) -> Self {
        Reply {
            delay: Duration::ZERO,
            status: 200,
            body,
            location: None,
            headers: Vec::new(),
        }
    }
    fn status(status: u16, body: &str) -> Self {
        Reply {
            delay: Duration::ZERO,
            status,
            body: body.as_bytes().to_vec(),
            location: None,
            headers: Vec::new(),
        }
    }
    fn redirect(location: &str) -> Self {
        Reply {
            delay: Duration::ZERO,
            status: 302,
            body: Vec::new(),
            location: Some(location.into()),
            headers: Vec::new(),
        }
    }
    fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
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
        Self {
            handler: Arc::new(handler),
            log: Arc::default(),
        }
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
            let mut headers = Vec::new();
            if !reply
                .headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
            {
                headers.push(("content-type".to_string(), "application/json".to_string()));
            }
            headers.extend(reply.location.map(|l| ("location".to_string(), l)));
            headers.extend(reply.headers);
            Ok(OutboundResponse {
                status: reply.status,
                headers,
                body: reply.body,
            })
        })
    }
}

fn header<'a>(req: &'a OutboundRequest, name: &str) -> Option<&'a str> {
    req.headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn query(req: &OutboundRequest, key: &str) -> Option<String> {
    req.url
        .query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}

fn body_str(req: &OutboundRequest) -> String {
    String::from_utf8(req.body.clone().unwrap_or_default()).unwrap()
}

fn assert_no_secrets(label: &str, text: &str) {
    for s in ALL_SECRETS {
        assert!(!text.contains(s), "{label} leaked secret {s}: {text}");
    }
}

fn shared_cwasm_cache() -> PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("velvet-plugins-cwasm-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir
    })
    .clone()
}

async fn load(staged: &Staged, secrets: SecretConfig, mock: &MockTransport) -> PluginHost {
    PluginHost::load_with_options(
        &staged.0,
        secrets,
        Arc::new(mock.clone()),
        Some(shared_cwasm_cache()),
    )
    .await
    .unwrap()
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
        "dist" / "tmdb",
        "dist" / "trakt",
        "pack" / "torrentio",
        "pack" / "comet",
        "pack" / "torz",
        "pack" / "premiumize",
        "pack" / "realdebrid",
        "pack" / "torbox",
        "dist" / "anilist",
        "pack" / "seadex",
        "pack" / "nyaa",
    );
    let mock = MockTransport::new(|_| Reply::status(500, "unused"));
    let started = Instant::now();
    let host = load(&staged, secrets(), &mock).await;
    eprintln!(
        "compiled + instantiated all shipping MoonBit components in {:?}",
        started.elapsed()
    );

    let plugins = host.loaded_plugins();
    let mut ids: Vec<_> = plugins.iter().map(|p| p.id.as_str()).collect();
    ids.sort();
    assert_eq!(ids, PROVIDER_PLUGINS);
    for p in &plugins {
        let expected: &[&str] = match p.id.as_str() {
            "tmdb" => &["catalog", "metadata"],
            "trakt" => &["catalog"],
            "anilist" => &["metadata"],
            "torrentio" | "comet" | "torz" | "seadex" | "nyaa" => &["scraper"],
            _ => &["debrid"],
        };
        assert_eq!(p.roles, expected, "roles for {}", p.id);
        assert!(p.path.exists());
        // The shipping debrid plugins implement velvet:provider@0.2.0. TMDb stays on the
        // frozen 0.1 ABI; its 0.2.0 component version marks Studios / Networks shelf support.
        let (version, abi) = match p.id.as_str() {
            "realdebrid" | "premiumize" | "torbox" | "seadex" | "nyaa" | "anilist" => {
                ("0.2.0", "0.2")
            }
            "tmdb" => ("0.2.0", "0.1"),
            _ => ("0.1.0", "0.1"),
        };
        assert_eq!(
            (p.version.as_str(), p.abi.as_str()),
            (version, abi),
            "version for {}",
            p.id
        );
    }
    assert!(
        mock.requests().is_empty(),
        "loading must not touch the network"
    );
}

#[tokio::test]
async fn loads_the_three_core_components_without_the_companion_pack() {
    let staged = staged!("dist" / "tmdb", "dist" / "trakt", "dist" / "anilist");
    let mock = MockTransport::new(|_| Reply::status(500, "unused"));
    let host = load(&staged, secrets(), &mock).await;
    let ids: Vec<_> = host.loaded_plugins().into_iter().map(|p| p.id).collect();
    assert_eq!(ids, ["anilist", "tmdb", "trakt"]);
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn missing_plugin_dir_loads_nothing() {
    let host = PluginHost::load_from_dir(
        Path::new("/nonexistent/velvet/plugins"),
        SecretConfig::default(),
    )
    .await
    .unwrap();
    assert!(host.loaded_plugins().is_empty());
    assert!(host.fetch_feed("trending_movies", 1).await.is_err());
    let none = host
        .scrape_all(
            &ExternalIds::default(),
            MediaKind::Movie,
            "x",
            None,
            None,
            None,
        )
        .await;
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
        (Some("probe.velvet.test"), "/echo") => {
            Reply::raw(format!("url={} headers={:?}", req.url, req.headers).into_bytes())
        }
        // Simulate an upstream that reflects the user's key back, literally and
        // escaped (percent, JSON `\u`, and a JSON `\/` around it).
        (Some("www.premiumize.me"), _) => {
            let percent: String = PM_KEY.bytes().map(|b| format!("%{b:02X}")).collect();
            let unicode: String = PM_KEY
                .chars()
                .map(|c| format!("\\u{:04x}", c as u32))
                .collect();
            Reply::raw(
                format!("{{\"customer_id\":\"x\",\"apikey\":\"{PM_KEY}\",\"p\":\"{percent}\",\"u\":\"{unicode}\",\"s\":\"a\\/{PM_KEY}\"}}")
                    .into_bytes(),
            )
        }
        _ => Reply::status(418, "unexpected"),
    });
    let host = load(&staged, secrets(), &mock).await;

    let info = &host.loaded_plugins()[0];
    assert_eq!(info.id, "sandbox-probe");
    assert_eq!(
        info.roles,
        ["scraper"],
        "claimed debrid/catalog roles must be stripped (scraper world only)"
    );

    let reports = host
        .scrape_all(
            &ExternalIds {
                imdb: Some("tt0133093".into()),
                ..Default::default()
            },
            MediaKind::Movie,
            "probe",
            None,
            None,
            None,
        )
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
        (
            "slot-wrong-domain",
            "auth slot 'tmdb' is only granted to the plugin with id 'tmdb'",
        ),
        (
            "slot-wrong-role",
            "auth slot 'realdebrid' is only granted to the plugin with id 'realdebrid'",
        ),
        ("unknown-slot", "unknown auth slot 'vault'"),
    ] {
        let got = outcome(label);
        assert!(
            got.starts_with("err:") && got.contains(needle),
            "{label}: expected denial containing {needle:?}, got {got:?}"
        );
    }

    let echo = outcome("allowed-echo");
    assert!(echo.starts_with("ok:200 "), "{echo}");
    assert_no_secrets("allowed-echo", &echo);

    let reflected = outcome("upstream-echo");
    assert!(
        reflected.starts_with("ok:200 ") && reflected.contains("[redacted]"),
        "{reflected}"
    );
    assert_no_secrets("upstream-echo", &reflected);
    // A v1 guest never sees an escaped spelling either.
    let percent: String = PM_KEY.bytes().map(|b| format!("%{b:02X}")).collect();
    assert!(
        !reflected.contains(&percent) && !reflected.contains("\\u0070\\u006d"),
        "{reflected}"
    );

    // Only the two allowlisted, credential-free requests ever reached the wire.
    let reqs = mock.requests();
    let urls: Vec<String> = reqs.iter().map(|r| r.url.to_string()).collect();
    assert_eq!(
        urls,
        [
            "https://probe.velvet.test/echo",
            "https://www.premiumize.me/api/account/info"
        ]
    );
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
    assert!(
        mock.requests().is_empty(),
        "an unconfigured catalog must not be called"
    );

    // Adding the key routes to TMDb without reloading or recompiling plugins.
    host.update_secrets(secrets());
    let items = host.fetch_feed("trending_movies", 1).await.unwrap();
    assert_eq!(items[0].title, "The Matrix");
    assert_eq!(items[0].original_language.as_deref(), Some("en"));
    assert!(host.fetch_feed("tmdb/trending_movies", 1).await.is_ok());
    assert_eq!(trending_calls(), 2);

    // Clearing it removes the route again.
    host.update_secrets(unconfigured);
    assert!(host.fetch_feed("trending_movies", 1).await.is_err());
    assert_eq!(trending_calls(), 2);
}

/// Every byte of `s` as `%XX`.
fn escaped(s: &str) -> String {
    s.bytes().map(|b| format!("%{b:02X}")).collect()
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
                // Literal and percent-escaped: the v1 boundary scrubs both
                // before the guest copies the text into its item (catalog
                // items are not scrubbed again afterwards).
                tmdb_list_item(624860, "The Matrix Resurrections", &format!("leaked {TMDB_KEY} here {}", escaped(TMDB_KEY))),
            ]}))
        } else if let Some(id) = path.strip_prefix("/3/movie/") {
            let id = id.parse().unwrap();
            let mut detail = tmdb_details(id);
            detail["vote_count"] = json!(if id == 604 { 49 } else { 50 });
            if id == 605 {
                detail["release_date"] = json!("2030-01-01");
            }
            Reply::json(detail).header("date", "Tue, 01 Dec 2026 00:00:00 GMT")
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
    assert_eq!(
        matrix.clearlogo_path.as_deref(),
        Some("https://image.tmdb.org/t/p/w500/logo603.png")
    );
    assert_eq!(
        matrix.poster_path.as_deref(),
        Some("https://image.tmdb.org/t/p/w500/p.jpg")
    );
    assert!(matrix.genres.contains(&"Action".to_string()));
    assert!((matrix.rating.unwrap() - 8.2).abs() < 1e-4);
    assert_eq!(matrix.rating_source, Some(velvet_proto::RatingSource::Tmdb));
    assert_eq!(items[1].rating, None, "49 votes withhold the score");
    assert_eq!(
        items[2].rating, None,
        "an upcoming release withholds the score"
    );

    // Only the first three (hero candidates) are enriched.
    let fourth = &items[3];
    assert_eq!(fourth.runtime_mins, None);
    assert_eq!(fourth.genres, ["Action", "Science Fiction"]);
    assert_eq!(
        fourth.poster_path.as_deref(),
        Some("https://image.tmdb.org/t/p/w500/poster624860.jpg")
    );
    assert_eq!(
        fourth.overview, "leaked [redacted] here [redacted]",
        "secret echoed upstream must be redacted"
    );
    assert_no_secrets("feed", &serde_json::to_string(&items).unwrap());

    let reqs = mock.requests();
    assert_eq!(reqs.len(), 4, "1 list + 3 detail requests");
    for r in &reqs {
        assert_eq!(r.url.host_str(), Some("api.themoviedb.org"));
        assert_eq!(
            query(r, "api_key").as_deref(),
            Some(TMDB_KEY),
            "host must inject the tmdb key"
        );
    }
    assert_eq!(
        query(&reqs[1], "append_to_response").as_deref(),
        Some("videos,images,release_dates")
    );

    // details:<media>:<id> returns a single enriched item.
    let detail = host.fetch_feed("details:movie:603", 0).await.unwrap();
    assert_eq!(detail.len(), 1);
    assert_eq!(detail[0].trailer_youtube_key.as_deref(), Some("trailer603"));
}

#[tokio::test(flavor = "multi_thread")]
async fn tmdb_studio_and_network_shelves_send_curated_discover_unions() {
    let staged = staged!("dist" / "tmdb");
    let mock = MockTransport::new(|req| match req.url.path() {
        "/3/discover/movie" => Reply::json(
            json!({"page": 1, "results": [tmdb_list_item(545611, "Everything Everywhere All at Once", "Multiverse.")]}),
        ),
        "/3/discover/tv" => Reply::json(json!({"page": 1, "results": [
            {"id": 1396, "name": "Breaking Bad", "first_air_date": "2008-01-20", "overview": "Chemistry.",
             "genre_ids": [18, 80], "original_language": "en", "poster_path": "/bb.jpg"},
            // Japanese anime is passed through: the Brain filters the final page.
            {"id": 37854, "name": "One Piece", "first_air_date": "1999-10-20", "overview": "Pirates.",
             "genre_ids": [16, 10759], "original_language": "ja", "poster_path": "/op.jpg"}
        ]})),
        p if p.starts_with("/3/movie/") || p.starts_with("/3/tv/") => Reply::status(404, "{}"),
        _ => Reply::status(500, "unexpected"),
    });
    let host = load(&staged, secrets(), &mock).await;

    let films = host.fetch_feed("studio:movie:127929|43", 2).await.unwrap();
    assert_eq!(films.len(), 1);
    assert_eq!(films[0].id, "movie:545611");
    let shows = host.fetch_feed("network:tv:4|332|3|100", 1).await.unwrap();
    assert_eq!(
        shows.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
        ["series:1396", "anime:37854"]
    );
    assert_eq!(shows[1].kind, MediaKind::Anime);

    let reqs = mock.requests();
    let studio = reqs
        .iter()
        .find(|r| r.url.path() == "/3/discover/movie")
        .unwrap();
    // `|` is TMDb's OR and must reach TMDb percent-encoded.
    assert!(
        studio
            .url
            .query()
            .unwrap()
            .contains("with_companies=127929%7C43&"),
        "{}",
        studio.url
    );
    assert_eq!(
        query(studio, "with_companies").as_deref(),
        Some("127929|43")
    );
    assert_eq!(query(studio, "without_genres").as_deref(), Some("10770"));
    assert_eq!(query(studio, "with_runtime.gte").as_deref(), Some("60"));
    assert_eq!(query(studio, "vote_count.gte").as_deref(), Some("100"));
    assert_eq!(query(studio, "sort_by").as_deref(), Some("popularity.desc"));
    assert_eq!(query(studio, "include_adult").as_deref(), Some("false"));
    assert_eq!(query(studio, "page").as_deref(), Some("2"));
    let network = reqs
        .iter()
        .find(|r| r.url.path() == "/3/discover/tv")
        .unwrap();
    assert!(
        network
            .url
            .query()
            .unwrap()
            .contains("with_networks=4%7C332%7C3%7C100&"),
        "{}",
        network.url
    );
    assert_eq!(
        query(network, "without_genres").as_deref(),
        Some("10762|10763|10764|10766|10767")
    );
    // No keyword filter: TMDb's "anime" keyword also tags English-language series.
    assert_eq!(query(network, "without_keywords"), None);
    assert_eq!(query(network, "vote_count.gte").as_deref(), Some("100"));
    for r in &reqs {
        assert_eq!(
            query(r, "api_key").as_deref(),
            Some(TMDB_KEY),
            "host injects the key"
        );
    }

    // Malformed keys never become a TMDb request (no query smuggling).
    let before = mock.requests().len();
    for bad in [
        "studio:movie:",
        "studio:movie:41077&api_key=x",
        "studio:movie:41077|",
        "studio:movie:|41077",
        "studio:movie:041077",
        "studio:movie:1|2|3|4|5",
        "studio:movie:4107a",
        "network:tv:49,3186",
        "network:tv:1234567890",
        "genre:movie:53&with_companies=1",
        "genre:tv:",
    ] {
        assert!(
            host.fetch_feed(bad, 1).await.is_err(),
            "{bad} must be refused"
        );
    }
    assert_eq!(
        mock.requests().len(),
        before,
        "refused keys must not reach the network"
    );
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
    assert_eq!(
        frieren.poster_path.as_deref(),
        Some("https://media.trakt.tv/images/shows/poster.jpg")
    );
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
        Some("comet.elfhosted.com") => {
            Reply::raw(fixture("comet_movie.json")).after(comet_delay_ms)
        }
        _ => Reply::status(404, "{}"),
    })
}

fn matrix_ids() -> ExternalIds {
    ExternalIds {
        tmdb: Some(603),
        imdb: Some("tt0133093".into()),
        trakt: None,
    }
}

#[tokio::test]
async fn radar_never_opens_addons_or_unrecognized_guests_and_playback_still_does() {
    let staged = staged!(
        "dist-test" / "scraper-v1-fixture",
        "dist-test" / "scraper-v2"
    );
    let mut aio = addon(&format!("https://aio.example.com/stremio/{ADDON_SECRET}"));
    aio.playback_links = true;
    let mock = MockTransport::new(|_| Reply::raw(fixture("torrentio_movie.json")));
    let host = load(&staged, with_addons(secrets(), &[("aio", aio)]), &mock).await;
    assert_eq!(host.active_addon_count(), 1);
    assert_eq!(host.builtin_scraper_count(), 2);
    let mut target = ScrapeTarget::new(
        &matrix_ids(),
        MediaKind::Movie,
        "The Matrix",
        None,
        None,
        None,
    );
    let imdb = target.ids.imdb.take();
    let unsupported = host.scrape_radar_target(&target).await;
    assert!(unsupported.candidates.is_empty());
    assert!(!unsupported.incomplete, "no approved scrapers to retry");
    target.ids.imdb = imdb;
    assert!(
        host.scrape_radar_target(&target)
            .await
            .candidates
            .is_empty()
    );
    assert!(
        mock.requests().is_empty(),
        "even a manifest lookup is out of scope"
    );

    let playback = host.scrape_all_target_numbered(&target).await;
    assert!(!playback.candidates.is_empty());
    let requests = mock.requests();
    assert!(
        requests
            .iter()
            .any(|r| r.url.host_str() == Some("streams.velvet.test"))
    );
    assert!(
        requests
            .iter()
            .any(|r| r.url.host_str() == Some("aio.example.com")
                && r.url.path().ends_with("/stream/movie/tt0133093.json"))
    );
}

#[tokio::test]
async fn radar_honors_a_scrapers_retry_after_across_titles_without_blocking_others() {
    let staged = staged!("pack" / "torrentio", "pack" / "comet");
    let mock = MockTransport::new(|req| match req.url.host_str() {
        Some("torrentio.strem.fun") => Reply::status(429, "{}").header("Retry-After", "300"),
        Some("comet.elfhosted.com") => Reply::raw(fixture("comet_movie.json")),
        _ => panic!("unexpected route"),
    });
    let host = load(&staged, secrets(), &mock).await;
    let mut target =
        ScrapeTarget::new(&matrix_ids(), MediaKind::Movie, "Example", None, None, None);
    assert!(host.scrape_radar_target(&target).await.incomplete);
    assert_eq!(mock.requests().len(), 2);

    target.ids.imdb = Some("tt0234215".into());
    target.title = "Another film".into();
    let next = host.scrape_radar_target(&target).await;
    assert!(next.incomplete, "a skipped search cannot establish a miss");
    let seen = mock.requests();
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[2].url.host_str(), Some("comet.elfhosted.com"));
    assert!(seen[2].url.path().ends_with("/movie/tt0234215.json"));
    assert!(next.candidates.iter().any(|c| c.provider == "comet"));
}

#[tokio::test]
async fn radar_uses_one_keyless_lookup_per_approved_route_and_merges_only_hashes() {
    let staged = staged!(
        "pack" / "torrentio",
        "pack" / "comet",
        "pack" / "torz",
        "pack" / "nyaa",
        "pack" / "seadex",
        "pack" / "realdebrid",
    );
    let mock = MockTransport::new(|req| match req.url.host_str() {
        Some("torrentio.strem.fun") => Reply::json(json!({"streams": [
            {"infoHash": ADDON_HASH_A, "name":"[RD+] Torrentio", "title":"Example",
                "url":"https://cdn.example.com/stream"},
            {"infoHash":"invalid", "url":"https://cdn.example.com/invalid-hash"},
            {"url":"https://cdn.example.com/only-a-link"}
        ]})),
        Some("comet.elfhosted.com") => Reply::raw(fixture("comet_movie.json")),
        Some("stremthru.13377001.xyz") => Reply::raw(fixture("torz_movie.json")),
        Some("nyaa.si") => Reply::raw(
            format!(
                "<rss><channel><item><title>[Group] Example - 08 (1080p).mkv</title>\
             <nyaa:infoHash>{ADDON_HASH_B}</nyaa:infoHash><nyaa:seeders>123</nyaa:seeders>\
             </item></channel></rss>"
            )
            .into_bytes(),
        ),
        Some("seadex.moe") => Reply::json(json!({"items": [{
            "alID":154587, "expand":{"trs":[{"infoHash": ADDON_HASH_B, "tracker":"Nyaa",
            "isBest": true, "releaseGroup":"Group", "dualAudio":true}]}
        }]})),
        _ => Reply::status(404, "{}"),
    });
    let host = load(&staged, secrets(), &mock).await;
    let mut target =
        ScrapeTarget::new(&matrix_ids(), MediaKind::Movie, "Example", None, None, None);
    host.set_builtin_scrapers(false);
    assert!(
        host.scrape_radar_target(&target)
            .await
            .candidates
            .is_empty()
    );
    assert!(mock.requests().is_empty());
    host.set_builtin_scrapers(true);
    let movie = host.scrape_radar_target(&target).await;
    assert!(
        !movie.incomplete,
        "anime-only routes do not apply to this film"
    );
    let requests = mock.requests();
    assert_eq!(requests.len(), 3);
    assert!(
        requests
            .iter()
            .all(|r| r.url.path().ends_with("/stream/movie/tt0133093.json"))
    );
    assert!(movie.candidates.iter().all(|c| c.info_hash.is_some()
        && c.direct_url.is_none()
        && !c.cached
        && c.debrid_provider.is_none()));
    for id in ["torrentio", "comet", "torz"] {
        assert!(movie.candidates.iter().any(|c| c.provider == id), "{id}");
    }

    // Remapped IMDb coordinates, an anime-relative episode and a sparse RSS
    // response that would normally trigger a second title search.
    target.kind = MediaKind::Anime;
    target.title = "Example & 続".into();
    target.titles = vec!["Another name".into()];
    target.anime.anilist = Some(154587);
    target.season = Some(2);
    target.episode = Some(5);
    target.tmdb_episode = Some((1, 30));
    target.relative_episode = Some(8);
    let found = host.scrape_radar_target(&target).await;
    let requests = mock.requests();
    assert_eq!(requests.len(), 3 + 5);
    for r in &requests {
        assert_eq!(r.method, "GET");
        assert!(r.body.is_none());
        assert_eq!(r.headers.len(), 1);
        assert!(header(r, "accept").is_some());
        assert_no_secrets("radar", &format!("{} {:?}", r.url, r.headers));
    }
    let episode = &requests[3..];
    assert_eq!(
        episode
            .iter()
            .filter(|r| r.url.path().ends_with("/stream/series/tt0133093:2:5.json"))
            .count(),
        3
    );
    assert!(
        episode
            .iter()
            .any(|r| query(r, "q").as_deref() == Some("Example & 続 08"))
    );
    assert!(
        episode
            .iter()
            .any(|r| query(r, "filter").as_deref() == Some("alID=154587"))
    );
    assert!(found.tmdb_numbered.is_empty());
    let shared = found
        .candidates
        .iter()
        .filter(|c| c.info_hash.as_deref() == Some(ADDON_HASH_B))
        .collect::<Vec<_>>();
    assert_eq!(shared.len(), 1);
    assert_eq!(shared[0].seeders, 123);
    assert_eq!(found.hints[ADDON_HASH_B].curation.as_deref(), Some("best"));

    let mut native = target.clone();
    native.ids.imdb = None;
    let partial = host.scrape_radar_target(&native).await;
    assert!(partial.incomplete, "the IMDb routes had no usable key");
    assert!(
        partial
            .candidates
            .iter()
            .any(|c| c.info_hash.as_deref() == Some(ADDON_HASH_B))
    );
    assert_eq!(
        partial.hints[ADDON_HASH_B].curation.as_deref(),
        Some("best")
    );
    assert_eq!(mock.requests().len(), requests.len() + 2);

    let before_playback = mock.requests().len();
    let playback = host.scrape_all_target_numbered(&target).await;
    assert!(
        playback
            .candidates
            .iter()
            .any(|c| c.provider == "torrentio" && c.direct_url.is_some() && c.cached)
    );
    assert_eq!(
        mock.requests()[before_playback..]
            .iter()
            .filter(|r| r.url.host_str() == Some("nyaa.si"))
            .count(),
        2
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn scrapers_fan_out_in_parallel_and_merge() {
    let staged = staged!("pack" / "torrentio", "pack" / "comet", "pack" / "torz");
    let mock = scraper_mock(400);
    let host = load(&staged, secrets(), &mock).await;

    let started = Instant::now();
    let streams = host
        .scrape_all(
            &matrix_ids(),
            MediaKind::Movie,
            "The Matrix",
            Some(1999),
            None,
            None,
        )
        .await;
    let elapsed = started.elapsed();
    eprintln!("3 scrapers x 400ms upstream latency finished in {elapsed:?}");
    assert!(
        elapsed < Duration::from_millis(1100),
        "scrapers must run concurrently (took {elapsed:?})"
    );

    // 6 torrentio + 5 torz + comet (1 unique, 1 duplicate of torrentio, 1 notice dropped).
    assert_eq!(
        streams.len(),
        12,
        "{:#?}",
        streams.iter().map(|s| &s.id).collect::<Vec<_>>()
    );

    // Output order follows plugin load order (comet, torrentio, torz).
    let providers: Vec<&str> = streams.iter().map(|s| s.provider.as_str()).collect();
    assert_eq!(providers.iter().filter(|p| **p == "comet").count(), 2);
    assert_eq!(providers.iter().filter(|p| **p == "torrentio").count(), 5);
    assert_eq!(providers.iter().filter(|p| **p == "torz").count(), 5);
    let first = streams.iter().find(|s| s.provider == "torrentio").unwrap();
    assert_eq!(
        first.info_hash.as_deref(),
        Some("61065ea115b7cc3e8db9fb5ab1f6f327f08bd1c9")
    );
    assert_eq!(first.file_idx, Some(0));
    assert_eq!(first.seeders, 365);
    assert_eq!(first.size_bytes, (18.45 * 1024f64.powi(3)) as u64);
    assert!(
        first.raw_title.contains("2160p") && first.raw_title.ends_with("[4k DV | HDR]"),
        "{}",
        first.raw_title
    );
    assert_eq!(
        first.filename.as_deref(),
        Some("Матрица.1999.WEB-DL.2160p.mkv")
    );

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
    assert_eq!(
        torz.info_hash.as_deref(),
        Some("bd25c3ccb27fd04219bc3b083ef976a1b47f57a6")
    );
    assert_eq!(torz.size_bytes, 73413618673, "behaviorHints.videoSize wins");
    assert_eq!(torz.seeders, 8);
    assert!(
        torz.raw_title
            .starts_with("The.Matrix.1999.Lic.BDRemux.2160p"),
        "{}",
        torz.raw_title
    );

    let comet = streams
        .iter()
        .find(|s| s.provider == "comet" && s.file_idx.is_none())
        .unwrap();
    assert_eq!(
        comet.info_hash.as_deref(),
        Some("c0ffee0000000000000000000000000000c0ffee")
    );
    assert_eq!(comet.seeders, 52);

    let reqs = mock.requests();
    assert_eq!(reqs.len(), 3);
    let torrentio = reqs
        .iter()
        .find(|r| r.url.host_str() == Some("torrentio.strem.fun"))
        .unwrap();
    assert_eq!(
        torrentio.url.path(),
        "/qualityfilter=scr,cam/stream/movie/tt0133093.json"
    );
    for r in &reqs {
        assert_no_secrets("scraper request", &format!("{} {:?}", r.url, r.headers));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stalled_upstream_and_runaway_guest_never_stall_the_fan_out() {
    let staged = staged!(
        "pack" / "torrentio",
        "pack" / "comet",
        "pack" / "torz",
        "dist-test" / "spin"
    );
    // comet's upstream hangs for 30s (bounded by the request timeout) and the
    // `spin` plugin burns CPU forever (bounded only by epoch preemption +
    // SCRAPE_TIMEOUT).
    let mock = scraper_mock(30_000);
    let host = load(&staged, secrets(), &mock).await;

    let started = Instant::now();
    let streams = host
        .scrape_all(
            &matrix_ids(),
            MediaKind::Movie,
            "The Matrix",
            Some(1999),
            None,
            None,
        )
        .await;
    let elapsed = started.elapsed();
    eprintln!("fan-out with a 30s upstream stall + CPU-spinning guest returned in {elapsed:?}");
    assert!(
        elapsed >= SCRAPE_TIMEOUT - Duration::from_millis(50),
        "spin must be cut at the scrape timeout: {elapsed:?}"
    );
    assert!(
        elapsed < SCRAPE_TIMEOUT + Duration::from_millis(1500),
        "timeout not enforced: {elapsed:?}"
    );
    assert_eq!(streams.len(), 11, "torrentio + torz results survive");
    assert!(
        streams
            .iter()
            .all(|s| s.provider == "torrentio" || s.provider == "torz")
    );

    // The host stays healthy after cancelling a runaway guest.
    let again = host
        .scrape_all(
            &matrix_ids(),
            MediaKind::Movie,
            "The Matrix",
            Some(1999),
            None,
            None,
        )
        .await;
    assert_eq!(again.len(), 11);
}

#[tokio::test(flavor = "multi_thread")]
async fn fixture_spin_is_preempted_and_the_v1_scraper_survives() {
    let staged = staged!("dist-test" / "spin", "dist-test" / "scraper-v1-fixture");
    let mock = MockTransport::new(|req| {
        assert_eq!(req.url.host_str(), Some("streams.velvet.test"));
        Reply::raw(fixture("torrentio_movie.json"))
    });
    let host = load(&staged, secrets(), &mock).await;
    for _ in 0..2 {
        let started = Instant::now();
        let streams = host
            .scrape_all(
                &matrix_ids(),
                MediaKind::Movie,
                "The Matrix",
                Some(1999),
                None,
                None,
            )
            .await;
        let elapsed = started.elapsed();
        assert!(
            (SCRAPE_TIMEOUT - Duration::from_millis(50)
                ..SCRAPE_TIMEOUT + Duration::from_millis(1500))
                .contains(&elapsed),
            "{elapsed:?}"
        );
        assert_eq!(streams.len(), 6);
        assert!(
            streams
                .iter()
                .all(|stream| stream.provider == "scraper-v1-fixture")
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn precompiled_cwasm_cache_survives_restart_and_rebuilds_corrupt_artifacts() {
    let staged = staged!("pack" / "torrentio", "pack" / "comet", "pack" / "torz");
    compile_cache_round_trip(staged, scraper_mock(0)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn core_component_cache_reuses_artifacts_and_repairs_corruption() {
    let staged = staged!(
        "dist" / "tmdb",
        "dist-test" / "scraper-v1-fixture",
        "dist-test" / "scraper-v2",
    );
    compile_cache_round_trip(staged, fixture_scraper_mock(0)).await;
}

async fn compile_cache_round_trip(staged: Staged, mock: MockTransport) {
    let cache = staged.0.join("compile-cache");
    let cold_started = Instant::now();
    let cold = PluginHost::load_with_options(
        &staged.0,
        secrets(),
        Arc::new(mock.clone()),
        Some(cache.clone()),
    )
    .await
    .unwrap();
    let cold_elapsed = cold_started.elapsed();
    let baseline = cold
        .scrape_all(
            &matrix_ids(),
            MediaKind::Movie,
            "The Matrix",
            Some(1999),
            None,
            None,
        )
        .await;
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
    let first_mtimes: Vec<_> = first
        .iter()
        .map(|p| std::fs::metadata(p).unwrap().modified().unwrap())
        .collect();

    // Warm restart: deserializes the artifacts, no Cranelift (mtimes remain identical).
    let warm_started = Instant::now();
    let warm = PluginHost::load_with_options(
        &staged.0,
        secrets(),
        Arc::new(mock.clone()),
        Some(cache.clone()),
    )
    .await
    .unwrap();
    let warm_elapsed = warm_started.elapsed();
    eprintln!("cold load {cold_elapsed:?} vs warm (precompiled) load {warm_elapsed:?}");
    assert_eq!(artifacts(), first, "warm load reuses the same artifacts");
    let warm_mtimes: Vec<_> = first
        .iter()
        .map(|p| std::fs::metadata(p).unwrap().modified().unwrap())
        .collect();
    assert_eq!(
        warm_mtimes, first_mtimes,
        "warm load must deserialize cached .cwasm without rewriting"
    );
    let again = warm
        .scrape_all(
            &matrix_ids(),
            MediaKind::Movie,
            "The Matrix",
            Some(1999),
            None,
            None,
        )
        .await;
    assert_eq!(again.len(), baseline.len());
    drop(warm);

    // A corrupt artifact plus a stale orphan: rebuilt / pruned transparently.
    std::fs::write(&first[0], b"definitely not a cwasm").unwrap();
    let orphan = cache.join("deadbeef-0000.cwasm");
    std::fs::write(&orphan, b"stale").unwrap();
    let repaired = PluginHost::load_with_options(
        &staged.0,
        secrets(),
        Arc::new(mock.clone()),
        Some(cache.clone()),
    )
    .await
    .unwrap();
    assert_eq!(repaired.loaded_plugins().len(), 3);
    // Cache GC runs off the critical activation path via `spawn_blocking`.
    let deadline = Instant::now() + Duration::from_secs(2);
    while orphan.exists() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(artifacts(), first);
    assert!(!orphan.exists(), "unused artifacts are pruned");
    assert!(
        std::fs::read(&first[0]).unwrap().len() > 1024,
        "corrupt artifact rebuilt"
    );
    let after = repaired
        .scrape_all(
            &matrix_ids(),
            MediaKind::Movie,
            "The Matrix",
            Some(1999),
            None,
            None,
        )
        .await;
    assert_eq!(after.len(), baseline.len());
}

#[tokio::test(flavor = "multi_thread")]
async fn pooled_instances_handle_concurrent_fan_outs_beyond_the_call_permits() {
    let staged = staged!("pack" / "torrentio", "pack" / "comet", "pack" / "torz");
    concurrent_scrapes(staged, scraper_mock(5)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn core_v1_and_v2_scrapers_share_the_pool_under_concurrency() {
    let staged = staged!(
        "dist-test" / "scraper-v1-fixture",
        "dist-test" / "scraper-v2"
    );
    concurrent_scrapes(staged, fixture_scraper_mock(5)).await;
}

fn fixture_scraper_mock(latency_ms: u64) -> MockTransport {
    MockTransport::new(move |req| {
        assert_eq!(req.url.host_str(), Some("streams.velvet.test"));
        Reply::raw(fixture("torrentio_movie.json")).after(latency_ms)
    })
}

async fn concurrent_scrapes(staged: Staged, mock: MockTransport) {
    let host = Arc::new(load(&staged, secrets(), &mock).await);
    let expected = host
        .scrape_all(
            &matrix_ids(),
            MediaKind::Movie,
            "The Matrix",
            Some(1999),
            None,
            None,
        )
        .await
        .len();
    assert!(expected > 0);
    // 24 concurrent fan-outs through the 16 guest-call permits.
    let mut set = tokio::task::JoinSet::new();
    for _ in 0..24 {
        let host = host.clone();
        set.spawn(async move {
            host.scrape_all(
                &matrix_ids(),
                MediaKind::Movie,
                "The Matrix",
                Some(1999),
                None,
                None,
            )
            .await
            .len()
        });
    }
    while let Some(n) = set.join_next().await {
        assert_eq!(
            n.unwrap(),
            expected,
            "every concurrent fan-out returns the full merged set"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn series_scrape_uses_episode_path() {
    let staged = staged!("pack" / "torrentio");
    let mock = MockTransport::new(|_| Reply::json(json!({"streams": []})));
    let host = load(&staged, secrets(), &mock).await;
    let ids = ExternalIds {
        imdb: Some("tt0944947".into()),
        ..Default::default()
    };
    host.scrape_all(
        &ids,
        MediaKind::Series,
        "Game of Thrones",
        None,
        Some(1),
        Some(2),
    )
    .await;
    // No IMDb id -> plugin errors out without any network call.
    host.scrape_all(
        &ExternalIds {
            tmdb: Some(1),
            ..Default::default()
        },
        MediaKind::Movie,
        "x",
        None,
        None,
        None,
    )
    .await;
    let reqs = mock.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(
        reqs[0].url.path(),
        "/qualityfilter=scr,cam/stream/series/tt0944947:1:2.json"
    );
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
            let items: Vec<String> = req
                .url
                .query_pairs()
                .filter(|(k, _)| k == "items[]")
                .map(|(_, v)| v.into_owned())
                .collect();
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
    premiumize_flow(staged!("pack" / "premiumize")).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn premiumize_v1_fixture_keeps_the_same_flow() {
    premiumize_flow(staged!("pack-v1" / "premiumize-v1")).await;
}

async fn premiumize_flow(staged: Staged) {
    let mock = MockTransport::new(premiumize_reply);
    let host = load(&staged, secrets(), &mock).await;

    let cached = host
        .check_debrid_cache(&[
            HASH_A.to_uppercase(),
            HASH_B.to_string(),
            "not-a-hash".to_string(),
        ])
        .await;
    assert_eq!(cached.len(), 1);
    assert_eq!(
        cached.get(&HASH_A.to_uppercase()).map(String::as_str),
        Some("premiumize")
    );

    let resolved = host
        .resolve_debrid(Some("premiumize"), HASH_A, None, Some(1), Some(2))
        .await
        .unwrap();
    assert_eq!(resolved.direct_url().unwrap(), "https://cdn.pm/e02");
    assert_eq!(
        resolved.filename.as_deref(),
        Some("Show.S01E02.2160p.WEB-DL.mkv")
    );
    assert_eq!(resolved.size_bytes, Some(4_100_000_000));

    let movie = host
        .resolve_debrid(None, HASH_A, None, None, None)
        .await
        .unwrap();
    assert_eq!(
        movie.direct_url().unwrap(),
        "https://cdn.pm/e12",
        "largest video when no episode hint"
    );

    let err = host
        .resolve_debrid(Some("premiumize"), HASH_A, None, Some(2), Some(5))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("no file matches"), "{err}");

    let reqs = mock.requests();
    let check = &reqs[0];
    assert_eq!(check.url.host_str(), Some("www.premiumize.me"));
    assert_eq!(query(check, "apikey").as_deref(), Some(PM_KEY));
    let items: Vec<_> = check
        .url
        .query_pairs()
        .filter(|(k, _)| k == "items[]")
        .map(|(_, v)| v.into_owned())
        .collect();
    assert_eq!(items, [HASH_A, HASH_B]);
    let dl = &reqs[1];
    assert_eq!(dl.method, "POST");
    assert_eq!(
        header(dl, "content-type"),
        Some("application/x-www-form-urlencoded")
    );
    assert_eq!(
        body_str(dl),
        format!("src=magnet%3A%3Fxt%3Durn%3Abtih%3A{HASH_A}")
    );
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
                    Reply::json(
                        json!({"id": "TIDC", "uri": "https://real-debrid.com/torrents/TIDC"}),
                    )
                } else {
                    Reply::json(
                        json!({"id": "TID1", "uri": "https://real-debrid.com/torrents/TID1"}),
                    )
                }
            }
            ("GET", "/torrents/info/TID1") => {
                // After selectFiles, the chosen file is the selected one.
                let chosen = selected
                    .lock()
                    .unwrap()
                    .as_deref()
                    .and_then(|b| b.strip_prefix("files="))
                    .map(str::to_string);
                let sel = |id: &str| u8::from(chosen.as_deref() == Some(id));
                let files = json!([
                    {"id": 1, "path": "/The.Matrix.1999/Sample/sample.mkv", "bytes": 80_000_000u64, "selected": sel("1")},
                    {"id": 2, "path": "/The.Matrix.1999/The.Matrix.1999.2160p.UHD.BluRay.mkv", "bytes": 35_000_000_000u64, "selected": sel("2")},
                    {"id": 3, "path": "/The.Matrix.1999/The.Matrix.1999.1080p.mkv", "bytes": 9_000_000_000u64, "selected": sel("3")},
                    {"id": 4, "path": "/The.Matrix.1999/readme.nfo", "bytes": 900u64, "selected": sel("4")}
                ]);
                match selected.lock().unwrap().as_deref() {
                    None => Reply::json(
                        json!({"id": "TID1", "status": "waiting_files_selection", "files": files, "links": []}),
                    ),
                    Some(_) => {
                        Reply::json(json!({"id": "TID1", "status": "downloaded", "files": files,
                        "links": ["https://real-debrid.com/d/MATRIXLINK"]}))
                    }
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
            ("GET", "/torrents/info/TIDC") => Reply::json(
                json!({"id": "TIDC", "status": "magnet_conversion", "files": [
                {"id": 1, "path": "/movie.mkv", "bytes": 1000u64, "selected": 0}
            ], "links": []}),
            ),
            ("POST", "/torrents/selectFiles/TIDC") => Reply::status(204, ""),
            ("DELETE", "/torrents/delete/TIDC") => Reply::status(204, ""),
            _ => Reply::status(404, "{\"error\":\"unknown_ressource\"}"),
        }
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn realdebrid_cache_check_and_resolve_flow() {
    // The frozen velvet:provider@0.1.0 build keeps its exact behaviour.
    let staged = staged!("pack-v1" / "realdebrid-v1");
    let mock = realdebrid_mock();
    let host = load(&staged, secrets(), &mock).await;

    let cached = host
        .check_debrid_cache(&[HASH_A.into(), HASH_C.into()])
        .await;
    assert_eq!(cached.len(), 1);
    assert_eq!(cached[HASH_A], "realdebrid");

    // Stremio fileIdx 2 (0-based) -> Real-Debrid file id 3.
    let resolved = host
        .resolve_debrid(Some("realdebrid"), HASH_A, Some(2), None, None)
        .await
        .unwrap();
    assert_eq!(
        resolved.direct_url().unwrap(),
        "https://cdn.real-debrid.com/dl/MATRIX/The.Matrix.1999.1080p.mkv"
    );
    assert_eq!(
        resolved.filename.as_deref(),
        Some("The.Matrix.1999.1080p.mkv")
    );
    assert_eq!(resolved.size_bytes, Some(9_000_000_000));

    let reqs = mock.requests();
    let flow: Vec<String> = reqs
        .iter()
        .map(|r| format!("{} {}", r.method, r.url.path()))
        .collect();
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
        assert_eq!(
            header(r, "authorization"),
            Some(format!("Bearer {RD_KEY}").as_str())
        );
    }
    assert_eq!(
        body_str(&reqs[1]),
        format!("magnet=magnet%3A%3Fxt%3Durn%3Abtih%3A{HASH_A}")
    );
    assert_eq!(body_str(&reqs[3]), "files=3");
    assert_eq!(
        body_str(&reqs[5]),
        "link=https%3A%2F%2Freal-debrid.com%2Fd%2FMATRIXLINK"
    );
    // The typed surface meters a v1 resolve too.
    let before = mock.requests().len();
    let typed = host
        .resolve_debrid_on(
            "realdebrid",
            HASH_A,
            &velvet_plugins::FileSelector::Best(Some(2)),
        )
        .await;
    assert!(typed.result.is_ok(), "{:?}", typed.result);
    assert_eq!(
        typed.meter.requests as usize,
        mock.requests().len() - before
    );
    assert!(typed.meter.requests >= 1);

    // v1 requests are metered too, so the brain's budget settlement charges
    // what a v1 check actually sent upstream (never a free refund).
    let before = mock.requests().len();
    let check = host.check_debrid_cache_by_provider(&[HASH_A.into()]).await;
    let sent = (mock.requests().len() - before) as u32;
    assert!(sent >= 1);
    assert_eq!(check.meters[0].1.requests, sent, "{:?}", check.meters);

    // Uncached torrent: error surfaces and the torrent is cleaned up.
    let err = host
        .resolve_debrid(Some("realdebrid"), HASH_C, None, None, None)
        .await
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("not cached (status: magnet_conversion)"),
        "{err}"
    );
    assert!(
        mock.requests()
            .iter()
            .any(|r| r.method == "DELETE" && r.url.path().ends_with("/torrents/delete/TIDC"))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn debrid_priority_fallback_and_unconfigured_skip() {
    let staged = staged!("pack" / "premiumize", "pack" / "realdebrid");
    let rd = realdebrid_mock();
    let rd2 = rd.clone();
    let mock = MockTransport::new(move |req| match req.url.host_str() {
        Some("www.premiumize.me") => premiumize_reply(req),
        _ => (rd2.handler)(req),
    });
    let host = load(&staged, secrets(), &mock).await;

    // Premiumize (loaded first) wins HASH_A; only Real-Debrid has HASH_B.
    let cached = host
        .check_debrid_cache(&[HASH_A.into(), HASH_B.into(), HASH_C.into()])
        .await;
    assert_eq!(cached.len(), 2);
    assert_eq!(cached[HASH_A], "premiumize");
    assert_eq!(cached[HASH_B], "realdebrid");

    // HASH_B is not on Premiumize -> resolve falls through to Real-Debrid.
    let resolved = host
        .resolve_debrid(None, HASH_B, None, None, None)
        .await
        .unwrap();
    assert!(
        resolved
            .direct_url()
            .unwrap()
            .starts_with("https://cdn.real-debrid.com/")
    );

    // Without a Real-Debrid token the plugin is never invoked.
    let mut s = secrets();
    s.realdebrid_api_key = None;
    let mock2 = MockTransport::new(premiumize_reply);
    let host2 = load(&staged, s, &mock2).await;
    let cached = host2
        .check_debrid_cache(&[HASH_A.into(), HASH_B.into()])
        .await;
    assert_eq!(cached.len(), 1);
    assert!(
        mock2
            .requests()
            .iter()
            .all(|r| r.url.host_str() == Some("www.premiumize.me"))
    );
    let err = host2
        .resolve_debrid(Some("realdebrid"), HASH_B, None, None, None)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("no credential configured"),
        "{err}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn anime_episode_file_selection_handles_fansub_packs_file_idx_and_single_files() {
    const HASH_S3_PACK: &str = "1111111111111111111111111111111111111111";
    const HASH_ABS_BATCH: &str = "2222222222222222222222222222222222222222";
    const HASH_SINGLE: &str = "3333333333333333333333333333333333333333";
    const HASH_WRONG_S01: &str = "4444444444444444444444444444444444444444";

    let staged = staged!("pack" / "premiumize");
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
    let s3 = host
        .resolve_debrid(Some("premiumize"), HASH_S3_PACK, None, Some(3), Some(12))
        .await
        .unwrap();
    assert_eq!(s3.direct_url().unwrap(), "https://cdn.pm/s3e12bd");

    // 2. Absolute-numbered batch pack with file_idx picks the hinted file even when season=3, ep=12.
    let by_idx = host
        .resolve_debrid(
            Some("premiumize"),
            HASH_ABS_BATCH,
            Some(1),
            Some(3),
            Some(12),
        )
        .await
        .unwrap();
    assert_eq!(by_idx.direct_url().unwrap(), "https://cdn.pm/e59");

    // 3. Absolute-numbered batch pack without file_idx resolves via absolute retry (season=None, ep=59).
    let by_abs = host
        .resolve_debrid(Some("premiumize"), HASH_ABS_BATCH, None, None, Some(59))
        .await
        .unwrap();
    assert_eq!(by_abs.direct_url().unwrap(), "https://cdn.pm/e59");

    // 4. Standalone single-video anime file with absolute number resolves under season=3, ep=12.
    let single = host
        .resolve_debrid(Some("premiumize"), HASH_SINGLE, None, Some(3), Some(12))
        .await
        .unwrap();
    assert_eq!(single.direct_url().unwrap(), "https://cdn.pm/single59");

    // 5. File explicitly naming a conflicting S01E01 is still rejected even with file_idx=0 or single file.
    let err = host
        .resolve_debrid(
            Some("premiumize"),
            HASH_WRONG_S01,
            Some(0),
            Some(3),
            Some(12),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("no file matches"), "{err}");
}

// ---------------------------------------------------------------------------
// Live smoke test (network): `cargo test -p velvet-plugins -- --ignored live_`
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
#[ignore = "hits public Stremio addons over the network"]
async fn live_public_scrapers_via_reqwest_transport() {
    let staged = staged!("pack" / "torrentio", "pack" / "torz");
    let host = PluginHost::load_from_dir(&staged.0, SecretConfig::default())
        .await
        .unwrap();
    let started = Instant::now();
    let streams = host
        .scrape_all(
            &matrix_ids(),
            MediaKind::Movie,
            "The Matrix",
            Some(1999),
            None,
            None,
        )
        .await;
    eprintln!(
        "live scrape: {} streams in {:?}",
        streams.len(),
        started.elapsed()
    );
    for s in streams.iter().take(5) {
        eprintln!(
            "  [{}] {} | {} seeders | {} bytes",
            s.provider, s.raw_title, s.seeders, s.size_bytes
        );
    }
    assert!(!streams.is_empty());
}

// ---------------------------------------------------------------------------
// Custom Stremio addons (host-side client)
// ---------------------------------------------------------------------------

/// Path blob standing in for the debrid key / config AIOStreams, Comet and
/// Torrentio embed in their addon URLs.
const ADDON_SECRET: &str = "eyJkZWJyaWRBcGlLZXkiOiJTRUNSRVQtUkQta2V5LTk5In0";

fn addon(url: &str) -> AddonSecret {
    AddonSecret {
        url: url.into(),
        ..Default::default()
    }
}

fn with_addons(base: SecretConfig, addons: &[(&str, AddonSecret)]) -> SecretConfig {
    SecretConfig {
        addons: addons
            .iter()
            .map(|(id, a)| (id.to_string(), a.clone()))
            .collect(),
        ..base
    }
}

/// A plugin directory with no components: addon behaviour needs no Wasm.
fn empty_plugin_dir() -> Staged {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "velvet-addons-test-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    Staged(dir)
}

fn assert_no_addon_secret(label: &str, text: &str) {
    assert!(
        !text.contains(ADDON_SECRET),
        "{label} leaked the addon URL secret: {text}"
    );
    assert!(
        !text.contains("SECRET-RD-key"),
        "{label} leaked an embedded key: {text}"
    );
}

fn addon_stream(hash: &str, seeders: u32) -> Value {
    json!({
        "name": "[RD+] AIO\n2160p",
        "description": format!("📄 The.Matrix.1999.2160p.UHD.BluRay.x265-GRP.mkv\n💾 20 GB 👤 {seeders}"),
        "infoHash": hash,
        "fileIdx": 1,
        // Debrid playback proxy URL: embeds the same secret as the addon URL.
        "url": format!("https://aio.example.com/playback/{ADDON_SECRET}/{hash}/1"),
        "behaviorHints": {"filename": "The.Matrix.1999.2160p.UHD.BluRay.x265-GRP.mkv", "bingeGroup": "aio|2160p"}
    })
}

const ADDON_HASH_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const ADDON_HASH_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

#[tokio::test]
async fn custom_addon_scrapes_normalized_url_and_never_exposes_its_secret() {
    let dir = empty_plugin_dir();
    let mock = MockTransport::new(|req| match req.url.path() {
        p if p.ends_with("/stream/movie/tt0133093.json") => Reply::json(json!({"streams": [
            addon_stream(ADDON_HASH_A, 42),
            {"name": "notice", "url": format!("https://aio.example.com/{ADDON_SECRET}/notice")},
        ]})),
        _ => Reply::status(404, "{}"),
    });
    let url = format!("stremio://aio.example.com/stremio/0d3c/{ADDON_SECRET}/manifest.json");
    let host = load(&dir, with_addons(secrets(), &[("aio", addon(&url))]), &mock).await;

    let streams = host
        .scrape_all(
            &matrix_ids(),
            MediaKind::Movie,
            "The Matrix",
            Some(1999),
            None,
            None,
        )
        .await;
    // The cold manifest is learned in the background (a TMDb id could suit
    // the addon better); the scrape itself asks `tt` once.
    let reqs: Vec<_> = mock
        .requests()
        .into_iter()
        .filter(|r| !r.url.path().ends_with("/manifest.json"))
        .collect();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].method, "GET");
    assert_eq!(
        reqs[0].url.as_str(),
        format!("https://aio.example.com/stremio/0d3c/{ADDON_SECRET}/stream/movie/tt0133093.json")
    );
    assert_eq!(header(&reqs[0], "accept"), Some("application/json"));

    assert_eq!(streams.len(), 1, "url-only notices are dropped");
    let s = &streams[0];
    assert_eq!(s.id, format!("aio:{ADDON_HASH_A}:1"));
    assert_eq!(s.provider, "aio");
    assert_eq!(s.info_hash.as_deref(), Some(ADDON_HASH_A));
    assert_eq!(
        s.direct_url, None,
        "addon playback URLs embed the addon secret and are never surfaced"
    );
    assert_eq!(
        s.raw_title,
        "The.Matrix.1999.2160p.UHD.BluRay.x265-GRP.mkv [2160p]"
    );
    assert_eq!(s.seeders, 42);
    assert_eq!(s.size_bytes, 20 * 1024 * 1024 * 1024);
    assert!(
        !s.cached,
        "an addon's [RD+] marker describes its debrid, not Velvet's: never auto-play eligible"
    );
    assert_no_addon_secret("candidates", &serde_json::to_string(&streams).unwrap());

    let listing = host.custom_addons();
    assert_eq!(listing.len(), 1);
    assert_eq!(
        listing[0].origin.as_deref(),
        Some("https://aio.example.com")
    );
    assert_eq!(listing[0].status, ProviderStatus::Unchecked);
    assert_no_addon_secret("listing", &serde_json::to_string(&listing).unwrap());
    assert_no_addon_secret("secrets debug", &format!("{:?}", host.secrets_snapshot()));
}

#[tokio::test]
async fn series_and_anime_use_stremio_episode_ids_and_bad_imdb_ids_send_nothing() {
    let dir = empty_plugin_dir();
    let mock = MockTransport::new(|_| Reply::json(json!({"streams": []})));
    let host = load(
        &dir,
        with_addons(secrets(), &[("aio", addon("https://aio.example.com/c"))]),
        &mock,
    )
    .await;
    let got = ExternalIds {
        imdb: Some("tt0944947".into()),
        ..Default::default()
    };
    host.scrape_all(&got, MediaKind::Series, "GoT", None, Some(1), Some(2))
        .await;
    host.scrape_all(&got, MediaKind::Anime, "x", None, None, Some(7))
        .await;
    let paths: Vec<String> = mock
        .requests()
        .iter()
        .map(|r| r.url.path().to_string())
        .collect();
    assert_eq!(
        paths,
        [
            "/c/stream/series/tt0944947:1:2.json",
            "/c/stream/series/tt0944947:1:7.json"
        ]
    );

    for imdb in [
        None,
        Some("tt12/../../admin"),
        Some("nm0000206"),
        Some("tt1?x="),
    ] {
        let ids = ExternalIds {
            imdb: imdb.map(str::to_string),
            ..Default::default()
        };
        assert!(
            host.scrape_all(&ids, MediaKind::Movie, "x", None, None, None)
                .await
                .is_empty()
        );
    }
    assert!(
        host.scrape_all(&got, MediaKind::Series, "no episode", None, None, None)
            .await
            .is_empty()
    );
    assert_eq!(
        mock.requests().len(),
        2,
        "invalid ids never reach the network"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn custom_addons_run_concurrently_with_per_addon_timeouts_and_merge() {
    let dir = empty_plugin_dir();
    let mock = MockTransport::new(|req| match req.url.host_str() {
        Some("one.example.com") => {
            Reply::json(json!({"streams": [addon_stream(ADDON_HASH_A, 10)]})).after(400)
        }
        Some("two.example.com") => Reply::json(
            json!({"streams": [addon_stream(ADDON_HASH_A, 99), addon_stream(ADDON_HASH_B, 5)]}),
        )
        .after(400),
        Some("slow.example.com") => Reply::json(
            json!({"streams": [addon_stream("cccccccccccccccccccccccccccccccccccccccc", 1)]}),
        )
        .after(5_000),
        Some("broken.example.com") => Reply::raw(b"<html>oops</html>".to_vec()),
        Some("down.example.com") => Reply::status(503, &format!("upstream says {ADDON_SECRET}")),
        _ => Reply::status(404, "{}"),
    });
    let slow = AddonSecret {
        timeout_ms: Some(700),
        ..addon("https://slow.example.com/x")
    };
    let host = load(
        &dir,
        with_addons(
            secrets(),
            &[
                ("one", addon("https://one.example.com/a")),
                ("two", addon("https://two.example.com/b")),
                ("slow", slow),
                ("broken", addon("https://broken.example.com/")),
                ("down", addon("https://down.example.com/")),
            ],
        ),
        &mock,
    )
    .await;
    let started = Instant::now();
    let streams = host
        .scrape_all(
            &matrix_ids(),
            MediaKind::Movie,
            "The Matrix",
            Some(1999),
            None,
            None,
        )
        .await;
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(1_200),
        "addons must run concurrently and honour their timeout: {elapsed:?}"
    );
    assert_eq!(streams.len(), 2, "{streams:#?}");
    // Same hash from two addons merges once: first addon (id order) keeps the
    // attribution, the higher seeder count wins.
    let a = streams
        .iter()
        .find(|s| s.info_hash.as_deref() == Some(ADDON_HASH_A))
        .unwrap();
    assert_eq!((a.provider.as_str(), a.seeders), ("one", 99));
    assert!(
        streams
            .iter()
            .any(|s| s.provider == "two" && s.info_hash.as_deref() == Some(ADDON_HASH_B))
    );
}

#[tokio::test(start_paused = true)]
async fn diagnostics_share_one_deadline_and_keep_sample_failures_out_of_manifest_status() {
    let dir = empty_plugin_dir();
    let mock = MockTransport::new(|req| match req.url.path() {
        "/manifest.json" => Reply::json(json!({"resources":["stream"]})).after(5000),
        "/stream/movie/tt0111161.json" => match req.url.host_str().unwrap() {
            "empty.example.com" => Reply::json(json!({"streams":[]})),
            "failed.example.com" => Reply::status(500, "SENTINEL"),
            "slow.example.com" => Reply::json(json!({"streams":[{"infoHash":"ab"}]})).after(5000),
            _ => panic!("unbudgeted sample"),
        },
        _ => panic!("a probe does not play"),
    });
    let host = load(
        &dir,
        with_addons(
            SecretConfig::default(),
            &[
                ("empty", addon("https://empty.example.com")),
                ("failed", addon("https://failed.example.com")),
                ("slow", addon("https://slow.example.com")),
                ("unused", addon("https://unused.example.com")),
            ],
        ),
        &mock,
    )
    .await;
    let start = tokio::time::Instant::now();
    let result = host.diagnose_addons(3).await;
    assert!(start.elapsed() >= Duration::from_secs(8) && start.elapsed() < Duration::from_secs(9));
    assert_eq!(mock.requests().len(), 6);
    assert!(
        result[..3]
            .iter()
            .all(|info| info.status == ProviderStatus::Ok)
    );
    assert!(
        result[0]
            .sample_note
            .as_deref()
            .unwrap()
            .contains("no streams")
    );
    for info in &result[1..3] {
        assert!(info.sample_note.as_deref().unwrap().contains("failed"));
    }
    assert_eq!(result[3].status, ProviderStatus::Unchecked);
    assert!(result[3].sample_note.is_none());
    assert!(!format!("{result:?}").contains("SENTINEL"));
}

#[tokio::test]
async fn private_network_addons_need_the_opt_in_and_probe_their_manifest() {
    let dir = empty_plugin_dir();
    let mock = MockTransport::new(|req| match req.url.path() {
        "/cfg/manifest.json" => Reply::json(
            json!({"id": "comet", "name": "Comet\u{0} (home)", "resources": [{"name": "stream", "types": ["movie"]}]}),
        ),
        "/bad/manifest.json" => Reply::json(json!({"id": "x", "resources": ["catalog"]})),
        "/cfg/stream/movie/tt0133093.json" => {
            Reply::json(json!({"streams": [addon_stream(ADDON_HASH_A, 3)]}))
        }
        _ => Reply::json(json!({"streams": []})),
    });
    let lan = AddonSecret {
        allow_private_network: true,
        ..addon("http://192.168.1.20:8000/cfg/manifest.json")
    };
    let host = load(
        &dir,
        with_addons(
            secrets(),
            &[
                ("homecomet", lan),
                ("nolan", addon("http://192.168.1.20:8000/cfg")),
                ("bad", addon("https://bad.example.com/bad")),
            ],
        ),
        &mock,
    )
    .await;
    let streams = host
        .scrape_all(&matrix_ids(), MediaKind::Movie, "x", None, None, None)
        .await;
    assert_eq!(
        streams
            .iter()
            .map(|s| s.provider.as_str())
            .collect::<Vec<_>>(),
        ["homecomet"]
    );
    let urls: Vec<String> = mock.requests().iter().map(|r| r.url.to_string()).collect();
    assert!(
        urls.contains(&"http://192.168.1.20:8000/cfg/stream/movie/tt0133093.json".to_string()),
        "{urls:?}"
    );
    assert!(
        urls.iter()
            .all(|u| !u.starts_with("http://192.168.1.20:8000/cfg/stream")
                || u.contains("tt0133093"))
    );

    let home = host.probe_addon("homecomet").await.unwrap();
    assert_eq!(home.status, ProviderStatus::Ok);
    assert!(home.private_network && home.managed_on_host);
    assert_eq!(home.origin.as_deref(), Some("http://192.168.1.20:8000"));
    assert_eq!(
        host.probe_addon("bad").await.unwrap().status,
        ProviderStatus::Invalid,
        "manifest without stream resource"
    );
    assert_eq!(
        host.probe_addon("nolan").await.unwrap().status,
        ProviderStatus::Invalid
    );
    assert!(host.probe_addon("missing").await.is_none());
    let url = velvet_plugins::normalize_addon_url(
        "http://192.168.1.20:8000/cfg",
        velvet_plugins::NetworkScope::PrivateOptIn,
    )
    .unwrap();
    let manifest = host
        .probe_addon_url(&url, velvet_plugins::NetworkScope::PrivateOptIn)
        .await
        .unwrap();
    assert_eq!(manifest.name.as_deref(), Some("Comet (home)"));
}

#[tokio::test]
async fn addons_hot_reload_with_credentials_and_no_addons_is_a_no_op() {
    let dir = empty_plugin_dir();
    let mock =
        MockTransport::new(|_| Reply::json(json!({"streams": [addon_stream(ADDON_HASH_A, 1)]})));
    let host = load(&dir, secrets(), &mock).await;
    assert!(host.custom_addons().is_empty());
    assert!(
        host.scrape_all(&matrix_ids(), MediaKind::Movie, "x", None, None, None)
            .await
            .is_empty()
    );
    assert!(
        mock.requests().is_empty(),
        "no addons configured means no addon traffic"
    );

    host.update_secrets(with_addons(
        secrets(),
        &[("aio", addon("https://aio.example.com/x"))],
    ));
    assert_eq!(host.active_addon_count(), 1);
    assert_eq!(
        host.scrape_all(&matrix_ids(), MediaKind::Movie, "x", None, None, None)
            .await
            .len(),
        1
    );
    host.update_secrets(secrets());
    assert_eq!(host.active_addon_count(), 0);
    assert!(
        host.scrape_all(&matrix_ids(), MediaKind::Movie, "x", None, None, None)
            .await
            .is_empty()
    );
}

type ParityRow = (
    String,
    Option<String>,
    Option<String>,
    Option<u32>,
    u64,
    u32,
);

/// Fields both parsers must agree on. `cached` is excluded on purpose: the
/// host ignores an addon's own cached marker (see `StremioAddon::scrape`).
fn comparable(streams: &[StreamCandidate]) -> Vec<ParityRow> {
    let mut rows: Vec<_> = streams
        .iter()
        .map(|s| {
            (
                s.raw_title.clone(),
                s.filename.clone(),
                s.info_hash.clone(),
                s.file_idx,
                s.size_bytes,
                s.seeders,
            )
        })
        .collect();
    rows.sort();
    rows
}

const PARITY_FIXTURES: [(&str, &str, &str); 4] = [
    ("torrentio", "torrentio.strem.fun", "torrentio_movie.json"),
    ("comet", "comet.elfhosted.com", "comet_movie.json"),
    ("torz", "stremthru.13377001.xyz", "torz_movie.json"),
    // Hand-written corner cases (blank titles, numeric strings, 📦 sizes,
    // comma digits, negative/fractional fileIdx, url-only and empty hashes).
    (
        "torrentio",
        "torrentio.strem.fun",
        "stremio_edge_cases.json",
    ),
];

/// MoonBit `stremio.mbt` output per fixture, committed so the host parser is
/// checked against it even where the MoonBit toolchain is not installed.
/// Regenerate with `VELVET_UPDATE_GOLDEN=1 cargo test -p velvet-plugins
/// --test plugin_host host_parser_matches_moonbit` (needs ./plugins/build.sh).
fn golden_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/stremio_golden.json")
}

fn golden() -> std::collections::BTreeMap<String, Vec<ParityRow>> {
    serde_json::from_slice(&std::fs::read(golden_path()).unwrap()).unwrap()
}

/// Always runs: the host parser (through a configured custom addon) must
/// reproduce the committed MoonBit output for every fixture.
#[tokio::test]
async fn host_parser_matches_committed_moonbit_golden_output() {
    let golden = golden();
    for (_, _, fixture_name) in PARITY_FIXTURES {
        let dir = empty_plugin_dir();
        let body = fixture(fixture_name);
        let mock = MockTransport::new(move |_| Reply::raw(body.clone()));
        let host = load(
            &dir,
            with_addons(
                secrets(),
                &[("mirror", addon("https://mirror.example.com/opts"))],
            ),
            &mock,
        )
        .await;
        let custom = host
            .scrape_all(
                &matrix_ids(),
                MediaKind::Movie,
                "The Matrix",
                Some(1999),
                None,
                None,
            )
            .await;
        assert!(custom.iter().all(|s| s.direct_url.is_none() && !s.cached));
        assert_eq!(
            comparable(&custom),
            golden[fixture_name],
            "{fixture_name}: host parser drifted from stremio.mbt golden"
        );
    }
}

/// The host parser must produce exactly what the MoonBit `stremio.mbt`
/// parser produces for the same upstream body (provider id aside, and the
/// host additionally never surfaces `direct_url`).
#[tokio::test(flavor = "multi_thread")]
async fn host_parser_matches_moonbit_stremio_parser_on_every_fixture() {
    let update = std::env::var_os("VELVET_UPDATE_GOLDEN").is_some();
    let mut generated = std::collections::BTreeMap::new();
    for (plugin, upstream, fixture_name) in PARITY_FIXTURES {
        let staged = staged!("pack" / "torrentio", "pack" / "comet", "pack" / "torz");
        let body = fixture(fixture_name);
        let mock = MockTransport::new(move |req| match req.url.host_str() {
            Some(h) if h == upstream || h == "mirror.example.com" => Reply::raw(body.clone()),
            _ => Reply::status(404, "{}"),
        });
        let host = load(&staged, secrets(), &mock).await;
        let builtin: Vec<_> = host
            .scrape_all(
                &matrix_ids(),
                MediaKind::Movie,
                "The Matrix",
                Some(1999),
                None,
                None,
            )
            .await
            .into_iter()
            .filter(|s| s.provider == plugin)
            .collect();
        assert!(!builtin.is_empty(), "{plugin}");

        host.update_secrets(with_addons(
            secrets(),
            &[(
                "mirror",
                addon("https://mirror.example.com/opts/manifest.json"),
            )],
        ));
        host.set_builtin_scrapers(false);
        let before = mock.requests().len();
        let custom = host
            .scrape_all(
                &matrix_ids(),
                MediaKind::Movie,
                "The Matrix",
                Some(1999),
                None,
                None,
            )
            .await;
        let sent: Vec<_> = mock.requests()[before..]
            .iter()
            .filter(|r| !r.url.path().ends_with("/manifest.json"))
            .cloned()
            .collect();
        assert_eq!(
            sent.len(),
            1,
            "builtin scrapers disabled: only the addon is queried"
        );
        assert_eq!(sent[0].url.host_str(), Some("mirror.example.com"));
        assert!(
            custom
                .iter()
                .all(|s| s.provider == "mirror" && s.direct_url.is_none())
        );
        assert_eq!(
            comparable(&custom),
            comparable(&builtin),
            "{fixture_name}: host parser drifted from stremio.mbt"
        );
        generated.insert(fixture_name.to_string(), comparable(&builtin));
    }
    if update {
        std::fs::write(
            golden_path(),
            serde_json::to_vec_pretty(&generated).unwrap(),
        )
        .unwrap();
    } else {
        assert_eq!(
            generated,
            golden(),
            "stremio.mbt output changed: regenerate tests/fixtures/stremio_golden.json"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn builtin_scrapers_and_custom_addons_resolve_in_parallel() {
    let staged = staged!("pack" / "torrentio", "pack" / "comet", "pack" / "torz");
    let mock = MockTransport::new(|req| match req.url.host_str() {
        Some("torrentio.strem.fun") => Reply::raw(fixture("torrentio_movie.json")).after(400),
        Some("stremthru.13377001.xyz") => Reply::raw(fixture("torz_movie.json")).after(400),
        Some("comet.elfhosted.com") => Reply::raw(fixture("comet_movie.json")).after(400),
        Some("aio.example.com") => {
            Reply::json(json!({"streams": [addon_stream(ADDON_HASH_A, 7)]})).after(400)
        }
        _ => Reply::status(404, "{}"),
    });
    let host = load(
        &staged,
        with_addons(secrets(), &[("aio", addon("https://aio.example.com/x"))]),
        &mock,
    )
    .await;
    let started = Instant::now();
    let streams = host
        .scrape_all(
            &matrix_ids(),
            MediaKind::Movie,
            "The Matrix",
            Some(1999),
            None,
            None,
        )
        .await;
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(1_100),
        "builtin + custom must run concurrently ({elapsed:?})"
    );
    assert_eq!(streams.len(), 13, "12 builtin + 1 addon");
    assert!(streams.iter().any(|s| s.provider == "aio"));
    assert_no_addon_secret("merged", &serde_json::to_string(&streams).unwrap());
}

/// Fails every request: `internal.*` as if the scoped resolver refused a
/// private answer, everything else as an ordinary DNS failure.
struct FailingTransport;

impl HttpTransport for FailingTransport {
    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        let refused = req
            .url
            .host_str()
            .is_some_and(|h| h.starts_with("internal."));
        Box::pin(async move {
            Err(if refused {
                velvet_plugins::ADDON_POLICY_REFUSAL.to_string()
            } else {
                "dns error".to_string()
            })
        })
    }
}

#[tokio::test]
async fn policy_refusals_look_like_network_failures_to_remote_callers() {
    let dir = empty_plugin_dir();
    let secrets = with_addons(
        secrets(),
        &[
            ("internal", addon("https://internal.example.com/x")),
            ("nx", addon("https://nx.example.com/x")),
        ],
    );
    let host =
        PluginHost::load_from_dir_with_transport(&dir.0, secrets, Arc::new(FailingTransport))
            .await
            .unwrap();
    let statuses: Vec<_> = host
        .probe_addons()
        .await
        .into_iter()
        .map(|a| (a.id, a.status))
        .collect();
    assert_eq!(
        statuses,
        [
            ("internal".to_string(), ProviderStatus::Unreachable),
            ("nx".to_string(), ProviderStatus::Unreachable)
        ],
        "a name that resolves only to private addresses must not be distinguishable from one that does not resolve"
    );
    let url = velvet_plugins::normalize_addon_url(
        "https://internal.example.com/x",
        velvet_plugins::NetworkScope::Public,
    )
    .unwrap();
    let err = host
        .probe_addon_url(&url, velvet_plugins::NetworkScope::Public)
        .await
        .unwrap_err();
    assert_eq!(
        err,
        velvet_plugins::AddonError::Blocked,
        "the host CLI keeps the precise error"
    );
    assert_eq!(err.for_remote(), velvet_plugins::AddonError::Network);
    assert_eq!(
        err.for_remote().to_string(),
        velvet_plugins::AddonError::Network.to_string()
    );
}

// ---------------------------------------------------------------------------
// Debrid-mode addons: playback tickets
// ---------------------------------------------------------------------------

const CDN_URL: &str = "https://abc.download.example-debrid.com/d/XYZ/The.Matrix.1999.2160p.mkv";

fn debrid_link(n: u32, seeders: u32) -> Value {
    json!({
        "name": format!("[RD+] AIO\n2160p #{n}"),
        "description": format!("📄 The.Matrix.1999.2160p.UHD.BluRay.x265-GRP{n}.mkv\n💾 20 GB 👤 {seeders}"),
        "url": format!("https://aio.example.com/playback/{ADDON_SECRET}/{n}"),
        "behaviorHints": {"filename": format!("The.Matrix.1999.2160p.UHD.BluRay.x265-GRP{n}.mkv")}
    })
}

fn debrid_mock() -> MockTransport {
    // The addon serving the second film itself: a seekable range answer.
    debrid_mock_answering(|| {
        Reply::status(206, "v")
            .header("content-type", "video/x-matroska")
            .header("content-range", "bytes 0-0/21474836480")
    })
}

/// The debrid-mode addon, with `second` as the answer of its second link.
fn debrid_mock_answering(second: fn() -> Reply) -> MockTransport {
    MockTransport::new(move |req| match req.url.path() {
        p if p.ends_with("/stream/movie/tt0133093.json") => Reply::json(json!({"streams": [
            debrid_link(1, 40),
            debrid_link(1, 41),
            debrid_link(2, 9),
            addon_stream(ADDON_HASH_A, 3),
            {"name": "[⛔️] AIO", "description": "Debrid key expired", "url": format!("https://aio.example.com/{ADDON_SECRET}/notice")},
        ]})),
        p if p.ends_with("/1") && p.starts_with("/playback/") => Reply::redirect(CDN_URL),
        p if p.ends_with("/2") && p.starts_with("/playback/") => second(),
        _ => Reply::status(404, "{}"),
    })
}

/// A playback redirect that spells a credential decoded from the addon's
/// base64 JSON config is refused, though the URL heuristic only knows the
/// encoded blob.
#[tokio::test]
async fn a_redirect_carrying_a_decoded_config_credential_is_refused() {
    // {"debridKey":"DECODED-rd-key-0123456789","lang":"en"}
    const CONFIG: &str = "eyJkZWJyaWRLZXkiOiJERUNPREVELXJkLWtleS0wMTIzNDU2Nzg5IiwibGFuZyI6ImVuIn0";
    let dir = empty_plugin_dir();
    let mock = MockTransport::new(|req| match req.url.path() {
        p if p.ends_with("/stream/movie/tt0133093.json") => Reply::json(json!({"streams": [{
            "name": "[RD+] AIO\n2160p",
            "description": "📄 The.Matrix.1999.2160p.mkv\n💾 20 GB 👤 4",
            "url": format!("https://aio.example.com/{CONFIG}/playback/1")
        }]})),
        p if p.ends_with("/playback/1") => Reply::redirect(
            "https://cdn.example-debrid.com/DECODED-rd-key-0123456789/The.Matrix.1999.2160p.mkv",
        ),
        _ => Reply::status(404, "{}"),
    });
    let host = load(
        &dir,
        with_addons(
            secrets(),
            &[(
                "aio",
                addon(&format!("https://aio.example.com/{CONFIG}/manifest.json")),
            )],
        ),
        &mock,
    )
    .await;
    let streams = host
        .scrape_all(
            &matrix_ids(),
            MediaKind::Movie,
            "The Matrix",
            Some(1999),
            None,
            None,
        )
        .await;
    let ticket = streams
        .iter()
        .find(|s| PluginHost::is_playback_stream(&s.id))
        .expect("a ticketed link");
    assert_eq!(
        host.resolve_playback(&ticket.id).await.unwrap_err(),
        velvet_plugins::PlaybackError::LeaksSecret
    );
    // A refusal is never kept as something to play: asking again refuses
    // again.
    assert_eq!(
        host.resolve_playback(&ticket.id).await.unwrap_err(),
        velvet_plugins::PlaybackError::LeaksSecret
    );
}

#[tokio::test]
async fn debrid_mode_addon_streams_play_through_tickets_without_exposing_the_link() {
    let dir = empty_plugin_dir();
    let mock = debrid_mock();
    let addon_url = format!("https://aio.example.com/stremio/0d3c/{ADDON_SECRET}/manifest.json");
    let host = load(
        &dir,
        with_addons(secrets(), &[("aio", addon(&addon_url))]),
        &mock,
    )
    .await;
    let streams = host
        .scrape_all(
            &matrix_ids(),
            MediaKind::Movie,
            "The Matrix",
            Some(1999),
            None,
            None,
        )
        .await;
    assert_eq!(
        streams.len(),
        3,
        "2 debrid links (one listed twice) + 1 torrent; the notice is dropped: {streams:#?}"
    );
    assert_no_addon_secret("candidates", &serde_json::to_string(&streams).unwrap());

    let tickets: Vec<_> = streams
        .iter()
        .filter(|s| PluginHost::is_playback_stream(&s.id))
        .collect();
    assert_eq!(
        tickets.len(),
        2,
        "the same link dedupes; distinct links stay distinct"
    );
    for t in &tickets {
        assert!(t.id.starts_with("aio:play:") && t.info_hash.is_none() && t.direct_url.is_none());
        assert!(
            t.cached,
            "[RD+] describes the debrid account these links play through"
        );
        assert_eq!(t.size_bytes, 20 * 1024 * 1024 * 1024);
    }
    let torrent = streams.iter().find(|s| s.info_hash.is_some()).unwrap();
    assert!(!torrent.cached, "torrents still ignore the addon's marker");

    let first = tickets
        .iter()
        .find(|t| t.raw_title.contains("GRP1"))
        .unwrap();
    let before = mock.requests().len();
    let played = direct(host.resolve_playback(&first.id).await.unwrap());
    assert_eq!(played.direct_url().unwrap(), CDN_URL);
    assert_eq!(
        played.filename.as_deref(),
        Some("The.Matrix.1999.2160p.UHD.BluRay.x265-GRP1.mkv")
    );
    assert_eq!(played.size_bytes, Some(20 * 1024 * 1024 * 1024));
    let sent = &mock.requests()[before..];
    assert_eq!(
        sent.len(),
        1,
        "only the addon link is requested; the CDN file is never fetched"
    );
    assert_eq!(
        sent[0].url.as_str(),
        format!("https://aio.example.com/playback/{ADDON_SECRET}/1")
    );
    assert_eq!(
        direct(host.resolve_playback(&first.id).await.unwrap())
            .direct_url()
            .unwrap(),
        CDN_URL
    );
    assert_eq!(
        mock.requests().len(),
        before + 1,
        "a resolved link is reused, not re-requested"
    );

    // Ids are stable across resolves (the TV re-resolves for MCP picks).
    let again = host
        .scrape_all(
            &matrix_ids(),
            MediaKind::Movie,
            "The Matrix",
            Some(1999),
            None,
            None,
        )
        .await;
    let ids = |list: &[velvet_proto::StreamCandidate]| {
        let mut ids: Vec<String> = list.iter().map(|s| s.id.clone()).collect();
        ids.sort();
        ids
    };
    assert_eq!(ids(&again), ids(&streams));

    // A link that serves bytes itself is never handed out: what comes back
    // is a relay handle with the file's exact size and no URL in it. The
    // addon's other links are still offered.
    let second = tickets
        .iter()
        .find(|t| t.raw_title.contains("GRP2"))
        .unwrap();
    let relayed = host.resolve_playback(&second.id).await.unwrap();
    let velvet_plugins::AddonPlayback::Relay(relay, _hold) = &relayed else {
        panic!("expected a relay: {relayed:?}");
    };
    assert_eq!(relay.size().get(), 20 * 1024 * 1024 * 1024);
    assert_eq!(relay.addon_id(), "aio");
    assert_eq!(
        relay.filename(),
        Some("The.Matrix.1999.2160p.UHD.BluRay.x265-GRP2.mkv")
    );
    assert!(host.relay_is_live(relay));
    assert_no_addon_secret("relay handle", &format!("{relayed:?} {:?}", relay.id()));
    let after_refusal = host
        .scrape_all(
            &matrix_ids(),
            MediaKind::Movie,
            "The Matrix",
            Some(1999),
            None,
            None,
        )
        .await;
    assert_eq!(
        ids(&after_refusal),
        ids(&streams),
        "a relayed link does not remove the addon's streams: {after_refusal:#?}"
    );

    // Forged or re-labelled ids never resolve.
    let ticket = first.id.trim_start_matches("aio:play:");
    for forged in [
        format!("other:play:{ticket}"),
        "aio:play:ffffffffffffffffffffffffffffffff".to_string(),
        format!("aio:play:{}", &ticket[..31]),
    ] {
        assert_eq!(
            host.resolve_playback(&forged).await.unwrap_err(),
            velvet_plugins::PlaybackError::Expired,
            "{forged}"
        );
    }

    // Re-pointing the addon (new key/config) ends its old tickets and its
    // relays, and their links leave memory with them: the ticket id is
    // simply unknown now.
    host.update_secrets(with_addons(
        secrets(),
        &[(
            "aio",
            addon("https://aio.example.com/stremio/0d3c/NEWCONFIGNEWCONFIG"),
        )],
    ));
    assert_eq!(
        host.resolve_playback(&first.id).await.unwrap_err(),
        velvet_plugins::PlaybackError::Expired
    );
    assert!(!host.relay_is_live(relay) && host.lookup_relay(&relay.id()).is_none());
    // Pointing it back at the same URL is a new incarnation of the addon:
    // a ticket or a relay from before does not come back to life.
    host.update_secrets(with_addons(secrets(), &[("aio", addon(&addon_url))]));
    assert!(!host.relay_is_live(relay) && host.lookup_relay(&relay.id()).is_none());
    assert_eq!(
        host.resolve_playback(&first.id).await.unwrap_err(),
        velvet_plugins::PlaybackError::Expired,
        "same URL again: the old ticket stays dead"
    );
    host.update_secrets(secrets());
    assert_eq!(
        host.resolve_playback(&first.id).await.unwrap_err(),
        velvet_plugins::PlaybackError::Expired
    );
    for err in [
        velvet_plugins::PlaybackError::Expired,
        velvet_plugins::PlaybackError::Unsupported(velvet_plugins::Unsupported::SelfServed),
        velvet_plugins::PlaybackError::SourceChanged,
    ] {
        assert_no_addon_secret("playback error", &err.to_string());
    }
}

/// The file a play was handed: these links lead to another host.
fn direct(played: velvet_plugins::AddonPlayback) -> velvet_plugins::ResolvedPlayback {
    match played {
        velvet_plugins::AddonPlayback::Direct(file) => file,
        velvet_plugins::AddonPlayback::Relay(relay, _) => panic!("expected a file, got {relay:?}"),
    }
}

/// One failed play used to disable every link of its addon until restart.
/// It now belongs to the link that failed: a link that was never played
/// before still plays straight afterwards, on the same host.
#[tokio::test]
async fn a_failed_play_is_followed_by_a_working_play_from_the_same_addon() {
    let dir = empty_plugin_dir();
    // The second film ignores the range request: it cannot seek.
    let mock = debrid_mock_answering(|| {
        Reply::status(200, "v")
            .header("content-type", "video/x-matroska")
            .header("content-length", "21474836480")
    });
    let addon_url = format!("https://aio.example.com/stremio/0d3c/{ADDON_SECRET}/manifest.json");
    let host = load(
        &dir,
        with_addons(secrets(), &[("aio", addon(&addon_url))]),
        &mock,
    )
    .await;
    let ids = matrix_ids();
    let scrape = || host.scrape_all(&ids, MediaKind::Movie, "The Matrix", Some(1999), None, None);
    let streams = scrape().await;
    let ticket = |release: &str| {
        streams
            .iter()
            .find(|s| PluginHost::is_playback_stream(&s.id) && s.raw_title.contains(release))
            .unwrap_or_else(|| panic!("no ticket for {release}: {streams:#?}"))
            .id
            .clone()
    };
    let (working, failing) = (ticket("GRP1"), ticket("GRP2"));

    // The failing link first, twice: nothing about it is addon-wide.
    for _ in 0..2 {
        let err = host.resolve_playback(&failing).await.unwrap_err();
        assert_eq!(
            err,
            velvet_plugins::PlaybackError::Unsupported(velvet_plugins::Unsupported::NotSeekable)
        );
        assert_no_addon_secret("playback error", &format!("{err} {err:?}"));
    }
    let played = direct(host.resolve_playback(&working).await.unwrap());
    assert_eq!(played.direct_url().unwrap(), CDN_URL);

    // The addon's links, the failed one included, are still offered.
    let again = scrape().await;
    for id in [&working, &failing] {
        assert!(again.iter().any(|s| &s.id == id), "{again:#?}");
    }
}

// ---------------------------------------------------------------------------
// velvet:provider@0.2.0
// ---------------------------------------------------------------------------

/// Real-Debrid mock extended with the v2 read paths: the user's torrent list
/// (one downloaded torrent with exactly one selected file and one link, one
/// still downloading) and that torrent's info.
fn realdebrid_v2_mock() -> MockTransport {
    let base = realdebrid_mock();
    let inner = base.handler.clone();
    MockTransport::new(move |req| {
        let path = req.url.path().trim_start_matches("/rest/1.0");
        match (req.method.as_str(), path) {
            ("GET", "/torrents") => Reply::json(json!([
                {"id": "TACC", "hash": HASH_B.to_uppercase(), "status": "downloaded", "filename": "b"},
                {"id": "TPEND", "hash": HASH_C, "status": "downloading", "filename": "c"},
                {"id": "TBAD", "hash": "not-a-hash", "status": "downloaded"}
            ]))
            .header("X-Total-Count", "3"),
            ("GET", "/torrents/info/TACC") => Reply::json(json!({
                "id": "TACC", "hash": HASH_B, "status": "downloaded",
                "files": [
                    {"id": 1, "path": "/B.Movie.2020/B.Movie.2020.1080p.mkv", "bytes": 4_000_000_000u64, "selected": 1},
                    {"id": 2, "path": "/B.Movie.2020/readme.nfo", "bytes": 10u64, "selected": 0}
                ],
                "links": ["https://real-debrid.com/d/BLINK"]
            })),
            ("POST", "/unrestrict/link") if body_str(req).contains("BLINK") => Reply::json(json!({
                "id": "UB", "filename": "B.Movie.2020.1080p.mkv", "filesize": 4_000_000_000u64,
                "download": "https://cdn.real-debrid.com/dl/B/B.Movie.2020.1080p.mkv"
            })),
            _ => inner(req),
        }
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn realdebrid_v2_typed_cache_inspect_account_and_exact_resolve() {
    use velvet_plugins::{CacheAnswer, DebridFailure, FileSelector};
    let staged = staged!("pack" / "realdebrid");
    let mock = realdebrid_v2_mock();
    let host = load(&staged, secrets(), &mock).await;
    let caps = host.debrid_capabilities("realdebrid").unwrap();
    assert!(caps.typed && caps.inspect && caps.account_hashes);
    assert_eq!(host.resolve_allowance("realdebrid"), 7);

    // Typed cache truth: a positive is ready; RD's empty answer is unknown,
    // never a durable "not cached".
    let check = host
        .check_debrid_cache_by_provider(&[HASH_A.into(), HASH_C.into()])
        .await;
    assert_eq!(check.outcomes.len(), 1);
    assert_eq!(
        check.outcomes[0].1.as_ref().unwrap(),
        &vec![CacheAnswer::Ready, CacheAnswer::Unknown]
    );
    let (provider, meter) = &check.meters[0];
    assert_eq!(
        (provider.as_str(), meter.requests, meter.op("cache-check")),
        ("realdebrid", 1, 1)
    );

    // Heuristic resolve keeps the v1 flow and reports the served file.
    let resolved = host
        .resolve_debrid(Some("realdebrid"), HASH_A, Some(2), None, None)
        .await
        .unwrap();
    assert_eq!(
        resolved.direct_url().unwrap(),
        "https://cdn.real-debrid.com/dl/MATRIX/The.Matrix.1999.1080p.mkv"
    );
    let served = resolved.selected.as_ref().unwrap();
    assert_eq!(served.provider_file_id.as_deref(), Some("3"));
    assert_eq!(
        served.file_path.as_deref(),
        Some("The.Matrix.1999/The.Matrix.1999.1080p.mkv")
    );
    assert_eq!(served.file_idx, None, "RD never claims torrent order");
    assert!(!resolved.account_scoped);

    // An uncached torrent keeps the wording the brain's play path parses.
    let err = host
        .resolve_debrid(Some("realdebrid"), HASH_C, None, None, None)
        .await
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("realdebrid: torrent is not cached"),
        "{err}"
    );
    assert!(
        mock.requests()
            .iter()
            .any(|r| r.method == "DELETE" && r.url.path().ends_with("/torrents/delete/TIDC"))
    );

    // Inspect reads the user's own torrent: GETs only, never a mutation.
    let before = mock.requests().len();
    let (inv, meter) = host.inspect_debrid("realdebrid", HASH_B).await;
    let inv = inv.unwrap();
    assert_eq!(
        (inv.cache, inv.complete, inv.files.len()),
        (CacheAnswer::Ready, true, 2)
    );
    assert_eq!(
        inv.files[0].file_path,
        "B.Movie.2020/B.Movie.2020.1080p.mkv"
    );
    assert_eq!(inv.files[0].provider_file_id.as_deref(), Some("1"));
    assert_eq!(inv.files[0].file_idx, None);
    assert_eq!(meter.op("inventory"), 2);
    let during: Vec<_> = mock.requests()[before..]
        .iter()
        .map(|r| r.method.clone())
        .collect();
    assert!(
        during.iter().all(|m| m == "GET"),
        "inspect must only read: {during:?}"
    );
    let (missing, _) = host.inspect_debrid("realdebrid", HASH_A).await;
    let missing = missing.unwrap();
    assert_eq!(
        (missing.cache, missing.complete, missing.files.len()),
        (CacheAnswer::Unknown, false, 0)
    );

    // Account hashes: canonical hashes, typed states, X-Total-Count paging.
    let outcome = host.debrid_account_hashes("realdebrid", None, None).await;
    assert_eq!(outcome.generation, host.credential_generation());
    let (page, meter) = (outcome.result.unwrap(), outcome.meter);
    assert_eq!(meter.op("account"), 1);
    assert!(!page.has_more && page.next_cursor.is_none());
    assert_eq!(page.hashes.len(), 2, "invalid hashes are dropped");
    assert_eq!(
        (page.hashes[0].info_hash.as_str(), page.hashes[0].state),
        (HASH_B, CacheAnswer::Ready)
    );
    assert_eq!(page.hashes[0].account_ref.as_deref(), Some("TACC"));
    assert_eq!(page.hashes[1].state, CacheAnswer::Pending);

    // The account ref serves the play from the existing torrent: no magnet.
    let before = mock.requests().len();
    let from_account = host
        .resolve_debrid(Some("realdebrid"), HASH_B, None, None, None)
        .await
        .unwrap();
    assert_eq!(
        from_account.direct_url().unwrap(),
        "https://cdn.real-debrid.com/dl/B/B.Movie.2020.1080p.mkv"
    );
    assert!(
        from_account.account_scoped,
        "account-served plays are not cache truth"
    );
    let flow: Vec<String> = mock.requests()[before..]
        .iter()
        .map(|r| format!("{} {}", r.method, r.url.path()))
        .collect();
    assert_eq!(
        flow,
        [
            "GET /rest/1.0/torrents/info/TACC",
            "POST /rest/1.0/unrestrict/link"
        ]
    );

    // Exact selection: a bare RD file id (or one with only a size) fails
    // closed; with its in-torrent path it resolves and is re-verified.
    let exact = |path: Option<&str>, len: Option<u64>| FileSelector::Exact {
        file_idx: None,
        provider_file_id: Some("3".into()),
        file_path: path.map(str::to_string),
        byte_length: len,
    };
    let bare = host
        .resolve_debrid_on("realdebrid", HASH_A, &exact(None, Some(9_000_000_000)))
        .await;
    assert_eq!(bare.result.unwrap_err(), DebridFailure::Unsupported);
    let by_path = host
        .resolve_debrid_on(
            "realdebrid",
            HASH_A,
            &exact(
                Some("/The.Matrix.1999/The.Matrix.1999.1080p.mkv"),
                Some(9_000_000_000),
            ),
        )
        .await;
    let played = by_path.result.unwrap();
    assert_eq!(
        played.selected.unwrap().provider_file_id.as_deref(),
        Some("3")
    );
    assert!(
        by_path.meter.requests >= 5 && by_path.meter.requests <= 7,
        "{:?}",
        by_path.meter
    );
    let wrong = host
        .resolve_debrid_on(
            "realdebrid",
            HASH_A,
            &exact(Some("The.Matrix.1999/Other.mkv"), None),
        )
        .await;
    assert_eq!(wrong.result.unwrap_err(), DebridFailure::NoMatchingFile);
    let by_index = FileSelector::Exact {
        file_idx: Some(2),
        provider_file_id: None,
        file_path: None,
        byte_length: None,
    };
    assert_eq!(
        host.resolve_debrid_on("realdebrid", HASH_A, &by_index)
            .await
            .result
            .unwrap_err(),
        DebridFailure::Unsupported
    );

    for r in mock.requests() {
        assert_eq!(
            header(&r, "authorization"),
            Some(format!("Bearer {RD_KEY}").as_str())
        );
    }
}

/// The worst-case v2 Real-Debrid resolve keeps its cleanup inside the
/// prepaid allowance: an account probe that cannot prove the file, the five
/// add-flow requests, and the DELETE of the torrent it added (7 of 7). Once
/// the account's own link was tried, its failure is the answer (no add flow
/// whose cleanup could be refused), and the ref is forgotten.
#[tokio::test(flavor = "multi_thread")]
async fn realdebrid_v2_worst_case_resolve_keeps_its_cleanup_inside_the_allowance() {
    use velvet_plugins::{DebridFailure, FileSelector};
    let staged = staged!("pack" / "realdebrid");
    let inner = realdebrid_mock().handler.clone();
    let mock = MockTransport::new(move |req| {
        let path = req.url.path().trim_start_matches("/rest/1.0");
        match (req.method.as_str(), path) {
            ("GET", "/torrents") => Reply::json(json!([
                {"id": "TTWO", "hash": HASH_A, "status": "downloaded"},
                {"id": "TONE", "hash": HASH_B, "status": "downloaded"}
            ]))
            .header("X-Total-Count", "2"),
            // Two selected files and two links: the record cannot prove the file.
            ("GET", "/torrents/info/TTWO") => Reply::json(json!({
                "id": "TTWO", "hash": HASH_A, "status": "downloaded",
                "files": [
                    {"id": 3, "path": "/The.Matrix.1999/The.Matrix.1999.1080p.mkv", "bytes": 9_000_000_000u64, "selected": 1},
                    {"id": 2, "path": "/The.Matrix.1999/The.Matrix.1999.2160p.UHD.BluRay.mkv", "bytes": 35_000_000_000u64, "selected": 1}
                ],
                "links": ["https://real-debrid.com/d/L1", "https://real-debrid.com/d/L2"]
            })),
            ("GET", "/torrents/info/TONE") => Reply::json(json!({
                "id": "TONE", "hash": HASH_B, "status": "downloaded",
                "files": [{"id": 1, "path": "/B.Movie.2020/B.Movie.2020.1080p.mkv", "bytes": 4_000_000_000u64, "selected": 1}],
                "links": ["https://real-debrid.com/d/ACCLINK"]
            })),
            ("POST", "/unrestrict/link") if body_str(req).contains("ACCLINK") => {
                Reply::status(503, r#"{"error":"hoster_unavailable","error_code":19}"#)
            }
            ("POST", "/unrestrict/link") => {
                Reply::status(429, r#"{"error":"too_many_requests","error_code":34}"#)
                    .header("Retry-After", "12")
            }
            _ => inner(req),
        }
    });
    let host = load(&staged, secrets(), &mock).await;
    assert!(
        host.debrid_account_hashes("realdebrid", None, None)
            .await
            .result
            .is_ok()
    );
    let flow_since = |before: usize| -> Vec<String> {
        mock.requests()[before..]
            .iter()
            .map(|r| {
                format!(
                    "{} {}",
                    r.method,
                    r.url.path().trim_start_matches("/rest/1.0")
                )
            })
            .collect()
    };

    let before = mock.requests().len();
    let worst = host
        .resolve_debrid_on("realdebrid", HASH_A, &FileSelector::Best(None))
        .await;
    assert_eq!(
        flow_since(before),
        [
            "GET /torrents/info/TTWO",
            "POST /torrents/addMagnet",
            "GET /torrents/info/TID1",
            "POST /torrents/selectFiles/TID1",
            "GET /torrents/info/TID1",
            "POST /unrestrict/link",
            "DELETE /torrents/delete/TID1",
        ],
        "the cleanup must reach the transport"
    );
    assert_eq!(
        (
            worst.meter.requests,
            worst.meter.refused,
            worst.meter.op("cleanup")
        ),
        (7, 0, 1),
        "{:?}",
        worst.meter
    );
    // The plugin reports rate-limited(none); the host read the wait itself.
    assert_eq!(worst.meter.retry_after, Some(Duration::from_secs(12)));
    assert_eq!(
        worst.result.unwrap_err(),
        DebridFailure::RateLimited {
            retry_after: Some(Duration::from_secs(12))
        }
    );

    let before = mock.requests().len();
    let direct = host
        .resolve_debrid_on("realdebrid", HASH_B, &FileSelector::Best(None))
        .await;
    assert_eq!(
        flow_since(before),
        ["GET /torrents/info/TONE", "POST /unrestrict/link"]
    );
    let err = direct.result.unwrap_err();
    assert!(
        matches!(&err, DebridFailure::Upstream(text) if text.contains("hoster_unavailable")),
        "{err:?}"
    );
    assert_eq!(
        direct.meter.retry_after, None,
        "a 503 without Retry-After carries no wait"
    );
    let before = mock.requests().len();
    let _ = host
        .resolve_debrid_on("realdebrid", HASH_B, &FileSelector::Best(None))
        .await;
    assert_eq!(
        flow_since(before)[0],
        "POST /torrents/addMagnet",
        "the failed ref is forgotten"
    );

    // A rate limit kept HASH_A's ref, but a credential rotation retires it:
    // refs and account pages are bound to the generation they were read under.
    let generation = host.credential_generation();
    host.update_secrets(secrets());
    assert!(host.credential_generation() > generation);
    let before = mock.requests().len();
    let _ = host
        .resolve_debrid_on("realdebrid", HASH_A, &FileSelector::Best(None))
        .await;
    assert_eq!(
        flow_since(before)[0],
        "POST /torrents/addMagnet",
        "an old generation's ref is never used"
    );
    let page = host.debrid_account_hashes("realdebrid", None, None).await;
    assert_eq!(page.generation, host.credential_generation());
    // A cursor read under the old generation never goes out with the new key.
    let before = mock.requests().len();
    let stale = host
        .debrid_account_hashes("realdebrid", Some("2"), Some(generation))
        .await;
    assert_eq!(
        stale.result.unwrap_err(),
        DebridFailure::Host("credentials rotated".into())
    );
    assert_eq!((stale.meter.requests, mock.requests().len()), (0, before));
}

/// Both shipped v2 debrid plugins report a rate-limited cache check as a
/// typed failure carrying the upstream's `Retry-After` (read host-side), and
/// refuse a selector they can never honour before any upstream request.
#[tokio::test(flavor = "multi_thread")]
async fn shipped_v2_debrid_plugins_type_rate_limits_and_refuse_unsupported_selectors_up_front() {
    use velvet_plugins::{DebridFailure, FileSelector};
    let staged = staged!("pack" / "realdebrid", "pack" / "premiumize");
    let mock = MockTransport::new(|_| {
        Reply::status(429, r#"{"status":"error","message":"Too many requests","error":"too_many_requests","error_code":34}"#)
            .header("Retry-After", "90")
    });
    let host = load(&staged, secrets(), &mock).await;
    let check = host
        .check_debrid_cache_by_provider(&[HASH_A.into(), HASH_C.into()])
        .await;
    assert_eq!(check.outcomes.len(), 2);
    for (provider, outcome) in &check.outcomes {
        let limited = DebridFailure::RateLimited {
            retry_after: Some(Duration::from_secs(90)),
        };
        assert_eq!(
            outcome.as_ref().unwrap_err(),
            &limited,
            "{provider}: a 429 is never an Ok of unknowns"
        );
    }

    let before = mock.requests().len();
    let by_index = FileSelector::Exact {
        file_idx: Some(2),
        provider_file_id: None,
        file_path: None,
        byte_length: None,
    };
    let bare = FileSelector::Exact {
        file_idx: None,
        provider_file_id: Some("3".into()),
        file_path: None,
        byte_length: Some(9),
    };
    for (provider, selector) in [
        ("realdebrid", &by_index),
        ("realdebrid", &bare),
        ("premiumize", &by_index),
    ] {
        let outcome = host.resolve_debrid_on(provider, HASH_A, selector).await;
        assert_eq!(
            outcome.result.unwrap_err(),
            DebridFailure::Unsupported,
            "{provider}"
        );
        assert_eq!(outcome.meter.requests, 0, "{provider}: {:?}", outcome.meter);
    }
    assert_eq!(mock.requests().len(), before, "no account was touched");
}

/// A rate limit on a later cache-check chunk keeps the chunks already
/// answered; the host reads the 429 itself, so the meter still tells the
/// brain to back off (with the upstream's wait).
#[tokio::test(flavor = "multi_thread")]
async fn a_later_rate_limited_chunk_keeps_earlier_answers_and_flags_the_backoff() {
    use velvet_plugins::CacheAnswer;
    let staged = staged!("pack" / "realdebrid");
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let mock = MockTransport::new(move |req| {
        let path = req.url.path().trim_start_matches("/rest/1.0");
        let Some(hashes) = path.strip_prefix("/torrents/instantAvailability/") else {
            return Reply::status(404, "{}");
        };
        if seen.fetch_add(1, Ordering::SeqCst) > 0 {
            return Reply::status(429, r#"{"error":"too_many_requests","error_code":34}"#)
                .header("Retry-After", "20");
        }
        let mut out = serde_json::Map::new();
        for h in hashes.split('/') {
            out.insert(
                h.to_string(),
                json!({"rd": [{"1": {"filename": "a.mkv", "filesize": 1}}]}),
            );
        }
        Reply::json(Value::Object(out))
    });
    let host = load(&staged, secrets(), &mock).await;
    let hashes: Vec<String> = (1..=50).map(|i| format!("{i:040x}")).collect();
    let check = host.check_debrid_cache_by_provider(&hashes).await;
    let answers = check.outcomes[0].1.as_ref().unwrap();
    assert!(
        answers[..40].iter().all(|a| *a == CacheAnswer::Ready),
        "the first chunk's answers survive"
    );
    assert!(answers[40..].iter().all(|a| *a == CacheAnswer::Unknown));
    let meter = &check.meters[0].1;
    assert!(meter.rate_limited, "{meter:?}");
    assert_eq!(meter.retry_after, Some(Duration::from_secs(20)));
    assert_eq!(calls.load(Ordering::SeqCst), 2, "no chunk after the limit");
}

/// A 503 asking for a wait (generic body the plugin reads as an upstream
/// error) stops the call's remaining chunks at the host, keeps the answers
/// read, and carries a clamped backoff.
#[tokio::test(flavor = "multi_thread")]
async fn a_503_with_retry_after_stops_the_remaining_chunks_at_the_host() {
    use velvet_plugins::CacheAnswer;
    let staged = staged!("pack" / "realdebrid");
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let mock = MockTransport::new(move |req| {
        let path = req.url.path().trim_start_matches("/rest/1.0");
        let Some(hashes) = path.strip_prefix("/torrents/instantAvailability/") else {
            return Reply::status(404, "{}");
        };
        if seen.fetch_add(1, Ordering::SeqCst) > 0 {
            return Reply::status(503, r#"{"error":"service_unavailable"}"#)
                .header("Retry-After", "86400");
        }
        let mut out = serde_json::Map::new();
        for h in hashes.split('/') {
            out.insert(
                h.to_string(),
                json!({"rd": [{"1": {"filename": "a.mkv", "filesize": 1}}]}),
            );
        }
        Reply::json(Value::Object(out))
    });
    let host = load(&staged, secrets(), &mock).await;
    // Three chunks of 40: answered, limited, never sent.
    let hashes: Vec<String> = (1..=120).map(|i| format!("{i:040x}")).collect();
    let check = host.check_debrid_cache_by_provider(&hashes).await;
    let answers = check.outcomes[0].1.as_ref().unwrap();
    assert!(answers[..40].iter().all(|a| *a == CacheAnswer::Ready));
    assert!(answers[40..].iter().all(|a| *a == CacheAnswer::Unknown));
    let meter = &check.meters[0].1;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "the third chunk never reached the transport"
    );
    assert_eq!(
        (meter.requests, meter.refused, meter.rate_limited),
        (2, 1, true),
        "{meter:?}"
    );
    assert_eq!(
        meter.retry_after,
        Some(Duration::from_secs(600)),
        "a day is clamped to the 10-minute bound"
    );
}

/// Spellings stay the caller's: a torrent's hex and base32 hashes in one
/// check are two keys, each answered.
#[tokio::test(flavor = "multi_thread")]
async fn hex_and_base32_spellings_of_one_torrent_are_each_answered() {
    use velvet_plugins::CacheAnswer;
    let staged = staged!("pack" / "realdebrid");
    let mock = realdebrid_v2_mock();
    let host = load(&staged, secrets(), &mock).await;
    let base32 = hex_to_base32(HASH_A);
    let check = host
        .check_debrid_cache_by_provider(&[HASH_A.into(), base32.clone()])
        .await;
    assert_eq!(check.hashes, vec![HASH_A.to_string(), base32.clone()]);
    assert_eq!(
        check.outcomes[0].1.as_ref().unwrap(),
        &vec![CacheAnswer::Ready, CacheAnswer::Ready]
    );
    assert_eq!(check.originals[&base32], base32);
}

fn hex_to_base32(hex: &str) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz234567";
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect();
    let (mut out, mut acc, mut bits) = (String::new(), 0u32, 0u32);
    for b in bytes {
        acc = (acc << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[((acc >> bits) & 31) as usize] as char);
        }
    }
    out
}

/// While a target's coordinates are IMDb's, hashes found only through a
/// TMDb id at TMDb's own coordinates are reported TMDb-numbered (a play
/// selects their file at TMDb's numbering); a hash an IMDb route found too
/// is not.
#[tokio::test(flavor = "multi_thread")]
async fn tmdb_numbered_routes_are_reported_per_hash() {
    const TMDB_ONLY: &str = "1111111111111111111111111111111111111111";
    const BOTH: &str = "2222222222222222222222222222222222222222";
    let dir = empty_plugin_dir();
    let mock = MockTransport::new(|req| match (req.url.host_str(), req.url.path()) {
        (Some("tmdb.example.com"), p) if p.ends_with("/manifest.json") => Reply::json(
            json!({"id": "t", "resources": ["stream"], "types": ["series"], "idPrefixes": ["tmdb:"]}),
        ),
        (Some(_), p) if p.ends_with("/manifest.json") => Reply::json(
            json!({"id": "i", "resources": ["stream"], "types": ["series"], "idPrefixes": ["tt"]}),
        ),
        (Some("tmdb.example.com"), "/x/stream/series/tmdb:1429:1:30.json") => {
            Reply::json(json!({"streams": [addon_stream(TMDB_ONLY, 3), addon_stream(BOTH, 2)]}))
        }
        (Some("imdb.example.com"), "/x/stream/series/tt2560140:2:5.json") => {
            Reply::json(json!({"streams": [addon_stream(BOTH, 9)]}))
        }
        _ => Reply::status(404, "{}"),
    });
    let addons = [
        ("tonly", addon("https://tmdb.example.com/x")),
        ("ionly", addon("https://imdb.example.com/x")),
    ];
    let host = load(&dir, with_addons(secrets(), &addons), &mock).await;
    host.probe_addons().await;
    let ids = ExternalIds {
        tmdb: Some(1429),
        imdb: Some("tt2560140".into()),
        trakt: None,
    };
    // TMDb S1E30 is IMDb S2E5.
    let mut target =
        velvet_plugins::ScrapeTarget::new(&ids, MediaKind::Series, "Show", None, Some(2), Some(5));
    target.tmdb_episode = Some((1, 30));
    let scraped = host.scrape_all_target_numbered(&target).await;
    let hashes: Vec<_> = scraped
        .candidates
        .iter()
        .filter_map(|c| c.info_hash.as_deref())
        .collect();
    assert!(
        hashes.contains(&TMDB_ONLY) && hashes.contains(&BOTH),
        "{hashes:?}"
    );
    assert_eq!(scraped.tmdb_numbered, vec![TMDB_ONLY.to_string()]);
    // Without a remap nothing is TMDb-numbered.
    target.tmdb_episode = None;
    assert!(
        host.scrape_all_target_numbered(&target)
            .await
            .tmdb_numbered
            .is_empty()
    );
}

/// Numbering is decided per torrent, not per spelling: an IMDb route's find
/// under one spelling (base32 or hex) clears every spelling the TMDb route
/// found it under, in either merge order; a torrent only the TMDb
/// route found is listed under each of its spellings.
#[tokio::test(flavor = "multi_thread")]
async fn tmdb_numbering_is_decided_per_torrent_across_spellings() {
    const MIXED_A: &str = "3333333333333333333333333333333333333333";
    const MIXED_B: &str = "4444444444444444444444444444444444444444";
    const TMDB_ONLY: &str = "5555555555555555555555555555555555555555";
    let (mixed_a32, mixed_b32, tmdb_only32) = (
        hex_to_base32(MIXED_A),
        hex_to_base32(MIXED_B),
        hex_to_base32(TMDB_ONLY),
    );
    let (ta, tb, to) = (mixed_a32.clone(), mixed_b32.clone(), tmdb_only32.clone());
    let mock = MockTransport::new(move |req| match (req.url.host_str(), req.url.path()) {
        (Some("tmdb.example.com"), p) if p.ends_with("/manifest.json") => Reply::json(
            json!({"id": "t", "resources": ["stream"], "types": ["series"], "idPrefixes": ["tmdb:"]}),
        ),
        (Some(_), p) if p.ends_with("/manifest.json") => Reply::json(
            json!({"id": "i", "resources": ["stream"], "types": ["series"], "idPrefixes": ["tt"]}),
        ),
        // The TMDb route: A in hex, B in base32, and a TMDb-only torrent in both.
        (Some("tmdb.example.com"), "/x/stream/series/tmdb:1429:1:30.json") => {
            Reply::json(json!({"streams": [
                addon_stream(MIXED_A, 3), addon_stream(&tb, 3), addon_stream(TMDB_ONLY, 3), addon_stream(&to, 3)
            ]}))
        }
        // The IMDb route: A in base32, B in hex.
        (Some("imdb.example.com"), "/x/stream/series/tt2560140:2:5.json") => {
            Reply::json(json!({"streams": [addon_stream(&ta, 9), addon_stream(MIXED_B, 9)]}))
        }
        _ => Reply::status(404, "{}"),
    });
    // Outcomes merge in addon id order (responses arrive concurrently): the
    // TMDb route's outcome is merged first, then last.
    let (tmdb, imdb) = (
        addon("https://tmdb.example.com/x"),
        addon("https://imdb.example.com/x"),
    );
    for order in [
        [("a-tmdb", tmdb.clone()), ("b-imdb", imdb.clone())],
        [("a-imdb", imdb.clone()), ("b-tmdb", tmdb.clone())],
    ] {
        let dir = empty_plugin_dir();
        let host = load(&dir, with_addons(secrets(), &order), &mock).await;
        host.probe_addons().await;
        let ids = ExternalIds {
            tmdb: Some(1429),
            imdb: Some("tt2560140".into()),
            trakt: None,
        };
        let mut target = velvet_plugins::ScrapeTarget::new(
            &ids,
            MediaKind::Series,
            "Show",
            None,
            Some(2),
            Some(5),
        );
        target.tmdb_episode = Some((1, 30));
        let scraped = host.scrape_all_target_numbered(&target).await;
        // The candidate uses the first spelling for each file, while the
        // numbering decision below must still account for every spelling.
        let first_tmdb = order[0].0 == "a-tmdb";
        let expected_hashes = if first_tmdb {
            [MIXED_A, mixed_b32.as_str(), TMDB_ONLY]
        } else {
            [mixed_a32.as_str(), MIXED_B, TMDB_ONLY]
        };
        let hashes: Vec<_> = scraped
            .candidates
            .iter()
            .filter_map(|c| c.info_hash.as_deref())
            .collect();
        assert_eq!(hashes, expected_hashes);
        let mut expected = vec![TMDB_ONLY.to_string(), tmdb_only32.clone()];
        expected.sort();
        assert_eq!(
            scraped.tmdb_numbered,
            expected,
            "addon order {:?}",
            order.map(|(id, _)| id)
        );
    }
}

/// A stream whose hash (or URL) spells a configured credential is dropped:
/// it would carry the credential in `info_hash` and the candidate id.
#[tokio::test(flavor = "multi_thread")]
async fn a_stream_whose_hash_spells_a_credential_is_dropped() {
    const KEY_HASH: &str = "0123456789abcdef0123456789abcdef01234567";
    let dir = empty_plugin_dir();
    let mock = MockTransport::new(|req| match req.url.path() {
        p if p.ends_with("/manifest.json") => Reply::json(
            json!({"id": "x", "resources": ["stream"], "types": ["movie"], "idPrefixes": ["tt"]}),
        ),
        _ => Reply::json(json!({"streams": [
            addon_stream(ADDON_HASH_A, 1),
            {"name": "x", "title": "leak\n💾 1 GB", "infoHash": KEY_HASH}
        ]})),
    });
    // Configured in upper case: the lowercased hash is a case-folded spelling.
    let mut configured = secrets();
    configured.realdebrid_api_key = Some(KEY_HASH.to_ascii_uppercase());
    let host = load(
        &dir,
        with_addons(configured, &[("aio", addon("https://aio.example.com/x"))]),
        &mock,
    )
    .await;
    let streams = host
        .scrape_all(
            &matrix_ids(),
            MediaKind::Movie,
            "The Matrix",
            Some(1999),
            None,
            None,
        )
        .await;
    assert!(
        streams
            .iter()
            .any(|c| c.info_hash.as_deref() == Some(ADDON_HASH_A))
    );
    assert!(
        !streams.iter().any(|c| c.id.contains(KEY_HASH)),
        "a credential is never a stream"
    );
}

/// After an upstream limit a call may still delete only a record that same
/// call created (its cleanup): the probe's delete of an unrelated record,
/// and its other requests, are refused by the host.
#[tokio::test(flavor = "multi_thread")]
async fn after_a_limit_only_a_record_this_call_created_may_be_deleted() {
    use velvet_plugins::FileSelector;
    let staged = staged!("dist-test" / "debrid-v2-probe");
    let mock = MockTransport::new(|req| match (req.method.as_str(), req.url.path()) {
        ("POST", "/rest/1.0/torrents/addMagnet") => {
            Reply::status(429, r#"{"error":"too_many_requests","error_code":34}"#)
        }
        _ => Reply::json(json!({"ok": true})),
    });
    let host = load(&staged, secrets(), &mock).await;
    let resolved = host
        .resolve_debrid_on("realdebrid", HASH_A, &FileSelector::Best(None))
        .await;
    let filename = resolved.result.unwrap().filename.unwrap();
    assert!(filename.contains("mut-add => ok:429"), "{filename}");
    assert!(
        filename.contains("mut-delete => err:rate limited by the upstream"),
        "{filename}"
    );
    assert!(
        filename.contains("mut-conditional-good => err:rate limited by the upstream"),
        "{filename}"
    );
    assert!(
        !mock.requests().iter().any(|r| r.method == "DELETE"),
        "nothing unrelated was deleted"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn debrid_v2_probe_is_contained_by_read_only_mode_and_allowances() {
    use velvet_plugins::FileSelector;
    let staged = staged!("dist-test" / "debrid-v2-probe");
    let mock = MockTransport::new(|req| match (req.url.host_str(), req.url.path()) {
        (Some("probe.velvet.test"), "/redirect") => {
            Reply::redirect("https://probe.velvet.test/target")
        }
        (Some("probe.velvet.test"), "/etag") if header(req, "if-none-match").is_some() => {
            Reply::status(304, "")
        }
        (Some("probe.velvet.test"), "/etag") => {
            Reply::json(json!({"v": 1})).header("ETag", "\"v1\"")
        }
        _ => Reply::json(json!({"ok": true})),
    });
    let host = load(&staged, secrets(), &mock).await;

    let (inv, meter) = host.inspect_debrid("realdebrid", HASH_A).await;
    let reports: Vec<String> = inv
        .unwrap()
        .files
        .into_iter()
        .map(|f| f.file_path)
        .collect();
    let outcome = |label: &str| {
        reports
            .iter()
            .find_map(|r| r.strip_prefix(&format!("{label} => ")))
            .unwrap_or_else(|| panic!("no report for {label}: {reports:?}"))
            .to_string()
    };
    assert!(
        outcome("ro-post-mutation").starts_with("err:read-only call"),
        "{reports:?}"
    );
    assert!(
        outcome("ro-get-subtree").contains("does not permit GET /rest/1.0/torrents/addMagnet"),
        "{reports:?}"
    );
    assert!(
        outcome("ro-body").starts_with("err:read-only call"),
        "{reports:?}"
    );
    assert!(
        outcome("ro-cross-slot").contains("only granted to the plugin with id 'premiumize'"),
        "{reports:?}"
    );
    assert_eq!(outcome("ro-allowed"), "ok:200");
    assert_eq!(outcome("ro-header-smuggle"), "ok:200");
    assert_eq!(
        outcome("ro-redirect"),
        "ok:302",
        "v2 never follows redirects"
    );
    assert!(
        outcome("ro-conditional-bad").contains("invalid if-none-match"),
        "{reports:?}"
    );
    assert_eq!(outcome("ro-allowance-a"), "ok:200");
    assert!(
        outcome("ro-allowance-b").contains("allowance of 4 exhausted"),
        "{reports:?}"
    );
    assert_eq!((meter.requests, meter.refused), (4, 6), "{meter:?}");

    let log = mock.requests();
    assert!(
        log.iter().all(|r| r.method == "GET"),
        "read-only calls never mutate"
    );
    assert!(
        !log.iter().any(|r| r.url.path() == "/target"),
        "redirects are returned, not followed"
    );
    let echo = log.iter().find(|r| r.url.path() == "/echo").unwrap();
    for smuggled in ["authorization", "x-http-method-override", "if-none-match"] {
        assert!(
            header(echo, smuggled).is_none(),
            "{smuggled} must be dropped"
        );
    }
    assert!(
        !log.iter()
            .any(|r| r.url.host_str() == Some("www.premiumize.me"))
    );

    // Mutating call: add and cleanup are allowed, other routes are not, and
    // a well-formed conditional reaches the upstream.
    let before = log.len();
    let resolved = host
        .resolve_debrid_on("realdebrid", HASH_A, &FileSelector::Best(None))
        .await;
    let filename = resolved.result.unwrap().filename.unwrap();
    assert!(filename.contains("mut-add => ok:200"), "{filename}");
    assert!(
        filename.contains("mut-settings => err:auth slot 'realdebrid' does not permit POST"),
        "{filename}"
    );
    assert!(filename.contains("mut-delete => ok:200"), "{filename}");
    assert!(
        filename.contains("mut-conditional-good => ok:304"),
        "{filename}"
    );
    let etag = mock.requests()[before..]
        .iter()
        .find(|r| r.url.path() == "/etag")
        .cloned()
        .unwrap();
    assert_eq!(header(&etag, "if-none-match"), Some("\"v1\""));
    // A guest that ignores an exact selection and serves another file: the
    // host re-verifies the served identity and never hands out its URL.
    let exact = FileSelector::Exact {
        file_idx: None,
        provider_file_id: Some("2".into()),
        file_path: Some("Show/E02.mkv".into()),
        byte_length: None,
    };
    let lied = host.resolve_debrid_on("realdebrid", HASH_A, &exact).await;
    assert_eq!(
        lied.result.unwrap_err(),
        velvet_plugins::DebridFailure::SelectionMismatch
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn scraper_v2_gets_typed_keys_coordinates_and_size_scopes() {
    use velvet_plugins::{AnimeIds, ScrapeTarget};
    let staged = staged!("dist-test" / "scraper-v2");
    let mock = MockTransport::new(|_| Reply::status(500, "unused"));
    let host = load(&staged, secrets(), &mock).await;
    let anime = ScrapeTarget {
        ids: ExternalIds {
            tmdb: Some(209867),
            imdb: Some("tt22248376".into()),
            trakt: None,
        },
        anime: AnimeIds {
            kitsu: Some(46474),
            anilist: Some(154587),
            ..Default::default()
        },
        kind: MediaKind::Anime,
        title: "Frieren".into(),
        titles: vec!["Sousou no Frieren".into()],
        year: Some(2023),
        season: Some(1),
        episode: Some(5),
        relative_episode: Some(5),
        absolute_episode: None,
        tmdb_episode: None,
    };
    let mut streams = host.scrape_all_target(&anime).await;
    streams.sort_by(|a, b| a.raw_title.cmp(&b.raw_title));
    assert_eq!(streams.len(), 3);
    // Keys arrive best first (imdb, tmdb, tvdb, anilist, mal, kitsu, anidb):
    // the fixture uses the first kind it accepts.
    assert!(
        streams[0]
            .raw_title
            .starts_with("key=anilist:154587 ep=1x5 rel=5 abs=-"),
        "{}",
        streams[0].raw_title
    );
    let size = |scope: &str| {
        streams
            .iter()
            .find(|s| s.raw_title.ends_with(scope))
            .unwrap()
            .size_bytes
    };
    assert_eq!(size("scope=file"), 1000, "file sizes rank");
    assert_eq!(size("scope=pack"), 0, "pack sizes never rank");
    assert_eq!(
        size("scope=unknown"),
        0,
        "unknown sizes don't rank for episodes"
    );

    // An episode with no work-relative coordinate never sends anime keys.
    let shifted = ScrapeTarget {
        relative_episode: None,
        ..anime.clone()
    };
    let streams = host.scrape_all_target(&shifted).await;
    assert!(
        streams[0]
            .raw_title
            .starts_with("key=title:Frieren|Sousou no Frieren"),
        "{}",
        streams[0].raw_title
    );

    // Movies keep unknown-scope sizes.
    let movie = ScrapeTarget {
        kind: MediaKind::Movie,
        season: None,
        episode: None,
        relative_episode: None,
        anime: AnimeIds::default(),
        ..anime.clone()
    };
    let streams = host.scrape_all_target(&movie).await;
    assert_eq!(
        streams
            .iter()
            .find(|s| s.raw_title.ends_with("scope=unknown"))
            .unwrap()
            .size_bytes,
        777
    );

    // A result past the per-call lift allowance traps the call; the host
    // carries on.
    let flood = ScrapeTarget {
        title: "flood".into(),
        titles: Vec::new(),
        anime: AnimeIds::default(),
        ..movie.clone()
    };
    assert!(host.scrape_all_target(&flood).await.is_empty());
    assert_eq!(host.scrape_all_target(&movie).await.len(), 3);
}

#[tokio::test]
async fn core_fixtures_link_both_abis_and_choose_the_higher_abi_on_collision() {
    let staged = staged!(
        "dist-test" / "debrid-v1-fixture",
        "dist-test" / "debrid-v1-legacy",
        "dist-test" / "debrid-v2-probe",
        "dist-test" / "scraper-v1-fixture",
        "dist-test" / "scraper-v2",
    );
    let mock = MockTransport::new(|_| Reply::status(500, "unused"));
    let host = load(&staged, secrets(), &mock).await;
    let mut loaded: Vec<_> = host
        .loaded_plugins()
        .into_iter()
        .map(|p| (p.id, p.abi))
        .collect();
    loaded.sort();
    assert_eq!(
        loaded
            .iter()
            .map(|(id, abi)| (id.as_str(), abi.as_str()))
            .collect::<Vec<_>>(),
        [
            ("premiumize", "0.1"),
            ("realdebrid", "0.2"),
            ("scraper-v1-fixture", "0.1"),
            ("scraper-v2", "0.2")
        ],
    );
    assert_eq!(host.resolve_allowance("premiumize"), 5);
    assert!(!host.debrid_capabilities("premiumize").unwrap().typed);
    assert!(host.debrid_capabilities("realdebrid").unwrap().typed);
    assert!(mock.requests().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn v1_and_v2_load_side_by_side_and_the_higher_abi_wins_an_id() {
    let staged = staged!(
        "pack-v1" / "realdebrid-v1",
        "pack" / "realdebrid",
        "pack-v1" / "premiumize-v1",
        "pack" / "torrentio",
        "dist-test" / "scraper-v2",
    );
    let mock = MockTransport::new(|_| Reply::status(500, "unused"));
    let host = load(&staged, secrets(), &mock).await;
    let mut loaded: Vec<(String, String)> = host
        .loaded_plugins()
        .into_iter()
        .map(|p| (p.id, p.abi))
        .collect();
    loaded.sort();
    assert_eq!(
        loaded,
        [
            ("premiumize".to_string(), "0.1".to_string()),
            ("realdebrid".into(), "0.2".into()),
            ("scraper-v2".into(), "0.2".into()),
            ("torrentio".into(), "0.1".into()),
        ]
    );
    assert_eq!(
        host.resolve_allowance("premiumize"),
        5,
        "v1 debrid keeps today's charge"
    );
    assert!(!host.debrid_capabilities("premiumize").unwrap().typed);
    assert!(
        mock.requests().is_empty(),
        "loading never touches the network"
    );
}

// ---------------------------------------------------------------------------
// Addon manifests: idPrefixes, types, the caps cache, and addon subtitles
// (Foundation 3B, Part B)
// ---------------------------------------------------------------------------

/// TMDb S1E30 of show 1429, which Foundation 1 resolves to episode 6 of a
/// cour carrying kitsu and anilist ids.
fn cour_target(imdb: Option<&str>) -> velvet_plugins::ScrapeTarget {
    let ids = ExternalIds {
        tmdb: Some(1429),
        imdb: imdb.map(str::to_string),
        trakt: None,
    };
    let mut target = velvet_plugins::ScrapeTarget::new(
        &ids,
        MediaKind::Anime,
        "Cour",
        Some(2013),
        Some(1),
        Some(30),
    );
    target.anime = velvet_plugins::AnimeIds {
        kitsu: Some(8671),
        anilist: Some(20958),
        ..Default::default()
    };
    target.relative_episode = Some(6);
    target
}

/// `host/path` of every request sent after the first `from`.
fn sent_since(mock: &MockTransport, from: usize) -> Vec<String> {
    mock.requests()[from..]
        .iter()
        .map(|r| format!("{}{}", r.url.host_str().unwrap_or_default(), r.url.path()))
        .collect()
}

fn manifests_sent(mock: &MockTransport, host: &str, path: &str) -> usize {
    mock.requests()
        .iter()
        .filter(|r| r.url.host_str() == Some(host) && r.url.path() == path)
        .count()
}

fn kitsu_manifest() -> Reply {
    Reply::json(
        json!({"id": "anime", "version": "1.0.0", "resources": ["stream"], "types": ["series"], "idPrefixes": ["kitsu"]}),
    )
}

#[tokio::test]
async fn manifests_route_each_addon_to_the_first_pair_it_accepts() {
    let dir = empty_plugin_dir();
    let mock = MockTransport::new(|req| {
        if !req.url.path().ends_with("/manifest.json") {
            return Reply::json(json!({"streams": [addon_stream(ADDON_HASH_A, 1)]}));
        }
        match req.url.host_str() {
            Some("tio.example.com") => Reply::json(
                json!({"id": "tio", "resources": ["stream"], "types": ["movie", "series", "anime"], "idPrefixes": ["tt", "kitsu"]}),
            ),
            // Key order is arbitrary: top-level fields after `resources`.
            Some("kitsu.example.com") => Reply::json(
                json!({"resources": [{"name": "stream", "types": ["anime"], "idPrefixes": ["kitsu:"]}], "types": ["series"], "id": "k"}),
            ),
            Some("subs.example.com") => {
                Reply::json(json!({"id": "s", "resources": ["subtitles"], "idPrefixes": ["tt"]}))
            }
            Some("tmdb.example.com") => Reply::json(
                json!({"id": "t", "resources": ["stream"], "types": ["series"], "idPrefixes": ["tmdb:"]}),
            ),
            // Two clauses: never (anime, tt) nor (series, anything).
            Some("clause.example.com") => Reply::json(json!({"id": "c", "resources": [
                {"name": "stream", "types": ["movie"], "idPrefixes": ["tt"]},
                {"name": "stream", "types": ["anime"], "idPrefixes": ["anilist:"]}
            ]})),
            Some("empty.example.com") => {
                Reply::json(json!({"id": "e", "resources": ["stream"], "idPrefixes": []}))
            }
            _ => Reply::status(404, "{}"),
        }
    });
    let addons = [
        ("tio", addon("https://tio.example.com/x")),
        ("kitsuonly", addon("https://kitsu.example.com/x")),
        ("subsonly", addon("https://subs.example.com/x")),
        ("tmdbonly", addon("https://tmdb.example.com/x")),
        ("clause", addon("https://clause.example.com/x")),
        ("noprefix", addon("https://empty.example.com/x")),
    ];
    let host = load(&dir, with_addons(secrets(), &addons), &mock).await;
    let statuses: Vec<_> = host
        .probe_addons()
        .await
        .into_iter()
        .map(|a| a.status)
        .collect();
    assert!(
        statuses.iter().all(|s| *s == ProviderStatus::Ok),
        "subtitle-only addons are valid: {statuses:?}"
    );

    let before = mock.requests().len();
    let streams = host
        .scrape_all_target(&cour_target(Some("tt2560140")))
        .await;
    let mut sent = sent_since(&mock, before);
    sent.sort();
    assert_eq!(
        sent,
        [
            "clause.example.com/x/stream/anime/anilist:20958:6.json",
            "kitsu.example.com/x/stream/anime/kitsu:8671:6.json",
            "tio.example.com/x/stream/series/tt2560140:1:30.json",
            "tmdb.example.com/x/stream/series/tmdb:1429:1:30.json",
        ],
        "one request per accepting addon, warm caps never refetched, subtitle-only and `[]` addons skipped"
    );
    assert_eq!(streams.len(), 1, "the same hash from every addon merges");
}

#[tokio::test(flavor = "multi_thread")]
async fn non_imdb_targets_wait_briefly_for_a_cold_manifest_then_reuse_it() {
    let dir = empty_plugin_dir();
    let mock = MockTransport::new(|req| match req.url.path() {
        "/x/manifest.json" => kitsu_manifest().after(100),
        _ => Reply::json(json!({"streams": [addon_stream(ADDON_HASH_A, 1)]})),
    });
    let host = load(
        &dir,
        with_addons(
            secrets(),
            &[("anime", addon("https://anime.example.com/x"))],
        ),
        &mock,
    )
    .await;
    let streams = host.scrape_all_target(&cour_target(None)).await;
    assert_eq!(streams.len(), 1);
    assert_eq!(
        sent_since(&mock, 0),
        [
            "anime.example.com/x/manifest.json",
            "anime.example.com/x/stream/series/kitsu:8671:6.json"
        ]
    );
    let before = mock.requests().len();
    assert_eq!(host.scrape_all_target(&cour_target(None)).await.len(), 1);
    assert_eq!(
        sent_since(&mock, before),
        ["anime.example.com/x/stream/series/kitsu:8671:6.json"],
        "caps are cached"
    );

    // A manifest slower than min(1.5 s, timeout / 3) is not waited for:
    // without IMDb there is no `tt` fallback, so the addon is skipped, and
    // the rest of its budget is never spent waiting.
    let dir = empty_plugin_dir();
    let slow = MockTransport::new(|req| match req.url.path() {
        "/x/manifest.json" => kitsu_manifest().after(800),
        _ => Reply::json(json!({"streams": [addon_stream(ADDON_HASH_A, 1)]})),
    });
    let lazy = AddonSecret {
        timeout_ms: Some(900),
        ..addon("https://anime.example.com/x")
    };
    let host = load(&dir, with_addons(secrets(), &[("anime", lazy)]), &slow).await;
    let started = Instant::now();
    assert!(host.scrape_all_target(&cour_target(None)).await.is_empty());
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_millis(280) && waited < Duration::from_millis(700),
        "waited {waited:?}"
    );
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(
        host.scrape_all_target(&cour_target(None)).await.len(),
        1,
        "the detached fetch finished and published"
    );
    assert_eq!(
        manifests_sent(&slow, "anime.example.com", "/x/manifest.json"),
        1
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn imdb_targets_never_wait_for_manifests() {
    let dir = empty_plugin_dir();
    let mock = MockTransport::new(|req| {
        match req.url.path() {
        "/x/manifest.json" => Reply::json(
            json!({"id": "k", "resources": [{"name": "stream", "types": ["anime"], "idPrefixes": ["kitsu:"]}]}),
        )
        .after(1_500),
        _ => Reply::json(json!({"streams": [addon_stream(ADDON_HASH_A, 1)]})),
    }
    });
    let host = load(
        &dir,
        with_addons(
            secrets(),
            &[("anime", addon("https://anime.example.com/x"))],
        ),
        &mock,
    )
    .await;

    // A target whose only id is IMDb asks exactly what addons were always
    // asked, and never fetches a manifest for it.
    let imdb_only = ExternalIds {
        tmdb: None,
        ..matrix_ids()
    };
    let plain = velvet_plugins::ScrapeTarget::new(
        &imdb_only,
        MediaKind::Movie,
        "The Matrix",
        Some(1999),
        None,
        None,
    );
    assert_eq!(host.scrape_all_target(&plain).await.len(), 1);
    assert_eq!(
        sent_since(&mock, 0),
        ["anime.example.com/x/stream/movie/tt0133093.json"]
    );

    // With anime ids too, a cold addon still gets `tt` at once; its manifest
    // is fetched in the background.
    let started = Instant::now();
    assert_eq!(
        host.scrape_all_target(&cour_target(Some("tt2560140")))
            .await
            .len(),
        1
    );
    assert!(
        started.elapsed() < Duration::from_millis(700),
        "IMDb targets never wait ({:?})",
        started.elapsed()
    );
    assert!(
        sent_since(&mock, 1)
            .contains(&"anime.example.com/x/stream/series/tt2560140:1:30.json".to_string())
    );
    tokio::time::sleep(Duration::from_millis(1_700)).await;
    let before = mock.requests().len();
    host.scrape_all_target(&cour_target(Some("tt2560140")))
        .await;
    assert_eq!(
        sent_since(&mock, before),
        ["anime.example.com/x/stream/anime/kitsu:8671:6.json"],
        "learned caps win"
    );
    assert_eq!(
        manifests_sent(&mock, "anime.example.com", "/x/manifest.json"),
        1
    );
}

/// A cold addon that only takes TMDb ids is learned from ordinary IMDb
/// scrapes (in the background, never waited for): the next scrape asks it
/// with the `tmdb:` id, with no admin probe.
#[tokio::test(flavor = "multi_thread")]
async fn a_tmdb_only_addon_is_learned_from_imdb_scrapes() {
    let dir = empty_plugin_dir();
    let mock = MockTransport::new(|req| {
        match req.url.path() {
        "/x/manifest.json" => {
            Reply::json(json!({"id": "t", "resources": ["stream"], "types": ["movie"], "idPrefixes": ["tmdb:"]})).after(600)
        }
        "/x/stream/movie/tmdb:603.json" => Reply::json(json!({"streams": [addon_stream(ADDON_HASH_A, 1)]})),
        _ => Reply::status(404, "{}"),
    }
    });
    let host = load(
        &dir,
        with_addons(
            secrets(),
            &[("tonly", addon("https://tmdb-only.example.com/x"))],
        ),
        &mock,
    )
    .await;
    let target = velvet_plugins::ScrapeTarget::new(
        &matrix_ids(),
        MediaKind::Movie,
        "The Matrix",
        Some(1999),
        None,
        None,
    );
    let started = Instant::now();
    assert!(
        host.scrape_all_target(&target).await.is_empty(),
        "cold: `tt` at once, which this addon does not serve"
    );
    assert!(
        started.elapsed() < Duration::from_millis(400),
        "IMDb targets never wait ({:?})",
        started.elapsed()
    );
    tokio::time::sleep(Duration::from_millis(900)).await;
    let before = mock.requests().len();
    assert_eq!(host.scrape_all_target(&target).await.len(), 1);
    assert_eq!(
        sent_since(&mock, before),
        ["tmdb-only.example.com/x/stream/movie/tmdb:603.json"],
        "learned caps win"
    );
    assert_eq!(
        manifests_sent(&mock, "tmdb-only.example.com", "/x/manifest.json"),
        1
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_scrape_never_cancels_the_shared_manifest_fetch() {
    let dir = empty_plugin_dir();
    let mock = MockTransport::new(|req| match req.url.path() {
        "/x/manifest.json" => kitsu_manifest().after(300),
        _ => Reply::json(json!({"streams": [addon_stream(ADDON_HASH_A, 1)]})),
    });
    let host = load(
        &dir,
        with_addons(
            secrets(),
            &[("anime", addon("https://anime.example.com/x"))],
        ),
        &mock,
    )
    .await;
    let target = cour_target(None);
    let cancelled =
        tokio::time::timeout(Duration::from_millis(50), host.scrape_all_target(&target)).await;
    assert!(
        cancelled.is_err(),
        "the first caller gave up while the manifest was in flight"
    );
    let (a, b) = tokio::join!(
        host.scrape_all_target(&target),
        host.scrape_all_target(&target)
    );
    assert_eq!(
        (a.len(), b.len()),
        (1, 1),
        "later callers joined the surviving fetch"
    );
    assert_eq!(
        manifests_sent(&mock, "anime.example.com", "/x/manifest.json"),
        1,
        "single-flight"
    );
    let kitsu = mock
        .requests()
        .iter()
        .filter(|r| r.url.path() == "/x/stream/series/kitsu:8671:6.json")
        .count();
    assert_eq!(kitsu, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn re_pointing_an_addon_drops_its_caps_and_late_fetches_never_repopulate() {
    let dir = empty_plugin_dir();
    // `/a` manifests: the probe answers in 600 ms, the next fetch in 600 ms,
    // the one after in 1200 ms.
    let a_calls = Arc::new(AtomicUsize::new(0));
    let calls = a_calls.clone();
    let mock = MockTransport::new(move |req| match req.url.path() {
        "/a/manifest.json" => match calls.fetch_add(1, Ordering::SeqCst) {
            0 | 1 => kitsu_manifest().after(600),
            _ => kitsu_manifest().after(1_200),
        },
        "/b/manifest.json" => {
            Reply::json(json!({"id": "b", "resources": ["stream"], "idPrefixes": ["tt"]}))
        }
        _ => Reply::json(json!({"streams": [addon_stream(ADDON_HASH_A, 1)]})),
    });
    let at = |path: &str| AddonSecret {
        timeout_ms: Some(900),
        ..addon(&format!("https://aio.example.com/{path}"))
    };
    let host = load(&dir, with_addons(secrets(), &[("aio", at("a"))]), &mock).await;
    assert_eq!(
        host.probe_addon("aio").await.unwrap().status,
        ProviderStatus::Ok
    );
    let before = mock.requests().len();
    assert_eq!(host.scrape_all_target(&cour_target(None)).await.len(), 1);
    assert_eq!(
        sent_since(&mock, before),
        ["aio.example.com/a/stream/series/kitsu:8671:6.json"]
    );

    // New URL: the old caps are gone, the new manifest decides (tt only).
    host.update_secrets(with_addons(secrets(), &[("aio", at("b"))]));
    let before = mock.requests().len();
    assert!(host.scrape_all_target(&cour_target(None)).await.is_empty());
    assert_eq!(
        sent_since(&mock, before),
        ["aio.example.com/b/manifest.json"],
        "no request with the old URL's caps"
    );

    // Back to /a, cold again: start a fetch (600 ms) and give up waiting
    // (300 ms). Remove and re-add the addon, and let a scrape start the new
    // generation's own fetch (1200 ms) before the old one lands.
    host.update_secrets(with_addons(secrets(), &[("aio", at("a"))]));
    assert!(
        host.scrape_all_target(&cour_target(None)).await.is_empty(),
        "the manifest outlasts the 300 ms wait"
    );
    host.update_secrets(with_addons(secrets(), &[("aio", at("b"))]));
    host.update_secrets(with_addons(secrets(), &[("aio", at("a"))]));
    host.scrape_all_target(&cour_target(None)).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    // The old fetch has landed by now; the new one is still running.
    let before = mock.requests().len();
    assert!(host.scrape_all_target(&cour_target(None)).await.is_empty());
    assert!(
        sent_since(&mock, before).is_empty(),
        "the late fetch did not publish into the re-added addon"
    );
    assert_eq!(
        a_calls.load(Ordering::SeqCst),
        3,
        "the in-flight fetch of the current generation is shared"
    );
    tokio::time::sleep(Duration::from_millis(800)).await;
    let before = mock.requests().len();
    assert_eq!(host.scrape_all_target(&cour_target(None)).await.len(), 1);
    assert_eq!(
        sent_since(&mock, before),
        ["aio.example.com/a/stream/series/kitsu:8671:6.json"],
        "its own fetch publishes"
    );
}

#[tokio::test]
async fn only_configured_probes_write_the_manifest_cache() {
    let url = "https://anime.example.com/x";
    let mock = MockTransport::new(|req| match req.url.path() {
        "/x/manifest.json" => kitsu_manifest(),
        _ => Reply::json(json!({"streams": [addon_stream(ADDON_HASH_A, 1)]})),
    });
    let dir = empty_plugin_dir();
    let host = load(
        &dir,
        with_addons(secrets(), &[("anime", addon(url))]),
        &mock,
    )
    .await;
    let candidate =
        velvet_plugins::normalize_addon_url(url, velvet_plugins::NetworkScope::Public).unwrap();
    host.probe_addon_url(&candidate, velvet_plugins::NetworkScope::Public)
        .await
        .unwrap();
    assert_eq!(host.scrape_all_target(&cour_target(None)).await.len(), 1);
    assert_eq!(
        manifests_sent(&mock, "anime.example.com", "/x/manifest.json"),
        2,
        "the URL probe cached nothing"
    );

    let configured = MockTransport::new(|req| match req.url.path() {
        "/x/manifest.json" => kitsu_manifest(),
        _ => Reply::json(json!({"streams": [addon_stream(ADDON_HASH_A, 1)]})),
    });
    let dir = empty_plugin_dir();
    let host = load(
        &dir,
        with_addons(secrets(), &[("anime", addon(url))]),
        &configured,
    )
    .await;
    host.probe_addons().await;
    let before = configured.requests().len();
    assert_eq!(host.scrape_all_target(&cour_target(None)).await.len(), 1);
    assert_eq!(
        sent_since(&configured, before),
        ["anime.example.com/x/stream/series/kitsu:8671:6.json"]
    );
}

const SRT_BODY: &[u8] = b"1\r\n00:00:01,000 --> 00:00:02,000\r\nHello\r\n";

fn subtitles_mock() -> MockTransport {
    MockTransport::new(|req| {
        let (host, path) = (req.url.host_str().unwrap_or_default(), req.url.path());
        match host {
            "subs.example.com" if path.ends_with("/manifest.json") => {
                Reply::json(json!({"id": "subs", "resources": [
                    {"name": "subtitles", "types": ["series"], "idPrefixes": ["kitsu:"]}
                ]}))
            }
            "subs.example.com" if path.ends_with("/subtitles/series/kitsu:8671:6.json") => {
                Reply::json(json!({"subtitles": [
                    {"id": "en-1", "lang": "eng", "url": format!("https://cdn.example-subs.com/{ADDON_SECRET}/cour-06.srt")},
                    {"id": "en-sdh", "lang": "eng", "url": format!("https://subs.example.com/{ADDON_SECRET}/cour-06.sdh.vtt")},
                    {"id": "es", "lang": "spa", "url": "https://cdn.example-subs.com/es.srt"},
                    {"id": "plain", "lang": "eng", "url": "http://cdn.example-subs.com/plain.srt"},
                    {"id": "broken", "lang": "eng", "url": "https://cdn.example-subs.com/broken.srt"},
                    {"id": "huge", "lang": "eng", "url": "https://cdn.example-subs.com/huge.srt"}
                ]}))
            }
            "subs.example.com" if path.ends_with(".sdh.vtt") => {
                Reply::raw(b"WEBVTT\n\n00:01.000 --> 00:02.000\n[door]\n".to_vec())
            }
            "cdn.example-subs.com" if path.ends_with("/cour-06.srt") => {
                Reply::raw(SRT_BODY.to_vec())
            }
            "cdn.example-subs.com" if path == "/broken.srt" => {
                Reply::status(500, &format!("upstream echoes {ADDON_SECRET}"))
            }
            "cdn.example-subs.com" if path == "/huge.srt" => {
                Reply::raw(vec![b'x'; 3 * 1024 * 1024])
            }
            "streams.example.com" if path.ends_with("/manifest.json") => {
                Reply::json(json!({"id": "st", "resources": ["stream"], "idPrefixes": ["kitsu"]}))
            }
            _ => Reply::json(json!({"streams": []})),
        }
    })
}

#[tokio::test]
async fn addon_subtitles_resolve_through_tickets_without_exposing_urls() {
    let dir = empty_plugin_dir();
    let mock = subtitles_mock();
    let configured = |subs_url: &str| {
        with_addons(
            secrets(),
            &[
                ("subs", addon(subs_url)),
                ("streamonly", addon("https://streams.example.com/x")),
            ],
        )
    };
    let host = load(
        &dir,
        configured(&format!("https://subs.example.com/{ADDON_SECRET}")),
        &mock,
    )
    .await;
    let target = cour_target(None);
    let found = host.addon_subtitles(&target, &["en".to_string()]).await;
    assert_no_addon_secret("addon subtitles", &format!("{found:?}"));
    let summary: Vec<_> = found
        .iter()
        .map(|s| {
            (
                s.addon_id.as_str(),
                s.lang.as_str(),
                s.format,
                s.hearing_impaired,
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("subs", "en", "srt", false),
            ("subs", "en", "vtt", true),
            ("subs", "en", "srt", false),
            ("subs", "en", "srt", false)
        ],
        "wanted languages only; plain-http links on another host are dropped"
    );
    let on = |host: &str, part: &str| {
        mock.requests()
            .iter()
            .any(|r| r.url.host_str() == Some(host) && r.url.path().contains(part))
    };
    assert!(
        !on("streams.example.com", "/subtitles/"),
        "stream-only addons are never asked for subtitles"
    );
    host.scrape_all_target(&target).await;
    assert!(
        !on("subs.example.com", "/stream/"),
        "subtitle-only addons are never scraped"
    );
    assert!(on(
        "streams.example.com",
        "/stream/series/kitsu:8671:6.json"
    ));

    let bytes = host
        .fetch_addon_subtitle(&found[0].ticket)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(bytes, SRT_BODY, "raw bytes; the brain normalizes them");
    let file = mock
        .requests()
        .into_iter()
        .rev()
        .find(|r| r.url.path().ends_with("/cour-06.srt"))
        .unwrap();
    assert_eq!(header(&file, "accept"), Some("*/*"));
    assert!(
        host.fetch_addon_subtitle(&found[1].ticket)
            .await
            .unwrap()
            .unwrap()
            .starts_with(b"WEBVTT")
    );
    let broken = host
        .fetch_addon_subtitle(&found[2].ticket)
        .await
        .unwrap_err();
    assert_eq!(broken, velvet_plugins::AddonError::Status(500));
    assert_no_addon_secret("fetch error", &broken.to_string());
    assert_eq!(
        host.fetch_addon_subtitle(&found[3].ticket).await,
        Err(velvet_plugins::AddonError::TooLarge)
    );
    for forged in ["ffffffffffffffffffffffffffffffff", "../../etc/passwd", ""] {
        assert_eq!(
            host.fetch_addon_subtitle(forged).await,
            Ok(None),
            "{forged}"
        );
    }

    // Tickets die with their addon's URL.
    let source = host.addon_subtitle_source();
    assert!(source.is_live(&found[0].ticket));
    host.update_secrets(configured("https://subs.example.com/NEWCONFIGNEWCONFIG"));
    assert!(!source.is_live(&found[0].ticket));
    assert_eq!(host.fetch_addon_subtitle(&found[0].ticket).await, Ok(None));
    assert!(matches!(source.fetch(&found[1].ticket).await, Ok(None)));
    assert_eq!(
        host.probe_addon("subs").await.unwrap().status,
        ProviderStatus::Ok,
        "subtitle-only manifests are valid"
    );
}

// ---------------------------------------------------------------------------
// velvet:provider@0.2.0 evidence providers
// ---------------------------------------------------------------------------

/// The evidence fixture's upstream: an ETag on the lens, `304` when it is
/// revalidated with it.
fn evidence_mock() -> MockTransport {
    MockTransport::new(|req| match req.url.path() {
        "/lens/trending" if header(req, "if-none-match") == Some("\"lens-v1\"") => {
            Reply::status(304, "")
        }
        "/lens/trending" => Reply::json(json!({"ok": true})).header("ETag", "\"lens-v1\""),
        _ => Reply::status(404, "{}"),
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn evidence_v2_pages_through_bound_handles_and_revalidates_with_etags() {
    use velvet_plugins::{EvidenceFailure, EvidenceOp, EvidencePageRequest};
    let staged = staged!("dist-test" / "evidence-v2");
    let mock = evidence_mock();
    let host = load(&staged, secrets(), &mock).await;
    assert_eq!(host.evidence_provider_ids(), ["evidence-v2"]);
    let lens = EvidenceOp::ReadLens {
        lens: "trending".into(),
    };
    let first = EvidencePageRequest {
        limit: 20,
        ..Default::default()
    };

    // Three pages, walked through opaque host handles.
    let (page1, meter) = host.evidence("evidence-v2", &lens, &first).await;
    let page1 = page1.unwrap();
    assert_eq!(meter.op("read-lens"), 1);
    assert_eq!(
        page1
            .works
            .iter()
            .map(|w| w.title.as_str())
            .collect::<Vec<_>>(),
        ["Frieren", "Apothecary"]
    );
    let cursor = page1.next_cursor.clone().unwrap();
    assert!(
        cursor.starts_with("ec_") && !cursor.contains("p2"),
        "the guest cursor never leaves the host: {cursor}"
    );
    let etag = page1.etag.clone().unwrap();
    assert!(
        etag.starts_with("et_") && !etag.contains("lens-v1"),
        "{etag}"
    );
    let next = |cursor: &str| EvidencePageRequest {
        cursor: Some(cursor.to_string()),
        limit: 20,
        ..Default::default()
    };
    let page2 = host
        .evidence("evidence-v2", &lens, &next(&cursor))
        .await
        .0
        .unwrap();
    assert_eq!(page2.works.len(), 2);
    // A retry of the same page works (handles are reusable until expiry).
    let retry = host
        .evidence("evidence-v2", &lens, &next(&cursor))
        .await
        .0
        .unwrap();
    assert_eq!(
        (retry.works, retry.has_more),
        (page2.works.clone(), page2.has_more)
    );
    let page3 = host
        .evidence(
            "evidence-v2",
            &lens,
            &next(page2.next_cursor.as_deref().unwrap()),
        )
        .await
        .0
        .unwrap();
    assert_eq!(
        (
            page3.works.len(),
            page3.has_more,
            page3.next_cursor.is_none()
        ),
        (1, false, true)
    );

    // Typed assertions, Foundation 1 vocabulary, spans and spoilers intact.
    let frieren = &page1.works[0];
    assert_eq!(
        (frieren.ids.anilist, frieren.ids.mal),
        (Some(1), Some(1001))
    );
    assert_eq!(frieren.kind, velvet_proto::EntityKind::Cour);
    assert_eq!(
        frieren.season,
        Some(velvet_proto::lenses::AnimeSeason::Fall)
    );
    assert!(
        frieren
            .tags
            .iter()
            .any(|t| t.slug == "major-character-death" && t.spoiler)
    );
    assert_eq!(frieren.aliases[0].span.and_then(|s| s.ep_end), Some(28));

    // Revalidating page one with its ETag handle: a 304 through the host.
    let revalidate = EvidencePageRequest {
        if_none_match: Some(etag.clone()),
        limit: 20,
        ..Default::default()
    };
    let (same, meter) = host.evidence("evidence-v2", &lens, &revalidate).await;
    let same = same.unwrap();
    assert!(same.not_modified && same.works.is_empty() && !same.has_more);
    assert_eq!(meter.not_modified, 1);
    let conditional = mock
        .requests()
        .into_iter()
        .rev()
        .find(|r| r.url.path() == "/lens/trending")
        .unwrap();
    assert_eq!(header(&conditional, "if-none-match"), Some("\"lens-v1\""));

    // Handles are bound: another lens, another page size, a forged value.
    let other = EvidenceOp::Search {
        query: "Frieren".into(),
        kind: None,
    };
    let replay = host.evidence("evidence-v2", &other, &next(&cursor)).await.0;
    assert_eq!(replay.unwrap_err(), EvidenceFailure::BadHandle);
    let wrong_size = EvidencePageRequest {
        if_none_match: Some(etag),
        limit: 5,
        ..Default::default()
    };
    assert_eq!(
        host.evidence("evidence-v2", &lens, &wrong_size)
            .await
            .0
            .unwrap_err(),
        EvidenceFailure::BadHandle
    );
    assert_eq!(
        host.evidence("evidence-v2", &lens, &next("ec_forged"))
            .await
            .0
            .unwrap_err(),
        EvidenceFailure::BadHandle
    );
    // A credential change retires every handle.
    host.update_secrets(secrets());
    assert_eq!(
        host.evidence("evidence-v2", &lens, &next(&cursor))
            .await
            .0
            .unwrap_err(),
        EvidenceFailure::BadHandle
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn evidence_v2_refuses_unadvertised_ops_and_broken_pages() {
    use velvet_plugins::{EvidenceFailure, EvidenceOp, EvidencePageRequest};
    use velvet_proto::lenses::{CreditRole, EvidenceIds, RelationKind};
    let staged = staged!("dist-test" / "evidence-v2");
    let mock = evidence_mock();
    let host = load(&staged, secrets(), &mock).await;
    let page = EvidencePageRequest {
        limit: 20,
        ..Default::default()
    };
    let lens = |name: &str| EvidenceOp::ReadLens { lens: name.into() };

    // `changes` is not advertised: refused without calling the guest.
    let (changes, meter) = host
        .evidence(
            "evidence-v2",
            &EvidenceOp::Changes { since_epoch: 0 },
            &page,
        )
        .await;
    assert_eq!(
        (changes.unwrap_err(), meter.requests),
        (EvidenceFailure::Unsupported, 0)
    );
    // Arguments are validated before any call.
    assert!(matches!(
        host.evidence("evidence-v2", &lens("../etc"), &page).await.0,
        Err(EvidenceFailure::BadRequest(_))
    ));
    // Contract breaks are refused, never passed on.
    assert!(matches!(
        host.evidence("evidence-v2", &lens("huge-cursor"), &page)
            .await
            .0,
        Err(EvidenceFailure::BadPage(_))
    ));
    assert!(matches!(
        host.evidence("evidence-v2", &lens("lying-not-modified"), &page)
            .await
            .0,
        Err(EvidenceFailure::BadPage(_))
    ));
    // Items of the wrong variant for the op are dropped and counted.
    let mixed = host
        .evidence("evidence-v2", &lens("wrong-variant"), &page)
        .await
        .0
        .unwrap();
    assert_eq!(
        (mixed.works.len(), mixed.changes.len(), mixed.dropped),
        (1, 0, 1)
    );
    // Work pages keep the credits of their works (lens-warmed studios) but drop relations.
    let studio = host
        .evidence("evidence-v2", &lens("with-studio"), &page)
        .await
        .0
        .unwrap();
    assert_eq!(
        (
            studio.works.len(),
            studio.credits.len(),
            studio.relations.len(),
            studio.dropped
        ),
        (1, 1, 0, 1)
    );
    assert_eq!(studio.credits[0].role, CreditRole::Studio);
    assert_eq!(studio.credits[0].entity_id, "anilist:studio:11");
    // Typed provider errors.
    let limited = host
        .evidence("evidence-v2", &lens("rate-limited"), &page)
        .await
        .0
        .unwrap_err();
    assert_eq!(
        limited,
        EvidenceFailure::RateLimited {
            retry_after: Some(Duration::from_secs(7))
        }
    );
    assert_eq!(
        host.evidence("evidence-v2", &lens("nope"), &page)
            .await
            .0
            .unwrap_err(),
        EvidenceFailure::NotFound
    );

    // Credits and relations name works by a primary alias.
    let ids = EvidenceIds {
        anilist: Some(1),
        ..Default::default()
    };
    let credits = host
        .evidence(
            "evidence-v2",
            &EvidenceOp::Credits {
                ids: ids.clone(),
                kind: None,
            },
            &page,
        )
        .await
        .0
        .unwrap();
    assert_eq!(credits.credits.len(), 3);
    assert_eq!(credits.credits[0].role, CreditRole::Studio);
    assert_eq!(credits.credits[0].subject.primary.namespace, "anilist");
    let relations = host
        .evidence(
            "evidence-v2",
            &EvidenceOp::Relations { ids, kind: None },
            &page,
        )
        .await
        .0
        .unwrap();
    assert_eq!(relations.relations[0].kind, RelationKind::Sequel);
    assert_eq!(relations.relations[0].target.primary.id, "2");
}
