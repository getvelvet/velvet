//! Foundation 3B Part C HTTP: Declarative Lenses.
//!
//! * `GET /api/v1/discovery` with no query string, or an empty one (`?`),
//!   is the static discovery catalog, byte for byte (minus the TMDb-only
//!   Studios / Networks shelves when no TMDb catalog is configured). Any
//!   other query string is a strict lens request (an unknown parameter is a 400).
//! * `POST /api/v1/discovery` takes a `LensParams` JSON body.
//! * `GET /api/v1/discovery/lenses` lists the presets.
//!
//! Lens errors are 400s with fixed text; a database failure is a 503 with
//! fixed text (details only in the log). Authentication is the shared
//! `/api/v1` layer in `http.rs`.

use std::sync::{Arc, Mutex, OnceLock};

use axum::Json;
use axum::body::Bytes;
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, get};
use chrono::{NaiveDate, Utc};
use velvet_db::lenses::DiscoverError;
use velvet_proto::ApiErrorBody;
use velvet_proto::lenses::{
    CreditEvidence, ImportReport, LensError, LensParams, RelationEvidence, WorkEvidence,
};

use crate::BrainState;
use crate::http::payload::Payload;

const UNAVAILABLE: &str = "discovery is temporarily unavailable";
const NOT_JSON: &str = "expected an application/json body";

fn error(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(ApiErrorBody {
            code: code.into(),
            error: message.into(),
            hint: None,
        }),
    )
        .into_response()
}

fn lens_error(err: LensError) -> Response {
    error(StatusCode::BAD_REQUEST, "INVALID_LENS", err.message())
}

fn lens_failure(err: DiscoverError) -> Response {
    match err {
        DiscoverError::Lens(err) => lens_error(err),
        DiscoverError::Db(err) => {
            tracing::warn!(error = %format!("{err:#}"), "lens query failed");
            error(StatusCode::SERVICE_UNAVAILABLE, "UNAVAILABLE", UNAVAILABLE)
        }
    }
}

#[derive(PartialEq, Eq)]
pub(crate) struct LensCacheKey {
    revision: velvet_db::CommittedRevision,
    date: NaiveDate,
    /// Toggling the opt-in wrestling section changes what an empty `domain`
    /// spans, so it invalidates every cached lens immediately.
    wrestling_enabled: bool,
    query: String,
}

async fn lens_get(state: &BrainState, query: String, headers: &HeaderMap) -> Response {
    let now = Utc::now();
    let revision = if query.len() <= 2048 {
        state.db.committed_revision().await.ok().flatten()
    } else {
        None
    };
    let wrestling_enabled = state.wrestling_enabled();
    let key = revision.map(|revision| LensCacheKey {
        revision,
        date: now.date_naive(),
        wrestling_enabled,
        query: query.clone(),
    });
    if let Some(payload) = key.as_ref().and_then(|k| state.lens_payloads.get(k)) {
        return payload.json_response(headers);
    }
    let params = match LensParams::from_query(&query) {
        Ok(params) => params,
        Err(err) => return lens_error(err),
    };
    let page = match state
        .db
        .discover_params_scoped(&params, now, wrestling_enabled)
        .await
    {
        Ok(page) => page,
        Err(err) => return lens_failure(err),
    };
    let Some(key) = key else {
        return Json(page).into_response();
    };
    let Ok(payload) = Payload::json(&page) else {
        return Json(page).into_response();
    };
    let response = payload.json_response(headers);
    if state.db.committed_revision().await.ok().flatten() == Some(key.revision) {
        state.lens_payloads.put(key, payload);
    }
    response
}

