//! The repo's debrid-v2 fixture alone is sufficient. No scraper, account,
//! network access or companion provider pack is needed.
use super::*;
use crate::preflight::oracle;
use std::{
    sync::atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering},
    time::Duration,
};
use tokio::{sync::oneshot, time::timeout};
use velvet_db::{CacheState, radar::Sources};
use velvet_proto::radar::Request;

#[derive(Default)]
struct Replies {
    ready: AtomicBool,
    checks: AtomicUsize,
    inspect_status: AtomicU16,
    pause: Mutex<Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>>,
}

impl HttpTransport for Replies {
    fn send(
        &self,
        req: OutboundRequest,
    ) -> BoxFuture<'static, std::result::Result<OutboundResponse, String>> {
        assert_eq!(req.method, "GET");
        let mut status = 200;
        let mut pause = None;
        let data = if req.url.path().ends_with("/mylist") {
            json!([])
        } else {
            assert!(req.url.path().ends_with("/checkcached"));
            if req.url.query_pairs().any(|(k, _)| k == "list_files") {
                status = self.inspect_status.load(Ordering::Relaxed);
            } else {
                self.checks.fetch_add(1, Ordering::Relaxed);
                pause = self.pause.lock().unwrap().take();
            }
            if self.ready.load(Ordering::Relaxed) {
                json!({(HASH): {}, (OTHER): {}})
            } else {
                json!({})
            }
        };
        Box::pin(async move {
            if let Some((started, resume)) = pause {
                started.send(()).unwrap();
                resume.await.unwrap();
            }
            Ok(OutboundResponse {
                status,
                headers: vec![("content-type".into(), "application/json".into())],
                body: serde_json::to_vec(&json!({"success":true, "data":data})).unwrap(),
            })
        })
    }
}

fn account(name: &str) -> SecretConfig {
    SecretConfig {
        extra_slots: [("torbox".into(), name.into())].into(),
        ..Default::default()
    }
}

async fn fixture() -> Option<(tempfile::TempDir, Arc<BrainState>, Arc<Replies>)> {
    let wasm = plugin_components::component("dist-test", "debrid-v2-fixture")?;
    let (dir, cfg) = library_fixture();
    std::fs::create_dir(&cfg.plugins_dir).unwrap();
    std::fs::copy(wasm, cfg.plugins_dir.join("torbox.component.wasm")).unwrap();
    let replies = Arc::new(Replies::default());
    let b = BrainState::new_with_plugin_transport(cfg, account("fixture-a"), replies.clone())
        .await
        .unwrap();
    assert_eq!(b.plugins.debrid_provider_ids(), ["torbox"]);
    Some((dir, Arc::new(b), replies))
}

async fn arrival(b: &BrainState) {
    let movie = request(0);
    let (key, _) =
        b.db.set_saved(&movie.media_id, movie.kind, &movie.title, None, true)
            .await
            .unwrap();
    let watch = Request {
        media_id: movie.media_id,
        title: movie.title,
        kind: movie.kind,
        mode: Mode::Copy,
        season: None,
        episode: None,
        work_id: None,
    };
    assert!(b.db.monitor_title(&key, &watch).await.unwrap());
    let job = b.db.radar_due(0, 1).await.unwrap().remove(0);
    let result = Assessment {
        state: State::Ready,
        confidence: Confidence::Confirmed,
        checked_at: Utc::now().timestamp(),
        ..Default::default()
    };
    assert!(
        b.db.radar_publish_with_sources(
            &job,
            "fire",
            "policy",
            &result,
            None,
            Sources {
                active: vec![source_tag("torbox", HASH)],
                ..Default::default()
            },
        )
        .await
        .unwrap()
    );
    assert!(newly_ready(b).await);
}

async fn newly_ready(b: &BrainState) -> bool {
    b.db.radar_entries("fire", "policy").await.unwrap()[0].newly_ready
}

