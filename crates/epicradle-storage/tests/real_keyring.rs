//! The real OS keyring behind epiCradle's secrets code.
//!
//! Every other test uses an in-memory backend. This one is `#[ignore]`d because it writes a
//! throwaway entry to the real OS keyring (on macOS it may show a Keychain prompt). Run it by
//! hand, on a machine where that is fine:
//!
//! ```text
//! cargo test -p epicradle-storage --test real_keyring -- --ignored --nocapture
//! ```
//!
//! It uses its own service name, `dev.epicradle.test.real-keyring-<random>`, never the one real
//! secrets use. It removes every entry it made, also when an assertion fails.

use std::sync::{Arc, Mutex};

use epicradle_storage::EventStore;
use epicradle_types::{
    MeshNodeRecord, MeshTransportKind, NodeCapabilities, NodeId, NodeStatus, OsKeyringBackend,
    SecretBackend, TrustLevel,
};
use jiff::Timestamp;
use tempfile::tempdir;

/// Passes every call to the real keyring and remembers the accounts it wrote, so the test can
/// look for them afterwards and remove them in the end.
#[derive(Clone)]
struct Recording {
    real: Arc<OsKeyringBackend>,
    accounts: Arc<Mutex<Vec<String>>>,
}

impl SecretBackend for Recording {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        self.real.get(account)
    }
    fn set(&self, account: &str, secret: &str) -> Result<(), String> {
        self.accounts.lock().unwrap().push(account.to_owned());
        self.real.set(account, secret).inspect_err(|error| {
            eprintln!("Disposable OS keyring write failed: {error}");
        })
    }
    fn delete(&self, account: &str) -> Result<(), String> {
        self.real.delete(account)
    }
}

/// Removes every recorded entry when the test ends, whether it passed or panicked.
struct Cleanup(Recording);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let accounts = self.0.accounts.lock().unwrap().clone();
        for account in accounts {
            let _ = self.0.real.delete(&account);
        }
    }
}

fn node(slug: &str) -> MeshNodeRecord {
    let now = Timestamp::now();
    MeshNodeRecord {
        id: NodeId::new(),
        slug: slug.into(),
        display_name: "Throwaway".into(),
        endpoint: "tcp://127.0.0.1:1".into(),
        transport: MeshTransportKind::TcpMesh,
        principal: format!("node:{slug}"),
        capabilities: NodeCapabilities {
            os: "test".into(),
            arch: "test".into(),
            tags: vec![],
            max_concurrent_slots: 1,
            models: vec![],
            sandbox_backend: "none".into(),
        },
        trust: TrustLevel::WorkspaceData,
        status: NodeStatus::Online,
        active_slots: 0,
        last_seen_at: now,
        created_at: now,
    }
}

#[test]
#[ignore = "writes a throwaway entry to the real OS keyring; run by hand"]
fn a_secret_goes_through_the_real_keyring_and_is_gone_after_the_delete() {
    // The service name must outlive the backend; one leaked string per run is fine.
    let service: &'static str = Box::leak(
        format!("dev.epicradle.test.real-keyring-{}", ulid::Ulid::generate()).into_boxed_str(),
    );
    let recording = Recording {
        real: Arc::new(OsKeyringBackend::new(service)),
        accounts: Arc::default(),
    };
    let _cleanup = Cleanup(recording.clone());

    let dir = tempdir().unwrap();
    let db = dir.path().join("events.db");
    let mut store =
        EventStore::open_with_secret_backend(&db, Some(Box::new(recording.clone()))).unwrap();
    assert!(store.secrets_use_keyring());

    // Register: the value is in the keyring and not in the database file.
    store
        .insert_or_update_mesh_node(&node("throwaway"), Some("first-real-keyring-value"))
        .unwrap();
    let accounts = recording.accounts.lock().unwrap().clone();
    assert_eq!(accounts.len(), 1, "one entry after registering");
    assert_eq!(
        recording.get(&accounts[0]).unwrap().as_deref(),
        Some("first-real-keyring-value")
    );

    // A stopped copy on the same host must retain the store ID that selects
    // the keyring entry. Rotate only in the restored copy.
    drop(store);
    let restored = dir.path().join("restored.db");
    std::fs::copy(&db, &restored).unwrap();
    let mut store =
        EventStore::open_with_secret_backend(&restored, Some(Box::new(recording.clone()))).unwrap();
    assert_eq!(
        store
            .get_mesh_node_auth_token("throwaway")
            .unwrap()
            .as_deref(),
        Some("first-real-keyring-value")
    );

    // Rotate: the store reads the new value and the old entry is removed.
    store
        .insert_or_update_mesh_node(&node("throwaway"), Some("second-real-keyring-value"))
        .unwrap();
    assert_eq!(
        store
            .get_mesh_node_auth_token("throwaway")
            .unwrap()
            .as_deref(),
        Some("second-real-keyring-value")
    );
    let accounts = recording.accounts.lock().unwrap().clone();
    assert_eq!(
        accounts.len(),
        2,
        "a rotation files the value under a new account"
    );
    assert_eq!(
        recording.get(&accounts[0]).unwrap(),
        None,
        "old entry removed"
    );

    // Delete: no entry is left.
    assert!(store.delete_mesh_node("throwaway").unwrap());
    for account in &accounts {
        assert_eq!(
            recording.get(account).unwrap(),
            None,
            "entry {account} is still in the keyring"
        );
    }
    drop(store);
    for path in [db, restored] {
        let bytes = std::fs::read(path).unwrap();
        for value in ["first-real-keyring-value", "second-real-keyring-value"] {
            assert!(
                !bytes.windows(value.len()).any(|w| w == value.as_bytes()),
                "the database file holds {value}"
            );
        }
    }
}
