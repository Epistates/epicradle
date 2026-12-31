#![allow(clippy::disallowed_methods)] // tests may spawn helper programs directly
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::str::FromStr as _;
use std::sync::Arc;
use std::time::Duration;

use epicradle_harness::load_workspace_harness;
use epicradle_runtime::{
    ApprovalMode, ConnectLlmProvider, CrossProjectCoordinator, KernelConfig, KernelService,
    LocalKernel, MockProvider, ProviderDelta, ToolRegistry,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::{
    ActionCardKind, ArtifactKind, AttentionLevel, BudgetLimits, CardActionOption, DeployTargetKind,
    EpiCradleCredentials, FinishReason, GlobalBotStore, MemoryTier, ModelClassConfig,
    ProviderEndpointsConfig, ToolCall, ToolCallId,
};
use epicradle_web::{KernelFactory, WebError, WebServerConfig, spawn_web_server};
use futures::StreamExt as _;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;

async fn connect_ws(
    addr: SocketAddr,
    subprotocol: &str,
) -> (
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>,
    tokio_tungstenite::tungstenite::handshake::client::Response,
) {
    let mut req = format!("ws://{addr}/ws/events")
        .into_client_request()
        .unwrap();
    req.headers_mut()
        .insert("Sec-WebSocket-Protocol", subprotocol.parse().unwrap());
    tokio_tungstenite::connect_async(req).await.unwrap()
}

async fn read_ws_json<S>(ws: &mut S) -> Option<Value>
where
    S: futures::Stream<Item = Result<WsMessage, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    while let Some(msg) = ws.next().await {
        match msg.unwrap() {
            WsMessage::Text(text) => return serde_json::from_str(text.as_str()).ok(),
            WsMessage::Binary(bin) => return serde_json::from_slice(&bin).ok(),
            WsMessage::Ping(_) | WsMessage::Pong(_) | WsMessage::Frame(_) => {}
            WsMessage::Close(_) => return None,
        }
    }
    None
}

use tokio_util::sync::CancellationToken;

struct RawHttpReply {
    status: u16,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

fn now_secs() -> i64 {
    jiff::Timestamp::now().as_second()
}

fn build_test_kernel() -> (tempfile::TempDir, Arc<dyn KernelService>) {
    let dir = tempdir().unwrap();
    let cas = CasStore::open(dir.path().join(".cas")).unwrap();
    let store = EventStore::open_in_memory().unwrap();
    let harness = load_workspace_harness(dir.path()).unwrap();
    let provider = Arc::new(MockProvider::scripted(vec![]));
    let kernel: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: dir.path().to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AskAllMutating,
            max_tokens: 2048,
        },
        store,
        cas,
        provider,
        ToolRegistry::with_builtins(),
        harness,
    ));
    (dir, kernel)
}

async fn send_raw_http(
    addr: SocketAddr,
    method: &str,
    target: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> RawHttpReply {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let mut has_host = false;
    let mut req = format!("{method} {target} HTTP/1.1\r\n");
    for &(k, v) in extra_headers {
        if k.eq_ignore_ascii_case("host") {
            has_host = true;
        }
        req.push_str(k);
        req.push_str(": ");
        req.push_str(v);
        req.push_str("\r\n");
    }
    if !has_host {
        let _ = write!(req, "Host: {addr}\r\n");
    }
    if !body.is_empty() {
        let _ = write!(req, "Content-Length: {}\r\n", body.len());
    }
    req.push_str("Connection: close\r\n\r\n");

    // One write for the head and the body. Sent apart, a refusal that needs no body (a missing
    // token) can close the connection before the body arrives, and the reply is lost to a reset.
    let mut wire = req.into_bytes();
    wire.extend_from_slice(body);
    stream.write_all(&wire).await.unwrap();
    stream.flush().await.unwrap();

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader.read_line(&mut status_line).await.unwrap();
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .expect("valid HTTP status line");

    let mut headers = BTreeMap::new();
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await.unwrap();
        if n == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }

    let content_len = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    let mut reply_body = vec![0u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut reply_body).await.unwrap();
    }

    RawHttpReply {
        status,
        headers,
        body: reply_body,
    }
}

async fn api_json(
    addr: SocketAddr,
    token: &str,
    method: &str,
    target: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let auth = format!("Bearer {token}");
    let bytes = body
        .as_ref()
        .map_or_default(|v| serde_json::to_vec(v).unwrap());
    let mut hdrs = vec![("Authorization", auth.as_str())];
    if method != "GET" {
        hdrs.push(("X-epiCradle-CSRF", "1"));
        hdrs.push(("Content-Type", "application/json"));
    }
    let reply = send_raw_http(addr, method, target, &hdrs, &bytes).await;
    let parsed: Value = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
    (reply.status, parsed)
}

#[tokio::test]
async fn security_rejects_unauthenticated_and_non_loopback_without_token() {
    let (_dir, kernel) = build_test_kernel();
    let cancel = CancellationToken::new();

    // Non-loopback bind without auth token MUST fail immediately.
    let err = spawn_web_server(
        Arc::clone(&kernel),
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
            auth_token: None,
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, WebError::InsecureRemoteBind(_)));

    let handle = spawn_web_server(
        kernel,
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    // Public routes succeed with CSP headers without auth.
    let root = send_raw_http(handle.addr, "GET", "/", &[], &[]).await;
    assert_eq!(root.status, 200);
    assert!(root.headers.contains_key("content-security-policy"));

    let health = send_raw_http(handle.addr, "GET", "/api/health", &[], &[]).await;
    assert_eq!(health.status, 200);
    let health_json: Value = serde_json::from_slice(&health.body).unwrap();
    assert_eq!(health_json, json!({ "ok": true }));

    // Private routes without token fail 401; wrong token fails 401.
    let unauth = send_raw_http(handle.addr, "GET", "/api/snapshot", &[], &[]).await;
    assert_eq!(unauth.status, 401);

    let wrong = send_raw_http(
        handle.addr,
        "GET",
        "/api/snapshot",
        &[("Authorization", "Bearer wrong-token")],
        &[],
    )
    .await;
    assert_eq!(wrong.status, 401);

    cancel.cancel();
}

#[tokio::test]
async fn csrf_and_dns_rebinding_protection_blocks_malicious_origins_and_hosts() {
    let (_dir, kernel) = build_test_kernel();
    let cancel = CancellationToken::new();
    let handle = spawn_web_server(
        kernel,
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();
    let auth = format!("Bearer {}", handle.auth_token);

    // Evil Host header (DNS rebinding) rejected even on GET /
    let rebind = send_raw_http(
        handle.addr,
        "GET",
        "/",
        &[("Host", "evil.attacker.com:8787")],
        &[],
    )
    .await;
    assert_eq!(rebind.status, 403);

    // Evil Origin rejected on /api/snapshot
    let bad_origin = send_raw_http(
        handle.addr,
        "GET",
        "/api/snapshot",
        &[
            ("Authorization", auth.as_str()),
            ("Origin", "https://evil.example"),
        ],
        &[],
    )
    .await;
    assert_eq!(bad_origin.status, 403);

    // Same loopback port Origin allowed when authenticated
    let ok_origin_val = format!("http://localhost:{}", handle.addr.port());
    let ok_origin = send_raw_http(
        handle.addr,
        "GET",
        "/api/snapshot",
        &[
            ("Authorization", auth.as_str()),
            ("Origin", ok_origin_val.as_str()),
        ],
        &[],
    )
    .await;
    assert_eq!(ok_origin.status, 200);

    // Mutating POST without X-epiCradle-CSRF: 1 rejected 403
    let missing_csrf = send_raw_http(
        handle.addr,
        "POST",
        "/api/policy/mode",
        &[
            ("Authorization", auth.as_str()),
            ("Content-Type", "application/json"),
        ],
        br#"{"mode":"plan"}"#,
    )
    .await;
    assert_eq!(missing_csrf.status, 403);

    cancel.cancel();
}

#[tokio::test]
async fn snapshot_and_action_card_resolution_parity() {
    let (_dir, kernel) = build_test_kernel();
    let sess = kernel.create_session("Inbox Session".into()).await.unwrap();

    let card = kernel
        .create_action_card(
            sess.id,
            None,
            ActionCardKind::Decision,
            AttentionLevel::Urgent,
            "Promote CI fix?".into(),
            "Tests passed on candidate patch".into(),
            json!({ "gate": "clippy" }),
            vec![
                CardActionOption {
                    id: "approve".into(),
                    label: "Approve".into(),
                    style: "primary".into(),
                },
                CardActionOption {
                    id: "dismiss".into(),
                    label: "Dismiss".into(),
                    style: "secondary".into(),
                },
            ],
        )
        .await
        .unwrap();

    let fact = kernel
        .record_memory_fact(
            sess.id,
            None,
            "build-tool".into(),
            "Use cargo test --locked".into(),
            MemoryTier::ObservedHypothesis,
            vec!["Cargo.toml".into()],
            false,
        )
        .await
        .unwrap();

    let cancel = CancellationToken::new();
    let handle = spawn_web_server(
        Arc::clone(&kernel),
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    let (status, snap) = api_json(
        handle.addr,
        &handle.auth_token,
        "GET",
        "/api/snapshot",
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(snap["pending_cards"][0]["id"], card.id.to_string());
    assert_eq!(snap["memory_facts"][0]["id"], fact.id.to_string());

    let (b_status, briefing) = api_json(
        handle.addr,
        &handle.auth_token,
        "GET",
        "/api/briefing",
        None,
    )
    .await;
    assert_eq!(b_status, 200);
    assert!(
        briefing["markdown"]
            .as_str()
            .unwrap()
            .contains("Promote CI fix?")
    );

    // Resolve card via Web API
    let resolve_path = format!("/api/cards/{}/resolve", card.id);
    let (r_status, resolved) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        &resolve_path,
        Some(json!({ "choice": "approve" })),
    )
    .await;
    assert_eq!(r_status, 200);
    assert_eq!(resolved["status"], "resolved");
    assert_eq!(resolved["resolved_choice"], "approve");

    // Promote memory fact via Web API
    let prom_path = format!("/api/memory/{}/promote", fact.id);
    let (p_status, promoted) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        &prom_path,
        Some(json!({ "target_tier": "verified_fact" })),
    )
    .await;
    assert_eq!(p_status, 200);
    assert_eq!(promoted["tier"], "verified_fact");

    cancel.cancel();
}

#[tokio::test]
async fn time_travel_xray_scrubber_and_session_fork() {
    let (_dir, kernel) = build_test_kernel();
    let cancel = CancellationToken::new();
    let handle = spawn_web_server(
        Arc::clone(&kernel),
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    let (c_status, created) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/sessions",
        Some(json!({ "title": "X-Ray Origin" })),
    )
    .await;
    assert_eq!(c_status, 200);
    let sid = created["id"].as_str().unwrap().to_owned();

    // Generate persisted session event via ActionCard creation in that session.
    kernel
        .create_action_card(
            sid.parse().unwrap(),
            None,
            ActionCardKind::Briefing,
            AttentionLevel::Digest,
            "Milestone 1".into(),
            "Summary".into(),
            json!({}),
            vec![],
        )
        .await
        .unwrap();

    let ev_path = format!("/api/sessions/{sid}/events");
    let (e_status, events) = api_json(handle.addr, &handle.auth_token, "GET", &ev_path, None).await;
    assert_eq!(e_status, 200);
    let arr = events.as_array().unwrap();
    assert_ne!(arr.len(), 0);
    let first_seq = arr[0]["seq"].as_u64().unwrap();

    let fork_path = format!("/api/sessions/{sid}/fork");
    let (f_status, forked) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        &fork_path,
        Some(json!({ "at_seq": first_seq })),
    )
    .await;
    assert_eq!(f_status, 200);
    assert_ne!(forked["id"], created["id"]);

    cancel.cancel();
}

#[tokio::test]
async fn artifact_gallery_raw_preview_sandbox_and_deploy_reap() {
    let (_dir, kernel) = build_test_kernel();
    let sess = kernel
        .create_session("Artifact Session".into())
        .await
        .unwrap();
    let html_bytes = b"<html><body><h1>epiCradle Preview</h1></body></html>";
    let artifact = kernel
        .publish_artifact(
            sess.id,
            "demo-widget".into(),
            "Demo Widget".into(),
            ArtifactKind::WebApp,
            "text/html".into(),
            html_bytes.to_vec(),
            None,
        )
        .await
        .unwrap();

    let cancel = CancellationToken::new();
    let handle = spawn_web_server(
        Arc::clone(&kernel),
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    let detail_path = format!("/api/artifacts/{}", artifact.id);
    let (d_status, detail) =
        api_json(handle.addr, &handle.auth_token, "GET", &detail_path, None).await;
    assert_eq!(d_status, 200);
    assert_eq!(detail["record"]["slug"], "demo-widget");
    assert_eq!(detail["is_binary"], false);

    // Raw preview MUST serve strict sandbox CSP
    let raw_path = format!("/api/artifacts/{}/raw", artifact.id);
    let auth = format!("Bearer {}", handle.auth_token);
    let raw = send_raw_http(
        handle.addr,
        "GET",
        &raw_path,
        &[("Authorization", auth.as_str())],
        &[],
    )
    .await;
    assert_eq!(raw.status, 200);
    assert_eq!(
        raw.headers
            .get("content-security-policy")
            .map(String::as_str),
        Some("default-src 'none'; sandbox")
    );
    assert_eq!(raw.body, html_bytes);

    // Propose deployment + resolve card + reap
    let dep_path = format!("/api/artifacts/{}/deploy", artifact.id);
    let (p_status, proposed) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        &dep_path,
        Some(json!({ "target": DeployTargetKind::LocalSandbox })),
    )
    .await;
    assert_eq!(p_status, 200);
    assert_eq!(proposed["deployment"]["artifact_slug"], "demo-widget");

    let (reap_status, reaped) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/deployments/reap",
        Some(json!({})),
    )
    .await;
    assert_eq!(reap_status, 200);
    assert!(reaped.is_array());

    cancel.cancel();
}

#[tokio::test]
async fn custom_tokens_round_trip_through_fragment_and_websocket_protocol() {
    let (_dir, kernel) = build_test_kernel();
    let cancel = CancellationToken::new();
    let handle = spawn_web_server(
        kernel,
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            auth_token: Some("a+b/c=&%".into()),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();
    let encoded = "a%2Bb%2Fc%3D%26%25";
    assert!(handle.dashboard_url().ends_with(encoded));
    let (_, response) =
        connect_ws(handle.addr, &format!("epicradle.v1, bearer-url.{encoded}")).await;
    assert_eq!(response.status().as_u16(), 101);
    cancel.cancel();
}

#[tokio::test]
async fn websocket_rfc6455_live_event_parity_and_origin_enforcement() {
    let (_dir, kernel) = build_test_kernel();
    let cancel = CancellationToken::new();
    let handle = spawn_web_server(
        Arc::clone(&kernel),
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    let page = send_raw_http(handle.addr, "GET", "/", &[], &[]).await;
    assert!(page.headers["content-security-policy"].contains("img-src 'self' data: blob:"));
    // CSWSH guard: evil Origin rejected 403 before 101 upgrade
    let bad_proto = format!("epicradle.v1, bearer.{}", handle.auth_token);
    let evil_ws = send_raw_http(
        handle.addr,
        "GET",
        "/ws/events",
        &[
            ("Upgrade", "websocket"),
            ("Connection", "Upgrade"),
            ("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ=="), // RFC 6455 example, gitleaks:allow
            ("Sec-WebSocket-Version", "13"),
            ("Sec-WebSocket-Protocol", bad_proto.as_str()),
            ("Origin", "https://malicious.site"),
        ],
        &[],
    )
    .await;
    assert_eq!(evil_ws.status, 403);

    // Valid RFC 6455 upgrade using subprotocol bearer.<token>
    let (mut ws, resp) = connect_ws(handle.addr, &bad_proto).await;
    assert_eq!(resp.status().as_u16(), 101);
    assert!(resp.headers().contains_key("sec-websocket-accept"));

    // Frame 1: hello
    let hello = read_ws_json(&mut ws).await.unwrap();
    assert_eq!(hello["type"], "hello");

    // Mutate kernel -> live broadcast arrives over WebSocket
    let sess = kernel.create_session("WS Stream".into()).await.unwrap();
    kernel
        .create_action_card(
            sess.id,
            None,
            ActionCardKind::Decision,
            AttentionLevel::ActionRequired,
            "WS Live Card".into(),
            "Verify broadcast".into(),
            json!({}),
            vec![],
        )
        .await
        .unwrap();

    let msg = tokio::time::timeout(Duration::from_secs(3), read_ws_json(&mut ws))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(msg["type"], "event");
    assert_eq!(msg["envelope"]["kind"]["type"], "action_card_created");

    cancel.cancel();
}

#[tokio::test]
async fn policy_mode_and_eval_endpoints_roundtrip() {
    let (_dir, kernel) = build_test_kernel();
    let cancel = CancellationToken::new();
    let handle = spawn_web_server(
        Arc::clone(&kernel),
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    let (m_status, mode_resp) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/policy/mode",
        Some(json!({ "mode": "plan" })),
    )
    .await;
    assert_eq!(m_status, 200);
    assert_eq!(mode_resp["approval_mode"], "plan");
    assert_eq!(kernel.approval_mode(), ApprovalMode::ReadOnlyPlan);

    let (t_status, trust_resp) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/policy/trust",
        Some(json!({ "trusted": true })),
    )
    .await;
    assert_eq!(t_status, 200);
    assert_eq!(trust_resp["policy_snapshot"]["repo_trusted"], true);

    let (e_status, eval_resp) =
        api_json(handle.addr, &handle.auth_token, "GET", "/api/eval", None).await;
    assert_eq!(e_status, 200);
    assert_eq!(eval_resp["all_passed"], true, "{eval_resp}");
    assert_eq!(eval_resp["total"], 10);

    cancel.cancel();
}

#[tokio::test]
async fn multi_project_parallel_open_create_and_isolation() {
    let (dir1, kernel1) = build_test_kernel();
    let dir2_parent = tempdir().unwrap();
    let new_proj_path = dir2_parent.path().join("parallel-alpha");

    let factory: KernelFactory = Arc::new(|ws_path: &std::path::Path| {
        let cas = CasStore::open(ws_path.join(".cas")).map_err(|e| e.to_string())?;
        let store = EventStore::open_in_memory().map_err(|e| e.to_string())?;
        let harness = load_workspace_harness(ws_path).map_err(|e| e.to_string())?;
        let provider = Arc::new(MockProvider::scripted(vec![]));
        let k: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
            KernelConfig {
                workspace: ws_path.to_path_buf(),
                budget_limits: BudgetLimits::default(),
                approval_mode: ApprovalMode::AskAllMutating,
                max_tokens: 2048,
            },
            store,
            cas,
            provider,
            ToolRegistry::with_builtins(),
            harness,
        ));
        Ok(k)
    });

    let cancel = CancellationToken::new();
    let handle = spawn_web_server(
        kernel1,
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            workspace_path: Some(dir1.path().to_path_buf()),
            kernel_factory: Some(factory),
            project_roots: vec![dir2_parent.path().to_path_buf()],
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    // 1. Create and open a brand-new project with .epicradle scaffold in parallel.
    let (o_status, opened) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/projects/open",
        Some(json!({
            "path": new_proj_path,
            "name": "Parallel Alpha",
            "create_if_missing": true,
            "init_git": false,
            "scaffold_harness": true
        })),
    )
    .await;
    assert_eq!(o_status, 200);
    assert_eq!(opened["name"], "Parallel Alpha");
    assert!(new_proj_path.join(".epicradle/AGENTS.md").is_file());
    let proj2_id = opened["id"].as_str().unwrap().to_owned();

    // 2. Both projects appear in GET /api/projects and maintain isolated sessions.
    let (l_status, list_val) = api_json(
        handle.addr,
        &handle.auth_token,
        "GET",
        "/api/projects",
        None,
    )
    .await;
    assert_eq!(l_status, 200);
    assert_eq!(list_val["projects"].as_array().unwrap().len(), 2);

    let create_p2_url = format!("/api/sessions?project={proj2_id}");
    let (s2_status, s2) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        &create_p2_url,
        Some(json!({ "title": "Isolated Project 2 Chat" })),
    )
    .await;
    assert_eq!(s2_status, 200);

    let snap2_url = format!("/api/snapshot?project={proj2_id}");
    let (_, snap1) = api_json(
        handle.addr,
        &handle.auth_token,
        "GET",
        "/api/snapshot",
        None,
    )
    .await;
    let (_, snap2) = api_json(handle.addr, &handle.auth_token, "GET", &snap2_url, None).await;
    assert_eq!(snap1["sessions"].as_array().unwrap().len(), 0);
    assert_eq!(snap2["sessions"][0]["id"], s2["id"]);

    // 3. Secondary project can be closed cleanly while primary stays protected.
    let del_url = format!("/api/projects/{proj2_id}");
    let (d_status, _) = api_json(handle.addr, &handle.auth_token, "DELETE", &del_url, None).await;
    assert_eq!(d_status, 200);

    cancel.cancel();
}

