use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{Output, absolute, config_path};
use crate::config::{self, CliOptions};
use crate::process;

const UNIT: &str = "velvet-brain.service";
const LINGER_MARKER_NAME: &str = ".velvet-brain.linger-managed";
const SYSTEMD_LINGER_DIR: &str = "/var/lib/systemd/linger";
const LABEL: &str = "tv.getvelvet.brain";
pub(crate) const SCHTASKS_NAME: &str = r"\Velvet\VelvetBrain";
const SCHED_S_TASK_RUNNING: i64 = 0x41301; // 267009
const LAUNCHD_PATH: &str = "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Systemd,
    Launchd,
    Schtasks,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceAction {
    Install { print_only: bool },
    Status,
    Restart,
    Uninstall,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum LingerState {
    Enabled,
    Disabled,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct LingerStatus {
    pub state: LingerState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    pub managed_by_velvet: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled_now: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable_command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl LingerStatus {
    pub(super) fn is_enabled(&self) -> bool {
        self.state == LingerState::Enabled
    }

    pub(super) fn enable_command_str(&self) -> String {
        self.enable_command
            .clone()
            .unwrap_or_else(|| linger_sudo_command(self.user.as_deref()))
    }
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct ServiceStatus {
    pub manager: Kind,
    pub installed: bool,
    pub running: bool,
    pub pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub linger: Option<LingerStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_result: Option<i64>,
    pub path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl Kind {
    pub(crate) fn detect() -> Result<Self> {
        match std::env::consts::OS {
            "linux" => Ok(Self::Systemd),
            "macos" => Ok(Self::Launchd),
            "windows" => Ok(Self::Schtasks),
            _ => bail!("choose --systemd, --launchd, or --schtasks for this platform"),
        }
    }

    fn home_dir() -> Result<PathBuf> {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .context("HOME must be an absolute path")
    }

    pub(super) fn path(self) -> Result<PathBuf> {
        match self {
            Self::Systemd => {
                let home = Self::home_dir()?;
                let root = std::env::var_os("XDG_CONFIG_HOME")
                    .map(PathBuf::from)
                    .filter(|path| path.is_absolute())
                    .unwrap_or_else(|| home.join(".config"));
                Ok(root.join("systemd/user").join(UNIT))
            }
            Self::Launchd => Ok(Self::home_dir()?
                .join("Library/LaunchAgents")
                .join(format!("{LABEL}.plist"))),
            Self::Schtasks => Ok(schtasks_local_root()?
                .join("service")
                .join("VelvetBrain.xml")),
        }
    }

    pub(super) fn log_path(self) -> Result<Option<PathBuf>> {
        match self {
            Self::Systemd => Ok(None),
            Self::Launchd => Ok(Some(
                Self::home_dir()?.join("Library/Logs/velvet/brain.log"),
            )),
            Self::Schtasks => Ok(Some(
                schtasks_local_root()?.join("logs").join("velvet-brain.log"),
            )),
        }
    }
}

fn schtasks_local_root() -> Result<PathBuf> {
    if let Some(local) = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        return Ok(local.join("Velvet"));
    }
    if let Some(profile) = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        return Ok(profile.join("AppData").join("Local").join("Velvet"));
    }
    // Allow `--schtasks --print-only` rendering on Unix hosts in tests/CI.
    #[cfg(not(windows))]
    if let Some(home) = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        return Ok(home.join("AppData").join("Local").join("Velvet"));
    }
    bail!("LOCALAPPDATA or USERPROFILE must be an absolute path")
}

fn schtasks_user(print_only: bool) -> Result<String> {
    #[cfg(windows)]
    if !print_only && let Ok(sid) = crate::fs_acl::current_user_sid() {
        return Ok(sid);
    }
    let user = std::env::var("USERNAME")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let domain = std::env::var("USERDOMAIN")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    match (domain, user) {
        (Some(d), Some(u)) => Ok(format!("{d}\\{u}")),
        (None, Some(u)) => Ok(u),
        _ if print_only => Ok(r"DOMAIN\user".into()),
        _ => bail!("USERNAME must be set to register a Windows Task Scheduler job"),
    }
}

fn schtasks_executable(current: &Path) -> (PathBuf, bool) {
    if let Some(parent) = current.parent() {
        let windowless = parent.join("velvet-brainw.exe");
        if windowless.is_file() {
            return (windowless, true);
        }
    }
    (current.to_path_buf(), false)
}

fn current_uid() -> Option<u32> {
    #[cfg(unix)]
    {
        // SAFETY: getuid has no preconditions.
        Some(unsafe { libc::getuid() })
    }
    #[cfg(not(unix))]
    {
        None
    }
}

fn launchd_target() -> String {
    match current_uid() {
        Some(uid) => format!("gui/{uid}"),
        None => "gui/<uid>".into(),
    }
}

pub(super) async fn run(
    cli: &CliOptions,
    action: ServiceAction,
    kind: Option<Kind>,
) -> Result<Output> {
    match action {
        ServiceAction::Install { print_only } => install(cli, kind, print_only).await,
        ServiceAction::Status => status(kind).await,
        ServiceAction::Restart => restart(kind).await,
        ServiceAction::Uninstall => uninstall(kind).await,
    }
}

pub(super) async fn install(
    cli: &CliOptions,
    kind: Option<Kind>,
    print_only: bool,
) -> Result<Output> {
    let kind = kind.map_or_else(Kind::detect, Ok)?;
    let path = kind.path()?;
    let log_path = kind.log_path()?;
    let current_exe = std::env::current_exe()?;
    let (executable, windowless) = if matches!(kind, Kind::Schtasks) {
        schtasks_executable(&current_exe)
    } else {
        (current_exe, false)
    };
    let working_dir = std::env::current_dir()?;
    let config_path = absolute(&config_path(cli))?;
    let extra_ffmpeg = if matches!(kind, Kind::Launchd) {
        crate::tools::find_ffmpeg().filter(|p| {
            !p.starts_with("/opt/homebrew/bin/")
                && !p.starts_with("/usr/local/bin/")
                && !p.starts_with("/usr/bin/")
                && !p.starts_with("/bin/")
        })
    } else {
        None
    };
    let user = if matches!(kind, Kind::Schtasks) {
        Some(schtasks_user(print_only)?)
    } else {
        None
    };
    let content = render(
        kind,
        &executable,
        &working_dir,
        &config_path,
        log_path.as_deref(),
        extra_ffmpeg.as_deref(),
        user.as_deref(),
    )?;
    let target = launchd_target();
    let label = format!("{target}/{LABEL}");
    let file_arg = path.to_str().context("service path must be UTF-8")?;
    let systemd_user = if matches!(kind, Kind::Systemd) {
        current_linux_user()
    } else {
        None
    };
    let systemd_user_arg = systemd_user.as_deref().unwrap_or("<user>");
    let commands: Vec<Vec<&str>> = match kind {
        Kind::Systemd => vec![
            vec!["systemctl", "--user", "daemon-reload"],
            vec!["systemctl", "--user", "enable", "--now", UNIT],
            vec!["loginctl", "enable-linger", systemd_user_arg],
        ],
        Kind::Launchd => vec![
            vec!["launchctl", "print", &label],
            vec!["launchctl", "bootout", &label],
            vec!["launchctl", "enable", &label],
            vec!["launchctl", "bootstrap", &target, file_arg],
        ],
        Kind::Schtasks => vec![
            vec!["schtasks", "/Query", "/TN", SCHTASKS_NAME],
            vec!["schtasks", "/End", "/TN", SCHTASKS_NAME],
            vec![
                "schtasks",
                "/Create",
                "/TN",
                SCHTASKS_NAME,
                "/XML",
                file_arg,
                "/F",
            ],
            vec!["schtasks", "/Run", "/TN", SCHTASKS_NAME],
        ],
    };

    if print_only {
        let plan = commands
            .iter()
            .map(|args| {
                args.iter()
                    .map(|arg| shell_word(arg))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect::<Vec<_>>()
            .join("\n");
        let condition = match kind {
            Kind::Launchd => "\nRun bootout only if launchctl print succeeds.",
            Kind::Schtasks => "\nRun /End only if /Query succeeds.",
            Kind::Systemd => {
                "\nRun loginctl enable-linger only if user lingering is not already enabled (may require sudo on some distros)."
            }
        };
        let log_note = log_path
            .as_deref()
            .map(|p| format!("\nLog file: {}", p.display()))
            .unwrap_or_default();
        let human = format!(
            "{}\n\nCommands for {}:\n{plan}{condition}{log_note}",
            content.trim_end(),
            path.display()
        );
        let mut payload = json!({
            "manager": kind,
            "path": path,
            "log_path": log_path,
            "content": content,
            "commands": commands,
            "print_only": true,
            "installed": false,
            "started": false,
        });
        if matches!(kind, Kind::Schtasks) && !windowless {
            payload["windowless"] = json!(false);
        }
        return Ok(Output::new(payload)?.human(human));
    }

    #[cfg(unix)]
    if matches!(kind, Kind::Launchd) && unsafe { libc::geteuid() } == 0 {
        bail!(
            "do not run `velvet-brain service install` as root on macOS; run it as your normal user account"
        );
    }

    if let Some(log) = &log_path
        && let Some(log_dir) = log.parent()
    {
        fs::create_dir_all(log_dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(log_dir, fs::Permissions::from_mode(0o700));
        }
    }

    // Concurrent invocations for the same service must not unload each other's agent.
    let _lock = config::lock_for_update(&path)?;
    let disk_bytes = if matches!(kind, Kind::Schtasks) {
        encode_utf16le_bom(&content)
    } else {
        content.as_bytes().to_vec()
    };
    config::write_atomic(&path, &disk_bytes, false)?;

    let mut actions = Vec::new();
    let mut ok = true;
    let mut code: Option<&'static str> = None;
    let mut linger: Option<LingerStatus> = None;

    match kind {
        Kind::Systemd => {
            for argv in [
                &["systemctl", "--user", "daemon-reload"][..],
                &["systemctl", "--user", "enable", "--now", UNIT][..],
            ] {
                let action = execute(argv).await;
                ok = action.exit_code == Some(0);
                actions.push(action);
                if !ok {
                    break;
                }
            }
            if ok {
                let (linger_status, linger_actions) = ensure_systemd_linger(&path).await;
                actions.extend(linger_actions);
                if !linger_status.is_enabled() {
                    code = Some("linger_required");
                }
                linger = Some(linger_status);
            }
        }
        Kind::Launchd => {
            // Check whether the user GUI launchd domain is available (headless SSH may lack one).
            // Note: launchctl prints "Bad request." on line 1 and "Could not find domain..." on
            // line 2 with exit code 112, so inspect the full stderr and status code.
            let domain_argv = ["launchctl", "print", &target];
            let (domain_action, no_gui) = match run_output(&domain_argv).await {
                Ok(output) if output.status.success() => (
                    Action {
                        command: domain_argv.iter().map(|s| (*s).to_owned()).collect(),
                        exit_code: output.status.code(),
                        error: None,
                    },
                    false,
                ),
                Ok(output) => {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    let lower = stderr.to_ascii_lowercase();
                    let missing_gui = output.status.code() == Some(112)
                        || lower.contains("could not find domain")
                        || lower.contains("domain does not support")
                        || lower.contains("no such process");
                    let summary = stderr
                        .lines()
                        .map(str::trim)
                        .filter(|line| !line.is_empty())
                        .collect::<Vec<_>>()
                        .join(" ");
                    let msg = if summary.is_empty() {
                        "service manager command failed".into()
                    } else {
                        summary.chars().take(240).collect()
                    };
                    (
                        Action {
                            command: domain_argv.iter().map(|s| (*s).to_owned()).collect(),
                            exit_code: output.status.code(),
                            error: Some(msg),
                        },
                        missing_gui,
                    )
                }
                Err(error) => (
                    Action {
                        command: domain_argv.iter().map(|s| (*s).to_owned()).collect(),
                        exit_code: None,
                        error: Some(error.to_string()),
                    },
                    false,
                ),
            };
            if no_gui {
                actions.push(domain_action);
                ok = false;
                code = Some("no_gui_session");
            } else {
                let print_argv = ["launchctl", "print", &label];
                let probe = execute(&print_argv).await;
                let was_loaded = probe.exit_code == Some(0);
                actions.push(probe);

                if was_loaded {
                    let bootout_argv = ["launchctl", "bootout", &label];
                    let bootout = execute(&bootout_argv).await;
                    ok = bootout.exit_code == Some(0);
                    actions.push(bootout);
                    if ok {
                        // Wait for launchd to finish tearing down the previous agent so bootstrap
                        // does not hit the transient `Bootstrap failed: 5: Input/output error` race.
                        wait_for_launchd_unload(&label).await;
                    }
                }
                if ok {
                    let enable_argv = ["launchctl", "enable", &label];
                    let enable = execute(&enable_argv).await;
                    ok = enable.exit_code == Some(0);
                    actions.push(enable);
                }
                if ok {
                    let bootstrap_argv = ["launchctl", "bootstrap", &target, file_arg];
                    let mut bootstrap = execute(&bootstrap_argv).await;
                    if matches!(bootstrap.exit_code, Some(5 | 37)) {
                        // Retry once after a short settle + clean bootout for transient launchd I/O races.
                        tokio::time::sleep(Duration::from_millis(500)).await;
                        let _ = execute(&["launchctl", "bootout", &label]).await;
                        wait_for_launchd_unload(&label).await;
                        bootstrap = execute(&bootstrap_argv).await;
                    }
                    ok = bootstrap.exit_code == Some(0);
                    actions.push(bootstrap);
                }
            }
        }
        Kind::Schtasks => {
            let probe = execute(&["schtasks", "/Query", "/TN", SCHTASKS_NAME]).await;
            let existed = probe.exit_code == Some(0);
            actions.push(probe);
            if existed {
                let end = execute(&["schtasks", "/End", "/TN", SCHTASKS_NAME]).await;
                actions.push(end);
                wait_for_schtasks_stop().await;
            }
            let create = execute(&[
                "schtasks",
                "/Create",
                "/TN",
                SCHTASKS_NAME,
                "/XML",
                file_arg,
                "/F",
            ])
            .await;
            ok = create.exit_code == Some(0);
            actions.push(create);
            if ok {
                let run = execute(&["schtasks", "/Run", "/TN", SCHTASKS_NAME]).await;
                ok = run.exit_code == Some(0);
                actions.push(run);
            }
        }
    }

    let reboot_persistence = match kind {
        Kind::Systemd => ok && linger.as_ref().is_some_and(LingerStatus::is_enabled),
        Kind::Launchd | Kind::Schtasks => ok,
    };

    let human = if ok {
        let mut msg = if matches!(kind, Kind::Systemd) && !reboot_persistence {
            format!(
                "Installed and started Velvet Brain service ({:?}), but reboot persistence is not complete.\n  unit:    {}",
                kind,
                path.display()
            )
        } else {
            format!(
                "Installed and started Velvet Brain service ({:?}).\n  unit:    {}",
                kind,
                path.display()
            )
        };
        if let Some(log) = &log_path {
            msg.push_str(&format!("\n  log:     {}", log.display()));
        }
        if let Some(ref linger_status) = linger {
            match linger_status.state {
                LingerState::Enabled => {
                    let note = if linger_status.enabled_now == Some(true) {
                        "enabled (enabled automatically; persists after logout and reboot)"
                    } else {
                        "enabled (already enabled; persists after logout and reboot)"
                    };
                    msg.push_str(&format!("\n  linger:  {note}"));
                }
                LingerState::Disabled => {
                    msg.push_str(
                        "\n  linger:  disabled (Brain will stop on logout and will not start at boot)",
                    );
                    msg.push_str(&format!(
                        "\n  action:  {}",
                        linger_status.enable_command_str()
                    ));
                }
                LingerState::Unknown => {
                    msg.push_str(
                        "\n  linger:  unknown (could not enable or verify user lingering; Brain may stop on logout and not start at boot)",
                    );
                    msg.push_str(&format!(
                        "\n  action:  {}",
                        linger_status.enable_command_str()
                    ));
                }
            }
        }
        msg.push_str("\n  manage:  velvet-brain service status | restart | uninstall");
        msg
    } else if code == Some("no_gui_session") {
        format!(
            "Installed launchd plist at {}, but no macOS GUI session ({target}) is active.\nThe service will load automatically on next GUI login (for headless Macs, enable automatic login).",
            path.display()
        )
    } else {
        format!(
            "Installed service file at {}, but starting it failed. Check `velvet-brain service status`.",
            path.display()
        )
    };

    let mut payload = json!({
        "manager": kind,
        "path": path,
        "log_path": log_path,
        "installed": true,
        "started": ok,
        "reboot_persistence": reboot_persistence,
        "print_only": false,
        "code": code,
        "actions": actions,
    });
    if let Some(ref linger_status) = linger {
        payload["linger"] = serde_json::to_value(linger_status)?;
    }
    if matches!(kind, Kind::Schtasks) && !windowless {
        payload["windowless"] = json!(false);
    }

    Ok(Output::new(payload)?.human(human).failed(!ok))
}

async fn wait_for_launchd_unload(label: &str) {
    let probe = ["launchctl", "print", label];
    for _ in 0..50 {
        if execute(&probe).await.exit_code != Some(0) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn wait_for_schtasks_stop() {
    // Wait up to 10 s for the task to leave the running state (`IgnoreNew` drops `/Run` otherwise).
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        let (_, _, running, _) = query_schtasks().await;
        if running != Some(true) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn query_schtasks() -> (bool, Option<bool>, Option<bool>, Option<i64>) {
    let xml_out = match tokio::time::timeout(
        Duration::from_secs(10),
        process::tokio_command("schtasks")
            .args(["/Query", "/TN", SCHTASKS_NAME, "/XML"])
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    {
        Ok(Ok(out)) if out.status.success() => out.stdout,
        _ => return (false, None, Some(false), None),
    };
    let enabled = parse_task_xml_enabled(&decode_task_xml(&xml_out));

    let csv_out = tokio::time::timeout(
        Duration::from_secs(10),
        process::tokio_command("schtasks")
            .args(["/Query", "/TN", SCHTASKS_NAME, "/FO", "CSV", "/NH", "/V"])
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()
    .and_then(|r| r.ok())
    .filter(|out| out.status.success());

    let last_result = csv_out.and_then(|out| {
        let text = String::from_utf8_lossy(&out.stdout);
        let first_line = text.lines().find(|l| !l.trim().is_empty())?;
        let fields = parse_csv_fields(first_line);
        // Field index 6 in `schtasks /Query /FO CSV /NH /V` is numeric `Last Result`
        // (locale-independent; 267009 / 0x41301 == SCHED_S_TASK_RUNNING).
        fields.get(6)?.trim().parse::<i64>().ok()
    });
    let running = last_result.map(|code| code == SCHED_S_TASK_RUNNING);
    (true, Some(enabled), running, last_result)
}

pub(super) async fn status(kind: Option<Kind>) -> Result<Output> {
    let kind = kind.map_or_else(Kind::detect, Ok)?;
    let status = inspect_service(kind).await?;
    let state = if status.running {
        "running"
    } else if status.installed {
        "stopped"
    } else {
        "not installed"
    };
    let mut human = format!(
        "Velvet Brain service ({:?}): {state}\n  unit: {}",
        status.manager,
        status.path.display()
    );
    if let Some(pid) = status.pid {
        human.push_str(&format!("\n  pid:  {pid}"));
    }
    if let Some(ref linger) = status.linger {
        match linger.state {
            LingerState::Enabled => {
                human.push_str("\n  linger: enabled");
            }
            LingerState::Disabled => {
                human.push_str(&format!(
                    "\n  linger: disabled (stops on logout / does not start at boot; run: {})",
                    linger.enable_command_str()
                ));
            }
            LingerState::Unknown => {
                human.push_str(&format!(
                    "\n  linger: unknown (could not verify user lingering; run: {})",
                    linger.enable_command_str()
                ));
            }
        }
    }
    if let Some(log) = &status.log_path {
        human.push_str(&format!("\n  log:  {}", log.display()));
    }
    if let Some(detail) = &status.detail {
        human.push_str(&format!("\n  info: {detail}"));
    }
    Ok(Output::new(&status)?.human(human).failed(!status.running))
}

pub(super) async fn restart(kind: Option<Kind>) -> Result<Output> {
    let kind = kind.map_or_else(Kind::detect, Ok)?;
    let path = kind.path()?;
    if !matches!(kind, Kind::Schtasks) && !path.is_file() {
        bail!(
            "service is not installed at {}; run `velvet-brain service install` first",
            path.display()
        );
    }
    let _lock = if path.is_file() {
        Some(config::lock_for_update(&path)?)
    } else {
        None
    };
    let mut actions = Vec::new();
    let ok = match kind {
        Kind::Systemd => {
            let action = execute(&["systemctl", "--user", "restart", UNIT]).await;
            let ok = action.exit_code == Some(0);
            actions.push(action);
            ok
        }
        Kind::Launchd => {
            let target = launchd_target();
            let label = format!("{target}/{LABEL}");
            let file_arg = path.to_str().context("service path must be UTF-8")?;
            let probe = execute(&["launchctl", "print", &label]).await;
            let loaded = probe.exit_code == Some(0);
            actions.push(probe);
            let action = if loaded {
                execute(&["launchctl", "kickstart", "-k", &label]).await
            } else {
                execute(&["launchctl", "bootstrap", &target, file_arg]).await
            };
            let ok = action.exit_code == Some(0);
            actions.push(action);
            ok
        }
        Kind::Schtasks => {
            let query = execute(&["schtasks", "/Query", "/TN", SCHTASKS_NAME]).await;
            let exists = query.exit_code == Some(0);
            actions.push(query);
            if !exists {
                bail!(
                    "service {SCHTASKS_NAME} is not installed; run `velvet-brain service install` first"
                );
            }
            let end = execute(&["schtasks", "/End", "/TN", SCHTASKS_NAME]).await;
            actions.push(end);
            wait_for_schtasks_stop().await;
            let run = execute(&["schtasks", "/Run", "/TN", SCHTASKS_NAME]).await;
            let ok = run.exit_code == Some(0);
            actions.push(run);
            ok
        }
    };
    let human = if ok {
        format!("Restarted Velvet Brain service ({:?}).", kind)
    } else {
        format!("Failed to restart Velvet Brain service ({:?}).", kind)
    };
    Ok(Output::new(json!({
        "manager": kind, "path": path, "restarted": ok, "actions": actions,
    }))?
    .human(human)
    .failed(!ok))
}

fn remove_lock_if_exists(path: &Path) {
    if let Some(name) = path.file_name() {
        let mut lock_name = name.to_os_string();
        lock_name.push(".lock");
        let _ = fs::remove_file(path.with_file_name(lock_name));
    }
}

pub(super) async fn uninstall(kind: Option<Kind>) -> Result<Output> {
    let kind = kind.map_or_else(Kind::detect, Ok)?;
    let path = kind.path()?;
    let existed = path.is_file();
    let _lock = if existed {
        Some(config::lock_for_update(&path)?)
    } else {
        None
    };
    let mut actions = Vec::new();
    let mut stopped_ok = true;
    let mut task_removed = false;
    match kind {
        Kind::Systemd => {
            if existed {
                let disable = execute(&["systemctl", "--user", "disable", "--now", UNIT]).await;
                stopped_ok = disable.exit_code == Some(0);
                actions.push(disable);
            }
        }
        Kind::Launchd => {
            let label = format!("{}/{LABEL}", launchd_target());
            let probe = execute(&["launchctl", "print", &label]).await;
            let loaded = probe.exit_code == Some(0);
            actions.push(probe);
            if loaded {
                let bootout = execute(&["launchctl", "bootout", &label]).await;
                stopped_ok = bootout.exit_code == Some(0);
                actions.push(bootout);
                if stopped_ok {
                    wait_for_launchd_unload(&label).await;
                }
            }
        }
        Kind::Schtasks => {
            let query = execute(&["schtasks", "/Query", "/TN", SCHTASKS_NAME]).await;
            let exists = query.exit_code == Some(0);
            actions.push(query);
            if exists {
                let end = execute(&["schtasks", "/End", "/TN", SCHTASKS_NAME]).await;
                actions.push(end);
                // Confirm the task actually stopped before deleting it so open files
                // (velvet.db, velvet-brainw.exe) are released cleanly.
                wait_for_schtasks_stop().await;
                let del = execute(&["schtasks", "/Delete", "/TN", SCHTASKS_NAME, "/F"]).await;
                stopped_ok = del.exit_code == Some(0);
                task_removed = stopped_ok;
                actions.push(del);
            }
        }
    }
    if !stopped_ok {
        let human = format!(
            "Failed to stop running Velvet Brain service ({:?}); kept {} intact.",
            kind,
            path.display()
        );
        return Ok(Output::new(json!({
            "manager": kind, "path": path, "removed": false, "actions": actions,
        }))?
        .human(human)
        .failed(true));
    }
    let file_removed = match fs::remove_file(&path) {
        Ok(()) => true,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(err) => {
            return Err(err).with_context(|| format!("failed to remove {}", path.display()));
        }
    };
    let removed = file_removed || task_removed;
    let mut linger_disabled = false;
    let mut linger_preserved = false;
    let mut linger_warning: Option<String> = None;
    if matches!(kind, Kind::Systemd) {
        if removed {
            actions.push(execute(&["systemctl", "--user", "daemon-reload"]).await);
        }
        let user = current_linux_user();
        let managed = linger_managed_by_velvet(&path, user.as_deref());
        if managed {
            if let Some(ref username) = user {
                let current_state =
                    detect_linger_state(Some(username), Path::new(SYSTEMD_LINGER_DIR)).await;
                if current_state == LingerState::Disabled {
                    remove_linger_marker(&path);
                } else {
                    let disable = execute(&["loginctl", "disable-linger", username.as_str()]).await;
                    let disabled_ok = disable.exit_code == Some(0);
                    actions.push(disable);
                    remove_linger_marker(&path);
                    if disabled_ok {
                        linger_disabled = true;
                    } else {
                        linger_warning = Some(format!(
                            "Could not disable user lingering automatically; run `{}` if you no longer need it.",
                            linger_disable_sudo_command(username)
                        ));
                    }
                }
            } else {
                remove_linger_marker(&path);
            }
        } else if removed {
            let current_state =
                detect_linger_state(user.as_deref(), Path::new(SYSTEMD_LINGER_DIR)).await;
            if current_state == LingerState::Enabled {
                linger_preserved = true;
            }
            remove_linger_marker(&path);
        }
    }
    drop(_lock);
    remove_lock_if_exists(&path);
    let mut human = if removed {
        format!(
            "Uninstalled Velvet Brain service ({:?}) and removed {}. Config, data, and logs were preserved.",
            kind,
            path.display()
        )
    } else {
        format!("Velvet Brain service ({:?}) was not installed.", kind)
    };
    if linger_disabled {
        human.push_str("\nDisabled Linux user lingering that Velvet had enabled.");
    } else if linger_preserved {
        human.push_str("\nPre-existing Linux user lingering was left enabled.");
    } else if let Some(ref warn) = linger_warning {
        human.push_str(&format!("\nNote: {warn}"));
    }
    let mut payload = json!({
        "manager": kind,
        "path": path,
        "removed": removed,
        "actions": actions,
    });
    if matches!(kind, Kind::Systemd) {
        payload["linger_disabled"] = json!(linger_disabled);
        payload["linger_preserved"] = json!(linger_preserved);
        if let Some(ref warn) = linger_warning {
            payload["linger_warning"] = json!(warn);
        }
    }
    Ok(Output::new(payload)?.human(human))
}

pub(super) async fn inspect_local_service() -> Option<ServiceStatus> {
    let kind = Kind::detect().ok()?;
    inspect_service(kind).await.ok()
}

async fn inspect_service(kind: Kind) -> Result<ServiceStatus> {
    let path = kind.path()?;
    let log_path = kind.log_path()?;
    let installed = path.is_file();
    match kind {
        Kind::Launchd => {
            let label = format!("{}/{LABEL}", launchd_target());
            let out = run_output(&["launchctl", "print", &label]).await;
            match out {
                Ok(output) if output.status.success() => {
                    let stdout = String::from_utf8_lossy(&output.stdout);
                    let (running, pid) = parse_launchctl_print(&stdout);
                    Ok(ServiceStatus {
                        manager: kind,
                        installed,
                        running,
                        pid,
                        enabled: None,
                        linger: None,
                        last_result: None,
                        path,
                        log_path,
                        detail: (!running)
                            .then(|| "loaded in launchd, not currently running".into()),
                    })
                }
                Ok(_) => Ok(ServiceStatus {
                    manager: kind,
                    installed,
                    running: false,
                    pid: None,
                    enabled: None,
                    linger: None,
                    last_result: None,
                    path,
                    log_path,
                    detail: installed.then(|| "plist installed, not loaded in launchd".into()),
                }),
                Err(err) => Ok(ServiceStatus {
                    manager: kind,
                    installed,
                    running: false,
                    pid: None,
                    enabled: None,
                    linger: None,
                    last_result: None,
                    path,
                    log_path,
                    detail: Some(format!("could not query launchctl: {err}")),
                }),
            }
        }
        Kind::Systemd => {
            let out = run_output(&["systemctl", "--user", "is-active", UNIT]).await;
            let running = out.as_ref().is_ok_and(|o| o.status.success());
            let pid = if running {
                run_output(&[
                    "systemctl",
                    "--user",
                    "show",
                    "--property=MainPID",
                    "--value",
                    UNIT,
                ])
                .await
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .trim()
                        .parse::<u32>()
                        .ok()
                })
                .filter(|p| *p > 0)
            } else {
                None
            };
            let linger = inspect_systemd_linger(&path).await;
            Ok(ServiceStatus {
                manager: kind,
                installed,
                running,
                pid,
                enabled: None,
                linger: Some(linger),
                last_result: None,
                path,
                log_path,
                detail: None,
            })
        }
        Kind::Schtasks => {
            let (registered, enabled, running, last_result) = query_schtasks().await;
            let is_running = running == Some(true);
            let detail = if !registered && installed {
                Some("task XML exists on disk, not registered in Task Scheduler".into())
            } else if registered && enabled == Some(false) {
                Some("task is registered in Task Scheduler but disabled".into())
            } else {
                None
            };
            Ok(ServiceStatus {
                manager: kind,
                installed: registered,
                running: is_running,
                pid: None,
                enabled,
                linger: None,
                last_result,
                path,
                log_path,
                detail,
            })
        }
    }
}

fn sanitize_username(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.starts_with('-')
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    Some(trimmed.to_owned())
}

#[cfg(unix)]
fn unix_effective_username() -> Option<String> {
    use std::ffi::CStr;
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let mut buf_len = 1024usize;
    for _ in 0..4 {
        let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut buf = vec![0u8; buf_len];
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: `pwd`, `buf`, and `result` are valid for the duration of `getpwuid_r`.
        let rc = unsafe {
            libc::getpwuid_r(
                uid,
                pwd.as_mut_ptr(),
                buf.as_mut_ptr().cast::<libc::c_char>(),
                buf.len(),
                &mut result,
            )
        };
        if rc == 0 {
            if result.is_null() {
                return None;
            }
            // SAFETY: `rc == 0` with non-null `result` guarantees `pwd` is initialized.
            let pwd = unsafe { pwd.assume_init() };
            if pwd.pw_name.is_null() {
                return None;
            }
            let name = unsafe { CStr::from_ptr(pwd.pw_name) }
                .to_str()
                .ok()?
                .to_owned();
            return Some(name);
        }
        if rc == libc::ERANGE {
            buf_len *= 2;
            continue;
        }
        return None;
    }
    None
}

fn current_linux_user() -> Option<String> {
    #[cfg(unix)]
    if let Some(name) = unix_effective_username().and_then(|u| sanitize_username(&u)) {
        return Some(name);
    }
    for key in ["USER", "LOGNAME"] {
        if let Ok(val) = std::env::var(key)
            && let Some(clean) = sanitize_username(&val)
        {
            return Some(clean);
        }
    }
    None
}

fn linger_sudo_command(user: Option<&str>) -> String {
    match user {
        Some(u) => format!("sudo loginctl enable-linger {}", shell_word(u)),
        None => "sudo loginctl enable-linger \"$USER\"".into(),
    }
}

fn linger_disable_sudo_command(user: &str) -> String {
    format!("sudo loginctl disable-linger {}", shell_word(user))
}

fn linger_marker_path(unit_path: &Path) -> PathBuf {
    unit_path.with_file_name(LINGER_MARKER_NAME)
}

fn linger_managed_by_velvet(unit_path: &Path, user: Option<&str>) -> bool {
    let Some(user) = user else {
        return false;
    };
    let Ok(raw) = fs::read_to_string(linger_marker_path(unit_path)) else {
        return false;
    };
    raw.trim() == user
}

fn write_linger_marker(unit_path: &Path, user: &str) -> Result<()> {
    config::write_atomic(
        &linger_marker_path(unit_path),
        format!("{user}\n").as_bytes(),
        false,
    )?;
    Ok(())
}

fn remove_linger_marker(unit_path: &Path) {
    let _ = fs::remove_file(linger_marker_path(unit_path));
}

fn parse_loginctl_linger(stdout: &str) -> Option<LingerState> {
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let value = trimmed
            .strip_prefix("Linger=")
            .or_else(|| trimmed.strip_prefix("linger="))
            .unwrap_or(trimmed)
            .trim();
        if value.eq_ignore_ascii_case("yes") || value.eq_ignore_ascii_case("true") || value == "1" {
            return Some(LingerState::Enabled);
        }
        if value.eq_ignore_ascii_case("no") || value.eq_ignore_ascii_case("false") || value == "0" {
            return Some(LingerState::Disabled);
        }
    }
    None
}

fn detect_linger_from_dir(linger_dir: &Path, user: &str) -> LingerState {
    if !linger_dir.is_dir() {
        return LingerState::Unknown;
    }
    match fs::metadata(linger_dir.join(user)) {
        Ok(_) => LingerState::Enabled,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => LingerState::Disabled,
        Err(_) => LingerState::Unknown,
    }
}

async fn detect_linger_state(user: Option<&str>, linger_dir: &Path) -> LingerState {
    let Some(user) = user else {
        return LingerState::Unknown;
    };
    if let Ok(output) = run_output(&["loginctl", "show-user", "--property=Linger", user]).await
        && output.status.success()
        && let Some(state) = parse_loginctl_linger(&String::from_utf8_lossy(&output.stdout))
    {
        return state;
    }
    detect_linger_from_dir(linger_dir, user)
}

async fn inspect_systemd_linger(unit_path: &Path) -> LingerStatus {
    let user = current_linux_user();
    let state = detect_linger_state(user.as_deref(), Path::new(SYSTEMD_LINGER_DIR)).await;
    let managed_by_velvet =
        state == LingerState::Enabled && linger_managed_by_velvet(unit_path, user.as_deref());
    let enable_command =
        (state != LingerState::Enabled).then(|| linger_sudo_command(user.as_deref()));
    LingerStatus {
        state,
        user,
        managed_by_velvet,
        enabled_now: None,
        enable_command,
        detail: None,
    }
}

pub(super) async fn ensure_systemd_linger_locked(unit_path: &Path) -> (LingerStatus, Vec<Action>) {
    let _lock = config::lock_for_update(unit_path).ok();
    ensure_systemd_linger(unit_path).await
}

async fn ensure_systemd_linger(unit_path: &Path) -> (LingerStatus, Vec<Action>) {
    let user = current_linux_user();
    let linger_dir = Path::new(SYSTEMD_LINGER_DIR);
    let initial_state = detect_linger_state(user.as_deref(), linger_dir).await;
    let mut actions = Vec::new();

    if initial_state == LingerState::Enabled {
        let managed_by_velvet = linger_managed_by_velvet(unit_path, user.as_deref());
        return (
            LingerStatus {
                state: LingerState::Enabled,
                user,
                managed_by_velvet,
                enabled_now: Some(false),
                enable_command: None,
                detail: None,
            },
            actions,
        );
    }

    let Some(ref username) = user else {
        return (
            LingerStatus {
                state: initial_state,
                user: None,
                managed_by_velvet: false,
                enabled_now: Some(false),
                enable_command: Some(linger_sudo_command(None)),
                detail: Some("could not determine current Linux username".into()),
            },
            actions,
        );
    };

    let enable_action = execute(&["loginctl", "enable-linger", username.as_str()]).await;
    let enabled_ok = enable_action.exit_code == Some(0);
    let enable_err = enable_action.error.clone();
    actions.push(enable_action);

    if enabled_ok {
        let mut managed_by_velvet = linger_managed_by_velvet(unit_path, Some(username));
        if initial_state == LingerState::Disabled
            && write_linger_marker(unit_path, username).is_ok()
        {
            managed_by_velvet = true;
        }
        return (
            LingerStatus {
                state: LingerState::Enabled,
                user,
                managed_by_velvet,
                enabled_now: Some(true),
                enable_command: None,
                detail: None,
            },
            actions,
        );
    }

    let enable_cmd = linger_sudo_command(Some(username));
    (
        LingerStatus {
            state: initial_state,
            user,
            managed_by_velvet: false,
            enabled_now: Some(false),
            enable_command: Some(enable_cmd),
            detail: enable_err,
        },
        actions,
    )
}

fn parse_launchctl_print(stdout: &str) -> (bool, Option<u32>) {
    let mut running = false;
    let mut pid = None;
    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("state = ") {
            if rest.trim() == "running" {
                running = true;
            }
        } else if let Some(rest) = trimmed.strip_prefix("pid = ")
            && let Ok(parsed) = rest.trim().parse::<u32>()
            && parsed > 0
        {
            pid = Some(parsed);
        }
    }
    (running || pid.is_some(), pid)
}

#[derive(Serialize)]
pub(super) struct Action {
    command: Vec<String>,
    exit_code: Option<i32>,
    error: Option<String>,
}

async fn run_output(argv: &[&str]) -> std::io::Result<std::process::Output> {
    let mut command = process::tokio_command(argv[0]);
    command
        .args(&argv[1..])
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null());
    tokio::time::timeout(Duration::from_secs(30), command.output())
        .await
        .unwrap_or_else(|_| {
            Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "service manager command timed out",
            ))
        })
}

async fn execute(argv: &[&str]) -> Action {
    let (exit_code, error) = match run_output(argv).await {
        Ok(output) if output.status.success() => (output.status.code(), None),
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let first_line = stderr
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .map(|line| line.chars().take(240).collect::<String>());
            (
                output.status.code(),
                Some(first_line.unwrap_or_else(|| "service manager command failed".into())),
            )
        }
        Err(error) => (None, Some(error.to_string())),
    };
    Action {
        command: argv.iter().map(|s| (*s).to_owned()).collect(),
        exit_code,
        error,
    }
}

fn escape_xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Quote a single Windows CreateProcess / CommandLineToArgvW argument.
fn quote_windows_arg(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(ch);
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

fn encode_utf16le_bom(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(2 + text.len() * 2);
    bytes.extend_from_slice(&[0xFF, 0xFE]);
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

fn decode_task_xml(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| u16::from_le_bytes(pair))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

fn parse_task_xml_enabled(xml: &str) -> bool {
    let settings = xml
        .split_once("<Settings>")
        .and_then(|(_, rest)| rest.split_once("</Settings>"))
        .map(|(inner, _)| inner)
        .unwrap_or(xml);
    !settings
        .to_ascii_lowercase()
        .contains("<enabled>false</enabled>")
}

fn parse_csv_fields(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' if in_quotes => {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    cur.push('"');
                } else {
                    in_quotes = false;
                }
            }
            '"' if cur.is_empty() => in_quotes = true,
            ',' if !in_quotes => {
                fields.push(std::mem::take(&mut cur));
            }
            _ => cur.push(ch),
        }
    }
    fields.push(cur);
    fields
}

