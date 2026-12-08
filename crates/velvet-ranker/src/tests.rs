use super::*;
use DolbyVisionProfile::{Fel, Hybrid, LikelyProfile7, Mel, Profile5, Profile7, Profile8};
use OpticalAudioBadge::{OpticalDownmix, OpticalHeavy, OpticalNative, Unknown};
use std::time::{Duration, Instant};

const GB: u64 = 1_000_000_000;

// Public stream labels from https://github.com/rivenmedia/riven/issues/1342
const TORRENTIO_TITLE: &str = "Sketch 2024 1080p WEBRip\n👤 100 💾 1.55 GB ⚙️ YTS";
const TORRENTIO_FILE: &str = "Sketch.2024.1080p.WEBRip.x265.10bit.AAC5.1-[YTS.MX].mp4";
// Comet result reported at https://github.com/g0ldyy/comet/issues/639
const COMET_TITLE: &str = "Weapons (2025) mkv 720p WEB-DL DDP 5 1 iTA ENG H264 - FHC";

const UHD_REMUX: &str = "Dune.Part.Two.2024.2160p.UHD.BluRay.REMUX.DV.HDR10.HEVC.TrueHD.7.1.Atmos";
const UHD_AC3: &str = "Dune Part Two 2024 2160p WEB-DL HDR10 HEVC AC3 5.1";
const UHD_AV1: &str = "Dune.Part.Two.2024.2160p.WEB-DL.HDR10.AV1.AC3.5.1";
const UHD_CAM: &str = "Dune.Part.Two.2024.2160p.HDCAM.H.264.AC3.5.1";

fn candidate(
    id: usize,
    provider: &str,
    raw_title: &str,
    filename: Option<&str>,
    size_bytes: u64,
) -> StreamCandidate {
    StreamCandidate {
        id: id.to_string(),
        provider: provider.into(),
        debrid_provider: None,
        raw_title: raw_title.into(),
        filename: filename.map(str::to_owned),
        info_hash: None,
        file_idx: None,
        direct_url: None,
        size_bytes,
        seeders: 40,
        cached: true,
        parsed: ParsedRelease::default(),
        score: 0,
        optical_badge: Unknown,
        veto: 0,
        why: 0,
        provenance: None,
        veto_line: None,
        release_group: None,
        print: None,
    }
}

#[test]
fn bitrate_penalty_uses_runtime_with_two_hour_fallback() {
    let device = DeviceProfile::fire_tv_aftdct31("duration");
    let rank = |duration, size| {
        let mut candidates = [candidate(0, "Comet", UHD_AC3, None, size)];
        rank_candidates_for_duration(&mut candidates, &device, duration);
        candidates[0].score
    };
    for duration in [22 * 60, 45 * 60, 2 * 3600, 210 * 60] {
        let budget = u64::from(duration) * 125_000 * u64::from(device.max_bitrate_mbps);
        assert_eq!(rank(duration, budget), rank(duration, 0));
        assert_eq!(rank(duration, budget + 1), rank(duration, 0) - 115);
        assert_eq!(rank(duration, u64::MAX), rank(duration, 0) - 1600);
    }
    assert_eq!(rank(0, 65 * GB), rank(7200, 65 * GB));
    assert!(rank(22 * 60, 40 * GB) < rank(45 * 60, 40 * GB));
    assert!(rank(7200, 70 * GB) < rank(210 * 60, 70 * GB));

    let mut high_limit = device.clone();
    high_limit.max_bitrate_mbps = u16::MAX;
    let mut largest = [
        candidate(0, "Comet", UHD_AC3, None, u64::MAX),
        candidate(1, "Comet", UHD_AC3, None, 0),
    ];
    rank_candidates_for_duration(&mut largest, &high_limit, u32::MAX);
    assert_eq!(largest[0].score, largest[1].score);
}

