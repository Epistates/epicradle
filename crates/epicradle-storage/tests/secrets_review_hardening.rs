//! Secret migration and write-ahead log scrubbing. Every test uses an in-memory backend, never
//! the real OS keyring.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use epicradle_storage::EventStore;
use epicradle_types::{
    AttentionLevel, BlobHash, ScheduleId, ScheduleRecord, ScheduleStatus, SecretBackend,
    TriggerKind,
};
use jiff::Timestamp;
use rusqlite::Connection;
use tempfile::tempdir;

const SECRET: &str = "channel-signing-VALUE-scrub-0042";

#[derive(Clone, Default)]
struct MemKeyring {
    entries: Arc<Mutex<BTreeMap<String, String>>>,
}

impl SecretBackend for MemKeyring {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        Ok(self.entries.lock().unwrap().get(account).cloned())
    }
    fn set(&self, account: &str, secret: &str) -> Result<(), String> {
        self.entries
            .lock()
            .unwrap()
            .insert(account.to_owned(), secret.to_owned());
        Ok(())
    }
    fn delete(&self, account: &str) -> Result<(), String> {
        self.entries.lock().unwrap().remove(account);
        Ok(())
    }
}

fn open(path: &Path, kr: &MemKeyring) -> EventStore {
    EventStore::open_with_secret_backend(path, Some(Box::new(kr.clone()))).unwrap()
}

/// A database with one plaintext channel secret, left open by nobody.
fn plaintext_db(path: &Path) {
    let store = EventStore::open_with_secret_backend(path, None).unwrap();
    let conn = Connection::open(path).unwrap();
    conn.execute(
        "INSERT INTO channel_bridges (id, slug, kind, display_name, min_attention,
            signing_secret, created_at, updated_at)
         VALUES ('c1', 'ops', 'slack', 'Ops', 'action_required', ?1, 'now', 'now')",
        [SECRET],
    )
    .unwrap();
    drop(conn);
    drop(store);
}

fn pending(path: &Path) -> bool {
    let conn = Connection::open(path).unwrap();
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM schema_meta WHERE key = 'secret_scrub_pending')",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

fn wal_has_secret(path: &Path) -> bool {
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    std::fs::read(wal)
        .is_ok_and(|bytes| bytes.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()))
}

/// A second connection inside a read transaction, which blocks a WAL truncate.
fn reader(path: &Path) -> Connection {
    let conn = Connection::open(path).unwrap();
    conn.pragma_update(None, "journal_mode", "WAL").unwrap();
    conn.execute_batch("BEGIN; SELECT count(*) FROM schema_meta;")
        .unwrap();
    conn
}

#[test]
fn a_blocked_checkpoint_leaves_the_scrub_pending_until_a_later_open() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("events.db");
    let kr = MemKeyring::default();
    plaintext_db(&path);
    // Keep the WAL alive and busy: a reader that started before the migration.
    let holder = EventStore::open_with_secret_backend(&path, None).unwrap();
    let blocker = reader(&path);

    let store = open(&path, &kr);
    assert!(pending(&path), "a busy checkpoint must not count as done");
    drop(store);

    drop(blocker);
    let store = open(&path, &kr);
    assert!(!pending(&path), "the next open finishes the scrub");
    assert!(!wal_has_secret(&path));
    assert_eq!(
        store.get_channel_signing_secret("ops").unwrap().as_deref(),
        Some(SECRET)
    );
    drop(holder);
}

#[test]
fn a_crash_after_the_marker_commit_is_finished_by_an_open_that_moves_nothing() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("events.db");
    let kr = MemKeyring::default();
    plaintext_db(&path);
    drop(open(&path, &kr));
    // The process died after the marker commit and before the checkpoint: the flag is set,
    // no row is left to move, and the WAL may hold old frames.
    Connection::open(&path)
        .unwrap()
        .execute(
            "INSERT OR REPLACE INTO schema_meta (key, value) VALUES ('secret_scrub_pending', 'x')",
            [],
        )
        .unwrap();
    assert!(pending(&path));
    let _again = open(&path, &kr);
    assert!(!pending(&path));
}

#[test]
fn deleting_a_schedule_that_is_not_in_this_copy_keeps_the_shared_entry() {
    let dir = tempdir().unwrap();
    let path_a = dir.path().join("a.db");
    let path_b = dir.path().join("b.db");
    let kr = MemKeyring::default();
    drop(open(&path_a, &kr));
    // A copy on the same machine: same store id, same keyring entries.
    std::fs::copy(&path_a, &path_b).unwrap();
    let mut a = open(&path_a, &kr);
    let mut b = open(&path_b, &kr);

    let session = a
        .create_session(Path::new("/repo"), "s", "mock-1", BlobHash::digest(b"fp"))
        .unwrap();
    let now = Timestamp::now();
    let record = ScheduleRecord {
        id: ScheduleId::new(),
        slug: "hook".into(),
        title: "Hook".into(),
        trigger: TriggerKind::Webhook {
            source: "github".into(),
            has_secret: true,
        },
        crewmate_id: None,
        session_id: session.id,
        predicate_command: None,
        prompt_template: "go".into(),
        attention: AttentionLevel::ActionRequired,
        max_budget_usd: None,
        taint_on_fire: true,
        status: ScheduleStatus::Active,
        last_state_hash: None,
        consecutive_failures: 0,
        last_fired_at: None,
        next_run_at: None,
        created_at: now,
        updated_at: now,
    };
    a.insert_schedule(&record, Some(SECRET)).unwrap();

    assert!(!b.delete_schedule(&record.id).unwrap());
    assert_eq!(
        a.get_schedule_webhook_secret(&record.id)
            .unwrap()
            .as_deref(),
        Some(SECRET)
    );
}
