//! Webhook, channel and mesh secrets.
//!
//! When the OS keyring is usable, a secret lives there and the database column holds only a
//! fixed marker. When it is not (disabled with `EPICRADLE_DISABLE_KEYRING`, a temporary data dir, or
//! a keyring error), the value stays in the database column, which is owner-only (`0600`).
//! Callers read secrets through the store and never see the marker.
//!
//! Every write files the secret under a fresh keyring account, `<kind>:<nonce>@<store id>`, and the
//! column holds a marker that carries the nonce. The keyring is called outside the SQLite write
//! lock, which a slow OS prompt would otherwise hold for every other writer. The transaction only
//! flips the row's pointer. After it commits, the account the row used to point at is deleted; if
//! it does not commit, the new account is. Accounts are never rewritten, so two writers cannot
//! overwrite each other's entry and nothing needs restoring. A crash between the keyring write
//! and the commit can leave an unreferenced entry behind, which is harmless.
//!
//! The store id is random, made on first open and kept in `schema_meta`, so moving or renaming
//! the data dir keeps its secrets. A copy of `events.db` on the same machine shares the store id
//! and so the same entries: deleting or replacing a secret in one copy removes the entry the
//! other copy still points at, and that copy then fails with a "missing from the OS keyring"
//! error until the secret is registered again. A copy on another machine has no entries at all,
//! as the keyring is local to the machine.

use std::fmt;
use std::path::Path;

use epicradle_types::{OsKeyringBackend, SecretBackend, should_use_os_keyring};
use rusqlite::{OptionalExtension, params};

use crate::event_store::{EventStore, StorageError};

/// Keyring service name for these secrets. Provider API keys use a different service.
pub const SECRET_SERVICE: &str = "dev.epicradle.secrets";

/// Starts every column value that points into the keyring, whatever the version.
const REF_PREFIX: &str = "epicradle-secret-ref:";

/// Starts the current marker. The rest is the nonce of the keyring account.
const MARKER_PREFIX: &str = "epicradle-secret-ref:keyring:v2:";

/// `schema_meta` key set while the write-ahead log may still hold plaintext secrets.
pub(crate) const SCRUB_PENDING_KEY: &str = "secret_scrub_pending";

const BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(5000);
const SCRUB_BUSY_WAIT: std::time::Duration = std::time::Duration::from_millis(250);

/// A keyring stand-in must be movable to the thread that owns the store.
pub type BoxedSecretBackend = Box<dyn SecretBackend + Send>;

/// The kinds of secret the store keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SecretKind {
    Webhook,
    Mesh,
    Channel,
}

impl SecretKind {
    const fn account_prefix(self) -> &'static str {
        match self {
            Self::Webhook => "schedule-webhook",
            Self::Mesh => "mesh-node-token",
            Self::Channel => "channel-signing",
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Webhook => "schedule",
            Self::Mesh => "mesh node",
            Self::Channel => "channel bridge",
        }
    }

    const fn table_column(self) -> (&'static str, &'static str) {
        match self {
            Self::Webhook => ("schedules", "webhook_secret"),
            Self::Mesh => ("mesh_nodes", "auth_token"),
            Self::Channel => ("channel_bridges", "signing_secret"),
        }
    }
}

const KINDS: [SecretKind; 3] = [SecretKind::Webhook, SecretKind::Mesh, SecretKind::Channel];

/// The OS keyring when it may be used for the database at `db_path`, else `None`.
pub(crate) fn default_backend(db_path: &Path) -> Option<BoxedSecretBackend> {
    should_use_os_keyring(db_path)
        .then(|| Box::new(OsKeyringBackend::new(SECRET_SERVICE)) as BoxedSecretBackend)
}

/// A secret placed in the keyring, or kept for the database, but not yet pointed at by a row.
#[derive(Debug)]
pub(crate) struct StagedSecret {
    /// What the database column should hold.
    pub(crate) column: String,
    /// The keyring account written for it, if the keyring took it.
    account: Option<String>,
}

/// Where secrets go for one event store.
pub(crate) struct SecretVault {
    backend: Option<BoxedSecretBackend>,
    /// Random id kept in the database, so two stores never share keyring entries and a moved
    /// database keeps its own.
    scope: String,
}

impl fmt::Debug for SecretVault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretVault")
            .field("keyring", &self.backend.is_some())
            .finish_non_exhaustive()
    }
}

/// A random 128-bit token in hex.
fn fresh_nonce() -> String {
    let hash =
        blake3::hash(format!("{}{}", ulid::Ulid::generate(), ulid::Ulid::generate()).as_bytes());
    hash.to_hex()[..32].to_owned()
}

impl SecretVault {
    /// No keyring: every secret stays in the database.
    pub(crate) fn database_only() -> Self {
        Self {
            backend: None,
            scope: String::new(),
        }
    }

