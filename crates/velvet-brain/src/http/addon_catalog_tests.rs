//! Custom Stremio addon catalogs through the Brain's own handlers: who sees
//! the shelves, what may be fetched for whom, and which cached pages survive
//! an addon edit.

use std::sync::{Arc, Mutex};

use axum::Json;
use axum::body::to_bytes;
use axum::extract::{Path as AxumPath, Query, RawQuery, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures::future::BoxFuture;
use serde_json::{Value, json};
use velvet_plugins::{AddonSecret, HttpTransport, OutboundRequest, OutboundResponse, SecretConfig};
use velvet_proto::profiles::Profile;

use crate::{AddonChange, BrainState};

const MOVIES: &str = "addoncat:lists:movie:top";
const ANIME: &str = "addoncat:lists:anime:cours";
const NEVER_STORED: &str = "private, no-store";

/// `https://lists.example.com/<cfg>/…`: every configuration serves the same
/// manifest, and one title that names the configuration it came from, unless
/// a test sets another answer.
#[derive(Clone, Default)]
struct Lists(Arc<Mutex<Vec<String>>>, Arc<Mutex<Answers>>);

#[derive(Default)]
struct Answers {
    manifest: Option<(u16, Value)>,
    catalog: Option<(u16, Value)>,
    /// The next catalog answer waits for this.
    hold: Option<Arc<tokio::sync::Semaphore>>,
}

impl Lists {
    fn seen(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }

    fn count(&self, suffix: &str) -> usize {
        self.seen().iter().filter(|p| p.ends_with(suffix)).count()
    }

    fn manifest(&self, status: u16, body: Value) {
        self.1.lock().unwrap().manifest = Some((status, body));
    }

    fn catalog(&self, status: u16, body: Value) {
        self.1.lock().unwrap().catalog = Some((status, body));
    }
}

impl HttpTransport for Lists {
    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        let path = req.url.path().to_string();
        self.0.lock().unwrap().push(path.clone());
        let is_catalog = path.contains("/catalog/");
        let mut answers = self.1.lock().unwrap();
        let set = if is_catalog {
            answers.catalog.clone()
        } else if path.ends_with("/manifest.json") {
            answers.manifest.clone()
        } else {
            None
        };
        let hold = answers.hold.take_if(|_| is_catalog);
        drop(answers);
        let body = if path == "/hydra/addons" {
            json!({"addons": [{
                "transportUrl": "https://lists.example.com/imported/manifest.json",
                "name": "Imported lists", "enabled": true, "resources": ["catalog"]
            }]})
        } else if path.ends_with("/manifest.json") {
            json!({"id": "lists", "name": "Lists", "resources": ["catalog"], "catalogs": [
                {"type": "movie", "id": "top", "name": "Secret Shelf"},
                {"type": "anime", "id": "cours", "name": "Secret Cours"},
            ]})
        } else {
            let id = if path.starts_with("/new/") {
                "tt0000002"
            } else {
                "tt0000001"
            };
            json!({"metas": [{"id": id, "type": "movie", "name": path}]})
        };
        let (status, body) = set.unwrap_or((200, body));
        Box::pin(async move {
            if let Some(hold) = hold {
                hold.acquire().await.unwrap().forget();
            }
            Ok(OutboundResponse {
                status,
                headers: Vec::new(),
                body: body.to_string().into_bytes(),
            })
        })
    }
}

async fn brain(addon: Option<&str>) -> (tempfile::TempDir, Arc<BrainState>, Lists) {
    brain_with_tmdb(addon, None).await
}

/// `tmdb` is the base URL of a fake TMDb; without one no key is configured.
async fn brain_with_tmdb(
    addon: Option<&str>,
    tmdb: Option<String>,
) -> (tempfile::TempDir, Arc<BrainState>, Lists) {
    let root = tempfile::tempdir().unwrap();
    let config = crate::config::BrainConfig {
        data_dir: root.path().join("data"),
        plugins_dir: root.path().join("plugins"),
        secrets_path: root.path().join("secrets.toml"),
        tmdb_api_base: tmdb.clone(),
        prewarm_artwork: false,
        ..Default::default()
    };
    std::fs::create_dir(&config.plugins_dir).unwrap();
    let mut secrets = SecretConfig {
        tmdb_api_key: tmdb.map(|_| "tmdb-key".into()),
        ..Default::default()
    };
    if let Some(url) = addon {
        let addon = AddonSecret {
            url: url.into(),
            name: Some("Lists".into()),
            ..Default::default()
        };
        crate::config::set_addon(&mut secrets, "lists", addon);
    }
    let lists = Lists::default();
    let state = BrainState::new_with_plugin_transport(config, secrets, Arc::new(lists.clone()))
        .await
        .unwrap();
    (root, Arc::new(state), lists)
}

