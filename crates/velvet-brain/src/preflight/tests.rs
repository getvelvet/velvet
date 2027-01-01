use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use velvet_db::{CacheState, CacheStateRow};
use velvet_plugins::DebridCacheCheck;

#[tokio::test(start_paused = true)]
async fn settled_probe_skips_deferral_and_cancelled_play_never_stores_facts() {
    let root = tempfile::tempdir().unwrap();
    let db = velvet_db::VelvetDb::open(root.path().join("test.db"))
        .await
        .unwrap();
    let service = Arc::new(PreflightService::with_prober(Prober::for_local_testing()));
    let cache = Arc::new(crate::prefetch::PrefetchCoordinator::new());
    let settled_hash = "a".repeat(40);
    let waiting_hash = "b".repeat(40);
    let report = ProbeReport {
        facts: ContainerFacts {
            container: Container::Mkv,
            tracks_complete: true,
            cues: CuesState::Absent,
            ..ContainerFacts::default()
        },
        os_file_hash: None,
        windows: 1,
        elapsed: Duration::ZERO,
    };
    db.upsert_release_facts(&facts_row(&settled_hash, 0, &report))
        .await
        .unwrap();
    let job = |info_hash: String, attempt_id| ProbeJob {
        url: "http://127.0.0.1:9/fixture.mkv".into(),
        headers: Vec::new(),
        info_hash,
        file_key: 0,
        attempt_id,
        resolve_cache: cache.clone(),
        stored: None,
    };
    service
        .spawn_probe(db.clone(), job(settled_hash, None))
        .await;
    tokio::time::timeout(Duration::from_millis(100), async {
        while !service.probing.lock().unwrap().keys.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(service.probing.lock().unwrap().keys.is_empty());

    let attempt = service.register_attempt(&waiting_hash, 0, "fixture");
    service
        .spawn_probe(db.clone(), job(waiting_hash.clone(), Some(attempt.clone())))
        .await;
    assert_eq!(service.probing.lock().unwrap().keys.len(), 1);
    service.playback_probe_signal(&attempt, true);
    tokio::time::timeout(Duration::from_secs(1), async {
        while !service.probing.lock().unwrap().keys.is_empty() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        db.release_facts(&[(waiting_hash, 0)])
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test(start_paused = true)]
async fn background_budget_sheds_under_contention_while_preserving_foreground_reserve() {
    use crate::preflight::budget::{DebridBudgetPool, Priority};

    let pool = DebridBudgetPool::default();
    let now = tokio::time::Instant::now();
    let mut held = Vec::new();
    // Hold 4 permits (out of 6 total, leaving exactly the 2 foreground reserve permits).
    for _ in 0..4 {
        held.push(
            pool.acquire(&["realdebrid"], Priority::Background, 1.0, now)
                .await
                .expect("first 4 permits available"),
        );
    }
    // 5th background request must shed immediately to protect the 2 reserved permits.
    assert!(
        pool.acquire(&["realdebrid"], Priority::Background, 1.0, now)
            .await
            .is_err(),
        "background must shed when only reserved permits remain"
    );
    // Foreground interactive request still succeeds using reserved permits & tokens.
    let fg = pool
        .acquire(
            &["realdebrid"],
            Priority::Interactive,
            1.0,
            now + Duration::from_millis(50),
        )
        .await
        .expect("interactive foreground must succeed under background saturation");
    drop(fg);

    // Simulate upstream 429 cooldown: background sheds immediately without waiting.
    pool.penalize("realdebrid", Duration::from_secs(5));
    assert!(
        pool.acquire(&["realdebrid"], Priority::Background, 1.0, now)
            .await
            .is_err(),
        "background must shed immediately during 429 cooldown"
    );
    drop(held);
}

// ---------------------------------------------------------------------------
// A tiny EBML writer (8-byte sizes keep layouts easy to compute)
// ---------------------------------------------------------------------------

fn id_bytes(id: u32) -> Vec<u8> {
    let bytes = id.to_be_bytes();
    let skip = bytes.iter().position(|&b| b != 0).unwrap_or(3);
    bytes[skip..].to_vec()
}

fn size8(len: u64) -> [u8; 8] {
    let mut out = len.to_be_bytes();
    out[0] = 0x01;
    out
}

fn el(id: u32, body: &[u8]) -> Vec<u8> {
    let mut out = id_bytes(id);
    out.extend_from_slice(&size8(body.len() as u64));
    out.extend_from_slice(body);
    out
}

/// Element header only, declaring `len` payload bytes.
fn header_only(id: u32, len: u64) -> Vec<u8> {
    let mut out = id_bytes(id);
    out.extend_from_slice(&size8(len));
    out
}

fn uint(id: u32, value: u64) -> Vec<u8> {
    el(id, &value.to_be_bytes())
}

fn text(id: u32, value: &str) -> Vec<u8> {
    el(id, value.as_bytes())
}

fn cat(parts: &[Vec<u8>]) -> Vec<u8> {
    parts.concat()
}

const SEGMENT: u32 = 0x1853_8067;
const SEEK_HEAD: u32 = 0x114D_9B74;
const INFO: u32 = 0x1549_A966;
const TRACKS: u32 = 0x1654_AE6B;
const ATTACHMENTS: u32 = 0x1941_A469;
const CHAPTERS: u32 = 0x1043_A770;
const CUES: u32 = 0x1C53_BB6B;
const CLUSTER: u32 = 0x1F43_B675;

fn ebml_header() -> Vec<u8> {
    el(
        0x1A45_DFA3,
        &cat(&[
            uint(0x4286, 1),
            uint(0x42F7, 1),
            text(0x4282, "matroska"),
            uint(0x4287, 4),
            uint(0x4285, 2),
        ]),
    )
}

fn track(number: u64, kind: u64, codec: &str, extra: &[Vec<u8>]) -> Vec<u8> {
    let mut body = cat(&[
        uint(0xD7, number),
        uint(0x73C5, number),
        uint(0x83, kind),
        text(0x86, codec),
    ]);
    for part in extra {
        body.extend_from_slice(part);
    }
    el(0xAE, &body)
}

fn remux_tracks() -> Vec<u8> {
    el(
        TRACKS,
        &cat(&[
            track(
                1,
                1,
                "V_MPEGH/ISO/HEVC",
                &[el(0xE0, &cat(&[uint(0xB0, 3840), uint(0xBA, 2160)]))],
            ),
            track(
                2,
                2,
                "A_TRUEHD",
                &[text(0x22B59C, "eng"), el(0xE1, &uint(0x9F, 8))],
            ),
            track(
                3,
                2,
                "A_AC3",
                &[text(0x22B59C, "eng"), el(0xE1, &uint(0x9F, 6))],
            ),
            track(
                4,
                2,
                "A_AC3",
                &[
                    text(0x22B59C, "eng"),
                    text(0x536E, "Director's Commentary"),
                    el(0xE1, &uint(0x9F, 2)),
                ],
            ),
            track(5, 17, "S_TEXT/ASS", &[text(0x22B59C, "eng")]),
        ]),
    )
}

/// One `Seek` entry with an 8-byte position so the SeekHead size is fixed.
fn seek(target: u32, position: u64) -> Vec<u8> {
    el(
        0x4DBB,
        &cat(&[el(0x53AB, &id_bytes(target)), uint(0x53AC, position)]),
    )
}

struct Layout {
    bytes: Vec<u8>,
    attachments: Option<std::ops::Range<u64>>,
}

/// EBML + Segment { SeekHead, Info, Tracks, [Attachments], [Chapters], Cluster, Cues }.
fn mkv_file(attachment_payload: Option<u64>, ordered: bool) -> Layout {
    let info = el(
        INFO,
        &cat(&[
            uint(0x2AD7B1, 1_000_000),
            el(0x4489, &7_200_000.0f64.to_be_bytes()),
        ]),
    );
    let tracks = remux_tracks();
    let chapters = ordered.then(|| {
        el(
            CHAPTERS,
            &el(
                0x45B9,
                &cat(&[
                    uint(0x45DD, 1),
                    el(0xB6, &cat(&[uint(0x73C4, 7), uint(0x91, 0)])),
                ]),
            ),
        )
    });
    let cluster = el(CLUSTER, &vec![0u8; 200 * 1024]);
    let cues = el(CUES, &vec![0u8; 512]);
    let mut targets = vec![INFO, TRACKS, CUES];
    if attachment_payload.is_some() {
        targets.push(ATTACHMENTS);
    }
    if chapters.is_some() {
        targets.push(CHAPTERS);
    }
    let seek_head_len = el(
        SEEK_HEAD,
        &targets
            .iter()
            .map(|&t| seek(t, 0))
            .collect::<Vec<_>>()
            .concat(),
    )
    .len() as u64;
    let mut position = seek_head_len;
    let mut positions = HashMap::new();
    positions.insert(INFO, position);
    position += info.len() as u64;
    positions.insert(TRACKS, position);
    position += tracks.len() as u64;
    let attachments = attachment_payload.map(|len| {
        positions.insert(ATTACHMENTS, position);
        let start = position;
        position += header_only(ATTACHMENTS, len).len() as u64 + len;
        start..position
    });
    if let Some(chapters) = &chapters {
        positions.insert(CHAPTERS, position);
        position += chapters.len() as u64;
    }
    position += cluster.len() as u64;
    positions.insert(CUES, position);
    let seek_head = el(
        SEEK_HEAD,
        &targets
            .iter()
            .map(|&t| seek(t, positions[&t]))
            .collect::<Vec<_>>()
            .concat(),
    );
    let mut segment = cat(&[seek_head, info, tracks]);
    if let Some(len) = attachment_payload {
        segment.extend_from_slice(&header_only(ATTACHMENTS, len));
        segment.resize(segment.len() + len as usize, 0xAA);
    }
    if let Some(chapters) = chapters {
        segment.extend_from_slice(&chapters);
    }
    segment.extend_from_slice(&cluster);
    segment.extend_from_slice(&cues);
    let head = ebml_header();
    let segment_data_start = (head.len() + id_bytes(SEGMENT).len() + 8) as u64;
    let bytes = cat(&[head, el(SEGMENT, &segment)]);
    let attachments =
        attachments.map(|r| (r.start + segment_data_start)..(r.end + segment_data_start));
    Layout { bytes, attachments }
}

// ---------------------------------------------------------------------------
// A Range-honouring local CDN
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct Cdn {
    bytes: Arc<Vec<u8>>,
    honour_range: bool,
    requests: Arc<Mutex<Vec<(u64, u64)>>>,
    hits: Arc<AtomicUsize>,
}

async fn serve(State(cdn): State<Cdn>, headers: HeaderMap) -> Response {
    cdn.hits.fetch_add(1, Ordering::SeqCst);
    let total = cdn.bytes.len() as u64;
    let range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("bytes="))
        .and_then(|v| v.split_once('-'))
        .and_then(|(a, b)| Some((a.parse::<u64>().ok()?, b.parse::<u64>().ok()?)));
    match range {
        Some((a, b)) if cdn.honour_range && a < total => {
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
        _ => (StatusCode::OK, cdn.bytes.as_ref().clone()).into_response(),
    }
}

async fn cdn(bytes: Vec<u8>, honour_range: bool) -> (String, Cdn) {
    let cdn = Cdn {
        bytes: Arc::new(bytes),
        honour_range,
        requests: Arc::new(Mutex::new(Vec::new())),
        hits: Arc::new(AtomicUsize::new(0)),
    };
    let app = axum::Router::new()
        .route("/file.mkv", axum::routing::get(serve))
        .with_state(cdn.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}/file.mkv"), cdn)
}

fn reference_oshash(bytes: &[u8]) -> String {
    let size = bytes.len() as u64;
    let mut hash = size;
    for chunk in bytes[..65_536]
        .chunks(8)
        .chain(bytes[bytes.len() - 65_536..].chunks(8))
    {
        hash = hash.wrapping_add(u64::from_le_bytes(chunk.try_into().unwrap()));
    }
    format!("{hash:016x}")
}

#[tokio::test]
async fn probes_a_remux_in_one_round_trip_plus_the_hash_tail() {
    let file = mkv_file(None, false);
    let expected_hash = reference_oshash(&file.bytes);
    let (url, cdn) = cdn(file.bytes.clone(), true).await;
    let report = Prober::for_local_testing().probe(&url, &[]).await.unwrap();
    let facts = &report.facts;
    assert_eq!(facts.container, Container::Mkv);
    assert_eq!(facts.vcodec, Some(VideoCodec::Hevc));
    assert_eq!((facts.width, facts.height), (Some(3840), Some(2160)));
    assert_eq!(facts.cues, CuesState::Present);
    assert_eq!(facts.duration_ms, Some(7_200_000));
    assert_eq!(facts.size_bytes, Some(file.bytes.len() as u64));
    let codecs: Vec<_> = facts
        .audio_tracks
        .iter()
        .map(|t| (t.codec, t.channels))
        .collect();
    assert_eq!(
        codecs,
        [
            (AudioCodec::TrueHd, Some(8)),
            (AudioCodec::Ac3, Some(6)),
            (AudioCodec::Ac3, Some(2))
        ]
    );
    assert!(facts.audio_tracks[2].is_commentary);
    assert_eq!(report.os_file_hash.as_deref(), Some(expected_hash.as_str()));
    // Head + tail only: Tracks fit in the first 64 KiB and Cues were never fetched.
    assert_eq!(report.windows, 2);
    let requests = cdn.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2, "{requests:?}");
}

#[tokio::test]
async fn jumps_over_eleven_megabytes_of_font_attachments_without_reading_them() {
    // One Pace: 11.35 MB of ASS fonts, Chapters behind them.
    let file = mkv_file(Some(11_350_000), true);
    let attachments = file.attachments.clone().unwrap();
    let (url, cdn) = cdn(file.bytes, true).await;
    let report = Prober::for_local_testing().probe(&url, &[]).await.unwrap();
    assert!(report.facts.has_font_attachments);
    assert!(report.facts.attachment_bytes >= 11_350_000);
    assert!(report.facts.has_ordered_chapters);
    let requests = cdn.requests.lock().unwrap().clone();
    // Only the unavoidable head window may overlap the fonts.
    for &(a, b) in requests.iter().filter(|&&(a, _)| a != 0) {
        let overlap = a.max(attachments.start)..(b + 1).min(attachments.end);
        assert!(
            overlap.is_empty(),
            "fetched attachment payload {a}-{b}: {requests:?}"
        );
    }
    let fetched: u64 = requests.iter().map(|&(a, b)| b - a + 1).sum();
    assert!(
        fetched < 512 * 1024,
        "fetched {fetched} bytes: {requests:?}"
    );
}

#[tokio::test]
async fn a_server_that_ignores_range_still_yields_head_facts_but_no_hash() {
    let file = mkv_file(None, false);
    let (url, cdn) = cdn(file.bytes, false).await;
    let report = Prober::for_local_testing().probe(&url, &[]).await.unwrap();
    assert_eq!(report.facts.vcodec, Some(VideoCodec::Hevc));
    assert_eq!(report.os_file_hash, None);
    assert_eq!(cdn.hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn production_prober_refuses_private_and_plain_http_urls() {
    let prober = Prober::new().unwrap();
    for url in [
        "http://127.0.0.1/file.mkv",
        "https://192.168.1.10/file.mkv",
        "https://localhost/file.mkv",
    ] {
        assert!(prober.probe(url, &[]).await.is_err(), "{url}");
    }
}

#[tokio::test]
async fn unknown_containers_degrade_without_failing() {
    let (url, _) = cdn(vec![0x55; 200 * 1024], true).await;
    let report = Prober::for_local_testing().probe(&url, &[]).await.unwrap();
    assert_eq!(report.facts.container, Container::Unknown);
}

#[test]
fn content_range_and_sniffing_are_strict() {
    assert_eq!(
        parse_content_range("bytes 0-65535/1000000"),
        Some((0, 65_535, Some(1_000_000)))
    );
    assert_eq!(parse_content_range("bytes 10-20/*"), Some((10, 20, None)));
    for bad in [
        "bytes 20-10/100",
        "bytes 0-100/100",
        "items 0-1/2",
        "bytes 0-1",
        "bytes a-b/c",
    ] {
        assert_eq!(parse_content_range(bad), None, "{bad}");
    }
    assert_eq!(sniff(&[0x1A, 0x45, 0xDF, 0xA3, 0, 0]), Container::Mkv);
    assert_eq!(sniff(b"\0\0\0\x20ftypisom"), Container::Mp4);
    assert_eq!(sniff(b"RIFF\0\0\0\0AVI LIST"), Container::Avi);
    let mut ts = vec![0u8; 400];
    ts[0] = 0x47;
    ts[188] = 0x47;
    ts[376] = 0x47;
    assert_eq!(sniff(&ts), Container::Ts);
    assert_eq!(sniff(b"hello"), Container::Unknown);
}

#[test]
fn file_keys_are_canonical_and_never_collide_across_episodes() {
    assert_eq!(file_key(MediaKind::Movie, Some(3), None, None), 3);
    assert_eq!(file_key(MediaKind::Movie, None, None, None), -1);
    assert_eq!(
        file_key(MediaKind::Series, None, Some(1), Some(2)),
        -(EPISODE_KEY_BASE + 65_538)
    );
    // Every (u16 season, u16 episode) pair is distinct.
    assert_ne!(
        file_key(MediaKind::Series, None, Some(0), Some(10_000)),
        file_key(MediaKind::Series, None, Some(1), Some(0))
    );
    assert!(file_key(MediaKind::Series, None, Some(u16::MAX), Some(u16::MAX)) < -EPISODE_KEY_BASE);
    assert_ne!(
        file_key(MediaKind::Anime, None, Some(1), Some(2)),
        file_key(MediaKind::Anime, None, Some(1), Some(3))
    );
    assert_eq!(file_key(MediaKind::Series, Some(7), Some(1), Some(2)), 7);
    assert_eq!(
        normalized_basename("/a/B/Show.S01E02.MKV").as_deref(),
        Some("show.s01e02.mkv")
    );
    assert!(peer_on_lan("192.168.1.20".parse().unwrap()));
    assert!(
        !peer_on_lan("127.0.0.1".parse().unwrap()),
        "loopback is a proxy"
    );
    assert!(!peer_on_lan("::1".parse().unwrap()));
    assert!(
        !peer_on_lan("100.101.102.103".parse().unwrap()),
        "Tailscale may be remote"
    );
    assert!(!peer_on_lan("8.8.8.8".parse().unwrap()));
}

#[test]
fn resolution_tiers_use_both_dimensions() {
    assert_eq!(resolution_tier(Some(3840), Some(1600)), 2160);
    assert_eq!(resolution_tier(Some(1920), Some(1088)), 1080);
    assert_eq!(resolution_tier(Some(1920), Some(800)), 1080);
    assert_eq!(resolution_tier(Some(1280), Some(536)), 720);
    assert_eq!(resolution_tier(Some(720), Some(576)), 576);
    assert_eq!(resolution_tier(Some(640), Some(480)), 480);
    assert_eq!(resolution_tier(None, None), 0);
}

fn row_with(audio: &[AudioTrackJson], subs: &[SubTrackJson]) -> ReleaseFactsRow {
    ReleaseFactsRow {
        info_hash: "a".repeat(40),
        file_idx: 0,
        container: "mkv".into(),
        duration_ms: Some(1_440_000),
        vcodec: Some("hevc".into()),
        width: Some(1920),
        height: Some(1080),
        bit_depth: Some(10),
        fps_num: Some(24_000),
        fps_den: Some(1_001),
        hdr: None,
        dv_profile: None,
        dv_bl_compat: None,
        dv_has_el: false,
        has_cues: 1,
        has_font_attachments: true,
        attachment_bytes: 11_350_000,
        has_ordered_chapters: false,
        os_file_hash: None,
        size_bytes: Some(1_400_000_000),
        audio_tracks_json: serde_json::to_string(audio).unwrap(),
        sub_tracks_json: serde_json::to_string(subs).unwrap(),
        evidence: EVIDENCE_TRACKS_COMPLETE,
        probed_at: Utc::now(),
    }
}

fn audio(
    idx: u32,
    codec: &str,
    channels: u8,
    lang: Option<&str>,
    commentary: bool,
) -> AudioTrackJson {
    AudioTrackJson {
        track_idx: idx,
        codec: codec.into(),
        channels: Some(channels),
        lang: lang.map(str::to_owned),
        title: None,
        is_default: idx == 1,
        is_commentary: commentary,
    }
}

fn sub(idx: u32, codec: &str, lang: &str, forced: bool) -> SubTrackJson {
    SubTrackJson {
        track_idx: idx,
        codec: codec.into(),
        lang: Some(lang.into()),
        title: None,
        is_default: false,
        is_forced: forced,
        is_sdh: false,
    }
}

#[test]
fn truth_counts_only_tracks_the_viewer_hears() {
    let langs = TrackLanguages {
        subtitle: "en".into(),
        audio: None,
        original: Some("en".into()),
    };
    // Commentary AC-3 cannot rescue a TrueHD-only remux on optical.
    let remux = row_with(
        &[
            audio(1, "truehd", 8, Some("eng"), false),
            audio(2, "ac3", 2, Some("eng"), true),
        ],
        &[],
    );
    let truth = truth_from_facts(&remux, &langs, MediaKind::Movie, true);
    assert_eq!(truth.audio_codec_mask, AUDIO_TRUEHD);
    // A Spanish AC-3 track does not help an English viewer either...
    let dub = row_with(
        &[
            audio(1, "truehd", 8, Some("eng"), false),
            audio(2, "ac3", 6, Some("es-419"), false),
        ],
        &[],
    );
    assert_eq!(
        truth_from_facts(&dub, &langs, MediaKind::Movie, true).audio_codec_mask,
        AUDIO_TRUEHD
    );
    // ...and the TV picks the English track, so an untagged AC-3 beside it
    // does not count either...
    let untagged = row_with(
        &[
            audio(1, "truehd", 8, Some("eng"), false),
            audio(2, "ac3", 6, None, false),
        ],
        &[],
    );
    assert_eq!(
        truth_from_facts(&untagged, &langs, MediaKind::Movie, true).audio_codec_mask,
        AUDIO_TRUEHD
    );
    // ...but an English AC-3 track does (the Optical Remux Paradox).
    let core = row_with(
        &[
            audio(1, "truehd", 8, Some("eng"), false),
            audio(2, "ac3", 6, Some("eng"), false),
        ],
        &[],
    );
    let truth = truth_from_facts(&core, &langs, MediaKind::Movie, true);
    assert_eq!(truth.audio_codec_mask, AUDIO_TRUEHD | AUDIO_AC3);
    assert_eq!(
        (
            truth.optical_channels,
            truth.best_channels,
            truth.lossless_channels
        ),
        (6, 8, 8)
    );
    // Multichannel PCM is lossless (not S/PDIF optical-native); only stereo/mono PCM carries optical.
    let pcm_multi = row_with(&[audio(1, "pcm", 6, Some("eng"), false)], &[]);
    let pcm_multi_truth = truth_from_facts(&pcm_multi, &langs, MediaKind::Movie, true);
    assert_eq!(
        (
            pcm_multi_truth.optical_channels,
            pcm_multi_truth.lossless_channels
        ),
        (0, 6)
    );
    let pcm_stereo = row_with(&[audio(1, "pcm", 2, Some("eng"), false)], &[]);
    let pcm_stereo_truth = truth_from_facts(&pcm_stereo, &langs, MediaKind::Movie, true);
    assert_eq!(
        (
            pcm_stereo_truth.optical_channels,
            pcm_stereo_truth.lossless_channels
        ),
        (2, 2)
    );
    assert_eq!(
        (truth.channels_by_codec[1], truth.channels_by_codec[5]),
        (6, 8),
        "AC-3 and TrueHD keep their own channels"
    );
    assert_eq!(truth.verified_size_bytes, 1_400_000_000);
    assert_eq!(truth.height, 1080);
    assert_eq!(truth.hdr, None, "no colour evidence stays unknown");
    // A pack-agnostic row never vouches for size.
    assert_eq!(
        truth_from_facts(&core, &langs, MediaKind::Movie, false).verified_size_bytes,
        0
    );
}

#[test]
fn anime_truth_reads_signs_songs_dual_audio_and_styled_subtitles() {
    let langs = TrackLanguages {
        subtitle: "en".into(),
        audio: None,
        original: Some("ja".into()),
    };
    let row = row_with(
        &[
            audio(1, "flac", 2, Some("jpn"), false),
            audio(2, "aac", 2, Some("eng"), false),
        ],
        &[
            sub(3, "ass", "eng", true),
            sub(4, "ass", "eng", false),
            sub(5, "srt", "pt-BR", false),
        ],
    );
    let truth = truth_from_facts(&row, &langs, MediaKind::Anime, true);
    assert!(truth.has_target_sub && truth.has_styled_sub && truth.has_signs_songs);
    assert!(truth.has_target_audio && truth.has_dual_audio);
    // Sub rooms hear the original language: the English dub is not eligible.
    assert_eq!(truth.audio_codec_mask, AUDIO_FLAC);
    assert!(truth.has_stereo_audio);
    // Signs & Songs alone are not dialogue subtitles.
    let signs_only = row_with(
        &[audio(1, "flac", 2, Some("jpn"), false)],
        &[sub(3, "ass", "eng", true)],
    );
    let truth = truth_from_facts(&signs_only, &langs, MediaKind::Anime, true);
    assert!(!truth.has_target_sub && truth.has_signs_songs);
    // Dub rooms chose a dub language, so the TV plays the dub.
    let dub_langs = TrackLanguages {
        audio: Some("en".into()),
        ..langs.clone()
    };
    let dub = truth_from_facts(&row, &dub_langs, MediaKind::Anime, true);
    assert_eq!(dub.audio_codec_mask, AUDIO_AAC);
}

#[test]
fn facts_rows_store_unknown_hdr_as_null() {
    let report = ProbeReport {
        facts: ContainerFacts {
            container: Container::Mkv,
            hdr: HdrFormat::Sdr,
            hdr_evidence: false,
            tracks_complete: true,
            ..ContainerFacts::default()
        },
        os_file_hash: Some("0123456789abcdef".into()),
        windows: 1,
        elapsed: Duration::ZERO,
    };
    let row = facts_row(
        "ABCDEF0123456789ABCDEF0123456789ABCDEF01",
        -1_000_065_538,
        &report,
    );
    assert_eq!(row.info_hash, "abcdef0123456789abcdef0123456789abcdef01");
    assert_eq!(row.hdr, None);
    assert_eq!(row.has_cues, -1);
    assert_eq!(row.evidence, EVIDENCE_TRACKS_COMPLETE);
    assert_eq!(row.file_idx, -1_000_065_538);
    let verified = ProbeReport {
        facts: ContainerFacts {
            hdr_evidence: true,
            ..report.facts.clone()
        },
        ..report
    };
    assert_eq!(facts_row("a", 0, &verified).hdr.as_deref(), Some("sdr"));
}

// ---------------------------------------------------------------------------
// Cache oracle and shared resolves
// ---------------------------------------------------------------------------

fn cache_row(provider: &str, hash: &str, state: CacheState) -> CacheStateRow {
    let now = Utc::now();
    CacheStateRow {
        provider_id: provider.into(),
        info_hash: hash.into(),
        state,
        observed_at: now,
        expires_at: now + chrono::Duration::hours(1),
    }
}

#[test]
fn cache_plan_answers_from_fresh_rows_and_asks_about_the_rest() {
    let providers = vec!["realdebrid".to_string(), "premiumize".to_string()];
    let hashes: Vec<String> = ["a", "b", "c", "d"].iter().map(|h| h.repeat(40)).collect();
    let fresh = vec![
        cache_row("premiumize", &hashes[0], CacheState::Ready),
        cache_row("realdebrid", &hashes[0], CacheState::Ready),
        cache_row("realdebrid", &hashes[1], CacheState::Unavailable),
        cache_row("premiumize", &hashes[1], CacheState::Unavailable),
        cache_row("realdebrid", &hashes[2], CacheState::Unavailable),
        cache_row("alldebrid", &hashes[3], CacheState::Ready),
    ];
    let plan = oracle::plan(&hashes, &providers, &fresh);
    assert_eq!(
        plan.cached.get(&hashes[0]).map(String::as_str),
        Some("realdebrid"),
        "load order wins"
    );
    assert!(plan.known_uncached.contains(&hashes[1]));
    // One provider still unknown, and a provider that is no longer configured.
    assert_eq!(plan.ask, vec![hashes[2].clone(), hashes[3].clone()]);
}

#[test]
fn only_positive_cache_answers_are_stored() {
    use velvet_plugins::{CacheAnswer, DebridFailure};
    let now = Utc::now();
    let hashes: Vec<String> = ["a", "b"].iter().map(|h| h.repeat(40)).collect();
    // v1 booleans arrive as Ready / Unknown: a `false` is never a miss.
    let check = DebridCacheCheck {
        hashes: hashes.clone(),
        originals: HashMap::new(),
        outcomes: vec![
            (
                "realdebrid".into(),
                Ok(vec![CacheAnswer::Unknown, CacheAnswer::Unknown]),
            ),
            (
                "premiumize".into(),
                Ok(vec![CacheAnswer::Ready, CacheAnswer::Unknown]),
            ),
            (
                "torbox".into(),
                Err(DebridFailure::Upstream("HTTP 429".into())),
            ),
        ],
        meters: Vec::new(),
    };
    let (found, rows) = oracle::absorb(&check, now);
    assert_eq!(
        found.get(&hashes[0]).map(String::as_str),
        Some("premiumize")
    );
    assert!(!found.contains_key(&hashes[1]));
    // A boolean `false` can hide a rate-limited chunk, so it is never stored.
    let stored: Vec<_> = rows
        .iter()
        .map(|r| (r.provider_id.as_str(), r.info_hash == hashes[0], r.state))
        .collect();
    assert_eq!(stored, [("premiumize", true, CacheState::Ready)]);
    assert!(rows[0].expires_at - now >= chrono::Duration::hours(6) - chrono::Duration::seconds(1));
    assert_eq!(oracle::check_cost(1), 1.0);
    assert_eq!(oracle::check_cost(500), 10.0);
}

#[test]
fn typed_unavailable_answers_are_stored_as_short_lived_misses() {
    use velvet_plugins::CacheAnswer;
    let now = Utc::now();
    let hashes: Vec<String> = ["a", "b", "c"].iter().map(|h| h.repeat(40)).collect();
    let check = DebridCacheCheck {
        hashes: hashes.clone(),
        originals: HashMap::new(),
        outcomes: vec![(
            "premiumize".into(),
            Ok(vec![
                CacheAnswer::Ready,
                CacheAnswer::Unavailable,
                CacheAnswer::Pending,
            ]),
        )],
        meters: Vec::new(),
    };
    let (found, rows) = oracle::absorb(&check, now);
    assert_eq!(found.len(), 1);
    let stored: Vec<_> = rows
        .iter()
        .map(|r| (r.info_hash.clone(), r.state))
        .collect();
    assert_eq!(
        stored,
        [
            (hashes[0].clone(), CacheState::Ready),
            (hashes[1].clone(), CacheState::Unavailable)
        ],
        "pending proves nothing"
    );
    let ttl = rows[1].expires_at - now;
    assert!(ttl <= chrono::Duration::minutes(30) && ttl >= chrono::Duration::minutes(29));
    let mut limited = check;
    limited.meters.push((
        "premiumize".into(),
        velvet_plugins::MeterSnapshot {
            requests: 1,
            rate_limited: true,
            ..Default::default()
        },
    ));
    let (found, rows) = oracle::absorb(&limited, now);
    assert!(
        found.is_empty() && rows.is_empty(),
        "a limit on the first request leaves no answered chunks"
    );
}

#[test]
fn failed_fetch_is_never_a_cache_miss_and_does_not_hide_a_sibling_hit() {
    use velvet_plugins::{CacheAnswer, FetchFailure, MeterSnapshot};
    let hash = "a".repeat(40);
    for cause in [
        FetchFailure::Timeout,
        FetchFailure::Transport,
        FetchFailure::Http(403),
        FetchFailure::Malformed,
    ] {
        let check = DebridCacheCheck {
            hashes: vec![hash.clone()],
            outcomes: vec![
                ("realdebrid".into(), Ok(vec![CacheAnswer::Unavailable])),
                ("torbox".into(), Ok(vec![CacheAnswer::Ready])),
            ],
            meters: vec![(
                "realdebrid".into(),
                MeterSnapshot {
                    requests: 1,
                    failure: Some(cause),
                    ..Default::default()
                },
            )],
            ..Default::default()
        };
        let (found, rows) = oracle::absorb(&check, Utc::now());
        assert_eq!(found[&hash], "torbox");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].provider_id, "torbox");
    }
}

#[test]
fn a_late_cache_limit_keeps_hits_but_only_clean_providers_can_report_losses() {
    use velvet_plugins::{CacheAnswer, MeterSnapshot};
    // Match the plugin_host fixtures: the guest stops at a 429, or the
    // host refuses its third chunk after a 503 with Retry-After.
    for (count, refused, wait) in [(50, 0, 20), (120, 1, 600)] {
        let hashes: Vec<_> = (1..=count).map(|i| format!("{i:040x}")).collect();
        let mut partial = vec![CacheAnswer::Unknown; count];
        partial[..40].fill(CacheAnswer::Ready);
        // Even a guest claiming a miss cannot withdraw a source in this batch.
        partial[40] = CacheAnswer::Unavailable;
        let mut clean = vec![CacheAnswer::Unknown; count];
        clean[41] = CacheAnswer::Unavailable;
        let meter = MeterSnapshot {
            requests: 2,
            rate_limited: true,
            retry_after: Some(Duration::from_secs(wait)),
            refused,
            ..Default::default()
        };
        let check = DebridCacheCheck {
            hashes: hashes.clone(),
            outcomes: vec![
                ("realdebrid".into(), Ok(partial)),
                ("torbox".into(), Ok(clean)),
            ],
            meters: vec![("realdebrid".into(), meter)],
            ..Default::default()
        };
        let (found, rows) = oracle::absorb(&check, Utc::now());
        assert_eq!(found.len(), 40);
        assert!(hashes[..40].iter().all(|h| found[h] == "realdebrid"));
        assert_eq!(rows.len(), 41);
        assert_eq!(
            oracle::unavailable_sources(&rows),
            [("torbox".into(), hashes[41].clone())].into()
        );
        let plan = oracle::plan(&hashes, &["realdebrid".into()], &rows);
        assert_eq!(plan.cached, found);
        assert_eq!(plan.ask, hashes[40..]);
    }
}

#[test]
fn each_provider_is_only_asked_what_it_has_no_fresh_answer_for() {
    let now = Utc::now();
    let hashes: Vec<String> = ["a", "b"].iter().map(|h| h.repeat(40)).collect();
    let row = |provider: &str, hash: &str, state| CacheStateRow {
        provider_id: provider.into(),
        info_hash: hash.into(),
        state,
        observed_at: now,
        expires_at: now + chrono::Duration::minutes(30),
    };
    let fresh = vec![
        row("premiumize", &hashes[0], CacheState::Unavailable),
        row("realdebrid", &hashes[1], CacheState::Unknown),
    ];
    assert_eq!(
        oracle::asks_for("premiumize", &hashes, &fresh),
        vec![hashes[1].clone()]
    );
    assert_eq!(
        oracle::asks_for("realdebrid", &hashes, &fresh),
        hashes,
        "unknown markers never satisfy an ask"
    );
}

#[test]
fn torrents_from_the_tmdb_retry_are_played_at_tmdb_numbering() {
    let preflight = PreflightService::with_prober(Prober::new().unwrap());
    let hash = "a".repeat(40);
    assert!(!preflight.is_tmdb_numbered("anime:1429", 1, 30, &hash));
    preflight.note_tmdb_numbered("anime:1429", 1, 30, &hash.to_uppercase());
    assert!(
        preflight.is_tmdb_numbered("anime:1429", 1, 30, &hash),
        "spelling-insensitive"
    );
    assert!(
        !preflight.is_tmdb_numbered("anime:1429", 2, 5, &hash),
        "only at the TMDb coordinates it was found for"
    );
    assert!(!preflight.is_tmdb_numbered("anime:9", 1, 30, &hash));
    // A later IMDb-numbered find of the same torrent retires the mark.
    preflight.forget_tmdb_numbered("anime:1429", 1, 30, &hash);
    assert!(!preflight.is_tmdb_numbered("anime:1429", 1, 30, &hash));
    preflight.note_tmdb_numbered("anime:1429", 1, 30, &hash);
    // Hex and base32 spellings of one torrent share a mark.
    let hex = "61065ea115b7cc3e8db9fb5ab1f6f327f08bd1c9";
    let base32 = "medf5iivw7gd5dnz7nnld5xte7yixuoj";
    assert_eq!(
        velvet_plugins::canonical_info_hash(base32).as_deref(),
        Some(hex)
    );
    preflight.note_tmdb_numbered("anime:1429", 1, 30, base32);
    assert!(preflight.is_tmdb_numbered("anime:1429", 1, 30, hex));
    preflight.forget_tmdb_numbered("anime:1429", 1, 30, hex);
    assert!(
        !preflight.is_tmdb_numbered("anime:1429", 1, 30, base32),
        "an IMDb find under the other spelling clears it"
    );
    // Noting a mark again makes it the newest: a refreshed mark survives a
    // full turnover of newer ones.
    preflight.note_tmdb_numbered("anime:1429", 1, 30, &hash);
    for i in 0..TMDB_NUMBERED_CAPACITY as u32 - 1 {
        preflight.note_tmdb_numbered("anime:7", 1, 1, &format!("{i:040x}"));
    }
    preflight.note_tmdb_numbered("anime:1429", 1, 30, &hash);
    preflight.note_tmdb_numbered("anime:7", 2, 2, &"f".repeat(40));
    assert!(
        preflight.is_tmdb_numbered("anime:1429", 1, 30, &hash),
        "refreshed, so not the oldest"
    );
    // A large result set keeps every mark (several resolves' worth).
    for i in 0..2_000u32 {
        preflight.note_tmdb_numbered("anime:1429", 1, 30, &format!("{i:040x}"));
    }
    assert!(preflight.is_tmdb_numbered("anime:1429", 1, 30, &hash));
    assert!(preflight.is_tmdb_numbered("anime:1429", 1, 30, &format!("{:040x}", 0)));
}

#[test]
fn a_cleared_mark_never_displaces_a_live_one_and_the_queue_stays_compact() {
    const CAP: usize = 4;
    let mut marks = Marks::default();
    for key in ["a", "b", "c", "d"] {
        marks.note(key.into(), true, CAP);
    }
    marks.note("x".into(), true, CAP); // evicts "a"
    // Repeated IMDb finds of "x" clear it without keeping it resident.
    for _ in 0..3 {
        marks.forget("x");
    }
    assert_eq!(marks.get("x"), None);
    marks.note("e".into(), true, CAP);
    for key in ["b", "c", "d", "e"] {
        assert_eq!(marks.get(key), Some(true), "{key} is live and fits");
    }
    assert_eq!(marks.get("a"), None);
    // Refreshing one mark many times compacts the queue, evicting nothing.
    for _ in 0..100 {
        marks.note("e".into(), true, CAP);
    }
    assert!(marks.order.len() <= 2 * CAP, "queue {}", marks.order.len());
    assert!(marks.map.len() <= CAP);
    for key in ["b", "c", "d", "e"] {
        assert_eq!(marks.get(key), Some(true));
    }
    // The oldest live mark is still the next to go.
    marks.note("f".into(), true, CAP);
    assert_eq!(marks.get("b"), None);
    assert_eq!(marks.get("e"), Some(true));
}

fn playback(url: &str) -> velvet_plugins::ResolvedPlayback {
    velvet_plugins::ResolvedPlayback::direct(url.into(), Vec::new(), None, None, None, None, false)
}

#[tokio::test]
async fn a_loss_forgets_all_matching_selectors_but_not_other_suppliers_or_active_callers() {
    let (_dir, state) = crate::season::radar::tests::brain().await;
    let generation = state.plugins.provider_generation();
    let memo = &state.preflight.memo;
    let key = |provider: &str, selector| {
        (
            Some(provider.to_owned()),
            "a".repeat(32),
            selector,
            true,
            generation,
        )
    };
    let exact = key(
        "torbox",
        velvet_plugins::FileSelector::Exact {
            file_idx: Some(2),
            provider_file_id: None,
            file_path: None,
            byte_length: Some(42),
        },
    );
    let usual = key("torbox", velvet_plugins::FileSelector::Best(None));
    let backup = key("other", velvet_plugins::FileSelector::Best(None));
    memo.publish(exact.clone(), playback("old"));
    memo.publish(backup.clone(), playback("backup"));
    let (start, started) = tokio::sync::oneshot::channel();
    let (resume, wait) = tokio::sync::oneshot::channel();
    let mut active = std::pin::pin!(memo.resolve(usual.clone(), move || async move {
        start.send(()).unwrap();
        wait.await.unwrap();
        Ok(playback("active"))
    }));
    tokio::select! {
        _ = &mut active => panic!("the provider is still running"),
        result = started => result.unwrap(),
    }
    let lost = [("torbox".to_owned(), "0".repeat(40))].into();
    oracle::forget_sources(&state, generation.wrapping_add(1), &lost);
    let next = || async { Ok(playback("new")) };
    assert_eq!(
        memo.resolve(exact.clone(), next)
            .await
            .unwrap()
            .direct_url()
            .unwrap(),
        "old"
    );
    oracle::forget_sources(&state, generation, &lost);
    resume.send(()).unwrap();
    assert_eq!(active.await.unwrap().direct_url().unwrap(), "active");
    assert_eq!(
        memo.resolve(usual, next)
            .await
            .unwrap()
            .direct_url()
            .unwrap(),
        "new"
    );
    assert_eq!(
        memo.resolve(exact, next)
            .await
            .unwrap()
            .direct_url()
            .unwrap(),
        "new"
    );
    assert_eq!(
        memo.resolve(backup, next)
            .await
            .unwrap()
            .direct_url()
            .unwrap(),
        "backup"
    );
}

#[tokio::test]
async fn identical_plays_share_one_resolve_and_errors_are_not_memoized() {
    let memo = oracle::ResolveMemo::default();
    let calls = Arc::new(AtomicUsize::new(0));
    let key: oracle::ResolveKey = (
        Some("realdebrid".into()),
        "a".repeat(40),
        velvet_plugins::FileSelector::Best(Some(0)),
        true,
        0,
    );
    let run = |calls: Arc<AtomicUsize>| async move {
        calls.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(30)).await;
        Ok(playback("https://cdn.example/a.mkv"))
    };
    let (a, b) = tokio::join!(
        memo.resolve(key.clone(), || run(calls.clone())),
        memo.resolve(key.clone(), || run(calls.clone())),
    );
    assert_eq!(a.unwrap().direct_url(), b.unwrap().direct_url());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    // A finished resolve is reused.
    memo.resolve(key.clone(), || run(calls.clone()))
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let failing: oracle::ResolveKey = (
        None,
        "b".repeat(40),
        velvet_plugins::FileSelector::heuristic(None, Some(1), Some(2)),
        true,
        0,
    );
    let attempts = Arc::new(AtomicUsize::new(0));
    for _ in 0..2 {
        let attempts = attempts.clone();
        let result = memo
            .resolve(failing.clone(), move || async move {
                attempts.fetch_add(1, Ordering::SeqCst);
                Err::<velvet_plugins::ResolvedPlayback, _>("not cached".to_string())
            })
            .await;
        assert!(result.is_err());
    }
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    memo.clear();
    memo.resolve(key, || run(calls.clone())).await.unwrap();
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "cleared after a credential change"
    );
}

#[test]
fn playback_attempts_record_exactly_one_outcome() {
    let service = PreflightService::with_prober(Prober::for_local_testing());
    let id = service.register_attempt("ABC", 4, "AFTDCT31");
    let attempt = service.claim_attempt(&id).unwrap();
    assert_eq!(
        (
            attempt.info_hash.as_str(),
            attempt.file_key,
            attempt.device_model.as_str()
        ),
        ("abc", 4, "AFTDCT31")
    );
    assert!(
        service.claim_attempt(&id).is_none(),
        "a retry never double-counts"
    );
    assert!(service.claim_attempt("unknown").is_none());
    service.remember_filename("/x/Show.S01E02.mkv", "DEF", -1_000_065_538);
    assert_eq!(
        service.release_for_filename("show.s01e02.MKV"),
        Some(("def".into(), -1_000_065_538))
    );
}

#[test]
fn the_viewers_language_decides_which_tracks_count() {
    // Preferred English TrueHD beside an original-language (French) AC-3 track:
    // the TV plays the English track, so optical-native must not be claimed.
    let langs = TrackLanguages {
        subtitle: "en".into(),
        audio: Some("en".into()),
        original: Some("fr".into()),
    };
    let row = row_with(
        &[
            audio(1, "truehd", 8, Some("eng"), false),
            audio(2, "ac3", 6, Some("fre"), false),
        ],
        &[],
    );
    let truth = truth_from_facts(&row, &langs, MediaKind::Movie, true);
    assert_eq!(truth.audio_codec_mask, AUDIO_TRUEHD);
    // With no German track the TV falls back to English (SettingsConfig.kt).
    let langs = TrackLanguages {
        audio: Some("de".into()),
        ..langs
    };
    let truth = truth_from_facts(&row, &langs, MediaKind::Movie, true);
    assert_eq!(truth.audio_codec_mask, AUDIO_TRUEHD);
    // "Original" plays the work's original language.
    let langs = TrackLanguages {
        audio: None,
        ..langs
    };
    let truth = truth_from_facts(&row, &langs, MediaKind::Movie, true);
    assert_eq!(
        (truth.audio_codec_mask, truth.optical_channels),
        (AUDIO_AC3, 6)
    );
    // FLAC 5.1 (default) and FLAC 2.0 in one language: the TV takes the default
    // track, so FLAC reports 5.1 and is not a stereo pick.
    let langs = TrackLanguages {
        subtitle: "en".into(),
        audio: None,
        original: Some("ja".into()),
    };
    let flac = row_with(
        &[
            audio(1, "flac", 6, Some("jpn"), false),
            audio(2, "flac", 2, Some("jpn"), false),
        ],
        &[],
    );
    let truth = truth_from_facts(&flac, &langs, MediaKind::Anime, true);
    assert_eq!((truth.channels_by_codec[7], truth.stereo_codecs), (6, 0));
    // A default TrueHD 2.0 beats a non-default TrueHD 7.1 of the same language.
    let mut stereo_default = audio(1, "truehd", 2, Some("eng"), false);
    stereo_default.is_default = true;
    let mut surround = audio(2, "truehd", 8, Some("eng"), false);
    surround.is_default = false;
    let langs = TrackLanguages {
        subtitle: "en".into(),
        audio: Some("en".into()),
        original: Some("en".into()),
    };
    let row = row_with(&[stereo_default, surround], &[]);
    let truth = truth_from_facts(&row, &langs, MediaKind::Movie, true);
    assert_eq!(
        (truth.channels_by_codec[5], truth.stereo_codecs),
        (2, AUDIO_TRUEHD)
    );
    // Anime follows the TV's English fallback: Spanish chosen, no Spanish track.
    let langs = TrackLanguages {
        subtitle: "en".into(),
        audio: Some("es".into()),
        original: Some("ja".into()),
    };
    let row = row_with(
        &[
            audio(1, "flac", 2, Some("jpn"), false),
            audio(2, "aac", 2, Some("eng"), false),
        ],
        &[],
    );
    let truth = truth_from_facts(&row, &langs, MediaKind::Anime, true);
    assert_eq!(truth.audio_codec_mask, AUDIO_AAC);
}

#[tokio::test]
async fn an_abandoned_play_still_finishes_its_resolve() {
    let memo = Arc::new(oracle::ResolveMemo::default());
    let finished = Arc::new(AtomicUsize::new(0));
    let key: oracle::ResolveKey = (
        None,
        "c".repeat(40),
        velvet_plugins::FileSelector::Best(Some(0)),
        true,
        0,
    );
    let caller = {
        let memo = memo.clone();
        let finished = finished.clone();
        let key = key.clone();
        tokio::spawn(async move {
            memo.resolve(key, move || async move {
                tokio::time::sleep(Duration::from_millis(40)).await;
                finished.fetch_add(1, Ordering::SeqCst);
                Ok(playback("https://cdn.example/c.mkv"))
            })
            .await
        })
    };
    tokio::time::sleep(Duration::from_millis(5)).await;
    caller.abort();
    let _ = caller.await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        finished.load(Ordering::SeqCst),
        1,
        "the flight ran to completion"
    );
    // The next play collects the finished result without a second resolve.
    let again = memo
        .resolve(key, || async {
            Err::<velvet_plugins::ResolvedPlayback, _>("must not run".to_string())
        })
        .await;
    assert_eq!(
        again.unwrap().direct_url().unwrap(),
        "https://cdn.example/c.mkv"
    );
}

