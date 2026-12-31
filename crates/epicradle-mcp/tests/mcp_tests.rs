use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use epicradle_mcp::{
    McpConnection, McpError, McpPackRouter, McpServerConfig, load_workspace_mcp_config,
    parse_mcp_http_response_body,
};
use epicradle_types::TrustLevel;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

fn spawn_mock_mcp_server_with_counts(init_count: Arc<AtomicUsize>) -> Arc<McpConnection> {
    let (client_stream, server_stream) = tokio::io::duplex(4096);
    let (c_read, c_write) = tokio::io::split(client_stream);
    let (s_read, mut s_write) = tokio::io::split(server_stream);

    tokio::spawn(async move {
        let mut reader = BufReader::new(s_read);
        let mut line = String::new();
        while let Ok(n) = reader.read_line(&mut line).await {
            if n == 0 {
                break;
            }
            let Ok(req) = serde_json::from_str::<Value>(line.trim()) else {
                line.clear();
                continue;
            };
            line.clear();
            let Some(id) = req.get("id").and_then(Value::as_u64) else {
                // Notification (no response expected).
                continue;
            };
            let method = req.get("method").and_then(Value::as_str).unwrap_or("");
            let result = match method {
                "initialize" => {
                    init_count.fetch_add(1, Ordering::Relaxed);
                    json!({
                        "protocolVersion": "2025-06-18",
                        "serverInfo": { "name": "mock-docs", "version": "1.0" }
                    })
                }
                "tools/list" => json!({
                    "tools": [
                        {
                            "name": "search_docs",
                            "description": "Query project API docs",
                            "inputSchema": { "type": "object" }
                        },
                        {
                            "name": "ping",
                            "description": "Health check",
                            "inputSchema": { "type": "object" }
                        }
                    ]
                }),
                "tools/call" => {
                    let query = req["params"]["arguments"]["q"].as_str().unwrap_or("");
                    json!({
                        "content": [{ "type": "text", "text": format!("docs-hit:{query}") }],
                        "isError": false
                    })
                }
                _ => Value::Null,
            };
            let resp = json!({ "jsonrpc": "2.0", "id": id, "result": result });
            let mut out = serde_json::to_string(&resp).unwrap();
            out.push('\n');
            if s_write.write_all(out.as_bytes()).await.is_err() {
                break;
            }
            let _ = s_write.flush().await;
        }
    });

    Arc::new(McpConnection::from_streams(
        "mock-docs",
        BufReader::new(c_read),
        c_write,
    ))
}

#[test]
fn loads_workspace_mcp_config_from_dot_mcp_json() {
    let dir = tempdir().unwrap();
    fs::write(
        dir.path().join(".mcp.json"),
        r#"{
            "mcpServers": {
                "sqlite": { "command": "npx", "args": ["-y", "mcp-sqlite"], "enabled": true }
            }
        }"#,
    )
    .unwrap();

    let loaded = load_workspace_mcp_config(dir.path()).unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].name, "sqlite");
    assert_eq!(loaded[0].command, "npx");
    assert_eq!(loaded[0].args, vec!["-y", "mcp-sqlite"]);
}

#[tokio::test]
async fn router_gates_untrusted_workspace_and_tags_external_untrusted() {
    let cfg = McpServerConfig {
        name: "mock-docs".into(),
        command: "mock".into(),
        args: Vec::new(),
        env: BTreeMap::new(),
        url: None,
        headers: BTreeMap::new(),
        enabled: true,
        sandbox: true,
        call_timeout_secs: None,
    };
    let init_count = Arc::new(AtomicUsize::new(0));
    let router = McpPackRouter::new(vec![cfg], false);
    router.attach_connection(
        "mock-docs",
        spawn_mock_mcp_server_with_counts(init_count.clone()),
    );

    let err = router
        .call_tool("mock-docs", "search_docs", json!({"q": "cedar"}))
        .await
        .unwrap_err();
    assert!(matches!(err, McpError::UntrustedWorkspace(_)));

    router.set_repo_trusted(true);
    router.attach_connection(
        "mock-docs",
        spawn_mock_mcp_server_with_counts(init_count.clone()),
    );

    let (first, second) =
        tokio::join!(router.search_tools("api docs"), router.search_tools("ping"));
    assert_eq!(second.unwrap().len(), 1);
    let found = first.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].name, "search_docs");

    let out = router
        .call_tool("mock-docs", "search_docs", json!({"q": "cedar"}))
        .await
        .unwrap();
    assert_eq!(out.content, "docs-hit:cedar");
    assert_eq!(out.trust, TrustLevel::UntrustedExternal);
    assert!(!out.is_error);

    let out2 = router
        .call_tool("mock-docs", "search_docs", json!({"q": "policy"}))
        .await
        .unwrap();
    assert_eq!(out2.content, "docs-hit:policy");
    assert_eq!(init_count.load(Ordering::Relaxed), 1);

    let snap = router.snapshot();
    assert_eq!(snap.connected_count, 1);
    assert_eq!(snap.total_tools, 2);
    router.set_repo_trusted(false);
    assert_eq!(router.snapshot().total_tools, 0);
    assert_eq!(
        router.search_catalog("", None, true).await.unwrap().len(),
        0
    );
}

