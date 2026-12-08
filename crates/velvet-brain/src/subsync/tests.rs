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
}

async fn serve_range(State(cdn): State<Cdn>, headers: HeaderMap) -> Response {
    cdn.hits.fetch_add(1, Ordering::SeqCst);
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
