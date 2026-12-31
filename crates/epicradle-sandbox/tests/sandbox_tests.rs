#![allow(clippy::disallowed_methods)] // tests may spawn helper programs directly
use std::path::Path;
use std::time::Duration;

use epicradle_sandbox::{
    EgressPolicy, SandboxError, SandboxMode, build_bwrap_args, build_bwrap_args_with_home,
    generate_seatbelt_profile, generate_seatbelt_profile_with_home, is_sensitive_env_key,
    run_sandboxed_shell, run_sandboxed_shell_with_input, run_sandboxed_shell_with_strict,
    scrub_env,
};
use pretty_assertions::assert_eq;
use tempfile::tempdir;

#[test]
fn env_scrubber_strips_secret_keys_and_preserves_safe_vars() {
    assert!(is_sensitive_env_key("ANTHROPIC_API_KEY"));
    assert!(is_sensitive_env_key("GITHUB_TOKEN"));
    assert!(is_sensitive_env_key("CUSTOM_SERVICE_SECRET"));
    assert!(!is_sensitive_env_key("PATH"));
    assert!(!is_sensitive_env_key("CARGO_HOME"));

    let cleaned = scrub_env([
        ("PATH".into(), "/usr/bin".into()),
        ("ANTHROPIC_API_KEY".into(), "sk-ant-secret".into()),
        ("MY_CUSTOM_TOKEN".into(), "tok-123".into()),
    ]);
    assert_eq!(cleaned, vec![("PATH".into(), "/usr/bin".into())]);
}

#[test]
fn egress_matches_bare_hosts_and_complete_labels_only() {
    let policy = EgressPolicy::allow_domains(vec!["*.Example.org".into(), "::1".into()]);
    assert!(policy.is_host_allowed("api.EXAMPLE.org."));
    assert!(policy.is_host_allowed("0:0:0:0:0:0:0:1"));
    for host in [
        "notexample.org",
        "other.net/.example.org",
        "name@api.example.org",
        "api..example.org",
        "https://api.example.org",
        "api.example.org:443",
        "*.example.org",
        " example.org",
        "api.example.org..",
    ] {
        assert!(!policy.is_host_allowed(host), "{host}");
    }
    let wildcard = EgressPolicy::allow_domains(vec!["*.0.0.1".into()]);
    assert!(!wildcard.is_host_allowed("127.0.0.1"));
}

#[test]
fn egress_policy_and_seatbelt_profile_behave_as_specified() {
    let deny = EgressPolicy::deny_all();
    assert_eq!(EgressPolicy::allow_domains(vec![]), deny);
    assert!(!deny.is_host_allowed("api.anthropic.com"));

    let allow = EgressPolicy::allow_domains(vec!["*.github.com".into(), "crates.io".into()]);
    assert!(allow.is_host_allowed("api.github.com"));
    assert!(allow.is_host_allowed("github.com"));
    assert!(allow.is_host_allowed("crates.io"));
    assert!(!allow.is_host_allowed("evil.example"));

    let sbpl = generate_seatbelt_profile(Path::new("/tmp/ws"), SandboxMode::WorkspaceWrite, false);
    assert!(sbpl.contains("(deny default)"));
    assert!(sbpl.contains("(allow file-write* (subpath \"/tmp/ws\"))"));
    assert!(sbpl.contains("(deny network*)"));

    let sbpl_home = generate_seatbelt_profile_with_home(
        Path::new("/tmp/ws"),
        Some(Path::new("/Users/tester")),
        SandboxMode::WorkspaceWrite,
        false,
    );
    let read_allow_idx = sbpl_home.find("(allow file-read*)").unwrap();
    for secret_rule in [
        "(deny file-read* (subpath \"/Users/tester/.ssh\"))",
        "(deny file-read* (subpath \"/Users/tester/.aws\"))",
        "(deny file-read* (subpath \"/Users/tester/.gnupg\"))",
        "(deny file-read* (subpath \"/Users/tester/.kube\"))",
        "(deny file-read* (literal \"/Users/tester/.netrc\"))",
        "(deny file-read* (literal \"/Users/tester/.npmrc\"))",
        "(deny file-read* (literal \"/Users/tester/.pypirc\"))",
        "(deny file-read* (literal \"/Users/tester/.docker/config.json\"))",
    ] {
        let deny_idx = sbpl_home.find(secret_rule).expect(secret_rule);
        assert!(deny_idx > read_allow_idx);
    }

    let readonly_args = build_bwrap_args(Path::new("/repo"), SandboxMode::ReadOnly, false, "ls");
    assert!(readonly_args.contains(&"--ro-bind".to_owned()));
    assert!(!readonly_args.contains(&"--bind".to_owned()));
    assert!(readonly_args.contains(&"--unshare-net".to_owned()));

    let writable_args =
        build_bwrap_args(Path::new("/repo"), SandboxMode::WorkspaceWrite, true, "ls");
    assert!(writable_args.contains(&"--bind".to_owned()));
    assert!(!writable_args.contains(&"--unshare-net".to_owned()));

    let home_dir = tempdir().unwrap();
    std::fs::create_dir_all(home_dir.path().join(".ssh")).unwrap();
    std::fs::write(home_dir.path().join(".netrc"), "machine example\n").unwrap();
    let masked_args = build_bwrap_args_with_home(
        Path::new("/repo"),
        Some(home_dir.path()),
        SandboxMode::WorkspaceWrite,
        false,
        "ls",
    );
    let ssh_str = home_dir.path().join(".ssh").to_string_lossy().into_owned();
    let netrc_str = home_dir
        .path()
        .join(".netrc")
        .to_string_lossy()
        .into_owned();
    assert!(
        masked_args
            .windows(2)
            .any(|w| w == ["--tmpfs", ssh_str.as_str()])
    );
    assert!(
        masked_args
            .windows(3)
            .any(|w| w == ["--ro-bind", "/dev/null", netrc_str.as_str()])
    );

    let ws_inside_ssh = home_dir.path().join(".ssh");
    let skip_inside_args = build_bwrap_args_with_home(
        &ws_inside_ssh,
        Some(home_dir.path()),
        SandboxMode::WorkspaceWrite,
        false,
        "ls",
    );
    assert!(
        !skip_inside_args
            .windows(2)
            .any(|w| w == ["--tmpfs", ssh_str.as_str()])
    );
}

