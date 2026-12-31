#![allow(clippy::disallowed_methods)] // tests may spawn helper programs directly
//! Hardening tests for the MCP stdio client: reconnect, noisy stdout, cancel safety, timeouts,
//! server-to-client requests, sandboxing and process-group shutdown. They drive a real child
//! process (a small Python MCP server).

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use epicradle_mcp::{DEFAULT_CALL_TIMEOUT, McpConnection, McpError, McpServerConfig};
use serde_json::json;
use tempfile::tempdir;

const SERVER: &str = r#"
import json, os, sys, time, subprocess
state = sys.argv[1]
with open(os.path.join(state, "pids"), "a") as f:
    f.write(str(os.getpid()) + "\n")
if os.environ.get("NOISY"):
    print("starting up (banner)", flush=True)
    print("{not json", flush=True)
def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n"); sys.stdout.flush()
def text(s):
    return {"content": [{"type": "text", "text": s}], "isError": False}
for line in sys.stdin:
    try:
        msg = json.loads(line)
    except Exception:
        continue
    if "method" not in msg:
        # A reply to a request we sent (roots/list). Record it.
        with open(os.path.join(state, "client_reply.json"), "w") as f:
            f.write(json.dumps(msg))
        continue
    mid = msg.get("id")
    m = msg["method"]
    if mid is None:
        continue
    if m == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {
            "protocolVersion": "2025-11-25",
            "capabilities": {"tools": {}, "resources": {}},
            "serverInfo": {"name": "stub", "version": "1"}}})
        if os.environ.get("NOISY"):
            print("more noise after init", flush=True)
    elif m == "tools/list":
        send({"jsonrpc": "2.0", "id": mid, "result": {"tools": [
            {"name": "echo", "inputSchema": {"type": "object"}}]}})
    elif m == "tools/call":
        name = msg["params"]["name"]
        args = msg["params"].get("arguments", {})
        if name == "die":
            os._exit(3)
        if name == "slow":
            time.sleep(float(args.get("secs", 2)))
            send({"jsonrpc": "2.0", "id": mid, "result": text("slow-done")})
        elif name == "ask_roots":
            send({"jsonrpc": "2.0", "id": "srv-1", "method": "roots/list"})
            time.sleep(0.5)
            send({"jsonrpc": "2.0", "id": mid, "result": text("asked")})
        elif name == "spawn_grandchild":
            p = subprocess.Popen(["sleep", "300"])
            with open(os.path.join(state, "grandchild.pid"), "w") as f:
                f.write(str(p.pid))
            send({"jsonrpc": "2.0", "id": mid, "result": text("spawned")})
        elif name == "pid":
            send({"jsonrpc": "2.0", "id": mid, "result": text(str(os.getpid()))})
        else:
            send({"jsonrpc": "2.0", "id": mid, "result": text("echo:" + json.dumps(args))})
    else:
        send({"jsonrpc": "2.0", "id": mid, "result": {}})
"#;

