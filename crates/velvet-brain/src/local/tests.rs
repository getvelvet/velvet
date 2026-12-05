use std::fs;
use std::os::unix::fs::symlink;

use axum::http::{StatusCode, header};
use serde_json::{Value, json};
use tempfile::TempDir;
use velvet_plugins::SecretConfig;
use velvet_proto::watch::{PlanMedia, ScreenCaps, WatchSession, WatchStartRequest};
use velvet_proto::{MediaKind, StreamResolveResponse};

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
    }
}

pub(super) async fn state(dir: &TempDir, cfg: LocalLibraryConfig, auth: bool) -> Arc<BrainState> {
    let state = unscanned_state(dir, cfg, auth).await;
    state.scan_local_libraries().await.unwrap();
    state
}

async fn unscanned_state(dir: &TempDir, cfg: LocalLibraryConfig, auth: bool) -> Arc<BrainState> {
    let config = BrainConfig {
        bind_addr: "127.0.0.1:0".into(),
        data_dir: dir.path().join("data"),
        plugins_dir: dir.path().join("plugins"),
        secrets_path: dir.path().join("secrets.toml"),
        builtin_scrapers: false,
        require_auth: auth,
        local_libraries: vec![cfg],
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
        let report = probe::probe(&file, bytes.len() as u64).unwrap().unwrap();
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
        CuesState::Present.as_db()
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

async fn serve(brain: Arc<BrainState>) -> (String, tokio::task::JoinHandle<()>) {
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
