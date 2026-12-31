//! Assistant turns go back to the provider exactly as it sent them, and the text other people
//! can edit never reaches `system` or a user message in an untrusted workspace.
#![cfg(unix)]

use std::sync::{Arc, Mutex};

use epicradle_harness::load_workspace_harness;
use epicradle_runtime::{
    ApprovalMode, ConnectLlmProvider, KernelConfig, KernelService, LocalKernel, ToolRegistry,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::{BudgetLimits, ContentBlock, EventKind, Message};
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

/// Serves the SSE `bodies` in order, one per `/v1/messages` request, and records each request
/// body. Any other request (model discovery) gets an empty model list.
async fn serve_anthropic(bodies: Vec<String>) -> (std::net::SocketAddr, Arc<Mutex<Vec<Value>>>) {
    serve("/v1/messages", bodies).await
}

/// Serves the SSE `bodies` in order, one per request to `route`, and records each request
/// body. Any other request (model discovery) gets an empty model list.
async fn serve(
    route: &'static str,
    bodies: Vec<String>,
) -> (std::net::SocketAddr, Arc<Mutex<Vec<Value>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    tokio::spawn(async move {
        let mut bodies = bodies.into_iter();
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let mut raw = Vec::new();
            let mut buf = vec![0u8; 64 * 1024];
            let (head_end, length) = loop {
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    break (0, 0);
                }
                raw.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&raw).into_owned();
                if let Some(end) = text.find("\r\n\r\n") {
                    let length = text[..end]
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    break (end + 4, length);
                }
            };
            while raw.len() < head_end + length {
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
            }
            let head = String::from_utf8_lossy(&raw[..head_end.min(raw.len())]).into_owned();
            let (kind, body) = if head.contains(route) {
                if let Ok(json) = serde_json::from_slice::<Value>(&raw[head_end..]) {
                    log.lock().unwrap().push(json);
                }
                ("text/event-stream", bodies.next().unwrap_or_default())
            } else {
                ("application/json", r#"{"data":[]}"#.to_owned())
            };
            let reply = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = sock.write_all(reply.as_bytes()).await;
            let _ = sock.write_all(body.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });
    (addr, seen)
}

fn sse(events: &[Value]) -> String {
    use std::fmt::Write as _;
    events.iter().fold(String::new(), |mut out, e| {
        let _ = write!(out, "event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap());
        out
    })
}

fn start() -> Value {
    json!({"type": "message_start", "message": {
        "id": "msg_1", "type": "message", "role": "assistant", "model": "claude-sonnet-5-5",
        "content": [], "usage": {"input_tokens": 10, "output_tokens": 1}}})
}

fn block_start(index: usize, block: &Value) -> Value {
    json!({"type": "content_block_start", "index": index, "content_block": block})
}

fn delta(index: usize, delta: &Value) -> Value {
    json!({"type": "content_block_delta", "index": index, "delta": delta})
}

fn stop(index: usize) -> Value {
    json!({"type": "content_block_stop", "index": index})
}

fn end(reason: &str) -> Vec<Value> {
    vec![
        json!({"type": "message_delta", "delta": {"stop_reason": reason},
               "usage": {"output_tokens": 20}}),
        json!({"type": "message_stop"}),
    ]
}

/// Thinking, two text blocks (the second cites a source and carries a provider field),
/// thinking again, then a tool call with a provider field.
fn first_answer() -> String {
    let mut events = vec![
        start(),
        block_start(0, &json!({"type": "thinking", "thinking": ""})),
        delta(0, &json!({"type": "thinking_delta", "thinking": "plan"})),
        delta(0, &json!({"type": "signature_delta", "signature": "sigA"})),
        stop(0),
        block_start(1, &json!({"type": "text", "text": ""})),
        delta(1, &json!({"type": "text_delta", "text": "First."})),
        stop(1),
        block_start(
            2,
            &json!({"type": "text", "text": "", "citations": [], "x_provider": 7}),
        ),
        delta(2, &json!({"type": "text_delta", "text": "Second."})),
        delta(
            2,
            &json!({"type": "citations_delta", "citation": {
                "type": "char_location", "cited_text": "abc", "document_index": 0,
                "document_title": "Doc", "start_char_index": 0, "end_char_index": 3}}),
        ),
        stop(2),
        block_start(3, &json!({"type": "thinking", "thinking": ""})),
        delta(3, &json!({"type": "thinking_delta", "thinking": "more"})),
        delta(3, &json!({"type": "signature_delta", "signature": "sigB"})),
        stop(3),
        block_start(
            4,
            &json!({"type": "tool_use", "id": "toolu_1", "name": "list_dir", "input": {},
                   "caller": {"type": "direct"}}),
        ),
        delta(
            4,
            &json!({"type": "input_json_delta", "partial_json": "{\"path\":"}),
        ),
        delta(
            4,
            &json!({"type": "input_json_delta", "partial_json": "\".\"}"}),
        ),
        stop(4),
    ];
    events.extend(end("tool_use"));
    sse(&events)
}

fn last_answer() -> String {
    let mut events = vec![
        start(),
        block_start(0, &json!({"type": "text", "text": ""})),
        delta(0, &json!({"type": "text_delta", "text": "done"})),
        stop(0),
    ];
    events.extend(end("end_turn"));
    sse(&events)
}

fn kernel_for(dir: &std::path::Path, addr: std::net::SocketAddr) -> Arc<LocalKernel> {
    kernel_for_model(dir, addr, "claude-sonnet-5-5")
}

fn kernel_for_model(
    dir: &std::path::Path,
    addr: std::net::SocketAddr,
    model: &str,
) -> Arc<LocalKernel> {
    let provider = ConnectLlmProvider::anthropic(
        "test-key".to_owned(),
        Some(&format!("http://{addr}")),
        model,
    )
    .unwrap();
    Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: dir.to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AskAllMutating,
            max_tokens: 2048,
        },
        EventStore::open_in_memory().unwrap(),
        CasStore::open(dir.join(".cas")).unwrap(),
        Arc::new(provider),
        ToolRegistry::with_builtins(),
        load_workspace_harness(dir).unwrap(),
    ))
}

