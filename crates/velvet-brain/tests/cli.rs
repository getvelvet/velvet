use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::extract::RawQuery;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, patch, post};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use uuid::Uuid;

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("velvet-cli-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        // On macOS, /var is a symlink to /private/var; canonicalize so dir matches child `current_dir()`.
        // Avoid `canonicalize` on Windows where it adds a `\\?\` verbatim prefix.
        #[cfg(unix)]
        let dir = fs::canonicalize(&dir).unwrap_or(dir);
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_velvet-brain"));
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("VELVET_") {
                command.env_remove(key);
            }
        }
        command
            .args(args)
            .current_dir(&self.0)
            .env("HOME", &self.0)
            .env("USERPROFILE", &self.0)
            .env("APPDATA", self.path("AppData").join("Roaming"))
            .env("LOCALAPPDATA", self.path("AppData").join("Local"))
            .env("USERDOMAIN", "TESTPC")
            .env("USERNAME", "tester")
            .env("XDG_CONFIG_HOME", self.path(".config"))
            .env("XDG_DATA_HOME", self.path(".local").join("share"))
            .env("RUST_LOG", "error")
            .env("TOKIO_WORKER_THREADS", "2")
            .env("VELVET_NO_MDNS", "1")
            .env("VELVET_TEST_AUTH_POLL_SCALE_MS", "50")
            .stdin(Stdio::null())
            .kill_on_drop(true);
        command
    }

    async fn run(&self, args: &[&str]) -> Output {
        tokio::time::timeout(Duration::from_secs(20), self.command(args).output())
            .await
            .expect("CLI timed out")
            .expect("could not start CLI")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn parsed(output: &Output, code: i32) -> Value {
    let out = String::from_utf8_lossy(&output.stdout);
    let err = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(code),
        "stdout: {out}\nstderr: {err}"
    );
    let value = serde_json::from_str::<Value>(&out)
        .unwrap_or_else(|error| panic!("{error}: stdout: {out}\nstderr: {err}"));
    assert!(value.is_object());
    value
}

struct Mock {
    url: String,
    task: tokio::task::JoinHandle<()>,
}

impl Mock {
    async fn serve(router: Router) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { url, task }
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn mcp_tool(command: &mut Command, name: &str) -> Value {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name}});
    child
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    let output = tokio::time::timeout(Duration::from_secs(10), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    parsed(&output, 0)["result"].clone()
}

#[tokio::test]
async fn credentialed_clients_ignore_cwd_config_unless_requested() {
    let dir = Scratch::new();
    let mut servers = Vec::new();
    for name in ["user", "cwd"] {
        servers.push(
            Mock::serve(Router::new().route(
                "/api/v1/setup/local-libraries",
                get(move || async move { Json(json!({"libraries":[{"id":name}]})) }),
            ))
            .await,
        );
    }
    #[cfg(unix)]
    let user_config = dir.path(".config/velvet/velvet.toml");
    #[cfg(windows)]
    let user_config = dir.path("AppData/Roaming/Velvet/velvet.toml");
    fs::create_dir_all(user_config.parent().unwrap()).unwrap();
    for (path, server) in [
        (&user_config, &servers[0]),
        (&dir.path("velvet.toml"), &servers[1]),
    ] {
        fs::write(
            path,
            format!(
                "[brain]\nbind_addr='{}'\n",
                server.url.trim_start_matches("http://")
            ),
        )
        .unwrap();
    }

    for (options, expected) in [(&[][..], "user"), (&["--config", "velvet.toml"][..], "cwd")] {
        let mut args = vec!["library", "list", "--json"];
        args.extend_from_slice(options);
        let output = dir.run(&args).await;
        assert_eq!(parsed(&output, 0)["libraries"][0]["id"], expected);
        let mut args = vec!["mcp"];
        args.extend_from_slice(options);
        let output = mcp_tool(&mut dir.command(&args), "velvet_list_local_libraries").await;
        assert_eq!(output["structuredContent"]["libraries"][0]["id"], expected);
    }
}

#[tokio::test]
async fn library_nfo_precedence_is_set_reported_and_validated_offline() {
    let dir = Scratch::new();
    // Libraries are refused in some temporary directories, like the one in
    // `AppData` on Windows, so use Cargo's. macOS keeps the system's, as the
    // library unit tests do.
    let media = if cfg!(target_os = "macos") {
        tempfile::tempdir()
    } else {
        tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR"))
    }
    .unwrap();
    let films = media.path();
    let config = dir.path("velvet.toml");
    // Nothing listens there, so every command edits the file.
    fs::write(&config, "[brain]\nbind_addr = '127.0.0.1:1'\n").unwrap();
    let (films, config) = (films.to_str().unwrap(), config.to_str().unwrap());
    let run = async |args: &[&str]| {
        let args = [&["library"], args, &["--config", config]].concat();
        dir.run(&args).await
    };
    let add = ["add", films, "--kind", "movies", "--json", "--name"];
    let listed = async |id: &str| {
        let list = parsed(&run(&["list", "--json"]).await, 0);
        let libraries = list["libraries"].as_array().unwrap();
        let library = libraries.iter().find(|library| library["id"] == id);
        library.unwrap()["nfo_precedence"].clone()
    };

    let added = parsed(&run(&[&add[..], &["plain"]].concat()).await, 0);
    assert_eq!(added["library"]["nfo_precedence"], "fallback");
    assert_eq!(listed("plain").await, "fallback");
    parsed(&run(&["remove", "plain", "--json"]).await, 0);

    let flag = "--nfo-precedence";
    let added = parsed(
        &run(&[&add[..], &["films", flag, "prefer-nfo"]].concat()).await,
        0,
    );
    assert_eq!(added["library"]["nfo_precedence"], "prefer_nfo");
    let stored = || fs::read_to_string(config).unwrap();
    assert!(stored().contains("nfo_precedence = \"prefer_nfo\""));
    for (value, expected) in [
        ("fallback", "fallback"),
        ("prefer_nfo", "prefer_nfo"),
        ("fallback", "fallback"),
        ("prefer-nfo", "prefer_nfo"),
    ] {
        let updated = parsed(&run(&["update", "films", flag, value, "--json"]).await, 0);
        assert_eq!(updated["library"]["nfo_precedence"], expected);
        assert_eq!(listed("films").await, expected);
    }
    // A change to something else leaves it alone.
    let renamed = run(&["update", "films", "--name", "Films", "--json"]).await;
    assert_eq!(
        parsed(&renamed, 0)["library"]["nfo_precedence"],
        "prefer_nfo"
    );
    let human = run(&["list"]).await;
    assert!(String::from_utf8_lossy(&human.stdout).contains("[nfo: prefer_nfo]"));

    let before = stored();
    for args in [
        &[&add[..], &["other", flag, "nfo"]].concat()[..],
        &["update", "films", flag, "--json"],
        &["test", films, flag, "fallback", "--json"],
    ] {
        assert_eq!(parsed(&run(args).await, 2)["code"], "usage_error");
    }
    let error = parsed(&run(&["update", "films", flag, "tmdb", "--json"]).await, 2);
    let message = error["error"].as_str().unwrap();
    assert!(message.contains("--nfo-precedence must be fallback or prefer-nfo"));
    assert_eq!(stored(), before);
}

#[tokio::test]
async fn library_videos_kind_and_own_tab_are_set_and_reported_offline() {
    let dir = Scratch::new();
    // See `library_nfo_precedence_is_set_reported_and_validated_offline`.
    let media = if cfg!(target_os = "macos") {
        tempfile::tempdir()
    } else {
        tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR"))
    }
    .unwrap();
    let config = dir.path("velvet.toml");
    fs::write(&config, "[brain]\nbind_addr = '127.0.0.1:1'\n").unwrap();
    let (clips, config) = (media.path().to_str().unwrap(), config.to_str().unwrap());
    let run = async |args: &[&str]| {
        let args = [&["library"], args, &["--config", config]].concat();
        dir.run(&args).await
    };
    let stored = || fs::read_to_string(config).unwrap();
    let add = [
        "add", clips, "--kind", "videos", "--name", "clips", "--json",
    ];
    let added = parsed(&run(&[&add[..], &["--own-tab"]].concat()).await, 0);
    assert_eq!(added["library"]["kind"], "videos");
    assert_eq!(added["library"]["own_tab"], true);
    assert!(stored().contains("own_tab = true"));
    let human = run(&["list"]).await;
    assert!(String::from_utf8_lossy(&human.stdout).contains("  [own tab]"));
    for (args, expected) in [
        (&["--name", "Clips"][..], true),
        (&["--no-own-tab"], false),
        (&["--own-tab"], true),
    ] {
        let args = [&["update", "clips"], args, &["--json"]].concat();
        let updated = parsed(&run(&args).await, 0);
        assert_eq!(updated["library"]["own_tab"], expected, "{args:?}");
        assert_eq!(stored().contains("own_tab"), expected, "{args:?}");
    }
    let both = ["update", "clips", "--own-tab", "--no-own-tab", "--json"];
    assert_eq!(parsed(&run(&both).await, 2)["code"], "usage_error");
}

#[tokio::test]
async fn library_nfo_precedence_reaches_a_running_brain_only_when_asked_for() {
    let dir = Scratch::new();
    // Older Brains refuse keys they don't know.
    let echo = |Json(body): Json<Value>| async move {
        Json(json!({"library": {"id": "films"}, "sent": body.get("nfo_precedence")}))
    };
    let route = "/api/v1/setup/local-libraries";
    let server = Mock::serve(
        Router::new()
            .route(route, post(echo))
            .route(&format!("{route}/films"), patch(echo)),
    )
    .await;
    let add = &["add", "/films", "--name", "Films", "--kind", "movies"][..];
    let update = &["update", "films", "--enable"][..];
    for (command, value, sent) in [
        (add, None, Value::Null),
        (add, Some("prefer-nfo"), json!("prefer_nfo")),
        (update, None, Value::Null),
        (update, Some("prefer-nfo"), json!("prefer_nfo")),
        (update, Some("fallback"), json!("fallback")),
    ] {
        let mut args = vec!["library"];
        args.extend_from_slice(command);
        args.extend(value.into_iter().flat_map(|v| ["--nfo-precedence", v]));
        args.extend(["--brain", &server.url, "--json"]);
        assert_eq!(parsed(&dir.run(&args).await, 0)["sent"], sent, "{args:?}");
    }
}