#[test]
fn optical_relief_requires_explicit_compatibility_audio() {
    let optical = DeviceProfile::fire_tv_aftdct31("optical");
    let mut earc = optical.clone();
    earc.audio_output = AudioOutputProfile::HdmiEarc;
    let rank = |label: &str, filename: Option<&str>, device| {
        let mut candidates = [candidate(0, "Comet", label, filename, 16 * GB)];
        rank_candidates(&mut candidates, device);
        candidates.into_iter().next().unwrap()
    };
    let base = "Film.2160p.BluRay.REMUX.TrueHD.7.1";
    let heavy = rank(base, None, &optical);
    assert_eq!(heavy.optical_badge, OpticalHeavy);
    for tag in [
        "AC3",
        "AC-3.5.1",
        "DD5.1",
        "DD 5.1",
        "Dolby Digital",
        "DTS",
        "PCM",
        "LPCM",
    ] {
        let label = format!("{base}.{tag}");
        let compatible = rank(&label, None, &optical);
        assert_eq!(compatible.parsed.audio, "TRUEHD", "{tag}");
        assert_eq!(compatible.optical_badge, OpticalNative, "{tag}");
        assert!(compatible.score > heavy.score, "{tag}");
        assert_eq!(
            rank(&label, None, &earc).score,
            rank(base, None, &earc).score,
            "{tag}"
        );
    }
    for tag in [
        "DTS-HD.MA.5.1",
        "DTS:X",
        "DDP5.1",
        "DD+5.1",
        "Dolby.Digital.Plus",
        "Dolby Digital +",
        "E-AC-3",
        "FLAC",
    ] {
        assert_eq!(
            rank(&format!("{base}.{tag}"), None, &optical).optical_badge,
            OpticalHeavy,
            "{tag}"
        );
    }
    let split = rank(
        "Film.2160p.REMUX.AC3",
        Some("Film.2160p.DTS-HD.MA.5.1.mkv"),
        &optical,
    );
    assert_eq!(split.parsed.audio, "DTS-HD");
    assert_eq!(split.optical_badge, OpticalNative);
}

#[test]
fn stereoscopic_veto_recognizes_metadata_and_leaves_title_words_alone() {
    let device = DeviceProfile::fire_tv_aftdct31("2d");
    for label in [
        "Film.1080p.3D.HSBS.BluRay",
        "Film.1080p.H-SBS",
        "Film.Half-SBS.1080p",
        "Film.1080p.SBS",
        "Film.x265.HOU",
        "Film.1080p.H-OU",
        "Film.Half-OU.1080p",
        "Film.1080p.Over-Under",
        "Film.3D.MVC.1080p",
        "Film.3D.SBS.1080p",
        "Film.3D.FSBS.1080p",
        "Film.2010.3D.Full.SBS.1080p",
        "Film.3D.TAB.1080p",
        "Film.HTAB.1080p",
        "Film.BluRay3D.1080p",
        "Film.2160p.BluRay.3D.REMUX.HDR10.AC3",
    ] {
        let mut candidates = [candidate(0, "Comet", label, None, GB)];
        rank_candidates(&mut candidates, &device);
        assert_eq!(candidates[0].score, i32::MIN, "{label}");
    }
    for label in [
        "Dredd.3D.2012.1080p.BluRay.x264",
        "3D.2023.1080p.WEB-DL",
        "Over-Under.2021.1080p.WEB-DL",
        "House of Wax.1080p.WEB-DL",
        "Show.S01E01.1080p.SBS.WEB-DL",
        "Show.S01E01.1080p.WEBRip.SBS",
        "Film.1080p.3DAnimation.WEB-DL",
    ] {
        let mut candidates = [candidate(0, "Comet", label, None, GB)];
        rank_candidates(&mut candidates, &device);
        assert!(candidates[0].score > 0, "{label}");
    }
    let mut candidates = [
        candidate(0, "Comet", "Film", Some("Film.1080p.HSBS.mkv"), GB),
        candidate(1, "Comet", "Film", Some("/3D/Film.1080p.BluRay.mkv"), GB),
    ];
    rank_candidates(&mut candidates, &device);
    assert_eq!((&*candidates[0].id, candidates[1].score), ("1", i32::MIN));
}

#[test]
fn parses_reported_torrentio_and_comet_results() {
    let torrentio = parse_release(TORRENTIO_TITLE, Some(TORRENTIO_FILE));
    assert_eq!(torrentio.resolution, 1080);
    assert_eq!(torrentio.codec, "HEVC");
    assert_eq!(torrentio.hdr, "SDR");
    assert_eq!(torrentio.audio, "AAC");
    assert_eq!(torrentio.channels, "5.1");
    assert!(torrentio.is_webdl);

    let comet = parse_release(COMET_TITLE, None);
    assert_eq!(comet.resolution, 720);
    assert_eq!(comet.codec, "AVC");
    assert_eq!(comet.audio, "EAC3");
    assert_eq!(comet.channels, "5.1");
    assert!(comet.is_webdl);
}