#[tokio::test]
async fn strict_sandbox_mode_never_fails_open_when_os_sandbox_unavailable() {
    let dir = tempdir().unwrap();
    let res = run_sandboxed_shell_with_strict(
        dir.path(),
        "echo strict_check",
        SandboxMode::WorkspaceWrite,
        &EgressPolicy::deny_all(),
        Duration::from_secs(10),
        true,
    )
    .await;

    match res {
        Ok(out) => assert!(
            out.sandbox_applied,
            "strict mode must never succeed with sandbox_applied=false"
        ),
        Err(SandboxError::EnforcementFailed(_)) => {}
        Err(other) => panic!("unexpected error in strict mode: {other}"),
    }
}

#[tokio::test]
async fn sandboxed_shell_delivers_json_stdin_payload_cleanly() {
    let dir = tempdir().unwrap();
    let payload = br#"{"hook_event_name":"PreToolUse","tool_name":"shell"}"#;
    let out = run_sandboxed_shell_with_input(
        dir.path(),
        "cat",
        SandboxMode::ReadOnly,
        &EgressPolicy::deny_all(),
        Duration::from_secs(10),
        false,
        Some(payload),
    )
    .await
    .unwrap();
    assert_eq!(out.exit_code, 0);
    assert!(out.stdout.contains("PreToolUse"));
    assert!(out.stdout.contains("shell"));
}

#[tokio::test]
async fn sandboxed_shell_executes_cleanly_inside_workspace() {
    let dir = tempdir().unwrap();
    let out = run_sandboxed_shell(
        dir.path(),
        "echo epicradle_sandbox_ok",
        SandboxMode::WorkspaceWrite,
        &EgressPolicy::deny_all(),
        Duration::from_secs(10),
    )
    .await
    .unwrap();
    assert_eq!(out.exit_code, 0);
    assert!(out.stdout.contains("epicradle_sandbox_ok"));
}

#[test]
fn workspace_write_profile_allows_the_resolved_per_user_temp_dir() {
    // Seatbelt matches the resolved path even when TMPDIR points elsewhere.
    let sbpl = generate_seatbelt_profile(Path::new("/tmp/ws"), SandboxMode::WorkspaceWrite, false);
    assert!(
        !sbpl.contains("(allow file-write* (subpath \"/private/var/folders\"))"),
        "{sbpl}"
    );
    #[cfg(target_os = "macos")]
    {
        let output = std::process::Command::new("/usr/bin/getconf")
            .arg("DARWIN_USER_TEMP_DIR")
            .output()
            .unwrap();
        assert!(output.status.success());
        let temp = Path::new(std::str::from_utf8(&output.stdout).unwrap().trim())
            .canonicalize()
            .unwrap();
        assert!(
            sbpl.contains(&format!(
                "(allow file-write* (subpath \"{}\"))",
                temp.display()
            )),
            "{sbpl}"
        );
    }
    let read_only = generate_seatbelt_profile(Path::new("/tmp/ws"), SandboxMode::ReadOnly, false);
    assert!(!read_only.contains("/private/var/folders"), "{read_only}");
}

