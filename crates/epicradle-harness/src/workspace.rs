//! Link-free workspace paths and staged file replacements.
use std::{
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
};
use tempfile::NamedTempFile;

use epicradle_types::{BlobHash, EventId, events::RepositoryIdentity};
use std::collections::HashMap;
use std::fs::File;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use turboedit_workspace::{Capture, Digest, Edit, Expected, State, Workspace};

/// Resolve a relative path without traversing links, including dangling links.
pub fn confined(root: &Path, rel: &Path) -> io::Result<PathBuf> {
    let mut path = root.to_path_buf();
    if rel.as_os_str().is_empty() {
        return Err(io::Error::other("empty workspace path"));
    }
    for segment in rel.components() {
        let Component::Normal(name) = segment else {
            return Err(io::Error::other("invalid workspace path"));
        };
        path.push(name);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_symlink() => {
                return Err(io::Error::other(format!(
                    "link in workspace path {}",
                    path.display()
                )));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(path)
}

/// One private recovery directory per physical workspace. Never let repository
/// contents select an operation to resume.
fn location(root: &Path) -> io::Result<(PathBuf, PathBuf)> {
    let root = root.canonicalize()?;
    let base = if let Some(path) = std::env::var_os("EPICRADLE_JOURNAL_DIR") {
        PathBuf::from(path)
    } else if let Ok(temp) = std::env::temp_dir().canonicalize()
        && root.starts_with(&temp)
    {
        temp.join(format!(
            "epicradle-transactions-{}",
            rustix::process::geteuid().as_raw()
        ))
    } else {
        // The OS may spell the home with a system alias (e.g. /tmp on macOS).
        // Resolve only the home. The journal and its parents below the home
        // still go through the ownership and symlink checks in private_dir.
        let home =
            std::env::home_dir().ok_or_else(|| io::Error::other("set EPICRADLE_JOURNAL_DIR"))?;
        if !home.is_absolute() {
            return Err(io::Error::other(
                "set an absolute HOME or EPICRADLE_JOURNAL_DIR",
            ));
        }
        home.canonicalize()?.join(".epicradle/transactions")
    };
    if !base.is_absolute()
        || base.starts_with(&root)
        || base.components().any(|c| c == Component::ParentDir)
    {
        return Err(io::Error::other(
            "journal must be an absolute path outside the workspace",
        ));
    }
    let key = blake3::hash(root.as_os_str().as_encoded_bytes()).to_hex();
    Ok((root, base.join(key.as_str())))
}

fn private_dir(path: &Path) -> io::Result<()> {
    let mut current = PathBuf::new();
    for part in path.components() {
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(m) if !m.is_dir() => return Err(io::Error::other("invalid journal ancestor")),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                match fs::DirBuilder::new().mode(0o700).create(&current) {
                    Ok(()) => File::open(current.parent().expect("absolute path"))?.sync_all()?,
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e),
                }
            }
            Err(e) => return Err(e),
        }
        let meta = fs::symlink_metadata(&current)?;
        let uid = rustix::process::geteuid().as_raw();
        let private = current == path || Some(current.as_path()) == path.parent();
        if !meta.is_dir()
            || (private && (meta.uid() != uid || meta.mode() & 0o077 != 0))
            || (meta.uid() != uid && meta.uid() != 0)
            || (meta.mode() & 0o022 != 0 && meta.mode() & 0o1000 == 0)
        {
            return Err(io::Error::other(format!(
                "untrusted journal directory {}",
                current.display()
            )));
        }
    }
    Ok(())
}

// A concurrently starting process can briefly inherit a lock until exec.
// Bound retries to operations that TurboEdit defines as idempotent.
fn retry_busy<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for delay in [1, 2, 4, 8, 16, 32, 64] {
        match op() {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(std::time::Duration::from_millis(delay));
            }
            other => return other,
        }
    }
    op()
}

/// Handle-relative file capture and journal recovery shared by checkpoint
/// scanners and transactions. No writer lock is needed for individual reads.
pub struct WorkspaceFiles {
    handle: Workspace,
    journal: PathBuf,
}

impl WorkspaceFiles {
    pub fn open(root: &Path) -> io::Result<Self> {
        Self::open_checked(root, None)
    }

