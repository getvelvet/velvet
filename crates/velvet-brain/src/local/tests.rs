use std::fs;
use std::os::unix::fs::symlink;

use axum::http::{StatusCode, header};
use serde_json::{Value, json};
use tempfile::TempDir;
use velvet_db::local::LocalLookup;
use velvet_plugins::SecretConfig;
use velvet_proto::watch::{PlanMedia, ScreenCaps, WatchSession, WatchStartRequest};
use velvet_proto::{MediaKind, StreamResolveResponse};

use super::inventory_tests::{generations, monitor};
use super::*;
use crate::config::BrainConfig;
use crate::preflight::{CuesState, VideoCodec, mkv, model::Container, mp4};

pub(super) fn config(dir: &TempDir) -> LocalLibraryConfig {
    LocalLibraryConfig {
        id: "test".into(),
        name: "Test library".into(),
        path: dir.path().join("library"),
        kind: LocalLibraryKind::Mixed,
        enabled: true,
        removable: true,
        sentinel: Some(".mounted".into()),
        nfo_precedence: Default::default(),
        own_tab: false,
    }
}

pub(super) async fn state(dir: &TempDir, cfg: LocalLibraryConfig, auth: bool) -> Arc<BrainState> {
    let state = unscanned_state(dir, cfg, auth).await;
    state.scan_local_libraries().await.unwrap();
    state
}

async fn unscanned_state(dir: &TempDir, cfg: LocalLibraryConfig, auth: bool) -> Arc<BrainState> {
    unscanned_libraries(dir, vec![cfg], auth).await
}

pub(super) async fn unscanned_libraries(
    dir: &TempDir,
    configs: Vec<LocalLibraryConfig>,
    auth: bool,
) -> Arc<BrainState> {
    let config = BrainConfig {
        bind_addr: "127.0.0.1:0".into(),
        data_dir: dir.path().join("data"),
        plugins_dir: dir.path().join("plugins"),
        secrets_path: dir.path().join("secrets.toml"),
        builtin_scrapers: false,
        require_auth: auth,
        local_libraries: configs,
        ..Default::default()
    };
    let state = Arc::new(
        BrainState::new(config, SecretConfig::default())
            .await
            .unwrap(),
    );
    state.initialize().await.unwrap();
    state
}

#[test]
fn host_roots_reject_protected_paths_overlaps_and_unsafe_sentinels() {
    let temp = tempfile::tempdir().unwrap();
    let cfg = config(&temp);
    let mut bad = cfg.clone();
    for path in [
        "/",
        "/root",
        "/boot",
        "/usr/local",
        "/bin",
        "/sbin",
        "/lib",
        "/etc",
        "/proc",
        "/sys",
        "/dev",
        "/var/movies",
        "/run",
        "/run/user/1000",
        "/run/mediator",
        "/tmp/.ssh/movies",
        "/tmp/.gnupg/movies",
        "/tmp/.config/movies",
        "relative",
        "/tmp/../tmp/media",
    ] {
        bad.path = path.into();
        assert!(validate_libraries(&[bad.clone()], &[]).is_err(), "{path}");
    }
    if let Some(home) = std::env::var_os("HOME") {
        bad.path = home.into();
        assert!(validate_libraries(&[bad], &[]).is_err());
    }
    assert!(validate_libraries(std::slice::from_ref(&cfg), &[cfg.path.join("data")]).is_err());
    let mut other = cfg.clone();
    other.path = temp.path().join("other");
    assert!(validate_libraries(&[cfg.clone(), other.clone()], &[]).is_err());
    other.id = "other".into();
    other.path = cfg.path.join("subfolder");
    assert!(validate_libraries(&[cfg.clone(), other], &[]).is_err());
    let mut bad = cfg.clone();
    bad.sentinel = Some("../sentinel".into());
    assert!(validate_libraries(&[bad], &[]).is_err());
    assert!(validate_libraries(std::slice::from_ref(&cfg), &[]).is_ok());
    let mut removable = cfg;
    removable.path = "/run/media/user/Library".into();
    assert!(validate_libraries(&[removable], &[]).is_ok());
}

#[test]
fn anchored_open_rejects_symlink_components_and_special_files() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("library");
    fs::create_dir(&root).unwrap();
    fs::write(temp.path().join("outside.mkv"), b"outside").unwrap();
    symlink(temp.path(), root.join("escaped")).unwrap();
    symlink(temp.path().join("outside.mkv"), root.join("link.mkv")).unwrap();
    let fifo =
        std::ffi::CString::new(root.join("fifo.mkv").as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: the temporary, NUL-terminated name lives through mkfifo.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    let _socket = std::os::unix::net::UnixListener::bind(root.join("sock.mkv")).unwrap();
    let descriptor = fs::File::open(&root).unwrap();
    for name in [
        "escaped/outside.mkv",
        "link.mkv",
        "../outside.mkv",
        "fifo.mkv",
        "sock.mkv",
    ] {
        assert!(
            fs_safe::open_regular_anchored(&descriptor, Path::new(name)).is_err(),
            "{name}"
        );
    }
}

#[test]
fn pread_probes_real_container_structure_outside_the_head_and_tail() {
    let dir = tempfile::tempdir().unwrap();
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
        let file = fs::File::open(path).unwrap();
        let attempt = probe::probe(bytes.len() as u64, None, CuesState::Unknown, |at, len| {
            probe::read_at(&file, at, len)
        })
        .unwrap()
        .unwrap();
        assert!(attempt.parsed);
        let report = attempt.report;
        assert_eq!(report.facts.container, container);
        assert_eq!(report.facts.cues, cues);
        let hash_window = 64 * 1024;
        assert_eq!(
            report.os_file_hash,
            crate::preflight::oshash::opensubtitles_hash(
                &bytes[..hash_window],
                &bytes[bytes.len() - hash_window..],
                bytes.len() as u64
            )
        );
        if container == Container::Mp4 {
            assert_eq!(report.facts.vcodec, Some(VideoCodec::Avc));
            assert!(report.windows > 2);
        }
    }
}

#[tokio::test]
async fn first_play_persists_hash_and_cues_only_for_the_opened_revision() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&dir);
    fs::create_dir(&cfg.path).unwrap();
    fs::write(cfg.path.join(".mounted"), "").unwrap();
    let path = cfg.path.join("Film.mkv");
    let mut bytes = mkv::local_fixture(true);
    fs::write(&path, &bytes).unwrap();
    let brain = state(&dir, cfg.clone(), false).await;
    let file = brain.db.local_inventory().await.unwrap().pop().unwrap();
    let key = (file.uid.clone(), 0);
    let facts = async || {
        brain
            .db
            .release_facts(std::slice::from_ref(&key))
            .await
            .unwrap()
            .remove(&key)
            .unwrap()
    };
    assert!(file.head_hash.is_some());
    assert_eq!(file.os_hash, None);
    let cold = facts().await;
    assert_eq!(cold.os_file_hash, None);
    assert_eq!(cold.has_cues, CuesState::Unknown.as_db());

    let source = brain
        .local_source(None, Some(&file.uid))
        .await
        .unwrap()
        .unwrap();
    // A metadata-only update prepared before playback must not erase the hash.
    fs::write(cfg.path.join("Film.en.srt"), "subtitles").unwrap();
    let mut pending = scanner::prepare_scoped_scan(
        &brain,
        vec![cfg],
        None,
        Default::default(),
        false,
        brain.local_generation(),
        &mut Duration::default(),
    )
    .await
    .unwrap();
    assert_eq!(pending.updates.len(), 1);
    let (first, concurrent) = tokio::join!(
        source.probe_for_watch(&brain),
        source.probe_for_watch(&brain)
    );
    let (first, _) = first.unwrap();
    assert_eq!(concurrent.unwrap().0, first);
    assert!(first.windows > 2, "movie hash and distant Cues");
    // Even a fresh timestamp must not let partial scan facts replace
    // the fuller row when the file upsert retains its playback hash.
    assert!(pending.updates[0].facts.is_none());
    let mut partial = cold;
    partial.probed_at = chrono::Utc::now();
    pending.updates[0].facts = Some(partial);
    scanner::commit_prepared_scan(&brain.db, &pending)
        .await
        .unwrap();
    let expected = crate::preflight::oshash::opensubtitles_hash(&bytes, &bytes, bytes.len() as u64);
    assert!(expected.is_some());
    let saved = facts().await;
    assert_eq!(saved.os_file_hash, expected);
    assert_eq!(saved.has_cues, CuesState::Present.as_db());
    let stored = brain.db.local_file(&file.file_id).await.unwrap().unwrap();
    assert_eq!(stored.os_hash, expected);
    // Even a source minted before the first play must consult the stored hash.
    let replay = source.probe_for_watch(&brain).await.unwrap().0;
    assert_eq!(replay.windows, 1);
    assert_eq!(replay.os_file_hash, expected);
    assert_eq!(replay.facts.cues, CuesState::Present);
    assert_eq!(facts().await, saved);

    bytes.push(1);
    fs::write(&path, bytes).unwrap();
    brain.scan_local_libraries().await.unwrap();
    assert!(!brain.db.store_local_probe(&file, &saved).await.unwrap());
    assert!(source.probe_for_watch(&brain).await.is_none());
    assert_eq!(
        brain
            .db
            .local_file(&file.file_id)
            .await
            .unwrap()
            .unwrap()
            .os_hash,
        None
    );
    assert_eq!(facts().await.os_file_hash, None);
}

#[tokio::test]
async fn watch_shares_cue_index_without_waiting_for_background_slot() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&dir);
    fs::create_dir(&cfg.path).unwrap();
    fs::write(cfg.path.join(".mounted"), "").unwrap();
    fs::write(
        cfg.path.join("Film.mkv"),
        crate::preflight::cues::indexed_fixture(),
    )
    .unwrap();
    let brain = state(&dir, cfg, false).await;
    let file = brain.db.local_inventory().await.unwrap().pop().unwrap();
    let source = brain
        .local_source(None, Some(&file.uid))
        .await
        .unwrap()
        .unwrap();
    let _slot = brain.local.playback_probe_slot.acquire().await.unwrap();
    let mut background = std::pin::pin!(source.background_probe(&brain));
    assert!(futures::poll!(&mut background).is_pending());
    let (one, two) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            source.probe_for_watch(&brain),
            source.probe_for_watch(&brain)
        )
    })
    .await
    .unwrap();
    assert!(Arc::ptr_eq(
        &one.unwrap().1.unwrap(),
        &two.unwrap().1.unwrap()
    ));
}

#[tokio::test]
async fn playback_during_a_scan_strengthens_move_and_remount_checks() {
    for operation in ["rename", "copy", "remount"] {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(&dir);
        let mut first = cfg.clone();
        first.id = "first".into();
        first.path = dir.path().join("first");
        for root in [&first.path, &cfg.path] {
            fs::create_dir(root).unwrap();
            fs::write(root.join(".mounted"), "").unwrap();
        }
        let old = cfg.path.join("Film.mkv");
        let new = cfg.path.join("Moved.mkv");
        let mut bytes = mkv::local_fixture(true);
        fs::write(&old, &bytes).unwrap();
        let brain = unscanned_libraries(&dir, vec![first.clone(), cfg.clone()], false).await;
        brain.scan_local_libraries().await.unwrap();
        let file = brain.db.local_inventory().await.unwrap().pop().unwrap();
        let source = brain
            .local_source(None, Some(&file.uid))
            .await
            .unwrap()
            .unwrap();
        // Pause on the first root after inventory capture, before the
        // second root is enumerated. No directory-order assumptions.
        fs::write(first.path.join("Other.mp4"), mp4::local_fixture()).unwrap();
        fs::write(first.path.join("poster.png"), super::nfo_tests::png(12)).unwrap();
        let relay = brain.watch.relays.subscribe();
        let mut scan = std::pin::pin!(brain.scan_local_libraries());
        tokio::select! {
            result = &mut scan => panic!("scan did not pause: {result:?}"),
            _ = brain.local.scan_paused.notified() => {}
        }
        let hash = source
            .probe_for_watch(&brain)
            .await
            .unwrap()
            .0
            .os_file_hash
            .unwrap();
        match operation {
            "rename" => fs::rename(&old, &new).unwrap(),
            "copy" => {
                fs::copy(&old, &new).unwrap();
                fs::remove_file(&old).unwrap();
            }
            _ => {
                fs::rename(&cfg.path, dir.path().join("original")).unwrap();
                fs::create_dir(&cfg.path).unwrap();
                fs::write(cfg.path.join(".mounted"), "").unwrap();
                *bytes.last_mut().unwrap() ^= 1;
                fs::write(&old, bytes).unwrap();
            }
        }
        drop(relay);
        scan.await.unwrap();
        let images = brain.load_art_index(&first.id).await;
        assert!(
            images[Path::new("poster.png")].1.is_some(),
            "retry must save new image hashes"
        );
        let live = brain.db.local_file(&file.file_id).await.unwrap();
        if operation == "remount" {
            assert!(
                live.is_none(),
                "new tail must disqualify a head-only remount"
            );
        } else {
            let live = live.unwrap();
            assert_eq!(live.rel_path, "Moved.mkv");
            assert_eq!(live.os_hash.as_ref(), Some(&hash));
        }
        let key = (file.uid.clone(), 0);
        let saved = brain
            .db
            .release_facts(std::slice::from_ref(&key))
            .await
            .unwrap();
        assert_eq!(saved[&key].os_file_hash.as_ref(), Some(&hash));
        assert_eq!(saved[&key].has_cues, CuesState::Present.as_db());
    }
}

