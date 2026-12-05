use std::time::Instant;

/// Preserve the public std instant types while using the runtime clock for
/// timestamps compared with Tokio timers. Tokio falls back to the system clock
/// outside a runtime and in builds without virtual time.
pub(super) fn now() -> Instant {
    tokio::time::Instant::now().into_std()
}