    fn open_checked(root: &Path, expected: Option<&RepositoryIdentity>) -> io::Result<Self> {
        let (root, journal) = location(root)?;
        let verify = || -> io::Result<()> {
            if let Some(id) = expected {
                let meta = root.symlink_metadata()?;
                if root.as_os_str() != id.root.as_os_str()
                    || !meta.is_dir()
                    || meta.dev() != id.device
                    || meta.ino() != id.inode
                {
                    return Err(io::Error::other("repository changed before transaction"));
                }
            }
            Ok(())
        };
        verify()?;
        private_dir(&journal)?;
        let files = Self {
            handle: Workspace::open(&root, &journal)?,
            journal,
        };
        // Recovery itself writes files. Do not start it on a replaced checkout.
        verify()?;
        if files.pending().try_exists()? {
            let _lock = files.lock()?;
            files.recover()?;
        }
        Ok(files)
    }

    /// Physical directory containing this workspace's transaction receipts.
    pub fn journal_dir(&self) -> &Path {
        &self.journal
    }

    fn pending(&self) -> PathBuf {
        self.journal.join("pending")
    }

    fn lock(&self) -> io::Result<File> {
        let file = File::open(&self.journal)?;
        retry_busy(|| file.try_lock().map_err(Into::into))?;
        Ok(file)
    }

    fn capture(&self, rel: &str, out: impl io::Write) -> io::Result<Option<State>> {
        match self.handle.capture(rel, true, out) {
            Capture::Captured(state) => Ok(Some(state)),
            Capture::Absent => Ok(None),
            Capture::Failed(e) => Err(e),
            Capture::Excluded => Err(io::Error::other("unexpected excluded capture")),
        }
    }

    /// Capture exactly the observed length and reject a concurrent size change.
    pub fn read_exact(&self, rel: &str, len: usize) -> io::Result<(Vec<u8>, u32)> {
        let mut bytes = vec![0; len];
        let mut cursor = io::Cursor::new(bytes.as_mut_slice());
        let state = self
            .capture(rel, &mut cursor)?
            .ok_or_else(|| io::Error::other("file disappeared during capture"))?;
        if cursor.position() != len as u64 {
            return Err(io::Error::other("file changed during capture"));
        }
        Ok((bytes, state.mode))
    }

    fn publish(&self, name: &str, value: &impl serde::Serialize) -> io::Result<()> {
        let mut staged = NamedTempFile::new_in(&self.journal)?;
        serde_json::to_writer(&mut staged, value)?;
        staged.as_file().sync_all()?;
        staged
            .persist(self.journal.join(name))
            .map_err(|e| e.error)?;
        File::open(&self.journal)?.sync_all()
    }

    fn finish(&self, id: EventId, report: &turboedit_workspace::Report) -> io::Result<()> {
        let receipt = serde_json::json!({"operation":id,"status":format!("{:?}",report.status),"changes":report.changes});
        self.publish(&format!("{id}.json"), &receipt)?;
        fs::remove_file(self.pending())?;
        File::open(&self.journal)?.sync_all()
    }

    // Called under the owner lock. TurboEdit only rolls forward after durable
    // commit intent. Unpublished and prepared plans never acquire authorization here.
    fn recover(&self) -> io::Result<()> {
        let id: EventId = match File::open(self.pending()) {
            Ok(file) => serde_json::from_reader(file)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        let report = retry_busy(|| self.handle.recover(&id.to_string())).map_err(|e| {
            io::Error::other(format!(
                "recovery blocked for {id} in {}: {e}",
                self.journal.display()
            ))
        })?;
        self.finish(id, &report)
    }
}

/// Reopen a prior transaction before interpreting workspace configuration.
pub fn recover_pending(root: &Path) -> io::Result<()> {
    if root.is_dir() && location(root)?.1.join("pending").try_exists()? {
        WorkspaceFiles::open(root)?;
    }
    Ok(())
}

enum Source {
    Bytes(Vec<u8>),
    File(PathBuf),
    Cas(BlobHash),
}

/// Build an explicit plan, keeping large file payloads in their backing store.
pub struct FileBatch {
    files: WorkspaceFiles,
    edits: Vec<Edit>,
    sources: HashMap<Digest, Source>,
}

fn name(rel: &Path) -> io::Result<&str> {
    rel.to_str()
        .ok_or_else(|| io::Error::other("expected a UTF-8 workspace path"))
}

fn digest(hash: &BlobHash) -> io::Result<Digest> {
    blake3::Hash::from_hex(hash.as_str())
        .map(|h| *h.as_bytes())
        .map_err(io::Error::other)
}

impl FileBatch {
    /// Open a sibling transaction after authorization, before reading any pre-images.
    pub fn for_repository(id: &RepositoryIdentity) -> io::Result<Self> {
        Ok(Self {
            files: WorkspaceFiles::open_checked(&id.root, Some(id))?,
            edits: Vec::new(),
            sources: HashMap::new(),
        })
    }

