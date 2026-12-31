//! The registry of MCP clients: who may connect, with which capabilities.
//!
//! The file lives in the user's data directory (`~/.epicradle/mcp-clients.json`), never in a workspace:
//! a repository controls its own `.epicradle/`, and a client list it ships would hand its author a
//! control channel. The file is `0600`, replaced atomically, and re-read whenever it changes, so a
//! revocation takes effect on the next call.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use epicradle_types::sync::lock;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq as _;

use crate::caps::{Capabilities, Preset};
use crate::error::ServerError;

/// The client a stdio server runs as when none is named and the registry has no such record.
pub const BUILTIN_STDIO_ID: &str = "stdio";
/// Most characters of a client id.
const MAX_ID_CHARS: usize = 64;
/// Token prefix, so a leaked token is recognisable.
const TOKEN_PREFIX: &str = "cmcp_";

const fn yes() -> bool {
    true
}

const fn default_turns() -> u32 {
    4
}

/// One configured client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientRecord {
    /// Short stable name (`claude-desktop`). Lowercase letters, digits, `-`, `_`, `.`.
    pub id: String,
    /// What the user calls it.
    #[serde(default)]
    pub label: String,
    /// How much of the normal flow it gets.
    #[serde(default)]
    pub preset: Preset,
    /// May make human decisions (approvals, grants, trust). Off unless the user turns it on.
    #[serde(default)]
    pub approve: bool,
    /// Mark every chat this client prompts as holding untrusted input, so mutating tools ask. On by default.
    #[serde(default = "yes")]
    pub taint_sessions: bool,
    /// Most turns this client may have running at once.
    #[serde(default = "default_turns")]
    pub max_active_turns: u32,
    /// `b3:<hex>` of the bearer token for HTTP. The token itself is never stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_hash: Option<String>,
    /// RFC 3339 creation time.
    #[serde(default)]
    pub created_at: String,
    /// A revoked client is refused on its next call.
    #[serde(default)]
    pub revoked: bool,
}

impl ClientRecord {
    /// The capabilities this record grants.
    #[must_use]
    pub const fn capabilities(&self) -> Capabilities {
        Capabilities::from_preset(self.preset, self.approve)
    }

    /// The view shown to users and in resources: everything except the token hash.
    #[must_use]
    pub fn view(&self) -> ClientView {
        ClientView {
            id: self.id.clone(),
            label: self.label.clone(),
            preset: self.preset,
            capabilities: self.capabilities(),
            taint_sessions: self.taint_sessions,
            max_active_turns: self.max_active_turns,
            has_token: self.token_hash.is_some(),
            created_at: self.created_at.clone(),
            revoked: self.revoked,
        }
    }

    /// The built-in record used when a stdio server names no registered client: read-only.
    #[must_use]
    pub fn builtin_stdio() -> Self {
        Self {
            id: BUILTIN_STDIO_ID.to_owned(),
            label: "stdio (built-in, read-only)".to_owned(),
            preset: Preset::Read,
            approve: false,
            taint_sessions: true,
            max_active_turns: default_turns(),
            token_hash: None,
            created_at: String::new(),
            revoked: false,
        }
    }
}

/// A client as shown to users: no token hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientView {
    /// Client id.
    pub id: String,
    /// Display label.
    pub label: String,
    /// Preset.
    pub preset: Preset,
    /// What the preset and flags add up to.
    pub capabilities: Capabilities,
    /// Whether this client's prompts taint the chat.
    pub taint_sessions: bool,
    /// Concurrent turn cap.
    pub max_active_turns: u32,
    /// Whether an HTTP token is set.
    pub has_token: bool,
    /// Creation time.
    pub created_at: String,
    /// Whether the client was revoked.
    pub revoked: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ClientFile {
    #[serde(default = "file_version")]
    version: u32,
    #[serde(default)]
    clients: Vec<ClientRecord>,
}

const fn file_version() -> u32 {
    1
}

#[derive(Debug, Default)]
struct Inner {
    file: ClientFile,
    stamp: Option<Stamp>,
    /// Set when the file exists but could not be read. Every lookup then fails closed.
    load_error: Option<String>,
}

/// The client registry. Cheap to share; every lookup checks whether the file changed.
#[derive(Debug)]
pub struct ClientRegistry {
    path: PathBuf,
    inner: Mutex<Inner>,
}

/// Whether `id` is a valid client id.
#[must_use]
pub fn valid_client_id(id: &str) -> bool {
    let mut chars = id.chars();
    let first_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    first_ok
        && id.len() <= MAX_ID_CHARS
        && chars
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.'))
}

