//! v2 dispatches never ride an environment proxy, in its own test binary
//! because it sets process-wide proxy variables before any client exists.
//!
//! A v2 request carries host-injected credentials and must connect where the
//! public-only resolver decides; a proxy would both see the credential and
//! bypass the resolver.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use velvet_plugins::{HttpTransport, OutboundRequest, ReqwestTransport};

const PROXY_VARS: [&str; 6] = [
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
];

#[test]
fn v2_dispatches_bypass_environment_proxies() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    // SAFETY: the only test in this binary; no other thread exists yet and
    // the runtime below is built after the variables are set.
    unsafe {
        for var in PROXY_VARS {
            std::env::set_var(var, &proxy);
        }
        std::env::remove_var("NO_PROXY");
        std::env::remove_var("no_proxy");
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async move {
        listener.set_nonblocking(true).unwrap();
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let seen = hits.clone();
        let server = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                seen.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 4096];
                let _ = socket.read(&mut buf).await;
                let _ = socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}",
                    )
                    .await;
            }
        });
        let request = || OutboundRequest {
            method: "GET".into(),
            url: url::Url::parse("http://velvet-proxy-probe.invalid/v1/user").unwrap(),
            headers: vec![("authorization".into(), "Bearer rd-SECRET-55aa77ee".into())],
            body: None,
            timeout: Duration::from_secs(5),
        };

        // Control: the variables are live, so a default client goes through the proxy.
        let control = reqwest::Client::new()
            .get(request().url)
            .send()
            .await
            .unwrap();
        assert_eq!(control.status(), 200);
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "the environment proxy must be live for this test to mean anything"
        );

        // Both v2 (`send_no_redirect`) and v1 (`send`) resolve names themselves
        // and never ride an environment proxy.
        let transport = ReqwestTransport::new().unwrap();
        let err = transport.send_no_redirect(request()).await.unwrap_err();
        assert!(!err.contains("SECRET"), "{err}");
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "a v2 dispatch reached the environment proxy: {err}"
        );
        let err_v1 = transport.send(request()).await.unwrap_err();
        assert!(!err_v1.contains("SECRET"), "{err_v1}");
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "a v1 dispatch reached the environment proxy: {err_v1}"
        );
        server.abort();
    });
}