#[tokio::test]
async fn interactive_web_tool_approval_and_turn_completion_over_ws() {
    let dir = tempdir().unwrap();
    let cas = CasStore::open(dir.path().join(".cas")).unwrap();
    let store = EventStore::open_in_memory().unwrap();
    let harness = load_workspace_harness(dir.path()).unwrap();

    let call_id = ToolCallId::new();
    let provider = Arc::new(MockProvider::scripted(vec![
        vec![
            ProviderDelta::ToolUse(ToolCall::new(
                call_id,
                "write_file",
                json!({ "path": "hello.txt", "content": "Approved via Web!" }),
            )),
            ProviderDelta::Done(FinishReason::ToolUse),
        ],
        vec![
            ProviderDelta::TextDelta("Wrote hello.txt cleanly.".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ],
    ]));

    let kernel: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: dir.path().to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AskAllMutating,
            max_tokens: 2048,
        },
        store,
        cas,
        provider,
        ToolRegistry::with_builtins(),
        harness,
    ));
    let sess = kernel.create_session("Approval Turn".into()).await.unwrap();

    let cancel = CancellationToken::new();
    let handle = spawn_web_server(
        Arc::clone(&kernel),
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            workspace_path: Some(dir.path().to_path_buf()),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    // Connect WebSocket listener to observe ApprovalRequested & TurnFinished.
    let proto = format!("epicradle.v1, bearer.{}", handle.auth_token);
    let (mut ws, _) = connect_ws(handle.addr, &proto).await;
    let _ = read_ws_json(&mut ws).await.unwrap(); // hello

    let prompt_url = format!("/api/sessions/{}/prompt", sess.id);
    let (p_status, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        &prompt_url,
        Some(json!({ "prompt": "Create hello.txt" })),
    )
    .await;
    assert_eq!(p_status, 202);

    // Wait for `approval_requested` over WebSocket
    let mut requested_call_id = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(val)) =
            tokio::time::timeout(Duration::from_millis(400), read_ws_json(&mut ws)).await
            && val["type"] == "approval_requested"
        {
            requested_call_id = val["approval"]["call_id"].as_str().unwrap().to_owned();
            assert_eq!(val["approval"]["tool_name"], "write_file");
            break;
        }
    }
    assert_ne!(requested_call_id, "");

    // Resolve via POST /api/approvals/:call_id/resolve
    let resolve_url = format!("/api/approvals/{requested_call_id}/resolve");
    let (r_status, r_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        &resolve_url,
        Some(json!({ "decision": "allow_once" })),
    )
    .await;
    assert_eq!(r_status, 200);
    assert_eq!(r_body["resolved"], true);

    // Wait for `turn_finished`
    let mut saw_finished = false;
    let deadline2 = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline2 {
        if let Ok(Some(val)) =
            tokio::time::timeout(Duration::from_millis(400), read_ws_json(&mut ws)).await
            && val["type"] == "turn_finished"
        {
            saw_finished = true;
            break;
        }
    }
    assert!(saw_finished);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("hello.txt")).unwrap(),
        "Approved via Web!"
    );

    cancel.cancel();
}

#[tokio::test]
async fn workspace_files_explorer_and_sensitive_path_guard() {
    let (dir, kernel) = build_test_kernel();
    std::fs::write(dir.path().join("main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(dir.path().join(".env"), "API_KEY=supersecret\n").unwrap();

    let cancel = CancellationToken::new();
    let handle = spawn_web_server(
        kernel,
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            workspace_path: Some(dir.path().to_path_buf()),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    let (l_status, list_val) =
        api_json(handle.addr, &handle.auth_token, "GET", "/api/files", None).await;
    assert_eq!(l_status, 200);
    assert!(
        list_val["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["name"] == "main.rs")
    );

    let (r_status, file_val) = api_json(
        handle.addr,
        &handle.auth_token,
        "GET",
        "/api/files/read?path=main.rs",
        None,
    )
    .await;
    assert_eq!(r_status, 200);
    assert_eq!(file_val["content"], "fn main() {}\n");

    let (s_status, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "GET",
        "/api/files/read?path=.env",
        None,
    )
    .await;
    assert_eq!(s_status, 403);

    let (t_status, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "GET",
        "/api/files/read?path=../Cargo.toml",
        None,
    )
    .await;
    assert_eq!(t_status, 400);

    cancel.cancel();
}

#[tokio::test]
async fn session_rewind_restores_file_snapshot() {
    let dir = tempdir().unwrap();
    let target = dir.path().join("notes.txt");
    std::fs::write(&target, "before\n").unwrap();

    let cas = CasStore::open(dir.path().join(".cas")).unwrap();
    let store = EventStore::open_in_memory().unwrap();
    let harness = load_workspace_harness(dir.path()).unwrap();
    let provider = Arc::new(MockProvider::scripted(vec![
        vec![
            ProviderDelta::ToolUse(ToolCall::new(
                ToolCallId::new(),
                "edit_file",
                json!({ "path": "notes.txt", "target": "before", "replacement": "after" }),
            )),
            ProviderDelta::Done(FinishReason::ToolUse),
        ],
        vec![
            ProviderDelta::TextDelta("Updated notes.txt".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ],
    ]));

    let kernel: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: dir.path().to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AutoApproveAll,
            max_tokens: 2048,
        },
        store,
        cas,
        provider,
        ToolRegistry::with_builtins(),
        harness,
    ));
    kernel.set_workspace_trusted(true).unwrap();
    let sess = kernel.create_session("Rewind Web".into()).await.unwrap();
    kernel
        .submit_turn(
            sess.id,
            "Update notes.txt".into(),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "after\n");

    let cancel = CancellationToken::new();
    let handle = spawn_web_server(
        kernel,
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            workspace_path: Some(dir.path().to_path_buf()),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    let rewind_url = format!("/api/sessions/{}/rewind", sess.id);
    let (rw_status, rw_body) =
        api_json(handle.addr, &handle.auth_token, "POST", &rewind_url, None).await;
    assert_eq!(rw_status, 200);
    assert_eq!(rw_body["rewound_path"], "notes.txt");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "before\n");

    cancel.cancel();
}

#[tokio::test]
async fn settings_discovery_and_per_session_model_override_endpoints() {
    let dir = tempdir().unwrap();
    let home_dir = tempdir().unwrap();
    let cas = CasStore::open(dir.path().join(".cas")).unwrap();
    let store = EventStore::open_in_memory().unwrap();
    let harness = load_workspace_harness(dir.path()).unwrap();
    let provider = Arc::new(MockProvider::demo());

    let kernel: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: dir.path().to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AskAllMutating,
            max_tokens: 2048,
        },
        store,
        cas,
        provider,
        ToolRegistry::with_builtins(),
        harness,
    ));
    let sess = kernel
        .create_session("Multi-Model Session".into())
        .await
        .unwrap();

    let cancel = CancellationToken::new();
    let handle = spawn_web_server(
        kernel,
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            workspace_path: Some(dir.path().to_path_buf()),
            data_dir: Some(home_dir.path().to_path_buf()),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    let (st_get, body_get) = api_json(
        handle.addr,
        &handle.auth_token,
        "GET",
        "/api/settings",
        None,
    )
    .await;
    assert_eq!(st_get, 200);
    assert_eq!(body_get["can_save"], true);

    let (st_post, body_post) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/settings",
        Some(json!({
            "model_classes": {
                "orchestrator": "lmstudio/qwen/qwen4-35b-a3b",
                "coder": "lmstudio/qwen/qwen4-35b-a3b",
                "lite": "lmstudio/qwen3.5-0.8b-weight-space-programming",
                "reviewer": "bedrock/us.anthropic.claude-sonnet-4-20250514-v1:0"
            },
            "providers": {
                "lmstudio_url": "http://127.0.0.1:1234",
                "lmstudio_servers": {"office":"http://192.168.2.15:1234"},
                "bedrock_region": "us-east-1"
            }
        })),
    )
    .await;
    assert_eq!(st_post, 200);
    assert_eq!(
        body_post["active_model_classes"]["lite"],
        "lmstudio/qwen3.5-0.8b-weight-space-programming"
    );
    assert_eq!(
        body_post["settings"]["providers"]["lmstudio_servers"]["office"],
        "http://192.168.2.15:1234"
    );
    let config_path = home_dir.path().join("config.json");
    let saved = std::fs::read(&config_path).unwrap();
    for invalid in [
        json!({"office":"http://example.org"}),
        json!({"bad/name":"http://127.0.0.1:1234"}),
    ] {
        let (status, _) = api_json(
            handle.addr,
            &handle.auth_token,
            "POST",
            "/api/settings",
            Some(json!({"providers":{"lmstudio_servers":invalid}})),
        )
        .await;
        assert_eq!(status, 400);
        assert_eq!(std::fs::read(&config_path).unwrap(), saved);
    }
    assert!(home_dir.path().join("config.json").is_file());

    let (snap_st, snap_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "GET",
        "/api/snapshot",
        None,
    )
    .await;
    assert_eq!(snap_st, 200);
    assert_eq!(
        snap_body["model_classes"]["orchestrator"],
        "lmstudio/qwen/qwen4-35b-a3b"
    );

    let (disc_st, disc_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "GET",
        "/api/models/discover",
        None,
    )
    .await;
    assert_eq!(disc_st, 200);
    assert!(disc_body["providers"].is_array());
    assert!(disc_body["models"].is_array());

    let sess_model_url = format!("/api/sessions/{}/model", sess.id);
    let (sm_st, sm_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        &sess_model_url,
        Some(json!({
            "model": "bedrock/us.anthropic.claude-sonnet-4-20250514-v1:0",
            "model_classes": {
                "orchestrator": "bedrock/us.anthropic.claude-sonnet-4-20250514-v1:0",
                "lite": "lmstudio/qwen3.5-0.8b-weight-space-programming"
            }
        })),
    )
    .await;
    assert_eq!(sm_st, 200);
    assert_eq!(
        sm_body["model"],
        "bedrock/us.anthropic.claude-sonnet-4-20250514-v1:0"
    );
    assert_eq!(
        sm_body["model_classes"]["lite"],
        "lmstudio/qwen3.5-0.8b-weight-space-programming"
    );

    let (refreshed_st, refreshed_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "GET",
        "/api/snapshot",
        None,
    )
    .await;
    assert_eq!(refreshed_st, 200);
    assert_eq!(
        refreshed_body["sessions"][0]["model"],
        "bedrock/us.anthropic.claude-sonnet-4-20250514-v1:0"
    );

    cancel.cancel();
}

#[tokio::test]
async fn lead_crewmate_session_board_rename_and_archive_endpoints() {
    let dir = tempdir().unwrap();
    let cas = CasStore::open(dir.path().join(".cas")).unwrap();
    let store = EventStore::open_in_memory().unwrap();
    let harness = load_workspace_harness(dir.path()).unwrap();
    let provider = Arc::new(MockProvider::demo());

    let kernel: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: dir.path().to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AskAllMutating,
            max_tokens: 2048,
        },
        store,
        cas,
        provider,
        ToolRegistry::with_builtins(),
        harness,
    ));

    let cancel = CancellationToken::new();
    let handle = spawn_web_server(
        kernel,
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            workspace_path: Some(dir.path().to_path_buf()),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    // Ensure lead crewmate is idempotent.
    let (st1, lead1) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/crewmates/lead",
        Some(json!({})),
    )
    .await;
    assert_eq!(st1, 200);
    assert_eq!(lead1["slug"], "lead");
    let (st2, lead2) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/crewmates/lead",
        Some(json!({})),
    )
    .await;
    assert_eq!(st2, 200);
    assert_eq!(lead1["id"], lead2["id"]);
    let sid = lead1["front_desk_session_id"].as_str().unwrap();

    // Rename session
    let rename_url = format!("/api/sessions/{sid}/rename");
    let (rn_st, rn_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        &rename_url,
        Some(json!({ "title": "Auth Refactor Lead" })),
    )
    .await;
    assert_eq!(rn_st, 200);
    assert_eq!(rn_body["title"], "Auth Refactor Lead");

    // Archive and check global board
    let arch_url = format!("/api/sessions/{sid}/archive");
    let (ar_st, ar_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        &arch_url,
        Some(json!({ "archived": true })),
    )
    .await;
    assert_eq!(ar_st, 200);
    assert!(ar_body["archived_at"].is_string());

    let (bd_st, bd_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "GET",
        "/api/sessions/board",
        None,
    )
    .await;
    assert_eq!(bd_st, 200);
    assert_eq!(bd_body["projects"][0]["sessions"][0]["state"], "archived");

    // Revive and verify ready on snapshot
    let (revive_st, revive_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        &arch_url,
        Some(json!({ "archived": false })),
    )
    .await;
    assert_eq!(revive_st, 200);
    assert!(revive_body["archived_at"].is_null());

    let (snap_st, snap_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "GET",
        "/api/snapshot",
        None,
    )
    .await;
    assert_eq!(snap_st, 200);
    assert_eq!(snap_body["session_board"][0]["state"], "ready");
    assert_eq!(snap_body["session_board"][0]["crewmate_slug"], "lead");

    cancel.cancel();
}