/// `b3:<hex>` of a bearer token.
#[must_use]
pub fn hash_token(token: &str) -> String {
    format!("b3:{}", blake3::hash(token.as_bytes()).to_hex())
}

/// A fresh random bearer token: `cmcp_` and 256 bits of hex.
#[must_use]
pub fn generate_token() -> String {
    use std::fmt::Write as _;
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("OS randomness unavailable");
    let mut out = String::from(TOKEN_PREFIX);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// What identifies one version of the registry file: when it changed, how long it is, and which
/// file it is. Every write here is a rename of a new file, so the inode changes even when a
/// coarse clock leaves the time and the length as they were (a same-length edit made within one
/// timestamp tick, such as a client id changed in place, would otherwise go unseen).
type Stamp = (SystemTime, u64, u64);

fn stamp_of(path: &Path) -> Option<Stamp> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len(), meta.ino()))
}

impl ClientRegistry {
    /// Opens the registry at `path`. A missing file is an empty registry.
    #[must_use]
    pub fn open(path: impl Into<PathBuf>) -> Self {
        let registry = Self {
            path: path.into(),
            inner: Mutex::new(Inner::default()),
        };
        registry.refresh(&mut lock(&registry.inner), true);
        registry
    }

    /// The default registry path under `data_dir`.
    #[must_use]
    pub fn default_path(data_dir: &Path) -> PathBuf {
        data_dir.join("mcp-clients.json")
    }