#[tokio::test]
async fn streamable_http_mcp_config_sse_parsing_and_trust_gate_work() {
    let dir = tempdir().unwrap();
    fs::write(
        dir.path().join(".mcp.json"),
        r#"{
            "mcpServers": {
                "remote-docs": {
                    "url": "https://mcp.example.com/sse",
                    "headers": { "Authorization": "Bearer red-token" },
                    "enabled": true
                }
            }
        }"#,
    )
    .unwrap();

    let loaded = load_workspace_mcp_config(dir.path()).unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(
        loaded[0].url.as_deref(),
        Some("https://mcp.example.com/sse")
    );
    assert_eq!(
        loaded[0].headers.get("Authorization").map(String::as_str),
        Some("Bearer red-token")
    );

    // Untrusted workspace blocks HTTP MCP servers identically to stdio servers.
    let router = McpPackRouter::new(loaded, false);
    let err = router
        .call_tool("remote-docs", "query", json!({}))
        .await
        .unwrap_err();
    assert!(matches!(err, McpError::UntrustedWorkspace(_)));
    assert_eq!(
        router.snapshot().servers[0].command,
        "https://mcp.example.com/sse"
    );

    // Both plain application/json and SSE text/event-stream responses parse cleanly.
    let json_val = parse_mcp_http_response_body(
        "application/json",
        r#"{"jsonrpc":"2.0","id":7,"result":{"ok":true}}"#,
        7,
    )
    .unwrap();
    assert_eq!(json_val["ok"], true);

    let sse_val = parse_mcp_http_response_body(
        "text/event-stream",
        "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":9,\"result\":{\"tools\":[]}}\n\n",
        9,
    )
    .unwrap();
    assert!(sse_val["tools"].is_array());
}

#[test]
fn mcp_http_accepts_a_leading_bom_on_the_first_sse_data_field() {
    let body = "\u{feff}data: {\"jsonrpc\":\"2.0\",\"id\":9,\"result\":{\"ok\":true}}\n\n";
    for content_type in ["text/event-stream", ""] {
        let result = parse_mcp_http_response_body(content_type, body, 9).unwrap();
        assert_eq!(result["ok"], true);
    }
}

