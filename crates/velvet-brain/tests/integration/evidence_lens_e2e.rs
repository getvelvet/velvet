//! The lens data path end to end: the real `evidence-v2` MoonBit component
//! runs in Wasmtime, its typed pages walk through host cursor handles, the
//! brain imports the works, credits and relations into Foundation 1's graph,
//! and `/api/v1/discovery` answers lenses over them (seasonal, currently
//! airing, studio, person, tags) with spoiler tags kept invisible.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::BoxFuture;
use velvet_brain::BrainState;
use velvet_brain::config::BrainConfig;
use velvet_plugins::{
    EvidenceOp, EvidencePageRequest, HttpTransport, OutboundRequest, OutboundResponse, SecretConfig,
};
use velvet_proto::lenses::{DiscoveryPage, EvidenceIds};

fn fixture() -> Option<PathBuf> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../plugins/dist-test/evidence-v2.component.wasm");
    if path.exists() {
        return Some(path);
    }
    let skip = std::env::var("VELVET_SKIP_PLUGINS")
        .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    if skip && std::env::var_os("VELVET_REQUIRE_PLUGINS").is_none() {
        eprintln!("SKIP (VELVET_SKIP_PLUGINS=1): {} missing", path.display());
        return None;
    }
    panic!("{} missing — run ./plugins/build.sh", path.display());
}

/// The fixture's upstream answers its lens with an ETag.
struct Upstream;

impl HttpTransport for Upstream {
    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        let ok = req.url.host_str() == Some("evidence.velvet.test");
        Box::pin(async move {
            Ok(OutboundResponse {
                status: if ok { 200 } else { 404 },
                headers: vec![("etag".into(), "\"lens-v1\"".into())],
                body: b"{}".to_vec(),
            })
        })
    }
}

async fn discover(client: &reqwest::Client, base: &str, query: &str) -> DiscoveryPage {
    let resp = client
        .get(format!("{base}/api/v1/discovery?{query}"))
        .send()
        .await
        .unwrap();
    assert!(
        resp.status().is_success(),
        "{query}: HTTP {}",
        resp.status()
    );
    resp.json().await.unwrap()
}

fn titles(page: &DiscoveryPage) -> Vec<String> {
    let mut t: Vec<String> = page.items.iter().map(|i| i.title.clone()).collect();
    t.sort();
    t
}

