//! Playback and compatibility invariants. Parser and ranker changes may refine
//! scores and parses, but never these guarantees:
//!
//! * An unplayable print (codec, Hi10P, Dolby Vision without a usable base,
//!   over-resolution) is always vetoed and never ranks above a playable one.
//! * A genuine CAM-family release always keeps its CAM warning and veto.
//! * Kernel ABI layouts stay fixed.
//! * Adversarial input never panics or aborts the kernel.
//! * The prepared (parse once, score many) path equals parse-and-score.

use super::*;
use velvet_proto::{AudioOutputProfile, OpticalAudioBadge, ParsedRelease, StreamCandidate};

const GB: u64 = 1_000_000_000;

fn caps(hevc: bool, av1: bool, dv: bool, fel: bool, hdr10: bool, max_height: u16) -> DeviceCaps {
    DeviceCaps {
        supports_hevc: hevc,
        supports_av1: av1,
        supports_dolby_vision: dv,
        supports_dv_fel: fel,
        supports_hdr10: hdr10,
        has_hi10p_hw: false,
        supports_ordered_chapters: false,
        supports_avi: false,
        audio_output: AudioOutputProfile::OpticalSpdif,
        max_height,
        max_bitrate_mbps: 80,
    }
}

fn devices() -> Vec<(&'static str, DeviceCaps)> {
    vec![
        ("dv_no_fel", caps(true, true, true, false, true, 2160)),
        ("dv_fel", caps(true, true, true, true, true, 2160)),
        ("hdr10_only", caps(true, false, false, false, true, 2160)),
        ("sdr_1080", caps(true, false, false, false, false, 1080)),
        (
            "avc_only_1080",
            caps(false, false, false, false, false, 1080),
        ),
    ]
}

fn movie() -> RoomPrefs {
    RoomPrefs {
        domain: Domain::Movie,
        audio_mode: AudioMode::Original,
        duration_secs: 7200,
        duration_trusted: true,
    }
}

fn candidate(id: usize, title: &str) -> StreamCandidate {
    StreamCandidate {
        id: id.to_string(),
        provider: "invariants".into(),
        debrid_provider: None,
        raw_title: title.into(),
        filename: None,
        info_hash: None,
        file_idx: None,
        direct_url: None,
        size_bytes: 8 * GB,
        seeders: 40,
        cached: true,
        parsed: ParsedRelease::default(),
        score: 0,
        optical_badge: OpticalAudioBadge::Unknown,
        veto: 0,
        why: 0,
        provenance: None,
        veto_line: None,
        release_group: None,
        print: None,
    }
}

/// (release, is it unplayable on this device?) — each release names its
/// facts explicitly, so the expectation follows from device capabilities.
fn playability(caps: &DeviceCaps) -> Vec<(&'static str, bool)> {
    let fel_ok = caps.supports_dolby_vision && caps.supports_dv_fel;
    let dv_ok = caps.supports_dolby_vision;
    let hdr10_base_ok = caps.supports_dolby_vision || caps.supports_hdr10;
    let uhd_ok = caps.max_height >= 2160;
    vec![
        ("Film.2021.1080p.WEB-DL.AV1.AAC2.0", !caps.supports_av1),
        ("Film.2021.1080p.WEB-DL.H.265.AAC2.0", !caps.supports_hevc),
        (
            "Film.2021.1080p.WEB-DL.x265.10bit.AAC2.0",
            !caps.supports_hevc,
        ),
        ("Film.2021.1080p.BluRay.x264.AAC2.0", false),
        ("Film.2021.720p.BluRay.x264.AAC2.0", false),
        ("Film.2021.1080p.BluRay.Hi10P.AAC2.0", true),
        ("Film.2021.1080p.BluRay.x264.10bit.AAC2.0", true),
        ("Film.2021.2160p.WEB-DL.H.264.AAC2.0", !uhd_ok),
        (
            "Film.2021.1080p.WEB-DL.DV.P5.H.265.AAC2.0",
            !dv_ok || !caps.supports_hevc,
        ),
        (
            "Film.2021.1080p.BluRay.REMUX.DV.P7.FEL.HEVC.AAC2.0",
            !fel_ok || !caps.supports_hevc,
        ),
        (
            "Film.2021.1080p.BluRay.REMUX.DV.P7.FEL.HDR10.HEVC.AAC2.0",
            !hdr10_base_ok || !caps.supports_hevc,
        ),
        (
            "Film.2021.1080p.WEB-DL.DV.P8.HDR10.H.265.AAC2.0",
            !hdr10_base_ok || !caps.supports_hevc,
        ),
        (
            "Film.2021.1080p.WEB-DL.DoVi.H.265.AAC2.0",
            !dv_ok || !caps.supports_hevc,
        ),
    ]
}

