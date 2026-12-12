//! Exercise the real adapter opener against a single loopback TCP peer.
//! Retaining the peer after its first write gives the test control over EOF.
use super::*;
use crate::adapters::AdaptersService;
use axum::body::to_bytes;
use futures::StreamExt;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

struct Fixture {
    listener: TcpListener,
    adapters: Arc<AdaptersService>,
    secret: AdapterSecret,
    source: AdapterSource,
    counted: Arc<AtomicU64>,
}

impl Fixture {
    async fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let secret = AdapterSecret {
            kind: AdapterKind::Webdav,
            url: format!("http://{}/root/", listener.local_addr().unwrap()),
            allow_private_network: true,
            ..Default::default()
        };
        let dir = tempfile::tempdir().unwrap();
        let adapters = AdaptersService::new(
            dir.path(),
            "test".into(),
            &[("dav".into(), secret.clone())].into(),
        )
        .unwrap();
        let source = AdapterSource {
            adapter_id: "dav".into(),
            kind: AdapterKind::Webdav,
            variant_uid: "dav.variant".into(),
            item_uid: "item".into(),
            upstream_id: "upstream".into(),
            locator_kind: "path".into(),
            locator_value: "movie.mkv".into(),
            filename: "movie.mkv".into(),
            container: None,
            size_bytes: 12, // Inventory can disagree with the actual representation.
            revision: "1".into(),
            facts_hash: String::new(),
            generation: adapters.active_runtime("dav").unwrap().1,
        };
        Self {
            listener,
            adapters,
            secret,
            source,
            counted: Arc::default(),
        }
    }

    async fn open(
        &self,
        range: ByteRange,
        head: bool,
        nonce: Option<[u8; 16]>,
        ctx: Option<RelayCtx<'_>>,
    ) -> Response {
        let counted = self.counted.clone();
        relay_adapter_media(
            self.adapters.clone(),
            &self.secret,
            &self.source,
            self.source.generation,
            nonce,
            range,
            head,
            ctx,
            move |n| {
                counted.fetch_add(n, Ordering::Relaxed);
            },
        )
        .await
    }

    async fn peer(&self, expected_range: Option<&str>, reply: &str) -> TcpStream {
        let (socket, _) = self.listener.accept().await.unwrap();
        let mut reader = BufReader::new(socket);
        let mut lines = (&mut reader).lines();
        assert_eq!(
            lines.next_line().await.unwrap().unwrap(),
            "GET /root/movie.mkv HTTP/1.1"
        );
        let mut range = None;
        while let Some(line) = lines.next_line().await.unwrap() {
            if line.is_empty() {
                break;
            }
            if let Some((key, value)) = line.split_once(':')
                && key.eq_ignore_ascii_case("range")
            {
                range = Some(value.trim().to_owned());
            }
        }
        assert_eq!(range.as_deref(), expected_range);
        let mut socket = reader.into_inner();
        socket.write_all(reply.as_bytes()).await.unwrap();
        socket
    }

    fn idle(&self) {
        self.adapters.relay_limits.assert_idle();
    }
}