#[tokio::test]
async fn cli_and_mcp_send_ambient_credentials_only_to_the_selected_origin() {
    let dir = Scratch::new();
    let server = Mock::serve(Router::new().route(
        "/api/v1/setup/local-libraries",
        get(|headers: HeaderMap| async move {
            Json(json!({"sent":[
                headers.contains_key("authorization"),
                headers.contains_key("x-velvet-admin-token"),
                headers.contains_key("x-velvet-setup-token"),
            ]}))
        }),
    ))
    .await;
    let configure = |command: &mut Command, configured: Option<&str>| {
        command
            .env("VELVET_ADMIN_TOKEN", "test-admin")
            .env("VELVET_SETUP_TOKEN", "test-setup")
            .env("VELVET_BEARER_TOKEN", "test-bearer");
        if let Some(url) = configured {
            command.env("VELVET_BRAIN_URL", url);
        }
    };
    let matching_origin = format!("{}/prefix", server.url);
    for (configured, expected) in [
        (None, true),
        (Some(matching_origin.as_str()), true),
        (Some("https://brain.example"), false),
    ] {
        let mut cmd = dir.command(&["library", "list", "--brain", &server.url, "--json"]);
        configure(&mut cmd, configured);
        let output = cmd.output().await.unwrap();
        assert_eq!(parsed(&output, 0)["sent"], json!(vec![expected; 3]));
        let mut cmd = dir.command(&["mcp", "--brain", &server.url]);
        configure(&mut cmd, configured);
        let result = mcp_tool(&mut cmd, "velvet_list_local_libraries").await;
        assert_eq!(
            result["structuredContent"]["sent"],
            json!(vec![expected; 3])
        );
    }

    let output = dir
        .command(&["library", "list", "--json"])
        .env("VELVET_BRAIN_URL", &server.url)
        .env("VELVET_SETUP_TOKEN", "test-setup")
        .output()
        .await
        .unwrap();
    assert_eq!(parsed(&output, 0)["sent"], json!([false, false, true]));
}

#[tokio::test]
async fn trakt_client_secret_requires_loopback_even_over_https() {
    let dir = Scratch::new();
    for scheme in ["http", "https"] {
        let target = format!("{scheme}://brain.invalid");
        let output = dir
            .command(&["auth", "trakt", "--brain", &target, "--no-wait", "--json"])
            .env("VELVET_BRAIN_URL", &target)
            .env("VELVET_TRAKT_CLIENT_SECRET", "private-test-value")
            .output()
            .await
            .unwrap();
        let receipt = parsed(&output, 1);
        assert!(
            receipt["error"]
                .as_str()
                .unwrap()
                .contains("Configure the Trakt client secret on the Brain host")
        );
        assert!(!receipt.to_string().contains("private-test-value"));
    }
}

#[tokio::test]
async fn tv_profile_patches_the_device_and_preserves_brain_errors() {
    use axum::extract::Path as RoutePath;
    use axum::response::IntoResponse;
    use velvet_proto::{AudioOutputProfile, DeviceProfile, DeviceProfilePatchRequest};

    let dir = Scratch::new();
    let server = Mock::serve(Router::new().route("/prefix/api/v1/devices/{device_id}/profile", post(|RoutePath(id): RoutePath<String>, Json(patch): Json<DeviceProfilePatchRequest>| async move {
        match id.as_str() {
            "den #1" => {
                assert_eq!(patch.name.as_deref(), Some("Den TV"));
                assert_eq!(patch.audio_output, Some(AudioOutputProfile::OpticalSpdif));
                assert_eq!(patch.max_bitrate_mbps, Some(60));
                let mut profile = DeviceProfile::fire_tv_aftdct31(id);
                profile.name = patch.name.unwrap();
                profile.audio_output = patch.audio_output.unwrap();
                profile.max_bitrate_mbps = patch.max_bitrate_mbps.unwrap();
                Json(profile).into_response()
            }
            "missing" => (StatusCode::NOT_FOUND, Json(json!({"code":"DEVICE_MISSING","error":"This TV is unregistered","hint":"Pair it in Settings."}))).into_response(),
            "throttled" => (StatusCode::TOO_MANY_REQUESTS, "private upstream message").into_response(),
            "oversized" => (StatusCode::FORBIDDEN, Json(json!({"code":"PRIVATE","error":"x".repeat(16 * 1024)}))).into_response(),
            _ => panic!("unexpected device ID {id}"),
        }
    }))).await;
    let base = format!("{}/prefix/", server.url);
    let output = dir
        .run(&[
            "tv",
            "profile",
            "den #1",
            "--audio-output",
            "optical_spdif",
            "--max-bitrate-mbps",
            "60",
            "--name",
            "Den TV",
            "--brain",
            &base,
            "--json",
        ])
        .await;
    let receipt = parsed(&output, 0);
    assert_eq!(receipt["device_id"], "den #1");
    assert_eq!(receipt["audio_output"], "optical_spdif");
    assert_eq!(receipt["max_bitrate_mbps"], 60);
    assert_eq!(receipt["name"], "Den TV");

    for (id, code) in [
        ("missing", "DEVICE_MISSING"),
        ("throttled", "rate_limited"),
        ("oversized", "forbidden"),
    ] {
        let output = dir
            .run(&[
                "tv",
                "profile",
                id,
                "--audio-output",
                "stereo_pcm",
                "--brain",
                &base,
                "--json",
            ])
            .await;
        let receipt = parsed(&output, 1);
        assert_eq!(receipt["code"], code);
        if id == "missing" {
            assert_eq!(
                receipt,
                json!({"code":code,"error":"This TV is unregistered","hint":"Pair it in Settings."})
            );
        }
        assert!(!receipt.to_string().contains("private upstream message"));
    }
    for id in [".", "..", "a.b", "one/two", "one\\two", "one%2ftwo"] {
        let output = dir
            .run(&[
                "tv",
                "profile",
                id,
                "--audio-output",
                "hdmi_earc",
                "--brain",
                &base,
                "--json",
            ])
            .await;
        assert!(
            parsed(&output, 2)["error"]
                .as_str()
                .unwrap()
                .contains("invalid device ID")
        );
    }
    for options in [
        &[][..],
        &["--audio-output", "surround"][..],
        &["--audio-output", "hdmi_earc", "--max-bitrate-mbps", "0"][..],
    ] {
        let mut args = vec!["tv", "profile", "den", "--brain", &base, "--json"];
        args.extend_from_slice(options);
        parsed(&dir.run(&args).await, 2);
    }
}

#[tokio::test]
async fn global_help_version_and_usage_errors() {
    let dir = Scratch::new();
    let usage = dir.run(&["--help"]).await;
    assert!(usage.status.success());
    assert!(String::from_utf8_lossy(&usage.stdout).contains("doctor"));
    assert!(parsed(&dir.run(&["--json", "-V"]).await, 0)["version"].is_string());
    let help = parsed(&dir.run(&["tv", "sideload", "--help", "--json"]).await, 0);
    assert!(help["help"].as_str().unwrap().contains("--apk"));
    for args in [
        vec!["--json", "unknown"],
        vec!["auth", "trakt", "--client-secret=my-test-secret", "--json"],
        vec!["mcp", "--token", "my-test-secret", "--json"],
        vec!["mcp", "--setup-token=my-test-secret", "--json"],
        vec!["import", "json", "-", "--token=my-test-secret", "--json"],
        vec!["service", "install", "--systemd", "--launchd", "--json"],
        vec!["tv", "sideload", "tv:0", "--json"],
        vec![
            "setup-url",
            "--brain",
            "https://my-test-secret@example.com",
            "--json",
        ],
    ] {
        let output = dir.run(&args).await;
        assert_eq!(parsed(&output, 2)["code"], "usage_error");
        assert!(!String::from_utf8_lossy(&output.stdout).contains("my-test-secret"));
    }
}

#[tokio::test]
async fn implicit_and_explicit_serve_preserve_flags_and_emit_a_startup_receipt() {
    let dir = Scratch::new();
    fs::write(
        dir.path("local.toml"),
        "[brain]\nenable_mdns=false\n[catalog]\nwarm_interval_mins=0\n",
    )
    .unwrap();
    let mut previous_admin = None;
    for prefix in [&[][..], &["serve"][..]] {
        let mut args = prefix.to_vec();
        args.extend([
            "--json",
            "--config",
            "local.toml",
            "--bind",
            "127.0.0.1:0",
            "--data-dir",
            "local-data",
            "--plugins-dir",
            "local-plugins",
            "--no-web-remote",
        ]);
        let mut command = dir.command(&args);
        let mut process = command
            .env("RUST_LOG", "velvet_brain=info")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdout = BufReader::new(process.stdout.take().unwrap()).lines();
        let receipt = tokio::time::timeout(Duration::from_secs(20), stdout.next_line())
            .await
            .expect("serve did not start")
            .unwrap()
            .expect("serve exited");
        let receipt: Value = serde_json::from_str(&receipt).unwrap();
        assert_eq!(receipt["status"], "listening");
        let bind = receipt["bind"].as_str().unwrap();
        assert!(bind.starts_with("127.0.0.1:") && !bind.ends_with(":0"));
        let remote = reqwest::get(format!("http://{bind}/remote")).await.unwrap();
        assert!(
            remote
                .text()
                .await
                .unwrap()
                .contains("The web remote is disabled")
        );
        assert!(dir.path("local-data").is_dir());
        let admin = fs::read_to_string(dir.path("local-data/admin.token")).unwrap();
        assert_eq!(admin.len(), 64);
        assert!(admin.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(Some(&admin), previous_admin.as_ref());
        previous_admin = Some(admin);
        let setup_url = fs::read_to_string(dir.path("local-data/first-run-setup.url")).unwrap();
        let setup_token = setup_url.split_once("#setup?token=").unwrap().1;
        assert_eq!(setup_token.len(), 64);
        process.kill().await.unwrap();
        assert!(stdout.next_line().await.unwrap().is_none());
        let mut logs = String::new();
        process
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut logs)
            .await
            .unwrap();
        assert!(logs.contains("first-run-setup.url"));
        assert!(!logs.contains(setup_token));
    }
}

#[tokio::test]
async fn init_scaffolds_once_concurrently_and_repairs_only_permissions() {
    let dir = Scratch::new();
    let args = ["--config", "nested/config/velvet.toml", "--json", "init"];
    let (one, two) = tokio::join!(dir.run(&args), dir.run(&args));
    let one = parsed(&one, 0);
    let two = parsed(&two, 0);
    assert_ne!(one["created_config"], two["created_config"]);
    assert_ne!(one["created_secrets"], two["created_secrets"]);
    let secrets =
        std::path::absolute(dir.path("nested").join("config").join("secrets.toml")).unwrap();
    assert_eq!(one["secrets_path"], json!(secrets));
    assert_eq!(fs::metadata(&secrets).unwrap().len(), 0);
    let config = dir.path("nested").join("config").join("velvet.toml");
    let original = fs::read_to_string(&config).unwrap();
    assert!(original.contains("Velvet Brain"));
    assert!(one["lan_url"].as_str().unwrap().starts_with("http://"));

    fs::write(&config, format!("# keep comment\n{original}")).unwrap();
    fs::write(&secrets, "tmdb_api_key = 'test-key-keep'\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&secrets, fs::Permissions::from_mode(0o644)).unwrap();
    }
    let output = dir.run(&args).await;
    let report = parsed(&output, 0);
    assert_eq!(report["created_config"], false);
    assert_eq!(report["created_secrets"], false);
    assert!(
        fs::read_to_string(config)
            .unwrap()
            .starts_with("# keep comment")
    );
    assert!(
        fs::read_to_string(&secrets)
            .unwrap()
            .contains("test-key-keep")
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("test-key-keep"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(secrets).unwrap().permissions().mode() & 0o7777,
            0o600
        );
    }
}

