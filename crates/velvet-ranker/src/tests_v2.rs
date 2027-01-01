use super::*;
use std::time::{Duration, Instant};
use velvet_proto::{DeviceProfile, OpticalAudioBadge, ParsedRelease, StreamCandidate};

const GB: u64 = 1_000_000_000;

// Independent expected release tag bits.
const TAG_DUAL_AUDIO: u16 = 1;
const TAG_MULTI_SUB: u16 = 2;
const TAG_RAW: u16 = 4;
const TAG_HARDSUB: u16 = 8;
const TAG_UPSCALE: u16 = 32;
const TAG_HDTV: u16 = 64;
const TAG_DUB: u16 = 128;
const TAG_FLAC: u16 = 256;
const TAG_OPUS: u16 = 512;

fn fire_tv() -> DeviceCaps {
    DeviceCaps::from(&DeviceProfile::fire_tv_aftdct31("v2"))
}

fn earc() -> DeviceCaps {
    DeviceCaps {
        audio_output: AudioOutputProfile::HdmiEarc,
        ..fire_tv()
    }
}

fn movie() -> RoomPrefs {
    RoomPrefs {
        domain: Domain::Movie,
        audio_mode: AudioMode::Original,
        duration_secs: 7200,
        duration_trusted: true,
    }
}

fn anime(mode: AudioMode) -> RoomPrefs {
    RoomPrefs {
        domain: Domain::Anime,
        audio_mode: mode,
        duration_secs: 1440,
        duration_trusted: true,
    }
}

fn plain() -> CandidateSignals {
    CandidateSignals::default()
}

fn with_truth(truth: ContainerTruth) -> CandidateSignals {
    CandidateSignals {
        truth: Some(truth),
        ..CandidateSignals::default()
    }
}

fn score(
    title: &str,
    caps: &DeviceCaps,
    room: &RoomPrefs,
    signals: &CandidateSignals,
) -> ScoreResult {
    score_release_v2(title, None, 10 * GB, 50, true, caps, room, signals)
}

fn mkv_truth() -> ContainerTruth {
    ContainerTruth {
        container: TruthContainer::Mkv,
        vcodec: Some(TruthCodec::Hevc),
        height: 2160,
        bit_depth: 10,
        cues: TruthCues::Present,
        tracks_complete: true,
        ..ContainerTruth::default()
    }
}

