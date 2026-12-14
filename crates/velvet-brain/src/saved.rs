//! Household Saved ("save for later") control plane:
//!
//! * `POST /api/v1/saved` adds or removes a title in Turso (`saved_items`),
//!   hydrates missing metadata in the background when needed, and broadcasts
//!   `saved_changed` to every connected screen (TVs and Phone Remotes).
//! * `GET /api/v1/saved` and `GET /api/v1/feed/saved_{all,movies,tv,anime,wrestling}`
//!   serve live, uncached, paginated `FeedPageResponse` pages ordered newest-saved
//!   first (`saved_at DESC`).

use std::sync::Arc;

use anyhow::Result;
use futures::StreamExt;
use velvet_proto::{FeedPageResponse, MediaItem, MediaKind, SetSavedRequest, SetSavedResponse};

use crate::BrainState;

const MAX_MEDIA_ID: usize = 256;
const MAX_TITLE: usize = 512;
const SAVED_PAGE_SIZE: usize = 30;
const SAVED_SYNC_HYDRATE_LIMIT: usize = 12;

#[derive(Debug)]
pub(crate) enum SavedError {
    BadRequest(String),
    Internal(anyhow::Error),
}

impl From<anyhow::Error> for SavedError {
    fn from(err: anyhow::Error) -> Self {
        Self::Internal(err)
    }
}

pub(crate) async fn set_saved(
    state: &Arc<BrainState>,
    request: SetSavedRequest,
) -> Result<SetSavedResponse, SavedError> {
    let media_id = request.media_id.trim().to_string();
    if media_id.is_empty() {
        return Err(SavedError::BadRequest("media_id must not be empty".into()));
    }
    if media_id.len() > MAX_MEDIA_ID {
        return Err(SavedError::BadRequest("media_id is too long".into()));
    }
    let title: String = request.title.trim().chars().take(MAX_TITLE).collect();
    let work_id = request.work_id.filter(|&id| id > 0);

    let (canonical_key, saved_at) = state
        .db
        .set_saved(&media_id, request.kind, &title, work_id, request.saved)
        .await?;

    state
        .hub
        .broadcast_saved_changed(&media_id, &canonical_key, request.saved);

    if !request.saved {
        state
            .radar
            .discard(&velvet_db::viewer::current(), &canonical_key);
    }
    if request.saved {
        // If this title has no warm art in `catalog_items` yet, hydrate it quietly in the background
        // so opening Saved immediately shows its poster, clearlogo, and palette.
        let needs_hydrate = match state.db.get_catalog_item(&media_id).await {
            Ok(Some(item)) => item.poster_path.is_none() && item.backdrop_path.is_none(),
            _ => true,
        };
        if needs_hydrate {
            let bg = state.clone();
            let id = media_id.clone();
            let kind = request.kind;
            let tmdb_id = if velvet_db::is_native_media_id(&id) {
                None
            } else {
                velvet_db::parse_tmdb_media_id(&id)
            };
            tokio::spawn(velvet_db::viewer::scope(
                velvet_db::viewer::current(),
                async move {
                    let _ = bg.hydrate_history_item(&id, kind, tmdb_id).await;
                },
            ));
        }
    }

    Ok(SetSavedResponse {
        ok: true,
        media_id,
        canonical_key,
        saved: request.saved,
        saved_at,
    })
}

async fn eligible_page(
    state: &BrainState,
    section: &str,
    page: u32,
    keep: impl Fn(&MediaItem) -> bool,
) -> Result<(Vec<MediaItem>, bool)> {
    let profile = state
        .content_profile()
        .await
        .map_err(|_| anyhow::anyhow!("profile unavailable"))?;
    let profile = &profile;
    state
        .db
        .saved_items_by_batch(section, page, SAVED_PAGE_SIZE, |mut items| {
            items.retain(&keep);
            async move {
                state
                    .filter_cards(profile, vec![&mut items])
                    .await
                    .map_err(|_| anyhow::anyhow!("saved eligibility unavailable"))?;
                Ok(items)
            }
        })
        .await
}

