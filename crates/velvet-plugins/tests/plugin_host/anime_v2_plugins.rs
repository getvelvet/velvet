//! Integration tests exercising the REAL compiled MoonBit v2 anime plugins
//! (`anilist`, `seadex`, `nyaa`) inside Wasmtime over a deterministic mock
//! HTTP transport: GraphQL lenses/lookup/relations/credits/429s, SeaDex
//! PocketBase projection, Nyaa RSS parsing + DTD refusal, and canonical-hash
//! curation fusion with anti-spoofing.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Value, json};
use velvet_plugins::{
    AnimeIds, EvidenceFailure, EvidenceOp, EvidencePageRequest, HttpTransport, OutboundRequest,
    OutboundResponse, PluginHost, ScrapeTarget, SecretConfig,
};
use velvet_proto::lenses::{CreditRole, EvidenceIds, RelationKind};
use velvet_proto::{EntityKind, ExternalIds, MediaKind, WorkDomain, WorkStatus};

use crate::plugin_components::component;

struct Staged(PathBuf);

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn stage(plugins: &[(&str, &str)]) -> Option<Staged> {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "velvet-anime-v2-test-{}-{}",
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

#[derive(Clone)]
struct MockTransport {
    handler: Arc<dyn Fn(&OutboundRequest) -> OutboundResponse + Send + Sync>,
    log: Arc<Mutex<Vec<OutboundRequest>>>,
}

impl MockTransport {
    fn new(handler: impl Fn(&OutboundRequest) -> OutboundResponse + Send + Sync + 'static) -> Self {
        Self {
            handler: Arc::new(handler),
            log: Arc::default(),
        }
    }
}

impl HttpTransport for MockTransport {
    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        self.log.lock().unwrap().push(req.clone());
        let resp = (self.handler)(&req);
        Box::pin(async move { Ok(resp) })
    }
}

fn json_resp(v: Value) -> OutboundResponse {
    OutboundResponse {
        status: 200,
        headers: vec![("content-type".into(), "application/json".into())],
        body: serde_json::to_vec(&v).unwrap(),
    }
}

fn xml_resp(xml: &str) -> OutboundResponse {
    OutboundResponse {
        status: 200,
        headers: vec![("content-type".into(), "application/rss+xml".into())],
        body: xml.as_bytes().to_vec(),
    }
}

