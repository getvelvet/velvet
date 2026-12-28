//! Shared cross-platform hidden/visible stdin prompts for CLI secrets
//! (`velvet-brain addon add|import`, `velvet-brain adapter add`).
//!
//! Secrets are never passed via CLI arguments (which appear in `ps` and shell
//! history); interactive terminals disable echo with an RAII guard that
//! restores terminal state on drop or Ctrl-C.

use std::io::{IsTerminal, Read, Write};

use anyhow::{Context, Result, bail};

/// Restores terminal echo when dropped.
#[cfg(unix)]
pub(super) struct EchoOff(bool);

#[cfg(unix)]
impl EchoOff {
    pub(super) fn new() -> Result<Self> {
        let off = std::process::Command::new("stty")
            .arg("-echo")
            .stdin(std::process::Stdio::inherit())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if !off {
            bail!(
                "could not disable terminal echo for secret input; pipe the secret on stdin instead (e.g. `< secret.txt`)"
            );
        }
        Ok(Self(true))
    }
}

#[cfg(unix)]
impl Drop for EchoOff {
    fn drop(&mut self) {
        if self.0 {
            let _ = std::process::Command::new("stty")
                .arg("echo")
                .stdin(std::process::Stdio::inherit())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }
}

/// Restores Windows console input echo when dropped.
#[cfg(windows)]
pub(super) struct EchoOff(Option<(windows_sys::Win32::Foundation::HANDLE, u32)>);

#[cfg(windows)]
impl EchoOff {
    pub(super) fn new() -> Result<Self> {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Console::{
            ENABLE_ECHO_INPUT, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, SetConsoleMode,
        };

        // SAFETY: queries and updates the current process's stdin console mode.
        unsafe {
            let handle = GetStdHandle(STD_INPUT_HANDLE);
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                bail!(
                    "could not disable console echo for secret input; pipe the secret on stdin instead"
                );
            }
            let mut mode = 0u32;
            if GetConsoleMode(handle, &mut mode) == 0 {
                bail!(
                    "could not disable console echo for secret input; pipe the secret on stdin instead"
                );
            }
            if SetConsoleMode(handle, mode & !ENABLE_ECHO_INPUT) == 0 {
                bail!(
                    "could not disable console echo for secret input; pipe the secret on stdin instead"
                );
            }
            Ok(Self(Some((handle, mode))))
        }
    }
}

#[cfg(windows)]
impl Drop for EchoOff {
    fn drop(&mut self) {
        if let Some((handle, original_mode)) = self.0 {
            // SAFETY: restores the console mode captured in `EchoOff::new`.
            unsafe {
                windows_sys::Win32::System::Console::SetConsoleMode(handle, original_mode);
            }
        }
    }
}

#[cfg(not(any(unix, windows)))]
pub(super) struct EchoOff;

#[cfg(not(any(unix, windows)))]
impl EchoOff {
    pub(super) fn new() -> Result<Self> {
        bail!("cannot disable terminal echo on this platform; pipe the secret on stdin instead")
    }
}

fn read_bounded_line<R: Read>(reader: &mut R) -> std::io::Result<String> {
    let mut byte = [0u8; 1];
    let mut bytes = Vec::new();
    while reader.read(&mut byte)? == 1 && byte[0] != b'\n' {
        bytes.push(byte[0]);
    }
    String::from_utf8(bytes)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "input is not UTF-8"))
}

/// Read a single secret from stdin: hidden TTY prompt with Ctrl-C echo
/// restoration, or bounded `read_to_string` when piped.
pub(super) async fn read_secret_from_stdin(
    prompt: &str,
    max_bytes: u64,
    empty_error: Option<&str>,
) -> Result<Option<String>> {
    let raw = if std::io::stdin().is_terminal() {
        let echo = EchoOff::new()?;
        eprint!("{prompt}");
        let _ = std::io::stderr().flush();
        let (tx, rx) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            let mut reader = std::io::stdin().lock().take(max_bytes);
            let _ = tx.send(read_bounded_line(&mut reader));
        });
        let line = tokio::select! {
            line = rx => line.context("could not read secret from stdin")?.context("could not read secret from stdin")?,
            _ = tokio::signal::ctrl_c() => {
                drop(echo);
                eprintln!();
                bail!("cancelled");
            }
        };
        drop(echo);
        eprintln!();
        line
    } else {
        let mut raw = String::new();
        std::io::stdin()
            .lock()
            .take(max_bytes)
            .read_to_string(&mut raw)
            .context("could not read secret from stdin")?;
        raw
    };
    let trimmed = raw.trim().to_owned();
    if trimmed.is_empty() {
        if let Some(msg) = empty_error {
            bail!("{msg}");
        }
        return Ok(None);
    }
    Ok(Some(trimmed))
}

/// Read a single visible line from an interactive terminal (e.g. a non-secret
/// instance URL).
pub(super) async fn read_visible_line_tty(prompt: &str, max_bytes: u64) -> Result<String> {
    eprint!("{prompt}");
    let _ = std::io::stderr().flush();
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let mut reader = std::io::stdin().lock().take(max_bytes);
        let _ = tx.send(read_bounded_line(&mut reader));
    });
    let line = tokio::select! {
        line = rx => line.context("could not read input")?.context("could not read input")?,
        _ = tokio::signal::ctrl_c() => {
            eprintln!();
            bail!("cancelled");
        }
    };
    Ok(line.trim().to_owned())
}