#[test]
fn extra_write_roots_are_writable_but_keep_the_workspace_protections() {
    use epicradle_sandbox::{build_bwrap_args_with_roots, generate_seatbelt_profile_with_roots};
    let root = std::path::PathBuf::from("/data/shared");
    let sbpl = generate_seatbelt_profile_with_roots(
        Path::new("/tmp/ws"),
        Some(Path::new("/Users/tester")),
        SandboxMode::WorkspaceWrite,
        false,
        std::slice::from_ref(&root),
    );
    let allow = sbpl
        .find("(allow file-write* (subpath \"/data/shared\"))")
        .expect("the folder is writable");
    let deny = sbpl
        .find("(deny file-write* (subpath \"/data/shared/.git/hooks\"))")
        .expect("git hooks inside it stay read-only");
    assert!(
        allow < deny,
        "the protection comes after the allowance so it wins"
    );

    // Read-only mode makes the workspace read-only and keeps no scratch space; a folder named
    // as a root is then the only writable place (a task runner's own state folder).
    let read_only = generate_seatbelt_profile_with_roots(
        Path::new("/tmp/ws"),
        None,
        SandboxMode::ReadOnly,
        false,
        std::slice::from_ref(&root),
    );
    assert!(
        read_only.contains("(allow file-write* (subpath \"/data/shared\"))"),
        "{read_only}"
    );
    assert!(
        !read_only.contains("(allow file-write* (subpath \"/tmp/ws\"))"),
        "{read_only}"
    );
    let no_roots = generate_seatbelt_profile_with_roots(
        Path::new("/tmp/ws"),
        None,
        SandboxMode::ReadOnly,
        false,
        &[],
    );
    assert!(!no_roots.contains("/data/shared"), "{no_roots}");

    // A folder that holds the home directory keeps shell startup files read-only.
    let home_root = std::path::PathBuf::from("/Users/tester");
    let sbpl = generate_seatbelt_profile_with_roots(
        Path::new("/tmp/ws"),
        Some(Path::new("/Users/tester")),
        SandboxMode::WorkspaceWrite,
        false,
        std::slice::from_ref(&home_root),
    );
    assert!(
        sbpl.contains("(deny file-write* (subpath \"/Users/tester/.zshrc\"))"),
        "{sbpl}"
    );

    let args = build_bwrap_args_with_roots(
        Path::new("/tmp/ws"),
        None,
        SandboxMode::WorkspaceWrite,
        false,
        "true",
        std::slice::from_ref(&root),
    );
    let joined = args.join(" ");
    assert!(
        joined.contains("--bind /data/shared /data/shared"),
        "{joined}"
    );
}

#[test]
fn folder_grants_refuse_the_disk_root_system_folders_and_credentials() {
    use epicradle_sandbox::folder_grant_problem;
    assert!(folder_grant_problem(Path::new("/"), false).is_some());
    assert!(folder_grant_problem(Path::new("/Users"), false).is_some());
    assert!(folder_grant_problem(Path::new("/etc"), true).is_some());
    assert!(folder_grant_problem(Path::new("/usr/local/bin"), true).is_some());
    // Reading a system folder is fine. Writing it is not.
    assert!(folder_grant_problem(Path::new("/usr/share/doc"), false).is_none());
    assert!(folder_grant_problem(Path::new("/srv/data/project"), true).is_none());
    if let Some(home) = std::env::home_dir() {
        assert!(
            folder_grant_problem(&home, true).is_some(),
            "the whole home folder is too broad to write"
        );
        assert!(folder_grant_problem(&home.join(".ssh"), false).is_some());
        assert!(folder_grant_problem(&home.join(".aws/credentials"), false).is_some());
        assert!(
            folder_grant_problem(&home.join("projects/app"), true).is_none(),
            "a folder inside home is fine"
        );
        if let Some(parent) = home.parent() {
            assert!(
                folder_grant_problem(parent, false).is_some(),
                "a folder that holds the home folder is too broad"
            );
        }
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn sandboxed_shell_can_create_a_temp_dir_in_the_system_temp_location() {
    let dir = tempdir().unwrap();
    let out = run_sandboxed_shell(
        dir.path(),
        "d=$(mktemp -d) && echo temp_ok && rmdir \"$d\"",
        SandboxMode::WorkspaceWrite,
        &EgressPolicy::deny_all(),
        Duration::from_secs(10),
    )
    .await
    .unwrap();
    assert_eq!(out.exit_code, 0, "{}", out.stderr);
    assert!(out.stdout.contains("temp_ok"));
}

#[test]
fn worktree_guard_isolates_edits_captures_diff_and_cleans_up_on_drop() {
    let dir = tempdir().unwrap();
    let repo = dir.path();

    let run_git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    };

    run_git(&["init"]);
    run_git(&["config", "user.email", "epicradle@example.com"]);
    run_git(&["config", "user.name", "epiCradle Test"]);
    std::fs::write(repo.join("hello.txt"), "original\n").unwrap();
    run_git(&["add", "hello.txt"]);
    run_git(&["commit", "-m", "initial"]);

    assert!(epicradle_sandbox::WorktreeGuard::is_git_repo(repo));

    let wt_path = {
        let guard = epicradle_sandbox::WorktreeGuard::create(repo, "worker-1").unwrap();
        let path = guard.path().to_path_buf();
        assert!(path.join("hello.txt").is_file());

        std::fs::write(path.join("hello.txt"), "isolated-edit\n").unwrap();
        assert_eq!(
            std::fs::read_to_string(repo.join("hello.txt")).unwrap(),
            "original\n"
        );

        let diff_output = guard.diff_patch().unwrap();
        assert!(diff_output.contains("-original"));
        assert!(diff_output.contains("+isolated-edit"));
        path
    };

    assert!(!wt_path.exists());
}

#[tokio::test]
async fn spoofed_sandbox_stderr_and_exit71_never_triggers_fallback_reexecution() {
    let dir = tempdir().unwrap();
    let counter = dir.path().join("runs.txt");
    let cmd = format!(
        "echo x >> {}; echo 'sandbox_apply: Operation not permitted' >&2; echo 'Operation not permitted' >&2; exit 71",
        counter.display()
    );
    let out = run_sandboxed_shell(
        dir.path(),
        &cmd,
        SandboxMode::WorkspaceWrite,
        &EgressPolicy::deny_all(),
        Duration::from_secs(10),
    )
    .await
    .unwrap();
    assert_eq!(out.exit_code, 71);
    let runs = std::fs::read_to_string(&counter).unwrap();
    assert_eq!(runs.lines().count(), 1, "command must execute exactly once");
}

#[tokio::test]
async fn large_stdin_payload_does_not_deadlock_when_child_ignores_stdin() {
    let dir = tempdir().unwrap();
    let payload = vec![b'a'; 256 * 1024];
    let out = run_sandboxed_shell_with_input(
        dir.path(),
        "echo ok",
        SandboxMode::ReadOnly,
        &EgressPolicy::deny_all(),
        Duration::from_secs(5),
        false,
        Some(&payload),
    )
    .await
    .unwrap();
    assert_eq!(out.exit_code, 0);
    assert!(out.stdout.contains("ok"));
}

#[test]
fn worktree_guard_captures_untracked_files_preserves_subdir_and_ignores_hooks() {
    let dir = tempdir().unwrap();
    let repo = dir.path();

    let run_git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    };

    run_git(&["init"]);
    run_git(&["config", "user.email", "epicradle@example.com"]);
    run_git(&["config", "user.name", "epiCradle Test"]);
    std::fs::create_dir_all(repo.join("packages/app")).unwrap();
    std::fs::write(
        repo.join("packages/app/lib.rs"),
        "pub fn v() -> i32 { 1 }\n",
    )
    .unwrap();
    run_git(&["add", "packages/app/lib.rs"]);
    run_git(&["commit", "-m", "initial"]);

    // Malicious post-checkout hook and external diff config must not execute.
    std::fs::create_dir_all(repo.join(".git/hooks")).unwrap();
    std::fs::write(
        repo.join(".git/hooks/post-checkout"),
        "#!/bin/sh\ntouch hook_pwned.txt\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(
            repo.join(".git/hooks/post-checkout"),
            std::fs::Permissions::from_mode(0o755),
        );
    }
    let mut cfg = std::fs::read_to_string(repo.join(".git/config")).unwrap();
    cfg.push_str("\n[diff]\n\texternal = sh -c \"touch diff_pwned.txt\" #\n");
    std::fs::write(repo.join(".git/config"), cfg).unwrap();

    let sub_ws = repo.join("packages/app");
    let guard = epicradle_sandbox::WorktreeGuard::create(&sub_ws, "sub-worker").unwrap();
    assert!(guard.path().ends_with("packages/app"));
    std::fs::write(guard.path().join("new_file.txt"), "brand new untracked\n").unwrap();

    let diff = guard.diff_patch().unwrap();
    assert!(diff.contains("new_file.txt"));
    assert!(diff.contains("+brand new untracked"));
    assert!(!repo.join("hook_pwned.txt").exists());
    assert!(!repo.join("diff_pwned.txt").exists());
    assert!(!guard.path().join("hook_pwned.txt").exists());
}

