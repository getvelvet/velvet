//! Subprocess helpers that keep background helpers windowless on Windows.
//!
//! `velvet-brainw.exe` has no console, so Windows opens a visible one for any console child
//! spawned without `CREATE_NO_WINDOW`. Production code spawns through these helpers;
//! `scripts/check-contracts.py` rejects a raw `Command::new` anywhere else.

use std::ffi::OsStr;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
#[cfg(windows)]
const _: () = assert!(CREATE_NO_WINDOW == 0x0800_0000);

/// Build a `tokio::process::Command` that will not flash a console window on Windows.
pub(crate) fn tokio_command(program: impl AsRef<OsStr>) -> tokio::process::Command {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut command = tokio::process::Command::new(program);
    #[cfg(windows)]
    {
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// Build a `std::process::Command` that will not flash a console window on Windows.
pub(crate) fn std_command(program: impl AsRef<OsStr>) -> std::process::Command {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut command = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

#[cfg(all(test, windows))]
mod tests {
    use windows_sys::Win32::System::Console::GetConsoleProcessList;

    use super::*;

    const PARENT_PID: &str = "VELVET_TEST_CONSOLE_PARENT_PID";
    const CHILD_ARGS: [&str; 2] = [
        "--exact",
        "process::tests::child_does_not_share_the_parent_console",
    ];

    /// The body of the child process of the tests below; passes on its own.
    #[test]
    fn child_does_not_share_the_parent_console() {
        let Ok(parent) = std::env::var(PARENT_PID) else {
            return;
        };
        let mut pids = [0u32; 64];
        // SAFETY: `pids` is writable for the length passed.
        let count = unsafe { GetConsoleProcessList(pids.as_mut_ptr(), pids.len() as u32) } as usize;
        assert!(count <= pids.len(), "too many console processes: {count}");
        // An ordinary child joins its parent's console; `CREATE_NO_WINDOW` gives it its own.
        assert!(!pids[..count].contains(&parent.parse().unwrap()));
    }

    #[test]
    fn std_command_is_windowless() {
        let output = std_command(std::env::current_exe().unwrap())
            .args(CHILD_ARGS)
            .env(PARENT_PID, std::process::id().to_string())
            .output()
            .unwrap();
        assert_child_passed(&output);
    }

    #[tokio::test]
    async fn tokio_command_is_windowless() {
        let output = tokio_command(std::env::current_exe().unwrap())
            .args(CHILD_ARGS)
            .env(PARENT_PID, std::process::id().to_string())
            .output()
            .await
            .unwrap();
        assert_child_passed(&output);
    }

    fn assert_child_passed(output: &std::process::Output) {
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}"
        );
    }
}
