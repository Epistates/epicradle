//! What `epicradle exec` sends to Anthropic when model settings are set, and what it tells the
//! person when the provider refuses, checked against a fake Messages endpoint.
#![allow(clippy::disallowed_methods)] // tests may spawn helper programs directly
use std::io::{Read, Write};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

/// Serves one fixed streamed reply to every `/v1/messages` request and keeps each request body.
/// `delta` is the JSON of the final `message_delta`'s `delta`.
fn serve(delta: &'static str) -> (String, Arc<Mutex<Vec<serde_json::Value>>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&bodies);
    std::thread::spawn(move || {
        for sock in listener.incoming() {
            let Ok(mut sock) = sock else { return };
            let mut raw = Vec::new();
            let mut buf = [0u8; 16 * 1024];
            let mut needed = usize::MAX;
            while raw.len() < needed {
                let n = sock.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&raw);
                if let Some(end) = text.find("\r\n\r\n") {
                    let length = text[..end]
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    needed = end + 4 + length;
                }
            }
            let text = String::from_utf8_lossy(&raw).into_owned();
            let (kind, body) = if text.contains("/v1/messages") {
                if let Some(start) = text.find("\r\n\r\n")
                    && let Ok(json) = serde_json::from_str(&text[start + 4..])
                {
                    seen.lock().unwrap().push(json);
                }
                let sse = format!(
                    "event: message_start\ndata: {{\"type\":\"message_start\",\"message\":{{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5-5\",\"content\":[],\"usage\":{{\"input_tokens\":10,\"output_tokens\":1}}}}}}\n\n\
                     event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"text\",\"text\":\"\"}}}}\n\n\
                     event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"ok\"}}}}\n\n\
                     event: content_block_stop\ndata: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
                     event: message_delta\ndata: {{\"type\":\"message_delta\",\"delta\":{delta},\"usage\":{{\"output_tokens\":5}}}}\n\n\
                     event: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n"
                );
                ("text/event-stream", sse)
            } else {
                ("application/json", r#"{"data":[]}"#.to_owned())
            };
            let _ = write!(
                sock,
                "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (base, bodies)
}

fn exec_against(base: &str, extra: &[&str]) -> Output {
    let ws = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_epicradle"))
        .env_remove("EPICRADLE_SOCKET")
        .env_remove("EPICRADLE_HOME")
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", base)
        .arg("--workspace")
        .arg(ws.path())
        .arg("--data-dir")
        .arg(data.path())
        .args(["--model", "anthropic/claude-sonnet-5-5"])
        .args(extra)
        .args(["exec", "Say it"])
        .output()
        .unwrap()
}

#[test]
fn effort_tools_and_cache_breakpoints_reach_the_wire() {
    let (base, bodies) = serve(r#"{"stop_reason":"end_turn"}"#);
    let out = exec_against(
        &base,
        &[
            "--effort",
            "high",
            "--setting",
            "web_search=on",
            "--setting",
            "verbosity=low",
        ],
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    let bodies = bodies.lock().unwrap();
    let body = bodies.first().expect("one request");

    assert_eq!(body["output_config"]["effort"], "high", "{body}");
    assert_eq!(body["thinking"]["type"], "adaptive", "{body}");
    assert!(
        body["tools"].as_array().unwrap().iter().any(|t| t["type"]
            .as_str()
            .is_some_and(|t| t.starts_with("web_search"))),
        "{body}"
    );
    // Anthropic refuses a request whose tool names repeat. epiCradle's own `web_search` must give
    // way to the provider's, and no other name may repeat.
    let mut names: Vec<&str> = body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    let total = names.len();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), total, "tool names repeat: {body}");
    assert!(
        body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["name"] == "web_search")
            .all(|t| t["type"]
                .as_str()
                .is_some_and(|t| t.starts_with("web_search"))),
        "a function tool named web_search is still sent: {body}"
    );
    // The system prompt and the tool list are kept an hour; the conversation, five minutes.
    let ttl = |v: &serde_json::Value| v["cache_control"]["ttl"].as_str().map(str::to_owned);
    let system_blocks = body["system"].as_array().expect("system blocks");
    assert_eq!(
        ttl(system_blocks.last().unwrap()).as_deref(),
        Some("1h"),
        "{body}"
    );
    let last_message = body["messages"].as_array().unwrap().last().unwrap();
    let last_block = last_message["content"].as_array().unwrap().last().unwrap();
    assert!(last_block["cache_control"].is_object(), "{body}");
    // A setting the provider does not take is said once, not hidden.
    assert!(
        stderr.contains("[note] ") && stderr.contains("verbosity"),
        "{stderr}"
    );
}

#[test]
fn a_refusal_is_explained_and_not_a_bare_failure() {
    let (base, _) = serve(
        r#"{"stop_reason":"refusal","stop_details":{"type":"refusal","category":"cyber","explanation":"This looked like it could cause harm."}}"#,
    );
    let out = exec_against(&base, &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("[note] ")
            && stderr.contains("declined to answer")
            && stderr.contains("could cause harm"),
        "{stderr}"
    );
}