async fn wait_for_row(b: &BrainState, expected: CacheState) {
    timeout(Duration::from_secs(3), async {
        loop {
            let rows = b
                .debrid_cache
                .fresh(b.plugins.provider_generation(), &[HASH.into()], Utc::now())
                .await
                .unwrap();
            if rows
                .iter()
                .any(|r| r.provider_id == "torbox" && r.state == expected)
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn oracle_miss_withdraws_an_arrival_and_radar_consumes_cached_losses_without_a_recheck() {
    let Some((_dir, b, replies)) = fixture().await else {
        return;
    };
    arrival(&b).await;
    let before = b.radar.epoch();
    let hashes = [HASH.to_uppercase(), OTHER.into()];
    assert!(oracle::check_cached(&b, &hashes).await.is_empty());
    assert!(!newly_ready(&b).await);
    assert_eq!(b.radar.epoch(), before + 1, "one withdrawal per batch");
    wait_for_row(&b, CacheState::Unavailable).await;

    let mut o = observe(&b, &request(0), &[0], Mode::Copy).await.unwrap();
    let packs = providers::available(
        &b,
        &mut o,
        &["torbox".into()],
        &[HASH.into(), OTHER.into()],
        &Default::default(),
    )
    .await
    .unwrap();
    assert!(packs.is_empty());
    assert!(!o.deferred());
    assert_eq!(
        o.take_losses(),
        [
            ("torbox".into(), HASH.into()),
            ("torbox".into(), OTHER.into())
        ]
        .into()
    );
    assert_eq!(replies.checks.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn switched_account_and_replaced_component_ignore_both_kinds_of_fresh_rows() {
    let Some((_dir, b, replies)) = fixture().await else {
        return;
    };
    let hashes = [HASH.to_owned()];
    assert!(oracle::check_cached(&b, &hashes).await.is_empty());
    wait_for_row(&b, CacheState::Unavailable).await;
    assert!(
        crate::debrid_play::provider_order(&b, HASH, None, true)
            .await
            .is_empty()
    );
    b.plugins.update_secrets(account("fixture-b"));
    replies.ready.store(true, Ordering::Relaxed);
    assert_eq!(
        crate::debrid_play::provider_order(&b, HASH, None, true).await,
        ["torbox"]
    );
    assert_eq!(oracle::check_cached(&b, &hashes).await[HASH], "torbox");
    wait_for_row(&b, CacheState::Ready).await;
    crate::plugin_install::reload_live(&b, None).await.unwrap();
    assert_eq!(oracle::check_cached(&b, &hashes).await[HASH], "torbox");
    assert_eq!(
        replies.checks.load(Ordering::Relaxed),
        2,
        "identical reload kept cache"
    );

    let path = b.config.plugins_dir.join("torbox.component.wasm");
    let mut bytes = std::fs::read(&path).unwrap();
    bytes.extend_from_slice(b"\0\x02\x01x");
    std::fs::write(path, bytes).unwrap();
    crate::plugin_install::reload_live(&b, None).await.unwrap();
    replies.ready.store(false, Ordering::Relaxed);
    let mut o = observe(&b, &request(0), &[0], Mode::Copy).await.unwrap();
    let packs = providers::available(&b, &mut o, &["torbox".into()], &hashes, &Default::default())
        .await
        .unwrap();
    assert!(packs.is_empty());
    assert_eq!(o.take_losses(), [("torbox".into(), HASH.into())].into());
    assert_eq!(replies.checks.load(Ordering::Relaxed), 3);
}

#[tokio::test]
async fn old_provider_replies_cannot_answer_or_revoke_the_new_accounts_sources() {
    let Some((_dir, b, replies)) = fixture().await else {
        return;
    };
    let hashes = [HASH.to_owned()];
    arrival(&b).await;
    for was_ready in [false, true] {
        replies.ready.store(was_ready, Ordering::Relaxed);
        let (start, started) = oneshot::channel();
        let (resume, wait) = oneshot::channel();
        *replies.pause.lock().unwrap() = Some((start, wait));
        let mut old = std::pin::pin!(oracle::check_cached(&b, &hashes));
        tokio::select! {
            _ = &mut old => panic!("expected a fresh provider check"),
            result = started => result.unwrap(),
        }
        b.plugins
            .update_secrets(account(if was_ready { "fixture-c" } else { "fixture-b" }));
        resume.send(()).unwrap();
        assert!(old.await.is_empty());
        assert!(newly_ready(&b).await);
        assert!(
            b.debrid_cache
                .fresh(b.plugins.provider_generation(), &hashes, Utc::now())
                .await
                .unwrap()
                .is_empty()
        );
    }
    assert_eq!(replies.checks.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn inspect_loss_survives_a_picker_timeout_without_cancelling_its_own_scan() {
    let Some((_dir, b, replies)) = fixture().await else {
        return;
    };
    arrival(&b).await;
    let pack = inventory::Pack {
        provider: "torbox".into(),
        hash: HASH.into(),
        generation: b.plugins.provider_generation(),
    };
    let before = b.radar.epoch();
    for status in [503, 404] {
        replies.inspect_status.store(status, Ordering::Relaxed);
        b.seasons.cache.clear();
        let mut rx = b
            .seasons
            .cache
            .request(&b, &pack, inventory::Caller::Discovery)
            .unwrap();
        drop(rx.wait_for(Option::is_some).await.unwrap());
        let inv = b.seasons.cache.current(&pack);
        if status == 503 {
            assert!(inv.is_none(), "a transient failure is not a loss");
        } else {
            let r = request(0);
            let mut o = observe(&b, &r, &[0], Mode::Copy).await.unwrap();
            add(&b, &mut o, &r, HASH, &inv.unwrap()).await;
            assert!(!o.deferred());
            assert_eq!(o.take_losses(), [("torbox".into(), HASH.into())].into());
        }
        assert!(newly_ready(&b).await);
        assert_eq!(b.radar.epoch(), before, "discovery must not cancel itself");
    }
    b.seasons.cache.clear();
    drop(
        b.seasons
            .cache
            .request(&b, &pack, inventory::Caller::Interactive)
            .unwrap(),
    );
    timeout(Duration::from_secs(3), async {
        while newly_ready(&b).await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(b.radar.epoch(), before + 1);
    assert_eq!(
        b.seasons.cache.current(&pack).unwrap().cache,
        CacheAnswer::Unavailable
    );
    assert!(b.seasons.cache.flight(&pack).is_none());
}