#[test]
fn a_seekhead_with_an_unusable_entry_never_proves_cues_absent() {
    let info = el(INFO, &uint(0x2AD7B1, 1_000_000));
    let tracks = remux_tracks();
    let build = |broken: bool| {
        let seek_head_len = |entries: &[Vec<u8>]| el(SEEK_HEAD, &entries.concat()).len() as u64;
        let mut entries = vec![seek(INFO, 0), seek(TRACKS, 0)];
        if broken {
            // A Seek with an id but no position.
            entries.push(el(0x4DBB, &el(0x53AB, &id_bytes(CHAPTERS))));
        }
        let head_len = seek_head_len(&entries);
        entries[0] = seek(INFO, head_len);
        entries[1] = seek(TRACKS, head_len + info.len() as u64);
        let segment = cat(&[
            el(SEEK_HEAD, &entries.concat()),
            info.clone(),
            tracks.clone(),
            el(CLUSTER, &[0u8; 64]),
        ]);
        cat(&[ebml_header(), el(SEGMENT, &segment)])
    };
    let cues = |bytes: Vec<u8>| {
        let mut sparse = SparseBytes::new(Some(bytes.len() as u64));
        sparse.insert(0, bytes);
        match mkv::parse_mkv(&sparse) {
            Step::Done(facts) => facts.cues,
            other => panic!("expected facts, got {other:?}"),
        }
    };
    assert_eq!(cues(build(false)), CuesState::Absent);
    assert_eq!(cues(build(true)), CuesState::Unknown);
}

