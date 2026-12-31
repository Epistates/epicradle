//! Permissions and temp-file hygiene for the event store and the blob store.

use std::fs;
use std::time::{Duration, SystemTime};

use epicradle_storage::{CasStore, EventStore};

#[cfg(unix)]
fn mode(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[cfg(unix)]
#[test]
fn event_store_creates_private_dir_and_db() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let db = data.join("events.db");
    let mut store = EventStore::open(&db).unwrap();
    store
        .create_session(
            root.path(),
            "t",
            "mock",
            epicradle_types::BlobHash::digest(b"p"),
        )
        .unwrap();
    assert_eq!(mode(&data), 0o700);
    assert_eq!(mode(&db), 0o600);
    for side in ["events.db-wal", "events.db-shm"] {
        let path = data.join(side);
        if path.exists() {
            assert_eq!(mode(&path) & 0o077, 0, "{side}");
        }
    }
}

#[cfg(unix)]
#[test]
fn existing_world_readable_data_is_tightened() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let db = data.join("events.db");
    drop(EventStore::open(&db).unwrap());
    fs::set_permissions(&data, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&db, fs::Permissions::from_mode(0o644)).unwrap();
    drop(EventStore::open(&db).unwrap());
    assert_eq!(mode(&data), 0o700);
    assert_eq!(mode(&db), 0o600);
}

#[cfg(unix)]
#[test]
fn cas_directories_are_private_and_old_ones_are_tightened() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let blobs = root.path().join("blobs");
    let cas = CasStore::open(&blobs).unwrap();
    let hash = cas.put(b"secret bytes").unwrap();
    assert_eq!(mode(&blobs), 0o700);
    let shard = blobs.join(hash.shard_prefix());
    assert_eq!(mode(&shard), 0o700);
    assert_eq!(mode(&shard.join(hash.as_str())), 0o600);

    fs::set_permissions(&shard, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&blobs, fs::Permissions::from_mode(0o755)).unwrap();
    let cas = CasStore::open(&blobs).unwrap();
    assert_eq!(mode(&blobs), 0o700);
    assert_eq!(mode(&shard), 0o700);
    assert_eq!(cas.get(&hash).unwrap().unwrap(), b"secret bytes");
}

#[test]
fn crashed_writes_leave_no_temp_files_after_reopen() {
    let root = tempfile::tempdir().unwrap();
    let blobs = root.path().join("blobs");
    let cas = CasStore::open(&blobs).unwrap();
    let hash = cas.put(b"kept").unwrap();
    let shard = blobs.join(hash.shard_prefix());
    let stale = shard.join(".cas-tmp-stale");
    let fresh = shard.join(".cas-tmp-fresh");
    fs::write(&stale, b"half a blob").unwrap();
    fs::write(&fresh, b"in progress").unwrap();
    let old = SystemTime::now() - Duration::from_hours(3);
    fs::File::options()
        .write(true)
        .open(&stale)
        .unwrap()
        .set_modified(old)
        .unwrap();

    let cas = CasStore::open(&blobs).unwrap();
    assert!(!stale.exists(), "stale temp file must be removed");
    assert!(fresh.exists(), "a write in progress must be left alone");
    assert_eq!(cas.get(&hash).unwrap().unwrap(), b"kept");
    assert_eq!(cas.list_hashes().unwrap(), vec![hash]);
}
