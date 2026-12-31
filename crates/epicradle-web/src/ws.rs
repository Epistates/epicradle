//! RFC 6455 WebSocket live event stream powered by `axum::extract::ws`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::ws::{Message, Utf8Bytes, WebSocket};
use tokio::sync::broadcast;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::projects::{ProjectManager, WebBroadcastEvent};

const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(25);

/// First resync is sent this long after a lag, plus jitter, so a burst becomes one message.
const RESYNC_BASE_DELAY: Duration = Duration::from_millis(250);
/// Upper bound on the backoff between resyncs for a client that keeps lagging.
const RESYNC_MAX_DELAY: Duration = Duration::from_secs(10);
/// A client that stayed caught up this long starts again from the base delay.
const RESYNC_CALM_PERIOD: Duration = Duration::from_secs(30);
/// Random extra delay (milliseconds, exclusive) that spreads many clients' resyncs apart.
const RESYNC_JITTER_MS: u64 = 250;

/// Decides when a lagging client is told to refetch.
///
/// A client that falls behind the event hub has lost events. Instead of every client refetching
/// the instant it lags, lags are coalesced into one `resync` message sent after a short jittered
/// delay. A client that keeps lagging waits exponentially longer between messages.
#[derive(Debug, Default)]
pub struct ResyncPlanner {
    skipped: u64,
    due: Option<Instant>,
    strikes: u32,
    last_sent: Option<Instant>,
    since: BTreeMap<String, u64>,
}

impl ResyncPlanner {
    /// Remembers the newest event sequence forwarded to this client for `project_id`.
    ///
    /// Live-only events carry sequence 0 and are skipped, so streamed text does not reset the
    /// point a later resync refetches from.
    pub fn note_seq(&mut self, project_id: &str, seq: u64) {
        if seq > 0 {
            self.since.insert(project_id.to_owned(), seq);
        }
    }

    /// Records that `skipped` events were lost. `jitter` is added to the first delay.
    pub fn note_lag(&mut self, skipped: u64, now: Instant, jitter: Duration) {
        self.skipped = self.skipped.saturating_add(skipped);
        if self.due.is_some() {
            return;
        }
        let delay = match self.last_sent {
            Some(sent) if now.saturating_duration_since(sent) < RESYNC_CALM_PERIOD => {
                let factor = 1u32 << self.strikes.min(6);
                (RESYNC_BASE_DELAY * factor).min(RESYNC_MAX_DELAY)
            }
            _ => {
                self.strikes = 0;
                RESYNC_BASE_DELAY
            }
        };
        self.due = Some(now + delay + jitter);
    }

    /// When the pending resync should be sent, if one is pending.
    #[must_use]
    pub fn deadline(&self) -> Option<Instant> {
        self.due
    }

    /// Returns the `resync` message once its deadline has passed, and resets the pending state.
    pub fn take(&mut self, now: Instant) -> Option<serde_json::Value> {
        let due = self.due?;
        if now < due {
            return None;
        }
        self.due = None;
        self.last_sent = Some(now);
        self.strikes = self.strikes.saturating_add(1);
        let skipped = std::mem::take(&mut self.skipped);
        Some(serde_json::json!({
            "type": "resync",
            "skipped": skipped,
            "since": self.since,
        }))
    }
}

fn random_jitter() -> Duration {
    Duration::from_millis(getrandom::u64().expect("OS randomness unavailable") % RESYNC_JITTER_MS)
}