#[tokio::test]
async fn copied_and_edited_mp4_files_need_their_own_extended_probe() {
    use crate::preflight::EVIDENCE_TRACKS_COMPLETE;
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&dir);
    fs::create_dir(&cfg.path).unwrap();
    fs::write(cfg.path.join(".mounted"), "").unwrap();
    let path = cfg.path.join("Film.mp4");
    let mut bytes = mp4::local_fixture();
    fs::write(&path, &bytes).unwrap();
    let brain = state(&dir, cfg.clone(), false).await;
    let original = brain.db.local_inventory().await.unwrap().pop().unwrap();
    let source = brain
        .local_source(None, Some(&original.uid))
        .await
        .unwrap()
        .unwrap();
    let hash = source
        .probe_for_watch(&brain)
        .await
        .unwrap()
        .0
        .os_file_hash
        .unwrap();
    fs::copy(&path, cfg.path.join("Copy.mp4")).unwrap();
    brain.scan_local_libraries().await.unwrap();
    let copy = brain
        .db
        .local_inventory()
        .await
        .unwrap()
        .into_iter()
        .find(|f| f.rel_path == "Copy.mp4")
        .unwrap();
    assert_eq!(copy.os_hash, None);
    let key = (copy.uid.clone(), 0);
    let facts = async || {
        brain
            .db
            .release_facts(std::slice::from_ref(&key))
            .await
            .unwrap()
            .remove(&key)
            .unwrap()
    };
    let mut partial = facts().await;
    assert_eq!(partial.os_file_hash, None);
    assert_eq!(partial.has_cues, CuesState::Absent.as_db());
    assert_eq!(partial.evidence & EVIDENCE_TRACKS_COMPLETE, 0);
    let source = brain
        .local_source(None, Some(&copy.uid))
        .await
        .unwrap()
        .unwrap();
    // Model an older inventory with a hash and just the opening window.
    partial.os_file_hash = Some(hash.clone());
    for direct in [true, false] {
        partial.probed_at = chrono::Utc::now();
        assert!(brain.db.store_local_probe(&copy, &partial).await.unwrap());
        if direct {
            source.background_probe(&brain).await;
        } else {
            source.probe_for_watch(&brain).await.unwrap();
        }
        let full = facts().await;
        assert_eq!(full.os_file_hash.as_ref(), Some(&hash));
        assert_ne!(full.evidence & EVIDENCE_TRACKS_COMPLETE, 0);
        assert_eq!(full.width, Some(1280));
    }
    // Simulate a late old-revision write whose timestamp sorts after the
    // scan. A revision reset must still clear that row's extended facts.
    let original_key = (original.uid.clone(), 0);
    let mut late = brain
        .db
        .release_facts(std::slice::from_ref(&original_key))
        .await
        .unwrap()
        .remove(&original_key)
        .unwrap();
    late.probed_at = chrono::Utc::now() + chrono::Duration::minutes(1);
    brain.db.upsert_release_facts(&late).await.unwrap();
    // Edit the middle, leaving both hash windows and the inode intact.
    bytes[128 * 1024] ^= 1;
    fs::write(&path, bytes).unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(std::time::SystemTime::now() + Duration::from_secs(5))
        .unwrap();
    brain.scan_local_libraries().await.unwrap();
    let changed = brain
        .db
        .local_file(&original.file_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(changed.os_hash, None);
    let key = (changed.uid, 0);
    let rows = brain
        .db
        .release_facts(std::slice::from_ref(&key))
        .await
        .unwrap();
    assert_eq!(rows[&key].evidence & EVIDENCE_TRACKS_COMPLETE, 0);
    assert_eq!(rows[&key].os_file_hash, None);

    // The same edit followed by a rename must also invalidate the probe.
    let copy_path = cfg.path.join("Copy.mp4");
    fs::write(&copy_path, fs::read(&path).unwrap()).unwrap();
    fs::File::options()
        .write(true)
        .open(&copy_path)
        .unwrap()
        .set_modified(std::time::SystemTime::now() + Duration::from_secs(10))
        .unwrap();
    fs::rename(copy_path, cfg.path.join("Renamed.mp4")).unwrap();
    brain.scan_local_libraries().await.unwrap();
    let renamed = brain.db.local_file(&copy.file_id).await.unwrap().unwrap();
    assert_eq!(renamed.rel_path, "Renamed.mp4");
    assert_eq!(renamed.os_hash, None);
    assert_eq!(facts().await.evidence & EVIDENCE_TRACKS_COMPLETE, 0);
}

#[tokio::test]
async fn empty_sentinel_remount_checks_the_head_then_requires_the_saved_movie_hash() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&dir);
    let mount = |bytes: &[u8]| {
        fs::create_dir(&cfg.path).unwrap();
        fs::write(cfg.path.join(".mounted"), "").unwrap();
        fs::write(cfg.path.join("Film.mkv"), bytes).unwrap();
    };
    let mut bytes = mkv::local_fixture(true);
    mount(&bytes);
    let brain = state(&dir, cfg.clone(), false).await;
    let file = brain.db.local_inventory().await.unwrap().pop().unwrap();
    let lookup = async || brain.db.local_file(&file.file_id).await.unwrap();
    fs::rename(&cfg.path, dir.path().join("original")).unwrap();
    let mut unrelated = bytes.clone();
    unrelated[4096] ^= 1;
    mount(&unrelated);
    brain.scan_local_libraries().await.unwrap();
    assert!(lookup().await.is_none());
    fs::write(cfg.path.join("Film.mkv"), &bytes).unwrap();
    brain.scan_local_libraries().await.unwrap();
    let recovered = lookup().await.unwrap();
    assert_eq!(recovered.uid, file.uid);
    assert_eq!(recovered.os_hash, None);
    let source = brain
        .local_source(None, Some(&file.uid))
        .await
        .unwrap()
        .unwrap();
    let hash = source
        .probe_for_watch(&brain)
        .await
        .unwrap()
        .0
        .os_file_hash
        .unwrap();

    fs::rename(&cfg.path, dir.path().join("verified")).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    mount(&bytes);
    brain.scan_local_libraries().await.unwrap();
    assert!(
        lookup().await.is_none(),
        "matching head cannot override a different tail"
    );
    *bytes.last_mut().unwrap() ^= 1;
    fs::write(cfg.path.join("Film.mkv"), &bytes).unwrap();
    brain.scan_local_libraries().await.unwrap();
    let recovered = lookup().await.unwrap();
    assert_eq!(recovered.uid, file.uid);
    assert_eq!(recovered.os_hash, Some(hash));

    // Move the same inode onto a replacement root after a middle edit.
    // Both hash windows still match, but the old playback facts are stale.
    let prior = dir.path().join("prior");
    fs::rename(&cfg.path, &prior).unwrap();
    fs::create_dir(&cfg.path).unwrap();
    fs::write(cfg.path.join(".mounted"), "").unwrap();
    let movie = cfg.path.join("Film.mkv");
    fs::rename(prior.join("Film.mkv"), &movie).unwrap();
    bytes[128 * 1024] ^= 1;
    fs::write(&movie, &bytes).unwrap();
    fs::File::options()
        .write(true)
        .open(&movie)
        .unwrap()
        .set_modified(std::time::SystemTime::now() + Duration::from_secs(5))
        .unwrap();
    brain.scan_local_libraries().await.unwrap();
    let edited = lookup().await.unwrap();
    assert_eq!(edited.revision.ino, recovered.revision.ino);
    assert_eq!(edited.os_hash, None);
    let key = (edited.uid, 0);
    let rows = brain
        .db
        .release_facts(std::slice::from_ref(&key))
        .await
        .unwrap();
    assert_eq!(rows[&key].os_file_hash, None);
    assert_eq!(rows[&key].has_cues, CuesState::Unknown.as_db());
}

#[tokio::test]
async fn failed_final_check_keeps_the_committed_mount_and_sentinel() {
    for remount in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let mut first = config(&dir);
        first.removable = false; // an empty root needs no probe
        let mut second = config(&dir);
        second.id = "second".into();
        second.path = dir.path().join("second");
        for root in [&first.path, &second.path] {
            fs::create_dir(root).unwrap();
            fs::write(root.join(".mounted"), "").unwrap();
        }
        let brain = unscanned_libraries(&dir, vec![first.clone(), second.clone()], false).await;
        brain.scan_local_libraries().await.unwrap();
        let saved = async || {
            brain
                .db
                .local_libraries()
                .await
                .unwrap()
                .into_iter()
                .find(|l| l.library_id == first.id)
                .unwrap()
        };
        let before = saved().await;
        assert_eq!(before.status, "online");
        if remount {
            fs::rename(&first.path, dir.path().join("prior")).unwrap();
            fs::create_dir(&first.path).unwrap();
            fs::write(first.path.join(".mounted"), "").unwrap();
        } else {
            fs::write(first.path.join(".mounted"), "new label").unwrap();
        }
        // Pause in the second root after the first has passed its walk.
        fs::write(second.path.join("Other.mp4"), mp4::local_fixture()).unwrap();
        let relay = brain.watch.relays.subscribe();
        let mut scan = std::pin::pin!(brain.scan_local_libraries());
        tokio::select! {
            result = &mut scan => panic!("scan did not pause: {result:?}"),
            _ = brain.local.scan_paused.notified() => {}
        }
        fs::rename(&first.path, dir.path().join("gone")).unwrap();
        drop(relay);
        scan.await.unwrap();
        let after = saved().await;
        assert_eq!(after.status, "offline");
        assert_eq!(after.root, before.root);
        assert_eq!(after.sentinel_stamp, before.sentinel_stamp);
        assert!(brain.db.local_inventory().await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn library_edit_supersedes_a_paused_rescan_without_an_http_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(&dir);
    fs::create_dir(&cfg.path).unwrap();
    fs::write(cfg.path.join(".mounted"), "").unwrap();
    fs::write(cfg.path.join("Film.mp4"), mp4::local_fixture()).unwrap();
    let brain = unscanned_state(&dir, cfg.clone(), false).await;
    let (base, server) = serve(brain.clone()).await;
    let _relay = brain.watch.relays.subscribe();
    let mut request = std::pin::pin!(
        reqwest::Client::new()
            .post(format!("{base}/api/v1/local/rescan"))
            .send()
    );
    tokio::select! {
        result = &mut request => panic!("request did not pause: {result:?}"),
        _ = brain.local.scan_paused.notified() => {}
    }
    let view = || brain.local_library_scan_view("test", None, None);
    let job = view().job_id.unwrap();
    cfg.name = "Updated".into();
    brain
        .commit_live_library_transition(vec![cfg], None)
        .await
        .unwrap();
    let response = tokio::time::timeout(Duration::from_secs(5), request)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(view().last_job_id, Some(job));
    assert_eq!(view().last_result.as_deref(), Some("superseded"));
    assert!(brain.db.local_inventory().await.unwrap().is_empty());
    server.abort();
}

#[tokio::test]
async fn paused_player_cannot_block_probes_past_the_scan_budget() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&dir);
    fs::create_dir(&cfg.path).unwrap();
    fs::write(cfg.path.join(".mounted"), "").unwrap();
    let brain = unscanned_state(&dir, cfg.clone(), false).await;
    for name in ["First.mp4", "Second.mp4"] {
        fs::write(cfg.path.join(name), mp4::local_fixture()).unwrap();
    }
    let _relay = brain.watch.relays.subscribe();
    let mut budget = Duration::from_millis(10);
    let prepared = tokio::time::timeout(
        Duration::from_secs(5),
        scanner::prepare_scoped_scan(
            &brain,
            vec![cfg],
            None,
            Default::default(),
            false,
            brain.local_generation(),
            &mut budget,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(budget, Duration::ZERO);
    assert_eq!(prepared.updates.len(), 2);
}

#[tokio::test]
async fn nested_scan_cancellation_wins_over_the_last_relay_closing() {
    for shutdown in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(&dir);
        let folder = cfg.path.join("Nested");
        fs::create_dir_all(&folder).unwrap();
        fs::write(cfg.path.join(".mounted"), "").unwrap();
        fs::write(folder.join("Film.mp4"), mp4::local_fixture()).unwrap();
        let brain = state(&dir, cfg, false).await;
        let before = brain.db.local_libraries().await.unwrap();
        let relay = brain.watch.relays.subscribe();
        // No new video bytes needed. An idle player cannot block this walk.
        tokio::time::timeout(Duration::from_secs(5), brain.scan_local_libraries())
            .await
            .unwrap()
            .unwrap();
        fs::write(folder.join("New.mp4"), mp4::local_fixture()).unwrap();
        let mut scan = std::pin::pin!(brain.scan_local_libraries());
        tokio::select! {
            result = &mut scan => panic!("scan did not pause: {result:?}"),
            _ = brain.local.scan_paused.notified() => {}
        }
        if shutdown {
            brain.watch.cancel_relays();
        } else {
            brain.local.scan_invalidated.send_replace(());
        }
        drop(relay);
        let error = tokio::time::timeout(Duration::from_secs(5), scan)
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::Interrupted
        );
        assert_eq!(brain.db.local_inventory().await.unwrap().len(), 1);
        assert_eq!(
            brain.db.local_libraries().await.unwrap()[0].status,
            before[0].status
        );
        assert!(brain.local_root_issue("test").is_none());
    }
}

#[tokio::test]
async fn scan_waits_for_the_last_playback_body_and_resumes() {
    use crate::watch::proxy::ByteRange;
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&dir);
    fs::create_dir(&cfg.path).unwrap();
    fs::write(cfg.path.join(".mounted"), "").unwrap();
    fs::write(cfg.path.join("First.mp4"), mp4::local_fixture()).unwrap();
    let brain = state(&dir, cfg.clone(), false).await;
    let file = brain.db.local_inventory().await.unwrap().pop().unwrap();
    let source = brain
        .local_source(None, Some(&file.uid))
        .await
        .unwrap()
        .unwrap();
    let first = stream::relay(source.clone(), ByteRange::Full, false, None, |_| {}).await;
    let second = stream::relay(source, ByteRange::Full, false, None, |_| {}).await;
    assert_eq!(brain.watch.relays.receiver_count(), 2);
    fs::write(cfg.path.join("Second.mkv"), mkv::local_fixture(true)).unwrap();
    let mut scan = std::pin::pin!(brain.scan_local_libraries());
    tokio::select! {
        result = &mut scan => panic!("scan finished during playback: {result:?}"),
        paused = tokio::time::timeout(Duration::from_secs(5), brain.local.scan_paused.notified()) => paused.unwrap(),
    }
    drop(first);
    assert_eq!(brain.watch.relays.receiver_count(), 1);
    assert!(futures::poll!(&mut scan).is_pending());
    drop(second);
    tokio::time::timeout(Duration::from_secs(5), scan)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(brain.db.local_inventory().await.unwrap().len(), 2);
}