#[tokio::test]
async fn config_preserves_comments_and_resolves_effective_values_without_loading_secrets() {
    let dir = Scratch::new();
    fs::write(
        dir.path("velvet.toml"),
        "# file\n[brain]\nname = 'Old' # description\n\n[unknown]\nnumber = 10\n",
    )
    .unwrap();
    let secrets = "(invalid with test-key-keep";
    fs::write(dir.path("secrets.toml"), secrets).unwrap();
    let (one, two) = tokio::join!(
        dir.run(&["config", "set", "brain.name", "Living Room", "--json"]),
        dir.run(&["config", "set", "catalog.warm_interval_mins", "0", "--json"]),
    );
    assert_eq!(parsed(&one, 0)["value"], "Living Room");
    assert_eq!(parsed(&two, 0)["value"], 0);
    let stored = fs::read_to_string(dir.path("velvet.toml")).unwrap();
    assert!(stored.contains("# description") && stored.contains("[unknown]"));
    let effective = parsed(&dir.run(&["config", "get", "--json"]).await, 0);
    assert_eq!(effective["brain"]["name"], "Living Room");
    assert_eq!(effective["catalog"]["warm_interval_mins"], 0);
    assert_eq!(effective["catalog"]["adapter_sync_interval_mins"], 15);
    assert!(effective.get("unknown").is_none());
    let env = dir
        .command(&["config", "get", "brain.name", "--json"])
        .env("VELVET_BRAIN_NAME", "Override")
        .output()
        .await
        .unwrap();
    assert_eq!(
        parsed(&env, 0),
        json!({"key":"brain.name","value":"Override"})
    );
    for (key, value) in [
        ("brain.require_auth", "yes"),
        ("catalog.warm_interval_mins", "-1"),
        ("catalog.adapter_sync_interval_mins", "-1"),
        ("brain.bind_addr", "bad"),
        ("secrets.tmdb_api_key", "test-key-keep"),
    ] {
        let invalid = dir.run(&["config", "set", key, value, "--json"]).await;
        assert_eq!(parsed(&invalid, 2)["code"], "usage_error");
        assert!(!String::from_utf8_lossy(&invalid.stdout).contains("test-key-keep"));
    }
    assert_eq!(fs::read_to_string(dir.path("velvet.toml")).unwrap(), stored);
    assert_eq!(
        fs::read_to_string(dir.path("secrets.toml")).unwrap(),
        secrets
    );
}

