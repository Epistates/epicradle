//! Sub-second shadow-index Git checkpoints and lossless restoration without touching `HEAD` or `.git/index`.

use epicradle_harness::workspace::{FileBatch, confined};
use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Seek as _, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::runner::SandboxError;
use crate::worktree::hardened_git_cmd;

const MAX_DIFF_PREVIEW_CHARS: usize = 12_000;
const MAX_CHECKPOINT_REFS_RETAINED: usize = 200;

fn prune_checkpoint_refs(repo_root: &Path, newest: &str, max_refs: usize) {
    let Ok(out) = hardened_git_cmd(repo_root)
        .args([
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname)",
            "refs/epicradle/checkpoints",
        ])
        .output()
    else {
        return;
    };
    if !out.status.success() {
        return;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    for old_ref in stdout
        .lines()
        .map(str::trim)
        .filter(|s| s.starts_with("refs/epicradle/checkpoints/"))
        // Commit times have second resolution. A tie must never evict the
        // checkpoint that we are about to hand back to the caller.
        .filter(|s| *s != newest)
        .skip(max_refs.saturating_sub(1))
    {
        let _ = hardened_git_cmd(repo_root)
            .args(["update-ref", "-d", old_ref])
            .output();
    }
}

/// Git tree checkpoint metadata captured using an isolated shadow `GIT_INDEX_FILE`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitTreeCheckpoint {
    /// Git tree object ID capturing tracked + untracked non-ignored files.
    pub tree_oid: String,
    /// Optional `HEAD` commit hash at capture time (`None` on unborn repos).
    pub base_head: Option<String>,
    /// Private pin ref (`refs/epicradle/checkpoints/<id>`) protecting the tree from `git gc`.
    pub ref_name: Option<String>,
}

// Git needs a non-existent index file. Reserve a private directory instead
// of clearing predictable file names in a potentially shared scratch area.
struct TempIndexGuard(tempfile::TempDir);

impl TempIndexGuard {
    fn new(scratch_dir: &Path) -> Result<Self, SandboxError> {
        fs::create_dir_all(scratch_dir)?;
        Ok(Self(tempfile::tempdir_in(scratch_dir.canonicalize()?)?))
    }

    fn path(&self) -> PathBuf {
        self.0.path().join("index")
    }
}

fn sanitize_ref_component(raw: &str) -> String {
    let safe: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(48)
        .collect();
    if safe.is_empty() {
        "cp".to_owned()
    } else {
        safe
    }
}

fn clip_utf8(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max_chars).collect();
    out.push_str("\n...[diff truncated]");
    out
}

fn resolve_repo_and_subdir(workspace: &Path) -> Result<Option<(PathBuf, PathBuf)>, SandboxError> {
    if !workspace.exists() {
        return Ok(None);
    }
    // The Git child inherits no GIT_DIR or GIT_WORK_TREE. A working tree,
    // including a linked checkout, has a .git directory or file somewhere
    // above the physical path. Recheck every time so git init takes effect.
    let canon_ws = fs::canonicalize(workspace)?;
    if canon_ws.ancestors().all(|dir| {
        fs::symlink_metadata(dir.join(".git")).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
    }) {
        return Ok(None);
    }
    let out = hardened_git_cmd(workspace)
        .args(["rev-parse", "--show-toplevel"])
        .output()?;
    if !out.status.success() {
        return Ok(None);
    }
    let top_raw = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if top_raw.is_empty() {
        return Ok(None);
    }
    let repo_root = PathBuf::from(&top_raw);
    let canon_top = fs::canonicalize(&repo_root)?;
    let subdir_rel = canon_ws
        .strip_prefix(&canon_top)
        .map_err(|_| io::Error::other("workspace outside Git root"))?
        .to_path_buf();
    Ok(Some((repo_root, subdir_rel)))
}

fn add_pathspecs(subdir_rel: &Path) -> Vec<String> {
    if subdir_rel.as_os_str().is_empty() {
        vec![
            ".".to_owned(),
            ":(exclude).cas".to_owned(),
            ":(exclude).epicradle/checkpoints".to_owned(),
            ":(exclude).epicradle/state".to_owned(),
        ]
    } else {
        let sub = subdir_rel.to_string_lossy().replace('\\', "/");
        vec![
            sub.clone(),
            format!(":(exclude){sub}/.cas"),
            format!(":(exclude){sub}/.epicradle/checkpoints"),
            format!(":(exclude){sub}/.epicradle/state"),
        ]
    }
}