#[test]
fn language_conflicts_only_depend_on_tracks_that_can_satisfy_the_mode() {
    use velvet_ranker::AudioMode::{DualPreferred, Dub, Original, Sub};
    let langs = TrackLanguages {
        audio: Some("fr".into()),
        original: Some("ja".into()),
        subtitle: "en".into(),
    };
    let original = audio(1, "aac", 2, Some("jpn"), false);
    let unknown = audio(2, "aac", 2, None, false);
    let signs = sub(3, "ass", "eng", true);
    let unknown_sub = sub(4, "srt", "und", false);
    let check = |row: &ReleaseFactsRow, mode, required, expected| {
        let (truth, tracks) = truth_and_language_from_facts(row, &langs, MediaKind::Anime, true);
        assert!(!tracks.complete);
        assert_eq!(
            tracks.conflicts(&langs, mode, truth.has_target_audio, required, true),
            expected,
            "{mode:?} {required:?} {tracks:?}"
        );
    };

    // The untagged soundtrack might be a dub. It cannot supply dialogue subtitles.
    let mut row = row_with(&[original.clone(), unknown], &[signs]);
    check(&row, Dub, (true, false), false);
    check(&row, Sub, (false, false), true);
    check(&row, DualPreferred, (true, false), false);
    check(&row, DualPreferred, (true, true), true);
    row.audio_tracks_json = "malformed".into();
    check(&row, Sub, (false, false), true);
    row.evidence = 0;
    check(&row, Sub, (false, true), false);

    // The untagged subtitle could complete the original + subtitles fallback.
    // A French commentary cannot fulfill a request for French audio.
    let mut row = row_with(
        &[original, audio(2, "aac", 2, Some("fra"), true)],
        &[unknown_sub],
    );
    check(&row, Original, (true, false), true);
    check(&row, Dub, (true, false), true);
    check(&row, Sub, (false, true), false);
    check(&row, DualPreferred, (true, false), false);
    row.sub_tracks_json = "malformed".into();
    check(&row, Dub, (false, false), true);
    row.audio_tracks_json = r#"[{"track_idx":1,"codec":"aac","lang":"ita"}]"#.into();
    check(&row, DualPreferred, (true, false), true);
    check(&row, Sub, (false, false), true);
    row.evidence = 0;
    check(&row, Dub, (true, false), false);
}