    /// Read through the very same handle that will stage and commit the edits.
    pub fn read_optional(&self, rel: &str) -> io::Result<Option<Vec<u8>>> {
        let mut bytes = Vec::new();
        Ok(self.files.capture(rel, &mut bytes)?.map(|_| bytes))
    }

    pub fn new(root: &Path) -> io::Result<Self> {
        Ok(Self {
            files: WorkspaceFiles::open(root)?,
            edits: Vec::new(),
            sources: HashMap::new(),
        })
    }

    fn add(
        &mut self,
        rel: &str,
        old: Option<State>,
        replacement: Option<(Digest, Source)>,
        mode: Option<u32>,
    ) {
        let path = rel.to_owned();
        if let Some((digest, source)) = replacement {
            self.sources.entry(digest).or_insert(source);
            self.edits.push(Edit::Write {
                path,
                expected: old.map_or(Expected::Absent, |s| Expected::Digest(s.digest)),
                content: State {
                    digest,
                    mode: mode.or_else(|| old.map(|s| s.mode)).unwrap_or(0o600),
                },
            });
        } else if let Some(old) = old {
            self.edits.push(Edit::Remove {
                path,
                expected: old.digest,
            });
        }
    }

    pub(crate) fn stage_checked(
        &mut self,
        rel: &str,
        expected: Option<&str>,
        body: &str,
    ) -> io::Result<()> {
        let old = self.files.capture(rel, io::sink())?;
        if old.as_ref().map(|s| s.digest)
            != expected.map(|s| *blake3::hash(s.as_bytes()).as_bytes())
        {
            return Err(io::Error::other("source changed while editing"));
        }
        self.add(
            rel,
            old,
            Some((
                *blake3::hash(body.as_bytes()).as_bytes(),
                Source::Bytes(body.as_bytes().to_vec()),
            )),
            None,
        );
        Ok(())
    }

    pub fn stage(&mut self, rel: &Path, bytes: Option<&[u8]>) -> io::Result<()> {
        let rel = name(rel)?;
        let old = self.files.capture(rel, io::sink())?;
        self.add(
            rel,
            old,
            bytes.map(|b| (*blake3::hash(b).as_bytes(), Source::Bytes(b.to_vec()))),
            None,
        );
        Ok(())
    }

    /// Stage a digest from an external CAS. Preserve the scan's precondition.
    pub fn stage_cas(
        &mut self,
        rel: &str,
        expected: Option<&BlobHash>,
        target: Option<&BlobHash>,
        mode: Option<u32>,
    ) -> io::Result<()> {
        let old = self.files.capture(rel, io::sink())?;
        if old.map(|s| s.digest) != expected.map(digest).transpose()? {
            return Err(io::Error::other(format!(
                "workspace changed since snapshot: {rel}"
            )));
        }
        let replacement = match target {
            Some(h) => Some((digest(h)?, Source::Cas(h.clone()))),
            None => None,
        };
        self.add(rel, old, replacement, mode);
        Ok(())
    }

    /// The source is a private Git materialization. The transaction verifies its raw
    /// digest again when copying into the journal.
    pub fn stage_file(&mut self, rel: &Path, source: &Path) -> io::Result<()> {
        let rel = name(rel)?;
        let meta = fs::symlink_metadata(source)?;
        if !meta.is_file() {
            return Err(io::Error::other("expected regular replacement file"));
        }
        let mut hash = blake3::Hasher::new();
        io::copy(&mut File::open(source)?, &mut hash)?;
        let old = self.files.capture(rel, io::sink())?;
        self.add(
            rel,
            old,
            Some((*hash.finalize().as_bytes(), Source::File(source.into()))),
            Some(meta.mode() & 0o777),
        );
        Ok(())
    }

    pub fn commit(self) -> io::Result<()> {
        self.commit_with(|_| Err(io::Error::other("missing CAS reader")))
    }

