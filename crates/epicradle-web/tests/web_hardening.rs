//! Hardening tests for the web server: auth exchange, bind policy, signed webhooks, project
//! roots, event resync, error redaction and paging.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use epicradle_harness::load_workspace_harness;
use epicradle_runtime::{
    ApprovalMode, CrossProjectCoordinator, KernelConfig, KernelService, LocalKernel, MockProvider,
    ProviderDelta, ToolRegistry,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::{BudgetLimits, FinishReason};
use epicradle_web::webhook::sign_webhook;
use epicradle_web::{WebError, WebServerConfig, WebServerHandle, spawn_web_server};
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;

struct Reply {
    status: u16,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

async fn http(
    addr: SocketAddr,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Reply {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let mut req = format!("{method} {target} HTTP/1.1\r\nHost: {addr}\r\n");
    for &(k, v) in headers {
        let _ = write!(req, "{k}: {v}\r\n");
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
        .and_then(|s| s.parse().ok())
        .expect("status line");
    let mut hdrs = BTreeMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).await.unwrap() == 0 {
            break;
        }
        let t = line.trim_end_matches(['\r', '\n']);
        if t.is_empty() {
            break;
        }
        if let Some((k, v)) = t.split_once(':') {
            hdrs.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    let len = hdrs
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    let mut buf = vec![0u8; len];
    if len > 0 {
        reader.read_exact(&mut buf).await.unwrap();
    }
    Reply {
        status,
        headers: hdrs,
        body: buf,
    }
}

async fn api(h: &WebServerHandle, method: &str, target: &str, body: Option<Value>) -> (u16, Value) {
    let auth = format!("Bearer {}", h.auth_token);
    let bytes = body.map_or_default(|v| serde_json::to_vec(&v).unwrap());
    let mut hdrs = vec![("Authorization", auth.as_str())];
    if method != "GET" {
        hdrs.push(("X-epiCradle-CSRF", "1"));
        hdrs.push(("Content-Type", "application/json"));
    }
    let r = http(h.addr, method, target, &hdrs, &bytes).await;
    (r.status, r.json())
}

fn kernel_in(dir: &std::path::Path, scripts: Vec<Vec<ProviderDelta>>) -> Arc<dyn KernelService> {
    Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: dir.to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AutoApproveAll,
            max_tokens: 1024,
        },
        EventStore::open_in_memory().unwrap(),
        CasStore::open(dir.join(".cas")).unwrap(),
        Arc::new(MockProvider::scripted(scripts)),
        ToolRegistry::with_builtins().with_bot_tools(),
        load_workspace_harness(dir).unwrap(),
    ))
}

fn loopback() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)
}

fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

