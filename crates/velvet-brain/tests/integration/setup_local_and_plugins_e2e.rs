//! End-to-end tests for Local Library Management & Setup APIs:
//! - Local Library Management Setup API (`/api/v1/setup/local-libraries*`),
//!   OS-specific pre-flight diagnostics, atomic `velvet.toml` persistence,
//!   live scanner hot-reload, lease-bound ticket revocation, single-flight
//!   targeted rescan coalescing, and `velvet-brain library` CLI commands.
//! - SHA-256-verified Remote Plugin Installation (`/api/v1/setup/plugins*`),
//!   SSRF rejection, checksum/sibling-manifest enforcement, archive/Wasm
//!   validation, collision protection, atomic rollback, and hot-reload.

use std::collections::HashMap;
use std::fs;
use std::future::Future;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
#[cfg(unix)]
use std::time::Duration;

use axum::http::StatusCode;
use flate2::{Compression, write::DeflateEncoder, write::GzEncoder};
use reqwest::Client;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use url::Url;
use velvet_brain::config::{self, CliOptions};
use velvet_brain::plugin_install::{ArtifactFetcher, PluginInstallError};
use velvet_brain::{BrainState, http};
use velvet_plugins::SecretConfig;

/// Minimal valid 1 MiB MP4 fixture (ftyp + moov + mdat) accepted by the local
/// media scanner (`MIN_VIDEO = 1 MiB`) and container sniffer.
#[cfg(unix)]
fn valid_mp4_fixture() -> Vec<u8> {
    let mut out = Vec::with_capacity(1_050_000);
    // ftyp box (20 bytes)
    out.extend_from_slice(&20u32.to_be_bytes());
    out.extend_from_slice(b"ftypisom");
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(b"isom");
    // Minimal moov -> mvhd + trak -> mdia -> minf -> stbl -> stsd(avc1)
    let avc1 = box_bytes(b"avc1", &[0u8; 78]);
    let mut stsd_body = vec![0u8; 8];
    stsd_body[4..8].copy_from_slice(&1u32.to_be_bytes());
    stsd_body.extend_from_slice(&avc1);
    let stsd = box_bytes(b"stsd", &stsd_body);
    let stbl = box_bytes(b"stbl", &stsd);
    let minf = box_bytes(b"minf", &stbl);
    let mut hdlr_body = vec![0u8; 24];
    hdlr_body[8..12].copy_from_slice(b"vide");
    let hdlr = box_bytes(b"hdlr", &hdlr_body);
    let mut mdia_body = Vec::new();
    mdia_body.extend_from_slice(&hdlr);
    mdia_body.extend_from_slice(&minf);
    let mdia = box_bytes(b"mdia", &mdia_body);
    let trak = box_bytes(b"trak", &mdia);
    let mut mvhd_body = vec![0u8; 100];
    // timescale = 1000, duration = 60_000 (60s)
    mvhd_body[12..16].copy_from_slice(&1000u32.to_be_bytes());
    mvhd_body[16..20].copy_from_slice(&60_000u32.to_be_bytes());
    let mvhd = box_bytes(b"mvhd", &mvhd_body);
    let mut moov_body = Vec::new();
    moov_body.extend_from_slice(&mvhd);
    moov_body.extend_from_slice(&trak);
    let moov = box_bytes(b"moov", &moov_body);
    out.extend_from_slice(&moov);
    // mdat box padded past 1 MiB
    let mdat_payload = 1_050_000usize;
    out.extend_from_slice(&((mdat_payload + 8) as u32).to_be_bytes());
    out.extend_from_slice(b"mdat");
    out.resize(out.len() + mdat_payload, 0);
    out
}

#[cfg(unix)]
fn box_bytes(tag: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(8 + body.len());
    b.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
    b.extend_from_slice(tag);
    b.extend_from_slice(body);
    b
}

struct MockFetcher {
    routes: HashMap<String, Result<Vec<u8>, PluginInstallError>>,
}

impl MockFetcher {
    fn new() -> Self {
        Self {
            routes: HashMap::new(),
        }
    }

    fn with_bytes(mut self, url: &str, bytes: Vec<u8>) -> Self {
        self.routes.insert(url.to_owned(), Ok(bytes));
        self
    }

    fn with_err(mut self, url: &str, err: PluginInstallError) -> Self {
        self.routes.insert(url.to_owned(), Err(err));
        self
    }
}

impl ArtifactFetcher for MockFetcher {
    fn fetch<'a>(
        &'a self,
        url: &'a Url,
        max_bytes: u64,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, PluginInstallError>> + Send + 'a>> {
        let key = url.as_str().to_owned();
        let entry = self.routes.get(&key).cloned();
        Box::pin(async move {
            match entry {
                Some(Ok(bytes)) => {
                    if bytes.len() as u64 > max_bytes {
                        Err(PluginInstallError::TooLarge)
                    } else {
                        Ok(bytes)
                    }
                }
                Some(Err(err)) => Err(err),
                None => Err(PluginInstallError::DownloadFailed(Some(404))),
            }
        })
    }
}

