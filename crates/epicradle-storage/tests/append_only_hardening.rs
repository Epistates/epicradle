//! A session the legacy secret scrub rewrote is marked, so replay can drop the thinking that
//! was signed against the text before the rewrite.

use std::path::Path;

use epicradle_storage::EventStore;
use epicradle_types::{
    BlobHash, EventKind, Message, Role, ToolCall, ToolCallId, TrustLevel, TurnId, UsageMetrics,
};
use rusqlite::Connection;
use serde_json::json;
use tempfile::tempdir;

fn open(path: &Path) -> EventStore {
    EventStore::open_with_secret_backend(path, None).unwrap()
}

fn assistant_with_call(tool: &str) -> EventKind {
    let mut message = Message::text(Role::Assistant, TrustLevel::TrustedUser, "scheduling");
    message
        .content
        .push(epicradle_types::message::ContentBlock::ToolUse {
            call: ToolCall::new(
                ToolCallId::new(),
                tool,
                json!({ "slug": "nightly", "webhook_secret": "whsec-OLD-1" }),
            ),
        });
    EventKind::AssistantMessage {
        turn_id: TurnId::new(),
        message,
        usage: UsageMetrics::default(),
    }
}

fn seed(path: &Path, tool: &str) -> epicradle_types::SessionId {
    let mut store = open(path);
    let sid = store
        .create_session(
            path.parent().unwrap(),
            "old",
            "mock",
            BlobHash::digest(b"x"),
        )
        .unwrap()
        .id;
    store
        .append_event(&sid, Some(1), assistant_with_call(tool))
        .unwrap();
    drop(store);
    Connection::open(path)
        .unwrap()
        .execute(
            "DELETE FROM schema_meta WHERE key = 'event_secret_scrub'",
            [],
        )
        .unwrap();
    sid
}

#[test]
fn a_rewritten_session_records_the_first_rewritten_event() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("events.db");
    let sid = seed(&db, "schedule_create");
    let store = open(&db);
    assert_eq!(store.legacy_scrub_cutoff(&sid).unwrap(), Some(2));
}

#[test]
fn an_untouched_session_has_no_cutoff() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("events.db");
    let sid = seed(&db, "some_other_tool");
    let store = open(&db);
    assert_eq!(store.legacy_scrub_cutoff(&sid).unwrap(), None);
}
