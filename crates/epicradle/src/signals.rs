//! Process termination signals.

pub use epicradle_tui::signals::termination;

/// Cancels `token` when the process is asked to stop.
pub fn cancel_on_termination(token: tokio_util::sync::CancellationToken) {
    tokio::spawn(async move {
        termination().await;
        token.cancel();
    });
}