/// Live household Saved feed page. Never written to `brain_kv` or
/// `remember_feed_page` so saves and unsaves reflect immediately.
pub(crate) async fn fetch_saved_feed_page(
    state: &Arc<BrainState>,
    feed: &str,
    section: &str,
    page: u32,
) -> Result<FeedPageResponse> {
    let page = page.max(1);
    // Wrestling titles live only in `saved_wrestling` (and `saved_all` when enabled).
    // Filter before slicing the page window so hidden/other-shelf rows never leave a short
    // or empty page while `has_more` is true.
    let include_wrestling = section == "all" && state.wrestling_enabled();
    let (mut items, has_more) = eligible_page(state, section, page, |item| {
        include_wrestling || !crate::wrestling::is_wrestling_item(item)
    })
    .await?;

    hydrate_saved_items(state, &mut items).await;

    if matches!(section, "anime" | "all") {
        let mut anime_indices = Vec::new();
        let mut anime_items = Vec::new();
        for (idx, item) in items.iter().enumerate() {
            if item.kind == MediaKind::Anime {
                anime_indices.push(idx);
                anime_items.push(item.clone());
            }
        }
        if !anime_items.is_empty() {
            crate::anime_enrich::unify_anime_cards(state, &mut anime_items, Some(state)).await;
            for (idx, unified) in anime_indices.into_iter().zip(anime_items) {
                items[idx] = unified;
                items[idx].saved = true;
            }
        }
    }

    for item in &mut items {
        item.saved = true;
    }

    let title = match feed {
        "saved_movies" => "Saved Movies",
        "saved_tv" => "Saved TV Shows",
        "saved_anime" => "Saved Anime",
        _ => "Saved",
    };

    Ok(FeedPageResponse {
        feed: feed.into(),
        title: title.into(),
        section: if section == "all" {
            "saved".into()
        } else {
            section.into()
        },
        page,
        has_more,
        items,
    })
}

/// Live Saved Wrestling feed page (used by `wrestling::fetch_feed`).
pub(crate) async fn fetch_saved_wrestling_feed_page(
    state: &Arc<BrainState>,
    page: u32,
) -> Result<FeedPageResponse> {
    let page = page.max(1);
    let (mut items, has_more) =
        eligible_page(state, "all", page, crate::wrestling::is_wrestling_item).await?;
    for item in &mut items {
        item.overview = String::new();
        crate::wrestling::tag_genre(item);
        item.saved = true;
    }
    Ok(FeedPageResponse {
        feed: "saved_wrestling".into(),
        title: "Saved Wrestling".into(),
        section: "wrestling".into(),
        page,
        has_more,
        items,
    })
}

