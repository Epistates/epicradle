//! Assistant content keeps the order the provider streamed it, on every path that persists it.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::sync::Arc;

use epicradle_harness::load_workspace_harness;
use epicradle_runtime::{
    ApprovalMode, KernelConfig, KernelService, LocalKernel, MockProvider, ProviderDelta,
    ProviderRequest, ToolRegistry,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::{
    BudgetLimits, ContentBlock, EventKind, FinishReason, Message, ProviderToken, ToolCall,
    ToolCallId,
};
use serde_json::json;
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

fn scripted_kernel(dir: &std::path::Path, turns: Vec<Vec<ProviderDelta>>) -> Arc<LocalKernel> {
    Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: dir.to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AskAllMutating,
            max_tokens: 2048,
        },
        EventStore::open_in_memory().unwrap(),
        CasStore::open(dir.join(".cas")).unwrap(),
        Arc::new(MockProvider::scripted(turns)),
        ToolRegistry::with_builtins(),
        load_workspace_harness(dir).unwrap(),
    ))
}

fn token(value: &str) -> ProviderToken {
    ProviderToken {
        protocol: "openai".into(),
        value: value.into(),
        item_id: None,
    }
}

/// Thinking, signature, text, opaque block, text, compaction, with deltas split mid-run.
fn interleaved(done: Option<FinishReason>) -> Vec<ProviderDelta> {
    let mut deltas = vec![
        ProviderDelta::ThinkingDelta("weigh ".into()),
        ProviderDelta::ThinkingDelta("options".into()),
        ProviderDelta::ReasoningSignature {
            token: token("sig-1"),
            redacted: false,
            attaches_to_thinking: true,
        },
        ProviderDelta::TextDelta("first ".into()),
        ProviderDelta::TextDelta("part".into()),
        ProviderDelta::OpaqueBlock {
            provider: "openai".into(),
            item: json!({ "type": "web_search_call", "id": "ws_1" }),
        },
        ProviderDelta::TextDelta("second part".into()),
        ProviderDelta::Compaction(token("compacted")),
    ];
    deltas.extend(done.map(ProviderDelta::Done));
    deltas
}

fn expected() -> Vec<ContentBlock> {
    vec![
        ContentBlock::SignedThinking {
            text: "weigh options".into(),
            signature: token("sig-1"),
            redacted: false,
            summary: Vec::new(),
        },
        ContentBlock::text("first part"),
        ContentBlock::ProviderBlock {
            provider: "openai".into(),
            item: json!({ "type": "web_search_call", "id": "ws_1" }),
        },
        ContentBlock::text("second part"),
        ContentBlock::Compaction {
            token: token("compacted"),
        },
    ]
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
async fn completed_turn_keeps_stream_order() {
    let dir = tempdir().unwrap();
    let kernel = scripted_kernel(dir.path(), vec![interleaved(Some(FinishReason::Stop))]);
    let session = kernel.create_session("order".into()).await.unwrap();
    kernel
        .submit_turn(session.id, "hi".into(), CancellationToken::new(), None)
        .await
        .unwrap();
    let messages = assistant_messages(&kernel, session.id).await;
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].content, expected());
    assert_eq!(messages[0].joined_text(), "first part\nsecond part");
}

#[tokio::test]
async fn partial_turn_keeps_stream_order() {
    let dir = tempdir().unwrap();
    // A token-limit stop takes the partial path.
    let kernel = scripted_kernel(dir.path(), vec![interleaved(Some(FinishReason::MaxTokens))]);
    let session = kernel.create_session("partial".into()).await.unwrap();
    kernel
        .submit_turn(session.id, "hi".into(), CancellationToken::new(), None)
        .await
        .unwrap();
    let messages = assistant_messages(&kernel, session.id).await;
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].content, expected());
}

#[tokio::test]
async fn failed_stream_keeps_stream_order() {
    let dir = tempdir().unwrap();
    // No terminal event: the stream closes with an error after the content.
    let kernel = scripted_kernel(dir.path(), vec![interleaved(None)]);
    let session = kernel.create_session("error".into()).await.unwrap();
    let result = kernel
        .submit_turn(session.id, "hi".into(), CancellationToken::new(), None)
        .await;
    assert!(result.is_err());
    let messages = assistant_messages(&kernel, session.id).await;
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].content, expected());
}

