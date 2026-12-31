//! Webhook, channel and mesh secrets: keyring storage, fallback, migration and deletion.
//! Every test uses an in-memory backend, never the real OS keyring.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use epicradle_storage::{EventStore, StorageError};
use epicradle_types::{
    AttentionLevel, ChannelBridgeRecord, ChannelId, ChannelKind, MeshNodeRecord, MeshTransportKind,
    NodeCapabilities, NodeId, NodeStatus, ScheduleId, ScheduleRecord, ScheduleStatus,
    SecretBackend, TriggerKind, TrustLevel,
};
use jiff::Timestamp;
use tempfile::tempdir;

const WEBHOOK: &str = "webhook-secret-VALUE-aaaa1111";
const TOKEN: &str = "mesh-token-VALUE-bbbb2222";
const SIGNING: &str = "channel-signing-VALUE-cccc3333";

#[derive(Clone, Default)]
struct MemKeyring {
    entries: Arc<Mutex<BTreeMap<String, String>>>,
    unavailable: Arc<Mutex<bool>>,
}

impl MemKeyring {
    fn set_unavailable(&self, v: bool) {
        *self.unavailable.lock().unwrap() = v;
    }
    fn accounts(&self) -> Vec<String> {
        self.entries.lock().unwrap().keys().cloned().collect()
    }
    fn check(&self) -> Result<(), String> {
        if *self.unavailable.lock().unwrap() {
            Err("keyring unavailable".into())
        } else {
            Ok(())
        }
    }
}

impl SecretBackend for MemKeyring {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        self.check()?;
        Ok(self.entries.lock().unwrap().get(account).cloned())
    }
    fn set(&self, account: &str, secret: &str) -> Result<(), String> {
        self.check()?;
        self.entries
            .lock()
            .unwrap()
            .insert(account.to_owned(), secret.to_owned());
        Ok(())
    }
    fn delete(&self, account: &str) -> Result<(), String> {
        self.check()?;
        self.entries.lock().unwrap().remove(account);
        Ok(())
    }
}

fn open(path: &Path, kr: &MemKeyring) -> EventStore {
    EventStore::open_with_secret_backend(path, Some(Box::new(kr.clone()))).unwrap()
}

fn open_plain(path: &Path) -> EventStore {
    EventStore::open_with_secret_backend(path, None).unwrap()
}

fn schedule(store: &mut EventStore, slug: &str) -> ScheduleRecord {
    let fp = epicradle_types::BlobHash::digest(b"fp");
    let session = store
        .create_session(Path::new("/repo"), "s", "mock-1", fp)
        .unwrap();
    let now = Timestamp::now();
    ScheduleRecord {
        id: ScheduleId::new(),
        slug: slug.into(),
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
    }
}

fn node(slug: &str) -> MeshNodeRecord {
    let now = Timestamp::now();
    MeshNodeRecord {
        id: NodeId::new(),
        slug: slug.into(),
        display_name: "Box".into(),
        endpoint: "tcp://10.0.0.4:9443".into(),
        transport: MeshTransportKind::TcpMesh,
        principal: format!("node:{slug}"),
        capabilities: NodeCapabilities {
            os: "linux".into(),
            arch: "x86_64".into(),
            tags: vec![],
            max_concurrent_slots: 1,
            models: vec![],
            sandbox_backend: "bwrap".into(),
        },
        trust: TrustLevel::WorkspaceData,
        status: NodeStatus::Online,
        active_slots: 0,
        last_seen_at: now,
        created_at: now,
    }
}

fn bridge(slug: &str) -> ChannelBridgeRecord {
    let now = Timestamp::now();
    ChannelBridgeRecord {
        id: ChannelId::new(),
        slug: slug.into(),
        kind: ChannelKind::Slack,
        display_name: "Ops".into(),
        outbound_url: None,
        min_attention: AttentionLevel::ActionRequired,
        active: true,
        created_at: now,
        updated_at: now,
    }
}

/// Everything on disk for the store: the database, its WAL and shared-memory file.
fn disk_bytes(db: &Path) -> Vec<u8> {
    let mut all = Vec::new();
    for suffix in ["", "-wal", "-shm"] {
        let mut p = db.as_os_str().to_owned();
        p.push(suffix);
        if let Ok(b) = std::fs::read(PathBuf::from(p)) {
            all.extend(b);
        }
    }
    all
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|w| w == needle.as_bytes())
}