#[tokio::test]
async fn addon_add_explains_unusable_streams_without_requesting_playback() {
    let dir = Scratch::new();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let requests = seen.clone();
    let addon = Mock::serve(Router::new().fallback(get(move |uri: axum::http::Uri| {
        requests.lock().unwrap().push(uri.path().to_string());
        async move {
            Json(match uri.path() {
                "/manifest.json" => json!({"resources":["stream"]}),
                "/stream/movie/tt0111161.json" => json!({"streams":[
                    {"nzbUrl":"SENTINEL-key","servers":["SENTINEL-login"]},
                    {"url":"https://SENTINEL-login@cdn.example.com/video"},
                    {"url":"https://other.example.com/api/v1/engine/stream/SENTINEL"}
                ]}),
                _ => panic!("unexpected addon request"),
            })
        }
    })))
    .await;
    let reserved = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = reserved.local_addr().unwrap();
    drop(reserved);
    fs::write(
        dir.path("velvet.toml"),
        format!("[brain]\nbind_addr='{address}'\n"),
    )
    .unwrap();
    let mut child = dir
        .command(&[
            "addon",
            "add",
            "aio",
            "--allow-private-network",
            "--config",
            "velvet.toml",
            "--json",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{}/manifest.json\n", addon.url).as_bytes())
        .await
        .unwrap();
    let result = child.wait_with_output().await.unwrap();
    let report = parsed(&result, 0);
    assert_eq!(report["validated"], true);
    let warnings = report["warnings"].to_string();
    for fix in [
        "AIOStreams service instead of NNTP",
        "BASE_URL",
        "Turn on AIOStreams' proxy",
    ] {
        assert!(warnings.contains(fix));
    }
    assert!(!report.to_string().contains("SENTINEL"));
    assert!(!String::from_utf8_lossy(&result.stderr).contains("SENTINEL"));
    assert_eq!(
        *seen.lock().unwrap(),
        ["/manifest.json", "/stream/movie/tt0111161.json"]
    );
    seen.lock().unwrap().clear();
    let plain = dir
        .run(&["doctor", "--config", "velvet.toml", "--json"])
        .await;
    let report = parsed(&plain, 1);
    assert_eq!(report["brain_reachable"], false);
    assert_eq!(report["addons"][0]["status"], "unchecked");
    assert!(seen.lock().unwrap().is_empty());
    let probe = dir
        .run(&["doctor", "--config", "velvet.toml", "--probe", "--json"])
        .await;
    let report = parsed(&probe, 1);
    assert_eq!(report["addons"][0]["status"], "ok");
    assert!(!report.to_string().contains("SENTINEL"));
    let steps = report["next_steps"].to_string();
    for fix in [
        "AIOStreams service instead of NNTP",
        "BASE_URL",
        "Turn on AIOStreams' proxy",
    ] {
        assert!(steps.contains(fix));
    }
    assert_eq!(
        *seen.lock().unwrap(),
        ["/manifest.json", "/stream/movie/tt0111161.json"]
    );
}

#[tokio::test]
async fn adding_the_same_addon_again_keeps_its_catalog_choices() {
    let dir = Scratch::new();
    let saved = "[addons.lists]\nurl = 'https://lists.example.com/one/manifest.json'\ncatalogs = ['movie:popular']\n";
    fs::write(dir.path("secrets.toml"), saved).unwrap();
    fs::write(dir.path("velvet.toml"), "").unwrap();
    let add = async |url: &str| {
        let mut child = dir
            .command(&[
                "addon",
                "add",
                "lists",
                "--no-validate",
                "--config",
                "velvet.toml",
                "--json",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(format!("{url}\n").as_bytes())
            .await
            .unwrap();
        parsed(&child.wait_with_output().await.unwrap(), 0);
        fs::read_to_string(dir.path("secrets.toml")).unwrap()
    };
    let same = add("https://lists.example.com/one/manifest.json").await;
    assert!(same.contains("movie:popular"), "{same}");
    let other = add("https://lists.example.com/two/manifest.json").await;
    assert!(other.contains("lists.example.com/two"), "{other}");
    assert!(!other.contains("movie:popular"), "{other}");
}

#[tokio::test]
async fn serve_reads_addon_manifests_before_anyone_asks_for_shelves() {
    let asked = Arc::new(tokio::sync::Notify::new());
    let seen = asked.clone();
    let manifest = move || {
        seen.notify_one();
        std::future::ready(Json(json!({
            "id": "lists",
            "resources": ["catalog"],
            "catalogs": [{"type": "movie", "id": "popular"}]
        })))
    };
    let addon = Mock::serve(Router::new().route("/manifest.json", get(manifest))).await;
    let dir = Scratch::new();
    fs::write(
        dir.path("velvet.toml"),
        "[brain]\nenable_mdns=false\n[catalog]\nwarm_interval_mins=0\n",
    )
    .unwrap();
    fs::write(
        dir.path("secrets.toml"),
        format!(
            "[addons.lists]\nurl = '{}/manifest.json'\nallow_private_network = true\n",
            addon.url
        ),
    )
    .unwrap();
    let _brain = dir
        .command(&["serve", "--config", "velvet.toml", "--bind", "127.0.0.1:0"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(20), asked.notified())
        .await
        .expect("the manifest is read at start");
}

fn live_diagnostics() -> Value {
    json!({
        "version": "test", "brain_name": "Test brain", "uptime_secs": 42,
        "lan_url": "http://example.test:7420", "tailscale_url": null, "require_auth": false,
        "needs_setup": false, "ranker": "goose-c",
        "plugins": [
            {"id": "tmdb", "name": "TMDb", "version": "1", "roles": ["catalog"]},
            {"id": "scraper", "name": "Scraper", "version": "1", "roles": ["scraper"]},
            {"id": "realdebrid", "name": "Real-Debrid", "version": "1", "roles": ["debrid"]},
        ],
        "slots": [
            {"slot": "tmdb", "label": "TMDb", "role": "catalog", "configured": true, "status": "ok"},
            {"slot": "realdebrid", "label": "Real-Debrid", "role": "debrid", "configured": true, "status": "ok"},
        ],
        "devices": [], "recent_resolves": []
    })
}

#[tokio::test]
async fn doctor_merges_live_probe_and_file_permissions() {
    let dir = Scratch::new();
    let server = Mock::serve(Router::new().route(
        "/api/v1/diagnostics",
        get(|query: RawQuery| async move {
            assert_eq!(query.0.as_deref(), Some("probe=1"));
            Json(live_diagnostics())
        }),
    ))
    .await;
    let setup = dir.run(&["init", "--json"]).await;
    let setup = parsed(&setup, 0);
    let config_path = setup["config_path"].as_str().unwrap();
    let args = [
        "doctor",
        "--config",
        config_path,
        "--brain",
        &server.url,
        "--probe",
        "--json",
    ];
    let result = dir.run(&args).await;
    let report = parsed(&result, 0);
    assert_eq!(report["brain_reachable"], true);
    assert_eq!(report["secrets_permissions_ok"], true);
    assert_eq!(report["brain_name"], "Test brain");
    assert_eq!(report["uptime_secs"], 42);
    assert_eq!(report["scraper_plugin_installed"], true);
    assert_eq!(report["debrid_plugin_installed"], true);
    assert_eq!(report["next_steps"], json!([]));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let secrets_path = setup["secrets_path"].as_str().unwrap();
        fs::set_permissions(secrets_path, fs::Permissions::from_mode(0o644)).unwrap();
        let result = dir.run(&args).await;
        let report = parsed(&result, 1);
        assert_eq!(report["secrets_permissions_ok"], false);
        assert!(report["next_steps"].to_string().contains("0600"));
        assert_eq!(
            fs::metadata(secrets_path).unwrap().permissions().mode() & 0o777,
            0o644
        );
    }
}

#[tokio::test]
async fn doctor_accepts_a_catalog_and_playback_addon_without_a_provider_pack() {
    let dir = Scratch::new();
    let server = Mock::serve(Router::new().route(
        "/api/v1/diagnostics",
        get(|| async {
            let mut report = live_diagnostics();
            report["slots"].as_array_mut().unwrap().truncate(1);
            report["plugins"].as_array_mut().unwrap().truncate(1);
            report["addons"] = json!([{
                "id":"aio", "name":"Home", "private_network":true, "managed_on_host":true,
                "from_env":false, "timeout_ms":5000, "status":"ok", "playback_links":true
            }]);
            Json(report)
        }),
    ))
    .await;
    let setup = parsed(&dir.run(&["init", "--json"]).await, 0);
    for probe in [false, true] {
        let mut args = vec![
            "doctor",
            "--config",
            setup["config_path"].as_str().unwrap(),
            "--brain",
            &server.url,
            "--json",
        ];
        if probe {
            args.push("--probe");
        }
        let report = parsed(&dir.run(&args).await, 0);
        assert_eq!(report["debrid_plugin_installed"], false);
        assert_eq!(report["custom_addon_configured"], true);
        let steps = report["next_steps"].to_string();
        assert!(!steps.contains("plugin install") && !steps.contains("auth realdebrid"));
    }
}

#[tokio::test]
async fn doctor_live_sample_notes_do_not_fail_a_healthy_configuration() {
    let dir = Scratch::new();
    let server = Mock::serve(Router::new().route(
        "/api/v1/diagnostics",
        get(|query: RawQuery| async move {
            assert_eq!(query.0.as_deref(), Some("probe=1"));
            let mut report = live_diagnostics();
            report["addons"] = json!([{
                "id":"aio","name":"Sample","private_network":false,"from_env":false,"managed_on_host":false,
                "timeout_ms":5000,"status":"ok","sample_note":"In AIOStreams, use the AIOStreams service instead of NNTP.",
                "recent_plays":[
                    {"age_secs":2,"code":"RESOLVED"},
                    {"age_secs":6,"code":"ADDON_BASE_URL_MISMATCH"},
                    {"age_secs":12,"code":"ADDON_BASE_URL_MISMATCH"}
                ]
            }]);
            Json(report)
        }),
    )).await;
    let setup = parsed(&dir.run(&["init", "--json"]).await, 0);
    let output = dir
        .run(&[
            "doctor",
            "--config",
            setup["config_path"].as_str().unwrap(),
            "--brain",
            &server.url,
            "--probe",
            "--json",
        ])
        .await;
    let report = parsed(&output, 0);
    let steps = report["next_steps"].to_string();
    assert!(steps.contains("aio") && steps.contains("instead of NNTP"));
    assert!(steps.contains("2 of the last 3 play requests returned ADDON_BASE_URL_MISMATCH"));
    assert!(steps.contains("BASE_URL") && !steps.contains("RESOLVED"));
}

#[tokio::test]
async fn doctor_offline_uses_config_and_never_echoes_credentials() {
    let dir = Scratch::new();
    let reserved = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = reserved.local_addr().unwrap().port();
    drop(reserved);
    fs::write(
        dir.path("velvet.toml"),
        format!("[brain]\nname='Offline'\nbind_addr='127.0.0.1:{port}'\n"),
    )
    .unwrap();
    fs::write(dir.path("secrets.toml"), "tmdb_api_key='test-key-keep'\n").unwrap();
    let offline = dir
        .run(&["doctor", "--config", "velvet.toml", "--json"])
        .await;
    let report = parsed(&offline, 1);
    assert_eq!(report["brain_name"], "Offline");
    assert_eq!(report["brain_reachable"], false);
    assert_eq!(report["needs_setup"], true);
    assert!(
        report["slots"]
            .as_array()
            .unwrap()
            .iter()
            .any(|slot| slot["slot"] == "tmdb"
                && slot["configured"] == true
                && slot["status"] == "unchecked")
    );
    assert!(
        report["next_steps"]
            .to_string()
            .contains("velvet-brain serve")
    );
    assert!(report["next_steps"].to_string().contains("auth realdebrid"));
    assert_eq!(report["scraper_plugin_installed"], false);
    assert_eq!(report["debrid_plugin_installed"], false);
    assert!(
        report["next_steps"]
            .to_string()
            .contains("velvet-brain plugin install")
    );
    assert!(!String::from_utf8_lossy(&offline.stdout).contains("test-key-keep"));
    assert!(!String::from_utf8_lossy(&offline.stderr).contains("test-key-keep"));
}

#[tokio::test]
async fn doctor_reports_opt_in_read_ahead_and_environment_precedence() {
    let dir = Scratch::new();
    let server = Mock::serve(Router::new().route(
        "/api/v1/diagnostics",
        get(|| async { Json(live_diagnostics()) }),
    ))
    .await;
    for (file, env, ignition, mode, source) in [
        ("", "", "", "off", "default"),
        ("buffer", "", "", "buffer", "config"),
        ("auto", "", "", "auto", "config"),
        ("on", "", "", "on", "config"),
        ("off", "buffer", "", "buffer", "env"),
        ("buffer", "auto", "", "auto", "env"),
        ("buffer", "true", "", "on", "env"),
        ("buffer", "off", "", "off", "env"),
        ("buffer", "typo", "", "off", "env"),
        ("on", "buffer", "off", "off", "disabled_by_ignition"),
    ] {
        let mut toml = String::from("[playback.readahead]\n");
        if !file.is_empty() {
            toml.push_str(&format!("mode = '{file}'\n"));
        }
        fs::write(dir.path("velvet.toml"), toml).unwrap();
        let mut command = dir.command(&[
            "doctor",
            "--config",
            "velvet.toml",
            "--brain",
            &server.url,
            "--json",
        ]);
        if !env.is_empty() {
            command.env("VELVET_LAN_READAHEAD", env);
        }
        if !ignition.is_empty() {
            command.env("VELVET_LAN_IGNITION", ignition);
        }
        let report = parsed(&command.output().await.unwrap(), 0);
        let config = &report["readahead"];
        assert_eq!(config["mode"], mode);
        assert_eq!(config["source"], source);
        assert_eq!(config["max_stream_mib"], 64);
        assert_eq!(config["max_total_mib"], 192);
    }
}

#[tokio::test]
async fn auth_no_wait_and_wait_use_device_session_and_keep_secrets_out_of_output() {
    let dir = Scratch::new();
    let polls = Arc::new(Mutex::new(Vec::new()));
    let tracked = polls.clone();
    let server = Mock::serve(Router::new()
        .route("/api/v1/setup/auth/trakt/start", post(|Json(body): Json<Value>| async move {
            assert_eq!(body["client_id"], "test-app");
            assert_eq!(body["client_secret"], "test-client-secret");
            Json(json!({
                "session_id": "test-session", "user_code": "AA12", "verification_url": "https://example.test/link",
                "expires_in_secs": 20, "interval_secs": 1, "access_token": "test-access-token"
            }))
        }))
        .route("/api/v1/setup/auth/trakt/poll", post(move |Json(body): Json<Value>| {
            let tracked = tracked.clone();
            async move {
                assert_eq!(body, json!({"session_id":"test-session"}));
                let mut polls = tracked.lock().unwrap();
                polls.push(std::time::Instant::now());
                match polls.len() {
                    1 => Json(json!({"status":"pending","retry_after_secs":2})),
                    _ => Json(json!({"status":"authorized","access_token":"test-access-token"})),
                }
            }
        }))
    ).await;
    let args = [
        "auth",
        "trakt",
        "--brain",
        &server.url,
        "--client-id",
        "test-app",
        "--json",
    ];
    let mut detached = args.to_vec();
    detached.push("--no-wait");
    let output = dir
        .command(&detached)
        .env("VELVET_TRAKT_CLIENT_SECRET", "test-client-secret")
        .output()
        .await
        .unwrap();
    let response = parsed(&output, 0);
    assert_eq!(response["session_id"], "test-session");
    assert_eq!(response["provider"], "trakt");
    assert_eq!(response["verification_url"], "https://example.test/link");
    assert_eq!(response["user_code"], "AA12");
    assert_eq!(response["expires_in_secs"], 20);
    assert_eq!(response["interval_secs"], 1);
    assert!(polls.lock().unwrap().is_empty());

    let output = dir
        .command(&args)
        .env("VELVET_TRAKT_CLIENT_SECRET", "test-client-secret")
        .output()
        .await
        .unwrap();
    assert_eq!(
        parsed(&output, 0),
        json!({"provider":"trakt","status":"authorized","configured":true})
    );
    let times = polls.lock().unwrap();
    // 429 Retry-After=2 must wait at least 2 poll units (2 * 50ms under VELVET_TEST_AUTH_POLL_SCALE_MS=50).
    assert!(times[1].duration_since(times[0]) >= Duration::from_millis(95));
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(err.contains("AA12") && err.contains("https://example.test/link"));
    for bytes in [&output.stdout, &output.stderr] {
        let text = String::from_utf8_lossy(bytes);
        assert!(!text.contains("test-client-secret") && !text.contains("test-access-token"));
    }
    assert!(!dir.path("secrets.toml").exists());
}

#[tokio::test]
async fn auth_denial_and_http_error_are_distinct_failures() {
    let dir = Scratch::new();
    let server = Mock::serve(Router::new()
        .route("/api/v1/setup/auth/realdebrid/start", post(|| async {
            Json(json!({"session_id":"s","user_code":"code","verification_url":"https://example.test",
                "expires_in_secs":10,"interval_secs":1}))
        }))
        .route("/api/v1/setup/auth/realdebrid/poll", post(|| async {
            Json(json!({"status":"denied"}))
        }))
        .route("/api/v1/setup/auth/trakt/start", post(|| async {
            (StatusCode::UNAUTHORIZED, Json(json!({"error":"test-echoed-credential"})))
        }))
    ).await;
    let output = dir
        .run(&["auth", "realdebrid", "--brain", &server.url, "--json"])
        .await;
    assert_eq!(
        parsed(&output, 1),
        json!({"provider":"realdebrid","status":"denied","configured":false})
    );
    let output = dir
        .run(&["auth", "trakt", "--brain", &server.url, "--json"])
        .await;
    assert!(
        parsed(&output, 1)["error"]
            .as_str()
            .unwrap()
            .contains("HTTP 401")
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("test-echoed-credential"));
}

#[tokio::test]
async fn setup_url_uses_the_lan_url_from_the_brain() {
    let dir = Scratch::new();
    let expected = json!({"token":"setup-token","expires_in_secs":900,
        "setup_url":"http://brain.test:7420/remote#setup?token=setup-token"});
    let receipt = expected.clone();
    let server = Mock::serve(
        Router::new().route("/api/v1/setup/token", post(move || async { Json(receipt) })),
    )
    .await;
    assert_eq!(
        parsed(
            &dir.run(&["setup-url", "--brain", &server.url, "--json"])
                .await,
            0
        ),
        expected
    );
}

#[tokio::test]
async fn pair_url_mints_short_lived_links_and_surfaces_auth_errors() {
    let dir = Scratch::new();
    let tok = "a".repeat(64);
    let expected = json!({
        "brain_name": "Living Room Brain",
        "pair_url": format!("http://192.168.1.50:7420/remote#pair={tok}"),
        "expires_in_secs": 300,
        "single_use": true,
        "mdns_pair_url": format!("http://velvet.local:7420/remote#pair={tok}"),
        "tailscale_pair_url": format!("http://100.64.0.9:7420/remote#pair={tok}"),
    });
    let reply = expected.clone();
    let server = Mock::serve(Router::new().route(
        "/api/v1/pairing/link",
        post(move || async move { Json(reply) }),
    ))
    .await;
    let json_out = parsed(
        &dir.run(&["pair-url", "--brain", &server.url, "--json"])
            .await,
        0,
    );
    assert_eq!(json_out, expected);
    assert!(json_out.get("pair_code").is_none());
    assert!(json_out.get("token").is_none());

    let human = dir.run(&["pair-url", "--brain", &server.url]).await;
    assert_eq!(human.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(human.stdout).unwrap().trim(),
        format!("http://192.168.1.50:7420/remote#pair={tok}")
    );

    let open_lan = Mock::serve(Router::new().route(
        "/api/v1/pairing/link",
        post(|| async {
            (
                axum::http::StatusCode::CONFLICT,
                Json(json!({
                    "code": "AUTH_NOT_REQUIRED",
                    "error": "pairing links are only needed when require_auth is enabled",
                    "hint": "Authentication is disabled on this Brain; open http://192.168.1.50:7420/remote directly.",
                })),
            )
        }),
    ))
    .await;
    let err = parsed(
        &dir.run(&["pair-url", "--brain", &open_lan.url, "--json"])
            .await,
        1,
    );
    assert_eq!(err["code"], "AUTH_NOT_REQUIRED");
}

#[tokio::test]
async fn service_print_only_renders_both_platforms_without_writing_files() {
    let dir = Scratch::new();
    let config = "config & unusual % name.toml";
    for (flag, manager, directive) in [
        ("--systemd", "systemd", "config & unusual %% name.toml"),
        ("--launchd", "launchd", "config &amp; unusual % name.toml"),
        (
            "--schtasks",
            "schtasks",
            "config &amp; unusual % name.toml&quot;",
        ),
    ] {
        let output = dir
            .run(&[
                "service",
                "install",
                flag,
                "--print-only",
                "--config",
                config,
                "--json",
            ])
            .await;
        let report = parsed(&output, 0);
        assert_eq!(report["manager"], manager);
        assert_eq!(report["print_only"], true);
        assert!(!Path::new(report["path"].as_str().unwrap()).exists());
        assert!(report["content"].as_str().unwrap().contains(directive));
        assert!(!report["commands"].as_array().unwrap().is_empty());
    }
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);
}

#[cfg(unix)]
fn script(path: &Path, content: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, content).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn service_installs_and_reports_each_systemd_action() {
    let dir = Scratch::new();
    script(&dir.path("systemctl"), "#!/bin/sh\n[ \"$2\" != enable ]\n");
    let output = dir
        .command(&["service", "install", "--systemd", "--json"])
        .env("PATH", &dir.0)
        .output()
        .await
        .unwrap();
    let report = parsed(&output, 1);
    assert_eq!(report["installed"], true);
    assert_eq!(report["started"], false);
    assert_eq!(report["actions"][0]["exit_code"], 0);
    assert_eq!(report["actions"][1]["exit_code"], 1);
    let unit = fs::read_to_string(report["path"].as_str().unwrap()).unwrap();
    assert!(unit.contains(&format!("WorkingDirectory={}/.", dir.0.display())));
    assert!(unit.contains(" serve --config "));
}

#[cfg(unix)]
#[tokio::test]
async fn service_systemd_auto_enables_linger_and_disables_only_when_velvet_enabled_it() {
    let dir = Scratch::new();
    let linger_file = dir.path("linger_enabled");
    let disable_log = dir.path("disable_called");
    let enable_log = dir.path("enable_called");
    script(
        &dir.path("systemctl"),
        r#"#!/bin/sh
case "$2" in
  daemon-reload|enable|disable) exit 0 ;;
  is-active) exit 0 ;;
  show) printf '4321\n'; exit 0 ;;
esac
exit 0
"#,
    );
    script(
        &dir.path("loginctl"),
        &format!(
            r#"#!/bin/sh
STATE="{}"
ENABLE_LOG="{}"
DISABLE_LOG="{}"
case "$1" in
  show-user)
    if [ -f "$STATE" ]; then
      printf 'Linger=yes\n'
    else
      printf 'Linger=no\n'
    fi
    exit 0
    ;;
  enable-linger)
    printf '%s\n' "$2" >> "$ENABLE_LOG"
    : > "$STATE"
    exit 0
    ;;
  disable-linger)
    printf '%s\n' "$2" >> "$DISABLE_LOG"
    /bin/rm -f "$STATE"
    exit 0
    ;;