#[test]
fn recognizes_release_aliases() {
    for (label, height, codec) in [
        ("Film 2160 HEVC", 2160, "HEVC"),
        ("Film 4K H.265", 2160, "HEVC"),
        ("Film UHD x265", 2160, "HEVC"),
        ("Film.1080.AV1", 1080, "AV1"),
        ("Film.720.x264", 720, "AVC"),
        ("Film.480.H.264", 480, "AVC"),
        ("Film.480p.AVC", 480, "AVC"),
    ] {
        let release = parse_release(label, None);
        assert_eq!(
            (release.resolution, release.codec.as_str()),
            (height, codec),
            "{label}"
        );
    }

    for (label, hdr) in [
        ("Film.DV+HDR10", "DV+HDR10"),
        ("Film.HDR10.DoVi", "DV+HDR10"),
        ("Film.Dolby Vision", "DV"),
        ("Film.Dolby.Vision", "DV"),
        ("Film.HDR10+", "HDR10+"),
        ("Film.HDR10", "HDR10"),
        ("Film.HLG", "HLG"),
        ("Film.SDR", "SDR"),
    ] {
        assert_eq!(parse_release(label, None).hdr, hdr, "{label}");
    }

    for (label, audio, channels) in [
        ("Film.TRUEHD.7.1.Atmos", "TRUEHD", "7.1"),
        ("Film.ATMOS.7.1", "TRUEHD", "7.1"),
        ("Film.DDP5.1.Atmos", "EAC3", "5.1"),
        ("Film.DTS-HD MA 7.1", "DTS-HD", "7.1"),
        ("Film.DTS-MA 5.1", "DTS-HD", "5.1"),
        ("Film.DTS:X.7.1", "DTS-HD", "7.1"),
        ("Film.DTSHDMA7.1", "DTS-HD", "7.1"),
        ("Film.EAC3.5.1", "EAC3", "5.1"),
        ("Film.DD+5.1", "EAC3", "5.1"),
        ("Film.AC3.5.1", "AC3", "5.1"),
        ("Film.DD5.1", "AC3", "5.1"),
        ("Film.DTS.5.1", "DTS", "5.1"),
        ("Film.AAC2.0", "AAC", "2.0"),
        ("Film.FLAC.2.0", "PCM", "2.0"),
        ("Film.PCM.2.0", "PCM", "2.0"),
        ("Film.AC3.2.0.DTS-HD.MA.5.1", "DTS-HD", "5.1"),
    ] {
        let release = parse_release(label, None);
        assert_eq!(
            (release.audio.as_str(), release.channels.as_str()),
            (audio, channels),
            "{label}"
        );
    }
}

#[test]
fn classifies_sources_and_prioritizes_filename_tags() {
    for source in ["CAM", "TS", "HDCAM", "TELESYNC", "SCR", "DVDSCR"] {
        assert!(
            parse_release(&format!("Film.720p.{source}.mkv"), None).is_cam,
            "{source}"
        );
    }
    for source in ["WEB-DL", "WEBRip", "WEB.RIP"] {
        assert!(
            parse_release(&format!("Film.720p.{source}.mkv"), None).is_webdl,
            "{source}"
        );
    }
    assert!(parse_release(UHD_REMUX, None).is_remux);
    assert_eq!(KernelRelease::parse("Film.1080p.Blu-Ray", None).source, 1);

    let release = parse_release(
        "Film 2160p AV1 Dolby Vision TRUEHD 7.1",
        Some("CAM/Season 01/Film.S01E03.1080p.WEB-DL.HDR10.x264.DD5.1.ts"),
    );
    assert_eq!(release.resolution, 1080);
    assert_eq!(release.codec, "AVC");
    assert_eq!(release.hdr, "DV+HDR10");
    assert_eq!(release.audio, "AC3");
    assert_eq!(release.channels, "5.1");
    assert!(release.is_webdl);
    assert!(!release.is_cam);

    let transport = "Film.S01E03.1080p.WEB-DL.ts";
    assert!(!parse_release(transport, Some(transport)).is_cam);
    assert!(parse_release("Film HDCAM", Some("Film.1080p.x264.mkv")).is_cam);
    assert_eq!(
        parse_release("Film 5.1", Some("Film.1080p.AC3.mkv")).channels,
        "5.1"
    );
    assert_eq!(
        parse_release("Film TrueHD 7.1", Some("Film.1080p.AC3.mkv")).channels,
        ""
    );
}