#[tokio::test]
async fn scan_keeps_units_rename_identity_and_inventory_during_empty_or_replaced_mount() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&dir);
    let season = cfg.path.join("A Show (2024) {tmdb-123}").join("Season 02");
    fs::create_dir_all(&season).unwrap();
    fs::write(cfg.path.join(".mounted"), "").unwrap();
    let file = season.join("A_Show_S02E01E02.mkv");
    fs::write(&file, mkv::local_fixture(true)).unwrap();
    let keep = cfg.path.join("Other.mp4");
    fs::write(&keep, mp4::local_fixture()).unwrap();
    fs::write(
        season.join("A_Show_S02E01E02.en.forced.srt"),
        "example subtitle",
    )
    .unwrap();
    for name in [
        "Extras",
        "Trailers",
        "Deleted Scenes",
        "Featurettes",
        "Behind_The_Scenes",
        "Interviews",
        "Shorts",
        "Other",
    ] {
        let extras = cfg.path.join(name);
        fs::create_dir(&extras).unwrap();
        fs::copy(&file, extras.join("Trailer.mkv")).unwrap();
    }
    for name in [
        "A Show-trailer.mkv",
        "A Show.TRAILER.1080p.mkv",
        "A Show.iso",
    ] {
        fs::copy(&file, season.join(name)).unwrap();
    }
    fs::copy(&file, season.join("A Show sample.mkv")).unwrap();

    let brain = state(&dir, cfg.clone(), false).await;
    let lookup = |episode| LocalLookup {
        media_kind: "series",
        tmdb_id: Some(123),
        season: Some(2),
        episode: Some(episode),
        ..Default::default()
    };
    let first = brain
        .db
        .local_lookup(lookup(1))
        .await
        .unwrap()
        .pop()
        .unwrap();
    let second = brain
        .db
        .local_lookup(lookup(2))
        .await
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(first.file_id, second.file_id);
    assert_eq!(
        brain.db.local_sidecars(&first.file_id).await.unwrap()[0]
            .lang
            .as_deref(),
        Some("en")
    );
    let facts = brain
        .db
        .release_facts(&[(first.uid.clone(), 0)])
        .await
        .unwrap();
    assert_eq!(
        facts[&(first.uid.clone(), 0)].has_cues,
        CuesState::Unknown.as_db()
    );
    assert_eq!(brain.db.local_inventory().await.unwrap().len(), 2);

    let progress = velvet_proto::WatchProgress {
        media_id: "series:123".into(),
        kind: MediaKind::Series,
        title: "A Show".into(),
        season: Some(2),
        episode: Some(1),
        position_secs: 30.0,
        duration_secs: Some(90.0),
        percent: 33.0,
        watched: false,
        last_played: chrono::Utc::now(),
    };
    brain.db.upsert_watch_progress(&progress).await.unwrap();
    let renamed = season.join("A_Show_S02E01E02.1080p.mkv");
    fs::rename(&file, &renamed).unwrap();
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(
        brain.db.local_lookup(lookup(1)).await.unwrap()[0].uid,
        first.uid
    );

    // A copy-and-unlink changes inode. The surviving byte hash keeps the UID.
    let moved = season.join("A_Show_S02E01E02.720p.mkv");
    fs::copy(&renamed, &moved).unwrap();
    fs::remove_file(&renamed).unwrap();
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(
        brain.db.local_lookup(lookup(2)).await.unwrap()[0].uid,
        first.uid
    );
    fs::remove_file(&keep).unwrap();
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(
        brain
            .db
            .local_inventory()
            .await
            .unwrap()
            .iter()
            .filter(|f| f.missing_since.is_some())
            .count(),
        1
    );

    // Empty enumeration with the same root and sentinel preserves the last file.
    let outside = dir.path().join("offline.mkv");
    fs::rename(&moved, &outside).unwrap();
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(
        brain.db.local_libraries().await.unwrap()[0].status,
        "offline"
    );
    assert!(
        brain
            .db
            .local_inventory()
            .await
            .unwrap()
            .iter()
            .find(|f| f.uid == first.uid)
            .unwrap()
            .missing_since
            .is_none()
    );

    fs::rename(&outside, &moved).unwrap();
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(
        brain.db.local_lookup(lookup(2)).await.unwrap()[0].uid,
        first.uid
    );

    // An empty marker on an unrelated volume cannot confirm its identity.
    fs::rename(&cfg.path, dir.path().join("saved-volume")).unwrap();
    fs::create_dir(&cfg.path).unwrap();
    fs::write(cfg.path.join(".mounted"), "").unwrap();
    fs::write(cfg.path.join("Unrelated.mp4"), mp4::local_fixture()).unwrap();
    brain.request_local_rescan().await.unwrap();
    assert_eq!(
        brain.db.local_libraries().await.unwrap()[0].status,
        "offline"
    );
    let saved = brain.db.local_inventory().await.unwrap();
    assert_eq!(
        brain.db.title_watch_progress("series:123")[0].position_secs,
        30.0
    );
    assert_eq!(saved.len(), 2);
    assert!(
        saved
            .iter()
            .find(|f| f.uid == first.uid)
            .unwrap()
            .missing_since
            .is_none()
    );
}

#[tokio::test]
async fn remount_adopts_changed_device_and_preserves_duplicate_files_matches_and_history() {
    use velvet_db::local::LocalFileUpdate;

    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&dir);
    fs::create_dir(&cfg.path).unwrap();
    fs::write(cfg.path.join(".mounted"), "unique-volume-id").unwrap();
    for name in ["Feature {tmdb-321}.mp4", "Other Feature {tmdb-322}.mp4"] {
        fs::write(cfg.path.join(name), mp4::local_fixture()).unwrap();
    }
    let brain = state(&dir, cfg.clone(), false).await;
    let mut library = brain.db.local_libraries().await.unwrap().pop().unwrap();
    let root = library.root.unwrap();
    let inventory = brain.db.local_inventory().await.unwrap();
    let old_dev = root.0.wrapping_add(1);
    let progress = velvet_proto::WatchProgress {
        media_id: format!("local:{}", inventory[0].file_id),
        kind: MediaKind::Movie,
        title: inventory[0].title.clone(),
        season: None,
        episode: None,
        position_secs: 900.0,
        duration_secs: Some(5400.0),
        percent: 16.0,
        watched: false,
        last_played: chrono::Utc::now(),
    };
    brain.db.upsert_watch_progress(&progress).await.unwrap();
    library.root = Some((old_dev, root.1));
    let stale: Vec<_> = inventory
        .iter()
        .cloned()
        .map(|mut file| {
            file.revision.dev = old_dev;
            LocalFileUpdate {
                file,
                units: vec![],
                sidecars: vec![],
                facts: None,
            }
        })
        .collect();
    brain
        .db
        .apply_local_scan(&[library], &stale, &[])
        .await
        .unwrap();

    fs::write(cfg.path.join(".mounted"), "wrong-volume-id").unwrap();
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(
        brain.db.local_libraries().await.unwrap()[0].status,
        "offline"
    );
    fs::remove_file(cfg.path.join(".mounted")).unwrap();
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(
        brain.db.local_libraries().await.unwrap()[0].status,
        "offline"
    );

    fs::write(cfg.path.join(".mounted"), "unique-volume-id").unwrap();
    brain.scan_local_libraries().await.unwrap();
    let recovered = brain.db.local_libraries().await.unwrap().pop().unwrap();
    assert_eq!(recovered.status, "online");
    assert_eq!(recovered.root, Some(root));
    assert_eq!(brain.db.local_inventory().await.unwrap().len(), 2);
    for original in inventory {
        let restored = brain
            .db
            .local_file(&original.file_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(restored.revision, original.revision);
        assert_eq!(restored.uid, original.uid);
        assert_eq!(restored.tmdb_id, original.tmdb_id);
        assert_eq!(restored.match_state, original.match_state);
    }
    assert_eq!(
        brain.db.title_watch_progress(&progress.media_id)[0].position_secs,
        900.0
    );
}

#[tokio::test]
async fn startup_scans_in_background_and_rescan_requests_share_a_pending_batch() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&dir);
    fs::create_dir(&cfg.path).unwrap();
    fs::write(cfg.path.join(".mounted"), "").unwrap();
    fs::write(cfg.path.join("First.mp4"), mp4::local_fixture()).unwrap();
    let brain = unscanned_state(&dir, cfg, false).await;
    assert!(brain.db.local_inventory().await.unwrap().is_empty());
    brain.spawn_local_scanner();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while brain.db.local_inventory().await.unwrap().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let cache = brain.local.scan.lock().await;

    let mut first = std::pin::pin!(brain.request_local_rescan());
    let mut second = std::pin::pin!(brain.request_local_rescan());
    assert!(futures::poll!(&mut first).is_pending());
    let batch = brain
        .local
        .scheduler
        .lock()
        .unwrap()
        .active
        .as_ref()
        .unwrap()
        .receipt
        .clone();
    assert!(futures::poll!(&mut second).is_pending());
    {
        let sched = brain.local.scheduler.lock().unwrap();
        assert!(sched.pending.is_none());
        assert!(batch.same_channel(&sched.active.as_ref().unwrap().receipt));
    }
    drop(cache);

    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::try_join!(first, second).unwrap();
    })
    .await
    .unwrap();
    assert_eq!(brain.db.local_inventory().await.unwrap().len(), 1);
}

pub(super) async fn serve(brain: Arc<BrainState>) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { crate::http::serve(listener, brain).await.unwrap() });
    (base, server)
}

fn private_headers(response: &reqwest::Response) {
    assert_eq!(
        response.headers()[header::CACHE_CONTROL],
        "private, no-store"
    );
    assert_eq!(response.headers()["referrer-policy"], "no-referrer");
    assert_eq!(response.headers()["x-content-type-options"], "nosniff");
    assert!(
        !response
            .headers()
            .contains_key("access-control-allow-origin")
    );
    assert!(!response.headers().contains_key(header::CONTENT_ENCODING));
}

#[tokio::test]
async fn mkv_resume_play_returns_a_validated_absolute_cluster_only_on_opt_in() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&dir);
    fs::create_dir(&cfg.path).unwrap();
    fs::write(cfg.path.join(".mounted"), "").unwrap();
    let (bytes, offset) = mkv::cues::resume_fixture();
    fs::write(cfg.path.join("Movie.mkv"), &bytes).unwrap();
    let mut broken = bytes;
    broken[offset] = 0;
    fs::write(cfg.path.join("Broken.mkv"), broken).unwrap();
    fs::write(cfg.path.join("Missing.mkv"), mkv::local_fixture(false)).unwrap();
    fs::write(cfg.path.join("Other.mp4"), mp4::local_fixture()).unwrap();
    let brain = state(&dir, cfg, false).await;
    let files = brain.db.local_inventory().await.unwrap();
    let (base, server) = serve(brain).await;
    let client = reqwest::Client::new();
    let play = |name: &str, mut body: Value| {
        let file = files.iter().find(|f| f.rel_path == name).unwrap();
        body["info_hash"] = json!(file.uid);
        client
            .post(format!("{base}/api/v1/streams/play"))
            .json(&body)
            .send()
    };
    for ms in [64_000, 65_500, i64::MAX] {
        let reply: Value = play("Movie.mkv", json!({"start_position_ms":ms}))
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            reply["mkv_resume"],
            json!({"time_ms":64_000, "cluster_offset":offset})
        );
    }
    for (name, body) in [
        ("Movie.mkv", json!({"start_secs":65})),
        ("Movie.mkv", json!({"start_position_ms":0})),
        (
            "Movie.mkv",
            json!({"start_position_ms":65000, "resume_byte_offset":99}),
        ),
        ("Broken.mkv", json!({"start_position_ms":65000})),
        ("Missing.mkv", json!({"start_position_ms":65000})),
        ("Other.mp4", json!({"start_position_ms":65000})),
    ] {
        let reply: Value = play(name, body)
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(reply.get("mkv_resume").is_none(), "{name}");
    }
    server.abort();
}