#[tokio::test]
async fn tool_calls_keep_their_stream_position() {
    let dir = tempdir().unwrap();
    let call = ToolCall::new(ToolCallId::new(), "list_dir", json!({ "path": "." }));
    let kernel = scripted_kernel(
        dir.path(),
        vec![
            vec![
                ProviderDelta::TextDelta("looking".into()),
                ProviderDelta::ToolUse(call.clone()),
                ProviderDelta::TextDelta("meanwhile".into()),
                ProviderDelta::Done(FinishReason::ToolUse),
            ],
            vec![
                ProviderDelta::TextDelta("done".into()),
                ProviderDelta::Done(FinishReason::Stop),
            ],
        ],
    );
    let session = kernel.create_session("tools".into()).await.unwrap();
    kernel
        .submit_turn(session.id, "hi".into(), CancellationToken::new(), None)
        .await
        .unwrap();
    let messages = assistant_messages(&kernel, session.id).await;
    assert_eq!(
        messages[0].content,
        vec![
            ContentBlock::text("looking"),
            ContentBlock::ToolUse { call },
            ContentBlock::text("meanwhile"),
        ]
    );
}

#[test]
fn connectllm_request_replays_blocks_in_order() {
    use connectllm::core::ContentBlock as Wire;
    let req = ProviderRequest {
        model: "m".into(),
        cached_system_prefix: String::new(),
        messages: vec![Message {
            role: epicradle_types::Role::Assistant,
            trust: epicradle_types::TrustLevel::TrustedSystem,
            content: expected(),
        }],
        tools: Vec::new(),
        max_tokens: 64,
        cache_affinity_key: None,
        image_blobs: BTreeMap::new(),
        response_schema: None,
    };
    let chat = epicradle_runtime::build_connectllm_chat_request(&req);
    let blocks = &chat.messages[0].content;
    assert_eq!(blocks.len(), 5, "{blocks:?}");
    assert!(matches!(&blocks[0], Wire::Reasoning(r) if r.text.as_deref() == Some("weigh options")));
    assert!(matches!(&blocks[1], Wire::Text { text, .. } if text == "first part"));
    assert!(matches!(&blocks[2], Wire::Opaque { .. }));
    assert!(matches!(&blocks[3], Wire::Text { text, .. } if text == "second part"));
    assert!(matches!(&blocks[4], Wire::Compaction { .. }));
}

fn gemini_token(value: &str) -> ProviderToken {
    ProviderToken {
        protocol: "gemini".into(),
        value: value.into(),
        item_id: None,
    }
}

fn signature(value: &str, attaches_to_thinking: bool) -> ProviderDelta {
    ProviderDelta::ReasoningSignature {
        token: gemini_token(value),
        redacted: false,
        attaches_to_thinking,
    }
}

fn signed(text: &str, value: &str) -> ContentBlock {
    ContentBlock::SignedThinking {
        text: text.into(),
        signature: gemini_token(value),
        redacted: false,
        summary: Vec::new(),
    }
}

#[tokio::test]
async fn standalone_signatures_keep_their_own_position() {
    let dir = tempdir().unwrap();
    let call = ToolCall::new(ToolCallId::new(), "list_dir", json!({ "path": "." }));
    // Gemini: the thought is signed in its own block, then the text part and the call each get
    // a signature in a slot of their own.
    let kernel = scripted_kernel(
        dir.path(),
        vec![
            vec![
                ProviderDelta::ThinkingDelta("thought".into()),
                signature("sig0", true),
                signature("sigText", false),
                ProviderDelta::TextDelta("answer".into()),
                signature("sigCall", false),
                ProviderDelta::ToolUse(call.clone()),
                ProviderDelta::Done(FinishReason::ToolUse),
            ],
            vec![
                ProviderDelta::TextDelta("done".into()),
                ProviderDelta::Done(FinishReason::Stop),
            ],
        ],
    );
    let session = kernel.create_session("gemini".into()).await.unwrap();
    kernel
        .submit_turn(session.id, "hi".into(), CancellationToken::new(), None)
        .await
        .unwrap();
    let messages = assistant_messages(&kernel, session.id).await;
    assert_eq!(
        messages[0].content,
        vec![
            signed("thought", "sig0"),
            signed("", "sigText"),
            ContentBlock::text("answer"),
            signed("", "sigCall"),
            ContentBlock::ToolUse { call },
        ]
    );
}