async fn hydrate_saved_items(state: &Arc<BrainState>, items: &mut [MediaItem]) {
    let unhydrated: Vec<(usize, String, MediaKind, Option<u64>)> = items
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| {
            if item.poster_path.is_some() {
                None
            } else if velvet_db::is_native_media_id(&item.id) {
                Some((idx, item.id.clone(), item.kind, None))
            } else {
                item.ids
                    .tmdb
                    .map(|tmdb_id| (idx, item.id.clone(), item.kind, Some(tmdb_id)))
            }
        })
        .collect();

    if unhydrated.is_empty() {
        return;
    }

    let sync_count = unhydrated.len().min(SAVED_SYNC_HYDRATE_LIMIT);
    let has_remainder = unhydrated.len() > sync_count;
    let sync_batch = unhydrated.into_iter().take(sync_count);
    let hydrated = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        futures::stream::iter(sync_batch.map(|(idx, id, kind, tmdb_id)| async move {
            (idx, state.hydrate_history_item(&id, kind, tmdb_id).await)
        }))
        .buffer_unordered(4)
        .collect::<Vec<_>>(),
    )
    .await;

    let timed_out = match hydrated {
        Ok(results) => {
            for (idx, maybe_item) in results {
                if let Some(mut fresh) = maybe_item {
                    fresh.progress = items[idx].progress.clone();
                    fresh.saved = true;
                    items[idx] = fresh;
                }
            }
            false
        }
        Err(_) => true,
    };

    let viewer = velvet_db::viewer::current();
    if (has_remainder || timed_out)
        && let Some(job_guard) =
            state.try_begin_job(&velvet_db::profiles::viewer_key(&viewer, "hydrate:saved"))
    {
        let bg_state = state.clone();
        tokio::spawn(velvet_db::viewer::scope(viewer, async move {
            let _job_guard = job_guard;
            if let Ok(candidates) = bg_state.db.unhydrated_saved_candidates(48).await {
                let wrestling = bg_state.wrestling_enabled();
                for (id, kind, tmdb_id) in candidates {
                    if crate::wrestling::provider_blocked(wrestling, &id, kind, tmdb_id) {
                        continue;
                    }
                    let _ = bg_state.hydrate_history_item(&id, kind, tmdb_id).await;
                }
            }
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::StatusCode;
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use tokio::sync::mpsc::Receiver;

    async fn server(require_auth: bool) -> (String, Arc<BrainState>, TempDir) {
        let root = TempDir::new().unwrap();
        let state = Arc::new(
            BrainState::new(
                crate::config::BrainConfig {
                    bind_addr: "127.0.0.1:0".into(),
                    data_dir: root.path().join("db"),
                    plugins_dir: root.path().join("plugins"),
                    secrets_path: root.path().join("secrets.toml"),
                    tmdb_api_base: Some("http://127.0.0.1:9".into()),
                    require_auth,
                    ..Default::default()
                },
                velvet_plugins::SecretConfig::default(),
            )
            .await
            .unwrap(),
        );
        state.initialize().await.unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let served = state.clone();
        tokio::spawn(async move {
            let _ = crate::http::serve(listener, served).await;
        });
        (format!("http://{addr}"), state, root)
    }

    async fn next_saved_event(rx: &mut Receiver<String>) -> Value {
        loop {
            let raw = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
                .await
                .unwrap()
                .unwrap();
            let event: Value = serde_json::from_str(&raw).unwrap();
            if event["type"] == "saved_changed" {
                return event;
            }
        }
    }

    #[tokio::test]
    async fn saved_background_hydration_keeps_the_requesting_viewer_and_job_key() {
        use velvet_db::viewer;
        use velvet_proto::works::{EntityKind, WorkDomain, WorkRecord};

        // Local works hydrate entirely from the database. Only the background
        // pass can materialize the title beyond the synchronous page budget.
        async fn save_work(state: &BrainState, title: &str) -> String {
            let work = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, title);
            let id = state.db.create_work(&work).await.unwrap();
            let media = format!("work:{id}");
            state
                .db
                .set_saved(&media, MediaKind::Anime, title, Some(id), true)
                .await
                .unwrap();
            media
        }

        let (_base, state, _root) = server(false).await;
        let everyone = save_work(&state, "Everyone").await;
        let _busy = state.try_begin_job("hydrate:saved").unwrap();
        let key = velvet_db::profiles::viewer_key("profile:sam", "hydrate:saved");
        let deferred = viewer::scope("profile:sam".into(), async {
            for i in 0..=SAVED_SYNC_HYDRATE_LIMIT {
                save_work(&state, &format!("Sam {i}")).await;
            }
            let (mut items, _) = state
                .db
                .saved_items("all", 1, SAVED_PAGE_SIZE)
                .await
                .unwrap();
            let deferred = items[SAVED_SYNC_HYDRATE_LIMIT].id.clone();
            hydrate_saved_items(&state, &mut items).await;
            assert!(state.try_begin_job(&key).is_none());
            deferred
        })
        .await;

        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while state.try_begin_job(&key).is_none() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(
            state
                .db
                .get_catalog_item(&deferred)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            state
                .db
                .get_catalog_item(&everyone)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn saved_routes_round_trip_broadcast_cache_bypass_and_auth() {
        let (base, state, _root) = server(false).await;
        let (_, mut phone) = state.hub.connect().unwrap();
        let (_, mut tv) = state.hub.connect().unwrap();
        let client = reqwest::Client::new();

        // Validation: empty media_id -> 400 with private, no-store.
        let bad = client
            .post(format!("{base}/api/v1/saved"))
            .json(&json!({ "media_id": "  ", "kind": "movie", "title": "", "saved": true }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            bad.headers()
                .get(reqwest::header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("private, no-store")
        );

        // Save a movie and a series.
        let save_movie = client
            .post(format!("{base}/api/v1/saved"))
            .json(&json!({
                "media_id": "movie:603",
                "kind": "movie",
                "title": "The Matrix",
                "saved": true
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(save_movie.status(), StatusCode::OK);
        let movie_body: SetSavedResponse = save_movie.json().await.unwrap();
        assert!(movie_body.ok);
        assert!(movie_body.saved);
        assert_eq!(movie_body.canonical_key, "movie:603");
        assert!(movie_body.saved_at.is_some());

        // Both TV and Phone Remote receive `saved_changed` live.
        let tv_ev = next_saved_event(&mut tv).await;
        let phone_ev = next_saved_event(&mut phone).await;
        assert_eq!(tv_ev["media_id"], "movie:603");
        assert_eq!(tv_ev["saved"], true);
        assert_eq!(phone_ev["canonical_key"], "movie:603");

        let save_show = client
            .post(format!("{base}/api/v1/saved"))
            .json(&json!({
                "media_id": "series:1399",
                "kind": "series",
                "title": "Game of Thrones",
                "saved": true
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(save_show.status(), StatusCode::OK);
        let _ = next_saved_event(&mut tv).await;
        let _ = next_saved_event(&mut phone).await;

        // Live `/api/v1/feed/saved_all` and section feeds reflect immediately and bypass brain_kv.
        let all_feed: FeedPageResponse = client
            .get(format!("{base}/api/v1/feed/saved_all?page=1"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(all_feed.items.len(), 2);
        assert_eq!(all_feed.items[0].id, "series:1399");
        assert!(all_feed.items[0].saved);
        assert_eq!(all_feed.items[1].id, "movie:603");
        assert!(all_feed.items[1].saved);

        let movies_feed: FeedPageResponse = client
            .get(format!("{base}/api/v1/saved?section=movies&page=1"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(movies_feed.items.len(), 1);
        assert_eq!(movies_feed.items[0].id, "movie:603");

        // Ensure saved_* feeds were never written to brain_kv.
        let kv_hit = state
            .db
            .kv_get_with_updated_at(&format!(
                "{}:saved_all:1",
                crate::series::FEED_PAGE_CACHE_VERSION
            ))
            .await
            .unwrap();
        assert!(kv_hit.is_none());

        // Unsave movie and verify immediate removal + broadcast.
        let unsave = client
            .post(format!("{base}/api/v1/saved"))
            .json(&json!({
                "media_id": "movie:603",
                "kind": "movie",
                "title": "The Matrix",
                "saved": false
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(unsave.status(), StatusCode::OK);
        let unsave_body: SetSavedResponse = unsave.json().await.unwrap();
        assert!(!unsave_body.saved);
        assert!(unsave_body.saved_at.is_none());

        let tv_rm = next_saved_event(&mut tv).await;
        assert_eq!(tv_rm["media_id"], "movie:603");
        assert_eq!(tv_rm["saved"], false);

        let movies_after: FeedPageResponse = client
            .get(format!("{base}/api/v1/feed/saved_movies?page=1"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(movies_after.items.is_empty());

        // Auth-enabled brain rejects unauthenticated `/api/v1/saved` calls with 401 + private, no-store.
        let (auth_base, _auth_state, _auth_root) = server(true).await;
        let unauth_get = client
            .get(format!("{auth_base}/api/v1/saved"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth_get.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            unauth_get
                .headers()
                .get(reqwest::header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("private, no-store")
        );
        let unauth_post = client
            .post(format!("{auth_base}/api/v1/saved"))
            .json(&json!({ "media_id": "movie:603", "kind": "movie", "title": "The Matrix", "saved": true }))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth_post.status(), StatusCode::UNAUTHORIZED);
    }
}
