//! Unified workspace checkpoint capture, diff preview, and lossless rollback
//! (shadow-index `git write-tree` for Git repos, content-addressed CAS manifests otherwise).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path};

use epicradle_harness::workspace::{FileBatch, WorkspaceFiles};
use epicradle_sandbox::{
    SandboxError, capture_git_checkpoint, diff_git_checkpoint, restore_git_checkpoint,
};
use epicradle_storage::CasStore;
use epicradle_types::{BlobHash, CheckpointKind};
use ignore::WalkBuilder;
use rayon::prelude::*;
use std::sync::LazyLock;

const MAX_CAS_MANIFEST_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// Most bytes one checkpoint may store. A larger workspace gets no checkpoint, and the failure is
/// logged, instead of silently filling the CAS on every turn.
const MAX_CAS_MANIFEST_TOTAL_BYTES: u64 = 1024 * 1024 * 1024;
const SKIP_DIRS: &[&str] = &[
    ".git",
    ".cas",
    "blobs",
    "target",
    "node_modules",
    ".venv",
    ".next",
];
const SKIP_FILES: &[&str] = &[
    "events.db",
    "events.db-wal",
    "events.db-shm",
    "events.db-journal",
];

fn should_skip_manifest_rel(rel: &str) -> bool {
    let file_name = rel.rsplit('/').next().unwrap_or(rel);
    rel.split('/').any(|part| SKIP_DIRS.contains(&part))
        || rel.starts_with(".epicradle/checkpoints")
        || Path::new(rel).starts_with(".epicradle/state")
        || SKIP_FILES.contains(&file_name)
        || file_name.ends_with(".db-wal")
        || file_name.ends_with(".db-shm")
}

fn is_safe_manifest_rel(rel: &str) -> bool {
    if rel.is_empty() || should_skip_manifest_rel(rel) {
        return false;
    }
    let mut has_normal = false;
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(_) => has_normal = true,
            Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_)
            | Component::CurDir => {
                return false;
            }
        }
    }
    has_normal
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Manifest {
    files: BTreeMap<String, BlobHash>,
    #[serde(default)]
    modes: BTreeMap<String, u32>,
    excluded: BTreeSet<String>,
    complete: bool,
    /// Files left out because they were over the per-file size limit. They are also in
    /// `excluded`, so a rollback never touches them.
    #[serde(default)]
    oversize: BTreeSet<String>,
    /// Names that are not valid UTF-8, shown lossily. They cannot be stored, and a rollback never
    /// touches them.
    #[serde(default)]
    unrepresentable: BTreeSet<String>,
}

// One pool shared across all workspaces bounds simultaneous file reads and
// durable writes, even when many turns are starting. Small scans stay inline.
static CAPTURE_POOL: LazyLock<Option<rayon::ThreadPool>> = LazyLock::new(|| {
    rayon::ThreadPoolBuilder::new()
        .num_threads(std::thread::available_parallelism().map_or(2, |n| n.get().min(8)))
        .thread_name(|n| format!("epicradle-capture-{n}"))
        .build()
        .ok()
});

#[derive(Clone, Copy)]
enum Scan {
    Save,
    Compare,
}

fn collect_cas_manifest(workspace: &Path, cas: &CasStore) -> Result<Manifest, String> {
    scan_workspace(workspace, cas, Scan::Save)
}