    /// The file this registry reads and writes.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn refresh(&self, inner: &mut Inner, force: bool) {
        let stamp = stamp_of(&self.path);
        if !force && stamp == inner.stamp {
            return;
        }
        inner.stamp = stamp;
        if stamp.is_none() {
            inner.file = ClientFile::default();
            inner.load_error = None;
            return;
        }
        match fs::read_to_string(&self.path)
            .map_err(|e| e.to_string())
            .and_then(|raw| serde_json::from_str::<ClientFile>(&raw).map_err(|e| e.to_string()))
        {
            Ok(file) => {
                inner.file = file;
                inner.load_error = None;
            }
            Err(err) => {
                tracing::warn!(
                    "MCP client registry {} unreadable: {err}",
                    self.path.display()
                );
                inner.file = ClientFile::default();
                inner.load_error = Some(err);
            }
        }
    }

    /// Why the registry file could not be read, if it could not. Every client is refused meanwhile.
    #[must_use]
    pub fn load_error(&self) -> Option<String> {
        let mut inner = lock(&self.inner);
        self.refresh(&mut inner, false);
        inner.load_error.clone()
    }

    /// The record for `id`, revoked or not.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<ClientRecord> {
        let mut inner = lock(&self.inner);
        self.refresh(&mut inner, false);
        inner.file.clients.iter().find(|c| c.id == id).cloned()
    }

    /// All records as user-facing views.
    #[must_use]
    pub fn list(&self) -> Vec<ClientView> {
        let mut inner = lock(&self.inner);
        self.refresh(&mut inner, false);
        inner.file.clients.iter().map(ClientRecord::view).collect()
    }

    /// The client a bearer `token` belongs to. A revoked client or an unknown token gives `None`.
    /// Every record is compared, in constant time, so timing does not say which one was close.
    #[must_use]
    pub fn authenticate_token(&self, token: &str) -> Option<ClientRecord> {
        let wanted = hash_token(token);
        let mut inner = lock(&self.inner);
        self.refresh(&mut inner, false);
        let mut found: Option<&ClientRecord> = None;
        for record in &inner.file.clients {
            let Some(stored) = record.token_hash.as_deref() else {
                continue;
            };
            let same = bool::from(stored.as_bytes().ct_eq(wanted.as_bytes()));
            if same && !record.revoked {
                found = Some(record);
            }
        }
        found.cloned()
    }

    fn update<T>(
        &self,
        change: impl FnOnce(&mut ClientFile) -> Result<T, ServerError>,
    ) -> Result<T, ServerError> {
        let mut inner = lock(&self.inner);
        // The in-process mutex does not cover `epicradle mcp clients add` run in another process
        // while a server is up: without a file lock the later write drops the earlier one.
        // The lock is held from the re-read to the rename and released when `_file_lock` drops.
        let _file_lock = self.lock_file()?;
        self.refresh(&mut inner, true);
        if let Some(err) = &inner.load_error {
            return Err(ServerError::Registry(format!(
                "{} is unreadable ({err}); fix or remove it first",
                self.path.display()
            )));
        }
        let out = change(&mut inner.file)?;
        write_atomic(&self.path, &inner.file)?;
        inner.stamp = stamp_of(&self.path);
        Ok(out)
    }

    /// Takes the exclusive advisory lock next to the registry file, waiting for other writers.
    fn lock_file(&self) -> Result<fs::File, ServerError> {
        let io = |e: std::io::Error| ServerError::Registry(format!("{}: {e}", self.path.display()));
        if let Some(parent) = self.path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent).map_err(io)?;
        }
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.path.with_extension("json.lock"))
            .map_err(io)?;
        file.lock().map_err(io)?;
        Ok(file)
    }

    /// Adds a client and returns it with a fresh bearer token (shown once, only its hash is kept).
    pub fn add(
        &self,
        id: &str,
        label: &str,
        preset: Preset,
        approve: bool,
    ) -> Result<(ClientRecord, String), ServerError> {
        if !valid_client_id(id) {
            return Err(ServerError::Registry(format!(
                "`{id}` is not a valid client id (lowercase letters, digits, `-`, `_`, `.`; at most {MAX_ID_CHARS})"
            )));
        }
        let token = generate_token();
        let record = ClientRecord {
            id: id.to_owned(),
            label: if label.trim().is_empty() {
                id.to_owned()
            } else {
                label.trim().to_owned()
            },
            preset,
            approve,
            taint_sessions: true,
            max_active_turns: default_turns(),
            token_hash: Some(hash_token(&token)),
            created_at: jiff::Timestamp::now().to_string(),
            revoked: false,
        };
        let stored = record.clone();
        self.update(move |file| {
            if file.clients.iter().any(|c| c.id == stored.id) {
                return Err(ServerError::Registry(format!(
                    "client `{}` already exists; revoke it or pick another id",
                    stored.id
                )));
            }
            file.clients.push(stored);
            Ok(())
        })?;
        Ok((record, token))
    }

    /// Revokes a client. Its token and its stdio identity stop working at once.
    pub fn revoke(&self, id: &str) -> Result<(), ServerError> {
        self.update(|file| {
            let record = file
                .clients
                .iter_mut()
                .find(|c| c.id == id)
                .ok_or_else(|| ServerError::Registry(format!("no client `{id}`")))?;
            record.revoked = true;
            Ok(())
        })
    }

    /// Issues a new token for `id` and invalidates the old one.
    pub fn rotate_token(&self, id: &str) -> Result<String, ServerError> {
        let token = generate_token();
        let hash = hash_token(&token);
        self.update(|file| {
            let record = file
                .clients
                .iter_mut()
                .find(|c| c.id == id)
                .ok_or_else(|| ServerError::Registry(format!("no client `{id}`")))?;
            if record.revoked {
                return Err(ServerError::Registry(format!("client `{id}` is revoked")));
            }
            record.token_hash = Some(hash);
            Ok(())
        })?;
        Ok(token)
    }

    /// Changes a client's preset and/or `approve` flag.
    pub fn set_capabilities(
        &self,
        id: &str,
        preset: Option<Preset>,
        approve: Option<bool>,
    ) -> Result<ClientRecord, ServerError> {
        self.update(|file| {
            let record = file
                .clients
                .iter_mut()
                .find(|c| c.id == id)
                .ok_or_else(|| ServerError::Registry(format!("no client `{id}`")))?;
            if let Some(preset) = preset {
                record.preset = preset;
            }
            if let Some(approve) = approve {
                record.approve = approve;
            }
            Ok(record.clone())
        })
    }

    /// Turns tainting of this client's chats on or off.
    pub fn set_taint_sessions(&self, id: &str, taint: bool) -> Result<(), ServerError> {
        self.update(|file| {
            let record = file
                .clients
                .iter_mut()
                .find(|c| c.id == id)
                .ok_or_else(|| ServerError::Registry(format!("no client `{id}`")))?;
            record.taint_sessions = taint;
            Ok(())
        })
    }
}

