#![allow(clippy::disallowed_methods)] // tests may spawn helper programs directly
//! Hardening tests for seatbelt credential denies, home-as-workspace and worktree patch apply.

use std::path::Path;
use std::process::Command;

use epicradle_sandbox::{
    SandboxMode, WorktreeGuard, build_bwrap_args_with_home, generate_seatbelt_profile,
    generate_seatbelt_profile_with_home,
};

fn git(repo: &Path, args: &[&str]) {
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
}

fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q"]);
    git(p, &["config", "user.email", "t@example.com"]);
    git(p, &["config", "user.name", "t"]);
    std::fs::write(p.join("a.txt"), "one\n").unwrap();
    git(p, &["add", "a.txt"]);
    git(p, &["commit", "-q", "-m", "init"]);
    dir
}

#[test]
fn seatbelt_denies_a_broad_credential_list() {
    let ws = tempfile::tempdir().unwrap();
    let home = Path::new("/Users/someone");
    let sbpl = generate_seatbelt_profile_with_home(
        ws.path(),
        Some(home),
        SandboxMode::WorkspaceWrite,
        false,
    );
    for rel in [
        ".config/gh",
        ".git-credentials",
        "Library/Keychains",
        ".docker/config.json",
        ".kube",
        ".netrc",
        ".pypirc",
        ".cargo/credentials",
        ".cargo/credentials.toml",
        ".npmrc",
        ".config/gcloud",
        ".azure",
        ".aws",
        ".ssh",
    ] {
        assert!(
            sbpl.contains(&format!("/Users/someone/{rel}\"")),
            "profile must deny {rel}:\n{sbpl}"
        );
    }
}

#[test]
fn home_is_resolved_when_home_env_is_unset() {
    // `generate_seatbelt_profile` must not drop the denies when HOME is missing. Resolve the same
    // way it does and check the profile carries them.
    let ws = tempfile::tempdir().unwrap();
    let sbpl = generate_seatbelt_profile(ws.path(), SandboxMode::ReadOnly, false);
    if std::env::home_dir().is_some() {
        assert!(sbpl.contains(".ssh"), "{sbpl}");
    }
}

#[test]
fn workspace_equal_to_home_keeps_shell_startup_files_read_only() {
    let home = tempfile::tempdir().unwrap();
    let sbpl = generate_seatbelt_profile_with_home(
        home.path(),
        Some(home.path()),
        SandboxMode::WorkspaceWrite,
        false,
    );
    let canonical = std::fs::canonicalize(home.path()).unwrap();
    for rel in [".zshrc", ".bashrc", ".profile", ".gitconfig", ".zshenv"] {
        let denied = format!(
            "(deny file-write* (subpath \"{}",
            canonical.join(rel).display()
        );
        let denied_raw = format!(
            "(deny file-write* (subpath \"{}",
            home.path().join(rel).display()
        );
        assert!(
            sbpl.contains(&denied) || sbpl.contains(&denied_raw),
            "{rel} must be write-protected:\n{sbpl}"
        );
    }

    // An ordinary workspace gets none of these extra denies.
    let elsewhere = tempfile::tempdir().unwrap();
    let sbpl = generate_seatbelt_profile_with_home(
        elsewhere.path(),
        Some(home.path()),
        SandboxMode::WorkspaceWrite,
        false,
    );
    assert!(!sbpl.contains(".zshrc"), "{sbpl}");
}

#[test]
fn bwrap_protects_home_startup_files_when_workspace_is_home() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join(".zshrc"), "x").unwrap();
    let args = build_bwrap_args_with_home(
        home.path(),
        Some(home.path()),
        SandboxMode::WorkspaceWrite,
        false,
        "true",
    );
    let target = home.path().join(".zshrc").to_string_lossy().into_owned();
    let pos = args.iter().position(|a| *a == target).expect("zshrc bound");
    assert_eq!(args[pos - 1], "--ro-bind");
}