/// Fetch the manifest and wait until discovery has it.
async fn warm(state: &BrainState) {
    for _ in 0..200 {
        if !state.plugins.addon_catalog_shelves().await.warming {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the addon manifest never warmed");
}

/// A viewer who may only watch what is in the house.
async fn as_library_only<T>(state: &BrainState, call: impl Future<Output = T>) -> T {
    let mut profile = Profile::everyone();
    profile.id = "profile:junior".into();
    profile.source_policy.allow_external_sources = false;
    let id = profile.id.clone();
    state
        .content_profiles
        .write()
        .unwrap()
        .insert(id.clone(), profile);
    velvet_db::viewer::scope(id, call).await
}

async fn body(response: Response) -> (StatusCode, Option<String>, Value) {
    let status = response.status();
    let cache = response
        .headers()
        .get(header::CACHE_CONTROL)
        .map(|v| v.to_str().unwrap().to_string());
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        cache,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn discovery(state: &Arc<BrainState>) -> (StatusCode, Option<String>, Value) {
    let request = (State(state.clone()), RawQuery(None), HeaderMap::new());
    body(crate::lenses::discovery_get(request.0, request.1, request.2).await).await
}

async fn anime_discovery(state: &Arc<BrainState>) -> (StatusCode, Option<String>, Value) {
    body(
        super::anime_discovery(State(state.clone()))
            .await
            .into_response(),
    )
    .await
}

async fn feed(state: &Arc<BrainState>, feed: &str) -> (StatusCode, Option<String>, Value) {
    let params = super::FeedPageParams {
        page: None,
        device: None,
        sort: None,
    };
    let page = super::feed_page(
        State(state.clone()),
        None,
        AxumPath(feed.to_string()),
        Query(params),
    );
    body(page.await.into_response()).await
}

fn addon_shelves(catalog: &Value) -> Vec<&str> {
    catalog["categories"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["id"].as_str())
        .filter(|id| id.starts_with("addoncat:"))
        .collect()
}

async fn cached_pages(state: &BrainState) -> Vec<String> {
    state
        .db
        .kv_keys_with_prefix(&format!(
            "{}:addoncat:",
            crate::series::FEED_PAGE_CACHE_VERSION
        ))
        .await
        .unwrap()
}

async fn add_local_anime(state: &BrainState) {
    use velvet_proto::works::{EntityKind, WorkDomain, WorkRecord};
    state
        .db
        .create_work(&WorkRecord::new(
            EntityKind::Cour,
            WorkDomain::Anime,
            "Local cour",
        ))
        .await
        .unwrap();
}

#[tokio::test]
async fn cold_discovery_says_so_and_warm_discovery_lists_the_shelves_everywhere() {
    let (_root, state, _) = brain(Some("https://lists.example.com/old/manifest.json")).await;
    let (_, cache, cold) = discovery(&state).await;
    assert_eq!(cache.as_deref(), Some(NEVER_STORED));
    assert_eq!(cold["addon_catalogs_warming"], true);
    assert!(addon_shelves(&cold).is_empty());

    warm(&state).await;
    let (status, cache, warm) = discovery(&state).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cache.as_deref(), Some(NEVER_STORED));
    assert_eq!(warm.get("addon_catalogs_warming"), None);
    assert_eq!(addon_shelves(&warm), [MOVIES, ANIME]);

    // With no anime of its own the anime catalog stays empty, which tells
    // clients to keep the legacy anime categories (and this shelf in them).
    let (_, _, empty) = anime_discovery(&state).await;
    assert_eq!(empty["categories"], json!([]));

    // Otherwise it replaces them, so it has to carry the anime shelves too.
    add_local_anime(&state).await;
    let (_, cache, anime) = anime_discovery(&state).await;
    assert_eq!(cache.as_deref(), Some(NEVER_STORED));
    assert_eq!(addon_shelves(&anime), [ANIME]);
    let categories = anime["categories"].as_array().unwrap();
    assert!(categories.len() > 1);
    assert!(categories.iter().all(|c| c["section"] == "anime"));
    assert_eq!(categories.last().unwrap()["group"], "list");
}

#[tokio::test]
async fn without_addons_discovery_is_still_the_static_catalog() {
    let (_root, state, lists) = brain(None).await;
    let (_, cache, catalog) = discovery(&state).await;
    assert_eq!(cache, None);
    let expected = crate::series::served_discovery_catalog(false);
    assert_eq!(catalog, serde_json::to_value(expected).unwrap());
    assert!(lists.seen().is_empty());
}

#[tokio::test]
async fn library_only_viewers_get_no_shelf_no_fetch_and_no_cache_write() {
    let (_root, state, lists) = brain(Some("https://lists.example.com/old/manifest.json")).await;
    add_local_anime(&state).await;

    // Cold: not even the manifest is fetched on their behalf.
    for round in 0..2 {
        as_library_only(&state, async {
            for (status, cache, catalog) in [discovery(&state).await, anime_discovery(&state).await]
            {
                assert_eq!(status, StatusCode::OK);
                assert_eq!(cache.as_deref(), Some(NEVER_STORED));
                assert!(addon_shelves(&catalog).is_empty());
                assert_eq!(catalog.get("addon_catalogs_warming"), None);
                assert!(!catalog.to_string().contains("Secret"));
            }
            // A remembered or guessed feed id answers the same whether or not
            // the shelf exists.
            for id in [MOVIES, ANIME, "addoncat:lists:movie:nope"] {
                let (status, cache, page) = feed(&state, id).await;
                assert_eq!(status, StatusCode::OK, "{id}");
                assert_eq!(cache.as_deref(), Some(NEVER_STORED));
                assert_eq!(page["items"], json!([]));
                assert_eq!(page["has_more"], false);
                assert_eq!(page["feed"], id);
                assert!(!page.to_string().contains("Secret"));
            }
        })
        .await;
        // Second round: someone else warmed the manifest in between.
        assert_eq!(lists.seen().len(), round, "{:?}", lists.seen());
        assert!(cached_pages(&state).await.is_empty());
        warm(&state).await;
    }

    // A page cached for the household stays theirs.
    let (_, _, page) = feed(&state, MOVIES).await;
    assert_eq!(page["items"][0]["id"], "movie:tt0000001");
    assert_eq!(page["title"], "Lists: Secret Shelf");
    as_library_only(&state, async {
        let (_, _, page) = feed(&state, MOVIES).await;
        assert_eq!(page["items"], json!([]));
    })
    .await;
    assert_eq!(lists.count("/catalog/movie/top.json"), 1);
}

#[tokio::test]
async fn unknown_addon_feeds_are_bad_requests_and_reach_no_addon() {
    let (_root, state, lists) = brain(Some("https://lists.example.com/old/manifest.json")).await;
    for id in [
        "addoncat:lists:movie:nope",
        "addoncat:other:movie:top",
        "addoncat:lists:movie:..",
        "addoncat:lists:movie:best_wrestling",
        "addoncat:",
    ] {
        let (status, _, error) = feed(&state, id).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{id}");
        assert_eq!(error["error"], "unknown addon catalog feed", "{id}");
    }
    assert_eq!(lists.count(".json"), lists.count("/manifest.json"));
}

#[tokio::test]
async fn pages_of_the_old_url_are_dropped_and_never_served_for_the_new_one() {
    let (_root, state, lists) = brain(Some("https://lists.example.com/old/manifest.json")).await;
    let first = |page: &Value| page["items"][0]["id"].clone();
    let (_, _, page) = feed(&state, MOVIES).await;
    assert_eq!(first(&page), "movie:tt0000001");
    let (_, _, page) = feed(&state, MOVIES).await;
    assert_eq!(first(&page), "movie:tt0000001");
    assert_eq!(lists.count("/old/catalog/movie/top.json"), 1, "cached");

    let old = cached_pages(&state).await;
    assert_eq!(old.len(), 1);
    assert!(!old[0].contains("example.com"), "{old:?}");
    let old_row = state.db.kv_get(&old[0]).await.unwrap().unwrap();
    let (old_page, old_at) = state.cached_feed_page(&old[0]).unwrap();

    let repoint = |cfg: &str| AddonChange::Upsert {
        url: Some(format!("https://lists.example.com/{cfg}")),
        playback_links: false,
        name: None,
        timeout_ms: None,
        create_only: false,
        catalogs: None,
    };
    state.change_addon("lists", repoint("new"), true).unwrap();
    assert!(state.cached_feed_page(&old[0]).is_none(), "memory, at once");
    for _ in 0..200 {
        if cached_pages(&state).await.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        cached_pages(&state).await.is_empty(),
        "database, right after"
    );

    // A request that was still loading from the old URL finishes only now.
    state.db.kv_set(&old[0], &old_row).await.unwrap();
    state.remember_feed_page(&old[0], old_page, old_at);
    let (_, _, page) = feed(&state, MOVIES).await;
    assert_eq!(first(&page), "movie:tt0000002");
    let (_, _, page) = feed(&state, MOVIES).await;
    assert_eq!(first(&page), "movie:tt0000002");
    assert_eq!(lists.count("/new/catalog/movie/top.json"), 1);

    // Housekeeping collects that straggler and keeps the live page.
    let live = state.plugins.addon_catalog_sources();
    let prune = state.addon_feed_writes.prune(live);
    prune.run(&state.db).await.unwrap();
    let kept = cached_pages(&state).await;
    assert!(kept.len() == 1 && kept[0] != old[0], "{kept:?}");

    // An unrelated change keeps it too; removing the addon does not.
    let rename = AddonChange::Upsert {
        url: None,
        playback_links: false,
        name: Some("Renamed".into()),
        timeout_ms: None,
        create_only: false,
        catalogs: Some(vec!["movie:top".into()]),
    };
    state.change_addon("lists", rename, true).unwrap();
    assert!(state.cached_feed_page(&kept[0]).is_some());
    state
        .change_addon("lists", AddonChange::Remove, true)
        .unwrap();
    assert!(state.cached_feed_page(&kept[0]).is_none());
    assert_eq!(feed(&state, MOVIES).await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn added_checked_and_imported_addons_answer_with_their_catalogs() {
    let (_root, state, lists) = brain(None).await;
    let post = |value: Value| {
        let request = serde_json::from_value(value).unwrap();
        super::admin::update_addon(State(state.clone()), Ok(Json(request)))
    };
    let enabled = |addon: &velvet_proto::AddonInfo| -> Vec<(String, String, bool)> {
        addon
            .catalogs
            .iter()
            .map(|c| (c.key.clone(), c.section.clone(), c.enabled))
            .collect()
    };
    let row = |key: &str, section: &str, on: bool| (key.to_string(), section.to_string(), on);

    let added = post(json!({"url": "https://lists.example.com/old", "name": "Lists"}))
        .await
        .ok()
        .unwrap();
    assert_eq!(
        enabled(added.addon.as_ref().unwrap()),
        [
            row("movie:top", "movies", true),
            row("anime:cours", "anime", true)
        ]
    );
    assert_eq!(lists.count("/manifest.json"), 1, "one manifest fetch");
    assert_eq!(addon_shelves(&discovery(&state).await.2), [MOVIES, ANIME]);

    let saved = post(json!({"id": "lists", "catalogs": ["anime:cours"], "validate": false}))
        .await
        .ok()
        .unwrap();
    assert_eq!(
        enabled(saved.addon.as_ref().unwrap()),
        [
            row("movie:top", "movies", false),
            row("anime:cours", "anime", true)
        ]
    );
    // The choice survives a reload of secrets.toml.
    state.reload_secrets_from_disk().unwrap();
    assert_eq!(addon_shelves(&discovery(&state).await.2), [ANIME]);
    // So does saving the same addon again, also when it was written by hand
    // with its manifest path. Another URL has other shelves.
    let secrets = &state.config.secrets_path;
    let written = std::fs::read_to_string(secrets).unwrap();
    let by_hand = written.replace(".com/old", ".com/old/manifest.json");
    assert_ne!(by_hand, written);
    std::fs::write(secrets, by_hand).unwrap();
    state.reload_secrets_from_disk().unwrap();
    for (cfg, shelves) in [("old", &[ANIME][..]), ("new", &[MOVIES, ANIME])] {
        let url = format!("https://lists.example.com/{cfg}");
        let again = post(json!({"id": "lists", "url": url})).await;
        assert!(again.is_ok());
        assert_eq!(addon_shelves(&discovery(&state).await.2), shelves, "{cfg}");
    }
    for bad in [
        json!(["movie:.."]),
        json!(["top"]),
        json!(vec!["movie:a"; 33]),
    ] {
        let refused = post(json!({"id": "lists", "catalogs": bad, "validate": false})).await;
        assert_eq!(refused.err().unwrap().status(), StatusCode::BAD_REQUEST);
    }

    let request = serde_json::from_value(json!({"id": "lists"})).unwrap();
    let checked = super::admin::validate_addon(State(state.clone()), Ok(Json(request)))
        .await
        .ok()
        .unwrap();
    assert!(checked.valid);
    assert_eq!(checked.catalogs.as_ref().unwrap().len(), 2);

    let preview = serde_json::from_value(
        json!({"url": "https://manager.example.com", "api_key": "aio-key-0123456789"}),
    )
    .unwrap();
    let preview =
        super::setup_addon_import::preview_aiomanager(State(state.clone()), Ok(Json(preview)))
            .await
            .ok()
            .unwrap();
    let request = json!({"import_id": preview.import_id, "keys": [preview.items[0].key]});
    let request = serde_json::from_value(request).unwrap();
    let imported =
        super::setup_addon_import::import_aiomanager(State(state.clone()), Ok(Json(request)))
            .await
            .ok()
            .unwrap();
    assert_eq!(imported.imported_count, 1);
    let one = imported.results[0].addon.as_ref().unwrap();
    assert_eq!(one.catalogs.len(), 2);
    assert!(imported.addons.iter().all(|a| a.catalogs.len() == 2));
    assert_eq!(lists.count("/imported/manifest.json"), 1);
}

const OLD: &str = "https://lists.example.com/old/manifest.json";

/// Age every memoized catalog page past its TTL.
async fn expire(state: &BrainState) {
    for key in cached_pages(state).await {
        let (page, _) = state.cached_feed_page(&key).unwrap();
        let long_ago = chrono::Utc::now() - chrono::Duration::days(30);
        state.remember_feed_page(&key, page, long_ago);
    }
}

/// Wait until the background refresh of the page cached under `key` is over.
async fn refreshed(state: &BrainState, key: &str) {
    for _ in 0..500 {
        if state.try_begin_job(key).is_some() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the refresh never ended");
}

fn ids(page: &Value) -> Vec<&str> {
    let items = page["items"].as_array().unwrap();
    items.iter().map(|i| i["id"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn a_failure_keeps_the_last_page_and_an_empty_catalog_replaces_it() {
    let (_root, state, lists) = brain(Some(OLD)).await;
    assert_eq!(ids(&feed(&state, MOVIES).await.2), ["movie:tt0000001"]);
    let key = cached_pages(&state).await.remove(0);
    let row = state.db.kv_get(&key).await.unwrap();

    for (status, answer) in [
        (500, json!({})),
        (200, json!("<html>")),
        // Valid JSON that does not say what the catalog holds.
        (200, json!({})),
        (200, json!({"metas": null})),
        // Titles, but none that can be read or opened.
        (200, json!({"metas": [null]})),
        (
            200,
            json!({"metas": [{"name": "No id"}, 7, {"id": "junk"}]}),
        ),
        (
            200,
            json!({"metas": [{"id": "kitsu:404", "type": "anime", "name": "Unknown"}]}),
        ),
    ] {
        expire(&state).await;
        lists.catalog(status, answer.clone());
        let (code, _, page) = feed(&state, MOVIES).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(ids(&page), ["movie:tt0000001"], "{status} {answer}");
        refreshed(&state, &key).await;
        assert_eq!(state.db.kv_get(&key).await.unwrap(), row, "{answer}");
    }
    assert_eq!(lists.count("/catalog/movie/top.json"), 8);

    expire(&state).await;
    lists.catalog(200, json!({"metas": []}));
    feed(&state, MOVIES).await;
    refreshed(&state, &key).await;
    assert!(cached_pages(&state).await.is_empty());
    let (code, _, page) = feed(&state, MOVIES).await;
    assert_eq!(code, StatusCode::OK);
    assert!(ids(&page).is_empty());
    // The titles that were taken off the list stay gone.
    lists.catalog(500, json!({}));
    assert!(ids(&feed(&state, MOVIES).await.2).is_empty());
}

/// A page past its lifetime answers at once, whatever the addon does, and is
/// refreshed once behind it, under the same rules as any other read.
#[tokio::test]
async fn a_stale_page_is_served_while_it_refreshes() {
    let nine = json!({"metas": [{"id": "tt0000009", "type": "movie", "name": "Nine"}]});
    for toggled in [false, true] {
        let (_root, state, lists) = brain(Some(OLD)).await;
        feed(&state, MOVIES).await;
        let key = cached_pages(&state).await.remove(0);
        expire(&state).await;
        let hold = Arc::new(tokio::sync::Semaphore::new(0));
        lists.1.lock().unwrap().hold = Some(hold.clone());
        if !toggled {
            lists.catalog(200, nine.clone());
        }
        for _ in 0..3 {
            assert_eq!(ids(&feed(&state, MOVIES).await.2), ["movie:tt0000001"]);
        }
        while lists.count("/catalog/movie/top.json") < 2 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        if toggled {
            // Off and on again: what the refresh brings belongs to nobody.
            for keys in [&[][..], &["movie:top"]] {
                state.change_addon("lists", pick(keys), false).unwrap();
            }
        }
        hold.add_permits(1);
        refreshed(&state, &key).await;
        assert_eq!(lists.count("/catalog/movie/top.json"), 2, "one refresh");
        if toggled {
            while state.addon_feed_prune_pending() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            assert!(state.cached_feed_page(&key).is_none());
            assert!(cached_pages(&state).await.is_empty());
            lists.catalog(200, nine.clone());
        }
        assert_eq!(ids(&feed(&state, MOVIES).await.2), ["movie:tt0000009"]);
    }
}

/// Artwork URLs of a custom addon can carry its keys: neither a client nor the
/// catalog gets to see one. Titles Velvet knows keep the artwork they have,
/// and a film listed as `anime` is a film.
#[tokio::test]
async fn addon_artwork_is_proxied_and_never_replaces_what_a_title_has() {
    use velvet_proto::MediaKind;
    use velvet_proto::works::{EntityAlias, EntityKind, WorkDomain, WorkRecord};
    let (_root, state, lists) = brain(Some(OLD)).await;
    let own = state.deferred_artwork_record(
        velvet_artwork::ArtworkVariant::Poster,
        "https://art.example.com/own.jpg",
    );
    let (own, source) = own.unwrap();
    state.persist_artwork_sources(&[source]).await;
    let mut works = Vec::new();
    for (kitsu, entity, kind) in [
        ("1", EntityKind::Series, MediaKind::Anime),
        ("2", EntityKind::Movie, MediaKind::Movie),
    ] {
        let work = WorkRecord::new(entity, WorkDomain::Anime, "Known");
        let work_id = state.db.create_work(&work).await.unwrap();
        let alias = EntityAlias::new("kitsu", "anime", kitsu, work_id);
        state.db.upsert_alias(&alias).await.unwrap();
        let id = format!("work:{work_id}");
        let mut card = crate::connections::bare_item(id.clone(), kind, "Known".into());
        card.poster_path = Some(own.clone());
        state.db.upsert_catalog_item(&card).await.unwrap();
        works.push(id);
    }
    let known = |kitsu: &str| {
        json!({
            "id": kitsu, "type": "anime", "name": "Known",
            "poster": "https://art.example.com/ADDONKEY/known.jpg",
            "logo": "https://art.example.com/ADDONKEY/logo.png",
        })
    };
    lists.catalog(
        200,
        json!({"metas": [
            {
                "id": "tt0000001", "type": "movie", "name": "New",
                "poster": "https://art.example.com/ADDONKEY/poster.jpg",
                "background": "http://192.168.1.20/ADDONKEY/background.jpg",
            },
            known("kitsu:1"),
            known("kitsu:2"),
        ]}),
    );

    let proxied = |path: &Value| path.as_str().unwrap().starts_with("/api/v1/artwork/");
    for read in ["fetched", "cached"] {
        let (_, _, page) = feed(&state, ANIME).await;
        assert!(!page.to_string().contains("ADDONKEY"), "{read}: {page}");
        assert_eq!(
            ids(&page),
            ["movie:tt0000001", works[0].as_str(), works[1].as_str()]
        );
        let items = page["items"].as_array().unwrap();
        assert!(proxied(&items[0]["poster_path"]), "{read}");
        assert_eq!(items[0]["backdrop_path"], Value::Null, "not fetchable");
        for (item, kind) in items[1..].iter().zip(["anime", "movie"]) {
            assert_eq!(item["kind"], kind, "{read}");
            assert_eq!(item["poster_path"], own, "{read}");
            assert!(proxied(&item["clearlogo_path"]), "{read}");
        }
    }
    for id in ["movie:tt0000001", &works[0], &works[1]] {
        let row = state.db.get_catalog_item(id).await.unwrap().unwrap();
        let row = serde_json::to_string(&row).unwrap();
        assert!(!row.contains("ADDONKEY"), "{row}");
        assert!(!media(&state, id).await.1.to_string().contains("ADDONKEY"));
    }
    let key = cached_pages(&state).await.remove(0);
    let row = state.db.kv_get(&key).await.unwrap().unwrap();
    assert!(!row.contains("ADDONKEY"), "{row}");
}

/// Pages and catalog rows written before addon artwork was proxied hold the
/// addon's own URLs. Neither a read nor a merge hands one on.
#[tokio::test]
async fn raw_artwork_stored_earlier_never_reaches_a_client() {
    let (_root, state, lists) = brain(Some(OLD)).await;
    let metas = json!({"metas": [
        {"id": "tt0000001", "type": "movie", "name": "One"},
        {"id": "tmdb:5", "type": "movie", "name": "Five"},
    ]});
    lists.catalog(200, metas.clone());
    feed(&state, MOVIES).await;
    let key = cached_pages(&state).await.remove(0);
    let poison = |id: &str, background: &str| {
        let kind = velvet_proto::MediaKind::Movie;
        let mut card = crate::connections::bare_item(id.into(), kind, "Old".into());
        card.ids.tmdb = velvet_db::parse_tmdb_media_id(id);
        card.poster_path = Some("https://art.example.com/ADDONKEY/poster.jpg".into());
        card.backdrop_path = Some(background.into());
        card
    };
    // One URL the Brain can fetch, and some it would not.
    let cards = [
        poison("movie:tt0000001", "HTTPS:art.example.com/ADDONKEY/b.jpg"),
        poison("movie:5", "http://192.168.1.20/ADDONKEY/b.jpg"),
    ];
    let row = json!({"has_more": false, "items": cards}).to_string();
    let poison_all = async || {
        for card in &cards {
            state.db.upsert_catalog_item(card).await.unwrap();
        }
        state.db.kv_set(&key, &row).await.unwrap();
        // Restarted: only the durable copies are left.
        state.forget_feed_page(&key);
    };

    poison_all().await;
    lists.catalog(500, json!({}));
    let (code, _, page) = feed(&state, MOVIES).await;
    assert_eq!(code, StatusCode::OK);
    assert!(!page.to_string().contains("ADDONKEY"), "{page}");
    // Nothing has rewritten the rows, and every screen reads them.
    for card in &cards {
        let (code, details) = media(&state, &card.id).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(details["title"], "Old");
        assert!(!details.to_string().contains("ADDONKEY"), "{details}");
        let saved = state.db.set_saved(&card.id, card.kind, "Old", None, true);
        saved.await.unwrap();
    }
    let (_, _, saved) = feed(&state, "saved_all").await;
    assert_eq!(saved["items"].as_array().unwrap().len(), 2, "{saved}");
    assert!(!saved.to_string().contains("ADDONKEY"), "{saved}");

    poison_all().await;
    lists.catalog(200, metas);
    for read in ["fetched", "cached"] {
        let (_, _, page) = feed(&state, MOVIES).await;
        assert_eq!(ids(&page), ["movie:tt0000001", "movie:5"], "{read}");
        assert!(!page.to_string().contains("ADDONKEY"), "{read}: {page}");
        // What a known title showed is still shown, by way of the Brain.
        let poster = page["items"][1]["poster_path"].as_str().unwrap();
        assert!(poster.starts_with("/api/v1/artwork/"), "{poster}");
        assert!(state.artwork_path_is_live(poster).await);
    }
    for id in ["movie:tt0000001", "movie:5"] {
        let row = state.db.get_catalog_item(id).await.unwrap().unwrap();
        let row = serde_json::to_string(&row).unwrap();
        assert!(!row.contains("ADDONKEY"), "{row}");
        assert!(!media(&state, id).await.1.to_string().contains("ADDONKEY"));
    }
    let row = state.db.kv_get(&key).await.unwrap().unwrap();
    assert!(!row.contains("ADDONKEY"), "{row}");
}

/// Without prewarmed artwork the built-in catalogs' own URLs are what a card
/// shows, on native pages and in details. Only addon URLs next to them go.
#[tokio::test]
async fn native_artwork_survives_next_to_raw_addon_artwork() {
    let (_root, state, _lists) = brain(None).await;
    const TMDB: &str = "https://image.tmdb.org/t/p/w500/poster.jpg";
    const ANILIST: &str = "https://s4.anilist.co/file/banner.jpg";
    let kind = velvet_proto::MediaKind::Movie;
    let mut card = crate::connections::bare_item("movie:5".into(), kind, "Five".into());
    card.ids.tmdb = Some(5);
    card.poster_path = Some(TMDB.into());
    card.backdrop_path = Some(ANILIST.into());
    card.landscape_path = Some("https://image.tmdb.org.example.com/ADDONKEY/l.jpg".into());
    card.clearlogo_path = Some("https://art.example.com/ADDONKEY/logo.png".into());
    state.db.upsert_catalog_item(&card).await.unwrap();
    let key = format!(
        "{}:trending_movies:1",
        crate::series::FEED_PAGE_CACHE_VERSION
    );
    let row = json!({"has_more": false, "items": [card]}).to_string();
    state.db.kv_set(&key, &row).await.unwrap();

    let (_, details) = media(&state, "movie:5").await;
    let (_, _, page) = feed(&state, "trending_movies").await;
    for shown in [&details, &page["items"][0]] {
        assert_eq!(shown["poster_path"], TMDB, "{shown}");
        assert_eq!(shown["backdrop_path"], ANILIST, "{shown}");
        assert!(!shown.to_string().contains("ADDONKEY"), "{shown}");
    }
}

/// The addon is edited after its answer was read, while the artwork of that
/// answer is still being worked on.
#[tokio::test]
async fn an_edit_during_artwork_processing_leaves_nothing_to_inherit() {
    let (_root, state, lists) = brain(Some(OLD)).await;
    warm(&state).await;
    let lookup = state.plugins.addon_catalog_feed(MOVIES).await;
    let velvet_plugins::AddonCatalogLookup::Found(shelf) = lookup else {
        panic!("no shelf");
    };
    let kind = velvet_proto::MediaKind::Movie;
    let mut card = crate::connections::bare_item("movie:tt0000002".into(), kind, "Two".into());
    card.poster_path = Some("https://art.example.com/ADDONKEY/poster.jpg".into());
    let mappings = async || {
        let keys = state.db.kv_keys_with_prefix("artwork:src:").await;
        keys.unwrap().len()
    };

    let repoint = AddonChange::Upsert {
        url: Some("https://lists.example.com/new/manifest.json".into()),
        playback_links: false,
        name: None,
        timeout_ms: None,
        create_only: false,
        catalogs: None,
    };
    state.change_addon("lists", repoint, false).unwrap();
    let now = chrono::Utc::now();
    let settled = crate::series::settle_addon_items(&state, MOVIES, &shelf, vec![card], now);
    assert!(settled.await.is_err());
    assert_eq!(mappings().await, 0);
    let row = state.db.get_catalog_item("movie:tt0000002").await.unwrap();
    assert!(row.is_none(), "{row:?}");
    assert!(state.pending_artwork.lock().unwrap().is_empty());

    // The replacement lists the same title, without artwork.
    let (_, _, page) = feed(&state, MOVIES).await;
    assert_eq!(ids(&page), ["movie:tt0000002"]);
    assert_eq!(page["items"][0]["poster_path"], Value::Null, "{page}");
    assert_eq!(mappings().await, 0);
    assert_eq!(lists.count("/new/catalog/movie/top.json"), 1);
}

/// Anime shelves of an addon show the scores the native ones show.
#[tokio::test]
async fn an_addon_anime_shelf_leaves_ratings_to_the_crosswalk() {
    let (_root, state, lists) = brain(Some(OLD)).await;
    lists.catalog(
        200,
        json!({"metas": [{"id": "tmdb:77", "type": "anime", "name": "Cours", "imdbRating": "8.1"}]}),
    );
    let (_, _, page) = feed(&state, ANIME).await;
    assert_eq!(ids(&page), ["anime:77"]);
    assert_eq!(page["items"][0]["rating"], Value::Null, "{page}");
    assert_eq!(page["items"][0]["rating_source"], "anilist");
}

/// Once AniList is known not to list a title, a TMDb vote takes over. What the
/// addon calls `imdbRating` is none, and is not labelled as one.
#[tokio::test]
async fn an_addons_imdb_rating_is_never_labelled_as_tmdbs() {
    let (_root, state, lists) = brain(Some(OLD)).await;
    for tmdb in [77, 78] {
        let key = format!("anime:xwalk:tmdb:{tmdb}");
        state.db.kv_set(&key, "none").await.unwrap();
    }
    let kind = velvet_proto::MediaKind::Anime;
    let mut voted = crate::connections::bare_item("anime:78".into(), kind, "Voted".into());
    voted.ids.tmdb = Some(78);
    voted.rating = Some(7.2);
    voted.rating_source = Some(velvet_proto::RatingSource::Tmdb);
    state.db.upsert_catalog_item(&voted).await.unwrap();
    lists.catalog(
        200,
        json!({"metas": [
            {"id": "tmdb:77", "type": "anime", "name": "Cours", "imdbRating": "8.5"},
            {"id": "tmdb:78", "type": "anime", "name": "Voted", "imdbRating": "8.5"},
        ]}),
    );
    for read in ["fetched", "cached"] {
        let (_, _, page) = feed(&state, ANIME).await;
        assert_eq!(page["items"][0]["rating"], 8.5, "{read}");
        assert_eq!(page["items"][0]["rating_source"], Value::Null, "{read}");
        let vote = page["items"][1]["rating"].as_f64().unwrap();
        assert!((vote - 7.2).abs() < 0.01, "{read}: {vote}");
        assert_eq!(page["items"][1]["rating_source"], "tmdb", "{read}");
    }
}

/// Kitsu entries become `work:<id>` cards, which have no TMDb id to look the
/// AniList score up by. It is read anew on every visit.
#[tokio::test]
async fn kitsu_cards_show_the_live_anilist_score_of_their_work() {
    let (_root, state, lists) = brain(Some(OLD)).await;
    let rate = async |rating: f32| {
        let work = serde_json::from_value(json!({
            "ids": {"anilist": 84}, "kind": "cour", "domain": "anime",
            "title": "Cour", "rating": rating, "confidence": 1.0
        }));
        let evidence = [work.unwrap()];
        let import = state.db.import_evidence("anilist", &evidence, &[], &[]);
        import.await.unwrap();
    };
    rate(8.6).await;
    let work_id = state.db.resolve_work_id("anilist", "anime", "84", None);
    let work_id = work_id.await.unwrap().unwrap();
    let alias = velvet_proto::EntityAlias::new("kitsu", "anime", "1", work_id);
    state.db.upsert_alias(&alias).await.unwrap();
    lists.catalog(
        200,
        json!({"metas": [{"id": "kitsu:1", "type": "anime", "name": "Cour", "imdbRating": "5.0"}]}),
    );
    for rating in [8.6, 9.1] {
        rate(rating).await;
        let (_, _, page) = feed(&state, ANIME).await;
        assert_eq!(ids(&page), [format!("work:{work_id}")]);
        let shown = page["items"][0]["rating"].as_f64().unwrap();
        assert!((shown - f64::from(rating)).abs() < 0.01, "{shown}");
        assert_eq!(page["items"][0]["rating_source"], "anilist");
    }
    assert_eq!(lists.count("/catalog/anime/cours.json"), 1);
}

fn pick(keys: &[&str]) -> AddonChange {
    AddonChange::Upsert {
        url: None,
        playback_links: false,
        name: None,
        timeout_ms: None,
        create_only: false,
        catalogs: Some(keys.iter().map(|k| k.to_string()).collect()),
    }
}

#[tokio::test]
async fn switched_off_shelves_never_come_back_from_a_cache() {
    let (_root, state, lists) = brain(Some(OLD)).await;
    feed(&state, MOVIES).await;
    feed(&state, ANIME).await;
    let cached = cached_pages(&state).await;
    assert_eq!(cached.len(), 2);

    // Off and on again, with the durable copy still being deleted.
    let change = |keys: &[&str]| state.change_addon("lists", pick(keys), false).unwrap();
    change(&["anime:cours"]);
    assert_eq!(feed(&state, MOVIES).await.0, StatusCode::BAD_REQUEST);
    lists.catalog(
        200,
        json!({"metas": [{"id": "tt0000009", "type": "movie", "name": "Nine"}]}),
    );
    change(&["anime:cours", "movie:top"]);
    assert_eq!(ids(&feed(&state, MOVIES).await.2), ["movie:tt0000009"]);
    // The shelf nobody touched kept its page.
    let anime = cached.iter().find(|key| key.contains(ANIME)).unwrap();
    assert!(state.cached_feed_page(anime).is_some());
    assert_eq!(lists.count("/catalog/anime/cours.json"), 1);
}

#[tokio::test]
async fn a_late_deletion_spares_what_the_shelf_published_since() {
    let (_root, state, lists) = brain(Some(OLD)).await;
    feed(&state, MOVIES).await;
    let key = cached_pages(&state).await.remove(0);
    let row = |state: Arc<BrainState>, key: String| async move { state.db.kv_get(&key).await };

    // Switched off: this deletion is decided now, but gets to run only later.
    state.change_addon("lists", pick(&[]), false).unwrap();
    let off = state.plugins.addon_catalog_sources();
    let late = state.addon_feed_writes.prune(off.clone());
    while state.addon_feed_prune_pending() {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(cached_pages(&state).await.is_empty());

    lists.catalog(
        200,
        json!({"metas": [{"id": "tt0000009", "type": "movie", "name": "Nine"}]}),
    );
    state
        .change_addon("lists", pick(&["movie:top"]), false)
        .unwrap();
    assert_eq!(ids(&feed(&state, MOVIES).await.2), ["movie:tt0000009"]);
    let fresh = row(state.clone(), key.clone()).await.unwrap().unwrap();
    late.run(&state.db).await.unwrap();
    let kept = row(state.clone(), key.clone()).await.unwrap();
    assert_eq!(kept.as_deref(), Some(fresh.as_str()));

    // One decided after that page was published does delete it.
    let next = state.addon_feed_writes.prune(off);
    next.run(&state.db).await.unwrap();
    assert_eq!(row(state.clone(), key).await.unwrap(), None);
}

#[tokio::test]
async fn an_answer_to_an_older_configuration_is_never_cached_or_shown() {
    let add_back = || AddonChange::Upsert {
        url: Some(OLD.into()),
        playback_links: false,
        name: Some("Lists".into()),
        timeout_ms: None,
        create_only: false,
        catalogs: None,
    };
    for changes in [
        vec![pick(&[])],
        vec![pick(&[]), pick(&["movie:top"])],
        vec![AddonChange::Remove],
        // The same URL again is still a new addon.
        vec![AddonChange::Remove, add_back()],
    ] {
        let (_root, state, lists) = brain(Some(OLD)).await;
        warm(&state).await;
        let hold = Arc::new(tokio::sync::Semaphore::new(0));
        lists.1.lock().unwrap().hold = Some(hold.clone());
        let slow = tokio::spawn({
            let state = state.clone();
            async move { feed(&state, MOVIES).await }
        });
        while lists.count("/catalog/movie/top.json") == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let offered = changes.len() == 2;
        for change in changes {
            state.change_addon("lists", change, false).unwrap();
        }
        lists.catalog(
            200,
            json!({"metas": [{"id": "tt0000009", "type": "movie", "name": "Nine"}]}),
        );
        hold.add_permits(1);
        // The request that was under way gets the shelf as it is now.
        let caught = slow.await.unwrap();
        for (code, _, page) in [caught, feed(&state, MOVIES).await] {
            if offered {
                assert_eq!(ids(&page), ["movie:tt0000009"]);
            } else {
                assert_eq!(code, StatusCode::BAD_REQUEST);
            }
        }
        for key in cached_pages(&state).await {
            let row = state.db.kv_get(&key).await.unwrap().unwrap();
            assert!(offered && !row.contains("tt0000001"), "{row}");
        }
    }
}

/// How many steps a task may take before Tokio makes it yield.
async fn task_budget() -> usize {
    tokio::task::yield_now().await;
    let mut budget = 0;
    while futures::poll!(std::pin::pin!(tokio::task::consume_budget())).is_ready() {
        budget += 1;
    }
    budget
}

/// Leave this task only `left` steps of its `budget`.
async fn spend_budget(budget: usize, left: usize) {
    tokio::task::yield_now().await;
    for _ in left..budget {
        tokio::task::consume_budget().await;
    }
}

/// The addon is edited at any point where reading the durable page can yield,
/// the one where SQLite is about to be asked included.
#[tokio::test]
async fn a_cached_page_read_during_an_addon_edit_is_not_served() {
    let budget = task_budget().await;
    let mut interrupted = 0;
    for left in 0..8 {
        let (_root, state, lists) = brain(Some(OLD)).await;
        assert_eq!(ids(&feed(&state, MOVIES).await.2), ["movie:tt0000001"]);
        // Restarted: only the durable copy is left, and it is fresh.
        state.forget_feed_page(&cached_pages(&state).await[0]);
        lists.catalog(
            200,
            json!({"metas": [{"id": "tt0000009", "type": "movie", "name": "Nine"}]}),
        );

        let mut read = std::pin::pin!(feed(&state, MOVIES));
        spend_budget(budget, left).await;
        if let std::task::Poll::Ready((_, _, page)) = futures::poll!(read.as_mut()) {
            assert_eq!(ids(&page), ["movie:tt0000001"], "nothing was edited");
            continue;
        }
        interrupted += 1;
        for keys in [&[][..], &["movie:top"]] {
            state.change_addon("lists", pick(keys), false).unwrap();
        }
        assert_eq!(ids(&read.await.2), ["movie:tt0000009"], "{left} steps in");
    }
    assert!(interrupted > 1, "{interrupted}");
}

/// The same while the manifest is down, where only the durable page is left:
/// switching the shelf off dropped it, and switching it on does not undo that.
#[tokio::test]
async fn a_shelf_toggled_during_a_cached_read_with_its_manifest_down_is_empty() {
    let (_root, before, _) = brain(Some(OLD)).await;
    feed(&before, MOVIES).await;
    let key = cached_pages(&before).await.remove(0);
    let row = before.db.kv_get(&key).await.unwrap().unwrap();

    let budget = task_budget().await;
    let mut interrupted = 0;
    for left in 0..8 {
        let (_root, state, lists) = brain(Some(OLD)).await;
        lists.manifest(503, json!({}));
        state.db.kv_set(&key, &row).await.unwrap();
        // The failed manifest is remembered, so the next read only waits for
        // the durable page.
        assert_eq!(ids(&feed(&state, MOVIES).await.2), ["movie:tt0000001"]);

        let mut read = std::pin::pin!(feed(&state, MOVIES));
        spend_budget(budget, left).await;
        if let std::task::Poll::Ready((_, _, page)) = futures::poll!(read.as_mut()) {
            assert_eq!(ids(&page), ["movie:tt0000001"], "nothing was edited");
            continue;
        }
        interrupted += 1;
        for keys in [&[][..], &["movie:top"]] {
            state.change_addon("lists", pick(keys), false).unwrap();
        }
        let (code, _, page) = read.await;
        assert_eq!(code, StatusCode::OK);
        assert!(ids(&page).is_empty(), "{left} steps in: {page}");
        assert_eq!(lists.count("/catalog/movie/top.json"), 0);
    }
    assert!(interrupted > 1, "{interrupted}");
}

#[tokio::test]
async fn a_shelf_whose_manifest_is_down_shows_its_last_page_or_none() {
    let (_root, before, _) = brain(Some(OLD)).await;
    feed(&before, MOVIES).await;
    let key = cached_pages(&before).await.remove(0);
    let row = before.db.kv_get(&key).await.unwrap().unwrap();

    // The brain restarted, and the addon is offline.
    let (_root, state, lists) = brain(Some(OLD)).await;
    lists.manifest(503, json!({}));
    let (code, cache, page) = feed(&state, MOVIES).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(cache.as_deref(), Some(NEVER_STORED));
    assert!(ids(&page).is_empty());
    assert_eq!(page["title"], "Lists");
    assert_eq!(page["section"], "movies");
    assert_eq!(page["has_more"], false);
    state.db.kv_set(&key, &row).await.unwrap();
    assert_eq!(ids(&feed(&state, MOVIES).await.2), ["movie:tt0000001"]);
    assert_eq!(lists.count("/catalog/movie/top.json"), 0);

    // What the manifest is not needed for is still refused.
    for unknown in ["addoncat:other:movie:top", "addoncat:lists:channel:top"] {
        assert_eq!(feed(&state, unknown).await.0, StatusCode::BAD_REQUEST);
    }
    let only_anime = pick(&["anime:cours"]);
    state.change_addon("lists", only_anime, false).unwrap();
    assert_eq!(feed(&state, MOVIES).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(feed(&state, ANIME).await.0, StatusCode::OK);
}

#[tokio::test]
async fn a_page_lists_every_title_once() {
    use velvet_proto::works::{EntityAlias, EntityKind, WorkDomain, WorkRecord};
    let (_root, state, lists) = brain(Some(OLD)).await;
    let work = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "One cour");
    let work_id = state.db.create_work(&work).await.unwrap();
    for kitsu in ["11", "12"] {
        let alias = EntityAlias::new("kitsu", "anime", kitsu, work_id);
        state.db.upsert_alias(&alias).await.unwrap();
    }
    lists.catalog(
        200,
        json!({"metas": [
            {"id": "tt0000001", "type": "movie", "name": "First"},
            {"id": "kitsu:11", "type": "anime", "name": "One cour"},
            {"id": "tt0000001", "type": "movie", "name": "Again"},
            {"id": "kitsu:12", "type": "anime", "name": "One cour"},
            {"id": "tmdb:7", "type": "movie", "name": "Seven"},
        ]}),
    );
    let work_card = format!("work:{work_id}");
    let expected = ["movie:tt0000001", work_card.as_str(), "movie:7"];
    // Fetched, then from the cache.
    for _ in 0..2 {
        let (_, _, page) = feed(&state, MOVIES).await;
        assert_eq!(ids(&page), expected);
        assert_eq!(page["items"][0]["title"], "First");
    }
}

#[tokio::test]
async fn checking_an_addon_that_dropped_its_catalogs_says_so() {
    let (_root, state, lists) = brain(Some(OLD)).await;
    warm(&state).await;
    let check = || async {
        let request = serde_json::from_value(json!({"id": "lists"})).unwrap();
        let reply = super::admin::validate_addon(State(state.clone()), Ok(Json(request)));
        serde_json::to_value(reply.await.ok().unwrap().0).unwrap()
    };
    lists.manifest(503, json!({}));
    let down = check().await;
    assert_eq!(down["valid"], false);
    assert_eq!(down.get("catalogs"), None, "a failed check knows nothing");
    lists.manifest(
        200,
        json!({"id": "lists", "resources": ["catalog"], "catalogs": []}),
    );
    let empty = check().await;
    assert_eq!(empty["valid"], true);
    assert_eq!(empty["catalogs"], json!([]));
}

/// A TMDb that knows one show and one film by IMDb id, and logs its requests.
async fn fake_tmdb() -> (String, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
        let path = uri.path().to_string();
        log.lock().unwrap().push(path.clone());
        async move {
            Json(match path.as_str() {
                "/find/tt0944947" => json!({"movie_results": [], "tv_results": [{"id": 1399}]}),
                "/find/tt0133093" => json!({"movie_results": [{"id": 603}], "tv_results": []}),
                "/tv/1399" => json!({"name": "Thrones", "seasons": [
                    {"season_number": 1, "episode_count": 2, "name": "Season 1"},
                    {"season_number": 2, "episode_count": 1, "name": "Season 2"},
                ]}),
                "/tv/1399/season/1" => json!({"name": "Season 1", "episodes": [
                    {"season_number": 1, "episode_number": 1, "name": "Winter"},
                    {"season_number": 1, "episode_number": 2, "name": "Kingsroad"},
                ]}),
                "/tv/1399/season/2" => json!({"name": "Season 2", "episodes": [
                    {"season_number": 2, "episode_number": 1, "name": "North"},
                ]}),
                _ => json!({"movie_results": [], "tv_results": []}),
            })
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, seen)
}

async fn series(state: &Arc<BrainState>, id: &str) -> (StatusCode, Value) {
    let reply = super::series_detail(
        axum::extract::Query(Default::default()),
        State(state.clone()),
        HeaderMap::new(),
        AxumPath(id.into()),
    );
    let (status, _, json) = body(reply.await.into_response()).await;
    (status, json)
}

async fn season(state: &Arc<BrainState>, id: &str, season: u16) -> (StatusCode, Value) {
    let reply = super::season_episodes(
        axum::extract::Query(Default::default()),
        State(state.clone()),
        AxumPath((id.into(), season)),
    );
    let (status, _, json) = body(reply.await.into_response()).await;
    (status, json)
}

async fn media(state: &Arc<BrainState>, id: &str) -> (StatusCode, Value) {
    let reply = super::media_detail(State(state.clone()), HeaderMap::new(), AxumPath(id.into()));
    let (status, _, json) = body(reply.await.into_response()).await;
    (status, json)
}

fn imdb_shelf(lists: &Lists) {
    lists.catalog(
        200,
        json!({"metas": [
            {"id": "tt0944947", "type": "series", "name": "Thrones"},
            {"id": "tt0133093", "type": "movie", "name": "Matrix"},
            {"id": "tt9999999", "type": "series", "name": "Nobody knows"},
        ]}),
    );
}

#[tokio::test]
async fn imdb_only_cards_open_with_episodes_and_then_carry_their_tmdb_id() {
    let (tmdb, asked) = fake_tmdb().await;
    let (_root, state, lists) = brain_with_tmdb(Some(OLD), Some(tmdb)).await;
    imdb_shelf(&lists);
    let (_, _, page) = feed(&state, MOVIES).await;
    assert_eq!(
        ids(&page),
        ["series:tt0944947", "movie:tt0133093", "series:tt9999999"],
        "a cold shelf does not wait for lookups"
    );

    let (status, detail) = series(&state, "tt0944947").await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["item"]["id"], "series:1399");
    assert_eq!(detail["item"]["ids"]["tmdb"], 1399);
    assert_eq!(detail["item"]["ids"]["imdb"], "tt0944947");
    assert_eq!(detail["item"]["title"], "Thrones");
    assert_eq!(detail["seasons"].as_array().unwrap().len(), 2);
    assert_eq!(detail["episodes"][1]["title"], "Kingsroad");
    let (status, second) = season(&state, "tt0944947", 2).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(second["tmdb_id"], 1399);
    assert_eq!(second["episodes"][0]["title"], "North");

    let (status, film) = media(&state, "movie:tt0133093").await;
    assert_eq!(status, StatusCode::OK, "{film}");
    assert_eq!(film["id"], "movie:603");
    assert_eq!(film["ids"]["imdb"], "tt0133093");

    // The next visit shows TMDb ids, and progress saved from the old card is
    // on the new one.
    let progress = velvet_proto::WatchProgress {
        media_id: "movie:tt0133093".into(),
        kind: velvet_proto::MediaKind::Movie,
        title: "Matrix".into(),
        season: None,
        episode: None,
        position_secs: 600.0,
        duration_secs: Some(6000.0),
        percent: 10.0,
        watched: false,
        last_played: chrono::Utc::now(),
    };
    state.upsert_progress(progress).await.unwrap();
    let (_, _, page) = feed(&state, MOVIES).await;
    assert_eq!(ids(&page), ["series:1399", "movie:603", "series:tt9999999"]);
    assert_eq!(page["items"][1]["progress"]["percent"], 10.0);
    assert_eq!(series(&state, "1399x").await.0, StatusCode::BAD_REQUEST);

    // The background pass covers the rest, and does not repeat itself.
    let unknown = || {
        let asked = asked.lock().unwrap();
        asked.iter().filter(|p| *p == "/find/tt9999999").count()
    };
    for _ in 0..200 {
        let miss = state.db.kv_get("imdb-miss:series:tt9999999").await.unwrap();
        if miss.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(unknown(), 1);
    assert_eq!(
        crate::imdb::resolve_media_id(&state, "series:tt9999999").await,
        None
    );
    assert_eq!(unknown(), 1);
}

/// Learning a card's TMDb id merges it into the title TMDb means: the addon's
/// artwork must not take the place of what that title already shows.
#[tokio::test]
async fn a_title_keeps_its_artwork_when_an_addon_card_turns_out_to_be_it() {
    let (tmdb, _) = fake_tmdb().await;
    let (_root, state, lists) = brain_with_tmdb(Some(OLD), Some(tmdb)).await;
    let own = state.deferred_artwork_record(
        velvet_artwork::ArtworkVariant::Poster,
        "https://image.tmdb.org/t/p/w500/own.jpg",
    );
    let (own, source) = own.unwrap();
    state.persist_artwork_sources(&[source]).await;
    let kind = velvet_proto::MediaKind::Movie;
    let mut card = crate::connections::bare_item("movie:603".into(), kind, "The Matrix".into());
    card.ids.tmdb = Some(603);
    card.poster_path = Some(own.clone());
    state.db.upsert_catalog_item(&card).await.unwrap();

    // Addons list films as `anime` too.
    lists.catalog(
        200,
        json!({"metas": [{
            "id": "tt0133093", "type": "anime", "name": "Matrix",
            "poster": "https://art.example.com/ADDONKEY/poster.jpg",
            "background": "https://art.example.com/ADDONKEY/background.jpg",
        }]}),
    );
    feed(&state, ANIME).await;
    let found = crate::imdb::resolve_media_id(&state, "anime:tt0133093").await;
    assert_eq!(found.as_deref(), Some("movie:603"));
    let row = state.db.get_catalog_item("movie:603").await.unwrap();
    let row = row.unwrap();
    assert_eq!(row.kind, kind);
    assert_eq!(row.poster_path, Some(own));
    let backdrop = row.backdrop_path.unwrap();
    assert!(backdrop.starts_with("/api/v1/artwork/"), "{backdrop}");
    let (_, _, page) = feed(&state, ANIME).await;
    assert_eq!(ids(&page), ["movie:603"]);
    assert_eq!(page["items"][0]["kind"], "movie");
}

/// The same for a page that was cached before the id was learned: the card
/// takes the artwork of the title along with its id, and keeps the addon's
/// where that title has none.
#[tokio::test]
async fn a_cached_card_takes_the_artwork_of_the_title_it_turns_out_to_be() {
    let (tmdb, _) = fake_tmdb().await;
    let (_root, state, lists) = brain_with_tmdb(Some(OLD), Some(tmdb)).await;
    lists.catalog(
        200,
        json!({"metas": [{
            "id": "tt9999999", "type": "movie", "name": "Film",
            "poster": "https://art.example.com/ADDONKEY/poster.jpg",
            "background": "https://art.example.com/ADDONKEY/background.jpg",
            "logo": "https://art.example.com/ADDONKEY/logo.png",
        }]}),
    );
    let (_, _, before) = feed(&state, MOVIES).await;
    assert_eq!(ids(&before), ["movie:tt9999999"]);
    let before = &before["items"][0];

    let kind = velvet_proto::MediaKind::Movie;
    let mut card = crate::connections::bare_item("movie:9".into(), kind, "Film".into());
    card.ids.tmdb = Some(9);
    card.ids.imdb = Some("tt9999999".into());
    card.poster_has_title = false;
    let mut own = Vec::new();
    for (variant, field) in [
        (
            velvet_artwork::ArtworkVariant::Poster,
            &mut card.poster_path,
        ),
        (
            velvet_artwork::ArtworkVariant::Backdrop,
            &mut card.backdrop_path,
        ),
    ] {
        let url = "https://image.tmdb.org/t/p/w500/own.jpg";
        let (path, source) = state.deferred_artwork_record(variant, url).unwrap();
        state.persist_artwork_sources(&[source]).await;
        *field = Some(path.clone());
        own.push(path);
    }
    state.db.upsert_catalog_item(&card).await.unwrap();

    let (_, _, after) = feed(&state, MOVIES).await;
    assert_eq!(ids(&after), ["movie:9"]);
    assert_eq!(lists.count("/catalog/movie/top.json"), 1, "still cached");
    let after = &after["items"][0];
    assert_eq!(after["poster_path"], own[0]);
    assert_eq!(after["poster_has_title"], false);
    assert_eq!(after["backdrop_path"], own[1]);
    assert_eq!(after["clearlogo_path"], before["clearlogo_path"]);
    assert!(after["clearlogo_path"].is_string());
}

#[tokio::test]
async fn ids_the_catalog_already_knows_need_no_lookup() {
    let (tmdb, asked) = fake_tmdb().await;
    let (_root, state, lists) = brain_with_tmdb(Some(OLD), Some(tmdb)).await;
    let known = json!({
        "id": "anime:77", "ids": {"tmdb": 77, "imdb": "tt9999999", "trakt": null},
        "kind": "anime", "title": "Known", "overview": "", "genres": [],
        "palette": velvet_proto::AdaptivePalette::default()
    });
    let known: velvet_proto::MediaItem = serde_json::from_value(known).unwrap();
    state.db.upsert_catalog_item(&known).await.unwrap();
    lists.catalog(
        200,
        json!({"metas": [
            {"id": "tt9999999", "type": "series", "name": "Known"},
            {"id": "tmdb:77", "type": "series", "name": "The same show"},
        ]}),
    );
    let (_, _, page) = feed(&state, MOVIES).await;
    assert_eq!(ids(&page), ["series:77"]);
    assert_eq!(page["items"][0]["ids"]["imdb"], "tt9999999");
    let asked = asked.lock().unwrap();
    assert!(asked.iter().all(|p| !p.starts_with("/find/")), "{asked:?}");
}

#[tokio::test]
async fn without_tmdb_imdb_only_shows_list_cinemetas_episodes() {
    let (_root, state, lists) = brain(Some(OLD)).await;
    imdb_shelf(&lists);
    feed(&state, MOVIES).await;
    let episodes = r#"[{"s":1,"e":2,"n":"Two","d":"2020-01-08"},{"s":1,"e":1,"n":"One","d":"2020-01-01"},{"s":2,"e":1}]"#;
    for (imdb, listed) in [("tt0944947", episodes), ("tt9999999", "[]")] {
        let key = format!("cinemeta:series:{imdb}");
        state.db.kv_set(&key, listed).await.unwrap();
    }

    let (status, detail) = series(&state, "tt0944947").await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["item"]["id"], "series:tt0944947");
    assert_eq!(detail["item"]["ids"]["tmdb"], Value::Null);
    assert_eq!(detail["seasons"].as_array().unwrap().len(), 2);
    assert_eq!(detail["episodes"][0]["title"], "One");
    assert_eq!(detail["episodes"][1]["title"], "Two");
    let (_, second) = season(&state, "tt0944947", 2).await;
    assert_eq!(second["media_id"], "series:tt0944947");
    assert_eq!(second["episodes"][0]["title"], "Episode 1");

    // A season can be marked watched, and says so.
    let mark = json!({
        "media_id": "series:tt0944947", "kind": "series", "title": "Thrones",
        "scope": "season", "season": 1, "watched": true
    });
    let mark = serde_json::from_value(mark).unwrap();
    assert!(crate::watched::mark(&state, mark).await.is_ok());
    let (_, detail) = series(&state, "tt0944947").await;
    assert_eq!(detail["seasons"][0]["watched_count"], 2);

    // Nothing lists this one: a clear answer, with the way out.
    let (status, none) = series(&state, "tt9999999").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(none["code"], "NO_EPISODE_LIST");
    assert!(none["hint"].as_str().unwrap().contains("TMDb key"));
    // Films play by IMDb id as they are.
    let (_, film) = media(&state, "movie:tt0133093").await;
    assert_eq!(film["id"], "movie:tt0133093");
    assert_eq!(
        state.imdb_and_tmdb_for_media("movie:tt0133093").await,
        (Some("tt0133093".into()), None)
    );
}

#[tokio::test]
async fn an_obsolete_answer_is_not_looked_up_at_tmdb() {
    let (tmdb, asked) = fake_tmdb().await;
    let (_root, state, lists) = brain_with_tmdb(Some(OLD), Some(tmdb)).await;
    warm(&state).await;
    let hold = Arc::new(tokio::sync::Semaphore::new(0));
    imdb_shelf(&lists);
    lists.1.lock().unwrap().hold = Some(hold.clone());
    let slow = tokio::spawn({
        let state = state.clone();
        async move { feed(&state, MOVIES).await }
    });
    while lists.count("/catalog/movie/top.json") == 0 {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    state.change_addon("lists", pick(&[]), false).unwrap();
    hold.add_permits(1);
    let (code, _, page) = slow.await.unwrap();
    assert_eq!(code, StatusCode::BAD_REQUEST);
    assert_eq!(page.get("items"), None);
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(asked.lock().unwrap().is_empty());
}

/// A TMDb that is slow to answer, or refuses, and counts what it is asked.
#[derive(Clone, Default)]
struct BusyTmdb(Arc<Mutex<BusyLoad>>);

#[derive(Default)]
struct BusyLoad {
    asked: usize,
    open: usize,
    most: usize,
    refuse: bool,
}

impl BusyTmdb {
    async fn serve(&self) -> String {
        let load = self.0.clone();
        let app = axum::Router::new().fallback(move || {
            let load = load.clone();
            async move {
                let refuse = {
                    let mut load = load.lock().unwrap();
                    load.asked += 1;
                    load.open += 1;
                    load.most = load.most.max(load.open);
                    load.refuse
                };
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                load.lock().unwrap().open -= 1;
                if refuse {
                    let retry = [(header::RETRY_AFTER, "120")];
                    return (StatusCode::TOO_MANY_REQUESTS, retry).into_response();
                }
                Json(json!({"movie_results": [], "tv_results": []})).into_response()
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        base
    }

    fn asked(&self) -> usize {
        self.0.lock().unwrap().asked
    }
}

/// Look up `pages` shelf pages of `titles` unknown titles, all at once.
async fn look_up_pages(state: &Arc<BrainState>, pages: usize, titles: usize) {
    let key = |page: usize| format!("page{page}");
    for page in 0..pages {
        let cards: Vec<velvet_proto::MediaItem> = (0..titles)
            .map(|n| {
                serde_json::from_value(json!({
                    "id": format!("movie:tt{}", 1000 * (page + 1) + n),
                    "ids": {"tmdb": null, "imdb": null, "trakt": null},
                    "kind": "movie", "title": "Card", "overview": "", "genres": [],
                    "palette": velvet_proto::AdaptivePalette::default()
                }))
                .unwrap()
            })
            .collect();
        crate::imdb::spawn_shelf_lookup(state, &key(page), &cards);
    }
    for page in 0..pages {
        let job = format!("imdb-ids:{}", key(page));
        while state.try_begin_job(&job).is_none() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }
}

#[tokio::test]
async fn all_shelves_share_one_small_budget_of_tmdb_lookups() {
    let tmdb = BusyTmdb::default();
    let (_root, state, _) = brain_with_tmdb(None, Some(tmdb.serve().await)).await;
    look_up_pages(&state, 5, 6).await;
    let load = tmdb.0.lock().unwrap();
    assert_eq!(load.asked, 30);
    assert!((2..=3).contains(&load.most), "{} at once", load.most);
}

#[tokio::test]
async fn a_rate_limited_lookup_stops_every_shelf_for_a_while() {
    let tmdb = BusyTmdb::default();
    let (_root, state, _) = brain_with_tmdb(None, Some(tmdb.serve().await)).await;
    tmdb.0.lock().unwrap().refuse = true;
    look_up_pages(&state, 4, 25).await;
    let asked = tmdb.asked();
    assert!((1..=3).contains(&asked), "{asked} of 100 were asked");
    look_up_pages(&state, 4, 25).await;
    assert_eq!(tmdb.asked(), asked, "nor does the next visit ask");

    // Someone opening a title still gets an answer, and a refusal is not
    // remembered as "TMDb does not know this title".
    tmdb.0.lock().unwrap().refuse = false;
    let id = "movie:tt1000";
    assert_eq!(crate::imdb::resolve_media_id(&state, id).await, None);
    assert_eq!(tmdb.asked(), asked + 1);
}

/// The Saved, progress, history and lease routes of a served Brain.
#[tokio::test]
async fn a_title_saved_and_played_by_imdb_id_is_one_title_once_tmdb_names_it() {
    const IMDB: &str = "movie:tt0133093";
    const TMDB: &str = "movie:603";
    let (tmdb, _) = fake_tmdb().await;
    let (_root, state, lists) = brain_with_tmdb(Some(OLD), Some(tmdb)).await;
    lists.catalog(
        200,
        json!({"metas": [{"id": "tt0133093", "type": "movie", "name": "Matrix"}]}),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api/v1", listener.local_addr().unwrap());
    let served = state.clone();
    tokio::spawn(async move {
        let _ = super::serve(listener, served).await;
    });
    let http = reqwest::Client::new();
    let post = |path: &str, body: Value| {
        let request = http.post(format!("{base}/{path}")).json(&body);
        async move {
            let reply = request.send().await.unwrap();
            assert_eq!(reply.status(), StatusCode::OK);
            reply.json::<Value>().await.unwrap()
        }
    };
    let get = |path: &str| {
        let request = http.get(format!("{base}/{path}"));
        async move { request.send().await.unwrap().json::<Value>().await.unwrap() }
    };
    let save = |id: &str, on: bool| {
        post(
            "saved",
            json!({"media_id": id, "kind": "movie", "title": "Matrix", "saved": on}),
        )
    };
    let report = |id: &str, play: &str, seq: i64, percent: f64| {
        post(
            "progress",
            json!({
                "media_id": id, "kind": "movie", "title": "Matrix",
                "season": null, "episode": null, "position_secs": percent * 60.0,
                "duration_secs": 6000.0, "percent": percent, "watched": false,
                "last_played": chrono::Utc::now(), "playback_id": play, "event_seq": seq,
            }),
        )
    };
    let here = velvet_db::LeaseOwner {
        device: None,
        peer: Some("127.0.0.1".into()),
        name: "this phone".into(),
    };
    let unit = |id: &str| state.db.playhead_key("household", id, None, None);
    // What a shelf leaves behind, without the lookup it starts.
    let card = json!({
        "id": IMDB, "ids": {"tmdb": null, "imdb": "tt0133093", "trakt": null},
        "kind": "movie", "title": "Matrix", "overview": "", "genres": [],
        "palette": velvet_proto::AdaptivePalette::default()
    });
    let card: velvet_proto::MediaItem = serde_json::from_value(card).unwrap();
    state.db.upsert_catalog_item(&card).await.unwrap();

    let key = unit(IMDB);
    let play = state.db.acquire_playhead(&key, &here, "play-one", None);
    play.await.unwrap();
    assert_eq!(save(IMDB, true).await["canonical_key"], IMDB);
    assert_eq!(report(IMDB, "play-one", 5, 10.0).await["ok"], true);
    assert_eq!(state.db.title_watch_progress(TMDB).len(), 0);

    // TMDb names the title, and every list shows the one it was.
    assert_eq!(media(&state, IMDB).await.1["id"], TMDB);
    let (_, _, shelf) = feed(&state, MOVIES).await;
    assert_eq!(shelf["items"][0]["id"], TMDB);
    let lists_it_once = async |percent: f64| {
        for path in [&format!("feed/{MOVIES}"), "saved", "feed/history_movies"] {
            let page = get(path).await;
            assert_eq!(ids(&page), [TMDB], "{path}");
            assert_eq!(page["items"][0]["saved"], true, "{path}");
            assert_eq!(page["items"][0]["progress"]["percent"], percent, "{path}");
        }
    };
    lists_it_once(10.0).await;

    // The play goes on under the lease and the sequence it had.
    for id in [IMDB, TMDB] {
        let lease = state.db.playhead(&unit(id)).await.unwrap().unwrap();
        assert_eq!(lease.playback_id, "play-one", "{id}");
    }
    assert_eq!(report(IMDB, "play-one", 5, 15.0).await["reason"], "stale");
    assert_eq!(report(IMDB, "play-one", 6, 20.0).await["ok"], true);
    lists_it_once(20.0).await;
    let stored = state.db.title_watch_progress(TMDB);
    assert!(stored.iter().any(|row| row.media_id == TMDB));

    // Another screen takes over by TMDb id: the first one is told.
    let there = velvet_db::LeaseOwner {
        device: Some("tv-1".into()),
        peer: Some("192.168.1.20".into()),
        name: "Living Room".into(),
    };
    let key = unit(TMDB);
    let taken = state.db.acquire_playhead(&key, &there, "play-two", None);
    let taken = taken.await.unwrap();
    assert_eq!(taken.previous.unwrap().playback_id, "play-one");
    assert_eq!(taken.playhead.epoch, 2);
    let lost = report(IMDB, "play-one", 7, 30.0).await;
    assert_eq!(lost["reason"], "superseded");

    // Saved: one entry, removed by either id, and saved anew under TMDb's.
    save(TMDB, true).await;
    assert_eq!(ids(&get("saved").await), [TMDB]);
    save(TMDB, false).await;
    assert!(ids(&get("saved").await).is_empty());
    assert!(!state.db.is_saved(IMDB, None));
    assert_eq!(save(IMDB, true).await["canonical_key"], TMDB);
    save(IMDB, false).await;
    assert!(!state.db.is_saved(TMDB, None));

    // Removed history is gone by both ids, and an old import by the other id
    // does not bring it back.
    post("history/remove", json!({"media_id": TMDB})).await;
    let old = json!([{
        "media_id": IMDB, "kind": "movie", "title": "Matrix", "season": null, "episode": null,
        "position_secs": 60.0, "duration_secs": 6000.0, "percent": 1.5, "watched": false,
        "last_played": chrono::Utc::now() - chrono::Duration::hours(1),
    }]);
    assert_eq!(post("progress/batch", old).await["upserted"], 0);
    assert!(ids(&get("feed/history_movies").await).is_empty());
    assert_eq!(state.db.title_watch_progress(IMDB).len(), 0);
}