#[test]
fn parses_dolby_vision_profile_and_layer_aliases() {
    for (marker, expected) in [
        ("FEL", Fel),
        ("MEL", Mel),
        ("P7", Profile7),
        ("Profile 7", Profile7),
        ("Profile.7", Profile7),
        ("DV7", Profile7),
        ("DV.P7", Profile7),
        ("P8", Profile8),
        ("Profile 8", Profile8),
        ("Profile.8", Profile8),
        ("DV8", Profile8),
        ("DV.P8", Profile8),
        ("P8.1", Profile8),
        ("P8.1.10bit", Profile8),
        ("P8.4", Profile8),
        ("DV-P7-FEL", Fel),
        ("Hybrid", Hybrid),
        ("P5", Profile5),
        ("Profile 5", Profile5),
        ("DV5", Profile5),
        ("DV.P5", Profile5),
    ] {
        let label = format!("Film.2024.2160p.UHD.BluRay.REMUX.DoVi.HDR10.[{marker}].HEVC-GRP");
        let release = parse_release(&label, None);
        assert_eq!(release.dv_profile, Some(expected), "{label}");
        assert_eq!(release.hdr, "DV+HDR10", "{label}");
    }
    for marker in ["DV7", "DV.P7", "DV8", "DV.P8", "DV5", "DV.P5"] {
        let label = format!("Film.2024.2160p.HEVC.{marker}");
        assert_eq!(parse_release(&label, None).hdr, "DV", "{label}");
    }
    assert_eq!(
        parse_release(UHD_REMUX, None).dv_profile,
        Some(LikelyProfile7)
    );
    for tag in ["HDR10+", "HDR10Plus"] {
        let label = format!("Film.2024.2160p.UHD.BluRay.REMUX.DV.FEL.{tag}.HEVC");
        let plus = parse_release(&label, None);
        assert_eq!(
            (plus.hdr.as_str(), plus.dv_profile),
            ("DV+HDR10", Some(Fel))
        );
    }
}

#[test]
fn ignores_dolby_vision_profile_lookalikes() {
    for title in ["MEL", "Hybrid", "Profile.7", "P7", "FEL"] {
        let label = format!("{title}.2024.2160p.UHD.BluRay.REMUX.DV.HDR10.HEVC-GRP.mkv");
        assert_eq!(
            parse_release(&label, None).dv_profile,
            Some(LikelyProfile7),
            "{label}"
        );
    }
    for marker in [
        "FELLOW",
        "Melancholia",
        "Hybridize",
        "P70",
        "Profile.70",
        "xDV7",
        "DV70",
        "FEL2",
        "P8K",
        "P8.10",
        "DV7.1",
        "DVDSCR",
        "DVRip",
    ] {
        let label = format!("Film.2024.2160p.WEB-DL.DoVi.HEVC.{marker}.mkv");
        assert_eq!(parse_release(&label, None).dv_profile, None, "{label}");
    }
    for group in ["HYBRID.mkv", "HYBRID 🇫🇷", "MEL.mp4", "P8\n💾 52 GB"] {
        let label = format!("Film.2024.2160p.UHD.BluRay.REMUX.DV.HDR10.HEVC-{group}");
        assert_eq!(
            parse_release(&label, None).dv_profile,
            Some(LikelyProfile7),
            "{label}"
        );
    }
    let pre_resolution = parse_release(
        "Film.2024.Hybrid.2160p.UHD.BluRay.REMUX.DV.HDR10Plus.HEVC",
        None,
    );
    assert_eq!(
        (pre_resolution.hdr.as_str(), pre_resolution.dv_profile),
        ("DV+HDR10", Some(LikelyProfile7))
    );
    let non_dv = parse_release("Film.2024.2160p.BluRay.HDR10.HEVC.P7.Hybrid.MEL", None);
    assert_eq!((non_dv.hdr.as_str(), non_dv.dv_profile), ("HDR10", None));
}

