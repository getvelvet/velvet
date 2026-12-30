use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};

// ---------------------------------------------------------------------------
// A remux with a subtitle-indexed Cues element, served by a Range CDN
// ---------------------------------------------------------------------------

fn id_bytes(id: u32) -> Vec<u8> {
    let bytes = id.to_be_bytes();
    let skip = bytes.iter().position(|&b| b != 0).unwrap_or(3);
    bytes[skip..].to_vec()
}

fn el(id: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = id_bytes(id);
    let mut size = (payload.len() as u64).to_be_bytes();
    size[0] = 0x01;
    out.extend_from_slice(&size);
    out.extend_from_slice(payload);
    out
}

fn uint_el(id: u32, v: u64) -> Vec<u8> {
    el(id, &v.to_be_bytes())
}

fn str_el(id: u32, s: &str) -> Vec<u8> {
    el(id, s.as_bytes())
}

fn track(number: u64, kind: u64, codec: &str, lang: &str) -> Vec<u8> {
    el(
        0xAE,
        &[
            uint_el(0xD7, number),
            uint_el(0x83, kind),
            str_el(0x86, codec),
            str_el(0x22_B59C, lang),
        ]
        .concat(),
    )
}

fn seek(target: u32, position: u64) -> Vec<u8> {
    el(
        0x4DBB,
        &[el(0x53AB, &id_bytes(target)), uint_el(0x53AC, position)].concat(),
    )
}

/// SeekHead · Info · Tracks · Cluster · Cues, with the English SRT track (3) indexed at
/// `starts` and a video keyframe every 2 s.
fn remux_with_cues(starts: &[i64], cues_padding: usize) -> Vec<u8> {
    let info = el(0x1549_A966, &uint_el(0x2A_D7B1, 1_000_000));
    let tracks = el(
        0x1654_AE6B,
        &[
            track(1, 1, "V_MPEGH/ISO/HEVC", "und"),
            track(2, 2, "A_EAC3", "eng"),
            track(3, 17, "S_TEXT/UTF8", "eng"),
        ]
        .concat(),
    );
    let cluster = el(0x1F43_B675, &vec![0u8; 256 * 1024]);
    let mut points: Vec<(i64, u64)> = starts.iter().map(|&t| (t, 3)).collect();
    let last = starts.iter().copied().max().unwrap_or(0);
    points.extend((0..=last / 2_000).map(|i| (i * 2_000, 1)));
    points.sort();
    let mut cues_body: Vec<u8> = points
        .iter()
        .flat_map(|&(t, track)| {
            let mut pos = uint_el(0xF7, track);
            pos.extend(uint_el(0xF1, 4_096));
            if track == 3 {
                pos.extend(uint_el(0xB2, 1_800));
            }
            el(0xBB, &[uint_el(0xB3, t as u64), el(0xB7, &pos)].concat())
        })
        .collect();
    if cues_padding > 0 {
        cues_body.extend(el(0xEC, &vec![0u8; cues_padding]));
    }
    let cues = el(0x1C53_BB6B, &cues_body);
    let seek_len = el(
        0x114D_9B74,
        &[
            seek(0x1549_A966, 0),
            seek(0x1654_AE6B, 0),
            seek(0x1C53_BB6B, 0),
        ]
        .concat(),
    )
    .len() as u64;
    let info_at = seek_len;
    let tracks_at = info_at + info.len() as u64;
    let cues_at = tracks_at + tracks.len() as u64 + cluster.len() as u64;
    let seekhead = el(
        0x114D_9B74,
        &[
            seek(0x1549_A966, info_at),
            seek(0x1654_AE6B, tracks_at),
            seek(0x1C53_BB6B, cues_at),
        ]
        .concat(),
    );
    let segment = [seekhead, info, tracks, cluster, cues].concat();
    [
        el(0x1A45_DFA3, &str_el(0x4282, "matroska")),
        el(0x1853_8067, &segment),
    ]
    .concat()
}

#[derive(Clone)]
struct Cdn {
    bytes: Arc<Vec<u8>>,
    stall: bool,
    requests: Arc<Mutex<Vec<(u64, u64)>>>,
    hits: Arc<AtomicUsize>,
    #[cfg(target_os = "linux")]
    received: Arc<tokio::sync::Notify>,
}

async fn serve_range(State(cdn): State<Cdn>, headers: HeaderMap) -> Response {
    cdn.hits.fetch_add(1, Ordering::SeqCst);
    #[cfg(target_os = "linux")]
    cdn.received.notify_one();
    if cdn.stall {
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
    let total = cdn.bytes.len() as u64;
    let (a, b) = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("bytes="))
        .and_then(|v| v.split_once('-'))
        .and_then(|(a, b)| Some((a.parse::<u64>().ok()?, b.parse::<u64>().ok()?)))
        .unwrap_or((0, total - 1));
    let b = b.min(total - 1);
    cdn.requests.lock().unwrap().push((a, b));
    (
        StatusCode::PARTIAL_CONTENT,
        [
            (header::CONTENT_RANGE, format!("bytes {a}-{b}/{total}")),
            (header::ETAG, "\"v1\"".to_string()),
        ],
        cdn.bytes[a as usize..=b as usize].to_vec(),
    )
        .into_response()
}

async fn cdn(bytes: Vec<u8>, stall: bool) -> (String, Cdn) {
    let cdn = Cdn {
        bytes: Arc::new(bytes),
        stall,
        requests: Arc::new(Mutex::new(Vec::new())),
        hits: Arc::new(AtomicUsize::new(0)),
        #[cfg(target_os = "linux")]
        received: Default::default(),
    };
    let app = axum::Router::new()
        .route("/file.mkv", axum::routing::get(serve_range))
        .with_state(cdn.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}/file.mkv"), cdn)
}

/// Dialogue-like starts: gaps of 0.9–6.5 s from a fixed LCG.
fn dialogue(seed: u64, n: usize) -> Vec<i64> {
    let mut state = seed;
    let mut t = 30_000i64;
    (0..n)
        .map(|_| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            t += 900 + ((state >> 33) % 5_600) as i64;
            t
        })
        .collect()
}

fn srt(starts: &[i64]) -> String {
    let clock = |ms: i64| {
        format!(
            "{:02}:{:02}:{:02},{:03}",
            ms / 3_600_000,
            ms / 60_000 % 60,
            ms / 1000 % 60,
            ms % 1000
        )
    };
    starts
        .iter()
        .enumerate()
        .map(|(i, &s)| {
            format!(
                "{}\r\n{} --> {}\r\nLine {}\r\n\r\n",
                i + 1,
                clock(s),
                clock(s + 1_700),
                i + 1
            )
        })
        .collect()
}

const FILE: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef.srt";
const HASH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
/// The TV that played the file (and so may hold leases against it).
const PEER: Peer = Some(IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 1, 20)));
/// Another TV on the same network.
const OTHER_TV: Peer = Some(IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 1, 31)));

fn english() -> LeasedSubtitle {
    LeasedSubtitle {
        file: FILE.to_string(),
        language: "en".to_string(),
        hearing_impaired: false,
    }
}

// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_late_subtitle_is_served_on_the_files_own_clock() {
    let reference = dialogue(5, 500);
    let file = remux_with_cues(&reference, 0);
    let cues_at = file
        .windows(4)
        .rposition(|w| w == [0x1C, 0x53, 0xBB, 0x6B])
        .unwrap() as u64;
    let file_len = file.len() as u64;
    let (url, cdn) = cdn(file, false).await;
    let service = SubSyncService::new();
    let prober = Prober::for_local_testing();
    service.remember_stream(HASH, 0, PEER, &url, &[]);
    let id = service.issue(HASH, 0, PEER, english()).unwrap();
    assert_eq!(service.status(&id, PEER).unwrap().state, "pending");
    assert!(service.covers(&id, FILE, PEER));
    assert!(!service.covers(&id, "ffff.srt", PEER));

    // Published 1.8 s late.
    let late: Vec<i64> = reference.iter().map(|t| t + 1_800).collect();
    let served = service
        .serve(
            &prober,
            &id,
            FILE,
            PEER,
            "application/x-subrip",
            srt(&late).into_bytes(),
        )
        .await;
    assert_eq!(served.status.state, "timed", "{:?}", served.status);
    assert_eq!(served.status.offset_ms, Some(-1_800));
    assert_eq!(served.status.from_fps_milli, None);
    let text = String::from_utf8(served.body).unwrap();
    let spans = timing::cue_spans(&text, SubFormat::Srt);
    for (got, want) in spans.iter().zip(&reference) {
        assert!((got.0 - want).abs() <= 40, "{} vs {want}", got.0);
    }
    assert!(text.contains("\r\nLine 1\r\n"), "cue text and CRLF survive");

    // Only the head window and the Cues element (its header, then exactly the rest) were
    // read: never a Cluster, never a byte past the element.
    let requests = cdn.requests.lock().unwrap().clone();
    assert_eq!(
        requests,
        [
            (0, 65_535),
            (cues_at, cues_at + 11),
            (cues_at + 12, file_len - 1)
        ]
    );

    // Frozen: a second fetch reports and serves the same, without touching the file.
    let again = service
        .serve(
            &prober,
            &id,
            FILE,
            PEER,
            "application/x-subrip",
            srt(&late).into_bytes(),
        )
        .await;
    assert_eq!(again.status, served.status);
    assert_eq!(service.status(&id, PEER).unwrap(), served.status);
    assert_eq!(cdn.hits.load(Ordering::SeqCst), 3);

    // Different bytes behind the same lease (the provider replaced the file) are never
    // shifted by the model frozen for the old ones.
    let replaced = srt(&dialogue(41, 480)).into_bytes();
    let changed = service
        .serve(
            &prober,
            &id,
            FILE,
            PEER,
            "application/x-subrip",
            replaced.clone(),
        )
        .await;
    assert_eq!(changed.body, replaced);
    assert_eq!(
        changed.status,
        SyncStatus::unavailable("subtitle changed since it was timed")
    );
    // ...and polling says so too, instead of the stale `timed`.
    assert_eq!(
        service.status(&id, PEER).unwrap(),
        SyncStatus::unavailable("subtitle changed since it was timed")
    );

    // Another lease for the same file reuses the index (and the decision).
    let second = service.issue(HASH, 0, PEER, english()).unwrap();
    let early: Vec<i64> = reference.iter().map(|t| (t - 2_400).max(0)).collect();
    let served = service
        .serve(
            &prober,
            &second,
            FILE,
            PEER,
            "application/x-subrip",
            srt(&early).into_bytes(),
        )
        .await;
    assert_eq!(served.status.offset_ms, Some(2_400));
    assert_eq!(
        cdn.hits.load(Ordering::SeqCst),
        3,
        "the index is read once per file"
    );
}