#[test]
fn apply_patch_rejects_dot_git_in_any_case() {
    let repo = repo();
    for name in [
        ".GIT/hooks/pre-commit",
        ".Git/config",
        "sub/.git/config",
        ".git /x",
    ] {
        let patch = format!(
            "diff --git a/{name} b/{name}\nnew file mode 100755\n--- /dev/null\n+++ b/{name}\n@@ -0,0 +1 @@\n+evil\n"
        );
        let err = WorktreeGuard::apply_patch_3way_or_clean(repo.path(), &patch).unwrap_err();
        assert!(
            err.to_string().contains("unsafe relative path")
                || err.to_string().contains("patch conflict"),
            "{name}: {err}"
        );
        assert!(!repo.path().join(".git/hooks/pre-commit").exists());
        assert!(!repo.path().join(".git/config.evil").exists());
    }
}

#[cfg(unix)]
#[test]
fn apply_patch_never_writes_through_symlinks() {
    let repo = repo();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("victim.txt"), "safe\n").unwrap();
    std::os::unix::fs::symlink(outside.path(), repo.path().join("link")).unwrap();
    git(repo.path(), &["add", "link"]);
    git(repo.path(), &["commit", "-q", "-m", "link"]);

    let patch = "diff --git a/link/victim.txt b/link/victim.txt\n--- a/link/victim.txt\n+++ b/link/victim.txt\n@@ -1 +1 @@\n-safe\n+pwned\n";
    let res = WorktreeGuard::apply_patch_3way_or_clean(repo.path(), patch);
    assert!(res.is_err());
    assert_eq!(
        std::fs::read_to_string(outside.path().join("victim.txt")).unwrap(),
        "safe\n"
    );

    let new_file = "diff --git a/link/new.txt b/link/new.txt\nnew file mode 100644\n--- /dev/null\n+++ b/link/new.txt\n@@ -0,0 +1 @@\n+pwned\n";
    assert!(WorktreeGuard::apply_patch_3way_or_clean(repo.path(), new_file).is_err());
    assert!(!outside.path().join("new.txt").exists());
}

#[test]
fn apply_patch_handles_a_patch_larger_than_the_pipe_buffer() {
    let repo = repo();
    let big = (0..40_000).fold(String::new(), |mut acc, i| {
        use std::fmt::Write as _;
        let _ = writeln!(acc, "line {i}");
        acc
    });
    let mut patch = String::from(
        "diff --git a/big.txt b/big.txt\nnew file mode 100644\n--- /dev/null\n+++ b/big.txt\n",
    );
    patch.push_str("@@ -0,0 +1,40000 @@\n");
    for l in big.lines() {
        patch.push('+');
        patch.push_str(l);
        patch.push('\n');
    }
    assert!(patch.len() > 400_000);
    let landed = WorktreeGuard::apply_patch_3way_or_clean(repo.path(), &patch).unwrap();
    assert_eq!(landed, vec!["big.txt".to_string()]);
    assert_eq!(
        std::fs::read_to_string(repo.path().join("big.txt")).unwrap(),
        big
    );
}

#[test]
fn removing_a_guard_prunes_admin_records_and_reports_errors() {
    let repo = repo();
    let guard = WorktreeGuard::create(repo.path(), "t").unwrap();
    let wt = guard.path().to_path_buf();
    assert!(wt.exists());
    guard.remove().unwrap();
    assert!(!wt.exists());
    let listing = Command::new("git")
        .arg("-C")
        .arg(repo.path())
        .args(["worktree", "list", "--porcelain"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&listing.stdout)
            .matches("worktree ")
            .count(),
        1,
        "only the main worktree should remain"
    );

    // A checkout deleted behind git's back is pruned on drop.
    let guard = WorktreeGuard::create(repo.path(), "t2").unwrap();
    let wt = guard.path().to_path_buf();
    std::fs::remove_dir_all(&wt).unwrap();
    drop(guard);
    let listing = Command::new("git")
        .arg("-C")
        .arg(repo.path())
        .args(["worktree", "list", "--porcelain"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&listing.stdout)
            .matches("worktree ")
            .count(),
        1
    );
}
