//! Record the provider boundary without running any untrusted payload.
#![cfg(unix)]

use epicradle_sandbox::{
    EgressPolicy, Launch, SandboxMode, run_sandboxed_shell_with_input,
    runner::provider::{self, External, LaunchRequest, SandboxProvider, Srt},
    sandboxed_command,
};
use serde_json::Value;
use std::{fs, os::unix::fs::PermissionsExt, path::Path, time::Duration};

fn executable(dir: &Path, script: &str) -> std::path::PathBuf {
    let file = dir.join("test provider");
    fs::write(&file, format!("#!/bin/sh\nset -eu\n{script}\n")).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
    file
}

#[tokio::test]
async fn external_negotiates_once_and_preserves_stdio_and_policy() {
    let tools = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let root = ws.path().canonicalize().unwrap();
    let exe = executable(
        tools.path(),
        r#"
case "$1" in
--epicradle-sandbox-v1)
    read -r request
    case "$request" in *sandbox.capabilities*) ;; *) exit 2;; esac
    echo '{"jsonrpc":"2.0","id":1,"result":{"version":1,"capabilities":{"read_only":true,"workspace_write":false,"extra_write_roots":false,"deny_network":true,"unrestricted_network":false,"domain_filter":false}}}'
    ;;
--epicradle-exec-v1)
    test "$3" = "--"
    test "$4" = /bin/sh
    test "$5" = -c
    test "$6" = 'echo $(touch unexpected)'
    printf '%s' "$2"
    cat >&2
    exit 12
    ;;
*) exit 13;;
esac
"#,
    );
    provider::install(External::connect(&exe).await.unwrap()).unwrap();
    assert!(provider::install(provider::Native).is_err());
    let out = run_sandboxed_shell_with_input(
        &root,
        "echo $(touch unexpected)",
        SandboxMode::ReadOnly,
        &EgressPolicy::deny_all(),
        Duration::from_secs(5),
        true,
        Some(b"payload"),
    )
    .await
    .unwrap();
    assert_eq!(out.stderr, "payload");
    assert_eq!(out.exit_code, 12);
    assert!(!root.join("unexpected").exists());
    let policy: Value = serde_json::from_str(&out.stdout).unwrap();
    assert_eq!(policy["mode"], "read_only");
    assert_eq!(policy["workspace"], root.to_str().unwrap());
    assert_eq!(policy["egress"]["allow_network"], false);
    assert_eq!(policy["filesystem"]["allow_write"], serde_json::json!([]));
    for (mode, egress) in [
        (
            SandboxMode::ReadOnly,
            EgressPolicy::allow_domains(vec!["example.org".into()]),
        ),
        (SandboxMode::WorkspaceWrite, EgressPolicy::deny_all()),
        (
            SandboxMode::DangerFullAccess,
            EgressPolicy {
                allow_network: true,
                allowed_domains: vec![],
            },
        ),
    ] {
        assert!(
            sandboxed_command(
                &root,
                &root,
                Launch::Shell("ignored"),
                mode,
                &egress,
                false,
                &[],
                &[]
            )
            .is_err()
        );
    }
}

#[tokio::test]
async fn bad_handshakes_never_install_a_launcher() {
    let dir = tempfile::tempdir().unwrap();
    for reply in [
        "invalid",
        "{}",
        r#"{"jsonrpc":"2.0","id":1,"result":{"version":2,"capabilities":{}}}"#,
    ] {
        let exe = executable(dir.path(), &format!("echo '{reply}'"));
        assert!(External::connect(&exe).await.is_err());
    }
}

#[tokio::test]
async fn srt_receives_a_private_policy_and_literal_argv() {
    let tools = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let root = ws.path().canonicalize().unwrap();
    let exe = executable(
        tools.path(),
        r#"
test "$1" = --settings
test "$3" = --
test "$4" = program
test "$5" = 'a; b'
cat "$2"
"#,
    );
    assert!(Srt::new(&exe, vec!["*.example.com".into()]).is_err());
    let provider = Srt::new(&exe, vec!["example.com".into()]).unwrap();
    for network in [false, true] {
        let egress = EgressPolicy {
            allow_network: network,
            allowed_domains: vec![],
        };
        let request = LaunchRequest {
            workspace: &root,
            cwd: &root,
            launch: Launch::Argv {
                program: "program",
                args: &["a; b".into()],
            },
            mode: SandboxMode::WorkspaceWrite,
            egress: &egress,
            strict: true,
            write_roots: &[],
        };
        let out = provider.command(&request).unwrap().output().await.unwrap();
        assert!(out.status.success(), "{out:?}");
        let policy: Value = serde_json::from_slice(&out.stdout).unwrap();
        let hosts = policy["network"]["allowedDomains"].as_array().unwrap();
        assert_eq!(hosts.len(), usize::from(network));
        assert_eq!(
            policy["filesystem"]["allowWrite"][0],
            root.to_str().unwrap()
        );
        assert!(
            policy["filesystem"]["denyWrite"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p.as_str().unwrap().ends_with("/.git/config"))
        );
    }
}
