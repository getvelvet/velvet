//! Native Windows tests for handle-relative local media libraries (`fs_safe_windows.rs`).

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use uuid::Uuid;
use velvet_plugins::SecretConfig;

use super::{LocalLibraryConfig, LocalLibraryKind, fs_safe, probe, validate_libraries};
use crate::BrainState;
use crate::config::BrainConfig;
use crate::preflight::{CuesState, VideoCodec, mkv, model::Container, mp4};

/// Create a temporary directory outside `%USERPROFILE%\AppData` (which is a
/// protected Windows root) so local library root validation passes cleanly.
struct MediaScratch(PathBuf);

impl MediaScratch {
    fn new(tag: &str) -> Self {
        let base = std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from(r"C:\"))
            .join("target")
            .join("velvet-win-local-tests");
        fs::create_dir_all(&base).unwrap();
        let dir = base.join(format!("{tag}-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for MediaScratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn windows_junction_escape_and_ads_are_rejected() {
    let lib = MediaScratch::new("junction-lib");
    let outside = MediaScratch::new("junction-outside");
    let secret = outside.path().join("outside.mkv");
    fs::write(&secret, b"outside secret").unwrap();

    let junction = lib.path().join("escape");
    let status = Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            junction.to_str().unwrap(),
            outside.path().to_str().unwrap(),
        ])
        .status()
        .expect("cmd mklink /J");
    assert!(status.success(), "mklink /J should succeed without admin");

    let root = fs_safe::open_absolute_dir(lib.path()).unwrap();
    // Directory junction must be refused by `open_dir` and `open_regular_anchored`.
    assert!(fs_safe::open_dir(&root, std::ffi::OsStr::new("escape")).is_err());
    assert!(fs_safe::open_regular_anchored(&root, Path::new("escape/outside.mkv")).is_err());

    // Alternate Data Stream, reserved DOS names, and trailing dots must be rejected.
    let normal = lib.path().join("movie.mkv");
    fs::write(&normal, b"hello").unwrap();
    assert!(fs_safe::open_regular_anchored(&root, Path::new("movie.mkv:evil")).is_err());
    assert!(fs_safe::open_regular_anchored(&root, Path::new("CON.mkv")).is_err());
    assert!(fs_safe::open_regular_anchored(&root, Path::new("movie.mkv.")).is_err());
}

#[test]
fn windows_protected_roots_rejected_at_config_and_open() {
    for bad in [
        r"C:\",
        r"c:\windows",
        r"C:\ProgramData",
        r"\\server\share\movies",
    ] {
        let cfg = LocalLibraryConfig {
            id: "bad".into(),
            name: "Bad".into(),
            path: PathBuf::from(bad),
            kind: LocalLibraryKind::Movies,
            enabled: true,
            removable: false,
            sentinel: None,
            nfo_precedence: Default::default(),
            own_tab: false,
        };
        assert!(
            validate_libraries(&[cfg], &[]).is_err(),
            "expected {bad} to be rejected"
        );
    }

    assert!(fs_safe::open_absolute_dir(Path::new(r"C:\Windows")).is_err());
    if Path::new(r"C:\PROGRA~1").exists() {
        assert!(fs_safe::open_absolute_dir(Path::new(r"C:\PROGRA~1")).is_err());
    }
}

#[test]
fn windows_seek_read_probes_real_mkv_and_mp4_containers() {
    let dir = MediaScratch::new("probe");
    for (name, bytes, container, cues) in [
        (
            "tail-moov.mp4",
            mp4::local_fixture(),
            Container::Mp4,
            CuesState::Absent,
        ),
        (
            "cues.mkv",
            mkv::local_fixture(true),
            Container::Mkv,
            CuesState::Present,
        ),
        (
            "no-cues.mkv",
            mkv::local_fixture(false),
            Container::Mkv,
            CuesState::Absent,
        ),
    ] {
        let path = dir.path().join(name);
        fs::write(&path, &bytes).unwrap();
        let file = File::open(&path).unwrap();
        let attempt = probe::probe(bytes.len() as u64, None, CuesState::Unknown, |at, len| {
            probe::read_at(&file, at, len)
        })
        .unwrap()
        .unwrap();
        assert!(attempt.parsed);
        let report = attempt.report;
        assert_eq!(report.facts.container, container);
        assert_eq!(report.facts.cues, cues);
        if container == Container::Mp4 {
            assert_eq!(report.facts.vcodec, Some(VideoCodec::Avc));
            assert!(report.windows > 2);
        }
    }
}

#[tokio::test]
async fn windows_full_scan_stores_forward_slash_rel_paths_and_verifies_sentinel() {
    let scratch = MediaScratch::new("scan-full");
    let lib_dir = scratch.path().join("library");
    let sub = lib_dir.join("Movies").join("Dune (2021)");
    fs::create_dir_all(&sub).unwrap();

    let mkv_bytes = mkv::local_fixture(true);
    let movie = sub.join("Dune.2021.2160p.mkv");
    {
        let mut f = File::create(&movie).unwrap();
        f.write_all(&mkv_bytes).unwrap();
        f.sync_all().unwrap();
    }
    fs::write(
        sub.join("Dune.2021.2160p.en.srt"),
        "1\r\n00:00:01,000 --> 00:00:02,000\r\nHi\r\n",
    )
    .unwrap();
    fs::write(lib_dir.join(".velvet-root"), "usb-sentinel-v1").unwrap();

    let cfg = LocalLibraryConfig {
        id: "win-movies".into(),
        name: "Win Movies".into(),
        path: lib_dir.clone(),
        kind: LocalLibraryKind::Movies,
        enabled: true,
        removable: false,
        sentinel: Some(".velvet-root".into()),
        nfo_precedence: Default::default(),
        own_tab: false,
    };
    validate_libraries(std::slice::from_ref(&cfg), &[]).unwrap();

    let brain_cfg = BrainConfig {
        bind_addr: "127.0.0.1:0".into(),
        data_dir: scratch.path().join("data"),
        plugins_dir: scratch.path().join("plugins"),
        secrets_path: scratch.path().join("secrets.toml"),
        builtin_scrapers: false,
        require_auth: false,
        local_libraries: vec![cfg],
        ..Default::default()
    };
    let state = Arc::new(
        BrainState::new(brain_cfg, SecretConfig::default())
            .await
            .unwrap(),
    );
    state.initialize().await.unwrap();
    state.scan_local_libraries().await.unwrap();

    let files = state.db.local_inventory().await.unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(
        files[0].rel_path, "Movies/Dune (2021)/Dune.2021.2160p.mkv",
        "DB rel_path must use forward slashes on Windows"
    );
    let sidecars = state.db.local_sidecars(&files[0].file_id).await.unwrap();
    assert_eq!(sidecars.len(), 1);
    assert_eq!(
        sidecars[0].rel_path,
        "Movies/Dune (2021)/Dune.2021.2160p.en.srt"
    );

    // Windows seek_read moves the file cursor when sniffing. The relay
    // must reposition this same anchored handle before sequential reads.
    let source = state
        .local_source(Some(&files[0].file_id), None)
        .await
        .unwrap()
        .unwrap();
    let range = crate::watch::proxy::ByteRange::From(3);
    let response = super::stream::relay(source, range, false, None, |_| {}).await;
    let bytes = axum::body::to_bytes(response.into_body(), mkv_bytes.len())
        .await
        .unwrap();
    assert_eq!(&bytes[..], &mkv_bytes[3..]);
}
