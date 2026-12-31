//! CLI provider selection is operator-only. Test launchers never execute a command.
#![cfg(unix)]
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Output};

fn run(workspace: &Path, args: &[&str]) -> Output {
    epicradle_types::process::std_command(env!("CARGO_BIN_EXE_epicradle"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", workspace)
        .env("EPICRADLE_HOME", workspace.join("data"))
        .env("FAKE_API_KEY", "private")
        .current_dir(workspace)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn cannot_select_a_provider_from_project_settings_or_a_workspace_executable() {
    let ws = tempfile::tempdir().unwrap();
    let exe = ws.path().join("provider");
    fs::write(&exe, "#!/bin/sh\ntouch \"$HOME/ran\"\n").unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir(ws.path().join(".epicradle")).unwrap();
    fs::write(
        ws.path().join(".epicradle/config.json"),
        serde_json::json!({"sandbox":{"provider":"external","executable":exe}}).to_string(),
    )
    .unwrap();
    let out = run(ws.path(), &["sandbox", "capabilities"]);
    assert!(out.status.success(), "{out:?}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_ne!(report["backend"], "external");
    for args in [
        vec![
            "--sandbox",
            "external",
            "--sandbox-executable",
            exe.to_str().unwrap(),
            "sandbox",
            "capabilities",
        ],
        vec!["--sandbox", "srt", "sandbox", "capabilities"],
        vec!["--sandbox-domain", "example.com", "sandbox", "capabilities"],
        vec![
            "--sandbox",
            "external",
            "--attach",
            "socket",
            "sandbox",
            "doctor",
        ],
    ] {
        assert!(!run(ws.path(), &args).status.success());
    }
    assert!(!ws.path().join("ran").exists());
}

#[test]
fn external_probe_reports_failures_and_does_not_retry_locally() {
    let ws = tempfile::tempdir().unwrap();
    let tools = tempfile::tempdir().unwrap();
    let exe = tools.path().join("provider");
    fs::write(&exe,r#"#!/bin/sh
set -eu
test -z "${FAKE_API_KEY:-}"
if [ "$1" = --epicradle-sandbox-v1 ]; then
    read -r message
    echo '{"jsonrpc":"2.0","id":1,"result":{"version":1,"capabilities":{"read_only":true,"workspace_write":true,"extra_write_roots":false,"deny_network":true,"unrestricted_network":false,"domain_filter":false}}}'
    exit 0
fi
echo launch >> "$HOME/calls"
echo 'provider refused' >&2
exit 23
"#).unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
    let base = [
        "--sandbox",
        "external",
        "--sandbox-executable",
        exe.to_str().unwrap(),
        "sandbox",
    ];
    let out = run(ws.path(), &[base.as_slice(), &["capabilities"]].concat());
    assert!(out.status.success(), "{out:?}");
    assert!(!ws.path().join("calls").exists());
    let out = run(ws.path(), &[base.as_slice(), &["doctor"]].concat());
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("provider refused"),
        "{out:?}"
    );
    assert_eq!(
        fs::read_to_string(ws.path().join("calls")).unwrap(),
        "launch\n"
    );
}