fn checked_path(p: &Path) -> Result<&str> {
    p.to_str()
        .filter(|s| !s.chars().any(char::is_control))
        .context("service paths must be UTF-8 and contain no control characters")
}

fn render(
    kind: Kind,
    executable: &Path,
    working_dir: &Path,
    config: &Path,
    log_path: Option<&Path>,
    extra_ffmpeg: Option<&Path>,
    user: Option<&str>,
) -> Result<String> {
    let path = |p: &Path| -> Result<String> {
        let text = checked_path(p)?;
        Ok(match kind {
            Kind::Systemd => format!(
                "\"{}\"",
                text.replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('%', "%%")
            ),
            Kind::Launchd | Kind::Schtasks => escape_xml(text),
        })
    };
    let executable = path(executable)?;
    let directory = match kind {
        // WorkingDirectory takes a literal path, unlike the ExecStart argv parser.
        // A final /. keeps trailing spaces or a backslash inside the path.
        Kind::Systemd => {
            let dir = checked_path(working_dir)?;
            format!("{}/.", dir.replace('%', "%%"))
        }
        Kind::Launchd | Kind::Schtasks => path(working_dir)?,
    };
    let config_raw = checked_path(config)?;
    let config_escaped = path(config)?;

    Ok(match kind {
        Kind::Systemd => format!(
            "[Unit]\nDescription=Velvet Brain\n\n[Service]\nExecStart=:{executable} serve --config {config_escaped}\nWorkingDirectory={directory}\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n"
        ),
        Kind::Launchd => {
            let mut env_entries = format!(
                "    <key>PATH</key><string>{}</string>\n",
                escape_xml(LAUNCHD_PATH)
            );
            if let Some(ffmpeg) = extra_ffmpeg {
                env_entries.push_str(&format!(
                    "    <key>VELVET_FFMPEG</key><string>{}</string>\n",
                    path(ffmpeg)?
                ));
            }
            let log_entries = if let Some(log) = log_path {
                let escaped = path(log)?;
                format!(
                    "  <key>StandardOutPath</key><string>{escaped}</string>\n  <key>StandardErrorPath</key><string>{escaped}</string>\n"
                )
            } else {
                String::new()
            };
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key><array>
    <string>{executable}</string><string>serve</string>
    <string>--config</string><string>{config_escaped}</string>
  </array>
  <key>WorkingDirectory</key><string>{directory}</string>
  <key>EnvironmentVariables</key><dict>
{env_entries}  </dict>
{log_entries}  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ThrottleInterval</key><integer>10</integer>
  <key>ExitTimeOut</key><integer>20</integer>
  <key>ProcessType</key><string>Interactive</string>
  <key>SoftResourceLimits</key><dict><key>NumberOfFiles</key><integer>8192</integer></dict>
</dict></plist>
"#
            )
        }
        Kind::Schtasks => {
            let user_raw = user
                .filter(|s| !s.chars().any(char::is_control))
                .context("Windows task user must not contain control characters")?;
            let user_xml = escape_xml(user_raw);
            let quoted_config = escape_xml(&quote_windows_arg(config_raw));
            let arguments = if let Some(log) = log_path {
                let log_raw = checked_path(log)?;
                let quoted_log = escape_xml(&quote_windows_arg(log_raw));
                format!("serve --config {quoted_config} --log-file {quoted_log}")
            } else {
                format!("serve --config {quoted_config}")
            };
            format!(
                r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Velvet Brain. Installed by velvet-brain service install.</Description>
    <URI>{SCHTASKS_NAME}</URI>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user_xml}</UserId>
      <Delay>PT10S</Delay>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user_xml}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
    <RestartOnFailure>
      <Interval>PT1M</Interval>
      <Count>999</Count>
    </RestartOnFailure>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{executable}</Command>
      <Arguments>{arguments}</Arguments>
      <WorkingDirectory>{directory}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>
"#
            )
        }
    })
}

