//! Tests for the standalone providers and for provider state that must survive a round trip.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use epicradle_harness::load_workspace_harness;
use epicradle_runtime::{
    ApprovalMode, KernelConfig, KernelService, LlmProvider, LocalKernel, MockProvider,
    ProviderDelta, ProviderRequest, RuntimeError, ToolRegistry,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::{
    BudgetLimits, ContentBlock, EventKind, FinishReason, Message, ProviderToken, Role, TrustLevel,
};
use serde_json::json;
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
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

// L3: signed reasoning and provider-native blocks survive the turn and the next request.

#[tokio::test]
async fn signed_reasoning_is_kept_in_the_assistant_message() {
    let dir = tempdir().unwrap();
    let token = ProviderToken {
        protocol: "anthropic".into(),
        value: "sig-abc".into(),
        item_id: None,
    };
    let kernel = scripted_kernel(
        dir.path(),
        vec![vec![
            ProviderDelta::ThinkingDelta("weighing options".into()),
            ProviderDelta::ReasoningSignature {
                token: token.clone(),
                redacted: false,
                attaches_to_thinking: true,
            },
            ProviderDelta::TextDelta("done".into()),
            ProviderDelta::OpaqueBlock {
                provider: "anthropic".into(),
                item: json!({ "type": "server_tool_use", "id": "srv_1" }),
            },
            ProviderDelta::Done(FinishReason::Stop),
        ]],
    );
    let session = kernel.create_session("sig".into()).await.unwrap();
    kernel
        .submit_turn(session.id, "hi".into(), CancellationToken::new(), None)
        .await
        .unwrap();
    let events = kernel.load_events(session.id).await.unwrap();
    let message = events
        .iter()
        .find_map(|e| match &e.kind {
            EventKind::AssistantMessage { message, .. } => Some(message.clone()),
            _ => None,
        })
        .expect("assistant message");
    assert!(message.content.iter().any(|b| matches!(
        b,
        ContentBlock::SignedThinking { text, signature, redacted: false, summary }
            if text == "weighing options" && *signature == token && summary.is_empty()
    )));
    assert!(message.content.iter().any(|b| matches!(
        b,
        ContentBlock::ProviderBlock { provider, .. } if provider == "anthropic"
    )));
    // The signed text is not also kept as unsigned thinking.
    assert!(
        !message
            .content
            .iter()
            .any(|b| matches!(b, ContentBlock::Thinking { .. }))
    );
}

#[test]
fn connectllm_requests_replay_signatures_compaction_and_opaque_blocks() {
    use connectllm::core::ContentBlock as Wire;
    let token = |value: &str, item: Option<&str>| ProviderToken {
        protocol: "gemini".into(),
        value: value.into(),
        item_id: item.map(Into::into),
    };
    let req = ProviderRequest {
        model: "m".into(),
        cached_system_prefix: String::new(),
        messages: vec![Message {
            role: Role::Assistant,
            trust: TrustLevel::TrustedSystem,
            content: vec![
                ContentBlock::SignedThinking {
                    text: "ponder".into(),
                    signature: token("sig-1", Some("rs_9")),
                    redacted: false,
                    summary: Vec::new(),
                },
                ContentBlock::SignedThinking {
                    text: String::new(),
                    signature: token("opaque", None),
                    redacted: true,
                    summary: Vec::new(),
                },
                ContentBlock::Compaction {
                    token: token("compacted", None),
                },
                ContentBlock::ProviderBlock {
                    provider: "gemini".into(),
                    item: json!({ "k": 1 }),
                },
                ContentBlock::text("ok"),
            ],
        }],
        tools: Vec::new(),
        max_tokens: 64,
        cache_affinity_key: None,
        image_blobs: BTreeMap::new(),
        response_schema: None,
    };
    let chat = epicradle_runtime::build_connectllm_chat_request(&req);
    let blocks = &chat.messages[0].content;
    let Wire::Reasoning(first) = &blocks[0] else {
        panic!("expected reasoning: {blocks:?}")
    };
    assert_eq!(first.text.as_deref(), Some("ponder"));
    let sig = first
        .signature
        .as_ref()
        .expect("signature must be replayed");
    assert_eq!(
        (sig.value.as_str(), sig.item_id.as_deref()),
        ("sig-1", Some("rs_9"))
    );
    let Wire::Reasoning(redacted) = &blocks[1] else {
        panic!("expected redacted reasoning")
    };
    assert!(redacted.redacted && redacted.text.is_none());
    assert!(matches!(&blocks[2], Wire::Compaction { token } if token.value == "compacted"));
    assert!(matches!(&blocks[3], Wire::Opaque { provider, .. } if provider == "gemini"));
}

// Standalone providers.

fn user_with_image(hash: &epicradle_types::BlobHash) -> Message {
    Message {
        role: Role::User,
        trust: TrustLevel::TrustedUser,
        content: vec![
            ContentBlock::text("what is this"),
            ContentBlock::ImageRef {
                blob_hash: hash.clone(),
                mime_type: "image/png".into(),
                alt: "shot.png".into(),
            },
        ],
    }
}

#[test]
fn standalone_providers_send_images_instead_of_dropping_them() {
    let dir = tempdir().unwrap();
    let cas = CasStore::open(dir.path().join(".cas")).unwrap();
    let hash = cas.put(b"\x89PNG-bytes").unwrap();
    let mut blobs = BTreeMap::new();
    blobs.insert(hash.clone(), b"\x89PNG-bytes".to_vec());
    let req = ProviderRequest {
        model: "m".into(),
        cached_system_prefix: "sys".into(),
        messages: vec![user_with_image(&hash)],
        tools: Vec::new(),
        max_tokens: 64,
        cache_affinity_key: None,
        image_blobs: blobs,
        response_schema: None,
    };
    let b64 = "iVBORy1ieXRlcw==";
    let anthropic = epicradle_runtime::build_anthropic_request_body(&req);
    assert_eq!(anthropic["messages"][0]["content"][1]["type"], "image");
    assert_eq!(
        anthropic["messages"][0]["content"][1]["source"]["data"],
        b64
    );
    let openai = epicradle_runtime::build_openai_request_body(&req);
    assert_eq!(
        openai["messages"][1]["content"][1]["image_url"]["url"],
        format!("data:image/png;base64,{b64}")
    );
    let gemini = epicradle_runtime::build_gemini_request_body(&req);
    assert_eq!(gemini["contents"][0]["parts"][1]["inlineData"]["data"], b64);

    // An image whose bytes are gone is named, not silently dropped.
    let mut gone = req;
    gone.image_blobs.clear();
    let anthropic = epicradle_runtime::build_anthropic_request_body(&gone);
    assert!(
        anthropic["messages"][0]["content"][1]["text"]
            .as_str()
            .unwrap()
            .contains("Missing image")
    );
}

#[test]
fn retry_after_accepts_http_dates() {
    let in_30s = jiff::Timestamp::now()
        .checked_add(jiff::SignedDuration::from_secs(30))
        .unwrap();
    let date = jiff::fmt::rfc2822::to_string(&in_30s.in_tz("UTC").unwrap())
        .unwrap()
        .replace("+0000", "GMT");
    let wait = epicradle_runtime::retry_delay_for(0, Some(&date));
    assert!(
        (Duration::from_secs(25)..=Duration::from_secs(31)).contains(&wait),
        "{date} -> {wait:?}"
    );
    // A date in the past means retry right away (the one-second floor).
    assert_eq!(
        epicradle_runtime::retry_delay_for(0, Some("Wed, 21 Oct 2015 07:28:00 GMT")),
        Duration::from_secs(1)
    );
}

/// Serves `body` once as an SSE response, then closes the connection.
async fn serve_sse_once(body: String) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 64 * 1024];
        let _ = sock.read(&mut buf).await;
        let head = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        );
        let _ = sock.write_all(head.as_bytes()).await;
        let _ = sock.write_all(body.as_bytes()).await;
        let _ = sock.shutdown().await;
    });
    addr
}