/// Streams cross-project [`crate::projects::WebBroadcastEvent`] frames over an upgraded `axum` [`WebSocket`] until close.
pub async fn handle_websocket(
    mut socket: WebSocket,
    projects: Arc<ProjectManager>,
    cancel: CancellationToken,
) {
    if socket
        .send(Message::Text(Utf8Bytes::from_static(
            r#"{"type":"hello","protocol":"epicradle.v1"}"#,
        )))
        .await
        .is_err()
    {
        return;
    }

    let mut rx = projects.subscribe();
    let mut resync = ResyncPlanner::default();
    let mut heartbeat = tokio::time::interval(HEARTBEAT_INTERVAL);
    heartbeat.tick().await;

    loop {
        tokio::select! {
            () = cancel.cancelled() => {
                let _ = socket.send(Message::Close(None)).await;
                break;
            }
            () = async {
                match resync.deadline() {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            } => {
                if let Some(msg) = resync.take(Instant::now())
                    && socket.send(Message::Text(msg.to_string().into())).await.is_err()
                {
                    break;
                }
            }
            _ = heartbeat.tick() => {
                if socket.send(Message::Ping(Bytes::from_static(b"epicradle"))).await.is_err() {
                    break;
                }
            }
            recv = rx.recv() => {
                match recv {
                    Ok(WebBroadcastEvent::Resync { skipped, .. })
                    | Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        resync.note_lag(skipped, Instant::now(), random_jitter());
                    }
                    Ok(event) => {
                        if let WebBroadcastEvent::KernelEvent { project_id, envelope } = &event {
                            resync.note_seq(project_id, envelope.seq);
                        }
                        if let Ok(json) = serde_json::to_string(&event)
                            && socket.send(Message::Text(json.into())).await.is_err()
                        {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            frame_res = socket.recv() => {
                match frame_res {
                    Some(Ok(Message::Close(_)) | Err(_)) | None => {
                        let _ = socket.send(Message::Close(None)).await;
                        break;
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Text(payload))) => {
                        if let Ok(val) = serde_json::from_str::<serde_json::Value>(payload.as_str())
                            && let Some(op) = val.get("op").and_then(|v| v.as_str())
                        {
                            if op == "ping" {
                                let _ = socket
                                    .send(Message::Text(Utf8Bytes::from_static(r#"{"type":"pong"}"#)))
                                    .await;
                            } else if op == "snapshot" {
                                let _ = socket
                                    .send(Message::Text(Utf8Bytes::from_static(r#"{"type":"refresh_hint"}"#)))
                                    .await;
                            }
                        }
                    }
                    Some(Ok(_)) => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lags_coalesce_into_one_resync_and_back_off() {
        let mut p = ResyncPlanner::default();
        p.note_seq("proj", 41);
        // Streamed text carries sequence 0 and must not move the refetch point back.
        p.note_seq("proj", 0);
        let t0 = Instant::now();
        p.note_lag(5, t0, Duration::ZERO);
        p.note_lag(7, t0 + Duration::from_millis(10), Duration::ZERO);
        assert_eq!(p.deadline(), Some(t0 + RESYNC_BASE_DELAY));
        assert!(p.take(t0).is_none(), "not due yet");
        let msg = p.take(t0 + RESYNC_BASE_DELAY).unwrap();
        assert_eq!(msg["type"], "resync");
        assert_eq!(msg["skipped"], 12);
        assert_eq!(msg["since"]["proj"], 41);
        assert!(p.deadline().is_none());

        // Lagging again soon after waits twice as long, then four times, up to the cap.
        let t1 = t0 + Duration::from_secs(1);
        p.note_lag(1, t1, Duration::ZERO);
        assert_eq!(p.deadline(), Some(t1 + RESYNC_BASE_DELAY * 2));
        assert!(p.take(t1 + RESYNC_BASE_DELAY * 2).is_some());
        let t2 = t1 + Duration::from_secs(2);
        p.note_lag(1, t2, Duration::ZERO);
        assert_eq!(p.deadline(), Some(t2 + RESYNC_BASE_DELAY * 4));
        let _ = p.take(t2 + RESYNC_BASE_DELAY * 4);
        for i in 0..10u64 {
            let t = t2 + Duration::from_secs(20 + i * 10);
            p.note_lag(1, t, Duration::ZERO);
            assert!(p.deadline().unwrap() <= t + RESYNC_MAX_DELAY);
            let _ = p.take(t + RESYNC_MAX_DELAY);
        }

        // After a calm period the delay resets.
        let t3 = t2 + Duration::from_secs(1000);
        p.note_lag(1, t3, Duration::ZERO);
        assert_eq!(p.deadline(), Some(t3 + RESYNC_BASE_DELAY));
    }
}
