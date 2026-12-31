//! Drop-safe isolated `git worktree` guard for parallel swarm workers and probes.

use std::collections::BTreeSet;
use std::fs;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use crate::env::child_env;
use crate::runner::SandboxError;

pub(crate) fn hardened_git_cmd(cwd: &Path) -> Command {
    let mut cmd = epicradle_types::process::std_command("git");
    cmd.arg("-C")
        .arg(cwd)
        .env_clear()
        .envs(child_env())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.pager=cat",
            "-c",
            "diff.external=",
            "-c",
            "protocol.ext.allow=never",
        ]);
    cmd
}

/// Runs `cmd` with `input` on stdin without risking a pipe deadlock: stdin is written from its own
/// thread while the parent drains stdout and stderr.
fn output_with_stdin(mut cmd: Command, input: &[u8]) -> std::io::Result<std::process::Output> {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let payload = input.to_vec();
    let writer = std::thread::spawn(move || {
        // A child that exits early closes the pipe; the exit status reports the real failure.
        let _ = stdin.write_all(&payload);
    });
    let out = child.wait_with_output();
    let _ = writer.join();
    out
}

/// Returns `true` when `segment` names the git directory, however it is spelled on a
/// case-insensitive or Unicode-normalizing filesystem (`.GIT`, `.git.`, `.git `, `.g\u{200c}it`).
fn is_git_dir_name(segment: &std::ffi::OsStr) -> bool {
    let lossy = segment.to_string_lossy();
    let cleaned: String = lossy
        .chars()
        .filter(|c| {
            !matches!(
                c,
                '\u{200b}'..='\u{200f}'
                    | '\u{202a}'..='\u{202e}'
                    | '\u{2060}'..='\u{2064}'
                    | '\u{feff}'
            )
        })
        .collect::<String>()
        .trim_end_matches(['.', ' '])
        .to_lowercase();
    cleaned == ".git" || cleaned == "git~1"
}