#[test]
fn secrets_go_to_the_keyring_and_read_back_and_never_reach_the_database_file() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("events.db");
    let kr = MemKeyring::default();
    let mut store = open(&db, &kr);
    assert!(store.secrets_use_keyring());

    let sched = schedule(&mut store, "gh-hook");
    store.insert_schedule(&sched, Some(WEBHOOK)).unwrap();
    store
        .insert_or_update_mesh_node(&node("runner"), Some(TOKEN))
        .unwrap();
    store
        .upsert_channel_bridge(&bridge("ops"), Some(SIGNING))
        .unwrap();

    assert_eq!(kr.accounts().len(), 3);
    assert_eq!(
        store
            .get_schedule_webhook_secret(&sched.id)
            .unwrap()
            .as_deref(),
        Some(WEBHOOK)
    );
    assert_eq!(
        store.get_mesh_node_auth_token("runner").unwrap().as_deref(),
        Some(TOKEN)
    );
    assert_eq!(
        store.get_channel_signing_secret("ops").unwrap().as_deref(),
        Some(SIGNING)
    );

    let bytes = disk_bytes(&db);
    for secret in [WEBHOOK, TOKEN, SIGNING] {
        assert!(!contains(&bytes, secret), "{secret} found on disk");
    }
    // Entries are namespaced by data dir: a second dir files its own entry.
    let other = tempdir().unwrap();
    let mut store2 = open(&other.path().join("events.db"), &kr);
    store2
        .insert_or_update_mesh_node(&node("runner"), Some("other"))
        .unwrap();
    assert_eq!(kr.accounts().len(), 4);
    assert_eq!(
        store.get_mesh_node_auth_token("runner").unwrap().as_deref(),
        Some(TOKEN)
    );
}

#[test]
fn secrets_stay_in_the_database_when_the_keyring_is_unavailable() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("events.db");
    let kr = MemKeyring::default();
    kr.set_unavailable(true);
    let mut store = open(&db, &kr);
    store
        .insert_or_update_mesh_node(&node("runner"), Some(TOKEN))
        .unwrap();
    assert_eq!(kr.accounts().len(), 0);
    assert_eq!(
        store.get_mesh_node_auth_token("runner").unwrap().as_deref(),
        Some(TOKEN)
    );
    assert!(contains(&disk_bytes(&db), TOKEN));

    // No backend at all behaves the same.
    let dir2 = tempdir().unwrap();
    let mut plain = open_plain(&dir2.path().join("events.db"));
    assert!(!plain.secrets_use_keyring());
    let sched = schedule(&mut plain, "p");
    plain.insert_schedule(&sched, Some(WEBHOOK)).unwrap();
    assert_eq!(
        plain
            .get_schedule_webhook_secret(&sched.id)
            .unwrap()
            .as_deref(),
        Some(WEBHOOK)
    );
}

#[test]
fn rotating_a_secret_updates_the_entry_and_none_keeps_it() {
    let dir = tempdir().unwrap();
    let kr = MemKeyring::default();
    let mut store = open(&dir.path().join("events.db"), &kr);
    let n = node("runner");
    store.insert_or_update_mesh_node(&n, Some(TOKEN)).unwrap();
    // A second record value with a new id still updates the row the slug names.
    store
        .insert_or_update_mesh_node(&node("runner"), Some("rotated"))
        .unwrap();
    assert_eq!(kr.accounts().len(), 1);
    assert_eq!(
        store.get_mesh_node_auth_token("runner").unwrap().as_deref(),
        Some("rotated")
    );
    store
        .insert_or_update_mesh_node(&node("runner"), None)
        .unwrap();
    assert_eq!(
        store
            .get_mesh_node_auth_token(&n.id.to_string())
            .unwrap()
            .as_deref(),
        Some("rotated")
    );
}

#[test]
fn plaintext_rows_move_to_the_keyring_once_and_a_rerun_changes_nothing() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("events.db");
    let sched_id;
    {
        let mut old = open_plain(&db);
        let sched = schedule(&mut old, "gh");
        sched_id = sched.id;
        old.insert_schedule(&sched, Some(WEBHOOK)).unwrap();
        old.insert_or_update_mesh_node(&node("runner"), Some(TOKEN))
            .unwrap();
        old.upsert_channel_bridge(&bridge("ops"), Some(SIGNING))
            .unwrap();
        assert!(contains(&disk_bytes(&db), WEBHOOK));
    }
    let kr = MemKeyring::default();
    {
        let store = open(&db, &kr);
        assert_eq!(kr.accounts().len(), 3);
        assert_eq!(
            store
                .get_schedule_webhook_secret(&sched_id)
                .unwrap()
                .as_deref(),
            Some(WEBHOOK)
        );
        assert_eq!(
            store.get_channel_signing_secret("ops").unwrap().as_deref(),
            Some(SIGNING)
        );
    }
    let bytes = disk_bytes(&db);
    for secret in [WEBHOOK, TOKEN, SIGNING] {
        assert!(!contains(&bytes, secret), "{secret} left on disk");
    }
    let before = kr.entries.lock().unwrap().clone();
    let store = open(&db, &kr);
    assert_eq!(*kr.entries.lock().unwrap(), before);
    assert_eq!(
        store.get_mesh_node_auth_token("runner").unwrap().as_deref(),
        Some(TOKEN)
    );
}

#[test]
fn a_failed_keyring_write_during_migration_leaves_the_plaintext() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("events.db");
    {
        let mut old = open_plain(&db);
        old.insert_or_update_mesh_node(&node("runner"), Some(TOKEN))
            .unwrap();
    }
    let kr = MemKeyring::default();
    kr.set_unavailable(true);
    let store = open(&db, &kr);
    assert_eq!(
        store.get_mesh_node_auth_token("runner").unwrap().as_deref(),
        Some(TOKEN)
    );
    drop(store);
    // A later start with a working keyring finishes the move.
    kr.set_unavailable(false);
    let store = open(&db, &kr);
    assert_eq!(kr.accounts().len(), 1);
    assert_eq!(
        store.get_mesh_node_auth_token("runner").unwrap().as_deref(),
        Some(TOKEN)
    );
}