    pub(crate) fn with_backend(backend: Option<BoxedSecretBackend>) -> Self {
        Self {
            backend,
            scope: String::new(),
        }
    }

    pub(crate) fn set_store_id(&mut self, id: String) {
        self.scope = id;
    }

    pub(crate) fn uses_keyring(&self) -> bool {
        self.backend.is_some()
    }

    fn account(&self, kind: SecretKind, nonce: &str) -> String {
        format!("{}:{nonce}@{}", kind.account_prefix(), self.scope)
    }

    /// The account a column value points at, `None` for plaintext. An old or unknown reference
    /// is an error: this version cannot read it.
    fn account_of(&self, kind: SecretKind, raw: &str) -> Result<Option<String>, StorageError> {
        if let Some(nonce) = raw.strip_prefix(MARKER_PREFIX) {
            return Ok(Some(self.account(kind, nonce)));
        }
        if raw.starts_with(REF_PREFIX) {
            return Err(StorageError::SecretUnavailable(format!(
                "the secret for {} is stored as `{raw}`, a keyring reference this version of \
                 epiCradle cannot read; register it again",
                kind.label()
            )));
        }
        Ok(None)
    }

    /// Puts `value` in the keyring under a new account and says what the database column should
    /// hold: a marker when the keyring took it, else the value itself. Never fails the caller.
    ///
    /// Call this before opening the write transaction: the keyring can block. Then pass the
    /// result to [`SecretVault::discard`] if the row does not end up pointing at it.
    pub(crate) fn stage(&self, kind: SecretKind, value: &str) -> StagedSecret {
        let plain = || StagedSecret {
            column: value.to_owned(),
            account: None,
        };
        let Some(backend) = &self.backend else {
            tracing::info!(kind = kind.label(), storage = "database", "stored secret");
            return plain();
        };
        let nonce = fresh_nonce();
        let account = self.account(kind, &nonce);
        // Read back, so a backend that drops writes cannot cost the only copy.
        match backend
            .set(&account, value)
            .and_then(|()| backend.get(&account))
        {
            Ok(Some(kept)) if kept == value => {
                tracing::info!(kind = kind.label(), storage = "os_keyring", "stored secret");
                return StagedSecret {
                    column: format!("{MARKER_PREFIX}{nonce}"),
                    account: Some(account),
                };
            }
            Ok(_) => tracing::warn!(
                kind = kind.label(),
                "the OS keyring did not keep the secret; storing it in the database"
            ),
            Err(err) => tracing::warn!(
                kind = kind.label(),
                "the OS keyring is unavailable ({err}); storing the secret in the database"
            ),
        }
        // A half-written entry must not linger.
        let _ = backend.delete(&account);
        plain()
    }

    /// The staged secret was not committed to any row: remove its keyring entry.
    pub(crate) fn discard(&self, staged: &StagedSecret) {
        if let Some(account) = &staged.account {
            self.delete_account(account);
        }
    }

    /// A committed row no longer points at `old_column`: remove the entry it named, if any.
    pub(crate) fn release(&self, kind: SecretKind, old_column: &str) {
        match self.account_of(kind, old_column) {
            Ok(Some(account)) => self.delete_account(&account),
            Ok(None) => {}
            Err(err) => tracing::warn!(kind = kind.label(), "left a keyring entry behind: {err}"),
        }
    }

    /// Turns a column value into the secret.
    pub(crate) fn resolve(
        &self,
        kind: SecretKind,
        id: &str,
        raw: Option<String>,
    ) -> Result<Option<String>, StorageError> {
        let Some(raw) = raw else { return Ok(None) };
        let Some(account) = self.account_of(kind, &raw)? else {
            return Ok(Some(raw));
        };
        let label = kind.label();
        let Some(backend) = &self.backend else {
            return Err(StorageError::SecretUnavailable(format!(
                "secret for {label} {id} is stored in the OS keyring, which is not available here \
                 (keyring disabled or temporary data dir)"
            )));
        };
        match backend.get(&account) {
            Ok(Some(value)) => Ok(Some(value)),
            Ok(None) => Err(StorageError::SecretUnavailable(format!(
                "secret for {label} {id} is missing from the OS keyring; register it again to \
                 restore it"
            ))),
            Err(err) => Err(StorageError::SecretUnavailable(format!(
                "could not read the secret for {label} {id} from the OS keyring: {err}"
            ))),
        }
    }

    /// Removes a keyring entry. A missing entry is fine, and a failure is only logged.
    fn delete_account(&self, account: &str) {
        if let Some(backend) = &self.backend
            && let Err(err) = backend.delete(account)
        {
            tracing::warn!("could not remove a secret from the OS keyring: {err}");
        }
    }
}