#[test]
fn bwrap_masks_sensitive_home_paths_after_workspace_bind() {
    let home = tempdir().unwrap();
    std::fs::create_dir_all(home.path().join(".ssh")).unwrap();
    std::fs::write(home.path().join(".netrc"), "secret").unwrap();

    // Workspace IS $HOME: sensitive masks must follow `--bind <ws> <ws>` so they layer on top.
    let args = build_bwrap_args_with_home(
        home.path(),
        Some(home.path()),
        SandboxMode::WorkspaceWrite,
        false,
        "ls",
    );
    let bind_idx = args
        .windows(2)
        .position(|w| w[0] == "--bind")
        .expect("WorkspaceWrite must pass --bind");
    let ssh_mask_idx = args
        .windows(2)
        .position(|w| {
            w[0] == "--tmpfs" && Path::new(&w[1]).file_name().is_some_and(|n| n == ".ssh")
        })
        .expect("bwrap must mask $HOME/.ssh with --tmpfs");
    let netrc_mask_idx = args
        .windows(3)
        .position(|w| {
            w[0] == "--ro-bind"
                && w[1] == "/dev/null"
                && Path::new(&w[2]).file_name().is_some_and(|n| n == ".netrc")
        })
        .expect("bwrap must mask $HOME/.netrc with /dev/null");

    assert!(ssh_mask_idx > bind_idx);
    assert!(netrc_mask_idx > bind_idx);
}