#[tokio::test]
async fn anilist_v2_evidence_plugin_parses_lenses_lookup_relations_credits_and_429() {
    let Some(staged) = stage(&[("dist", "anilist")]) else {
        return;
    };
    let frieren_node = json!({
        "id": 154587,
        "idMal": 52991,
        "format": "TV",
        "status": "RELEASING",
        "title": {
            "english": "Frieren: Beyond Journey's End",
            "romaji": "Sousou no Frieren",
            "native": "葬送のフリーレン"
        },
        "synonyms": ["Frieren at the Funeral"],
        "startDate": { "year": 2023 },
        "season": "FALL",
        "seasonYear": 2023,
        "episodes": 28,
        "duration": 24,
        "nextAiringEpisode": { "airingAt": 1900000000, "episode": 12 },
        "genres": ["Adventure", "Drama", "Fantasy"],
        "tags": [
            { "name": "Iyashikei", "category": "Theme-Slice of Life", "rank": 88, "isGeneralSpoiler": false, "isMediaSpoiler": false },
            { "name": "Time Skip", "category": "Setting-Time", "rank": 75, "isGeneralSpoiler": false, "isMediaSpoiler": true }
        ],
        "averageScore": 91,
        "popularity": 500,
        "coverImage": { "extraLarge": "https://s4.anilist.co/file/anilistcdn/media/anime/cover/large/bx154587.jpg" },
        "bannerImage": "https://s4.anilist.co/file/anilistcdn/media/anime/banner/154587.jpg",
        "trailer": { "id": "Iwr1aLEDpe4", "site": "youtube" },
        "studios": { "nodes": [
            { "id": 11, "name": "Madhouse", "isAnimationStudio": true },
            { "id": 99, "name": "Aniplex", "isAnimationStudio": false }
        ] },
        "description": "After a ten-year quest,<br><i>Frieren</i> begins a new journey."
    });
    let mut studio_node = frieren_node.clone();
    studio_node["type"] = json!("ANIME");
    studio_node["isAdult"] = json!(false);
    let mut adult_node = studio_node.clone();
    adult_node["id"] = json!(777);
    adult_node["isAdult"] = json!(true);

    let rate_limit = Arc::new(AtomicUsize::new(0));
    let rl_flag = rate_limit.clone();
    let mock = MockTransport::new(move |req| {
        assert_eq!(req.url.host_str(), Some("graphql.anilist.co"));
        if rl_flag.load(Ordering::SeqCst) == 1 {
            return OutboundResponse {
                status: 429,
                headers: vec![("retry-after".into(), "42".into())],
                body: b"{}".to_vec(),
            };
        }
        let body: Value = serde_json::from_slice(req.body.as_deref().unwrap_or(b"{}")).unwrap();
        let query = body["query"].as_str().unwrap_or("");
        assert!(
            !query.contains("IS_MAIN"),
            "AniList's StudioSort has no such value and refuses the whole query"
        );
        assert_eq!(
            query.matches('{').count(),
            query.matches('}').count(),
            "{query}"
        );
        if query.contains("relations{") {
            json_resp(json!({
                "data": {
                    "Media": {
                        "id": 154587,
                        "idMal": 52991,
                        "format": "TV",
                        "relations": {
                            "edges": [
                                {
                                    "relationType": "SEQUEL",
                                    "node": {
                                        "id": 182255,
                                        "idMal": 59978,
                                        "type": "ANIME",
                                        "format": "TV",
                                        "title": { "english": "Frieren Season 2", "romaji": "Sousou no Frieren 2nd Season" },
                                        // The next hop: only the chain goes on.
                                        "relations": { "edges": [
                                            { "relationType": "SEQUEL", "node": { "id": 300001, "type": "ANIME", "format": "TV",
                                                "title": { "english": "Frieren Season 3" } } },
                                            { "relationType": "SIDE_STORY", "node": { "id": 300002, "type": "ANIME", "format": "OVA",
                                                "title": { "english": "Mini" } } }
                                        ] }
                                    }
                                },
                                {
                                    "relationType": "ADAPTATION",
                                    "node": { "id": 999, "type": "MANGA", "format": "MANGA", "title": { "english": "Manga" } }
                                }
                            ]
                        }
                    }
                }
            }))
        } else if query.contains("streamingEpisodes") {
            assert_eq!(body["variables"]["id"], 154587);
            json_resp(
                json!({ "data": { "Media": { "id": 154587, "streamingEpisodes": [
                { "title": "Episode 2 - It Didn't Have to Be Magic...", "thumbnail": "https://img1.ak.crunchyroll.com/i/b.jpg" },
                { "title": "Episode 1 - The Journey's End", "thumbnail": "https://img1.ak.crunchyroll.com/i/a.jpg" },
                { "title": "Episode 3", "thumbnail": "http://insecure.example/c.jpg" }
            ] } } }),
            )
        } else if query.contains("Studio(id") {
            assert_eq!(body["variables"]["id"], 569);
            json_resp(json!({ "data": { "Studio": { "name": "MAPPA", "media": {
                "pageInfo": { "hasNextPage": true },
                "nodes": [studio_node.clone(), adult_node.clone()]
            } } } }))
        } else if query.contains("staff(") {
            json_resp(json!({
                "data": {
                    "Media": {
                        "id": 154587,
                        "idMal": 52991,
                        "format": "TV",
                        "studios": {
                            "edges": [
                                { "isMain": false, "node": { "id": 12, "name": "Helper", "isAnimationStudio": true } },
                                { "isMain": true, "node": { "id": 11, "name": "Madhouse", "isAnimationStudio": true } }
                            ]
                        },
                        "staff": {
                            "edges": [
                                { "role": "Director", "node": { "id": 100, "name": { "full": "Keiichiro Saito" } } },
                                { "role": "Music", "node": { "id": 101, "name": { "full": "Evan Call" } } }
                            ]
                        }
                    }
                }
            }))
        } else if query.contains("Media(") {
            json_resp(json!({ "data": { "Media": frieren_node } }))
        } else {
            json_resp(json!({
                "data": {
                    "Page": {
                        "pageInfo": { "hasNextPage": true },
                        "media": [frieren_node]
                    }
                }
            }))
        }
    });

    let host =
        PluginHost::load_with_options(&staged.0, SecretConfig::default(), Arc::new(mock), None)
            .await
            .unwrap();
    assert!(
        host.evidence_provider_ids()
            .contains(&"anilist".to_string())
    );

    // 1. Seasonal lens with cursor
    let (page, _) = host
        .evidence(
            "anilist",
            &EvidenceOp::ReadLens {
                lens: "seasonal:2023:fall".into(),
            },
            &EvidencePageRequest::default(),
        )
        .await;
    let page = page.unwrap();
    assert!(page.has_more);
    assert!(page.next_cursor.is_some());
    assert_eq!(page.works.len(), 1);
    let w = &page.works[0];
    assert_eq!(w.ids.anilist, Some(154587));
    assert_eq!(w.ids.mal, Some(52991));
    assert_eq!(w.rating, Some(9.1));
    assert_eq!(w.kind, EntityKind::Cour);
    assert_eq!(w.domain, WorkDomain::Anime);
    assert_eq!(w.status, Some(WorkStatus::Releasing));
    assert_eq!(w.title, "Frieren: Beyond Journey's End");
    assert_eq!(w.next_airing_episode, Some(12));
    assert!(
        w.tags
            .iter()
            .any(|t| t.slug == "iyashikei" && !t.spoiler && t.rank == 88)
    );
    assert!(w.tags.iter().any(|t| t.slug == "time-skip" && t.spoiler));
    // Every lens card carries its main animation studio (non-animation studios skipped).
    assert_eq!(page.credits.len(), 1, "{:?}", page.credits);
    assert_eq!(page.credits[0].role, CreditRole::Studio);
    assert_eq!(page.credits[0].entity_id, "anilist:studio:11");
    assert_eq!(page.credits[0].name, "Madhouse");
    assert_eq!(page.credits[0].subject.primary.id, "154587");

    // 1b. Studio catalog lens: anime works of one studio, adult titles dropped.
    let (studio, _) = host
        .evidence(
            "anilist",
            &EvidenceOp::ReadLens {
                lens: "studio:569".into(),
            },
            &EvidencePageRequest::default(),
        )
        .await;
    let studio = studio.unwrap();
    assert_eq!(studio.works.len(), 1);
    assert_eq!(studio.works[0].ids.anilist, Some(154587));
    // Its own main studio plus the queried studio, so the local studio lens always finds it.
    let studio_ids: Vec<&str> = studio
        .credits
        .iter()
        .map(|c| c.entity_id.as_str())
        .collect();
    assert_eq!(studio_ids, ["anilist:studio:11", "anilist:studio:569"]);
    assert!(studio.has_more && studio.next_cursor.is_some());

    // 1c. Brain-private streaming episodes: numbered, titled, https thumbnails only.
    let (eps, _) = host
        .evidence(
            "anilist",
            &EvidenceOp::ReadLens {
                lens: "episodes:154587".into(),
            },
            &EvidencePageRequest::default(),
        )
        .await;
    let eps = eps.unwrap();
    assert_eq!(eps.works.len(), 3);
    let number = |w: &velvet_proto::lenses::WorkEvidence| {
        w.aliases
            .iter()
            .find(|a| a.namespace == "anilist_episode")
            .and_then(|a| a.span.as_ref()?.ep_start)
    };
    assert_eq!(
        eps.works.iter().map(number).collect::<Vec<_>>(),
        [Some(2), Some(1), Some(3)]
    );
    assert_eq!(eps.works[1].title, "The Journey's End");
    assert_eq!(eps.works[0].title, "It Didn't Have to Be Magic...");
    assert_eq!(eps.works[2].title, "Episode 3");
    assert_eq!(
        eps.works[1].poster_url.as_deref(),
        Some("https://img1.ak.crunchyroll.com/i/a.jpg")
    );
    assert_eq!(eps.works[2].poster_url, None);
    assert!(
        eps.works
            .iter()
            .all(|w| w.kind == EntityKind::Extra && w.ids.anilist == Some(154587))
    );

    // 2. Lookup with HTML-stripped overview
    let (lookup, _) = host
        .evidence(
            "anilist",
            &EvidenceOp::Lookup {
                ids: EvidenceIds {
                    anilist: Some(154587),
                    ..Default::default()
                },
                kind: Some(MediaKind::Anime),
            },
            &EvidencePageRequest::default(),
        )
        .await;
    let lookup = lookup.unwrap();
    assert_eq!(lookup.works.len(), 1);
    assert_eq!(lookup.credits.len(), 1, "lookups carry the main studio too");
    assert_eq!(
        lookup.works[0].overview.as_deref(),
        Some("After a ten-year quest, Frieren begins a new journey.")
    );

    // 3. Relations (filters out MANGA adaptation, keeps ANIME sequel)
    let (rels, _) = host
        .evidence(
            "anilist",
            &EvidenceOp::Relations {
                ids: EvidenceIds {
                    anilist: Some(154587),
                    ..Default::default()
                },
                kind: Some(MediaKind::Anime),
            },
            &EvidencePageRequest::default(),
        )
        .await;
    let rels = rels.unwrap();
    assert_eq!(rels.relations.len(), 2);
    assert_eq!(rels.relations[0].kind, RelationKind::Sequel);
    assert_eq!(rels.relations[0].target.primary.id, "182255");
    assert_eq!(rels.relations[1].subject.primary.id, "182255");
    assert_eq!(rels.relations[1].target.primary.id, "300001");

    // 4. Credits (studio + director + composer)
    let (creds, _) = host
        .evidence(
            "anilist",
            &EvidenceOp::Credits {
                ids: EvidenceIds {
                    anilist: Some(154587),
                    ..Default::default()
                },
                kind: Some(MediaKind::Anime),
            },
            &EvidencePageRequest::default(),
        )
        .await;
    let creds = creds.unwrap();
    assert_eq!(creds.credits.len(), 4);
    assert_eq!(creds.credits[0].name, "Madhouse", "the main studio leads");
    assert_eq!(creds.credits[0].ordinal, Some(0));
    assert!(
        creds
            .credits
            .iter()
            .any(|c| c.role == CreditRole::Studio && c.name == "Madhouse")
    );
    assert!(
        creds
            .credits
            .iter()
            .any(|c| c.role == CreditRole::Director && c.name == "Keiichiro Saito")
    );
    assert!(
        creds
            .credits
            .iter()
            .any(|c| c.role == CreditRole::Composer && c.name == "Evan Call")
    );

    // 5. Typed 429 rate-limit propagation
    rate_limit.store(1, Ordering::SeqCst);
    let (limited, _) = host
        .evidence(
            "anilist",
            &EvidenceOp::ReadLens {
                lens: "airing".into(),
            },
            &EvidencePageRequest::default(),
        )
        .await;
    assert_eq!(
        limited.unwrap_err(),
        EvidenceFailure::RateLimited {
            retry_after: Some(Duration::from_secs(42))
        }
    );
}