fn candidate(id: usize, title: &str, size_bytes: u64) -> StreamCandidate {
    StreamCandidate {
        id: id.to_string(),
        provider: "scraper".into(),
        debrid_provider: None,
        raw_title: title.into(),
        filename: None,
        info_hash: None,
        file_idx: None,
        direct_url: None,
        size_bytes,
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

// Field extractors for the Movie/TV block (bits 29..12).
fn hdr_fit(result: ScoreResult) -> u64 {
    (result.key >> 22) & 7
}

fn audio_fit(result: ScoreResult) -> u64 {
    (result.key >> 19) & 7
}

fn bitrate_fit(result: ScoreResult) -> u64 {
    (result.key >> 12) & 15
}

#[test]
fn parser_reads_bit_depth_revisions_and_anime_tags() {
    let hi10 = KernelRelease::parse("[Group] Show - 01v2 [1080p Hi10P].mkv", None);
    assert_eq!(
        (hi10.height, hi10.bit_depth, hi10.codec, hi10.revision),
        (1080, 10, 1, 2)
    );

    let bd = KernelRelease::parse(
        "Show S01E01 1080p BD x264 10bit FLAC Dual Audio Multi-Subs",
        None,
    );
    assert_eq!((bd.bit_depth, bd.source, bd.codec), (10, 1, 1));
    assert_eq!(
        bd.tags & (TAG_DUAL_AUDIO | TAG_MULTI_SUB | TAG_FLAC),
        TAG_DUAL_AUDIO | TAG_MULTI_SUB | TAG_FLAC
    );

    let raws = KernelRelease::parse(
        "[Leopard-Raws] Show - 03 (BS11 1280x720 x264 AAC).mp4",
        None,
    );
    assert_ne!(raws.tags & TAG_RAW, 0);
    // A film titled "Raw" names no release metadata before the word.
    assert_eq!(
        KernelRelease::parse("Raw (2016) 1080p BluRay x264", None).tags & TAG_RAW,
        0
    );
    assert_ne!(
        KernelRelease::parse("Show 1080p RAW x264", None).tags & TAG_RAW,
        0
    );

    for (label, tag) in [
        ("Show 1080p WEB-DL Opus 2.0", TAG_OPUS),
        ("Show 2160p WEB-DL AI Upscale", TAG_UPSCALE),
        ("Show 720p HDTV x264", TAG_HDTV),
        ("Show 1080p WEB-DL HC", TAG_HARDSUB),
        ("Show [Hardsub] 1080p", TAG_HARDSUB),
        ("Show 1080p English Dub", TAG_DUB),
        ("Show 1080p WEB-DL Dual", TAG_DUAL_AUDIO),
    ] {
        assert_ne!(KernelRelease::parse(label, None).tags & tag, 0, "{label}");
    }
    // Bare "HC" or "Dual" before any metadata is a title word.
    assert_eq!(
        KernelRelease::parse("HC 1080p WEB-DL", None).tags & TAG_HARDSUB,
        0
    );
    assert_eq!(
        KernelRelease::parse("Dual 2022 1080p WEB-DL", None).tags & TAG_DUAL_AUDIO,
        0
    );

    assert_eq!(KernelRelease::parse("Show v3 1080p", None).revision, 3);
    assert_eq!(
        KernelRelease::parse("Show S01E03v4 1080p", None).revision,
        0,
        "S01E03v4 is one word"
    );
    assert_eq!(KernelRelease::parse("Show - 03v4 1080p", None).revision, 4);
    assert_eq!(
        KernelRelease::parse("Show.2160p.HDR10.HEVC", None).bit_depth,
        0
    );
    assert_eq!(KernelRelease::parse("Film.12bit.2160p", None).bit_depth, 12);
    assert_eq!(KernelRelease::parse("Film BDRemux 1080p", None).source, 4);
    // The filename's tags merge with the label's.
    let merged = KernelRelease::parse("Show 1080p Dual Audio", Some("Show.01v2.10bit.mkv"));
    assert_eq!((merged.bit_depth, merged.revision), (10, 2));
    assert_ne!(merged.tags & TAG_DUAL_AUDIO, 0);
}

#[test]
fn every_veto_bit_fires_on_its_evidence() {
    let fire = fire_tv();
    let room = movie();
    let sabrina = DeviceCaps::from(&DeviceProfile::chromecast_sabrina("v2"));

    assert_eq!(
        score("Film.2160p.WEB-DL.AV1.AC3.5.1", &sabrina, &room, &plain()).veto,
        VETO_CODEC_UNSUPPORTED
    );
    assert_eq!(
        score("Film.2160p.WEB-DL.AV1.AC3.5.1", &fire, &room, &plain()).veto,
        0
    );

    // Hi10P: AVC at 10 bits without a hardware decoder, from the name or the bytes.
    assert_eq!(
        score("Show.1080p.x264.10bit.AAC", &fire, &room, &plain()).veto,
        VETO_HI10P_NO_HW_DECODE
    );
    assert_eq!(
        score("Show.1080p.x265.10bit.AAC", &fire, &room, &plain()).veto,
        0
    );
    let hi10_hw = DeviceCaps {
        has_hi10p_hw: true,
        ..fire
    };
    assert_eq!(
        score("Show.1080p.x264.10bit.AAC", &hi10_hw, &room, &plain()).veto,
        0
    );
    let avc10 = with_truth(ContainerTruth {
        vcodec: Some(TruthCodec::Avc),
        height: 1080,
        ..mkv_truth()
    });
    assert_eq!(
        score("Show.1080p.WEB-DL.AAC", &fire, &room, &avc10).veto,
        VETO_HI10P_NO_HW_DECODE
    );

    // Dolby Vision: explicit FEL without an HDR10 base cannot play on a non-FEL display.
    let fel = "Film.2160p.BluRay.REMUX.DV7.FEL.HEVC.TrueHD.7.1";
    assert_eq!(
        score(fel, &fire, &room, &plain()).veto,
        VETO_DV_EL_UNSUPPORTED
    );
    assert_eq!(
        score(
            fel,
            &DeviceCaps {
                supports_dv_fel: true,
                ..fire
            },
            &room,
            &plain()
        )
        .veto,
        0
    );
    assert_eq!(
        score(
            "Film.2160p.BluRay.REMUX.DV7.FEL.HDR10.HEVC.TrueHD.7.1",
            &fire,
            &room,
            &plain()
        )
        .veto,
        0
    );
    let no_dv = DeviceCaps {
        supports_dolby_vision: false,
        ..fire
    };
    assert_eq!(
        score("Film.2160p.WEB-DL.DV5.HEVC.AC3", &no_dv, &room, &plain()).veto,
        VETO_DV_EL_UNSUPPORTED
    );

    // Over the link budget: 65 Mbps * 1.15 is about 67.3 GB over two hours.
    let uhd = "Film.2160p.WEB-DL.HDR10.HEVC.AC3.5.1";
    let link = |size, room: &RoomPrefs, signals: &CandidateSignals| {
        score_release_v2(uhd, None, size, 10, true, &fire, room, signals).veto
    };
    assert_eq!(link(70 * GB, &room, &plain()), VETO_OVER_LINK);
    assert_eq!(link(60 * GB, &room, &plain()), 0);
    assert_eq!(
        link(
            70 * GB,
            &RoomPrefs {
                duration_trusted: false,
                ..room
            },
            &plain()
        ),
        0,
        "guessed runtime"
    );
    let pack = CandidateSignals {
        size_trusted: false,
        ..plain()
    };
    assert_eq!(link(70 * GB, &room, &pack), 0, "season-pack size");
    assert_eq!(
        link(u64::MAX, &room, &plain()),
        VETO_OVER_LINK,
        "overflow-safe"
    );
    // A verified per-file size counts even when the scraper's does not.
    let verified = CandidateSignals {
        size_trusted: false,
        ..with_truth(ContainerTruth {
            verified_size_bytes: 70 * GB,
            verified_duration_secs: 7200,
            ..mkv_truth()
        })
    };
    assert_ne!(
        link(
            GB,
            &RoomPrefs {
                duration_trusted: false,
                ..room
            },
            &verified
        ) & VETO_OVER_LINK,
        0
    );

    assert_eq!(
        score("Film.2024.1080p.HDCAM.x264.AAC", &fire, &room, &plain()).veto,
        VETO_CAM
    );

    let sbs = score("Film.1080p.3D.HSBS.BluRay.AC3", &fire, &room, &plain());
    assert_eq!((sbs.veto, sbs.compat_score()), (VETO_3D_SBS, i32::MIN));
    assert_eq!(
        score("Show.S01E01.1080p.SBS.WEB-DL.AAC", &fire, &room, &plain()).veto,
        0,
        "SBS broadcaster"
    );
    let stereo_mode = with_truth(ContainerTruth {
        stereo_3d: true,
        ..mkv_truth()
    });
    assert_eq!(
        score("Film.1080p.BluRay.AC3", &fire, &room, &stereo_mode).veto,
        VETO_3D_SBS
    );

    let legacy = CandidateSignals {
        legacy_container: true,
        ..plain()
    };
    assert_eq!(
        score("Film.720p.XviD.AC3", &fire, &room, &legacy).veto,
        VETO_LEGACY_CONTAINER
    );
    let avi = with_truth(ContainerTruth {
        container: TruthContainer::Avi,
        ..ContainerTruth::default()
    });
    assert_eq!(
        score("Film.720p.AC3", &fire, &room, &avi).veto,
        VETO_LEGACY_CONTAINER
    );

    let no_cues = with_truth(ContainerTruth {
        cues: TruthCues::Absent,
        ..mkv_truth()
    });
    assert_eq!(score(uhd, &fire, &room, &no_cues).veto, VETO_NOT_SEEKABLE);
    let unknown_cues = with_truth(ContainerTruth {
        cues: TruthCues::Unknown,
        ..mkv_truth()
    });
    assert_eq!(score(uhd, &fire, &room, &unknown_cues).veto, 0);

    let ordered = with_truth(ContainerTruth {
        has_ordered_chapters: true,
        ..mkv_truth()
    });
    assert_eq!(
        score(uhd, &fire, &room, &ordered).veto,
        VETO_ORDERED_CHAPTERS
    );
    let follows = DeviceCaps {
        supports_ordered_chapters: true,
        ..fire
    };
    assert_eq!(score(uhd, &follows, &room, &ordered).veto, 0);

    let ambiguous = CandidateSignals {
        identity: IdentityTier::Ambiguous,
        ..plain()
    };
    assert_eq!(
        score(uhd, &fire, &room, &ambiguous).veto,
        VETO_IDENTITY_AMBIGUOUS
    );

    // Raw anime: vetoed for an anime room only.
    let raw = "[Ohys-Raws] Show - 01 (BS11 1280x720 x264 AAC).mp4";
    assert_eq!(
        score(raw, &fire, &anime(AudioMode::Sub), &plain()).veto,
        VETO_NO_TARGET_SUB_OR_AUDIO
    );
    assert_eq!(score(raw, &fire, &room, &plain()).veto, 0);
    // With full subtitles off a raw is fine, but it is still no dub.
    let optional = CandidateSignals {
        dialogue_optional: true,
        ..plain()
    };
    for (mode, veto) in [
        (AudioMode::Sub, 0),
        (AudioMode::Original, 0),
        (AudioMode::DualPreferred, 0),
        (AudioMode::Dub, VETO_NO_TARGET_SUB_OR_AUDIO),
    ] {
        let scored = score(raw, &fire, &anime(mode), &optional);
        assert_eq!(scored.veto, veto, "{mode:?}");
    }
    let mute = with_truth(ContainerTruth {
        vcodec: Some(TruthCodec::Avc),
        bit_depth: 8,
        height: 1080,
        ..mkv_truth()
    });
    assert_eq!(
        score(
            "[G] Show - 01 [1080p]",
            &fire,
            &anime(AudioMode::Sub),
            &mute
        )
        .veto,
        VETO_NO_TARGET_SUB_OR_AUDIO
    );
    let partial = with_truth(ContainerTruth {
        tracks_complete: false,
        ..mkv_truth()
    });
    assert_eq!(
        score(
            "[G] Show - 01 [1080p HEVC]",
            &fire,
            &anime(AudioMode::Sub),
            &partial
        )
        .veto,
        0
    );

    let failing = |fails| CandidateSignals {
        outcome: OutcomeSignal {
            decoder_fails: fails,
            ..Default::default()
        },
        ..plain()
    };
    assert_eq!(
        score(uhd, &fire, &room, &failing(2)).veto,
        VETO_OUTCOME_FAILED
    );
    assert_eq!(score(uhd, &fire, &room, &failing(1)).veto, 0);

    let hd_tv = DeviceCaps {
        max_height: 1080,
        ..fire
    };
    assert_eq!(
        score(uhd, &hd_tv, &room, &plain()).veto,
        VETO_OVER_RESOLUTION
    );
    assert_eq!(
        score("Film.1080p.WEB-DL.AC3", &hd_tv, &room, &plain()).veto,
        0
    );
}

#[test]
fn resolution_outranks_dynamic_range_and_vetoed_prints_sort_last() {
    let mut ranked = vec![
        candidate(0, "Film.2024.720p.WEB-DL.DV.HEVC.AC3.5.1", 3 * GB),
        candidate(1, "Film.2024.1080p.WEB-DL.DV.HEVC.AC3.5.1", 8 * GB),
        candidate(
            2,
            "Film.2024.2160p.BluRay.REMUX.HDR10.HEVC.AC3.5.1",
            50 * GB,
        ),
        candidate(3, "Film.2024.2160p.HDCAM.x264.AC3", GB),
        candidate(4, "Film.2024.2160p.WEB-DL.DV.HDR10.HEVC.AC3.5.1", 18 * GB),
    ];
    ranked[3].seeders = 9_999;
    rank_candidates_v2(&mut ranked, &fire_tv(), &movie(), &[]);
    let ids: Vec<_> = ranked.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["4", "2", "1", "0", "3"]);
    assert_eq!(ranked[4].veto, VETO_CAM);
    assert_eq!(ranked[4].score, i32::MIN);
    assert!(ranked[..4].iter().all(|c| c.score > 0 && c.veto == 0));
    assert!(ranked.windows(2).all(|pair| pair[0].score >= pair[1].score));
}

#[test]
fn container_truth_solves_the_optical_remux_paradox() {
    let fire = fire_tv();
    let remux = "Film.2024.2160p.BluRay.REMUX.HDR10.HEVC.TrueHD.7.1";
    let named = score(remux, &fire, &movie(), &plain());
    assert_eq!(
        (named.optical_badge(), audio_fit(named)),
        (OpticalAudioBadge::OpticalHeavy, 1)
    );

    // Track 1 TrueHD 7.1, track 2 AC-3 5.1 (eligible language, not commentary).
    let tracks = with_truth(ContainerTruth {
        hdr: Some(TruthHdr::Hdr10),
        audio_codec_mask: AUDIO_TRUEHD | AUDIO_AC3,
        optical_channels: 6,
        lossless_channels: 8,
        best_channels: 8,
        ..mkv_truth()
    });
    let verified = score(remux, &fire, &movie(), &tracks);
    assert_eq!(
        (verified.optical_badge(), audio_fit(verified)),
        (OpticalAudioBadge::OpticalNative, 7)
    );
    assert!(verified.key > named.key);
    let why = Why(verified.why);
    assert_eq!(
        (why.audio(), why.channels()),
        (Some(WhyAudio::Ac3), Some("5.1"))
    );
    assert_eq!(why.line().as_deref(), Some("HDR10 · DD 5.1 · Remux"));
    assert!(
        why.verified(),
        "the client styles checked facts from why & 1"
    );

    // eARC plays the lossless track and reports it.
    let lossless = Why(score(remux, &earc(), &movie(), &tracks).why);
    assert_eq!(
        (lossless.audio(), lossless.channels()),
        (Some(WhyAudio::TrueHd), Some("7.1"))
    );
}

#[test]
fn container_truth_overrides_and_never_erases_stronger_name_evidence() {
    let fire = fire_tv();
    let room = movie();
    // The name says nothing about HDR and the file omits Matroska Colour; the
    // HEVC SPS VUI still reports PQ.
    let silent = "Film.2024.2160p.WEB-DL.HEVC.DDP5.1";
    let vui = with_truth(ContainerTruth {
        hdr: Some(TruthHdr::Hdr10),
        ..mkv_truth()
    });
    assert_eq!(hdr_fit(score(silent, &fire, &room, &plain())), 2);
    let found = score(silent, &fire, &room, &vui);
    assert_eq!((hdr_fit(found), Why(found.why).hdr_class()), (5, 2));

    // dvcC: Profile 8, compatibility 1.
    let p81 = with_truth(ContainerTruth {
        hdr: Some(TruthHdr::DvHdr10),
        dv_profile: Some(8),
        dv_bl_compat: Some(1),
        ..mkv_truth()
    });
    let dv = score(silent, &fire, &room, &p81);
    assert_eq!(hdr_fit(dv), 7);
    assert_eq!(
        (
            Why(dv.why).dv_compat(),
            Why(dv.why).line().unwrap().split(" · ").next()
        ),
        (1, Some("DV"))
    );

    // PQ in the stream without a DV configuration record plays as HDR10 (the
    // player signals Dolby Vision only from that record), whatever the name says.
    let named_dv = score(
        "Film.2024.2160p.WEB-DL.DV.HDR10.HEVC.DDP5.1",
        &fire,
        &room,
        &vui,
    );
    assert_eq!((Why(named_dv.why).hdr_class(), hdr_fit(named_dv)), (2, 5));
    // An unknown profile (AV1 profile 10) is not reported as profile 8.
    let p10 = with_truth(ContainerTruth {
        hdr: Some(TruthHdr::Dv),
        dv_profile: Some(10),
        ..mkv_truth()
    });
    assert_eq!(
        Why(score(silent, &fire, &room, &p10).why).dv_profile(),
        None
    );

    // A DV remux without a profile tag is demoted, not vetoed...
    let likely = "Film.2024.2160p.BluRay.REMUX.DV.HEVC.TrueHD.7.1";
    let inferred = score(likely, &fire, &room, &plain());
    assert_eq!((inferred.veto, hdr_fit(inferred)), (0, 3));
    // ...and its dvcC (profile 7, EL present, HDR10-compatible base) lifts it.
    let p7 = with_truth(ContainerTruth {
        hdr: Some(TruthHdr::DvHdr10),
        dv_profile: Some(7),
        dv_bl_compat: Some(6),
        dv_has_el: true,
        ..mkv_truth()
    });
    let rescued = score(likely, &fire, &room, &p7);
    assert_eq!((rescued.veto, hdr_fit(rescued)), (0, 4));
    assert!(Why(rescued.why).line().unwrap().starts_with("DV 7 · "));
    // A profile 5 record on a display without Dolby Vision is vetoed.
    let p5 = with_truth(ContainerTruth {
        hdr: Some(TruthHdr::Dv),
        dv_profile: Some(5),
        ..mkv_truth()
    });
    let no_dv = DeviceCaps {
        supports_dolby_vision: false,
        ..fire
    };
    assert_eq!(
        score("Film.2160p.WEB-DL.HDR10.HEVC", &no_dv, &room, &p5).veto,
        VETO_DV_EL_UNSUPPORTED
    );

    // Verified 1080p in a name that claimed 2160p.
    let hd = with_truth(ContainerTruth {
        height: 1080,
        ..mkv_truth()
    });
    let mut ranked = vec![candidate(0, "Film.2024.2160p.WEB-DL.HEVC.AC3.5.1", 10 * GB)];
    rank_candidates_v2(&mut ranked, &fire, &room, &[hd]);
    assert_eq!(ranked[0].parsed.resolution, 1080);
    assert_eq!(ranked[0].parsed.hdr, "SDR");
}

#[test]
fn verified_video_fields_override_name_independently_and_keep_hi10p_veto() {
    let caps = DeviceCaps {
        has_hi10p_hw: false,
        ..fire_tv()
    };
    for (name, vcodec, bit_depth) in [
        ("Film.1080p.10bit.HEVC", Some(TruthCodec::Avc), 0),
        ("Film.1080p.x264", None, 10),
    ] {
        let signal = with_truth(ContainerTruth {
            vcodec,
            bit_depth,
            ..Default::default()
        });
        let mut rows = [candidate(0, name, GB)];
        rank_candidates_v2(&mut rows, &caps, &movie(), &[signal]);
        assert_eq!(rows[0].parsed.codec, "AVC");
        assert_eq!(rows[0].parsed.bit_depth, Some(10));
        assert_ne!(rows[0].veto & VETO_HI10P_NO_HW_DECODE, 0);
    }
}

#[test]
fn dynamic_range_fit_follows_the_display() {
    let fire = fire_tv();
    let room = movie();
    let fit = |title: &str, caps: &DeviceCaps| hdr_fit(score(title, caps, &room, &plain()));
    assert_eq!(fit("Film.2160p.WEB-DL.DV.P8.HEVC.AC3", &fire), 7);
    assert_eq!(fit("Film.2160p.WEB-DL.HDR10+.HEVC.AC3", &fire), 6);
    assert_eq!(fit("Film.2160p.WEB-DL.HDR10.HEVC.AC3", &fire), 5);
    assert_eq!(fit("Film.2160p.REMUX.DV.P7.HDR10.HEVC.AC3", &fire), 4);
    assert_eq!(fit("Film.2160p.WEB-DL.HLG.HEVC.AC3", &fire), 3);
    assert_eq!(fit("Film.2160p.WEB-DL.HEVC.AC3", &fire), 2);
    // MEL plays as single-layer DV on a non-FEL display.
    assert_eq!(fit("Film.2160p.REMUX.DV.P7.MEL.HEVC.AC3", &fire), 7);

    let sdr = DeviceCaps {
        supports_dolby_vision: false,
        supports_hdr10: false,
        ..fire
    };
    assert!(fit("Film.2160p.WEB-DL.HEVC.AC3", &sdr) > fit("Film.2160p.WEB-DL.HLG.HEVC.AC3", &sdr));
    assert!(
        fit("Film.2160p.WEB-DL.HLG.HEVC.AC3", &sdr) > fit("Film.2160p.WEB-DL.HDR10.HEVC.AC3", &sdr)
    );
    assert_eq!(
        score("Film.2160p.WEB-DL.DV.HDR10.HEVC.AC3", &sdr, &room, &plain()).veto,
        VETO_DV_EL_UNSUPPORTED
    );
}

#[test]
fn audio_fit_follows_the_output_path() {
    let fire = fire_tv();
    let room = movie();
    let fit = |label: &str, caps: &DeviceCaps| {
        audio_fit(score(
            &format!("Film.1080p.WEB-DL.{label}"),
            caps,
            &room,
            &plain(),
        ))
    };
    // Optical: native > clean 2.0 > E-AC-3 > unknown > lossy surround > heavy.
    let optical: Vec<u64> = [
        "AC3.5.1",
        "AAC2.0",
        "DDP5.1",
        "x264",
        "AAC5.1",
        "TrueHD.7.1",
    ]
    .iter()
    .map(|label| fit(label, &fire))
    .collect();
    assert_eq!(optical, [7, 6, 5, 4, 3, 1]);
    assert_eq!(fit("TrueHD.7.1.AC3", &fire), 7, "compatibility track");
    // eARC: lossless surround > E-AC-3 > AC-3 > lossy surround > unknown > lossy stereo.
    let hdmi: Vec<u64> = [
        "TrueHD.7.1",
        "DDP5.1",
        "AC3.5.1",
        "AAC5.1",
        "x264",
        "AAC2.0",
    ]
    .iter()
    .map(|label| fit(label, &earc()))
    .collect();
    assert_eq!(hdmi, [7, 6, 5, 4, 3, 2]);
    let stereo = DeviceCaps {
        audio_output: AudioOutputProfile::StereoPcm,
        ..fire
    };
    assert_eq!(fit("FLAC.2.0", &stereo), 7);
    assert_eq!(fit("Opus.2.0", &stereo), 7);
    assert_eq!(fit("AAC", &stereo), 5);
    assert_eq!(fit("TrueHD.7.1", &stereo), 1);
}

#[test]
fn bitrate_fit_rewards_headroom_and_ranks_unknown_below_verified_budget() {
    let fire = fire_tv();
    let fit = |size| {
        bitrate_fit(score_release_v2(
            "Film.2160p.WEB-DL.HEVC.AC3",
            None,
            size,
            10,
            true,
            &fire,
            &movie(),
            &plain(),
        ))
    };
    // 65 Mbps over two hours is 58.5 GB.
    assert_eq!(fit(0), 6);
    assert_eq!(fit(2 * GB), 7);
    assert!(fit(20 * GB) > fit(5 * GB));
    assert_eq!(fit(40 * GB), 15);
    assert!(fit(57 * GB) < 15 && fit(57 * GB) > 6);
    assert_eq!(fit(64 * GB), 2);
}

#[test]
fn anime_curve_prefers_native_masters_clean_stereo_and_curation() {
    let fire = fire_tv();
    let sub = anime(AudioMode::Sub);
    let key = |title: &str, signals: &CandidateSignals| score(title, &fire, &sub, signals).key;

    // A native 1080p BD beats an unverified 2160p web print (likely an upscale).
    assert!(
        key("[G] Show - 01 [1080p BD x265 10bit FLAC]", &plain())
            > key("[G] Show - 01 [2160p WEB-DL HEVC AAC]", &plain())
    );
    // 1080p and native 2160p share a resolution tier: the source decides.
    assert!(
        key("[G] Show - 01 [1080p BD HEVC FLAC]", &plain())
            > key("[G] Show - 01 [2160p WEB-DL HDR10 HEVC AAC]", &plain())
    );
    assert!(
        key("[G] Show - 01 [2160p WEB-DL HDR10 HEVC AAC]", &plain())
            > key("[G] Show - 01 [2160p WEB-DL AI Upscale HEVC AAC]", &plain())
    );
    // FLAC/Opus 2.0 decode to clean LPCM on optical; TrueHD 5.1 does not.
    let flac = score(
        "[G] Show - 01 [1080p BD HEVC FLAC 2.0]",
        &fire,
        &sub,
        &plain(),
    );
    let truehd = score(
        "[G] Show - 01 [1080p BD HEVC TrueHD 5.1]",
        &fire,
        &sub,
        &plain(),
    );
    assert!(flac.key > truehd.key);
    assert_eq!(flac.optical_badge(), OpticalAudioBadge::OpticalNative);
    assert!(
        key("[G] Show - 01 [1080p WEB HEVC Opus]", &plain())
            > key("[G] Show - 01 [1080p WEB HEVC DDP5.1]", &plain())
    );

    // SeaDex curation outranks source and audio.
    let best = CandidateSignals {
        curation: CurationTier::Best,
        ..plain()
    };
    let alt = CandidateSignals {
        curation: CurationTier::Alt,
        ..plain()
    };
    assert!(
        key("[G] Show - 01 [1080p WEB-DL AAC]", &best)
            > key("[G] Show - 01 [1080p WEB-DL AAC]", &alt)
    );
    assert!(
        key("[G] Show - 01 [1080p WEB-DL AAC]", &alt)
            > key("[G] Show - 01 [1080p BD FLAC]", &plain())
    );
    assert_eq!(
        Why(score("[G] Show - 01 [1080p BD HEVC FLAC 2.0]", &fire, &sub, &best).why)
            .line()
            .as_deref(),
        Some("FLAC 2.0 · Community pick")
    );

    // Hardsubs are the weakest source; a v2 revision beats v1.
    assert!(
        key("[G] Show - 01 [1080p HDTV x264 AAC]", &plain())
            > key("[G] Show - 01 [1080p WEB Hardsub AAC]", &plain())
    );
    assert!(
        key("[G] Show - 01v2 [1080p WEB AAC]", &plain())
            > key("[G] Show - 01 [1080p WEB AAC]", &plain())
    );

    // Dub rooms prefer dual-audio prints; verified dubs with Signs & Songs top them.
    let dub = anime(AudioMode::Dub);
    let dub_key = |title: &str, signals: &CandidateSignals| score(title, &fire, &dub, signals).key;
    assert!(
        dub_key("[G] Show - 01 [1080p WEB Dual Audio AAC]", &plain())
            > dub_key("[G] Show - 01 [1080p WEB AAC]", &plain())
    );
    let verified_dub = with_truth(ContainerTruth {
        vcodec: Some(TruthCodec::Hevc),
        height: 1080,
        has_target_audio: true,
        has_target_sub: true,
        has_styled_sub: true,
        has_signs_songs: true,
        has_dual_audio: true,
        audio_codec_mask: AUDIO_AAC,
        has_stereo_audio: true,
        best_channels: 2,
        ..mkv_truth()
    });
    let top = score("[G] Show - 01 [1080p WEB AAC]", &fire, &dub, &verified_dub);
    assert!(top.key > dub_key("[G] Show - 01 [1080p WEB Dual Audio AAC]", &plain()));
    let why = Why(top.why);
    assert!(why.dual_audio() && why.signs_songs() && why.verified());
    assert_eq!(why.domain(), Domain::Anime);
}

#[test]
fn playback_outcomes_close_the_loop() {
    let fire = fire_tv();
    let uhd = "Film.2160p.WEB-DL.HDR10.HEVC.AC3.5.1";
    let outcome = |plays_ok, decoder_fails| CandidateSignals {
        outcome: OutcomeSignal {
            plays_ok,
            decoder_fails,
            heavy_drops: false,
        },
        ..plain()
    };
    let proven = score(uhd, &fire, &movie(), &outcome(3, 0));
    let neutral = score(uhd, &fire, &movie(), &outcome(0, 0));
    let failed_once = score(uhd, &fire, &movie(), &outcome(0, 1));
    assert!(proven.key > neutral.key && neutral.key > failed_once.key);
    assert!(Why(proven.why).proven() && !Why(neutral.why).proven());
    assert_eq!(
        score(uhd, &fire, &movie(), &outcome(9, 2)).veto,
        VETO_OUTCOME_FAILED
    );
}

#[test]
fn shared_top_bits_dominate_quality() {
    let fire = fire_tv();
    let hd = "Film.720p.WEB-DL.AAC";
    let uhd = "Film.2160p.BluRay.REMUX.DV.P8.HEVC.AC3.5.1";
    let uncached = score_release_v2(uhd, None, 40 * GB, 127, false, &fire, &movie(), &plain());
    assert!(
        score(hd, &fire, &movie(), &plain()).key > uncached.key,
        "cached first"
    );
    let exact = CandidateSignals {
        identity: IdentityTier::Exact,
        ..plain()
    };
    assert!(score(hd, &fire, &movie(), &exact).key > score(uhd, &fire, &movie(), &plain()).key);
    let pinned = CandidateSignals {
        pin_lineage_match: true,
        ..plain()
    };
    assert!(score(hd, &fire, &movie(), &pinned).key > score(uhd, &fire, &movie(), &plain()).key);
    let foreign = CandidateSignals {
        lang_fit: 0,
        ..plain()
    };
    assert!(score(hd, &fire, &movie(), &plain()).key > score(uhd, &fire, &movie(), &foreign).key);
    // Verified seekable beats unknown at equal quality.
    let seekable = with_truth(ContainerTruth {
        cues: TruthCues::Present,
        ..ContainerTruth::default()
    });
    let unknown = with_truth(ContainerTruth {
        cues: TruthCues::Unknown,
        ..ContainerTruth::default()
    });
    assert_eq!(
        score(uhd, &fire, &movie(), &seekable).key & (1 << 7),
        1 << 7
    );
    assert_eq!(score(uhd, &fire, &movie(), &unknown).key & (1 << 7), 0);
}

#[test]
fn ranking_is_stable_and_fills_compatible_wire_fields() {
    let fire = fire_tv();
    let mut ranked = vec![
        candidate(0, "Film.2024.2160p.WEB-DL.HDR10.HEVC.AC3.5.1", 16 * GB),
        candidate(1, "Film.2024.2160p.WEB-DL.HDR10.HEVC.AC3.5.1", 16 * GB),
        candidate(2, "Film.1080p.3D.HSBS.BluRay.AC3", GB),
        candidate(3, "Film.2024.2160p.WEB-DL.HDR10.HEVC.AC3.5.1", 16 * GB),
    ];
    rank_candidates_v2(&mut ranked, &fire, &movie(), &[]);
    let ids: Vec<_> = ranked.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["0", "1", "3", "2"]);
    assert_eq!(ranked[0].optical_badge, OpticalAudioBadge::OpticalNative);
    assert_eq!(
        ranked[0].provenance.as_deref(),
        Some("HDR10 · DD 5.1 · WEB-DL")
    );
    assert_eq!(ranked[0].parsed.resolution, 2160);
    assert_eq!((ranked[3].veto, ranked[3].score), (VETO_3D_SBS, i32::MIN));
    // Signals line up with candidates by input position.
    let mut pair = vec![
        candidate(0, "Film.2024.1080p.WEB-DL.AC3.5.1", 8 * GB),
        candidate(1, "Film.2024.1080p.WEB-DL.AC3.5.1", 8 * GB),
    ];
    let signals = [
        CandidateSignals {
            identity: IdentityTier::Ambiguous,
            ..plain()
        },
        plain(),
    ];
    rank_candidates_v2(&mut pair, &fire, &movie(), &signals);
    assert_eq!(
        (pair[0].id.as_str(), pair[1].veto),
        ("1", VETO_IDENTITY_AMBIGUOUS)
    );
}