#[test]
fn deleting_a_record_removes_its_entry_and_a_missing_entry_is_fine() {
    let dir = tempdir().unwrap();
    let kr = MemKeyring::default();
    let mut store = open(&dir.path().join("events.db"), &kr);
    let sched = schedule(&mut store, "gh");
    store.insert_schedule(&sched, Some(WEBHOOK)).unwrap();
    store
        .insert_or_update_mesh_node(&node("runner"), Some(TOKEN))
        .unwrap();
    store
        .upsert_channel_bridge(&bridge("ops"), Some(SIGNING))
        .unwrap();
    assert_eq!(kr.accounts().len(), 3);

    assert!(store.delete_schedule(&sched.id).unwrap());
    assert!(store.delete_mesh_node("runner").unwrap());
    assert_eq!(kr.accounts().len(), 1);
    // Remove the entry behind the store's back, then delete the record.
    kr.entries.lock().unwrap().clear();
    assert!(store.delete_channel_bridge("ops").unwrap());
    assert!(!store.delete_channel_bridge("ops").unwrap());
    assert_eq!(store.get_channel_signing_secret("ops").unwrap(), None);
}

#[test]
fn a_missing_keyring_entry_is_a_clear_error_not_an_empty_secret() {
    let dir = tempdir().unwrap();
    let kr = MemKeyring::default();
    let mut store = open(&dir.path().join("events.db"), &kr);
    let sched = schedule(&mut store, "gh");
    store.insert_schedule(&sched, Some(WEBHOOK)).unwrap();
    store
        .insert_or_update_mesh_node(&node("runner"), Some(TOKEN))
        .unwrap();
    kr.entries.lock().unwrap().clear();

    let err = store.get_schedule_webhook_secret(&sched.id).unwrap_err();
    assert!(matches!(err, StorageError::SecretUnavailable(_)));
    assert!(
        err.to_string().contains("missing from the OS keyring")
            && err.to_string().contains(&sched.id.to_string()),
        "{err}"
    );
    let err = store.get_mesh_node_auth_token("runner").unwrap_err();
    assert!(err.to_string().contains("missing from the OS keyring"));

    // A broken keyring and a keyring-less reopen are errors too.
    let (db, kr2) = (dir.path().join("events.db"), MemKeyring::default());
    drop(store);
    let reopened = open(&db, &kr2);
    assert!(reopened.get_mesh_node_auth_token("runner").is_err());
    drop(reopened);
    let plain = open_plain(&db);
    let err = plain.get_mesh_node_auth_token("runner").unwrap_err();
    assert!(err.to_string().contains("not available"), "{err}");
}

#[test]
fn debug_output_and_records_never_show_secrets() {
    let dir = tempdir().unwrap();
    let kr = MemKeyring::default();
    let mut store = open(&dir.path().join("events.db"), &kr);
    let sched = schedule(&mut store, "gh");
    store.insert_schedule(&sched, Some(WEBHOOK)).unwrap();
    assert!(!format!("{store:?}").contains(WEBHOOK));
    let rec = store.get_schedule(&sched.id).unwrap().unwrap();
    assert!(!format!("{rec:?}").contains(WEBHOOK));
}

#[test]
fn moving_the_database_keeps_its_secrets_and_two_stores_do_not_collide() {
    let dir = tempdir().unwrap();
    let kr = MemKeyring::default();
    let old = dir.path().join("a").join("events.db");
    let sched_id;
    {
        let mut store = open(&old, &kr);
        let sched = schedule(&mut store, "gh");
        sched_id = sched.id;
        store.insert_schedule(&sched, Some(WEBHOOK)).unwrap();
    }
    let new = dir.path().join("moved").join("renamed.db");
    std::fs::create_dir_all(new.parent().unwrap()).unwrap();
    for suffix in ["", "-wal", "-shm"] {
        let (mut from, mut to) = (old.as_os_str().to_owned(), new.as_os_str().to_owned());
        from.push(suffix);
        to.push(suffix);
        if Path::new(&from).exists() {
            std::fs::rename(from, to).unwrap();
        }
    }
    let store = open(&new, &kr);
    assert_eq!(
        store
            .get_schedule_webhook_secret(&sched_id)
            .unwrap()
            .as_deref(),
        Some(WEBHOOK)
    );
    assert_eq!(kr.accounts().len(), 1);

    // A different store gets its own id, so equal record ids and slugs never share entries.
    let mut other = open(&dir.path().join("other.db"), &kr);
    other
        .insert_or_update_mesh_node(&node("runner"), Some("x"))
        .unwrap();
    assert_eq!(kr.accounts().len(), 2);
    let ids: Vec<_> = kr
        .accounts()
        .iter()
        .map(|a| a.rsplit('@').next().unwrap().to_owned())
        .collect();
    assert_ne!(ids[0], ids[1]);
}