fn python_available() -> bool {
    std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn config(dir: &Path, sandbox: bool) -> McpServerConfig {
    let script = dir.join("server.py");
    std::fs::write(&script, SERVER).unwrap();
    McpServerConfig {
        name: "stub".into(),
        command: "python3".into(),
        args: vec![
            script.to_string_lossy().into_owned(),
            dir.to_string_lossy().into_owned(),
        ],
        env: BTreeMap::new(),
        url: None,
        headers: BTreeMap::new(),
        enabled: true,
        sandbox,
        call_timeout_secs: None,
    }
}

fn pid_alive(pid: i32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .output()
        .is_ok_and(|o| o.status.success())
}

fn text_of(res: &epicradle_mcp::McpCallResult) -> &str {
    &res.content
}

#[tokio::test]
async fn reconnects_after_the_child_dies() {
    if !python_available() {
        return;
    }
    let dir = tempdir().unwrap();
    let conn = McpConnection::spawn_stdio_in(&config(dir.path(), false), dir.path()).unwrap();
    conn.initialize().await.unwrap();
    let before = conn.call_tool("pid", json!({})).await.unwrap();

    // The tool kills the server mid-call: that call fails.
    assert!(conn.call_tool("die", json!({})).await.is_err());

    // The next call starts a fresh server and succeeds.
    let after = conn.call_tool("pid", json!({})).await.unwrap();
    assert_ne!(
        text_of(&before),
        text_of(&after),
        "a new process must serve"
    );
    assert_eq!(
        conn.call_tool("x", json!({"a": 1})).await.unwrap().content,
        "echo:{\"a\": 1}"
    );
    conn.shutdown().await;
}

#[tokio::test]
async fn failed_reconnects_back_off() {
    let dir = tempdir().unwrap();
    let mut cfg = config(dir.path(), false);
    cfg.command = "false".into();
    cfg.args.clear();
    let conn = McpConnection::spawn_stdio_in(&cfg, dir.path()).unwrap();
    assert!(conn.initialize().await.is_err());
    let started = Instant::now();
    let err = conn.call_tool("echo", json!({})).await.unwrap_err();
    assert!(
        err.to_string().contains("reconnecting in"),
        "second attempt must wait for backoff: {err}"
    );
    assert!(started.elapsed() < Duration::from_millis(500));
}

#[tokio::test]
async fn banner_and_garbage_lines_on_stdout_do_not_fail_calls() {
    if !python_available() {
        return;
    }
    let dir = tempdir().unwrap();
    let mut cfg = config(dir.path(), false);
    cfg.env.insert("NOISY".into(), "1".into());
    let conn = McpConnection::spawn_stdio_in(&cfg, dir.path()).unwrap();
    conn.initialize().await.unwrap();
    assert_eq!(conn.list_tools().await.unwrap().len(), 1);
    assert_eq!(
        conn.call_tool("x", json!({})).await.unwrap().content,
        "echo:{}"
    );
    conn.shutdown().await;
}

#[tokio::test]
async fn dropping_a_call_does_not_corrupt_the_next_one() {
    if !python_available() {
        return;
    }
    let dir = tempdir().unwrap();
    let conn = McpConnection::spawn_stdio_in(&config(dir.path(), false), dir.path()).unwrap();
    conn.initialize().await.unwrap();

    // Cancel a slow call by dropping its future.
    let slow = conn.call_tool("slow", json!({"secs": 1}));
    assert!(
        tokio::time::timeout(Duration::from_millis(200), slow)
            .await
            .is_err()
    );
    // The late answer to the dropped call must not be mistaken for this one.
    let res = conn.call_tool("x", json!({"n": 7})).await.unwrap();
    assert_eq!(res.content, "echo:{\"n\": 7}");
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let res = conn.call_tool("x", json!({"n": 8})).await.unwrap();
    assert_eq!(res.content, "echo:{\"n\": 8}");
    conn.shutdown().await;
}

#[tokio::test]
async fn tool_call_timeout_is_configurable_and_has_a_long_default() {
    assert_eq!(DEFAULT_CALL_TIMEOUT, Duration::from_secs(120));
    if !python_available() {
        return;
    }
    let dir = tempdir().unwrap();
    let mut cfg = config(dir.path(), false);
    assert_eq!(cfg.call_timeout(), DEFAULT_CALL_TIMEOUT);
    cfg.call_timeout_secs = Some(1);
    assert_eq!(cfg.call_timeout(), Duration::from_secs(1));
    let conn = McpConnection::spawn_stdio_in(&cfg, dir.path()).unwrap();
    conn.initialize().await.unwrap();
    let started = Instant::now();
    let err = conn
        .call_tool("slow", json!({"secs": 5}))
        .await
        .unwrap_err();
    assert!(matches!(err, McpError::Transport(_)), "{err:?}");
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );

    // A call within the limit still works, and the override method applies.
    let conn = conn.with_call_timeout(Duration::from_secs(10));
    assert_eq!(
        conn.call_tool("slow", json!({"secs": 0.2}))
            .await
            .unwrap()
            .content,
        "slow-done"
    );
    conn.shutdown().await;
}

#[tokio::test]
async fn server_to_client_requests_get_a_method_not_found_reply() {
    if !python_available() {
        return;
    }
    let dir = tempdir().unwrap();
    let conn = McpConnection::spawn_stdio_in(&config(dir.path(), false), dir.path()).unwrap();
    conn.initialize().await.unwrap();
    assert_eq!(
        conn.call_tool("ask_roots", json!({}))
            .await
            .unwrap()
            .content,
        "asked"
    );
    let mut raw = String::new();
    for _ in 0..50 {
        raw = std::fs::read_to_string(dir.path().join("client_reply.json")).unwrap_or_default();
        if !raw.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let reply: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(reply["id"], "srv-1");
    assert_eq!(reply["error"]["code"], -32601, "{reply}");
    conn.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn shutdown_kills_grandchildren() {
    if !python_available() {
        return;
    }
    let dir = tempdir().unwrap();
    let conn = McpConnection::spawn_stdio_in(&config(dir.path(), false), dir.path()).unwrap();
    conn.initialize().await.unwrap();
    conn.call_tool("spawn_grandchild", json!({})).await.unwrap();
    let pid: i32 = std::fs::read_to_string(dir.path().join("grandchild.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(pid_alive(pid));
    conn.shutdown().await;
    for _ in 0..100 {
        if !pid_alive(pid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("grandchild {pid} survived shutdown");
}

#[cfg(unix)]
#[tokio::test]
async fn dropping_the_connection_kills_the_server_group() {
    if !python_available() {
        return;
    }
    let dir = tempdir().unwrap();
    let conn = McpConnection::spawn_stdio_in(&config(dir.path(), false), dir.path()).unwrap();
    conn.initialize().await.unwrap();
    conn.call_tool("spawn_grandchild", json!({})).await.unwrap();
    let pid: i32 = std::fs::read_to_string(dir.path().join("grandchild.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    drop(conn);
    for _ in 0..100 {
        if !pid_alive(pid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("grandchild {pid} survived drop");
}

#[tokio::test]
async fn stdio_servers_run_through_the_sandbox_when_one_works() {
    if !python_available() || epicradle_sandbox::probe_sandbox().await.is_err() {
        // No usable OS sandbox here (for example, already inside one).
        return;
    }
    let dir = tempdir().unwrap();
    let conn = McpConnection::spawn_stdio_in(&config(dir.path(), true), dir.path()).unwrap();
    conn.initialize().await.unwrap();
    assert_eq!(
        conn.call_tool("x", json!({"s": 1})).await.unwrap().content,
        "echo:{\"s\": 1}"
    );
    conn.shutdown().await;
}