    pub fn commit_with(
        self,
        mut read: impl FnMut(&BlobHash) -> io::Result<Vec<u8>>,
    ) -> io::Result<()> {
        if self.edits.is_empty() {
            return Ok(());
        }
        let files = self.files;
        let _lock = files.lock()?;
        files.recover()?;
        let id = EventId::new();
        let op = id.to_string();
        files.publish("pending", &id)?;
        let plan =
            files
                .handle
                .prepare(&op, self.edits, |hash| -> io::Result<Box<dyn Read + '_>> {
                    match self.sources.get(&hash) {
                        Some(Source::Bytes(data)) => Ok(Box::new(data.as_slice())),
                        Some(Source::File(path)) => Ok(Box::new(File::open(path)?)),
                        Some(Source::Cas(h)) => Ok(Box::new(io::Cursor::new(read(h)?))),
                        None => Err(io::Error::other("missing transaction source")),
                    }
                });
        if let Err(e) = plan {
            files.recover()?;
            return Err(e);
        }
        let report = retry_busy(|| files.handle.commit(&op)).map_err(|e| {
            io::Error::other(format!(
                "transaction {id} in {}: {e}",
                files.journal.display()
            ))
        })?;
        files.finish(id, &report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repository_batch_rejects_changed_identity_and_keeps_its_original_read_handle() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("checkout");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("file"), "original").unwrap();
        let meta = root.metadata().unwrap();
        let id = RepositoryIdentity {
            root: root.clone(),
            device: meta.dev(),
            inode: meta.ino(),
        };
        let batch = FileBatch::for_repository(&id).unwrap();
        fs::rename(&root, dir.path().join("moved")).unwrap();
        fs::create_dir(&root).unwrap();
        fs::write(root.join("file"), "new").unwrap();
        assert!(FileBatch::for_repository(&id).is_err());
        assert_eq!(batch.read_optional("file").unwrap().unwrap(), b"original");
        assert!(batch.read_optional("missing").unwrap().is_none());
    }

    #[test]
    fn restart_recovers_only_committing_operations_and_reconciles_receipts() {
        for commit_intent in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let files = WorkspaceFiles::open(root).unwrap();
            let journal = files.journal.clone();
            let id = EventId::new();
            let op = id.to_string();
            files.publish("pending", &id).unwrap();
            let data = b"recovered";
            files
                .handle
                .prepare(
                    &op,
                    [Edit::Write {
                        path: "item".into(),
                        expected: Expected::Absent,
                        content: State {
                            digest: *blake3::hash(data).as_bytes(),
                            mode: 0o600,
                        },
                    }],
                    |_| Ok(data.as_slice()),
                )
                .unwrap();
            if commit_intent {
                // Simulate death after the SDK publishes intent, before its first rename.
                let plan = journal.join(blake3::hash(op.as_bytes()).to_hex().as_str());
                fs::rename(plan.join("prepared"), plan.join("committing")).unwrap();
            }
            drop(files);
            crate::load_workspace_harness(root).unwrap();
            assert!(!journal.join("pending").exists());
            let receipt: serde_json::Value =
                serde_json::from_reader(File::open(journal.join(format!("{id}.json"))).unwrap())
                    .unwrap();
            assert_eq!(receipt["operation"], op);
            if commit_intent {
                assert_eq!(receipt["status"], "Committed");
                assert_eq!(receipt["changes"][0]["path"], "item");
                assert_eq!(fs::read(root.join("item")).unwrap(), data);
                // A second restart after receipt sync must preserve subsequent edits.
                fs::write(root.join("item"), b"user").unwrap();
                WorkspaceFiles::open(root)
                    .unwrap()
                    .publish("pending", &id)
                    .unwrap();
                recover_pending(root).unwrap();
                assert_eq!(fs::read(root.join("item")).unwrap(), b"user");
            } else {
                assert_eq!(receipt["status"], "Prepared");
                assert!(!root.join("item").exists());
            }
        }
    }

    #[test]
    fn late_edit_blocks_the_entire_batch() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut batch = FileBatch::new(root).unwrap();
        for name in ["a", "b"] {
            fs::write(root.join(name), b"initial").unwrap();
            batch.stage(Path::new(name), Some(b"new")).unwrap();
        }
        fs::write(root.join("b"), b"concurrent edit").unwrap();
        assert!(batch.commit().is_err());
        assert_eq!(fs::read(root.join("a")).unwrap(), b"initial");
        assert_eq!(fs::read(root.join("b")).unwrap(), b"concurrent edit");
    }

    #[test]
    fn a_stuck_journal_does_not_block_loading_the_built_in_harness() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("AGENTS.md"), "from a half-applied edit").unwrap();
        let files = WorkspaceFiles::open(root).unwrap();
        // A pending marker that cannot be parsed makes recovery fail every time.
        fs::write(files.journal.join("pending"), b"not json").unwrap();
        drop(files);
        assert!(recover_pending(root).is_err());
        let loaded = crate::load_workspace_harness(root).unwrap();
        assert!(loaded.tree.get("systemprompt.md").is_some());
        assert!(loaded.tree.get("guardrails.md").is_some());
        assert!(
            loaded.tree.get("memory.md").is_none(),
            "workspace files must not be read while a transaction is unresolved"
        );
        // Writers still refuse to run on top of the stuck journal.
        assert!(FileBatch::new(root).is_err());
    }
}