#[test]
fn why_decodes_every_field() {
    let why = Why(score(
        "Film.2024.2160p.UHD.BluRay.REMUX.DV.P7.FEL.HDR10.HEVC.TrueHD.7.1.Atmos",
        &earc(),
        &movie(),
        &plain(),
    )
    .why);
    assert!(!why.verified());
    assert_eq!(why.height(), 2160);
    assert_eq!(why.hdr_class(), 5);
    assert_eq!(
        why.dv_profile(),
        Some(velvet_proto::DolbyVisionProfile::Fel)
    );
    assert_eq!(
        (why.audio(), why.channels()),
        (Some(WhyAudio::TrueHd), Some("7.1"))
    );
    assert_eq!(why.source_class(), 4);
    assert!(why.cached());
    assert_eq!(
        why.optical_badge(),
        OpticalAudioBadge::Unknown,
        "not an optical output"
    );
    assert_eq!(why.line().as_deref(), Some("DV 7 FEL · TrueHD 7.1 · Remux"));
    assert_eq!(Why(0).line(), None);
    let ten = Why(score("Show.1080p.x265.10bit.AAC", &fire_tv(), &movie(), &plain()).why);
    assert!(ten.ten_bit());
}

#[test]
fn ranks_500_candidates_v2_under_one_millisecond() {
    let device = fire_tv();
    let room = movie();
    let fixtures = [
        candidate(0, "Sketch 2024 1080p WEBRip\n👤 100 💾 1.55 GB ⚙️ YTS", GB),
        candidate(
            0,
            "Weapons (2025) mkv 720p WEB-DL DDP 5 1 iTA ENG H264 - FHC",
            4 * GB,
        ),
        candidate(
            0,
            "Dune.Part.Two.2024.2160p.UHD.BluRay.REMUX.DV.HDR10.HEVC.TrueHD.7.1.Atmos",
            65 * GB,
        ),
        candidate(
            0,
            "Dune.Part.Two.2024.2160p.WEB-DL.HDR10.AV1.AC3.5.1",
            10 * GB,
        ),
        candidate(0, "Dune.Part.Two.2024.2160p.HDCAM.H.264.AC3.5.1", 2 * GB),
    ];
    let template: Vec<_> = (0..500)
        .map(|i| {
            let mut c = fixtures[i % fixtures.len()].clone();
            c.id = i.to_string();
            c.seeders = (i % 113) as u32;
            c.cached = i % 4 != 0;
            c
        })
        .collect();
    let signals: Vec<_> = (0..500)
        .map(|i| {
            if i % 10 == 0 {
                with_truth(mkv_truth())
            } else {
                plain()
            }
        })
        .collect();
    let mut samples = Vec::with_capacity(7);
    for _ in 0..7 {
        let mut candidates = template.clone();
        let start = Instant::now();
        rank_candidates_v2(&mut candidates, &device, &room, &signals);
        samples.push(start.elapsed());
        assert!(
            candidates
                .windows(2)
                .all(|pair| pair[0].score >= pair[1].score)
        );
        assert_eq!(candidates[0].parsed.resolution, 2160);
    }
    samples.sort();
    let median = samples[samples.len() / 2];
    println!(
        "v2 ranked 500 candidates: median {median:?} (min {:?})",
        samples[0]
    );
    if std::env::var_os("VELVET_PERF_GATES").is_some() {
        assert!(
            median < Duration::from_millis(5),
            "v2 ranking took {median:?}"
        );
        if !cfg!(debug_assertions) {
            assert!(
                median < Duration::from_millis(1),
                "v2 ranking median {median:?} exceeds 1 ms"
            );
        }
    }
}