#[tokio::test]
async fn a_pal_subtitle_is_rate_converted() {
    let reference = dialogue(9, 700);
    let (url, _cdn) = cdn(remux_with_cues(&reference, 0), false).await;
    let service = SubSyncService::new();
    service.remember_stream(HASH, 7, PEER, &url, &[]);
    let id = service.issue(HASH, 7, PEER, english()).unwrap();
    let ratio = 25_000.0 / 23_976.0;
    let pal: Vec<i64> = reference
        .iter()
        .map(|&t| (t as f64 / ratio).round() as i64)
        .collect();
    let served = service
        .serve(
            &Prober::for_local_testing(),
            &id,
            FILE,
            PEER,
            "application/x-subrip",
            srt(&pal).into_bytes(),
        )
        .await;
    assert_eq!(served.status.state, "timed", "{:?}", served.status);
    assert_eq!(served.status.from_fps_milli, Some(25_000));
}

#[tokio::test]
async fn synced_and_unrelated_subtitles_are_served_untouched() {
    let reference = dialogue(13, 400);
    let (url, _cdn) = cdn(remux_with_cues(&reference, 0), false).await;
    let service = SubSyncService::new();
    let prober = Prober::for_local_testing();
    service.remember_stream(HASH, 0, PEER, &url, &[]);

    let body = srt(&reference).into_bytes();
    let id = service.issue(HASH, 0, PEER, english()).unwrap();
    let served = service
        .serve(
            &prober,
            &id,
            FILE,
            PEER,
            "application/x-subrip",
            body.clone(),
        )
        .await;
    assert_eq!(served.status.state, "unchanged");
    assert_eq!(served.body, body, "an in-sync subtitle is byte-identical");

    let other = srt(&dialogue(777, 380)).into_bytes();
    let id = service.issue(HASH, 0, PEER, english()).unwrap();
    let served = service
        .serve(
            &prober,
            &id,
            FILE,
            PEER,
            "application/x-subrip",
            other.clone(),
        )
        .await;
    assert_eq!(served.status.state, "unavailable");
    assert_eq!(served.body, other);
}