esac
exit 1
"#,
            linger_file.display(),
            enable_log.display(),
            disable_log.display(),
        ),
    );

    // 1. Fresh install when linger is disabled: Velvet enables it automatically and records marker.
    let installed = dir
        .command(&["service", "install", "--systemd", "--json"])
        .env("PATH", &dir.0)
        .output()
        .await
        .unwrap();
    let report = parsed(&installed, 0);
    assert_eq!(report["installed"], true);
    assert_eq!(report["started"], true);
    assert_eq!(report["reboot_persistence"], true);
    assert!(report["code"].is_null());
    assert_eq!(report["linger"]["state"], "enabled");
    assert_eq!(report["linger"]["enabled_now"], true);
    assert_eq!(report["linger"]["managed_by_velvet"], true);
    assert!(report["linger"].get("enable_command").is_none());
    assert!(linger_file.exists());
    assert_eq!(fs::read_to_string(&enable_log).unwrap().lines().count(), 1);

    // 2. `service status` reports enabled + managed_by_velvet in JSON and human mode.
    let status_json = dir
        .command(&["service", "status", "--systemd", "--json"])
        .env("PATH", &dir.0)
        .output()
        .await
        .unwrap();
    let st = parsed(&status_json, 0);
    assert_eq!(st["running"], true);
    assert_eq!(st["pid"], 4321);
    assert_eq!(st["linger"]["state"], "enabled");
    assert_eq!(st["linger"]["managed_by_velvet"], true);

    let status_human = dir
        .command(&["service", "status", "--systemd"])
        .env("PATH", &dir.0)
        .output()
        .await
        .unwrap();
    assert_eq!(status_human.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&status_human.stdout).contains("linger: enabled"));

    // 3. Re-running `service install` is idempotent: no second enable-linger call, marker preserved.
    let reinstalled = dir
        .command(&["service", "install", "--systemd", "--json"])
        .env("PATH", &dir.0)
        .output()
        .await
        .unwrap();
    let re = parsed(&reinstalled, 0);
    assert_eq!(re["reboot_persistence"], true);
    assert_eq!(re["linger"]["state"], "enabled");
    assert_eq!(re["linger"]["enabled_now"], false);
    assert_eq!(re["linger"]["managed_by_velvet"], true);
    assert_eq!(fs::read_to_string(&enable_log).unwrap().lines().count(), 1);

    // 4. `service uninstall` disables lingering because Velvet enabled it.
    let uninstalled = dir
        .command(&["service", "uninstall", "--systemd", "--json"])
        .env("PATH", &dir.0)
        .output()
        .await
        .unwrap();
    let un = parsed(&uninstalled, 0);
    assert_eq!(un["removed"], true);
    assert_eq!(un["linger_disabled"], true);
    assert_eq!(un["linger_preserved"], false);
    assert!(!linger_file.exists());
    assert!(disable_log.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn service_systemd_preserves_preexisting_linger_on_uninstall() {
    let dir = Scratch::new();
    let linger_file = dir.path("linger_enabled");
    let enable_log = dir.path("enable_called");
    let disable_log = dir.path("disable_called");
    fs::write(&linger_file, b"").unwrap();
    script(&dir.path("systemctl"), "#!/bin/sh\nexit 0\n");
    script(
        &dir.path("loginctl"),
        &format!(
            r#"#!/bin/sh
STATE="{}"
ENABLE_LOG="{}"
DISABLE_LOG="{}"
case "$1" in
  show-user)
    [ -f "$STATE" ] && printf 'Linger=yes\n' || printf 'Linger=no\n'
    exit 0
    ;;
  enable-linger)
    printf '%s\n' "$2" >> "$ENABLE_LOG"
    : > "$STATE"
    exit 0
    ;;
  disable-linger)
    printf '%s\n' "$2" >> "$DISABLE_LOG"
    /bin/rm -f "$STATE"
    exit 0
    ;;
esac
exit 1
"#,
            linger_file.display(),
            enable_log.display(),
            disable_log.display(),
        ),
    );

    let installed = dir
        .command(&["service", "install", "--systemd", "--json"])
        .env("PATH", &dir.0)
        .output()
        .await
        .unwrap();
    let report = parsed(&installed, 0);
    assert_eq!(report["reboot_persistence"], true);
    assert_eq!(report["linger"]["state"], "enabled");
    assert_eq!(report["linger"]["enabled_now"], false);
    assert_eq!(report["linger"]["managed_by_velvet"], false);
    assert!(!enable_log.exists());

    let uninstalled = dir
        .command(&["service", "uninstall", "--systemd", "--json"])
        .env("PATH", &dir.0)
        .output()
        .await
        .unwrap();
    let un = parsed(&uninstalled, 0);
    assert_eq!(un["removed"], true);
    assert_eq!(un["linger_disabled"], false);
    assert_eq!(un["linger_preserved"], true);
    assert!(!disable_log.exists());
    assert!(linger_file.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn service_systemd_warns_with_sudo_command_when_enable_linger_requires_privileges() {
    let dir = Scratch::new();
    script(
        &dir.path("systemctl"),
        r#"#!/bin/sh
case "$2" in
  show) printf '5150\n'; exit 0 ;;
  *) exit 0 ;;
esac
"#,
    );
    script(
        &dir.path("loginctl"),
        r#"#!/bin/sh
case "$1" in
  show-user)
    printf 'Linger=no\n'
    exit 0
    ;;
  enable-linger)
    printf 'Failed to enable linger: Interactive authentication required.\n' >&2
    exit 1
    ;;
esac
exit 1
"#,
    );

    let installed = dir
        .command(&["service", "install", "--systemd", "--json"])
        .env("PATH", &dir.0)
        .output()
        .await
        .unwrap();
    let report = parsed(&installed, 0);
    assert_eq!(report["installed"], true);
    assert_eq!(report["started"], true);
    assert_eq!(report["reboot_persistence"], false);
    assert_eq!(report["code"], "linger_required");
    assert_eq!(report["linger"]["state"], "disabled");
    assert_eq!(report["linger"]["managed_by_velvet"], false);
    let enable_cmd = report["linger"]["enable_command"].as_str().unwrap();
    assert!(
        enable_cmd.starts_with("sudo loginctl enable-linger "),
        "unexpected command: {enable_cmd}"
    );
    assert!(
        report["linger"]["detail"]
            .as_str()
            .unwrap()
            .contains("Interactive authentication required")
    );

    let installed_human = dir
        .command(&["service", "install", "--systemd"])
        .env("PATH", &dir.0)
        .output()
        .await
        .unwrap();
    assert_eq!(installed_human.status.code(), Some(0));
    let human_text = String::from_utf8_lossy(&installed_human.stdout);
    assert!(human_text.contains("reboot persistence is not complete"));
    assert!(human_text.contains(enable_cmd));

    let status = dir
        .command(&["service", "status", "--systemd", "--json"])
        .env("PATH", &dir.0)
        .output()
        .await
        .unwrap();
    let st = parsed(&status, 0);
    assert_eq!(st["linger"]["state"], "disabled");
    assert_eq!(st["linger"]["enable_command"], enable_cmd);

    let status_human = dir
        .command(&["service", "status", "--systemd"])
        .env("PATH", &dir.0)
        .output()
        .await
        .unwrap();
    let st_human_text = String::from_utf8_lossy(&status_human.stdout);
    assert!(st_human_text.contains("linger: disabled"));
    assert!(st_human_text.contains(enable_cmd));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn doctor_surfaces_linux_systemd_linger_state_and_next_step() {
    let dir = Scratch::new();
    let linger_file = dir.path("linger_enabled");
    script(
        &dir.path("systemctl"),
        r#"#!/bin/sh
case "$2" in
  show) printf '6161\n'; exit 0 ;;
  *) exit 0 ;;