#[test]
fn undetermined_tracks_never_prove_a_target_track_is_missing() {
    let langs = TrackLanguages {
        subtitle: "en".into(),
        audio: None,
        original: Some("ja".into()),
    };
    // An English subtitle muxed without a Language element (schema default `eng`).
    let mut untagged = sub(3, "ass", "eng", false);
    untagged.lang = None;
    let row = row_with(&[audio(1, "flac", 2, Some("jpn"), false)], &[untagged]);
    let truth = truth_from_facts(&row, &langs, MediaKind::Anime, true);
    assert!(!truth.has_target_sub);
    assert!(
        !truth.tracks_complete,
        "absence is unproven, so no raw-anime veto"
    );
    // Fully tagged and truly missing: the inventory is complete.
    let tagged = row_with(
        &[audio(1, "flac", 2, Some("jpn"), false)],
        &[sub(3, "ass", "pt-BR", false)],
    );
    assert!(truth_from_facts(&tagged, &langs, MediaKind::Anime, true).tracks_complete);

    // Malformed stored JSON never claims a complete inventory.
    let mut corrupt = tagged.clone();
    corrupt.audio_tracks_json = "[{bad json".into();
    let (corrupt_truth, corrupt_lang) =
        truth_and_language_from_facts(&corrupt, &langs, MediaKind::Movie, true);
    assert!(!corrupt_truth.tracks_complete);
    assert!(!corrupt_lang.complete);

    // An untagged subtitle only matters to a viewer who wants dialogue. A list
    // that could not be read, or untagged audio, matters to everyone.
    let complete_for = |row: &ReleaseFactsRow| {
        let (_, lang) = truth_and_language_from_facts(row, &langs, MediaKind::Movie, true);
        [false, true].map(|optional| lang.complete_for(optional))
    };
    assert_eq!(complete_for(&row), [false, true]);
    assert_eq!(complete_for(&tagged), [true, true]);
    assert_eq!(complete_for(&corrupt), [false, false]);
    let mut unread = row.clone();
    unread.sub_tracks_json = "[{bad json".into();
    assert_eq!(complete_for(&unread), [false, false]);
    let no_audio_tag = row_with(&[audio(1, "flac", 2, None, false)], &[]);
    assert_eq!(complete_for(&no_audio_tag), [false, false]);

    // Italian-only audio with zero subs on a Japanese movie for an English viewer.
    let ita_only = row_with(&[audio(2, "ac3", 6, Some("ita"), false)], &[]);
    let (_, ita_lang) = truth_and_language_from_facts(&ita_only, &langs, MediaKind::Movie, true);
    assert!(ita_lang.complete);
    assert!(!ita_lang.has_understood_audio);
    assert!(!ita_lang.has_original_audio);
    assert!(!ita_lang.has_target_sub);
}

