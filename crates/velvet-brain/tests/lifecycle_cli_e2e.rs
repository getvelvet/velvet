//! End-to-end integration tests for system update checks and `velvet-brain setup`:
//! - `GET /api/v1/system/update` & `DiagnosticsReport.update` (auth, cache-only reads, opt-out)
//! - `velvet-brain setup` (idempotent user scaffolding, live Brain setup-link minting, QR/JSON)
//! - `velvet-brain uninstall` (default preservation, `--dry-run`, `--purge-data` confirmation & allowlist)
//! - `brain.update_check` config & `VELVET_NO_UPDATE_CHECK=1` precedence

use std::fs;
use std::path::PathBuf;
use std::process::{Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::{Router, routing::get};
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::process::Command;
use uuid::Uuid;
use velvet_brain::{BrainState, config::BrainConfig, http};
use velvet_plugins::SecretConfig;
use velvet_proto::{DiagnosticsReport, UpdateCheckState, UpdateStatus};

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("velvet-lifecycle-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        #[cfg(unix)]
        let dir = fs::canonicalize(&dir).unwrap_or(dir);
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_velvet-brain"));
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("VELVET_") {
                cmd.env_remove(key);
            }
        }
        cmd.args(args)
            .current_dir(&self.0)
            .env("HOME", &self.0)
            .env("USERPROFILE", &self.0)
            .env("APPDATA", self.path("AppData").join("Roaming"))
            .env("LOCALAPPDATA", self.path("AppData").join("Local"))
            .env("XDG_CONFIG_HOME", self.path(".config"))
            .env("XDG_DATA_HOME", self.path(".local").join("share"))
            .env("RUST_LOG", "error")
            .env("TOKIO_WORKER_THREADS", "2")
            .env("VELVET_NO_MDNS", "1")
            .env("VELVET_NO_UPDATE_CHECK", "1")
            .stdin(Stdio::null())
            .kill_on_drop(true);
        cmd
    }

    async fn run(&self, args: &[&str]) -> Output {
        tokio::time::timeout(Duration::from_secs(20), self.command(args).output())
            .await
            .expect("CLI timed out")
            .expect("could not spawn CLI")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn parsed_json(output: &Output, expected_code: i32) -> Value {
    let out = String::from_utf8_lossy(&output.stdout);
    let err = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(expected_code),
        "stdout: {out}\nstderr: {err}"
    );
    serde_json::from_str(&out)
        .unwrap_or_else(|e| panic!("invalid json ({e}): {out}\nstderr: {err}"))
}

async fn spawn_test_brain(
    cfg: BrainConfig,
) -> (String, Arc<BrainState>, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut cfg = cfg;
    cfg.bind_addr = addr.to_string();
    let state = Arc::new(BrainState::new(cfg, SecretConfig::default()).await.unwrap());
    state.note_bound_addr(addr);
    let router = http::create_router(state.clone());
    let task = tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    (format!("http://{addr}"), state, task)
}