fn scan_workspace(workspace: &Path, cas: &CasStore, scan: Scan) -> Result<Manifest, String> {
    let files = WorkspaceFiles::open(workspace).map_err(|e| e.to_string())?;
    let mut manifest = Manifest {
        complete: true,
        ..Manifest::default()
    };
    let store_root = cas.root().canonicalize().map_err(|e| e.to_string())?;
    let root = workspace.canonicalize().map_err(|e| e.to_string())?;
    if root.starts_with(&store_root) {
        return Err("workspace inside CAS storage".into());
    }
    let store_rel = store_root.strip_prefix(&root).ok().map(Path::to_owned);
    let root = workspace.to_owned();
    let mut visible_dirs = BTreeSet::new();
    let mut pending = Vec::new();
    let mut total_bytes = 0u64;

    let walker = WalkBuilder::new(workspace)
        .hidden(false)
        .parents(false)
        .require_git(false)
        .git_global(false)
        .git_exclude(false)
        .filter_entry(move |entry| {
            entry.path().strip_prefix(&root).is_ok_and(|p| {
                store_rel.as_deref() != Some(p)
                    && !should_skip_manifest_rel(&p.to_string_lossy().replace('\\', "/"))
            })
        })
        .build();
    for entry in walker {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        if let Some(err) = entry.error() {
            return Err(err.to_string());
        }
        if entry.depth() == 0 {
            continue;
        }
        let relative = path.strip_prefix(workspace).map_err(|e| e.to_string())?;
        let Some(raw) = relative.to_str() else {
            // A non-UTF-8 name cannot be stored in the manifest. Skip it instead of failing the
            // whole checkpoint; a rollback never sees it, so it never touches it.
            manifest
                .unrepresentable
                .insert(relative.to_string_lossy().into_owned());
            continue;
        };
        if cfg!(unix) && raw.contains('\\') {
            return Err("ambiguous checkpoint filename".into());
        }
        let rel = raw.replace('\\', "/");
        if entry.file_type().is_some_and(|ft| ft.is_dir()) {
            visible_dirs.insert(path.to_owned());
            continue;
        }
        let meta = entry.metadata().map_err(|e| e.to_string())?;
        if !meta.is_file() || meta.len() > MAX_CAS_MANIFEST_FILE_BYTES {
            if meta.is_file() {
                manifest.oversize.insert(rel.clone());
            }
            manifest.excluded.insert(rel);
            continue;
        }
        total_bytes = total_bytes.saturating_add(meta.len());
        if total_bytes > MAX_CAS_MANIFEST_TOTAL_BYTES {
            return Err(format!(
                "workspace is larger than the {} MiB checkpoint limit",
                MAX_CAS_MANIFEST_TOTAL_BYTES / (1024 * 1024)
            ));
        }
        pending.push((rel, meta.len() as usize));
    }
    // Finish admission before writing any blobs. Only paths and lengths
    // accumulate here. Every capture still checks its handle and exact length.
    let capture = |(rel, len): (String, usize)| -> Result<_, String> {
        let (bytes, mode) = files
            .read_exact(&rel, len)
            .map_err(|e| format!("capture {rel}: {e}"))?;
        let hash = match scan {
            Scan::Save => cas.put(&bytes).map_err(|e| format!("store {rel}: {e}"))?,
            Scan::Compare => BlobHash::digest(&bytes),
        };
        Ok((rel, hash, mode))
    };
    let captured = if pending.len() >= 16
        && let Some(pool) = &*CAPTURE_POOL
    {
        pool.install(|| {
            pending
                .into_par_iter()
                .map(capture)
                .collect::<Result<Vec<_>, _>>()
        })?
    } else {
        pending
            .into_iter()
            .map(capture)
            .collect::<Result<Vec<_>, _>>()?
    };
    for (rel, hash, mode) in captured {
        manifest.modes.insert(rel.clone(), mode);
        manifest.files.insert(rel, hash);
    }
    // Record ignored names, without reading their contents or descending into
    // ignored directories. A later change to ignore rules must never make an
    // existing path look newly created.
    for dir in visible_dirs
        .iter()
        .map(std::path::PathBuf::as_path)
        .chain([workspace])
    {
        for child in fs::read_dir(dir).map_err(|e| e.to_string())? {
            let path = child.map_err(|e| e.to_string())?.path();
            if visible_dirs.contains(&path) {
                continue;
            }
            let Some(rel) = path
                .strip_prefix(workspace)
                .map_err(|e| e.to_string())?
                .to_str()
                .map(|r| r.replace('\\', "/"))
            else {
                continue;
            };
            if !should_skip_manifest_rel(&rel) && !manifest.files.contains_key(&rel) {
                manifest.excluded.insert(rel);
            }
        }
    }
    if !manifest.oversize.is_empty() || !manifest.unrepresentable.is_empty() {
        tracing::warn!(
            oversize = manifest.oversize.len(),
            unrepresentable = manifest.unrepresentable.len(),
            "checkpoint skipped files that are too large or have non-UTF-8 names; rollback leaves them alone"
        );
    }
    Ok(manifest)
}

fn load_cas_manifest(cas: &CasStore, hash: &BlobHash) -> Result<Manifest, String> {
    let bytes = cas
        .get(hash)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("missing CAS manifest blob {hash}"))?;
    let mut manifest: Manifest = serde_json::from_slice(&bytes)
        .or_else(|_| {
            serde_json::from_slice(&bytes).map(|files| Manifest {
                files,
                ..Manifest::default()
            })
        })
        .map_err(|e| e.to_string())?;
    // Older checkpoints included other sessions' generated handoffs and task
    // logs. Treat these as outside rollback for every manifest version.
    manifest
        .files
        .retain(|rel, _| !Path::new(rel).starts_with(".epicradle/state"));
    manifest
        .excluded
        .retain(|rel| !Path::new(rel).starts_with(".epicradle/state"));
    for rel in manifest.files.keys().chain(&manifest.excluded) {
        if !is_safe_manifest_rel(rel) {
            return Err(format!("unsafe relative path {rel} in CAS manifest"));
        }
    }
    Ok(manifest)
}