fn shell_word(arg: &str) -> String {
    if arg
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"/-.{}_".contains(&b))
    {
        arg.into()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_valid_escaped_schtasks_xml_and_utf16le_bom() {
        let xml = render(
            Kind::Schtasks,
            Path::new(r"C:\Users\me\AppData\Local\Velvet\bin\velvet-brainw.exe"),
            Path::new(r"C:\Users\me"),
            Path::new(r"C:\Users\me\AppData\Roaming\Velvet\config & unusual % name.toml"),
            Some(Path::new(
                r"C:\Users\me\AppData\Local\Velvet\logs\velvet-brain.log",
            )),
            None,
            Some(r"PC\alice"),
        )
        .unwrap();
        assert!(xml.contains("<URI>\\Velvet\\VelvetBrain</URI>"));
        assert!(xml.contains("<UserId>PC\\alice</UserId>"));
        assert!(xml.contains("<LogonType>InteractiveToken</LogonType>"));
        assert!(xml.contains("<RunLevel>LeastPrivilege</RunLevel>"));
        assert!(xml.contains("serve --config &quot;C:\\Users\\me\\AppData\\Roaming\\Velvet\\config &amp; unusual % name.toml&quot;"));
        assert!(xml.contains(
            "--log-file &quot;C:\\Users\\me\\AppData\\Local\\Velvet\\logs\\velvet-brain.log&quot;"
        ));
        assert!(parse_task_xml_enabled(&xml));

        let encoded = encode_utf16le_bom(&xml);
        assert_eq!(&encoded[..2], &[0xFF, 0xFE]);
        assert_eq!(decode_task_xml(&encoded), xml);
    }

    #[test]
    fn windows_arg_quoting_handles_trailing_backslashes_and_quotes() {
        assert_eq!(quote_windows_arg(r"C:\Dir\"), r#""C:\Dir\\""#);
        assert_eq!(quote_windows_arg(r#"a"b"#), r#""a\"b""#);
    }

    #[test]
    fn parses_schtasks_csv_last_result_independent_of_locale() {
        let row = r#""PC","\Velvet\VelvetBrain","N/A","Läuft","Logon","N/A","267009","User""#;
        let fields = parse_csv_fields(row);
        assert_eq!(fields[6].parse::<i64>().unwrap(), SCHED_S_TASK_RUNNING);
    }

    #[test]
    fn detects_disabled_settings_in_task_xml() {
        let disabled = "<Task><Settings><Enabled>false</Enabled></Settings></Task>";
        assert!(!parse_task_xml_enabled(disabled));
    }

    #[test]
    fn parses_launchctl_print_running_state_and_pid() {
        let sample = "gui/501/tv.getvelvet.brain = {\n\tstate = running\n\tpid = 4812\n}\n";
        assert_eq!(parse_launchctl_print(sample), (true, Some(4812)));
        let stopped = "gui/501/tv.getvelvet.brain = {\n\tstate = not running\n}\n";
        assert_eq!(parse_launchctl_print(stopped), (false, None));
    }

    #[test]
    fn launchd_plist_contains_homebrew_path_logs_and_rlimit() {
        let plist = render(
            Kind::Launchd,
            Path::new("/Users/user/.local/bin/velvet-brain"),
            Path::new("/Users/user/Velvet & Media <Dir>"),
            Path::new("/Users/user/.config/velvet/config & 'quotes'.toml"),
            Some(Path::new("/Users/user/Library/Logs/velvet/brain.log")),
            Some(Path::new("/opt/local/bin/ffmpeg")),
            None,
        )
        .unwrap();
        assert!(plist.contains("/opt/homebrew/bin:/usr/local/bin"));
        assert!(plist.contains("<key>VELVET_FFMPEG</key><string>/opt/local/bin/ffmpeg</string>"));
        assert!(plist.contains(
            "<key>StandardOutPath</key><string>/Users/user/Library/Logs/velvet/brain.log</string>"
        ));
        assert!(plist.contains("<key>NumberOfFiles</key><integer>8192</integer>"));
        assert!(plist.contains("<key>ProcessType</key><string>Interactive</string>"));
        assert!(plist.contains("Velvet &amp; Media &lt;Dir&gt;"));
        assert!(plist.contains("config &amp; &apos;quotes&apos;.toml"));
    }

    #[test]
    fn parses_loginctl_linger_property_values() {
        assert_eq!(
            parse_loginctl_linger("Linger=yes\n"),
            Some(LingerState::Enabled)
        );
        assert_eq!(
            parse_loginctl_linger("Linger=no\n"),
            Some(LingerState::Disabled)
        );
        assert_eq!(
            parse_loginctl_linger("linger=true"),
            Some(LingerState::Enabled)
        );
        assert_eq!(
            parse_loginctl_linger("linger=false"),
            Some(LingerState::Disabled)
        );
        assert_eq!(parse_loginctl_linger("yes\n"), Some(LingerState::Enabled));
        assert_eq!(parse_loginctl_linger("no\n"), Some(LingerState::Disabled));
        assert_eq!(parse_loginctl_linger("1"), Some(LingerState::Enabled));
        assert_eq!(parse_loginctl_linger("0"), Some(LingerState::Disabled));
        assert_eq!(
            parse_loginctl_linger("\n  Linger=yes  \n"),
            Some(LingerState::Enabled)
        );
        assert_eq!(parse_loginctl_linger(""), None);
        assert_eq!(parse_loginctl_linger("Linger=maybe"), None);
    }

    #[test]
    fn detects_linger_from_systemd_linger_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("does-not-exist");
        assert_eq!(
            detect_linger_from_dir(&missing, "alice"),
            LingerState::Unknown
        );

        let linger_dir = tmp.path().join("linger");
        fs::create_dir_all(&linger_dir).unwrap();
        assert_eq!(
            detect_linger_from_dir(&linger_dir, "alice"),
            LingerState::Disabled
        );

        fs::write(linger_dir.join("alice"), b"").unwrap();
        assert_eq!(
            detect_linger_from_dir(&linger_dir, "alice"),
            LingerState::Enabled
        );
        assert_eq!(
            detect_linger_from_dir(&linger_dir, "bob"),
            LingerState::Disabled
        );
    }

    #[test]
    fn sanitizes_usernames_and_formats_sudo_linger_commands() {
        assert_eq!(sanitize_username("alice"), Some("alice".into()));
        assert_eq!(sanitize_username(" pi_user-1 "), Some("pi_user-1".into()));
        assert_eq!(sanitize_username(""), None);
        assert_eq!(sanitize_username("."), None);
        assert_eq!(sanitize_username(".."), None);
        assert_eq!(sanitize_username("-root"), None);
        assert_eq!(sanitize_username("../root"), None);
        assert_eq!(sanitize_username("a/b"), None);
        assert_eq!(sanitize_username("a b"), None);
        assert_eq!(sanitize_username("alice\n"), Some("alice".into()));
        assert_eq!(sanitize_username("ali\x07ce"), None);

        assert_eq!(
            linger_sudo_command(Some("alice")),
            "sudo loginctl enable-linger alice"
        );
        assert_eq!(
            linger_sudo_command(None),
            "sudo loginctl enable-linger \"$USER\""
        );
        assert_eq!(
            linger_disable_sudo_command("alice"),
            "sudo loginctl disable-linger alice"
        );
    }

    #[test]
    fn linger_marker_tracks_only_matching_velvet_managed_user() {
        let tmp = tempfile::tempdir().unwrap();
        let unit = tmp.path().join(UNIT);
        assert!(!linger_managed_by_velvet(&unit, Some("alice")));

        write_linger_marker(&unit, "alice").unwrap();
        assert!(linger_managed_by_velvet(&unit, Some("alice")));
        assert!(!linger_managed_by_velvet(&unit, Some("bob")));
        assert!(!linger_managed_by_velvet(&unit, None));

        remove_linger_marker(&unit);
        assert!(!linger_managed_by_velvet(&unit, Some("alice")));
    }

    #[test]
    fn linger_status_serializes_cleanly_for_enabled_and_disabled() {
        let enabled = LingerStatus {
            state: LingerState::Enabled,
            user: Some("alice".into()),
            managed_by_velvet: true,
            enabled_now: Some(true),
            enable_command: None,
            detail: None,
        };
        let v = serde_json::to_value(&enabled).unwrap();
        assert_eq!(v["state"], "enabled");
        assert_eq!(v["user"], "alice");
        assert_eq!(v["managed_by_velvet"], true);
        assert_eq!(v["enabled_now"], true);
        assert!(v.get("enable_command").is_none());

        let disabled = LingerStatus {
            state: LingerState::Disabled,
            user: Some("alice".into()),
            managed_by_velvet: false,
            enabled_now: Some(false),
            enable_command: Some("sudo loginctl enable-linger alice".into()),
            detail: Some("Interactive authentication required.".into()),
        };
        let v = serde_json::to_value(&disabled).unwrap();
        assert_eq!(v["state"], "disabled");
        assert_eq!(v["managed_by_velvet"], false);
        assert_eq!(v["enable_command"], "sudo loginctl enable-linger alice");
        assert_eq!(v["detail"], "Interactive authentication required.");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn launchd_plist_lints_with_plutil() {
        let dir = tempfile::tempdir().unwrap();
        let plist_path = dir.path().join("test.plist");
        let plist = render(
            Kind::Launchd,
            Path::new("/Users/user/.local/bin/velvet-brain"),
            Path::new("/Users/user/My \"Quoted\" & <Special> Dir"),
            Path::new("/Users/user/.config/velvet/velvet & 'test'.toml"),
            Some(Path::new("/Users/user/Library/Logs/velvet/brain.log")),
            None,
            None,
        )
        .unwrap();
        fs::write(&plist_path, plist).unwrap();
        let status = std::process::Command::new("/usr/bin/plutil")
            .args(["-lint", plist_path.to_str().unwrap()])
            .status()
            .expect("plutil must run on macOS");
        assert!(status.success(), "plutil -lint rejected generated plist");
    }
}
