//! Catching up after a lagged event broadcast.
//!
//! The kernel broadcasts live events on a bounded channel. A slow consumer can fall behind
//! and lose events (`RecvError::Lagged`). The event store holds every event, so a consumer
//! reloads what it missed from there. All of that goes through [`resync_after`], so it is
//! one place to swap if the kernel gains a direct "events after sequence" call.

use epicradle_runtime::KernelService;
use epicradle_types::{EventEnvelope, SessionId};

/// Tracks the highest event sequence a consumer has handled for one session, so events that
/// arrive twice (once from a reload, once from the live channel) are handled only once.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SeqCursor {
    last: u64,
}

impl SeqCursor {
    #[must_use]
    pub const fn new(last: u64) -> Self {
        Self { last }
    }

    /// The highest sequence handled so far.
    #[must_use]
    pub const fn last(self) -> u64 {
        self.last
    }

    /// Returns true if `env` is new, and records it as handled.
    ///
    /// Live-only events (streamed text, progress) carry sequence 0 and are never stored. A
    /// reload cannot deliver one a second time, so each is new and leaves the cursor alone.
    pub fn admit(&mut self, env: &EventEnvelope) -> bool {
        if env.seq == 0 {
            return true;
        }
        if env.seq > self.last {
            self.last = env.seq;
            true
        } else {
            false
        }
    }
}

/// Reloads the events of `session_id` that come after `cursor` from the event store and
/// advances the cursor past them. Returns them in sequence order.
pub async fn resync_after(
    kernel: &dyn KernelService,
    session_id: SessionId,
    cursor: &mut SeqCursor,
) -> Vec<EventEnvelope> {
    let Ok(events) = kernel.load_events(session_id).await else {
        return Vec::new();
    };
    events.into_iter().filter(|env| cursor.admit(env)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use epicradle_types::{EventId, EventKind};

    fn env(seq: u64) -> EventEnvelope {
        EventEnvelope {
            seq,
            id: EventId::new(),
            session_id: SessionId::new(),
            parent_seq: None,
            timestamp: jiff::Timestamp::now(),
            kind: EventKind::ErrorOccurred {
                message: String::new(),
            },
        }
    }

    #[test]
    fn cursor_admits_each_sequence_once() {
        let mut cursor = SeqCursor::default();
        assert!(cursor.admit(&env(1)));
        assert!(cursor.admit(&env(3)));
        assert!(!cursor.admit(&env(2)));
        assert!(!cursor.admit(&env(3)));
        assert_eq!(cursor.last(), 3);
    }

    #[test]
    fn cursor_admits_live_only_events_and_keeps_its_place() {
        let mut cursor = SeqCursor::new(7);
        assert!(cursor.admit(&env(0)));
        assert!(cursor.admit(&env(0)));
        assert_eq!(cursor.last(), 7);
        assert!(!cursor.admit(&env(7)));
        assert!(cursor.admit(&env(8)));
    }
}