fn changes(target: &Manifest, current: &Manifest) -> Result<BTreeSet<String>, String> {
    let mut paths = BTreeSet::new();
    for (rel, hash) in &target.files {
        if current.excluded.contains(rel) {
            return Err(format!("refusing to overwrite excluded file {rel}"));
        }
        if current.files.get(rel) != Some(hash)
            || target
                .modes
                .get(rel)
                .is_some_and(|mode| current.modes.get(rel) != Some(mode))
        {
            paths.insert(rel.clone());
        }
    }
    if target.complete {
        for rel in current.files.keys() {
            if !target.files.contains_key(rel)
                && !Path::new(rel)
                    .ancestors()
                    .any(|p| target.excluded.contains(p.to_string_lossy().as_ref()))
            {
                paths.insert(rel.clone());
            }
        }
    }
    Ok(paths)
}

/// Read-only report for a stopped copy of the database and blob directory.
#[derive(Debug, serde::Serialize)]
pub struct BlobVerification {
    pub blobs: usize,
    pub bytes: u64,
    pub manifests: usize,
    pub references: usize,
}

/// Verify the bytes of all retained blobs and follow CAS manifests to their
/// files. Run after checking the event chains. Git objects live in the repo.
pub fn verify_recovery_blobs(
    store: &epicradle_storage::EventStore,
    cas: &CasStore,
) -> Result<BlobVerification, String> {
    let mut required = store.recovery_blobs().map_err(|e| e.to_string())?;
    let inventory = cas.list_hashes().map_err(|e| e.to_string())?;
    let mut bytes = 0_u64;
    for hash in &inventory {
        bytes = bytes.saturating_add(
            cas.verify_blob(hash)
                .map_err(|e| format!("blob {hash}: {e}"))?,
        );
    }
    for hash in &required.manifests {
        let manifest = load_cas_manifest(cas, hash).map_err(|e| format!("manifest {hash}: {e}"))?;
        required.direct.extend(manifest.files.into_values());
    }
    for hash in &required.direct {
        if inventory.binary_search(hash).is_err() {
            return Err(format!("missing recovery blob {hash}"));
        }
    }
    Ok(BlobVerification {
        blobs: inventory.len(),
        bytes,
        manifests: required.manifests.len(),
        references: required.direct.len(),
    })
}

/// Captures a workspace checkpoint using shadow-index `git write-tree` when inside a Git repo,
/// or a content-addressed `CasManifest` for non-Git directories.
pub fn capture_workspace_checkpoint(
    workspace: &Path,
    cas: &CasStore,
    scratch_dir: &Path,
    checkpoint_id: &str,
) -> Result<CheckpointKind, String> {
    match capture_git_checkpoint(workspace, scratch_dir, checkpoint_id) {
        Ok(Some(git_cp)) => Ok(CheckpointKind::GitTree {
            tree_oid: git_cp.tree_oid,
            base_head: git_cp.base_head,
            ref_name: git_cp.ref_name,
        }),
        Ok(None) => capture_cas_manifest(workspace, cas),
        Err(SandboxError::Io(io_err)) => {
            tracing::warn!(%io_err, "git checkpoint failed; falling back to CAS manifest");
            capture_cas_manifest(workspace, cas)
        }
        Err(other) => Err(other.to_string()),
    }
}

fn capture_cas_manifest(workspace: &Path, cas: &CasStore) -> Result<CheckpointKind, String> {
    let manifest = collect_cas_manifest(workspace, cas)?;
    let file_count = manifest.files.len();
    let skipped = skipped_files(&manifest);
    let json = serde_json::to_vec(&manifest).map_err(|e| e.to_string())?;
    let manifest_hash = cas.put(&json).map_err(|e| e.to_string())?;
    Ok(CheckpointKind::CasManifest {
        manifest_hash,
        file_count,
        skipped,
    })
}

/// Most skipped files listed in the checkpoint record; the rest are counted.
const MAX_LISTED_SKIPPED: usize = 100;

