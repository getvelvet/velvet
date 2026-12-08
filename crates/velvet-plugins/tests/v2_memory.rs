//! Heap gates for `velvet:provider@0.2.0` calls, in their own test binary
//! because they install a counting global allocator:
//!
//! * repeated v2 debrid calls (typed check, inspect, account hashes, resolve
//!   through the account-ref fast path and the add flow) retain no heap once
//!   warm (reported in MiB, gated at under 5 KiB of growth over 100 rounds);
//! * sixteen concurrent hostile evidence calls that return far more than the
//!   per-call lift allowance fail with the hostcall-fuel trap at the return
//!   boundary, before the host materializes the result, so peak host heap
//!   stays bounded (guest linear memory is bounded by the store's own limit).

use std::alloc::{GlobalAlloc, Layout, System};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use serde_json::{Value, json};
use velvet_plugins::{
    EvidenceFailure, EvidenceOp, EvidencePageRequest, FileSelector, HttpTransport, OutboundRequest,
    OutboundResponse, PluginHost, SecretConfig,
};

struct Counting;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            let now = CURRENT.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            PEAK.fetch_max(now, Ordering::Relaxed);
        }
        ptr
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        CURRENT.fetch_sub(layout.size(), Ordering::Relaxed);
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

/// The counters are process-wide: measurements must not overlap.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const MIB: f64 = 1024.0 * 1024.0;
const HASH_A: &str = "61065ea115b7cc3e8db9fb5ab1f6f327f08bd1c9";
const HASH_B: &str = "03dd34fea0ff15a451c1723062a901aa3a0ad458";

#[path = "../../../testdata/plugin_components.rs"]
mod plugin_components;
use plugin_components::component;

fn stage(name: &str, plugins: &[(&str, &str)]) -> Option<PathBuf> {
    let dir = std::env::temp_dir().join(format!("velvet-v2-memory-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (sub, plugin) in plugins {
        std::fs::copy(
            component(sub, plugin)?,
            dir.join(format!("{plugin}.component.wasm")),
        )
        .unwrap();
    }
    Some(dir)
}

#[derive(Clone)]
struct Mock(Arc<Mutex<Option<String>>>);

fn reply(status: u16, body: Value) -> OutboundResponse {
    OutboundResponse {
        status,
        headers: vec![("x-total-count".into(), "1".into())],
        body: serde_json::to_vec(&body).unwrap(),
    }
}

impl HttpTransport for Mock {
    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        let path = req.url.path().trim_start_matches("/rest/1.0").to_string();
        let body = String::from_utf8(req.body.clone().unwrap_or_default()).unwrap_or_default();
        let selected = self.0.clone();
        let resp = match (req.method.as_str(), path.as_str()) {
            (_, p) if p.starts_with("/torrents/instantAvailability/") => reply(
                200,
                json!({ HASH_A: {"rd": [{"1": {"filename": "a.mkv", "filesize": 1}}]} }),
            ),
            ("GET", "/torrents") => reply(
                200,
                json!([{"id": "TACC", "hash": HASH_B, "status": "downloaded"}]),
            ),
            ("GET", "/torrents/info/TACC") => reply(
                200,
                json!({"id": "TACC", "hash": HASH_B, "status": "downloaded",
                    "files": [{"id": 1, "path": "/b.mkv", "bytes": 10u64, "selected": 1}],
                    "links": ["https://real-debrid.com/d/B"]}),
            ),
            ("POST", "/torrents/addMagnet") => reply(200, json!({"id": "TID1"})),
            ("GET", "/torrents/info/TID1") => {
                let chosen = selected.lock().unwrap().is_some();
                reply(
                    200,
                    json!({"id": "TID1", "status": if chosen { "downloaded" } else { "waiting_files_selection" },
                        "files": [{"id": 1, "path": "/a.mkv", "bytes": 20u64, "selected": u8::from(chosen)}],
                        "links": if chosen { json!(["https://real-debrid.com/d/A"]) } else { json!([]) }}),
                )
            }
            ("POST", "/torrents/selectFiles/TID1") => {
                *selected.lock().unwrap() = Some(body);
                reply(204, Value::Null)
            }
            ("POST", "/unrestrict/link") => reply(
                200,
                json!({"download": "https://cdn.real-debrid.com/x.mkv", "filename": "x.mkv", "filesize": 20u64}),
            ),
            _ => reply(404, json!({"error": "unknown_ressource"})),
        };
        Box::pin(async move { Ok(resp) })
    }
}