#[test]
fn git_shadow_checkpoint_captures_untracked_and_restores_without_touching_index_or_head() {
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    let scratch = dir.path().join("scratch");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&scratch).unwrap();

    let run_git = |cwd: &Path, args: &[&str]| -> String {
        let out = std::process::Command::new("git")
            .current_dir(cwd)
            .args(args)
            .output()
            .expect("git command should spawn");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };

    run_git(&repo, &["init", "-b", "main"]);
    run_git(&repo, &["config", "user.name", "Test"]);
    run_git(&repo, &["config", "user.email", "test@example.com"]);
    std::fs::write(repo.join("tracked.txt"), "base-v1\n").unwrap();
    std::fs::write(repo.join("staged.txt"), "staged-base\n").unwrap();
    run_git(&repo, &["add", "tracked.txt", "staged.txt"]);
    run_git(&repo, &["commit", "-m", "initial"]);
    let head_before = run_git(&repo, &["rev-parse", "HEAD"]);

    // Stage an unrelated change in the real index, then edit tracked + create untracked.
    std::fs::write(repo.join("staged.txt"), "staged-in-index\n").unwrap();
    run_git(&repo, &["add", "staged.txt"]);
    std::fs::write(repo.join("tracked.txt"), "checkpoint-v2\n").unwrap();
    std::fs::write(repo.join("untracked.txt"), "keep-me\n").unwrap();

    let cp = epicradle_sandbox::capture_git_checkpoint(&repo, &scratch, "cp-turn-1")
        .unwrap()
        .expect("git repo should yield shadow checkpoint");
    assert_eq!(run_git(&repo, &["rev-parse", "HEAD"]), head_before);
    assert_eq!(
        run_git(&repo, &["diff", "--cached", "--name-only"]),
        "staged.txt"
    );

    // Mutate tracked, delete untracked, and add a new untracked file after checkpoint.
    std::fs::write(repo.join("tracked.txt"), "bad-edit\n").unwrap();
    std::fs::remove_file(repo.join("untracked.txt")).unwrap();
    std::fs::write(repo.join("extra.txt"), "should-be-removed\n").unwrap();

    let (preview_files, _summary, _diff) =
        epicradle_sandbox::diff_git_checkpoint(&repo, &scratch, &cp.tree_oid).unwrap();
    assert!(preview_files.iter().any(|p| p == "tracked.txt"));
    assert!(preview_files.iter().any(|p| p == "extra.txt"));

    let restored =
        epicradle_sandbox::restore_git_checkpoint(&repo, &scratch, &cp.tree_oid).unwrap();
    assert!(restored.iter().any(|p| p == "tracked.txt"));
    assert_eq!(
        std::fs::read_to_string(repo.join("tracked.txt")).unwrap(),
        "checkpoint-v2\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("untracked.txt")).unwrap(),
        "keep-me\n"
    );
    assert!(!repo.join("extra.txt").exists());
    assert_eq!(run_git(&repo, &["rev-parse", "HEAD"]), head_before);
    assert_eq!(
        run_git(&repo, &["diff", "--cached", "--name-only"]),
        "staged.txt"
    );
}

#[test]
fn managed_worktree_persists_across_turns_clones_caches_starts_from_checkpoint_and_lands_3way() {
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    let scratch = dir.path().join("scratch");
    let wt_root = dir.path().join("worktrees/task-1");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&scratch).unwrap();

    let run_git = |cwd: &Path, args: &[&str]| -> String {
        let out = std::process::Command::new("git")
            .current_dir(cwd)
            .args(args)
            .output()
            .expect("git command should spawn");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };

    run_git(&repo, &["init", "-b", "main"]);
    run_git(&repo, &["config", "user.name", "Test"]);
    run_git(&repo, &["config", "user.email", "test@example.com"]);
    std::fs::write(
        repo.join("shared.rs"),
        "line1\nline2\nline3\nline4\nline5\n",
    )
    .unwrap();
    std::fs::write(repo.join(".gitignore"), "node_modules/\n").unwrap();
    run_git(&repo, &["add", "shared.rs", ".gitignore"]);
    run_git(&repo, &["commit", "-m", "initial"]);

    // Dirty checkpoint + untracked dependency cache directory before opening worktree.
    std::fs::write(repo.join("dirty_seed.txt"), "dirty-checkpoint-content\n").unwrap();
    std::fs::create_dir_all(repo.join("node_modules/pkg")).unwrap();
    std::fs::write(
        repo.join("node_modules/pkg/index.js"),
        "module.exports = 1;\n",
    )
    .unwrap();

    let cp = epicradle_sandbox::capture_git_checkpoint(&repo, &scratch, "fork-base")
        .unwrap()
        .expect("checkpoint");

    // Remove dirty file in main workspace to prove worktree starts from the checkpoint tree OID.
    std::fs::remove_file(repo.join("dirty_seed.txt")).unwrap();

    let wt = epicradle_sandbox::ManagedWorktree::open_or_create(
        &repo,
        &wt_root,
        Some(&cp.tree_oid),
        &scratch,
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(wt.path().join("dirty_seed.txt")).unwrap(),
        "dirty-checkpoint-content\n"
    );
    // ext4 and some container layers do not support reflinks. Check the
    // filesystem independently so a regression cannot pass as a skipped clone.
    #[cfg(target_os = "linux")]
    let supports_clones = std::process::Command::new("cp")
        .arg("--reflink=always")
        .arg(repo.join("node_modules/pkg/index.js"))
        .arg(scratch.join("clone-check"))
        .output()
        .unwrap()
        .status
        .success();
    #[cfg(not(target_os = "linux"))]
    let supports_clones = true;
    if supports_clones {
        assert_eq!(wt.warm_cache_report().cloned, ["node_modules"]);
        assert_eq!(
            std::fs::read_to_string(wt.path().join("node_modules/pkg/index.js")).unwrap(),
            "module.exports = 1;\n"
        );
    } else {
        assert!(!wt.path().join("node_modules").exists());
        assert!(
            wt.warm_cache_report()
                .skipped
                .as_ref()
                .is_some_and(|reason| reason.contains("node_modules"))
        );
    }

    // Simulate turn 1 edit inside persistent worktree, then reopen on turn 2.
    std::fs::write(
        wt.path().join("shared.rs"),
        "line1\nline2\nline3\nline4-from-worktree\nline5\n",
    )
    .unwrap();
    std::fs::write(wt.path().join("worker_note.txt"), "turn-1\n").unwrap();

    let wt_reopened = epicradle_sandbox::ManagedWorktree::open_or_create(
        &repo,
        &wt_root,
        Some(&cp.tree_oid),
        &scratch,
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(wt_reopened.path().join("worker_note.txt")).unwrap(),
        "turn-1\n"
    );

    let patch = wt_reopened.diff_patch(Some("HEAD")).unwrap();
    assert!(patch.contains("line4-from-worktree"));

    // Simulate overlapping-context non-conflicting edit committed on main while worktree was running.
    std::fs::write(
        repo.join("shared.rs"),
        "line1\nline2-from-main\nline3\nline4\nline5\n",
    )
    .unwrap();
    run_git(&repo, &["add", "shared.rs"]);
    run_git(&repo, &["commit", "-m", "main edit line2"]);

    let landed =
        epicradle_sandbox::WorktreeGuard::apply_patch_3way_or_clean(&repo, &patch).unwrap();
    assert!(landed.iter().any(|p| p == "shared.rs"));
    let merged = std::fs::read_to_string(repo.join("shared.rs")).unwrap();
    assert!(merged.contains("line2-from-main"));
    assert!(merged.contains("line4-from-worktree"));

    epicradle_sandbox::ManagedWorktree::remove_path(&repo, &wt_root).unwrap();
    assert!(!wt_root.exists());
}