fn write_shadow_tree(
    repo_root: &Path,
    subdir_rel: &Path,
    scratch_dir: &Path,
) -> Result<String, SandboxError> {
    let idx = TempIndexGuard::new(scratch_dir)?;
    let pathspecs = add_pathspecs(subdir_rel);
    let mut add_cmd = hardened_git_cmd(repo_root);
    add_cmd
        .env("GIT_INDEX_FILE", idx.path())
        .args(["add", "-A", "--"]);
    for spec in &pathspecs {
        add_cmd.arg(spec);
    }
    let add_out = add_cmd.output()?;
    if !add_out.status.success() {
        let err = String::from_utf8_lossy(&add_out.stderr);
        return Err(SandboxError::Io(std::io::Error::other(format!(
            "shadow git add failed: {}",
            err.trim()
        ))));
    }

    let tree_out = hardened_git_cmd(repo_root)
        .env("GIT_INDEX_FILE", idx.path())
        .arg("write-tree")
        .output()?;
    if !tree_out.status.success() {
        let err = String::from_utf8_lossy(&tree_out.stderr);
        return Err(SandboxError::Io(std::io::Error::other(format!(
            "shadow git write-tree failed: {}",
            err.trim()
        ))));
    }
    Ok(String::from_utf8_lossy(&tree_out.stdout).trim().to_owned())
}

fn validate_tree_id(oid: &str) -> io::Result<()> {
    if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::other("expected a Git tree object ID"));
    }
    Ok(())
}

fn ls_tree_files(repo_root: &Path, tree_oid: &str) -> Result<BTreeSet<String>, SandboxError> {
    let out = hardened_git_cmd(repo_root)
        .args(["ls-tree", "-r", "--name-only", "-z", tree_oid])
        .output()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(SandboxError::Io(std::io::Error::other(format!(
            "git ls-tree failed for {tree_oid}: {}",
            err.trim()
        ))));
    }
    let mut files = BTreeSet::new();
    for chunk in out.stdout.split(|&b| b == 0) {
        if !chunk.is_empty() {
            files.insert(
                std::str::from_utf8(chunk)
                    .map_err(io::Error::other)?
                    .to_owned(),
            );
        }
    }
    Ok(files)
}

fn to_workspace_rel(repo_rel: &str, subdir_rel: &Path) -> String {
    if subdir_rel.as_os_str().is_empty() {
        return repo_rel.to_owned();
    }
    let sub = subdir_rel.to_string_lossy().replace('\\', "/");
    let prefix = format!("{}/", sub.trim_end_matches('/'));
    repo_rel
        .strip_prefix(&prefix)
        .unwrap_or(repo_rel)
        .to_owned()
}

fn is_protected_rel(repo_rel: &str) -> bool {
    repo_rel == ".git"
        || repo_rel.starts_with(".git/")
        || repo_rel == ".cas"
        || repo_rel.starts_with(".cas/")
        || repo_rel.contains("/.cas/")
        || repo_rel == ".epicradle/checkpoints"
        || repo_rel.starts_with(".epicradle/checkpoints/")
}