esac
"#,
    );
    script(
        &dir.path("loginctl"),
        &format!(
            r#"#!/bin/sh
STATE="{}"
case "$1" in
  show-user)
    [ -f "$STATE" ] && printf 'Linger=yes\n' || printf 'Linger=no\n'
    exit 0
    ;;
  enable-linger)
    printf 'Access denied\n' >&2
    exit 1
    ;;
esac
exit 1
"#,
            linger_file.display()
        ),
    );

    // Install systemd unit (linger enable fails -> disabled).
    let installed = dir
        .command(&["service", "install", "--systemd", "--json"])
        .env("PATH", &dir.0)
        .output()
        .await
        .unwrap();
    let inst = parsed(&installed, 0);
    let enable_cmd = inst["linger"]["enable_command"]
        .as_str()
        .unwrap()
        .to_owned();

    // Doctor reports disabled linger + exact sudo command in next_steps.
    let doc_disabled = dir
        .command(&["doctor", "--json"])
        .env("PATH", &dir.0)
        .output()
        .await
        .unwrap();
    let report = serde_json::from_slice::<Value>(&doc_disabled.stdout).unwrap();
    assert_eq!(report["host"]["service"]["linger"]["state"], "disabled");
    assert_eq!(
        report["host"]["service"]["linger"]["enable_command"],
        enable_cmd
    );
    let steps = report["next_steps"].as_array().unwrap();
    assert!(
        steps
            .iter()
            .any(|s| s.as_str().is_some_and(|t| t.contains(&enable_cmd))),
        "expected linger command in doctor next_steps: {steps:?}"
    );

    // Once lingering is enabled, doctor reports enabled and drops the linger nudge.
    fs::write(&linger_file, b"").unwrap();
    let doc_enabled = dir
        .command(&["doctor", "--json"])
        .env("PATH", &dir.0)
        .output()
        .await
        .unwrap();
    let report_ok = serde_json::from_slice::<Value>(&doc_enabled.stdout).unwrap();
    assert_eq!(report_ok["host"]["service"]["linger"]["state"], "enabled");
    assert!(
        report_ok["host"]["service"]["linger"]
            .get("enable_command")
            .is_none()
    );
    let steps_ok = report_ok["next_steps"].as_array().unwrap();
    assert!(
        !steps_ok
            .iter()
            .any(|s| s.as_str().is_some_and(|t| t.contains("enable-linger"))),
        "unexpected linger step after enabling: {steps_ok:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn service_launchd_install_status_restart_and_uninstall_lifecycle() {
    let dir = Scratch::new();
    let state_file = dir.path("loaded");
    script(
        &dir.path("launchctl"),
        &format!(
            r#"#!/bin/sh
STATE="{}"
case "$1" in
  print)
    case "$2" in
      gui/*/*)
        if [ -f "$STATE" ]; then
          printf 'gui/501/tv.getvelvet.brain = {{\n\tstate = running\n\tpid = 4242\n}}\n'
          exit 0
        fi
        exit 113
        ;;
      gui/*)
        exit 0
        ;;
    esac
    ;;
  bootout)
    /bin/rm -f "$STATE"
    exit 0
    ;;
  enable)
    exit 0
    ;;
  bootstrap)
    : > "$STATE"
    exit 0
    ;;
  kickstart)
    [ -f "$STATE" ] && exit 0 || exit 1
    ;;
esac
exit 1
"#,
            state_file.display()
        ),
    );
    let installed = dir
        .command(&["service", "install", "--launchd", "--json"])
        .env("PATH", &dir.0)
        .output()
        .await
        .unwrap();
    let report = parsed(&installed, 0);
    assert_eq!(report["manager"], "launchd");
    assert_eq!(report["installed"], true);
    assert_eq!(report["started"], true);
    let plist_path = PathBuf::from(report["path"].as_str().unwrap());
    let plist = fs::read_to_string(&plist_path).unwrap();
    assert!(plist.contains("/opt/homebrew/bin:/usr/local/bin"));
    assert!(plist.contains("<key>StandardOutPath</key>"));
    assert!(plist.contains("<key>NumberOfFiles</key><integer>8192</integer>"));

    let status = dir
        .command(&["service", "status", "--launchd", "--json"])
        .env("PATH", &dir.0)
        .output()
        .await
        .unwrap();
    let st = parsed(&status, 0);
    assert_eq!(st["installed"], true);
    assert_eq!(st["running"], true);
    assert_eq!(st["pid"], 4242);

    let restart = dir
        .command(&["service", "restart", "--launchd", "--json"])
        .env("PATH", &dir.0)
        .output()
        .await
        .unwrap();
    assert_eq!(parsed(&restart, 0)["restarted"], true);

    let uninstall = dir
        .command(&["service", "uninstall", "--launchd", "--json"])
        .env("PATH", &dir.0)
        .output()
        .await
        .unwrap();
    assert_eq!(parsed(&uninstall, 0)["removed"], true);
    assert!(!plist_path.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn tv_handles_missing_adb_and_reports_adb_device_states() {
    let dir = Scratch::new();
    let discover = ["tv", "discover", "--json"];
    let output = dir
        .command(&discover)
        .env("PATH", &dir.0)
        .output()
        .await
        .unwrap();
    assert_eq!(parsed(&output, 0)["adb_available"], false);
    let sideload = ["tv", "sideload", "tv.test", "--json"];
    let output = dir
        .command(&sideload)
        .env("PATH", &dir.0)
        .output()
        .await
        .unwrap();
    let failure = parsed(&output, 1);
    assert_eq!(failure["code"], "adb_missing");
    let hint = failure["hint"].as_str().unwrap();
    assert!(hint.contains("Downloader"));
    assert!(hint.contains("354 5682"));
    assert!(hint.contains("https://getvelvet.tv/apk"));

    script(
        &dir.path("adb"),
        r#"#!/bin/sh
case "$1" in
  version) exit 0 ;;
  devices) printf 'List of devices attached\ntv.test:5555 unauthorized model:Fire_TV\nusb-123 device model:Another_TV\n' ;;
  connect) printf 'failed to authenticate to tv.test:5555\n' ;;
esac
"#,
    );
    fs::write(dir.path("velvet-tv.apk"), "placeholder").unwrap();
    let output = dir
        .command(&discover)
        .env("PATH", &dir.0)
        .output()
        .await
        .unwrap();
    let report = parsed(&output, 0);
    assert_eq!(report["adb_available"], true);
    assert_eq!(report["devices"][0]["status"], "unauthorized");
    assert_eq!(report["devices"][0]["model"], "Fire_TV");
    assert_eq!(report["devices"][1]["adb_reachable"], true);
    let output = dir
        .command(&sideload)
        .env("PATH", &dir.0)
        .output()
        .await
        .unwrap();
    assert_eq!(parsed(&output, 1)["code"], "adb_unauthorized");
}

#[cfg(unix)]
#[tokio::test]
async fn tv_installs_and_starts_the_requested_ipv6_device() {
    let dir = Scratch::new();
    script(
        &dir.path("adb"),
        r#"#!/bin/sh
printf '<%s>' "$@" >> adb-args
printf '\n' >> adb-args
case "$1" in
  devices) printf 'List of devices attached\n[::1]:5555 device\n' ;;
  connect) printf 'connected to [::1]:5555\n' ;;
  -s)
    if [ "$5" = broadcast ]; then
      printf 'Broadcast completed: result=%s\n' "${PROVISION_RESULT:--1}"
    fi ;;
esac
"#,
    );
    fs::write(dir.path("local test.apk"), "placeholder").unwrap();
    let command = |result: &str| {
        let mut command = dir.command(&[
            "tv",
            "sideload",
            "::1",
            "--apk",
            "local test.apk",
            "--brain-url",
            "http://brain.test/with;semicolon",
            "--json",
        ]);
        command.env("PATH", &dir.0).env("PROVISION_RESULT", result);
        command
    };
    let rejected = command("-10").output().await.unwrap();
    assert_eq!(parsed(&rejected, 1)["code"], "provision_failed");
    assert!(
        !fs::read_to_string(dir.path("adb-args"))
            .unwrap()
            .contains("<start>")
    );
    let output = command("-1").output().await.unwrap();
    assert_eq!(parsed(&output, 0)["launched"], true);
    let args = fs::read_to_string(dir.path("adb-args")).unwrap();
    assert!(args.contains("<connect><[::1]:5555>"));
    assert!(args.contains("<-s><[::1]:5555><install><-r><-d>"));
    assert!(args.ends_with(concat!(
        "<-s><[::1]:5555><shell><am><broadcast><-n><tv.getvelvet/.ProvisioningReceiver>",
        "<-a><tv.getvelvet.ACTION_PROVISION><-f><0x20><--es><brain_url><'http://brain.test/with;semicolon'>\n",
        "<-s><[::1]:5555><shell><am><start><-n><tv.getvelvet/.MainActivity>\n",
    )));
}

#[tokio::test]
async fn import_redlight_reads_sqlite_and_preserves_watched_precedence() {
    let dir = Scratch::new();
    let path = dir.path("watched.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        for statement in [
            "CREATE TABLE watched(db_type, media_id, season, episode, last_played, title)",
            "CREATE TABLE progress(db_type, media_id, season, episode, resume_point, curr_time, last_played, title)",
            "INSERT INTO watched VALUES ('movie', '12', 9, 9, '2024-01-01 12:00:00', 'Movie'), ('unknown', '4', NULL, NULL, NULL, NULL)",
            "INSERT INTO progress VALUES ('movie', '12', 9, 9, '0.4', 80, '2024-01-01T12:00:00Z', 'At tie'), ('episode', 'imdb:tt1', '1', 2.5, 0.5, '44.5', '1704110401', NULL)",
        ] {
            conn.execute(statement, []).unwrap();
        }
    }
    let original = fs::read(&path).unwrap();
    let result = dir
        .run(&[
            "import",
            "redlight",
            "watched.db",
            "--dry-run",
            "--dump-json",
            "history.json",
            "--json",
        ])
        .await;
    assert_eq!(
        parsed(&result, 0),
        json!({"format":"redlight","parsed":4,"imported":0,"skipped":1,"merged":2,"dry_run":true})
    );
    let exported: Value =
        serde_json::from_slice(&fs::read(dir.path("history.json")).unwrap()).unwrap();
    assert_eq!(exported["items"][0]["media_id"], "movie:12");
    assert_eq!(exported["items"][0]["title"], "Movie");
    assert_eq!(exported["items"][0]["season"], Value::Null);
    assert_eq!(exported["items"][0]["watched"], true);
    assert_eq!(exported["items"][1]["media_id"], "imdb:tt1");
    assert_eq!(exported["items"][1]["episode"], 2);
    assert_eq!(exported["items"][1]["percent"], 50.0);
    assert_eq!(exported["items"][1]["position_secs"], 44.5);
    assert_eq!(exported["items"][1]["last_played"], "2024-01-01T12:00:01Z");
    assert_eq!(fs::read(path).unwrap(), original);
}

#[tokio::test]
async fn import_json_reads_stdin_and_uploads_at_most_5000_per_batch() {
    let dir = Scratch::new();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let tracked = seen.clone();
    let server = Mock::serve(Router::new().route(
        "/api/v1/progress/batch",
        post(move |headers: HeaderMap, Json(value): Json<Value>| {
            let tracked = tracked.clone();
            async move {
                assert_eq!(headers["authorization"], "Bearer test-pairing-token");
                let batch = value["items"].as_array().unwrap();
                tracked.lock().unwrap().push(batch.len());
                assert_eq!(
                    batch[0]["media_id"],
                    if batch.len() > 1 {
                        "series:0"
                    } else {
                        "series:5000"
                    }
                );
                assert_eq!(batch[0]["watched"], true);
                assert_eq!(batch[0]["percent"], 95.0);
                assert_eq!(batch[0]["last_played"], "2024-01-01T00:00:00Z");
                Json(json!({"received": batch.len(), "upserted": batch.len()-1}))
            }
        }),
    ))
    .await;
    let mut input: Vec<_> = (0..=5000)
        .map(|id| {
            json!({
                "media_id": id, "kind": "Anime", "season":1, "episode":2, "title":"Test",
                "percent": "95", "last_played":"2024-01-01T01:30:00+01:30"
            })
        })
        .collect();
    input.push(json!(null));
    input.push(json!({"media_id":0,"kind":"anime","season":1,"episode":2,"percent":2}));
    let input = serde_json::to_vec(&json!({"items":input})).unwrap();
    let mut command = dir.command(&[
        "import",
        "json",
        "-",
        "--brain",
        &server.url,
        "--batch-size",
        "5000",
        "--json",
    ]);
    let mut child = command
        .env("VELVET_TOKEN", "test-pairing-token")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&input).await.unwrap();
    let result = child.wait_with_output().await.unwrap();
    assert_eq!(seen.lock().unwrap().as_slice(), &[5000, 1]);
    assert_eq!(
        parsed(&result, 0),
        json!({"format":"json","parsed":5003,"imported":4999,"skipped":1,"merged":5001,"dry_run":false})
    );
}

#[tokio::test]
async fn auth_offline_uses_local_preflight_and_keeps_detached_sessions_on_the_brain() {
    let dir = Scratch::new();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    fs::write(
        dir.path("velvet.toml"),
        format!("[brain]\nbind_addr='{address}'\n"),
    )
    .unwrap();

    let output = dir
        .run(&["auth", "trakt", "--config", "velvet.toml", "--json"])
        .await;
    assert!(
        parsed(&output, 1)["error"]
            .as_str()
            .unwrap()
            .contains("application client ID")
    );
    let output = dir
        .run(&[
            "auth",
            "realdebrid",
            "--no-wait",
            "--config",
            "velvet.toml",
            "--json",
        ])
        .await;
    assert!(
        parsed(&output, 1)["error"]
            .as_str()
            .unwrap()
            .contains("requires a running brain")
    );
    assert!(!dir.path("secrets.toml").exists());
}

#[tokio::test]
async fn mcp_subcommand_roundtrips_against_live_brain() {
    let dir = Scratch::new();
    let cfg = velvet_brain::config::BrainConfig {
        data_dir: dir.path("data"),
        plugins_dir: dir.path("plugins"),
        secrets_path: dir.path("secrets.toml"),
        bind_addr: "127.0.0.1:0".into(),
        ..Default::default()
    };
    let state = Arc::new(
        velvet_brain::BrainState::new(cfg, Default::default())
            .await
            .unwrap(),
    );
    state.initialize().await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    state.note_bound_addr(addr);
    let brain_url = format!("http://{addr}");
    fs::write(
        dir.path("velvet.toml"),
        format!("[brain]\nbind_addr='{addr}'\n"),
    )
    .unwrap();
    let server = tokio::spawn(async move {
        let _ = velvet_brain::http::serve(listener, state).await;
    });
    let setup = parsed(
        &dir.run(&["setup-url", "--config", "velvet.toml", "--json"])
            .await,
        0,
    );
    assert_eq!(setup["expires_in_secs"], 900);
    assert!(setup["setup_url"].as_str().unwrap().starts_with(&brain_url));

    let mut child = dir
        .command(&["mcp", "--brain", &brain_url, "--config", "velvet.toml"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();

    for req in [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"velvet_doctor","arguments":{"probe":false}}}),
    ] {
        stdin
            .write_all(format!("{req}\n").as_bytes())
            .await
            .unwrap();
    }
    stdin.flush().await.unwrap();
    drop(stdin);

    let init: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(init["id"], 1);
    assert_eq!(init["result"]["serverInfo"]["name"], "velvet-mcp");

    let list: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(list["id"], 2);
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 23);
    for name in [
        "velvet_get_pair_url",
        "velvet_plan",
        "velvet_commit",
        "velvet_plan_status",
        "velvet_play_on_tv",
    ] {
        assert!(tools.iter().any(|t| t["name"] == name), "missing {name}");
    }

    let doctor: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(doctor["id"], 3);
    assert_eq!(doctor["result"]["isError"], false);
    assert_eq!(doctor["result"]["structuredContent"]["needs_setup"], true);
    assert!(
        !doctor["result"]["structuredContent"]["next_steps"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("mcp process did not exit on EOF")
        .unwrap();
    assert!(status.success());
    server.abort();
}

#[path = "../../../testdata/plugin_components.rs"]
mod plugin_components;

fn plugin_archive(entries: &[(&str, tar::EntryType, &[u8])]) -> Vec<u8> {
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    let mut archive = tar::Builder::new(encoder);
    for (name, kind, bytes) in entries {
        let mut header = tar::Header::new_ustar();
        header.set_mode(0o644);
        header.set_size(bytes.len() as u64);
        header.set_entry_type(*kind);
        if kind.is_symlink() || kind.is_hard_link() {
            header.set_link_name("other.component.wasm").unwrap();
        }
        // Write intentionally malformed names verbatim, bypassing the writer's
        // own path sanitization so the installer's checks are exercised.
        header.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
        header.set_cksum();
        archive.append(&header, *bytes).unwrap();
    }
    archive.into_inner().unwrap().finish().unwrap()
}

#[tokio::test]
async fn plugin_install_rejects_unsafe_inputs_before_publishing_components() {
    let dir = Scratch::new();
    let path = dir.path("source.tar.gz");
    let wasm_magic_only = b"\0asm";
    let cases = [
        ("../escape.component.wasm", tar::EntryType::Regular),
        ("/escape.component.wasm", tar::EntryType::Regular),
        ("drive:\\escape.component.wasm", tar::EntryType::Regular),
        ("alias.component.wasm", tar::EntryType::Symlink),
        ("alias.component.wasm", tar::EntryType::Link),
        ("device.component.wasm", tar::EntryType::Char),
        ("Upper.component.wasm", tar::EntryType::Regular),
    ];
    for (name, kind) in cases {
        let bytes = plugin_archive(&[(name, kind, &[])]);
        fs::write(&path, bytes).unwrap();
        let receipt = parsed(
            &dir.run(&["plugin", "install", "source.tar.gz", "--json"])
                .await,
            1,
        );
        assert_eq!(receipt["code"], "command_failed", "{name}");
        assert!(!dir.path("plugins/dist").exists(), "{name}");
    }

    fs::write(
        &path,
        plugin_archive(&[(
            "broken.component.wasm",
            tar::EntryType::Regular,
            wasm_magic_only,
        )]),
    )
    .unwrap();
    let checksum = "0".repeat(64);
    let wrong_hash = dir
        .run(&[
            "plugin",
            "install",
            "source.tar.gz",
            "--sha256",
            &checksum,
            "--json",
        ])
        .await;
    assert!(
        parsed(&wrong_hash, 1)
            .to_string()
            .contains("SHA-256 mismatch")
    );
    assert!(!dir.path("plugins/dist").exists());
    let invalid_wasm = dir
        .run(&["plugin", "install", "source.tar.gz", "--json"])
        .await;
    assert!(
        parsed(&invalid_wasm, 1)
            .to_string()
            .contains("not a loadable Velvet component")
    );
    assert!(!dir.path("plugins/dist/broken.component.wasm").exists());

    for url in [
        "http://example.org/plugin.component.wasm",
        "https://127.0.0.1/plugin.component.wasm",
        "https://[::ffff:192.168.1.1]/plugin.component.wasm",
        "https://private.local/plugin.component.wasm",
    ] {
        let result = dir.run(&["plugin", "install", url, "--json"]).await;
        assert!(
            parsed(&result, 1).to_string().contains("public HTTPS URL"),
            "{url}"
        );
    }
    let output = dir.run(&["plugin", "remove", "../escape", "--json"]).await;
    assert_eq!(parsed(&output, 2)["code"], "usage_error");
}

#[tokio::test]
async fn plugin_commands_reload_the_live_brain_and_keep_unrelated_files() {
    use sha2::{Digest, Sha256};
    use velvet_brain::{BrainState, config::BrainConfig};
    use velvet_plugins::SecretConfig;

    let Some(tmdb) = plugin_components::component("dist", "tmdb") else {
        return;
    };
    let Some(scraper) = plugin_components::component("dist-test", "scraper-v1-fixture") else {
        return;
    };
    let Some(trakt) = plugin_components::component("dist", "trakt") else {
        return;
    };

    let dir = Scratch::new();
    let plugin_dir = dir.path("plugins/dist");
    fs::create_dir_all(&plugin_dir).unwrap();
    fs::copy(tmdb, plugin_dir.join("tmdb.component.wasm")).unwrap();
    let unrelated = plugin_dir.join("notes.txt");
    fs::write(&unrelated, b"keep this").unwrap();
    let secret_path = dir.path("secrets.toml");
    let secrets = b"# keep as written\n";
    fs::write(&secret_path, secrets).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    fs::write(
        dir.path("velvet.toml"),
        format!("[brain]\nbind_addr = \"{addr}\"\n"),
    )
    .unwrap();
    let state = Arc::new(
        BrainState::new(
            BrainConfig {
                data_dir: dir.path("data"),
                secrets_path: secret_path.clone(),
                plugins_dir: plugin_dir.clone(),
                require_auth: true,
                ..BrainConfig::default()
            },
            SecretConfig::default(),
        )
        .await
        .unwrap(),
    );
    let generation = state.plugins.credential_generation();
    let sources = state.plugins.provider_generation();
    let app = velvet_brain::http::create_router(state.clone())
        .into_make_service_with_connect_info::<std::net::SocketAddr>();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let scrape_wasm = fs::read(scraper).unwrap();
    let pack = plugin_archive(&[
        (
            "nested/scraper-v1-fixture.component.wasm",
            tar::EntryType::Regular,
            &scrape_wasm,
        ),
        (
            "README.txt",
            tar::EntryType::Regular,
            b"safe non-component file",
        ),
    ]);
    fs::write(dir.path("pack.tgz"), &pack).unwrap();
    let hash = hex::encode(Sha256::digest(&pack));
    let install = dir
        .run(&[
            "plugin",
            "install",
            "pack.tgz",
            "--sha256",
            &hash,
            "--config",
            "velvet.toml",
            "--json",
        ])
        .await;
    let install = parsed(&install, 0);
    assert_eq!(
        install["installed"],
        json!(["scraper-v1-fixture.component.wasm"])
    );
    assert_eq!(install["reloaded"], true);
    assert_eq!(state.plugins.credential_generation(), generation);
    assert!(state.plugins.provider_generation() > sources);
    let installed = state.plugins.provider_generation();
    assert_eq!(state.plugins.builtin_scraper_count(), 1);
    assert!(!plugin_dir.join("README.txt").exists());

    fs::create_dir(dir.path("local")).unwrap();
    fs::copy(&trakt, dir.path("local/trakt.component.wasm")).unwrap();
    fs::write(dir.path("local/broken.component.wasm"), b"\0asm").unwrap();
    let rejected = dir
        .run(&[
            "plugin",
            "install",
            "local",
            "--config",
            "velvet.toml",
            "--json",
        ])
        .await;
    assert_eq!(parsed(&rejected, 1)["code"], "command_failed");
    assert!(!plugin_dir.join("trakt.component.wasm").exists());
    fs::remove_file(dir.path("local/broken.component.wasm")).unwrap();
    assert_eq!(
        parsed(
            &dir.run(&[
                "plugin",
                "install",
                "local",
                "--config",
                "velvet.toml",
                "--json"
            ])
            .await,
            0
        )["reloaded"],
        true
    );

    // Neither a rejected component nor a catalog-only update changed the
    // suppliers that answer discovery and playback requests.
    assert_eq!(state.plugins.provider_generation(), installed);
    let listed = parsed(
        &dir.run(&["plugin", "list", "--config", "velvet.toml", "--json"])
            .await,
        0,
    );
    assert_eq!(
        listed["files"],
        json!([
            "scraper-v1-fixture.component.wasm",
            "tmdb.component.wasm",
            "trakt.component.wasm"
        ])
    );
    assert_eq!(listed["loaded"][0]["roles"], json!(["scraper"]));
    assert_eq!(
        parsed(
            &dir.run(&[
                "plugin",
                "remove",
                "scraper-v1-fixture",
                "--config",
                "velvet.toml",
                "--json"
            ])
            .await,
            0
        )["reloaded"],
        true
    );
    assert_eq!(state.plugins.builtin_scraper_count(), 0);
    assert!(state.plugins.provider_generation() > installed);
    assert_eq!(state.plugins.credential_generation(), generation);

    server.abort();
    let offline = dir
        .run(&[
            "plugin",
            "install",
            trakt.to_str().unwrap(),
            "--config",
            "velvet.toml",
            "--json",
        ])
        .await;
    assert_eq!(parsed(&offline, 0)["reloaded"], false);
    assert_eq!(fs::read(secret_path).unwrap(), secrets);
    assert_eq!(fs::read(unrelated).unwrap(), b"keep this");
    assert!(plugin_dir.join("tmdb.component.wasm").is_file());
}

#[tokio::test]
async fn mcp_http_subcommand_enforces_token_file_and_serves_round_trip() {
    let dir = Scratch::new();
    let data_dir = dir.path("data");
    fs::create_dir_all(&data_dir).unwrap();

    // Start a lightweight mock Brain on loopback
    let expected_bearer = "d".repeat(48);
    let expected_bearer_check = expected_bearer.clone();
    let expected_admin = "b".repeat(64);
    let expected_admin_check = expected_admin.clone();
    let brain_app = axum::Router::new().route(
        "/api/v1/diagnostics",
        axum::routing::get(move |headers: axum::http::HeaderMap| {
            let expected_admin = expected_admin_check.clone();
            let expected_bearer = expected_bearer_check.clone();
            async move {
                let admin_ok = headers
                    .get("x-velvet-admin-token")
                    .and_then(|v| v.to_str().ok())
                    == Some(expected_admin.as_str());
                let bearer_ok = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    == Some(format!("Bearer {expected_bearer}").as_str());
                assert!(
                    admin_ok || bearer_ok,
                    "expected outbound admin or bearer credential"
                );
                axum::Json(json!({
                    "slots": [{"slot": "tmdb", "status": "ok", "role": "catalog", "configured": true}],
                    "needs_setup": false,
                    "devices": [{"device_id": "tv-1"}],
                    "plugins": [{"id": "tmdb", "roles": ["catalog"]}],
                }))
            }
        }),
    );
    let brain_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let brain_addr = brain_listener.local_addr().unwrap();
    let brain_task =
        tokio::spawn(async move { axum::serve(brain_listener, brain_app).await.unwrap() });

    let config_path = dir.path("velvet.toml");
    fs::write(
        &config_path,
        format!(
            "[brain]\nbind_addr = \"{brain_addr}\"\ndata_dir = \"{}\"\n",
            data_dir.display().to_string().replace('\\', "\\\\")
        ),
    )
    .unwrap();
    let config_arg = config_path.to_str().unwrap();

    // 1. Missing token refuses startup with clear message mentioning VELVET_MCP_TOKEN and mcp.token
    let missing = dir
        .command(&["mcp", "--http", "127.0.0.1:0", "--config", config_arg])
        .output()
        .await
        .unwrap();
    assert!(!missing.status.success());
    let stderr = String::from_utf8_lossy(&missing.stderr);
    assert!(stderr.contains("VELVET_MCP_TOKEN"), "{stderr}");
    assert!(stderr.contains("mcp.token"), "{stderr}");
    assert!(missing.stdout.is_empty());

    // 2. Non-loopback bind without --allow-non-loopback refuses startup
    let mcp_token = "f".repeat(64);
    let non_loopback = dir
        .command(&["mcp", "--http", "0.0.0.0:0", "--config", config_arg])
        .env("VELVET_MCP_TOKEN", &mcp_token)
        .output()
        .await
        .unwrap();
    assert!(!non_loopback.status.success());
    let stderr = String::from_utf8_lossy(&non_loopback.stderr);
    assert!(stderr.contains("--allow-non-loopback"), "{stderr}");
    assert!(!stderr.contains(&mcp_token));

    // 3. Cross-platform (Linux/macOS/Windows) VELVET_MCP_TOKEN live round trip
    {
        let mut child = dir
            .command(&["mcp", "--http", "127.0.0.1:0", "--config", config_arg])
            .env("VELVET_MCP_TOKEN", &mcp_token)
            .env("VELVET_BEARER_TOKEN", &expected_bearer)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

        let mut stderr_lines = BufReader::new(child.stderr.take().unwrap()).lines();
        let listen_url = tokio::time::timeout(Duration::from_secs(5), async {
            while let Ok(Some(line)) = stderr_lines.next_line().await {
                assert!(!line.contains(&mcp_token), "token leaked to stderr: {line}");
                assert!(
                    !line.contains(&expected_bearer),
                    "bearer token leaked to stderr: {line}"
                );
                if let Some(url) = line.split("listening on ").nth(1) {
                    return url.trim().to_owned();
                }
            }
            panic!("velvet-brain mcp did not log listening URL");
        })
        .await
        .unwrap();

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let unauth = client
            .post(&listen_url)
            .header("content-type", "application/json")
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"ping"}))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

        let res = client
            .post(&listen_url)
            .header("authorization", format!("Bearer {mcp_token}"))
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {"name": "velvet_doctor", "arguments": {}}
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), reqwest::StatusCode::OK);
        let body: Value = res.json().await.unwrap();
        assert_eq!(body["result"]["isError"], false, "{body}");

        let _ = child.kill().await;
        let out = child.wait_with_output().await.unwrap();
        assert!(
            out.stdout.is_empty(),
            "HTTP mode must write nothing to stdout"
        );
    }

    // 4. Unix-specific private <data_dir>/mcp.token + local admin.token file tests
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let admin_file = data_dir.join("admin.token");
        fs::write(&admin_file, &expected_admin).unwrap();
        fs::set_permissions(&admin_file, fs::Permissions::from_mode(0o600)).unwrap();

        let mcp_file = data_dir.join("mcp.token");
        fs::write(&mcp_file, format!("{mcp_token}\n")).unwrap();
        fs::set_permissions(&mcp_file, fs::Permissions::from_mode(0o644)).unwrap();

        let bad_perms = dir
            .command(&["mcp", "--http", "127.0.0.1:0", "--config", config_arg])
            .output()
            .await
            .unwrap();
        assert!(!bad_perms.status.success());
        let stderr = String::from_utf8_lossy(&bad_perms.stderr);
        assert!(stderr.contains("0600"), "{stderr}");
        assert!(!stderr.contains(&mcp_token));

        fs::set_permissions(&mcp_file, fs::Permissions::from_mode(0o600)).unwrap();
        let mut child = dir
            .command(&["mcp", "--http", "127.0.0.1:0", "--config", config_arg])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

        let mut stderr_lines = BufReader::new(child.stderr.take().unwrap()).lines();
        let listen_url = tokio::time::timeout(Duration::from_secs(5), async {
            while let Ok(Some(line)) = stderr_lines.next_line().await {
                assert!(!line.contains(&mcp_token), "token leaked to stderr: {line}");
                assert!(
                    !line.contains(&expected_admin),
                    "admin token leaked to stderr: {line}"
                );
                if let Some(url) = line.split("listening on ").nth(1) {
                    return url.trim().to_owned();
                }
            }
            panic!("velvet-brain mcp did not log listening URL");
        })
        .await
        .unwrap();

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let res = client
            .post(&listen_url)
            .header("authorization", format!("Bearer {mcp_token}"))
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {"name": "velvet_doctor", "arguments": {}}
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), reqwest::StatusCode::OK);
        let body: Value = res.json().await.unwrap();
        assert_eq!(body["result"]["isError"], false, "{body}");

        let _ = child.kill().await;
        let out = child.wait_with_output().await.unwrap();
        assert!(
            out.stdout.is_empty(),
            "HTTP mode must write nothing to stdout"
        );
    }

    brain_task.abort();
}