#[test]
fn merges_explicit_dolby_vision_evidence_before_source_inference() {
    let filename = "Film.2024.2160p.UHD.BluRay.REMUX.DV.P8.1.HEVC.mkv";
    let release = parse_release(
        "Film.2024.2160p.UHD.BluRay.REMUX.DV.P7.FEL.HDR10",
        Some(filename),
    );
    assert_eq!(
        (release.hdr.as_str(), release.dv_profile),
        ("DV+HDR10", Some(Profile8))
    );
    assert_eq!(
        parse_release(
            "Film.2024.2160p.UHD.BluRay.REMUX.DV.P7.FEL.HDR10",
            Some("Film.2024.2160p.UHD.BluRay.REMUX.DV.Hybrid.HEVC.mkv"),
        )
        .dv_profile,
        Some(Fel)
    );
    assert_eq!(
        parse_release(
            "Film.2024.2160p.UHD.BluRay.REMUX.P7.MEL",
            Some("Season.P8/Film.2024.2160p.UHD.BluRay.REMUX.DV.P7.HDR10.HEVC.mkv"),
        )
        .dv_profile,
        Some(Mel)
    );
    assert_eq!(
        parse_release(
            "Film.2024.2160p.UHD.BluRay.REMUX.DV.HDR10.P8",
            Some("Film.2024.2160p.UHD.BluRay.REMUX.DV.HEVC.mkv"),
        )
        .dv_profile,
        Some(Profile8)
    );
}

#[test]
fn ranks_dolby_vision_releases_for_android_and_fel_capable_devices() {
    let releases = [
        (
            "Film.2024.2160p.UHD.BluRay.REMUX.DV.P7.FEL.HDR10.HEVC.DDP5.1",
            54,
        ),
        ("Film.2024.2160p.UHD.BluRay.REMUX.DV.HDR10.HEVC.DDP5.1", 53),
        ("Film.2024.2160p.UHD.BluRay.REMUX.HDR10.HEVC.DDP5.1", 52),
        (
            "Film.2024.2160p.UHD.BluRay.DV.P8.1.Hybrid.HDR10.HEVC.DDP5.1",
            32,
        ),
        (
            "Film.2024.2160p.UHD.BluRay.REMUX.DV.P7.MEL.HDR10.HEVC.DDP5.1",
            51,
        ),
        ("Film.2024.2160p.UHD.BluRay.REMUX.DV7.FEL.HEVC.DDP5.1", 52),
        (
            "Film.2024.2160p.UHD.BluRay.REMUX.DV.Hybrid.HDR10.HEVC.DDP5.1",
            50,
        ),
        ("Film.2024.2160p.WEB-DL.DV.HEVC.DDP5.1", 18),
        ("Film.2024.2160p.WEB-DL.DV5.HEVC.DDP5.1", 19),
    ];
    let mut device = DeviceProfile::chromecast_sabrina("android");
    for audio in [
        AudioOutputProfile::OpticalSpdif,
        AudioOutputProfile::StereoPcm,
        AudioOutputProfile::HdmiEarc,
    ] {
        device.audio_output = audio;
        let mut ranked: Vec<_> = releases
            .iter()
            .enumerate()
            .map(|(id, &(title, size))| candidate(id, "scraper", title, None, size * GB))
            .collect();
        device.supports_dv_fel = false;
        rank_candidates(&mut ranked, &device);
        let ids: Vec<_> = ranked.iter().map(|source| source.id.as_str()).collect();
        assert_eq!(
            ids,
            ["4", "6", "2", "7", "8", "3", "0", "1", "5"],
            "{audio:?}"
        );
        assert!(ranked[6].score > 0, "HDR10 fallback is still a candidate");
        assert!(ranked[8].score < 0, "DV-only FEL must not auto-play");
        for source in &ranked {
            assert_eq!(
                score_candidate(
                    &source.parsed,
                    source.size_bytes,
                    source.seeders,
                    source.cached,
                    &device
                ),
                (source.score, source.optical_badge),
                "{}",
                source.raw_title
            );
        }
        device.supports_dv_fel = true;
        rank_candidates(&mut ranked, &device);
        let score = |id| ranked.iter().find(|source| source.id == id).unwrap().score;
        for id in ["0", "1", "5"] {
            assert_eq!(score(id), score("4"), "{audio:?}: {id}");
            assert!(score(id) > score("2"), "{audio:?}: {id}");
        }
    }
}