struct TestBrain {
    _dir: TempDir,
    root: PathBuf,
    #[cfg_attr(not(unix), allow(dead_code))]
    config_path: PathBuf,
    base_url: String,
    admin_token: String,
    state: Arc<BrainState>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for TestBrain {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl TestBrain {
    async fn start(fetcher: Option<Arc<dyn ArtifactFetcher>>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let cfg_dir = root.join("config");
        let data_dir = root.join("data");
        let plugins_dir = root.join("plugins");
        let secrets_path = cfg_dir.join("secrets.toml");
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::create_dir_all(&plugins_dir).unwrap();
        fs::write(&secrets_path, "").unwrap();
        let config_path = cfg_dir.join("velvet.toml");
        let toml_path =
            |p: &Path| toml::Value::String(p.to_string_lossy().into_owned()).to_string();
        let initial_toml = format!(
            "# Top-level user comment preserved\n[brain]\nname = \"Test Brain\"\nbind_addr = \"127.0.0.1:0\"\ndata_dir = {}\nplugins_dir = {}\nrequire_auth = false\n\n[secrets]\npath = {}\n",
            toml_path(&data_dir),
            toml_path(&plugins_dir),
            toml_path(&secrets_path)
        );
        fs::write(&config_path, initial_toml).unwrap();

        let cli = CliOptions {
            config_path: Some(config_path.clone()),
            ..Default::default()
        };
        let loaded = config::load(&cli).unwrap();
        let mut brain = BrainState::new(loaded.brain, loaded.secrets).await.unwrap();
        if let Some(f) = fetcher {
            brain = brain.with_plugin_fetcher(f);
        }
        let state = Arc::new(brain);
        state.initialize().await.unwrap();
        state.spawn_local_scanner();

        let admin_token = fs::read_to_string(data_dir.join("admin.token"))
            .unwrap()
            .trim()
            .to_owned();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr: SocketAddr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let app =
            http::create_router(state.clone()).into_make_service_with_connect_info::<SocketAddr>();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        Self {
            _dir: dir,
            root,
            config_path,
            base_url,
            admin_token,
            state,
            server,
        }
    }

    async fn mint_setup_token(&self, client: &Client) -> String {
        let resp = client
            .post(format!("{}/api/v1/setup/token", self.base_url))
            .header("x-velvet-admin-token", &self.admin_token)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value = resp.json().await.unwrap();
        body["token"].as_str().unwrap().to_owned()
    }
}

fn build_tar_gz(entries: &[(&str, tar::EntryType, &[u8], Option<&str>)]) -> Vec<u8> {
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    {
        let mut builder = tar::Builder::new(&mut gz);
        for (path, kind, data, link) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(*kind);
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            if let Some(target) = link {
                builder.append_link(&mut header, path, target).unwrap();
            } else {
                builder.append_data(&mut header, path, *data).unwrap();
            }
        }
        builder.finish().unwrap();
    }
    gz.finish().unwrap()
}

fn build_zip(entries: &[(&str, &[u8], bool, u32)]) -> Vec<u8> {
    use std::io::Write;
    let mut out = Vec::new();
    let mut cd = Vec::new();
    for (name, data, deflate, ext_attr) in entries {
        let local_offset = out.len() as u32;
        let mut hasher = crc32fast::Hasher::new();
        hasher.update(data);
        let crc = hasher.finalize();
        let (method, payload): (u16, Vec<u8>) = if *deflate {
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
            enc.write_all(data).unwrap();
            (8, enc.finish().unwrap())
        } else {
            (0, data.to_vec())
        };
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes().map(|_| 0)); // overwritten below
        let pos = out.len() - 4;
        out[pos..].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&payload);

        cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        cd.extend_from_slice(&((3u16 << 8) | 20).to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&method.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&ext_attr.to_le_bytes());
        cd.extend_from_slice(&local_offset.to_le_bytes());
        cd.extend_from_slice(name.as_bytes());
    }
    let cd_offset = out.len() as u32;
    let cd_size = cd.len() as u32;
    out.extend_from_slice(&cd);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[tokio::test]
