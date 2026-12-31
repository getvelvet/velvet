//! Deterministic kernel micro-benchmark (Priority 2: speed). Single-threaded
//! by design so it stays polite on a shared box.
//!
//! ```sh
//! nice -n 10 cargo run -q --release -p velvet-ranker --example ranker_bench [-- --samples 31]
//! ```
//!
//! For each workload: warmup, then `samples` timed batches. Reports median,
//! p95 and min ns/op plus a noise floor (MAD / median) and emits
//! `METRIC name=value` lines for pi-autoresearch:
//!
//! * `parse_ns`      `parse_kernel_fields` per release
//! * `score_v1_ns`   legacy `score_candidate` per pre-parsed release
//! * `score_v2_ns`   `score_prepared_v2` per pre-parsed release, averaged over
//!   four devices and two rooms (no parsing)
//! * `parse_score_v2_ns` `score_release_v2` (parse + score) per release
//! * `rank500_us`    `rank_candidates_v2` over 500 candidates, per call (the
//!   list copy is made outside the timed region)
//! * `rank_cand_ns`  rank500_us per candidate, in ns
//! * `bench_ns`      primary: parse_ns + score_v2_ns (the per-candidate hot path)

use std::hint::black_box;
use std::time::{Duration, Instant};

use velvet_proto::{
    AudioOutputProfile, DeviceProfile, OpticalAudioBadge, ParsedRelease, StreamCandidate,
};
use velvet_ranker::{
    AudioMode, CandidateSignals, DeviceCaps, Domain, PreparedCaps, PreparedRelease, RoomPrefs,
    parse_kernel_fields, parse_release, prepare_caps, prepare_release, rank_candidates_v2,
    score_candidate, score_prepared_v2, score_release_v2,
};

/// A fixed, realistic mix (independent of the quality corpus).
const TITLES: [&str; 48] = [
    "Dune.Part.Two.2024.2160p.UHD.BluRay.REMUX.DV.HDR10.HEVC.TrueHD.7.1.Atmos-FGT",
    "The.Bear.S03E01.1080p.HULU.WEB-DL.DDP5.1.H.264-NTb",
    "[SubsPlease] Sousou no Frieren - 01 (1080p) [F02B9CA7].mkv",
    "Oppenheimer.2023.1080p.BluRay.x264.DTS-HD.MA.5.1-GRP",
    "Avatar.2009.2160p.UHD.BluRay.REMUX.DV.P7.FEL.HDR10.HEVC.TrueHD.7.1.Atmos",
    "Wicked.2024.HDCAM.x264.AAC",
    "Severance.S02E01.2160p.ATVP.WEB-DL.DDP5.1.Atmos.DV.HDR.H.265-FLUX",
    "[Judas] Vinland Saga (Season 2) [BD 1080p][HEVC x265 10bit][Dual-Audio][Eng-Subs]",
    "Stranger.Things.S04E01.720p.NF.WEBRip.x264-GalaxyTV",
    "Interstellar.2014.2160p.UHD.BluRay.x265.10bit.HDR.DTS-HD.MA.5.1",
    "Godzilla.Minus.One.2023.1080p.WEB.H264-SLOT",
    "Breaking.Bad.S01E01.720p.HDTV.x264-CTU",
    "Blade.Runner.2049.2017.2160p.WEB-DL.DDP5.1.HDR10+.HEVC",
    "[Erai-raws] Kaiju No 8 - 01 [1080p][Multiple Subtitle][ENG][POR-BR]",
    "Barbie.2023.2160p.MAX.WEB-DL.DDP5.1.Atmos.DV.H.265",
    "Heat.1995.1080p.BDRemux.AVC.DTS-HD.MA.5.1",
    "Avatar.2009.1080p.3D.HSBS.BluRay.x264",
    "Planet.Earth.III.S01E01.2160p.iP.WEB-DL.AAC2.0.HLG.H.265",
    "Seinfeld.S04E11.DVDRip.XviD-SAiNTS",
    "Top.Gun.Maverick.2022.1080p.WEB-DL.DD+5.1.Atmos.H.264",
    "千と千尋の神隠し Spirited Away 2001 2160p UHD BluRay HDR10 HEVC TrueHD 5.1",
    "[Kametsu] Steins;Gate [BD 1080p Hi10 FLAC]",
    "Arrival 2016 3840x2160 HDR10 BluRay REMUX HEVC",
    "Some Movie 2024 1080p WEB-DL [💾 4.2 GB] [👤 312]",
    "The.Last.of.Us.S02E03.2160p.MAX.WEB-DL.DDP5.1.DV.HDR10.H.265-NTb",
    "[ASW] Dandadan - 12 [1080p HEVC x265 10Bit][AAC]",
    "Shogun.2024.S01.COMPLETE.1080p.DSNP.WEB-DL.DDP5.1.H.264-FLUX",
    "La.Casa.de.Papel.S05E10.MULTi.1080p.NF.WEB-DL.x264-AMB3R",
    "Gladiator.II.2024.1080p.CAMRip.x264-AOC",
    "The.Matrix.1999.REMASTERED.1080p.BluRay.x265.10bit.AAC.5.1-Tigole",
    "[Erai-raws] One Piece - 1100 [720p][Multiple Subtitle][ENG][POR-BR]",
    "Kingdom.of.the.Planet.of.the.Apes.2024.REPACK.2160p.WEB-DL.DDP5.1.Atmos.HDR10P.H.265",
    "Fallout.S01E01.1080p.AMZN.WEBRip.DDP5.1.x265.10bit-GalaxyTV",
    "Parasite.2019.KOREAN.1080p.BluRay.DTS.x264-HDH",
    "Alien Romulus (2024) [2160p] [4K] [WEB] [5.1] [YTS.MX]",
    "Inside.Out.2.2024.1080p.TS.x264-COLLECTiVE",
    "Doctor.Who.2023.S01E01.1080p.iP.WEB-DL.AAC2.0.H.264-NTb",
    "[Yameii] Kaiju No. 8 - S01E05 [English Dub] [CR WEB-DL 1080p] [F53DB37A]",
    "Mad.Max.Fury.Road.2015.2160p.UHD.BluRay.REMUX.HDR.HEVC.Atmos-EPSiLON",
    "The.Simpsons.S35E01.720p.HDTV.x264-SYNCOPY",
    "Amélie.2001.FRENCH.1080p.BluRay.DTS-HD.MA.5.1.x264",
    "John.Wick.Chapter.4.2023.2160p.AMZN.WEB-DL.DDP5.1.Atmos.DV.HDR10P.H.265-FLUX",
    "Spider-Man.Across.the.Spider-Verse.2023.1080p.WEB.H264-NAISU",
    "[SubsPlease] Jujutsu Kaisen - 47 (720p) [ABCD1234].mkv",
    "Avengers.Endgame.2019.3D.1080p.BluRay.Half-SBS.DTS-HD.MA.7.1-FGT",
    "Tenet.2020.IMAX.2160p.UHD.BluRay.x265.10bit.HDR.DTS-HD.MA.5.1-SWTYBLZ",
    "The.Boys.S04E01.PROPER.1080p.WEB.h264-ETHEL",
    "Poor.Things.2023.1080p.BluRay.FLAC.2.0.x264-HiFi",
];