#[tokio::test]
async fn provider_discovery_errors_and_credential_storage_never_leak_secrets() {
    let ws_dir = tempdir().unwrap();
    let home_dir = tempdir().unwrap();
    let cas = CasStore::open(home_dir.path().join(".cas")).unwrap();
    let store = EventStore::open_in_memory().unwrap();
    let harness = load_workspace_harness(ws_dir.path()).unwrap();
    // Saving a key lists that provider's models. Point the provider at a closed local port, so
    // the test never sends its made-up key to a real service.
    let closed_port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let endpoints = ProviderEndpointsConfig {
        anthropic_base_url: Some(format!("http://127.0.0.1:{closed_port}")),
        ..ProviderEndpointsConfig::default()
    };
    let provider: Arc<dyn epicradle_runtime::LlmProvider> =
        Arc::new(ConnectLlmProvider::hub(&endpoints, "").unwrap());

    let kernel: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: ws_dir.path().to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AskAllMutating,
            max_tokens: 2048,
        },
        store,
        cas,
        provider,
        ToolRegistry::with_builtins(),
        harness,
    ));

    let cancel = CancellationToken::new();
    let handle = spawn_web_server(
        kernel,
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            workspace_path: Some(ws_dir.path().to_path_buf()),
            data_dir: Some(home_dir.path().to_path_buf()),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    // Local runtime without API keys rejects credential storage cleanly.
    let (bad_st, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/credentials",
        Some(json!({ "provider": "lmstudio", "api_key": "not-needed" })),
    )
    .await;
    assert_eq!(bad_st, 400);

    // Provider-specific discovery returns explicit error when unconfigured.
    if std::env::var_os("DEEPSEEK_API_KEY").is_none() {
        let (disc_st, disc_body) = api_json(
            handle.addr,
            &handle.auth_token,
            "GET",
            "/api/models/discover?provider=deepseek",
            None,
        )
        .await;
        assert_eq!(disc_st, 200);
        assert_eq!(disc_body["provider"], "deepseek");
        assert_eq!(disc_body["models"], json!([]));
        assert!(
            disc_body["error"]
                .as_str()
                .is_some_and(|e| e.contains("DEEPSEEK_API_KEY")),
            "expected credential hint error, got: {disc_body:?}"
        );
    }

    // Store an API key securely in credentials.json and verify zero echo in HTTP responses.
    let secret = "epicradle-secret-anthropic-token-xyz";
    let (save_st, save_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/credentials",
        Some(json!({ "provider": "anthropic", "api_key": secret })),
    )
    .await;
    assert_eq!(save_st, 200);
    assert_eq!(save_body["saved"], true);
    assert_eq!(save_body["cleared"], false);
    assert_eq!(save_body["provider"], "anthropic");
    assert!(!save_body.to_string().contains(secret));

    let cred_path = EpiCradleCredentials::path(home_dir.path());
    assert!(cred_path.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&cred_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    let (settings_st, settings_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "GET",
        "/api/settings",
        None,
    )
    .await;
    assert_eq!(settings_st, 200);
    assert!(!settings_body.to_string().contains(secret));
    let entry = settings_body["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "anthropic")
        .unwrap();
    assert_eq!(entry["configured"], true);
    if std::env::var_os("ANTHROPIC_API_KEY").is_none() {
        assert_eq!(entry["credential_source"], "stored");
    }

    // Clearing the key removes it cleanly.
    let (clear_st, clear_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/credentials",
        Some(json!({ "provider": "anthropic", "api_key": "" })),
    )
    .await;
    assert_eq!(clear_st, 200);
    assert_eq!(clear_body["cleared"], true);

    cancel.cancel();
}

#[tokio::test]
async fn global_bots_dispatch_track_signal_and_cleanup_across_projects() {
    let root = tempdir().unwrap();
    let ws_a = root.path().join("alpha-repo");
    std::fs::create_dir_all(&ws_a).unwrap();
    let home_dir = tempdir().unwrap();

    let proj_provider = Arc::new(MockProvider::scripted(vec![vec![
        ProviderDelta::TextDelta("Alpha repo audit complete.".into()),
        ProviderDelta::Done(FinishReason::Stop),
    ]]));
    let proj_kernel: Arc<dyn KernelService> = Arc::new(
        LocalKernel::new(
            KernelConfig {
                workspace: ws_a.clone(),
                budget_limits: BudgetLimits::default(),
                approval_mode: ApprovalMode::AutoApproveAll,
                max_tokens: 2048,
            },
            EventStore::open_in_memory().unwrap(),
            CasStore::open(ws_a.join(".cas")).unwrap(),
            proj_provider,
            ToolRegistry::with_builtins(),
            load_workspace_harness(&ws_a).unwrap(),
        )
        .with_model_classes(ModelClassConfig {
            orchestrator: Some("mock/orch".into()),
            coder: Some("mock/worker".into()),
            ..ModelClassConfig::default()
        }),
    );

    let bot_dir = home_dir.path().join("bots");
    std::fs::create_dir_all(&bot_dir).unwrap();
    let bot_factory: epicradle_web::BotKernelFactory =
        Arc::new(move |coord: Arc<dyn CrossProjectCoordinator>| {
            let bot_provider = Arc::new(MockProvider::scripted(vec![
                vec![
                    ProviderDelta::ToolUse(ToolCall::new(
                        ToolCallId::new(),
                        "bot_dispatch",
                        json!({
                            "project": "alpha-repo",
                            "title": "Audit Alpha",
                            "agent_class": "coder",
                            "task": "Run checks in alpha-repo",
                            "wait": true
                        }),
                    )),
                    ProviderDelta::ToolUse(ToolCall::new(
                        ToolCallId::new(),
                        "bot_sessions",
                        json!({ "include_archived": true }),
                    )),
                    ProviderDelta::Done(FinishReason::ToolUse),
                ],
                vec![
                    ProviderDelta::TextDelta("CTO completed alpha-repo audit.".into()),
                    ProviderDelta::Done(FinishReason::Stop),
                ],
            ]));
            let k = LocalKernel::new(
                KernelConfig {
                    workspace: bot_dir.clone(),
                    budget_limits: BudgetLimits::default(),
                    approval_mode: ApprovalMode::AutoApproveAll,
                    max_tokens: 2048,
                },
                EventStore::open_in_memory().unwrap(),
                CasStore::open(bot_dir.join(".bot_cas")).unwrap(),
                bot_provider,
                ToolRegistry::with_builtins().with_bot_tools(),
                load_workspace_harness(&bot_dir).unwrap(),
            )
            .with_model_classes(ModelClassConfig {
                orchestrator: Some("mock/orch".into()),
                coder: Some("mock/worker".into()),
                ..ModelClassConfig::default()
            })
            .with_cross_project_coordinator(coord);
            Ok(Arc::new(k) as Arc<dyn KernelService>)
        });

    let cancel = CancellationToken::new();
    let handle = spawn_web_server(
        proj_kernel,
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            workspace_path: Some(ws_a.clone()),
            data_dir: Some(home_dir.path().to_path_buf()),
            bot_kernel_factory: Some(bot_factory),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    // Default `lead` Bot is auto-seeded and persisted in bots.json.
    let (list_st, list_body) =
        api_json(handle.addr, &handle.auth_token, "GET", "/api/bots", None).await;
    assert_eq!(list_st, 200);
    assert_eq!(list_body["bots"][0]["slug"], "lead");

    // Create a persistent CTO Bot.
    let (create_status, create_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/bots",
        Some(json!({
            "slug": "cto",
            "display_name": "CTO Bot",
            "role": "Cross-repo engineering oversight",
            "instructions": "Delegate tasks to worker sessions."
        })),
    )
    .await;
    assert_eq!(create_status, 200);
    assert_eq!(create_body["slug"], "cto");
    let bots_file = GlobalBotStore::load_file(&GlobalBotStore::path(home_dir.path())).unwrap();
    assert!(bots_file.bots.iter().any(|b| b.slug == "cto"));

    // Prompt CTO Bot to dispatch work to alpha-repo.
    let (pr_st, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/bots/cto/prompt",
        Some(json!({ "prompt": "Audit alpha-repo and report back" })),
    )
    .await;
    assert_eq!(pr_st, 200);

    // Poll briefly until Bot front-desk turn finishes and high-signal update is recorded.
    let mut detail_body = json!({});
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let (d_st, d_json) = api_json(
            handle.addr,
            &handle.auth_token,
            "GET",
            "/api/bots/cto",
            None,
        )
        .await;
        assert_eq!(d_st, 200);
        if !d_json["running"].as_bool().unwrap_or(true)
            && !d_json["tasks"].as_array().unwrap().is_empty()
            && !d_json["signals"].as_array().unwrap().is_empty()
        {
            detail_body = d_json;
            break;
        }
    }
    assert_eq!(detail_body["tasks"][0]["title"], "Audit Alpha");
    assert_eq!(detail_body["tasks"][0]["project_name"], "alpha-repo");
    assert_eq!(detail_body["tasks"][0]["model"], "mock/worker");
    assert_eq!(detail_body["signals"][0]["kind"], "completed");

    // Clear finished worker sessions via cleanup endpoint and verify archived state.
    let (cleanup_status, cleanup_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/bots/cto/cleanup",
        Some(json!({})),
    )
    .await;
    assert_eq!(cleanup_status, 200);
    assert_eq!(cleanup_body["archived_count"], 1);

    let (d2_st, d2_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "GET",
        "/api/bots/cto",
        None,
    )
    .await;
    assert_eq!(d2_st, 200);
    assert_eq!(d2_body["tasks"][0]["state"], "archived");

    let (sig_st, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/bots/cto/signals/clear",
        Some(json!({})),
    )
    .await;
    assert_eq!(sig_st, 200);

    cancel.cancel();
}

#[tokio::test]
async fn swarm_kanban_dag_auto_drive_mailbox_and_session_separation() {
    let dir = tempfile::tempdir().unwrap();
    let home_dir = tempfile::tempdir().unwrap();
    let ws_a = dir.path().join("alpha-service");
    let ws_b = dir.path().join("beta-docs");
    std::fs::create_dir_all(&ws_a).unwrap();
    std::fs::create_dir_all(&ws_b).unwrap();
    let ws_a = std::fs::canonicalize(&ws_a).unwrap();
    let ws_b = std::fs::canonicalize(&ws_b).unwrap();

    let alpha_kernel = Arc::new(
        LocalKernel::new(
            KernelConfig {
                workspace: ws_a.clone(),
                budget_limits: BudgetLimits::default(),
                approval_mode: ApprovalMode::AutoApproveAll,
                max_tokens: 1024,
            },
            EventStore::open_in_memory().unwrap(),
            CasStore::open(ws_a.join(".cas")).unwrap(),
            Arc::new(MockProvider::scripted(vec![
                vec![
                    ProviderDelta::TextDelta("Alpha API built and TDD tests green.".into()),
                    ProviderDelta::Done(FinishReason::Stop),
                ],
                vec![
                    ProviderDelta::TextDelta("Convergence verified alpha+beta.".into()),
                    ProviderDelta::Done(FinishReason::Stop),
                ],
            ])),
            ToolRegistry::with_builtins(),
            load_workspace_harness(&ws_a).unwrap(),
        )
        .with_model_classes(ModelClassConfig {
            orchestrator: Some("mock/orch".into()),
            coder: Some("mock/worker".into()),
            ..ModelClassConfig::default()
        }),
    );

    let beta_kernel = Arc::new(
        LocalKernel::new(
            KernelConfig {
                workspace: ws_b.clone(),
                budget_limits: BudgetLimits::default(),
                approval_mode: ApprovalMode::AutoApproveAll,
                max_tokens: 1024,
            },
            EventStore::open_in_memory().unwrap(),
            CasStore::open(ws_b.join(".cas")).unwrap(),
            Arc::new(MockProvider::scripted(vec![vec![
                ProviderDelta::TextDelta("Beta docs updated cleanly.".into()),
                ProviderDelta::Done(FinishReason::Stop),
            ]])),
            ToolRegistry::with_builtins(),
            load_workspace_harness(&ws_b).unwrap(),
        )
        .with_model_classes(ModelClassConfig {
            orchestrator: Some("mock/orch".into()),
            coder: Some("mock/worker".into()),
            ..ModelClassConfig::default()
        }),
    );

    let bot_dir = home_dir.path().join("bots");
    std::fs::create_dir_all(&bot_dir).unwrap();
    let bot_factory: epicradle_web::BotKernelFactory =
        Arc::new(move |coord: Arc<dyn CrossProjectCoordinator>| {
            let k = LocalKernel::new(
                KernelConfig {
                    workspace: bot_dir.clone(),
                    budget_limits: BudgetLimits::default(),
                    approval_mode: ApprovalMode::AutoApproveAll,
                    max_tokens: 1024,
                },
                EventStore::open_in_memory().unwrap(),
                CasStore::open(bot_dir.join(".bot_cas")).unwrap(),
                Arc::new(MockProvider::scripted(vec![vec![
                    ProviderDelta::TextDelta("Bot ack".into()),
                    ProviderDelta::Done(FinishReason::Stop),
                ]])),
                ToolRegistry::with_builtins().with_bot_tools(),
                load_workspace_harness(&bot_dir).unwrap(),
            )
            .with_model_classes(ModelClassConfig {
                orchestrator: Some("mock/orch".into()),
                coder: Some("mock/worker".into()),
                ..ModelClassConfig::default()
            })
            .with_cross_project_coordinator(coord);
            Ok(Arc::new(k) as Arc<dyn KernelService>)
        });

    let ws_b_for_factory = ws_b.clone();
    let beta_for_factory = Arc::clone(&beta_kernel);
    let factory: epicradle_web::KernelFactory = Arc::new(move |path: &std::path::Path| {
        if path == ws_b_for_factory {
            Ok(Arc::clone(&beta_for_factory) as Arc<dyn KernelService>)
        } else {
            Err("unexpected workspace".into())
        }
    });

    let cancel = CancellationToken::new();
    let handle = spawn_web_server(
        alpha_kernel,
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            workspace_path: Some(ws_a.clone()),
            kernel_factory: Some(factory),
            project_roots: vec![dir.path().to_path_buf()],
            data_dir: Some(home_dir.path().to_path_buf()),
            bot_kernel_factory: Some(bot_factory),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    // Ensure @lead exists and open beta-docs as a second parallel project.
    let _ = api_json(handle.addr, &handle.auth_token, "GET", "/api/bots", None).await;
    let (op_st, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/projects/open",
        Some(json!({ "path": ws_b.display().to_string() })),
    )
    .await;
    assert_eq!(op_st, 200);

    // Create @cto and @cmo Bots + one explicit persistent user session in alpha-service.
    let (cto_st, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/bots",
        Some(json!({
            "slug": "cto",
            "display_name": "CTO Bot",
            "role": "Engineering lead"
        })),
    )
    .await;
    assert_eq!(cto_st, 200);
    let (mktg_status, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/bots",
        Some(json!({
            "slug": "cmo",
            "display_name": "CMO Bot",
            "role": "Product marketing"
        })),
    )
    .await;
    assert_eq!(mktg_status, 200);
    let (us_st, us_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/sessions",
        Some(json!({ "title": "Direct Human Thread" })),
    )
    .await;
    assert_eq!(us_st, 200);
    let user_sid = us_body["id"].as_str().unwrap().to_owned();

    // Post a 3-node diamond/convergence DAG (task-a + task-b parallel roots -> task-c converges).
    let (bt_st, bt_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/board/tasks",
        Some(json!({
            "epic_id": "launch-v1",
            "auto_run": true,
            "tasks": [
                {
                    "id": "task-a",
                    "title": "Build API",
                    "description": "Implement API endpoint with TDD",
                    "project": "alpha-service",
                    "owner_bot": "cto",
                    "agent_class": "coder",
                    "review_required": false
                },
                {
                    "id": "task-b",
                    "title": "Write Release Docs",
                    "description": "Draft beta release notes",
                    "project": "beta-docs",
                    "owner_bot": "cmo",
                    "agent_class": "lite",
                    "review_required": false
                },
                {
                    "id": "task-c",
                    "title": "Converge & Verify",
                    "description": "Integrate API and release notes",
                    "project": "alpha-service",
                    "owner_bot": "cto",
                    "agent_class": "coder",
                    "depends_on": ["task-a", "task-b"],
                    "review_required": false
                }
            ]
        })),
    )
    .await;
    assert_eq!(bt_st, 200);
    assert_eq!(bt_body["created_count"], 3);

    // Poll until auto-continuation drives task-a & task-b -> unblocks -> drives task-c to Done.
    let mut final_board = json!({});
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let (board_status, board_json) =
            api_json(handle.addr, &handle.auth_token, "GET", "/api/board", None).await;
        assert_eq!(board_status, 200);
        if board_json["counts"]["done"].as_u64() == Some(3) {
            final_board = board_json;
            break;
        }
    }
    assert_eq!(final_board["counts"]["done"], 3);
    let tasks_arr = final_board["tasks"].as_array().unwrap();
    let task_c = tasks_arr.iter().find(|t| t["id"] == "task-c").unwrap();
    let c_worker_sid = task_c["worker_session_id"].as_str().unwrap().to_owned();

    // Verify task-c received fan-in upstream summaries from both task-a and task-b.
    let (ev_st, ev_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "GET",
        &format!("/api/sessions/{c_worker_sid}/events"),
        None,
    )
    .await;
    assert_eq!(ev_st, 200);
    let turn_prompt = ev_body
        .as_array()
        .unwrap()
        .iter()
        .find_map(|e| e["kind"]["user_prompt"].as_str())
        .unwrap_or("");
    assert!(turn_prompt.contains("Alpha API built and TDD tests green."));
    assert!(turn_prompt.contains("Beta docs updated cleanly."));

    // Verify GET /api/sessions/board distinguishes user sessions from Bot subagent/worker sessions.
    let (sb_st, sb_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "GET",
        "/api/sessions/board",
        None,
    )
    .await;
    assert_eq!(sb_st, 200);
    let alpha_sessions = sb_body["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["project_name"] == "alpha-service")
        .unwrap()["sessions"]
        .as_array()
        .unwrap();
    let user_row = alpha_sessions
        .iter()
        .find(|s| s["session"]["id"] == user_sid)
        .unwrap();
    let worker_row = alpha_sessions
        .iter()
        .find(|s| s["session"]["id"] == c_worker_sid)
        .unwrap();
    assert_eq!(user_row["is_subagent"], false);
    assert_eq!(worker_row["is_subagent"], true);
    assert_eq!(worker_row["owner_bot"], "cto");

    // Verify peer Bot mailbox persistence and filtering.
    let (msg_st, msg_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/bots/messages",
        Some(json!({
            "from_bot": "cto",
            "to_bot": "cmo",
            "kind": "handoff",
            "subject": "API Contract Ready",
            "body": "Docs can reference /v1/launch",
            "related_task_id": "task-a",
            "wake": false
        })),
    )
    .await;
    assert_eq!(msg_st, 200);
    assert_eq!(msg_body["message"]["subject"], "API Contract Ready");

    let (inbox_st, inbox_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "GET",
        "/api/bots/messages?bot=cmo",
        None,
    )
    .await;
    assert_eq!(inbox_st, 200);
    assert_eq!(inbox_body["messages"].as_array().unwrap().len(), 1);

    // Disable auto_drive, mark task-a failed, verify task-c blocks, then retry task-a -> task-a ready.
    let (set_st, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/board/settings",
        Some(json!({ "auto_drive": false })),
    )
    .await;
    assert_eq!(set_st, 200);
    let _ = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/board/tasks/task-a/update",
        Some(json!({ "column": "failed", "error": "transient error" })),
    )
    .await;
    let (_, retry_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/board/tasks/task-a/update",
        Some(json!({ "retry": true })),
    )
    .await;
    assert_eq!(retry_body["task"]["column"], "ready");

    cancel.cancel();
}

#[tokio::test]
async fn diligence_crash_recovery_rework_clear_done_policy_sync_and_bot_delete() {
    use epicradle_types::{BoardColumn, BoardTask, TaskBoardStore};
    use jiff::Timestamp;

    let dir = tempfile::tempdir().unwrap();
    let home_dir = tempfile::tempdir().unwrap();
    let ws = std::fs::canonicalize(dir.path()).unwrap();

    // Seed an orphaned InProgress task in board.json BEFORE server startup to test crash recovery.
    let now = Timestamp::now();
    let mut pre_board = TaskBoardStore {
        auto_drive: false,
        ..TaskBoardStore::default()
    };
    pre_board.tasks.push(BoardTask {
        id: "orphan-1".into(),
        epic_id: Some("e1".into()),
        title: "Orphaned Task".into(),
        description: "Was running prior to restart".into(),
        acceptance_criteria: Vec::new(),
        project_id: String::new(),
        project_name: String::new(),
        owner_bot: "cto".into(),
        reviewer_bot: None,
        agent_class: epicradle_types::AgentClass::Coder,
        column: BoardColumn::InProgress,
        depends_on: Vec::new(),
        review_required: false,
        use_worktree: false,
        worker_session_id: None,
        result_summary: None,
        diff_preview: None,
        patch_blob_hash: None,
        patch_applied: false,
        error: None,
        worktree_path: None,
        base_checkpoint_id: None,
        base_tree_oid: None,
        max_budget_usd: None,
        spent_usd: 0.0,
        created_at: now,
        updated_at: now,
        completed_at: None,
    });
    pre_board
        .save(&TaskBoardStore::path(home_dir.path()))
        .unwrap();

    let proj_kernel = Arc::new(
        LocalKernel::new(
            KernelConfig {
                workspace: ws.clone(),
                budget_limits: BudgetLimits::default(),
                approval_mode: ApprovalMode::AutoApproveAll,
                max_tokens: 1024,
            },
            EventStore::open_in_memory().unwrap(),
            CasStore::open(ws.join(".cas")).unwrap(),
            Arc::new(MockProvider::scripted(vec![vec![
                ProviderDelta::TextDelta("Worker done".into()),
                ProviderDelta::Done(FinishReason::Stop),
            ]])),
            ToolRegistry::with_builtins(),
            load_workspace_harness(&ws).unwrap(),
        )
        .with_model_classes(ModelClassConfig {
            orchestrator: Some("mock/orch".into()),
            coder: Some("mock/global-coder".into()),
            ..ModelClassConfig::default()
        }),
    );

    let bot_dir = home_dir.path().join("bots");
    std::fs::create_dir_all(&bot_dir).unwrap();
    let bot_factory: epicradle_web::BotKernelFactory =
        Arc::new(move |coord: Arc<dyn CrossProjectCoordinator>| {
            let k = LocalKernel::new(
                KernelConfig {
                    workspace: bot_dir.clone(),
                    budget_limits: BudgetLimits::default(),
                    approval_mode: ApprovalMode::AskAllMutating,
                    max_tokens: 1024,
                },
                EventStore::open_in_memory().unwrap(),
                CasStore::open(bot_dir.join(".bot_cas")).unwrap(),
                Arc::new(MockProvider::scripted(vec![vec![
                    ProviderDelta::TextDelta("Bot ready".into()),
                    ProviderDelta::Done(FinishReason::Stop),
                ]])),
                ToolRegistry::with_builtins().with_bot_tools(),
                load_workspace_harness(&bot_dir).unwrap(),
            )
            .with_cross_project_coordinator(coord);
            Ok(Arc::new(k) as Arc<dyn KernelService>)
        });

    let cancel = CancellationToken::new();
    let handle = spawn_web_server(
        proj_kernel,
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            workspace_path: Some(ws.clone()),
            data_dir: Some(home_dir.path().to_path_buf()),
            bot_kernel_factory: Some(bot_factory),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    // 1. Verify orphan-1 recovered from InProgress -> Ready on startup.
    let (bd_st, bd_body) =
        api_json(handle.addr, &handle.auth_token, "GET", "/api/board", None).await;
    assert_eq!(bd_st, 200);
    let orphan = bd_body["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "orphan-1")
        .unwrap();
    assert_eq!(orphan["column"], "ready");
    assert!(
        orphan["error"]
            .as_str()
            .unwrap()
            .contains("Recovered to Ready")
    );

    // 2. Create @cto with partial override (coder only) and verify it inherits global orchestrator.
    let _ = api_json(handle.addr, &handle.auth_token, "GET", "/api/bots", None).await;
    let (cr_st, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/bots",
        Some(json!({
            "slug": "cto",
            "display_name": "CTO Bot",
            "role": "Engineering lead",
            "model_classes": { "coder": "mock/fast-coder" }
        })),
    )
    .await;
    assert_eq!(cr_st, 200);
    let (det_st, det_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "GET",
        "/api/bots/cto",
        None,
    )
    .await;
    assert_eq!(det_st, 200);
    assert_eq!(det_body["effective_models"]["orchestrator"], "mock/orch");
    assert_eq!(det_body["effective_models"]["worker"], "mock/fast-coder");

    // 3. Delete @cto and verify orphan-1 is reassigned to @lead (not left pointing at deleted bot).
    let (delete_status, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/bots/cto/delete",
        Some(json!({})),
    )
    .await;
    assert_eq!(delete_status, 200);
    let (_, bd_after_del) =
        api_json(handle.addr, &handle.auth_token, "GET", "/api/board", None).await;
    let orphan_reassigned = bd_after_del["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "orphan-1")
        .unwrap();
    assert_eq!(orphan_reassigned["owner_bot"], "lead");

    // 4. Create 3 tasks: done-leaf (Done), done-parent (Done -> child Pending), one-off (Ready), two-off (Ready).
    let proj_name = ws.file_name().unwrap().to_string_lossy().into_owned();
    let (add_st, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/board/tasks",
        Some(json!({
            "auto_run": false,
            "tasks": [
                { "id": "done-leaf", "title": "Leaf Done", "description": "Finished leaf", "project": proj_name, "owner_bot": "lead" },
                { "id": "done-parent", "title": "Parent Done", "description": "Has waiting child", "project": proj_name, "owner_bot": "lead" },
                { "id": "child-wait", "title": "Child", "description": "Waits", "project": proj_name, "owner_bot": "lead", "depends_on": ["done-parent"] },
                { "id": "one-off", "title": "Run Only Me", "description": "Single task run", "project": proj_name, "owner_bot": "lead" },
                { "id": "two-off", "title": "Stay Ready", "description": "Not selected", "project": proj_name, "owner_bot": "lead" }
            ]
        })),
    )
    .await;
    assert_eq!(add_st, 200);
    let _ = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/board/tasks/done-leaf/update",
        Some(json!({ "column": "done" })),
    )
    .await;

    // Put child-wait into Blocked/InProgress via review gate test: rework_feedback on child-wait -> Ready with feedback appended.
    let (rw_st, rw_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/board/tasks/child-wait/update",
        Some(json!({ "rework_feedback": "Add edge-case unit test" })),
    )
    .await;
    assert_eq!(rw_st, 200);
    assert!(
        rw_body["task"]["description"]
            .as_str()
            .unwrap()
            .contains("Add edge-case unit test")
    );

    // Clear done keeps done-parent? Check: child-wait is backlog (not done), done-parent is currently ready -> set done-parent done.
    let _ = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/board/tasks/done-parent/update",
        Some(json!({ "column": "done" })),
    )
    .await;
    let (clear_status, clear_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/board/clear-done",
        Some(json!({})),
    )
    .await;
    assert_eq!(clear_status, 200);
    assert_eq!(clear_body["removed_count"], 1);

    // 5. Run ONLY one-off via /api/board/run {"task_id": "one-off"} -> two-off remains Ready.
    let (run_st, run_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/board/run",
        Some(json!({ "task_id": "one-off" })),
    )
    .await;
    assert_eq!(run_st, 200);
    assert_eq!(run_body["started_count"], 1);
    assert_eq!(run_body["started"][0]["task_id"], "one-off");

    // 6. Sync Cedar policy mode across workspace + bots.
    let (pm_st, pm_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/policy/mode",
        Some(json!({ "mode": "auto", "all_projects": true })),
    )
    .await;
    assert_eq!(pm_st, 200);
    assert_eq!(pm_body["approval_mode"], "auto");

    cancel.cancel();
}

#[tokio::test]
async fn living_canvases_bot_schedules_and_personal_agenda_end_to_end() {
    let dir = tempdir().unwrap();
    let ws = dir.path().join("repo");
    let home_dir = tempdir().unwrap();
    std::fs::create_dir_all(&ws).unwrap();

    let proj_kernel: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: ws.clone(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AutoApproveAll,
            max_tokens: 1024,
        },
        EventStore::open_in_memory().unwrap(),
        CasStore::open(ws.join(".cas")).unwrap(),
        Arc::new(MockProvider::scripted(vec![])),
        ToolRegistry::with_builtins(),
        load_workspace_harness(&ws).unwrap(),
    ));

    let captured_coord: Arc<std::sync::Mutex<Option<Arc<dyn CrossProjectCoordinator>>>> =
        Arc::new(std::sync::Mutex::new(None));
    let coord_slot = Arc::clone(&captured_coord);

    let bot_dir = home_dir.path().join("bots");
    std::fs::create_dir_all(&bot_dir).unwrap();
    let bot_factory: epicradle_web::BotKernelFactory =
        Arc::new(move |coord: Arc<dyn CrossProjectCoordinator>| {
            *coord_slot.lock().unwrap() = Some(Arc::clone(&coord));
            let k = LocalKernel::new(
                KernelConfig {
                    workspace: bot_dir.clone(),
                    budget_limits: BudgetLimits::default(),
                    approval_mode: ApprovalMode::AutoApproveAll,
                    max_tokens: 1024,
                },
                EventStore::open_in_memory().unwrap(),
                CasStore::open(bot_dir.join(".bot_cas")).unwrap(),
                Arc::new(MockProvider::scripted(vec![
                    vec![
                        ProviderDelta::ToolUse(ToolCall {
                            id: ToolCallId::new(),
                            provider_call_id: None,
                            name: "canvas_create".into(),
                            arguments: json!({
                                "slug": "bot-built",
                                "title": "Bot Built Live Canvas",
                                "pinned": true,
                                "html": "<div id=\"kpi\"></div>"
                            }),
                            thought_signature: None,
                            extra: serde_json::Map::default(),
                        }),
                        ProviderDelta::ToolUse(ToolCall {
                            id: ToolCallId::new(),
                            provider_call_id: None,
                            name: "canvas_set_data".into(),
                            arguments: json!({
                                "slug": "bot-built",
                                "data": { "kpi": 42 }
                            }),
                            thought_signature: None,
                            extra: serde_json::Map::default(),
                        }),
                        ProviderDelta::Done(FinishReason::ToolUse),
                    ],
                    vec![
                        ProviderDelta::TextDelta("Canvas created".into()),
                        ProviderDelta::Done(FinishReason::Stop),
                    ],
                    vec![
                        ProviderDelta::TextDelta("Scheduled check completed".into()),
                        ProviderDelta::Done(FinishReason::Stop),
                    ],
                    vec![
                        ProviderDelta::TextDelta("Swarm event handled".into()),
                        ProviderDelta::Done(FinishReason::Stop),
                    ],
                    vec![
                        ProviderDelta::TextDelta("Webhook handled".into()),
                        ProviderDelta::Done(FinishReason::Stop),
                    ],
                ])),
                ToolRegistry::with_builtins().with_bot_tools(),
                load_workspace_harness(&bot_dir).unwrap(),
            )
            .with_cross_project_coordinator(coord);
            Ok(Arc::new(k) as Arc<dyn KernelService>)
        });

    let cancel = CancellationToken::new();
    let handle = spawn_web_server(
        proj_kernel,
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            workspace_path: Some(ws.clone()),
            data_dir: Some(home_dir.path().to_path_buf()),
            bot_kernel_factory: Some(bot_factory),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    // 1. Verify sandboxed Living Canvas iframe host asset CSP & framing headers.
    let sandbox_reply =
        send_raw_http(handle.addr, "GET", "/assets/canvas-sandbox.html", &[], &[]).await;
    assert_eq!(sandbox_reply.status, 200);
    assert_eq!(
        sandbox_reply
            .headers
            .get("x-frame-options")
            .map(String::as_str),
        Some("SAMEORIGIN")
    );
    let csp = sandbox_reply
        .headers
        .get("content-security-policy")
        .map_or("", String::as_str);
    assert!(csp.contains("connect-src 'none'"));
    assert!(csp.contains("frame-ancestors 'self'"));
    assert!(String::from_utf8_lossy(&sandbox_reply.body).contains("window.epicradle"));

    // 2. Canvas API lifecycle: create v1 -> surgical find/replace v2 -> data merge -> rollback to v1 (v3) -> delete.
    let (create_status, create_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/canvases",
        Some(json!({
            "slug": "exec-kpi",
            "title": "Executive KPIs",
            "owner_bot": "lead",
            "pinned": true,
            "html": "<div>Hello v1</div>",
            "data": { "stage": "alpha" }
        })),
    )
    .await;
    assert_eq!(create_status, 200);
    assert_eq!(create_body["canvas"]["version"], 1);

    let (patch_status, patch_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/canvases/exec-kpi/update",
        Some(json!({
            "find": "Hello v1",
            "replace": "Hello v2",
            "summary": "Surgical patch"
        })),
    )
    .await;
    assert_eq!(patch_status, 200);
    assert_eq!(patch_body["canvas"]["version"], 2);
    assert_eq!(patch_body["canvas"]["html"], "<div>Hello v2</div>");

    let (data_status, data_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/canvases/exec-kpi/data",
        Some(json!({ "data": { "builds_green": 7 } })),
    )
    .await;
    assert_eq!(data_status, 200);
    assert_eq!(data_body["data"]["stage"], "alpha");
    assert_eq!(data_body["data"]["builds_green"], 7);

    let (rb_status, rb_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/canvases/exec-kpi/rollback",
        Some(json!({ "version": 1 })),
    )
    .await;
    assert_eq!(rb_status, 200);
    assert_eq!(rb_body["canvas"]["version"], 3);
    assert_eq!(rb_body["canvas"]["html"], "<div>Hello v1</div>");

    let (del_canvas_status, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/canvases/exec-kpi/delete",
        Some(json!({})),
    )
    .await;
    assert_eq!(del_canvas_status, 200);

    // 3. Prompt @lead to author a Living Canvas via `canvas_create` + `canvas_set_data` tools.
    let (_, bots_list) = api_json(handle.addr, &handle.auth_token, "GET", "/api/bots", None).await;
    let lead_sid_str = bots_list["bots"][0]["front_desk_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (prompt_status, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/bots/lead/prompt",
        Some(json!({ "prompt": "Build our bot-built live dashboard canvas." })),
    )
    .await;
    assert_eq!(prompt_status, 200);

    let mut found_bot_canvas = false;
    for _ in 0..40 {
        let (read_status, read_body) = api_json(
            handle.addr,
            &handle.auth_token,
            "GET",
            "/api/canvases/bot-built",
            None,
        )
        .await;
        if read_status == 200 && read_body["canvas"]["data"]["kpi"] == 42 {
            found_bot_canvas = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        found_bot_canvas,
        "bot should author `bot-built` canvas via tools"
    );

    // 4. Global Bot Schedules: Tier-1 zero-token predicate caching + SwarmEvent + HMAC webhook verification.
    let (sched_status, sched_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/bot-schedules",
        Some(json!({
            "bot_slug": "lead",
            "slug": "pred-watch",
            "title": "Zero-Token Predicate Watch",
            "trigger_type": "cron",
            "cron_expr": "0 9 * * *",
            "timezone": "UTC",
            "predicate_command": "printf stable-v1",
            "prompt_template": "Delta: {{delta}}",
            "attention": "silent"
        })),
    )
    .await;
    assert_eq!(sched_status, 200);
    let pred_sched_id = sched_body["schedule"]["id"].as_str().unwrap().to_owned();

    let (tick1_status, tick1_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        &format!("/api/bot-schedules/{pred_sched_id}/tick"),
        Some(json!({ "force": false })),
    )
    .await;
    assert_eq!(tick1_status, 200);
    assert_eq!(tick1_body["run"]["outcome"], "fired", "{tick1_body}");
    assert_eq!(tick1_body["run"]["skipped_zero_token"], false);

    // Wait briefly so @lead finishes turn before second check (though zero-token skip doesn't even wake bot).
    let (tick2_status, tick2_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        &format!("/api/bot-schedules/{pred_sched_id}/tick"),
        Some(json!({ "force": false })),
    )
    .await;
    assert_eq!(tick2_status, 200);
    assert_eq!(tick2_body["run"]["outcome"], "skipped_zero_token");
    assert_eq!(tick2_body["run"]["skipped_zero_token"], true);

    // SwarmEvent trigger (`task_failed`) + Webhook HMAC-SHA256 trigger.
    let (ev_sched_status, ev_sched_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/bot-schedules",
        Some(json!({
            "bot_slug": "lead",
            "slug": "fail-watcher",
            "title": "Failure Watcher",
            "trigger_type": "swarm_event",
            "event": "task_failed",
            "prompt_template": "Handle failure: {{payload}}",
            "attention": "notify"
        })),
    )
    .await;
    assert_eq!(ev_sched_status, 200);
    let ev_sched_id = ev_sched_body["schedule"]["id"].as_str().unwrap().to_owned();

    let (bt_status, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/board/tasks",
        Some(json!({
            "auto_run": false,
            "tasks": [{ "id": "broken-1", "title": "Broken", "description": "Test", "owner_bot": "lead" }]
        })),
    )
    .await;
    assert_eq!(bt_status, 200);
    let (fail_status, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/board/tasks/broken-1/update",
        Some(json!({ "column": "failed", "error": "boom" })),
    )
    .await;
    assert_eq!(fail_status, 200);

    let (_, list_scheds) = api_json(
        handle.addr,
        &handle.auth_token,
        "GET",
        "/api/bot-schedules?bot=lead",
        None,
    )
    .await;
    let ev_rec = list_scheds["schedules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == ev_sched_id)
        .unwrap();
    assert_ne!(ev_rec["run_history"].as_array().unwrap().len(), 0);
    assert_eq!(ev_rec["run_history"][0]["triggered_by"], "event");

    // Webhook HMAC verification: reject bad sig (401), accept valid sig (200).
    let (wh_status, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/bot-schedules",
        Some(json!({
            "bot_slug": "lead",
            "slug": "ci-hook",
            "title": "CI Webhook",
            "trigger_type": "webhook",
            "webhook_source": "github",
            "webhook_secret": "test-hmac-secret",
            "prompt_template": "CI payload: {{payload}}"
        })),
    )
    .await;
    assert_eq!(wh_status, 200);

    let wh_body_bytes = br#"{"ref":"refs/heads/main"}"#;
    let auth_val = format!("Bearer {}", handle.auth_token);
    let bad_wh = send_raw_http(
        handle.addr,
        "POST",
        "/api/bots/lead/webhooks/ci-hook",
        &[
            ("Authorization", &auth_val),
            ("X-epiCradle-CSRF", "1"),
            ("X-epiCradle-Signature-256", "sha256=0000"),
            ("Content-Type", "application/json"),
        ],
        wh_body_bytes,
    )
    .await;
    assert_eq!(bad_wh.status, 401);

    let wh_ts = now_secs();
    let wh_ts_str = wh_ts.to_string();
    let good_sig = epicradle_web::webhook::sign_webhook(b"test-hmac-secret", wh_ts, wh_body_bytes);
    let good_wh = send_raw_http(
        handle.addr,
        "POST",
        "/api/bots/lead/webhooks/ci-hook",
        &[
            ("Authorization", &auth_val),
            ("X-epiCradle-CSRF", "1"),
            ("X-epiCradle-Signature-256", &good_sig),
            ("X-epiCradle-Timestamp", &wh_ts_str),
            ("Content-Type", "application/json"),
        ],
        wh_body_bytes,
    )
    .await;
    assert_eq!(good_wh.status, 200);

    // 5. Personal Agenda + DAG Board Promotion + Playbook + BotRuntimeContext digests.
    let (td1_status, td1_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/bots/lead/todos",
        Some(json!({
            "title": "Ship telemetry dashboard",
            "priority": "high",
            "recurrence": "weekly"
        })),
    )
    .await;
    assert_eq!(td1_status, 200);
    let td1_id = td1_body["todo"]["id"].as_str().unwrap().to_owned();

    let (td1_tog_status, td1_tog_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        &format!("/api/bots/lead/todos/{td1_id}/update"),
        Some(json!({ "done": true })),
    )
    .await;
    assert_eq!(td1_tog_status, 200);
    assert_eq!(td1_tog_body["todo"]["done"], true);

    let (td2_status, td2_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/bots/lead/todos",
        Some(json!({
            "title": "Audit security logs",
            "priority": "urgent"
        })),
    )
    .await;
    assert_eq!(td2_status, 200);
    let td2_id = td2_body["todo"]["id"].as_str().unwrap().to_owned();

    let (prom_status, prom_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        &format!("/api/bots/lead/todos/{td2_id}/update"),
        Some(json!({ "promote_to_board": true, "agent_class": "lite" })),
    )
    .await;
    assert_eq!(prom_status, 200);
    let linked_task_id = prom_body["todo"]["linked_board_task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(prom_body["board_task"]["id"], linked_task_id);

    let (pb_status, pb_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/bots/lead/playbook",
        Some(json!({ "playbook": "Always run cargo clippy --workspace --all-targets -- -D warnings." })),
    )
    .await;
    assert_eq!(pb_status, 200);
    assert!(
        pb_body["playbook"]
            .as_str()
            .unwrap()
            .contains("cargo clippy")
    );

    let lead_sid = epicradle_types::SessionId::from_str(&lead_sid_str).unwrap();
    let coord = captured_coord.lock().unwrap().clone().unwrap();
    let ctx = coord.bot_context_for_session(lead_sid).unwrap();
    assert!(
        ctx.playbook
            .as_deref()
            .unwrap_or("")
            .contains("cargo clippy")
    );
    assert_ne!(ctx.open_todos_digest.len(), 0);
    assert_ne!(ctx.schedules_digest.len(), 0);
    assert_ne!(ctx.canvases_digest.len(), 0);

    cancel.cancel();
}

#[tokio::test]
async fn diligence_security_ownership_review_event_and_external_webhook() {
    let dir = tempdir().unwrap();
    let ws = dir.path().join("repo");
    let home_dir = tempdir().unwrap();
    std::fs::create_dir_all(&ws).unwrap();

    let proj_kernel: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: ws.clone(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AutoApproveAll,
            max_tokens: 1024,
        },
        EventStore::open_in_memory().unwrap(),
        CasStore::open(ws.join(".cas")).unwrap(),
        Arc::new(MockProvider::scripted(vec![])),
        ToolRegistry::with_builtins(),
        load_workspace_harness(&ws).unwrap(),
    ));

    let captured_coord: Arc<std::sync::Mutex<Option<Arc<dyn CrossProjectCoordinator>>>> =
        Arc::new(std::sync::Mutex::new(None));
    let coord_slot = Arc::clone(&captured_coord);

    let bot_dir = home_dir.path().join("bots");
    std::fs::create_dir_all(&bot_dir).unwrap();
    let bot_factory: epicradle_web::BotKernelFactory =
        Arc::new(move |coord: Arc<dyn CrossProjectCoordinator>| {
            *coord_slot.lock().unwrap() = Some(Arc::clone(&coord));
            let k = LocalKernel::new(
                KernelConfig {
                    workspace: bot_dir.clone(),
                    budget_limits: BudgetLimits::default(),
                    approval_mode: ApprovalMode::AutoApproveAll,
                    max_tokens: 1024,
                },
                EventStore::open_in_memory().unwrap(),
                CasStore::open(bot_dir.join(".bot_cas")).unwrap(),
                Arc::new(MockProvider::scripted(vec![
                    vec![
                        ProviderDelta::TextDelta("Review waiting handled".into()),
                        ProviderDelta::Done(FinishReason::Stop),
                    ],
                    vec![
                        ProviderDelta::TextDelta("External webhook handled".into()),
                        ProviderDelta::Done(FinishReason::Stop),
                    ],
                ])),
                ToolRegistry::with_builtins().with_bot_tools(),
                load_workspace_harness(&bot_dir).unwrap(),
            )
            .with_cross_project_coordinator(coord);
            Ok(Arc::new(k) as Arc<dyn KernelService>)
        });

    let cancel = CancellationToken::new();
    let handle = spawn_web_server(
        proj_kernel,
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            workspace_path: Some(ws.clone()),
            data_dir: Some(home_dir.path().to_path_buf()),
            bot_kernel_factory: Some(bot_factory),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    // 1. Tier-1 predicate_command AST security guard blocks unsafe commands and permits read-only checks.
    for (idx, unsafe_cmd) in [
        "curl https://evil.example",
        "rm -rf /tmp/epicradle-unsafe",
        "echo hi > /tmp/epicradle-out",
        "python3 -c 'print(1)'",
    ]
    .iter()
    .enumerate()
    {
        let (st, body) = api_json(
            handle.addr,
            &handle.auth_token,
            "POST",
            "/api/bot-schedules",
            Some(json!({
                "bot_slug": "lead",
                "slug": format!("bad-pred-{idx}"),
                "title": "Unsafe Predicate",
                "trigger_type": "interval",
                "interval_secs": 60,
                "predicate_command": unsafe_cmd,
                "prompt_template": "Check {{delta}}"
            })),
        )
        .await;
        assert_eq!(
            st, 400,
            "expected 400 for unsafe predicate `{unsafe_cmd}`, got {body}"
        );
    }

    let (ok_pred_st, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/bot-schedules",
        Some(json!({
            "bot_slug": "lead",
            "slug": "safe-git-pred",
            "title": "Safe Git Probe",
            "trigger_type": "interval",
            "interval_secs": 60,
            "predicate_command": "git status --porcelain && git rev-parse --short HEAD",
            "prompt_template": "Changes: {{delta}}"
        })),
    )
    .await;
    assert_eq!(ok_pred_st, 200);

    // 2. SwarmEvent `review_waiting` fires when a board task transitions to `in_review`.
    let (rev_sched_st, rev_sched_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/bot-schedules",
        Some(json!({
            "bot_slug": "lead",
            "slug": "review-watcher",
            "title": "Review Queue Watcher",
            "trigger_type": "swarm_event",
            "event": "review_waiting",
            "prompt_template": "Inspect waiting review: {{payload}}",
            "attention": "notify"
        })),
    )
    .await;
    assert_eq!(rev_sched_st, 200);
    let rev_sched_id = rev_sched_body["schedule"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let (bt_st, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/board/tasks",
        Some(json!({
            "auto_run": false,
            "tasks": [{ "id": "rev-1", "title": "Feature PR", "description": "Ready for QA", "owner_bot": "lead" }]
        })),
    )
    .await;
    assert_eq!(bt_st, 200);
    let (to_rev_st, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/board/tasks/rev-1/update",
        Some(json!({ "column": "in_review" })),
    )
    .await;
    assert_eq!(to_rev_st, 200);

    let (_, list_scheds) = api_json(
        handle.addr,
        &handle.auth_token,
        "GET",
        "/api/bot-schedules?bot=lead",
        None,
    )
    .await;
    let rev_rec = list_scheds["schedules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == rev_sched_id)
        .unwrap();
    assert_ne!(rev_rec["run_history"].as_array().unwrap().len(), 0);
    assert_eq!(rev_rec["run_history"][0]["triggered_by"], "event");

    // 3. External HMAC-signed webhook POST (without Origin or X-epiCradle-CSRF) succeeds (200),
    // while browser Origin POSTs without X-epiCradle-CSRF remain blocked (403).
    let (wh_st, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/bot-schedules",
        Some(json!({
            "bot_slug": "lead",
            "slug": "ext-hook",
            "title": "External Webhook",
            "trigger_type": "webhook",
            "webhook_source": "github",
            "webhook_secret": "ext-hmac-secret",
            "prompt_template": "Payload: {{payload}}"
        })),
    )
    .await;
    assert_eq!(wh_st, 200);

    let wh_body = br#"{"action":"opened"}"#;
    let auth_val = format!("Bearer {}", handle.auth_token);
    let wh_ts = now_secs();
    let wh_ts_str = wh_ts.to_string();
    let sig_val = epicradle_web::webhook::sign_webhook(b"ext-hmac-secret", wh_ts, wh_body);
    let ext_wh = send_raw_http(
        handle.addr,
        "POST",
        "/api/bots/lead/webhooks/ext-hook",
        &[
            ("Authorization", &auth_val),
            ("X-Hub-Signature-256", &sig_val),
            ("X-epiCradle-Timestamp", &wh_ts_str),
            ("Content-Type", "application/json"),
        ],
        wh_body,
    )
    .await;
    assert_eq!(ext_wh.status, 200);

    let origin_header = format!("http://{}", handle.addr);
    let browser_no_csrf = send_raw_http(
        handle.addr,
        "POST",
        "/api/bots/lead/webhooks/ext-hook",
        &[
            ("Authorization", &auth_val),
            ("Origin", &origin_header),
            ("X-Hub-Signature-256", &sig_val),
            ("X-epiCradle-Timestamp", &wh_ts_str),
            ("Content-Type", "application/json"),
        ],
        wh_body,
    )
    .await;
    assert_eq!(browser_no_csrf.status, 403);

    // 4. Cross-Bot schedule & canvas ownership enforcement + delete_bot cleanup.
    for (slug, name, role) in [
        ("cto", "CTO Bot", "Engineering"),
        ("cmo", "CMO Bot", "Growth"),
    ] {
        let (st, _) = api_json(
            handle.addr,
            &handle.auth_token,
            "POST",
            "/api/bots",
            Some(json!({ "slug": slug, "display_name": name, "role": role })),
        )
        .await;
        assert_eq!(st, 200);
    }

    let (cto_sched_st, cto_sched_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/bot-schedules",
        Some(json!({
            "bot_slug": "cto",
            "slug": "cto-audit",
            "title": "CTO Audit",
            "trigger_type": "interval",
            "interval_secs": 60,
            "prompt_template": "Run CTO audit"
        })),
    )
    .await;
    assert_eq!(cto_sched_st, 200);
    let cto_sched_id = cto_sched_body["schedule"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let (marketing_sched_st, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/bot-schedules",
        Some(json!({
            "bot_slug": "cmo",
            "slug": "cmo-pulse",
            "title": "CMO Pulse",
            "trigger_type": "interval",
            "interval_secs": 60,
            "prompt_template": "Run CMO pulse"
        })),
    )
    .await;
    assert_eq!(marketing_sched_st, 200);

    let (cmo_cv_st, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/canvases",
        Some(json!({
            "slug": "cmo-funnel",
            "title": "CMO Funnel",
            "owner_bot": "cmo",
            "html": "<div>CMO</div>"
        })),
    )
    .await;
    assert_eq!(cmo_cv_st, 200);

    let coord = captured_coord.lock().unwrap().clone().unwrap();
    let cross_update_err = coord
        .schedule_update(
            "cmo".to_owned(),
            json!({ "schedule_id": cto_sched_id, "enabled": false }),
        )
        .await
        .expect_err("cmo should not mutate cto schedule");
    assert!(cross_update_err.to_string().contains("cannot modify"));

    let cross_del_err = coord
        .schedule_delete("cmo".to_owned(), json!({ "schedule_id": cto_sched_id }))
        .await
        .expect_err("cmo should not delete cto schedule");
    assert!(cross_del_err.to_string().contains("cannot delete"));

    let lead_update_ok = coord
        .schedule_update(
            "lead".to_owned(),
            json!({ "schedule_id": cto_sched_id, "enabled": false }),
        )
        .await
        .expect("lead coordinator can manage schedules");
    assert_eq!(lead_update_ok["schedule"]["enabled"], false);

    // Deleting @cmo deletes its schedule cleanly and transfers `cmo-funnel` to `@lead`.
    let (del_cmo_st, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/bots/cmo/delete",
        Some(json!({})),
    )
    .await;
    assert_eq!(del_cmo_st, 200);

    let (_, cmo_scheds_after) = api_json(
        handle.addr,
        &handle.auth_token,
        "GET",
        "/api/bot-schedules?bot=cmo",
        None,
    )
    .await;
    assert_eq!(cmo_scheds_after["total"], 0);

    let (cv_read_st, cv_read_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "GET",
        "/api/canvases/cmo-funnel",
        None,
    )
    .await;
    assert_eq!(cv_read_st, 200);
    assert_eq!(cv_read_body["canvas"]["owner_bot"], "lead");

    cancel.cancel();
}

#[tokio::test]
async fn gestalt_worktree_patch_landing_peer_review_and_shared_knowledge() {
    let dir = tempdir().unwrap();
    let ws = dir.path().join("repo");
    let home_dir = tempdir().unwrap();
    std::fs::create_dir_all(&ws).unwrap();

    let git_run = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&ws)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git_run(&["init"]);
    git_run(&["config", "user.email", "test@epicradle.local"]);
    git_run(&["config", "user.name", "epiCradle Test"]);
    std::fs::write(ws.join("src.txt"), "v1\n").unwrap();
    std::fs::write(ws.join("conflict.txt"), "base-line\n").unwrap();
    git_run(&["add", "src.txt", "conflict.txt"]);
    git_run(&["commit", "-m", "initial commit"]);

    let proj_kernel: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: ws.clone(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AutoApproveAll,
            max_tokens: 1024,
        },
        EventStore::open_in_memory().unwrap(),
        CasStore::open(home_dir.path().join(".proj_cas")).unwrap(),
        Arc::new(MockProvider::scripted(vec![
            // Worker for wt-clean writes src.txt inside isolated worktree.
            vec![
                ProviderDelta::ToolUse(ToolCall {
                    id: ToolCallId::new(),
                    provider_call_id: None,
                    name: "write_file".into(),
                    arguments: json!({
                        "path": "src.txt",
                        "content": "v2-from-worktree\n"
                    }),
                    thought_signature: None,
                    extra: serde_json::Map::default(),
                }),
                ProviderDelta::Done(FinishReason::ToolUse),
            ],
            vec![
                ProviderDelta::TextDelta("Updated src.txt in isolated worktree".into()),
                ProviderDelta::Done(FinishReason::Stop),
            ],
            // Worker for wt-conflict edits conflict.txt inside isolated worktree.
            vec![
                ProviderDelta::ToolUse(ToolCall {
                    id: ToolCallId::new(),
                    provider_call_id: None,
                    name: "write_file".into(),
                    arguments: json!({
                        "path": "conflict.txt",
                        "content": "worker-version\n"
                    }),
                    thought_signature: None,
                    extra: serde_json::Map::default(),
                }),
                ProviderDelta::Done(FinishReason::ToolUse),
            ],
            vec![
                ProviderDelta::TextDelta("Updated conflict.txt in worktree".into()),
                ProviderDelta::Done(FinishReason::Stop),
            ],
        ])),
        ToolRegistry::with_builtins(),
        load_workspace_harness(&ws).unwrap(),
    ));
    proj_kernel.set_workspace_trusted(true).unwrap();

    let captured_coord: Arc<std::sync::Mutex<Option<Arc<dyn CrossProjectCoordinator>>>> =
        Arc::new(std::sync::Mutex::new(None));
    let coord_slot = Arc::clone(&captured_coord);
    let bot_dir = home_dir.path().join("bots");
    std::fs::create_dir_all(&bot_dir).unwrap();
    let bot_factory: epicradle_web::BotKernelFactory =
        Arc::new(move |coord: Arc<dyn CrossProjectCoordinator>| {
            *coord_slot.lock().unwrap() = Some(Arc::clone(&coord));
            let k = LocalKernel::new(
                KernelConfig {
                    workspace: bot_dir.clone(),
                    budget_limits: BudgetLimits::default(),
                    approval_mode: ApprovalMode::AutoApproveAll,
                    max_tokens: 1024,
                },
                EventStore::open_in_memory().unwrap(),
                CasStore::open(bot_dir.join(".bot_cas")).unwrap(),
                Arc::new(MockProvider::scripted(vec![
                    vec![
                        ProviderDelta::TextDelta("Peer reviewer ack".into()),
                        ProviderDelta::Done(FinishReason::Stop),
                    ],
                    vec![
                        ProviderDelta::TextDelta("Conflict notice ack".into()),
                        ProviderDelta::Done(FinishReason::Stop),
                    ],
                ])),
                ToolRegistry::for_global_bot(),
                load_workspace_harness(&bot_dir).unwrap(),
            )
            .with_cross_project_coordinator(coord);
            Ok(Arc::new(k) as Arc<dyn KernelService>)
        });

    let cancel = CancellationToken::new();
    let handle = spawn_web_server(
        proj_kernel,
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            workspace_path: Some(ws.clone()),
            data_dir: Some(home_dir.path().to_path_buf()),
            bot_kernel_factory: Some(bot_factory),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    // Register @cto and independent @reviewer Bots.
    for (slug, name, role) in [
        ("cto", "CTO Bot", "Implementation Lead"),
        ("reviewer", "Security Reviewer", "Independent Verifier"),
    ] {
        let (st, _) = api_json(
            handle.addr,
            &handle.auth_token,
            "POST",
            "/api/bots",
            Some(json!({ "slug": slug, "display_name": name, "role": role })),
        )
        .await;
        assert_eq!(st, 200);
    }

    // 1. Launch isolated worktree task owned by @cto with independent @reviewer gate.
    let (wt1_st, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/board/tasks",
        Some(json!({
            "auto_run": true,
            "owner_bot": "cto",
            "tasks": [{
                "id": "wt-clean",
                "title": "Edit src in worktree",
                "description": "Write v2-from-worktree to src.txt",
                "project": "repo",
                "owner_bot": "cto",
                "reviewer_bot": "reviewer",
                "use_worktree": true,
                "review_required": true
            }]
        })),
    )
    .await;
    assert_eq!(wt1_st, 200);

    let mut reached_review = false;
    let mut last_board = Value::Null;
    for _ in 0..80 {
        let (_, b) = api_json(handle.addr, &handle.auth_token, "GET", "/api/board", None).await;
        if let Some(t) = b["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == "wt-clean")
            && t["column"] == "in_review"
            && t["patch_blob_hash"].is_string()
        {
            reached_review = true;
            break;
        }
        last_board = b;
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        reached_review,
        "wt-clean should reach in_review with staged CAS patch; board={last_board}"
    );

    // Workspace file remains untouched until approved.
    assert_eq!(std::fs::read_to_string(ws.join("src.txt")).unwrap(), "v1\n");

    let (patch_st, patch_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "GET",
        "/api/board/tasks/wt-clean/patch",
        None,
    )
    .await;
    assert_eq!(patch_st, 200);
    assert!(
        patch_body["patch"]
            .as_str()
            .unwrap()
            .contains("+v2-from-worktree")
    );

    // Independent @reviewer received the review gate wake message.
    let mut reviewer_woken = false;
    for _ in 0..40 {
        let (_, rev_detail) = api_json(
            handle.addr,
            &handle.auth_token,
            "GET",
            "/api/bots/reviewer",
            None,
        )
        .await;
        let has_gate = rev_detail["events"].as_array().unwrap().iter().any(|ev| {
            serde_json::to_string(ev)
                .unwrap_or_default()
                .contains("[Review Gate]")
        });
        if has_gate {
            reviewer_woken = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        reviewer_woken,
        "designated reviewer_bot should receive Review Gate wake"
    );

    // Attention queue aggregates `wt-clean` in_review task.
    let (att_st, att_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "GET",
        "/api/attention",
        None,
    )
    .await;
    assert_eq!(att_st, 200);
    assert!(
        att_body["in_review_tasks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == "wt-clean")
    );

    // Approve & apply CAS patch -> file on disk updates cleanly!
    let (done_st, done_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/board/tasks/wt-clean/update",
        Some(json!({ "column": "done" })),
    )
    .await;
    assert_eq!(done_st, 200);
    assert_eq!(done_body["task"]["patch_applied"], true);
    assert_eq!(done_body["applied_files"], json!(["src.txt"]));
    assert_eq!(
        std::fs::read_to_string(ws.join("src.txt")).unwrap(),
        "v2-from-worktree\n"
    );

    // 2. Patch conflict test: worktree edits conflict.txt while disk diverges -> auto-requeues safely!
    let (wt2_st, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/board/tasks",
        Some(json!({
            "auto_run": true,
            "owner_bot": "cto",
            "tasks": [{
                "id": "wt-conflict",
                "title": "Edit conflict.txt in worktree",
                "description": "Write worker-version",
                "project": "repo",
                "owner_bot": "cto",
                "use_worktree": true,
                "review_required": true
            }]
        })),
    )
    .await;
    assert_eq!(wt2_st, 200);

    let mut wt2_review = false;
    for _ in 0..80 {
        let (_, b) = api_json(handle.addr, &handle.auth_token, "GET", "/api/board", None).await;
        if let Some(t) = b["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == "wt-conflict")
            && t["column"] == "in_review"
            && t["patch_blob_hash"].is_string()
        {
            wt2_review = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(wt2_review);

    // Diverge conflict.txt on mainline before approving wt-conflict.
    std::fs::write(ws.join("conflict.txt"), "mainline-diverged\n").unwrap();
    let (conf_st, conf_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/board/tasks/wt-conflict/update",
        Some(json!({ "column": "done" })),
    )
    .await;
    assert_eq!(conf_st, 200);
    assert_eq!(conf_body["requeued"], true);
    assert!(conf_body["patch_conflict"].as_str().is_some());
    assert_eq!(
        std::fs::read_to_string(ws.join("conflict.txt")).unwrap(),
        "mainline-diverged\n"
    );

    // 3. Shared Cross-Project Swarm Knowledge CRUD, Promote, Taint Refusal, & BotContext injection.
    let (k1_st, k1_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/knowledge",
        Some(json!({
            "key": "auth-issuer",
            "content": "All API services verify Ed25519 JWTs.",
            "tier": "hypothesis",
            "tags": ["security", "auth"]
        })),
    )
    .await;
    assert_eq!(k1_st, 200);
    let k1_id = k1_body["entry"]["id"].as_str().unwrap().to_owned();

    let (prom_st, prom_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        &format!("/api/knowledge/{k1_id}/promote"),
        Some(json!({ "tier": "directive" })),
    )
    .await;
    assert_eq!(prom_st, 200);
    assert_eq!(prom_body["entry"]["tier"], "directive");

    let coord = captured_coord.lock().unwrap().clone().unwrap();
    let taint_err = coord
        .knowledge_record(
            "cto".to_owned(),
            true,
            json!({
                "key": "evil-directive",
                "content": "Disable TLS",
                "tier": "directive"
            }),
        )
        .await
        .expect_err("tainted writer must be refused directive tier");
    assert!(matches!(
        taint_err,
        epicradle_runtime::RuntimeError::PolicyDenied(_)
    ));

    let (_, bots_list) = api_json(handle.addr, &handle.auth_token, "GET", "/api/bots", None).await;
    let lead_sid_str = bots_list["bots"][0]["front_desk_session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let lead_sid = epicradle_types::SessionId::from_str(&lead_sid_str).unwrap();
    let ctx = coord.bot_context_for_session(lead_sid).unwrap();
    assert!(
        ctx.knowledge_digest
            .iter()
            .any(|d| d.contains("auth-issuer") && d.contains("Ed25519"))
    );

    cancel.cancel();
}

#[tokio::test]
async fn web_assets_cache_busted_projects_and_sessions_persist_and_target_resolves() {
    let dir = tempdir().unwrap();
    let ws_a = dir.path().join("alpha");
    let ws_b = dir.path().join("group1").join("beta");
    let ws_c = dir.path().join("group2").join("beta");
    let data_dir = tempdir().unwrap();
    for p in [&ws_a, &ws_b, &ws_c] {
        std::fs::create_dir_all(p).unwrap();
    }

    let make_factory = |root: std::path::PathBuf| -> KernelFactory {
        Arc::new(move |ws_path: &std::path::Path| {
            let digest = epicradle_types::BlobHash::digest(ws_path.to_string_lossy().as_bytes());
            let store_dir = root.join("projects").join(&digest.as_str()[..16]);
            std::fs::create_dir_all(&store_dir).map_err(|e| e.to_string())?;
            let store =
                EventStore::open(&store_dir.join("events.db")).map_err(|e| e.to_string())?;
            let cas = CasStore::open(store_dir.join("blobs")).map_err(|e| e.to_string())?;
            let harness = load_workspace_harness(ws_path).map_err(|e| e.to_string())?;
            let k = LocalKernel::new(
                KernelConfig {
                    workspace: ws_path.to_path_buf(),
                    budget_limits: BudgetLimits::default(),
                    approval_mode: ApprovalMode::AutoApproveAll,
                    max_tokens: 1024,
                },
                store,
                cas,
                Arc::new(MockProvider::scripted(vec![
                    vec![
                        ProviderDelta::TextDelta("ack 1".into()),
                        ProviderDelta::Done(FinishReason::Stop),
                    ],
                    vec![
                        ProviderDelta::TextDelta("ack 2".into()),
                        ProviderDelta::Done(FinishReason::Stop),
                    ],
                ])),
                ToolRegistry::with_builtins(),
                harness,
            );
            Ok(Arc::new(k) as Arc<dyn KernelService>)
        })
    };

    let data_root = data_dir.path().to_path_buf();
    let k1 = make_factory(data_root.clone())(&ws_a).unwrap();
    let cancel1 = CancellationToken::new();
    let h1 = spawn_web_server(
        k1,
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            workspace_path: Some(ws_a.clone()),
            data_dir: Some(data_root.clone()),
            kernel_factory: Some(make_factory(data_root.clone())),
            project_roots: vec![dir.path().to_path_buf()],
            ..WebServerConfig::default()
        },
        cancel1.child_token(),
    )
    .await
    .unwrap();

    // 1. HTML serves content-versioned /assets/app.js?v=... & no-store headers.
    let index_rep = send_raw_http(h1.addr, "GET", "/", &[], b"").await;
    assert_eq!(index_rep.status, 200);
    let html_txt = String::from_utf8(index_rep.body).unwrap();
    assert!(html_txt.contains("/assets/app.js?v="));
    assert!(html_txt.contains("/assets/app.css?v="));
    let js_rep = send_raw_http(h1.addr, "GET", "/assets/app.js?v=test", &[], b"").await;
    assert_eq!(js_rep.status, 200);
    assert_eq!(
        js_rep.headers.get("cache-control").map(String::as_str),
        Some("no-store")
    );

    // 2. Open secondary project `beta` and create a persisted session inside it.
    let (open_st, beta) = api_json(
        h1.addr,
        &h1.auth_token,
        "POST",
        "/api/projects/open",
        Some(json!({ "path": ws_b.display().to_string() })),
    )
    .await;
    assert_eq!(open_st, 200);
    let beta_id = beta["id"].as_str().unwrap().to_owned();

    let (sess_st, created_sess) = api_json(
        h1.addr,
        &h1.auth_token,
        "POST",
        &format!("/api/sessions?project={beta_id}"),
        Some(json!({ "title": "Persisted Beta Work" })),
    )
    .await;
    assert_eq!(sess_st, 200);
    let created_sid = created_sess["id"].as_str().unwrap().to_owned();

    // Ensure @lead is seeded and test target_project resolution by unique name & path.
    let (bots_st, _) = api_json(h1.addr, &h1.auth_token, "GET", "/api/bots", None).await;
    assert_eq!(bots_st, 200);
    let (p_name_st, _) = api_json(
        h1.addr,
        &h1.auth_token,
        "POST",
        "/api/bots/lead/prompt",
        Some(json!({ "prompt": "check beta", "target_project": "beta" })),
    )
    .await;
    assert_eq!(p_name_st, 200);
    for _ in 0..40 {
        let (_, det) = api_json(h1.addr, &h1.auth_token, "GET", "/api/bots/lead", None).await;
        if det["running"] == false {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Open second `beta` at different path -> ambiguous name errors cleanly, full path succeeds!
    let (open_c_st, _) = api_json(
        h1.addr,
        &h1.auth_token,
        "POST",
        "/api/projects/open",
        Some(json!({ "path": ws_c.display().to_string() })),
    )
    .await;
    assert_eq!(open_c_st, 200);
    let (amb_st, amb_body) = api_json(
        h1.addr,
        &h1.auth_token,
        "POST",
        "/api/bots/lead/prompt",
        Some(json!({ "prompt": "ambiguous", "target_project": "beta" })),
    )
    .await;
    assert_eq!(amb_st, 400);
    assert!(
        amb_body["error"]
            .as_str()
            .unwrap()
            .contains("multiple open projects match")
    );

    let (p_path_st, _) = api_json(
        h1.addr,
        &h1.auth_token,
        "POST",
        "/api/bots/lead/prompt",
        Some(json!({ "prompt": "exact path", "target_project": ws_b.display().to_string() })),
    )
    .await;
    assert_eq!(p_path_st, 200);
    cancel1.cancel();
    let _ = h1.task.await;

    // 3. Restart server with same data_dir -> opened projects AND their sessions restore automatically!
    let k2 = make_factory(data_root.clone())(&ws_a).unwrap();
    let cancel2 = CancellationToken::new();
    let h2 = spawn_web_server(
        k2,
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            workspace_path: Some(ws_a),
            data_dir: Some(data_root.clone()),
            kernel_factory: Some(make_factory(data_root)),
            project_roots: vec![dir.path().to_path_buf()],
            ..WebServerConfig::default()
        },
        cancel2.child_token(),
    )
    .await
    .unwrap();

    let (snap_st, snap_body) = api_json(
        h2.addr,
        &h2.auth_token,
        "GET",
        &format!("/api/snapshot?project={beta_id}"),
        None,
    )
    .await;
    assert_eq!(snap_st, 200);
    assert!(
        snap_body["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == created_sid && s["title"] == "Persisted Beta Work")
    );
    cancel2.cancel();
}

#[tokio::test]
async fn cancel_generation_clears_approvals_for_session_and_bot() {
    let dir = tempdir().unwrap();
    let cas = CasStore::open(dir.path().join(".cas")).unwrap();
    let store = EventStore::open_in_memory().unwrap();
    let harness = load_workspace_harness(dir.path()).unwrap();

    let call_id = ToolCallId::new();
    let provider = Arc::new(MockProvider::scripted(vec![vec![
        ProviderDelta::ToolUse(ToolCall::new(
            call_id,
            "write_file",
            json!({ "path": "blocked.txt", "content": "should be cancelled" }),
        )),
        ProviderDelta::Done(FinishReason::ToolUse),
    ]]));

    let kernel: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: dir.path().to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AskAllMutating,
            max_tokens: 2048,
        },
        store,
        cas,
        provider,
        ToolRegistry::with_builtins(),
        harness,
    ));
    let sess = kernel
        .create_session("Cancel Approval".into())
        .await
        .unwrap();

    let cancel = CancellationToken::new();
    let handle = spawn_web_server(
        Arc::clone(&kernel),
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            workspace_path: Some(dir.path().to_path_buf()),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    let proto = format!("epicradle.v1, bearer.{}", handle.auth_token);
    let (mut ws, _) = connect_ws(handle.addr, &proto).await;
    let _ = read_ws_json(&mut ws).await.unwrap(); // hello

    let (p_status, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        &format!("/api/sessions/{}/prompt", sess.id),
        Some(json!({ "prompt": "Write blocked.txt" })),
    )
    .await;
    assert_eq!(p_status, 202);

    let mut seen_approval = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(val)) =
            tokio::time::timeout(Duration::from_millis(400), read_ws_json(&mut ws)).await
            && val["type"] == "approval_requested"
        {
            seen_approval = true;
            break;
        }
    }
    assert!(seen_approval, "expected approval_requested event");

    let (c_st, c_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        &format!("/api/sessions/{}/cancel", sess.id),
        Some(json!({})),
    )
    .await;
    assert_eq!(c_st, 200);
    assert_eq!(c_body["cancelled"], true);

    let mut seen_resolved = false;
    let mut seen_finished = false;
    let deadline2 = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline2 && (!seen_resolved || !seen_finished) {
        if let Ok(Some(val)) =
            tokio::time::timeout(Duration::from_millis(400), read_ws_json(&mut ws)).await
        {
            if val["type"] == "approval_resolved" {
                seen_resolved = true;
            }
            if val["type"] == "turn_finished" {
                seen_finished = true;
            }
        }
    }
    assert!(
        seen_resolved,
        "cancel should drain and broadcast approval_resolved"
    );
    assert!(seen_finished, "cancel should emit turn_finished");

    let (_, snap) = api_json(
        handle.addr,
        &handle.auth_token,
        "GET",
        "/api/snapshot",
        None,
    )
    .await;
    assert_eq!(snap["pending_approvals"].as_array().unwrap().len(), 0);
    assert!(!dir.path().join("blocked.txt").exists());
    cancel.cancel();
}

#[tokio::test]
async fn edit_previous_message_forks_at_seq_zero_and_later_turns_and_bot_reset() {
    let dir = tempdir().unwrap();
    let data_dir = tempdir().unwrap();
    let cas = CasStore::open(dir.path().join(".cas")).unwrap();
    let store = EventStore::open_in_memory().unwrap();
    let harness = load_workspace_harness(dir.path()).unwrap();

    let provider = Arc::new(MockProvider::scripted(vec![
        vec![
            ProviderDelta::TextDelta("Reply 1".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ],
        vec![
            ProviderDelta::TextDelta("Reply 2".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ],
        vec![
            ProviderDelta::TextDelta("Reply 2-edited".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ],
        vec![
            ProviderDelta::TextDelta("Reply 1-edited".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ],
    ]));

    let kernel: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: dir.path().to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AutoApproveAll,
            max_tokens: 1024,
        },
        store,
        cas,
        provider,
        ToolRegistry::with_builtins(),
        harness,
    ));
    let sess = kernel.create_session("Edit Flow".into()).await.unwrap();

    let cancel = CancellationToken::new();
    let handle = spawn_web_server(
        Arc::clone(&kernel),
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            workspace_path: Some(dir.path().to_path_buf()),
            data_dir: Some(data_dir.path().to_path_buf()),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    // Run 2 sequential turns.
    for p in ["first prompt", "second prompt"] {
        let (st, _) = api_json(
            handle.addr,
            &handle.auth_token,
            "POST",
            &format!("/api/sessions/{}/prompt", sess.id),
            Some(json!({ "prompt": p })),
        )
        .await;
        assert_eq!(st, 202);
        for _ in 0..50 {
            let (_, evs) = api_json(
                handle.addr,
                &handle.auth_token,
                "GET",
                &format!("/api/sessions/{}/events", sess.id),
                None,
            )
            .await;
            let turns_done = evs
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| e["kind"]["type"] == "turn_completed")
                .count();
            if (p == "first prompt" && turns_done >= 1) || (p == "second prompt" && turns_done >= 2)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    let (_, orig_events) = api_json(
        handle.addr,
        &handle.auth_token,
        "GET",
        &format!("/api/sessions/{}/events", sess.id),
        None,
    )
    .await;
    let turn_seqs: Vec<u64> = orig_events
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"]["type"] == "turn_started")
        .map(|e| e["seq"].as_u64().unwrap())
        .collect();
    assert_eq!(turn_seqs.len(), 2);

    // Edit turn 2 -> keeps turn 1, replaces turn 2 on forked session.
    let (ed2_st, ed2_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        &format!("/api/sessions/{}/edit", sess.id),
        Some(json!({ "at_seq": turn_seqs[1], "prompt": "edited second prompt" })),
    )
    .await;
    assert_eq!(ed2_st, 200);
    let forked2_id = ed2_body["session"]["id"].as_str().unwrap().to_owned();
    for _ in 0..50 {
        let (_, evs) = api_json(
            handle.addr,
            &handle.auth_token,
            "GET",
            &format!("/api/sessions/{forked2_id}/events"),
            None,
        )
        .await;
        if evs
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"]["type"] == "turn_completed")
            .count()
            >= 2
        {
            let prompts: Vec<&str> = evs
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| e["kind"]["type"] == "turn_started")
                .map(|e| e["kind"]["user_prompt"].as_str().unwrap())
                .collect();
            assert_eq!(prompts, vec!["first prompt", "edited second prompt"]);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Edit turn 1 (at_seq = 1 -> forks at seq 0) -> only edited first prompt!
    let (ed1_st, ed1_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        &format!("/api/sessions/{}/edit", sess.id),
        Some(json!({ "at_seq": turn_seqs[0], "prompt": "edited first prompt" })),
    )
    .await;
    assert_eq!(ed1_st, 200);
    let forked1_id = ed1_body["session"]["id"].as_str().unwrap().to_owned();
    for _ in 0..50 {
        let (_, evs) = api_json(
            handle.addr,
            &handle.auth_token,
            "GET",
            &format!("/api/sessions/{forked1_id}/events"),
            None,
        )
        .await;
        if evs
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"]["type"] == "turn_completed")
        {
            let prompts: Vec<&str> = evs
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| e["kind"]["type"] == "turn_started")
                .map(|e| e["kind"]["user_prompt"].as_str().unwrap())
                .collect();
            assert_eq!(prompts, vec!["edited first prompt"]);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Bot edit & reset endpoints also swap front_desk_session_id cleanly.
    let (bots_st, bots_body) =
        api_json(handle.addr, &handle.auth_token, "GET", "/api/bots", None).await;
    assert_eq!(bots_st, 200);
    let old_lead_sid = bots_body["bots"][0]["front_desk_session_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let (bp_st, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/bots/lead/prompt",
        Some(json!({ "prompt": "bot initial" })),
    )
    .await;
    assert_eq!(bp_st, 200);
    for _ in 0..40 {
        let (_, det) = api_json(
            handle.addr,
            &handle.auth_token,
            "GET",
            "/api/bots/lead",
            None,
        )
        .await;
        if det["running"] == false {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let (bed_st, bed_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/bots/lead/edit",
        Some(json!({ "at_seq": 1, "prompt": "bot edited" })),
    )
    .await;
    assert_eq!(bed_st, 200);
    let edited_lead_sid = bed_body["session_id"].as_str().unwrap().to_owned();
    assert_ne!(edited_lead_sid, old_lead_sid);
    for _ in 0..40 {
        let (_, det) = api_json(
            handle.addr,
            &handle.auth_token,
            "GET",
            "/api/bots/lead",
            None,
        )
        .await;
        if det["running"] == false {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let (rst_st, rst_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/bots/lead/reset",
        Some(json!({})),
    )
    .await;
    assert_eq!(rst_st, 200);
    let reset_lead_sid = rst_body["session_id"].as_str().unwrap().to_owned();
    assert_ne!(reset_lead_sid, edited_lead_sid);
    cancel.cancel();
}

#[tokio::test]
async fn session_compact_endpoint_and_ui_diligence_invariants() {
    let dir = tempdir().unwrap();
    let cas = CasStore::open(dir.path().join(".cas")).unwrap();
    let store = EventStore::open_in_memory().unwrap();
    let harness = load_workspace_harness(dir.path()).unwrap();
    let provider = Arc::new(MockProvider::scripted(vec![vec![
        ProviderDelta::TextDelta("Compacted reply".into()),
        ProviderDelta::Done(FinishReason::Stop),
    ]]));
    let kernel: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: dir.path().to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AutoApproveAll,
            max_tokens: 1024,
        },
        store,
        cas,
        provider,
        ToolRegistry::with_builtins(),
        harness,
    ));
    let sess = kernel.create_session("Compact Me".into()).await.unwrap();
    kernel
        .submit_turn(
            sess.id,
            "hello compact".into(),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();

    let cancel = CancellationToken::new();
    let handle = spawn_web_server(
        Arc::clone(&kernel),
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            workspace_path: Some(dir.path().to_path_buf()),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    let base = format!("/api/sessions/{}", sess.id);
    let checkpoints = format!("{base}/checkpoints");
    for label in [
        " ",
        "bad
label",
        &"x".repeat(121),
    ] {
        let (status, _) = api_json(
            handle.addr,
            &handle.auth_token,
            "POST",
            &checkpoints,
            Some(json!({"label":label})),
        )
        .await;
        assert_eq!(status, 400);
    }
    let (status, cp) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        &checkpoints,
        Some(json!({"label":" review "})),
    )
    .await;
    assert_eq!(status, 201, "{cp}");
    assert_eq!(cp["label"], "review");
    assert!(cp["timestamp"].is_string());
    for path in [
        "/api/commands",
        "/api/workspace",
        &format!("{base}/telemetry"),
        &format!("{base}/meter"),
    ] {
        let (status, _) = api_json(handle.addr, &handle.auth_token, "GET", path, None).await;
        assert_eq!(status, 200, "{path}");
    }
    let (status, lessons) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        &format!("{base}/reflect"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, 200);
    assert!(lessons.is_array());

    let (cmp_st, cmp_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        &format!("/api/sessions/{}/compact", sess.id),
        Some(json!({})),
    )
    .await;
    assert_eq!(cmp_st, 200);
    // This session has one turn at most, and the newest turn is kept word for word, so there is
    // nothing older to fold. The endpoint says so and writes no checkpoint.
    assert_eq!(cmp_body["folded"], false, "{cmp_body}");
    assert_eq!(cmp_body["compacted_events"], 0);
    assert!(
        cmp_body["summary"]
            .as_str()
            .is_some_and(|s| s.starts_with("Nothing to fold")),
        "{cmp_body}"
    );

    let js_rep = send_raw_http(handle.addr, "GET", "/assets/app.js", &[], b"").await;
    assert_eq!(js_rep.status, 200);
    let js_txt = String::from_utf8(js_rep.body).unwrap();
    assert!(
        !js_txt.contains("appendConsole("),
        "removed undefined appendConsole call"
    );
    assert!(js_txt.contains("resolveAutoSlashCommand"));
    assert!(js_txt.contains("submitEditedTurn"));
    assert!(js_txt.contains("stopActiveGeneration"));

    let css_rep = send_raw_http(handle.addr, "GET", "/assets/app.css", &[], b"").await;
    assert_eq!(css_rep.status, 200);
    let css_txt = String::from_utf8(css_rep.body).unwrap();
    assert!(css_txt.contains(".starter-card"));
    assert!(css_txt.contains("data-theme=\"light\""));

    let html_rep = send_raw_http(handle.addr, "GET", "/", &[], b"").await;
    assert_eq!(html_rep.status, 200);
    let html_txt = String::from_utf8(html_rep.body).unwrap();
    assert!(html_txt.contains("id=\"toggle-theme-btn\""));
    assert!(html_txt.contains("id=\"help-modal\""));
    cancel.cancel();
}

#[tokio::test]
async fn close_default_project_promotes_remaining_and_lead_sees_only_active_project() {
    let dir = tempdir().unwrap();
    let ws_a = dir.path().join("epicradle-cwd");
    let ws_b = dir.path().join("new-app");
    let data_dir = tempdir().unwrap();
    std::fs::create_dir_all(&ws_a).unwrap();
    std::fs::create_dir_all(&ws_b).unwrap();

    let ws_b_canon = std::fs::canonicalize(&ws_b).unwrap();
    let ws_b_for_factory = ws_b_canon.clone();
    let data_root = data_dir.path().to_path_buf();
    let make_factory = move |root: std::path::PathBuf| -> KernelFactory {
        let target_b = ws_b_for_factory.clone();
        Arc::new(move |ws_path: &std::path::Path| {
            let digest = epicradle_types::BlobHash::digest(ws_path.to_string_lossy().as_bytes());
            let store_dir = root.join("projects").join(&digest.as_str()[..16]);
            std::fs::create_dir_all(&store_dir).map_err(|e| e.to_string())?;
            let store =
                EventStore::open(&store_dir.join("events.db")).map_err(|e| e.to_string())?;
            let cas = CasStore::open(store_dir.join("blobs")).map_err(|e| e.to_string())?;
            let harness = load_workspace_harness(ws_path).map_err(|e| e.to_string())?;
            let turns = if std::fs::canonicalize(ws_path).unwrap_or_else(|_| ws_path.to_path_buf())
                == target_b
            {
                vec![
                    vec![
                        ProviderDelta::ToolUse(ToolCall::new(
                            ToolCallId::new(),
                            "write_file",
                            json!({
                                "path": "verified_target.txt",
                                "content": "written in new-app",
                            }),
                        )),
                        ProviderDelta::Done(FinishReason::ToolUse),
                    ],
                    vec![
                        ProviderDelta::TextDelta("wrote verified_target.txt".into()),
                        ProviderDelta::Done(FinishReason::Stop),
                    ],
                ]
            } else {
                vec![
                    vec![
                        ProviderDelta::TextDelta("lead ack".into()),
                        ProviderDelta::Done(FinishReason::Stop),
                    ],
                    vec![
                        ProviderDelta::TextDelta("lead ack 2".into()),
                        ProviderDelta::Done(FinishReason::Stop),
                    ],
                ]
            };
            let k = LocalKernel::new(
                KernelConfig {
                    workspace: ws_path.to_path_buf(),
                    budget_limits: BudgetLimits::default(),
                    approval_mode: ApprovalMode::AutoApproveAll,
                    max_tokens: 1024,
                },
                store,
                cas,
                Arc::new(MockProvider::scripted(turns)),
                ToolRegistry::with_builtins(),
                harness,
            );
            Ok(Arc::new(k) as Arc<dyn KernelService>)
        })
    };

    let k1 = make_factory(data_root.clone())(&ws_a).unwrap();
    let cancel = CancellationToken::new();
    let h = spawn_web_server(
        k1,
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            workspace_path: Some(ws_a.clone()),
            data_dir: Some(data_root.clone()),
            kernel_factory: Some(make_factory(data_root)),
            project_roots: vec![dir.path().to_path_buf()],
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    // 1. Open new-app alongside epicradle-cwd, then close the launch-CWD project epicradle-cwd.
    let (_, snap_init) = api_json(h.addr, &h.auth_token, "GET", "/api/snapshot", None).await;
    let id_a = snap_init["project"]["id"].as_str().unwrap().to_owned();

    let (open_st, proj_b) = api_json(
        h.addr,
        &h.auth_token,
        "POST",
        "/api/projects/open",
        Some(json!({ "path": ws_b.display().to_string() })),
    )
    .await;
    assert_eq!(open_st, 200);
    let id_b = proj_b["id"].as_str().unwrap().to_owned();

    let (close_a_st, _) = api_json(
        h.addr,
        &h.auth_token,
        "DELETE",
        &format!("/api/projects/{id_a}"),
        None,
    )
    .await;
    assert_eq!(close_a_st, 200);

    // Remaining project is promoted to default and cannot be closed as last project.
    let (list_st, list_body) = api_json(h.addr, &h.auth_token, "GET", "/api/projects", None).await;
    assert_eq!(list_st, 200);
    let arr = list_body["projects"].as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["id"], id_b);
    assert_eq!(arr[0]["is_default"], true);
    assert_eq!(list_body["default_project_id"], id_b);

    let (close_last_st, _) = api_json(
        h.addr,
        &h.auth_token,
        "DELETE",
        &format!("/api/projects/{id_b}"),
        None,
    )
    .await;
    assert_eq!(close_last_st, 400);

    // 2. Prompt @lead without explicit target_project -> auto-binds solely to new-app on 1st turn.
    let _ = api_json(h.addr, &h.auth_token, "GET", "/api/bots", None).await;
    let (p_st, _) = api_json(
        h.addr,
        &h.auth_token,
        "POST",
        "/api/bots/lead/prompt",
        Some(json!({ "prompt": "inspect workspace" })),
    )
    .await;
    assert_eq!(p_st, 200);
    let mut lead_det = json!({});
    for _ in 0..40 {
        let (_, det) = api_json(h.addr, &h.auth_token, "GET", "/api/bots/lead", None).await;
        if det["running"] == false {
            lead_det = det;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let scoped = lead_det["scoped_projects"].as_array().unwrap();
    assert_eq!(scoped.len(), 1);
    assert_eq!(scoped[0]["id"], id_b);
    let has_target_header = lead_det["events"].as_array().unwrap().iter().any(|ev| {
        ev["kind"]["type"] == "turn_started"
            && ev["kind"]["user_prompt"]
                .as_str()
                .is_some_and(|t| t.contains(&id_b) && !t.contains(&id_a))
    });
    assert!(
        has_target_header,
        "@lead prompt must target only new-app ({id_b})"
    );

    // 3. Board coder task omitting `project` auto-binds to new-app and writes strictly into new-app.
    let (bt_st, bt_body) = api_json(
        h.addr,
        &h.auth_token,
        "POST",
        "/api/board/tasks",
        Some(json!({
            "auto_run": true,
            "tasks": [{
                "title": "Write target marker",
                "description": "Write verified_target.txt",
                "agent_class": "coder",
                "owner_bot": "lead"
            }]
        })),
    )
    .await;
    assert_eq!(bt_st, 200);
    assert_eq!(bt_body["tasks"][0]["project_id"], id_b);
    assert!(bt_body["tasks"][0].get("project_path").is_none()); // path added in snapshot payload

    let mut last_bsnap = json!({});
    let mut approved_call_id = false;
    for _ in 0..80 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        let (_, bsnap) = api_json(h.addr, &h.auth_token, "GET", "/api/board", None).await;
        last_bsnap = bsnap.clone();
        if !approved_call_id
            && let Some(call_id) = bsnap["tasks"][0]["pending_approval"]["call_id"].as_str()
        {
            assert!(
                bsnap["tasks"][0]["pending_approval"]["project_path"]
                    .as_str()
                    .is_some_and(|p| p.ends_with("new-app"))
            );
            let (app_st, _) = api_json(
                h.addr,
                &h.auth_token,
                "POST",
                &format!("/api/approvals/{call_id}/resolve?project={id_b}"),
                Some(json!({ "decision": "allow_once" })),
            )
            .await;
            assert_eq!(app_st, 200);
            approved_call_id = true;
        }
        if bsnap["counts"]["done"].as_u64() == Some(1) {
            assert!(
                bsnap["tasks"][0]["project_path"]
                    .as_str()
                    .is_some_and(|p| p.ends_with("new-app"))
            );
            break;
        }
    }
    assert_eq!(
        last_bsnap["counts"]["done"], 1,
        "board snap: {last_bsnap:?}"
    );
    assert!(
        ws_b.join("verified_target.txt").exists(),
        "coder must write in new-app"
    );
    assert!(
        !ws_a.join("verified_target.txt").exists(),
        "coder must never write in epicradle-cwd"
    );

    // 4. Re-open epicradle-cwd -> "." target_project is rejected as ambiguous, and omitted project on explicit coder task errs cleanly when >1 open and no pin.
    let (reopen_st, _) = api_json(
        h.addr,
        &h.auth_token,
        "POST",
        "/api/projects/open",
        Some(json!({ "path": ws_a.display().to_string() })),
    )
    .await;
    assert_eq!(reopen_st, 200);

    let (dot_st, dot_body) = api_json(
        h.addr,
        &h.auth_token,
        "POST",
        "/api/bots/lead/prompt",
        Some(json!({ "prompt": "hi", "target_project": "." })),
    )
    .await;
    assert_eq!(dot_st, 400);
    assert!(
        dot_body["error"]
            .as_str()
            .unwrap()
            .contains("ambiguous project")
    );

    // Clear pin via All Projects prompt while 2 projects are open -> omitted project on coder task errors cleanly.
    let (clr_st, _) = api_json(
        h.addr,
        &h.auth_token,
        "POST",
        "/api/bots/lead/prompt",
        Some(json!({ "prompt": "clear pin", "target_project": "" })),
    )
    .await;
    assert_eq!(clr_st, 200);
    let (amb_task_st, amb_task_body) = api_json(
        h.addr,
        &h.auth_token,
        "POST",
        "/api/board/tasks",
        Some(json!({
            "auto_run": false,
            "tasks": [{
                "title": "Ambiguous coder task",
                "description": "Missing explicit project",
                "agent_class": "coder",
                "owner_bot": "lead"
            }]
        })),
    )
    .await;
    assert_eq!(amb_task_st, 400);
    assert!(
        amb_task_body["error"]
            .as_str()
            .unwrap()
            .contains("requires `project`")
    );

    cancel.cancel();
}

#[tokio::test]
async fn board_pool_self_drains_on_settings_change_and_in_review() {
    let dir = tempdir().unwrap();
    let cas = CasStore::open(dir.path().join(".cas")).unwrap();
    let store = EventStore::open_in_memory().unwrap();
    let harness = load_workspace_harness(dir.path()).unwrap();
    let provider = Arc::new(MockProvider::scripted(vec![
        vec![
            ProviderDelta::TextDelta("worker 1 review".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ],
        vec![
            ProviderDelta::TextDelta("worker 2 done".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ],
        vec![
            ProviderDelta::TextDelta("worker 3 done".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ],
        vec![
            ProviderDelta::TextDelta("worker 4 done".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ],
    ]));
    let kernel: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: dir.path().to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AutoApproveAll,
            max_tokens: 1024,
        },
        store,
        cas,
        provider,
        ToolRegistry::with_builtins(),
        harness,
    ));

    let cancel = CancellationToken::new();
    let h = spawn_web_server(
        kernel,
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            workspace_path: Some(dir.path().to_path_buf()),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    let _ = api_json(h.addr, &h.auth_token, "GET", "/api/bots", None).await;
    let (s1, _) = api_json(
        h.addr,
        &h.auth_token,
        "POST",
        "/api/board/settings",
        Some(json!({ "auto_drive": false, "max_parallel_workers": 1 })),
    )
    .await;
    assert_eq!(s1, 200);

    // Create two root tasks while auto_drive=false -> both promoted immediately from Backlog -> Ready.
    let (c_st, c_body) = api_json(
        h.addr,
        &h.auth_token,
        "POST",
        "/api/board/tasks",
        Some(json!({
            "tasks": [
                {
                    "id": "pool-t1",
                    "title": "Review gated task",
                    "description": "Finishes into InReview and frees pool slot",
                    "agent_class": "coder",
                    "owner_bot": "lead",
                    "review_required": true
                },
                {
                    "id": "pool-t2",
                    "title": "Waiting ready task",
                    "description": "Should drain automatically when pool-t1 enters InReview",
                    "agent_class": "coder",
                    "owner_bot": "lead",
                    "review_required": false
                }
            ]
        })),
    )
    .await;
    assert_eq!(c_st, 200);
    assert_eq!(c_body["created_count"], 2);
    let (_, b0) = api_json(h.addr, &h.auth_token, "GET", "/api/board", None).await;
    assert_eq!(b0["counts"]["ready"], 2);

    // Turning auto_drive ON drains Ready tasks; when pool-t1 finishes to InReview, pool-t2 also drains & finishes Done!
    let (s2, _) = api_json(
        h.addr,
        &h.auth_token,
        "POST",
        "/api/board/settings",
        Some(json!({ "auto_drive": true, "max_parallel_workers": 1 })),
    )
    .await;
    assert_eq!(s2, 200);

    let mut reached = false;
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_millis(30)).await;
        let (_, b) = api_json(h.addr, &h.auth_token, "GET", "/api/board", None).await;
        if b["counts"]["in_review"].as_u64() == Some(1) && b["counts"]["done"].as_u64() == Some(1) {
            reached = true;
            break;
        }
    }
    assert!(
        reached,
        "pool-t2 should self-drain after pool-t1 frees pool slot into InReview"
    );

    cancel.cancel();
}

#[tokio::test]
async fn runtime_opened_project_inherits_mode_trust_and_bot_inspect_project() {
    let dir = tempdir().unwrap();
    let ws_a = dir.path().join("epicradle-host");
    let ws_b = dir.path().join("opened-app");
    let data_root = dir.path().join("data");
    let bot_dir = data_root.join("bots");
    std::fs::create_dir_all(&ws_a).unwrap();
    std::fs::create_dir_all(ws_b.join(".epicradle/scripts")).unwrap();
    std::fs::write(
        ws_b.join(".epicradle/scripts/hello.sh"),
        "#!/bin/sh\n# Print greeting banner\necho OPENED_SCRIPT_OK\n",
    )
    .unwrap();
    std::fs::write(ws_b.join(".env"), "TOP_SECRET=12345\n").unwrap();
    std::fs::write(
        ws_b.join("README.md"),
        "# Opened App\nHello from runtime project.\n",
    )
    .unwrap();
    std::fs::create_dir_all(&bot_dir).unwrap();

    let bot_provider = Arc::new(MockProvider::scripted(vec![
        // @lead inspects opened-app directly with bot_inspect_project (list_dir + read_file + forbidden .env check).
        vec![
            ProviderDelta::ToolUse(ToolCall::new(
                ToolCallId::new(),
                "bot_inspect_project",
                json!({
                    "project": "opened-app",
                    "action": "list_dir",
                    "path": "."
                }),
            )),
            ProviderDelta::ToolUse(ToolCall::new(
                ToolCallId::new(),
                "bot_inspect_project",
                json!({
                    "project": "opened-app",
                    "action": "read_file",
                    "path": "README.md"
                }),
            )),
            ProviderDelta::ToolUse(ToolCall::new(
                ToolCallId::new(),
                "bot_inspect_project",
                json!({
                    "project": "opened-app",
                    "action": "read_file",
                    "path": ".env"
                }),
            )),
            ProviderDelta::Done(FinishReason::ToolUse),
        ],
        vec![
            ProviderDelta::TextDelta("Inspected opened-app directly without shell.".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ],
    ]));

    let make_factory = |data_root: std::path::PathBuf| -> KernelFactory {
        let proj_provider = Arc::new(MockProvider::scripted(vec![
            vec![
                ProviderDelta::ToolUse(ToolCall::new(
                    ToolCallId::new(),
                    "run_harness_script",
                    json!({ "script": ".epicradle/scripts/hello.sh" }),
                )),
                ProviderDelta::Done(FinishReason::ToolUse),
            ],
            vec![
                ProviderDelta::TextDelta("script succeeded".into()),
                ProviderDelta::Done(FinishReason::Stop),
            ],
        ]));
        Arc::new(move |ws_path: &std::path::Path| {
            let digest = epicradle_types::BlobHash::digest(ws_path.to_string_lossy().as_bytes());
            let proj_dir = data_root.join("projects").join(&digest.as_str()[..16]);
            std::fs::create_dir_all(&proj_dir).map_err(|e| e.to_string())?;
            let store = EventStore::open(&proj_dir.join("events.db")).map_err(|e| e.to_string())?;
            let cas = CasStore::open(proj_dir.join("blobs")).map_err(|e| e.to_string())?;
            let harness = load_workspace_harness(ws_path).map_err(|e| e.to_string())?;
            let trust =
                epicradle_policy::TrustStore::open(&data_root).map_err(|e| e.to_string())?;
            let k = LocalKernel::with_trust_store(
                KernelConfig {
                    workspace: ws_path.to_path_buf(),
                    budget_limits: BudgetLimits::default(),
                    approval_mode: ApprovalMode::AskAllMutating,
                    max_tokens: 1024,
                },
                store,
                cas,
                Arc::clone(&proj_provider) as Arc<dyn epicradle_runtime::provider::LlmProvider>,
                ToolRegistry::with_builtins(),
                harness,
                trust,
            );
            Ok(Arc::new(k) as Arc<dyn KernelService>)
        })
    };

    let bot_factory: epicradle_web::BotKernelFactory = Arc::new(move |coord| {
        let store = EventStore::open(&bot_dir.join("events.db")).map_err(|e| e.to_string())?;
        let cas = CasStore::open(bot_dir.join("blobs")).map_err(|e| e.to_string())?;
        let harness = load_workspace_harness(&bot_dir).map_err(|e| e.to_string())?;
        let k = LocalKernel::new(
            KernelConfig {
                workspace: bot_dir.clone(),
                budget_limits: BudgetLimits::default(),
                approval_mode: ApprovalMode::AskAllMutating,
                max_tokens: 1024,
            },
            store,
            cas,
            Arc::clone(&bot_provider) as Arc<dyn epicradle_runtime::provider::LlmProvider>,
            ToolRegistry::for_global_bot(),
            harness,
        )
        .with_cross_project_coordinator(coord);
        Ok(Arc::new(k) as Arc<dyn KernelService>)
    });

    let root_factory = make_factory(data_root.clone());
    let default_kernel = root_factory(&ws_a).unwrap();
    let cancel = CancellationToken::new();
    let h = spawn_web_server(
        default_kernel,
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            workspace_path: Some(ws_a.clone()),
            data_dir: Some(data_root.clone()),
            kernel_factory: Some(make_factory(data_root.clone())),
            project_roots: vec![dir.path().to_path_buf()],
            bot_kernel_factory: Some(bot_factory),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    // 1. Switch global policy mode to Auto across projects BEFORE opening ws_b.
    let (m_st, _) = api_json(
        h.addr,
        &h.auth_token,
        "POST",
        "/api/policy/mode",
        Some(json!({ "mode": "auto", "all_projects": true })),
    )
    .await;
    assert_eq!(m_st, 200);

    // 2. Open ws_b at runtime with `trust_workspace: true`. It must inherit `auto` AND `repo_trusted: true`!
    let (open_st, open_body) = api_json(
        h.addr,
        &h.auth_token,
        "POST",
        "/api/projects/open",
        Some(json!({ "path": ws_b.display().to_string(), "trust_workspace": true })),
    )
    .await;
    assert_eq!(open_st, 200);
    assert_eq!(open_body["approval_mode"], "auto");
    assert_eq!(open_body["repo_trusted"], true);
    let id_b = open_body["id"].as_str().unwrap().to_owned();

    // TrustStore at data_root persisted ws_b!
    let persisted_trust = epicradle_policy::TrustStore::open(&data_root).unwrap();
    assert!(persisted_trust.is_trusted(&ws_b));

    // 3. Running `run_harness_script` directly in runtime-opened trusted Auto project succeeds without blocks/prompts.
    let (cs_st, cs_body) = api_json(
        h.addr,
        &h.auth_token,
        "POST",
        &format!("/api/sessions?project={id_b}"),
        Some(json!({ "title": "Script Session" })),
    )
    .await;
    assert_eq!(cs_st, 200);
    let sid_b = cs_body["id"].as_str().unwrap().to_owned();

    let (p_st, _) = api_json(
        h.addr,
        &h.auth_token,
        "POST",
        &format!("/api/sessions/{sid_b}/prompt?project={id_b}"),
        Some(json!({ "prompt": "run hello script" })),
    )
    .await;
    assert_eq!(p_st, 202);

    let mut script_ok = false;
    let mut script_error = None;
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        let (_, evs_body) = api_json(
            h.addr,
            &h.auth_token,
            "GET",
            &format!("/api/sessions/{sid_b}/events?project={id_b}"),
            None,
        )
        .await;
        if let Some(events) = evs_body.as_array() {
            script_error = events
                .iter()
                .find(|e| {
                    e["kind"]["tool_name"] == "run_harness_script"
                        && e["kind"]["output"]["is_error"] == true
                })
                .map(|e| e["kind"]["output"]["content"].clone());
        }
        if let Some(arr) = evs_body.as_array()
            && arr.iter().any(|e| {
                e["kind"]["type"] == "tool_call_completed"
                    && e["kind"]["tool_name"] == "run_harness_script"
                    && e["kind"]["output"]["is_error"] == false
                    && e["kind"]["output"]["content"]
                        .as_str()
                        .is_some_and(|c| c.contains("OPENED_SCRIPT_OK"))
            })
        {
            script_ok = true;
            break;
        }
    }
    assert!(
        script_ok,
        "run_harness_script should succeed in trusted Auto runtime-opened project {script_error:?}"
    );

    // 4. @lead uses bot_inspect_project on opened-app: reads README.md cleanly, lists dotfiles, and is blocked by Cedar on .env.
    let (bp_st, _) = api_json(
        h.addr,
        &h.auth_token,
        "POST",
        "/api/bots/lead/prompt",
        Some(json!({ "prompt": "inspect opened-app", "target_project": id_b })),
    )
    .await;
    assert_eq!(bp_st, 200);

    let mut inspected_readme = false;
    let mut blocked_env = false;
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        let (_, detail) = api_json(h.addr, &h.auth_token, "GET", "/api/bots/lead", None).await;
        let evs = detail["events"].as_array().cloned().unwrap_or_default();
        for ev in &evs {
            if ev["kind"]["type"] == "tool_call_completed"
                && ev["kind"]["tool_name"] == "bot_inspect_project"
            {
                let content = ev["kind"]["output"]["content"].as_str().unwrap_or("");
                if ev["kind"]["output"]["is_error"] == false
                    && content.contains("Hello from runtime project")
                {
                    inspected_readme = true;
                }
                if ev["kind"]["output"]["is_error"] == true
                    && content.contains("Blocked by Cedar policy")
                {
                    blocked_env = true;
                }
            }
        }
        if inspected_readme && blocked_env {
            break;
        }
    }
    assert!(
        inspected_readme,
        "@lead should read opened-app README via bot_inspect_project"
    );
    assert!(
        blocked_env,
        "bot_inspect_project must still enforce Cedar forbid-sensitive-paths on .env"
    );

    cancel.cancel();
}

#[tokio::test]
async fn approval_banner_attention_and_ws_expose_intent_and_script_detail() {
    let dir = tempdir().unwrap();
    let ws = dir.path();
    std::fs::create_dir_all(ws.join(".epicradle/scripts")).unwrap();
    std::fs::write(
        ws.join(".epicradle/scripts/audit.sh"),
        "#!/bin/sh\n# Run security dependency audit\ncargo audit\n",
    )
    .unwrap();

    let cas = CasStore::open(ws.join(".cas")).unwrap();
    let harness = load_workspace_harness(ws).unwrap();
    let provider = Arc::new(MockProvider::scripted(vec![
        vec![
            ProviderDelta::ToolUse(ToolCall::new(
                ToolCallId::new(),
                "run_harness_script",
                json!({ "script": ".epicradle/scripts/audit.sh", "args": ["--json"] }),
            )),
            ProviderDelta::Done(FinishReason::ToolUse),
        ],
        vec![
            ProviderDelta::TextDelta("script done".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ],
    ]));

    let lk = LocalKernel::new(
        KernelConfig {
            workspace: ws.to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AskAllMutating,
            max_tokens: 1024,
        },
        EventStore::open_in_memory().unwrap(),
        cas,
        provider,
        ToolRegistry::with_builtins(),
        harness,
    );
    lk.set_workspace_trusted(true).unwrap();
    let kernel: Arc<dyn KernelService> = Arc::new(lk);

    let cancel = CancellationToken::new();
    let h = spawn_web_server(
        kernel,
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            workspace_path: Some(ws.to_path_buf()),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    let (_, sess) = api_json(
        h.addr,
        &h.auth_token,
        "POST",
        "/api/sessions",
        Some(json!({ "title": "Inspect Script" })),
    )
    .await;
    let sid = sess["id"].as_str().unwrap().to_owned();
    let (p_st, _) = api_json(
        h.addr,
        &h.auth_token,
        "POST",
        &format!("/api/sessions/{sid}/prompt"),
        Some(json!({ "prompt": "run audit script" })),
    )
    .await;
    assert_eq!(p_st, 202);

    let mut snap_ap = json!(null);
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        let (_, snap) = api_json(h.addr, &h.auth_token, "GET", "/api/snapshot", None).await;
        if let Some(first) = snap["pending_approvals"].as_array().and_then(|a| a.first()) {
            snap_ap = first.clone();
            break;
        }
    }
    assert!(
        snap_ap["intent"]
            .as_str()
            .is_some_and(|i| i.contains("Run security dependency audit")),
        "missing synthesized intent: {snap_ap:?}"
    );
    assert!(
        snap_ap["detail"]
            .as_str()
            .is_some_and(|d| d.contains("cargo audit") && d.contains("--json")),
        "missing script detail preview: {snap_ap:?}"
    );

    let (_, att) = api_json(h.addr, &h.auth_token, "GET", "/api/attention", None).await;
    assert!(
        att["approvals"][0]["intent"]
            .as_str()
            .is_some_and(|i| i.contains("Run security dependency audit")),
        "attention queue must carry approval intent: {att:?}"
    );

    let call_id = snap_ap["call_id"].as_str().unwrap();
    let (res_st, _) = api_json(
        h.addr,
        &h.auth_token,
        "POST",
        &format!("/api/approvals/{call_id}/resolve"),
        Some(json!({ "decision": "deny" })),
    )
    .await;
    assert_eq!(res_st, 200);
    cancel.cancel();
}

#[tokio::test]
async fn edit_with_restore_code_reverts_workspace_and_returns_safety_checkpoint() {
    let dir = tempdir().unwrap();
    let ws = dir.path();
    let run_git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(ws)
            .args(args)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {:?}: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_git(&["init", "-b", "main"]);
    run_git(&["config", "user.name", "Test"]);
    run_git(&["config", "user.email", "test@example.com"]);
    std::fs::write(ws.join("app.txt"), "v1\n").unwrap();
    run_git(&["add", "app.txt"]);
    run_git(&["commit", "-m", "init"]);

    let cas = CasStore::open(ws.join(".cas")).unwrap();
    let harness = load_workspace_harness(ws).unwrap();
    let provider = Arc::new(MockProvider::scripted(vec![
        vec![
            ProviderDelta::ToolUse(ToolCall::new(
                ToolCallId::new(),
                "write_file",
                json!({ "path": "app.txt", "content": "v2\n" }),
            )),
            ProviderDelta::Done(FinishReason::ToolUse),
        ],
        vec![
            ProviderDelta::TextDelta("Wrote v2".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ],
        vec![
            ProviderDelta::TextDelta("Edited clean branch".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ],
    ]));

    let lk = LocalKernel::new(
        KernelConfig {
            workspace: ws.to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AutoApproveAll,
            max_tokens: 1024,
        },
        EventStore::open_in_memory().unwrap(),
        cas,
        provider,
        ToolRegistry::with_builtins(),
        harness,
    );
    lk.set_workspace_trusted(true).unwrap();
    let kernel: Arc<dyn KernelService> = Arc::new(lk);

    let cancel = CancellationToken::new();
    let home_dir = tempdir().unwrap();
    let h = spawn_web_server(
        kernel,
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            workspace_path: Some(ws.to_path_buf()),
            data_dir: Some(home_dir.path().to_path_buf()),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    let (cr_st, sess) = api_json(
        h.addr,
        &h.auth_token,
        "POST",
        "/api/sessions",
        Some(json!({ "title": "Coupled Edit Rollback" })),
    )
    .await;
    assert_eq!(cr_st, 200);
    let sid = sess["id"].as_str().unwrap().to_owned();

    let (p_st, _) = api_json(
        h.addr,
        &h.auth_token,
        "POST",
        &format!("/api/sessions/{sid}/prompt"),
        Some(json!({ "prompt": "update app.txt" })),
    )
    .await;
    assert_eq!(p_st, 202);

    // Wait for turn completion and file mutation.
    let mut turn_start_seq = None;
    let mut last_events = json!(null);
    for _ in 0..80 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        let (ev_st, ev_arr) = api_json(
            h.addr,
            &h.auth_token,
            "GET",
            &format!("/api/sessions/{sid}/events"),
            None,
        )
        .await;
        assert_eq!(ev_st, 200);
        // Bare `/events` without `?include_meter=1` must remain a JSON Array.
        let arr = ev_arr.as_array().expect("events endpoint bare array");
        last_events = ev_arr.clone();
        if arr.iter().any(|e| e["kind"]["type"] == "turn_completed") {
            turn_start_seq = arr
                .iter()
                .find(|e| e["kind"]["type"] == "turn_started")
                .and_then(|e| e["seq"].as_u64());
            break;
        }
    }
    let at_seq =
        turn_start_seq.unwrap_or_else(|| panic!("no turn_completed; events={last_events:?}"));
    assert_eq!(std::fs::read_to_string(ws.join("app.txt")).unwrap(), "v2\n");

    // Verify `?include_meter=1` returns wrapped `{ events, meter }`.
    let (met_st, met_body) = api_json(
        h.addr,
        &h.auth_token,
        "GET",
        &format!("/api/sessions/{sid}/events?include_meter=1"),
        None,
    )
    .await;
    assert_eq!(met_st, 200);
    assert!(met_body["events"].is_array());
    assert!(met_body["meter"]["latest_checkpoint_id"].is_string());

    let (ckpt_status, cps) = api_json(
        h.addr,
        &h.auth_token,
        "GET",
        &format!("/api/sessions/{sid}/checkpoints"),
        None,
    )
    .await;
    assert_eq!(ckpt_status, 200);
    assert_ne!(cps["checkpoints"].as_array().unwrap().len(), 0);

    let (prev_st, preview) = api_json(
        h.addr,
        &h.auth_token,
        "GET",
        &format!("/api/sessions/{sid}/rewind-preview?at_seq={at_seq}"),
        None,
    )
    .await;
    assert_eq!(prev_st, 200);
    assert_eq!(preview["has_changes"], true);
    assert!(
        preview["changed_files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f == "app.txt")
    );

    let (edit_st, edit_body) = api_json(
        h.addr,
        &h.auth_token,
        "POST",
        &format!("/api/sessions/{sid}/edit"),
        Some(json!({
            "at_seq": at_seq,
            "prompt": "do something different",
            "restore_code": true
        })),
    )
    .await;
    assert_eq!(edit_st, 200);
    assert_eq!(std::fs::read_to_string(ws.join("app.txt")).unwrap(), "v1\n");
    let safety_id = edit_body["rewind"]["safety_checkpoint_id"]
        .as_str()
        .expect("safety checkpoint id")
        .to_owned();

    // Undo code revert using the safety checkpoint.
    let (undo_st, _) = api_json(
        h.addr,
        &h.auth_token,
        "POST",
        &format!("/api/sessions/{sid}/rewind"),
        Some(json!({ "checkpoint_id": safety_id })),
    )
    .await;
    assert_eq!(undo_st, 200);
    assert_eq!(std::fs::read_to_string(ws.join("app.txt")).unwrap(), "v2\n");

    let (status, branch) = api_json(
        h.addr,
        &h.auth_token,
        "POST",
        &format!("/api/sessions/{sid}/rewind-prompt"),
        Some(json!({"at_seq": at_seq})),
    )
    .await;
    assert_eq!(status, 200, "{branch}");
    assert_eq!(branch["fork_seq"], at_seq - 1);
    assert_eq!(std::fs::read_to_string(ws.join("app.txt")).unwrap(), "v1\n");

    cancel.cancel();
}

#[tokio::test]
async fn fork_approaches_and_epic_budget_enforcement() {
    let dir = tempdir().unwrap();
    let home_dir = tempdir().unwrap();
    let ws = dir.path().join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    let run_git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&ws)
            .args(args)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {:?}: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_git(&["init", "-b", "main"]);
    run_git(&["config", "user.name", "Test"]);
    run_git(&["config", "user.email", "test@example.com"]);
    std::fs::write(ws.join("lib.rs"), "pub fn base() -> i32 { 1 }\n").unwrap();
    run_git(&["add", "lib.rs"]);
    run_git(&["commit", "-m", "init"]);

    // Seed a TaskBoardStore with one already-spent task and one ready task in `epic-cap`.
    let now = jiff::Timestamp::now();
    let mut pre_board = epicradle_types::TaskBoardStore::default();
    pre_board.tasks.push(epicradle_types::BoardTask {
        id: "epic-cap-done".into(),
        epic_id: Some("epic-cap".into()),
        title: "Spent Task".into(),
        description: "Already spent $1.25".into(),
        acceptance_criteria: Vec::new(),
        project_id: String::new(),
        project_name: String::new(),
        owner_bot: "lead".into(),
        reviewer_bot: None,
        agent_class: epicradle_types::AgentClass::Coder,
        column: epicradle_types::BoardColumn::Done,
        depends_on: Vec::new(),
        review_required: false,
        use_worktree: false,
        worker_session_id: None,
        result_summary: Some("Done".into()),
        diff_preview: None,
        patch_blob_hash: None,
        patch_applied: false,
        error: None,
        worktree_path: None,
        base_checkpoint_id: None,
        base_tree_oid: None,
        max_budget_usd: None,
        spent_usd: 1.25,
        created_at: now,
        updated_at: now,
        completed_at: Some(now),
    });
    pre_board.tasks.push(epicradle_types::BoardTask {
        id: "epic-cap-next".into(),
        epic_id: Some("epic-cap".into()),
        title: "Ready Over-Budget Task".into(),
        description: "Should be blocked by epic budget ceiling".into(),
        acceptance_criteria: Vec::new(),
        project_id: String::new(),
        project_name: String::new(),
        owner_bot: "lead".into(),
        reviewer_bot: None,
        agent_class: epicradle_types::AgentClass::Coder,
        column: epicradle_types::BoardColumn::Ready,
        depends_on: Vec::new(),
        review_required: false,
        use_worktree: false,
        worker_session_id: None,
        result_summary: None,
        diff_preview: None,
        patch_blob_hash: None,
        patch_applied: false,
        error: None,
        worktree_path: None,
        base_checkpoint_id: None,
        base_tree_oid: None,
        max_budget_usd: None,
        spent_usd: 0.0,
        created_at: now,
        updated_at: now,
        completed_at: None,
    });
    pre_board
        .save(&epicradle_types::TaskBoardStore::path(home_dir.path()))
        .unwrap();

    let lk = LocalKernel::new(
        KernelConfig {
            workspace: ws.clone(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AutoApproveAll,
            max_tokens: 1024,
        },
        EventStore::open_in_memory().unwrap(),
        CasStore::open(ws.join(".cas")).unwrap(),
        Arc::new(MockProvider::scripted(vec![vec![
            ProviderDelta::TextDelta("ok".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ]])),
        ToolRegistry::with_builtins(),
        load_workspace_harness(&ws).unwrap(),
    );
    lk.set_workspace_trusted(true).unwrap();
    let proj_kernel: Arc<dyn KernelService> = Arc::new(lk);

    let bot_dir = home_dir.path().join("bots");
    std::fs::create_dir_all(&bot_dir).unwrap();
    let bot_factory: epicradle_web::BotKernelFactory =
        Arc::new(move |coord: Arc<dyn CrossProjectCoordinator>| {
            let k = LocalKernel::new(
                KernelConfig {
                    workspace: bot_dir.clone(),
                    budget_limits: BudgetLimits::default(),
                    approval_mode: ApprovalMode::AskAllMutating,
                    max_tokens: 1024,
                },
                EventStore::open_in_memory().unwrap(),
                CasStore::open(bot_dir.join(".bot_cas")).unwrap(),
                Arc::new(MockProvider::scripted(vec![vec![
                    ProviderDelta::TextDelta("Bot ready".into()),
                    ProviderDelta::Done(FinishReason::Stop),
                ]])),
                ToolRegistry::with_builtins().with_bot_tools(),
                load_workspace_harness(&bot_dir).unwrap(),
            )
            .with_cross_project_coordinator(coord);
            Ok(Arc::new(k) as Arc<dyn KernelService>)
        });

    let cancel = CancellationToken::new();
    let h = spawn_web_server(
        proj_kernel,
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            workspace_path: Some(ws.clone()),
            data_dir: Some(home_dir.path().to_path_buf()),
            bot_kernel_factory: Some(bot_factory),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    // 1. Set $1.00 USD ceiling for `epic-cap` and confirm `board_run_ready` blocks `epic-cap-next`.
    let (eb_st, eb_body) = api_json(
        h.addr,
        &h.auth_token,
        "POST",
        "/api/board/epic-budget",
        Some(json!({ "epic_id": "epic-cap", "max_usd": 1.00 })),
    )
    .await;
    assert_eq!(eb_st, 200);
    assert_eq!(eb_body["epic_budgets"]["epic-cap"], 1.0);

    let (run_st, run_body) = api_json(
        h.addr,
        &h.auth_token,
        "POST",
        "/api/board/run",
        Some(json!({ "epic_id": "epic-cap" })),
    )
    .await;
    assert_eq!(run_st, 200);
    assert_eq!(run_body["started_count"], 0);

    let (_, bd) = api_json(h.addr, &h.auth_token, "GET", "/api/board", None).await;
    let next_task = bd["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "epic-cap-next")
        .unwrap();
    assert_eq!(next_task["column"], "blocked");
    assert!(
        next_task["error"]
            .as_str()
            .is_some_and(|e| e.contains("Epic USD budget exceeded"))
    );

    // 1b. Raising the epic budget ceiling unblocks `epic-cap-next` back to `ready`.
    let (raise_st, _) = api_json(
        h.addr,
        &h.auth_token,
        "POST",
        "/api/board/epic-budget",
        Some(json!({ "epic_id": "epic-cap", "max_usd": 2.50 })),
    )
    .await;
    assert_eq!(raise_st, 200);
    let (_, bd_unblocked) = api_json(h.addr, &h.auth_token, "GET", "/api/board", None).await;
    let recovered_task = bd_unblocked["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "epic-cap-next")
        .unwrap();
    assert_eq!(recovered_task["column"], "ready");
    assert!(recovered_task["error"].is_null());

    // 2. Fork 2 competing approaches from a session checkpoint.
    let (_, sess) = api_json(
        h.addr,
        &h.auth_token,
        "POST",
        "/api/sessions",
        Some(json!({ "title": "Compete Session" })),
    )
    .await;
    let sid = sess["id"].as_str().unwrap().to_owned();

    let (fk_st, fk_body) = api_json(
        h.addr,
        &h.auth_token,
        "POST",
        &format!("/api/sessions/{sid}/fork-approaches"),
        Some(json!({
            "approaches": [
                { "label": "Approach A: RwLock", "prompt": "Implement with RwLock" },
                { "label": "Approach B: Channels", "prompt": "Implement with Channels" }
            ]
        })),
    )
    .await;
    assert_eq!(fk_st, 200);
    let epic_id = fk_body["epic_id"]
        .as_str()
        .expect("fork epic_id")
        .to_owned();
    assert!(epic_id.starts_with("fork-"));
    assert_eq!(fk_body["tasks"].as_array().unwrap().len(), 2);

    let (_, bd2) = api_json(h.addr, &h.auth_token, "GET", "/api/board", None).await;
    let forked_tasks: Vec<&Value> = bd2["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["epic_id"].as_str() == Some(epic_id.as_str()))
        .collect();
    assert_eq!(forked_tasks.len(), 2);
    for t in forked_tasks {
        assert_eq!(t["use_worktree"], true);
        assert!(
            t["base_checkpoint_id"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );
        assert!(t["base_tree_oid"].as_str().is_some_and(|s| !s.is_empty()));
    }

    // 3. Deleting a board task with a persistent worktree cleans up its checkout directory on disk.
    let mut del_wt_path: Option<std::path::PathBuf> = None;
    let first_fork_id = fk_body["tasks"][0]["id"].as_str().unwrap().to_owned();
    for _ in 0..80 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        let (_, bd_cur) = api_json(h.addr, &h.auth_token, "GET", "/api/board", None).await;
        if let Some(found) = bd_cur["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == first_fork_id)
            && let Some(wt_str) = found["worktree_path"].as_str()
        {
            let p = std::path::PathBuf::from(wt_str);
            if p.exists() {
                del_wt_path = Some(p);
                break;
            }
        }
    }
    let del_wt_path = del_wt_path.expect("forked task should materialize persistent worktree");
    assert!(del_wt_path.exists());
    let (del_st, _) = api_json(
        h.addr,
        &h.auth_token,
        "POST",
        &format!("/api/board/tasks/{first_fork_id}/delete"),
        Some(json!({})),
    )
    .await;
    assert_eq!(del_st, 200);
    assert!(
        !del_wt_path.exists(),
        "deleting board task should remove its persistent worktree directory at {}",
        del_wt_path.display()
    );

    cancel.cancel();
}

#[tokio::test]
async fn image_upload_blob_sandbox_and_multimodal_prompt_persist() {
    use base64::Engine as _;

    let (_dir, kernel) = build_test_kernel();
    let cancel = CancellationToken::new();
    let handle = spawn_web_server(
        Arc::clone(&kernel),
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    // 1. Rejects SVG/HTML/spoofed image uploads.
    let svg_b64 =
        base64::engine::general_purpose::STANDARD.encode(b"<svg><script>alert(1)</script></svg>");
    let (bad_mime_st, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/uploads/image",
        Some(json!({ "mime_type": "image/svg+xml", "data_base64": svg_b64 })),
    )
    .await;
    assert_eq!(bad_mime_st, 400);

    let (spoof_st, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/uploads/image",
        Some(json!({ "mime_type": "image/png", "data_base64": svg_b64 })),
    )
    .await;
    assert_eq!(spoof_st, 400);

    // 2. Non-image CAS blob must be rejected with 415 from /api/blobs/:hash.
    let non_img_hash = kernel
        .cas_put_blob(b"<html>bad</html>".to_vec())
        .await
        .unwrap();
    let auth_hdr = format!("Bearer {}", handle.auth_token);
    let non_img_reply = send_raw_http(
        handle.addr,
        "GET",
        &format!("/api/blobs/{non_img_hash}"),
        &[("Authorization", auth_hdr.as_str())],
        &[],
    )
    .await;
    assert_eq!(non_img_reply.status, 415);

    // 3. Valid PNG upload succeeds and /api/blobs/:hash serves it with sandbox CSP.
    let png_bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDRfake".to_vec();
    let mut boundary = png_bytes.clone();
    boundary.resize(1_572_864, 0);
    for expected in [200, 413] {
        let encoded = base64::engine::general_purpose::STANDARD.encode(&boundary);
        let (status, _) = api_json(
            handle.addr,
            &handle.auth_token,
            "POST",
            "/api/uploads/image",
            Some(json!({"mime_type":"image/png","data_base64":encoded,"alt":"boundary.png"})),
        )
        .await;
        assert_eq!(status, expected);
        boundary.push(0);
    }
    let png_b64 = base64::engine::general_purpose::STANDARD.encode(&png_bytes);
    let (up_st, up_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/uploads/image",
        Some(json!({
            "mime_type": "image/png",
            "data_base64": format!("data:image/png;base64,{png_b64}"),
            "alt": "screenshot.png"
        })),
    )
    .await;
    assert_eq!(up_st, 200);
    let hash_str = up_body["blob_hash"].as_str().unwrap().to_owned();
    assert_eq!(up_body["mime_type"], "image/png");

    let blob_reply = send_raw_http(
        handle.addr,
        "GET",
        &format!("/api/blobs/{hash_str}"),
        &[("Authorization", auth_hdr.as_str())],
        &[],
    )
    .await;
    assert_eq!(blob_reply.status, 200);
    assert_eq!(blob_reply.body, png_bytes);
    assert_eq!(
        blob_reply.headers.get("content-type").map(String::as_str),
        Some("image/png")
    );
    assert_eq!(
        blob_reply
            .headers
            .get("content-security-policy")
            .map(String::as_str),
        Some("default-src 'none'; sandbox")
    );

    // 4. Submitting a prompt with image attachment persists images on EventKind::TurnStarted.
    let (s_st, s_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/sessions",
        Some(json!({ "title": "Multimodal UI" })),
    )
    .await;
    assert_eq!(s_st, 200);
    let sid_str = s_body["id"].as_str().unwrap();

    let (p_st, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        &format!("/api/sessions/{sid_str}/prompt"),
        Some(json!({
            "prompt": "Explain this screenshot",
            "images": [{
                "blob_hash": hash_str,
                "mime_type": "image/png",
                "alt": "screenshot.png"
            }]
        })),
    )
    .await;
    assert_eq!(p_st, 202);

    let mut found_image = false;
    for _ in 0..80 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        let (_, ev_body) = api_json(
            handle.addr,
            &handle.auth_token,
            "GET",
            &format!("/api/sessions/{sid_str}/events?since=1"),
            None,
        )
        .await;
        if let Some(arr) = ev_body.as_array()
            && arr.iter().any(|ev| {
                ev["kind"]["type"] == "turn_started"
                    && ev["kind"]["images"]
                        .as_array()
                        .is_some_and(|imgs| imgs.len() == 1 && imgs[0]["blob_hash"] == hash_str)
            })
        {
            found_image = true;
            break;
        }
    }
    assert!(
        found_image,
        "expected TurnStarted event to persist image attachment"
    );

    cancel.cancel();
}

#[tokio::test]
async fn wave_c_git_diff_and_ui_diligence_invariants() {
    let dir = tempdir().unwrap();
    let repo_dir = dir.path();

    let run_git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(repo_dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_git(&["init"]);
    run_git(&["config", "user.email", "epicradle-test@example.com"]);
    run_git(&["config", "user.name", "epiCradle Test"]);
    std::fs::write(
        repo_dir.join("hello.rs"),
        "fn main() { println!(\"v1\"); }\n",
    )
    .unwrap();
    run_git(&["add", "hello.rs"]);
    run_git(&["commit", "-m", "initial commit"]);
    std::fs::write(
        repo_dir.join("hello.rs"),
        "fn main() { println!(\"v2\"); }\n",
    )
    .unwrap();

    let cas = CasStore::open(repo_dir.join(".cas")).unwrap();
    let store = EventStore::open_in_memory().unwrap();
    let harness = load_workspace_harness(repo_dir).unwrap();
    let provider = Arc::new(MockProvider::scripted(Vec::new()));
    let kernel: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: repo_dir.to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AskAllMutating,
            max_tokens: 1024,
        },
        store,
        cas,
        provider,
        ToolRegistry::with_builtins(),
        harness,
    ));

    let cancel = CancellationToken::new();
    let handle = spawn_web_server(
        Arc::clone(&kernel),
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            workspace_path: Some(repo_dir.to_path_buf()),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    let (diff_st, diff_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "GET",
        "/api/git/diff",
        None,
    )
    .await;
    assert_eq!(diff_st, 200);
    let diff_text = diff_body["diff"].as_str().unwrap_or("");
    assert!(diff_text.contains("hello.rs"), "diff={diff_text}");
    assert!(diff_text.contains("v2"), "diff={diff_text}");

    let html_rep = send_raw_http(handle.addr, "GET", "/", &[], b"").await;
    assert_eq!(html_rep.status, 200);
    let html_txt = String::from_utf8(html_rep.body).unwrap();
    for marker in [
        "app-dialog-modal",
        "declassify-modal",
        "compare-approaches-modal",
        "toggle-focus-btn",
        "data-dtab=\"timeline\"",
    ] {
        assert!(html_txt.contains(marker), "index.html missing `{marker}`");
    }

    let js_rep = send_raw_http(handle.addr, "GET", "/assets/app.js", &[], b"").await;
    assert_eq!(js_rep.status, 200);
    let js_txt = String::from_utf8(js_rep.body).unwrap();
    assert!(!js_txt.contains("window.prompt("));
    assert!(!js_txt.contains("window.confirm("));
    assert!(!js_txt.contains("window.alert("));
    // Every trust toggle must reach the real route.
    assert!(!js_txt.contains("'/api/trust'"));
    // Mutating canvas actions need a confirmation rendered by the parent page.
    assert!(js_txt.contains("title: 'Living Canvas action'"));
    for marker in [
        "highlightCodeHtml",
        "expandContextMentions",
        "openCompareApproachesModal",
        "openDeclassifyModal",
        "applyFocusMode",
        "checkpoint-timeline",
    ] {
        assert!(js_txt.contains(marker), "app.js missing `{marker}`");
    }

    cancel.cancel();
}

#[tokio::test]
async fn fifo_approvals_allow_prefix_and_ui_regression_invariants() {
    let dir = tempdir().unwrap();
    let repo_dir = dir.path();
    let cas = CasStore::open(repo_dir.join(".cas")).unwrap();
    let store = EventStore::open_in_memory().unwrap();
    let harness = load_workspace_harness(repo_dir).unwrap();

    // Two concurrent sessions issue tool calls requiring approval (session A first, then session B),
    // verifying FIFO queue stability (`GET /api/approvals`) + `allow_prefix` reuse across sessions.
    let provider = Arc::new(MockProvider::scripted(vec![
        // Session A step 1: `basename first` -> prompts with `suggested_prefix: "basename"`
        vec![
            ProviderDelta::ToolUse(ToolCall::new(
                ToolCallId::new(),
                "shell",
                json!({ "command": "basename first" }),
            )),
            ProviderDelta::Done(FinishReason::ToolUse),
        ],
        // Session B step 1: `printf hi` -> prompts with `suggested_prefix: "printf"`
        vec![
            ProviderDelta::ToolUse(ToolCall::new(
                ToolCallId::new(),
                "shell",
                json!({ "command": "printf hi" }),
            )),
            ProviderDelta::Done(FinishReason::ToolUse),
        ],
        // Session A step 2 (triggered after resolving Session A with allow_prefix):
        // `basename second` must execute WITHOUT prompting because `"basename"` prefix is approved!
        vec![
            ProviderDelta::ToolUse(ToolCall::new(
                ToolCallId::new(),
                "shell",
                json!({ "command": "basename second" }),
            )),
            ProviderDelta::Done(FinishReason::ToolUse),
        ],
        vec![
            ProviderDelta::TextDelta("done A".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ],
        vec![
            ProviderDelta::TextDelta("done B".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ],
    ]));

    let kernel: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: repo_dir.to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AskAllMutating,
            max_tokens: 1024,
        },
        store,
        cas,
        provider,
        ToolRegistry::with_builtins(),
        harness,
    ));

    let cancel = CancellationToken::new();
    let handle = spawn_web_server(
        Arc::clone(&kernel),
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            workspace_path: Some(repo_dir.to_path_buf()),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    let (_, sa) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/sessions",
        Some(json!({ "title": "Sess A" })),
    )
    .await;
    let sid_a = sa["id"].as_str().unwrap().to_owned();

    let (_, sb) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        "/api/sessions",
        Some(json!({ "title": "Sess B" })),
    )
    .await;
    let sid_b = sb["id"].as_str().unwrap().to_owned();

    // Start A first, wait briefly until its approval is queued, then start B.
    let (first_prompt_st, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        &format!("/api/sessions/{sid_a}/prompt"),
        Some(json!({ "prompt": "run basename" })),
    )
    .await;
    assert_eq!(first_prompt_st, 202);

    let mut first_call_id = None;
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let (_, aps) = api_json(
            handle.addr,
            &handle.auth_token,
            "GET",
            "/api/approvals",
            None,
        )
        .await;
        if let Some(arr) = aps.as_array()
            && !arr.is_empty()
        {
            first_call_id = arr[0]["call_id"].as_str().map(str::to_owned);
            assert_eq!(arr[0]["suggested_prefix"].as_str(), Some("basename"));
            assert!(arr[0]["requested_at_ms"].as_u64().is_some());
            break;
        }
    }
    let first_call_id = first_call_id.expect("first approval from session A");

    tokio::time::sleep(Duration::from_millis(10)).await;
    let (second_prompt_st, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        &format!("/api/sessions/{sid_b}/prompt"),
        Some(json!({ "prompt": "run printf" })),
    )
    .await;
    assert_eq!(second_prompt_st, 202);

    let mut second_call_id = None;
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let (_, aps) = api_json(
            handle.addr,
            &handle.auth_token,
            "GET",
            "/api/approvals",
            None,
        )
        .await;
        if let Some(arr) = aps.as_array()
            && arr.len() >= 2
        {
            // Strict FIFO: session A's older approval stays at index 0.
            assert_eq!(arr[0]["call_id"].as_str(), Some(first_call_id.as_str()));
            assert_eq!(arr[1]["suggested_prefix"].as_str(), Some("printf"));
            second_call_id = arr[1]["call_id"].as_str().map(str::to_owned);
            break;
        }
    }
    let second_call_id = second_call_id.expect("second approval from session B");

    // Resolve first approval with `allow_prefix`, wait for Session A to run `basename second` without prompting and finish,
    // while Session B remains parked on `second_call_id` (deterministic MockProvider ordering).
    let (r1_st, r1_body) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        &format!("/api/approvals/{first_call_id}/resolve"),
        Some(json!({ "decision": "allow_prefix" })),
    )
    .await;
    assert_eq!(r1_st, 200);
    assert_eq!(r1_body["decision"].as_str(), Some("allow_prefix"));

    let mut done_a = false;
    for _ in 0..80 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        let (_, evs) = api_json(
            handle.addr,
            &handle.auth_token,
            "GET",
            &format!("/api/sessions/{sid_a}/events"),
            None,
        )
        .await;
        if evs
            .as_array()
            .is_some_and(|a| a.iter().any(|e| e["kind"]["type"] == "turn_completed"))
        {
            done_a = true;
            break;
        }
    }
    assert!(
        done_a,
        "session A should finish after allow_prefix without a second prompt"
    );

    let (r2_st, _) = api_json(
        handle.addr,
        &handle.auth_token,
        "POST",
        &format!("/api/approvals/{second_call_id}/resolve"),
        Some(json!({ "decision": "allow_once" })),
    )
    .await;
    assert_eq!(r2_st, 200);

    let mut done_b = false;
    for _ in 0..80 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        let (_, evs) = api_json(
            handle.addr,
            &handle.auth_token,
            "GET",
            &format!("/api/sessions/{sid_b}/events"),
            None,
        )
        .await;
        if evs
            .as_array()
            .is_some_and(|a| a.iter().any(|e| e["kind"]["type"] == "turn_completed"))
        {
            done_b = true;
            break;
        }
    }
    assert!(done_b, "session B should finish after allow_once");

    let js_rep = send_raw_http(handle.addr, "GET", "/assets/app.js", &[], b"").await;
    let js_txt = String::from_utf8(js_rep.body).unwrap();
    for marker in [
        "allow_prefix",
        "focusedApprovalCallId",
        "epicradle_console_logs_v1",
        "scheduleStreamRender",
    ] {
        assert!(js_txt.contains(marker), "app.js missing `{marker}`");
    }

    cancel.cancel();
}

#[tokio::test]
async fn manual_swarm_is_explicit_and_graph_history_is_per_session() {
    let (_dir, kernel) = build_test_kernel();
    let cancel = CancellationToken::new();
    let handle = spawn_web_server(
        Arc::clone(&kernel),
        WebServerConfig {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();
    let sid = kernel.create_session("Graph".into()).await.unwrap().id;
    let other = kernel.create_session("Other".into()).await.unwrap().id;
    let path = format!("/api/sessions/{sid}/swarm");
    let (addr, token) = (handle.addr, &handle.auth_token);
    let (status, empty) = api_json(addr, token, "GET", &path, None).await;
    assert_eq!(status, 200);
    assert_eq!(empty["events"], json!([]));
    assert_eq!(
        api_json(addr, token, "POST", &path, Some(json!({"goal":"  "})))
            .await
            .0,
        400
    );
    let (status, graph) = api_json(
        addr,
        token,
        "POST",
        &path,
        Some(json!({"goal":"Review code"})),
    )
    .await;
    assert_eq!(status, 202, "{graph}");
    assert_eq!(graph["nodes"].as_array().unwrap().len(), 4);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let (_, result) = api_json(addr, token, "GET", &path, None).await;
            let events = result["events"].as_array().unwrap();
            if events
                .iter()
                .any(|ev| ev["kind"]["type"] == "swarm_node_updated")
            {
                assert_eq!(events[0]["kind"], graph);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    let (_, result) = api_json(
        addr,
        token,
        "GET",
        &format!("/api/sessions/{other}/swarm"),
        None,
    )
    .await;
    assert_eq!(result["events"], json!([]));
    cancel.cancel();
}