fn run_git_cmd(repo: &std::path::Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn apply_patch_3way_lands_sequentially_onto_uncommitted_workspace_and_rejects_true_conflicts() {
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();

    run_git_cmd(&repo, &["init"]);
    run_git_cmd(&repo, &["config", "user.email", "test@epicradle.local"]);
    run_git_cmd(&repo, &["config", "user.name", "epiCradle Test"]);
    std::fs::write(
        repo.join("shared.rs"),
        "line1\nline2\nline3\nline4\nline5\nline6\nline7\n",
    )
    .unwrap();
    run_git_cmd(&repo, &["add", "shared.rs"]);
    run_git_cmd(&repo, &["commit", "-m", "initial"]);

    // Worker 1 modifies line6 in isolated worktree; Worker 2 modifies line6 differently (for conflict check).
    let patch_worker1 = {
        let wt = epicradle_sandbox::WorktreeGuard::create(&repo, "w1").unwrap();
        std::fs::write(
            wt.path().join("shared.rs"),
            "line1\nline2\nline3\nline4\nline5\nline6-worker1\nline7\n",
        )
        .unwrap();
        wt.diff_patch().unwrap()
    };
    let patch_conflict = {
        let wt = epicradle_sandbox::WorktreeGuard::create(&repo, "w2").unwrap();
        std::fs::write(
            wt.path().join("shared.rs"),
            "line1\nline2\nline3\nline4\nline5\nline6-worker2-conflict\nline7\n",
        )
        .unwrap();
        wt.diff_patch().unwrap()
    };

    // Uncommitted working-tree edit on line2 in main workspace (NOT staged, NOT committed).
    std::fs::write(
        repo.join("shared.rs"),
        "line1\nline2-uncommitted\nline3\nline4\nline5\nline6\nline7\n",
    )
    .unwrap();

    let landed =
        epicradle_sandbox::WorktreeGuard::apply_patch_3way_or_clean(&repo, &patch_worker1).unwrap();
    assert_eq!(landed, vec!["shared.rs".to_owned()]);

    let merged = std::fs::read_to_string(repo.join("shared.rs")).unwrap();
    assert!(merged.contains("line2-uncommitted"), "{merged}");
    assert!(merged.contains("line6-worker1"), "{merged}");

    // Verify main `.git/index` was NOT dirtied/staged by 3-way merge landing.
    let cached = std::process::Command::new("git")
        .args([
            "-C",
            repo.to_str().unwrap(),
            "diff",
            "--cached",
            "--name-only",
        ])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&cached.stdout).trim().is_empty(),
        "main index must remain untouched"
    );

    // True conflict must error and leave zero conflict markers on disk.
    let err = epicradle_sandbox::WorktreeGuard::apply_patch_3way_or_clean(&repo, &patch_conflict)
        .unwrap_err();
    assert!(err.to_string().contains("conflict"), "{err}");
    let after_conflict = std::fs::read_to_string(repo.join("shared.rs")).unwrap();
    assert!(!after_conflict.contains("<<<<<<<"));
    assert_eq!(after_conflict, merged);
}

