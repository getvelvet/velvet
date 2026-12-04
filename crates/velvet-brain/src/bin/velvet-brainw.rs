//! Windowless Windows entry point for background Task Scheduler execution.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
include!("../main.rs");

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("velvet-brainw is only supported on Windows; run velvet-brain instead.");
    2.into()
}