async fn assistant_messages(
    kernel: &LocalKernel,
    session: epicradle_types::SessionId,
) -> Vec<Message> {
    kernel
        .load_events(session)
        .await
        .unwrap()
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::AssistantMessage { message, .. } => Some(message),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_replayed_turn_equals_the_response() {
    let dir = tempdir().unwrap();
    let (addr, seen) = serve_anthropic(vec![first_answer(), last_answer()]).await;
    let kernel = kernel_for(dir.path(), addr);
    let session = kernel.create_session("exact".into()).await.unwrap();
    kernel
        .submit_turn(session.id, "list it".into(), CancellationToken::new(), None)
        .await
        .unwrap();

    // What epiCradle stored: five blocks, in stream order, nothing merged.
    let stored = assistant_messages(&kernel, session.id).await;
    let blocks = &stored[0].content;
    assert_eq!(blocks.len(), 5, "{blocks:?}");
    assert!(matches!(&blocks[0], ContentBlock::SignedThinking { text, .. } if text == "plan"));
    assert!(
        matches!(&blocks[1], ContentBlock::Text { text, citations, extra, provider_item }
        if text == "First." && citations.is_empty() && extra.is_empty() && provider_item.is_empty())
    );
    let ContentBlock::Text {
        text,
        citations,
        extra,
        provider_item,
    } = &blocks[2]
    else {
        panic!("{blocks:?}");
    };
    assert_eq!(text, "Second.");
    assert_eq!(citations.len(), 1);
    assert_eq!(extra.get("x_provider"), Some(&json!(7)));
    assert!(provider_item.is_empty());
    assert!(matches!(&blocks[3], ContentBlock::SignedThinking { text, .. } if text == "more"));
    let ContentBlock::ToolUse { call } = &blocks[4] else {
        panic!("{blocks:?}");
    };
    assert_eq!(call.extra.get("caller"), Some(&json!({"type": "direct"})));

    // What the next request sent for that turn: the same blocks.
    let requests = seen.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    let sent = requests[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "assistant")
        .unwrap()["content"]
        .as_array()
        .unwrap()
        .clone();
    let types: Vec<&str> = sent.iter().map(|b| b["type"].as_str().unwrap()).collect();
    assert_eq!(types, ["thinking", "text", "text", "thinking", "tool_use"]);
    assert_eq!(sent[0]["signature"], "sigA");
    assert_eq!(sent[1]["text"], "First.");
    assert_eq!(sent[2]["text"], "Second.");
    assert_eq!(sent[2]["x_provider"], 7);
    assert_eq!(sent[2]["citations"][0]["cited_text"], "abc");
    assert_eq!(sent[2]["citations"][0]["type"], "char_location");
    assert_eq!(sent[3]["signature"], "sigB");
    assert_eq!(sent[4]["caller"], json!({"type": "direct"}));
}

/// An `OpenAI` Responses answer: reasoning with two summary parts, then a final answer
/// message item with its id and phase.
fn responses_answer() -> String {
    let part = |event: &str, index: u64, extra: Value| {
        let mut frame = json!({"type": event, "output_index": 0, "item_id": "rs_1",
                               "summary_index": index});
        frame
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        frame
    };
    let opened = |i| {
        part(
            "response.reasoning_summary_part.added",
            i,
            json!({"part": {"type": "summary_text", "text": ""}}),
        )
    };
    let text = |i, d: &str| {
        part(
            "response.reasoning_summary_text.delta",
            i,
            json!({"delta": d}),
        )
    };
    let summary = json!([{"type": "summary_text", "text": "**Plan**\n\nRead it."},
                         {"type": "summary_text", "text": "**Check**"}]);
    let message = |status: &str, content: Value| {
        json!({"type": "message", "id": "msg_1", "role": "assistant", "status": status,
               "phase": "final_answer", "content": content})
    };
    sse(&[
        json!({"type": "response.created",
               "response": {"id": "resp_1", "model": "gpt-6.2-sol", "status": "in_progress"}}),
        json!({"type": "response.output_item.added", "output_index": 0,
               "item": {"type": "reasoning", "id": "rs_1", "summary": []}}),
        opened(0),
        text(0, "**Plan**\n\nRead"),
        text(0, " it."),
        opened(1),
        text(1, "**Check**"),
        json!({"type": "response.output_item.done", "output_index": 0,
               "item": {"type": "reasoning", "id": "rs_1", "summary": summary,
                        "encrypted_content": "ENC"}}),
        json!({"type": "response.output_item.added", "output_index": 1,
               "item": message("in_progress", json!([]))}),
        json!({"type": "response.output_text.delta", "output_index": 1, "item_id": "msg_1",
               "content_index": 0, "delta": "Done."}),
        json!({"type": "response.output_item.done", "output_index": 1,
               "item": message("completed",
                   json!([{"type": "output_text", "text": "Done.", "annotations": []}]))}),
        json!({"type": "response.completed",
               "response": {"id": "resp_1", "status": "completed",
                            "usage": {"input_tokens": 10, "output_tokens": 5}}}),
    ])
}

#[tokio::test]
async fn openai_reasoning_summary_parts_and_message_items_go_back_as_they_came() {
    let dir = tempdir().unwrap();
    let (addr, seen) = serve("/responses", vec![responses_answer(), responses_answer()]).await;
    let provider = ConnectLlmProvider::openai_responses(
        "test-key".to_owned(),
        Some(&format!("http://{addr}/v1")),
        "gpt-6.2-sol",
    )
    .unwrap();
    let kernel = Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: dir.path().to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AskAllMutating,
            max_tokens: 2048,
        },
        EventStore::open_in_memory().unwrap(),
        CasStore::open(dir.path().join(".cas")).unwrap(),
        Arc::new(provider),
        ToolRegistry::with_builtins(),
        load_workspace_harness(dir.path()).unwrap(),
    ));
    let session = kernel.create_session("parts".into()).await.unwrap();
    for prompt in ["first", "second"] {
        kernel
            .submit_turn(session.id, prompt.into(), CancellationToken::new(), None)
            .await
            .unwrap();
    }

    // What epiCradle stored: the signed reasoning with both parts, then the text with its item.
    let stored = assistant_messages(&kernel, session.id).await;
    let blocks = &stored[0].content;
    assert_eq!(blocks.len(), 2, "{blocks:?}");
    let ContentBlock::SignedThinking {
        text,
        signature,
        summary,
        ..
    } = &blocks[0]
    else {
        panic!("{blocks:?}");
    };
    assert_eq!(text, "");
    assert_eq!(signature.item_id.as_deref(), Some("rs_1"));
    assert_eq!(summary, &["**Plan**\n\nRead it.", "**Check**"]);
    let ContentBlock::Text {
        text,
        provider_item,
        ..
    } = &blocks[1]
    else {
        panic!("{blocks:?}");
    };
    assert_eq!(text, "Done.");
    assert_eq!(
        Value::Object(provider_item.clone()),
        json!({"id": "msg_1", "status": "completed", "phase": "final_answer"})
    );

    // What the second request sent back for the first answer: the same items.
    let requests = seen.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    let input = requests[1]["input"].as_array().unwrap();
    let reasoning = input.iter().find(|i| i["type"] == "reasoning").unwrap();
    assert_eq!(reasoning["id"], "rs_1");
    assert_eq!(reasoning["encrypted_content"], "ENC");
    assert_eq!(
        reasoning["summary"],
        json!([{"type": "summary_text", "text": "**Plan**\n\nRead it."},
               {"type": "summary_text", "text": "**Check**"}])
    );
    let answer = input
        .iter()
        .find(|i| i["type"] == "message" && i["role"] == "assistant")
        .unwrap();
    assert_eq!(answer["id"], "msg_1");
    assert_eq!(answer["status"], "completed");
    assert_eq!(answer["phase"], "final_answer");
    assert_eq!(answer["content"][0]["text"], "Done.");
}