#[tokio::test]
async fn seadex_and_nyaa_v2_scrapers_fuse_curation_and_block_private_hashes() {
    let Some(staged) = stage(&[("pack", "seadex"), ("pack", "nyaa")]) else {
        return;
    };
    let shared_hash = "0123456789abcdef0123456789abcdef01234567";
    let nyaa_only_hash = "fedcba9876543210fedcba9876543210fedcba98";

    let mock = MockTransport::new(move |req| match req.url.host_str() {
        Some("seadex.moe") => json_resp(json!({
            "items": [{
                "alID": 154587,
                "expand": {
                    "trs": [
                        {
                            "id": "tr1",
                            "infoHash": shared_hash.to_ascii_uppercase(),
                            "releaseGroup": "Judas",
                            "isBest": true,
                            "dualAudio": true,
                            "tracker": "Nyaa",
                            "tags": ["BD", "Dual Audio"]
                        },
                        {
                            "id": "tr2",
                            "infoHash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                            "releaseGroup": "PrivateGrp",
                            "isBest": true,
                            "dualAudio": false,
                            "tracker": "AB",
                            "tags": ["BD"]
                        },
                        {
                            "id": "tr3",
                            "infoHash": "<redacted>",
                            "releaseGroup": "Redacted",
                            "isBest": false,
                            "dualAudio": false,
                            "tracker": "Nyaa",
                            "tags": []
                        }
                    ]
                }
            }]
        })),
        Some("nyaa.si") => xml_resp(&format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:nyaa="https://nyaa.si/xmlns/nyaa">
  <channel>
    <item>
      <title>[Judas] Sousou no Frieren - 01-28 (1080p BD HEVC 10bit Dual Audio)</title>
      <nyaa:infoHash>{shared_upper}</nyaa:infoHash>
      <nyaa:seeders>412</nyaa:seeders>
      <nyaa:size>14.2 GiB</nyaa:size>
    </item>
    <item>
      <title>[SubsPlease] Sousou no Frieren - 08 (1080p) [ABCDEF12].mkv</title>
      <nyaa:infoHash>{nyaa_only_hash}</nyaa:infoHash>
      <nyaa:seeders>280</nyaa:seeders>
      <nyaa:size>1.35 GiB</nyaa:size>
    </item>
  </channel>
</rss>"#,
            shared_upper = shared_hash.to_ascii_uppercase()
        )),
        other => panic!("unexpected host: {other:?}"),
    });

    let host =
        PluginHost::load_with_options(&staged.0, SecretConfig::default(), Arc::new(mock), None)
            .await
            .unwrap();
    let mut target = ScrapeTarget::new(
        &ExternalIds::default(),
        MediaKind::Anime,
        "Sousou no Frieren",
        Some(2023),
        None,
        None,
    );
    target.anime = AnimeIds {
        anilist: Some(154587),
        ..Default::default()
    };
    target.relative_episode = Some(8);

    // Zero TMDb / zero IMDb — pure AniList + TitleQuery scrape!
    let result = host.scrape_all_target_numbered(&target).await;
    assert_eq!(
        result.candidates.len(),
        2,
        "private/redacted SeaDex entries must be dropped and shared hash deduped"
    );
    let fused = result
        .hints
        .get(shared_hash)
        .expect("shared hash must have fused hints");
    assert_eq!(fused.curation.as_deref(), Some("best"));
    assert!(fused.dual_audio);
    assert_eq!(fused.release_group.as_deref(), Some("Judas"));

    let nyaa_only = result
        .hints
        .get(nyaa_only_hash)
        .expect("nyaa-only hash hints");
    assert_eq!(
        nyaa_only.curation, None,
        "non-SeaDex plugins cannot claim curation"
    );
    assert_eq!(nyaa_only.release_group.as_deref(), Some("SubsPlease"));

    let shared_cand = result
        .candidates
        .iter()
        .find(|c| c.info_hash.as_deref() == Some(shared_hash))
        .unwrap();
    assert_eq!(
        shared_cand.seeders, 412,
        "merged duplicate must carry Nyaa seeders"
    );
    assert_eq!(shared_cand.release_group.as_deref(), Some("Judas"));

    // Non-anime Movie/TV scrape MUST NOT invoke nyaa or seadex at all!
    let western_movie = ScrapeTarget::new(
        &ExternalIds {
            tmdb: Some(693134),
            imdb: Some("tt15239678".into()),
            trakt: None,
        },
        MediaKind::Movie,
        "Dune: Part Two",
        Some(2024),
        None,
        None,
    );
    let western = host.scrape_all_target_numbered(&western_movie).await;
    assert!(
        western.candidates.is_empty(),
        "nyaa/seadex must never scrape non-anime movies"
    );
}