/// Fails when any existing component of `rel` under `root` is a symlink (or `.git`), so a patch
/// cannot write through a link that points outside the repository. With `include_last`, the final
/// component is checked too.
fn reject_symlinked_path(root: &Path, rel: &str, include_last: bool) -> Result<(), SandboxError> {
    let comps: Vec<Component<'_>> = Path::new(rel).components().collect();
    let mut cur = root.to_path_buf();
    for (i, comp) in comps.iter().enumerate() {
        let Component::Normal(seg) = comp else {
            return Err(unsafe_path(rel));
        };
        if is_git_dir_name(seg) {
            return Err(unsafe_path(rel));
        }
        cur.push(seg);
        if i + 1 == comps.len() && !include_last {
            break;
        }
        match fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(SandboxError::Io(std::io::Error::other(format!(
                    "refusing to write through symlink `{}`",
                    cur.display()
                ))));
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    Ok(())
}

fn unsafe_path(rel: &str) -> SandboxError {
    SandboxError::Io(std::io::Error::other(format!(
        "unsafe relative path `{rel}` in patch"
    )))
}

/// Folder under the repository's git common directory where epiCradle keeps its temporary
/// worktrees. Living inside the repository keeps them on the repository's disk, which is what
/// lets build caches be cloned instead of copied.
const WORKTREE_HOME: &str = "epicradle-worktrees";
/// File in each worktree folder naming the process that owns it.
const OWNER_FILE: &str = "owner";
/// A worktree folder with no owner record is only removed once it is this old.
const UNOWNED_GRACE: std::time::Duration = std::time::Duration::from_secs(3600);

/// Owns a detached temporary `git worktree` and automatically removes it on [`Drop`].
///
/// The checkout lives on the repository's own disk and starts from `HEAD` plus a snapshot of
/// the workspace's uncommitted changes (tracked edits and untracked files that git does not
/// ignore, so `.env` and similar ignored files stay out). [`WorktreeGuard::diff_patch`] reports
/// only what the worker changed on top of that snapshot.
#[derive(Debug)]
pub struct WorktreeGuard {
    repo_root: PathBuf,
    worktree_root: PathBuf,
    path: PathBuf,
    /// Tree object holding the workspace's uncommitted state, when there was any.
    base_tree: Option<String>,
    /// Workspace folder relative to the repository root (empty at the root).
    subdir_rel: PathBuf,
    active: bool,
    scratch_root: tempfile::TempDir,
}

impl WorktreeGuard {
    /// Returns `true` when `workspace` is inside a valid Git working tree with at least one commit.
    #[must_use]
    pub fn is_git_repo(workspace: &Path) -> bool {
        hardened_git_cmd(workspace)
            .args(["rev-parse", "--verify", "HEAD"])
            .output()
            .is_ok_and(|o| o.status.success())
    }

    /// Creates a detached temporary worktree for `workspace` on the repository's own disk,
    /// rooted at `HEAD` with the workspace's uncommitted changes applied.
    ///
    /// Worktrees left behind by processes that no longer exist are removed first.
    pub fn create(workspace: &Path, label: &str) -> Result<Self, SandboxError> {
        let top_out = hardened_git_cmd(workspace)
            .args(["rev-parse", "--show-toplevel"])
            .output()?;
        if !top_out.status.success() {
            let err = String::from_utf8_lossy(&top_out.stderr);
            return Err(SandboxError::Io(std::io::Error::other(format!(
                "git rev-parse --show-toplevel failed: {}",
                err.trim()
            ))));
        }
        let repo_root = PathBuf::from(String::from_utf8_lossy(&top_out.stdout).trim());
        let canonical_ws = fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
        let canonical_top = fs::canonicalize(&repo_root).unwrap_or_else(|_| repo_root.clone());
        let subdir_rel = canonical_ws
            .strip_prefix(&canonical_top)
            .unwrap_or_else(|_| Path::new(""))
            .to_path_buf();

        let home = worktree_home(&repo_root)?;
        sweep_stale_in(&repo_root, &home);

        let safe_label: String = label
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '-'
                }
            })
            .take(24)
            .collect();
        let temporary = tempfile::Builder::new()
            .prefix(&format!("epicradle-wt-{safe_label}-"))
            .tempdir_in(&home)?;
        fs::write(temporary.path().join(OWNER_FILE), owner_record())?;
        let wt_dir = temporary.path().join("checkout");

        let add_out = hardened_git_cmd(&repo_root)
            .args(["worktree", "add", "--detach"])
            .arg(&wt_dir)
            .arg("HEAD")
            .output()?;
        if !add_out.status.success() {
            let err = String::from_utf8_lossy(&add_out.stderr);
            return Err(SandboxError::Io(std::io::Error::other(format!(
                "git worktree add failed: {}",
                err.trim()
            ))));
        }

        let scoped_path = if subdir_rel.as_os_str().is_empty() {
            wt_dir.clone()
        } else {
            epicradle_harness::workspace::confined(&wt_dir, &subdir_rel)?
        };

        // From here on the guard owns the checkout, so an error below removes it again.
        let mut guard = Self {
            repo_root,
            worktree_root: wt_dir,
            path: scoped_path,
            base_tree: None,
            subdir_rel,
            active: true,
            scratch_root: temporary,
        };
        guard.apply_uncommitted_changes(workspace)?;
        Ok(guard)
    }

    /// Copies the workspace's uncommitted changes (edits, deletions and new files that git does
    /// not ignore) into this worktree and remembers them as the starting point for
    /// [`WorktreeGuard::diff_patch`].
    fn apply_uncommitted_changes(&mut self, workspace: &Path) -> Result<(), SandboxError> {
        let status = hardened_git_cmd(workspace)
            .args(["status", "--porcelain", "--untracked-files=all", "--", "."])
            .output()?;
        if !status.status.success() || status.stdout.iter().all(u8::is_ascii_whitespace) {
            return Ok(());
        }
        let scratch = self.scratch_root.path().join("scratch");
        fs::create_dir_all(&scratch)?;
        let id = format!(
            "worktree-{}",
            self.scratch_root
                .path()
                .file_name()
                .map_or_default(|n| n.to_string_lossy().into_owned())
        );
        let tree = crate::checkpoint::capture_git_checkpoint(workspace, &scratch, &id)
            .map_err(|e| uncommitted_error(&e))?
            .ok_or_else(|| uncommitted_error(&"not a git repository"))?
            .tree_oid;
        crate::checkpoint::apply_tree_to_dir(&self.path, &scratch, &tree)
            .map_err(|e| uncommitted_error(&e))?;
        self.base_tree = Some(tree);
        Ok(())
    }

    /// Returns the filesystem path of the isolated worktree checkout (scoped to the workspace subdirectory if applicable).
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Clones the directories listed in the warm cache list (`target`, `node_modules`, ...) from
    /// `source_workspace` into this worktree, in parallel, so the worker does not start with a cold
    /// build. Only a copy-on-write clone is ever made: when the source and the worktree are on
    /// different disks, or the disk cannot clone, nothing is copied and the report says why.
    pub fn clone_warm_caches_cow(&self, source_workspace: &Path) -> WarmCacheReport {
        self.clone_warm_caches_with(source_workspace, &cow_possible)
    }

    /// Like [`WorktreeGuard::clone_warm_caches_cow`], with the clone check supplied by the caller
    /// (`Ok(())` to clone, `Err(reason)` to skip). Used to test the skip path.
    pub fn clone_warm_caches_with(
        &self,
        source_workspace: &Path,
        can_clone: &CloneCheck<'_>,
    ) -> WarmCacheReport {
        clone_warm_caches(source_workspace, &self.path, can_clone)
    }

    /// Removes epiCradle worktrees of `workspace`'s repository whose owning process is gone
    /// (for example after a crash). Worktrees of running processes are left alone. Returns how
    /// many were removed.
    pub fn sweep_stale(workspace: &Path) -> usize {
        let Ok(top) = hardened_git_cmd(workspace)
            .args(["rev-parse", "--show-toplevel"])
            .output()
        else {
            return 0;
        };
        if !top.status.success() {
            return 0;
        }
        let repo_root = PathBuf::from(String::from_utf8_lossy(&top.stdout).trim());
        worktree_home(&repo_root).map_or(0, |home| sweep_stale_in(&repo_root, &home))
    }

    /// Captures what the worker changed (modified, deleted and newly created files) as a unified
    /// diff. The base is the uncommitted state copied in at creation, or `HEAD` when there was none,
    /// so the patch does not repeat changes the workspace already has.
    pub fn diff_patch(&self) -> Result<String, SandboxError> {
        let add_out = hardened_git_cmd(&self.worktree_root)
            .args([
                "add",
                "-A",
                "--",
                ".",
                ":(exclude).cas",
                // Handoff files the chat writes about itself are not the worker's change.
                ":(exclude).epicradle/state",
            ])
            .output()?;
        if !add_out.status.success() {
            let err = String::from_utf8_lossy(&add_out.stderr);
            return Err(SandboxError::Io(std::io::Error::other(format!(
                "git add -A failed: {}",
                err.trim()
            ))));
        }

        let base = self.base_tree.as_deref().unwrap_or("HEAD");
        let mut diff = hardened_git_cmd(&self.worktree_root);
        diff.args(["diff", "--cached", base, "--no-ext-diff"]);
        if self.base_tree.is_some() && !self.subdir_rel.as_os_str().is_empty() {
            // The snapshot only covers the workspace folder; the rest of the repository is not part of it.
            diff.arg("--").arg(&self.subdir_rel);
        }
        let out = diff.output()?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(SandboxError::Io(std::io::Error::other(format!(
                "git diff {base} failed: {}",
                err.trim()
            ))));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Extracts sorted deduplicated relative file paths touched by unified diff headers in `patch_utf8`.
    #[must_use]
    pub fn extract_patch_paths(patch_utf8: &str) -> Vec<String> {
        let mut paths = BTreeSet::new();
        for line in patch_utf8.lines() {
            if let Some(rest) = line
                .strip_prefix("+++ b/")
                .or_else(|| line.strip_prefix("--- a/"))
                && rest != "/dev/null"
                && !rest.trim().is_empty()
            {
                paths.insert(rest.trim().to_owned());
            }
        }
        paths.into_iter().collect()
    }

    fn is_safe_repo_rel_path(rel: &str) -> bool {
        let trimmed = rel.trim();
        if trimmed.is_empty() {
            return false;
        }
        let path = Path::new(trimmed);
        let mut has_normal = false;
        for comp in path.components() {
            match comp {
                Component::Normal(seg) => {
                    if is_git_dir_name(seg) {
                        return false;
                    }
                    has_normal = true;
                }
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

    fn cleanup_empty_parents(path: &Path, stop_at: &Path) {
        let mut cur = path.parent();
        while let Some(dir) = cur {
            if dir == stop_at {
                break;
            }
            if fs::remove_dir(dir).is_err() {
                break;
            }
            cur = dir.parent();
        }
    }

    /// Validates (`git apply --check`) and cleanly applies `patch_utf8` into `workspace` via `git apply`.
    /// Returns the deduplicated relative paths touched, or leaves the workspace untouched on conflict.
    pub fn apply_patch_clean(
        workspace: &Path,
        patch_utf8: &str,
    ) -> Result<Vec<String>, SandboxError> {
        if patch_utf8.trim().is_empty() {
            return Ok(Vec::new());
        }
        let touched = Self::extract_patch_paths(patch_utf8);
        for rel in &touched {
            if !Self::is_safe_repo_rel_path(rel) {
                return Err(unsafe_path(rel));
            }
        }
        let top_out = hardened_git_cmd(workspace)
            .args(["rev-parse", "--show-toplevel"])
            .output()?;
        if !top_out.status.success() {
            let err = String::from_utf8_lossy(&top_out.stderr);
            return Err(SandboxError::Io(std::io::Error::other(format!(
                "git rev-parse --show-toplevel failed: {}",
                err.trim()
            ))));
        }
        let repo_root = PathBuf::from(String::from_utf8_lossy(&top_out.stdout).trim());
        for rel in &touched {
            reject_symlinked_path(&repo_root, rel, false)?;
        }

        let run_git_apply = |extra_args: &[&str]| -> Result<(), SandboxError> {
            let mut cmd = hardened_git_cmd(&repo_root);
            cmd.arg("apply")
                .args(extra_args)
                .args(["--whitespace=nowarn", "-"]);
            let out = output_with_stdin(cmd, patch_utf8.as_bytes())?;
            if !out.status.success() {
                let err = String::from_utf8_lossy(&out.stderr);
                return Err(SandboxError::Io(std::io::Error::other(format!(
                    "patch conflict or cannot apply cleanly: {}",
                    err.trim()
                ))));
            }
            Ok(())
        };

        run_git_apply(&["--check"])?;
        run_git_apply(&[])?;
        Ok(touched)
    }

    /// Validates and applies `patch_utf8` into `workspace`, falling back to isolated 3-way merge
    /// only when clean context matching fails (supporting both committed and uncommitted main
    /// working-tree edits). Leaves workspace and `.git/index` untouched on unresolvable conflict.
    pub fn apply_patch_3way_or_clean(
        workspace: &Path,
        patch_utf8: &str,
    ) -> Result<Vec<String>, SandboxError> {
        if let Ok(touched) = Self::apply_patch_clean(workspace, patch_utf8) {
            return Ok(touched);
        }
        if patch_utf8.trim().is_empty() {
            return Ok(Vec::new());
        }
        let touched = Self::extract_patch_paths(patch_utf8);
        for rel in &touched {
            if !Self::is_safe_repo_rel_path(rel) {
                return Err(SandboxError::Io(std::io::Error::other(format!(
                    "unsafe relative path `{rel}` in patch"
                ))));
            }
        }
        let top_out = hardened_git_cmd(workspace)
            .args(["rev-parse", "--show-toplevel"])
            .output()?;
        if !top_out.status.success() {
            let err = String::from_utf8_lossy(&top_out.stderr);
            return Err(SandboxError::Io(std::io::Error::other(format!(
                "git rev-parse --show-toplevel failed: {}",
                err.trim()
            ))));
        }
        let repo_root = PathBuf::from(String::from_utf8_lossy(&top_out.stdout).trim());
        for rel in &touched {
            reject_symlinked_path(&repo_root, rel, true)?;
        }

        // Test 3-way merge safety inside a temporary worktree before touching main workspace.
        let guard = Self::create(&repo_root, "threeway-probe")?;
        let probe_root = guard.worktree_root.clone();
        // Copy current touched working-tree files into probe worktree and sync its private index
        // so `--3way` works even when main workspace has uncommitted edits.
        for rel in &touched {
            let src = repo_root.join(rel);
            let dst = probe_root.join(rel);
            if src.is_file() {
                if let Some(parent) = dst.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                fs::copy(&src, &dst)?;
                let _ = hardened_git_cmd(&probe_root)
                    .args(["add", "--"])
                    .arg(rel)
                    .output();
            } else {
                if dst.exists() || dst.is_symlink() {
                    let _ = fs::remove_file(&dst);
                }
                let _ = hardened_git_cmd(&probe_root)
                    .args(["rm", "-f", "--ignore-unmatch", "--"])
                    .arg(rel)
                    .output();
            }
        }
        let mut cmd = hardened_git_cmd(&probe_root);
        cmd.args(["apply", "--3way", "--whitespace=nowarn", "-"]);
        let probe_out = output_with_stdin(cmd, patch_utf8.as_bytes())?;
        let unmerged_out = hardened_git_cmd(&probe_root)
            .args(["diff", "--name-only", "--diff-filter=U"])
            .output()?;
        let unmerged = String::from_utf8_lossy(&unmerged_out.stdout)
            .trim()
            .to_owned();

        if !probe_out.status.success() || !unmerged.is_empty() {
            let err = String::from_utf8_lossy(&probe_out.stderr);
            let detail = if unmerged.is_empty() {
                err.trim().to_owned()
            } else {
                format!(
                    "conflicts in: {}",
                    unmerged.lines().collect::<Vec<_>>().join(", ")
                )
            };
            drop(guard);
            return Err(SandboxError::Io(std::io::Error::other(format!(
                "patch conflict (clean and 3-way merge rejected): {detail}"
            ))));
        }

        // Probe succeeded with zero conflicts — copy merged results directly into main workspace
        // without mutating main `.git/index`.
        for rel in &touched {
            let probe_file = probe_root.join(rel);
            let dst_file = repo_root.join(rel);
            // The merge may have created a link in the probe, or the workspace may have gained
            // one since the first check. Never write through either.
            reject_symlinked_path(&repo_root, rel, true)?;
            if fs::symlink_metadata(&probe_file).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(SandboxError::Io(std::io::Error::other(format!(
                    "refusing to merge `{rel}`: the patch makes it a symlink"
                ))));
            }
            if probe_file.is_file() {
                if let Some(parent) = dst_file.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::copy(&probe_file, &dst_file)?;
                if let Ok(meta) = fs::metadata(&probe_file) {
                    let _ = fs::set_permissions(&dst_file, meta.permissions());
                }
            } else if !probe_file.exists() && (dst_file.is_file() || dst_file.is_symlink()) {
                fs::remove_file(&dst_file)?;
                Self::cleanup_empty_parents(&dst_file, &repo_root);
            }
        }
        drop(guard);
        Ok(touched)
    }

    /// Explicitly removes the isolated worktree and deletes its temporary directory.
    pub fn remove(mut self) -> Result<(), SandboxError> {
        self.cleanup_inner()
    }

    fn cleanup_inner(&mut self) -> Result<(), SandboxError> {
        if !self.active {
            return Ok(());
        }
        self.active = false;
        let out = hardened_git_cmd(&self.repo_root)
            .args(["worktree", "remove", "--force"])
            .arg(&self.worktree_root)
            .output();
        let mut problem = match out {
            Ok(o) if o.status.success() => None,
            Ok(o) => Some(format!(
                "git worktree remove failed: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            )),
            Err(e) => Some(format!("git worktree remove could not run: {e}")),
        };
        if problem.is_some() {
            // Fall back to deleting the checkout so the admin entry can be pruned.
            match fs::remove_dir_all(&self.worktree_root) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    let first = problem.take().unwrap_or_default();
                    problem = Some(format!(
                        "{first}; removing {} failed: {e}",
                        self.worktree_root.display()
                    ));
                }
            }
        }
        // Drop admin records of checkouts that no longer exist, including any left by crashes.
        match hardened_git_cmd(&self.repo_root)
            .args(["worktree", "prune"])
            .output()
        {
            Ok(o) if o.status.success() => {}
            Ok(o) => {
                let msg = format!(
                    "git worktree prune failed: {}",
                    String::from_utf8_lossy(&o.stderr).trim()
                );
                problem = Some(problem.map_or_else(|| msg.clone(), |p| format!("{p}; {msg}")));
            }
            Err(e) => {
                let msg = format!("git worktree prune could not run: {e}");
                problem = Some(problem.map_or_else(|| msg.clone(), |p| format!("{p}; {msg}")));
            }
        }
        match problem {
            None => Ok(()),
            Some(msg) => Err(SandboxError::Io(std::io::Error::other(msg))),
        }
    }
}

impl Drop for WorktreeGuard {
    fn drop(&mut self) {
        if let Err(err) = self.cleanup_inner() {
            tracing::warn!(
                worktree = %self.worktree_root.display(),
                "worktree cleanup failed: {err}"
            );
        }
    }
}

/// Persistent Clove-style task worktree (does NOT remove itself on `Drop`),
/// supporting multi-ecosystem `CoW` cache cloning (`clonefile` / `reflink`),
/// dirty checkpoint base trees, and rework turns across `InReview` cycles.
#[derive(Debug)]
pub struct ManagedWorktree {
    repo_root: PathBuf,
    worktree_root: PathBuf,
    path: PathBuf,
    warm_caches: WarmCacheReport,
}

fn managed_metadata(repo: &Path, root: &Path) -> Result<(PathBuf, PathBuf), SandboxError> {
    let reject = || std::io::Error::other("expected a linked worktree of this repository");
    if !root.symlink_metadata()?.is_dir() || !root.join(".git").symlink_metadata()?.is_file() {
        return Err(reject().into());
    }
    let root = root.canonicalize()?;
    if root == repo.canonicalize()? {
        return Err(reject().into());
    }
    let common = hardened_git_cmd(repo)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .output()?;
    if !common.status.success() {
        return Err(reject().into());
    }
    let worktrees = Path::new(
        std::str::from_utf8(&common.stdout)
            .map_err(|_| reject())?
            .trim_end(),
    )
    .join("worktrees")
    .canonicalize()?;
    let dotgit = root.join(".git");
    let link = fs::read_to_string(&dotgit)?;
    let admin = root
        .join(
            link.trim_end()
                .strip_prefix("gitdir: ")
                .ok_or_else(reject)?,
        )
        .canonicalize()?;
    if admin.parent() != Some(worktrees.as_path()) {
        return Err(reject().into());
    }
    let backlink = fs::read_to_string(admin.join("gitdir"))?;
    if admin.join(backlink.trim_end()).canonicalize()? != dotgit {
        return Err(reject().into());
    }
    Ok((root, admin.join("epicradle-managed-v1")))
}

fn verify_managed(repo: &Path, root: &Path) -> Result<PathBuf, SandboxError> {
    let (root, marker) = managed_metadata(repo, root)?;
    if !marker.symlink_metadata().is_ok_and(|m| m.is_file())
        || fs::read(marker)? != root.as_os_str().as_encoded_bytes()
    {
        return Err(std::io::Error::other(
            "missing or mismatched epiCradle worktree ownership record",
        )
        .into());
    }
    Ok(root)
}

impl ManagedWorktree {
    /// Opens an existing worktree at `worktree_root` or provisions a new one rooted at `HEAD`
    /// (plus optional `base_tree_oid`), then CoW-clones untracked dependency/build caches.
    pub fn open_or_create(
        workspace: &Path,
        worktree_root: &Path,
        base_tree_oid: Option<&str>,
        scratch_dir: &Path,
    ) -> Result<Self, SandboxError> {
        let top_out = hardened_git_cmd(workspace)
            .args(["rev-parse", "--show-toplevel"])
            .output()?;
        if !top_out.status.success() {
            let err = String::from_utf8_lossy(&top_out.stderr);
            return Err(SandboxError::Io(std::io::Error::other(format!(
                "git rev-parse --show-toplevel failed: {}",
                err.trim()
            ))));
        }
        let repo_root = PathBuf::from(String::from_utf8_lossy(&top_out.stdout).trim());
        let canon_ws = fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
        let canon_top = fs::canonicalize(&repo_root).unwrap_or_else(|_| repo_root.clone());
        let subdir_rel = canon_ws
            .strip_prefix(&canon_top)
            .unwrap_or_else(|_| Path::new(""))
            .to_path_buf();

        let existing = worktree_root.try_exists()?;
        if existing {
            verify_managed(&repo_root, worktree_root)?;
        } else if worktree_root.symlink_metadata().is_ok() {
            return Err(std::io::Error::other("expected an unused worktree path").into());
        } else {
            if let Some(parent) = worktree_root.parent() {
                fs::create_dir_all(parent)?;
            }
            let add_out = hardened_git_cmd(&repo_root)
                .args(["worktree", "add", "--detach", "--"])
                .arg(std::path::absolute(worktree_root)?)
                .arg("HEAD")
                .output()?;
            if !add_out.status.success() {
                let err = String::from_utf8_lossy(&add_out.stderr);
                return Err(SandboxError::Io(std::io::Error::other(format!(
                    "managed git worktree add failed: {}",
                    err.trim()
                ))));
            }
        }
        let scoped_path = if subdir_rel.as_os_str().is_empty() {
            worktree_root.to_path_buf()
        } else {
            epicradle_harness::workspace::confined(worktree_root, &subdir_rel)?
        };
        if !existing {
            let (physical, marker) = managed_metadata(&repo_root, worktree_root)?;
            if let Some(tree_oid) = base_tree_oid
                && !tree_oid.trim().is_empty()
            {
                crate::checkpoint::apply_tree_to_dir(&scoped_path, scratch_dir, tree_oid)?;
            }
            // Only fully initialized checkouts are eligible for reuse and removal.
            let mut record = fs::File::create_new(marker)?;
            record.write_all(physical.as_os_str().as_encoded_bytes())?;
            record.sync_all()?;
        }

        let warm_caches = clone_warm_caches(workspace, &scoped_path, &cow_possible);
        Ok(Self {
            repo_root,
            worktree_root: worktree_root.to_path_buf(),
            path: scoped_path,
            warm_caches,
        })
    }

    /// Cache directories cloned or skipped when the worktree was opened.
    #[must_use]
    pub const fn warm_cache_report(&self) -> &WarmCacheReport {
        &self.warm_caches
    }

    /// Returns the workspace-scoped path inside this persistent worktree.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the root directory of the git worktree checkout.
    #[must_use]
    pub fn worktree_root(&self) -> &Path {
        &self.worktree_root
    }

    /// Returns the repository root directory owning this persistent worktree.
    #[must_use]
    pub fn repo_root(&self) -> &Path {
        &self.repo_root
    }

    /// Copy-on-write clones heavy untracked dependency and build caches from `source_workspace`
    /// (see [`WorktreeGuard::clone_warm_caches_cow`]). Returns the folders that were cloned.
    pub fn clone_warm_caches_cow(&self, source_workspace: &Path) -> Vec<String> {
        clone_warm_caches(source_workspace, &self.path, &cow_possible).cloned
    }

    /// Captures all modified, deleted, and untracked files in this persistent worktree as a unified diff
    /// against `base_tree_or_ref` (defaults to `"HEAD"`).
    pub fn diff_patch(&self, base_tree_or_ref: Option<&str>) -> Result<String, SandboxError> {
        let base = base_tree_or_ref
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("HEAD");
        let add_out = hardened_git_cmd(&self.worktree_root)
            .args([
                "add",
                "-A",
                "--",
                ".",
                ":(exclude).cas",
                ":(exclude).epicradle/checkpoints",
                // Handoff files the chat writes about itself are not the worker's change.
                ":(exclude).epicradle/state",
            ])
            .output()?;
        if !add_out.status.success() {
            let err = String::from_utf8_lossy(&add_out.stderr);
            return Err(SandboxError::Io(std::io::Error::other(format!(
                "managed worktree git add failed: {}",
                err.trim()
            ))));
        }

        let out = hardened_git_cmd(&self.worktree_root)
            .args(["diff", "--cached", base, "--no-ext-diff"])
            .output()?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(SandboxError::Io(std::io::Error::other(format!(
                "managed worktree git diff {base} failed: {}",
                err.trim()
            ))));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Remove only a verified epiCradle worktree. Git owns deletion and may refuse it.
    pub fn remove_path(workspace: &Path, worktree_root: &Path) -> Result<(), SandboxError> {
        if !worktree_root.try_exists()? {
            return Ok(());
        }
        let root = verify_managed(workspace, worktree_root)?;
        let out = hardened_git_cmd(workspace)
            .args(["worktree", "remove", "--force", "--"])
            .arg(root)
            .output()?;
        if !out.status.success() {
            return Err(std::io::Error::other(format!(
                "managed worktree remove failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ))
            .into());
        }
        Ok(())
    }
}

/// Directories that are expensive to rebuild and not part of the repository.
const WARM_CACHE_DIRS: &[&str] = &[
    "target",
    "node_modules",
    ".venv",
    "venv",
    ".next",
    ".turbo",
    ".nuxt",
    "dist",
    "build",
    ".gradle",
];

/// Decides whether `source` can be cloned (not copied) into the workspace folder `dest_ws`:
/// `Ok(())` to clone, `Err(reason in plain words)` to skip.
pub type CloneCheck<'a> = dyn Fn(&Path, &Path) -> Result<(), String> + Sync + 'a;

/// What [`WorktreeGuard::clone_warm_caches_cow`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WarmCacheReport {
    /// Folders that were cloned.
    pub cloned: Vec<String>,
    /// Why one or more cache directories could not be cloned.
    pub skipped: Option<String>,
}

/// True when `a` and `b` are on the same disk (device).
fn same_device(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        matches!((fs::metadata(a), fs::metadata(b)), (Ok(x), Ok(y)) if x.dev() == y.dev())
    }
    #[cfg(not(unix))]
    {
        let _ = (a, b);
        false
    }
}

/// The real clone check: same disk, and a disk that can clone files.
fn cow_possible(source: &Path, dest_ws: &Path) -> Result<(), String> {
    if !same_device(source, dest_ws) {
        return Err(format!(
            "`{}` and the worktree are on different disks, and a copy would be slow and large",
            source.display()
        ));
    }
    #[cfg(target_os = "macos")]
    {
        // `cp -c` quietly copies when the disk is not APFS, so check first.
        let on_apfs = epicradle_types::process::std_command("df")
            .args(["-T", "apfs", "--"])
            .arg(source)
            .output()
            .is_ok_and(|o| {
                o.status.success() && String::from_utf8_lossy(&o.stdout).lines().count() >= 2
            });
        if !on_apfs {
            return Err("the disk is not APFS, so files cannot be cloned".into());
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    return Err("copy-on-write clones are not supported on this system".into());
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    Ok(())
}

/// Clones one directory with the system `cp`; never falls back to a byte copy.
fn cow_copy_dir(src: &Path, dst: &Path) -> bool {
    // A failed recursive clone may leave a partial directory. Stage into a
    // private sibling so cleanup is limited to files this operation owns.
    let Some(parent) = dst.parent() else {
        return false;
    };
    let Ok(stage) = tempfile::tempdir_in(parent) else {
        return false;
    };
    let staged = stage.path().join("cache");
    #[cfg(target_os = "macos")]
    let status = epicradle_types::process::std_command("cp")
        .args(["-c", "-R"])
        .arg(src)
        .arg(&staged)
        .stderr(Stdio::null())
        .status();

    #[cfg(target_os = "linux")]
    let status = epicradle_types::process::std_command("cp")
        .args(["--reflink=always", "-R"])
        .arg(src)
        .arg(&staged)
        .stderr(Stdio::null())
        .status();

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let status: std::io::Result<std::process::ExitStatus> = Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "unsupported OS",
    ));

    status.is_ok_and(|o| o.success())
        && fs::symlink_metadata(&staged).is_ok_and(|m| m.is_dir())
        && fs::symlink_metadata(dst).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        && fs::rename(staged, dst).is_ok()
}

/// Clones the warm cache folders of `source_workspace` into `dest_ws`, one thread per folder.
fn clone_warm_caches(
    source_workspace: &Path,
    dest_ws: &Path,
    can_clone: &CloneCheck<'_>,
) -> WarmCacheReport {
    let mut report = WarmCacheReport::default();
    let mut jobs = Vec::new();
    for dir_name in WARM_CACHE_DIRS {
        let src = source_workspace.join(dir_name);
        let dst = dest_ws.join(dir_name);
        if !src.symlink_metadata().is_ok_and(|meta| meta.is_dir()) || dst.symlink_metadata().is_ok()
        {
            continue;
        }
        // Skip tracked directories so git diffs never pollute with vendor/build edits.
        let is_tracked = hardened_git_cmd(source_workspace)
            .args(["ls-files", "--error-unmatch", dir_name])
            .output()
            .is_ok_and(|o| o.status.success());
        if is_tracked {
            continue;
        }
        if let Err(reason) = can_clone(&src, dest_ws) {
            let note = format!(
                "Build caches were not copied into the worktree: {reason}. The worker builds from scratch."
            );
            tracing::info!("{note}");
            report.skipped = Some(note);
            return report;
        }
        jobs.push((*dir_name, src, dst));
    }
    let done: Vec<Option<&str>> = std::thread::scope(|scope| {
        let handles: Vec<_> = jobs
            .iter()
            .map(|(name, src, dst)| scope.spawn(|| cow_copy_dir(src, dst).then_some(*name)))
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().ok().flatten())
            .collect()
    });
    let mut skipped = Vec::new();
    for ((name, _, _), cloned) in jobs.iter().zip(done) {
        if cloned.is_some() {
            report.cloned.push((*name).to_owned());
        } else {
            skipped.push(*name);
        }
    }
    if !skipped.is_empty() {
        let folders = skipped.join(", ");
        let note = format!(
            "Copy-on-write cloning failed for {folders}. The worker will rebuild those caches from scratch."
        );
        tracing::info!("{note}");
        report.skipped = Some(note);
    }
    report
}

fn uncommitted_error(err: &dyn std::fmt::Display) -> SandboxError {
    SandboxError::Io(std::io::Error::other(format!(
        "could not copy your uncommitted changes into the worktree: {err}"
    )))
}

/// Returns (creating it if needed) the folder for epiCradle worktrees under the repository's git
/// common directory.
fn worktree_home(repo_root: &Path) -> Result<PathBuf, SandboxError> {
    let out = hardened_git_cmd(repo_root)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .output()?;
    if !out.status.success() {
        return Err(SandboxError::Io(std::io::Error::other(format!(
            "git rev-parse --git-common-dir failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))));
    }
    let common = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    let home = common.join(WORKTREE_HOME);
    fs::create_dir_all(&home)?;
    Ok(home)
}

fn owner_record() -> String {
    format!("{}\n", std::process::id())
}

/// Only a confirmed missing owner permits cleanup. Reused process numbers
/// delay collection until that process exits. Older records may contain a
/// second line from ps, which varies with the locale and time zone.
fn owner_gone(record: &str) -> bool {
    let Some(pid) = record
        .lines()
        .next()
        .and_then(|l| l.trim().parse::<u32>().ok())
    else {
        return false;
    };
    #[cfg(unix)]
    {
        let Ok(raw) = i32::try_from(pid) else {
            // Unix process IDs fit in a signed pid_t.
            return true;
        };
        rustix::process::Pid::from_raw(raw).is_some_and(|id| {
            rustix::process::test_kill_process(id) == Err(rustix::io::Errno::SRCH)
        })
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

/// Removes worktree folders in `home` whose owner process is gone. Only folders epiCradle made
/// (named `epicradle-wt-*`) are touched. Returns how many were removed.
fn sweep_stale_in(repo_root: &Path, home: &Path) -> usize {
    let Ok(entries) = fs::read_dir(home) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let dir = entry.path();
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("epicradle-wt-")
            || !entry.file_type().is_ok_and(|kind| kind.is_dir())
        {
            continue;
        }
        let stale = match fs::read_to_string(dir.join(OWNER_FILE)) {
            Ok(record) => owner_gone(&record),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => entry
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|t| t.elapsed().is_ok_and(|age| age > UNOWNED_GRACE)),
            Err(_) => false,
        };
        if !stale {
            continue;
        }
        let checkout = dir.join("checkout");
        if checkout.is_symlink() {
            continue;
        }
        if checkout.exists()
            && !hardened_git_cmd(repo_root)
                .args(["worktree", "remove", "--force", "--"])
                .arg(&checkout)
                .output()
                .is_ok_and(|out| out.status.success())
            && fs::remove_dir(&checkout).is_err()
        {
            // Git may have refused a locked worktree. Preserve anything
            // nonempty instead of unconditionally deleting it below.
            continue;
        }
        if fs::remove_dir_all(&dir).is_ok() {
            removed += 1;
            tracing::info!(worktree = %dir.display(), "removed a worktree left by a stopped epiCradle process");
        }
    }
    if removed > 0 {
        let _ = hardened_git_cmd(repo_root)
            .args(["worktree", "prune"])
            .output();
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let out = hardened_git_cmd(dir).args(args).output().expect("git cmd");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn apply_patch_clean_lands_worktree_diff_and_rejects_conflicts() {
        let temporary = tempfile::tempdir().unwrap();
        let dir = temporary.path().to_path_buf();

        git(&dir, &["init"]);
        git(&dir, &["config", "user.email", "test@epicradle.local"]);
        git(&dir, &["config", "user.name", "epiCradle Test"]);
        fs::write(dir.join("lib.rs"), "pub fn val() -> i32 { 1 }\n").unwrap();
        git(&dir, &["add", "lib.rs"]);
        git(&dir, &["commit", "-m", "init"]);

        let patch = {
            let wt = WorktreeGuard::create(&dir, "task-1").unwrap();
            fs::write(wt.path().join("lib.rs"), "pub fn val() -> i32 { 42 }\n").unwrap();
            fs::write(wt.path().join("extra.txt"), "created in worktree\n").unwrap();
            wt.diff_patch().unwrap()
        };

        // Main workspace still has original content after WorktreeGuard drops.
        assert_eq!(
            fs::read_to_string(dir.join("lib.rs")).unwrap(),
            "pub fn val() -> i32 { 1 }\n"
        );
        assert!(!dir.join("extra.txt").exists());

        let touched = WorktreeGuard::apply_patch_clean(&dir, &patch).unwrap();
        assert_eq!(touched, vec!["extra.txt".to_owned(), "lib.rs".to_owned()]);
        assert_eq!(
            fs::read_to_string(dir.join("lib.rs")).unwrap(),
            "pub fn val() -> i32 { 42 }\n"
        );
        assert_eq!(
            fs::read_to_string(dir.join("extra.txt")).unwrap(),
            "created in worktree\n"
        );

        // Conflicting second apply fails --check and leaves files intact.
        let err = WorktreeGuard::apply_patch_clean(&dir, &patch).unwrap_err();
        assert!(err.to_string().contains("conflict") || err.to_string().contains("cannot apply"));
        assert_eq!(
            fs::read_to_string(dir.join("lib.rs")).unwrap(),
            "pub fn val() -> i32 { 42 }\n"
        );
    }
}