#[test]
fn the_print_names_the_release_and_only_claims_what_was_read() {
    let fire = fire_tv();
    let room = movie();
    // From the release name: generic Dolby Vision, no bitrate even when one is offered.
    let named = score(
        "Film.2160p.BluRay.REMUX.DV.P7.FEL.HDR10.HEVC.TrueHD.7.1",
        &fire,
        &room,
        &plain(),
    );
    let why = Why(named.why);
    assert!(!why.verified());
    assert_eq!(
        why.print(Some(62_000), PrintEvidence::default()).as_deref(),
        Some("4K · Dolby Vision · TrueHD 7.1 · Remux")
    );
    // An SDR 10-bit encode names its bit depth in the dynamic-range slot.
    let anime = score(
        "[Grp] Show - 01 [1080p HEVC 10bit AAC 2.0].mkv",
        &fire,
        &room,
        &plain(),
    );
    assert_eq!(
        Why(anime.why)
            .print(None, PrintEvidence::default())
            .as_deref(),
        Some("1080p · 10-bit · AAC 2.0")
    );
    // Read from the file: the measured profile and bitrate.
    let verified = Why(named.why | 1);
    let p8 = PrintEvidence::from_truth(Some(&ContainerTruth {
        height: 2160,
        bit_depth: 10,
        hdr: Some(TruthHdr::DvHdr10),
        dv_profile: Some(8),
        audio_codec_mask: 1,
        ..ContainerTruth::default()
    }));
    assert_eq!(
        verified.print(Some(62_400), p8).as_deref(),
        Some("4K · Dolby Vision P8 · TrueHD 7.1 · 62 Mbps · Remux")
    );
    assert_eq!(
        verified.print(Some(8_250), p8).as_deref(),
        Some("4K · Dolby Vision P8 · TrueHD 7.1 · 8.3 Mbps · Remux")
    );
    // A partial probe (colour and audio read, no dimensions or DV configuration): the
    // verified Print never passes the release name's 4K or P7 FEL off as read.
    let partial = PrintEvidence {
        height: 0,
        dv_profile: None,
        ..p8
    };
    assert_eq!(
        verified.print(Some(62_400), partial).as_deref(),
        Some("Dolby Vision · TrueHD 7.1 · 62 Mbps · Remux")
    );
    assert_eq!(Why(0).print(None, PrintEvidence::default()), None);
}

#[test]
fn a_verified_print_never_carries_release_name_range_or_bit_depth() {
    let fire = fire_tv();
    let room = movie();
    let tokens = |print: Option<String>| -> Vec<String> {
        print
            .unwrap_or_default()
            .split(" · ")
            .map(str::to_string)
            .collect()
    };
    let read = |hdr: Option<TruthHdr>, dv_profile: Option<u8>, bit_depth: u8| {
        PrintEvidence::from_truth(Some(&ContainerTruth {
            height: 2160,
            bit_depth,
            hdr,
            dv_profile,
            audio_codec_mask: 1,
            ..ContainerTruth::default()
        }))
    };

    // (a) The container recorded HDR10; the release name says HDR10+.
    let plus = Why(score(
        "Film.2160p.WEB-DL.HDR10+.HEVC.DDP5.1",
        &fire,
        &room,
        &plain(),
    )
    .why | 1);
    let print = tokens(plus.print(None, read(Some(TruthHdr::Hdr10), None, 10)));
    assert!(print.contains(&"HDR10".to_string()), "{print:?}");
    assert!(!print.contains(&"HDR10+".to_string()), "{print:?}");

    // (b) A measured P7; the release name says FEL.
    let fel = Why(score(
        "Film.2160p.BluRay.REMUX.DV.P7.FEL.HEVC.TrueHD.7.1",
        &fire,
        &room,
        &plain(),
    )
    .why | 1);
    let print = tokens(fel.print(None, read(Some(TruthHdr::DvHdr10), Some(7), 10)));
    assert!(print.contains(&"Dolby Vision P7".to_string()), "{print:?}");
    assert!(
        print
            .iter()
            .all(|t| !t.contains("FEL") && !t.contains("MEL")),
        "{print:?}"
    );

    // (c) A partial SDR probe that never read the bit depth; the release name says 10bit.
    let tagged = Why(score(
        "[Grp] Show - 01 [1080p HEVC 10bit AAC 2.0].mkv",
        &fire,
        &room,
        &plain(),
    )
    .why | 1);
    let print = tokens(tagged.print(None, read(Some(TruthHdr::Sdr), None, 0)));
    assert!(!print.contains(&"10-bit".to_string()), "{print:?}");
    // ...and only a bit depth the container reported earns it (10-bit vs 12-bit exact).
    let print = tokens(tagged.print(None, read(Some(TruthHdr::Sdr), None, 10)));
    assert!(print.contains(&"10-bit".to_string()), "{print:?}");
    let print12 = tokens(tagged.print(None, read(Some(TruthHdr::Sdr), None, 12)));
    assert!(print12.contains(&"12-bit".to_string()), "{print12:?}");
    assert!(!print12.contains(&"10-bit".to_string()), "{print12:?}");
    let print12_unknown = tokens(tagged.print(None, read(None, None, 12)));
    assert!(
        print12_unknown.contains(&"12-bit".to_string()),
        "{print12_unknown:?}"
    );
    assert!(
        !print12_unknown.contains(&"10-bit".to_string()),
        "{print12_unknown:?}"
    );
    // The resolution is the container's too: its 2160 tier, not the name's 1080p.
    assert_eq!(print.first().map(String::as_str), Some("4K"));
}

#[test]
fn print_displays_1440p_for_unverified_and_verified_releases() {
    let fire = fire_tv();
    let room = movie();
    // Unverified: 1440p from the release name (explicit raster or 2560-wide dimensions).
    let named = score(
        "Feature.2024.1440p.WEB-DL.HEVC.DDP5.1",
        &fire,
        &room,
        &plain(),
    );
    assert_eq!(
        Why(named.why)
            .print(None, PrintEvidence::default())
            .as_deref(),
        Some("1440p · DD+ 5.1 · WEB-DL")
    );
    let scoped = score(
        "Feature.2024.2560x1072.WEB-DL.HEVC.DDP5.1",
        &fire,
        &room,
        &plain(),
    );
    assert_eq!(
        Why(scoped.why)
            .print(None, PrintEvidence::default())
            .as_deref(),
        Some("1440p · DD+ 5.1 · WEB-DL")
    );

    // Verified: container height 1440 overrides a 1080p name and reports bitrate.
    let truth = ContainerTruth {
        height: 1440,
        bit_depth: 10,
        hdr: Some(TruthHdr::Hdr10),
        audio_codec_mask: AUDIO_EAC3,
        channels_by_codec: [0, 0, 6, 0, 0, 0, 0, 0, 0, 0],
        ..ContainerTruth::default()
    };
    let mut signals = plain();
    signals.truth = Some(truth);
    signals.measured_kbps = Some(14_600);
    let mut candidates = vec![candidate(
        0,
        "Feature.2024.1080p.WEB-DL.HEVC.DDP5.1",
        10 * GB,
    )];
    rank_candidates_v2(&mut candidates, &fire, &room, &[signals]);
    assert_eq!(
        candidates[0].print.as_deref(),
        Some("1440p · HDR10 · DD+ 5.1 · 15 Mbps · WEB-DL")
    );
}

#[test]
fn batch_ranking_does_not_trust_fallback_duration_for_link_veto() {
    let fire = fire_tv();
    let room = RoomPrefs {
        domain: Domain::Movie,
        audio_mode: AudioMode::Original,
        duration_secs: 0,
        duration_trusted: true,
    };
    let mut candidates = vec![candidate(
        0,
        "Feature.2024.2160p.BluRay.REMUX.HEVC",
        200 * GB,
    )];
    rank_candidates_v2(&mut candidates, &fire, &room, &[plain()]);
    assert_eq!(candidates[0].veto & VETO_OVER_LINK, 0);
}

#[test]
fn provenance_line_shows_what_this_display_and_output_will_play() {
    let fire = fire_tv();
    let room = movie();
    let line = |title: &str, caps: &DeviceCaps| {
        let result = score(title, caps, &room, &plain());
        Why(result.why).line_for(caps, result.veto)
    };
    let dual = "Film.2160p.WEB-DL.DV.HDR10.HEVC.DDP5.1";
    assert_eq!(line(dual, &fire).as_deref(), Some("DV · DD+ 5.1 · WEB-DL"));
    let hdr10_tv = DeviceCaps {
        supports_dolby_vision: false,
        ..fire
    };
    assert_eq!(
        line(dual, &hdr10_tv).as_deref(),
        Some("HDR10 · DD+ 5.1 · WEB-DL")
    );
    // FEL plays its HDR10 base on a display without FEL, and as FEL where it can.
    let fel = "Film.2160p.BluRay.REMUX.DV.P7.FEL.HDR10.HEVC.TrueHD.7.1";
    assert_eq!(
        line(fel, &earc()).as_deref(),
        Some("HDR10 · TrueHD 7.1 · Remux")
    );
    let fel_tv = DeviceCaps {
        supports_dv_fel: true,
        ..earc()
    };
    assert_eq!(
        line(fel, &fel_tv).as_deref(),
        Some("DV 7 FEL · TrueHD 7.1 · Remux")
    );
    // A vetoed print keeps the label that explains the veto.
    assert_eq!(
        line("Film.2160p.REMUX.DV7.FEL.HEVC.TrueHD.7.1", &fire).as_deref(),
        Some("DV 7 FEL · TrueHD 7.1 · Remux")
    );
    // An SDR display never shows HDR labels; SDR itself is silent.
    let sdr = DeviceCaps {
        supports_dolby_vision: false,
        supports_hdr10: false,
        ..fire
    };
    assert_eq!(
        line("Film.1080p.BluRay.HDR10.x265.AC3.5.1", &sdr).as_deref(),
        Some("DD 5.1 · Blu-ray")
    );
    assert_eq!(
        line("Film.720p.WEB-DL.AAC2.0", &fire).as_deref(),
        Some("AAC 2.0 · WEB-DL")
    );
    assert_eq!(line("Film", &fire), None);
    // Anime dual audio and curation.
    let sub = anime(AudioMode::Sub);
    let best = CandidateSignals {
        curation: CurationTier::Best,
        ..plain()
    };
    let result = score(
        "[G] Show - 01 [1080p BD HEVC FLAC 2.0 Dual Audio]",
        &fire,
        &sub,
        &best,
    );
    assert_eq!(
        Why(result.why).line_for(&fire, result.veto).as_deref(),
        Some("FLAC 2.0 · Dual audio · Community pick")
    );
    let alt = CandidateSignals {
        curation: CurationTier::Alt,
        ..plain()
    };
    let result = score("[G] Show - 01 [1080p BD HEVC FLAC 2.0]", &fire, &sub, &alt);
    assert_eq!(
        Why(result.why).line().as_deref(),
        Some("FLAC 2.0 · Blu-ray")
    );
}