#[test]
fn requires_both_dolby_vision_and_fel_support_without_hdr10_fallback() {
    let fallback = parse_release(UHD_REMUX, None);
    let mut legacy = fallback.clone();
    legacy.dv_profile = None;
    let dv_only = parse_release("Film.2024.2160p.BluRay.REMUX.DV7.FEL.HEVC.TrueHD.7.1", None);
    let hdr10 = parse_release("Film.2024.2160p.BluRay.REMUX.HDR10.HEVC.TrueHD.7.1", None);
    let mut device = DeviceProfile::chromecast_sabrina("test");
    device.audio_output = AudioOutputProfile::HdmiEarc;
    let score = |release: &ParsedRelease, device: &DeviceProfile| {
        score_candidate(release, 0, u32::MAX, true, device).0
    };

    assert_eq!(score(&fallback, &device), score(&legacy, &device));
    assert!(score(&hdr10, &device) > score(&fallback, &device));
    assert!(score(&dv_only, &device) < 0);
    device.supports_hdr10 = false;
    assert!(score(&fallback, &device) < 0);
    device.supports_dv_fel = true;
    assert_eq!(score(&fallback, &device), score(&dv_only, &device));
    assert!(score(&dv_only, &device) > 0);
    device.supports_dolby_vision = false;
    assert!(score(&dv_only, &device) < 0);
    device.supports_hdr10 = true;
    assert_eq!(score(&fallback, &device), score(&hdr10, &device));
}

#[test]
fn handles_empty_and_untrusted_text() {
    for (title, filename) in [
        ("", None),
        ("", Some("")),
        ("", Some("C:\\CAM\\S01\\")),
        ("Cats 🎬 DTSoundcam AV10 HDR10bit 10800 4KTV 12.0", None),
    ] {
        let release = parse_release(title, filename);
        assert_eq!(release.resolution, 0);
        assert_eq!(release.codec, "UNKNOWN");
        assert_eq!(release.hdr, "SDR");
        assert_eq!(release.audio, "UNKNOWN");
        assert_eq!(release.channels, "");
        assert!(!release.is_cam);
    }
    assert_eq!(parse_release("東京\0[1080p].h264", None).resolution, 1080);
}

#[test]
fn applies_optical_audio_and_cache_weights() {
    let fire_tv = DeviceProfile::fire_tv_aftdct31("optical");
    for (tag, expected_score, expected_badge) in [
        ("AC3", 180, OpticalNative),
        ("DTS", 180, OpticalNative),
        ("PCM", 180, OpticalNative),
        ("EAC3", -40, OpticalDownmix),
        ("DD+", -40, OpticalDownmix),
        ("TrueHD", -220, OpticalHeavy),
        ("DTS-HD", -220, OpticalHeavy),
        ("AAC", 0, Unknown),
    ] {
        let parsed = parse_release(tag, None);
        assert_eq!(
            score_candidate(&parsed, 0, 0, false, &fire_tv),
            (expected_score, expected_badge),
            "{tag}"
        );
        assert_eq!(
            score_candidate(&parsed, 0, 0, true, &fire_tv),
            (expected_score + 1000, expected_badge),
            "{tag}"
        );
    }
    assert_eq!(
        score_candidate(&parse_release("720p TS", None), 0, 0, true, &fire_tv).0,
        score_candidate(&parse_release("720p", None), 0, 0, true, &fire_tv).0 - 2500,
    );
}

#[test]
fn prefers_two_channel_audio_in_stereo_mode() {
    let mut device = DeviceProfile::fire_tv_aftdct31("stereo");
    device.audio_output = AudioOutputProfile::StereoPcm;
    let score = |label| score_candidate(&parse_release(label, None), 0, 0, false, &device);
    for stereo in ["AAC2.0", "PCM 2.0", "AC3 2.0"] {
        assert_eq!(score(stereo), (180, Unknown));
        assert!(score(stereo).0 > score("AC3 5.1").0);
        assert!(score(stereo).0 > score("TrueHD 7.1").0);
    }
}

