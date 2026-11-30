//! Custom addon log hygiene, in its own test binary: capturing `tracing`
//! output with a scoped subscriber is only reliable when no other test in
//! the process races the callsite interest cache.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::json;
use velvet_plugins::{AddonSecret, HttpTransport, OutboundRequest, OutboundResponse, PluginHost, SecretConfig};
use velvet_proto::{ExternalIds, MediaKind, ProviderStatus};

const ADDON_SECRET: &str = "eyJkZWJyaWRBcGlLZXkiOiJTRUNSRVQtUkQta2V5LTk5In0";

type Handler = dyn Fn(&OutboundRequest) -> (u64, u16, Vec<u8>) + Send + Sync;

#[derive(Clone)]
struct MockTransport {
    handler: Arc<Handler>,
    log: Arc<Mutex<Vec<OutboundRequest>>>,
}

impl MockTransport {
    fn new(handler: impl Fn(&OutboundRequest) -> (u64, u16, Vec<u8>) + Send + Sync + 'static) -> Self {
        Self { handler: Arc::new(handler), log: Arc::default() }
    }
    fn requests(&self) -> Vec<OutboundRequest> {
        self.log.lock().unwrap().clone()
    }
}

impl HttpTransport for MockTransport {
    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        self.log.lock().unwrap().push(req.clone());
        let (delay, status, body) = (self.handler)(&req);
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(delay)).await;
            Ok(OutboundResponse { status, headers: Vec::new(), body })
        })
    }
}

fn addon(url: &str) -> AddonSecret {
    AddonSecret { url: url.into(), ..Default::default() }
}

fn assert_no_addon_secret(label: &str, text: &str) {
    assert!(!text.contains(ADDON_SECRET), "{label} leaked the addon URL secret: {text}");
}

/// Collects everything written by `tracing` while installed.
#[derive(Clone, Default)]
struct LogSink(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn addon_failures_and_config_problems_never_log_urls() {
    let sink = LogSink::default();
    let writer = sink.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let dir = std::env::temp_dir().join(format!("velvet-addon-logs-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mock = MockTransport::new(|req| match req.url.host_str() {
        Some("down.example.com") => (0, 500, format!("{{\"error\":\"bad key {ADDON_SECRET}\"}}").into_bytes()),
        Some("junk.example.com") => (0, 200, format!("not json {ADDON_SECRET}").into_bytes()),
        Some("slow.example.com") => (3_000, 200, json!({"streams": []}).to_string().into_bytes()),
        _ => (0, 404, b"{}".to_vec()),
    });
    let secrets = SecretConfig {
        addons: [
                ("down", addon(&format!("https://down.example.com/{ADDON_SECRET}"))),
                ("junk", addon(&format!("https://junk.example.com/{ADDON_SECRET}"))),
                ("slow", AddonSecret { timeout_ms: Some(500), ..addon(&format!("https://slow.example.com/{ADDON_SECRET}")) }),
                // Config problems: plain http without opt-in, loopback, a query, an IP literal.
                ("plain", addon(&format!("http://plain.example.com/{ADDON_SECRET}"))),
                ("loop", addon(&format!("https://127.0.0.1/{ADDON_SECRET}"))),
                ("query", addon(&format!("https://q.example.com/x?key={ADDON_SECRET}"))),
                ("lan", addon(&format!("https://192.168.1.4:8443/{ADDON_SECRET}"))),
        ]
        .into_iter()
        .map(|(id, a)| (id.to_string(), a))
        .collect(),
        ..Default::default()
    };
    let host = PluginHost::load_from_dir_with_transport(&dir, secrets, Arc::new(mock.clone())).await.unwrap();
    let ids = ExternalIds { imdb: Some("tt0133093".into()), ..Default::default() };
    let streams = host.scrape_all(&ids, MediaKind::Movie, "x", None, None, None).await;
    assert!(streams.is_empty());
    let probed = host.probe_addons().await;
    let hosts: Vec<String> = mock.requests().iter().map(|r| r.url.host_str().unwrap().to_string()).collect();
    assert!(hosts.iter().all(|h| ["down.example.com", "junk.example.com", "slow.example.com"].contains(&h.as_str())), "{hosts:?}");
    drop(_guard);

    let logs = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
    assert!(logs.contains("custom addon skipped") && logs.contains("scraper failed"), "{logs}");
    assert!(logs.contains("down: HTTP 500") && logs.contains("timed out after 500 ms"), "{logs}");
    assert_no_addon_secret("logs", &logs);
    assert_no_addon_secret("probe listing", &serde_json::to_string(&probed).unwrap());
    let _ = std::fs::remove_dir_all(&dir);
    let status = |id: &str| probed.iter().find(|a| a.id == id).unwrap().status;
    assert_eq!(status("down"), ProviderStatus::Unreachable);
    assert_eq!(status("junk"), ProviderStatus::Invalid);
    assert_eq!(status("plain"), ProviderStatus::Invalid);
    assert_eq!(status("loop"), ProviderStatus::Invalid);
}

