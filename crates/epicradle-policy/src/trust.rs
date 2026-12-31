//! Persistent workspace trust store enforcing repository trust boundaries.
//!
//! Trust is keyed by the canonical workspace path **and** a digest of every file that grants the
//! agent abilities (policy, hooks, MCP servers, config and harness scripts). If any of those files
//! change after the operator approved the workspace (for example after a `git pull`), the
//! workspace is untrusted again until the operator re-approves it.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::engine::PolicyError;

const PROJECT_CONFIG: &str = ".epicradle/config.json";

/// Files (relative to the workspace root) whose content grants the agent abilities.
const TRUST_FILES: &[&str] = &[
    ".epicradle/policy.cedar",
    ".epicradle/hooks.json",
    ".epicradle/mcp.json",
    PROJECT_CONFIG,
    ".mcp.json",
    // Imported as hooks when the workspace has no `.epicradle/hooks.json`.
    ".codex/hooks.json",
];

/// Directory of harness scripts the agent can run; every file in it is trust-relevant.
const TRUST_SCRIPT_DIR: &str = ".epicradle/scripts";

/// Maximum number of entries per discovery tree.
const MAX_DIRECTORY_ENTRIES: usize = 512;

/// Refuse incomplete snapshots rather than approving a prefix or a size alone.
const MAX_HASHED_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct TrustRecord {
    /// Relative path to lowercase-hex BLAKE3 digest of each trust-relevant file at approval time.
    #[serde(default)]
    files: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    auto_presets: Vec<String>,
}

/// Sandbox inputs from one verified approval. Empty for all untrusted states.
#[derive(Debug, Default)]
pub struct ApprovedSandbox {
    pub config_digest: Option<String>,
    pub auto_presets: Vec<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct TrustFile {
    /// Workspaces trusted by path only (older format). They need re-confirmation.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    trusted_workspaces: BTreeSet<PathBuf>,
    /// Workspaces trusted together with the digest of their trust-relevant files.
    #[serde(default)]
    trusted: BTreeMap<PathBuf, TrustRecord>,
}

/// Why a workspace is or is not trusted right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustStatus {
    /// Approved by the operator and no trust-relevant file has changed since.
    Trusted,
    /// Never approved.
    Untrusted,
    /// Approved earlier, but these files changed (or appeared or vanished) since.
    Changed(Vec<String>),
    /// Approved under the older path-only format; the operator must confirm again.
    NeedsReconfirmation,
    /// The approved state cannot be verified.
    Unavailable(String),
}

impl TrustStatus {
    /// Returns `true` only for [`TrustStatus::Trusted`].
    #[must_use]
    pub const fn is_trusted(&self) -> bool {
        matches!(self, Self::Trusted)
    }

    /// Operator-facing explanation for the states that need a new approval.
    #[must_use]
    pub fn note(&self) -> Option<String> {
        match self {
            Self::Trusted | Self::Untrusted => None,
            Self::Changed(files) => Some(format!(
                "Workspace trust was reset because these files changed since you approved it: {}. Review them, then trust the workspace again.",
                files.join(", ")
            )),
            Self::Unavailable(reason) => {
                Some(format!("Workspace trust could not be verified. {reason}"))
            }
            Self::NeedsReconfirmation => Some(
                "Workspace trust was recorded by an older version and must be confirmed again."
                    .to_owned(),
            ),
        }
    }
}

/// Manages explicitly trusted canonical workspace roots on disk (or in memory for tests).
#[derive(Debug, Clone)]
pub struct TrustStore {
    path: Option<PathBuf>,
    trusted: BTreeMap<PathBuf, TrustRecord>,
    legacy: BTreeSet<PathBuf>,
}

impl TrustStore {
    /// Opens or creates a [`TrustStore`] backed by `<data_dir>/trust.json`.
    pub fn open(data_dir: &Path) -> Result<Self, PolicyError> {
        fs::create_dir_all(data_dir)?;
        let path = data_dir.join("trust.json");
        let parsed = Self::read_file(&path)?;
        Ok(Self {
            path: Some(path),
            trusted: parsed.trusted,
            legacy: parsed.trusted_workspaces,
        })
    }