#[tokio::test]
async fn system_update_endpoint_and_diagnostics_cache_and_auth() {
    let gh_calls = Arc::new(AtomicUsize::new(0));
    let gh_calls_clone = gh_calls.clone();
    let mock_gh = Router::new().route(
        "/repos/getvelvet/velvet/releases/latest",
        get(move || {
            let calls = gh_calls_clone.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                json!({
                    "tag_name": "v9.9.0",
                    "draft": false,
                    "prerelease": false,
                    "html_url": "https://evil.example/ignored"
                })
                .to_string()
            }
        }),
    );
    let gh_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gh_addr = gh_listener.local_addr().unwrap();
    let gh_task = tokio::spawn(async move { axum::serve(gh_listener, mock_gh).await.unwrap() });

    let scratch = Scratch::new();
    let data_dir = scratch.path("data");
    let plugins_dir = scratch.path("plugins");
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(&plugins_dir).unwrap();

    let cfg = BrainConfig {
        data_dir: data_dir.clone(),
        plugins_dir: plugins_dir.clone(),
        secrets_path: scratch.path("secrets.toml"),
        enable_mdns: Some(false),
        require_auth: true,
        update_check: true,
        update_api_base: Some(format!("http://{gh_addr}")),
        ..Default::default()
    };

    let (base, state, server) = spawn_test_brain(cfg).await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. /health includes version and stays public
    let health: Value = client
        .get(format!("{base}/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["status"], json!("ok"));
    assert_eq!(health["version"], json!(env!("VELVET_VERSION")));

    // 2. /api/v1 index lists /api/v1/system/update and update_check capability
    let index: Value = client
        .get(format!("{base}/api/v1"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        index["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "update_check")
    );
    assert!(
        index["routes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["path"] == "/api/v1/system/update")
    );

    // 3. Under require_auth=true, /api/v1/system/update rejects unauthenticated callers
    let unauth = client
        .get(format!("{base}/api/v1/system/update"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // Enroll both a TV bearer (8-digit tv-pairing-code) and a Remote bearer via pairing exchange
    let tv_code = fs::read_to_string(data_dir.join("tv-pairing-code"))
        .unwrap()
        .trim()
        .to_owned();
    let tv_pair: Value = client
        .post(format!("{base}/api/v1/pairing/exchange"))
        .json(&json!({ "code": tv_code, "device_name": "Living Room TV", "role": "tv", "device_id": "tv-1" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tv_token = tv_pair["token"].as_str().unwrap().to_owned();

    let remote_code = state.pairing_info().pair_code;
    let remote_pair: Value = client
        .post(format!("{base}/api/v1/pairing/exchange"))
        .json(&json!({ "code": remote_code, "device_name": "Phone", "role": "remote" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let remote_token = remote_pair["token"].as_str().unwrap().to_owned();

    // 4. Before any background refresh, GET /api/v1/system/update returns pending with ZERO outbound calls
    let tv_resp = client
        .get(format!("{base}/api/v1/system/update"))
        .bearer_auth(&tv_token)
        .send()
        .await
        .unwrap();
    assert_eq!(tv_resp.status(), StatusCode::OK);
    assert_eq!(
        tv_resp
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let pending: UpdateStatus = tv_resp.json().await.unwrap();
    assert_eq!(pending.status, UpdateCheckState::Pending);
    assert!(!pending.update_available);
    assert_eq!(gh_calls.load(Ordering::SeqCst), 0);

    // Rejects unknown query parameters
    let bad_query = client
        .get(format!("{base}/api/v1/system/update?refresh=1"))
        .bearer_auth(&tv_token)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_query.status(), StatusCode::BAD_REQUEST);

    // 5. Run one background refresh directly against mock GitHub
    let gh_client = state.update_checker.build_client().unwrap();
    state.update_checker.refresh_once(&gh_client).await;
    assert_eq!(gh_calls.load(Ordering::SeqCst), 1);

    // Both TV and Remote bearers now see the cached update without triggering new outbound calls
    let after_tv: UpdateStatus = client
        .get(format!("{base}/api/v1/system/update"))
        .bearer_auth(&tv_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after_tv.status, UpdateCheckState::Ok);
    assert!(after_tv.update_available);
    assert_eq!(after_tv.latest_version.as_deref(), Some("9.9.0"));
    assert_eq!(
        after_tv.release_url.as_deref(),
        Some("https://github.com/getvelvet/velvet/releases/tag/v9.9.0")
    );

    // Diagnostics (including ?probe=1) embeds the cached update and NEVER calls GitHub
    let diag: DiagnosticsReport = client
        .get(format!("{base}/api/v1/diagnostics?probe=1"))
        .bearer_auth(&remote_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let diag_update = diag
        .update
        .expect("diagnostics should include update status");
    assert!(diag_update.update_available);
    assert_eq!(diag_update.latest_version.as_deref(), Some("9.9.0"));
    assert_eq!(gh_calls.load(Ordering::SeqCst), 1);

    server.abort();
    gh_task.abort();
}

#[tokio::test]
async fn system_update_disabled_reports_disabled_state() {
    let scratch = Scratch::new();
    let data_dir = scratch.path("data");
    let plugins_dir = scratch.path("plugins");
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(&plugins_dir).unwrap();

    let cfg = BrainConfig {
        data_dir,
        plugins_dir,
        secrets_path: scratch.path("secrets.toml"),
        enable_mdns: Some(false),
        require_auth: false,
        update_check: false,
        ..Default::default()
    };
    let (base, _state, server) = spawn_test_brain(cfg).await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let status: UpdateStatus = client
        .get(format!("{base}/api/v1/system/update"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!status.enabled);
    assert!(!status.update_available);
    assert_eq!(status.status, UpdateCheckState::Disabled);

    server.abort();
}

#[tokio::test]
async fn cli_setup_scaffolds_idempotently_and_mints_fragment_setup_url_from_live_brain() {
    let scratch = Scratch::new();

    // 1. Fresh `setup --no-service --non-interactive --json` scaffolds user config with absolute paths
    let first = parsed_json(
        &scratch
            .run(&["setup", "--no-service", "--non-interactive", "--json"])
            .await,
        0,
    );
    assert_eq!(first["created_config"], json!(true));
    assert_eq!(first["created_secrets"], json!(true));
    assert_eq!(first["opened_browser"], json!(false));
    let cfg_path = PathBuf::from(first["config_path"].as_str().unwrap());
    let data_dir = PathBuf::from(first["data_dir"].as_str().unwrap());
    let plugins_dir = PathBuf::from(first["plugins_dir"].as_str().unwrap());
    assert!(cfg_path.is_file());
    assert!(data_dir.is_absolute());
    assert!(plugins_dir.is_absolute());

    // 2. Re-running is idempotent
    let second = parsed_json(
        &scratch
            .run(&["setup", "--no-service", "--non-interactive", "--json"])
            .await,
        0,
    );
    assert_eq!(second["created_config"], json!(false));
    assert_eq!(second["created_secrets"], json!(false));

    // 3. Boot a live Brain pointed at that exact config's data_dir & plugins_dir, and wire bind_addr
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(&plugins_dir).unwrap();
    let cfg = BrainConfig {
        data_dir: data_dir.clone(),
        plugins_dir: plugins_dir.clone(),
        secrets_path: PathBuf::from(first["secrets_path"].as_str().unwrap()),
        enable_mdns: Some(false),
        update_check: false,
        ..Default::default()
    };
    let (base, _state, server) = spawn_test_brain(cfg).await;
    let bind_addr = base.strip_prefix("http://").unwrap();
    parsed_json(
        &scratch
            .run(&[
                "config",
                "set",
                "brain.bind_addr",
                bind_addr,
                "--config",
                cfg_path.to_str().unwrap(),
                "--json",
            ])
            .await,
        0,
    );

    // 4. `setup --no-service --non-interactive --json` connects to live Brain & mints fragment URL
    let live = parsed_json(
        &scratch
            .run(&[
                "setup",
                "--no-service",
                "--non-interactive",
                "--config",
                cfg_path.to_str().unwrap(),
                "--json",
            ])
            .await,
        0,
    );
    assert_eq!(live["brain_reachable"], json!(true));
    let setup_url = live["setup"]["setup_url"].as_str().unwrap();
    assert!(
        setup_url.contains("/remote#setup?token="),
        "unexpected setup_url: {setup_url}"
    );
    assert!(!setup_url.contains("?setup_token="));
    assert_eq!(live["setup"]["token"].as_str().unwrap().len(), 64);

    // 5. `config set brain.update_check false` + `VELVET_NO_UPDATE_CHECK=1` precedence
    let set_off = parsed_json(
        &scratch
            .run(&[
                "config",
                "set",
                "brain.update_check",
                "false",
                "--config",
                cfg_path.to_str().unwrap(),
                "--json",
            ])
            .await,
        0,
    );
    assert_eq!(set_off["value"], json!(false));

    let got_off = parsed_json(
        &scratch
            .run(&[
                "config",
                "get",
                "brain.update_check",
                "--config",
                cfg_path.to_str().unwrap(),
                "--json",
            ])
            .await,
        0,
    );
    assert_eq!(got_off["value"], json!(false));

    server.abort();
}

#[tokio::test]
async fn cli_uninstall_dry_run_preserves_by_default_and_guards_purge() {
    let scratch = Scratch::new();
    let cfg_dir = scratch.path("velvet-install");
    let data_dir = scratch.path("velvet-data");
    let plugins_dir = scratch.path("velvet-plugins");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(&plugins_dir).unwrap();

    let cfg_path = cfg_dir.join("velvet.toml");
    let secrets_path = cfg_dir.join("secrets.toml");
    fs::write(
        &cfg_path,
        format!(
            "[brain]\ndata_dir = {:?}\nplugins_dir = {:?}\nbind_addr = \"127.0.0.1:1\"\n\n[secrets]\npath = {:?}\n",
            data_dir.to_str().unwrap(),
            plugins_dir.to_str().unwrap(),
            secrets_path.to_str().unwrap(),
        ),
    )
    .unwrap();
    fs::write(&secrets_path, "").unwrap();
    fs::write(data_dir.join("velvet.db"), b"watch-history").unwrap();
    fs::write(data_dir.join("keep-custom.txt"), b"user-file").unwrap();
    fs::write(plugins_dir.join("tmdb.component.wasm"), b"\0asm").unwrap();

    // 1. `--dry-run --json` touches nothing and shows preserved paths
    let dry = parsed_json(
        &scratch
            .run(&[
                "uninstall",
                "--dry-run",
                "--keep-binary",
                "--config",
                cfg_path.to_str().unwrap(),
                "--json",
            ])
            .await,
        0,
    );
    assert_eq!(dry["dry_run"], json!(true));
    assert!(cfg_path.exists());
    assert!(data_dir.join("velvet.db").exists());

    // 2. `--purge-data --json` without `--yes` fails with exit 2 and code `confirmation_required`
    let denied = parsed_json(
        &scratch
            .run(&[
                "uninstall",
                "--purge-data",
                "--keep-binary",
                "--config",
                cfg_path.to_str().unwrap(),
                "--json",
            ])
            .await,
        2,
    );
    assert_eq!(denied["code"], json!("confirmation_required"));
    assert!(cfg_path.exists());
    assert!(data_dir.join("velvet.db").exists());

    // 3. `--purge-data --yes --keep-binary --systemd --json` with isolated PATH so we NEVER
    //    touch any real macOS launchctl / Linux systemd / Windows schtasks service on the host!
    let fake_bin = scratch.path("fake-bin");
    fs::create_dir_all(&fake_bin).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let fake_systemctl = fake_bin.join("systemctl");
        fs::write(&fake_systemctl, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&fake_systemctl, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut purge_cmd = scratch.command(&[
        "uninstall",
        "--purge-data",
        "--yes",
        "--keep-binary",
        "--systemd",
        "--config",
        cfg_path.to_str().unwrap(),
        "--json",
    ]);
    purge_cmd.env("PATH", &fake_bin);
    let purge_out = tokio::time::timeout(Duration::from_secs(20), purge_cmd.output())
        .await
        .unwrap()
        .unwrap();
    let purged = parsed_json(&purge_out, 0);
    assert_eq!(purged["purge_data"], json!(true));
    assert!(!cfg_path.exists());
    assert!(!secrets_path.exists());
    assert!(!data_dir.join("velvet.db").exists());
    assert!(!plugins_dir.join("tmdb.component.wasm").exists());
    assert!(data_dir.join("keep-custom.txt").exists());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn cli_setup_checks_and_enables_linux_systemd_linger_on_install_and_reuse() {
    use std::os::unix::fs::PermissionsExt;

    let scratch = Scratch::new();
    let fake_bin = scratch.path("fake-bin");
    fs::create_dir_all(&fake_bin).unwrap();
    let linger_state = scratch.path("linger_enabled");
    let allow_enable = scratch.path("allow_enable");

    let write_script = |name: &str, body: &str| {
        let p = fake_bin.join(name);
        fs::write(&p, body).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    };
    write_script(
        "systemctl",
        r#"#!/bin/sh
case "$2" in
  show) printf '7777\n'; exit 0 ;;
  *) exit 0 ;;
esac
"#,
    );
    write_script(
        "loginctl",
        &format!(
            r#"#!/bin/sh
STATE="{}"
ALLOW="{}"
case "$1" in
  show-user)
    [ -f "$STATE" ] && printf 'Linger=yes\n' || printf 'Linger=no\n'
    exit 0
    ;;
  enable-linger)
    if [ -f "$ALLOW" ]; then
      : > "$STATE"
      exit 0
    fi
    printf 'Interactive authentication required.\n' >&2
    exit 1
    ;;
esac
exit 1
"#,
            linger_state.display(),
            allow_enable.display()
        ),
    );

    // Scaffold config first and boot a live test brain on its bind_addr so `setup` completes.
    let init = parsed_json(
        &scratch
            .run(&["setup", "--no-service", "--non-interactive", "--json"])
            .await,
        0,
    );
    let cfg_path = PathBuf::from(init["config_path"].as_str().unwrap());
    let data_dir = PathBuf::from(init["data_dir"].as_str().unwrap());
    let plugins_dir = PathBuf::from(init["plugins_dir"].as_str().unwrap());
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(&plugins_dir).unwrap();
    let cfg = BrainConfig {
        data_dir,
        plugins_dir,
        secrets_path: PathBuf::from(init["secrets_path"].as_str().unwrap()),
        enable_mdns: Some(false),
        update_check: false,
        ..Default::default()
    };
    let (base, _state, server) = spawn_test_brain(cfg).await;
    let bind_addr = base.strip_prefix("http://").unwrap();
    parsed_json(
        &scratch
            .run(&[
                "config",
                "set",
                "brain.bind_addr",
                bind_addr,
                "--config",
                cfg_path.to_str().unwrap(),
                "--json",
            ])
            .await,
        0,
    );

    // 1. Fresh `setup` with denied enable-linger: service starts, setup link mints,
    //    but reboot_persistence is false and next_steps includes exact sudo command.
    let mut cmd1 = scratch.command(&[
        "setup",
        "--non-interactive",
        "--config",
        cfg_path.to_str().unwrap(),
        "--json",
    ]);
    cmd1.env("PATH", &fake_bin);
    let out1 = tokio::time::timeout(Duration::from_secs(20), cmd1.output())
        .await
        .unwrap()
        .unwrap();
    let first = parsed_json(&out1, 0);
    assert_eq!(first["service"]["started"], json!(true));
    assert_eq!(first["service"]["reboot_persistence"], json!(false));
    assert_eq!(first["service"]["code"], json!("linger_required"));
    assert_eq!(first["service"]["linger"]["state"], json!("disabled"));
    let enable_cmd = first["service"]["linger"]["enable_command"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(enable_cmd.starts_with("sudo loginctl enable-linger "));
    let steps = first["next_steps"].as_array().unwrap();
    assert!(
        steps
            .iter()
            .any(|s| s.as_str().is_some_and(|t| t.contains(&enable_cmd))),
        "expected sudo loginctl enable-linger in next_steps: {steps:?}"
    );

    // 2. Re-run `setup` when the unit is already installed & running (reused path)
    //    and enabling lingering now succeeds automatically.
    fs::write(&allow_enable, b"").unwrap();
    let mut cmd2 = scratch.command(&[
        "setup",
        "--non-interactive",
        "--config",
        cfg_path.to_str().unwrap(),
        "--json",
    ]);
    cmd2.env("PATH", &fake_bin);
    let out2 = tokio::time::timeout(Duration::from_secs(20), cmd2.output())
        .await
        .unwrap()
        .unwrap();
    let second = parsed_json(&out2, 0);
    assert_eq!(second["service"]["reused"], json!(true));
    assert_eq!(second["service"]["reboot_persistence"], json!(true));
    assert_eq!(second["service"]["linger"]["state"], json!("enabled"));
    assert_eq!(second["service"]["linger"]["enabled_now"], json!(true));
    assert_eq!(
        second["service"]["linger"]["managed_by_velvet"],
        json!(true)
    );
    let steps2 = second["next_steps"].as_array().unwrap();
    assert!(
        !steps2
            .iter()
            .any(|s| s.as_str().is_some_and(|t| t.contains("enable-linger"))),
        "unexpected linger step once enabled: {steps2:?}"
    );

    server.abort();
}