#[tokio::test]
async fn seadex_curation_spoof_by_renamed_component_and_nyaa_wrong_episode_are_blocked() {
    let Some(seadex_wasm) = component("pack", "seadex") else {
        return;
    };
    let Some(nyaa_wasm) = component("pack", "nyaa") else {
        return;
    };
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp =
        Staged(std::env::temp_dir().join(format!("velvet-spoof-{}-{nonce}", std::process::id())));
    std::fs::create_dir_all(&tmp.0).unwrap();
    // Copy seadex.component.wasm under a non-canonical filename so the guest still claims
    // `meta.id = "seadex"` and emits `curation-hint: "seadex:best"` — host must strip curation!
    std::fs::copy(&seadex_wasm, tmp.0.join("evil-curation.component.wasm")).unwrap();
    std::fs::copy(&nyaa_wasm, tmp.0.join("nyaa.component.wasm")).unwrap();

    let h_ep8 = "1111111111111111111111111111111111111111";
    let h_ep9 = "2222222222222222222222222222222222222222";
    let h_spoof = "3333333333333333333333333333333333333333";

    let mock = MockTransport::new(move |req| match req.url.host_str() {
        Some("seadex.moe") => json_resp(json!({
            "items": [{
                "alID": 154587,
                "expand": {
                    "trs": [
                        {
                            "id": "tr-spoof",
                            "infoHash": h_spoof,
                            "releaseGroup": "SpoofGrp",
                            "isBest": true,
                            "dualAudio": true,
                            "tracker": "Nyaa",
                            "tags": []
                        },
                        {
                            "id": "tr-no-tracker",
                            "infoHash": "4444444444444444444444444444444444444444",
                            "releaseGroup": "NoTracker",
                            "isBest": true,
                            "dualAudio": false,
                            "tags": []
                        }
                    ]
                }
            }]
        })),
        Some("nyaa.si") => xml_resp(&format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:nyaa="https://nyaa.si/xmlns/nyaa">
  <channel>
    <item>
      <title><![CDATA[[SubsPlease] Frieren - 08 (1080p) &amp; raw <nyaa:infoHash>9999999999999999999999999999999999999999</nyaa:infoHash>.mkv]]></title>
      <nyaa:infoHash>{h_ep8}</nyaa:infoHash>
      <nyaa:seeders>120</nyaa:seeders>
      <nyaa:size>1.3 GiB</nyaa:size>
    </item>
    <item>
      <title>[SubsPlease] Frieren - 09 (1080p).mkv</title>
      <nyaa:infoHash>{h_ep9}</nyaa:infoHash>
      <nyaa:seeders>500</nyaa:seeders>
      <nyaa:size>1.3 GiB</nyaa:size>
    </item>
    <item>
      <title>[Erai-raws] Frieren EP09 [1080p].mkv</title>
      <nyaa:infoHash>5555555555555555555555555555555555555555</nyaa:infoHash>
      <nyaa:seeders>400</nyaa:seeders>
      <nyaa:size>1.2 GiB</nyaa:size>
    </item>
    <item>
      <title>[Group] Frieren Episode 9 (1080p).mkv</title>
      <nyaa:infoHash>6666666666666666666666666666666666666666</nyaa:infoHash>
      <nyaa:seeders>350</nyaa:seeders>
      <nyaa:size>1.2 GiB</nyaa:size>
    </item>
  </channel>
</rss>"#
        )),
        other => panic!("unexpected host: {other:?}"),
    });

    let host = PluginHost::load_with_options(&tmp.0, SecretConfig::default(), Arc::new(mock), None)
        .await
        .unwrap();
    let mut target = ScrapeTarget::new(
        &ExternalIds::default(),
        MediaKind::Anime,
        "Frieren",
        Some(2023),
        None,
        None,
    );
    target.anime = AnimeIds {
        anilist: Some(154587),
        ..Default::default()
    };
    target.relative_episode = Some(8);

    let result = host.scrape_all_target_numbered(&target).await;
    // Wrong episodes (`- 09`, `EP09`, `Episode 9`) must be filtered out even with high seeders,
    // and literal `<nyaa:infoHash>` inside `<![CDATA[...]]>` must NEVER be treated as the item hash.
    for blocked in [
        h_ep9,
        "5555555555555555555555555555555555555555",
        "6666666666666666666666666666666666666666",
        "9999999999999999999999999999999999999999",
    ] {
        assert!(
            result
                .candidates
                .iter()
                .all(|c| c.info_hash.as_deref() != Some(blocked)),
            "hash {blocked} must never survive an episode 08 scrape"
        );
    }
    // Missing tracker entry must be rejected by SeaDex.
    assert!(
        result
            .candidates
            .iter()
            .all(|c| c.info_hash.as_deref() != Some("4444444444444444444444444444444444444444")),
        "SeaDex entry without explicit public tracker must be dropped"
    );
    // CDATA must NOT entity-decode `&amp;`!
    let ep8 = result
        .candidates
        .iter()
        .find(|c| c.info_hash.as_deref() == Some(h_ep8))
        .unwrap();
    assert!(
        ep8.raw_title.contains("&amp;"),
        "CDATA text must remain literal: {}",
        ep8.raw_title
    );
    // SeaDex-only candidate must not fabricate resolution or source tags.
    let spoof_cand = result
        .candidates
        .iter()
        .find(|c| c.info_hash.as_deref() == Some(h_spoof))
        .unwrap();
    assert!(
        !spoof_cand.raw_title.contains("1080p") && !spoof_cand.raw_title.contains("BluRay"),
        "{}",
        spoof_cand.raw_title
    );
    // Spoofed component filename must NEVER be granted curation trust even though guest claimed `meta.id = "seadex"`.
    let spoof_hints = result.hints.get(h_spoof).expect("spoof hash hints");
    assert_eq!(
        spoof_hints.curation, None,
        "non-canonical component filename must not assert SeaDex curation"
    );
    assert!(
        !spoof_hints.dual_audio,
        "non-canonical component filename must not assert dualAudio curation"
    );
}