/// Captures a shadow-index Git tree checkpoint for `workspace` without mutating `.git/index` or `HEAD`.
/// Returns `Ok(None)` when `workspace` is not inside a Git repository.
pub fn capture_git_checkpoint(
    workspace: &Path,
    scratch_dir: &Path,
    checkpoint_id: &str,
) -> Result<Option<GitTreeCheckpoint>, SandboxError> {
    epicradle_harness::workspace::recover_pending(workspace)?;
    let Some((repo_root, subdir_rel)) = resolve_repo_and_subdir(workspace)? else {
        return Ok(None);
    };

    let base_head = hardened_git_cmd(&repo_root)
        .args(["rev-parse", "--verify", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|s| !s.is_empty());

    let tree_oid = write_shadow_tree(&repo_root, &subdir_rel, scratch_dir)?;

    let ref_name = {
        let safe_id = sanitize_ref_component(checkpoint_id);
        let candidate_ref = format!("refs/epicradle/checkpoints/{safe_id}");
        let commit_out = hardened_git_cmd(&repo_root)
            .env("GIT_AUTHOR_NAME", "epiCradle")
            .env("GIT_AUTHOR_EMAIL", "epicradle@local")
            .env("GIT_COMMITTER_NAME", "epiCradle")
            .env("GIT_COMMITTER_EMAIL", "epicradle@local")
            .args(["commit-tree", &tree_oid, "-m"])
            .arg(format!("epicradle checkpoint {safe_id}"))
            .output();
        match commit_out {
            Ok(co) if co.status.success() => {
                let commit_oid = String::from_utf8_lossy(&co.stdout).trim().to_owned();
                let ref_ok = !commit_oid.is_empty()
                    && hardened_git_cmd(&repo_root)
                        .args(["update-ref", &candidate_ref, &commit_oid])
                        .output()
                        .is_ok_and(|u| u.status.success());
                if ref_ok {
                    prune_checkpoint_refs(&repo_root, &candidate_ref, MAX_CHECKPOINT_REFS_RETAINED);
                }
                ref_ok.then_some(candidate_ref)
            }
            _ => None,
        }
    };

    Ok(Some(GitTreeCheckpoint {
        tree_oid,
        base_head,
        ref_name,
    }))
}

/// Computes changed workspace-relative paths, `--stat` summary, and clipped unified diff between `tree_oid`
/// and the current working directory.
pub fn diff_git_checkpoint(
    workspace: &Path,
    scratch_dir: &Path,
    tree_oid: &str,
) -> Result<(Vec<String>, String, String), SandboxError> {
    epicradle_harness::workspace::recover_pending(workspace)?;
    let Some((repo_root, subdir_rel)) = resolve_repo_and_subdir(workspace)? else {
        return Err(SandboxError::Io(std::io::Error::other(
            "workspace is not a git repository",
        )));
    };
    validate_tree_id(tree_oid)?;
    let now_oid = write_shadow_tree(&repo_root, &subdir_rel, scratch_dir)?;
    if now_oid == tree_oid {
        return Ok((
            Vec::new(),
            "No code changes since checkpoint.".to_owned(),
            String::new(),
        ));
    }

    let paths = add_pathspecs(&subdir_rel);
    let names_out = hardened_git_cmd(&repo_root)
        .args([
            "diff",
            "--no-renames",
            "--name-only",
            "-z",
            tree_oid,
            &now_oid,
        ])
        .arg("--")
        .args(&paths)
        .output()?;
    if !names_out.status.success() {
        let err = String::from_utf8_lossy(&names_out.stderr);
        return Err(SandboxError::Io(std::io::Error::other(format!(
            "git diff --name-only failed: {}",
            err.trim()
        ))));
    }
    let mut changed = Vec::new();
    for chunk in names_out.stdout.split(|&b| b == 0) {
        if !chunk.is_empty() {
            let repo_rel = String::from_utf8_lossy(chunk);
            changed.push(to_workspace_rel(&repo_rel, &subdir_rel));
        }
    }
    changed.sort();

    let stat_out = hardened_git_cmd(&repo_root)
        .args(["diff", "--stat", tree_oid, &now_oid, "--"])
        .args(&paths)
        .output()?;
    let stat_text = String::from_utf8_lossy(&stat_out.stdout);
    let summary = stat_text
        .lines()
        .last()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(
            || format!("{} file(s) changed", changed.len()),
            ToOwned::to_owned,
        );

    let diff_out = hardened_git_cmd(&repo_root)
        .args(["diff", "--no-ext-diff", tree_oid, &now_oid, "--"])
        .args(&paths)
        .output()?;
    let diff_preview = clip_utf8(
        &String::from_utf8_lossy(&diff_out.stdout),
        MAX_DIFF_PREVIEW_CHARS,
    );

    Ok((changed, summary, diff_preview))
}

/// Restores `workspace` to the exact non-ignored state stored in `tree_oid` without touching `.git/index` or `HEAD`.
pub fn restore_git_checkpoint(
    workspace: &Path,
    scratch_dir: &Path,
    tree_oid: &str,
) -> Result<Vec<String>, SandboxError> {
    epicradle_harness::workspace::recover_pending(workspace)?;
    let Some((repo_root, subdir_rel)) = resolve_repo_and_subdir(workspace)? else {
        return Err(SandboxError::Io(std::io::Error::other(
            "workspace is not a git repository",
        )));
    };
    validate_tree_id(tree_oid)?;
    let check = hardened_git_cmd(&repo_root)
        .args(["cat-file", "-t", tree_oid])
        .output()?;
    if !check.status.success() || String::from_utf8_lossy(&check.stdout).trim() != "tree" {
        return Err(SandboxError::Io(std::io::Error::other(format!(
            "invalid git checkpoint tree `{tree_oid}`"
        ))));
    }

    let now_oid = write_shadow_tree(&repo_root, &subdir_rel, scratch_dir)?;
    if now_oid == tree_oid {
        return Ok(Vec::new());
    }

    let now_files = ls_tree_files(&repo_root, &now_oid)?;
    let target_files = ls_tree_files(&repo_root, tree_oid)?;

    let diff_out = hardened_git_cmd(&repo_root)
        .args([
            "diff",
            "--no-renames",
            "--name-only",
            "-z",
            tree_oid,
            &now_oid,
        ])
        .output()?;
    if !diff_out.status.success() {
        return Err(io::Error::other("Git restore diff failed").into());
    }
    let mut touched = BTreeSet::new();
    let mut wanted = tempfile::tempfile_in(scratch_dir)?;
    let materialized = tempfile::tempdir_in(scratch_dir)?;
    for chunk in diff_out.stdout.split(|&b| b == 0).filter(|s| !s.is_empty()) {
        let repo_rel = std::str::from_utf8(chunk).map_err(io::Error::other)?;
        let rel = Path::new(repo_rel)
            .strip_prefix(&subdir_rel)
            .map_err(|_| io::Error::other("checkpoint path outside workspace"))?;
        let name = rel
            .to_str()
            .ok_or_else(|| io::Error::other("invalid checkpoint path"))?;
        // A checkpoint from an older build may contain other sessions'
        // handoffs or task output. Never rewind those files.
        if rel.starts_with(".epicradle/state") {
            continue;
        }
        if is_protected_rel(name) {
            return Err(io::Error::other("protected checkpoint path").into());
        }
        let dest = confined(workspace, rel)?;
        if target_files.contains(repo_rel) {
            if !now_files.contains(repo_rel) && dest.try_exists()? {
                return Err(io::Error::other("refusing to overwrite an ignored file").into());
            }
            wanted.write_all(chunk)?;
            wanted.write_all(&[0])?;
        }
        touched.insert(name.to_owned());
    }
    // Resolve all target blobs before the first mutation. The temporary index
    // and checkout prefix keep both the real index and working files untouched.
    wanted.rewind()?;
    materialize_files(
        &repo_root,
        scratch_dir,
        tree_oid,
        materialized.path(),
        wanted,
    )?;
    let mut batch = FileBatch::new(workspace)?;
    for name in &touched {
        let rel = Path::new(name);
        let repo_rel = subdir_rel.join(rel);
        if target_files.contains(
            repo_rel
                .to_str()
                .ok_or_else(|| io::Error::other("invalid Git path"))?,
        ) {
            let source = confined(materialized.path(), &repo_rel)?;
            batch.stage_file(rel, &source)?;
        } else {
            batch.stage(rel, None)?;
        }
    }
    batch.commit()?;
    Ok(touched.into_iter().collect())
}

/// Applies a checkpoint to a fresh worktree with the same safeguards as restore.
pub fn apply_tree_to_dir(
    target_dir: &Path,
    scratch_dir: &Path,
    tree_oid: &str,
) -> Result<(), SandboxError> {
    restore_git_checkpoint(target_dir, scratch_dir, tree_oid).map(|_| ())
}

fn materialize_files(
    repo_root: &Path,
    scratch_dir: &Path,
    tree_oid: &str,
    destination: &Path,
    wanted: fs::File,
) -> Result<(), SandboxError> {
    let idx = TempIndexGuard::new(scratch_dir)?;
    let read_out = hardened_git_cmd(repo_root)
        .env("GIT_INDEX_FILE", idx.path())
        .args(["read-tree", tree_oid])
        .output()?;
    if !read_out.status.success() {
        let err = String::from_utf8_lossy(&read_out.stderr);
        return Err(SandboxError::Io(std::io::Error::other(format!(
            "shadow git read-tree failed: {}",
            err.trim()
        ))));
    }

    let co_out = hardened_git_cmd(repo_root)
        .env("GIT_INDEX_FILE", idx.path())
        .args(["checkout-index", "-z", "--stdin"])
        .arg(format!(
            "--prefix={}/",
            destination.canonicalize()?.display()
        ))
        .stdin(wanted)
        .output()?;
    if !co_out.status.success() {
        let err = String::from_utf8_lossy(&co_out.stderr);
        return Err(SandboxError::Io(std::io::Error::other(format!(
            "shadow git checkout-index failed: {}",
            err.trim()
        ))));
    }
    Ok(())
}

#[test]
fn tied_checkpoint_times_keep_the_new_ref() {
    let repo = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let out = hardened_git_cmd(repo.path()).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q"]);
    let name = capture_git_checkpoint(repo.path(), scratch.path(), "zzz")
        .unwrap()
        .unwrap()
        .ref_name
        .unwrap();
    git(&["update-ref", "refs/epicradle/checkpoints/aaa", &name]);
    prune_checkpoint_refs(repo.path(), &name, 1);
    assert_eq!(
        git(&[
            "for-each-ref",
            "--format=%(refname)",
            "refs/epicradle/checkpoints"
        ]),
        name
    );
}
