//! Requests to end the process that do not come from the keyboard. Commands
//! run in their own process groups, so they outlive us unless we drop them.
use tokio::signal::unix::{SignalKind, signal};

/// Resolves on SIGTERM, or on SIGHUP unless the parent asked us to ignore it.
pub(crate) async fn requested() {
    let keep_running = hangup_ignored();
    tokio::select! {
        _ = received(SignalKind::terminate()) => (),
        _ = received(SignalKind::hangup()), if !keep_running => (),
    }
}

async fn received(kind: SignalKind) {
    match signal(kind) {
        Ok(mut stream) => {
            stream.recv().await;
        }
        Err(_) => std::future::pending().await,
    }
}

/// `nohup` starts a process with SIGHUP ignored. Installing a handler would
/// silently undo that.
fn hangup_ignored() -> bool {
    use nix::libc;
    let mut current = std::mem::MaybeUninit::<libc::sigaction>::zeroed();
    // SAFETY: a null new action only queries. On success the kernel has filled
    // `current`, and an all-zero sigaction is valid if it has not.
    unsafe {
        libc::sigaction(libc::SIGHUP, std::ptr::null(), current.as_mut_ptr()) == 0
            && current.assume_init().sa_sigaction == libc::SIG_IGN
    }
}