#[test]
fn unplayable_prints_are_vetoed_and_playable_ones_are_not() {
    for (name, caps) in devices() {
        for (title, unplayable) in playability(&caps) {
            let result = score_release_v2(
                title,
                None,
                8 * GB,
                40,
                true,
                &caps,
                &movie(),
                &CandidateSignals::default(),
            );
            assert_eq!(
                result.veto != 0,
                unplayable,
                "{name}: {title} veto 0x{:x}, expected unplayable={unplayable}",
                result.veto
            );
            if unplayable {
                assert_eq!(result.compat_score(), i32::MIN, "{name}: {title}");
            } else {
                assert!(result.compat_score() > 0, "{name}: {title}");
            }
        }
    }
}

#[test]
fn ranking_never_puts_unplayable_above_playable() {
    for (name, caps) in devices() {
        let releases = playability(&caps);
        // Try several input orders, including unplayable-first.
        for rotation in 0..releases.len() {
            let mut titles: Vec<(&str, bool)> = releases.clone();
            titles.rotate_left(rotation);
            let mut list: Vec<StreamCandidate> = titles
                .iter()
                .enumerate()
                .map(|(i, (t, _))| candidate(i, t))
                .collect();
            rank_candidates_v2(&mut list, &caps, &movie(), &[]);
            let unplayable: Vec<bool> = list
                .iter()
                .map(|c| titles[c.id.parse::<usize>().unwrap()].1)
                .collect();
            let first_bad = unplayable
                .iter()
                .position(|&u| u)
                .unwrap_or(unplayable.len());
            assert!(
                unplayable[first_bad..].iter().all(|&u| u),
                "{name}: playable print ranked below an unplayable one: {:?}",
                list.iter()
                    .map(|c| (&c.raw_title, c.veto))
                    .collect::<Vec<_>>()
            );
            for c in &list {
                let bad = titles[c.id.parse::<usize>().unwrap()].1;
                assert_eq!(c.veto != 0, bad, "{name}: {}", c.raw_title);
                assert_eq!(c.score == i32::MIN, bad, "{name}: {}", c.raw_title);
            }
        }
    }
}

#[test]
fn legacy_score_demotes_unsupported_codecs() {
    let device = velvet_proto::DeviceProfile {
        supports_av1: false,
        supports_hevc: false,
        ..velvet_proto::DeviceProfile::fire_tv_aftdct31("inv")
    };
    let playable = parse_release("Film.2021.1080p.WEB-DL.H.264.AC3.5.1", None);
    for title in [
        "Film.2021.1080p.WEB-DL.AV1.AC3.5.1",
        "Film.2021.1080p.WEB-DL.x265.AC3.5.1",
    ] {
        let parsed = parse_release(title, None);
        let (bad, _) = score_candidate(&parsed, 8 * GB, 40, true, &device);
        let (good, _) = score_candidate(&playable, 8 * GB, 40, true, &device);
        assert!(bad < good, "{title}: {bad} >= {good}");
    }
}