fn secrets() -> SecretConfig {
    SecretConfig {
        realdebrid_api_key: Some("rd-SECRET-55aa77ee".into()),
        ..Default::default()
    }
}

async fn round(host: &PluginHost) {
    let check = host
        .check_debrid_cache_by_provider(&[HASH_A.into(), HASH_B.into()])
        .await;
    assert!(check.outcomes[0].1.is_ok());
    let (inv, _) = host.inspect_debrid("realdebrid", HASH_B).await;
    assert!(inv.is_ok());
    assert!(
        host.debrid_account_hashes("realdebrid", None, None)
            .await
            .result
            .is_ok()
    );
    let fast = host
        .resolve_debrid(Some("realdebrid"), HASH_B, None, None, None)
        .await
        .unwrap();
    assert!(fast.account_scoped);
    let added = host
        .resolve_debrid_on("realdebrid", HASH_A, &FileSelector::Best(None))
        .await;
    assert!(added.result.is_ok(), "{:?}", added.result);
}

#[tokio::test(flavor = "multi_thread")]
async fn repeated_v2_debrid_calls_retain_no_heap() {
    let _serial = SERIAL.lock().await;
    let Some(dir) = stage("retained", &[("pack", "realdebrid")]) else {
        return;
    };
    let mock = Mock(Arc::default());
    let host = PluginHost::load_from_dir_with_transport(&dir, secrets(), Arc::new(mock))
        .await
        .unwrap();
    // Warm up: lazily initialized runtime state, pools, caches.
    for _ in 0..20 {
        round(&host).await;
    }
    let baseline = CURRENT.load(Ordering::Relaxed);
    for _ in 0..100 {
        round(&host).await;
    }
    let retained = CURRENT.load(Ordering::Relaxed).saturating_sub(baseline);
    eprintln!(
        "100 rounds of v2 debrid calls retained {:.2} MiB ({retained} bytes)",
        retained as f64 / MIB
    );
    assert!(
        retained < 5 * 1024,
        "repeated v2 calls must not grow the heap ({retained} bytes)"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn hostile_v2_results_trap_before_the_host_materializes_them() {
    let _serial = SERIAL.lock().await;
    let Some(dir) = stage("flood", &[("dist-test", "evidence-v2")]) else {
        return;
    };
    let mock = Mock(Arc::default());
    let host = Arc::new(
        PluginHost::load_from_dir_with_transport(&dir, SecretConfig::default(), Arc::new(mock))
            .await
            .unwrap(),
    );
    let flood = EvidenceOp::ReadLens {
        lens: "flood".into(),
    };
    let request = EvidencePageRequest {
        limit: 50,
        ..Default::default()
    };
    // The guest built its whole page and returned it: the call fails at the
    // return boundary with the hostcall-fuel trap, not a timeout or an
    // earlier guest trap.
    let assert_fuel_trap = |result: Result<_, EvidenceFailure>| match result {
        Err(EvidenceFailure::Host(text)) => {
            assert!(
                text.contains("fuel allocated for hostcalls has been exhausted"),
                "{text}"
            )
        }
        other => panic!("expected the lift-fuel trap, got {other:?}"),
    };
    // Warm once so compilation and pools are not counted.
    assert_fuel_trap(
        host.evidence("evidence-v2", &flood, &request)
            .await
            .0
            .map(|_| ()),
    );
    let baseline = CURRENT.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let calls: Vec<_> = (0..16)
        .map(|_| {
            let (host, flood, request) = (host.clone(), flood.clone(), request.clone());
            tokio::spawn(async move {
                host.evidence("evidence-v2", &flood, &request)
                    .await
                    .0
                    .map(|_| ())
            })
        })
        .collect();
    for call in calls {
        assert_fuel_trap(call.await.unwrap());
    }
    let peak = PEAK.load(Ordering::Relaxed).saturating_sub(baseline);
    eprintln!(
        "16 concurrent hostile v2 floods: peak host heap {:.1} MiB",
        peak as f64 / MIB
    );
    // Each lift is charged against a 4 MiB allowance before allocating.
    assert!(peak < 16 * 6 * 1024 * 1024, "peak host heap {peak} bytes");
    // The host carries on: an ordinary page from the same plugin still works.
    let trending = EvidenceOp::ReadLens {
        lens: "trending".into(),
    };
    assert!(
        host.evidence("evidence-v2", &trending, &request)
            .await
            .0
            .is_ok()
    );
    let _ = std::fs::remove_dir_all(dir);
}