/// Returns the store id kept in `schema_meta`, making it on first use.
pub(crate) fn load_or_create_store_id(conn: &rusqlite::Connection) -> Result<String, StorageError> {
    conn.execute(
        "INSERT OR IGNORE INTO schema_meta (key, value) VALUES ('secret_store_id', ?1)",
        params![fresh_nonce()],
    )?;
    Ok(conn.query_row(
        "SELECT value FROM schema_meta WHERE key = 'secret_store_id'",
        [],
        |r| r.get(0),
    )?)
}

impl EventStore {
    /// True when new secrets go to the OS keyring.
    #[must_use]
    pub fn secrets_use_keyring(&self) -> bool {
        self.secrets.uses_keyring()
    }

    /// Moves plaintext secrets into the keyring and leaves the marker in their place.
    ///
    /// Each row is handled on its own and a second run finds nothing to do. When the keyring
    /// does not take a value, that row keeps its plaintext. Returns the number of rows moved.
    /// Another process may be migrating or registering secrets in the same database, so each row
    /// is moved under the write lock; see [`EventStore::migrate_secret_row`].
    pub(crate) fn migrate_secrets_to_keyring(&mut self) -> Result<usize, StorageError> {
        if !self.secrets.uses_keyring() {
            return Ok(0);
        }
        let mut moved = 0;
        for kind in KINDS {
            for (id, value) in self.plaintext_secret_rows(kind)? {
                if self.migrate_secret_row(kind, &id, &value)? {
                    moved += 1;
                }
            }
        }
        self.scrub_wal_if_pending()?;
        Ok(moved)
    }