struct Stats {
    median: f64,
    p95: f64,
    min: f64,
    noise_pct: f64,
}

fn stats(mut samples: Vec<f64>) -> Stats {
    samples.sort_by(f64::total_cmp);
    let n = samples.len();
    let median = samples[n / 2];
    let p95 = samples[((n as f64 * 0.95).ceil() as usize).min(n) - 1];
    let mut dev: Vec<f64> = samples.iter().map(|s| (s - median).abs()).collect();
    dev.sort_by(f64::total_cmp);
    let mad = dev[n / 2];
    Stats {
        median,
        p95,
        min: samples[0],
        noise_pct: 100.0 * mad / median,
    }
}

/// Time `ops` operations of `f` per sample, after a warmup.
fn bench(samples: usize, ops: usize, mut f: impl FnMut()) -> Stats {
    let warm = Instant::now();
    while warm.elapsed() < Duration::from_millis(150) {
        f();
    }
    let mut out = Vec::with_capacity(samples);
    for _ in 0..samples {
        let start = Instant::now();
        f();
        out.push(start.elapsed().as_nanos() as f64 / ops as f64);
    }
    stats(out)
}

fn candidate(i: usize) -> StreamCandidate {
    StreamCandidate {
        id: i.to_string(),
        provider: "bench".into(),
        debrid_provider: None,
        raw_title: TITLES[i % TITLES.len()].into(),
        filename: i
            .is_multiple_of(3)
            .then(|| format!("{}.mkv", TITLES[(i + 5) % TITLES.len()])),
        info_hash: None,
        file_idx: None,
        direct_url: None,
        size_bytes: 1_000_000_000 + (i as u64 * 97_000_000) % 60_000_000_000,
        seeders: (i as u32 * 37) % 300,
        cached: !i.is_multiple_of(4),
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

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let samples: usize = args
        .iter()
        .position(|a| a == "--samples")
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(31)
        .max(1);
    const REPS: usize = 100;
    let ops = TITLES.len() * REPS;

    let profile = DeviceProfile::fire_tv_aftdct31("bench");
    let caps = DeviceCaps::from(&profile);
    let room = RoomPrefs {
        domain: Domain::Movie,
        audio_mode: AudioMode::Original,
        duration_secs: 7200,
        duration_trusted: true,
    };
    let signals = CandidateSignals::default();
    let parsed: Vec<ParsedRelease> = TITLES.iter().map(|t| parse_release(t, None)).collect();
    let prepared: Vec<PreparedRelease> = TITLES.iter().map(|t| prepare_release(t, None)).collect();

    // Score-only workload: four device classes x two rooms.
    let mut device_set = vec![caps];
    for (hevc, dv, fel, hdr10, output, max_height) in [
        (true, true, true, true, AudioOutputProfile::HdmiEarc, 2160),
        (
            true,
            false,
            false,
            true,
            AudioOutputProfile::OpticalSpdif,
            2160,
        ),
        (
            false,
            false,
            false,
            false,
            AudioOutputProfile::StereoPcm,
            1080,
        ),
    ] {
        device_set.push(DeviceCaps {
            supports_hevc: hevc,
            supports_av1: hevc,
            supports_dolby_vision: dv,
            supports_dv_fel: fel,
            supports_hdr10: hdr10,
            has_hi10p_hw: false,
            supports_ordered_chapters: false,
            supports_avi: false,
            audio_output: output,
            max_height,
            max_bitrate_mbps: 80,
        });
    }
    let kcaps: Vec<PreparedCaps> = device_set.iter().map(prepare_caps).collect();
    let rooms = [
        room,
        RoomPrefs {
            domain: Domain::Anime,
            audio_mode: AudioMode::Sub,
            duration_secs: 1440,
            duration_trusted: false,
        },
    ];
    let score_ops = ops * kcaps.len() * rooms.len();

    let parse = bench(samples, ops, || {
        for _ in 0..REPS {
            for t in TITLES {
                black_box(parse_kernel_fields(black_box(t), None));
            }
        }
    });
    let score_v1 = bench(samples, ops, || {
        for _ in 0..REPS {
            for p in &parsed {
                black_box(score_candidate(
                    black_box(p),
                    8_000_000_000,
                    50,
                    true,
                    &profile,
                ));
            }
        }
    });
    let score_v2 = bench(samples, score_ops, || {
        for _ in 0..REPS {
            for c in &kcaps {
                for r in &rooms {
                    for (i, p) in prepared.iter().enumerate() {
                        black_box(score_prepared_v2(
                            black_box(p),
                            8_000_000_000 + i as u64 * 1_000_000,
                            50,
                            i % 3 != 0,
                            c,
                            r,
                            &signals,
                        ));
                    }
                }
            }
        }
    });
    let parse_v2 = bench(samples, ops, || {
        for _ in 0..REPS {
            for t in TITLES {
                black_box(score_release_v2(
                    black_box(t),
                    None,
                    8_000_000_000,
                    50,
                    true,
                    &caps,
                    &room,
                    &signals,
                ));
            }
        }
    });

    // rank_candidates_v2 over 500 candidates; the copy happens outside the clock.
    let template: Vec<StreamCandidate> = (0..500).map(candidate).collect();
    let rank = {
        let mut out = Vec::new();
        let warm = Instant::now();
        while warm.elapsed() < Duration::from_millis(150) {
            let mut list = template.clone();
            rank_candidates_v2(&mut list, &caps, &room, &[]);
            black_box(&list);
        }
        for _ in 0..samples.min(21) {
            let mut list = template.clone();
            let start = Instant::now();
            rank_candidates_v2(&mut list, &caps, &room, &[]);
            out.push(start.elapsed().as_nanos() as f64);
            black_box(&list);
        }
        stats(out)
    };

    println!("workload            median      p95      min   noise(MAD)");
    for (name, s, unit) in [
        ("parse", &parse, "ns/op"),
        ("score_v1", &score_v1, "ns/op"),
        ("score_v2", &score_v2, "ns/op"),
        ("parse+score_v2", &parse_v2, "ns/op"),
    ] {
        println!(
            "{name:<16} {:>9.2} {:>8.2} {:>8.2}   {:>5.2}%  {unit}",
            s.median, s.p95, s.min, s.noise_pct
        );
    }
    println!(
        "{:<16} {:>9.1} {:>8.1} {:>8.1}   {:>5.2}%  us/call (500 candidates)",
        "rank500_v2",
        rank.median / 1000.0,
        rank.p95 / 1000.0,
        rank.min / 1000.0,
        rank.noise_pct
    );
    println!("METRIC bench_ns={:.2}", parse.median + score_v2.median);
    println!("METRIC parse_ns={:.2}", parse.median);
    println!("METRIC parse_p95_ns={:.2}", parse.p95);
    println!("METRIC score_v1_ns={:.2}", score_v1.median);
    println!("METRIC score_v2_ns={:.2}", score_v2.median);
    println!("METRIC parse_score_v2_ns={:.2}", parse_v2.median);
    println!("METRIC rank500_us={:.2}", rank.median / 1000.0);
    println!("METRIC rank_cand_ns={:.2}", rank.median / 500.0);
    println!(
        "METRIC noise_pct={:.2}",
        parse.noise_pct.max(score_v2.noise_pct)
    );
}