    fn read_file(path: &Path) -> Result<TrustFile, PolicyError> {
        match fs::read(path) {
            Ok(raw) => Ok(serde_json::from_slice(&raw)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(TrustFile::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Creates an ephemeral in-memory trust store for tests.
    pub const fn in_memory() -> Self {
        Self {
            path: None,
            trusted: BTreeMap::new(),
            legacy: BTreeSet::new(),
        }
    }

    /// Canonicalizes `workspace` best-effort so symlinks and relative paths normalize consistently.
    fn canonical(workspace: &Path) -> PathBuf {
        fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf())
    }

    /// Returns `true` if `workspace` has been explicitly trusted by the operator and none of its
    /// trust-relevant files changed since.
    pub fn is_trusted(&self, workspace: &Path) -> bool {
        self.status(workspace).is_trusted()
    }

    /// Reports the trust state of `workspace`, naming the changed files when trust was reset.
    pub fn status(&self, workspace: &Path) -> TrustStatus {
        self.status_with_config(workspace).0
    }

    /// Return the approved config digest from the same snapshot as the trust decision.
    /// A reader must verify the bytes it parses, even when the metadata looks unchanged.
    #[must_use]
    pub fn status_with_config(&self, workspace: &Path) -> (TrustStatus, Option<String>) {
        let (status, approved) = self.status_with_sandbox(workspace);
        (status, approved.config_digest)
    }

    /// Return the preset snapshot and config digest from the same trust decision.
    pub fn status_with_sandbox(&self, workspace: &Path) -> (TrustStatus, ApprovedSandbox) {
        let mut approved = ApprovedSandbox::default();
        let status = self.check_status(workspace, &mut approved);
        (status, approved)
    }

    fn check_status(&self, workspace: &Path, approved: &mut ApprovedSandbox) -> TrustStatus {
        let key = Self::canonical(workspace);
        if let Some(record) = self.trusted.get(&key) {
            // Only a config-only change can be used live. Policy, hooks and server
            // definitions are loaded at startup and cannot be adopted from another process.
            let disk;
            let record = if let Some(path) = &self.path {
                disk = match Self::read_file(path) {
                    Ok(disk) => disk,
                    Err(err) => return TrustStatus::Unavailable(err.to_string()),
                };
                let Some(latest) = disk.trusted.get(&key) else {
                    return TrustStatus::Untrusted;
                };
                let without_config = |entry: &TrustRecord| {
                    let mut files = entry.files.clone();
                    files.remove(PROJECT_CONFIG);
                    files
                };
                if latest.files != record.files && without_config(latest) != without_config(record)
                {
                    return TrustStatus::Unavailable(
                        "Approval changed in another process. Reopen the workspace.".into(),
                    );
                }
                latest
            } else {
                record
            };
            let current = match trust_digests(&key) {
                Ok(files) => files,
                Err(err) => return TrustStatus::Unavailable(err.to_string()),
            };
            let changed = diff_digests(&record.files, &current);
            return if changed.is_empty() {
                approved.config_digest = record.files.get(PROJECT_CONFIG).cloned();
                approved.auto_presets.clone_from(&record.auto_presets);
                TrustStatus::Trusted
            } else {
                TrustStatus::Changed(changed)
            };
        }
        if self.legacy.contains(&key) {
            return TrustStatus::NeedsReconfirmation;
        }
        TrustStatus::Untrusted
    }

    /// Marks `workspace` as trusted (`true`) or untrusted (`false`) and persists if disk-backed.
    ///
    /// Trusting records the digest of the workspace's current trust-relevant files.
    pub fn set_trusted(&mut self, workspace: &Path, trusted: bool) -> Result<(), PolicyError> {
        self.set_trusted_with_presets(workspace, trusted, Vec::new())
    }

    /// Save the names selected at approval atomically with the trusted file digests.
    pub fn set_trusted_with_presets(
        &mut self,
        workspace: &Path,
        trusted: bool,
        auto_presets: Vec<String>,
    ) -> Result<(), PolicyError> {
        let key = Self::canonical(workspace);
        let record = if trusted {
            Some(TrustRecord {
                files: trust_digests(&key)?,
                auto_presets,
            })
        } else {
            None
        };
        self.persist_record(key, record, None)
    }

    /// Preserve existing trust for the precise config edit made by the operator. An unrelated
    /// file change, a concurrent trust change or different config bytes require a fresh review.
    pub fn record_config_edit(
        &mut self,
        workspace: &Path,
        before: Option<&[u8]>,
        after: &[u8],
    ) -> Result<(), PolicyError> {
        let key = Self::canonical(workspace);
        let changed = || {
            invalid(
                &key,
                "changed while saving config. Review the workspace trust again.",
            )
        };
        let previous = self.trusted.get(&key).ok_or_else(changed)?.clone();
        let digest = |bytes: &[u8]| blake3::hash(bytes).to_hex().to_string();
        if previous.files.get(PROJECT_CONFIG) != before.map(digest).as_ref() {
            return Err(changed().into());
        }
        let mut next = previous.clone();
        next.files.insert(PROJECT_CONFIG.to_owned(), digest(after));
        if trust_digests(&key)? != next.files {
            return Err(changed().into());
        }
        self.persist_record(key, Some(next), Some(&previous))
    }

    fn persist_record(
        &mut self,
        key: PathBuf,
        record: Option<TrustRecord>,
        expected: Option<&TrustRecord>,
    ) -> Result<(), PolicyError> {
        if let Some(path) = &self.path {
            // The data file is replaced atomically. Lock a stable sibling across the
            // entire read-modify-write so stale writers cannot resurrect revocations.
            let guard = fs::File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .open(path.with_extension("lock"))?;
            guard.lock()?;
            let mut doc = Self::read_file(path)?;
            if let Some(previous) = expected
                && doc.trusted.get(&key) != Some(previous)
            {
                return Err(invalid(
                    &key,
                    "approval changed while saving config. Review workspace trust again.",
                )
                .into());
            }
            doc.trusted_workspaces.remove(&key);
            if let Some(record) = &record {
                doc.trusted.insert(key.clone(), record.clone());
            } else {
                doc.trusted.remove(&key);
            }
            let mut temp =
                tempfile::NamedTempFile::new_in(path.parent().unwrap_or_else(|| Path::new(".")))?;
            serde_json::to_writer_pretty(&mut temp, &doc)?;
            temp.as_file().sync_all()?;
            temp.persist(path).map_err(|err| err.error)?;
        }
        // Publish only after the write succeeds.
        self.legacy.remove(&key);
        if let Some(record) = record {
            self.trusted.insert(key, record);
        } else {
            self.trusted.remove(&key);
        }
        Ok(())
    }
}

fn invalid(path: &Path, reason: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{} {reason}", path.display()),
    )
}

fn directory(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => Err(invalid(path, "must be a directory, without symlinks")),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

/// Hash only complete, bounded snapshots. Any error prevents granting trust.
fn trust_digests(root: &Path) -> io::Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    let mut remaining = 32 * 1024 * 1024;
    if !directory(root)? {
        return Err(invalid(root, "workspace is missing"));
    }
    directory(&root.join(".epicradle"))?;
    directory(&root.join(".codex"))?;
    for rel in TRUST_FILES {
        hash_into(root, &root.join(rel), &mut out, &mut remaining)?;
    }
    let scripts = root.join(TRUST_SCRIPT_DIR);
    if directory(&scripts)? {
        let mut stack = vec![scripts];
        let mut seen = 0;
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                seen += 1;
                if seen > MAX_DIRECTORY_ENTRIES {
                    return Err(invalid(&root.join(TRUST_SCRIPT_DIR), "exceeds 512 entries"));
                }
                if entry.file_type()?.is_dir() {
                    stack.push(entry.path());
                } else {
                    hash_into(root, &entry.path(), &mut out, &mut remaining)?;
                }
            }
        }
    }
    let plugins = root.join(".epicradle/plugins");
    if directory(&plugins)? {
        for (index, entry) in fs::read_dir(&plugins)?.enumerate() {
            if index >= MAX_DIRECTORY_ENTRIES {
                return Err(invalid(&plugins, "exceeds 512 entries"));
            }
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                hash_into(
                    root,
                    &entry.path().join("plugin.toml"),
                    &mut out,
                    &mut remaining,
                )?;
            }
        }
    }
    Ok(out)
}