#[test]
fn honors_device_video_and_bitrate_limits() {
    let mut device = DeviceProfile::chromecast_sabrina("sabrina");
    let dual_layer = parse_release("1080p HEVC DV HDR10", None);
    let dv = parse_release("1080p HEVC Dolby Vision", None);
    let mut score = score_candidate(&dv, 0, 0, true, &device).0;

    device.supports_dolby_vision = false;
    assert!(score_candidate(&dual_layer, 0, 0, true, &device).0 > 1000);
    assert!(score_candidate(&dv, 0, 0, true, &device).0 < score - 1000);

    device.supports_hdr10 = false;
    assert!(score_candidate(&dual_layer, 0, 0, true, &device).0 < score - 1000);

    let hevc = parse_release("1080p HEVC", None);
    score = score_candidate(&hevc, 0, 0, true, &device).0;
    device.supports_hevc = false;
    assert!(score_candidate(&hevc, 0, 0, true, &device).0 < score - 1000);

    let hd = parse_release("1080p AVC", None);
    let uhd = parse_release("2160p AVC", None);
    let rank = |parsed: &ParsedRelease, size, profile: &DeviceProfile| {
        score_candidate(parsed, size, 0, true, profile).0
    };
    assert!(rank(&uhd, 0, &device) > rank(&hd, 0, &device));
    device.max_height = 1080;
    assert!(rank(&uhd, 0, &device) < rank(&hd, 0, &device));

    let budget = u64::from(device.max_bitrate_mbps) * 900_000_000;
    assert_eq!(rank(&hd, budget, &device), rank(&hd, 1, &device));
    assert!(rank(&hd, budget + 1, &device) < rank(&hd, budget, &device));
    assert!(rank(&hd, 120 * GB, &device) < rank(&hd, 65 * GB, &device));
    assert!(rank(&hd, u64::MAX, &device) < rank(&hd, 120 * GB, &device));
}

#[test]
fn ranks_for_optical_earc_and_sabrina() {
    let releases = [
        candidate(0, "Torrentio", UHD_REMUX, None, 50 * GB),
        candidate(1, "Comet", UHD_AC3, None, 16 * GB),
        candidate(2, "Comet", UHD_AV1, None, 10 * GB),
        candidate(3, "Torrentio", UHD_CAM, None, 3 * GB),
        candidate(4, "Torrentio", TORRENTIO_TITLE, Some(TORRENTIO_FILE), GB),
        candidate(5, "Comet", COMET_TITLE, None, GB),
    ];
    let fire_tv = DeviceProfile::fire_tv_aftdct31("fire-tv");
    let mut earc = fire_tv.clone();
    earc.audio_output = AudioOutputProfile::HdmiEarc;
    let sabrina = DeviceProfile::chromecast_sabrina("sabrina");

    for (device, expected_top, expected_badge) in [
        (&fire_tv, "1", OpticalNative),
        (&earc, "0", Unknown),
        (&sabrina, "1", OpticalNative),
    ] {
        let mut ranked = releases.clone();
        rank_candidates(&mut ranked, device);
        assert_eq!(ranked[0].id, expected_top, "{}", device.model);
        assert_eq!(ranked[0].optical_badge, expected_badge);
        assert_eq!(ranked.last().unwrap().id, "3");
        assert!(ranked.windows(2).all(|pair| pair[0].score >= pair[1].score));
        for candidate in ranked {
            assert_eq!(
                (candidate.score, candidate.optical_badge),
                score_candidate(
                    &candidate.parsed,
                    candidate.size_bytes,
                    candidate.seeders,
                    candidate.cached,
                    device
                ),
            );
        }
    }

    let av1 = parse_release(UHD_AV1, None);
    let av1_score = |device| score_candidate(&av1, 10 * GB, 0, true, device).0;
    assert!(av1_score(&sabrina) < av1_score(&fire_tv) - 1000);
}

#[test]
fn supports_parallel_callers_and_preserves_tie_order() {
    std::thread::scope(|scope| {
        for id in 0..4 {
            scope.spawn(move || {
                let device = DeviceProfile::fire_tv_aftdct31(id.to_string());
                let mut candidates = [
                    candidate(1, "Torrentio", UHD_AC3, None, 16 * GB),
                    candidate(0, "Comet", UHD_AC3, None, 16 * GB),
                ];
                rank_candidates(&mut candidates, &device);
                assert_eq!(candidates[0].score, candidates[1].score);
                assert_eq!(candidates[0].id, "1");
                assert_eq!(candidates[0].optical_badge, OpticalNative);
            });
        }
    });
}