#[test]
fn reported_audio_carries_its_own_tracks_channels() {
    // Japanese FLAC 2.0 beside an English AC-3 5.1 dub (both eligible).
    let mut channels_by_codec = [0u8; 10];
    channels_by_codec[7] = 2;
    channels_by_codec[1] = 6;
    let tracks = with_truth(ContainerTruth {
        audio_codec_mask: AUDIO_FLAC | AUDIO_AC3,
        optical_channels: 6,
        best_channels: 6,
        lossless_channels: 2,
        channels_by_codec,
        has_stereo_audio: true,
        ..mkv_truth()
    });
    let title = "Film.1080p.BluRay.x265";
    // The TV lists DD for eARC and leaves FLAC unlisted, so DD 5.1 plays.
    let hdmi = score(title, &earc(), &movie(), &tracks);
    let why = Why(hdmi.why);
    assert_eq!(
        (why.audio(), why.channels()),
        (Some(WhyAudio::Ac3), Some("5.1")),
        "never FLAC 5.1"
    );
    assert_eq!(audio_fit(hdmi), 5);
    // FLAC alone plays as FLAC 2.0, which is not lossless surround.
    let mut flac_only = [0u8; 10];
    flac_only[7] = 2;
    let stereo_flac = with_truth(ContainerTruth {
        audio_codec_mask: AUDIO_FLAC,
        best_channels: 2,
        lossless_channels: 2,
        channels_by_codec: flac_only,
        stereo_codecs: AUDIO_FLAC,
        has_stereo_audio: true,
        ..mkv_truth()
    });
    let hdmi = score(title, &earc(), &movie(), &stereo_flac);
    assert_eq!(
        (
            Why(hdmi.why).audio(),
            Why(hdmi.why).channels(),
            audio_fit(hdmi)
        ),
        (Some(WhyAudio::Flac), Some("2.0"), 5)
    );
    let optical = Why(score(title, &fire_tv(), &movie(), &tracks).why);
    assert_eq!(
        (optical.audio(), optical.channels()),
        (Some(WhyAudio::Ac3), Some("5.1"))
    );
}

#[test]
fn verified_colour_and_layers_beat_release_names() {
    let fire = fire_tv();
    let room = movie();
    let no_dv = DeviceCaps {
        supports_dolby_vision: false,
        supports_hdr10: false,
        ..fire
    };
    // A name claiming DV over bytes that show BT.709 SDR plays as SDR, not a veto.
    let sdr = with_truth(ContainerTruth {
        hdr: Some(TruthHdr::Sdr),
        ..mkv_truth()
    });
    let named = "Film.2160p.WEB-DL.DV.HEVC.DDP5.1";
    assert_eq!(
        score(named, &no_dv, &room, &plain()).veto,
        VETO_DV_EL_UNSUPPORTED
    );
    let checked = score(named, &no_dv, &room, &sdr);
    assert_eq!((checked.veto, Why(checked.why).hdr_class()), (0, 0));
    // A P7 record cannot tell MEL from FEL; a name that says MEL keeps it playable.
    let p7 = with_truth(ContainerTruth {
        hdr: Some(TruthHdr::DvHdr10),
        dv_profile: Some(7),
        dv_bl_compat: Some(6),
        dv_has_el: true,
        ..mkv_truth()
    });
    let mel = score(
        "Film.2160p.BluRay.REMUX.DV.P7.MEL.HEVC.AC3.5.1",
        &fire,
        &room,
        &p7,
    );
    assert_eq!(
        (hdr_fit(mel), Why(mel.why).dv_profile()),
        (7, Some(velvet_proto::DolbyVisionProfile::Mel))
    );
    let fel = score(
        "Film.2160p.BluRay.REMUX.DV.P7.FEL.HEVC.AC3.5.1",
        &fire,
        &room,
        &p7,
    );
    assert_eq!(hdr_fit(fel), 4);
    // Counted stereo TrueHD is not lossless surround on eARC.
    let mut channels_by_codec = [0u8; 10];
    channels_by_codec[5] = 2;
    let stereo_truehd = with_truth(ContainerTruth {
        audio_codec_mask: AUDIO_TRUEHD,
        best_channels: 2,
        lossless_channels: 2,
        channels_by_codec,
        stereo_codecs: AUDIO_TRUEHD,
        ..mkv_truth()
    });
    assert_eq!(
        audio_fit(score(
            "Film.1080p.BluRay.x264",
            &earc(),
            &room,
            &stereo_truehd
        )),
        5,
        "lossless stereo, like PCM or FLAC 2.0"
    );
    assert_eq!(
        audio_fit(score("Film.1080p.BluRay.TrueHD", &earc(), &room, &plain())),
        7,
        "unknown channels assume surround"
    );
}

#[test]
fn stereo_picks_name_the_codec_that_has_the_stereo_track() {
    // FLAC 5.1 beside AAC 2.0: optical and stereo outputs play the AAC 2.0 track.
    let mut channels_by_codec = [0u8; 10];
    channels_by_codec[7] = 6;
    channels_by_codec[0] = 2;
    let tracks = with_truth(ContainerTruth {
        audio_codec_mask: AUDIO_FLAC | AUDIO_AAC,
        best_channels: 6,
        lossless_channels: 6,
        channels_by_codec,
        stereo_codecs: AUDIO_AAC,
        has_stereo_audio: true,
        ..mkv_truth()
    });
    let title = "[G] Show - 01 [1080p BD HEVC]";
    for caps in [
        fire_tv(),
        DeviceCaps {
            audio_output: AudioOutputProfile::StereoPcm,
            ..fire_tv()
        },
    ] {
        let why = Why(score(title, &caps, &anime(AudioMode::Sub), &tracks).why);
        assert_eq!(
            (why.audio(), why.channels()),
            (Some(WhyAudio::Aac), Some("2.0")),
            "{:?}",
            caps.audio_output
        );
    }
    // eARC plays the lossless surround track.
    let why = Why(score(title, &earc(), &anime(AudioMode::Sub), &tracks).why);
    assert_eq!(
        (why.audio(), why.channels()),
        (Some(WhyAudio::Flac), Some("5.1"))
    );
    // A profile 7 record without an enhancement layer plays as single-layer DV.
    let single = with_truth(ContainerTruth {
        hdr: Some(TruthHdr::DvHdr10),
        dv_profile: Some(7),
        dv_bl_compat: Some(6),
        dv_has_el: false,
        ..mkv_truth()
    });
    let result = score(
        "Film.2160p.BluRay.REMUX.HEVC.AC3.5.1",
        &fire_tv(),
        &movie(),
        &single,
    );
    assert_eq!((result.veto, hdr_fit(result)), (0, 7));
    assert_eq!(
        Why(result.why).line_for(&fire_tv(), result.veto).as_deref(),
        Some("DV 7 · DD 5.1 · Remux")
    );
}

#[test]
fn a_verified_missing_enhancement_layer_beats_a_fel_name() {
    let single = with_truth(ContainerTruth {
        hdr: Some(TruthHdr::DvHdr10),
        dv_profile: Some(7),
        dv_bl_compat: Some(6),
        dv_has_el: false,
        ..mkv_truth()
    });
    let result = score(
        "Film.2160p.BluRay.REMUX.DV.P7.FEL.HEVC.AC3.5.1",
        &fire_tv(),
        &movie(),
        &single,
    );
    let why = Why(result.why);
    assert_eq!((result.veto, hdr_fit(result)), (0, 7));
    assert_eq!(
        why.dv_profile(),
        Some(velvet_proto::DolbyVisionProfile::Mel)
    );
    assert_eq!(
        why.line_for(&fire_tv(), result.veto).as_deref(),
        Some("DV 7 · DD 5.1 · Remux")
    );
}

#[test]
fn the_picked_track_is_scored_on_its_own_channels() {
    // TrueHD 2.0 and PCM 7.1 in one language: eARC lists TrueHD first, so the
    // TV plays the stereo TrueHD track and PCM's channels never count.
    let mut channels_by_codec = [0u8; 10];
    channels_by_codec[5] = 2;
    channels_by_codec[6] = 8;
    let tracks = with_truth(ContainerTruth {
        audio_codec_mask: AUDIO_TRUEHD | AUDIO_PCM,
        best_channels: 8,
        lossless_channels: 8,
        optical_channels: 8,
        channels_by_codec,
        stereo_codecs: AUDIO_TRUEHD,
        has_stereo_audio: true,
        ..mkv_truth()
    });
    let hdmi = score("Film.1080p.BluRay.x264", &earc(), &movie(), &tracks);
    let why = Why(hdmi.why);
    assert_eq!(
        (why.audio(), why.channels(), audio_fit(hdmi)),
        (Some(WhyAudio::TrueHd), Some("2.0"), 5)
    );
    // Optical lists PCM first and plays it.
    let optical = Why(score("Film.1080p.BluRay.x264", &fire_tv(), &movie(), &tracks).why);
    assert_eq!(
        (optical.audio(), optical.channels()),
        (Some(WhyAudio::Pcm), Some("7.1"))
    );
}

#[test]
fn equally_ranked_codecs_break_ties_like_the_tv() {
    // Stereo output leaves FLAC and Opus unlisted (one MIME rank): the TV takes
    // the default Opus 2.0 over a non-default FLAC 5.1.
    let mut channels_by_codec = [0u8; 10];
    channels_by_codec[7] = 6;
    channels_by_codec[8] = 2;
    let tracks = with_truth(ContainerTruth {
        audio_codec_mask: AUDIO_FLAC | AUDIO_OPUS,
        best_channels: 6,
        lossless_channels: 6,
        channels_by_codec,
        stereo_codecs: AUDIO_OPUS,
        default_codecs: AUDIO_OPUS,
        has_stereo_audio: true,
        ..mkv_truth()
    });
    let stereo = DeviceCaps {
        audio_output: AudioOutputProfile::StereoPcm,
        ..fire_tv()
    };
    let result = score("Film.1080p.BluRay.x265", &stereo, &movie(), &tracks);
    let why = Why(result.why);
    assert_eq!(
        (why.audio(), why.channels(), audio_fit(result)),
        (Some(WhyAudio::Opus), Some("2.0"), 7)
    );
    // Without a default, the most channels win.
    let no_default = with_truth(ContainerTruth {
        default_codecs: 0,
        ..tracks.truth.clone().unwrap()
    });
    let why = Why(score("Film.1080p.BluRay.x265", &stereo, &movie(), &no_default).why);
    assert_eq!(
        (why.audio(), why.channels()),
        (Some(WhyAudio::Flac), Some("5.1"))
    );
}