#[tokio::test]
async fn a_failed_play_marks_cache_truth_unknown_and_rejects_older_positives() {
    let dir = std::env::temp_dir().join(format!("velvet-oracle-{}", uuid::Uuid::new_v4()));
    let db = velvet_db::VelvetDb::open(dir.join("velvet.db"))
        .await
        .unwrap();
    let hash = "d".repeat(40);
    let now = Utc::now();
    let ready = |at: chrono::DateTime<Utc>| CacheStateRow {
        provider_id: "realdebrid".into(),
        info_hash: hash.clone(),
        state: CacheState::Ready,
        observed_at: at,
        expires_at: at + chrono::Duration::hours(6),
    };
    db.upsert_debrid_cache_states(&[ready(now - chrono::Duration::minutes(5))])
        .await
        .unwrap();
    let started = now - chrono::Duration::minutes(1);
    db.upsert_debrid_cache_states(&[oracle::play_row("realdebrid", &hash, Some(started))])
        .await
        .unwrap();
    let state = |rows: Vec<CacheStateRow>| rows.into_iter().map(|r| r.state).collect::<Vec<_>>();
    let fresh = db
        .fresh_debrid_cache_states(std::slice::from_ref(&hash), now)
        .await
        .unwrap();
    assert_eq!(state(fresh), [CacheState::Unknown]);
    // A slower check's positive, observed before the play started, cannot resurrect it.
    db.upsert_debrid_cache_states(&[ready(now - chrono::Duration::minutes(2))])
        .await
        .unwrap();
    let fresh = db
        .fresh_debrid_cache_states(std::slice::from_ref(&hash), now)
        .await
        .unwrap();
    assert_eq!(state(fresh), [CacheState::Unknown]);
    // A newer observation wins.
    db.upsert_debrid_cache_states(&[ready(now)]).await.unwrap();
    let fresh = db
        .fresh_debrid_cache_states(std::slice::from_ref(&hash), now)
        .await
        .unwrap();
    assert_eq!(state(fresh), [CacheState::Ready]);
    let plan = oracle::plan(
        std::slice::from_ref(&hash),
        &["realdebrid".to_string()],
        &[],
    );
    assert_eq!(plan.ask, vec![hash.clone()]);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_retry_fills_gaps_without_erasing_verified_facts() {
    let mut old = row_with(&[audio(1, "ac3", 6, Some("eng"), false)], &[]);
    old.has_cues = 1;
    old.evidence = EVIDENCE_TRACKS_COMPLETE | EVIDENCE_HDR;
    old.hdr = Some("hdr10".into());
    old.os_file_hash = None;
    // The retry hit its budget: no track list, no Cues answer, but it read the hash.
    let mut fresh = row_with(&[], &[]);
    fresh.has_cues = -1;
    fresh.evidence = 0;
    fresh.hdr = None;
    fresh.os_file_hash = Some("0123456789abcdef".into());
    let merged = merge_facts(old.clone(), fresh);
    assert_eq!(merged.audio_tracks_json, old.audio_tracks_json);
    assert_eq!(merged.has_cues, 1);
    assert_eq!(merged.hdr.as_deref(), Some("hdr10"));
    assert_eq!(merged.os_file_hash.as_deref(), Some("0123456789abcdef"));
    assert_eq!(merged.evidence, EVIDENCE_TRACKS_COMPLETE | EVIDENCE_HDR);
}

#[test]
fn two_partial_probes_combine_their_track_entries() {
    let mut old = row_with(&[audio(1, "truehd", 8, Some("eng"), false)], &[]);
    old.evidence = 0;
    let mut fresh = row_with(&[audio(2, "ac3", 6, Some("eng"), false)], &[]);
    fresh.evidence = 0;
    let merged = merge_facts(old, fresh);
    let tracks: Vec<AudioTrackJson> = serde_json::from_str(&merged.audio_tracks_json).unwrap();
    assert_eq!(
        tracks.iter().map(|t| t.track_idx).collect::<Vec<_>>(),
        [1, 2]
    );
    // A complete inventory supersedes both.
    let mut complete = row_with(&[audio(3, "eac3", 6, Some("eng"), false)], &[]);
    complete.evidence = EVIDENCE_TRACKS_COMPLETE;
    let merged = merge_facts(merged, complete.clone());
    assert_eq!(merged.audio_tracks_json, complete.audio_tracks_json);
}

#[test]
fn a_sparser_retry_keeps_verified_track_flags() {
    let mut commentary = audio(2, "ac3", 2, Some("eng"), true);
    commentary.title = Some("Director's commentary".into());
    let mut old = row_with(&[commentary], &[sub(3, "ass", "eng", true)]);
    old.evidence = 0;
    // The retry saw the same tracks but missed their titles and flags.
    let mut bare = audio(2, "ac3", 2, None, false);
    bare.title = None;
    let mut fresh = row_with(&[bare], &[sub(3, "ass", "eng", false)]);
    fresh.evidence = 0;
    let merged = merge_facts(old, fresh);
    let audio: Vec<AudioTrackJson> = serde_json::from_str(&merged.audio_tracks_json).unwrap();
    assert!(audio[0].is_commentary);
    assert_eq!(audio[0].lang.as_deref(), Some("eng"));
    assert_eq!(audio[0].title.as_deref(), Some("Director's commentary"));
    let subs: Vec<SubTrackJson> = serde_json::from_str(&merged.sub_tracks_json).unwrap();
    assert!(subs[0].is_forced);
}