#[tokio::test]
async fn an_unanswering_file_degrades_within_the_deadline() {
    let reference = dialogue(17, 300);
    let (url, cdn) = cdn(remux_with_cues(&reference, 0), true).await;
    let service = SubSyncService::with_budget(Duration::from_millis(300));
    service.remember_stream(HASH, 0, PEER, &url, &[]);
    let id = service.issue(HASH, 0, PEER, english()).unwrap();
    let late: Vec<i64> = reference.iter().map(|t| t + 1_800).collect();
    let body = srt(&late).into_bytes();
    let started = std::time::Instant::now();
    let served = service
        .serve(
            &Prober::for_local_testing(),
            &id,
            FILE,
            PEER,
            "application/x-subrip",
            body.clone(),
        )
        .await;
    assert!(
        started.elapsed() < Duration::from_millis(1_500),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(
        served.status,
        SyncStatus::unavailable("file did not answer in time")
    );
    assert_eq!(served.body, body);

    // A timeout says nothing about the file: it is not remembered, and the next lease tries
    // again instead of waiting out the failure retry.
    assert!(service.state.lock().unwrap().indexes.map.is_empty());
    let hits = cdn.hits.load(Ordering::SeqCst);
    let retry = service.issue(HASH, 0, PEER, english()).unwrap();
    let again = service
        .serve(
            &Prober::for_local_testing(),
            &retry,
            FILE,
            PEER,
            "application/x-subrip",
            body.clone(),
        )
        .await;
    assert_eq!(
        again.status,
        SyncStatus::unavailable("file did not answer in time")
    );
    assert!(
        cdn.hits.load(Ordering::SeqCst) > hits,
        "the second lease re-read the file"
    );
}

#[tokio::test]
async fn a_cancelled_read_never_holds_an_index_slot() {
    let reference = dialogue(31, 300);
    let (url, cdn) = cdn(remux_with_cues(&reference, 0), true).await;
    let service = Arc::new(SubSyncService::new());
    let body = srt(&reference.iter().map(|t| t + 1_800).collect::<Vec<_>>()).into_bytes();
    // More abandoned reads than the cache holds, each on its own file.
    for key in 0..(INDEX_CAPACITY as i64 + 4) {
        service.remember_stream(HASH, key, PEER, &url, &[]);
        let id = service.issue(HASH, key, PEER, english()).unwrap();
        let hits = cdn.hits.load(Ordering::SeqCst);
        let task = {
            let (service, body) = (service.clone(), body.clone());
            tokio::spawn(async move {
                service
                    .serve(
                        &Prober::for_local_testing(),
                        &id,
                        FILE,
                        PEER,
                        "application/x-subrip",
                        body,
                    )
                    .await
            })
        };
        for _ in 0..200 {
            if cdn.hits.load(Ordering::SeqCst) > hits {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            service.state.lock().unwrap().indexes.map.len(),
            1,
            "in flight, pinned"
        );
        // The viewer's fetch goes away mid-read (Media3 cancelled, the TV moved on).
        task.abort();
        assert!(task.await.err().is_some_and(|e| e.is_cancelled()));
        let state = service.state.lock().unwrap();
        assert!(
            state.indexes.map.is_empty(),
            "an abandoned read is removed at once"
        );
        assert!(state.indexes.order.is_empty());
    }
}

#[tokio::test]
async fn a_source_switch_never_reuses_the_old_files_clock() {
    // Two encodes of one episode filed under the same key: the second has a 3 s longer cold
    // open, so every line lands 3 s later on its clock.
    let reference = dialogue(5, 500);
    let (url_a, cdn_a) = cdn(remux_with_cues(&reference, 0), false).await;
    let later: Vec<i64> = reference.iter().map(|t| t + 3_000).collect();
    let (url_b, cdn_b) = cdn(remux_with_cues(&later, 0), false).await;
    let service = SubSyncService::new();
    let prober = Prober::for_local_testing();
    let body = srt(&reference.iter().map(|t| t + 1_800).collect::<Vec<_>>()).into_bytes();

    service.remember_stream(HASH, 0, PEER, &url_a, &[]);
    let first = service.issue(HASH, 0, PEER, english()).unwrap();
    let on_a = service
        .serve(
            &prober,
            &first,
            FILE,
            PEER,
            "application/x-subrip",
            body.clone(),
        )
        .await;
    assert_eq!(on_a.status.offset_ms, Some(-1_800), "{:?}", on_a.status);

    // The viewer switches source: same episode, same key, another file.
    service.remember_stream(HASH, 0, PEER, &url_b, &[]);
    let second = service.issue(HASH, 0, PEER, english()).unwrap();
    let on_b = service
        .serve(&prober, &second, FILE, PEER, "application/x-subrip", body)
        .await;
    assert_eq!(on_b.status.offset_ms, Some(1_200), "{:?}", on_b.status);
    assert_eq!(
        cdn_b.hits.load(Ordering::SeqCst),
        3,
        "the new file's own Cues were read"
    );
    assert_eq!(
        cdn_a.hits.load(Ordering::SeqCst),
        3,
        "the old file was not touched again"
    );
}

#[tokio::test(start_paused = true)]
async fn the_freshest_play_picks_the_stream_key() {
    let service = SubSyncService::new();
    let episode = (HASH.to_string(), 1_001);
    let explicit = (HASH.to_string(), 4);
    // An earlier play filed under the episode key, then the current one under its index.
    service.remember_stream(HASH, episode.1, PEER, "http://127.0.0.1:9/old.mkv", &[]);
    tokio::time::advance(Duration::from_secs(60)).await;
    service.remember_stream(HASH, explicit.1, PEER, "http://127.0.0.1:9/new.mkv", &[]);
    let keys = vec![episode.clone(), explicit.clone()];
    assert_eq!(
        service.freshest_stream_key(keys.clone(), PEER),
        Some(explicit.clone())
    );
    // And the other way round: the episode-key play is the newer one.
    tokio::time::advance(Duration::from_secs(60)).await;
    service.remember_stream(HASH, episode.1, PEER, "http://127.0.0.1:9/newer.mkv", &[]);
    assert_eq!(
        service.freshest_stream_key(keys.clone(), PEER),
        Some(episode)
    );
    assert_eq!(service.freshest_stream_key(keys, OTHER_TV), None);
}

#[tokio::test]
async fn an_oversized_index_is_never_downloaded() {
    let reference = dialogue(19, 300);
    // Padding pushes the Cues element past the 4 MiB cap.
    let file = remux_with_cues(&reference, 4 * 1024 * 1024);
    let size = file.len() as u64;
    let (url, cdn) = cdn(file, false).await;
    let service = SubSyncService::new();
    service.remember_stream(HASH, 0, PEER, &url, &[]);
    let id = service.issue(HASH, 0, PEER, english()).unwrap();
    let late: Vec<i64> = reference.iter().map(|t| t + 1_800).collect();
    let served = service
        .serve(
            &Prober::for_local_testing(),
            &id,
            FILE,
            PEER,
            "application/x-subrip",
            srt(&late).into_bytes(),
        )
        .await;
    assert_eq!(
        served.status,
        SyncStatus::unavailable("file index too large")
    );
    let requests = cdn.requests.lock().unwrap().clone();
    let fetched: u64 = requests.iter().map(|(a, b)| b - a + 1).sum();
    assert!(
        fetched < 256 * 1024,
        "fetched {fetched} of {size}: {requests:?}"
    );
}

#[tokio::test]
async fn leases_need_a_remembered_lan_stream_and_expire() {
    let service = SubSyncService::new();
    assert_eq!(
        service.issue(HASH, 0, PEER, english()),
        None,
        "no LAN play, no lease"
    );
    assert_eq!(service.status("not-a-lease", PEER), None);
    assert_eq!(service.status(&"0".repeat(32), PEER), None);

    service.remember_stream(HASH, 0, PEER, "http://127.0.0.1:9/never.mkv", &[]);
    let id = service.issue(HASH, 0, PEER, english()).unwrap();
    assert_eq!(id.len(), 32);
    assert_ne!(
        service.issue(HASH, 0, PEER, english()).unwrap(),
        id,
        "ids are never reused"
    );

    // Another TV on the LAN can neither obtain a lease against this play nor redeem one.
    assert!(!service.knows_stream(HASH, 0, OTHER_TV));
    assert_eq!(service.issue(HASH, 0, OTHER_TV, english()), None);
    assert!(service.covers(&id, FILE, PEER));
    assert!(!service.covers(&id, FILE, OTHER_TV));
    let mapped = Some(IpAddr::V6(
        std::net::Ipv4Addr::new(192, 168, 1, 20).to_ipv6_mapped(),
    ));
    assert!(
        service.covers(&id, FILE, mapped),
        "an IPv4-mapped address is the same peer"
    );
    assert_eq!(service.redemption(&id, FILE, PEER), Redemption::Covered);
    assert_eq!(
        service.redemption(&id, FILE, OTHER_TV),
        Redemption::WrongPeer
    );
    assert_eq!(
        service.redemption(&id, FILE, None),
        Redemption::WrongPeer,
        "an unknown peer holds nothing"
    );
    assert_eq!(
        service.redemption(&id, "other.srt", PEER),
        Redemption::Unknown
    );
    assert_eq!(
        service.redemption(&"0".repeat(32), FILE, PEER),
        Redemption::Unknown
    );
    // Status is the issuing TV's alone.
    assert!(service.status(&id, PEER).is_some());
    assert_eq!(service.status(&id, OTHER_TV), None);
    assert_eq!(service.status(&id, None), None);
    assert!(service.status(&id, mapped).is_some());
    let body = srt(&dialogue(23, 50)).into_bytes();
    let served = service
        .serve(
            &Prober::for_local_testing(),
            &id,
            FILE,
            OTHER_TV,
            "application/x-subrip",
            body.clone(),
        )
        .await;
    assert_eq!(served.status, SyncStatus::unavailable("lease expired"));
    assert_eq!(served.body, body);

    // A lease for another file name serves the bytes untouched.
    let body = srt(&dialogue(23, 50)).into_bytes();
    let served = service
        .serve(
            &Prober::for_local_testing(),
            &id,
            "other.srt",
            PEER,
            "application/x-subrip",
            body.clone(),
        )
        .await;
    assert_eq!(served.status, SyncStatus::unavailable("lease expired"));
    assert_eq!(served.body, body);
}

#[tokio::test(start_paused = true)]
async fn a_stale_lease_never_touches_the_stream() {
    let service = SubSyncService::new();
    // A URL nothing listens on: any upstream attempt would fail loudly with another reason.
    service.remember_stream(HASH, 0, PEER, "http://127.0.0.1:9/never.mkv", &[]);
    let id = service.issue(HASH, 0, PEER, english()).unwrap();
    tokio::time::advance(LEASE_IO_WINDOW + Duration::from_secs(1)).await;
    let body = srt(&dialogue(29, 60)).into_bytes();
    let served = service
        .serve(
            &Prober::for_local_testing(),
            &id,
            FILE,
            PEER,
            "application/x-subrip",
            body.clone(),
        )
        .await;
    assert_eq!(served.status, SyncStatus::unavailable("lease expired"));
    assert_eq!(served.body, body);
    tokio::time::advance(LEASE_TTL).await;
    assert_eq!(service.status(&id, PEER), None);
}

#[test]
fn references_prefer_full_dialogue_text_in_the_subtitles_language() {
    use crate::preflight::cues::{CueIndex, CueTrack};
    use crate::preflight::model::SubTrack;
    let cues = |n: usize| {
        (0..n as i64)
            .map(|i| (i * 3_000, Some(1_500)))
            .collect::<Vec<_>>()
    };
    let sub =
        |idx: u32, codec: SubCodec, lang: &str, forced: bool, sdh: bool, title: Option<&str>| {
            SubTrack {
                track_idx: idx,
                codec,
                lang: Some(lang.to_string()),
                title: title.map(str::to_string),
                is_default: false,
                is_forced: forced,
                is_sdh: sdh,
            }
        };
    let mk = |sub, cues| CueTrack {
        sub,
        cues,
        events: Vec::new(),
        codec_private: None,
        encoding: Default::default(),
        addressable: false,
    };
    let index = CueIndex {
        tracks: vec![
            mk(sub(3, SubCodec::Pgs, "eng", false, false, None), cues(900)),
            mk(sub(4, SubCodec::Srt, "eng", true, false, None), cues(40)),
            mk(sub(5, SubCodec::Srt, "fre", false, false, None), cues(700)),
            mk(sub(6, SubCodec::Srt, "eng", false, true, None), cues(800)),
            mk(
                sub(7, SubCodec::Srt, "eng", false, false, Some("Commentary")),
                cues(600),
            ),
            mk(sub(8, SubCodec::Ass, "eng", false, false, None), cues(650)),
            mk(sub(9, SubCodec::Srt, "eng", false, false, None), cues(10)),
        ],
        ..Default::default()
    };
    let order: Vec<u32> = references(&index, &english())
        .iter()
        .map(|t| t.sub.track_idx)
        .collect();
    // English full-dialogue text first (non-SDH, then SDH), other languages, bitmap last;
    // forced, commentary and sparse tracks never.
    assert_eq!(order, [8, 6, 5, 3]);
}

/// Two full-dialogue English text tracks: `first` ranks ahead (it is busier).
fn two_track_index(first: &[i64], second: &[i64]) -> CueIndex {
    use crate::preflight::model::SubTrack;
    let track = |idx: u32, starts: &[i64]| CueTrack {
        sub: SubTrack {
            track_idx: idx,
            codec: SubCodec::Srt,
            lang: Some("eng".to_string()),
            title: None,
            is_default: false,
            is_forced: false,
            is_sdh: false,
        },
        cues: starts.iter().map(|&t| (t, Some(1_500))).collect(),
        events: Vec::new(),
        codec_private: None,
        encoding: Default::default(),
        addressable: false,
    };
    CueIndex {
        tracks: vec![track(3, first), track(4, &second[..second.len() - 1])],
        ..Default::default()
    }
}

#[test]
fn a_reference_that_already_agrees_vetoes_another_references_shift() {
    let published = dialogue(43, 500);
    let spans: Vec<(i64, i64)> = published.iter().map(|&t| (t, t + 1_700)).collect();
    // The best-ranked track runs 1.8 s late against the subtitle; the second matches it
    // exactly, so the subtitle is already right for this file.
    let late: Vec<i64> = published.iter().map(|t| t + 1_800).collect();
    let decision = decide_against(&two_track_index(&late, &published), &english(), &spans);
    assert_eq!(decision.model, None);
    assert_eq!(decision.status, SyncStatus::unchanged());
}

#[test]
fn references_that_disagree_cancel_out_and_agreeing_ones_shift() {
    let published = dialogue(47, 500);
    let spans: Vec<(i64, i64)> = published.iter().map(|&t| (t, t + 1_700)).collect();
    let late: Vec<i64> = published.iter().map(|t| t + 1_800).collect();
    let early: Vec<i64> = published.iter().map(|t| (t - 2_400).max(0)).collect();
    let decision = decide_against(&two_track_index(&late, &early), &english(), &spans);
    assert_eq!(decision.model, None);
    assert_eq!(
        decision.status,
        SyncStatus::unavailable("the file's subtitles disagree")
    );

    let decision = decide_against(&two_track_index(&late, &late), &english(), &spans);
    assert_eq!(decision.status.state, "timed");
    assert_eq!(decision.status.offset_ms, Some(1_800));
}

#[test]
fn pinned_overflow_trims_back_to_capacity_when_readers_finish() {
    let service = SubSyncService::new();
    let total = INDEX_CAPACITY + 3;
    let mut keys = Vec::with_capacity(total);
    let mut cells = Vec::with_capacity(total);
    for i in 0..total {
        let key: IndexKey = ((format!("{i:040x}"), i as i64), format!("stream-{i}"));
        let cell: IndexCell = Arc::new(OnceCell::new());
        service.state.lock().unwrap().indexes.insert_keeping(
            key.clone(),
            IndexSlot {
                at: Instant::now(),
                cell: cell.clone(),
                readers: 1,
            },
            INDEX_CAPACITY,
            IndexSlot::pinned,
        );
        keys.push(key);
        cells.push(cell);
    }
    assert_eq!(service.state.lock().unwrap().indexes.map.len(), total);

    // Once the in-flight reads finish and their active readers drop, overflow trims back to INDEX_CAPACITY.
    for i in 0..total {
        let _ = cells[i].set(Err("synthetic"));
        let reader = IndexReader {
            service: &service,
            key: &keys[i],
            cell: &cells[i],
        };
        drop(reader);
    }
    assert_eq!(
        service.state.lock().unwrap().indexes.map.len(),
        INDEX_CAPACITY
    );
}

#[test]
fn speech_clock_recovers_sparse_rate_and_rejects_unrelated_cuts() {
    use super::{correlate::fit, vad::Window};
    let duration = 7_200_000;
    let dialog = dialogue(321, 2000);
    let windows: Vec<_> = [120_000, 880_000, 2350000, 4090000, 6250000, 6900000]
        .into_iter()
        .map(|start| {
            let frames = (0..1250)
                .map(|i| {
                    let t = start + i * 20;
                    dialog.iter().any(|&a| (a..a + 1700).contains(&t))
                })
                .collect();
            Window { start, frames }
        })
        .collect();
    for (num, den) in align::RATIOS {
        let ratio = num as f64 / den as f64;
        let subs: Vec<_> = dialog
            .iter()
            .map(|&a| {
                (
                    ((a + 12800) as f64 / ratio).round() as i64,
                    ((a + 14500) as f64 / ratio).round() as i64,
                )
            })
            .collect();
        let f = fit(&windows, duration, &subs, true).expect("distinctive dialogue");
        assert_eq!(f.model.ratio, ratio);
        assert!((f.model.offset_ms + 12800.).abs() <= 40.);
    }
    let wrong: Vec<_> = dialogue(105, 1900)
        .into_iter()
        .map(|a| (a, a + 1700))
        .collect();
    assert!(fit(&windows, duration, &wrong, false).is_none());
    let small: Vec<_> = dialog.iter().map(|&a| (a + 240, a + 1940)).collect();
    assert!(fit(&windows, duration, &small, true).is_none_or(|f| f.model == Model::IDENTITY));
    assert!(fit(&windows[..2], duration, &small, false).is_none());
    assert!(sample::plan(duration, 50_000_000_000, &wrong).is_none());
}

#[test]
fn speech_clock_surround_front_fallback_and_preemption() {
    let mut pcm = Vec::new();
    for i in 0..16000 {
        let tone = if (4000..8000).contains(&i) {
            (10000. * (i as f64 * 0.44).sin()) as i16
        } else {
            0
        };
        for x in [0, tone, tone] {
            pcm.extend(x.to_le_bytes());
        }
    }
    let win = vad::detect(0, &pcm, true);
    assert_eq!(win.frames.iter().filter(|&&v| v).count(), 25);
    let gate = speech::Service::default();
    let stop = gate.stop_signal();
    let _guard = gate.playback();
    assert!(stop.has_changed().unwrap());
    let argv = sample::args(
        "http://127.0.0.1:15000/child",
        true,
        Some(10_000),
        12_000,
        0,
        true,
    );
    assert!(
        argv.windows(2)
            .any(|x| x == ["-protocol_whitelist", "http,tcp"])
    );
    assert!(argv.windows(2).any(|x| x == ["-enable_drefs", "0"]));
    assert!(!argv.join(" ").contains("secret.invalid"));
    let src = crate::watch::SourceRecord::new(
        "p".into(),
        "https://secret.invalid/media".into(),
        vec![],
        None,
        None,
        None,
        None,
        (None, None, None),
    );
    assert!(!speech::eligible(&src, PEER, false));
    assert!(speech::eligible(&src, PEER, true));
}

async fn brain(root: &std::path::Path) -> Arc<crate::BrainState> {
    let config = crate::config::BrainConfig {
        bind_addr: "127.0.0.1:0".into(),
        data_dir: root.join("db"),
        plugins_dir: root.join("plugins"),
        secrets_path: root.join("unused.toml"),
        tmdb_api_base: Some("http://127.0.0.1:9".into()),
        require_auth: false,
        ..Default::default()
    };
    let state = crate::BrainState::new(config, Default::default()).await;
    Arc::new(state.unwrap().with_local_preflight())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn speech_clock_real_ffmpeg_mp4_tx3g_and_cueless_matroska() {
    use crate::watch::{SourceRecord, SubSource};
    let root = tempfile::tempdir().unwrap();
    let state = brain(root.path()).await;
    state.watch.speech.never_hold();
    let mut starts: Vec<_> = dialogue(7941, 110)
        .into_iter()
        .map(|t| t - 28000)
        .take_while(|&a| a < 300_000)
        .collect();
    starts.dedup_by(|next, prev| *next - *prev < 1900);
    let shifted: Vec<_> = starts.iter().map(|a| a + 12800).collect();
    let lines = srt(&shifted);
    let subs = root.path().join("lines.srt");
    std::fs::write(&subs, &lines).unwrap();
    let enabled = starts
        .iter()
        .map(|&a| {
            format!(
                "between(t,{:.3},{:.3})",
                a as f64 / 1000.,
                (a + 1700) as f64 / 1000.
            )
        })
        .collect::<Vec<_>>()
        .join("+");
    let tone = format!(
        "sine=frequency=630:sample_rate=8000:duration=320,asetnsamples=n=160,volume=0:enable='not({enabled})'"
    );
    for mp4 in [true, false] {
        let name = if mp4 { "test.mp4" } else { "test.mkv" };
        let file = root.path().join(name);
        let mut cmd = std::process::Command::new("ffmpeg");
        cmd.env_clear().args([
            "-hide_banner",
            "-nostdin",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=size=64x64:rate=2:duration=320",
            "-f",
            "lavfi",
            "-i",
            &tone,
        ]);
        if mp4 {
            cmd.arg("-i").arg(&subs).args([
                "-map",
                "0:v",
                "-map",
                "1:a",
                "-map",
                "2:s",
                "-c:s",
                "mov_text",
                "-af",
                "atrim=start=2",
                "-c:a",
                "aac",
                "-movflags",
                "+faststart",
            ]);
        } else {
            cmd.args([
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=220:sample_rate=8000:duration=320",
                "-filter_complex",
                "[1:a][2:a]amerge=inputs=2,pan=5.1|FC=c0|FL=0.5*c1|FR=0.5*c1[mix]",
                "-map",
                "0:v",
                "-map",
                "[mix]",
                "-c:a",
                "pcm_s16le",
                "-live",
                "1",
                "-cluster_time_limit",
                "1000",
            ]);
        }
        let status = cmd
            .args(["-threads", "1", "-c:v", "mpeg4", "-g", "2"])
            .arg(&file)
            .status()
            .unwrap();
        assert!(status.success());
        let (url, server) = cdn(std::fs::read(file).unwrap(), false).await;
        let mut src = SourceRecord::new(
            name.into(),
            url,
            vec![],
            Some(name.into()),
            Some(server.bytes.len() as u64),
            None,
            None,
            (None, None, None),
        );
        let peer = Some(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
        src.sync_lan = peer;
        state.watch.remember_source(src.clone());
        let mut probe = (*crate::plans::probe_source(&state, &src)
            .await
            .expect("real container facts"))
        .clone();
        if !mp4 {
            // Live muxing omits both duration and Cues. Simulate the player's known duration.
            assert!(probe.cue_index.is_none());
            probe.facts.duration_ms = Some(320000);
        }
        let spans = timing::cue_spans(&lines, SubFormat::Srt);
        let heard = sample::sample(
            &state,
            &src,
            &probe,
            0,
            &spans,
            None,
            state.watch.speech.stop_signal(),
            state.watch.speech.slot().await,
            &sample::Reading::default(),
        )
        .await;
        let Some(sample::Verdict::Heard(windows)) = heard else {
            panic!("bounded samples");
        };
        let fitted = correlate::fit(&windows, 320000, &spans, true).expect("shifted speech");
        assert!(
            (fitted.model.offset_ms + 12800.).abs() <= 120.,
            "{name}: {:?}",
            fitted.model
        );
        if mp4 {
            use crate::watch::sample_proxy::{Projection, Reader};
            let projection = |src: &SourceRecord| Projection {
                reader: Reader::new(&state.watch, src, server.bytes.len() as u64),
                prefix: Arc::default(),
                base: 0,
            };
            // The first audio packet arrives two seconds into the movie.
            let pcm = sample::decode(
                &state,
                projection(&src),
                |url| sample::args(url, true, Some(0), 12000, 0, false),
                12000 * 16,
                &mut state.watch.speech.stop_signal(),
                &state.watch.speech.slot().await,
            )
            .await
            .unwrap();
            let voice = vad::detect(0, &pcm, false);
            let onset = voice.frames.iter().position(|&x| x).unwrap() as i64 * vad::FRAME;
            assert!((onset - starts[0]).abs() < 150, "late audio onset {onset}");

            let drifted: Vec<_> = starts
                .iter()
                .map(|&a| {
                    let start = (a as f64 * 1.001).round() as i64 + 12800;
                    (start, start + 1702)
                })
                .collect();
            let drift = correlate::fit(&windows, 320000, &drifted, false).unwrap();
            assert!((drift.model.ratio - 1. / 1.001).abs() < 0.0001);

            // Stall the real decoder on its first GET, then simulate Watch Here
            // acquiring priority. No sleeps or timing assertions.
            let (blocked, stall) = cdn(vec![0; server.bytes.len()], true).await;
            let stalled = SourceRecord::new(
                "stalled".into(),
                format!("{blocked}?token=fixture-secret"),
                vec![("X-Test".into(), "fixture-header".into())],
                None,
                Some(server.bytes.len() as u64),
                None,
                None,
                (None, None, None),
            );
            let mut stop = state.watch.speech.stop_signal();
            let slot = state.watch.speech.slot().await;
            let mut decode = Box::pin(sample::decode(
                &state,
                projection(&stalled),
                |url| {
                    let args = sample::args(url, true, Some(0), 12000, 0, false);
                    assert!(!args.join(" ").contains("fixture-"));
                    args
                },
                12000 * 16,
                &mut stop,
                &slot,
            ));
            tokio::select! {
                _ = stall.received.notified() => { let _guard = state.watch.speech.playback(); }
                _ = &mut decode => panic!("decoder ended before upstream read"),
            }
            assert!(decode.await.is_none());
            drop(slot);

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let server_task = tokio::spawn(crate::http::serve(listener, state.clone()));
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            let get = |path: &str| client.get(format!("{base}{path}"));
            let tracks = get("/api/v1/streams/test.mp4/tracks?audio_index=0")
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<serde_json::Value>()
                .await
                .unwrap();
            let track = &tracks["subtitles"][0];
            let id = track["sync_id"].as_str().expect("tx3g audit lease");
            let path = track["vtt_url"].as_str().unwrap();
            let svc = &state.watch.speech;
            assert_eq!(svc.status(&state, id, peer).unwrap()["state"], "pending");
            assert!(svc.status(&state, id, PEER).is_none());
            svc.ready(id).await;
            assert_eq!(svc.status(&state, id, peer).unwrap()["state"], "timed");
            for (query, expected) in [
                (format!("v={id}"), starts[0]),
                (format!("v={id}&original=1"), shifted[0]),
            ] {
                let response = get(&format!("{path}?from=0&{query}"))
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap();
                assert_eq!(
                    response.headers()[header::CACHE_CONTROL],
                    "private, no-store"
                );
                let body = response.text().await.unwrap();
                assert!((timing::cue_spans(&body, SubFormat::Vtt)[0].0 - expected).abs() < 150);
            }

            let other = FILE.replace('a', "d");
            let make = |id: &str, file: &str| velvet_proto::ExternalSubtitle {
                id: id.into(),
                provider: "OpenSubtitles".into(),
                language: "en".into(),
                language_name: "English".into(),
                label: "English".into(),
                format: "srt".into(),
                mime_type: "application/x-subrip".into(),
                url: format!("/api/v1/subtitles/file/{file}"),
                hearing_impaired: false,
                forced: false,
                hash_match: false,
                sync_id: None,
            };
            let mut pool = [make("alternate", &other), make("matching", FILE)];
            state.subtitles.seed_file_for_test(
                &other,
                "application/x-subrip",
                srt(&dialogue(11, 70)).into_bytes(),
            );
            state.subtitles.seed_file_for_test(
                FILE,
                "application/x-subrip",
                lines.as_bytes().to_vec(),
            );
            svc.search(&src, peer, Some(0), &mut pool);
            let hits = server.hits.load(Ordering::SeqCst);
            for sub in &pool {
                let lease = sub.sync_id.as_deref().unwrap();
                if sub.id == "matching" {
                    let plain = get(&format!("{}?sync={lease}", sub.url))
                        .send()
                        .await
                        .unwrap()
                        .error_for_status()
                        .unwrap();
                    assert_eq!(plain.text().await.unwrap(), lines);
                }
                svc.status(&state, lease, peer).unwrap();
                svc.ready(lease).await;
                let status = svc.status(&state, lease, peer).unwrap();
                if sub.id == "alternate" {
                    assert_eq!(status["auto_subtitle"], "matching");
                    assert!(status["variant"].is_null());
                } else {
                    assert_eq!(status["state"], "timed");
                    let retimed = get(&format!("{}?v={lease}", sub.url))
                        .send()
                        .await
                        .unwrap()
                        .error_for_status()
                        .unwrap()
                        .text()
                        .await
                        .unwrap();
                    assert!(
                        (timing::cue_spans(&retimed, SubFormat::Vtt)[0].0 - starts[0]).abs() < 150
                    );
                }
            }
            assert_eq!(
                hits,
                server.hits.load(Ordering::SeqCst),
                "one cached speech timeline"
            );
            server_task.abort();
            let idx = speech::mp4_index(&state, &src, &probe).await.unwrap();
            assert_eq!(idx.tracks[0].events.len(), starts.len());
            let view = SubSource {
                source: &src,
                cue_index: &idx,
            };
            let vtt = crate::watch::routes::embedded_window_vtt(
                &state,
                view,
                0,
                Some(320.),
                0.,
                Some(0.),
                None,
                0,
                Some(fitted.model),
            )
            .await
            .unwrap();
            assert!(vtt.contains("Line 1"));
            let first = timing::cue_spans(&vtt, SubFormat::Vtt)[0].0;
            assert!((first - starts[0]).abs() < 150);
            let original = crate::watch::routes::embedded_window_vtt(
                &state,
                view,
                0,
                Some(320.),
                0.,
                Some(0.),
                None,
                0,
                None,
            )
            .await
            .unwrap();
            assert_eq!(
                timing::cue_spans(&original, SubFormat::Vtt)[0].0,
                shifted[0]
            );
        }
    }
}

/// A remux as mkvmerge would lay it out: video, dialogue in the centre channel, `subs` indexed.
#[cfg(target_os = "linux")]
fn remux(dir: &std::path::Path, codec: &str, spoken: &[i64], subs: &[i64]) -> Vec<u8> {
    let lines = dir.join("lines.srt");
    std::fs::write(&lines, srt(subs)).unwrap();
    let voice = dir.join("voice.raw");
    let mut pcm = vec![0_i16; 600 * 8_000];
    for &line in spoken {
        for i in line * 8..(line + 1_700) * 8 {
            pcm[i as usize] = (9_000. * (i as f64 * 0.44).sin()) as i16;
        }
    }
    let pcm: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
    std::fs::write(&voice, pcm).unwrap();
    let film = dir.join("film.mkv");
    let status = std::process::Command::new("ffmpeg")
        .env_clear()
        .args(["-hide_banner", "-nostdin", "-loglevel", "error", "-y"])
        .args(["-f", "lavfi", "-i", "color=size=64x64:rate=2:duration=600"])
        .args(["-f", "s16le", "-ar", "8000", "-ac", "1", "-i"])
        .arg(&voice)
        .args(["-f", "lavfi", "-i"])
        .arg("sine=frequency=220:sample_rate=48000:duration=600")
        .arg("-i")
        .arg(&lines)
        .args([
            "-filter_complex",
            "[1:a]aresample=48000,aformat=s16:48000:mono[v];[2:a]aformat=s16:48000:mono[m];\
             [v][m]amerge=inputs=2,pan=5.1|FC=c0|FL=0.5*c1|FR=0.5*c1[mix]",
        ])
        .args(["-map", "0:v", "-map", "[mix]", "-map", "3:s"])
        .args(["-c:v", "mpeg4", "-g", "4", "-c:s", "srt"])
        .args(["-strict", "-2", "-c:a", codec, "-threads", "1"])
        .arg(&film)
        .status()
        .unwrap();
    assert!(status.success());
    std::fs::read(film).unwrap()
}

/// One play of a release in a new process over `root`: the lease of its embedded subtitle.
#[cfg(target_os = "linux")]
async fn release(root: &std::path::Path, url: &str, size: u64) -> (Arc<crate::BrainState>, String) {
    let state = brain(root).await;
    state.watch.speech.never_hold();
    let mut src = crate::watch::SourceRecord::new(
        "film.mkv".into(),
        format!("{url}?token=fixture-secret"),
        vec![],
        Some("film.mkv".into()),
        Some(size),
        Some("ab".repeat(20)),
        Some(3),
        (None, None, None),
    );
    src.sync_lan = PEER;
    state.watch.remember_source(src.clone());
    let probe = crate::plans::probe_source(&state, &src).await.unwrap();
    let index = probe.cue_index.clone().expect("cues");
    let entry = crate::watch::SessionSubEntry {
        id: 0,
        label: "English".into(),
        lang: Some("en".into()),
        forced: false,
        origin: velvet_proto::SubtitleOrigin::Embedded,
        role: velvet_proto::SubtitleRole::Full,
        detail: None,
        progressive: true,
        hash_match: false,
        kind: crate::watch::SessionSubKind::Embedded {
            track_slot: 0,
            is_default: true,
        },
    };
    let shown = serde_json::json!({"id": 0, "label": "", "vtt_url": "", "playlist_url": ""});
    let mut out = [serde_json::from_value(shown).unwrap()];
    let svc = &state.watch.speech;
    svc.inventory(&src, None, PEER, Some(0), Some(&index), &[entry], &mut out);
    let id = out[0].sync_id.clone().expect("a lease");
    (state, id)
}

/// In place, one FFmpeg and a part of the soundtrack settle it. Off, one FFmpeg hears it all and
/// says by how much. Either way nobody listens to that file again, whatever its URL is by then.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn one_decoder_settles_a_remux_for_good() {
    let spoken: Vec<_> = dialogue(7, 300)
        .into_iter()
        .take_while(|&t| t < 590_000)
        .collect();
    let at = |ratio: f64, offset: f64| -> Vec<i64> {
        let place = |&t: &i64| (t as f64 * ratio + offset).round() as i64;
        spoken.iter().map(place).filter(|t| *t >= 0).collect()
    };
    let cases = [
        ("eac3", at(1., 60.), None),
        ("truehd", at(1., -4_000.), Some((1., 4_000.))),
        ("aac", at(24. / 25., 0.), Some((25. / 24., 0.))),
    ];
    for (codec, subs, off) in cases {
        let root = tempfile::tempdir().unwrap();
        let film = remux(root.path(), codec, &spoken, &subs);
        let size = film.len() as u64;
        let (url, server) = cdn(film, false).await;
        let (state, id) = release(root.path(), &url, size).await;
        let (probe, svc) = (server.hits.load(Ordering::SeqCst), &state.watch.speech);
        svc.status(&state, &id, PEER).unwrap();
        svc.ready(&id).await;
        let said = svc.status(&state, &id, PEER).unwrap();
        let read = server.hits.load(Ordering::SeqCst) - probe;
        assert!(read > 0);
        match off {
            None => assert_eq!(said["state"], "unchanged", "{codec}: {said}"),
            Some((ratio, offset)) => {
                assert_eq!(said["state"], "timed", "{codec}: {said}");
                let ms = said["offset_ms"].as_f64().unwrap();
                let ppm = said["ratio_ppm"].as_f64().unwrap();
                assert!((ms - offset).abs() <= 120., "{codec}: {said}");
                assert!((ppm - (ratio - 1.) * 1e6).abs() < 100., "{codec}: {said}");
            }
        }
        drop(state);

        // Another process, and the debrid service has minted another URL.
        let (state, id) = release(root.path(), &format!("{url}?again="), size).await;
        let (before, svc) = (server.hits.load(Ordering::SeqCst), &state.watch.speech);
        svc.hold_again();
        svc.status(&state, &id, PEER).unwrap();
        svc.ready(&id).await;
        let again = svc.status(&state, &id, PEER).unwrap();
        for key in ["state", "offset_ms", "ratio_ppm", "source"] {
            assert_eq!(again[key], said[key], "{codec}");
        }
        assert_eq!(
            server.hits.load(Ordering::SeqCst),
            before,
            "nothing was read"
        );
        drop(state);
        for file in std::fs::read_dir(root.path().join("db")).unwrap() {
            let bytes = std::fs::read(file.unwrap().path()).unwrap_or_default();
            let holds = |text: &str| bytes.windows(text.len()).any(|w| w == text.as_bytes());
            assert!(!holds("fixture-secret") && !holds(&"ab".repeat(20)));
        }
    }
}

/// A pipe that ends, at once or halfway, leaves the rest of the soundtrack to the loopback.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn windows_the_pipe_does_not_deliver_are_still_heard() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let spoken: Vec<_> = dialogue(7, 300)
        .into_iter()
        .take_while(|&t| t < 590_000)
        .collect();
    let film = remux(root.path(), "eac3", &spoken, &spoken);
    let size = film.len() as u64;
    let (url, _server) = cdn(film, false).await;
    let (state, _) = release(root.path(), &url, size).await;
    let src = state.watch.source("film.mkv").unwrap();
    let probe = state.watch.probed("film.mkv").unwrap();
    let svc = &state.watch.speech;
    // Two whole windows of three channels, with everything around them.
    let two = (25_000 * 2 + 5 * 300 + 1_000) * 48;
    let (script, log) = (root.path().join("ffmpeg"), root.path().join("log"));
    let body = format!(
        "#!/bin/bash\necho run >> '{}'\n\
         case \"$*\" in *pipe:0*) cat <&0 > /dev/null & head -c $(cat '{}') /dev/zero; exit;; esac\n\
         exec head -c 1200000 /dev/zero\n",
        log.display(),
        root.path().join("piped").display()
    );
    std::fs::write(&script, body).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    state
        .watch
        .set_ffmpeg_for_test(crate::watch::supervisor::FfmpegInfo {
            path: script,
            version: String::new(),
            supports_readrate_initial_burst: false,
        });
    for (piped, runs) in [(0, 7), (two, 5)] {
        std::fs::write(root.path().join("piped"), piped.to_string()).unwrap();
        std::fs::write(&log, "").unwrap();
        let reading = sample::Reading::default();
        let (stop, slot) = (svc.stop_signal(), svc.slot().await);
        let heard = sample::sample(&state, &src, &probe, 0, &[], None, stop, slot, &reading);
        let Some(sample::Verdict::Heard(windows)) = heard.await else {
            panic!("gave up with {piped} bytes");
        };
        assert_eq!(windows.len(), 6);
        let log = std::fs::read_to_string(&log).unwrap();
        assert_eq!(log.lines().count(), runs, "{piped}");
    }
}

/// Over seven minutes a rate that is 0.1% off never strays half a second. That is still not in
/// sync, and nothing may say so for good.
#[test]
fn a_short_film_at_the_wrong_rate_is_not_proof() {
    let duration = 440_000;
    let spoken = dialogue(7, 109);
    let place = |ratio: f64, t: i64| (t as f64 * ratio).round() as i64;
    let cues = |ratio: f64| -> Vec<_> {
        let line = |&t: &i64| (place(ratio, t), place(ratio, t + 1_300));
        spoken.iter().map(line).collect()
    };
    let len = 25_000;
    let (starts, _) = sample::plan(duration, 100 << 20, &cues(0.999)).unwrap();
    let windows = heard(&spoken, 1_300, &starts);
    assert_eq!(windows[0].frames.len() as i64 * vad::FRAME, len);
    let proven = |ratio: f64| {
        let mut proof = correlate::Proof::new(&cues(ratio), duration);
        windows.iter().position(|w| proof.hear(w))
    };
    assert_eq!(proven(1.), Some(1));
    assert_eq!(proven(0.999), None);

    // Early at one end and late at the other, by less than a line each.
    let spoken = dialogue(3, 96);
    let cues: Vec<_> = spoken
        .iter()
        .map(|&t| (place(0.999, t) + 160, place(0.999, t + 600) + 160))
        .collect();
    let (starts, _) = sample::plan(400_000, 100 << 20, &cues).unwrap();
    let mut proof = correlate::Proof::new(&cues, 400_000);
    let windows = heard(&spoken, 600, &starts);
    assert!(!windows.iter().any(|w| proof.hear(w)));
}

const HOUR: i64 = 3_600_000;

/// What the decoder hears of a film whose lines start at `lines` and last `len` ms.
fn heard(lines: &[i64], len: i64, starts: &[i64]) -> Vec<vad::Window> {
    let window = |&start: &i64| vad::Window {
        start,
        frames: (0..1250)
            .map(|i| start + i * vad::FRAME)
            .map(|t| lines.iter().any(|&a| (a..a + len).contains(&t)))
            .collect(),
    };
    starts.iter().map(window).collect()
}
const SAMPLED: [i64; 6] = [200_000, 500_000, 1_200_000, 2_200_000, 2_900_000, 3_300_000];

fn online_sub(file: &str) -> velvet_proto::ExternalSubtitle {
    velvet_proto::ExternalSubtitle {
        id: file.into(),
        provider: "Add-on".into(),
        language: "en".into(),
        language_name: "English".into(),
        label: "English".into(),
        format: "srt".into(),
        mime_type: "application/x-subrip".into(),
        url: format!("/api/v1/subtitles/file/{file}"),
        hearing_impaired: false,
        forced: false,
        hash_match: false,
        sync_id: None,
    }
}

/// An hour-long film being played by `PEER`, already probed, with one published subtitle.
struct Film {
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    root: tempfile::TempDir,
    state: Arc<crate::BrainState>,
    src: crate::watch::SourceRecord,
}
impl Film {
    async fn new(url: &str, size: u64, index: Option<CueIndex>, published: &[i64]) -> Self {
        use crate::watch::{ProbedSource, lanes::SourceFacts};
        let root = tempfile::tempdir().unwrap();
        let state = brain(root.path()).await;
        let mut src = crate::watch::SourceRecord::new(
            "film".into(),
            url.into(),
            vec![],
            None,
            Some(size),
            None,
            None,
            (None, None, None),
        );
        src.sync_lan = PEER;
        state.watch.remember_source(src.clone());
        let audio = |i: u32| crate::preflight::model::AudioTrack {
            track_idx: i + 2,
            stream_index: Some(i as usize),
            codec: crate::preflight::model::AudioCodec::Aac,
            channels: Some(2),
            lang: None,
            title: None,
            is_default: i == 0,
            is_commentary: false,
        };
        let facts = SourceFacts {
            container: crate::preflight::model::Container::Mp4,
            duration_ms: Some(HOUR as u64),
            audio_tracks: vec![audio(0), audio(1)],
            size_bytes: Some(size),
            verified: true,
            ..Default::default()
        };
        let probe = ProbedSource {
            facts,
            keyframes_ms: None,
            cue_index: index.map(Arc::new),
        };
        state.watch.remember_probe("film", probe);
        state.watch.speech.never_hold();
        let film = Self { root, state, src };
        film.publish(published);
        film
    }
    /// ...whose source refuses every read, so only what a test seeds is ever heard.
    async fn unreadable(index: Option<CueIndex>, published: &[i64]) -> Self {
        Self::new("http://127.0.0.1:9/film", 1 << 30, index, published).await
    }
    fn publish(&self, starts: &[i64]) {
        let body = srt(starts).into_bytes();
        self.state
            .subtitles
            .seed_file_for_test(FILE, "application/x-subrip", body);
    }
    fn speech(&self) -> &speech::Service {
        &self.state.watch.speech
    }
    fn lease(&self, audio: usize) -> String {
        let mut subs = [online_sub(FILE)];
        self.speech()
            .search(&self.src, PEER, Some(audio), &mut subs);
        subs[0].sync_id.clone().expect("a lease")
    }
    fn poll(&self, id: &str) -> serde_json::Value {
        self.speech().status(&self.state, id, PEER).unwrap()
    }
    async fn settle(&self, id: &str) -> serde_json::Value {
        self.poll(id);
        self.speech().ready(id).await;
        self.poll(id)
    }
}

#[tokio::test]
async fn a_confident_soundtrack_overrules_an_embedded_reference_that_is_off() {
    let speech = dialogue(19, 900);
    let published: Vec<_> = speech.iter().map(|t| t + 12_800).collect();
    // Both embedded tracks run 5 s late, so on their word the subtitle needs -7.8 s.
    let late: Vec<_> = speech.iter().map(|t| t + 5_000).collect();
    let film = Film::unreadable(Some(two_track_index(&late, &late)), &published).await;
    let id = film.lease(0);
    let status = film.settle(&id).await;
    // With nothing to hear, the file's own subtitles are the best there is.
    assert_eq!(
        (&status["state"], &status["source"]),
        (&"timed".into(), &SOURCE_MKV_CUES.into())
    );
    assert_eq!(status["offset_ms"], -7_800);

    let film = Film::unreadable(Some(two_track_index(&late, &late)), &published).await;
    film.speech()
        .seed_timeline(&film.src, 0, heard(&speech, 1_700, &SAMPLED));
    let status = film.settle(&film.lease(0)).await;
    assert_eq!(status["source"], SOURCE_AUDIO_VAD);
    assert!(
        (status["offset_ms"].as_i64().unwrap() + 12_800).abs() <= 60,
        "{status}"
    );

    // Agreeing with a reference that is off is no safer than moving on its word.
    let film = Film::unreadable(Some(two_track_index(&late, &late)), &late).await;
    film.speech()
        .seed_timeline(&film.src, 0, heard(&speech, 1_700, &SAMPLED));
    let status = film.settle(&film.lease(0)).await;
    assert!(
        (status["offset_ms"].as_i64().unwrap() + 5_000).abs() <= 60,
        "{status}"
    );

    // And a sound reference still decides.
    let film = Film::unreadable(Some(two_track_index(&speech, &speech)), &published).await;
    film.speech()
        .seed_timeline(&film.src, 0, heard(&speech, 1_700, &SAMPLED));
    let status = film.settle(&film.lease(0)).await;
    assert_eq!(
        (&status["source"], &status["offset_ms"]),
        (&SOURCE_MKV_CUES.into(), &(-12_800).into())
    );
}

#[tokio::test]
async fn a_track_the_soundtrack_disproves_stops_being_a_clock_at_once() {
    use crate::watch::{SessionSubEntry, SessionSubKind};
    let speech = dialogue(23, 900);
    let late: Vec<_> = speech.iter().map(|t| t + 5_000).collect();
    let published: Vec<_> = speech.iter().map(|t| t + 12_800).collect();
    let mut index = two_track_index(&late, &speech);
    index.tracks.truncate(1);
    let film = Film::unreadable(Some(index.clone()), &published).await;
    let svc = film.speech();
    // Leased and decided before anything was known about track 3. The subtitle's other
    // soundtrack cannot be heard, so only the reference speaks for it.
    let id = film.lease(1);
    assert_eq!(film.settle(&id).await["offset_ms"], -7_800);
    assert!(
        svc.retime(&id, "application/x-subrip", srt(&published).as_bytes())
            .is_some()
    );

    // A legacy lease timed against the same stream.
    let (url, _cdn) = cdn(remux_with_cues(&late, 0), false).await;
    let legacy = &film.state.subsync;
    legacy.remember_stream(HASH, 0, PEER, &url, &[]);
    let old = legacy.issue(HASH, 0, PEER, english()).unwrap();
    let serve = async || {
        let body = srt(&published).into_bytes();
        let prober = Prober::for_local_testing();
        legacy
            .serve(&prober, &old, FILE, PEER, "application/x-subrip", body)
            .await
            .status
    };
    assert_eq!(serve().await.offset_ms, Some(-7_800));

    svc.seed_timeline(&film.src, 0, heard(&speech, 1_700, &SAMPLED));
    let index = Arc::new(index);
    let entry = SessionSubEntry {
        id: 0,
        label: "English".into(),
        lang: Some("en".into()),
        forced: false,
        origin: velvet_proto::SubtitleOrigin::Embedded,
        role: velvet_proto::SubtitleRole::Full,
        detail: None,
        progressive: true,
        hash_match: false,
        kind: SessionSubKind::Embedded {
            track_slot: 0,
            is_default: true,
        },
    };
    let entries = [entry];
    let mut shown = crate::watch::display_ordered_subtitles_with_url(
        &entries,
        None,
        |_| String::new(),
        |_| String::new(),
    );
    svc.inventory(
        &film.src,
        None,
        PEER,
        Some(0),
        Some(&index),
        &entries,
        &mut shown,
    );
    let embedded = shown[0].sync_id.clone().unwrap();
    let status = film.settle(&embedded).await;
    assert!(
        (status["offset_ms"].as_i64().unwrap() + 5_000).abs() <= 220,
        "{status}"
    );

    // The same lease reconsiders: with its reference gone and nothing to hear, no correction.
    assert_eq!(film.lease(1), id);
    assert_eq!(film.poll(&id)["state"], "pending");
    assert!(
        svc.retime(&id, "application/x-subrip", srt(&published).as_bytes())
            .is_none()
    );
    svc.ready(&id).await;
    assert_eq!(film.poll(&id)["state"], "unavailable");
    // One leased later never hears of the track.
    let status = film.settle(&film.lease(0)).await;
    assert!(
        (status["offset_ms"].as_i64().unwrap() + 12_800).abs() <= 60,
        "{status}"
    );

    legacy.reject_reference(&url, 3);
    assert_eq!(legacy.status(&old, PEER).unwrap().state, "pending");
    assert_eq!(serve().await.state, "unavailable");
}

#[tokio::test]
async fn a_fetch_overtaken_by_a_rejection_is_decided_again() {
    let speech = dialogue(67, 900);
    let late: Vec<_> = speech.iter().map(|t| t + 5_000).collect();
    let (url, _cdn) = cdn(remux_with_cues(&late, 0), false).await;
    let service = Arc::new(SubSyncService::new());
    service.remember_stream(HASH, 0, PEER, &url, &[]);
    let id = service.issue(HASH, 0, PEER, english()).unwrap();
    let published = srt(&speech);

    // A decision against track 3 is under way...
    let lease = service.lease(&id).unwrap();
    let decided = Arc::new(tokio::sync::Notify::new());
    let begun = Arc::new(tokio::sync::Notify::new());
    let deciding = tokio::spawn({
        let (lease, decided, begun) = (lease.clone(), decided.clone(), begun.clone());
        let content = velvet_artwork::sha256_hex(published.as_bytes());
        async move {
            let decide = async {
                begun.notify_one();
                decided.notified().await;
                let model = Model {
                    ratio: 1.,
                    offset_ms: 5_000.,
                };
                let status = SyncStatus {
                    state: "timed",
                    offset_ms: Some(5_000),
                    ..SyncStatus::pending()
                };
                let model = Some(model);
                (content, Arc::new(Decision { model, status }))
            };
            lease.decision.get_or_init(|| decide).await;
        }
    });
    begun.notified().await;
    // ...and a fetch is waiting on it when the soundtrack rejects that track.
    let fetch = tokio::spawn({
        let (service, id, body) = (service.clone(), id.clone(), published.clone().into_bytes());
        async move {
            let prober = Prober::for_local_testing();
            service
                .serve(&prober, &id, FILE, PEER, "application/x-subrip", body)
                .await
        }
    });
    while Arc::strong_count(&lease) < 4 {
        tokio::task::yield_now().await;
    }
    service.reject_reference(&url, 3);
    decided.notify_one();
    deciding.await.unwrap();
    let served = fetch.await.unwrap();
    assert_eq!(served.status.state, "unavailable");
    assert_eq!(String::from_utf8(served.body).unwrap(), published);
    assert_eq!(service.status(&id, PEER).unwrap().state, "unavailable");
}

#[tokio::test]
async fn a_busy_decoder_is_never_a_verdict() {
    let speech = dialogue(29, 900);
    let published: Vec<_> = speech.iter().map(|t| t + 12_800).collect();
    let film = Film::unreadable(None, &published).await;
    let svc = film.speech();
    let id = film.lease(0);
    tokio::time::pause();
    // Another play has the decoder for longer than this one may wait.
    let slot = svc.slot().await;
    assert_eq!(film.settle(&id).await["state"], "pending");
    // A Watch Here remux is starting or has stalled.
    drop(slot);
    let starting = svc.playback();
    tokio::time::advance(Duration::from_secs(2)).await;
    assert_eq!(film.settle(&id).await["state"], "pending");
    drop(starting);
    assert!(svc.slot_free());

    svc.seed_timeline(&film.src, 0, heard(&speech, 1_700, &SAMPLED));
    // Not hammered: the next try waits its turn.
    assert_eq!(film.poll(&id)["state"], "pending");
    tokio::time::advance(Duration::from_secs(5)).await;
    assert_eq!(film.settle(&id).await["state"], "timed");

    // A decision outlives the ten minutes a lease may read for...
    tokio::time::advance(LEASE_IO_WINDOW * 3).await;
    assert_eq!(film.lease(0), id);
    tokio::time::advance(LEASE_TTL).await;
    assert_ne!(film.lease(0), id);
    // ...while an open question does not.
    let open = film.lease(1);
    assert_eq!(film.lease(1), open);
    tokio::time::advance(LEASE_IO_WINDOW).await;
    assert_ne!(film.lease(1), open);
}

#[tokio::test]
async fn an_ended_play_is_never_sampled_or_answered() {
    let speech = dialogue(31, 900);
    let film = Film::unreadable(None, &speech).await;
    let svc = film.speech();
    svc.seed_timeline(&film.src, 0, heard(&speech, 1_700, &SAMPLED));
    let id = film.lease(0);
    let idle = async || {
        film.poll(&id);
        let ready = tokio::time::timeout(Duration::from_millis(300), svc.ready(&id));
        assert!(ready.await.is_err(), "nothing may start");
        assert_eq!(film.poll(&id)["state"], "pending");
    };
    film.state.watch.release_direct_playback("film");
    assert!(
        film.state.watch.source("film").is_some(),
        "kept for late reports"
    );
    idle().await;
    // Neither re-registering its source nor a straggling report brings it back.
    film.state.watch.remember_source(film.src.clone());
    svc.continued("film", false, None);
    idle().await;

    svc.begin("film");
    svc.supersede("film", "next");
    idle().await;
    svc.abandon("next", None, |_| false);
    idle().await;
    svc.begin_on("film", "tv", None);
    svc.begin_on("next", "tv", None);
    idle().await;
    svc.abandon("next", Some("film"), |_| false);
    assert!(!svc.authorized("next"));
    assert_eq!(film.settle(&id).await["state"], "unchanged");
}

#[test]
fn only_the_play_on_a_screen_or_one_given_back_to_it_may_be_sampled() {
    let film = |id: &str| {
        let key = velvet_db::PlayheadKey::for_media("household", id, None, None);
        Some(key)
    };
    let (one, two) = (film("movie:1"), film("movie:2"));
    let svc = speech::Service::default();
    let active = |ids: &[&str]| {
        for id in ["a", "b", "c", "den"] {
            assert_eq!(svc.authorized(id), ids.contains(&id), "{id} of {ids:?}");
        }
    };
    svc.begin_on("den", "tv-den", one.clone());
    svc.begin_on("a", "tv", one.clone());
    svc.begin_on("b", "tv", two.clone());
    active(&["b", "den"]);
    // Both still own their title. Only one of them is on.
    svc.continued("a", true, one.as_ref());
    active(&["b", "den"]);
    // The newer one ending does not bring the older one back either.
    svc.stop("b");
    svc.continued("a", true, one.as_ref());
    active(&["den"]);
    svc.continued("b", true, two.as_ref());
    active(&["b", "den"]);

    // A start that is dropped leaves the screen to the play it was to replace. One that is older
    // still stays off, whichever title was dropped and however late it reports.
    for dropped in [&one, &two, &film("movie:3"), &None] {
        svc.begin_on("c", "tv", dropped.clone());
        svc.abandon("c", None, |_| false);
        active(&["den"]);
        svc.continued("a", true, one.as_ref());
        svc.continued("c", false, dropped.as_ref());
        active(&["den"]);
        svc.continued("b", true, two.as_ref());
        svc.continued("a", true, one.as_ref());
        active(&["b", "den"]);
    }
    // That holds for two starts, one after the other or dropped in either order.
    let begin = |id: &str| svc.begin_on(id, "tv", film(id));
    let cancel = |id: &str| svc.abandon(id, None, |_| false);
    let steps: [&[&dyn Fn()]; 3] = [
        &[&|| begin("c"), &|| cancel("c"), &|| begin("d"), &|| {
            cancel("d")
        }],
        &[&|| begin("c"), &|| begin("d"), &|| cancel("c"), &|| {
            cancel("d")
        }],
        &[&|| begin("c"), &|| begin("d"), &|| cancel("d"), &|| {
            cancel("c")
        }],
    ];
    for steps in steps {
        steps.iter().for_each(|step| step());
        svc.continued("a", true, one.as_ref());
        active(&["den"]);
        svc.continued("b", true, two.as_ref());
        active(&["b", "den"]);
    }

    // The newest switch dropped, the database knows which play it goes back to.
    svc.begin_on("a", "tv", one.clone());
    svc.begin_on("b", "tv", one.clone());
    svc.begin_on("c", "tv", one.clone());
    svc.abandon("c", Some("a"), |_| false);
    active(&["a", "den"]);
    // ...but not onto a screen that has moved on.
    svc.begin_on("b", "tv", one.clone());
    svc.begin_on("c", "tv", two.clone());
    svc.abandon("b", Some("a"), |_| false);
    active(&["c", "den"]);

    // One title has one owner, so a report accepted for it settles a switch that never started.
    svc.begin_on("a", "tv", one.clone());
    svc.begin_on("b", "tv", one.clone());
    svc.continued("a", true, one.as_ref());
    active(&["a", "den"]);

    // A Guest's switch has only its screen to go by, and only for Guest plays.
    svc.begin_on("b", "tv", None);
    svc.abandon("b", None, |id| id == "b");
    active(&["den"]);
    svc.begin_on("a", "tv", None);
    svc.begin_on("b", "tv", None);
    svc.abandon("b", None, |id| id != "den");
    active(&["a", "den"]);
    // Nothing is known of their titles, so nothing says one took another's place.
    svc.begin_on("b", "tv", None);
    svc.continued("a", true, None);
    active(&["b", "den"]);
}

#[tokio::test]
async fn a_play_that_has_just_started_is_left_alone() {
    let speech = dialogue(83, 900);
    let published: Vec<_> = speech.iter().map(|t| t + 12_800).collect();
    let film = Film::unreadable(None, &published).await;
    let svc = film.speech();
    let id = film.lease(0);
    // From here on, as a TV would find it.
    svc.hold_again();
    tokio::time::pause();
    svc.begin_on("film", "tv", None);
    assert_eq!(film.settle(&id).await["state"], "pending");
    // That answer also said when to come back, so polling every second starts nothing.
    for _ in 0..11 {
        assert_eq!(film.poll(&id)["state"], "pending");
        let ready = tokio::time::timeout(Duration::from_secs(1), svc.ready(&id));
        assert!(ready.await.is_err(), "too early");
        assert!(!svc.known(&film.src, 0), "not even in line for a decoder");
    }
    tokio::time::advance(Duration::from_secs(2)).await;
    film.settle(&id).await;
    assert!(svc.known(&film.src, 0), "its turn has come");

    // What was heard before costs nothing, so it has nothing to wait for.
    svc.seed_timeline(&film.src, 1, heard(&speech, 1_700, &SAMPLED));
    svc.begin_on("film", "tv", None);
    assert_eq!(film.settle(&film.lease(1)).await["state"], "timed");
}

/// Stop, and a switch to another soundtrack, both end a decoder that is already reading.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_running_decoder_ends_with_its_play_or_its_soundtrack() {
    let speech = dialogue(37, 900);
    let (url, upstream) = cdn(vec![0; 8 << 20], true).await;
    let film = Film::new(&url, 8 << 20, None, &speech).await;
    let svc = film.speech();
    let first = film.lease(0);
    film.poll(&first);
    upstream.received.notified().await;
    assert!(!svc.slot_free());

    // The newer soundtrack takes over well inside the time it may wait.
    let second = film.lease(1);
    let switched = Instant::now();
    film.poll(&second);
    svc.ready(&first).await;
    assert_eq!(film.poll(&first)["state"], "pending");
    upstream.received.notified().await;
    assert!(switched.elapsed() < Duration::from_secs(5));

    svc.stop("film");
    svc.ready(&second).await;
    assert_eq!(film.poll(&second)["state"], "pending");
    // The slot comes back only once FFmpeg has been reaped.
    drop(svc.slot().await);
}

/// A lease that was decided long ago answers from memory. The soundtrack it belongs to is still
/// the one playing now.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn returning_to_a_decided_soundtrack_ends_the_decoder_on_the_other() {
    let speech = dialogue(47, 900);
    let (url, upstream) = cdn(vec![0; 8 << 20], true).await;
    let film = Film::new(&url, 8 << 20, None, &speech).await;
    let svc = film.speech();
    svc.seed_timeline(&film.src, 0, heard(&speech, 1_700, &SAMPLED));
    let decided = film.lease(0);
    assert_eq!(film.settle(&decided).await["state"], "unchanged");

    let other = film.lease(1);
    film.poll(&other);
    upstream.received.notified().await;
    assert!(!svc.slot_free());
    // A late poll for the old lease changes nothing: nobody chose it again.
    assert_eq!(film.poll(&decided)["state"], "unchanged");
    let running = tokio::time::timeout(Duration::from_millis(400), svc.ready(&other));
    assert!(running.await.is_err());

    assert_eq!(film.lease(0), decided);
    assert_eq!(film.poll(&decided)["state"], "unchanged");
    let ended = tokio::time::timeout(Duration::from_secs(2), svc.ready(&other)).await;
    assert!(ended.is_ok(), "the other soundtrack is still being read");
    assert_eq!(film.poll(&other)["state"], "pending");
}

