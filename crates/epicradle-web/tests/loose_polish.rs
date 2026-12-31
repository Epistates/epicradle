//! The Policy view's standing approvals and the step limit, over the HTTP API.

use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use epicradle_harness::load_workspace_harness;
use epicradle_runtime::{
    ApprovalMode, KernelConfig, KernelService, LocalKernel, MockProvider, ProviderDelta,
    ToolRegistry,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::{BudgetLimits, FinishReason, ToolCall, ToolCallId};
use epicradle_web::{WebServerConfig, WebServerHandle, spawn_web_server};
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;

async fn request(
    h: &WebServerHandle,
    method: &str,
    target: &str,
    body: Option<Value>,
    auth: bool,
) -> (u16, Value) {
    let bytes = body.map_or_default(|v| serde_json::to_vec(&v).unwrap());
    let mut req = format!("{method} {target} HTTP/1.1\r\nHost: {}\r\n", h.addr);
    if auth {
        let _ = write!(req, "Authorization: Bearer {}\r\n", h.auth_token);
    }
    req.push_str("Connection: close\r\n");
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

async fn api(h: &WebServerHandle, method: &str, target: &str, body: Option<Value>) -> (u16, Value) {
    request(h, method, target, body, true).await
}

async fn server(
    script: Vec<Vec<ProviderDelta>>,
) -> (tempfile::TempDir, WebServerHandle, Arc<dyn KernelService>) {
    let dir = tempdir().unwrap();
    let kernel: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: dir.path().to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AskAllMutating,
            max_tokens: 1024,
        },
        EventStore::open_in_memory().unwrap(),
        CasStore::open(dir.path().join(".cas")).unwrap(),
        Arc::new(MockProvider::scripted(script)),
        ToolRegistry::with_builtins(),
        load_workspace_harness(dir.path()).unwrap(),
    ));
    let handle = spawn_web_server(
        Arc::clone(&kernel),
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            workspace_path: Some(dir.path().to_path_buf()),
            ..WebServerConfig::default()
        },
        CancellationToken::new(),
    )
    .await
    .unwrap();
    (dir, handle, kernel)
}

fn shell_turn(command: &str) -> Vec<Vec<ProviderDelta>> {
    vec![
        vec![
            ProviderDelta::ToolUse(ToolCall::new(
                ToolCallId::new(),
                "shell",
                json!({ "command": command }),
            )),
            ProviderDelta::Done(FinishReason::ToolUse),
        ],
        vec![
            ProviderDelta::TextDelta("done".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ],
    ]
}

#[tokio::test]
async fn a_prefix_allowed_in_the_web_is_listed_for_that_chat_only_and_can_be_revoked() {
    let (_dir, handle, kernel) = server(shell_turn("printf one")).await;
    let chat = kernel.create_session("first".into()).await.unwrap();
    let other = kernel.create_session("second".into()).await.unwrap();

    let (status, _) = api(
        &handle,
        "POST",
        &format!("/api/sessions/{}/prompt", chat.id),
        Some(json!({ "prompt": "go" })),
    )
    .await;
    assert_eq!(status, 202);
    let call_id = {
        let mut found = None;
        for _ in 0..80 {
            let (_, pending) = api(&handle, "GET", "/api/approvals", None).await;
            if let Some(first) = pending.as_array().and_then(|list| list.first()) {
                found = first["call_id"].as_str().map(str::to_owned);
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        found.expect("an approval was requested")
    };
    let (status, _) = api(
        &handle,
        "POST",
        &format!("/api/approvals/{call_id}/resolve"),
        Some(json!({ "decision": "allow_prefix" })),
    )
    .await;
    assert_eq!(status, 200);

    let grant = json!({ "kind": "prefix", "tool": "shell", "prefix": "printf" });
    let grants_url = format!("/api/sessions/{}/grants", chat.id);
    let mut listed = Value::Null;
    for _ in 0..80 {
        listed = api(&handle, "GET", &grants_url, None).await.1;
        if listed.as_array().is_some_and(|l| !l.is_empty()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(listed, json!([grant]));

    // Another chat has no such grant, so the same command would ask again there.
    let (status, none) = api(
        &handle,
        "GET",
        &format!("/api/sessions/{}/grants", other.id),
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(none, json!([]));
    let (_, wrong_chat) = api(
        &handle,
        "POST",
        &format!("/api/sessions/{}/grants/revoke", other.id),
        Some(grant.clone()),
    )
    .await;
    assert_eq!(wrong_chat, json!({ "revoked": false }));

    let (status, revoked) = api(
        &handle,
        "POST",
        &format!("/api/sessions/{}/grants/revoke", chat.id),
        Some(grant),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(revoked, json!({ "revoked": true }));
    assert_eq!(api(&handle, "GET", &grants_url, None).await.1, json!([]));
}

#[tokio::test]
async fn the_grant_routes_need_the_token_and_a_real_chat_id() {
    let (_dir, handle, kernel) = server(vec![]).await;
    let chat = kernel.create_session("chat".into()).await.unwrap();
    let url = format!("/api/sessions/{}/grants", chat.id);
    let (status, _) = request(&handle, "GET", &url, None, false).await;
    assert_eq!(status, 401);
    let (status, _) = request(
        &handle,
        "POST",
        &format!("{url}/revoke"),
        Some(json!({ "kind": "tool", "tool": "shell" })),
        false,
    )
    .await;
    assert_eq!(status, 401);
    let (status, body) = api(&handle, "GET", "/api/sessions/not-an-id/grants", None).await;
    assert_eq!(status, 400);
    assert_eq!(body["error"], "invalid chat id");
    let (status, _) = api(
        &handle,
        "POST",
        &format!("{url}/revoke"),
        Some(json!({ "kind": "nonsense" })),
    )
    .await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn the_step_limit_is_set_through_the_settings_and_reaches_the_running_kernel() {
    let (_dir, handle, kernel) = server(vec![]).await;
    let (status, settings) = api(&handle, "GET", "/api/settings", None).await;
    assert_eq!(status, 200);
    assert_eq!(settings["max_steps"], 100);

    let (status, settings) = api(
        &handle,
        "POST",
        "/api/settings",
        Some(json!({ "max_steps": 7 })),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(settings["max_steps"], 7);
    assert_eq!(kernel.max_steps(), 7);

    let (status, body) = api(
        &handle,
        "POST",
        "/api/settings",
        Some(json!({ "max_steps": 0 })),
    )
    .await;
    assert_eq!(status, 400);
    assert!(body["error"].as_str().unwrap().contains("at least 1"));
    assert_eq!(kernel.max_steps(), 7);
}
