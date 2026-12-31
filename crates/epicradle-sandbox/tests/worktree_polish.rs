#![allow(clippy::disallowed_methods)] // tests may spawn helper programs directly
//! Isolated worktrees: location, uncommitted changes, cache cloning and leftovers.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use epicradle_sandbox::WorktreeGuard;

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q"]);
    git(p, &["config", "user.email", "t@example.com"]);
    git(p, &["config", "user.name", "t"]);
    fs::write(p.join(".gitignore"), ".env\ntarget/\n").unwrap();
    fs::write(p.join("a.txt"), "one\n").unwrap();
    fs::write(p.join("gone.txt"), "to delete\n").unwrap();
    fs::create_dir(p.join("sub")).unwrap();
    fs::write(p.join("sub/b.txt"), "bee\n").unwrap();
    git(
        p,
        &["add", "-f", ".gitignore", "a.txt", "gone.txt", "sub/b.txt"],
    );
    git(p, &["commit", "-q", "-m", "init"]);
    dir
}

fn common_dir(repo: &Path) -> PathBuf {
    PathBuf::from(
        git(
            repo,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )
        .trim(),
    )
}

#[cfg(unix)]
fn device(p: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt as _;
    fs::metadata(p).unwrap().dev()
}

#[test]
fn worktree_is_created_inside_the_repository_on_its_device() {
    let repo = repo();
    let wt = WorktreeGuard::create(repo.path(), "w").unwrap();
    let home = fs::canonicalize(common_dir(repo.path()).join("epicradle-worktrees")).unwrap();
    let path = fs::canonicalize(wt.path()).unwrap();
    assert!(path.starts_with(&home), "{path:?} not under {home:?}");
    #[cfg(unix)]
    assert_eq!(device(wt.path()), device(repo.path()));
    drop(wt);
    assert_eq!(
        fs::read_dir(&home).unwrap().count(),
        0,
        "folder removed on drop"
    );
}

#[test]
fn uncommitted_changes_are_copied_but_ignored_files_are_not() {
    let repo = repo();
    let p = repo.path();
    fs::write(p.join("a.txt"), "one edited\n").unwrap();
    fs::write(p.join("new.txt"), "untracked\n").unwrap();
    fs::remove_file(p.join("gone.txt")).unwrap();
    fs::write(p.join(".env"), "SECRET=1\n").unwrap();

    let wt = WorktreeGuard::create(p, "w").unwrap();
    assert_eq!(
        fs::read_to_string(wt.path().join("a.txt")).unwrap(),
        "one edited\n"
    );
    assert_eq!(
        fs::read_to_string(wt.path().join("new.txt")).unwrap(),
        "untracked\n"
    );
    assert!(!wt.path().join("gone.txt").exists());
    assert!(
        !wt.path().join(".env").exists(),
        "ignored files must not be copied"
    );

    // Nothing the worker did yet: the patch is empty even though the workspace is dirty.
    assert_eq!(wt.diff_patch().unwrap().trim(), "");
    fs::write(wt.path().join("a.txt"), "one edited twice\n").unwrap();
    let patch = wt.diff_patch().unwrap();
    assert!(patch.contains("+one edited twice"), "{patch}");
    assert!(!patch.contains("new.txt"), "{patch}");
    // The workspace itself is untouched, and the patch lands on top of its uncommitted edit.
    let landed = WorktreeGuard::apply_patch_clean(p, &patch).unwrap();
    assert_eq!(landed, vec!["a.txt".to_owned()]);
    assert_eq!(
        fs::read_to_string(p.join("a.txt")).unwrap(),
        "one edited twice\n"
    );
}

#[test]
fn a_clean_workspace_starts_from_head() {
    let repo = repo();
    let wt = WorktreeGuard::create(repo.path(), "w").unwrap();
    assert_eq!(
        fs::read_to_string(wt.path().join("a.txt")).unwrap(),
        "one\n"
    );
    assert_eq!(wt.diff_patch().unwrap().trim(), "");
}

#[test]
fn uncommitted_changes_in_a_subfolder_workspace_are_copied() {
    let repo = repo();
    let sub = repo.path().join("sub");
    fs::write(sub.join("b.txt"), "bee edited\n").unwrap();
    let wt = WorktreeGuard::create(&sub, "w").unwrap();
    assert_eq!(
        fs::read_to_string(wt.path().join("b.txt")).unwrap(),
        "bee edited\n"
    );
    assert_eq!(wt.diff_patch().unwrap().trim(), "");
    fs::write(wt.path().join("c.txt"), "new\n").unwrap();
    let patch = wt.diff_patch().unwrap();
    assert!(
        patch.contains("sub/c.txt") && !patch.contains("b.txt"),
        "{patch}"
    );
}

