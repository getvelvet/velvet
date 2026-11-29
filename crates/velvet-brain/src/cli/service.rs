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

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Systemd,
    Launchd,
}

impl Kind {
    fn detect() -> Result<Self> {
        match std::env::consts::OS {
            "linux" => Ok(Self::Systemd),
            "macos" => Ok(Self::Launchd),
            _ => bail!("choose --systemd or --launchd for this platform"),
        }
    }

    fn path(self) -> Result<PathBuf> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .context("HOME must be an absolute path")?;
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
}

pub(super) async fn install(
    cli: &CliOptions,
    kind: Option<Kind>,
    print_only: bool,
) -> Result<Output> {
    let kind = kind.map_or_else(Kind::detect, Ok)?;
    let path = kind.path()?;
    let executable = std::env::current_exe()?;
    let working_dir = std::env::current_dir()?;
    let config_path = absolute(config_path(cli))?;
    let content = render(kind, &executable, &working_dir, &config_path)?;
    let mut target = String::from("gui/<uid>");
    if matches!(kind, Kind::Launchd) && !print_only {
        let uid = Command::new("id")
            .arg("-u")
            .output()
            .await
            .context("could not look up the user ID")?;
        let uid = std::str::from_utf8(&uid.stdout)?
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|_| uid.status.success())
            .context("could not look up the user ID")?;
        target = format!("gui/{uid}");
    }
    let label = format!("{target}/{LABEL}");
    let file_arg = path.to_str().context("service path must be UTF-8")?;
    let commands = match kind {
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
        let human = format!(
            "{}\n\nCommands for {}:\n{plan}{condition}",
            content.trim_end(),
            path.display()
        );
        return Ok(Output::new(json!({
            "manager": kind, "path": path, "content": content, "commands": commands,
            "print_only": true, "installed": false, "started": false,
        }))?
        .human(human));
    }

    // Concurrent invocations for the same service must not unload each other's agent.
    let _lock = config::lock_for_update(&path)?;
    config::write_atomic(&path, content.as_bytes(), false)?;
    let mut actions = Vec::new();
    let mut ok = true;
    for (index, argv) in commands.iter().enumerate() {
        if matches!(kind, Kind::Launchd)
            && index == 1
            && actions
                .first()
                .is_some_and(|action: &Action| action.exit_code.is_some_and(|code| code != 0))
        {
            continue;
        }
        let action = execute(argv).await;
        // launchctl print returns nonzero if the agent is not yet loaded.
        let probe = matches!(kind, Kind::Launchd) && index == 0 && action.exit_code.is_some();
        ok = probe || action.exit_code == Some(0);
        actions.push(action);
        if !ok {
            break;
        }
    }
    Ok(Output::new(json!({
        "manager": kind, "path": path, "installed": true, "started": ok,
        "print_only": false, "actions": actions,
    }))?
    .failed(!ok))
}

#[derive(Serialize)]
struct Action<'a> {
    command: &'a [&'a str],
    exit_code: Option<i32>,
    error: Option<String>,
}

async fn execute<'a>(argv: &'a [&'a str]) -> Action<'a> {
    let mut command = Command::new(argv[0]);
    command
        .args(&argv[1..])
        .kill_on_drop(true)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let (exit_code, error) =
        match tokio::time::timeout(Duration::from_secs(30), command.status()).await {
            Ok(Ok(status)) if status.success() => (status.code(), None),
            Ok(Ok(status)) => (status.code(), Some("service manager command failed".into())),
            Ok(Err(error)) => (None, Some(error.to_string())),
            Err(_) => (None, Some("service manager command timed out".into())),
        };
    Action {
        command: argv,
        exit_code,
        error,
    }
}

fn render(kind: Kind, executable: &Path, working_dir: &Path, config: &Path) -> Result<String> {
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
            Kind::Launchd => text
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
                .replace('"', "&quot;")
                .replace('\'', "&apos;"),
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
        Kind::Launchd => format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key><array>
    <string>{executable}</string><string>serve</string>
    <string>--config</string><string>{config}</string>
  </array>
  <key>WorkingDirectory</key><string>{directory}</string>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
</dict></plist>
"#
        ),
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
