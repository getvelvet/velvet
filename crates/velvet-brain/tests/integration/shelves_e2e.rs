//! Movies → Studios / Series → Networks end to end:
//!   GET /api/v1/discovery (TMDb-gated shelves)
//!     -> GET /api/v1/feed/network:tv:<ids>
//!     -> real compiled MoonBit TMDb component via a deterministic mock transport
//!     -> Brain-side anime filter, paging, and the shelf page cache.
//!
//! Fails by default when `plugins/dist/` has not been built; set `VELVET_SKIP_PLUGINS=1`
//! to explicitly opt out locally.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::future::BoxFuture;
use serde_json::{Value, json};
use velvet_brain::BrainState;
use velvet_brain::config::BrainConfig;
use velvet_plugins::{HttpTransport, OutboundRequest, OutboundResponse, SecretConfig};
use velvet_proto::{FeedPageResponse, MediaKind};

fn require_plugin(name: &str) -> Option<PathBuf> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../plugins/dist")
        .join(format!("{name}.component.wasm"));
    if path.exists() {
        return Some(path);
    }
    let skip = std::env::var("VELVET_SKIP_PLUGINS")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    if skip && std::env::var_os("VELVET_REQUIRE_PLUGINS").is_none() {
        eprintln!("SKIP (VELVET_SKIP_PLUGINS=1): {} missing", path.display());
        return None;
    }
    panic!(
        "{} missing — run ./plugins/build.sh (or set VELVET_SKIP_PLUGINS=1)",
        path.display()
    );
}

fn show(id: u64, name: &str, language: &str, genres: &[u64]) -> Value {
    json!({
        "id": id, "name": name, "first_air_date": "2020-01-01", "overview": "",
        "original_language": language, "genre_ids": genres, "vote_average": 8.0,
        "poster_path": format!("/p{id}.jpg"), "backdrop_path": format!("/b{id}.jpg")
    })
}

/// Netflix page 1: TMDb's full 20, of which 8 are anime — 7 Japanese animation
/// outright, and #900 that only the hero enrichment reveals (its detail answer
/// says Japanese). Page 2 is a short tail; page 3 is past the end.
struct ShelfTransport {
    discover_calls: Arc<AtomicUsize>,
}

impl HttpTransport for ShelfTransport {
    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        let path = req.url.path().to_owned();
        let page = req
            .url
            .query_pairs()
            .find(|(k, _)| k == "page")
            .map(|(_, v)| v.into_owned())
            .unwrap_or_default();
        let networks = req
            .url
            .query_pairs()
            .find(|(k, _)| k == "with_networks")
            .map(|(_, v)| v.into_owned());
        let discover_calls = self.discover_calls.clone();
        Box::pin(async move {
            let body = match (path.as_str(), networks.as_deref(), page.as_str()) {
                ("/3/discover/tv", Some("213"), p) => {
                    discover_calls.fetch_add(1, Ordering::SeqCst);
                    let results: Vec<Value> = match p {
                        "1" => std::iter::once(show(900, "Edge of Night", "en", &[16, 10759]))
                            .chain(
                                (0..7).map(|i| {
                                    show(800 + i, &format!("Anime {i}"), "ja", &[16, 10765])
                                }),
                            )
                            .chain(
                                (0..12).map(|i| show(100 + i, &format!("Drama {i}"), "en", &[18])),
                            )
                            .collect(),
                        "2" => (0..4)
                            .map(|i| show(200 + i, &format!("Tail {i}"), "en", &[18]))
                            .collect(),
                        _ => Vec::new(),
                    };
                    json!({ "page": 1, "results": results })
                }
                ("/3/tv/900", _, _) => json!({
                    "id": 900, "name": "Edge of Night", "first_air_date": "2020-01-01", "overview": "",
                    "original_language": "ja", "genres": [{"id": 16, "name": "Animation"}],
                    "external_ids": {}, "videos": {"results": []}, "images": {"logos": []},
                    "content_ratings": {"results": []}
                }),
                _ => {
                    return Ok(OutboundResponse {
                        status: 404,
                        headers: vec![],
                        body: b"{}".to_vec(),
                    });
                }
            };
            Ok(OutboundResponse {
                status: 200,
                headers: vec![("content-type".into(), "application/json".into())],
                body: serde_json::to_vec(&body).unwrap(),
            })
        })
    }
}