/// Lists the files a manifest could not store, with the reason, for the checkpoint record.
fn skipped_files(manifest: &Manifest) -> Vec<String> {
    let mut all: Vec<String> = manifest
        .oversize
        .iter()
        .map(|rel| {
            format!(
                "{rel} (larger than {} MiB)",
                MAX_CAS_MANIFEST_FILE_BYTES / (1024 * 1024)
            )
        })
        .chain(
            manifest
                .unrepresentable
                .iter()
                .map(|name| format!("{name} (name is not valid UTF-8)")),
        )
        .collect();
    if all.len() > MAX_LISTED_SKIPPED {
        let rest = all.len() - MAX_LISTED_SKIPPED;
        all.truncate(MAX_LISTED_SKIPPED);
        all.push(format!("... and {rest} more"));
    }
    all
}

/// Computes `(changed_files, summary, diff_preview)` between a captured checkpoint and current disk state.
pub fn diff_workspace_checkpoint(
    workspace: &Path,
    cas: &CasStore,
    scratch_dir: &Path,
    kind: &CheckpointKind,
) -> Result<(Vec<String>, String, String), String> {
    match kind {
        CheckpointKind::GitTree { tree_oid, .. } => {
            diff_git_checkpoint(workspace, scratch_dir, tree_oid).map_err(|e| e.to_string())
        }
        CheckpointKind::CasManifest { manifest_hash, .. } => {
            let target = load_cas_manifest(cas, manifest_hash)?;
            let current = scan_workspace(workspace, cas, Scan::Compare)?;
            let all_paths = changes(&target, &current)?;
            let mut changed = Vec::new();
            let mut preview_lines = Vec::new();
            for rel in all_paths {
                let prev = target.files.get(&rel);
                let cur = current.files.get(&rel);
                if prev != cur || target.modes.get(&rel) != current.modes.get(&rel) {
                    changed.push(rel.clone());
                    let tag = match (prev, cur) {
                        (None, Some(_)) => "added (would remove)",
                        (Some(_), None) => "deleted (would restore)",
                        _ if prev == cur => "permissions changed (would revert)",
                        _ => "modified (would revert)",
                    };
                    if preview_lines.len() < 40 {
                        preview_lines.push(format!("{tag}: {rel}"));
                    }
                }
            }
            let summary = if changed.is_empty() {
                "No code changes since checkpoint.".to_owned()
            } else {
                format!("{} file(s) changed", changed.len())
            };
            Ok((changed, summary, preview_lines.join("\n")))
        }
    }
}

pub(crate) fn commit_cas_batch(batch: FileBatch, cas: &CasStore) -> std::io::Result<()> {
    batch.commit_with(|hash| {
        cas.get(hash)
            .map_err(std::io::Error::other)?
            .ok_or_else(|| std::io::Error::other(format!("missing CAS blob {hash}")))
    })
}

