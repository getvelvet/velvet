use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::json;
use tokio::process::Command;

use super::{Output, absolute, config_path};
use crate::config::{self, CliOptions};

const UNIT: &str = "velvet-brain.service";
const LABEL: &str = "dev.bread.velvet.brain";
const LAUNCHD_PATH: &str = "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Systemd,
    Launchd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceAction {
    Install { print_only: bool },
    Status,
    Restart,
    Uninstall,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct ServiceStatus {
    pub manager: Kind,
    pub installed: bool,
    pub running: bool,
    pub pid: Option<u32>,
    pub path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl Kind {
    fn detect() -> Result<Self> {
        match std::env::consts::OS {
            "linux" => Ok(Self::Systemd),
            "macos" => Ok(Self::Launchd),
            _ => bail!("choose --systemd or --launchd for this platform"),
        }
    }

    fn home_dir() -> Result<PathBuf> {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .context("HOME must be an absolute path")
    }

    fn path(self) -> Result<PathBuf> {
        let home = Self::home_dir()?;
        Ok(match self {
            Self::Systemd => {
                let root = std::env::var_os("XDG_CONFIG_HOME")
                    .map(PathBuf::from)
                    .filter(|path| path.is_absolute())
                    .unwrap_or_else(|| home.join(".config"));
                root.join("systemd/user").join(UNIT)
            }
            Self::Launchd => home
                .join("Library/LaunchAgents")
                .join(format!("{LABEL}.plist")),
        })
    }

    fn log_path(self) -> Result<Option<PathBuf>> {
        match self {
            Self::Systemd => Ok(None),
            Self::Launchd => Ok(Some(
                Self::home_dir()?.join("Library/Logs/velvet/brain.log"),
            )),
        }
    }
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
    let executable = std::env::current_exe()?;
    let working_dir = std::env::current_dir()?;
    let config_path = absolute(config_path(cli))?;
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
    let content = render(
        kind,
        &executable,
        &working_dir,
        &config_path,
        log_path.as_deref(),
        extra_ffmpeg.as_deref(),
    )?;
    let target = launchd_target();
    let label = format!("{target}/{LABEL}");
    let file_arg = path.to_str().context("service path must be UTF-8")?;
    let commands: Vec<Vec<&str>> = match kind {
        Kind::Systemd => vec![
            vec!["systemctl", "--user", "daemon-reload"],
            vec!["systemctl", "--user", "enable", "--now", UNIT],
        ],
        Kind::Launchd => vec![
            vec!["launchctl", "print", &label],
            vec!["launchctl", "bootout", &label],
            vec!["launchctl", "enable", &label],
            vec!["launchctl", "bootstrap", &target, file_arg],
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
        let condition = if matches!(kind, Kind::Launchd) {
            "\nRun bootout only if launchctl print succeeds."
        } else {
            ""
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
        return Ok(Output::new(json!({
            "manager": kind, "path": path, "log_path": log_path, "content": content,
            "commands": commands, "print_only": true, "installed": false, "started": false,
        }))?
        .human(human));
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
    config::write_atomic(&path, content.as_bytes(), false)?;

    let mut actions = Vec::new();
    let mut ok = true;
    let mut code: Option<&'static str> = None;

    match kind {
        Kind::Systemd => {
            for argv in &commands {
                let action = execute(argv).await;
                ok = action.exit_code == Some(0);
                actions.push(action);
                if !ok {
                    break;
                }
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
    }

    let human = if ok {
        let mut msg = format!(
            "Installed and started Velvet Brain service ({:?}).\n  unit:    {}",
            kind,
            path.display()
        );
        if let Some(log) = &log_path {
            msg.push_str(&format!("\n  log:     {}", log.display()));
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

    Ok(Output::new(json!({
        "manager": kind, "path": path, "log_path": log_path, "installed": true, "started": ok,
        "print_only": false, "code": code, "actions": actions,
    }))?
    .human(human)
    .failed(!ok))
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
    if !path.is_file() {
        bail!(
            "service is not installed at {}; run `velvet-brain service install` first",
            path.display()
        );
    }
    let _lock = config::lock_for_update(&path)?;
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
    let removed = match fs::remove_file(&path) {
        Ok(()) => true,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(err) => {
            return Err(err).with_context(|| format!("failed to remove {}", path.display()));
        }
    };
    if matches!(kind, Kind::Systemd) && removed {
        actions.push(execute(&["systemctl", "--user", "daemon-reload"]).await);
    }
    let human = if removed {
        format!(
            "Uninstalled Velvet Brain service ({:?}) and removed {}. Config, data, and logs were preserved.",
            kind,
            path.display()
        )
    } else {
        format!("Velvet Brain service ({:?}) was not installed.", kind)
    };
    Ok(Output::new(json!({
        "manager": kind, "path": path, "removed": removed, "actions": actions,
    }))?
    .human(human))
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
                    path,
                    log_path,
                    detail: installed.then(|| "plist installed, not loaded in launchd".into()),
                }),
                Err(err) => Ok(ServiceStatus {
                    manager: kind,
                    installed,
                    running: false,
                    pid: None,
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
            Ok(ServiceStatus {
                manager: kind,
                installed,
                running,
                pid,
                path,
                log_path,
                detail: None,
            })
        }
    }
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
struct Action {
    command: Vec<String>,
    exit_code: Option<i32>,
    error: Option<String>,
}

async fn run_output(argv: &[&str]) -> std::io::Result<std::process::Output> {
    let mut command = Command::new(argv[0]);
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

fn render(
    kind: Kind,
    executable: &Path,
    working_dir: &Path,
    config: &Path,
    log_path: Option<&Path>,
    extra_ffmpeg: Option<&Path>,
) -> Result<String> {
    let path = |p: &Path| -> Result<String> {
        let text = p
            .to_str()
            .filter(|s| !s.chars().any(char::is_control))
            .context("service paths must be UTF-8 and contain no control characters")?;
        Ok(match kind {
            Kind::Systemd => format!(
                "\"{}\"",
                text.replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('%', "%%")
            ),
            Kind::Launchd => escape_xml(text),
        })
    };
    let executable = path(executable)?;
    let directory = match kind {
        // WorkingDirectory takes a literal path, unlike the ExecStart argv parser.
        // A final /. keeps trailing spaces or a backslash inside the path.
        Kind::Systemd => {
            let dir = working_dir
                .to_str()
                .filter(|s| !s.chars().any(char::is_control))
                .context("working directory must be UTF-8 and contain no control characters")?;
            format!("{}/.", dir.replace('%', "%%"))
        }
        Kind::Launchd => path(working_dir)?,
    };
    let config = path(config)?;
    Ok(match kind {
        Kind::Systemd => format!(
            "[Unit]\nDescription=Velvet Brain\n\n[Service]\nExecStart=:{executable} serve --config {config}\nWorkingDirectory={directory}\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n"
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
    <string>--config</string><string>{config}</string>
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
    fn parses_launchctl_print_running_state_and_pid() {
        let sample = "gui/501/dev.bread.velvet.brain = {\n\tstate = running\n\tpid = 4812\n}\n";
        assert_eq!(parse_launchctl_print(sample), (true, Some(4812)));
        let stopped = "gui/501/dev.bread.velvet.brain = {\n\tstate = not running\n}\n";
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