const GENUINE_CAMS: [&str; 14] = [
    "Movie.2024.CAM.x264",
    "Movie.2024.1080p.CAM.x264-GRP",
    "Movie.2024.HDCAM.x264",
    "Movie.2024.HD-CAM.x264",
    "Movie.2024.CAMRip.x264",
    "Movie.2024.HQ-CAM.x264",
    "Movie.2024.TS.x264",
    "Movie.2024.HDTS.x264",
    "Movie.2024.HD-TS.x264",
    "Movie.2024.TELESYNC.x264",
    "Movie.2024.SCR.x264",
    "Movie.2024.DVDSCR.x264",
    "Movie.2024.SCREENER.x264",
    "Movie 2024 720p HDCAM x264 AAC",
];

#[test]
fn genuine_cams_keep_their_warning_and_veto() {
    let caps = caps(true, true, true, false, true, 2160);
    for title in GENUINE_CAMS {
        assert!(parse_release(title, None).is_cam, "{title} lost is_cam");
        // A clean-looking filename never strips the label's CAM warning.
        let clean = Some("Movie.2024.1080p.WEB-DL.H.264.mkv");
        assert!(
            parse_release(title, clean).is_cam,
            "{title} + clean filename lost is_cam"
        );
        for filename in [None, clean] {
            let result = score_release_v2(
                title,
                filename,
                3 * GB,
                40,
                true,
                &caps,
                &movie(),
                &CandidateSignals::default(),
            );
            assert_ne!(result.veto & VETO_CAM, 0, "{title} not CAM-vetoed");
        }
    }
}

#[test]
fn kernel_abi_layouts_are_fixed() {
    use std::mem::{align_of, size_of};
    assert_eq!(size_of::<KernelRelease>(), 14);
    assert_eq!(align_of::<KernelRelease>(), 2);
    assert_eq!(std::mem::offset_of!(KernelRelease, tags), 2);
    assert_eq!(std::mem::offset_of!(KernelRelease, dv_profile), 9);
    assert_eq!(std::mem::offset_of!(KernelRelease, revision), 12);
}

/// Deterministic xorshift so the fuzz corpus is reproducible.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

const FUZZ_TOKENS: [&str; 50] = [
    "2160p",
    "1440p",
    "1080p",
    "720p",
    "4K",
    "UHD",
    "DV",
    "P7",
    "FEL",
    "MEL",
    "P5",
    "P8.1",
    "HDR",
    "HDR10",
    "HDR10+",
    "HLG",
    "SDR",
    "REMUX",
    "BluRay",
    "WEB-DL",
    "WEB",
    "WEBRip",
    "CAM",
    "TS",
    "TC",
    "R5",
    "x265",
    "x264",
    "AV1",
    "H.265",
    "Hi10P",
    "10bit",
    "TrueHD",
    "Atmos",
    "DDP5.1",
    "DTS-HD.MA.7.1",
    "AC3",
    "AAC2.0",
    "FLAC",
    "Opus",
    "v2",
    "PROPER",
    "Dual-Audio",
    "Multi-Subs",
    "RAW",
    "3D",
    "HSBS",
    "1920x1080",
    "2560x1080",
    ".ts",
];
const FUZZ_SEPS: [&str; 8] = [".", " ", "-", "_", "[", "]", "(", ")"];
const FUZZ_ODD: [&str; 10] = [
    "×", "\u{0}", "\u{feff}", "日本", "é", "🎬", "\t", "\n", "|", "\\",
];

fn fuzz_text(rng: &mut Rng) -> String {
    let mut out = String::new();
    for _ in 0..rng.below(24) {
        match rng.below(10) {
            0..=5 => out.push_str(FUZZ_TOKENS[rng.below(FUZZ_TOKENS.len())]),
            6 | 7 => out.push_str(FUZZ_SEPS[rng.below(FUZZ_SEPS.len())]),
            8 => out.push_str(FUZZ_ODD[rng.below(FUZZ_ODD.len())]),
            _ => {
                let ch = char::from_u32((rng.next() % 0x2FFF) as u32).unwrap_or('?');
                out.push(ch);
            }
        }
        if rng.below(3) == 0 {
            out.push_str(FUZZ_SEPS[rng.below(FUZZ_SEPS.len())]);
        }
    }
    // Occasionally truncate mid-token to land on every boundary.
    if !out.is_empty() && rng.below(4) == 0 {
        let mut cut = rng.below(out.len());
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
    }
    out
}