#[test]
fn ranks_500_candidates_under_five_milliseconds() {
    assert_eq!(kernel_engine_name(), "goose-c");
    let device = DeviceProfile::fire_tv_aftdct31("latency");
    let fixtures = [
        candidate(0, "Torrentio", TORRENTIO_TITLE, Some(TORRENTIO_FILE), GB),
        candidate(0, "Comet", COMET_TITLE, None, 4 * GB),
        candidate(0, "Comet", UHD_REMUX, None, 65 * GB),
        candidate(0, "Comet", UHD_AV1, None, 10 * GB),
        candidate(0, "Torrentio", UHD_CAM, None, 2 * GB),
    ];
    let mut candidates: Vec<_> = (0..500)
        .map(|i| {
            let mut candidate = fixtures[i % fixtures.len()].clone();
            candidate.id = i.to_string();
            candidate.seeders = (i % 113) as u32;
            candidate.cached = i % 4 != 0;
            candidate
        })
        .collect();

    let start = Instant::now();
    rank_candidates(&mut candidates, &device);
    let elapsed = start.elapsed();

    println!("ranked {} candidates in {elapsed:?}", candidates.len());
    assert!(
        candidates
            .windows(2)
            .all(|pair| pair[0].score >= pair[1].score)
    );
    assert_eq!(candidates[0].parsed.resolution, 2160);
    assert_eq!(candidates[0].optical_badge, OpticalNative);
    assert!(candidates.iter().all(|candidate| candidate.score != 0));
    if std::env::var_os("VELVET_PERF_GATES").is_some() {
        assert!(
            elapsed < Duration::from_millis(5),
            "ranking took {elapsed:?}"
        );
    }
}

#[test]
fn explicit_pixel_dimensions_set_resolution_when_tags_are_missing() {
    // Live Fire TV regression: parsed as resolution 0 (SD) before the post-pass.
    let dune = "Dune-Part-Three_IMAX_TLR-1_3840x2160_HEVC_10bit_DTS-HD_MA_AC3_51.mkv";
    let parsed = parse_release(dune, None);
    assert_eq!(parsed.resolution, 2160);
    assert_eq!(parsed.codec, "HEVC");
    assert_eq!(parse_release("Trailer", Some(dune)).resolution, 2160);

    for (label, expected) in [
        ("Movie.2024.4096x2160.DCP.mkv", 2160),
        ("Movie 2024 1920x1080 x264 AAC", 1080),
        ("Movie.2024.1920X800.scope.mkv", 1080),
        ("Movie_1280×720_AVC.mp4", 720),
        ("Movie.2024.1280x720.WEB.mkv", 720),
        ("Show.S01E01.720x480.DVDRip.avi", 0),
        ("Movie.2024.x264.AAC", 0),
        ("Movie 12345x2160 junk", 0),
        ("Фильм ☃ 1920×1080 русский", 1080),
        ("Матрица 3840×2160", 2160),
        ("1280×7200 ×× x", 0),
    ] {
        assert_eq!(parse_release(label, None).resolution, expected, "{label}");
    }
    // Explicit tags still win over dimensions.
    assert_eq!(
        parse_release("Movie.2024.1080p.3840x2160.mkv", None).resolution,
        1080
    );
}

#[test]
fn pixel_dimension_tier_ranks_uhd_above_sd() {
    let device = DeviceProfile::chromecast_sabrina("test");
    let mut candidates = vec![
        candidate(
            0,
            "a",
            "Dune-Part-Three_IMAX_TLR-1_3840x2160_HEVC_10bit_DTS-HD_MA_AC3_51.mkv",
            None,
            2 * GB,
        ),
        candidate(1, "b", "Dune.Part.Three.Trailer.HEVC.AC3.mkv", None, 2 * GB),
    ];
    rank_candidates(&mut candidates, &device);
    let uhd = candidates.iter().find(|c| c.id == "0").unwrap();
    let sd = candidates.iter().find(|c| c.id == "1").unwrap();
    assert_eq!(uhd.parsed.resolution, 2160);
    assert!(
        uhd.score > sd.score,
        "uhd {} vs untagged {}",
        uhd.score,
        sd.score
    );
}