fn plain_request() -> ProviderRequest {
    ProviderRequest {
        model: "gpt-test".into(),
        cached_system_prefix: String::new(),
        messages: vec![Message::text(Role::User, TrustLevel::TrustedUser, "hi")],
        tools: Vec::new(),
        max_tokens: 64,
        cache_affinity_key: None,
        image_blobs: BTreeMap::new(),
        response_schema: None,
    }
}

async fn collect(provider: &dyn LlmProvider) -> Vec<Result<ProviderDelta, RuntimeError>> {
    use futures::StreamExt;
    let mut stream = provider.stream_turn(plain_request()).await.unwrap();
    let mut out = Vec::new();
    while let Some(item) = stream.next().await {
        out.push(item);
    }
    out
}

#[tokio::test]
async fn openai_compat_keeps_parallel_calls_that_reuse_an_index() {
    let chunks = [
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_a","function":{"name":"read_file","arguments":"{\"path\":\"a\"}"}}]}}]}),
        // A second call that wrongly reuses index 0.
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_b","function":{"name":"read_file","arguments":"{\"path\":\"b\"}"}}]}}]}),
        // And a third that has no index at all.
        json!({"choices":[{"delta":{"tool_calls":[{"id":"call_c","function":{"name":"list_dir","arguments":"{}"}}]}}]}),
        json!({"choices":[{"finish_reason":"tool_calls","delta":{}}]}),
    ];
    let body: String = chunks
        .iter()
        .map(|c| format!("data: {c}\n\n"))
        .chain(["data: [DONE]\n\n".to_owned()])
        .collect();
    let addr = serve_sse_once(body).await;
    let provider =
        epicradle_runtime::OpenAiCompatProvider::new("k", format!("http://{addr}/v1"), "gpt-test");
    let calls: Vec<_> = collect(&provider)
        .await
        .into_iter()
        .filter_map(|d| match d.unwrap() {
            ProviderDelta::ToolUse(call) => Some(call),
            _ => None,
        })
        .collect();
    let summary: Vec<_> = calls
        .iter()
        .map(|c| {
            (
                c.provider_call_id.clone().unwrap(),
                c.name.clone(),
                c.arguments.clone(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            ("call_a".into(), "read_file".into(), json!({"path":"a"})),
            ("call_b".into(), "read_file".into(), json!({"path":"b"})),
            ("call_c".into(), "list_dir".into(), json!({})),
        ]
    );
}

#[tokio::test]
async fn usage_seen_before_a_stream_failure_is_still_reported() {
    // Usage arrives, then the stream ends without a finish reason or [DONE].
    let body = format!(
        "data: {}\n\n",
        json!({"choices":[{"delta":{"content":"par"}}],"usage":{"prompt_tokens":50,"completion_tokens":7}})
    );
    let addr = serve_sse_once(body).await;
    let provider =
        epicradle_runtime::OpenAiCompatProvider::new("k", format!("http://{addr}/v1"), "gpt-test");
    let items = collect(&provider).await;
    let usage_at = items
        .iter()
        .position(|i| matches!(i, Ok(ProviderDelta::Usage(u)) if u.input_tokens == 50 && u.output_tokens == 7))
        .expect("usage must be reported before the failure");
    let err_at = items
        .iter()
        .position(Result::is_err)
        .expect("the stream must fail");
    assert!(usage_at < err_at);
}

#[tokio::test]
async fn malformed_events_are_counted_in_the_end_of_stream_error() {
    let body =
        "data: {not json\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n\n".to_owned();
    let addr = serve_sse_once(body).await;
    let provider =
        epicradle_runtime::OpenAiCompatProvider::new("k", format!("http://{addr}/v1"), "gpt-test");
    let items = collect(&provider).await;
    let err = items.into_iter().find_map(Result::err).expect("an error");
    assert!(err.to_string().contains("1 malformed event"), "{err}");
}