#[test]
fn local_disk_keeps_the_device_link_cap_and_hardware_vetoes() {
    let caps = DeviceCaps {
        max_bitrate_mbps: 1,
        supports_hevc: false,
        has_hi10p_hw: false,
        ..fire_tv()
    };
    let title = "Feature.720p.WEB-DL.AVC";
    let local = CandidateSignals {
        is_local: true,
        ..plain()
    };
    let local_score = score_release_v2(title, None, 120 * GB, 0, true, &caps, &movie(), &local);
    let remote_score = score_release_v2(title, None, 120 * GB, 0, true, &caps, &movie(), &plain());
    assert_eq!(remote_score.veto & VETO_OVER_LINK, VETO_OVER_LINK);
    assert_eq!(local_score.veto, remote_score.veto);
    let prepared = crate::prepare_release(title, None);
    let prepared_caps = prepare_caps(&caps);
    let prepared_score = score_prepared_v2(
        &prepared,
        120 * GB,
        0,
        true,
        &prepared_caps,
        &movie(),
        &local,
    );
    assert_eq!(prepared_score.veto & VETO_OVER_LINK, VETO_OVER_LINK);
    // Realistic 36-bit maximum (bits 35..30 set, curation = 2 at bits 29..28, all lower bits set)
    // stays strictly positive in i32 without overflowing i32::MAX.
    let max_36bit_key = (0x3Fu64 << 30) | (2u64 << 28) | ((1u64 << 28) - 1);
    let max_compat = ScoreResult {
        key: max_36bit_key,
        ..Default::default()
    }
    .compat_score();
    assert_eq!(max_compat, 1 + (max_36bit_key >> 5) as i32);
    assert!(max_compat > 0);

    let truth = ContainerTruth {
        height: 720,
        ..mkv_truth()
    };
    let mut prints = [
        candidate(0, title, 120 * GB),
        candidate(1, title, 120 * GB),
        candidate(2, "Feature.720p.HEVC.mkv", 120 * GB),
        candidate(3, "Feature.720p.Hi10P.AVC.mkv", 120 * GB),
        candidate(4, "Feature.720p.XviD.avi", 120 * GB),
        candidate(5, title, 200_000_000),
    ];
    prints[1].provider = "local".into();
    prints[1].seeders = 0;
    let unsupported = CandidateSignals {
        truth: Some(truth),
        ..local.clone()
    };
    let mut signals = vec![
        plain(),
        local.clone(),
        unsupported,
        local.clone(),
        local.clone(),
        local,
    ];
    signals[4].legacy_container = true;
    rank_candidates_v2(&mut prints, &caps, &movie(), &signals);
    let print = |id: &str| prints.iter().find(|c| c.id == id).unwrap();
    assert_eq!(prints[0].id, "5");
    assert_eq!(print("1").veto & VETO_OVER_LINK, VETO_OVER_LINK);
    assert!(
        print("5")
            .provenance
            .as_deref()
            .unwrap()
            .starts_with("Local disk")
    );
    assert_eq!(print("0").veto & VETO_OVER_LINK, VETO_OVER_LINK);
    assert_eq!(
        print("2").veto & VETO_CODEC_UNSUPPORTED,
        VETO_CODEC_UNSUPPORTED
    );
    assert_eq!(
        print("3").veto & VETO_HI10P_NO_HW_DECODE,
        VETO_HI10P_NO_HW_DECODE
    );
    assert_eq!(
        print("4").veto & VETO_LEGACY_CONTAINER,
        VETO_LEGACY_CONTAINER
    );
}

#[test]
fn movie_upscale_tags_lose_to_native_masters_and_preserve_real_4k() {
    let fire = fire_tv();

    // Upscale tag recognition: AI Enhanced / AI Upscale / AIUpscale / 2160p-up / 4K-up.
    for (title, expect_upscale) in [
        ("Perfect Blue (1997) 2160p HDR Ai Enhanced -Mesc.mkv", true),
        (
            "Neon Genesis Evangelion - 2160p HDR Ai Upscale -Mesc.mkv",
            true,
        ),
        (
            "Princess.Mononoke.1997.2160p-up.BRRip.x265.Flac-bodhmall.mkv",
            true,
        ),
        ("Film.2004.4K-up.HDR10.x265.mkv", true),
        ("Film.2004.2160p.AIUpscale.x265.mkv", true),
        ("Up.2009.2160p.UHD.BluRay.HDR10.x265.mkv", false),
        (
            "Film.2020.2160p.UHD.BluRay.Enhanced.Edition.HEVC.mkv",
            false,
        ),
        (
            "A.I. Artificial Intelligence (2001) 2160p UHD BluRay HDR10.mkv",
            false,
        ),
    ] {
        let parsed = KernelRelease::parse(title, None);
        assert_eq!(
            (parsed.tags & TAG_UPSCALE) != 0,
            expect_upscale,
            "TAG_UPSCALE mismatch for {title}"
        );
    }

    // Perfect Blue: real JP 4K UHD SDR Remux beats fake HDR AI Enhanced.
    let pb_fake = "Perfect Blue (1997) 2160p HDR Ai Enhanced -Mesc.mkv";
    let pb_real = "Perfect.Blue.1997.2160p.UHD.Blu-ray.Remux.SDR.HEVC.PCM.5.1-ZeroCool.mkv";
    assert!(
        score(pb_real, &fire, &movie(), &plain()).key
            > score(pb_fake, &fire, &movie(), &plain()).key,
        "real 4K SDR remux must beat AI Enhanced HDR"
    );

    // End of Evangelion: native 1080p BD beats 2160p HDR AI Upscale.
    let eoe_fake =
        "Neon Genesis Evangelion - The End of Evangelion - 2160p HDR Ai Upscale -Mesc.mkv";
    let eoe_bd = "End.of.Evangelion.1997.1080p.BluRay.HEVC.FLAC5.1.DD5.1.MULTi-BachiHaws.mkv";
    assert!(
        score(eoe_bd, &fire, &movie(), &plain()).key
            > score(eoe_fake, &fire, &movie(), &plain()).key,
        "native 1080p Blu-ray must beat 2160p HDR AI Upscale"
    );

    // Princess Mononoke: real 4K DV UHD > 1080p BD > 2160p-up upscale.
    let mono_dv = "Princess.Mononoke.1997.2160p.UHD.BluRay.DV.x265.10bit.TrueHD.5.1-ParkHD.mkv";
    let mono_bd = "Princess.Mononoke.1997.BluRay.1080p.HEVC.10bit.DTS.GOA.mkv";
    let mono_up = "Princess.Mononoke.1997.2160p-up.BRRip.x265.Flac-bodhmall.mkv";
    assert!(
        score(mono_dv, &fire, &movie(), &plain()).key
            > score(mono_bd, &fire, &movie(), &plain()).key
    );
    assert!(
        score(mono_bd, &fire, &movie(), &plain()).key
            > score(mono_up, &fire, &movie(), &plain()).key
    );

    // Real 4K DV anime movies stay above 1080p Blu-rays in Domain::Movie.
    let suzume_dv = "Suzume.2022.2160p.WTCH.WEB-DL.DDP5.1.DV.HDR.H.265-VARYG.mkv";
    let suzume_bd = "Suzume.2022.1080p.BluRay.HEVC.DD5.1.mkv";
    assert!(
        score(suzume_dv, &fire, &movie(), &plain()).key
            > score(suzume_bd, &fire, &movie(), &plain()).key
    );

    // Verified unfit language triggers VETO_NO_TARGET_SUB_OR_AUDIO in both paths.
    let unfit_name = CandidateSignals {
        lang_fit: 0,
        lang_unfit: true,
        ..plain()
    };
    let res_name = score(
        "Howl.2004.2160p.HDR.Ac3.5.1.h265.mkv",
        &fire,
        &movie(),
        &unfit_name,
    );
    assert_eq!(res_name.veto, VETO_NO_TARGET_SUB_OR_AUDIO);
    assert_eq!(res_name.compat_score(), i32::MIN);

    let unfit_truth = CandidateSignals {
        lang_fit: 0,
        lang_unfit: true,
        truth: Some(ContainerTruth {
            height: 2160,
            hdr: Some(TruthHdr::Hdr10),
            ..mkv_truth()
        }),
        ..plain()
    };
    let res_truth = score(
        "Howl.2004.2160p.HDR.Ac3.5.1.h265.mkv",
        &fire,
        &movie(),
        &unfit_truth,
    );
    assert_eq!(res_truth.veto, VETO_NO_TARGET_SUB_OR_AUDIO);
    assert_eq!(res_truth.compat_score(), i32::MIN);
}

#[test]
fn suspected_upscale_demotes_sourceless_4k_only_when_no_real_4k_master_exists() {
    let fire = fire_tv();
    // 1080p-only movie pool (Howl's Moving Castle shape): NAHOM WEEBDL and sourceless 4K HDR
    // lose to real 1080p Blu-rays without being vetoed.
    let mut howl = [
        candidate(
            0,
            "Howl's.Moving.Castle.2004.4K.HDR.2160p WEEBDL Ita Eng Jap x265-NAHOM.mkv",
            14 * GB,
        ),
        candidate(
            1,
            "Howl's.Moving.Castle.2004.1080p.BluRay.REMUX.AVC.DTS-HD.MA.5.1-FraMeSToR.mkv",
            26 * GB,
        ),
        candidate(
            2,
            "Howl's.Moving.Castle.2004.1080p.BluRay.x264.DD5.1-EbP.mkv",
            12 * GB,
        ),
    ];
    let sigs = vec![plain(); howl.len()];
    rank_candidates_v2(&mut howl, &fire, &movie(), &sigs);
    assert_ne!(
        howl[0].id, "0",
        "sourceless 4K WEEBDL must lose to real 1080p Blu-rays"
    );
    let nahom = howl.iter().find(|c| c.id == "0").unwrap();
    assert_eq!(
        nahom.veto, 0,
        "suspected upscale demotes rather than vetoes"
    );

    // Real 4K movie pool (Akira shape): presence of a real UHD BluRay Remux suppresses
    // suspected_upscale so real 4K stays on top.
    let mut akira = [
        candidate(
            0,
            "Akira.1988.2160p.UHD.BluRay.REMUX.DV.HDR.HEVC.TrueHD.5.1-FraMeSToR.mkv",
            55 * GB,
        ),
        candidate(1, "Akira.1988.1080p.BluRay.REMUX.AVC.DD5.1.mkv", 22 * GB),
        candidate(2, "Akira.1988.1080p.BluRay.x264.DD5.1.mkv", 10 * GB),
    ];
    let akira_sigs = vec![plain(); akira.len()];
    rank_candidates_v2(&mut akira, &fire, &movie(), &akira_sigs);
    assert_eq!(akira[0].id, "0", "real 4K UHD Remux must win");
}