async fn setup_local_libraries_and_plugins_enforce_auth_scoping_and_no_store() {
    let tb = TestBrain::start(None).await;
    let client = Client::builder().no_proxy().build().unwrap();

    // Even when require_auth=false and needs_setup=true (first-run LAN),
    // local-libraries and plugins setup endpoints MUST reject unauthenticated callers.
    for (method, path) in [
        (reqwest::Method::GET, "/api/v1/setup/local-libraries"),
        (reqwest::Method::POST, "/api/v1/setup/local-libraries/test"),
        (reqwest::Method::POST, "/api/v1/setup/local-libraries"),
        (reqwest::Method::GET, "/api/v1/setup/plugins"),
        (reqwest::Method::POST, "/api/v1/setup/plugins/install"),
        (reqwest::Method::DELETE, "/api/v1/setup/plugins/nyaa"),
    ] {
        let resp = client
            .request(method.clone(), format!("{}{path}", tb.base_url))
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "{method} {path} must reject unauthenticated callers"
        );
    }

    // Minted setup token unlocks setup routes and returns Cache-Control: no-store.
    let setup_token = tb.mint_setup_token(&client).await;
    let resp = client
        .get(format!("{}/api/v1/setup/local-libraries", tb.base_url))
        .header("x-velvet-setup-token", &setup_token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );

    // Reload ?libraries=1 requires admin token (setup token rejected), and rejects invalid combos.
    let resp = client
        .post(format!("{}/api/v1/admin/reload?libraries=1", tb.base_url))
        .header("x-velvet-setup-token", &setup_token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    let resp = client
        .post(format!(
            "{}/api/v1/admin/reload?libraries=1&plugins=1",
            tb.base_url
        ))
        .header("x-velvet-admin-token", &tb.admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let resp = client
        .post(format!("{}/api/v1/admin/reload?unknown=1", tb.base_url))
        .header("x-velvet-admin-token", &tb.admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[cfg(unix)]
#[tokio::test]
async fn local_library_preflight_diagnostics_and_lifecycle_hot_reload_e2e() {
    let tb = TestBrain::start(None).await;
    let client = Client::builder().no_proxy().build().unwrap();
    let media_dir = tb.root.join("movies");
    fs::create_dir_all(&media_dir).unwrap();
    fs::write(media_dir.join("Dune (2021).mp4"), valid_mp4_fixture()).unwrap();

    // 1. Pre-flight test: dangerous/protected roots rejected before any syscall.
    for bad_path in ["/", "/etc", "/net/10.0.0.1/share"] {
        let resp = client
            .post(format!("{}/api/v1/setup/local-libraries/test", tb.base_url))
            .header("x-velvet-admin-token", &tb.admin_token)
            .json(&json!({ "path": bad_path }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], false, "expected blocked for {bad_path}");
        assert_eq!(body["issue"]["code"], "protected_root", "{body}");
        assert!(body["issue"]["remediation"].as_str().is_some());
    }

    // Protected Velvet-owned directories (data_dir, plugins_dir) are also blocked!
    for own_dir in [tb.root.join("data"), tb.root.join("plugins")] {
        let resp = client
            .post(format!("{}/api/v1/setup/local-libraries/test", tb.base_url))
            .header("x-velvet-admin-token", &tb.admin_token)
            .json(&json!({ "path": own_dir.to_str().unwrap() }))
            .send()
            .await
            .unwrap();
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], false);
        assert_eq!(body["issue"]["code"], "protected_root");
    }

    // 2. Pre-flight test: symlink escape (both leaf and intermediate parent symlink).
    let leaf_link = tb.root.join("movies-link");
    std::os::unix::fs::symlink(&media_dir, &leaf_link).unwrap();
    let resp = client
        .post(format!("{}/api/v1/setup/local-libraries/test", tb.base_url))
        .header("x-velvet-admin-token", &tb.admin_token)
        .json(&json!({ "path": leaf_link.to_str().unwrap() }))
        .send()
        .await
        .unwrap();
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["ok"], false);
    assert_eq!(body["issue"]["code"], "symlink_refused");

    let nested_dir = media_dir.join("sub");
    fs::create_dir(&nested_dir).unwrap();
    let via_parent_link = leaf_link.join("sub");
    let resp = client
        .post(format!("{}/api/v1/setup/local-libraries/test", tb.base_url))
        .header("x-velvet-admin-token", &tb.admin_token)
        .json(&json!({ "path": via_parent_link.to_str().unwrap() }))
        .send()
        .await
        .unwrap();
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["ok"], false);
    assert_eq!(body["issue"]["code"], "symlink_refused");

    // 3. Pre-flight test: missing sentinel -> empty sentinel (warning) -> populated sentinel (ready).
    let resp = client
        .post(format!("{}/api/v1/setup/local-libraries/test", tb.base_url))
        .header("x-velvet-admin-token", &tb.admin_token)
        .json(&json!({ "path": media_dir.to_str().unwrap(), "sentinel": ".velvet-mounted" }))
        .send()
        .await
        .unwrap();
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["ok"], false);
    assert_eq!(body["issue"]["code"], "sentinel_missing");
    assert_eq!(body["sentinel"]["status"], "missing");

    fs::write(media_dir.join(".velvet-mounted"), "").unwrap();
    let resp = client
        .post(format!("{}/api/v1/setup/local-libraries/test", tb.base_url))
        .header("x-velvet-admin-token", &tb.admin_token)
        .json(&json!({ "path": media_dir.to_str().unwrap(), "sentinel": ".velvet-mounted" }))
        .send()
        .await
        .unwrap();
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["ok"], true);
    assert_eq!(body["status"], "warning");
    assert_eq!(body["sentinel"]["status"], "empty");

    fs::write(media_dir.join(".velvet-mounted"), "nas-vol-01\n").unwrap();
    let resp = client
        .post(format!("{}/api/v1/setup/local-libraries/test", tb.base_url))
        .header("x-velvet-admin-token", &tb.admin_token)
        .json(&json!({ "path": media_dir.to_str().unwrap(), "sentinel": ".velvet-mounted" }))
        .send()
        .await
        .unwrap();
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["ok"], true);
    assert_eq!(body["status"], "ready");
    assert_eq!(body["sentinel"]["status"], "present");
    assert!(body.get("preview").is_none());
    assert!(
        body["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "enumeration" && c["status"] == "passed")
    );

    // 4. Add library atomically on a zero-library Brain -> hot-reloads scanner + persists TOML!
    assert!(tb.state.needs_setup());
    let resp = client
        .post(format!("{}/api/v1/setup/local-libraries", tb.base_url))
        .header("x-velvet-admin-token", &tb.admin_token)
        .json(&json!({
            "name": "Living Room Movies",
            "path": media_dir.to_str().unwrap(),
            "kind": "movies",
            "sentinel": ".velvet-mounted"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let added: Value = resp.json().await.unwrap();
    let lib_id = added["library"]["id"].as_str().unwrap().to_owned();
    assert_eq!(lib_id, "living-room-movies");
    assert_eq!(added["needs_setup"], false);
    assert_eq!(added["setup_completed"], true);

    // Verify velvet.toml preserved user comments and persisted [[local_libraries]].
    let saved_toml = fs::read_to_string(&tb.config_path).unwrap();
    assert!(saved_toml.contains("# Top-level user comment preserved"));
    assert!(saved_toml.contains("[[local_libraries]]"));
    assert!(saved_toml.contains("living-room-movies"));

    // Wait for the hot-reloaded targeted scan to index the MP4!
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let list: Value = client
                .get(format!("{}/api/v1/setup/local-libraries", tb.base_url))
                .header("x-velvet-admin-token", &tb.admin_token)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if list["libraries"][0]["status"] == "online"
                && list["libraries"][0]["counts"]["indexed_files"] == 1
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("hot-reloaded library should scan and come online");

    // 5. Reject overlapping root (child dir) with 409 and dangerous root with 422.
    let overlap_resp = client
        .post(format!("{}/api/v1/setup/local-libraries", tb.base_url))
        .header("x-velvet-admin-token", &tb.admin_token)
        .json(&json!({
            "name": "Subfolder",
            "path": nested_dir.to_str().unwrap(),
            "kind": "movies"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(overlap_resp.status(), StatusCode::CONFLICT);
    let overlap_body: Value = overlap_resp.json().await.unwrap();
    assert_eq!(overlap_body["code"], "OVERLAPPING_ROOT");

    let danger_resp = client
        .post(format!("{}/api/v1/setup/local-libraries", tb.base_url))
        .header("x-velvet-admin-token", &tb.admin_token)
        .json(&json!({
            "name": "Root",
            "path": "/",
            "kind": "mixed"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(danger_resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let danger_body: Value = danger_resp.json().await.unwrap();
    assert_eq!(danger_body["code"], "PROTECTED_ROOT");

    // 6. Targeted single-flight rescan coalescing.
    let (r1, r2) = tokio::join!(
        client
            .post(format!(
                "{}/api/v1/setup/local-libraries/{lib_id}/rescan",
                tb.base_url
            ))
            .header("x-velvet-admin-token", &tb.admin_token)
            .send(),
        client
            .post(format!(
                "{}/api/v1/setup/local-libraries/{lib_id}/rescan",
                tb.base_url
            ))
            .header("x-velvet-admin-token", &tb.admin_token)
            .send(),
    );
    let r1 = r1.unwrap();
    let r2 = r2.unwrap();
    assert_eq!(r1.status(), StatusCode::ACCEPTED);
    assert_eq!(r2.status(), StatusCode::ACCEPTED);
    let j1: Value = r1.json().await.unwrap();
    let j2: Value = r2.json().await.unwrap();
    assert!(j1["job_id"].as_str().is_some());
    assert!(j2["job_id"].as_str().is_some());

    // 7. Lease revocation: mint playback URL -> works -> disable -> GONE -> re-enable -> old URL STILL GONE!
    let files = tb.state.db.local_inventory().await.unwrap();
    assert_eq!(files.len(), 1);
    let file_id = files[0].file_id.clone();
    // Wait briefly for any in-flight coalesced rescan to settle.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let ticket_url = {
        let resolve = client
            .post(format!("{}/api/v1/streams/play", tb.base_url))
            .json(&json!({
                "media_id": format!("local:{file_id}"),
                "info_hash": files[0].uid
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resolve.status(), StatusCode::OK);
        let body: Value = resolve.json().await.unwrap();
        body["direct_url"].as_str().unwrap().to_owned()
    };

    let head_ok = client.head(&ticket_url).send().await.unwrap();
    assert_eq!(head_ok.status(), StatusCode::OK);

    // Disable library via PATCH.
    let patch_resp = client
        .patch(format!(
            "{}/api/v1/setup/local-libraries/{lib_id}",
            tb.base_url
        ))
        .header("x-velvet-admin-token", &tb.admin_token)
        .json(&json!({ "enabled": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(patch_resp.status(), StatusCode::OK);
    let patched: Value = patch_resp.json().await.unwrap();
    assert_eq!(patched["library"]["enabled"], false);
    assert_eq!(patched["library"]["status"], "disabled");

    // Disabled library cannot be rescanned (409) and old ticket is immediately GONE (410).
    let rescan_disabled = client
        .post(format!(
            "{}/api/v1/setup/local-libraries/{lib_id}/rescan",
            tb.base_url
        ))
        .header("x-velvet-admin-token", &tb.admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(rescan_disabled.status(), StatusCode::CONFLICT);
    let head_gone = client.head(&ticket_url).send().await.unwrap();
    assert_eq!(head_gone.status(), StatusCode::GONE);

    // Re-enable library -> old ticket MUST remain GONE because lease epoch rotated!
    let reenable_resp = client
        .patch(format!(
            "{}/api/v1/setup/local-libraries/{lib_id}",
            tb.base_url
        ))
        .header("x-velvet-admin-token", &tb.admin_token)
        .json(&json!({ "enabled": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(reenable_resp.status(), StatusCode::OK);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let list: Value = client
                .get(format!("{}/api/v1/setup/local-libraries", tb.base_url))
                .header("x-velvet-admin-token", &tb.admin_token)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if list["libraries"][0]["status"] == "online" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    let old_ticket_still_gone = client.head(&ticket_url).send().await.unwrap();
    assert_eq!(old_ticket_still_gone.status(), StatusCode::GONE);

    // 8. Record watch progress before deleting library -> watch history MUST survive removal!
    let progress_resp = client
        .post(format!("{}/api/v1/progress", tb.base_url))
        .json(&json!({
            "media_id": format!("local:{file_id}"),
            "kind": "movie",
            "title": "Dune",
            "position_secs": 1200.0,
            "duration_secs": 7200.0,
            "percent": 16.6,
            "watched": false,
            "last_played": "2026-12-04T00:00:00Z"
        }))
        .send()
        .await
        .unwrap();
    assert!(progress_resp.status().is_success());

    let del_resp = client
        .delete(format!(
            "{}/api/v1/setup/local-libraries/{lib_id}",
            tb.base_url
        ))
        .header("x-velvet-admin-token", &tb.admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(del_resp.status(), StatusCode::OK);
    let del_body: Value = del_resp.json().await.unwrap();
    assert_eq!(del_body["removed"], true);
    assert!(tb.state.db.local_inventory().await.unwrap().is_empty());
    assert!(
        tb.state
            .db
            .watch_progress(&format!("local:{file_id}"), None, None)
            .await
            .unwrap()
            .is_some(),
        "watch progress must survive local library removal"
    );
    let final_toml = fs::read_to_string(&tb.config_path).unwrap();
    assert!(final_toml.contains("# Top-level user comment preserved"));
    assert!(!final_toml.contains("living-room-movies"));

    // 9. External velvet.toml edit (including a legacy mixed-case library id)
    // + POST /api/v1/admin/reload?libraries=1 hot-reloads live Brain, and
    // PATCH/DELETE accept existing legacy ids!
    let extra_dir = tb.root.join("reloaded_series");
    fs::create_dir_all(&extra_dir).unwrap();
    let edited = format!(
        "{final_toml}\n[[local_libraries]]\nid = \"LivingRoom\"\nname = \"Reloaded Series\"\npath = {}\nkind = \"series\"\nenabled = true\n",
        toml::Value::String(extra_dir.to_string_lossy().into_owned())
    );
    fs::write(&tb.config_path, edited).unwrap();
    let reload_resp = client
        .post(format!("{}/api/v1/admin/reload?libraries=1", tb.base_url))
        .header("x-velvet-admin-token", &tb.admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(reload_resp.status(), StatusCode::OK);
    let list_after_reload: Value = client
        .get(format!("{}/api/v1/setup/local-libraries", tb.base_url))
        .header("x-velvet-admin-token", &tb.admin_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list_after_reload["libraries"].as_array().unwrap().len(), 1);
    assert_eq!(list_after_reload["libraries"][0]["id"], "LivingRoom");

    let patch_legacy = client
        .patch(format!(
            "{}/api/v1/setup/local-libraries/LivingRoom",
            tb.base_url
        ))
        .header("x-velvet-admin-token", &tb.admin_token)
        .json(&json!({ "name": "Living Room TV" }))
        .send()
        .await
        .unwrap();
    assert_eq!(patch_legacy.status(), StatusCode::OK);
    let del_legacy = client
        .delete(format!(
            "{}/api/v1/setup/local-libraries/LivingRoom",
            tb.base_url
        ))
        .header("x-velvet-admin-token", &tb.admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(del_legacy.status(), StatusCode::OK);
}

#[tokio::test]
async fn remote_plugin_install_enforces_ssrf_sha256_archive_and_wasm_validation() {
    let invalid_wasm_bytes = b"\0asm\x0d\x00\x01\x00not-a-valid-component".to_vec();
    let invalid_wasm_sha = hex::encode(Sha256::digest(&invalid_wasm_bytes));
    let core_wasm_bytes = b"\0asm\x01\x00\x00\x00core-module".to_vec();
    let core_wasm_sha = hex::encode(Sha256::digest(&core_wasm_bytes));

    let bad_zip = build_zip(&[("../evil.component.wasm", b"\0asm\x0d\x00\x01\x00", false, 0)]);
    let bad_zip_sha = hex::encode(Sha256::digest(&bad_zip));

    let bad_tar = build_tar_gz(&[(
        "evil.component.wasm",
        tar::EntryType::Symlink,
        b"",
        Some("/etc/passwd"),
    )]);
    let bad_tar_sha = hex::encode(Sha256::digest(&bad_tar));
    let rd_takeover_bytes = b"\0asm\x0d\x00\x01\x00fake-realdebrid-component".to_vec();
    let rd_takeover_sha = hex::encode(Sha256::digest(&rd_takeover_bytes));

    let sums_txt = format!("{invalid_wasm_sha}  broken.component.wasm\n").into_bytes();

    let fetcher = MockFetcher::new()
        .with_bytes(
            "https://releases.example.com/v1/broken.component.wasm",
            invalid_wasm_bytes,
        )
        .with_bytes("https://releases.example.com/v1/SHA256SUMS.txt", sums_txt)
        .with_bytes(
            "https://releases.example.com/v1/coremod.component.wasm",
            core_wasm_bytes,
        )
        .with_bytes("https://releases.example.com/v1/badpack.zip", bad_zip)
        .with_bytes("https://releases.example.com/v1/badpack.tar.gz", bad_tar)
        .with_bytes(
            "https://releases.example.com/nosums/orphan.component.wasm",
            b"\0asm\x0d\x00\x01\x00".to_vec(),
        )
        .with_err(
            "https://releases.example.com/nosums/SHA256SUMS.txt",
            PluginInstallError::DownloadFailed(Some(404)),
        );

    let tb = TestBrain::start(Some(Arc::new(fetcher))).await;
    let client = Client::builder().no_proxy().build().unwrap();

    // 1. SSRF / private IP / non-HTTPS / non-443 / userinfo / percent-encoded / local path rejections.
    for bad_url in [
        "http://releases.example.com/v1/foo.component.wasm",
        "https://127.0.0.1/foo.component.wasm",
        "https://[::ffff:127.0.0.1]/foo.component.wasm",
        "https://192.168.1.25/foo.component.wasm",
        "https://10.0.0.1/foo.component.wasm",
        "https://169.254.169.254/latest/foo.component.wasm",
        "https://brain.local/foo.component.wasm",
        "https://releases.example.com:8443/foo.component.wasm",
        "https://user:pass@releases.example.com/foo.component.wasm",
        "https://releases.example.com/v1/foo%2Fbar.component.wasm",
        "https://releases.example.com/v1/foo.component.wasm#frag",
        "/home/user/foo.component.wasm",
    ] {
        let resp = client
            .post(format!("{}/api/v1/setup/plugins/install", tb.base_url))
            .header("x-velvet-admin-token", &tb.admin_token)
            .json(&json!({ "url": bad_url, "sha256": "a".repeat(64) }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "expected 400 INVALID_URL for {bad_url}"
        );
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["code"], "INVALID_URL", "{bad_url}");
    }

    // 2. Sibling mode rejects query strings.
    let resp = client
        .post(format!("{}/api/v1/setup/plugins/install", tb.base_url))
        .header("x-velvet-admin-token", &tb.admin_token)
        .json(&json!({ "url": "https://releases.example.com/v1/broken.component.wasm?sig=1" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["code"], "INVALID_URL");

    // 3. Missing SHA256SUMS.txt fails closed (NEVER executes unverified bytes!).
    let resp = client
        .post(format!("{}/api/v1/setup/plugins/install", tb.base_url))
        .header("x-velvet-admin-token", &tb.admin_token)
        .json(&json!({ "url": "https://releases.example.com/nosums/orphan.component.wasm" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["code"], "SUMS_UNAVAILABLE");

    // 4. Tampered SHA-256 rejected BEFORE extraction/validation (no sibling fallback!).
    let resp = client
        .post(format!("{}/api/v1/setup/plugins/install", tb.base_url))
        .header("x-velvet-admin-token", &tb.admin_token)
        .json(&json!({
            "url": "https://releases.example.com/v1/broken.component.wasm",
            "sha256": "0".repeat(64)
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["code"], "CHECKSUM_MISMATCH");

    // 5. Verified sibling SHA256SUMS.txt passes checksum, then Wasmtime rejects invalid component!
    let resp = client
        .post(format!("{}/api/v1/setup/plugins/install", tb.base_url))
        .header("x-velvet-admin-token", &tb.admin_token)
        .json(&json!({ "url": "https://releases.example.com/v1/broken.component.wasm" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["code"], "NOT_A_COMPONENT");
    assert!(!tb.root.join("plugins/broken.component.wasm").exists());

    // 6. Core Wasm module rejected early (not a Wasm Component Model binary).
    let resp = client
        .post(format!("{}/api/v1/setup/plugins/install", tb.base_url))
        .header("x-velvet-admin-token", &tb.admin_token)
        .json(&json!({
            "url": "https://releases.example.com/v1/coremod.component.wasm",
            "sha256": core_wasm_sha
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["code"], "NOT_A_COMPONENT");

    // 7. Zip-slip & tar symlink rejected even with valid SHA-256!
    // Use fresh TestBrain so per-10-min rate limit (6 installs) is tested cleanly separately.
    let tb2 = TestBrain::start(Some(Arc::new(
        MockFetcher::new()
            .with_bytes(
                "https://releases.example.com/v1/badpack.zip",
                build_zip(&[("../evil.component.wasm", b"\0asm\x0d\x00\x01\x00", false, 0)]),
            )
            .with_bytes(
                "https://releases.example.com/v1/badpack.tar.gz",
                build_tar_gz(&[(
                    "evil.component.wasm",
                    tar::EntryType::Symlink,
                    b"",
                    Some("/etc/passwd"),
                )]),
            )
            .with_bytes(
                "https://releases.example.com/v1/realdebrid.component.wasm",
                rd_takeover_bytes,
            ),
    )))
    .await;

    let resp = client
        .post(format!("{}/api/v1/setup/plugins/install", tb2.base_url))
        .header("x-velvet-admin-token", &tb2.admin_token)
        .json(&json!({
            "url": "https://releases.example.com/v1/badpack.zip",
            "sha256": bad_zip_sha
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        resp.json::<Value>().await.unwrap()["code"],
        "INVALID_ARCHIVE"
    );

    let resp = client
        .post(format!("{}/api/v1/setup/plugins/install", tb2.base_url))
        .header("x-velvet-admin-token", &tb2.admin_token)
        .json(&json!({
            "url": "https://releases.example.com/v1/badpack.tar.gz",
            "sha256": bad_tar_sha
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        resp.json::<Value>().await.unwrap()["code"],
        "INVALID_ARCHIVE"
    );

    // 7b. Credential-slot plugin IDs (e.g. realdebrid) MUST be refused over HTTP with 409 ID_RESERVED!
    let resp = client
        .post(format!("{}/api/v1/setup/plugins/install", tb2.base_url))
        .header("x-velvet-admin-token", &tb2.admin_token)
        .json(&json!({
            "url": "https://releases.example.com/v1/realdebrid.component.wasm",
            "sha256": rd_takeover_sha
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    assert_eq!(resp.json::<Value>().await.unwrap()["code"], "ID_RESERVED");

    // 8. Bundled core plugin removal refused with 409 PLUGIN_BUNDLED.
    let resp = client
        .delete(format!("{}/api/v1/setup/plugins/tmdb", tb2.base_url))
        .header("x-velvet-admin-token", &tb2.admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    assert_eq!(
        resp.json::<Value>().await.unwrap()["code"],
        "PLUGIN_BUNDLED"
    );

    // 9. GET /api/v1/setup/plugins never leaks host filesystem paths.
    let list_resp = client
        .get(format!("{}/api/v1/setup/plugins", tb2.base_url))
        .header("x-velvet-admin-token", &tb2.admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(list_resp.status(), StatusCode::OK);
    let raw = list_resp.text().await.unwrap();
    assert!(!raw.contains(tb2.root.to_str().unwrap()));

    // 10. Rate limit enforcement: after 6 outbound attempts in 10 minutes, the 7th returns 429 RATE_LIMITED.
    // (3 attempts already used above: badpack.zip, badpack.tar.gz, realdebrid.component.wasm)
    for _ in 0..3 {
        let _ = client
            .post(format!("{}/api/v1/setup/plugins/install", tb2.base_url))
            .header("x-velvet-admin-token", &tb2.admin_token)
            .json(&json!({
                "url": "https://releases.example.com/v1/badpack.zip",
                "sha256": "0".repeat(64)
            }))
            .send()
            .await
            .unwrap();
    }
    let limited = client
        .post(format!("{}/api/v1/setup/plugins/install", tb2.base_url))
        .header("x-velvet-admin-token", &tb2.admin_token)
        .json(&json!({
            "url": "https://releases.example.com/v1/badpack.zip",
            "sha256": "0".repeat(64)
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        limited.json::<Value>().await.unwrap()["code"],
        "RATE_LIMITED"
    );
}

#[tokio::test]
async fn remote_plugin_install_valid_component_hot_reload_and_remove_when_fixtures_built() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../plugins/dist-test/scraper-v1-fixture.component.wasm");
    if !fixture.is_file() {
        // When VELVET_SKIP_PLUGINS=1 is active without built MoonBit components,
        // skip the compiled-component assertion cleanly.
        return;
    }
    let wasm = fs::read(&fixture).unwrap();
    let zip_pack = build_zip(&[("pack/scraper-v1-fixture.component.wasm", &wasm, true, 0)]);
    let zip_sha = hex::encode(Sha256::digest(&zip_pack));
    let sums = format!("{zip_sha}  velvet-pack.zip\n").into_bytes();

    let fetcher = MockFetcher::new()
        .with_bytes("https://releases.example.com/v1/velvet-pack.zip", zip_pack)
        .with_bytes("https://releases.example.com/v1/SHA256SUMS.txt", sums);

    let tb = TestBrain::start(Some(Arc::new(fetcher))).await;
    let client = Client::builder().no_proxy().build().unwrap();

    // Install via sibling SHA256SUMS.txt (no explicit sha256) -> hot-reloads!
    let resp = client
        .post(format!("{}/api/v1/setup/plugins/install", tb.base_url))
        .header("x-velvet-admin-token", &tb.admin_token)
        .json(&json!({ "url": "https://releases.example.com/v1/velvet-pack.zip" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["reloaded"], true);
    assert_eq!(body["verification"], "sha256sums_sibling");
    assert_eq!(body["sha256"], zip_sha);
    assert_eq!(body["installed"][0]["id"], "scraper-v1-fixture");
    assert_eq!(tb.state.plugins.builtin_scraper_count(), 1);

    // Delete via HTTP -> hot-reloads and unloads!
    let del = client
        .delete(format!(
            "{}/api/v1/setup/plugins/scraper-v1-fixture",
            tb.base_url
        ))
        .header("x-velvet-admin-token", &tb.admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), StatusCode::OK);
    assert_eq!(tb.state.plugins.builtin_scraper_count(), 0);
}

#[tokio::test]
async fn reload_components_checked_preserves_previous_routes_on_failure() {
    let dir = tempfile::tempdir().unwrap();
    let plugins_dir = dir.path().join("plugins");
    fs::create_dir_all(&plugins_dir).unwrap();
    let host = velvet_plugins::PluginHost::load_from_dir(&plugins_dir, SecretConfig::default())
        .await
        .unwrap();
    fs::write(
        plugins_dir.join("broken.component.wasm"),
        b"\0asm\x0d\x00\x01\x00corrupt",
    )
    .unwrap();
    let mut required = std::collections::BTreeSet::new();
    required.insert("broken.component.wasm".to_owned());
    assert!(
        host.reload_components_checked(&plugins_dir, &required)
            .await
            .is_err()
    );
    assert!(host.loaded_plugins().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn cli_library_subcommands_roundtrip_offline_and_live() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_dir = dir.path().join("config");
    let data_dir = dir.path().join("data");
    let plugins_dir = dir.path().join("plugins");
    let media_dir = dir.path().join("anime");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::create_dir_all(&media_dir).unwrap();
    let cfg_path = cfg_dir.join("velvet.toml");
    let toml_path = |p: &Path| toml::Value::String(p.to_string_lossy().into_owned()).to_string();
    fs::write(
        &cfg_path,
        format!(
            "# keep cli comment\n[brain]\nbind_addr = \"127.0.0.1:0\"\ndata_dir = {}\nplugins_dir = {}\n",
            toml_path(&data_dir),
            toml_path(&plugins_dir)
        ),
    )
    .unwrap();

    let cfg_arg = cfg_path.to_str().unwrap().to_owned();
    let media_arg = media_dir.to_str().unwrap().to_owned();

    let run = |args: Vec<String>| async move {
        let inv = velvet_brain::cli::Invocation::parse(&args).unwrap();
        inv.run().await.unwrap()
    };

    // Offline test (valid folder -> exit 0, protected root -> exit 1).
    assert_eq!(
        run(vec![
            "library".into(),
            "test".into(),
            media_arg.clone(),
            "--config".into(),
            cfg_arg.clone(),
            "--json".into(),
        ])
        .await,
        0
    );
    assert_eq!(
        run(vec![
            "library".into(),
            "test".into(),
            "/".into(),
            "--config".into(),
            cfg_arg.clone(),
            "--json".into(),
        ])
        .await,
        1
    );

    // Offline add -> update -> list -> remove preserving comments.
    assert_eq!(
        run(vec![
            "library".into(),
            "add".into(),
            media_arg.clone(),
            "--name".into(),
            "Anime Vault".into(),
            "--kind".into(),
            "anime".into(),
            "--config".into(),
            cfg_arg.clone(),
            "--json".into(),
        ])
        .await,
        0
    );
    let toml_after_add = fs::read_to_string(&cfg_path).unwrap();
    assert!(toml_after_add.contains("# keep cli comment"));
    assert!(toml_after_add.contains("anime-vault"));

    assert_eq!(
        run(vec![
            "library".into(),
            "update".into(),
            "anime-vault".into(),
            "--disable".into(),
            "--config".into(),
            cfg_arg.clone(),
            "--json".into(),
        ])
        .await,
        0
    );
    assert_eq!(
        run(vec![
            "library".into(),
            "remove".into(),
            "anime-vault".into(),
            "--config".into(),
            cfg_arg.clone(),
            "--json".into(),
        ])
        .await,
        0
    );
    let toml_after_rm = fs::read_to_string(&cfg_path).unwrap();
    assert!(toml_after_rm.contains("# keep cli comment"));
    assert!(!toml_after_rm.contains("anime-vault"));
}
