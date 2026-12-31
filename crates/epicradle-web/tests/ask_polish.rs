//! A question from the model shows up in the dashboard, is answered over the API, and is never an
//! approval.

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

fn call(name: &str, args: Value) -> Vec<ProviderDelta> {
    vec![
        ProviderDelta::ToolUse(ToolCall::new(ToolCallId::new(), name, args)),
        ProviderDelta::Done(FinishReason::ToolUse),
    ]
}

async fn server(turns: Vec<Vec<ProviderDelta>>) -> (tempfile::TempDir, WebServerHandle, String) {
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
        Arc::new(MockProvider::scripted(turns)),
        ToolRegistry::with_builtins(),
        load_workspace_harness(dir.path()).unwrap(),
    ));
    let session = kernel.create_session("Question".into()).await.unwrap();
    let handle = spawn_web_server(
        kernel,
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            workspace_path: Some(dir.path().to_path_buf()),
            ..WebServerConfig::default()
        },
        CancellationToken::new(),
    )
    .await
    .unwrap();
    (dir, handle, session.id.to_string())
}

/// Waits until the dashboard lists a pending prompt and returns it.
async fn pending_prompt(h: &WebServerHandle) -> Value {
    for _ in 0..80 {
        let (_, list) = api(h, "GET", "/api/approvals", None).await;
        if let Some(first) = list.as_array().and_then(|a| a.first()) {
            return first.clone();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no prompt appeared");
}

async fn ask_result(h: &WebServerHandle, sid: &str) -> String {
    for _ in 0..80 {
        let (_, events) = api(h, "GET", &format!("/api/sessions/{sid}/events"), None).await;
        for event in events.as_array().cloned().unwrap_or_default() {
            if event["kind"]["type"] == "tool_call_completed"
                && event["kind"]["tool_name"] == "ask_user"
            {
                return event["kind"]["output"]["content"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the question never got a result");
}

#[tokio::test]
async fn a_question_is_listed_answered_and_is_not_an_approval() {
    let (_dir, h, sid) = server(vec![
        call(
            "ask_user",
            json!({"question": "Which database?", "options": [{"label": "Postgres"}, {"label": "SQLite", "description": "A file"}]}),
        ),
        vec![
            ProviderDelta::TextDelta("noted".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ],
    ])
    .await;
    let (status, _) = api(
        &h,
        "POST",
        &format!("/api/sessions/{sid}/prompt"),
        Some(json!({"prompt": "pick one"})),
    )
    .await;
    assert_eq!(status, 202);

    let prompt = pending_prompt(&h).await;
    let call_id = prompt["call_id"].as_str().unwrap().to_owned();
    assert_eq!(prompt["question"]["question"], "Which database?");
    assert_eq!(prompt["question"]["options"][1]["label"], "SQLite");
    assert_eq!(prompt["question"]["options"][1]["description"], "A file");
    assert_eq!(prompt["question"]["multi_select"], false);

    // The chat shows as needing input, not approval.
    let (_, board) = api(&h, "GET", "/api/sessions/board", None).await;
    let item = board["projects"][0]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["session"]["id"] == sid.as_str())
        .expect("the chat is on the board")
        .clone();
    assert_eq!(item["state"], "needs_input", "{item}");

    // Approving a question is refused: an answer is not an approval, and the other way round.
    let (status, body) = api(
        &h,
        "POST",
        &format!("/api/approvals/{call_id}/resolve"),
        Some(json!({"decision": "allow_session"})),
    )
    .await;
    assert_eq!(status, 409, "{body}");
    let (status, _) = api(
        &h,
        "POST",
        &format!("/api/questions/{call_id}/answer"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, 400, "an empty answer is refused");

    let (status, body) = api(
        &h,
        "POST",
        &format!("/api/questions/{call_id}/answer"),
        Some(json!({"answer": "SQLite"})),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["outcome"], "answered");
    let result = ask_result(&h, &sid).await;
    assert!(result.contains("The user answered: SQLite"), "{result}");

    // Nothing is left open, and a second answer finds nothing.
    let (_, list) = api(&h, "GET", "/api/approvals", None).await;
    assert_eq!(list.as_array().unwrap().len(), 0);
    let (status, _) = api(
        &h,
        "POST",
        &format!("/api/questions/{call_id}/answer"),
        Some(json!({"answer": "again"})),
    )
    .await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn skipping_a_question_over_the_api_lets_the_model_carry_on() {
    let (_dir, h, sid) = server(vec![
        call("ask_user", json!({"question": "Tabs or spaces?"})),
        vec![
            ProviderDelta::TextDelta("spaces then".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ],
    ])
    .await;
    api(
        &h,
        "POST",
        &format!("/api/sessions/{sid}/prompt"),
        Some(json!({"prompt": "format it"})),
    )
    .await;
    let prompt = pending_prompt(&h).await;
    let call_id = prompt["call_id"].as_str().unwrap();
    let (status, body) = api(
        &h,
        "POST",
        &format!("/api/questions/{call_id}/answer"),
        Some(json!({"declined": true})),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let result = ask_result(&h, &sid).await;
    assert!(result.contains("chose not to answer"), "{result}");
}

#[tokio::test]
async fn an_approval_cannot_be_answered_as_a_question() {
    let (_dir, h, sid) = server(vec![
        call("write_file", json!({"path": "a.txt", "content": "x"})),
        vec![
            ProviderDelta::TextDelta("ok".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ],
    ])
    .await;
    api(
        &h,
        "POST",
        &format!("/api/sessions/{sid}/prompt"),
        Some(json!({"prompt": "write it"})),
    )
    .await;
    let prompt = pending_prompt(&h).await;
    assert!(prompt.get("question").is_none());
    let call_id = prompt["call_id"].as_str().unwrap();
    let (status, _) = api(
        &h,
        "POST",
        &format!("/api/questions/{call_id}/answer"),
        Some(json!({"answer": "yes, allow it"})),
    )
    .await;
    assert_eq!(status, 409);
    // The approval is still waiting.
    let (_, list) = api(&h, "GET", "/api/approvals", None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    let (status, _) = api(
        &h,
        "POST",
        &format!("/api/approvals/{call_id}/resolve"),
        Some(json!({"decision": "deny"})),
    )
    .await;
    assert_eq!(status, 200);
}