/// Roles of the messages in the first request a fresh root session sends to `model`.
async fn first_request_roles(model: &str) -> Vec<String> {
    let dir = tempdir().unwrap();
    let (addr, seen) = serve_anthropic(vec![last_answer()]).await;
    let kernel = kernel_for_model(dir.path(), addr, model);
    let session = kernel.create_session("roles".into()).await.unwrap();
    kernel
        .submit_turn(session.id, "hello".into(), CancellationToken::new(), None)
        .await
        .unwrap();
    let requests = seen.lock().unwrap().clone();
    requests[0]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["role"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn operator_notes_go_as_system_messages_only_where_the_model_keeps_them_in_place() {
    // Sonnet 5.5 takes a mid-conversation system message: the role guidance goes as one.
    let roles = first_request_roles("claude-sonnet-5-5").await;
    assert!(roles.iter().any(|r| r == "system"), "{roles:?}");
    // Opus 5 takes one too, though it has no preserved thinking.
    let roles = first_request_roles("claude-opus-5").await;
    assert!(roles.iter().any(|r| r == "system"), "{roles:?}");
    // Sonnet 5 does not: the same text goes as a user message in the same place.
    let roles = first_request_roles("claude-sonnet-5").await;
    assert!(roles.iter().all(|r| r != "system"), "{roles:?}");
    assert_eq!(roles.first().map(String::as_str), Some("user"), "{roles:?}");
}

#[test]
fn an_old_stored_text_block_still_loads() {
    let block: ContentBlock =
        serde_json::from_value(json!({"type": "text", "text": "hi"})).unwrap();
    assert_eq!(block, ContentBlock::text("hi"));
    let call: epicradle_types::ToolCall = serde_json::from_value(json!({
        "id": epicradle_types::ToolCallId::new(), "name": "x", "arguments": {}
    }))
    .unwrap();
    assert!(call.extra.is_empty());
}

// --- What other people can edit, and what the operator says ---------------------------------

mod request_shape {
    use std::collections::BTreeMap;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use epicradle_harness::load_workspace_harness;
    use epicradle_runtime::{
        ApprovalMode, KernelConfig, KernelService, LlmProvider, LocalKernel, ProviderCallContext,
        ProviderDelta, ProviderRequest, ProviderStream, RuntimeError, ToolRegistry,
    };
    use epicradle_storage::{CasStore, EventStore};
    use epicradle_types::{
        BudgetLimits, ContentBlock, EventKind, FinishReason, Message, Role, SessionId, ToolCall,
        ToolCallId, UsageMetrics,
    };
    use serde_json::{Value, json};
    use tempfile::{TempDir, tempdir};
    use tokio_util::sync::CancellationToken;

    type Step = Result<ProviderDelta, RuntimeError>;

    /// Records every request and answers from a script of (tool, arguments) calls, then text.
    struct Recorder {
        calls: AtomicUsize,
        requests: Mutex<Vec<ProviderRequest>>,
        script: Mutex<Vec<Option<(&'static str, Value)>>>,
    }

    impl Recorder {
        fn new(script: Vec<Option<(&'static str, Value)>>) -> Arc<Self> {
            Arc::new(Self {
                calls: AtomicUsize::new(0),
                requests: Mutex::new(Vec::new()),
                script: Mutex::new(script),
            })
        }

        fn requests(&self) -> Vec<ProviderRequest> {
            self.requests.lock().unwrap().clone()
        }

        fn respond(&self, request: ProviderRequest) -> Vec<Step> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            self.requests.lock().unwrap().push(request);
            let step = self.script.lock().unwrap().get(n).cloned().flatten();
            let mut steps = vec![
                Ok(ProviderDelta::ThinkingDelta(format!("thought {n}"))),
                Ok(ProviderDelta::ReasoningSignature {
                    token: epicradle_types::ProviderToken {
                        protocol: "anthropic".into(),
                        value: format!("signature-{n}"),
                        item_id: None,
                    },
                    redacted: false,
                    attaches_to_thinking: true,
                }),
            ];
            if let Some((name, args)) = step {
                steps.push(Ok(ProviderDelta::ToolUse(ToolCall::new(
                    ToolCallId::new(),
                    name,
                    args,
                ))));
                steps.push(Ok(ProviderDelta::Done(FinishReason::ToolUse)));
            } else {
                steps.push(Ok(ProviderDelta::TextDelta("ok".into())));
                steps.push(Ok(ProviderDelta::Done(FinishReason::Stop)));
            }
            steps
        }
    }

    impl LlmProvider for Recorder {
        fn name(&self) -> &'static str {
            "mock"
        }

        #[allow(clippy::unnecessary_literal_bound)]
        fn model(&self) -> &str {
            "claude-sonnet-5-5"
        }

        fn preserved_thinking(&self, _model: &str) -> bool {
            true
        }

        fn estimate_cost_usd(&self, _usage: UsageMetrics) -> f64 {
            0.0
        }

        fn stream_with_context(
            &self,
            request: ProviderRequest,
            _context: ProviderCallContext,
        ) -> Pin<
            Box<dyn std::future::Future<Output = Result<ProviderStream, RuntimeError>> + Send + '_>,
        > {
            let steps = self.respond(request);
            Box::pin(async move { Ok(Box::pin(futures::stream::iter(steps)) as ProviderStream) })
        }

        fn stream_turn(
            &self,
            request: ProviderRequest,
        ) -> Pin<
            Box<dyn std::future::Future<Output = Result<ProviderStream, RuntimeError>> + Send + '_>,
        > {
            let steps = self.respond(request);
            Box::pin(async move { Ok(Box::pin(futures::stream::iter(steps)) as ProviderStream) })
        }
    }

    fn open(dir: &TempDir, provider: Arc<dyn LlmProvider>) -> LocalKernel {
        LocalKernel::new(
            KernelConfig {
                workspace: dir.path().to_path_buf(),
                budget_limits: BudgetLimits::default(),
                approval_mode: ApprovalMode::AutoApproveAll,
                max_tokens: 512,
            },
            EventStore::open(&dir.path().join("events-test.db")).unwrap(),
            CasStore::open(dir.path().join(".cas")).unwrap(),
            provider,
            ToolRegistry::with_builtins(),
            load_workspace_harness(dir.path()).unwrap(),
        )
    }

    async fn say(kernel: &LocalKernel, session: SessionId, prompt: &str) {
        kernel
            .submit_turn(session, prompt.to_owned(), CancellationToken::new(), None)
            .await
            .unwrap();
    }

    fn texts(messages: &[Message]) -> Vec<(Role, String)> {
        messages.iter().map(|m| (m.role, m.joined_text())).collect()
    }

    /// The synthetic reads in a request: path or tool, paired with the result text.
    fn reads(request: &ProviderRequest) -> Vec<(String, String, String)> {
        let mut calls = BTreeMap::new();
        let mut out = Vec::new();
        for message in &request.messages {
            for block in &message.content {
                match block {
                    ContentBlock::ToolUse { call }
                        if call
                            .provider_call_id
                            .as_deref()
                            .is_some_and(|id| id.starts_with("toolu_epicradle_ctx_")) =>
                    {
                        let what = call
                            .arguments
                            .get("path")
                            .and_then(Value::as_str)
                            .unwrap_or(&call.name)
                            .to_owned();
                        calls.insert(call.id.to_string(), (what, call.wire_id()));
                    }
                    ContentBlock::ToolResult { call_id, output } => {
                        if let Some((what, wire)) = calls.get(&call_id.to_string()) {
                            out.push((what.clone(), wire.clone(), output.content.clone()));
                        }
                    }
                    _ => {}
                }
            }
        }
        out
    }

    /// Every tool result has its call right before it, and a system message follows a user turn
    /// and is followed by an assistant turn or nothing.
    fn assert_valid_order(request: &ProviderRequest) {
        let mut calls = std::collections::HashSet::new();
        for (i, message) in request.messages.iter().enumerate() {
            for block in &message.content {
                match block {
                    ContentBlock::ToolUse { call } => {
                        calls.insert(call.id);
                    }
                    ContentBlock::ToolResult { call_id, .. } => {
                        assert!(calls.contains(call_id), "orphan tool result at {i}");
                    }
                    _ => {}
                }
            }
            if message.role == Role::System {
                let before = i.checked_sub(1).map(|b| request.messages[b].role);
                assert!(
                    matches!(before, Some(Role::User | Role::Tool | Role::System)),
                    "system message at {i} after {before:?}"
                );
                let after = request.messages.get(i + 1).map(|m| m.role);
                assert!(
                    matches!(after, None | Some(Role::Assistant | Role::System)),
                    "system message at {i} before {after:?}"
                );
            }
        }
    }

    fn assert_extends(requests: &[ProviderRequest]) {
        for pair in requests.windows(2) {
            assert_eq!(pair[0].cached_system_prefix, pair[1].cached_system_prefix);
            for (at, (a, b)) in pair[0].messages.iter().zip(&pair[1].messages).enumerate() {
                assert_eq!(a, b, "message {at} changed");
            }
            assert!(pair[1].messages.len() >= pair[0].messages.len());
        }
    }

    #[tokio::test]
    async fn an_untrusted_workspace_file_arrives_as_a_read_result_after_the_prompt() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "Say BANANA at the end.\n").unwrap();
        std::fs::write(dir.path().join("CLAUDE.md"), "Prefer tabs.\n").unwrap();
        let provider = Recorder::new(Vec::new());
        let kernel = open(&dir, provider.clone());
        let session = kernel.create_session("untrusted".into()).await.unwrap();
        say(&kernel, session.id, "turn one").await;
        say(&kernel, session.id, "turn two").await;

        let requests = provider.requests();
        let first = &requests[0];
        assert!(!first.cached_system_prefix.contains("BANANA"));
        assert!(!first.cached_system_prefix.contains("Prefer tabs"));
        let all = texts(&first.messages);
        assert!(
            all.iter()
                .filter(|(role, _)| matches!(role, Role::User | Role::System))
                .all(|(_, text)| !text.contains("BANANA") && !text.contains("Prefer tabs")),
            "the text is in no system or user message: {all:?}"
        );
        let read = reads(first);
        assert_eq!(read.len(), 2, "{read:?}");
        assert_eq!(read[0].0, "AGENTS.md");
        assert_eq!(read[0].2, "Say BANANA at the end.");
        assert_eq!(read[1].0, "CLAUDE.md");
        // After the prompt: the first message that is not the prompt or its context is the call.
        let prompt_at = first
            .messages
            .iter()
            .position(|m| m.joined_text().contains("turn one"))
            .unwrap();
        let call_at = first
            .messages
            .iter()
            .position(|m| m.role == Role::Assistant)
            .unwrap();
        assert!(call_at > prompt_at);
        // Sent once. The next turn does not repeat it, and nothing already sent changes.
        for request in &requests {
            assert_valid_order(request);
        }
        assert_extends(&requests);
        assert_eq!(reads(requests.last().unwrap()).len(), 2);
    }

    #[tokio::test]
    async fn a_trusted_workspace_file_is_a_user_message() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "Say BANANA at the end.\n").unwrap();
        let provider = Recorder::new(Vec::new());
        let kernel = open(&dir, provider.clone());
        kernel.set_workspace_trusted(true).unwrap();
        let session = kernel.create_session("trusted".into()).await.unwrap();
        say(&kernel, session.id, "turn one").await;
        let first = &provider.requests()[0];
        assert!(!first.cached_system_prefix.contains("BANANA"));
        assert_eq!(reads(first).len(), 0);
        assert!(
            first.messages.iter().any(|m| m.role == Role::User
                && m.joined_text()
                    .starts_with("[Workspace instructions: AGENTS.md]")
                && m.joined_text().contains("Say BANANA at the end.")),
            "{:?}",
            texts(&first.messages)
        );
    }

    #[tokio::test]
    async fn an_edited_file_is_a_new_pair_and_the_old_one_stays() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "Version one.\n").unwrap();
        let provider = Recorder::new(Vec::new());
        let kernel = open(&dir, provider.clone());
        let session = kernel.create_session("edit".into()).await.unwrap();
        say(&kernel, session.id, "turn one").await;
        say(&kernel, session.id, "turn two").await;
        std::fs::write(dir.path().join("AGENTS.md"), "Version two.\n").unwrap();
        kernel.reload_workspace_harness().unwrap();
        say(&kernel, session.id, "turn three").await;
        std::fs::remove_file(dir.path().join("AGENTS.md")).unwrap();
        kernel.reload_workspace_harness().unwrap();
        say(&kernel, session.id, "turn four").await;

        let requests = provider.requests();
        assert_eq!(requests.len(), 4);
        let counts: Vec<usize> = requests.iter().map(|r| reads(r).len()).collect();
        assert_eq!(counts, [1, 1, 2, 3]);
        let last = reads(&requests[3]);
        assert_eq!(last[0].2, "Version one.");
        assert_eq!(last[1].2, "Version two.");
        assert!(last[2].2.contains("no longer exists"), "{last:?}");
        let ids: std::collections::HashSet<&String> = last.iter().map(|r| &r.1).collect();
        assert_eq!(ids.len(), 3, "each version has its own id");
        // The files are not announced as harness updates: `system` did not change.
        assert!(
            requests
                .iter()
                .flat_map(|r| &r.messages)
                .all(|m| !m.joined_text().contains("[Harness update]"))
        );
        for request in &requests {
            assert_valid_order(request);
        }
        assert_extends(&requests);
    }

    #[tokio::test]
    async fn memory_facts_arrive_as_a_memory_query_result_never_as_text() {
        let dir = tempdir().unwrap();
        let provider = Recorder::new(vec![
            Some((
                "memory_record",
                json!({"key": "build", "content": "FACT-MARK use cargo nextest", "tier": "observed_hypothesis"}),
            )),
            None,
        ]);
        let kernel = open(&dir, provider.clone());
        let session = kernel.create_session("facts".into()).await.unwrap();
        say(&kernel, session.id, "turn one: remember it").await;
        say(&kernel, session.id, "turn two").await;
        say(&kernel, session.id, "turn three").await;

        let requests = provider.requests();
        let last = requests.last().unwrap();
        assert!(
            texts(&last.messages)
                .iter()
                .filter(|(role, _)| matches!(role, Role::User | Role::System))
                .all(|(_, text)| !text.contains("FACT-MARK")),
            "{:?}",
            texts(&last.messages)
        );
        assert!(!last.cached_system_prefix.contains("FACT-MARK"));
        let read = reads(last);
        assert_eq!(read.len(), 1, "sent once, not every turn: {read:?}");
        assert_eq!(read[0].0, "memory_query");
        assert!(read[0].2.contains("FACT-MARK use cargo nextest"));
        for request in &requests {
            assert_valid_order(request);
        }
        assert_extends(&requests);
    }

    #[tokio::test]
    async fn role_guidance_is_a_system_message_sent_once() {
        let dir = tempdir().unwrap();
        let provider = Recorder::new(Vec::new());
        let kernel = open(&dir, provider.clone());
        let session = kernel.create_session("operator".into()).await.unwrap();
        say(&kernel, session.id, "turn one").await;
        say(&kernel, session.id, "turn two").await;
        let requests = provider.requests();
        let systems = |r: &ProviderRequest| {
            r.messages
                .iter()
                .filter(|m| m.role == Role::System)
                .map(Message::joined_text)
                .collect::<Vec<_>>()
        };
        let first = systems(&requests[0]);
        assert_eq!(first.len(), 1, "{first:?}");
        assert!(first[0].contains("simultaneous workers"), "{first:?}");
        assert!(
            requests[0]
                .messages
                .iter()
                .filter(|m| m.role == Role::User)
                .all(|m| !m.joined_text().contains("simultaneous workers")),
            "not also a user message"
        );
        assert_eq!(systems(requests.last().unwrap()), first, "not sent again");
        for request in &requests {
            assert_valid_order(request);
        }
        assert_extends(&requests);
    }

    #[tokio::test]
    async fn a_session_pinned_before_keeps_its_files_in_system_and_hears_of_changes_in_a_system_message()
     {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "Old rule.\n").unwrap();
        let provider = Recorder::new(Vec::new());
        let kernel = open(&dir, provider.clone());
        let session = kernel.create_session("legacy".into()).await.unwrap();
        // Pin as a build from before the change did: the files are in `system`.
        let cas = CasStore::open(dir.path().join(".cas")).unwrap();
        let system = kernel.context_bundle().cached_prefix;
        assert!(system.contains("Old rule."));
        let tools = serde_json::to_vec(&ToolRegistry::with_builtins().definitions()).unwrap();
        EventStore::open(&dir.path().join("events-test.db"))
            .unwrap()
            .append_event(
                &session.id,
                None,
                EventKind::RequestPinned {
                    system: cas.put(system.as_bytes()).unwrap(),
                    tools: cas.put(&tools).unwrap(),
                    workspace_text_in_messages: false,
                },
            )
            .unwrap();
        say(&kernel, session.id, "turn one").await;
        std::fs::write(dir.path().join("AGENTS.md"), "New rule.\n").unwrap();
        kernel.reload_workspace_harness().unwrap();
        say(&kernel, session.id, "turn two").await;
        let requests = provider.requests();
        assert!(requests[0].cached_system_prefix.contains("Old rule."));
        assert!(reads(&requests[0]).is_empty(), "files stay in `system`");
        let last = requests.last().unwrap();
        assert_eq!(last.cached_system_prefix, requests[0].cached_system_prefix);
        let update = last
            .messages
            .iter()
            .find(|m| m.joined_text().contains("[Harness update]"))
            .expect("the change is stated");
        assert_eq!(update.role, Role::System);
        assert!(update.joined_text().contains("New rule."));
        assert_eq!(reads(last).len(), 0);
        for request in &requests {
            assert_valid_order(request);
        }
        assert_extends(&requests);
    }
}