fn check(response: &Response, status: StatusCode, length: Option<&str>, range: Option<&str>) {
    assert_eq!(response.status(), status);
    let h = response.headers();
    assert_eq!(h[header::CACHE_CONTROL], "private, no-store");
    assert_eq!(h[header::REFERRER_POLICY], "no-referrer");
    assert_eq!(h[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(
        h[header::CONTENT_SECURITY_POLICY],
        "sandbox; default-src 'none'"
    );
    assert!(!h.contains_key(header::SET_COOKIE));
    assert!(!h.contains_key(header::CONTENT_DISPOSITION));
    let value = |key| h.get(key).map(|v| v.to_str().unwrap());
    assert_eq!(value(header::CONTENT_LENGTH), length);
    assert_eq!(value(header::CONTENT_RANGE), range);
    assert_eq!(
        value(header::CONTENT_TYPE),
        status.is_success().then_some("video/x-matroska")
    );
    assert_eq!(
        value(header::ACCEPT_RANGES),
        status.is_success().then_some("bytes")
    );
}

const FULL: &str = "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nContent-Type: text/html\r\nSet-Cookie: bad=1\r\nContent-Disposition: attachment\r\n\r\nabcd";
const PART: &str =
    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 1-3/4\r\nContent-Length: 3\r\n\r\nbcd";
const OPEN: &str = "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\na";

#[tokio::test]
async fn get_head_and_ranges_keep_adapter_framing() {
    use ByteRange::*;
    for (range, head, ask, reply, status, length, cr, body) in [
        (Full, false, None, FULL, 200, Some("4"), None, "abcd"),
        (
            From(2),
            true,
            Some("bytes=0-0"),
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/4\r\nContent-Length: 1\r\n\r\na",
            200,
            Some("4"),
            None,
            "",
        ),
        (
            Span(1, 9),
            false,
            Some("bytes=1-9"),
            PART,
            206,
            Some("3"),
            Some("bytes 1-3/4"),
            "bcd",
        ),
        (
            Suffix(3),
            false,
            Some("bytes=-3"),
            PART,
            206,
            Some("3"),
            Some("bytes 1-3/4"),
            "bcd",
        ),
        (
            Full,
            false,
            None,
            PART,
            206,
            Some("3"),
            Some("bytes 1-3/4"),
            "bcd",
        ),
        (
            From(9),
            false,
            Some("bytes=9-"),
            "HTTP/1.1 416 Unsatisfiable\r\nContent-Range: bytes */4\r\n\r\n",
            416,
            None,
            Some("bytes */4"),
            "",
        ),
        (
            From(1),
            false,
            Some("bytes=1-"),
            FULL,
            416,
            None,
            Some("bytes */12"),
            "",
        ),
        (From(2), false, Some("bytes=2-"), PART, 502, None, None, ""),
    ] {
        let f = Fixture::new().await;
        let (response, _peer) = tokio::join!(f.open(range, head, None, None), f.peer(ask, reply));
        check(&response, StatusCode::from_u16(status).unwrap(), length, cr);
        if body.is_empty() {
            f.idle();
        }
        assert_eq!(to_bytes(response.into_body(), 10).await.unwrap(), body);
        assert_eq!(f.counted.load(Ordering::Relaxed), body.len() as u64);
        f.idle();
    }
}

#[tokio::test]
async fn truncated_and_oversized_chunked_ranges_fail_without_forwarding_excess() {
    for (chunk, counted) in [("2\r\nbc", 2), ("4\r\nbcde", 0)] {
        let f = Fixture::new().await;
        let reply = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 1-3/4\r\nTransfer-Encoding: chunked\r\n\r\n{chunk}\r\n0\r\n\r\n"
        );
        let (response, _peer) = tokio::join!(
            f.open(ByteRange::From(1), false, None, None),
            f.peer(Some("bytes=1-"), &reply)
        );
        check(
            &response,
            StatusCode::PARTIAL_CONTENT,
            Some("3"),
            Some("bytes 1-3/4"),
        );
        assert!(to_bytes(response.into_body(), 10).await.is_err());
        assert_eq!(f.counted.load(Ordering::Relaxed), counted);
        f.idle();
    }
}

#[tokio::test]
async fn slow_headers_and_slow_body_have_separate_deadlines() {
    let f = Fixture::new().await;
    let opening = f.open(ByteRange::Full, false, None, None);
    tokio::pin!(opening);
    let _peer = tokio::select! {
        peer = f.peer(None, "") => peer,
        _ = &mut opening => panic!("opened without headers"),
    };
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(10)).await;
    check(&opening.await, StatusCode::GATEWAY_TIMEOUT, None, None);
    f.idle();
    tokio::time::resume();

    let f = Fixture::new().await;
    let (response, _peer) = tokio::join!(
        f.open(ByteRange::Full, false, None, None),
        f.peer(None, OPEN)
    );
    check(&response, StatusCode::OK, Some("4"), None);
    let mut body = response.into_body().into_data_stream();
    assert_eq!(body.next().await.unwrap().unwrap(), "a");
    tokio::time::pause();
    // Time without a downstream poll does not consume the upstream idle budget.
    tokio::time::advance(Duration::from_secs(121)).await;
    let next = body.next();
    tokio::pin!(next);
    assert!(futures::poll!(&mut next).is_pending());
    tokio::time::advance(Duration::from_secs(30)).await;
    assert!(next.await.unwrap().is_err());
    f.idle();
}