#[tokio::test]
async fn mcp_http_skips_notifications_rejects_mismatches_ssrf_and_caches_zero_tool_init() {
    // 1. SSE notifications (id omitted / null) must NOT be treated as the RPC response.
    let sse_with_notif = concat!(
        "event: message\n",
        "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{\"progress\":1}}\n\n",
        "event: message\n",
        "data: {\"jsonrpc\":\"2.0\",\"id\":42,\"result\":{\"tools\":[{\"name\":\"ok\"}]}}\n\n",
    );
    let parsed = parse_mcp_http_response_body("text/event-stream", sse_with_notif, 42).unwrap();
    assert_eq!(parsed["tools"][0]["name"], "ok");

    // 2. JSON id mismatch must error.
    let mismatch = parse_mcp_http_response_body(
        "application/json",
        r#"{"jsonrpc":"2.0","id":99,"result":{"ok":true}}"#,
        42,
    );
    assert!(mismatch.is_err());

    // 3. Disallowed schemes and metadata SSRF hosts must be rejected at connect_http.
    for bad_url in [
        "file:///etc/passwd",
        "http://169.254.169.254/latest/meta-data/",
        "https://metadata.google.internal/computeMetadata/v1/",
        "http://169.254.169.254\\@good.example/",
        "http://metadata.google.internal./",
        "http://2852039166/latest/meta-data/",
        "http://0xA9FEA9FE/",
        "http://[::ffff:169.254.169.254]/",
        "http://[fd00:ec2::254]/",
        "http://169.254.170.2/v2/credentials",
    ] {
        let cfg = McpServerConfig {
            name: "bad".into(),
            command: String::new(),
            args: Vec::new(),
            env: BTreeMap::new(),
            url: Some(bad_url.into()),
            headers: BTreeMap::new(),
            enabled: true,
            sandbox: true,
            call_timeout_secs: None,
        };
        assert!(
            McpConnection::connect_http(&cfg).is_err(),
            "expected {bad_url} rejection"
        );
    }

    // 4. Server advertising zero tools only receives `initialize` once.
    let (client_stream, server_stream) = tokio::io::duplex(4096);
    let (c_read, c_write) = tokio::io::split(client_stream);
    let (s_read, mut s_write) = tokio::io::split(server_stream);
    let init_count = Arc::new(AtomicUsize::new(0));
    let ic = init_count.clone();
    tokio::spawn(async move {
        let mut reader = BufReader::new(s_read);
        let mut line = String::new();
        while let Ok(n) = reader.read_line(&mut line).await {
            if n == 0 {
                break;
            }
            let Ok(req) = serde_json::from_str::<Value>(line.trim()) else {
                line.clear();
                continue;
            };
            line.clear();
            let Some(id) = req.get("id").and_then(Value::as_u64) else {
                continue;
            };
            let result = match req.get("method").and_then(Value::as_str).unwrap_or("") {
                "initialize" => {
                    ic.fetch_add(1, Ordering::Relaxed);
                    json!({ "protocolVersion": "2025-06-18" })
                }
                "tools/list" => json!({ "tools": [] }),
                _ => Value::Null,
            };
            let mut out =
                serde_json::to_string(&json!({ "jsonrpc": "2.0", "id": id, "result": result }))
                    .unwrap();
            out.push('\n');
            if s_write.write_all(out.as_bytes()).await.is_err() {
                break;
            }
            let _ = s_write.flush().await;
        }
    });

    let cfg = McpServerConfig {
        name: "empty".into(),
        command: "empty".into(),
        args: Vec::new(),
        env: BTreeMap::new(),
        url: None,
        headers: BTreeMap::new(),
        enabled: true,
        sandbox: true,
        call_timeout_secs: None,
    };
    let router = McpPackRouter::new(vec![cfg], true);
    router.attach_connection(
        "empty",
        Arc::new(McpConnection::from_streams(
            "empty",
            BufReader::new(c_read),
            c_write,
        )),
    );
    assert_eq!(router.search_tools("").await.unwrap().len(), 0);
    assert_eq!(router.search_tools("").await.unwrap().len(), 0);
    assert_eq!(init_count.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn negotiated_http_session_recovers_and_pages_typed_results() {
    use std::sync::atomic::AtomicBool;
    use tokio::io::AsyncReadExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let initializes = Arc::new(AtomicUsize::new(0));
    let expired_once = Arc::new(AtomicBool::new(false));
    let auth_seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let (inits, expired, auth) = (initializes.clone(), expired_once.clone(), auth_seen.clone());
    let server = tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let (inits, expired, auth) = (inits.clone(), expired.clone(), auth.clone());
            tokio::spawn(async move {
                let mut stream = BufReader::new(socket);
                loop {
                    let mut head = String::new();
                    loop {
                        let mut line = String::new();
                        if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
                            return;
                        }
                        head.push_str(&line);
                        if line == "\r\n" {
                            break;
                        }
                    }
                    let lower = head.to_lowercase();
                    let size = lower
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length: "))
                        .map_or(0, |v| v.trim().parse::<usize>().unwrap());
                    let mut body = vec![0; size];
                    stream.read_exact(&mut body).await.unwrap();
                    let method_line = head.lines().next().unwrap_or("");
                    if let Some(value) = head.lines().find_map(|l| {
                        l.split_once(':')
                            .filter(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                            .map(|(_, v)| v.trim().to_owned())
                    }) {
                        auth.lock().unwrap().push(value);
                    }
                    let mut status = "200 OK";
                    let mut extra = String::new();
                    let mut payload = String::new();
                    if method_line.starts_with("POST") {
                        let msg: Value = serde_json::from_slice(&body).unwrap();
                        let method = msg["method"].as_str().unwrap_or("");
                        let result = match method {
                            "initialize" => {
                                inits.fetch_add(1, Ordering::Relaxed);
                                extra = "Mcp-Session-Id: session-1\r\n".into();
                                json!({"protocolVersion":"2025-11-25","capabilities":{"tools":{},"resources":{}}})
                            }
                            "notifications/initialized" => {
                                status = "202 Accepted";
                                Value::Null
                            }
                            "tools/list" if msg["params"]["cursor"] == "next" => {
                                json!({"tools":[{"name":"two","inputSchema":{"type":"object"}}]})
                            }
                            "tools/list" => {
                                if expired.swap(true, Ordering::Relaxed) {
                                    json!({"tools":[{"name":"one","inputSchema":{"type":"object"}}],"nextCursor":"next"})
                                } else {
                                    status = "404 Not Found";
                                    Value::Null
                                }
                            }
                            "tools/call" => {
                                json!({"isError":true,"content":[{"type":"text","text":"failed"}],"structuredContent":{"ok":false}})
                            }
                            _ => json!({"resources":[], "nextCursor":"repeated"}),
                        };
                        if status == "200 OK" {
                            payload =
                                json!({"jsonrpc":"2.0","id":msg["id"],"result":result}).to_string();
                        }
                    } else {
                        // No server-initiated stream; session teardown is accepted.
                        status = if method_line.starts_with("DELETE") {
                            "200 OK"
                        } else {
                            "405 Method Not Allowed"
                        };
                    }
                    let ctype = if payload.is_empty() {
                        String::new()
                    } else {
                        "Content-Type: application/json\r\n".into()
                    };
                    let reply = format!(
                        "HTTP/1.1 {status}\r\n{extra}{ctype}Content-Length: {}\r\n\r\n{payload}",
                        payload.len()
                    );
                    if stream.write_all(reply.as_bytes()).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    let config = McpServerConfig {
        name: "test".into(),
        command: String::new(),
        args: vec![],
        env: BTreeMap::new(),
        url: Some(format!("http://{addr}/mcp")),
        // A non-bearer scheme reaches the server as written.
        headers: BTreeMap::from([("Authorization".into(), "Basic dXNlcjpwYXNz".into())]),
        enabled: true,
        sandbox: true,
        call_timeout_secs: None,
    };
    let conn = McpConnection::connect_http(&config).unwrap();
    conn.initialize().await.unwrap();
    {
        let seen = auth_seen.lock().unwrap();
        assert!(!seen.is_empty(), "the Authorization header must be sent");
        assert!(seen.iter().all(|v| v == "Basic dXNlcjpwYXNz"), "{seen:?}");
    }
    let tools = conn.list_tools().await.unwrap();
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[1].name, "two");
    assert_eq!(
        initializes.load(Ordering::Relaxed),
        2,
        "an expired session must be re-initialized once"
    );
    let result = conn.call_tool("two", json!({})).await.unwrap();
    assert!(result.is_error);
    assert_eq!(result.content, "failed\n{\"ok\":false}");
    assert!(
        conn.list_resources()
            .await
            .unwrap_err()
            .to_string()
            .contains("repeated")
    );
    conn.shutdown().await;
    server.abort();
}

#[test]
fn turbomcp_distinguishes_requests_from_replies_and_rejects_bad_envelopes() {
    for frame in [
        json!({"jsonrpc":"1.0","id":1,"result":true}),
        json!({"jsonrpc":"2.0","id":1,"method":"ping"}),
        json!({"jsonrpc":"2.0","id":1,"result":true,"error":{"code":-1,"message":"bad"}}),
    ] {
        assert!(parse_mcp_http_response_body("application/json", &frame.to_string(), 1).is_err());
    }
}

#[tokio::test]
async fn stdio_servers_that_log_to_stdout_still_answer() {
    let (client_stream, server_stream) = tokio::io::duplex(4096);
    let (c_read, c_write) = tokio::io::split(client_stream);
    let (s_read, mut s_write) = tokio::io::split(server_stream);
    tokio::spawn(async move {
        let mut reader = BufReader::new(s_read);
        let mut line = String::new();
        while let Ok(n) = reader.read_line(&mut line).await {
            if n == 0 {
                break;
            }
            let Ok(req) = serde_json::from_str::<Value>(line.trim()) else {
                line.clear();
                continue;
            };
            line.clear();
            let Some(id) = req.get("id").and_then(Value::as_u64) else {
                continue;
            };
            let result = match req.get("method").and_then(Value::as_str).unwrap_or("") {
                "initialize" => json!({ "protocolVersion": "2025-06-18" }),
                "tools/list" => json!({ "tools": [] }),
                _ => Value::Null,
            };
            // A log line on stdout before every reply, as many npx servers print.
            let mut out = String::from("Server ready on stdio (v1.2.3)\n");
            out.push_str(
                &serde_json::to_string(&json!({ "jsonrpc": "2.0", "id": id, "result": result }))
                    .unwrap(),
            );
            out.push('\n');
            if s_write.write_all(out.as_bytes()).await.is_err() {
                break;
            }
            let _ = s_write.flush().await;
        }
    });

    let cfg = McpServerConfig {
        name: "chatty".into(),
        command: "chatty".into(),
        args: Vec::new(),
        env: BTreeMap::new(),
        url: None,
        headers: BTreeMap::new(),
        enabled: true,
        sandbox: true,
        call_timeout_secs: None,
    };
    let router = McpPackRouter::new(vec![cfg], true);
    router.attach_connection(
        "chatty",
        Arc::new(McpConnection::from_streams(
            "chatty",
            BufReader::new(c_read),
            c_write,
        )),
    );
    assert_eq!(router.search_tools("").await.unwrap().len(), 0);
}