#[test]
fn a_clone_that_is_not_possible_is_skipped_and_reported() {
    let repo = repo();
    fs::create_dir(repo.path().join("target")).unwrap();
    fs::write(repo.path().join("target/artifact"), "x").unwrap();
    let wt = WorktreeGuard::create(repo.path(), "w").unwrap();

    let report = wt.clone_warm_caches_with(repo.path(), &|_, _| {
        Err("the folders are on different disks".to_owned())
    });
    assert_eq!(report.cloned.len(), 0);
    let note = report.skipped.expect("skip is reported");
    assert!(
        note.contains("different disks") && note.contains("from scratch"),
        "{note}"
    );
    assert!(!wt.path().join("target").exists(), "nothing may be copied");
}

#[test]
fn the_real_check_clones_or_skips_but_never_copies_bytes() {
    let repo = repo();
    fs::create_dir(repo.path().join("target")).unwrap();
    fs::write(repo.path().join("target/artifact"), "x").unwrap();
    let wt = WorktreeGuard::create(repo.path(), "w").unwrap();
    let report = wt.clone_warm_caches_cow(repo.path());
    if report.cloned == ["target"] {
        assert_eq!(
            fs::read_to_string(wt.path().join("target/artifact")).unwrap(),
            "x"
        );
    } else {
        assert!(report.skipped.is_some() || !wt.path().join("target").exists());
        assert!(!wt.path().join("target").exists());
    }
}

#[test]
fn worktrees_left_by_dead_processes_are_removed_and_live_ones_kept() {
    let repo = repo();
    let p = repo.path();
    let live = WorktreeGuard::create(p, "live").unwrap();
    let home = common_dir(p).join("epicradle-worktrees");

    // A leftover from a process that no longer exists.
    let stale = home.join("epicradle-wt-crashed-abc123");
    fs::create_dir_all(&stale).unwrap();
    fs::write(stale.join("owner"), "4000000000\nlong ago\n").unwrap();
    git(
        p,
        &[
            "worktree",
            "add",
            "--detach",
            stale.join("checkout").to_str().unwrap(),
            "HEAD",
        ],
    );
    // A folder epiCradle did not make is never touched.
    let foreign = home.join("keep-me");
    fs::create_dir_all(&foreign).unwrap();

    assert_eq!(WorktreeGuard::sweep_stale(p), 1);
    assert!(!stale.exists());
    assert!(foreign.exists());
    assert!(
        live.path().exists(),
        "a worktree of a running process stays"
    );
    let listing = git(p, &["worktree", "list", "--porcelain"]);
    assert!(!listing.contains("crashed"), "{listing}");

    // Creating a new worktree also sweeps.
    let stale2 = home.join("epicradle-wt-crashed-def456");
    fs::create_dir_all(stale2.join("checkout")).unwrap();
    fs::write(stale2.join("owner"), "4000000000\nlong ago\n").unwrap();
    let _next = WorktreeGuard::create(p, "next").unwrap();
    assert!(!stale2.exists());
}

#[test]
fn the_chats_own_handoff_files_are_not_part_of_the_workers_patch() {
    let repo = repo();
    let wt = WorktreeGuard::create(repo.path(), "w").unwrap();
    fs::create_dir_all(wt.path().join(".epicradle/state/handoffs")).unwrap();
    fs::write(wt.path().join(".epicradle/state/handoff.md"), "# Handoff\n").unwrap();
    fs::write(
        wt.path().join(".epicradle/state/handoffs/x.md"),
        "# Handoff\n",
    )
    .unwrap();
    fs::write(wt.path().join("a.txt"), "one edited\n").unwrap();
    let patch = wt.diff_patch().unwrap();
    assert!(patch.contains("+one edited"), "{patch}");
    assert!(!patch.contains(".epicradle/state"), "{patch}");
}

#[test]
fn uncertain_ownership_and_git_locks_preserve_checkouts() {
    let repo = repo();
    let p = repo.path();
    let live = WorktreeGuard::create(p, "owned").unwrap();
    let home = common_dir(p).join("epicradle-worktrees");
    let unknown = home.join("epicradle-wt-incomplete");
    fs::create_dir(&unknown).unwrap();
    fs::write(unknown.join("owner"), "partial").unwrap();
    let owner = live.path().parent().unwrap().join("owner");
    fs::write(&owner, "4000000000\n").unwrap();
    let checkout = live.path().to_str().unwrap();
    git(p, &["worktree", "lock", checkout]);
    assert_eq!(WorktreeGuard::sweep_stale(p), 0);
    assert!(unknown.exists());
    assert!(live.path().exists());
    git(p, &["worktree", "unlock", checkout]);
}