#[test]
fn adversarial_inputs_never_panic_or_abort() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let all = devices();
    let rooms = [
        movie(),
        RoomPrefs {
            domain: Domain::Anime,
            audio_mode: AudioMode::Sub,
            duration_secs: 0,
            duration_trusted: false,
        },
        RoomPrefs {
            domain: Domain::Tv,
            audio_mode: AudioMode::Dub,
            duration_secs: 1,
            duration_trusted: true,
        },
    ];
    let mut batch = Vec::new();
    for i in 0..4000 {
        let title = fuzz_text(&mut rng);
        let filename = (rng.below(2) == 0).then(|| fuzz_text(&mut rng));
        let parsed = parse_release(&title, filename.as_deref());
        assert!(
            matches!(parsed.resolution, 0 | 480 | 576 | 720 | 1080 | 1440 | 2160),
            "{title:?}"
        );
        let (_, caps) = &all[i % all.len()];
        let room = &rooms[i % rooms.len()];
        let size = match rng.below(4) {
            0 => 0,
            1 => u64::MAX,
            2 => 1,
            _ => rng.next() % (200 * GB),
        };
        let _ = score_release_v2(
            &title,
            filename.as_deref(),
            size,
            (rng.next() & 0xFFFF_FFFF) as u32,
            rng.below(2) == 0,
            caps,
            room,
            &CandidateSignals::default(),
        );
        let _ = score_candidate(
            &parsed,
            size,
            u32::MAX,
            false,
            &velvet_proto::DeviceProfile::fire_tv_aftdct31("fuzz"),
        );
        let mut c = candidate(i, &title);
        c.filename = filename;
        c.size_bytes = size;
        batch.push(c);
        if batch.len() == 50 {
            rank_candidates_v2(&mut batch, caps, room, &[]);
            assert!(batch.windows(2).all(|w| w[0].veto == 0 || w[1].veto != 0));
            batch.clear();
        }
    }
    // Empty and degenerate inputs.
    for title in ["", " ", ".", "-", "2160p", "DV", "\u{0}"] {
        let _ = parse_release(title, Some(""));
        let _ = parse_release(title, Some(title));
    }
    let mut empty: Vec<StreamCandidate> = Vec::new();
    rank_candidates_v2(&mut empty, &all[0].1, &movie(), &[]);
}

#[test]
fn cam_evidence_survives_in_either_field_and_ts_extension_is_not_cam() {
    let caps = caps(true, true, true, false, true, 2160);
    // CAM in the filename with a clean label.
    let parsed = parse_release(
        "Movie 2024 1080p WEB-DL",
        Some("Movie.2024.1080p.HDCAM.x264.mkv"),
    );
    assert!(parsed.is_cam, "filename CAM was stripped by a clean label");
    // A transport-stream extension is a container, not a telesync.
    let title = "Movie 2024 1080p WEB-DL";
    let filename = Some("Movie.2024.1080p.WEB-DL.H.264.ts");
    assert!(
        !parse_release(title, filename).is_cam,
        ".ts extension read as CAM"
    );
    let veto = score_release_v2(
        title,
        filename,
        4 * GB,
        40,
        true,
        &caps,
        &movie(),
        &CandidateSignals::default(),
    )
    .veto;
    assert_eq!(veto & VETO_CAM, 0, ".ts extension CAM-vetoed");
    // A TS tag in the label wins over a clean .mkv filename.
    assert!(parse_release("Movie.2024.TS.x264", Some("Movie.2024.1080p.WEB-DL.mkv")).is_cam);
}