#[test]
fn optical_spdif_gates_lpcm_native_on_stereo_channels() {
    let fire = fire_tv();
    let hdmi = earc();

    // Release-name scoring (v2 + legacy): stereo / bare LPCM is OpticalNative;
    // multichannel LPCM 5.1 / 7.1 must downmix over TOSLINK (not OpticalNative).
    for stereo_title in [
        "Film.2020.1080p.BluRay.x264.LPCM.2.0.mkv",
        "Film.2020.1080p.BluRay.x264.PCM.2.0.mkv",
        "Film.2020.1080p.BluRay.x264.LPCM.mkv",
    ] {
        let s = score(stereo_title, &fire, &movie(), &plain());
        assert_eq!(
            s.optical_badge(),
            OpticalAudioBadge::OpticalNative,
            "{stereo_title}"
        );
        assert_eq!(audio_fit(s), 7, "{stereo_title}");
        let legacy = crate::KernelRelease::parse(stereo_title, None).score(
            10 * GB,
            10,
            true,
            &DeviceProfile::fire_tv_aftdct31("opt"),
            7200,
        );
        assert_eq!(
            legacy.1,
            OpticalAudioBadge::OpticalNative,
            "legacy {stereo_title}"
        );
    }

    for multi_title in [
        "Film.2020.1080p.BluRay.x264.LPCM.5.1.mkv",
        "Film.2020.1080p.BluRay.x264.PCM.5.1.mkv",
        "Film.2020.1080p.BluRay.x264.LPCM.7.1.mkv",
        "Film.2020.1080p.BluRay.x264.PCM.7.1.mkv",
        "Film.2020.1080p.BluRay.LPCM.x264.5.1.mkv",
    ] {
        let s = score(multi_title, &fire, &movie(), &plain());
        assert_eq!(
            s.optical_badge(),
            OpticalAudioBadge::OpticalDownmix,
            "{multi_title}"
        );
        assert_eq!(audio_fit(s), 3, "{multi_title}");
        // eARC still scores multichannel LPCM at the top lossless tier (7).
        assert_eq!(
            audio_fit(score(multi_title, &hdmi, &movie(), &plain())),
            7,
            "eARC {multi_title}"
        );
        let legacy = crate::KernelRelease::parse(multi_title, None).score(
            10 * GB,
            10,
            true,
            &DeviceProfile::fire_tv_aftdct31("opt"),
            7200,
        );
        assert_eq!(
            legacy.1,
            OpticalAudioBadge::OpticalDownmix,
            "legacy {multi_title}"
        );
    }

    // Multichannel LPCM cannot act as an optical compatibility track for TrueHD.
    let truehd_pcm51 = score(
        "Film.2020.2160p.BluRay.REMUX.TrueHD.7.1.LPCM.5.1.mkv",
        &fire,
        &movie(),
        &plain(),
    );
    assert_eq!(
        truehd_pcm51.optical_badge(),
        OpticalAudioBadge::OpticalHeavy
    );
    let truehd_pcm20 = score(
        "Film.2020.2160p.BluRay.REMUX.TrueHD.7.1.LPCM.2.0.mkv",
        &fire,
        &movie(),
        &plain(),
    );
    assert_eq!(
        truehd_pcm20.optical_badge(),
        OpticalAudioBadge::OpticalNative
    );

    // Anime optical scoring: LPCM 2.0 beats LPCM 5.1.
    let anime_20 = score(
        "[G] Show - 01 [1080p BD HEVC LPCM 2.0]",
        &fire,
        &anime(AudioMode::Sub),
        &plain(),
    );
    let anime_51 = score(
        "[G] Show - 01 [1080p BD HEVC LPCM 5.1]",
        &fire,
        &anime(AudioMode::Sub),
        &plain(),
    );
    assert!(anime_20.key > anime_51.key);
    assert_eq!(anime_20.optical_badge(), OpticalAudioBadge::OpticalNative);
    assert_eq!(anime_51.optical_badge(), OpticalAudioBadge::OpticalDownmix);

    // Verified container truth: PCM 5.1 gets OpticalDownmix (fit 3), PCM 2.0 gets OpticalNative (fit 7).
    let mut ch_51 = [0u8; 10];
    ch_51[6] = 6;
    let truth_51 = with_truth(ContainerTruth {
        audio_codec_mask: AUDIO_PCM,
        best_channels: 6,
        lossless_channels: 6,
        optical_channels: 6,
        channels_by_codec: ch_51,
        ..mkv_truth()
    });
    let s_51 = score("Film.1080p.BluRay.x264", &fire, &movie(), &truth_51);
    assert_eq!(s_51.optical_badge(), OpticalAudioBadge::OpticalDownmix);
    assert_eq!(audio_fit(s_51), 3);

    let mut ch_20 = [0u8; 10];
    ch_20[6] = 2;
    let truth_20 = with_truth(ContainerTruth {
        audio_codec_mask: AUDIO_PCM,
        best_channels: 2,
        lossless_channels: 2,
        optical_channels: 2,
        channels_by_codec: ch_20,
        stereo_codecs: AUDIO_PCM,
        has_stereo_audio: true,
        ..mkv_truth()
    });
    let s_20 = score("Film.1080p.BluRay.x264", &fire, &movie(), &truth_20);
    assert_eq!(s_20.optical_badge(), OpticalAudioBadge::OpticalNative);
    assert_eq!(audio_fit(s_20), 7);

    // Split (title, filename): codec in one field, 5.1/7.1 channels in the other
    // must clear OPTICAL_COMPAT so Optical gets OpticalDownmix (fit 3) and eARC
    // keeps PCM 5.1/7.1 at lossless fit 7 (not downgraded to AC-3 fit 5).
    for (title, filename, expected_ch) in [
        (
            "Film 2020 1080p BluRay 5.1",
            "Film.2020.1080p.BluRay.LPCM.mkv",
            "5.1",
        ),
        (
            "Film 2020 1080p BluRay LPCM",
            "Film.2020.1080p.BluRay.5.1.mkv",
            "5.1",
        ),
        (
            "Film 2020 1080p BluRay LPCM 7.1",
            "Film.2020.1080p.BluRay.LPCM.mkv",
            "7.1",
        ),
    ] {
        let opt = score_release_v2(
            title,
            Some(filename),
            10 * GB,
            10,
            true,
            &fire,
            &movie(),
            &plain(),
        );
        assert_eq!(
            opt.optical_badge(),
            OpticalAudioBadge::OpticalDownmix,
            "{title} / {filename}"
        );
        assert_eq!(audio_fit(opt), 3, "optical fit for {title} / {filename}");
        let opt_why = Why(opt.why);
        assert_eq!(
            (opt_why.audio(), opt_why.channels()),
            (Some(WhyAudio::Pcm), Some(expected_ch))
        );

        let earc_res = score_release_v2(
            title,
            Some(filename),
            10 * GB,
            10,
            true,
            &hdmi,
            &movie(),
            &plain(),
        );
        assert_eq!(audio_fit(earc_res), 7, "eARC fit for {title} / {filename}");
        let earc_why = Why(earc_res.why);
        assert_eq!(
            (earc_why.audio(), earc_why.channels()),
            (Some(WhyAudio::Pcm), Some(expected_ch))
        );
    }
}

#[test]
fn mkv_native_tv_prefers_mkv_over_equal_tier_mp4_repack() {
    let tv = velvet_proto::DeviceProfile {
        device_id: "fire-tv".into(),
        name: "Fire TV".into(),
        model: "AFTDCT31".into(),
        max_width: 3840,
        max_height: 2160,
        supports_hevc: true,
        supports_av1: true,
        supports_dolby_vision: true,
        supports_dv_fel: false,
        supports_hdr10: true,
        audio_output: AudioOutputProfile::HdmiEarc,
        max_bitrate_mbps: 100,
        has_hi10p_hw: false,
        supports_ordered_chapters: false,
        device_class: velvet_proto::DeviceClass::Tv,
        audio_decode: vec![],
        hdr_display: true,
        containers: vec!["mkv".into(), "mp4".into()],
    };
    let mut browser = tv.clone();
    browser.device_class = velvet_proto::DeviceClass::Browser;
    browser.containers = vec!["mp4".into(), "hls_fmp4".into()];

    let make_pool = || {
        let mut mp4 = candidate(
            0,
            "Wildwood.2026.2160p.IT.WEB-DL.DV.HDR10+.DDP5.1.Atmos.H265.MP4-BTM",
            24 * GB,
        );
        mp4.filename = Some("Wildwood.2026.2160p.IT.WEB-DL.DV.HDR10+[Ben The Men].mp4".into());
        mp4.seeders = 20;

        let mut mkv = candidate(
            1,
            "Wildwood 2026 2160p iT WEB-DL DDP5.1 Atmos DV HDR H265-BYNDR",
            24 * GB,
        );
        mkv.filename =
            Some("Wildwood.2026.2160p.IT.WEB-DL.DDP5.1.Atmos.DV.HDR.H.265-BYNDR.mkv".into());
        mkv.seeders = 5;
        vec![mp4, mkv]
    };

    let sigs = vec![plain(), plain()];
    let mut tv_pool = make_pool();
    rank_candidates_v2_for_profile(&mut tv_pool, &tv, &movie(), &sigs);
    assert_eq!(
        tv_pool[0].id, "1",
        "MKV-native TV must prefer equal-tier MKV over MP4 repack despite fewer seeders"
    );

    let mut browser_pool = make_pool();
    rank_candidates_v2_for_profile(&mut browser_pool, &browser, &movie(), &sigs);
    assert_eq!(
        browser_pool[0].id, "0",
        "Browser profile without native MKV must not penalize MP4"
    );
}

#[test]
fn large_pools_keep_stable_ties_and_original_source_labels() {
    for count in [512, 513, 1025] {
        let mut rows: Vec<_> = (0..count)
            .map(|i| {
                let mut row = candidate(i, "Movie.1080p.WEB-DL.AVC", GB);
                row.seeders = (i % 7) as u32;
                row
            })
            .collect();
        let signals: Vec<_> = (0..count)
            .map(|i| CandidateSignals {
                source_label: Some(format!("Library {i}")),
                prefer_tie: i % 3 == 0,
                ..plain()
            })
            .collect();
        let mut expected: Vec<_> = (0..count).collect();
        expected.sort_by_key(|&i| std::cmp::Reverse((signals[i].prefer_tie, rows[i].seeders)));
        rank_candidates_v2(&mut rows, &fire_tv(), &movie(), &signals);
        for (row, i) in rows.iter().zip(expected) {
            assert_eq!(row.id, i.to_string());
            assert_eq!(
                row.provenance.as_deref(),
                Some(format!("Library {i} · WEB-DL").as_str())
            );
        }
    }
}

#[test]
fn dv_disabled_keeps_hybrid_hdr10_parity_and_rejects_profile_5_contradictions() {
    let hdr10_optical = DeviceCaps {
        supports_dolby_vision: false,
        supports_hdr10: true,
        audio_output: AudioOutputProfile::OpticalSpdif,
        ..fire_tv()
    };
    let room = movie();

    // Hybrid DV+HDR10 ties plain HDR10 at hdr_fit=5 so native optical AC-3 wins over E-AC-3,
    // while plain HDR10+ (fit=6) outranks hybrid DV+HDR10 (fit=5) and DV-only P5 is vetoed.
    let hybrid_ac3 = score(
        "Film.2024.2160p.WEB-DL.DV.HDR10.HEVC.DD5.1",
        &hdr10_optical,
        &room,
        &plain(),
    );
    let plain_hdr10_eac3 = score(
        "Film.2024.2160p.WEB-DL.HDR10.HEVC.DDP5.1",
        &hdr10_optical,
        &room,
        &plain(),
    );
    let plain_hdr10plus_eac3 = score(
        "Film.2024.2160p.WEB-DL.HDR10+.HEVC.DDP5.1",
        &hdr10_optical,
        &room,
        &plain(),
    );
    assert_eq!(hdr_fit(hybrid_ac3), 5);
    assert_eq!(hdr_fit(plain_hdr10_eac3), 5);
    assert_eq!(hdr_fit(plain_hdr10plus_eac3), 6);
    assert!(
        hybrid_ac3.key > plain_hdr10_eac3.key,
        "when hybrid plays its HDR10 base, optical AC-3 should break the tie over E-AC-3"
    );
    assert!(
        plain_hdr10plus_eac3.key > hybrid_ac3.key,
        "plain HDR10+ (fit=6) must outrank hybrid DV+HDR10 (fit=5) when DV is off"
    );

    // Contradictory release name claiming both P5 and HDR10 must still be vetoed without DV.
    let contradictory_p5 = score(
        "Film.2024.2160p.WEB-DL.DV.P5.HDR10.HEVC.DD5.1",
        &hdr10_optical,
        &room,
        &plain(),
    );
    assert_eq!(contradictory_p5.veto, VETO_DV_EL_UNSUPPORTED);

    // Partial container truth carrying dv_profile=5 without hdr must not clear the DV bit.
    let partial_p5 = with_truth(ContainerTruth {
        dv_profile: Some(5),
        hdr: None,
        ..mkv_truth()
    });
    let partial_result = score(
        "Film.2024.2160p.WEB-DL.HEVC.DD5.1",
        &hdr10_optical,
        &room,
        &partial_p5,
    );
    assert_eq!(partial_result.veto, VETO_DV_EL_UNSUPPORTED);
}

#[test]
fn verified_hdr10_base_layer_plays_without_dolby_vision_or_a_release_tag() {
    let no_dv = DeviceCaps {
        supports_dolby_vision: false,
        supports_hdr10: true,
        ..fire_tv()
    };
    let scored = |dv_profile, dv_bl_compat| {
        let truth = with_truth(ContainerTruth {
            hdr: None,
            dv_profile: Some(dv_profile),
            dv_bl_compat,
            dv_has_el: dv_profile == 7,
            ..mkv_truth()
        });
        score(
            "Film.2024.2160p.WEB-DL.HEVC.DDP5.1",
            &no_dv,
            &movie(),
            &truth,
        )
    };

    for (profile, compat) in [(8, 1), (7, 6)] {
        let s = scored(profile, Some(compat));
        assert_eq!((s.veto, hdr_fit(s)), (0, 5), "P{profile} compat {compat}");
        assert_eq!(Why(s.why).hdr_class(), 5, "P{profile} compat {compat}");
    }
    // No HDR10 base layer: Profile 5 whatever it claims, SDR/HLG bases, and unverified ones.
    for (profile, compat) in [
        (5, Some(0)),
        (5, Some(1)),
        (5, None),
        (8, Some(2)),
        (8, Some(4)),
        (8, None),
        (7, None),
    ] {
        assert_eq!(
            scored(profile, compat).veto,
            VETO_DV_EL_UNSUPPORTED,
            "P{profile} compat {compat:?}"
        );
    }
}

