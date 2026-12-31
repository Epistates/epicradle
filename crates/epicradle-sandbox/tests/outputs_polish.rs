//! A command that runs out of time keeps what it wrote; very long output keeps its start and
//! its end.

use std::time::{Duration, Instant};

use epicradle_sandbox::{
    EgressPolicy, SandboxError, SandboxMode, run_sandboxed_shell_keeping_partial,
    run_sandboxed_shell_with_strict,
};

#[tokio::test]
async fn a_timeout_returns_the_output_so_far_and_kills_the_process_tree() {
    let dir = tempfile::tempdir().unwrap();
    let started = Instant::now();
    let out = run_sandboxed_shell_keeping_partial(
        dir.path(),
        "echo before; echo err-before >&2; (sleep 30; echo late > late.txt) & sleep 30",
        SandboxMode::WorkspaceWrite,
        &EgressPolicy::deny_all(),
        Duration::from_secs(1),
        false,
    )
    .await
    .unwrap();
    assert!(started.elapsed() < Duration::from_secs(15));
    assert!(out.timed_out);
    assert_eq!(out.exit_code, -1);
    assert!(out.stdout.contains("before"), "{:?}", out.stdout);
    assert!(out.stderr.contains("err-before"), "{:?}", out.stderr);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        !dir.path().join("late.txt").exists(),
        "the background child was killed with its group"
    );
}

#[tokio::test]
async fn the_older_entry_point_still_reports_a_timeout_as_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let err = run_sandboxed_shell_with_strict(
        dir.path(),
        "echo before; sleep 30",
        SandboxMode::WorkspaceWrite,
        &EgressPolicy::deny_all(),
        Duration::from_secs(1),
        false,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, SandboxError::Timeout(1)));
}

#[tokio::test]
async fn output_past_the_limit_keeps_its_start_and_its_end() {
    let dir = tempfile::tempdir().unwrap();
    let out = run_sandboxed_shell_keeping_partial(
        dir.path(),
        "echo FIRST-LINE; seq 1 2000000; echo LAST-LINE",
        SandboxMode::WorkspaceWrite,
        &EgressPolicy::deny_all(),
        Duration::from_secs(60),
        false,
    )
    .await
    .unwrap();
    assert!(!out.timed_out);
    assert!(out.stdout.starts_with("FIRST-LINE"));
    assert!(out.stdout.trim_end().ends_with("LAST-LINE"));
    assert!(out.stdout.contains("bytes omitted from the middle"));
    assert!(out.stdout.len() < 2 * 1024 * 1024 + 512);
}