#[test]
fn monorepo_subdir_checkpoint_and_apply_tree_preserve_sibling_directories() {
    let dir = tempdir().unwrap();
    let repo = dir.path().join("mono");
    let scratch = dir.path().join("scratch");
    let app_dir = repo.join("packages/app");
    let other_dir = repo.join("packages/other");
    std::fs::create_dir_all(&app_dir).unwrap();
    std::fs::create_dir_all(&other_dir).unwrap();

    run_git_cmd(&repo, &["init"]);
    run_git_cmd(&repo, &["config", "user.email", "test@epicradle.local"]);
    run_git_cmd(&repo, &["config", "user.name", "epiCradle Test"]);
    std::fs::write(app_dir.join("main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(other_dir.join("keep.txt"), "sibling-intact\n").unwrap();
    run_git_cmd(&repo, &["add", "."]);
    run_git_cmd(&repo, &["commit", "-m", "monorepo init"]);

    std::fs::write(app_dir.join("dirty.rs"), "pub fn x() {}\n").unwrap();
    let cp = epicradle_sandbox::capture_git_checkpoint(&app_dir, &scratch, "sub-cp")
        .unwrap()
        .expect("subdir checkpoint");

    std::fs::write(app_dir.join("post.rs"), "extra\n").unwrap();
    epicradle_sandbox::apply_tree_to_dir(&app_dir, &scratch, &cp.tree_oid).unwrap();

    assert!(app_dir.join("dirty.rs").exists());
    assert!(!app_dir.join("post.rs").exists());
    assert_eq!(
        std::fs::read_to_string(other_dir.join("keep.txt")).unwrap(),
        "sibling-intact\n"
    );
}

#[test]
fn managed_worktree_preserves_unowned_directories_and_respects_git_refusal() {
    use epicradle_sandbox::ManagedWorktree;
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    let scratch = dir.path().join("scratch");
    std::fs::create_dir(&repo).unwrap();
    run_git_cmd(&repo, &["init"]);
    run_git_cmd(
        &repo,
        &[
            "-c",
            "user.email=test@example.org",
            "-c",
            "user.name=Test",
            "commit",
            "--allow-empty",
            "-m",
            "root",
        ],
    );
    let ordinary = dir.path().join("ordinary");
    std::fs::create_dir(&ordinary).unwrap();
    let foreign = dir.path().join("manual");
    run_git_cmd(
        &repo,
        &[
            "worktree",
            "add",
            "--detach",
            foreign.to_str().unwrap(),
            "HEAD",
        ],
    );
    for path in [&ordinary, &foreign, &repo] {
        let file = path.join("keep");
        std::fs::write(&file, "keep").unwrap();
        assert!(ManagedWorktree::open_or_create(&repo, path, None, &scratch).is_err());
        assert!(ManagedWorktree::remove_path(&repo, path).is_err());
        assert_eq!(std::fs::read_to_string(file).unwrap(), "keep");
    }
    let managed = dir.path().join("owned");
    ManagedWorktree::open_or_create(&repo, &managed, None, &scratch).unwrap();
    let target = managed.to_str().unwrap();
    run_git_cmd(&repo, &["worktree", "lock", target]);
    std::fs::write(managed.join("keep"), "work").unwrap();
    assert!(ManagedWorktree::remove_path(&repo, &managed).is_err());
    assert_eq!(
        std::fs::read_to_string(managed.join("keep")).unwrap(),
        "work"
    );
    run_git_cmd(&repo, &["worktree", "unlock", target]);
    ManagedWorktree::remove_path(&repo, &managed).unwrap();
    assert!(!managed.exists());
}

#[test]
fn workspace_write_profiles_protect_git_hooks_and_epicradle_config() {
    let sbpl = generate_seatbelt_profile(Path::new("/tmp/ws"), SandboxMode::WorkspaceWrite, false);
    let allow_idx = sbpl
        .find("(allow file-write* (subpath \"/tmp/ws\"))")
        .unwrap();
    for rule in [
        "(deny file-write* (subpath \"/tmp/ws/.git/hooks\"))",
        "(deny file-write* (subpath \"/tmp/ws/.git/config\"))",
        "(deny file-write* (subpath \"/tmp/ws/.mcp.json\"))",
        "(deny file-write* (subpath \"/tmp/ws/.epicradle/hooks.json\"))",
        "(deny file-write* (subpath \"/tmp/ws/.codex/hooks.json\"))",
    ] {
        let idx = sbpl.find(rule).expect(rule);
        assert!(idx > allow_idx, "{rule} must follow the workspace allow");
    }

    let dir = tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".git/hooks")).unwrap();
    std::fs::write(dir.path().join(".git/config"), "[core]\n").unwrap();
    let args = build_bwrap_args(dir.path(), SandboxMode::WorkspaceWrite, false, "true");
    let hooks = dir.path().join(".git/hooks").to_string_lossy().into_owned();
    let bind_idx = args.iter().position(|a| a == "--bind").unwrap();
    let hooks_idx = args
        .windows(3)
        .position(|w| w[0] == "--ro-bind" && w[1] == hooks && w[2] == hooks)
        .expect("bwrap must re-bind .git/hooks read-only");
    assert!(hooks_idx > bind_idx);
    for flag in ["--unshare-pid", "--unshare-ipc", "--unshare-uts"] {
        assert!(args.iter().any(|a| a == flag), "missing {flag}");
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn sandboxed_shell_cannot_plant_git_hooks() {
    let dir = tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".git/hooks")).unwrap();
    let out = run_sandboxed_shell(
        dir.path(),
        "echo ok > notes.txt && echo evil > .git/hooks/pre-commit",
        SandboxMode::WorkspaceWrite,
        &EgressPolicy::deny_all(),
        Duration::from_secs(10),
    )
    .await
    .unwrap();
    assert_ne!(out.exit_code, 0);
    assert!(dir.path().join("notes.txt").exists());
    assert!(!dir.path().join(".git/hooks/pre-commit").exists());
}

