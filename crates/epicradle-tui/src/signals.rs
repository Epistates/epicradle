//! Process termination signals.

/// Resolves when the process is asked to stop: Ctrl-C (SIGINT), SIGTERM or SIGHUP.
///
/// If a handler cannot be installed, that signal never resolves the future, so a missing
/// handler never causes a spurious shutdown.
pub async fn termination() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).ok();
        let mut hup = signal(SignalKind::hangup()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            () = recv_or_pending(term.as_mut()) => {}
            () = recv_or_pending(hup.as_mut()) => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[cfg(unix)]
async fn recv_or_pending(sig: Option<&mut tokio::signal::unix::Signal>) {
    match sig {
        Some(sig) => {
            sig.recv().await;
        }
        None => std::future::pending().await,
    }
}