fn hash_into(
    root: &Path,
    path: &Path,
    out: &mut BTreeMap<String, String>,
    remaining: &mut u64,
) -> io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if !meta.is_file() || meta.len() > MAX_HASHED_BYTES {
        return Err(invalid(
            path,
            "must be a regular file of at most 8 MiB, without symlinks",
        ));
    }
    *remaining = remaining
        .checked_sub(meta.len())
        .ok_or_else(|| invalid(root, "trust files exceed 32 MiB in total"))?;
    let rel = path
        .strip_prefix(root)
        .ok()
        .and_then(Path::to_str)
        .ok_or_else(|| invalid(path, "needs a UTF-8 workspace path"))?;
    let mut hasher = blake3::Hasher::new();
    let size = io::copy(
        &mut fs::File::open(path)?.take(MAX_HASHED_BYTES + 1),
        &mut hasher,
    )?;
    if size != meta.len() {
        return Err(invalid(path, "changed during trust verification"));
    }
    out.insert(rel.to_owned(), hasher.finalize().to_hex().to_string());
    Ok(())
}

fn diff_digests(
    approved: &BTreeMap<String, String>,
    now: &BTreeMap<String, String>,
) -> Vec<String> {
    let mut changed = Vec::new();
    for (rel, digest) in now {
        match approved.get(rel) {
            None => changed.push(format!("{rel} (added)")),
            Some(old) if old != digest => changed.push(format!("{rel} (modified)")),
            Some(_) => {}
        }
    }
    for rel in approved.keys() {
        if !now.contains_key(rel) {
            changed.push(format!("{rel} (removed)"));
        }
    }
    changed
}