#[tokio::test]
async fn client_drop_cancels_upstream_and_returns_the_last_slot() {
    let f = Fixture::new().await;
    let held: Vec<_> = (0..7)
        .map(|_| {
            f.adapters
                .relay_limits
                .try_acquire(RelayKey::Adapter("dav".into()))
                .unwrap()
        })
        .collect();
    let (response, mut peer) = tokio::join!(
        f.open(ByteRange::Full, false, None, None),
        f.peer(None, OPEN)
    );
    check(&response, StatusCode::OK, Some("4"), None);
    let mut body = response.into_body().into_data_stream();
    assert_eq!(body.next().await.unwrap().unwrap(), "a");
    check(
        &f.open(ByteRange::Full, false, None, None).await,
        StatusCode::SERVICE_UNAVAILABLE,
        None,
        None,
    );
    drop(body);
    drop(held);
    f.idle();
    let closed = tokio::time::timeout(HEADER_WAIT, peer.read_u8())
        .await
        .unwrap()
        .unwrap_err();
    assert!(matches!(
        closed.kind(),
        std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
    ));
}

#[tokio::test]
async fn generation_and_ticket_revocation_abort_before_the_next_read() {
    for revoke_ticket in [true, false] {
        let f = Fixture::new().await;
        let id = &f.source.adapter_id;
        let uid = &f.source.variant_uid;
        let path = f.source.media_path(&f.adapters.tickets);
        let query = path.split_once('?').unwrap().1;
        let grant = f
            .adapters
            .tickets
            .verify(
                id,
                uid,
                Some(query),
                TicketScope::Video,
                f.source.generation,
            )
            .unwrap();
        let (response, _peer) = tokio::join!(
            f.open(ByteRange::Full, false, Some(grant.nonce), None),
            f.peer(None, OPEN)
        );
        check(&response, StatusCode::OK, Some("4"), None);
        let mut body = response.into_body().into_data_stream();
        assert_eq!(body.next().await.unwrap().unwrap(), "a");
        if revoke_ticket {
            assert!(
                f.adapters
                    .tickets
                    .revoke(id, uid, query_token(Some(query)).unwrap())
            );
        } else {
            f.adapters.bump_generation(id);
        }
        assert!(body.next().await.unwrap().is_err());
        assert_eq!(f.counted.load(Ordering::Relaxed), 1);
        f.idle();
    }
}

#[tokio::test]
async fn watch_cancellation_releases_pending_opens_and_active_transfers() {
    for during_open in [true, false] {
        let f = Fixture::new().await;
        let (stop, shutdown) = watch::channel(false);
        let (cancel, session_cancel) = watch::channel(false);
        let ctx = RelayCtx {
            client: &f.adapters.http.private,
            allow_private: true,
            shutdown,
            session_cancel,
            lease_hold: None,
            source_stop: None,
            supervised_reader: false,
        };
        let opening = f.open(ByteRange::Full, false, None, Some(ctx));
        if during_open {
            tokio::pin!(opening);
            let _peer = tokio::select! {
                peer = f.peer(None, "") => peer,
                _ = &mut opening => panic!("opened without headers"),
            };
            stop.send(true).unwrap();
            check(&opening.await, StatusCode::SERVICE_UNAVAILABLE, None, None);
        } else {
            let (response, _peer) = tokio::join!(opening, f.peer(None, OPEN));
            check(&response, StatusCode::OK, Some("4"), None);
            let mut body = response.into_body().into_data_stream();
            assert_eq!(body.next().await.unwrap().unwrap(), "a");
            cancel.send(true).unwrap();
            assert!(body.next().await.is_none());
        }
        f.idle();
    }
}