#[tokio::test]
async fn remote_bind_requires_a_strong_token_and_generated_tokens_are_256_bit() {
    let dir = tempdir().unwrap();
    let kernel = kernel_in(dir.path(), vec![]);
    let cancel = CancellationToken::new();
    let any = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);

    for weak in [
        "x",
        "short-token",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    ] {
        let err = spawn_web_server(
            Arc::clone(&kernel),
            WebServerConfig {
                bind: any,
                auth_token: Some(weak.to_owned()),
                ..WebServerConfig::default()
            },
            cancel.child_token(),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, WebError::WeakRemoteToken(_)), "{weak}");
    }

    let strong = "0123456789abcdef0123456789abcdef0123";
    let ok = spawn_web_server(
        Arc::clone(&kernel),
        WebServerConfig {
            bind: any,
            auth_token: Some(strong.to_owned()),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();
    assert_eq!(ok.auth_token, strong);

    let generated = spawn_web_server(
        kernel,
        WebServerConfig {
            bind: loopback(),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();
    assert_eq!(generated.auth_token.len(), 64);
    assert!(generated.auth_token.chars().all(|c| c.is_ascii_hexdigit()));
    cancel.cancel();
}

#[tokio::test]
async fn query_token_is_only_exchanged_on_page_load_for_an_httponly_cookie() {
    let dir = tempdir().unwrap();
    let cancel = CancellationToken::new();
    let h = spawn_web_server(
        kernel_in(dir.path(), vec![]),
        WebServerConfig {
            bind: loopback(),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    // `?token=` does not authenticate API routes any more.
    let r = http(
        h.addr,
        "GET",
        &format!("/api/snapshot?token={}", h.auth_token),
        &[],
        &[],
    )
    .await;
    assert_eq!(r.status, 401);

    // A wrong token on the page load serves the shell and sets no cookie.
    let r = http(h.addr, "GET", "/?token=wrong", &[], &[]).await;
    assert_eq!(r.status, 200);
    assert!(!r.headers.contains_key("set-cookie"));

    // The right token is exchanged for a cookie and redirected away from the URL.
    let r = http(
        h.addr,
        "GET",
        &format!("/?token={}", h.auth_token),
        &[],
        &[],
    )
    .await;
    assert_eq!(r.status, 303);
    assert_eq!(r.headers.get("location").map(String::as_str), Some("/"));
    let cookie = r.headers.get("set-cookie").expect("cookie").clone();
    assert!(cookie.contains("HttpOnly"), "{cookie}");
    assert!(cookie.contains("SameSite=Strict"), "{cookie}");
    assert!(!cookie.to_ascii_lowercase().contains("max-age=0"));

    let pair = cookie.split(';').next().unwrap().to_owned();
    let r = http(h.addr, "GET", "/api/snapshot", &[("Cookie", &pair)], &[]).await;
    assert_eq!(r.status, 200);

    // The cookie alone never authorizes a state-changing call without the CSRF header.
    let r = http(
        h.addr,
        "POST",
        "/api/projects/browse",
        &[("Cookie", &pair), ("Content-Type", "application/json")],
        b"{}",
    )
    .await;
    assert_eq!(r.status, 403);
    cancel.cancel();
}

#[tokio::test]
async fn health_is_liveness_only_and_the_sse_endpoint_is_gone() {
    let dir = tempdir().unwrap();
    let cancel = CancellationToken::new();
    let h = spawn_web_server(
        kernel_in(dir.path(), vec![]),
        WebServerConfig {
            bind: loopback(),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();
    let r = http(h.addr, "GET", "/api/health", &[], &[]).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.json(), json!({ "ok": true }));

    let (status, _) = api(&h, "GET", "/api/events/stream", None).await;
    assert_eq!(status, 404);
    cancel.cancel();
}

async fn webhook_server(scripts: usize) -> (tempfile::TempDir, WebServerHandle, CancellationToken) {
    let dir = tempdir().unwrap();
    let ws = dir.path().join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    let bot_dir = dir.path().join("bots");
    std::fs::create_dir_all(&bot_dir).unwrap();
    let proj = kernel_in(&ws, vec![]);
    let bot_factory: epicradle_web::BotKernelFactory =
        Arc::new(move |coord: Arc<dyn CrossProjectCoordinator>| {
            let scripts = (0..scripts)
                .map(|_| {
                    vec![
                        ProviderDelta::TextDelta("handled".into()),
                        ProviderDelta::Done(FinishReason::Stop),
                    ]
                })
                .collect();
            let k = LocalKernel::new(
                KernelConfig {
                    workspace: bot_dir.clone(),
                    budget_limits: BudgetLimits::default(),
                    approval_mode: ApprovalMode::AutoApproveAll,
                    max_tokens: 1024,
                },
                EventStore::open_in_memory().unwrap(),
                CasStore::open(bot_dir.join(".bot_cas")).unwrap(),
                Arc::new(MockProvider::scripted(scripts)),
                ToolRegistry::with_builtins().with_bot_tools(),
                load_workspace_harness(&bot_dir).unwrap(),
            )
            .with_cross_project_coordinator(coord);
            Ok(Arc::new(k) as Arc<dyn KernelService>)
        });
    let cancel = CancellationToken::new();
    let h = spawn_web_server(
        proj,
        WebServerConfig {
            bind: loopback(),
            data_dir: Some(dir.path().join("home")),
            bot_kernel_factory: Some(bot_factory),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();
    (dir, h, cancel)
}

#[tokio::test]
async fn signed_webhooks_need_no_bearer_but_reject_stale_replayed_and_forged_requests() {
    let (_dir, h, cancel) = webhook_server(4).await;
    let (st, _) = api(
        &h,
        "POST",
        "/api/bot-schedules",
        Some(json!({
            "bot_slug": "lead", "slug": "signed", "title": "Signed",
            "trigger_type": "webhook", "webhook_secret": "s3cret-value",
            "prompt_template": "Payload: {{payload}}"
        })),
    )
    .await;
    assert_eq!(st, 200);

    let body = br#"{"a":1}"#;
    let ts = now();
    let ts_s = ts.to_string();
    let sig = sign_webhook(b"s3cret-value", ts, body);
    let signed = [
        ("X-epiCradle-Signature-256", sig.as_str()),
        ("X-epiCradle-Timestamp", ts_s.as_str()),
        ("Content-Type", "application/json"),
    ];
    // No Authorization header at all.
    let ok = http(
        h.addr,
        "POST",
        "/api/bots/lead/webhooks/signed",
        &signed,
        body,
    )
    .await;
    assert_eq!(ok.status, 200, "{}", String::from_utf8_lossy(&ok.body));
    // The exact same request again is a replay.
    let replay = http(
        h.addr,
        "POST",
        "/api/bots/lead/webhooks/signed",
        &signed,
        body,
    )
    .await;
    assert_eq!(replay.status, 409);

    // Stale timestamp (validly signed).
    let old = ts - 3600;
    let old_s = old.to_string();
    let old_sig = sign_webhook(b"s3cret-value", old, body);
    let stale = http(
        h.addr,
        "POST",
        "/api/bots/lead/webhooks/signed",
        &[
            ("X-epiCradle-Signature-256", old_sig.as_str()),
            ("X-epiCradle-Timestamp", old_s.as_str()),
        ],
        body,
    )
    .await;
    assert_eq!(stale.status, 401);

    // Forged signature, and a missing timestamp.
    let ts2 = (ts + 1).to_string();
    let forged = http(
        h.addr,
        "POST",
        "/api/bots/lead/webhooks/signed",
        &[
            ("X-epiCradle-Signature-256", "sha256=00"),
            ("X-epiCradle-Timestamp", ts2.as_str()),
        ],
        body,
    )
    .await;
    assert_eq!(forged.status, 401);
    let no_ts = http(
        h.addr,
        "POST",
        "/api/bots/lead/webhooks/signed",
        &[("X-epiCradle-Signature-256", sig.as_str())],
        body,
    )
    .await;
    assert_eq!(no_ts.status, 401);

    // An Origin header (a browser) never takes the no-bearer path.
    let origin = format!("http://{}", h.addr);
    let browser = http(
        h.addr,
        "POST",
        "/api/bots/lead/webhooks/signed",
        &[
            ("Origin", origin.as_str()),
            ("X-epiCradle-Signature-256", sig.as_str()),
            ("X-epiCradle-Timestamp", ts_s.as_str()),
        ],
        body,
    )
    .await;
    assert_eq!(browser.status, 401);
    cancel.cancel();
}

#[tokio::test]
async fn unsigned_schedule_webhooks_are_rejected_unless_explicitly_allowed() {
    let (_dir, h, cancel) = webhook_server(4).await;
    for (slug, allow) in [("closed", false), ("open", true)] {
        let mut args = json!({
            "bot_slug": "lead", "slug": slug, "title": slug,
            "trigger_type": "webhook", "prompt_template": "P: {{payload}}"
        });
        if allow {
            args["webhook_allow_unsigned"] = json!(true);
        }
        let (st, _) = api(&h, "POST", "/api/bot-schedules", Some(args)).await;
        assert_eq!(st, 200);
    }

    // Bearer holder, no secret, not allowed: rejected.
    let (st, _) = api(
        &h,
        "POST",
        "/api/bots/lead/webhooks/closed",
        Some(json!({})),
    )
    .await;
    assert_eq!(st, 401);
    // A bogus signature header must not open the no-bearer path on an unsigned schedule.
    for slug in ["closed", "open"] {
        let ts = now().to_string();
        let r = http(
            h.addr,
            "POST",
            &format!("/api/bots/lead/webhooks/{slug}"),
            &[
                ("X-epiCradle-Signature-256", "sha256=deadbeef"),
                ("X-epiCradle-Timestamp", ts.as_str()),
            ],
            b"{}",
        )
        .await;
        assert_eq!(r.status, 401, "{slug}");
    }
    // Explicitly unauthenticated schedule still needs the bearer token but accepts no signature.
    let (st, _) = api(&h, "POST", "/api/bots/lead/webhooks/open", Some(json!({}))).await;
    assert_eq!(st, 200);
    cancel.cancel();
}

fn project_factory() -> epicradle_web::KernelFactory {
    Arc::new(|ws: &std::path::Path| Ok(kernel_in(ws, vec![])))
}

async fn project_server(
    root: &std::path::Path,
    ws: &std::path::Path,
) -> (WebServerHandle, CancellationToken) {
    let cancel = CancellationToken::new();
    let h = spawn_web_server(
        kernel_in(ws, vec![]),
        WebServerConfig {
            bind: loopback(),
            workspace_path: Some(ws.to_path_buf()),
            kernel_factory: Some(project_factory()),
            project_roots: vec![root.to_path_buf()],
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();
    (h, cancel)
}

#[tokio::test]
async fn projects_open_only_inside_allowed_roots_and_new_projects_start_untrusted() {
    let base = tempdir().unwrap();
    let root = base.path().join("allowed");
    let outside = base.path().join("outside");
    std::fs::create_dir_all(root.join("existing")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::create_dir_all(root.join("ws")).unwrap();
    let (h, cancel) = project_server(&root, &root.join("ws")).await;

    // Outside the roots: refused, and nothing is created.
    let target = outside.join("fresh");
    let (st, body) = api(
        &h,
        "POST",
        "/api/projects/open",
        Some(json!({ "path": target, "create_if_missing": true })),
    )
    .await;
    assert_eq!(st, 403, "{body}");
    assert!(!target.exists());
    let (st, _) = api(
        &h,
        "POST",
        "/api/projects/open",
        Some(json!({ "path": outside })),
    )
    .await;
    assert_eq!(st, 403);

    // `..` cannot walk out of a root.
    let sneaky = root.join("existing").join("..").join("..").join("outside");
    let (st, _) = api(
        &h,
        "POST",
        "/api/projects/open",
        Some(json!({ "path": sneaky })),
    )
    .await;
    assert_eq!(st, 403);

    // A symlink inside the root pointing outside does not escape either.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        let (st, _) = api(
            &h,
            "POST",
            "/api/projects/open",
            Some(json!({ "path": root.join("link").join("new-dir"), "create_if_missing": true })),
        )
        .await;
        assert_eq!(st, 403);
        assert!(!outside.join("new-dir").exists());
    }

    // Inside the roots: allowed. A created project is not trusted, even with the old default.
    let (st, created) = api(
        &h,
        "POST",
        "/api/projects/open",
        Some(json!({ "path": root.join("brand-new"), "create_if_missing": true })),
    )
    .await;
    assert_eq!(st, 200, "{created}");
    assert_eq!(created["repo_trusted"], false);
    assert!(root.join("brand-new").is_dir());

    // Trusting stays possible, but only when asked for explicitly.
    let (st, trusted) = api(
        &h,
        "POST",
        "/api/projects/open",
        Some(json!({ "path": root.join("existing"), "trust_workspace": true })),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(trusted["repo_trusted"], true);

    // Error text never carries the absolute path.
    let (st, body) = api(
        &h,
        "POST",
        "/api/projects/open",
        Some(json!({ "path": root.join("missing-dir") })),
    )
    .await;
    assert_eq!(st, 404);
    assert!(
        !body["error"]
            .as_str()
            .unwrap()
            .contains(base.path().to_str().unwrap()),
        "{body}"
    );
    cancel.cancel();
}

#[tokio::test]
async fn browse_is_limited_to_allowed_roots() {
    let base = tempdir().unwrap();
    let root = base.path().join("allowed");
    std::fs::create_dir_all(root.join("a/b")).unwrap();
    std::fs::create_dir_all(base.path().join("secret-sibling")).unwrap();
    let (h, cancel) = project_server(&root, &root.join("a")).await;

    let (st, listing) = api(
        &h,
        "POST",
        "/api/projects/browse",
        Some(json!({ "path": root })),
    )
    .await;
    assert_eq!(st, 200, "{listing}");
    assert_eq!(listing["entries"][0]["name"], "a");
    // The root's parent is not navigable.
    assert!(listing["parent_path"].is_null(), "{listing}");

    for path in [
        base.path().to_path_buf(),
        PathBuf::from("/"),
        PathBuf::from("/etc"),
    ] {
        let (st, _) = api(
            &h,
            "POST",
            "/api/projects/browse",
            Some(json!({ "path": path })),
        )
        .await;
        assert_eq!(st, 403, "{path:?}");
    }

    // No path: starts inside a root even if the process cwd is elsewhere.
    let (st, start) = api(&h, "POST", "/api/projects/browse", Some(json!({}))).await;
    assert_eq!(st, 200);
    assert!(
        start["current_path"]
            .as_str()
            .unwrap()
            .starts_with(root.canonicalize().unwrap().to_str().unwrap())
    );
    cancel.cancel();
}

#[tokio::test]
async fn session_events_are_paged_by_after_sequence_limit_and_offset() {
    let dir = tempdir().unwrap();
    let kernel = kernel_in(dir.path(), vec![]);
    let cancel = CancellationToken::new();
    let h = spawn_web_server(
        Arc::clone(&kernel),
        WebServerConfig {
            bind: loopback(),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();
    let session = kernel.create_session("paged".into()).await.unwrap();
    for i in 0..6 {
        kernel
            .create_action_card(
                session.id,
                None,
                epicradle_types::ActionCardKind::Briefing,
                epicradle_types::AttentionLevel::Digest,
                format!("card {i}"),
                "summary".into(),
                json!({}),
                vec![],
            )
            .await
            .unwrap();
    }
    let base = format!("/api/sessions/{}/events", session.id);
    let (st, all) = api(&h, "GET", &base, None).await;
    assert_eq!(st, 200);
    let all = all.as_array().unwrap().clone();
    assert!(all.len() >= 6);

    // Walk the list two events at a time by sequence cursor.
    let mut walked = Vec::new();
    let mut after: Option<u64> = None;
    loop {
        let q = after.map_or_else(String::new, |a| format!("&after={a}"));
        let (st, page) = api(
            &h,
            "GET",
            &format!("{base}?include_meter=1&limit=2{q}"),
            None,
        )
        .await;
        assert_eq!(st, 200);
        let events = page["events"].as_array().unwrap();
        assert!(events.len() <= 2);
        walked.extend(events.iter().cloned());
        if page["has_more"] != true {
            break;
        }
        after = page["next_after"].as_u64();
        assert!(after.is_some());
    }
    assert_eq!(walked, all);

    // `offset` skips from the start of the (filtered) list, and a plain array reports paging
    // state in headers.
    let auth = format!("Bearer {}", h.auth_token);
    let r = http(
        h.addr,
        "GET",
        &format!("{base}?limit=1&offset=2"),
        &[("Authorization", &auth)],
        &[],
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.json(), json!([all[2].clone()]));
    assert_eq!(r.headers["x-epicradle-has-more"], "true");
    assert_eq!(
        r.headers["x-epicradle-next-after"],
        all[2]["seq"].as_u64().unwrap().to_string()
    );

    // An oversized limit is clamped, not honored.
    let (st, big) = api(&h, "GET", &format!("{base}?limit=99999999"), None).await;
    assert_eq!(st, 200);
    assert_eq!(big.as_array().unwrap().len(), all.len());
    cancel.cancel();
}

#[tokio::test]
async fn server_errors_return_a_short_message_with_an_id_and_no_paths() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("epicradle-home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.json"), "{ not json").unwrap();
    let cancel = CancellationToken::new();
    let h = spawn_web_server(
        kernel_in(dir.path(), vec![]),
        WebServerConfig {
            bind: loopback(),
            data_dir: Some(home.clone()),
            ..WebServerConfig::default()
        },
        cancel.child_token(),
    )
    .await
    .unwrap();

    let (st, body) = api(
        &h,
        "POST",
        "/api/settings",
        Some(json!({ "theme": "dark" })),
    )
    .await;
    assert_eq!(st, 500);
    let msg = body["error"].as_str().unwrap();
    assert!(msg.starts_with("internal error (id "), "{msg}");
    assert!(!msg.contains(home.to_str().unwrap()), "{msg}");
    assert!(!msg.contains("config.json"), "{msg}");
    // The broken file was not overwritten with defaults.
    assert_eq!(
        std::fs::read_to_string(home.join("config.json")).unwrap(),
        "{ not json"
    );

    // Client errors keep their message but lose absolute paths.
    let (st, body) = api(
        &h,
        "GET",
        &format!(
            "/api/files/read?path={}",
            dir.path().join("nope").to_str().unwrap()
        ),
        None,
    )
    .await;
    assert!((400..500).contains(&st), "{st} {body}");
    assert!(
        !body["error"]
            .as_str()
            .unwrap()
            .contains(dir.path().to_str().unwrap()),
        "{body}"
    );
    cancel.cancel();
}
