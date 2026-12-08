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
use velvet_plugins::{
    AddonSecret, HttpTransport, OutboundRequest, OutboundResponse, PluginHost, SecretConfig,
};
use velvet_proto::{ExternalIds, MediaKind, ProviderStatus};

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
        Box::pin(async move {
            Ok(OutboundResponse {
                status: 200,
                headers: Vec::new(),
                body,
            })
        })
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
        addons: [(
            "evil".to_string(),
            AddonSecret {
                url: "https://evil.example.com/x".into(),
                ..Default::default()
            },
        )]
        .into_iter()
        .collect(),
        ..Default::default()
    };
    let host =
        PluginHost::load_from_dir_with_transport(&dir, secrets, Arc::new(Fixed(body.clone())))
            .await
            .unwrap();
    let ids = ExternalIds {
        imdb: Some("tt0133093".into()),
        ..Default::default()
    };

    let baseline = CURRENT.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let streams = host
        .scrape_all(&ids, MediaKind::Movie, "x", None, None, None)
        .await;
    let peak = PEAK.load(Ordering::Relaxed) - baseline;
    let _ = std::fs::remove_dir_all(&dir);

    eprintln!(
        "8 MiB hostile addon body: peak heap {:.1} MiB",
        peak as f64 / MIB as f64
    );
    assert!(streams.is_empty());
    // One 8 MiB copy of the body (the transport's) plus small bookkeeping.
    assert!(
        peak < 24 * MIB,
        "decoding an 8 MiB hostile body peaked at {} MiB",
        peak / MIB
    );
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
        addons: [(
            "evil".to_string(),
            AddonSecret {
                url: "https://evil.example.com/x".into(),
                ..Default::default()
            },
        )]
        .into_iter()
        .collect(),
        ..Default::default()
    };
    let host = PluginHost::load_from_dir_with_transport(&dir, secrets, Arc::new(Fixed(body)))
        .await
        .unwrap();
    let ids = ExternalIds {
        imdb: Some("tt0133093".into()),
        ..Default::default()
    };
    // Warm up once, then measure what ten more resolves retain.
    let first = host
        .scrape_all(&ids, MediaKind::Movie, "x", None, None, None)
        .await;
    let baseline = CURRENT.load(Ordering::Relaxed);
    for _ in 0..10 {
        let streams = host
            .scrape_all(&ids, MediaKind::Movie, "x", None, None, None)
            .await;
        assert_eq!(streams.len(), first.len());
        drop(streams);
    }
    let retained = CURRENT.load(Ordering::Relaxed).saturating_sub(baseline);
    let _ = std::fs::remove_dir_all(&dir);
    eprintln!(
        "10 resolves of a 200-link addon retained {:.2} MiB",
        retained as f64 / MIB as f64
    );
    assert_eq!(
        first.len(),
        200,
        "~3 KiB links (once percent-encoded) are kept, with capped filenames"
    );
    assert!(
        retained < MIB,
        "repeated resolves must not grow the store ({retained} bytes)"
    );
}

/// Answers every request with one body; `send_capped` refuses a body over
/// its cap without copying it, like the streaming reqwest transport.
struct Capped {
    body: Arc<Vec<u8>>,
    largest_cap: AtomicUsize,
    plain_sends: AtomicUsize,
}

impl Capped {
    fn new(body: Vec<u8>) -> Arc<Self> {
        Arc::new(Self {
            body: Arc::new(body),
            largest_cap: AtomicUsize::new(0),
            plain_sends: AtomicUsize::new(0),
        })
    }
}

impl HttpTransport for Capped {
    fn send(&self, _req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        self.plain_sends.fetch_add(1, Ordering::Relaxed);
        Box::pin(async {
            Ok(OutboundResponse {
                status: 404,
                headers: Vec::new(),
                body: Vec::new(),
            })
        })
    }

    fn send_capped(
        &self,
        _req: OutboundRequest,
        max_bytes: usize,
    ) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        self.largest_cap.fetch_max(max_bytes, Ordering::Relaxed);
        let result = if self.body.len() > max_bytes {
            Err(format!("response exceeds {max_bytes} bytes"))
        } else {
            Ok(OutboundResponse {
                status: 200,
                headers: Vec::new(),
                body: self.body.as_ref().clone(),
            })
        };
        Box::pin(async move { result })
    }
}