/// Restores `workspace` to the state captured in `kind`, returning modified/removed workspace-relative paths.
pub fn restore_workspace_checkpoint(
    workspace: &Path,
    cas: &CasStore,
    scratch_dir: &Path,
    kind: &CheckpointKind,
) -> Result<Vec<String>, String> {
    match kind {
        CheckpointKind::GitTree { tree_oid, .. } => {
            restore_git_checkpoint(workspace, scratch_dir, tree_oid).map_err(|e| e.to_string())
        }
        CheckpointKind::CasManifest { manifest_hash, .. } => {
            let target = load_cas_manifest(cas, manifest_hash)?;
            let current = scan_workspace(workspace, cas, Scan::Compare)?;
            let restored = changes(&target, &current)?;
            let mut batch = FileBatch::new(workspace).map_err(|e| e.to_string())?;
            for rel in &restored {
                batch
                    .stage_cas(
                        rel,
                        current.files.get(rel),
                        target.files.get(rel),
                        target.modes.get(rel).copied(),
                    )
                    .map_err(|e| e.to_string())?;
            }
            commit_cas_batch(batch, cas).map_err(|e| e.to_string())?;
            Ok(restored.into_iter().collect())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::collect_cas_manifest;
    use epicradle_storage::CasStore;
    use tempfile::tempdir;

    #[test]
    fn collect_cas_manifest_skips_blobs_and_sqlite_files() {
        let dir = tempdir().unwrap();
        let ws = dir.path();
        std::fs::create_dir_all(ws.join("blobs/ab")).unwrap();
        std::fs::write(ws.join("blobs/ab/deadbeef"), b"blob").unwrap();
        std::fs::write(ws.join("events.db"), b"sqlite").unwrap();
        std::fs::write(ws.join("events.db-wal"), b"wal").unwrap();
        std::fs::write(ws.join("events.db-shm"), b"shm").unwrap();
        std::fs::write(ws.join("custom.db-wal"), b"wal2").unwrap();
        std::fs::write(ws.join("main.rs"), b"fn main() {}\n").unwrap();

        let cas = CasStore::open(ws.join(".cas")).unwrap();
        let manifest = collect_cas_manifest(ws, &cas).unwrap().files;
        assert_eq!(manifest.len(), 1);
        assert!(manifest.contains_key("main.rs"));
    }

    #[test]
    fn restore_keeps_binary_bytes_and_reconciles_mode_only_edits() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempdir().unwrap();
        let root = dir.path();
        let cas = CasStore::open(root.join(".cas")).unwrap();
        let path = root.join("binary");
        let raw = [0xff, 0, 13, 10];
        fs::write(&path, raw).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o750)).unwrap();
        let saved = super::capture_cas_manifest(root, &cas).unwrap();
        for data in [raw, [0; 4]] {
            fs::write(&path, data).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            assert_eq!(
                super::diff_workspace_checkpoint(root, &cas, root, &saved)
                    .unwrap()
                    .0,
                ["binary"]
            );
            assert_eq!(
                super::restore_workspace_checkpoint(root, &cas, root, &saved).unwrap(),
                ["binary"]
            );
            assert_eq!(fs::read(&path).unwrap(), raw);
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o750);
        }
    }

    #[test]
    fn size_changes_are_never_interpreted_as_creation_or_deletion() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let cas = CasStore::open(root.join(".cas")).unwrap();
        let path = root.join("sample.dat");
        std::fs::File::create(&path)
            .unwrap()
            .set_len(8_388_609)
            .unwrap();
        let large = super::capture_cas_manifest(root, &cas).unwrap();
        std::fs::write(&path, "edited").unwrap();
        let small = super::capture_cas_manifest(root, &cas).unwrap();
        assert_eq!(
            super::restore_workspace_checkpoint(root, &cas, root, &large).unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"edited");
        std::fs::File::create(&path)
            .unwrap()
            .set_len(8_388_609)
            .unwrap();
        assert!(super::restore_workspace_checkpoint(root, &cas, root, &small).is_err());
        assert_eq!(path.metadata().unwrap().len(), 8_388_609);
    }

    #[test]
    fn ignore_rule_change_preserves_preexisting_files() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path();
        let cas = CasStore::open(ws.join("custom_store")).unwrap();
        std::fs::write(ws.join(".gitignore"), "private/\n").unwrap();
        std::fs::create_dir(ws.join("private")).unwrap();
        std::fs::write(ws.join("private/value"), "untouched").unwrap();
        let manifest = collect_cas_manifest(ws, &cas).unwrap();
        assert!(manifest.excluded.contains("private"));
        assert!(!cas.exists(&epicradle_types::BlobHash::digest(b"untouched")));
        let saved = super::capture_cas_manifest(ws, &cas).unwrap();
        std::fs::write(ws.join(".gitignore"), "").unwrap();
        super::restore_workspace_checkpoint(ws, &cas, ws, &saved).unwrap();
        assert_eq!(
            std::fs::read(ws.join("private/value")).unwrap(),
            b"untouched"
        );
    }

    #[test]
    fn legacy_manifest_preserves_unlisted_paths_and_missing_blob_aborts_batch() {
        let root = tempdir().unwrap();
        let ws = root.path();
        let cas = CasStore::open(ws.join(".cas")).unwrap();
        std::fs::write(ws.join("a"), b"edited").unwrap();
        std::fs::write(ws.join("extra"), b"keep").unwrap();
        let mut files = std::collections::BTreeMap::from([("a", cas.put(b"old").unwrap())]);
        let kind = |files: &std::collections::BTreeMap<&str, epicradle_types::BlobHash>| {
            epicradle_types::CheckpointKind::CasManifest {
                manifest_hash: cas.put(&serde_json::to_vec(files).unwrap()).unwrap(),
                file_count: files.len(),
                skipped: Vec::new(),
            }
        };
        let legacy = kind(&files);
        files.insert("z", epicradle_types::BlobHash::digest(b"unknown"));
        assert!(super::restore_workspace_checkpoint(ws, &cas, ws, &kind(&files)).is_err());
        assert_eq!(std::fs::read(ws.join("a")).unwrap(), b"edited");
        super::restore_workspace_checkpoint(ws, &cas, ws, &legacy).unwrap();
        assert_eq!(std::fs::read(ws.join("a")).unwrap(), b"old");
        assert_eq!(std::fs::read(ws.join("extra")).unwrap(), b"keep");
    }
}