    /// Rows of `kind` whose column still holds a plaintext secret.
    fn plaintext_secret_rows(
        &self,
        kind: SecretKind,
    ) -> Result<Vec<(String, String)>, StorageError> {
        let (table, column) = kind.table_column();
        let mut stmt = self.conn.prepare(&format!(
            "SELECT id, {column} FROM {table} WHERE {column} IS NOT NULL
             AND {column} != '' AND {column} NOT LIKE ?1"
        ))?;
        Ok(stmt
            .query_map(params![format!("{REF_PREFIX}%")], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<Result<_, _>>()?)
    }

    /// Moves one row's plaintext `seen` into the keyring. Returns whether it moved.
    ///
    /// The secret goes into the keyring under a new account first, with no lock held. Then the
    /// row is read again under the write lock, and it is switched to the new account only if it
    /// still holds `seen`. A row that another process already moved or re-registered is left
    /// alone, and the new account is removed: no row points at it, and no account a row depends
    /// on is ever touched. The lock is held only for the database work.
    fn migrate_secret_row(
        &mut self,
        kind: SecretKind,
        id: &str,
        seen: &str,
    ) -> Result<bool, StorageError> {
        let (table, column) = kind.table_column();
        let staged = self.secrets.stage(kind, seen);
        if staged.account.is_none() {
            tracing::warn!(
                kind = kind.label(),
                id,
                "could not move the secret to the OS keyring; leaving it in the database"
            );
            return Ok(false);
        }
        let switched = (|| -> Result<bool, StorageError> {
            let tx = self
                .conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let current: Option<String> = tx
                .query_row(
                    &format!("SELECT {column} FROM {table} WHERE id = ?1"),
                    params![id],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            if current.as_deref() != Some(seen) {
                return Ok(false);
            }
            tx.execute(
                &format!("UPDATE {table} SET {column} = ?1 WHERE id = ?2"),
                params![staged.column, id],
            )?;
            // Same transaction as the marker: a crash before the scrub cannot lose the duty.
            tx.execute(
                "INSERT OR REPLACE INTO schema_meta (key, value) VALUES (?1, ?2)",
                params![SCRUB_PENDING_KEY, ulid::Ulid::generate().to_string()],
            )?;
            tx.commit()?;
            Ok(true)
        })();
        match switched {
            Ok(true) => {
                tracing::info!(
                    kind = kind.label(),
                    id,
                    "moved secret from the database to the OS keyring"
                );
                Ok(true)
            }
            Ok(false) => {
                self.secrets.discard(&staged);
                Ok(false)
            }
            Err(err) => {
                self.secrets.discard(&staged);
                Err(err)
            }
        }
    }

    /// Truncates the write-ahead log when a migration left old plaintext frames in it.
    ///
    /// The need is recorded in `schema_meta` with the marker, so it survives a crash and is
    /// retried on every open. A checkpoint that another reader blocks reports busy, and then
    /// the flag stays set. It is cleared only when the checkpoint finished and the flag still
    /// holds the token seen before it, so a migration that ran meanwhile keeps its own request.
    /// Returns whether nothing is left pending.
    pub(crate) fn scrub_wal_if_pending(&self) -> Result<bool, StorageError> {
        let token: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM schema_meta WHERE key = ?1",
                params![SCRUB_PENDING_KEY],
                |r| r.get(0),
            )
            .optional()?;
        let Some(token) = token else { return Ok(true) };
        // Do not stall every open for the full busy timeout behind a long reader.
        self.conn.busy_timeout(SCRUB_BUSY_WAIT)?;
        let busy = self
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                r.get::<_, i64>(0)
            });
        self.conn.busy_timeout(BUSY_TIMEOUT)?;
        if busy? != 0 {
            tracing::warn!(
                "the write-ahead log could not be truncated because another connection is \
                 reading; old secret values may stay in it until the next start"
            );
            return Ok(false);
        }
        self.conn.execute(
            "DELETE FROM schema_meta WHERE key = ?1 AND value = ?2",
            params![SCRUB_PENDING_KEY, token],
        )?;
        Ok(true)
    }

    /// Runs a registration that may store a secret.
    ///
    /// `secret` goes into the keyring (or stays plaintext) first, with no lock held. Then one
    /// write transaction runs: `row_id` picks the record id and `write` puts the row in the
    /// database with the column value it is given. After the commit, the keyring entry the row
    /// used to point at is removed. If the row does not commit, the new entry is removed
    /// instead, so a failed re-registration cannot cost the old secret.
    pub(crate) fn write_with_secret(
        &self,
        kind: SecretKind,
        secret: Option<&str>,
        row_id: impl FnOnce() -> Result<String, StorageError>,
        write: impl FnOnce(&rusqlite::Connection, &str, Option<&str>) -> rusqlite::Result<()>,
    ) -> Result<(), StorageError> {
        let staged = secret.map(|value| self.secrets.stage(kind, value));
        match self.write_row(kind, staged.as_ref(), row_id, write) {
            Ok(replaced) => {
                if let Some(old) = replaced {
                    self.secrets.release(kind, &old);
                }
                Ok(())
            }
            Err(err) => {
                if let Some(staged) = &staged {
                    self.secrets.discard(staged);
                }
                Err(err)
            }
        }
    }

    /// The transaction half of [`EventStore::write_with_secret`]. Returns the column value the
    /// row held before, when the write replaced it.
    fn write_row(
        &self,
        kind: SecretKind,
        staged: Option<&StagedSecret>,
        row_id: impl FnOnce() -> Result<String, StorageError>,
        write: impl FnOnce(&rusqlite::Connection, &str, Option<&str>) -> rusqlite::Result<()>,
    ) -> Result<Option<String>, StorageError> {
        let (table, column) = kind.table_column();
        let read_column =
            |conn: &rusqlite::Connection, id: &str| -> Result<Option<String>, StorageError> {
                Ok(conn
                    .query_row(
                        &format!("SELECT {column} FROM {table} WHERE id = ?1"),
                        params![id],
                        |r| r.get(0),
                    )
                    .optional()?
                    .flatten())
            };
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let id = row_id()?;
        let before = read_column(&tx, &id)?;
        write(&tx, &id, staged.map(|s| s.column.as_str()))?;
        let after = read_column(&tx, &id)?;
        tx.commit()?;
        Ok(before.filter(|old| after.as_ref() != Some(old)))
    }

    /// Ids and raw secret column for the row matching `slug_or_id`, for kinds keyed by slug.
    pub(crate) fn slug_row_id(
        &self,
        table: &str,
        slug_or_id: &str,
    ) -> Result<Option<String>, StorageError> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT id FROM {table} WHERE slug = ?1 OR id = ?1"),
                params![slug_or_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Reads and resolves the secret column of the row matching `slug_or_id` (or `id` only).
    pub(crate) fn read_secret(
        &self,
        kind: SecretKind,
        key: &str,
        by_slug: bool,
    ) -> Result<Option<String>, StorageError> {
        let (table, column) = kind.table_column();
        let filter = if by_slug {
            "slug = ?1 OR id = ?1"
        } else {
            "id = ?1"
        };
        let row: Option<(String, Option<String>)> = self
            .conn
            .query_row(
                &format!("SELECT id, {column} FROM {table} WHERE {filter}"),
                params![key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match row {
            Some((id, raw)) => self.secrets.resolve(kind, &id, raw),
            None => Ok(None),
        }
    }

    /// Deletes a schedule, its runs and its webhook secret. Returns whether it existed.
    pub fn delete_schedule(
        &mut self,
        id: &epicradle_types::ScheduleId,
    ) -> Result<bool, StorageError> {
        self.delete_secret_row(SecretKind::Webhook, "schedules", &id.to_string())
    }

    /// Deletes the row `id` and then the keyring entry it pointed at. The keyring is not
    /// called until the delete has committed.
    fn delete_secret_row(
        &self,
        kind: SecretKind,
        table: &str,
        id: &str,
    ) -> Result<bool, StorageError> {
        let (_, column) = kind.table_column();
        // Only a deleted row owns the entry: another copy of this store may share it.
        let deleted: Option<Option<String>> = self
            .conn
            .query_row(
                &format!("DELETE FROM {table} WHERE id = ?1 RETURNING {column}"),
                params![id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(Some(old)) = &deleted {
            self.secrets.release(kind, old);
        }
        Ok(deleted.is_some())
    }

    /// Deletes a mesh node and its token. Returns whether it existed.
    pub fn delete_mesh_node(&mut self, slug_or_id: &str) -> Result<bool, StorageError> {
        self.delete_slug_row(SecretKind::Mesh, "mesh_nodes", slug_or_id)
    }

    /// Deletes a channel bridge and its signing secret. Returns whether it existed.
    pub fn delete_channel_bridge(&mut self, slug_or_id: &str) -> Result<bool, StorageError> {
        self.delete_slug_row(SecretKind::Channel, "channel_bridges", slug_or_id)
    }

    fn delete_slug_row(
        &self,
        kind: SecretKind,
        table: &str,
        slug_or_id: &str,
    ) -> Result<bool, StorageError> {
        let Some(id) = self.slug_row_id(table, slug_or_id)? else {
            return Ok(false);
        };
        self.delete_secret_row(kind, table, &id)
    }
}

#[cfg(test)]
mod tests {
    //! Interleavings of two handles on one database. The backend is in memory, never the OS
    //! keyring.

    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use super::*;

    /// Holds one `set` of a chosen value until released.
    #[derive(Default)]
    struct Gate {
        block_value: Option<String>,
        entered: bool,
        released: bool,
    }

    #[derive(Clone, Default)]
    struct MemKeyring {
        entries: Arc<Mutex<BTreeMap<String, String>>>,
        fail_set: Arc<Mutex<bool>>,
        /// When set, every call tries to take the write lock of this database first.
        probe_db: Arc<Mutex<Option<std::path::PathBuf>>>,
        calls: Arc<Mutex<usize>>,
        lock_violations: Arc<Mutex<usize>>,
        gate: Arc<(Mutex<Gate>, std::sync::Condvar)>,
    }

    impl MemKeyring {
        fn value(&self, account: &str) -> Option<String> {
            self.entries.lock().unwrap().get(account).cloned()
        }
        fn len(&self) -> usize {
            self.entries.lock().unwrap().len()
        }
        fn values(&self) -> Vec<String> {
            self.entries.lock().unwrap().values().cloned().collect()
        }
        /// A keyring call made while another connection holds the write lock is a violation.
        fn probe(&self) {
            *self.calls.lock().unwrap() += 1;
            let Some(path) = self.probe_db.lock().unwrap().clone() else {
                return;
            };
            let conn = rusqlite::Connection::open(path).unwrap();
            conn.busy_timeout(std::time::Duration::ZERO).unwrap();
            if conn.execute_batch("BEGIN IMMEDIATE; ROLLBACK;").is_err() {
                *self.lock_violations.lock().unwrap() += 1;
            }
        }
        fn block_next_set_of(&self, value: &str) {
            self.gate.0.lock().unwrap().block_value = Some(value.to_owned());
        }
        fn wait_until_blocked(&self) {
            let (lock, cv) = &*self.gate;
            let mut g = lock.lock().unwrap();
            while !g.entered {
                g = cv.wait(g).unwrap();
            }
        }
        fn release(&self) {
            let (lock, cv) = &*self.gate;
            lock.lock().unwrap().released = true;
            cv.notify_all();
        }
    }

    impl SecretBackend for MemKeyring {
        fn get(&self, account: &str) -> Result<Option<String>, String> {
            self.probe();
            Ok(self.value(account))
        }
        fn set(&self, account: &str, secret: &str) -> Result<(), String> {
            self.probe();
            if *self.fail_set.lock().unwrap() {
                return Err("keyring refused".into());
            }
            let (lock, cv) = &*self.gate;
            let mut g = lock.lock().unwrap();
            if g.block_value.as_deref() == Some(secret) {
                g.entered = true;
                cv.notify_all();
                while !g.released {
                    g = cv.wait(g).unwrap();
                }
            }
            drop(g);
            self.entries
                .lock()
                .unwrap()
                .insert(account.to_owned(), secret.to_owned());
            Ok(())
        }
        fn delete(&self, account: &str) -> Result<(), String> {
            self.probe();
            self.entries.lock().unwrap().remove(account);
            Ok(())
        }
    }

    fn insert_bridge(store: &EventStore, id: &str, secret: &str) {
        store
            .conn
            .execute(
                "INSERT INTO channel_bridges (id, slug, kind, display_name, min_attention,
                    signing_secret, created_at, updated_at)
                 VALUES (?1, ?1, 'slack', 'Ops', 'action_required', ?2, 'now', 'now')",
                params![id, secret],
            )
            .unwrap();
    }

    fn raw_column(store: &EventStore, id: &str) -> String {
        store
            .conn
            .query_row(
                "SELECT signing_secret FROM channel_bridges WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// A handle that has read plaintext rows but not yet migrated them, plus the keyring.
    fn stale_handle(path: &Path, kr: &MemKeyring) -> (EventStore, Vec<(String, String)>) {
        let mut b = EventStore::open_with_secret_backend(path, None).unwrap();
        insert_bridge(&b, "c1", "old-secret");
        b.secrets = SecretVault::with_backend(Some(Box::new(kr.clone())));
        let id = load_or_create_store_id(&b.conn).unwrap();
        b.secrets.set_store_id(id);
        let rows = b.plaintext_secret_rows(SecretKind::Channel).unwrap();
        assert_eq!(rows.len(), 1);
        (b, rows)
    }

    #[test]
    fn a_stale_migration_never_forgets_the_entry_another_process_made() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.db");
        let kr = MemKeyring::default();
        let (mut b, rows) = stale_handle(&path, &kr);
        // Process A opens the same database and migrates the row first.
        let a = EventStore::open_with_secret_backend(&path, Some(Box::new(kr.clone()))).unwrap();
        assert!(raw_column(&a, "c1").starts_with(MARKER_PREFIX));
        assert_eq!(kr.len(), 1);
        // B now works from its stale read.
        for (id, value) in rows {
            assert!(
                !b.migrate_secret_row(SecretKind::Channel, &id, &value)
                    .unwrap()
            );
        }
        assert_eq!(kr.len(), 1, "A's entry must survive");
        assert_eq!(
            b.read_secret(SecretKind::Channel, "c1", false)
                .unwrap()
                .as_deref(),
            Some("old-secret")
        );
    }

    #[test]
    fn a_stale_migration_does_not_overwrite_a_concurrent_reregistration() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.db");
        let kr = MemKeyring::default();
        let (mut b, rows) = stale_handle(&path, &kr);
        // Another process registers a new secret for the same row, and the keyring takes it.
        let c = EventStore::open_with_secret_backend(&path, None).unwrap();
        c.conn
            .execute(
                "UPDATE channel_bridges SET signing_secret = 'new-secret' WHERE id = 'c1'",
                [],
            )
            .unwrap();
        let mut c = c;
        c.secrets = SecretVault::with_backend(Some(Box::new(kr.clone())));
        c.secrets
            .set_store_id(load_or_create_store_id(&c.conn).unwrap());
        c.write_with_secret(
            SecretKind::Channel,
            Some("newer-secret"),
            || Ok("c1".into()),
            |conn, id, column| {
                conn.execute(
                    "UPDATE channel_bridges SET signing_secret = ?1 WHERE id = ?2",
                    params![column, id],
                )
                .map(|_| ())
            },
        )
        .unwrap();
        for (id, value) in rows {
            assert!(
                !b.migrate_secret_row(SecretKind::Channel, &id, &value)
                    .unwrap()
            );
        }
        assert_eq!(
            b.read_secret(SecretKind::Channel, "c1", false)
                .unwrap()
                .as_deref(),
            Some("newer-secret")
        );
        assert!(raw_column(&b, "c1").starts_with(MARKER_PREFIX));
    }

    #[test]
    fn a_failed_write_puts_the_old_keyring_entry_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.db");
        let kr = MemKeyring::default();
        let store =
            EventStore::open_with_secret_backend(&path, Some(Box::new(kr.clone()))).unwrap();
        let write_ok = |value: &str| {
            store.write_with_secret(
                SecretKind::Channel,
                Some(value),
                || Ok("c1".into()),
                |conn, id, column| {
                    conn.execute(
                        "INSERT INTO channel_bridges (id, slug, kind, display_name,
                            min_attention, signing_secret, created_at, updated_at)
                         VALUES (?1, ?1, 'slack', 'Ops', 'x', ?2, 'n', 'n')
                         ON CONFLICT(id) DO UPDATE SET signing_secret = excluded.signing_secret",
                        params![id, column],
                    )
                    .map(|_| ())
                },
            )
        };
        write_ok("first").unwrap();
        // The database write fails after the keyring took the new value.
        let failed = store.write_with_secret(
            SecretKind::Channel,
            Some("second"),
            || Ok("c1".into()),
            |_, _, _| Err(rusqlite::Error::InvalidQuery),
        );
        assert!(failed.is_err());
        assert_eq!(
            store
                .read_secret(SecretKind::Channel, "c1", false)
                .unwrap()
                .as_deref(),
            Some("first")
        );
        // The keyring refuses the new value, so it would fall back to plaintext, but the
        // database write fails: the working entry must still be there.
        *kr.fail_set.lock().unwrap() = true;
        let failed = store.write_with_secret(
            SecretKind::Channel,
            Some("third"),
            || Ok("c1".into()),
            |_, _, _| Err(rusqlite::Error::InvalidQuery),
        );
        assert!(failed.is_err());
        *kr.fail_set.lock().unwrap() = false;
        assert_eq!(
            store
                .read_secret(SecretKind::Channel, "c1", false)
                .unwrap()
                .as_deref(),
            Some("first")
        );
    }

    fn upsert_bridge(store: &EventStore, value: Option<&str>) -> Result<(), StorageError> {
        store.write_with_secret(
            SecretKind::Channel,
            value,
            || Ok("c1".into()),
            |conn, id, column| {
                conn.execute(
                    "INSERT INTO channel_bridges (id, slug, kind, display_name,
                        min_attention, signing_secret, created_at, updated_at)
                     VALUES (?1, ?1, 'slack', 'Ops', 'x', ?2, 'n', 'n')
                     ON CONFLICT(id) DO UPDATE SET
                        signing_secret = COALESCE(excluded.signing_secret,
                                                  channel_bridges.signing_secret)",
                    params![id, column],
                )
                .map(|_| ())
            },
        )
    }

    fn read_bridge(store: &EventStore) -> Option<String> {
        store.read_secret(SecretKind::Channel, "c1", false).unwrap()
    }

    fn open_pair() -> (tempfile::TempDir, MemKeyring, EventStore, EventStore) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.db");
        let kr = MemKeyring::default();
        let a = EventStore::open_with_secret_backend(&path, Some(Box::new(kr.clone()))).unwrap();
        let b = EventStore::open_with_secret_backend(&path, Some(Box::new(kr.clone()))).unwrap();
        (dir, kr, a, b)
    }

    #[test]
    fn replacing_a_secret_uses_a_new_account_and_removes_the_old_one() {
        let (_dir, kr, a, _b) = open_pair();
        upsert_bridge(&a, Some("first")).unwrap();
        let first = raw_column(&a, "c1");
        upsert_bridge(&a, Some("second")).unwrap();
        let second = raw_column(&a, "c1");
        assert!(first.starts_with(MARKER_PREFIX) && second.starts_with(MARKER_PREFIX));
        assert_ne!(first, second);
        assert_eq!(kr.values(), vec!["second".to_owned()]);
        assert_eq!(read_bridge(&a).as_deref(), Some("second"));
        // Not giving a secret keeps the stored one.
        upsert_bridge(&a, None).unwrap();
        assert_eq!(read_bridge(&a).as_deref(), Some("second"));
        assert_eq!(kr.len(), 1);
    }

    #[test]
    fn a_failed_write_removes_only_the_new_entry() {
        let (_dir, kr, a, _b) = open_pair();
        upsert_bridge(&a, Some("first")).unwrap();
        let failed = a.write_with_secret(
            SecretKind::Channel,
            Some("second"),
            || Ok("c1".into()),
            |_, _, _| Err(rusqlite::Error::InvalidQuery),
        );
        assert!(failed.is_err());
        assert_eq!(kr.values(), vec!["first".to_owned()]);
        assert_eq!(read_bridge(&a).as_deref(), Some("first"));
    }

    #[test]
    fn deleting_a_row_removes_its_entry() {
        let (_dir, kr, mut a, _b) = open_pair();
        upsert_bridge(&a, Some("first")).unwrap();
        assert_eq!(kr.len(), 1);
        assert!(a.delete_channel_bridge("c1").unwrap());
        assert_eq!(kr.len(), 0);
        assert!(!a.delete_channel_bridge("c1").unwrap());
    }

    #[test]
    fn the_keyring_is_never_called_while_the_write_lock_is_held() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.db");
        let kr = MemKeyring::default();
        let mut a =
            EventStore::open_with_secret_backend(&path, Some(Box::new(kr.clone()))).unwrap();
        *kr.probe_db.lock().unwrap() = Some(path.clone());
        // Registration, replacement, a failed write, a read, a delete.
        upsert_bridge(&a, Some("one")).unwrap();
        upsert_bridge(&a, Some("two")).unwrap();
        let _ = a.write_with_secret(
            SecretKind::Channel,
            Some("three"),
            || Ok("c1".into()),
            |_, _, _| Err(rusqlite::Error::InvalidQuery),
        );
        assert_eq!(read_bridge(&a).as_deref(), Some("two"));
        // The one-time migration of a plaintext row.
        insert_bridge(&a, "c2", "plain");
        assert_eq!(a.migrate_secrets_to_keyring().unwrap(), 1);
        assert!(a.delete_channel_bridge("c1").unwrap());
        assert!(a.delete_channel_bridge("c2").unwrap());
        assert!(*kr.calls.lock().unwrap() >= 10, "the probe must have run");
        assert_eq!(*kr.lock_violations.lock().unwrap(), 0);
        assert_eq!(kr.len(), 0);
    }

    /// The probe itself must be able to see a held lock, or the test above proves nothing.
    #[test]
    fn the_lock_probe_detects_a_held_write_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.db");
        let kr = MemKeyring::default();
        let a = EventStore::open_with_secret_backend(&path, Some(Box::new(kr.clone()))).unwrap();
        *kr.probe_db.lock().unwrap() = Some(path);
        let tx =
            rusqlite::Transaction::new_unchecked(&a.conn, rusqlite::TransactionBehavior::Immediate)
                .unwrap();
        kr.probe();
        drop(tx);
        assert_eq!(*kr.lock_violations.lock().unwrap(), 1);
    }

    /// A slow keyring write must not hold other writers up, and when the slow writer commits
    /// last its secret wins and the other writer's entry is cleaned up.
    #[test]
    fn a_slow_keyring_write_neither_blocks_nor_loses_to_a_faster_writer() {
        let (_dir, kr, a, b) = open_pair();
        upsert_bridge(&a, Some("seed")).unwrap();
        kr.block_next_set_of("slow");
        let slow = std::thread::spawn(move || upsert_bridge(&a, Some("slow")).map(|()| a));
        kr.wait_until_blocked();
        // Writer B finishes entirely while A is stuck in the keyring.
        upsert_bridge(&b, Some("fast")).unwrap();
        assert_eq!(read_bridge(&b).as_deref(), Some("fast"));
        kr.release();
        let a = slow.join().unwrap().unwrap();
        assert_eq!(read_bridge(&a).as_deref(), Some("slow"));
        assert_eq!(
            kr.values(),
            vec!["slow".to_owned()],
            "no entry may be left over"
        );
    }

    /// Both writers put their secret in the keyring before either commits; whichever commits
    /// second wins, and the loser's entry is gone. Neither can destroy what the row points at.
    #[test]
    fn two_writers_that_both_staged_leave_one_entry_for_the_last_commit() {
        let (_dir, kr, a, b) = open_pair();
        upsert_bridge(&a, Some("seed")).unwrap();
        let sa = a.secrets.stage(SecretKind::Channel, "from-a");
        let sb = b.secrets.stage(SecretKind::Channel, "from-b");
        assert_eq!(kr.len(), 3);
        let commit = |store: &EventStore, staged: &StagedSecret| {
            let replaced = store
                .write_row(
                    SecretKind::Channel,
                    Some(staged),
                    || Ok("c1".into()),
                    |conn, id, column| {
                        conn.execute(
                            "UPDATE channel_bridges SET signing_secret = ?1 WHERE id = ?2",
                            params![column, id],
                        )
                        .map(|_| ())
                    },
                )
                .unwrap();
            if let Some(old) = replaced {
                store.secrets.release(SecretKind::Channel, &old);
            }
        };
        commit(&a, &sa);
        assert_eq!(read_bridge(&b).as_deref(), Some("from-a"));
        commit(&b, &sb);
        assert_eq!(read_bridge(&a).as_deref(), Some("from-b"));
        assert_eq!(kr.values(), vec!["from-b".to_owned()]);
    }

    #[test]
    fn an_old_or_unknown_marker_fails_clearly_and_is_not_migrated() {
        let (_dir, kr, mut a, _b) = open_pair();
        insert_bridge(&a, "c1", "epicradle-secret-ref:keyring:v1");
        let err = read_bridge_result(&a).unwrap_err().to_string();
        assert!(
            err.contains("cannot read") && err.contains("register it again"),
            "{err}"
        );
        assert_eq!(a.migrate_secrets_to_keyring().unwrap(), 0);
        assert_eq!(raw_column(&a, "c1"), "epicradle-secret-ref:keyring:v1");
        assert_eq!(kr.len(), 0);
        a.conn
            .execute(
                "UPDATE channel_bridges SET signing_secret = 'epicradle-secret-ref:vault:v9'",
                [],
            )
            .unwrap();
        assert!(read_bridge_result(&a).is_err());
    }

    fn read_bridge_result(store: &EventStore) -> Result<Option<String>, StorageError> {
        store.read_secret(SecretKind::Channel, "c1", false)
    }
}