#[test]
fn avi_veto_is_capability_driven_and_never_outranks_modern_containers() {
    let mut android_tv = velvet_proto::DeviceProfile::fire_tv_aftdct31("android");
    android_tv.containers = vec![
        "mkv".into(),
        "mp4".into(),
        "hls_fmp4".into(),
        "webm".into(),
        "avi".into(),
    ];
    let android_caps = DeviceCaps::from(&android_tv);
    assert!(android_caps.supports_avi);

    let mut non_avi_tv = velvet_proto::DeviceProfile::fire_tv_aftdct31("non-avi");
    non_avi_tv.containers = vec!["mkv".into(), "mp4".into(), "hls_fmp4".into(), "webm".into()];
    let empty = velvet_proto::DeviceProfile::fire_tv_aftdct31("legacy");
    let generic = velvet_proto::DeviceProfile::generic("generic");

    let room = movie();
    let avi_name = CandidateSignals {
        legacy_container: true,
        avi_container: true,
        ..plain()
    };
    let non_avi_legacy = CandidateSignals {
        legacy_container: true,
        avi_container: false,
        ..plain()
    };
    let avi_truth = with_truth(ContainerTruth {
        container: TruthContainer::Avi,
        ..ContainerTruth::default()
    });

    // Non-AVI devices (webOS/Tizen-style container lists, empty containers, generic) keep the veto.
    for (label, profile) in [
        ("non-avi", &non_avi_tv),
        ("empty", &empty),
        ("generic", &generic),
    ] {
        let caps = DeviceCaps::from(profile);
        assert!(!caps.supports_avi, "{label} should not advertise AVI");
        for (kind, title, sig) in [
            ("name", "Film.2005.720p.XviD.AC3", &avi_name),
            ("truth", "Film.2005.720p.AC3", &avi_truth),
        ] {
            let scored = score(title, &caps, &room, sig);
            assert_eq!(scored.veto, VETO_LEGACY_CONTAINER, "{label} ({kind})");
            assert_eq!(scored.compat_score(), i32::MIN, "{label} ({kind})");
            assert_eq!(
                veto_line(scored.veto),
                Some("This TV can\u{2019}t play this video format"),
                "{label} ({kind})"
            );
        }
    }

    // AVI-capable Android TV lifts VETO_LEGACY_CONTAINER for actual AVI candidates.
    for (kind, title, sig) in [
        ("name", "Film.2005.DVDRip.XviD.MP3", &avi_name),
        ("truth", "Film.2005.480p.AC3", &avi_truth),
    ] {
        let scored = score(title, &android_caps, &room, sig);
        assert_eq!(scored.veto, 0, "android ({kind})");
        assert!(scored.compat_score() > 0, "android ({kind})");
        assert_eq!(veto_line(scored.veto), None, "android ({kind})");
    }

    // Even if `avi_container` is set without `legacy_container`, `is_legacy` still applies:
    // non-AVI profiles veto it and AVI-capable profiles demote it below modern containers.
    let avi_only_hint = CandidateSignals {
        legacy_container: false,
        avi_container: true,
        ..plain()
    };
    assert_eq!(
        score(
            "Film.2005.1080p.WEB-DL.AC3",
            &DeviceCaps::from(&non_avi_tv),
            &room,
            &avi_only_hint
        )
        .veto,
        VETO_LEGACY_CONTAINER
    );
    let avi_only_android = score(
        "Film.2005.1080p.WEB-DL.AC3",
        &android_caps,
        &room,
        &avi_only_hint,
    );
    let modern_720 = score(
        "Film.2005.720p.WEBRip.x264.AAC",
        &android_caps,
        &room,
        &plain(),
    );
    assert_eq!(avi_only_android.veto, 0);
    assert!(
        modern_720.key > avi_only_android.key,
        "avi_container hint alone must still demote below modern containers"
    );

    // Non-AVI legacy hints (e.g. `.divx` or `XviD.mkv`) and conflicting verified non-AVI
    // containers remain vetoed even when the TV advertises `"avi"`.
    assert_eq!(
        score("Film.2005.DivX.AC3", &android_caps, &room, &non_avi_legacy).veto,
        VETO_LEGACY_CONTAINER
    );
    let conflicting_mkv = CandidateSignals {
        legacy_container: true,
        avi_container: true,
        truth: Some(ContainerTruth {
            container: TruthContainer::Mkv,
            ..ContainerTruth::default()
        }),
        ..plain()
    };
    assert_eq!(
        score("Film.2005.XviD.mkv", &android_caps, &room, &conflicting_mkv).veto,
        VETO_LEGACY_CONTAINER
    );

    // Media3 AviExtractor does not recognize HEVC or AV1 FourCCs in AVI, so keep them vetoed
    // even on an AVI+HEVC+AV1-capable Android TV profile.
    assert!(android_caps.supports_hevc && android_caps.supports_av1);
    for (title, sig) in [
        ("Film.2005.1080p.HEVC.avi", &avi_truth),
        ("Film.2005.1080p.HEVC.avi", &avi_name),
        ("Film.2005.1080p.AV1.avi", &avi_truth),
        ("Film.2005.1080p.AV1.avi", &avi_name),
    ] {
        let scored = score(title, &android_caps, &room, sig);
        assert_eq!(scored.veto, VETO_CODEC_UNSUPPORTED, "{title}");
        assert_eq!(
            veto_line(scored.veto),
            Some("This TV can\u{2019}t play this video format"),
            "{title}"
        );
    }

    // Other hard vetoes (CAM) still fire on AVI-capable devices.
    let cam_avi = score("Film.2005.CAM.XviD", &android_caps, &room, &avi_name);
    assert_eq!(cam_avi.veto, VETO_CAM);

    // Ranking invariant: even when AVI is playable (veto == 0), modern MKV/MP4 H.264/HEVC prints
    // strictly outrank legacy AVI/XviD across resolutions, sources, audio tracks, and domains.
    let mut avi_1080 = candidate(0, "Film.2005.1080p.BluRay.XviD.AC3.5.1.avi", 4 * GB);
    avi_1080.filename = Some("Film.2005.1080p.BluRay.XviD.AC3.5.1.avi".into());
    avi_1080.seeders = 100;
    let mut mp4_720 = candidate(1, "Film.2005.720p.WEBRip.x264.AAC.mp4", 2 * GB);
    mp4_720.filename = Some("Film.2005.720p.WEBRip.x264.AAC.mp4".into());
    mp4_720.seeders = 5;
    let mut mkv_1080 = candidate(2, "Film.2005.1080p.WEB-DL.x265.EAC3.mkv", 5 * GB);
    mkv_1080.filename = Some("Film.2005.1080p.WEB-DL.x265.EAC3.mkv".into());
    mkv_1080.seeders = 5;
    let mut mkv_720 = candidate(3, "Film.2005.720p.WEBRip.x264.AAC.mkv", 2 * GB);
    mkv_720.filename = Some("Film.2005.720p.WEBRip.x264.AAC.mkv".into());
    mkv_720.seeders = 5;

    let mut pool = vec![avi_1080, mp4_720, mkv_1080, mkv_720];
    let signals = vec![
        CandidateSignals {
            legacy_container: true,
            avi_container: true,
            truth: Some(ContainerTruth {
                container: TruthContainer::Avi,
                ..ContainerTruth::default()
            }),
            ..plain()
        },
        plain(),
        plain(),
        plain(),
    ];
    rank_candidates_v2_for_profile(&mut pool, &android_tv, &room, &signals);
    let ids: Vec<_> = pool.iter().map(|c| c.id.as_str()).collect();
    // 1080p MKV > 720p MKV (prefer_mkv tie-break over equal 720p MP4) > 720p MP4 > 1080p BluRay XviD AVI
    assert_eq!(ids, ["2", "3", "1", "0"]);
    assert!(pool.iter().all(|c| c.veto == 0 && c.veto_line.is_none()));
    assert!(pool[2].score > pool[3].score);

    // `!is_legacy` sits directly below `cached`: a cached modern 1080p MKV beats a cached AVI
    // even when the AVI is pinned, exact-matched, or has higher lang_fit.
    let mkv_title = "Show.S01E03.1080p.WEB-DL.x264.AAC.mkv";
    let avi_title = "Show.S01E03.DVDRip.XviD.MP3.avi";
    let pinned_avi = CandidateSignals {
        pin_lineage_match: true,
        identity: IdentityTier::Exact,
        lang_fit: 3,
        ..avi_name.clone()
    };
    let unpinned_mkv = CandidateSignals {
        pin_lineage_match: false,
        identity: IdentityTier::Plausible,
        lang_fit: 2,
        ..plain()
    };
    assert!(
        score(mkv_title, &android_caps, &room, &unpinned_mkv).key
            > score(avi_title, &android_caps, &room, &pinned_avi).key,
        "unpinned cached 1080p MKV must beat pinned cached AVI"
    );

    let exact_avi = CandidateSignals {
        identity: IdentityTier::Exact,
        lang_fit: 2,
        ..avi_name.clone()
    };
    let plausible_mkv = CandidateSignals {
        identity: IdentityTier::Plausible,
        lang_fit: 2,
        ..plain()
    };
    assert!(
        score(mkv_title, &android_caps, &room, &plausible_mkv).key
            > score(avi_title, &android_caps, &room, &exact_avi).key,
        "plausible cached 1080p MKV (e.g. season pack) must beat exact cached AVI"
    );

    let exact_mkv_lang1 = CandidateSignals {
        identity: IdentityTier::Exact,
        lang_fit: 1,
        ..plain()
    };
    assert!(
        score(mkv_title, &android_caps, &room, &exact_mkv_lang1).key
            > score(avi_title, &android_caps, &room, &exact_avi).key,
        "exact cached MKV (lang_fit=1) must beat exact cached AVI (lang_fit=2)"
    );

    // Solo/local cached AVI beats an uncached remote MKV and has veto == 0.
    let cached_local_avi = score_release_v2(
        avi_title,
        Some(avi_title),
        350_000_000,
        0,
        true,
        &android_caps,
        &room,
        &CandidateSignals {
            is_local: true,
            ..exact_avi
        },
    );
    let uncached_mkv = score_release_v2(
        mkv_title,
        Some(mkv_title),
        4 * GB,
        40,
        false,
        &android_caps,
        &room,
        &CandidateSignals {
            identity: IdentityTier::Exact,
            ..plain()
        },
    );
    assert_eq!(cached_local_avi.veto, 0);
    assert!(cached_local_avi.key > uncached_mkv.key);

    // Same invariant holds for Anime where source tier otherwise outranks resolution.
    let anime_room = RoomPrefs {
        domain: Domain::Anime,
        audio_mode: AudioMode::Sub,
        duration_secs: 1440,
        duration_trusted: true,
    };
    let avi_anime = score(
        "[Grp] Show - 01 [720p BluRay XviD Multi-Subs]",
        &android_caps,
        &anime_room,
        &avi_name,
    );
    let mkv_anime = score(
        "[Grp] Show - 01 [720p WEB-DL x264 Multi-Subs]",
        &android_caps,
        &anime_room,
        &plain(),
    );
    assert_eq!(avi_anime.veto, 0);
    assert!(mkv_anime.key > avi_anime.key);

    // Max-field compat_score never overflows positive i32 with the 36-bit key layout.
    let max_signals = CandidateSignals {
        identity: IdentityTier::Exact,
        pin_lineage_match: true,
        lang_fit: 3,
        curation: CurationTier::Best,
        outcome: OutcomeSignal {
            plays_ok: 4,
            decoder_fails: 0,
            heavy_drops: false,
        },
        truth: Some(ContainerTruth {
            cues: TruthCues::Present,
            ..mkv_truth()
        }),
        ..plain()
    };
    let maxed = score_release_v2(
        "Film.2025.2160p.UHD.BluRay.REMUX.DV.P8.HDR10+.HEVC.AC3.5.1",
        None,
        40 * GB,
        500,
        true,
        &android_caps,
        &room,
        &max_signals,
    );
    assert_eq!(maxed.veto, 0);
    assert!(maxed.compat_score() > 0);
}