#[tokio::test]
async fn local_only_resolve_play_watch_and_sidecars_share_pinned_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&dir);
    fs::create_dir(&cfg.path).unwrap();
    fs::write(cfg.path.join(".mounted"), "").unwrap();
    let video = cfg.path.join("Feature (2025) {tmdb-321}.mp4");
    let full = cfg.path.join("Feature (2025) {tmdb-321}.en.default.srt");
    let forced = cfg.path.join("Feature (2025) {tmdb-321}.en.forced.srt");
    let unknown = cfg.path.join("Mystery.mp4");
    fs::write(&video, mp4::local_fixture()).unwrap();
    fs::write(&unknown, mp4::local_fixture()).unwrap();
    fs::write(full, "1\n00:00:00,000 --> 00:00:01,000\nHello\n\n").unwrap();
    fs::write(forced, "1\n00:00:03,000 --> 00:00:04,000\nForced line\n\n").unwrap();
    let brain = state(&dir, cfg.clone(), false).await;
    assert!(!brain.needs_setup() && !brain.setup_status().needs_setup);
    assert!(!brain.has_debrid_key() && brain.plugins.builtin_scraper_count() == 0);
    let work: velvet_proto::works::WorkRecord = serde_json::from_value(json!({
        "entity_kind": "movie", "domain": "movie", "canonical_title": "Feature", "year": 2025,
    }))
    .unwrap();
    let work_id = brain.db.create_work(&work).await.unwrap();
    brain
        .db
        .upsert_alias(&velvet_proto::works::EntityAlias::new(
            "tmdb", "movie", "321", work_id,
        ))
        .await
        .unwrap();
    let mystery: velvet_proto::works::WorkRecord = serde_json::from_value(json!({
        "entity_kind": "movie", "domain": "movie", "canonical_title": "Mystery",
    }))
    .unwrap();
    let mystery_work_id = brain.db.create_work(&mystery).await.unwrap();
    let (base, server) = serve(brain.clone()).await;
    let client = reqwest::Client::new();
    let resolve: StreamResolveResponse = client.post(format!("{base}/api/v1/streams/resolve"))
        .json(&json!({"media_id": "movie:321", "kind": "movie", "title": "Feature", "ids": {"tmdb":321}}))
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    let candidate = resolve.auto_play.expect("local print can auto-play");
    assert_eq!(candidate.provider, "local");
    assert_eq!(candidate.file_idx, Some(0));
    let uid = candidate.info_hash.as_deref().unwrap();
    let id = file_id(&candidate.id).unwrap();
    let listings: Value = client
        .get(format!("{base}/api/v1/local/unmatched"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listings["items"].as_array().unwrap().len(), 1);
    assert_eq!(listings["items"][0]["title"], "Mystery");

    client
        .post(format!("{base}/api/v1/local/rescan"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(
        brain
            .db
            .local_lookup(LocalLookup {
                media_kind: "movie",
                work_id: Some(mystery_work_id),
                ..Default::default()
            })
            .await
            .unwrap()[0]
            .title,
        "Mystery"
    );

    let pin: velvet_proto::pins::PinUpsertResponse = client
        .post(format!("{base}/api/v1/pins/{work_id}/upsert"))
        .json(
            &json!({"info_hash": uid, "provider_id": "local", "files": [{
                "file_idx": 0, "file_path": "Feature.mp4", "byte_length": candidate.size_bytes,
                "span": {"unit_kind":"film", "unit_start": 1, "unit_end": 1}
            }]}),
        )
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let pinned: Value = client.post(format!("{base}/api/v1/pins/{work_id}/resolve"))
        .json(&json!({"intent":"start", "expected": pin.inventory.pin.revision,
            "pin_playback_id": uuid::Uuid::new_v4().to_string(), "target": {"unit_kind": "film", "unit": 1}
        })).send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert_eq!(pinned["primary"]["provider_id"], "local");
    assert_eq!(
        client
            .get(pinned["primary"]["direct_url"].as_str().unwrap())
            .header(header::RANGE, "bytes=4-7")
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        b"ftyp"
    );

    // Direct range playback completes the distant MP4 metadata without
    // waiting for Watch Here or a subtitle request.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let stored = brain.db.local_file(id).await.unwrap().unwrap();
            if let Some(hash) = stored.os_hash {
                let key = (uid.to_owned(), 0);
                let facts = brain
                    .db
                    .release_facts(std::slice::from_ref(&key))
                    .await
                    .unwrap();
                assert_eq!(facts[&key].os_file_hash.as_ref(), Some(&hash));
                assert_eq!(
                    facts[&key].vcodec.as_deref(),
                    Some(VideoCodec::Avc.as_str())
                );
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    let play: Value = client
        .post(format!("{base}/api/v1/streams/play"))
        .json(&json!({"media_id": "movie:321", "info_hash":uid}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let url = play["direct_url"].as_str().unwrap();
    assert!(url.starts_with(&format!("{base}/api/v1/local/media/{id}?t=")));
    let plain = format!("{base}/api/v1/local/media/{id}");
    for url in [&plain, &format!("{plain}?t=bad")] {
        let response = client.get(url).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        private_headers(&response);
    }
    let response = client
        .get(url)
        .header(header::RANGE, "bytes=4-7")
        .header(header::ORIGIN, "http://127.0.0.1:1234")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    private_headers(&response);
    assert_eq!(response.headers()[header::ACCEPT_RANGES], "bytes");
    assert_eq!(response.bytes().await.unwrap().as_ref(), b"ftyp");
    let response = client
        .head(url)
        .header(header::RANGE, "bytes=-4")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers()[header::CONTENT_LENGTH], "4");
    assert!(response.bytes().await.unwrap().is_empty());
    let response = client
        .get(url)
        .header(header::RANGE, "bytes=0-1,4-7")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    private_headers(&response);
    let bad_host = client
        .get(url)
        .header(header::HOST, "untrusted.example")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_host.status(), StatusCode::FORBIDDEN);
    private_headers(&bad_host);

    let response: Value = client
        .post(format!("{base}/api/v1/subtitles/search"))
        .json(&json!({"kind":"movie","info_hash":uid,"languages":["en"]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let full = response["subtitles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["forced"] == false)
        .unwrap();
    let sub_url = full["url"].as_str().unwrap();
    let forced_sub = response["subtitles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["forced"] == true)
        .unwrap()["url"]
        .as_str()
        .unwrap()
        .to_owned();
    let response = client
        .get(format!("{base}{sub_url}&companion=auto"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    private_headers(&response);
    let text = response.text().await.unwrap();
    assert!(text.contains("Hello") && text.contains("Forced line"));
    let video_token = url.split("?t=").nth(1).unwrap();
    let sub_path = sub_url.split("?t=").next().unwrap();
    assert_eq!(
        client
            .get(format!("{base}{sub_path}?t={video_token}"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );

    let request = WatchStartRequest {
        media: PlanMedia {
            media_id: "movie:321".into(),
            kind: Some(MediaKind::Movie),
            ..Default::default()
        },
        screen: ScreenCaps {
            audio_decode: vec!["aac".into()],
            containers: vec!["mp4".into()],
            max_height: Some(1080),
            ..Default::default()
        },
        ..Default::default()
    };
    let response = client
        .post(format!("{base}/api/v1/watch"))
        .json(&request)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let body = response.text().await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    let session: WatchSession = serde_json::from_str(&body).unwrap();
    assert_eq!(session.lane, velvet_proto::watch::WatchLane::Direct);
    let watch_url = format!("{base}{}", session.url.unwrap());
    let response = client
        .get(&watch_url)
        .header(header::RANGE, "bytes=4-7")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.bytes().await.unwrap().as_ref(), b"ftyp");

    let playback_url = pinned["primary"]["direct_url"].as_str().unwrap();
    let alternate_token = playback_url.split_once("?t=").unwrap().1;
    assert_ne!(video_token, alternate_token);
    brain
        .local
        .tickets
        .advance_clock(std::time::Duration::from_secs(5 * 3600 + 59 * 60));
    let late_seek = client
        .get(url)
        .header(header::RANGE, "bytes=4-7")
        .send()
        .await
        .unwrap();
    assert_eq!(late_seek.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(late_seek.bytes().await.unwrap().as_ref(), b"ftyp");
    let subtitles_url = format!("{base}{sub_url}");
    assert_eq!(
        client.get(&subtitles_url).send().await.unwrap().status(),
        StatusCode::OK
    );

    let revoke = |token| {
        client
            .post(format!("{base}/api/v1/local/revoke"))
            .json(&json!({"file_id": id, "ticket": token}))
    };
    assert_eq!(
        revoke(alternate_token).send().await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        client.head(playback_url).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        client.head(url).send().await.unwrap().status(),
        StatusCode::OK
    );

    let (_, sub_token) = sub_url.split_once("?t=").unwrap();
    assert_eq!(
        revoke(sub_token).send().await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        client.get(subtitles_url).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );

    // Mutating the same inode changes its pinned revision without any rescan.
    fs::OpenOptions::new()
        .write(true)
        .open(&video)
        .unwrap()
        .set_len(2 << 20)
        .unwrap();
    for stale in [url, &watch_url, &format!("{base}{forced_sub}")] {
        let response = client
            .get(stale)
            .header(header::RANGE, "bytes=4-7")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        private_headers(&response);
    }
    brain
        .local
        .tickets
        .advance_clock(std::time::Duration::from_secs(60));
    assert_eq!(
        client.head(url).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    server.abort();
}

async fn relay_fixture() -> (TempDir, Arc<stream::LocalSource>, Vec<u8>) {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&dir);
    fs::create_dir(&cfg.path).unwrap();
    fs::write(cfg.path.join(".mounted"), "").unwrap();
    let mut video = mp4::local_fixture();
    // Distinguish repeated, skipped and prematurely recycled frames.
    for marker in 1..=5 {
        video.extend(std::iter::repeat_n(marker, 1024 * 1024));
    }
    fs::write(cfg.path.join("Feature.mp4"), &video).unwrap();
    let brain = state(&dir, cfg, false).await;
    let file = brain.db.local_inventory().await.unwrap().pop().unwrap();
    let source = brain
        .local_source(Some(&file.file_id), None)
        .await
        .unwrap()
        .unwrap();
    (dir, source, video)
}

#[tokio::test]
async fn local_relay_keeps_retained_frames_intact_and_counts_the_short_tail() {
    use crate::watch::proxy::ByteRange;
    use futures::TryStreamExt;
    use std::sync::atomic::AtomicU64;

    let (_dir, source, video) = relay_fixture().await;
    let sent = Arc::new(AtomicU64::new(0));
    let counter = sent.clone();
    let reply = stream::relay(
        source,
        ByteRange::Span(17, 5_000_023),
        false,
        None,
        move |n| {
            counter.fetch_add(n, Ordering::Relaxed);
        },
    )
    .await;
    assert_eq!(reply.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(reply.headers()[header::CONTENT_LENGTH], "5000007");
    assert_eq!(sent.load(Ordering::Relaxed), 0);
    // Keep the first frame alive, release the second, then collect the
    // rest without releasing anything. Never wait for a retained slice.
    let mut body = reply.into_body().into_data_stream();
    let first = body.try_next().await.unwrap().unwrap();
    let second = body.try_next().await.unwrap().unwrap();
    let recycled = second.as_ptr();
    let mut offset = 17 + first.len();
    assert_eq!(&second[..], &video[offset..offset + second.len()]);
    offset += second.len();
    drop(second);
    let rest: Vec<_> = tokio::time::timeout(Duration::from_secs(5), body.try_collect())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rest[0].as_ptr(), recycled);
    assert_eq!(&first[..], &video[17..17 + first.len()]);
    assert_eq!(rest.concat(), &video[offset..=5_000_023]);
    assert_eq!(sent.load(Ordering::Relaxed), 5_000_007);
}

#[tokio::test]
async fn local_relay_rechecks_revision_and_stop_signals_after_backpressure() {
    use crate::watch::proxy::{ByteRange, RelayCtx};
    use futures::StreamExt;
    use std::sync::atomic::AtomicU64;

    let (_dir, source, _) = relay_fixture().await;
    let client = reqwest::Client::new();
    let (shutdown, shutdown_rx) = watch::channel(false);
    let (cancel, cancel_rx) = watch::channel(false);
    let (_active, active_rx) = watch::channel(false);
    let context = |session_cancel| RelayCtx {
        client: &client,
        allow_private: false,
        shutdown: shutdown_rx.clone(),
        session_cancel,
        lease_hold: None,
        source_stop: None,
        supervised_reader: false,
    };
    // Hold four responses at precisely the same boundary, then resume each
    // after a different stop event. No read may have run ahead of demand.
    let sent = Arc::new(AtomicU64::new(0));
    let mut bodies = Vec::new();
    let mut total = 0;
    for ctx in [
        Some(context(cancel_rx)),
        Some(context(active_rx)),
        None,
        None,
    ] {
        let counter = sent.clone();
        let mut body = stream::relay(source.clone(), ByteRange::Full, false, ctx, move |n| {
            counter.fetch_add(n, Ordering::Relaxed);
        })
        .await
        .into_body()
        .into_data_stream();
        total += body.next().await.unwrap().unwrap().len() as u64;
        bodies.push(body);
    }
    cancel.send(true).unwrap();
    assert!(bodies[0].next().await.is_none());
    shutdown.send(true).unwrap();
    assert!(bodies[1].next().await.is_none());

    let path = source.cfg.path.join(&source.file.rel_path);
    fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_len(1)
        .unwrap();
    let error = bodies[2].next().await.unwrap().unwrap_err();
    assert_eq!(
        anyhow::Error::new(error)
            .root_cause()
            .downcast_ref::<std::io::Error>()
            .unwrap()
            .kind(),
        std::io::ErrorKind::InvalidData
    );
    assert!(bodies[2].next().await.is_none());
    source.lease.revoke();
    assert!(bodies[3].next().await.is_none());
    assert_eq!(sent.load(Ordering::Relaxed), total);
}

#[tokio::test]
async fn local_controls_are_authenticated_while_byte_routes_require_the_capability() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&dir);
    fs::create_dir(&cfg.path).unwrap();
    fs::write(cfg.path.join(".mounted"), "").unwrap();
    fs::write(cfg.path.join("Local.mp4"), mp4::local_fixture()).unwrap();
    let brain = state(&dir, cfg, true).await;
    let file = brain.db.local_inventory().await.unwrap().pop().unwrap();
    let source = brain
        .local_source(Some(&file.file_id), None)
        .await
        .unwrap()
        .unwrap();
    let path = source.media_path(&brain.local.tickets);
    let (base, server) = serve(brain).await;
    let client = reqwest::Client::new();
    for (method, path) in [
        (reqwest::Method::GET, "/api/v1/local/libraries"),
        (reqwest::Method::POST, "/api/v1/local/rescan"),
        (reqwest::Method::POST, "/api/v1/local/revoke"),
        (reqwest::Method::GET, "/api/v1/local/unmatched"),
    ] {
        assert_eq!(
            client
                .request(method, format!("{base}{path}"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    let response = client.head(format!("{base}{path}")).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    private_headers(&response);
    server.abort();
}

#[tokio::test]
async fn a_scan_ends_with_its_job_its_lease_or_its_revision() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&dir);
    fs::create_dir(&cfg.path).unwrap();
    fs::write(cfg.path.join(".mounted"), "").unwrap();
    let video = cfg.path.join("Local.mp4");
    fs::write(&video, mp4::local_fixture()).unwrap();
    let brain = state(&dir, cfg, false).await;
    let file = brain.db.local_inventory().await.unwrap().pop().unwrap();
    let source = async || {
        let found = brain.local_source(Some(&file.file_id), None).await;
        found.unwrap().unwrap()
    };
    // Every step after the first read happens in the middle of a scan.
    let scan = async |source: Arc<super::stream::LocalSource>, then: Box<dyn FnOnce() + Send>| {
        let (_job, cancelled) = tokio::sync::watch::channel(false);
        let read = source.scan(cancelled, move |read| {
            let first = read(4, 4).ok()?;
            then();
            Some((first, read(4, 4).ok()))
        });
        read.await
    };
    let ftyp = || b"ftyp".to_vec();
    let whole = scan(source().await, Box::new(|| {})).await;
    assert_eq!(whole, Some((ftyp(), Some(ftyp()))));

    let (job, cancelled) = tokio::sync::watch::channel(false);
    let held = source().await;
    let read = held.scan(cancelled, move |read| {
        job.send_replace(true);
        read(4, 4).ok()
    });
    assert_eq!(read.await, None);

    let was = fs::metadata(&video).unwrap().modified().unwrap();
    let touch = {
        let video = video.clone();
        move |to| {
            let file = fs::File::options().write(true).open(&video).unwrap();
            file.set_modified(to).unwrap();
        }
    };
    let (edit, later) = (touch.clone(), was + std::time::Duration::from_secs(1));
    let after = scan(held.clone(), Box::new(move || edit(later))).await;
    assert_eq!(after, Some((ftyp(), None)));
    touch(was);

    let lease = held.lease.clone();
    let after = scan(held.clone(), Box::new(move || lease.revoke())).await;
    assert_eq!(after, Some((ftyp(), None)));
    assert_eq!(scan(held, Box::new(|| {})).await, None);
}

#[tokio::test]
async fn empty_library_adopts_new_root_when_media_mounts() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(&dir);
    cfg.removable = false;
    cfg.sentinel = None;
    fs::create_dir(&cfg.path).unwrap();

    // First scan sees the empty mountpoint before the share/disk is mounted.
    let brain = state(&dir, cfg.clone(), false).await;
    assert_eq!(
        brain.db.local_libraries().await.unwrap()[0].status,
        "online"
    );
    assert!(brain.db.local_inventory().await.unwrap().is_empty());

    // Swap in a different directory (new st_ino) containing media, simulating the mount arriving.
    let mounted = dir.path().join("mounted_share");
    fs::create_dir(&mounted).unwrap();
    fs::write(mounted.join("Arrived.mp4"), mp4::local_fixture()).unwrap();
    fs::remove_dir(&cfg.path).unwrap();
    fs::rename(&mounted, &cfg.path).unwrap();

    brain.scan_local_libraries().await.unwrap();
    assert_eq!(
        brain.db.local_libraries().await.unwrap()[0].status,
        "online"
    );
    assert_eq!(brain.db.local_inventory().await.unwrap().len(), 1);
}

#[tokio::test]
async fn scan_skips_macos_junk_and_appledouble_resource_forks() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&dir);
    fs::create_dir(&cfg.path).unwrap();
    fs::write(cfg.path.join(".mounted"), "").unwrap();

    // Real valid video fixture alongside AppleDouble clones that also carry valid container bytes.
    let valid = mp4::local_fixture();
    fs::write(cfg.path.join("Real Movie (2024).mp4"), &valid).unwrap();
    fs::write(
        cfg.path.join("Real Movie (2024).en.srt"),
        "1\n00:00:01,000 --> 00:00:02,000\nHello\n",
    )
    .unwrap();
    fs::write(cfg.path.join("._Real Movie (2024).mp4"), &valid).unwrap();
    fs::write(
        cfg.path.join("._Real Movie (2024).en.srt"),
        "1\n00:00:01,000 --> 00:00:02,000\nJunk\n",
    )
    .unwrap();
    fs::write(cfg.path.join(".DS_Store"), b"Bud1").unwrap();
    fs::write(cfg.path.join("Icon\r"), b"icon").unwrap();

    for junk_dir in [
        ".Trashes/501",
        ".Spotlight-V100",
        ".fseventsd",
        ".TemporaryItems",
    ] {
        let path = cfg.path.join(junk_dir);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("Deleted Movie (2024).mp4"), &valid).unwrap();
    }

    let brain = state(&dir, cfg, false).await;
    let inventory = brain.db.local_inventory().await.unwrap();
    assert_eq!(
        inventory.len(),
        1,
        "only the real movie must be indexed: {inventory:?}"
    );
    assert_eq!(inventory[0].rel_path, "Real Movie (2024).mp4");
    let sidecars = brain
        .db
        .local_sidecars(&inventory[0].file_id)
        .await
        .unwrap();
    assert_eq!(sidecars.len(), 1);
    assert_eq!(sidecars[0].rel_path, "Real Movie (2024).en.srt");
}

#[cfg(target_os = "macos")]
#[test]
fn macos_protected_roots_reject_system_paths_case_aliases_and_special_namespaces() {
    let temp = tempfile::tempdir().unwrap();
    let cfg = config(&temp);
    let mut bad = cfg.clone();
    for path in [
        "/System",
        "/system/Library/Movies",
        "/SYSTEM/Volumes/Data/Users/media",
        "/Library",
        "/library/Application Support/Media",
        "/Applications",
        "/applications/Media",
        "/private",
        "/private/etc",
        "/private/var/db",
        "/private/tmp/movies",
        "/tmp/movies",
        "/VAR/folders/x",
        "/TMP/movies",
        "/ETC/movies",
        "/Volumes",
        "/volumes",
        "/Users",
        "/users",
        "/cores/movies",
        "/opt/homebrew/movies",
        "/.vol/16777220/2",
        "/.nofollow/Users/media",
        "/.resolve/Users/media",
        "/Volumes/Backup/Backups.backupdb/Mac",
        "/Volumes/Backup/.timemachine/snap",
    ] {
        bad.path = path.into();
        assert!(
            validate_libraries(&[bad.clone()], &[]).is_err(),
            "expected rejection for {path}"
        );
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        bad.path = home.join("Library").join("Keychains");
        assert!(validate_libraries(&[bad.clone()], &[]).is_err());
        bad.path = home.join("library").join("Mobile Documents");
        assert!(validate_libraries(&[bad.clone()], &[]).is_err());
    }

    // Real mounted external volumes under /Volumes/<Disk> are allowed.
    let mut external = cfg.clone();
    external.path = "/Volumes/MediaDrive/Movies".into();
    assert!(validate_libraries(&[external], &[]).is_ok());

    // Case-alias overlapping roots are rejected on macOS.
    let mut other = cfg.clone();
    other.id = "other".into();
    other.path = temp.path().join("LIBRARY").join("sub");
    assert!(validate_libraries(&[cfg, other], &[]).is_err());
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn macos_nfd_nfc_and_case_mismatched_sidecars_attach_and_stream_on_apfs() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&dir);
    fs::create_dir(&cfg.path).unwrap();
    fs::write(cfg.path.join(".mounted"), "").unwrap();

    // NFD video filename + NFC sidecar filename (common across HFS+/APFS/SMB tools).
    let nfd_video = "Ame\u{0301}lie (2001).mp4";
    let nfc_sub = "Am\u{00e9}lie (2001).en.srt";
    fs::write(cfg.path.join(nfd_video), mp4::local_fixture()).unwrap();
    fs::write(
        cfg.path.join(nfc_sub),
        "1\n00:00:01,000 --> 00:00:03,000\nBonjour\n",
    )
    .unwrap();

    // Also test case-mismatched sidecar on case-insensitive APFS.
    fs::write(cfg.path.join("Heat (1995).mp4"), mp4::local_fixture()).unwrap();
    fs::write(
        cfg.path.join("heat (1995).en.srt"),
        "1\n00:00:01,000 --> 00:00:03,000\nAction\n",
    )
    .unwrap();

    let brain = state(&dir, cfg.clone(), false).await;
    let inventory = brain.db.local_inventory().await.unwrap();
    assert_eq!(inventory.len(), 2);

    let amelie = inventory
        .iter()
        .find(|f| f.title.contains("Am\u{00e9}lie"))
        .expect("NFC-normalized title for Amélie");
    let amelie_subs = brain.db.local_sidecars(&amelie.file_id).await.unwrap();
    assert_eq!(
        amelie_subs.len(),
        1,
        "NFC sidecar should attach to NFD video"
    );
    assert_eq!(amelie_subs[0].lang.as_deref(), Some("en"));

    let root_fd = fs_safe::open_absolute_dir(&cfg.path).unwrap();
    if !fs_safe::is_case_sensitive(&root_fd) {
        let heat = inventory
            .iter()
            .find(|f| f.rel_path == "Heat (1995).mp4")
            .expect("Heat indexed");
        let heat_subs = brain.db.local_sidecars(&heat.file_id).await.unwrap();
        assert_eq!(
            heat_subs.len(),
            1,
            "case-mismatched sidecar should attach on case-insensitive APFS"
        );
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn macos_scanner_ignores_fifo_and_socket_without_blocking() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&dir);
    fs::create_dir(&cfg.path).unwrap();
    fs::write(cfg.path.join(".mounted"), "").unwrap();
    fs::write(cfg.path.join("Clean.mp4"), mp4::local_fixture()).unwrap();

    let fifo =
        std::ffi::CString::new(cfg.path.join("trap.mkv").as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: NUL-terminated path lives across mkfifo.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    let _sock = std::os::unix::net::UnixListener::bind(cfg.path.join("trap.mp4")).unwrap();

    let brain = tokio::time::timeout(std::time::Duration::from_secs(5), state(&dir, cfg, false))
        .await
        .expect("scan must not hang on FIFO or socket");
    let inventory = brain.db.local_inventory().await.unwrap();
    assert_eq!(inventory.len(), 1);
    assert_eq!(inventory[0].rel_path, "Clean.mp4");
}

#[cfg(target_os = "macos")]
#[test]
fn macos_permission_denied_classification_includes_privacy_hint() {
    let cfg = LocalLibraryConfig {
        id: "docs".into(),
        name: "Documents Movies".into(),
        path: PathBuf::from("/Volumes/MediaDrive/Movies"),
        kind: LocalLibraryKind::Movies,
        enabled: true,
        removable: true,
        sentinel: None,
        nfo_precedence: Default::default(),
        own_tab: false,
    };
    let eperm = std::io::Error::from_raw_os_error(libc::EPERM);
    let issue = scanner::classify_root_error(&cfg, &eperm);
    assert_eq!(issue.code, "permission_denied");
    assert!(
        issue
            .hint
            .as_deref()
            .is_some_and(|h| h.contains("Privacy & Security"))
    );
}

#[tokio::test]
async fn issue_27_repro_nfo_and_tmdb_matching_on_fresh_empty_db() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(&dir);
    cfg.kind = LocalLibraryKind::Movies;
    fs::create_dir(&cfg.path).unwrap();
    fs::write(cfg.path.join(".mounted"), "").unwrap();

    // Exact 3-file scenario from issue #27 on a fresh DB with an empty works catalog.
    fs::write(
        cfg.path.join("Plain Example (2026).mp4"),
        mp4::local_fixture(),
    )
    .unwrap();
    fs::write(
        cfg.path.join("Sidecar Example (2026).mp4"),
        mp4::local_fixture(),
    )
    .unwrap();
    fs::write(
        cfg.path.join("Sidecar Example (2026).nfo"),
        r#"<?xml version="1.0" encoding="utf-8"?>
<movie>
  <title>Sidecar Example</title>
  <year>2026</year>
  <tmdbid>90000124</tmdbid>
  <actor><name>Someone</name><tmdbid>999999</tmdbid></actor>
</movie>"#,
    )
    .unwrap();
    fs::write(
        cfg.path.join("Tagged Example (2026) {tmdb-90000123}.mp4"),
        mp4::local_fixture(),
    )
    .unwrap();

    // Start a mock TMDb search server.
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = hits.clone();
    let tmdb_app = axum::Router::new().route(
        "/search/movie",
        axum::routing::get(
            move |axum::extract::Query(params): axum::extract::Query<HashMap<String, String>>| {
                let hits = hits_clone.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let q = params.get("query").map(String::as_str).unwrap_or("");
                    if q.eq_ignore_ascii_case("Plain Example") {
                        axum::Json(json!({
                            "results": [
                                { "id": 90000125, "title": "Plain Example", "release_date": "2026-06-01" },
                                { "id": 90000999, "title": "Plain Example: Making Of", "release_date": "2026-06-02" }
                            ]
                        }))
                    } else if q.eq_ignore_ascii_case("Seven Sisters") {
                        axum::Json(json!({"results": [{"id":321612, "title":"What Happened to Monday", "release_date":"2017-08-18"}]}))
                    } else {
                        axum::Json(json!({ "results": [] }))
                    }
                }
            },
        ),
    );
    let alias_hits = hits.clone();
    let tmdb_app = tmdb_app.route(
        "/movie/321612",
        axum::routing::get(move || async move {
            alias_hits.fetch_add(1, Ordering::SeqCst);
            axum::Json(
                json!({"id":321612, "alternative_titles": {"titles":[{"title":"Seven Sisters"}]}}),
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tmdb_addr = listener.local_addr().unwrap();
    let tmdb_srv = tokio::spawn(async move {
        let _ = axum::serve(listener, tmdb_app).await;
    });

    // Phase A: no TMDb key configured -> NFO and filename tag both match offline; plain file stays unmatched.
    let brain_cfg = BrainConfig {
        bind_addr: "127.0.0.1:0".into(),
        data_dir: dir.path().join("data"),
        plugins_dir: dir.path().join("plugins"),
        secrets_path: dir.path().join("secrets.toml"),
        builtin_scrapers: false,
        require_auth: false,
        tmdb_api_base: Some(format!("http://{tmdb_addr}")),
        local_libraries: vec![cfg.clone()],
        ..Default::default()
    };
    let brain = Arc::new(
        BrainState::new(brain_cfg, SecretConfig::default())
            .await
            .unwrap(),
    );
    brain.initialize().await.unwrap();
    brain.scan_local_libraries().await.unwrap();

    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "no TMDb calls without a key"
    );
    let inv = brain.db.local_inventory().await.unwrap();
    assert_eq!(inv.len(), 3);
    let tagged = inv
        .iter()
        .find(|f| f.rel_path.starts_with("Tagged"))
        .unwrap();
    let sidecar = inv
        .iter()
        .find(|f| f.rel_path.starts_with("Sidecar"))
        .unwrap();
    let plain = inv
        .iter()
        .find(|f| f.rel_path.starts_with("Plain"))
        .unwrap();
    assert_eq!(tagged.tmdb_id, Some(90000123));
    assert_eq!(tagged.match_state, 1);
    assert_eq!(sidecar.tmdb_id, Some(90000124));
    assert_eq!(sidecar.match_state, 1);
    assert_eq!(plain.tmdb_id, None);
    assert_eq!(plain.match_state, 0);

    // Sidecar movie is immediately discoverable via Browse stream resolution!
    let (base, server) = serve(brain.clone()).await;
    let client = reqwest::Client::new();
    let resolve: StreamResolveResponse = client
        .post(format!("{base}/api/v1/streams/resolve"))
        .json(&json!({"media_id": "movie:90000124", "kind": "movie", "title": "Sidecar Example", "ids": {"tmdb": 90000124}}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        resolve.auto_play.as_ref().map(|c| c.provider.as_str()),
        Some("local")
    );

    // Phase B: configure TMDb key and rescan -> Plain Example (2026) now matches!
    brain
        .update_secret_slot("tmdb", Some("test-tmdb-v3-key".into()), false)
        .unwrap();
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    let inv = brain.db.local_inventory().await.unwrap();
    let plain_now = inv
        .iter()
        .find(|f| f.rel_path.starts_with("Plain"))
        .unwrap();
    assert_eq!(plain_now.tmdb_id, Some(90000125));
    assert_eq!(plain_now.match_state, 1);

    let resolve_plain: StreamResolveResponse = client
        .post(format!("{base}/api/v1/streams/resolve"))
        .json(&json!({"media_id": "movie:90000125", "kind": "movie", "title": "Plain Example", "ids": {"tmdb": 90000125}}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        resolve_plain
            .auto_play
            .as_ref()
            .map(|c| c.provider.as_str()),
        Some("local")
    );

    // Second scan is completely idempotent: zero new TMDb calls!
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    fs::write(
        cfg.path.join("Seven Sisters (2017).mp4"),
        mp4::local_fixture(),
    )
    .unwrap();
    brain.scan_local_libraries().await.unwrap();
    let inv = brain.db.local_inventory().await.unwrap();
    assert_eq!(
        inv.iter()
            .find(|f| f.rel_path.starts_with("Seven Sisters"))
            .unwrap()
            .tmdb_id,
        Some(321612)
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        3,
        "one search and one alias check"
    );

    server.abort();
    tmdb_srv.abort();
}

#[tokio::test]
async fn nfo_adversarial_isolation_symlinks_oversized_xxe_utf16_and_tvshow_inheritance() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&dir);
    fs::create_dir(&cfg.path).unwrap();
    fs::write(cfg.path.join(".mounted"), "").unwrap();

    // 1. Flat directory with 2+ movies + stray movie.nfo -> MUST NOT cross-contaminate!
    let flat = cfg.path.join("FlatMovies");
    fs::create_dir(&flat).unwrap();
    fs::write(flat.join("Alpha (2024).mp4"), mp4::local_fixture()).unwrap();
    fs::write(flat.join("Beta (2025).mp4"), mp4::local_fixture()).unwrap();
    fs::write(
        flat.join("movie.nfo"),
        "<movie><tmdbid>111111</tmdbid></movie>",
    )
    .unwrap();

    // 2. Single-movie folder with movie.nfo -> matches!
    let solo = cfg.path.join("Solo (2024)");
    fs::create_dir(&solo).unwrap();
    fs::write(solo.join("Solo (2024).mp4"), mp4::local_fixture()).unwrap();
    fs::write(
        solo.join("movie.nfo"),
        "<movie><tmdbid>222222</tmdbid></movie>",
    )
    .unwrap();

    // 3. Explicit filename tag overrides conflicting NFO (never mixes NFO imdbid in!).
    fs::write(
        cfg.path.join("Override (2024) {tmdb-333333}.mp4"),
        mp4::local_fixture(),
    )
    .unwrap();
    fs::write(
        cfg.path.join("Override (2024) {tmdb-333333}.nfo"),
        "<movie><tmdbid>444444</tmdbid><imdbid>tt9999999</imdbid></movie>",
    )
    .unwrap();

    // 4. Symlinked NFO escaping root -> ignored safely.
    let outside = dir.path().join("outside.nfo");
    fs::write(&outside, "<movie><tmdbid>555555</tmdbid></movie>").unwrap();
    fs::write(cfg.path.join("Symlinked (2024).mp4"), mp4::local_fixture()).unwrap();
    symlink(&outside, cfg.path.join("Symlinked (2024).nfo")).unwrap();

    // 5. Oversized NFO (> 256 KiB), binary garbage NFO, and malformed XML -> unmatched, no failure.
    fs::write(cfg.path.join("Oversized (2024).mp4"), mp4::local_fixture()).unwrap();
    let huge = format!(
        "<movie><tmdbid>666666</tmdbid><plot>{}</plot></movie>",
        "A".repeat(300_000)
    );
    fs::write(cfg.path.join("Oversized (2024).nfo"), huge).unwrap();

    fs::write(cfg.path.join("Binary (2024).mp4"), mp4::local_fixture()).unwrap();
    fs::write(
        cfg.path.join("Binary (2024).nfo"),
        [0u8, 1, 2, 3, 255, 0, 10],
    )
    .unwrap();

    fs::write(cfg.path.join("Malformed (2024).mp4"), mp4::local_fixture()).unwrap();
    fs::write(
        cfg.path.join("Malformed (2024).nfo"),
        "<movie><tmdbid>12345",
    )
    .unwrap();

    // 6. UTF-16 LE BOM NFO and XXE NFO -> safely parsed.
    fs::write(cfg.path.join("Utf16 (2024).mp4"), mp4::local_fixture()).unwrap();
    let mut u16_bytes = vec![0xFFu8, 0xFE];
    for unit in "<movie><tmdbid>777777</tmdbid></movie>".encode_utf16() {
        u16_bytes.extend_from_slice(&unit.to_le_bytes());
    }
    fs::write(cfg.path.join("Utf16 (2024).nfo"), u16_bytes).unwrap();

    fs::write(cfg.path.join("Xxe (2024).mp4"), mp4::local_fixture()).unwrap();
    fs::write(
        cfg.path.join("Xxe (2024).nfo"),
        r#"<!DOCTYPE movie [<!ENTITY xxe SYSTEM "file:///etc/passwd">]><movie><title>&xxe;</title><tmdbid>777778</tmdbid></movie>"#,
    )
    .unwrap();

    // 7. Series tvshow.nfo inheritance into Season 01 and short S1/S02 folders +
    //    ignoring <episodedetails> IDs, while NOT leaking tvshow.nfo into
    //    non-season sibling subdirectories.
    let show = cfg.path.join("Severance");
    let s1 = show.join("Season 01");
    let s2 = show.join("S2");
    let unrelated = show.join("Other Show");
    fs::create_dir_all(&s1).unwrap();
    fs::create_dir_all(&s2).unwrap();
    fs::create_dir_all(&unrelated).unwrap();
    fs::write(
        show.join("tvshow.nfo"),
        "<tvshow><tmdbid>95396</tmdbid><imdbid>tt11280740</imdbid></tvshow>",
    )
    .unwrap();
    fs::write(s1.join("Severance S01E01.mp4"), mp4::local_fixture()).unwrap();
    fs::write(
        s1.join("Severance S01E01.nfo"),
        "<episodedetails><tmdbid>888888</tmdbid><imdbid>tt11484208</imdbid></episodedetails>",
    )
    .unwrap();
    fs::write(s2.join("Severance.E01.mp4"), mp4::local_fixture()).unwrap();
    fs::write(
        unrelated.join("Other Show S01E01.mp4"),
        mp4::local_fixture(),
    )
    .unwrap();

    let brain = state(&dir, cfg, false).await;
    let inv = brain.db.local_inventory().await.unwrap();
    let by_path = |p: &str| {
        inv.iter()
            .find(|f| f.rel_path == p)
            .unwrap_or_else(|| panic!("missing {p}"))
    };

    assert_eq!(by_path("FlatMovies/Alpha (2024).mp4").match_state, 0);
    assert_eq!(by_path("FlatMovies/Beta (2025).mp4").match_state, 0);
    assert_eq!(by_path("Solo (2024)/Solo (2024).mp4").tmdb_id, Some(222222));

    let ov = by_path("Override (2024) {tmdb-333333}.mp4");
    assert_eq!(ov.tmdb_id, Some(333333));
    assert_eq!(ov.imdb_id, None);

    assert_eq!(by_path("Symlinked (2024).mp4").match_state, 0);
    assert_eq!(by_path("Oversized (2024).mp4").match_state, 0);
    assert_eq!(by_path("Binary (2024).mp4").match_state, 0);
    assert_eq!(by_path("Malformed (2024).mp4").match_state, 0);
    assert_eq!(by_path("Utf16 (2024).mp4").tmdb_id, Some(777777));
    assert_eq!(by_path("Xxe (2024).mp4").tmdb_id, Some(777778));

    let ep = by_path("Severance/Season 01/Severance S01E01.mp4");
    assert_eq!(ep.tmdb_id, Some(95396));
    assert_eq!(ep.imdb_id.as_deref(), Some("tt11280740"));

    let ep_short = by_path("Severance/S2/Severance.E01.mp4");
    assert_eq!(ep_short.tmdb_id, Some(95396));
    assert_eq!(ep_short.imdb_id.as_deref(), Some("tt11280740"));
    assert_eq!(ep_short.media_kind, "series");
    let short_units = brain.db.local_units(&ep_short.file_id).await.unwrap();
    assert_eq!(
        short_units
            .iter()
            .map(|u| (u.season, u.episode, u.abs_episode))
            .collect::<Vec<_>>(),
        vec![(2, 1, None)]
    );

    assert_eq!(
        by_path("Severance/Other Show/Other Show S01E01.mp4").match_state,
        0,
        "tvshow.nfo must not leak into non-season subdirectories"
    );
}

#[tokio::test]
async fn tmdb_lookup_negative_cache_ambiguity_and_rate_limit_circuit_breaker() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(&dir);
    cfg.kind = LocalLibraryKind::Movies;
    fs::create_dir(&cfg.path).unwrap();
    fs::write(cfg.path.join(".mounted"), "").unwrap();

    fs::write(cfg.path.join("Dune.mp4"), mp4::local_fixture()).unwrap();
    fs::write(
        cfg.path.join("Unknown Flick (2026).mp4"),
        mp4::local_fixture(),
    )
    .unwrap();
    for i in 0..8 {
        fs::write(
            cfg.path.join(format!("Burst Film {i} (2026).mp4")),
            mp4::local_fixture(),
        )
        .unwrap();
    }

    let calls = Arc::new(AtomicUsize::new(0));
    let rate_limit = Arc::new(AtomicBool::new(true));
    let calls_c = calls.clone();
    let rl_c = rate_limit.clone();
    let tmdb_app = axum::Router::new().route(
        "/search/movie",
        axum::routing::get(
            move |axum::extract::Query(params): axum::extract::Query<HashMap<String, String>>| {
                let calls = calls_c.clone();
                let rl = rl_c.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    if rl.load(Ordering::Acquire) {
                        return (StatusCode::TOO_MANY_REQUESTS, axum::Json(json!({ "status_message": "rate limited" })));
                    }
                    let q = params.get("query").map(String::as_str).unwrap_or("");
                    if q.eq_ignore_ascii_case("Dune") {
                        return (
                            StatusCode::OK,
                            axum::Json(json!({
                                "results": [
                                    { "id": 841, "title": "Dune", "release_date": "1984-12-14" },
                                    { "id": 438631, "title": "Dune", "release_date": "2021-10-22" }
                                ]
                            })),
                        );
                    }
                    if q.eq_ignore_ascii_case("Burst Film 0") {
                        return (
                            StatusCode::OK,
                            axum::Json(json!({
                                "results": [
                                    { "id": 500001, "title": "Burst Film 0", "release_date": "2026-01-15" }
                                ]
                            })),
                        );
                    }
                    (StatusCode::OK, axum::Json(json!({ "results": [] })))
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tmdb_addr = listener.local_addr().unwrap();
    let tmdb_srv = tokio::spawn(async move {
        let _ = axum::serve(listener, tmdb_app).await;
    });

    let brain_cfg = BrainConfig {
        bind_addr: "127.0.0.1:0".into(),
        data_dir: dir.path().join("data"),
        plugins_dir: dir.path().join("plugins"),
        secrets_path: dir.path().join("secrets.toml"),
        builtin_scrapers: false,
        require_auth: false,
        tmdb_api_base: Some(format!("http://{tmdb_addr}")),
        local_libraries: vec![cfg],
        ..Default::default()
    };
    let secrets = SecretConfig {
        tmdb_api_key: Some("test-key".into()),
        ..Default::default()
    };
    let brain = Arc::new(BrainState::new(brain_cfg, secrets).await.unwrap());
    brain.initialize().await.unwrap();

    // First scan hits 429: circuit breaker caps requests to <= concurrency (4) out of 10 files!
    brain.scan_local_libraries().await.unwrap();
    let after_429 = calls.load(Ordering::SeqCst);
    assert!(
        (1..=4).contains(&after_429),
        "circuit breaker should stop after <= 4 concurrent calls on 429, got {after_429}"
    );
    assert_eq!(brain.db.local_inventory().await.unwrap().len(), 10);

    // Non-forced scan while circuit breaker cooldown is open makes ZERO additional calls!
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(
        calls.load(Ordering::SeqCst),
        after_429,
        "cross-scan circuit breaker must prevent hammering TMDb during cooldown"
    );

    // Recover mock TMDb and force rescan -> clears circuit breaker + Retryable backoff and runs cleanly.
    rate_limit.store(false, Ordering::Release);
    brain.request_local_rescan().await.unwrap();
    let after_recovery = calls.load(Ordering::SeqCst);
    // 10 files: Dune (no year -> 1 call), Burst Film 0 (matched on 1st call -> 1 call),
    // Unknown Flick + Burst Films 1..7 (8 year-filtered misses -> 1 filtered + 1 ±1 fallback = 16 calls).
    assert_eq!(after_recovery, after_429 + 18);

    let inv = brain.db.local_inventory().await.unwrap();
    assert_eq!(
        inv.iter()
            .find(|f| f.rel_path == "Dune.mp4")
            .unwrap()
            .match_state,
        0,
        "ambiguous Dune without year must stay unmatched"
    );
    assert_eq!(
        inv.iter()
            .find(|f| f.rel_path == "Unknown Flick (2026).mp4")
            .unwrap()
            .match_state,
        0
    );
    assert_eq!(
        inv.iter()
            .find(|f| f.rel_path == "Burst Film 0 (2026).mp4")
            .unwrap()
            .tmdb_id,
        Some(500001)
    );

    // Another normal scan -> negative cache prevents ANY repeat TMDb API calls!
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(
        calls.load(Ordering::SeqCst),
        after_recovery,
        "negative cache must suppress repeat TMDb calls on rescan"
    );

    let (base, server) = serve(brain.clone()).await;
    let list: Value = reqwest::get(format!("{base}/api/v1/local/unmatched"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let dune = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["title"] == "Dune")
        .unwrap();
    assert!(
        dune["hint"]
            .as_str()
            .unwrap()
            .contains("Multiple TMDb matches")
    );
    assert!(dune["hint"].as_str().unwrap().contains("release year"));
    assert_eq!(dune["candidates"][0]["tmdb_id"], 841);
    assert_eq!(dune["candidates"][1]["year"], 2021);
    assert_eq!(calls.load(Ordering::SeqCst), after_recovery);
    server.abort();
    tmdb_srv.abort();
}

#[tokio::test]
async fn manual_match_api_auth_boundaries_persistence_across_force_rescan_and_clear() {
    let dir = tempfile::tempdir().unwrap();
    let mut lib_a = config(&dir);
    lib_a.id = "movies-a".into();
    lib_a.kind = LocalLibraryKind::Movies;
    lib_a.path = dir.path().join("lib-a");
    let mut lib_b = config(&dir);
    lib_b.id = "movies-b".into();
    lib_b.kind = LocalLibraryKind::Movies;
    lib_b.path = dir.path().join("lib-b");
    fs::create_dir(&lib_a.path).unwrap();
    fs::create_dir(&lib_b.path).unwrap();
    fs::write(lib_a.path.join(".mounted"), "").unwrap();
    fs::write(lib_b.path.join(".mounted"), "").unwrap();
    fs::write(
        lib_a.path.join("Mystery A (2026).mp4"),
        mp4::local_fixture(),
    )
    .unwrap();
    fs::write(
        lib_b.path.join("Mystery B (2026).mp4"),
        mp4::local_fixture(),
    )
    .unwrap();

    let brain_cfg = BrainConfig {
        bind_addr: "127.0.0.1:0".into(),
        data_dir: dir.path().join("data"),
        plugins_dir: dir.path().join("plugins"),
        secrets_path: dir.path().join("secrets.toml"),
        builtin_scrapers: false,
        require_auth: false,
        local_libraries: vec![lib_a, lib_b],
        ..Default::default()
    };
    let brain = Arc::new(
        BrainState::new(brain_cfg, SecretConfig::default())
            .await
            .unwrap(),
    );
    brain.initialize().await.unwrap();
    brain.scan_local_libraries().await.unwrap();

    // Seed two distinct works to verify conflict rejection.
    let w1: velvet_proto::works::WorkRecord = serde_json::from_value(json!({
        "entity_kind": "movie", "domain": "movie", "canonical_title": "One"
    }))
    .unwrap();
    let w2: velvet_proto::works::WorkRecord = serde_json::from_value(json!({
        "entity_kind": "movie", "domain": "movie", "canonical_title": "Two"
    }))
    .unwrap();
    let wid1 = brain.db.create_work(&w1).await.unwrap();
    let wid2 = brain.db.create_work(&w2).await.unwrap();
    brain
        .db
        .upsert_alias(&velvet_proto::works::EntityAlias::new(
            "tmdb", "movie", "777001", wid1,
        ))
        .await
        .unwrap();
    brain
        .db
        .upsert_alias(&velvet_proto::works::EntityAlias::new(
            "imdb",
            "movie",
            "tt0777002",
            wid2,
        ))
        .await
        .unwrap();

    let work = format!("work:{wid1}");
    let monitored = [work.as_str(), "movie:90909"];
    monitor(&brain, &work, Some(wid1)).await;
    monitor(&brain, monitored[1], None).await;
    let (base, server) = serve(brain.clone()).await;
    let client = reqwest::Client::new();

    // library_id filtering on /api/v1/local/unmatched.
    let unm_a: Value = client
        .get(format!("{base}/api/v1/local/unmatched?library_id=movies-a"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(unm_a["items"].as_array().unwrap().len(), 1);
    let file_id = unm_a["items"][0]["file_id"].as_str().unwrap().to_owned();
    assert_eq!(unm_a["items"][0]["library_id"], "movies-a");

    // Auth boundary: missing setup token -> 401 even when require_auth is false.
    let unauth = client
        .post(format!(
            "{base}/api/v1/setup/local-libraries/files/{file_id}/match"
        ))
        .json(&json!({ "tmdb_id": 777001 }))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    let setup_token = brain.mint_setup_token().unwrap().token;

    // Untrusted origin -> 403.
    let bad_origin = client
        .post(format!(
            "{base}/api/v1/setup/local-libraries/files/{file_id}/match"
        ))
        .header("X-Velvet-Setup-Token", &setup_token)
        .header("Origin", "https://evil.example")
        .json(&json!({ "tmdb_id": 777001 }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_origin.status(), StatusCode::FORBIDDEN);

    // Invalid inputs -> 400 / 422 / 404.
    let bad_id = client
        .post(format!(
            "{base}/api/v1/setup/local-libraries/files/not-hex/match"
        ))
        .header("X-Velvet-Setup-Token", &setup_token)
        .json(&json!({ "tmdb_id": 777001 }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_id.status(), StatusCode::BAD_REQUEST);

    let conflict = client
        .post(format!(
            "{base}/api/v1/setup/local-libraries/files/{file_id}/match"
        ))
        .header("X-Velvet-Setup-Token", &setup_token)
        .json(&json!({ "tmdb_id": 777001, "imdb_id": "tt0777002" }))
        .send()
        .await
        .unwrap();
    assert_eq!(conflict.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(generations(&brain, monitored).await, [0, 0]);

    // Valid manual match -> match_state=2, resolves work_id, leaves unmatched, survives force rescan!
    let matched: Value = client
        .post(format!(
            "{base}/api/v1/setup/local-libraries/files/{file_id}/match"
        ))
        .header("X-Velvet-Setup-Token", &setup_token)
        .json(&json!({ "tmdb_id": 777001 }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(matched["match_state"], MATCH_STATE_MANUAL);
    assert_eq!(matched["tmdb_id"], 777001);
    assert_eq!(matched["work_id"], wid1);
    assert_eq!(matched["counts"]["matched_files"], 1);
    assert_eq!(generations(&brain, monitored).await, [1, 0]);
    client
        .post(format!(
            "{base}/api/v1/setup/local-libraries/files/{file_id}/match"
        ))
        .header("X-Velvet-Setup-Token", &setup_token)
        .json(&json!({ "tmdb_id": 777001 }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(generations(&brain, monitored).await, [1, 0]);

    // NFO edits must leave a manual match in charge on both scan paths.
    write_movie_nfo(&dir.path().join("lib-a/Mystery A (2026).nfo"), 222222);
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(
        brain
            .db
            .local_file(&file_id)
            .await
            .unwrap()
            .unwrap()
            .tmdb_id,
        Some(777001)
    );
    // Survives a full forced rescan!
    brain.request_local_rescan().await.unwrap();
    let after_rescan = brain.db.local_file(&file_id).await.unwrap().unwrap();
    assert_eq!(after_rescan.match_state, MATCH_STATE_MANUAL);
    assert_eq!(after_rescan.tmdb_id, Some(777001));
    assert_eq!(after_rescan.work_id, Some(wid1));

    // Discoverable in Browse stream resolution!
    let resolve: StreamResolveResponse = client
        .post(format!("{base}/api/v1/streams/resolve"))
        .json(&json!({"media_id": "movie:777001", "kind": "movie", "title": "One", "ids": {"tmdb": 777001}}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        resolve.auto_play.as_ref().map(|c| c.provider.as_str()),
        Some("local")
    );

    // Clear resets match_state back to 0 and file reappears in unmatched.
    assert_eq!(generations(&brain, monitored).await, [1, 0]);
    let cleared: Value = client
        .post(format!(
            "{base}/api/v1/setup/local-libraries/files/{file_id}/match"
        ))
        .header("X-Velvet-Setup-Token", &setup_token)
        .json(&json!({ "clear": true }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cleared["match_state"], 0);
    assert_eq!(cleared["counts"]["matched_files"], 0);
    assert_eq!(generations(&brain, monitored).await, [2, 0]);

    let refreshed = brain.resolve_streams(movie_request(777001)).await.unwrap();
    assert!(!refreshed.candidates.iter().any(is_candidate));

    let unm_again: Value = client
        .get(format!("{base}/api/v1/local/unmatched?library_id=movies-a"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(unm_again["items"].as_array().unwrap().len(), 1);

    server.abort();
}

#[tokio::test]
async fn unitless_series_files_stay_playable_and_black_holed_matches_recover_on_rescan() {
    use velvet_db::local::LocalFileUpdate;

    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(&dir);
    cfg.kind = LocalLibraryKind::Series;
    let show = cfg.path.join("Show Name {tmdb-4242}");
    fs::create_dir_all(&show).unwrap();
    fs::write(cfg.path.join(".mounted"), "").unwrap();
    fs::write(show.join("Show.Name.-.01.-tag.mp4"), mp4::local_fixture()).unwrap();
    fs::write(show.join("Show Name Bonus.mp4"), mp4::local_fixture()).unwrap();
    let brain = state(&dir, cfg.clone(), false).await;
    let row = |inventory: &[LocalFile], name: &str| {
        inventory
            .iter()
            .find(|f| f.rel_path.ends_with(name))
            .cloned()
            .unwrap()
    };
    let episode_one = || LocalLookup {
        media_kind: "series",
        tmdb_id: Some(4242),
        season: Some(1),
        episode: Some(1),
        abs_episode: Some(1),
        ..Default::default()
    };

    // The dot-delimited absolute episode reaches the show card.
    let inventory = brain.db.local_inventory().await.unwrap();
    let episode = row(&inventory, "Show.Name.-.01.-tag.mp4");
    assert_eq!((episode.match_state, episode.tmdb_id), (1, Some(4242)));
    assert_eq!(episode.title, "Show Name");
    let found = brain.db.local_lookup(episode_one()).await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].file_id, episode.file_id);

    // A unitless file in the same tagged show folder is never attached to it.
    let bonus = row(&inventory, "Show Name Bonus.mp4");
    assert_eq!(bonus.media_kind, "series");
    assert_eq!(
        (
            bonus.match_state,
            bonus.tmdb_id,
            &bonus.imdb_id,
            bonus.work_id
        ),
        (0, None, &None, None)
    );
    let check_reachable = async |brain: &BrainState, bonus: &LocalFile| {
        let unmatched = brain.db.local_unmatched("", 100, None).await.unwrap();
        assert_eq!(
            unmatched.iter().map(|f| &f.file_id).collect::<Vec<_>>(),
            [&bonus.file_id]
        );
        let card = crate::http::local_card(bonus.clone()).unwrap();
        assert_eq!(card.id, format!("local:{}", bonus.file_id));
        let request: velvet_proto::StreamResolveRequest = serde_json::from_value(
            json!({"media_id": card.id, "kind": "series", "title": card.title, "ids": {}}),
        )
        .unwrap();
        let candidates = brain.local_candidates(&request).await.unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].id, card.id);
    };
    check_reachable(&brain, &bonus).await;

    // A manual show match would hide the file the same way, so it is refused.
    let (base, server) = serve(brain.clone()).await;
    let token = brain.mint_setup_token().unwrap().token;
    let refused = reqwest::Client::new()
        .post(format!(
            "{base}/api/v1/setup/local-libraries/files/{}/match",
            bonus.file_id
        ))
        .header("X-Velvet-Setup-Token", &token)
        .json(&json!({ "tmdb_id": 4242 }))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body: Value = refused.json().await.unwrap();
    assert_eq!(body["code"], "EPISODE_REQUIRED");
    server.abort();
    let still = brain.db.local_file(&bonus.file_id).await.unwrap().unwrap();
    assert_eq!((still.match_state, still.tmdb_id), (0, None));

    // Rows written by older builds: matched to the show with no episode units
    // (an unparsed `.-.01.` name, and a unitless file). A normal, unforced scan
    // must re-evaluate both rather than skip them as unchanged.
    let library = brain.db.local_libraries().await.unwrap().pop().unwrap();
    let legacy: Vec<_> = [&episode, &bonus]
        .into_iter()
        .map(|f| LocalFileUpdate {
            file: LocalFile {
                tmdb_id: Some(4242),
                match_state: 1,
                ..f.clone()
            },
            units: vec![],
            sidecars: vec![],
            facts: None,
        })
        .collect();
    brain
        .db
        .apply_local_scan(&[library], &legacy, &[])
        .await
        .unwrap();
    assert_eq!(
        brain
            .db
            .local_unitless_episode_matches()
            .await
            .unwrap()
            .len(),
        2
    );
    assert!(
        brain
            .db
            .local_lookup(episode_one())
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        brain
            .db
            .local_unmatched("", 100, None)
            .await
            .unwrap()
            .is_empty()
    );

    brain.scan_local_libraries().await.unwrap();
    assert!(
        brain
            .db
            .local_unitless_episode_matches()
            .await
            .unwrap()
            .is_empty()
    );
    let found = brain.db.local_lookup(episode_one()).await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].file_id, episode.file_id);
    let bonus = brain.db.local_file(&bonus.file_id).await.unwrap().unwrap();
    assert_eq!((bonus.match_state, bonus.tmdb_id), (0, None));
    check_reachable(&brain, &bonus).await;
}

fn write_movie_nfo(path: &Path, id: i64) {
    fs::write(path, format!("<movie><tmdbid>{id}</tmdbid></movie>")).unwrap();
}

#[tokio::test]
async fn committed_scan_wakes_only_changed_matches_and_roots() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&dir);
    fs::create_dir(&cfg.path).unwrap();
    let marker = cfg.path.join(".mounted");
    fs::write(&marker, "").unwrap();
    let file = cfg.path.join("First.mp4");
    let nfo = cfg.path.join("First.nfo");
    fs::write(&file, mp4::local_fixture()).unwrap();
    write_movie_nfo(&nfo, 111);
    fs::write(cfg.path.join("Other {tmdb-333}.mp4"), mp4::local_fixture()).unwrap();
    let state = unscanned_state(&dir, cfg, false).await;
    let titles = ["movie:111", "movie:222", "movie:333", "movie:444"];
    for title in titles {
        monitor(&state, title, None).await;
    }
    state.scan_local_libraries().await.unwrap();
    assert_eq!(generations(&state, titles).await, [1, 0, 1, 0]);
    state.request_local_rescan().await.unwrap();
    assert_eq!(generations(&state, titles).await, [1, 0, 1, 0]);

    write_movie_nfo(&nfo, 222);
    state.db.set_local_scan_failpoint(Some(0));
    assert!(state.request_local_rescan().await.is_err());
    state.db.set_local_scan_failpoint(None);
    assert_eq!(generations(&state, titles).await, [1, 0, 1, 0]);
    state.request_local_rescan().await.unwrap();
    assert_eq!(generations(&state, titles).await, [2, 1, 1, 0]);

    fs::remove_file(&file).unwrap();
    state.request_local_rescan().await.unwrap();
    assert_eq!(generations(&state, titles).await, [2, 2, 1, 0]);
    fs::remove_file(&marker).unwrap();
    state.scan_local_libraries().await.unwrap();
    state.scan_local_libraries().await.unwrap();
    assert_eq!(generations(&state, titles).await, [2, 2, 2, 0]);
    fs::write(marker, "").unwrap();
    state.scan_local_libraries().await.unwrap();
    assert_eq!(generations(&state, titles).await, [2, 2, 3, 0]);
    state
        .commit_live_library_transition(vec![], None)
        .await
        .unwrap();
    assert_eq!(generations(&state, titles).await, [2, 2, 4, 0]);
}

#[tokio::test]
async fn automatic_scan_tracks_effective_nfo_changes_without_reprobing() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&dir);
    let season = cfg.path.join("Series/Season 01");
    fs::create_dir_all(&season).unwrap();
    fs::write(cfg.path.join(".mounted"), "").unwrap();
    fs::write(cfg.path.join("Feature.mp4"), mp4::local_fixture()).unwrap();
    fs::write(season.join("Series S01E01.mp4"), mp4::local_fixture()).unwrap();
    let movie = cfg.path.join("Feature.nfo");
    let folder = cfg.path.join("movie.nfo");
    let show = cfg.path.join("Series/tvshow.nfo");
    write_movie_nfo(&movie, 111);
    write_movie_nfo(&folder, 333);
    fs::write(&show, "<tvshow><tmdbid>444</tmdbid></tvshow>").unwrap();
    let brain = state(&dir, cfg.clone(), false).await;
    let ids = |files: Vec<LocalFile>| {
        let mut ids: Vec<_> = files.into_iter().map(|f| f.tmdb_id).collect();
        ids.sort();
        ids
    };
    assert_eq!(
        ids(brain.db.local_inventory().await.unwrap()),
        [Some(111), Some(444)]
    );
    write_movie_nfo(&movie, 222222);
    fs::write(&show, "<tvshow><tmdbid>555555</tmdbid></tvshow>").unwrap();
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(
        ids(brain.db.local_inventory().await.unwrap()),
        [Some(222222), Some(555555)]
    );
    fs::remove_file(movie).unwrap();
    fs::remove_file(show).unwrap();
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(
        ids(brain.db.local_inventory().await.unwrap()),
        [None, Some(333)]
    );
    // Even a cold directory cache must detect removal while the brain was offline.
    fs::remove_file(folder).unwrap();
    let prepared = scanner::prepare_scoped_scan(
        &brain,
        vec![cfg],
        None,
        Default::default(),
        false,
        brain.local_generation(),
        &mut Duration::default(),
    )
    .await
    .unwrap();
    assert_eq!(prepared.updates.len(), 1);
    assert_eq!(prepared.updates[0].file.tmdb_id, None);
    assert!(prepared.updates[0].facts.is_none());
}

fn movie_request(id: i64) -> StreamResolveRequest {
    serde_json::from_value(json!({"media_id":format!("movie:{id}"),"kind":"movie","title":"Feature","ids":{"tmdb":id}})).unwrap()
}

#[tokio::test]
async fn forced_nfo_swap_refreshes_cached_and_in_flight_resolves_and_play() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&dir);
    fs::create_dir(&cfg.path).unwrap();
    fs::write(cfg.path.join(".mounted"), "").unwrap();
    for (name, id) in [("Alpha", 111), ("Beta", 222)] {
        fs::write(cfg.path.join(format!("{name}.mp4")), mp4::local_fixture()).unwrap();
        write_movie_nfo(&cfg.path.join(format!("{name}.nfo")), id);
    }
    let brain = state(&dir, cfg.clone(), false).await;
    let alpha = brain
        .resolve_streams(movie_request(111))
        .await
        .unwrap()
        .auto_play
        .unwrap();
    brain.scan_local_libraries().await.unwrap();
    brain.resolve_streams(movie_request(111)).await.unwrap();
    assert_eq!(brain.prefetch.stats().cache_hits, 1);
    let mut swap = Some(async {
        write_movie_nfo(&cfg.path.join("Alpha.nfo"), 222);
        write_movie_nfo(&cfg.path.join("Beta.nfo"), 111);
        brain.request_local_rescan().await.unwrap();
    });
    let in_flight = brain
        .resolve_ranked(
            movie_request(222),
            None,
            crate::preflight::budget::Priority::Interactive,
            crate::season::Mode::Interactive,
            || {
                let once = swap.take();
                async move {
                    if let Some(swap) = once {
                        swap.await;
                    }
                }
            },
        )
        .await
        .unwrap()
        .auto_play
        .unwrap();
    let beta = brain
        .resolve_streams(movie_request(111))
        .await
        .unwrap()
        .auto_play
        .unwrap();
    assert_ne!(alpha.id, beta.id);
    assert_eq!(alpha.id, in_flight.id);
    let (base, server) = serve(brain.clone()).await;
    let play: Value = reqwest::Client::new()
        .post(format!("{base}/api/v1/streams/play"))
        .json(&json!({"media_id":"movie:111","info_hash":beta.info_hash}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        play["direct_url"]
            .as_str()
            .unwrap()
            .contains(&format!("/local/media/{}?", file_id(&beta.id).unwrap()))
    );
    server.abort();
}

async fn publish_and_wait_for_targeted_scan(
    brain: &Arc<BrainState>,
    configs: Vec<LocalLibraryConfig>,
) {
    // Hold the worker until we have its exact receipt.
    let cache = brain.local.scan.lock().await;
    brain
        .commit_live_library_transition(configs, None)
        .await
        .unwrap();
    let mut receipt = brain
        .local
        .scheduler
        .lock()
        .unwrap()
        .active
        .as_ref()
        .unwrap()
        .receipt
        .clone();
    drop(cache);
    let result = receipt.wait_for(Option::is_some).await.unwrap();
    assert_eq!(*result, Some(Ok(())));
}

#[tokio::test]
async fn adding_second_library_does_not_wake_periodic_walk() {
    let dir = tempfile::tempdir().unwrap();
    let first = config(&dir);
    let mut second = first.clone();
    second.id = "second".into();
    second.path = dir.path().join("second");
    for cfg in [&first, &second] {
        fs::create_dir(&cfg.path).unwrap();
        fs::write(cfg.path.join(".mounted"), "").unwrap();
        fs::write(cfg.path.join("First.mp4"), mp4::local_fixture()).unwrap();
    }
    let brain = state(&dir, first.clone(), false).await;
    publish_and_wait_for_targeted_scan(&brain, vec![first.clone(), second.clone()]).await;
    assert!(
        brain
            .db
            .local_inventory()
            .await
            .unwrap()
            .iter()
            .any(|f| f.library_id == second.id)
    );
    assert!(futures::poll!(Box::pin(brain.local.scanner_wake.notified())).is_pending());

    // Even with scoped file reads, an unselected online root is reserved.
    second.path.clone_from(&first.path);
    let targets = HashSet::from([second.id.clone()]);
    let prepared = scanner::prepare_scoped_scan(
        &brain,
        vec![first, second],
        Some(targets),
        Default::default(),
        true,
        brain.local_generation(),
        &mut Duration::default(),
    )
    .await
    .unwrap();
    assert_eq!(prepared.statuses["second"], "offline");
    assert!(prepared.updates.is_empty());
}

#[tokio::test]
async fn first_enabled_library_starts_periodic_refresh_after_targeted_scan() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(&dir);
    cfg.enabled = false;
    fs::create_dir(&cfg.path).unwrap();
    fs::write(cfg.path.join(".mounted"), "").unwrap();
    fs::write(cfg.path.join("First.mp4"), mp4::local_fixture()).unwrap();
    let brain = unscanned_state(&dir, cfg.clone(), false).await;
    brain.spawn_local_scanner();
    tokio::task::yield_now().await;
    cfg.enabled = true;
    publish_and_wait_for_targeted_scan(&brain, vec![cfg.clone()]).await;
    assert_eq!(brain.db.local_inventory().await.unwrap().len(), 1);
    fs::write(cfg.path.join("Later.mp4"), mp4::local_fixture()).unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(301)).await;
    tokio::time::resume();
    tokio::time::timeout(Duration::from_secs(5), async {
        while brain.db.local_inventory().await.unwrap().len() != 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn nfo_certification_persistence_tvshow_inheritance_and_edit_refresh() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(&dir);
    fs::create_dir(&cfg.path).unwrap();
    fs::write(cfg.path.join(".mounted"), "").unwrap();

    // 1. Stem .nfo with <mpaa> + filename-tagged movie with <certification> fallback.
    fs::write(
        cfg.path.join("Family Film (2024).mp4"),
        mp4::local_fixture(),
    )
    .unwrap();
    fs::write(
        cfg.path.join("Family Film (2024).nfo"),
        "<movie><tmdbid>41001</tmdbid><mpaa>Rated PG</mpaa></movie>",
    )
    .unwrap();
    fs::write(
        cfg.path.join("Tagged Film (2024) {tmdb-41002}.mp4"),
        mp4::local_fixture(),
    )
    .unwrap();
    fs::write(
        cfg.path.join("Tagged Film (2024) {tmdb-41002}.nfo"),
        "<movie><tmdbid>99999</tmdbid><certification>US:PG-13</certification></movie>",
    )
    .unwrap();

    // 2. Series with tvshow.nfo rating inherited by ep1 and overridden by ep2's <episodedetails>.
    let show = cfg.path.join("Galaxy Quest");
    let s1 = show.join("Season 01");
    fs::create_dir_all(&s1).unwrap();
    fs::write(
        show.join("tvshow.nfo"),
        "<tvshow><tmdbid>42001</tmdbid><mpaa>TV-MA</mpaa></tvshow>",
    )
    .unwrap();
    fs::write(
        s1.join("Galaxy Quest S01E01.nfo"),
        "<episodedetails><mpaa>NR</mpaa></episodedetails>",
    )
    .unwrap();
    fs::write(s1.join("Galaxy Quest S01E01.mp4"), mp4::local_fixture()).unwrap();
    fs::write(s1.join("Galaxy Quest S01E02.mp4"), mp4::local_fixture()).unwrap();
    fs::write(
        s1.join("Galaxy Quest S01E02.nfo"),
        "<episodedetails><tmdbid>777777</tmdbid><mpaa>TV-14</mpaa></episodedetails>",
    )
    .unwrap();

    // 3. Oversized/malformed <mpaa> stays None.
    fs::write(cfg.path.join("Bad Rating (2024).mp4"), mp4::local_fixture()).unwrap();
    fs::write(
        cfg.path.join("Bad Rating (2024).nfo"),
        format!(
            "<movie><tmdbid>41003</tmdbid><mpaa>{}</mpaa></movie>",
            "X".repeat(40)
        ),
    )
    .unwrap();

    let brain = state(&dir, cfg.clone(), false).await;
    let load = |inv: &[LocalFile], path: &str| {
        inv.iter()
            .find(|f| f.rel_path == path)
            .unwrap_or_else(|| panic!("missing {path}"))
            .clone()
    };

    let inv = brain.db.local_inventory().await.unwrap();
    assert_eq!(
        load(&inv, "Family Film (2024).mp4")
            .certification
            .as_deref(),
        Some("Rated PG")
    );
    let tagged = load(&inv, "Tagged Film (2024) {tmdb-41002}.mp4");
    assert_eq!(
        tagged.tmdb_id,
        Some(41002),
        "filename tag still wins for IDs"
    );
    assert_eq!(tagged.certification.as_deref(), Some("US:PG-13"));

    let ep1 = load(&inv, "Galaxy Quest/Season 01/Galaxy Quest S01E01.mp4");
    assert_eq!(ep1.tmdb_id, Some(42001));
    assert_eq!(ep1.certification.as_deref(), Some("TV-MA"));

    let ep2 = load(&inv, "Galaxy Quest/Season 01/Galaxy Quest S01E02.mp4");
    assert_eq!(
        ep2.tmdb_id,
        Some(42001),
        "episode NFO must not leak episode tmdbid"
    );
    assert_eq!(ep2.certification.as_deref(), Some("TV-14"));

    assert_eq!(load(&inv, "Bad Rating (2024).mp4").certification, None);

    // Edit .nfo ratings (changing size so FileRevision updates even on coarse-mtime FS)
    // and rescan without touching video files.
    fs::write(
        cfg.path.join("Family Film (2024).nfo"),
        "<movie><tmdbid>41001</tmdbid><mpaa>Rated PG-13</mpaa></movie>",
    )
    .unwrap();
    fs::write(
        show.join("tvshow.nfo"),
        "<tvshow><tmdbid>42001</tmdbid><mpaa>TV-MA (extended)</mpaa></tvshow>",
    )
    .unwrap();
    fs::write(
        cfg.path.join("Tagged Film (2024) {tmdb-41002}.nfo"),
        "<movie><tmdbid>99999</tmdbid></movie>",
    )
    .unwrap();

    brain.scan_local_libraries().await.unwrap();
    let inv2 = brain.db.local_inventory().await.unwrap();
    assert_eq!(
        load(&inv2, "Family Film (2024).mp4")
            .certification
            .as_deref(),
        Some("Rated PG-13")
    );
    assert_eq!(
        load(&inv2, "Galaxy Quest/Season 01/Galaxy Quest S01E01.mp4")
            .certification
            .as_deref(),
        Some("TV-MA (extended)")
    );
    assert_eq!(
        load(&inv2, "Galaxy Quest/Season 01/Galaxy Quest S01E02.mp4")
            .certification
            .as_deref(),
        Some("TV-14"),
        "episode-level rating continues to override tvshow.nfo"
    );
    assert_eq!(
        load(&inv2, "Tagged Film (2024) {tmdb-41002}.mp4").certification,
        None,
        "removing certification from NFO clears persisted DB column"
    );
}