#[tokio::test]
async fn waiting_for_a_turn_never_settles_for_an_unverified_shift() {
    let speech = dialogue(53, 900);
    let late: Vec<_> = speech.iter().map(|t| t + 5_000).collect();
    let published: Vec<_> = speech.iter().map(|t| t + 12_800).collect();
    let film = Film::unreadable(Some(two_track_index(&late, &late)), &published).await;
    let svc = film.speech();
    let id = film.lease(0);
    tokio::time::pause();
    let slot = svc.slot().await;
    for _ in 0..5 {
        assert_eq!(film.settle(&id).await["state"], "pending");
        tokio::time::advance(Duration::from_secs(9)).await;
    }
    drop(slot);
    let starting = svc.playback();
    for _ in 0..5 {
        assert_eq!(film.settle(&id).await["state"], "pending");
        tokio::time::advance(Duration::from_secs(9)).await;
    }
    drop(starting);
    // Its turn comes, and the reference turns out to be the one that was off.
    svc.seed_timeline(&film.src, 0, heard(&speech, 1_700, &SAMPLED));
    let status = film.settle(&id).await;
    assert_eq!(status["source"], SOURCE_AUDIO_VAD, "{status}");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_soundtrack_that_keeps_being_cut_off_is_given_up_on_one_budget() {
    let speech = dialogue(59, 900);
    let late: Vec<_> = speech.iter().map(|t| t + 5_000).collect();
    let published: Vec<_> = speech.iter().map(|t| t + 12_800).collect();
    let (url, upstream) = cdn(vec![0; 8 << 20], true).await;
    let film = Film::new(
        &url,
        8 << 20,
        Some(two_track_index(&late, &late)),
        &published,
    )
    .await;
    let svc = film.speech();
    let id = film.lease(0);
    let hits = || upstream.hits.load(Ordering::SeqCst);
    let mut left = crate::watch::sample_proxy::LIMIT;
    for attempt in 1..=3 {
        let before = hits();
        // The backoff between tries is part of the wait.
        while hits() == before {
            film.poll(&id);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(svc.bytes_left(&film.src, 0) < left, "one budget for all");
        left = svc.bytes_left(&film.src, 0);
        svc.preempt();
        svc.ready(&id).await;
        let status = film.poll(&id);
        if attempt < 3 {
            assert_eq!(status["state"], "pending");
        } else {
            // It cannot be heard. The file's own subtitles are the best there is.
            assert_eq!(status["source"], SOURCE_MKV_CUES, "{status}");
            assert_eq!(status["offset_ms"], -7_800);
        }
    }
    // Another subtitle on that soundtrack does not start the reading over.
    let (other, before) = (FILE.replace('a', "d"), hits());
    let body = srt(&published).into_bytes();
    let subtitles = &film.state.subtitles;
    subtitles.seed_file_for_test(&other, "application/x-subrip", body);
    let mut subs = [online_sub(&other)];
    svc.search(&film.src, PEER, Some(0), &mut subs);
    let status = film.settle(subs[0].sync_id.as_deref().unwrap()).await;
    assert_eq!(status["source"], SOURCE_MKV_CUES, "{status}");
    assert_eq!(hits(), before);

    // Nor does anything read past what is left.
    svc.limit_reading(&film.src, 1, 1_000);
    let status = film.settle(&film.lease(1)).await;
    assert_eq!(status["source"], SOURCE_MKV_CUES, "{status}");
    assert_eq!((hits(), svc.bytes_left(&film.src, 1)), (before, 1_000));
}

/// Two subtitles on one soundtrack: the second is already waiting for it when the first is cut
/// off for the last time.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_subtitle_waiting_for_a_soundtrack_given_up_on_does_not_read_it_again() {
    let speech = dialogue(67, 900);
    let late: Vec<_> = speech.iter().map(|t| t + 5_000).collect();
    let published: Vec<_> = speech.iter().map(|t| t + 12_800).collect();
    let (url, upstream) = cdn(vec![0; 8 << 20], true).await;
    let index = two_track_index(&late, &late);
    let film = Film::new(&url, 8 << 20, Some(index), &published).await;
    let svc = film.speech();
    let other = FILE.replace('a', "d");
    let body = srt(&published).into_bytes();
    let subtitles = &film.state.subtitles;
    subtitles.seed_file_for_test(&other, "application/x-subrip", body);
    let mut subs = [online_sub(&other)];
    svc.search(&film.src, PEER, Some(0), &mut subs);
    let waiting = subs[0].sync_id.clone().unwrap();

    let id = film.lease(0);
    let hits = || upstream.hits.load(Ordering::SeqCst);
    for attempt in 1..=3 {
        let before = hits();
        while hits() == before {
            film.poll(&id);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        if attempt == 3 {
            film.poll(&waiting);
            while svc.attempts(&film.src, 0) < 2 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        svc.preempt();
        svc.ready(&id).await;
    }
    let read = hits();
    let ended = tokio::time::timeout(Duration::from_secs(5), svc.ready(&waiting)).await;
    assert!(ended.is_ok(), "it is reading the soundtrack a fourth time");
    assert_eq!(hits(), read);
    for id in [&id, &waiting] {
        let status = film.poll(id);
        assert_eq!(status["source"], SOURCE_MKV_CUES, "{status}");
        assert_eq!(status["offset_ms"], -7_800);
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_interrupted_reading_keeps_the_windows_it_finished() {
    use std::os::unix::fs::PermissionsExt;
    let film = Film::unreadable(None, &dialogue(61, 60)).await;
    let (state, svc) = (&film.state, film.speech());
    let dir = film.root.path();
    let (script, log, hang) = (dir.join("ffmpeg"), dir.join("log"), dir.join("hang"));
    // Hands back silence at once, except that the third run hangs while `hang` exists.
    let body = format!(
        "#!/bin/bash\necho \"$*\" >> '{log}'\n\
         [ -e '{hang}' ] && [ $(wc -l < '{log}') -gt 2 ] && exec sleep 60\n\
         head -c 400000 /dev/zero\n",
        log = log.display(),
        hang = hang.display()
    );
    std::fs::write(&script, body).unwrap();
    std::fs::write(&hang, "").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    state
        .watch
        .set_ffmpeg_for_test(crate::watch::supervisor::FfmpegInfo {
            path: script,
            version: String::new(),
            supports_readrate_initial_burst: false,
        });
    let runs = || {
        let log = std::fs::read_to_string(&log).unwrap_or_default();
        let seek = |line: &str| {
            line.split("-ss ")
                .nth(1)?
                .split(' ')
                .next()
                .map(str::to_owned)
        };
        log.lines().filter_map(seek).collect::<Vec<_>>()
    };
    let probe = state.watch.probed("film").unwrap();
    let reading = sample::Reading::default();
    let attempt = async |cues: &[(i64, i64)]| {
        let (stop, slot) = (svc.stop_signal(), svc.slot().await);
        let heard = sample::sample(
            state, &film.src, &probe, 0, cues, None, stop, slot, &reading,
        );
        match heard.await? {
            sample::Verdict::Heard(windows) => Some(windows),
            sample::Verdict::InSync => panic!("nobody asked for proof"),
        }
    };
    let interrupt = async {
        while runs().len() < 3 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        svc.preempt();
    };
    let (cut, ()) = tokio::join!(attempt(&[]), interrupt);
    assert!(cut.is_none());
    assert_eq!(reading.windows(), 2);
    assert!(!reading.given_up());

    std::fs::remove_file(&hang).unwrap();
    // Even for a subtitle that would rather have listened elsewhere.
    let busy: Vec<_> = (0..400).map(|i| (i * 100, i * 100 + 50)).collect();
    let windows = attempt(&busy).await.expect("the rest of the windows");
    let runs = runs();
    assert_eq!((windows.len(), runs.len()), (6, 7));
    assert_eq!(runs[2], runs[3], "it carries on where it stopped");
    let starts: std::collections::HashSet<_> = windows.iter().map(|w| w.start).collect();
    assert_eq!(starts.len(), 6);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_source_closes_before_ffmpeg_is_reaped_and_the_slot_after() {
    use crate::watch::sample_proxy::{Projection, Reader};
    use std::os::unix::fs::PermissionsExt;
    let film = Film::unreadable(None, &dialogue(41, 60)).await;
    let state = &film.state;
    // Writes its audio, closes stdout, then lingers until its input is refused.
    let script = film.root.path().join("ffmpeg");
    let body = r#"#!/bin/bash
[ "$1" = hang ] && exec sleep 60
port=${1#*127.0.0.1:}; port=${port%%/*}
head -c 1000 /dev/zero
exec 1>&-
for _ in $(seq 60); do
  (exec 3<>/dev/tcp/127.0.0.1/$port) 2>/dev/null || exit 0
  sleep 0.05
done
exit 1
"#;
    std::fs::write(&script, body).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    state
        .watch
        .set_ffmpeg_for_test(crate::watch::supervisor::FfmpegInfo {
            path: script,
            version: String::new(),
            supports_readrate_initial_burst: false,
        });
    let projection = || Projection {
        reader: Reader::new(&state.watch, &film.src, 1 << 30),
        prefix: Arc::default(),
        base: 0,
    };
    let slot = film.speech().slot().await;
    let mut stop = film.speech().stop_signal();
    let args = |url: &str| vec![url.to_owned()];
    let pcm = sample::decode(state, projection(), args, 1000, &mut stop, &slot).await;
    assert_eq!(
        pcm.map(|p| p.len()),
        Some(1000),
        "the grant outlived the audio"
    );

    // A job cancelled from outside: the child is still there, and so is its hold on the slot.
    let hang = |_: &str| vec!["hang".to_owned()];
    {
        let decode = sample::decode(state, projection(), hang, 1000, &mut stop, &slot);
        let cut = tokio::time::timeout(Duration::from_millis(300), decode).await;
        assert!(cut.is_err());
    }
    drop(slot);
    assert!(!film.speech().slot_free());
    let next = tokio::time::timeout(Duration::from_secs(5), film.speech().slot()).await;
    assert!(next.is_ok(), "reaped");
}

#[tokio::test]
async fn corrected_windows_overlap_whole_and_end_with_the_film() {
    use crate::preflight::mkv::subblocks::ExtractedSubEvent;
    let film = Film::unreadable(None, &dialogue(43, 60)).await;
    let index = two_track_index(&[10_000], &[0, 0]);
    let cue = |start_ms, end_ms, payload: &str| ExtractedSubEvent {
        start_ms,
        end_ms,
        payload: payload.into(),
    };
    // Two signs share their times, and one line crosses both windows' edges.
    let line = cue(87_000, 95_000, "Across the edge");
    let sign = cue(70_000, 72_000, "Sign B");
    let watch = &film.state.watch;
    watch.seed_sub_window("film", 3, 0, vec![]);
    let signs = vec![
        sign.clone(),
        cue(70_000, 72_000, "Sign A"),
        sign,
        line.clone(),
    ];
    watch.seed_sub_window("film", 3, 1, signs);
    watch.seed_sub_window("film", 3, 2, vec![line]);
    watch.seed_sub_window("film", 3, 3, vec![cue(196_000, 199_000, "The end")]);
    let vtt = async |from: Option<f64>, seg: Option<u32>| {
        let view = crate::watch::SubSource {
            source: &film.src,
            cue_index: &index,
        };
        let model = Some(Model {
            ratio: 1.,
            offset_ms: 1_000.,
        });
        crate::watch::routes::embedded_window_vtt(
            &film.state,
            view,
            0,
            Some(200.),
            0.,
            from,
            seg,
            0,
            model,
        )
        .await
        .unwrap()
    };
    let first = vtt(Some(0.), None).await;
    assert!(
        first.contains("NOTE velvet from=0.000 until=90.000 complete=0"),
        "{first}"
    );
    assert_eq!(first.matches("Sign B").count(), 1);
    let whole = "00:01:28.000 --> 00:01:36.000";
    let next = vtt(Some(89.), None).await;
    assert!(
        first.contains(whole) && next.contains(whole),
        "{first}\n{next}"
    );
    // An HLS segment stands alone, so its cues keep to it.
    let segment = vtt(None, Some(1)).await;
    assert!(segment.contains("00:01:28.000 --> 00:01:36.000"));
    let segment = vtt(None, Some(2)).await;
    assert!(!segment.contains("Across the edge"), "{segment}");

    assert!(
        vtt(Some(150.), None)
            .await
            .contains("from=150.000 until=200.000 complete=1")
    );
    for from in [199.9999, 200., 260.] {
        let end = vtt(Some(from), None).await;
        assert!(
            end.contains("NOTE velvet from=110.000 until=200.000 complete=1"),
            "{end}"
        );
        assert!(end.contains("The end"));
    }
}
