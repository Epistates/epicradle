//! The dashboard's equivalents of the terminal's `/allow`, queued messages and `/untaint`, and
//! the way a decision's outcome reaches the Policy tab, over the HTTP API.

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
    // One write for the head and the body, so a quick refusal cannot reset the connection
    // before the body is sent.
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
    mode: ApprovalMode,
) -> (tempfile::TempDir, WebServerHandle, Arc<dyn KernelService>) {
    let dir = tempdir().unwrap();
    let kernel: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: dir.path().to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: mode,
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

/// A turn whose first step runs a shell command (which asks) and whose second step ends it.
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

/// Waits for the first approval the turn asks for.
async fn pending_call(handle: &WebServerHandle) -> String {
    for _ in 0..100 {
        let (_, pending) = api(handle, "GET", "/api/approvals", None).await;
        if let Some(call) = pending
            .as_array()
            .and_then(|list| list.first())
            .and_then(|first| first["call_id"].as_str())
        {
            return call.to_owned();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no approval was requested");
}

async fn settled_audits(handle: &WebServerHandle) -> Vec<Value> {
    let (status, snapshot) = api(handle, "GET", "/api/snapshot", None).await;
    assert_eq!(status, 200);
    snapshot["policy_snapshot"]["recent_audits"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

#[tokio::test]
async fn a_command_and_a_folder_can_be_allowed_ahead_of_a_prompt() {
    let (_dir, handle, kernel) = server(vec![], ApprovalMode::AskAllMutating).await;
    let chat = kernel.create_session("chat".into()).await.unwrap();
    let url = format!("/api/sessions/{}/grants", chat.id);

    let (status, recorded) = api(
        &handle,
        "POST",
        &url,
        Some(json!({ "kind": "always_command", "prefix": "cargo check" })),
    )
    .await;
    assert_eq!(status, 200, "{recorded}");
    assert_eq!(
        recorded,
        json!({ "kind": "always_command", "prefix": "cargo check" })
    );

    let outside = tempdir().unwrap();
    let canonical = std::fs::canonicalize(outside.path()).unwrap();
    let (status, recorded) = api(
        &handle,
        "POST",
        &url,
        Some(json!({
            "kind": "folder",
            "path": outside.path().to_string_lossy(),
            "write": false,
            "always": false,
        })),
    )
    .await;
    assert_eq!(status, 200, "{recorded}");
    assert_eq!(recorded["kind"], "folder");
    assert_eq!(recorded["path"], canonical.to_string_lossy().as_ref());
    assert_eq!(recorded["write"], false);

    let (_, listed) = api(&handle, "GET", &url, None).await;
    let listed = listed.as_array().unwrap();
    assert!(
        listed
            .iter()
            .any(|g| g["kind"] == "always_command" && g["prefix"] == "cargo check"),
        "{listed:?}"
    );
    assert!(
        listed
            .iter()
            .any(|g| g["kind"] == "folder" && g["path"] == canonical.to_string_lossy().as_ref()),
        "{listed:?}"
    );

    // What was given can be taken back with the same body the list shows.
    let (_, revoked) = api(
        &handle,
        "POST",
        &format!("{url}/revoke"),
        Some(json!({ "kind": "always_command", "prefix": "cargo check" })),
    )
    .await;
    assert_eq!(revoked, json!({ "revoked": true }));
}

#[tokio::test]
async fn the_allow_route_says_why_it_refuses() {
    let (_dir, handle, kernel) = server(vec![], ApprovalMode::AskAllMutating).await;
    let chat = kernel.create_session("chat".into()).await.unwrap();
    let url = format!("/api/sessions/{}/grants", chat.id);

    // Only a folder and a command can be given ahead of a prompt.
    let (status, body) = api(
        &handle,
        "POST",
        &url,
        Some(json!({ "kind": "tool", "tool": "shell" })),
    )
    .await;
    assert_eq!(status, 400);
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|e| e.contains("approval prompt")),
        "{body}"
    );
    let (status, body) = api(
        &handle,
        "POST",
        &url,
        Some(json!({ "kind": "folder", "path": "/definitely/not/a/folder", "write": false, "always": false })),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    let (status, _) = api(
        &handle,
        "POST",
        &url,
        Some(json!({ "kind": "always_command", "prefix": "   " })),
    )
    .await;
    assert_eq!(status, 400);
    let (status, _) = api(&handle, "POST", &url, Some(json!({ "kind": "nonsense" }))).await;
    assert_eq!(status, 400);
    let (status, body) = api(
        &handle,
        "POST",
        "/api/sessions/not-an-id/grants",
        Some(json!({ "kind": "always_command", "prefix": "ls" })),
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(body["error"], "invalid chat id");
    let (status, _) = request(
        &handle,
        "POST",
        &url,
        Some(json!({ "kind": "always_command", "prefix": "ls" })),
        false,
    )
    .await;
    assert_eq!(status, 401);

    // Plan mode is read-only, so write access to a folder is refused with the reason.
    kernel.set_approval_mode(ApprovalMode::ReadOnlyPlan);
    let outside = tempdir().unwrap();
    let (status, body) = api(
        &handle,
        "POST",
        &url,
        Some(json!({
            "kind": "folder",
            "path": outside.path().to_string_lossy(),
            "write": true,
            "always": false,
        })),
    )
    .await;
    assert_eq!(status, 400);
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|e| e.contains("Plan mode")),
        "{body}"
    );
}

#[tokio::test]
async fn a_message_queued_during_a_turn_is_read_by_it_and_can_be_taken_back() {
    let (_dir, handle, kernel) =
        server(shell_turn("printf queued"), ApprovalMode::AskAllMutating).await;
    let chat = kernel.create_session("chat".into()).await.unwrap();
    let queue = format!("/api/sessions/{}/queue", chat.id);

    // Nothing is running yet, so there is nothing to queue behind: the page sends a prompt.
    let (status, body) = api(&handle, "POST", &queue, Some(json!({ "text": "early" }))).await;
    assert_eq!(status, 409, "{body}");

    let (status, _) = api(
        &handle,
        "POST",
        &format!("/api/sessions/{}/prompt", chat.id),
        Some(json!({ "prompt": "go" })),
    )
    .await;
    assert_eq!(status, 202);
    let call_id = pending_call(&handle).await;

    let (status, body) = api(&handle, "POST", &queue, Some(json!({ "text": "   " }))).await;
    assert_eq!(status, 400, "{body}");
    let (status, dropped) = api(
        &handle,
        "POST",
        &queue,
        Some(json!({ "text": "never mind" })),
    )
    .await;
    assert_eq!(status, 200, "{dropped}");
    let (status, kept) = api(
        &handle,
        "POST",
        &queue,
        Some(json!({ "text": "  also fix the typo  " })),
    )
    .await;
    assert_eq!(status, 200, "{kept}");

    let remove = format!("{queue}/remove");
    let (_, removed) = api(
        &handle,
        "POST",
        &remove,
        Some(json!({ "id": dropped["id"] })),
    )
    .await;
    assert_eq!(removed, json!({ "removed": true }));
    let (_, again) = api(
        &handle,
        "POST",
        &remove,
        Some(json!({ "id": dropped["id"] })),
    )
    .await;
    assert_eq!(again, json!({ "removed": false }));

    let (status, _) = api(
        &handle,
        "POST",
        &format!("/api/approvals/{call_id}/resolve"),
        Some(json!({ "decision": "allow_once" })),
    )
    .await;
    assert_eq!(status, 200);

    // The turn reads the kept message before its next model request, and not the removed one.
    let events_url = format!("/api/sessions/{}/events?include_meter=1", chat.id);
    let mut read = Vec::new();
    for _ in 0..100 {
        let (_, page) = api(&handle, "GET", &events_url, None).await;
        read = page["events"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|e| {
                e["kind"]["type"] == "model_input" && e["kind"]["source"] == "queued_user_message"
            })
            .collect();
        if !read.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(read.len(), 1, "{read:?}");
    let text = read[0]["kind"]["message"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(text.ends_with("also fix the typo"), "{text}");
    assert!(!text.contains("never mind"), "{text}");
}

#[tokio::test]
async fn the_queue_routes_need_the_token_and_a_real_chat_id() {
    let (_dir, handle, kernel) = server(vec![], ApprovalMode::AskAllMutating).await;
    let chat = kernel.create_session("chat".into()).await.unwrap();
    let url = format!("/api/sessions/{}/queue", chat.id);
    let body = Some(json!({ "text": "hi" }));
    assert_eq!(
        request(&handle, "POST", &url, body.clone(), false).await.0,
        401
    );
    assert_eq!(
        request(
            &handle,
            "POST",
            &format!("{url}/remove"),
            Some(json!({ "id": 1 })),
            false
        )
        .await
        .0,
        401
    );
    let (status, reply) = api(&handle, "POST", "/api/sessions/not-an-id/queue", body).await;
    assert_eq!(status, 400);
    assert_eq!(reply["error"], "invalid chat id");
    let (status, _) = api(&handle, "POST", &format!("{url}/remove"), Some(json!({}))).await;
    assert_eq!(status, 400);
    // A message nobody holds cannot be taken back.
    let (_, removed) = api(
        &handle,
        "POST",
        &format!("{url}/remove"),
        Some(json!({ "id": 99 })),
    )
    .await;
    assert_eq!(removed, json!({ "removed": false }));
}

#[tokio::test]
async fn untaint_records_the_review_of_the_chat() {
    let (_dir, handle, kernel) = server(vec![], ApprovalMode::AskAllMutating).await;
    let chat = kernel.create_session("chat".into()).await.unwrap();
    let url = format!("/api/sessions/{}/untaint", chat.id);

    let (status, body) = api(&handle, "POST", &url, Some(json!({}))).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["policy_snapshot"]["tainted"], false);

    // The review is in the chat's history, as the operator's.
    let (_, page) = api(
        &handle,
        "GET",
        &format!("/api/sessions/{}/events?include_meter=1", chat.id),
        None,
    )
    .await;
    let review = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"]["type"] == "declassification_granted")
        .unwrap_or_else(|| panic!("no review was recorded: {page}"));
    assert_eq!(review["kind"]["scope"], "untrusted-context");
    assert_eq!(review["kind"]["granted_by"], "operator");

    assert_eq!(
        request(&handle, "POST", &url, Some(json!({})), false)
            .await
            .0,
        401
    );
    let (status, body) = api(
        &handle,
        "POST",
        "/api/sessions/not-an-id/untaint",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(body["error"], "invalid chat id");
}

#[tokio::test]
async fn the_policy_tab_learns_how_a_request_for_approval_ended() {
    let (_dir, handle, kernel) =
        server(shell_turn("printf badge"), ApprovalMode::AskAllMutating).await;
    let chat = kernel.create_session("chat".into()).await.unwrap();
    let (status, _) = api(
        &handle,
        "POST",
        &format!("/api/sessions/{}/prompt", chat.id),
        Some(json!({ "prompt": "go" })),
    )
    .await;
    assert_eq!(status, 202);
    let call_id = pending_call(&handle).await;

    // While the question is open the decision has no outcome, so the field is left out.
    let open = settled_audits(&handle).await;
    let ask = open
        .iter()
        .find(|a| a["tool_name"] == "shell" && a["effect"] == "require_approval")
        .unwrap_or_else(|| panic!("no pending decision in {open:?}"));
    assert!(ask.get("settled").is_none(), "{ask}");

    let (status, _) = api(
        &handle,
        "POST",
        &format!("/api/approvals/{call_id}/resolve"),
        Some(json!({ "decision": "allow_once" })),
    )
    .await;
    assert_eq!(status, 200);
    let mut outcome = Value::Null;
    for _ in 0..100 {
        let audits = settled_audits(&handle).await;
        if let Some(found) = audits
            .iter()
            .find(|a| a["tool_name"] == "shell" && a["effect"] == "require_approval")
            && found.get("settled").is_some()
        {
            outcome = found["settled"].clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(outcome, "approved");
}
