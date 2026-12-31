//! Old events that still hold a secret tool argument are scrubbed once, on open.

use std::path::Path;

use epicradle_storage::EventStore;
use epicradle_types::{
    BlobHash, EventKind, FinishReason, Message, Role, ToolCall, ToolCallId, TrustLevel, TurnId,
    UsageMetrics,
};
use rusqlite::Connection;
use serde_json::json;
use tempfile::tempdir;

const SECRET: &str = "whsec-OLD-EVENT-secret-7731";

fn open(path: &Path) -> EventStore {
    EventStore::open_with_secret_backend(path, None).unwrap()
}

const OTHER_VALUE: &str = "kept-by-another-tool-5520";

fn schedule_call(tool: &str, secret: &str) -> ToolCall {
    ToolCall::new(
        ToolCallId::new(),
        tool,
        json!({ "slug": "nightly", "webhook_secret": secret }),
    )
}

/// Writes a session the way a build before c02c5b6 did: the secret sits in a requested call, in
/// the assistant's tool-use block, and an unrelated event follows both.
fn seed_old_session(path: &Path) -> epicradle_types::SessionId {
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
    let turn = TurnId::new();
    let call = schedule_call("schedule_create", SECRET);
    let mut message = Message::text(Role::Assistant, TrustLevel::TrustedUser, "scheduling");
    message
        .content
        .push(epicradle_types::message::ContentBlock::ToolUse { call: call.clone() });
    store
        .append_event(
            &sid,
            Some(1),
            EventKind::AssistantMessage {
                turn_id: turn,
                message,
                usage: UsageMetrics::default(),
            },
        )
        .unwrap();
    store
        .append_event(
            &sid,
            Some(2),
            EventKind::ToolCallRequested {
                turn_id: turn,
                call,
            },
        )
        .unwrap();
    // Another tool with an argument of the same name is none of the scrub's business.
    store
        .append_event(
            &sid,
            Some(3),
            EventKind::ToolCallRequested {
                turn_id: turn,
                call: schedule_call("some_other_tool", OTHER_VALUE),
            },
        )
        .unwrap();
    store
        .append_event(
            &sid,
            Some(4),
            EventKind::TurnCompleted {
                turn_id: turn,
                finish_reason: FinishReason::Stop,
            },
        )
        .unwrap();
    drop(store);
    // A database from before the scrub never had its marker.
    Connection::open(path)
        .unwrap()
        .execute(
            "DELETE FROM schema_meta WHERE key = 'event_secret_scrub'",
            [],
        )
        .unwrap();
    sid
}

fn file_holds(path: &Path, needle: &str) -> bool {
    std::fs::read(path)
        .is_ok_and(|bytes| bytes.windows(needle.len()).any(|w| w == needle.as_bytes()))
}

fn payloads(path: &Path, seq: i64) -> String {
    Connection::open(path)
        .unwrap()
        .query_row(
            "SELECT payload_json FROM events WHERE seq = ?1 ORDER BY session_id LIMIT 1",
            [seq],
            |r| r.get(0),
        )
        .unwrap()
}

#[test]
fn old_events_lose_their_webhook_secret_from_rows_and_file_bytes() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("events.db");
    let sid = seed_old_session(&db);
    assert!(file_holds(&db, SECRET), "the seed must hold the secret");

    let store = open(&db);
    let events = store.load_events(&sid, 1).unwrap();
    assert_eq!(
        events.len(),
        5,
        "no event is lost; the chain still verifies"
    );
    assert!(store.verify_session_chain(&sid).unwrap());
    drop(store);

    for seq in [2, 3] {
        let payload = payloads(&db, seq);
        assert!(!payload.contains(SECRET), "seq {seq}: {payload}");
        assert!(payload.contains("[redacted]"), "seq {seq}: {payload}");
    }
    // The unrelated tool keeps its arguments.
    assert!(payloads(&db, 4).contains(OTHER_VALUE));
    for suffix in ["", "-wal"] {
        let mut file = db.as_os_str().to_owned();
        file.push(suffix);
        assert!(
            !file_holds(Path::new(&file), SECRET),
            "the secret is still in the {suffix:?} file"
        );
    }
}

#[test]
fn the_scrub_runs_once_and_leaves_the_chain_appendable() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("events.db");
    let sid = seed_old_session(&db);
    drop(open(&db));
    let after_first = payloads(&db, 2);
    let mut store = open(&db);
    assert_eq!(
        payloads(&db, 2),
        after_first,
        "a second open changes nothing"
    );
    store
        .append_event(
            &sid,
            Some(5),
            EventKind::ErrorOccurred {
                message: "still appendable".into(),
            },
        )
        .unwrap();
    assert!(store.verify_session_chain(&sid).unwrap());
    let marker: i64 = Connection::open(&db)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM schema_meta WHERE key = 'event_secret_scrub'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(marker, 1);
}

#[test]
fn a_session_whose_chain_does_not_verify_is_not_rehashed() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("events.db");
    let sid = seed_old_session(&db);
    Connection::open(&db)
        .unwrap()
        .execute(
            "UPDATE events SET payload_json = replace(payload_json, 'nightly', 'tampered') WHERE seq = 4",
            [],
        )
        .unwrap();
    let store = open(&db);
    assert!(!store.verify_session_chain(&sid).unwrap());
    assert!(
        payloads(&db, 2).contains(SECRET),
        "damage must stay visible"
    );
}
