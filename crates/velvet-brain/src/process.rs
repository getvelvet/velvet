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

/// How far background children stand back. Enough to lose to playback, not to starve.
#[cfg(unix)]
const BACKGROUND_NICE: libc::c_int = 10;

/// Put a freshly spawned child behind everything else that wants the CPU. Best effort: one that
/// cannot be moved still runs.
pub(crate) fn give_way(child: &tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        // SAFETY: plain values. The child is unreaped, so its pid is still its own. Called
        // before it has had time to start threads, which inherit this.
        unsafe { libc::setpriority(libc::PRIO_PROCESS, pid, BACKGROUND_NICE) };
    }
    #[cfg(windows)]
    if let Some(handle) = child.raw_handle() {
        use windows_sys::Win32::System::Threading::{
            BELOW_NORMAL_PRIORITY_CLASS, SetPriorityClass,
        };
        // SAFETY: the handle belongs to `child`, which outlives the call.
        unsafe { SetPriorityClass(handle, BELOW_NORMAL_PRIORITY_CLASS) };
    }
}

/// Run `read` with this thread's disk reads behind everyone else's, where the OS has a way to
/// say so (on Linux, for the schedulers that listen: `bfq` and `cfq`, which NAS disks use).
pub(crate) fn background_io<T>(read: impl FnOnce() -> T) -> T {
    #[cfg(target_os = "linux")]
    {
        const WHO_THREAD: libc::c_int = 1;
        /// The best-effort class, at its lowest level. The idle class can wait for ever.
        const LAST: libc::c_int = 2 << 13 | 7;
        struct Restore(libc::c_long);
        impl Drop for Restore {
            fn drop(&mut self) {
                // SAFETY: plain values; zero names the calling thread.
                unsafe { libc::syscall(libc::SYS_ioprio_set, WHO_THREAD, 0, self.0) };
            }
        }
        // SAFETY: as above.
        let before = unsafe { libc::syscall(libc::SYS_ioprio_get, WHO_THREAD, 0) };
        // SAFETY: as above.
        let set =
            before >= 0 && unsafe { libc::syscall(libc::SYS_ioprio_set, WHO_THREAD, 0, LAST) } == 0;
        // Blocking threads are shared, so the next task must not inherit this. Before 5.19 an
        // untouched thread reads as "no class, level 4", which cannot be set back as it stands.
        let before = if before >> 13 == 0 { 0 } else { before };
        let _restore = set.then_some(Restore(before));
        read()
    }
    #[cfg(not(target_os = "linux"))]
    read()
}

#[cfg(all(test, unix))]
mod priority_tests {
    use super::*;

    #[tokio::test]
    async fn a_background_child_stands_back() {
        let mut child = tokio_command("sleep").arg("30").spawn().unwrap();
        give_way(&child);
        // SAFETY: plain values; the child is alive and unreaped.
        let nice = unsafe { libc::getpriority(libc::PRIO_PROCESS, child.id().unwrap()) };
        // SAFETY: as above, for this process.
        let own = unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
        child.kill().await.unwrap();
        assert_eq!(nice, BACKGROUND_NICE.max(own));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn background_io_ends_with_the_read() {
        // SAFETY: plain values; zero names the calling thread.
        let class = || unsafe { libc::syscall(libc::SYS_ioprio_get, 1, 0) };
        let before = class();
        assert_eq!(background_io(class), 2 << 13 | 7);
        assert_eq!(class() >> 13, before >> 13);
    }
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
