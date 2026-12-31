//! End-to-end external worker check on a host with the native sandbox enabled.
#![cfg(unix)]
use std::fs;

#[test]
fn rejects_agent_lookup_on_path() {
    let root = tempfile::tempdir().unwrap();
    let out = epicradle_types::process::std_command(env!("CARGO_BIN_EXE_epicradle"))
        .current_dir(root.path())
        .env_clear()
        .env("HOME", root.path())
        .args(["acp", "run", "--executable", "agent", "--prompt", "test"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("absolute path"),
        "{out:?}"
    );
}

#[test]
#[ignore = "requires native read-only command isolation"]
fn external_acp_worker_is_read_only() {
    let root = tempfile::tempdir().unwrap();
    let script = r#"
set -eu
test -z "${EPICRADLE_TEST_KEY:-}"
if (echo changed > sentinel) 2>/dev/null; then exit 1; fi
read -r init
echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}'
read -r new
echo '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"offline"}}'
read -r prompt
echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"offline","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"safe"}}}}'
echo '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}'
"#;
    fs::write(root.path().join("sentinel"), "original").unwrap();
    let out = epicradle_types::process::std_command(env!("CARGO_BIN_EXE_epicradle"))
        .current_dir(root.path())
        .env("EPICRADLE_HOME", root.path().join("data"))
        .env("EPICRADLE_TEST_KEY", "never forward")
        .args([
            "acp",
            "run",
            "--executable",
            "/bin/sh",
            "--prompt",
            "Review",
            "--timeout",
            "10",
            "--",
            "-c",
            script,
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"safe\n");
    assert_eq!(
        fs::read_to_string(root.path().join("sentinel")).unwrap(),
        "original"
    );
}
