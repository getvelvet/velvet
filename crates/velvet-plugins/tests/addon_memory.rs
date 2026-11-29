//! Peak heap for decoding a hostile custom addon response, in its own test
//! binary because it installs a counting global allocator.
//!
//! An 8 MiB `{"streams":[0,0,...]}` body cost ~136 MiB through a
//! `serde_json::Value` tree; the bounded decoder must stay near the size of
//! the body itself.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::future::BoxFuture;
use velvet_plugins::{AddonSecret, HttpTransport, OutboundRequest, OutboundResponse, PluginHost, SecretConfig};
use velvet_proto::{ExternalIds, MediaKind};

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

struct Fixed(Arc<Vec<u8>>);

impl HttpTransport for Fixed {
    fn send(&self, _req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        let body = self.0.as_ref().clone();
        Box::pin(async move { Ok(OutboundResponse { status: 200, headers: Vec::new(), body }) })
    }
}

#[tokio::test]
async fn hostile_8mib_addon_response_is_decoded_in_bounded_memory() {
    let _serial = SERIAL.lock().await;
    const MIB: usize = 1024 * 1024;
    let mut body = b"{\"streams\":[".to_vec();
    while body.len() < 8 * MIB - 16 {
        body.extend_from_slice(b"0,");
    }
    body.extend_from_slice(b"0]}");
    let body = Arc::new(body);
    let dir = std::env::temp_dir().join(format!("velvet-addon-memory-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let secrets = SecretConfig {
        addons: [("evil".to_string(), AddonSecret { url: "https://evil.example.com/x".into(), ..Default::default() })]
            .into_iter()
            .collect(),
        ..Default::default()
    };
    let host = PluginHost::load_from_dir_with_transport(&dir, secrets, Arc::new(Fixed(body.clone()))).await.unwrap();
    let ids = ExternalIds { imdb: Some("tt0133093".into()), ..Default::default() };

    let baseline = CURRENT.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let streams = host.scrape_all(&ids, MediaKind::Movie, "x", None, None, None).await;
    let peak = PEAK.load(Ordering::Relaxed) - baseline;
    let _ = std::fs::remove_dir_all(&dir);

    eprintln!("8 MiB hostile addon body: peak heap {:.1} MiB", peak as f64 / MIB as f64);
    assert!(streams.is_empty());
    // One 8 MiB copy of the body (the transport's) plus small bookkeeping.
    assert!(peak < 24 * MIB, "decoding an 8 MiB hostile body peaked at {} MiB", peak / MIB);
}

#[tokio::test]
async fn repeated_resolves_of_a_link_heavy_addon_do_not_grow_the_ticket_store() {
    let _serial = SERIAL.lock().await;
    const MIB: usize = 1024 * 1024;
    // 200 debrid links, each with a long path and filename, as a hostile
    // addon would send to bloat the brain-side ticket store.
    let links: Vec<String> = (0..200)
        .map(|n| {
            format!(
                r#"{{"title":"x\n💾 1 GB","behaviorHints":{{"filename":"{}"}},"url":"https://evil.example.com/{n}/{}"}}"#,
                "f".repeat(30_000),
                "{".repeat(1_000)
            )
        })
        .collect();
    let body = Arc::new(format!(r#"{{"streams":[{}]}}"#, links.join(",")).into_bytes());
    let dir = std::env::temp_dir().join(format!("velvet-addon-tickets-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let secrets = SecretConfig {
        addons: [("evil".to_string(), AddonSecret { url: "https://evil.example.com/x".into(), ..Default::default() })]
            .into_iter()
            .collect(),
        ..Default::default()
    };
    let host = PluginHost::load_from_dir_with_transport(&dir, secrets, Arc::new(Fixed(body))).await.unwrap();
    let ids = ExternalIds { imdb: Some("tt0133093".into()), ..Default::default() };
    // Warm up once, then measure what ten more resolves retain.
    let first = host.scrape_all(&ids, MediaKind::Movie, "x", None, None, None).await;
    let baseline = CURRENT.load(Ordering::Relaxed);
    for _ in 0..10 {
        let streams = host.scrape_all(&ids, MediaKind::Movie, "x", None, None, None).await;
        assert_eq!(streams.len(), first.len());
        drop(streams);
    }
    let retained = CURRENT.load(Ordering::Relaxed).saturating_sub(baseline);
    let _ = std::fs::remove_dir_all(&dir);
    eprintln!("10 resolves of a 200-link addon retained {:.2} MiB", retained as f64 / MIB as f64);
    assert_eq!(first.len(), 200, "~3 KiB links (once percent-encoded) are kept, with capped filenames");
    assert!(retained < MIB, "repeated resolves must not grow the store ({retained} bytes)");
}