/// The legacy `GET /api/v1/discovery` catalog: static (byte-identical) when no
/// local libraries or enabled media-server adapters exist, except that the
/// Studios / Networks shelves only ship when TMDb can actually serve them.
/// When the viewer has permitted local/adapter libraries, dynamically includes
/// `library` metadata (and backwards-compatible `library:*` list entries for
/// pre-Library-section clients) with `Cache-Control: private, no-store`.
async fn legacy_catalog(state: &BrainState, headers: &HeaderMap) -> Response {
    static CATALOGS: [OnceLock<Payload>; 2] = [const { OnceLock::new() }; 2];
    let shelves = crate::series::tmdb_serves_shelves(&state.plugins);
    let static_reply = || {
        CATALOGS[usize::from(shelves)]
            .get_or_init(|| {
                Payload::json(crate::series::served_discovery_catalog(shelves))
                    .expect("static discovery JSON")
            })
            .json_response(headers)
    };
    if !state.has_local_libraries() && !state.adapters.has_enabled_adapters() {
        return static_reply();
    }
    let profile = match state.content_profile().await {
        Ok(p) => p,
        Err(err) => return err.into_response(),
    };
    let Some(summary) = crate::library::discovery_summary(state, &profile).await else {
        return static_reply();
    };
    let base = crate::series::served_discovery_catalog(shelves);
    let mut categories = crate::library::legacy_list_categories(state, &profile, &summary);
    categories.extend(base.categories.iter().cloned());
    let catalog = velvet_proto::DiscoveryCatalog {
        categories,
        library: Some(summary),
    };
    (
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(catalog),
    )
        .into_response()
}

pub async fn discovery_get(
    State(state): State<Arc<BrainState>>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    match query {
        Some(raw) if !raw.is_empty() => lens_get(&state, raw, &headers).await,
        _ => legacy_catalog(&state, &headers).await,
    }
}

fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .map(|mime| mime.trim().to_ascii_lowercase())
        .is_some_and(|mime| mime == "application/json" || mime.ends_with("+json"))
}

pub async fn discovery_post(
    State(state): State<Arc<BrainState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !is_json(&headers) {
        return error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "UNSUPPORTED_MEDIA_TYPE",
            NOT_JSON,
        );
    }
    match LensParams::from_json(&body) {
        Ok(params) => match state
            .db
            .discover_params_scoped(&params, Utc::now(), state.wrestling_enabled())
            .await
        {
            Ok(page) => Json(page).into_response(),
            Err(err) => lens_failure(err),
        },
        Err(err) => lens_error(err),
    }
}

/// `GET` (legacy catalog or a lens) and `POST` (a lens) on one path.
pub fn discovery_route() -> MethodRouter<Arc<BrainState>> {
    get(discovery_get).post(discovery_post)
}

pub async fn lens_presets(headers: HeaderMap) -> Response {
    static PRESETS: Mutex<Option<(NaiveDate, Payload)>> = Mutex::new(None);
    let now = Utc::now();
    let date = now.date_naive();
    let mut presets = PRESETS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, payload)) = presets.as_ref().filter(|(day, _)| *day == date) {
        return payload.json_response(&headers);
    }
    let payload =
        Payload::json(&velvet_proto::lenses::lens_presets(now)).expect("static lens preset JSON");
    let response = payload.json_response(&headers);
    *presets = Some((date, payload));
    response
}