fn write_atomic(path: &Path, file: &ClientFile) -> Result<(), ServerError> {
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
    let io = |e: std::io::Error| ServerError::Registry(format!("{}: {e}", path.display()));
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(io)?;
    }
    let body = serde_json::to_vec_pretty(file).map_err(|e| ServerError::Registry(e.to_string()))?;
    let tmp = path.with_extension("json.tmp");
    {
        let mut out = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(io)?;
        out.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(io)?;
        out.write_all(&body).map_err(io)?;
        out.sync_all().map_err(io)?;
    }
    fs::rename(&tmp, path).map_err(io)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry() -> (tempfile::TempDir, ClientRegistry) {
        let dir = tempfile::tempdir().unwrap();
        let reg = ClientRegistry::open(ClientRegistry::default_path(dir.path()));
        (dir, reg)
    }

    #[test]
    fn add_stores_only_a_hash_and_authenticates_the_token_once_shown() {
        let (dir, reg) = registry();
        let (record, token) = reg
            .add("agent-1", "Agent one", Preset::Drive, false)
            .unwrap();
        assert!(token.starts_with("cmcp_") && token.len() == 5 + 64);
        let raw = fs::read_to_string(reg.path()).unwrap();
        assert!(
            !raw.contains(&token),
            "the token itself must never be stored"
        );
        assert!(raw.contains(record.token_hash.as_deref().unwrap()));
        assert_eq!(reg.authenticate_token(&token).unwrap().id, "agent-1");
        assert!(reg.authenticate_token("cmcp_wrong").is_none());
        drop(dir);
    }

    #[test]
    fn registry_file_is_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let (_dir, reg) = registry();
        reg.add("a", "", Preset::Read, false).unwrap();
        let mode = fs::metadata(reg.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn revoking_takes_effect_through_a_second_handle_on_the_same_file() {
        let (_dir, reg) = registry();
        let (_, token) = reg.add("a", "", Preset::Admin, true).unwrap();
        let other = ClientRegistry::open(reg.path());
        assert!(other.authenticate_token(&token).is_some());
        reg.revoke("a").unwrap();
        assert!(
            other.authenticate_token(&token).is_none(),
            "a revoked client must be refused on its next call"
        );
        assert!(other.get("a").unwrap().revoked);
    }

    #[test]
    fn a_same_length_rewrite_with_the_same_timestamp_is_still_noticed() {
        let (_dir, reg) = registry();
        let (_, token) = reg.add("aa", "", Preset::Admin, true).unwrap();
        let other = ClientRegistry::open(reg.path());
        assert!(other.authenticate_token(&token).is_some());

        // Revoke by hand: `false` -> `true ` keeps the length, and the old mtime is put back.
        let before = fs::metadata(reg.path()).unwrap();
        let text = fs::read_to_string(reg.path()).unwrap();
        assert!(text.contains("\"revoked\": false"));
        let edited = text.replace("\"revoked\": false", "\"revoked\": true ");
        assert_eq!(edited.len(), text.len());
        let tmp = reg.path().with_extension("edit");
        fs::write(&tmp, edited).unwrap();
        fs::File::options()
            .write(true)
            .open(&tmp)
            .unwrap()
            .set_modified(before.modified().unwrap())
            .unwrap();
        fs::rename(&tmp, reg.path()).unwrap();

        assert!(
            other.authenticate_token(&token).is_none(),
            "length and mtime match, but it is a different file"
        );
    }

    #[test]
    fn writers_through_separate_handles_do_not_drop_each_others_clients() {
        let (_dir, reg) = registry();
        let path = reg.path().to_owned();
        let threads: Vec<_> = (0..8)
            .map(|n| {
                let path = path.clone();
                std::thread::spawn(move || {
                    // A separate handle per writer, like a second `epicradle mcp clients add`.
                    let handle = ClientRegistry::open(path);
                    for k in 0..5 {
                        handle
                            .add(&format!("c{n}-{k}"), "", Preset::Read, false)
                            .unwrap();
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(ClientRegistry::open(&path).list().len(), 40);
    }

    #[test]
    fn duplicate_and_invalid_ids_are_refused() {
        let (_dir, reg) = registry();
        reg.add("a", "", Preset::Read, false).unwrap();
        assert!(reg.add("a", "", Preset::Read, false).is_err());
        for bad in ["", "Has Space", "UPPER", "-lead", "a/b"] {
            assert!(reg.add(bad, "", Preset::Read, false).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_corrupt_file_fails_closed() {
        let (_dir, reg) = registry();
        let (_, token) = reg.add("a", "", Preset::Admin, true).unwrap();
        fs::write(reg.path(), "{ not json").unwrap();
        assert!(reg.authenticate_token(&token).is_none());
        assert!(reg.get("a").is_none());
        assert!(reg.load_error().is_some());
        assert!(reg.add("b", "", Preset::Read, false).is_err());
    }

    #[test]
    fn approve_is_off_by_default_and_changes_only_when_asked() {
        let (_dir, reg) = registry();
        let (rec, _) = reg.add("a", "", Preset::Admin, false).unwrap();
        assert!(!rec.capabilities().approve);
        let rec = reg.set_capabilities("a", None, Some(true)).unwrap();
        assert!(rec.capabilities().approve);
        assert_eq!(rec.preset, Preset::Admin);
    }

    #[test]
    fn rotating_a_token_invalidates_the_old_one() {
        let (_dir, reg) = registry();
        let (_, old) = reg.add("a", "", Preset::Read, false).unwrap();
        let new = reg.rotate_token("a").unwrap();
        assert!(reg.authenticate_token(&old).is_none());
        assert!(reg.authenticate_token(&new).is_some());
    }
}