async fn brain(
    tmdb_key: Option<&str>,
) -> Option<(
    String,
    Arc<AtomicUsize>,
    PathBuf,
    tokio::task::JoinHandle<()>,
)> {
    let tmdb = require_plugin("tmdb")?;
    let root = std::env::temp_dir().join(format!("velvet-e2e-shelves-{}", uuid::Uuid::new_v4()));
    let plugins_dir = root.join("plugins");
    std::fs::create_dir_all(&plugins_dir).unwrap();
    std::fs::copy(&tmdb, plugins_dir.join("tmdb.component.wasm")).unwrap();
    let discover_calls = Arc::new(AtomicUsize::new(0));
    let transport = Arc::new(ShelfTransport {
        discover_calls: discover_calls.clone(),
    });
    let config = BrainConfig {
        data_dir: root.join("data"),
        plugins_dir,
        secrets_path: root.join("secrets.toml"),
        enable_mdns: Some(false),
        require_auth: false,
        prewarm_artwork: false,
        ..Default::default()
    };
    let secrets = SecretConfig {
        tmdb_api_key: tmdb_key.map(str::to_string),
        ..Default::default()
    };
    let state = Arc::new(
        BrainState::new_with_plugin_transport(config, secrets, transport)
            .await
            .unwrap(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let _ = velvet_brain::http::serve(listener, state).await;
    });
    Some((base, discover_calls, root, server))
}

async fn groups(client: &reqwest::Client, base: &str) -> Vec<String> {
    let catalog: Value = client
        .get(format!("{base}/api/v1/discovery"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    catalog["categories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["group"].as_str().unwrap().to_string())
        .collect()
}

async fn page(client: &reqwest::Client, base: &str, feed: &str, page: u32) -> FeedPageResponse {
    client
        .get(format!("{base}/api/v1/feed/{feed}?page={page}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn network_shelf_drops_anime_after_paging_is_decided_and_caches_confirmed_empty_pages() {
    let Some((base, discover_calls, root, server)) = brain(Some("tmdb-test-key")).await else {
        return;
    };
    let client = reqwest::Client::new();

    // A keyed TMDb >= 0.2.0 component: Movies Studios and Series Networks ship.
    let served = groups(&client, &base).await;
    assert!(served.iter().any(|g| g == "studio") && served.iter().any(|g| g == "network"));

    // 20 from TMDb, 8 of them anime: 12 survive, and paging continues.
    let first = page(&client, &base, "network:tv:213", 1).await;
    assert_eq!(first.title, "Netflix");
    assert_eq!(first.section, "tv");
    assert!(
        first.has_more,
        "has_more follows TMDb's full page, not the filtered rows"
    );
    assert_eq!(first.items.len(), 12);
    assert!(
        first
            .items
            .iter()
            .all(|item| item.kind == MediaKind::Series),
        "{:?}",
        first.items.iter().map(|i| &i.id).collect::<Vec<_>>()
    );
    assert!(
        !first.items.iter().any(|item| item.id.ends_with(":900")),
        "enriched-to-Anime hero is dropped too"
    );

    let second = page(&client, &base, "network:tv:213", 2).await;
    assert_eq!(second.items.len(), 4);
    assert!(!second.has_more);

    // Past the end: TMDb confirms an empty page, and that answer is cached like any other.
    let calls = discover_calls.load(Ordering::SeqCst);
    let third = page(&client, &base, "network:tv:213", 3).await;
    assert!(third.items.is_empty() && !third.has_more);
    assert_eq!(discover_calls.load(Ordering::SeqCst), calls + 1);
    let again = page(&client, &base, "network:tv:213", 3).await;
    assert!(again.items.is_empty());
    assert_eq!(
        discover_calls.load(Ordering::SeqCst),
        calls + 1,
        "the confirmed-empty shelf page is served from cache"
    );

    // Uncurated or plugin-routed shelf keys never reach the component.
    for bad in ["network:tv:214", "tmdb%2Fnetwork:tv:213"] {
        let res = client
            .get(format!("{base}/api/v1/feed/{bad}?page=1"))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), reqwest::StatusCode::BAD_REQUEST, "{bad}");
    }
    assert_eq!(discover_calls.load(Ordering::SeqCst), calls + 1);

    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread")]
async fn unkeyed_tmdb_keeps_popular_tabs_by_leaving_shelves_out_of_discovery() {
    let Some((base, discover_calls, root, server)) = brain(None).await else {
        return;
    };
    let client = reqwest::Client::new();
    let served = groups(&client, &base).await;
    assert!(!served.is_empty());
    assert!(
        !served.iter().any(|g| g == "studio" || g == "network"),
        "{served:?}"
    );
    assert_eq!(discover_calls.load(Ordering::SeqCst), 0);
    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}