#[tokio::test]
async fn standalone_signature_right_after_thinking_leaves_it_unsigned() {
    let dir = tempdir().unwrap();
    let kernel = scripted_kernel(
        dir.path(),
        vec![vec![
            ProviderDelta::ThinkingDelta("thought".into()),
            signature("sigText", false),
            ProviderDelta::TextDelta("answer".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ]],
    );
    let session = kernel.create_session("alone".into()).await.unwrap();
    kernel
        .submit_turn(session.id, "hi".into(), CancellationToken::new(), None)
        .await
        .unwrap();
    let messages = assistant_messages(&kernel, session.id).await;
    assert_eq!(
        messages[0].content,
        vec![
            ContentBlock::Thinking {
                text: "thought".into()
            },
            signed("", "sigText"),
            ContentBlock::text("answer"),
        ]
    );
}

#[tokio::test]
async fn anthropic_signature_merges_into_its_thinking() {
    let dir = tempdir().unwrap();
    let kernel = scripted_kernel(
        dir.path(),
        vec![vec![
            ProviderDelta::ThinkingDelta("pon".into()),
            ProviderDelta::ThinkingDelta("der".into()),
            ProviderDelta::ReasoningSignature {
                token: token("sig-a"),
                redacted: false,
                attaches_to_thinking: true,
            },
            ProviderDelta::TextDelta("answer".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ]],
    );
    let session = kernel.create_session("anthropic".into()).await.unwrap();
    kernel
        .submit_turn(session.id, "hi".into(), CancellationToken::new(), None)
        .await
        .unwrap();
    let messages = assistant_messages(&kernel, session.id).await;
    assert_eq!(
        messages[0].content,
        vec![
            ContentBlock::SignedThinking {
                text: "ponder".into(),
                signature: token("sig-a"),
                redacted: false,
                summary: Vec::new(),
            },
            ContentBlock::text("answer"),
        ]
    );
}

#[test]
fn gemini_signatures_replay_ahead_of_the_part_they_sign() {
    use connectllm::core::ContentBlock as Wire;
    let call = ToolCall::new(ToolCallId::new(), "list_dir", json!({}));
    let call_id = call.id;
    let req = ProviderRequest {
        model: "m".into(),
        cached_system_prefix: String::new(),
        messages: vec![
            Message {
                role: epicradle_types::Role::Assistant,
                trust: epicradle_types::TrustLevel::TrustedSystem,
                content: vec![
                    signed("thought", "sig0"),
                    signed("", "sigText"),
                    ContentBlock::text("answer"),
                    signed("", "sigCall"),
                    ContentBlock::ToolUse { call },
                ],
            },
            Message {
                role: epicradle_types::Role::Tool,
                trust: epicradle_types::TrustLevel::TrustedSystem,
                content: vec![ContentBlock::ToolResult {
                    call_id,
                    output: epicradle_types::ToolOutput {
                        content: "ok".into(),
                        is_error: false,
                        trust: epicradle_types::TrustLevel::TrustedSystem,
                        diff: None,
                        images: Vec::new(),
                    },
                }],
            },
        ],
        tools: Vec::new(),
        max_tokens: 64,
        cache_affinity_key: None,
        image_blobs: BTreeMap::new(),
        response_schema: None,
    };
    let chat = epicradle_runtime::build_connectllm_chat_request(&req);
    let blocks = &chat.messages[0].content;
    // The engine attaches a signature-only reasoning block to the next text or call part.
    let sig = |b: &Wire| match b {
        Wire::Reasoning(r) => r.signature.as_ref().map(|s| s.value.clone()),
        _ => None,
    };
    assert_eq!(blocks.len(), 5, "{blocks:?}");
    assert_eq!(sig(&blocks[0]).as_deref(), Some("sig0"));
    assert_eq!(sig(&blocks[1]).as_deref(), Some("sigText"));
    assert!(matches!(&blocks[2], Wire::Text { text, .. } if text == "answer"));
    assert_eq!(sig(&blocks[3]).as_deref(), Some("sigCall"));
    assert!(matches!(&blocks[4], Wire::ToolUse { .. }));
}

/// Serves the SSE `bodies` in order, one per `streamGenerateContent` request, on a loopback
/// port. Any other request (model discovery) gets an empty model list.
async fn serve_sse(bodies: Vec<String>) -> std::net::SocketAddr {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut bodies = bodies.into_iter();
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let mut buf = vec![0u8; 64 * 1024];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let request = String::from_utf8_lossy(&buf[..n]);
            let (kind, body) = if request.contains(":streamGenerateContent") {
                ("text/event-stream", bodies.next().unwrap_or_default())
            } else {
                ("application/json", r#"{"models":[]}"#.to_owned())
            };
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = sock.write_all(head.as_bytes()).await;
            let _ = sock.write_all(body.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });
    addr
}

fn sse(chunks: &[serde_json::Value]) -> String {
    use std::fmt::Write as _;
    chunks.iter().fold(String::new(), |mut out, c| {
        let _ = write!(out, "data: {c}\n\n");
        out
    })
}

/// A Gemini answer: a signed thought, a signed text part, a signed function call, then a stop.
fn gemini_signed_turn() -> String {
    sse(&[
        json!({"candidates":[{"content":{"role":"model","parts":[
            {"thought": true, "text": "pondering", "thoughtSignature": "sig0"}
        ]}}]}),
        json!({"candidates":[{"content":{"role":"model","parts":[
            {"text": "answer", "thoughtSignature": "sigText"}
        ]}}]}),
        json!({"candidates":[{"content":{"role":"model","parts":[
            {"functionCall": {"name": "list_dir", "args": {"path": "."}},
             "thoughtSignature": "sigCall"}
        ]},"finishReason":"STOP"}],
          "usageMetadata":{"promptTokenCount":5,"candidatesTokenCount":3}}),
    ])
}

fn gemini_stop_turn() -> String {
    sse(&[
        json!({"candidates":[{"content":{"role":"model","parts":[{"text":"done"}]},
        "finishReason":"STOP"}]}),
    ])
}

#[tokio::test]
async fn gemini_stream_marks_which_signatures_belong_to_thinking() {
    use epicradle_runtime::{ConnectLlmProvider, LlmProvider};
    use futures::StreamExt;
    let addr = serve_sse(vec![gemini_signed_turn()]).await;
    let provider = ConnectLlmProvider::gemini(
        "test-key".to_owned(),
        Some(&format!("http://{addr}")),
        "gemini-test",
    )
    .unwrap();
    let req = ProviderRequest {
        model: "gemini-test".into(),
        cached_system_prefix: String::new(),
        messages: vec![Message::text(
            epicradle_types::Role::User,
            epicradle_types::TrustLevel::TrustedUser,
            "hi",
        )],
        tools: Vec::new(),
        max_tokens: 64,
        cache_affinity_key: None,
        image_blobs: BTreeMap::new(),
        response_schema: None,
    };
    let mut stream = provider.stream_turn(req).await.unwrap();
    let mut signatures = Vec::new();
    let mut kinds = Vec::new();
    while let Some(item) = stream.next().await {
        match item.unwrap() {
            ProviderDelta::ReasoningSignature {
                token,
                attaches_to_thinking,
                ..
            } => {
                kinds.push("sig");
                signatures.push((token.value, attaches_to_thinking));
            }
            ProviderDelta::ThinkingDelta(_) => kinds.push("thinking"),
            ProviderDelta::TextDelta(_) => kinds.push("text"),
            ProviderDelta::ToolUse(_) => kinds.push("tool"),
            _ => {}
        }
    }
    assert_eq!(
        signatures,
        vec![
            ("sig0".to_owned(), true),
            ("sigText".to_owned(), false),
            ("sigCall".to_owned(), false),
        ]
    );
    assert_eq!(kinds, ["thinking", "sig", "sig", "text", "sig", "tool"]);
}

#[tokio::test]
async fn gemini_turn_persists_signatures_in_stream_order() {
    use epicradle_runtime::ConnectLlmProvider;
    let dir = tempdir().unwrap();
    let addr = serve_sse(vec![gemini_signed_turn(), gemini_stop_turn()]).await;
    let provider = ConnectLlmProvider::gemini(
        "test-key".to_owned(),
        Some(&format!("http://{addr}")),
        "gemini-test",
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
    let session = kernel.create_session("gemini-wire".into()).await.unwrap();
    kernel
        .submit_turn(session.id, "hi".into(), CancellationToken::new(), None)
        .await
        .unwrap();
    let messages = assistant_messages(&kernel, session.id).await;
    let first = &messages[0].content;
    assert_eq!(first.len(), 5, "{first:?}");
    assert_eq!(first[0], signed("pondering", "sig0"));
    assert_eq!(first[1], signed("", "sigText"));
    assert_eq!(first[2], ContentBlock::text("answer"));
    assert_eq!(first[3], signed("", "sigCall"));
    assert!(matches!(&first[4], ContentBlock::ToolUse { call } if call.name == "list_dir"));
}
