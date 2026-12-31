//! Wording the dashboard shows to people: the API names chats the way the dashboard and the
//! terminal UI do, and its errors say what to do.

use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use epicradle_harness::load_workspace_harness;
use epicradle_runtime::{
    ApprovalMode, KernelConfig, KernelService, LocalKernel, MockProvider, ToolRegistry,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::BudgetLimits;
use epicradle_web::{WebServerConfig, WebServerHandle, spawn_web_server};
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;

async fn api(h: &WebServerHandle, method: &str, target: &str, body: Option<Value>) -> (u16, Value) {
    let bytes = body.map_or_default(|v| serde_json::to_vec(&v).unwrap());
    let mut req = format!(
        "{method} {target} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nConnection: close\r\n",
        h.addr, h.auth_token
    );
    if method != "GET" {
        req.push_str("X-epiCradle-CSRF: 1\r\nContent-Type: application/json\r\n");
    }
    let _ = write!(req, "Content-Length: {}\r\n\r\n", bytes.len());
    let mut stream = TcpStream::connect(h.addr).await.unwrap();
    // One write for the head and the body. Sent apart, a refusal that needs no body (a missing
    // token) can close the connection before the body arrives, and the reply is lost to a reset.
    let mut wire = req.into_bytes();
    wire.extend_from_slice(&bytes);
    stream.write_all(&wire).await.unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw).into_owned();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .expect("status line");
    let body = text.split_once("\r\n\r\n").map_or("", |(_, b)| b);
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}

async fn server() -> (tempfile::TempDir, WebServerHandle) {
    let dir = tempdir().unwrap();
    let kernel: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: dir.path().to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AutoApproveAll,
            max_tokens: 1024,
        },
        EventStore::open_in_memory().unwrap(),
        CasStore::open(dir.path().join(".cas")).unwrap(),
        Arc::new(MockProvider::scripted(vec![])),
        ToolRegistry::with_builtins(),
        load_workspace_harness(dir.path()).unwrap(),
    ));
    let handle = spawn_web_server(
        kernel,
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            ..WebServerConfig::default()
        },
        CancellationToken::new(),
    )
    .await
    .unwrap();
    (dir, handle)
}

#[tokio::test]
async fn a_new_chat_without_a_title_is_called_new_chat() {
    let (_dir, handle) = server().await;
    let (status, created) = api(&handle, "POST", "/api/sessions", Some(json!({}))).await;
    assert_eq!(status, 200);
    assert_eq!(created["title"], "New chat");
}

#[tokio::test]
async fn chat_errors_use_the_word_chat() {
    let (_dir, handle) = server().await;
    let (status, body) = api(&handle, "GET", "/api/sessions/not-an-id/swarm", None).await;
    assert_eq!(status, 400);
    assert_eq!(body["error"], "invalid chat id");
}