#[test]
fn single_and_batch_scoring_agree() {
    let room = movie();
    for (name, caps) in devices() {
        let titles: Vec<&str> = playability(&caps).iter().map(|(t, _)| *t).collect();
        let mut list: Vec<StreamCandidate> = titles
            .iter()
            .enumerate()
            .map(|(i, t)| candidate(i, t))
            .collect();
        rank_candidates_v2(&mut list, &caps, &room, &[]);
        for c in &list {
            let single = score_release_v2(
                &c.raw_title,
                None,
                c.size_bytes,
                c.seeders,
                c.cached,
                &caps,
                &room,
                &CandidateSignals::default(),
            );
            assert_eq!(
                (c.veto, c.why, c.score),
                (single.veto, single.why, single.compat_score()),
                "{name}: {}",
                c.raw_title
            );
        }
    }
}

#[test]
fn legacy_scorer_goldens_are_unchanged() {
    // `score_candidate` on fixed parsed inputs: the legacy contract keeps exact
    // scores (docs/BYTE-TRUTH.md 3.5). Parsing changes cannot move these.
    let fire = velvet_proto::DeviceProfile::fire_tv_aftdct31("golden");
    let release =
        |res: u16, codec: &str, hdr: &str, audio: &str, ch: &str, remux: bool, web: bool| {
            ParsedRelease {
                resolution: res,
                codec: codec.into(),
                hdr: hdr.into(),
                bit_depth: None,
                dv_profile: None,
                audio: audio.into(),
                channels: ch.into(),
                is_remux: remux,
                is_webdl: web,
                is_cam: false,
            }
        };
    let cases = [
        (
            release(2160, "HEVC", "DV+HDR10", "TRUEHD", "7.1", true, false),
            60 * GB,
        ),
        (
            release(2160, "HEVC", "HDR10", "EAC3", "5.1", false, true),
            18 * GB,
        ),
        (
            release(1080, "AVC", "SDR", "AC3", "5.1", false, false),
            9 * GB,
        ),
        (
            release(1080, "AV1", "SDR", "AAC", "2.0", false, true),
            4 * GB,
        ),
    ];
    let got: Vec<(i32, OpticalAudioBadge)> = cases
        .iter()
        .map(|(parsed, size)| score_candidate(parsed, *size, 50, true, &fire))
        .collect();
    assert_eq!(got, GOLDEN, "legacy scorer output changed");
}

/// Captured from the legacy kernel at the autoresearch Phase 1 freeze.
const GOLDEN: [(i32, OpticalAudioBadge); 4] = [
    (1240, OpticalAudioBadge::OpticalHeavy),
    (1570, OpticalAudioBadge::OpticalDownmix),
    (1530, OpticalAudioBadge::OpticalNative),
    (1395, OpticalAudioBadge::Unknown),
];

#[test]
fn prepared_scoring_equals_parse_and_score() {
    let anime = RoomPrefs {
        domain: Domain::Anime,
        audio_mode: AudioMode::Sub,
        duration_secs: 1440,
        duration_trusted: false,
    };
    let mut rng = Rng(0x5eed_cafe_f00d_1234);
    let mut titles: Vec<String> = Vec::new();
    for (_, caps) in devices() {
        titles.extend(playability(&caps).iter().map(|(t, _)| t.to_string()));
    }
    titles.extend((0..400).map(|_| fuzz_text(&mut rng)));
    let signals = CandidateSignals::default();
    for (name, caps) in devices() {
        let prepared_caps = prepare_caps(&caps);
        for room in [movie(), anime] {
            for (i, title) in titles.iter().enumerate() {
                let file = (i % 5 == 0).then_some("Feature.2160p.WEB-DL.DV.HEVC.mkv");
                let size = 3 * GB + i as u64 * 977_000_000;
                let cached = i % 3 != 0;
                let prepared = prepare_release(title, file);
                assert_eq!(
                    score_prepared_v2(&prepared, size, 40, cached, &prepared_caps, &room, &signals),
                    score_release_v2(title, file, size, 40, cached, &caps, &room, &signals),
                    "{name}: {title:?}"
                );
                assert_eq!(
                    PreparedRelease(KernelRelease::parse(title, file)).0.height,
                    parse_kernel_fields(title, file).height
                );
            }
        }
    }
}