/// The supported evidence import path: one converted provider page into
/// the works graph (see `VelvetDb::import_evidence`).
pub async fn import_evidence_page(
    state: &BrainState,
    provider: &str,
    works: &[WorkEvidence],
    credits: &[CreditEvidence],
    relations: &[RelationEvidence],
) -> anyhow::Result<ImportReport> {
    state
        .db
        .import_evidence(provider, works, credits, relations)
        .await
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use serde_json::json;
    use velvet_plugins::SecretConfig;
    use velvet_proto::lenses::{
        DiscoveryPage, EvidenceIds, LensPreset, LensPresetsResponse, LensSort, WorkEvidence,
    };
    use velvet_proto::{EntityKind, WorkDomain};

    use super::*;
    use crate::config::BrainConfig;
    use crate::http::ADMIN_HEADER;

    async fn server(require_auth: bool) -> (String, Arc<BrainState>, std::path::PathBuf) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "velvet-brain-lenses-test-{}-{nanos}",
            std::process::id()
        ));
        let config = BrainConfig {
            bind_addr: "127.0.0.1:0".into(),
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            secrets_path: dir.join("secrets.toml"),
            require_auth,
            ..Default::default()
        };
        let state = Arc::new(
            BrainState::new(config, SecretConfig::default())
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
        (format!("http://{addr}"), state, dir)
    }

    fn anime_film(id: u64, year: u16) -> WorkEvidence {
        WorkEvidence {
            ids: EvidenceIds {
                anilist: Some(id),
                ..Default::default()
            },
            kind: EntityKind::Movie,
            domain: WorkDomain::Anime,
            title: format!("Film {id}"),
            titles: vec![],
            year: Some(year),
            runtime_mins: Some(100),
            episode_count: None,
            status: None,
            season: None,
            season_year: None,
            next_airing_at: None,
            next_airing_episode: None,
            original_language: None,
            overview: None,
            rating: None,
            genres: vec!["Drama".into()],
            tags: vec![],
            poster_url: None,
            backdrop_url: None,
            aliases: vec![],
            confidence: 1.0,
        }
    }

    async fn seed(state: &BrainState, n: u64) {
        let works: Vec<WorkEvidence> = (1..=n)
            .map(|i| anime_film(i, 1990 + (i % 7) as u16))
            .collect();
        let report = import_evidence_page(state, "anilist", &works, &[], &[])
            .await
            .unwrap();
        assert_eq!(report.created as u64, n);
    }

    #[tokio::test]
    async fn legacy_discovery_is_byte_identical_through_the_router() {
        let (base, _state, dir) = server(false).await;
        let client = reqwest::Client::new();
        // No TMDb catalog here: the static catalog without Studios / Networks.
        let want = serde_json::to_vec(crate::series::served_discovery_catalog(false)).unwrap();
        let body: serde_json::Value = serde_json::from_slice(&want).unwrap();
        assert!(
            body["categories"]
                .as_array()
                .unwrap()
                .iter()
                .all(|c| c["group"] != "studio" && c["group"] != "network"),
            "TMDb-only shelves must not ship without a TMDb catalog"
        );
        for url in [
            format!("{base}/api/v1/discovery"),
            format!("{base}/api/v1/discovery?"),
        ] {
            let response = client.get(&url).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response.headers()[header::CONTENT_TYPE],
                "application/json",
                "{url}"
            );
            let body = response.bytes().await.unwrap();
            assert_eq!(
                body.as_ref(),
                want.as_slice(),
                "{url}: legacy catalog bytes changed"
            );
        }
        // Unchanged neighbours still answer.
        let home = client
            .get(format!("{base}/api/v1/home"))
            .send()
            .await
            .unwrap();
        assert_eq!(home.status(), StatusCode::OK);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn get_and_post_lenses_round_trip_with_cursors() {
        let (base, state, dir) = server(false).await;
        seed(&state, 30).await;
        let client = reqwest::Client::new();
        // GET, following cursors.
        let mut get_ids = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut url = reqwest::Url::parse(&format!("{base}/api/v1/discovery")).unwrap();
            url.query_pairs_mut()
                .append_pair("preset", "anime_films")
                .append_pair("limit", "7");
            if let Some(c) = &cursor {
                url.query_pairs_mut().append_pair("cursor", c);
            }
            let response = client.get(url).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
            let page: DiscoveryPage = response.json().await.unwrap();
            assert_eq!(page.applied_lens.preset, Some(LensPreset::AnimeFilms));
            assert_eq!(page.applied_lens.effective_sort, LensSort::YearDesc);
            get_ids.extend(page.items.iter().map(|i| i.work_id));
            match page.next_cursor {
                Some(c) => cursor = Some(c),
                None => break,
            }
        }
        assert_eq!(get_ids.len(), 30);
        // POST, with JSON arrays and the cursor in the body.
        let mut post_ids = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut body = json!({"domain": ["anime"], "formats": ["movie"], "limit": 7});
            if let Some(c) = &cursor {
                body["cursor"] = json!(c);
            }
            let page: DiscoveryPage = client
                .post(format!("{base}/api/v1/discovery"))
                .json(&body)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            post_ids.extend(page.items.iter().map(|i| i.work_id));
            match page.next_cursor {
                Some(c) => cursor = Some(c),
                None => break,
            }
        }
        assert_eq!(post_ids, get_ids, "GET and POST walk the same lens");
        // A GET cursor continues over POST (same lens, same fingerprint).
        let first: DiscoveryPage = client
            .get(format!(
                "{base}/api/v1/discovery?domain=anime&formats=movie&limit=7"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let next: DiscoveryPage = client
            .post(format!("{base}/api/v1/discovery"))
            .json(&json!({"domain": "anime", "formats": "movie", "limit": 7, "cursor": first.next_cursor}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(next.items.first().map(|i| i.work_id), Some(get_ids[7]));
        // The preset list.
        let presets: LensPresetsResponse = client
            .get(format!("{base}/api/v1/discovery/lenses"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(presets.presets.len(), LensPreset::ALL.len());
        // The admin index lists the routes.
        let index: serde_json::Value = client
            .get(format!("{base}/api/v1"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let routes = index["routes"].as_array().unwrap();
        for (method, path) in [
            ("GET", "/api/v1/discovery"),
            ("POST", "/api/v1/discovery"),
            ("GET", "/api/v1/discovery/lenses"),
        ] {
            assert!(
                routes
                    .iter()
                    .any(|r| r["method"] == method && r["path"] == path),
                "{method} {path} missing from the index"
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn lens_errors_are_fixed_text_400s_and_bodies_must_be_json() {
        let (base, state, dir) = server(false).await;
        seed(&state, 10).await;
        let client = reqwest::Client::new();
        let get = |q: &str| client.get(format!("{base}/api/v1/discovery?{q}")).send();
        for (query, want) in [
            ("bogus=1", LensError::UnknownParameter),
            ("tags_all=Bad:Slug", LensError::InvalidTag),
            ("season=FALL", LensError::SeasonWithoutYear),
            ("preset=nope", LensError::UnknownPreset),
            ("cursor=lc1.e30.AAAA", LensError::InvalidCursor),
            ("limit=1&limit=2", LensError::Malformed),
        ] {
            let response = get(query).await.unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{query}");
            let body: ApiErrorBody = response.json().await.unwrap();
            assert_eq!(
                (body.code.as_str(), body.error.as_str()),
                ("INVALID_LENS", want.message()),
                "{query}"
            );
        }
        // A cursor from one lens on another.
        let page: DiscoveryPage = get("domain=anime&limit=3")
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let cursor = page.next_cursor.unwrap();
        let response = get(&format!("domain=tv&limit=3&cursor={cursor}"))
            .await
            .unwrap();
        let body: ApiErrorBody = response.json().await.unwrap();
        assert_eq!(body.error, LensError::CursorMismatch.message());
        // POST: unknown fields, malformed JSON, and non-JSON bodies.
        let post = |body: &'static str, ct: &'static str| {
            client
                .post(format!("{base}/api/v1/discovery"))
                .header(header::CONTENT_TYPE, ct)
                .body(body)
                .send()
        };
        let response = post(r#"{"limit": 2, "zzz": 1}"#, "application/json")
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            response.json::<ApiErrorBody>().await.unwrap().error,
            LensError::UnknownParameter.message()
        );
        let response = post("{", "application/json; charset=utf-8").await.unwrap();
        assert_eq!(
            response.json::<ApiErrorBody>().await.unwrap().error,
            LensError::Malformed.message()
        );
        let response = post(r#"{"limit": 2}"#, "text/plain").await.unwrap();
        assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert_eq!(
            response.json::<ApiErrorBody>().await.unwrap().error,
            NOT_JSON
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn lens_routes_share_the_api_auth_layer() {
        let (base, state, dir) = server(true).await;
        let client = reqwest::Client::new();
        let home = client
            .get(format!("{base}/api/v1/home"))
            .send()
            .await
            .unwrap();
        assert_eq!(home.status(), StatusCode::UNAUTHORIZED);
        let refused: ApiErrorBody = home.json().await.unwrap();
        for request in [
            client.get(format!("{base}/api/v1/discovery")),
            client.get(format!("{base}/api/v1/discovery?preset=anime_films")),
            client
                .post(format!("{base}/api/v1/discovery"))
                .json(&json!({})),
            client.get(format!("{base}/api/v1/discovery/lenses")),
        ] {
            let response = request.send().await.unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            let body: ApiErrorBody = response.json().await.unwrap();
            assert_eq!(
                (body.code, body.error),
                (refused.code.clone(), refused.error.clone())
            );
        }
        // An enrolled bearer gets through.
        let pairing: serde_json::Value = client
            .get(format!("{base}/api/v1/pairing"))
            .header(&ADMIN_HEADER, &state.admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let issued: serde_json::Value = client
            .post(format!("{base}/api/v1/pairing/exchange"))
            .json(&json!({"code": pairing["pair_code"], "device_name": "TV"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let token = issued["token"].as_str().unwrap().to_string();
        for request in [
            client.get(format!("{base}/api/v1/discovery")),
            client.get(format!("{base}/api/v1/discovery?preset=anime_films")),
            client
                .post(format!("{base}/api/v1/discovery"))
                .json(&json!({"preset": "miniseries"})),
            client.get(format!("{base}/api/v1/discovery/lenses")),
        ] {
            let response = request.bearer_auth(&token).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