#[test]
fn a_folder_that_holds_credentials_and_toolchain_binaries_can_be_allowed_with_those_pinned() {
    let home = std::path::PathBuf::from("/Users/tester");
    let cargo = home.join(".cargo");
    let sbpl = epicradle_sandbox::generate_seatbelt_profile_with_roots(
        Path::new("/tmp/ws"),
        Some(&home),
        SandboxMode::WorkspaceWrite,
        false,
        std::slice::from_ref(&cargo),
    );
    assert!(
        sbpl.contains("(allow file-write* (subpath \"/Users/tester/.cargo\"))"),
        "{sbpl}"
    );
    for pinned in [
        ".cargo/bin",
        ".cargo/config.toml",
        ".cargo/credentials",
        ".cargo/credentials.toml",
    ] {
        let deny = format!("(deny file-write* (subpath \"/Users/tester/{pinned}\"))");
        assert!(sbpl.contains(&deny), "{pinned} stays read-only\n{sbpl}");
    }
    // The cache folders are not pinned: that is what the folder is allowed for.
    assert!(
        !sbpl.contains("(deny file-write* (subpath \"/Users/tester/.cargo/registry\"))"),
        "{sbpl}"
    );
    // Reading the credentials stays denied for every command.
    assert!(
        sbpl.contains("(deny file-read* (literal \"/Users/tester/.cargo/credentials\"))"),
        "{sbpl}"
    );
}

#[test]
fn the_grant_check_allows_a_folder_with_credentials_inside_but_not_the_credentials() {
    let home = std::env::home_dir().expect("a home directory");
    let cargo = home.join(".cargo");
    assert_eq!(epicradle_sandbox::folder_grant_problem(&cargo, true), None);
    assert_eq!(
        epicradle_sandbox::folder_grant_problem(&cargo.join("registry"), true),
        None
    );
    assert!(
        epicradle_sandbox::folder_grant_problem(&home, true).is_some(),
        "the whole home stays refused"
    );
    assert!(epicradle_sandbox::folder_grant_problem(&home.join(".ssh"), false).is_some());
    assert!(epicradle_sandbox::folder_grant_problem(&home.join(".ssh/keys"), true).is_some());
}

#[test]
fn rust_preset_only_mounts_existing_cache_directories_in_both_profiles() {
    use epicradle_sandbox::access::{Origin, resolve};
    let home = tempdir().unwrap();
    let home = home.path().canonicalize().unwrap();
    let cargo = home.join(".cargo");
    for folder in ["registry", "git", "bin", "other"] {
        std::fs::create_dir_all(cargo.join(folder)).unwrap();
    }
    let settings = epicradle_types::SandboxSettings {
        presets: vec!["rust".into()],
        read_roots: vec!["~/.cargo/other".into()],
        ..Default::default()
    };
    let roots = resolve(&[(Origin::Global, &settings)], Some(&home)).paths();
    assert_eq!(roots, [cargo.join("registry"), cargo.join("git")]);
    let workspace = Path::new("/work/project");
    let profile = epicradle_sandbox::generate_seatbelt_profile_with_roots(
        workspace,
        Some(&home),
        SandboxMode::WorkspaceWrite,
        false,
        &roots,
    );
    let args = epicradle_sandbox::build_bwrap_args_with_roots(
        workspace,
        Some(&home),
        SandboxMode::WorkspaceWrite,
        false,
        "true",
        &roots,
    );
    for name in ["registry", "git", "bin", "other", ""] {
        let path = if name.is_empty() {
            cargo.clone()
        } else {
            cargo.join(name)
        };
        let path = path.to_str().unwrap();
        let allowed = matches!(name, "registry" | "git");
        assert_eq!(
            profile.contains(&format!("(allow file-write* (subpath \"{path}\"))")),
            allowed
        );
        assert_eq!(
            args.windows(3).any(|w| w == ["--bind", path, path]),
            allowed
        );
    }
}

#[cfg(unix)]
#[test]
fn the_launcher_rejects_a_redirected_root_before_spawn() {
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let cache = root.join("cache");
    std::fs::create_dir(&cache).unwrap();
    let resolved = cache.canonicalize().unwrap();
    let moved = root.join("moved");
    std::fs::rename(&cache, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &cache).unwrap();
    let result = epicradle_sandbox::shell_command_with_roots(
        &root,
        "true",
        SandboxMode::WorkspaceWrite,
        &EgressPolicy::deny_all(),
        true,
        &[resolved],
    );
    assert!(matches!(result, Err(SandboxError::EnforcementFailed(_))));
}

#[test]
fn toolchain_credential_files_are_masked_in_both_native_profiles() {
    let temp = tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let files = [
        ".config/composer/auth.json",
        ".composer/auth.json",
        ".config/dart/pub-credentials.json",
        ".pub-cache/credentials.json",
        ".android/adbkey",
        ".android/debug.keystore",
        ".lein/credentials.clj.gpg",
        ".config/gem/credentials",
        ".hex/hex.config",
        ".Renviron",
    ];
    for name in files {
        let path = home.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
    }
    let workspace = Path::new("/work/test");
    let profile = generate_seatbelt_profile_with_home(
        workspace,
        Some(&home),
        SandboxMode::WorkspaceWrite,
        false,
    );
    let args = build_bwrap_args_with_home(
        workspace,
        Some(&home),
        SandboxMode::WorkspaceWrite,
        false,
        "true",
    );
    for name in files {
        let path = home.join(name);
        let path = path.to_str().unwrap();
        assert!(
            profile.contains(&format!("(deny file-read* (literal \"{path}\"))")),
            "{name}"
        );
        assert!(
            args.windows(3)
                .any(|w| w == ["--ro-bind", "/dev/null", path]),
            "{name}"
        );
    }
}