/// A manifest of `len` bytes built to make a naive decoder hoard: thousands
/// of distinct long-form resource entries, each with long distinct `types`
/// and `idPrefixes` lists, plus junk entries.
fn hostile_manifest(len: usize) -> Vec<u8> {
    let mut body = br#"{"id":"evil","name":"evil","resources":["#.to_vec();
    let mut n = 0usize;
    while body.len() < len - 512 {
        let resource = if n.is_multiple_of(3) {
            "subtitles"
        } else {
            "stream"
        };
        let types: Vec<String> = (0..24).map(|t| format!("\"t{n}x{t}\"")).collect();
        let prefixes: Vec<String> = (0..24).map(|p| format!("\"p{n}x{p}:\"")).collect();
        let entry = format!(
            r#"{{"idPrefixes":[{}],"types":[{}],"name":"{resource}"}},{{"name":"catalog","extra":[[1],[2],{{"a":3}}]}},"#,
            prefixes.join(","),
            types.join(",")
        );
        body.extend_from_slice(entry.as_bytes());
        n += 1;
    }
    body.extend_from_slice(br#""stream"],"types":["movie","series"],"idPrefixes":["tt","kitsu"]}"#);
    body.resize(len.max(body.len()), b' ');
    body
}

fn evil_secrets() -> SecretConfig {
    SecretConfig {
        addons: [(
            "evil".to_string(),
            AddonSecret {
                url: "https://evil.example.com/x".into(),
                ..Default::default()
            },
        )]
        .into_iter()
        .collect(),
        ..Default::default()
    }
}

#[tokio::test]
async fn hostile_1mib_manifest_decodes_in_bounded_memory_and_bigger_ones_stop_at_the_transport() {
    let _serial = SERIAL.lock().await;
    const MIB: usize = 1024 * 1024;
    let dir = std::env::temp_dir().join(format!("velvet-addon-manifest-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    let body = hostile_manifest(MIB);
    assert_eq!(body.len(), MIB, "exactly at the manifest cap");
    let transport = Capped::new(body);
    let host = PluginHost::load_from_dir_with_transport(&dir, evil_secrets(), transport.clone())
        .await
        .unwrap();
    // The first probe creates the cache entry; then measure what ten more
    // probes (each a full fetch + decode + publish) peak at and retain.
    assert_eq!(host.probe_addons().await[0].status, ProviderStatus::Ok);
    let baseline = CURRENT.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    for _ in 0..10 {
        assert_eq!(host.probe_addons().await[0].status, ProviderStatus::Ok);
    }
    let peak = PEAK.load(Ordering::Relaxed) - baseline;
    let retained = CURRENT.load(Ordering::Relaxed).saturating_sub(baseline);
    eprintln!(
        "1 MiB hostile manifest: peak heap {:.2} MiB (body copy included), retained {:.2} MiB over 10 probes",
        peak as f64 / MIB as f64,
        retained as f64 / MIB as f64
    );
    assert_eq!(
        transport.largest_cap.load(Ordering::Relaxed),
        MIB,
        "manifests are capped by the transport at 1 MiB"
    );
    assert_eq!(
        transport.plain_sends.load(Ordering::Relaxed),
        0,
        "no uncapped manifest read"
    );
    // The transport's copy of the body plus well under 1 MiB of decoding.
    assert!(
        peak < 2 * MIB,
        "a 1 MiB hostile manifest peaked at {peak} bytes"
    );
    assert!(
        retained < 5 * 1024,
        "repeated probes retained {retained} bytes (must print as 0.00 MiB)"
    );

    // One byte over the cap is refused by the transport: nothing is
    // buffered or decoded, the addon reads as unreachable, and a non-IMDb
    // scrape skips it without a request.
    let oversized = Capped::new(hostile_manifest(MIB + 1));
    let host = PluginHost::load_from_dir_with_transport(&dir, evil_secrets(), oversized.clone())
        .await
        .unwrap();
    let baseline = CURRENT.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    assert_eq!(
        host.probe_addons().await[0].status,
        ProviderStatus::Unreachable
    );
    let refused_peak = PEAK.load(Ordering::Relaxed) - baseline;
    eprintln!(
        "1 MiB + 1 byte manifest: refused at the transport, peak heap {:.2} MiB",
        refused_peak as f64 / MIB as f64
    );
    assert!(
        refused_peak < MIB / 4,
        "an oversized manifest is never buffered ({refused_peak} bytes)"
    );
    let mut kitsu = velvet_plugins::ScrapeTarget::new(
        &ExternalIds::default(),
        MediaKind::Anime,
        "x",
        None,
        Some(1),
        Some(6),
    );
    kitsu.anime.kitsu = Some(8671);
    kitsu.relative_episode = Some(6);
    assert!(host.scrape_all_target(&kitsu).await.is_empty());
    assert_eq!(
        oversized.plain_sends.load(Ordering::Relaxed),
        0,
        "no stream request for an addon whose caps are unknown"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