#[tokio::test(flavor = "multi_thread")]
async fn evidence_from_a_wasm_provider_feeds_the_lenses() {
    let Some(component) = fixture() else { return };
    let root = std::env::temp_dir().join(format!("velvet-evidence-e2e-{}", uuid::Uuid::new_v4()));
    let plugins_dir = root.join("plugins");
    std::fs::create_dir_all(&plugins_dir).unwrap();
    std::fs::copy(&component, plugins_dir.join("evidence-v2.component.wasm")).unwrap();
    let config = BrainConfig {
        data_dir: root.join("data"),
        plugins_dir,
        secrets_path: root.join("secrets.toml"),
        enable_mdns: Some(false),
        require_auth: false,
        ..Default::default()
    };
    let state = Arc::new(
        BrainState::new_with_plugin_transport(config, SecretConfig::default(), Arc::new(Upstream))
            .await
            .unwrap(),
    );
    assert_eq!(state.plugins.evidence_provider_ids(), ["evidence-v2"]);

    // Walk the provider's lens through host handles.
    let lens = EvidenceOp::ReadLens {
        lens: "trending".into(),
    };
    let mut request = EvidencePageRequest {
        limit: 50,
        ..Default::default()
    };
    let mut works = Vec::new();
    loop {
        let page = state
            .plugins
            .evidence("evidence-v2", &lens, &request)
            .await
            .0
            .unwrap();
        works.extend(page.works);
        match page.next_cursor {
            Some(cursor) => request.cursor = Some(cursor),
            None => break,
        }
    }
    assert_eq!(works.len(), 5);
    let ids = EvidenceIds {
        anilist: Some(1),
        ..Default::default()
    };
    let credits = state
        .plugins
        .evidence(
            "evidence-v2",
            &EvidenceOp::Credits {
                ids: ids.clone(),
                kind: None,
            },
            &EvidencePageRequest::default(),
        )
        .await
        .0
        .unwrap()
        .credits;
    let relations = state
        .plugins
        .evidence(
            "evidence-v2",
            &EvidenceOp::Relations { ids, kind: None },
            &EvidencePageRequest::default(),
        )
        .await
        .0
        .unwrap()
        .relations;

    // Import into Foundation 1's graph (and again: imports are idempotent).
    let report = velvet_brain::lenses::import_evidence_page(
        &state,
        "evidence-v2",
        &works,
        &credits,
        &relations,
    )
    .await
    .unwrap();
    assert_eq!(report.created, 5, "{report:?}");
    assert!(
        report.edges >= 3,
        "studio, director and cast edges: {report:?}"
    );
    assert_eq!(report.schedules, 5);
    let again = velvet_brain::lenses::import_evidence_page(
        &state,
        "evidence-v2",
        &works,
        &credits,
        &relations,
    )
    .await
    .unwrap();
    assert_eq!(
        (again.created, again.skipped_ambiguous),
        (0, 0),
        "{again:?}"
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server_state = state.clone();
    let server = tokio::spawn(async move {
        let _ = velvet_brain::http::serve(listener, server_state).await;
    });
    let client = reqwest::Client::new();

    // Seasonal and airing anime lenses over the imported schedule.
    let seasonal = discover(
        &client,
        &base,
        "preset=seasonal_anime&season=FALL&season_year=2023",
    )
    .await;
    assert_eq!(
        titles(&seasonal),
        [
            "Apothecary",
            "Dandadan",
            "Dungeon Meshi",
            "Frieren",
            "Solo Leveling"
        ]
    );
    assert_eq!(seasonal.total_estimate, Some(5));
    let airing = discover(&client, &base, "preset=currently_airing").await;
    let next: Vec<_> = airing
        .items
        .iter()
        .map(|i| i.next_airing_at.unwrap())
        .collect();
    assert!(
        next.windows(2).all(|w| w[0] <= w[1]),
        "soonest first: {next:?}"
    );
    assert_eq!(airing.items.len(), 5);

    // Studio and person lenses over the imported credit edges.
    let studio = discover(&client, &base, "studio_id=anilist:studio:11").await;
    assert_eq!(titles(&studio), ["Frieren"]);
    let director = discover(&client, &base, "person_id=anilist:staff:100").await;
    assert_eq!(titles(&director), ["Frieren"]);
    let cast = discover(&client, &base, "person_id=anilist:staff:200").await;
    assert_eq!(
        titles(&cast),
        ["Frieren"],
        "person acted_in work counts too"
    );

    // Tags: visible ones filter and show; spoiler tags stay invisible.
    let fantasy = discover(
        &client,
        &base,
        "domain=anime&tags_all=fantasy,travel&min_tag_rank=75",
    )
    .await;
    assert_eq!(fantasy.items.len(), 5);
    for item in &fantasy.items {
        assert!(
            item.tags
                .iter()
                .all(|t| !t.spoiler && t.slug != "major-character-death"),
            "{:?}",
            item.tags
        );
    }
    let spoiler = discover(&client, &base, "tags_any=major-character-death").await;
    assert!(
        spoiler.items.is_empty(),
        "a spoiler tag never matches unless asked for"
    );
    let opted_in = discover(
        &client,
        &base,
        "tags_any=major-character-death&exclude_spoilers=false",
    )
    .await;
    assert_eq!(opted_in.items.len(), 5);

    // The legacy catalog is still what a bare GET returns.
    let legacy: serde_json::Value = client
        .get(format!("{base}/api/v1/discovery"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(legacy["categories"].is_array());

    server.abort();
    let _ = std::fs::remove_dir_all(root);
}
