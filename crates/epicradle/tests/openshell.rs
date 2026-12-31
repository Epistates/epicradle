//! The fake gateway only records requests. It never executes the workload.
#![cfg(unix)]

use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Output};

const IMAGE: &str = "example.invalid/team/test@sha256:1234567890abcdef1234567890abcdef1234567890abcdef1234567890abcdef";

fn epicradle(root: &Path, args: &[&str]) -> Output {
    epicradle_types::process::std_command(env!("CARGO_BIN_EXE_epicradle"))
        .env_clear()
        .env("HOME", root)
        .env("PATH", "/usr/bin:/bin")
        .env("EPICRADLE_PILOT_TEST", "must stay local")
        .env("OPENSHELL_GATEWAY_ENDPOINT", "ignored")
        .current_dir(root)
        .args(["sandbox", "openshell"])
        .args(args)
        .output()
        .unwrap()
}

fn fixture(root: &Path, outcome: &str) -> Output {
    let exe = root.join("test cli");
    fs::write(root.join("outcome"), outcome).unwrap();
    fs::write(
        &exe,
        r#"#!/bin/sh
set -eu
test -z "${EPICRADLE_PILOT_TEST:-}"
test -z "${OPENSHELL_GATEWAY_ENDPOINT:-}"
test "$PWD" != "$HOME"
test -f policy.yaml
read -r outcome < "$HOME/outcome" || :
if [ "$1" = policy ]; then
    echo lint >> "$HOME/calls"
    [ "$outcome" != bad-policy ] || exit 3
    echo 'Policy is valid (offline): policy.yaml'
    exit 0
fi
test "$1 $2 $3" = "--gateway trial sandbox"
echo "$4" >> "$HOME/calls"
case "$4" in
    create)
        [ "$outcome" != rejected ] || exit 4
        test "$5" = --name
        test "$7" = --label
        test "$8" = "epicradle-pilot=$6"
        echo "$8" > "$HOME/label"
        [ "$outcome" != no-result ] || exit 0
        if [ "$outcome" = worker ]; then
            while [ "$1" != -- ]; do shift; done
            test "$2" = /usr/bin/check
            test "$3" = 'a; touch local-marker'
            printf 'verified'
            exit 0
        fi
        echo epicradle-pilot-ok
        ;;
    list)
        test "$5" = --selector
        test "$6" = "$(cat "$HOME/label")"
        test "$7" = --names
        [ "$outcome" != disconnected ] || exit 5
        if [ ! -f "$HOME/poll" ]; then
            touch "$HOME/poll"
            echo "deletion pending"
        fi
        ;;
    *) exit 6 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
    let mut args = vec![
        "--gateway",
        "trial",
        "--image",
        IMAGE,
        "--executable",
        exe.to_str().unwrap(),
        "--run",
    ];
    if outcome == "worker" {
        args.extend(["--", "/usr/bin/check", "a; touch local-marker"]);
    }
    epicradle(root, &args)
}

#[test]
fn preview_needs_no_gateway_or_executable() {
    let root = tempfile::tempdir().unwrap();
    let out = epicradle(root.path(), &["--gateway", "trial", "--image", IMAGE]);
    assert!(out.status.success(), "{out:?}");
    let preview: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(preview["preview"], true);
    assert_eq!(
        preview["policy"]["landlock"]["compatibility"],
        "hard_requirement"
    );
    assert_eq!(preview["policy"]["network_policies"], serde_json::json!({}));
    let argv = preview["argv"].as_array().unwrap();
    for flag in ["--no-keep", "--no-auto-providers", "--no-tty", IMAGE] {
        assert!(argv.iter().any(|arg| arg == flag));
    }
    for flag in [
        "--upload",
        "--env",
        "--env-from",
        "--provider",
        "--driver-config-json",
    ] {
        assert!(argv.iter().all(|arg| arg != flag));
    }
}

#[test]
fn rejects_ambiguous_requests() {
    let root = tempfile::tempdir().unwrap();
    for args in [
        &[
            "--gateway",
            "trial",
            "--image",
            "example.invalid/test:latest",
        ][..],
        &["--gateway", "trial", "--image", "/tmp/image"],
        &["--gateway", "../other", "--image", IMAGE],
        &["--check", "--executable", "relative"],
        &["--check", "--executable", "/usr/bin/true"],
        &["--run", "--executable", "/usr/bin/true"],
        &["--gateway", "trial", "--image", IMAGE, "--run"],
    ] {
        assert!(!epicradle(root.path(), args).status.success(), "{args:?}");
    }
}

#[test]
fn waits_for_ephemeral_worker_to_leave_the_list() {
    let root = tempfile::tempdir().unwrap();
    let out = fixture(root.path(), "ok");
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        fs::read_to_string(root.path().join("calls")).unwrap(),
        "lint\ncreate\nlist\nlist\n"
    );
}

#[test]
fn failed_stages_stop_without_a_second_launch() {
    for (outcome, calls) in [
        ("bad-policy", "lint\n"),
        ("rejected", "lint\ncreate\n"),
        ("no-result", "lint\ncreate\nlist\nlist\n"),
        ("disconnected", "lint\ncreate\nlist\n"),
    ] {
        let root = tempfile::tempdir().unwrap();
        let out = fixture(root.path(), outcome);
        assert!(!out.status.success(), "{outcome}");
        assert_eq!(
            fs::read_to_string(root.path().join("calls")).unwrap(),
            calls
        );
    }
}

#[test]
fn worker_command_stays_after_the_boundary_and_never_runs_locally() {
    let root = tempfile::tempdir().unwrap();
    let options = [
        "--gateway",
        "trial",
        "--image",
        IMAGE,
        "--",
        "/bin/sh",
        "-c",
        "touch local-marker",
        "--upload",
    ];
    let out = epicradle(root.path(), &options);
    assert!(out.status.success(), "{out:?}");
    let preview: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let argv = preview["argv"].as_array().unwrap();
    assert_eq!(
        &argv[argv.len() - 5..],
        &["--", "/bin/sh", "-c", "touch local-marker", "--upload"]
    );
    assert!(!root.path().join("local-marker").exists());
}

#[test]
fn custom_worker_returns_json_only_after_cleanup() {
    let root = tempfile::tempdir().unwrap();
    let out = fixture(root.path(), "worker");
    assert!(out.status.success(), "{out:?}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["stdout"], "verified");
    assert_eq!(report["removed"], true);
    assert_eq!(
        fs::read_to_string(root.path().join("calls")).unwrap(),
        "lint\ncreate\nlist\nlist\n"
    );
    assert!(!root.path().join("local-marker").exists());
}
