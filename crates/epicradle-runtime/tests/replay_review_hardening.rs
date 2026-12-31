//! Review fixes: secrets in tool arguments stay out of stored events, and a replayed partial
//! turn never sends an empty assistant message.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::sync::Arc;

use connectllm::core::Role as ConnectRole;
use epicradle_harness::load_workspace_harness;
use epicradle_runtime::{
    ApprovalMode, KernelConfig, KernelService, LocalKernel, MockProvider, ProviderDelta,
    ProviderRequest, ToolRegistry, build_connectllm_chat_request,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::{
    BudgetLimits, ContentBlock, EventKind, FinishReason, Message, ProviderToken, Role, ToolCall,
    ToolCallId, TrustLevel,
};
use serde_json::json;
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

const SECRET: &str = "whsec-PLAINTEXT-must-not-be-stored-7781";

fn scripted_kernel(dir: &std::path::Path, turns: Vec<Vec<ProviderDelta>>) -> Arc<LocalKernel> {
    Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: dir.to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AutoApproveAll,
            max_tokens: 2048,
        },
        EventStore::open_in_memory().unwrap(),
        CasStore::open(dir.join(".cas")).unwrap(),
        Arc::new(MockProvider::scripted(turns)),
        ToolRegistry::with_builtins().with_bot_tools(),
        load_workspace_harness(dir).unwrap(),
    ))
}

#[tokio::test]
async fn a_secret_tool_argument_is_not_stored_or_broadcast() {
    let dir = tempdir().unwrap();
    let call = ToolCallId::new();
    let kernel = scripted_kernel(
        dir.path(),
        vec![
            vec![
                ProviderDelta::ToolUse(ToolCall::new(
                    call,
                    "schedule_create",
                    json!({
                        "slug": "hook",
                        "title": "Hook",
                        "trigger_type": "webhook",
                        "webhook_source": "github",
                        "webhook_secret": SECRET,
                        "prompt_template": "go",
                    }),
                )),
                ProviderDelta::Done(FinishReason::ToolUse),
            ],
            vec![
                ProviderDelta::TextDelta("done".into()),
                ProviderDelta::Done(FinishReason::Stop),
            ],
        ],
    );
    kernel.set_workspace_trusted(true).unwrap();
    let session = kernel.create_session("secret".into()).await.unwrap();
    kernel
        .submit_turn(session.id, "go".into(), CancellationToken::new(), None)
        .await
        .unwrap();

    let events = kernel.load_events(session.id).await.unwrap();
    let dump = serde_json::to_string(&events).unwrap();
    for event in &events {
        let text = serde_json::to_string(event).unwrap();
        assert!(
            !text.contains(SECRET),
            "plaintext secret in stored event: {text}"
        );
    }
    assert!(!dump.contains(SECRET));
    let requested = events
        .iter()
        .find_map(|e| match &e.kind {
            EventKind::ToolCallRequested { call, .. } => Some(call.clone()),
            _ => None,
        })
        .expect("a tool call was requested");
    assert_eq!(requested.arguments["webhook_secret"], "[redacted]");
    assert_eq!(requested.arguments["slug"], "hook", "other arguments stay");
    let used = events.iter().any(|e| match &e.kind {
        EventKind::AssistantMessage { message, .. } => message.content.iter().any(|b| {
            matches!(b, ContentBlock::ToolUse { call } if call.arguments["webhook_secret"] == "[redacted]")
        }),
        _ => false,
    });
    assert!(used, "the stored assistant message carries the placeholder");
}

fn request(messages: Vec<Message>) -> ProviderRequest {
    ProviderRequest {
        model: "claude-sonnet-4-5".into(),
        cached_system_prefix: String::new(),
        messages,
        tools: Vec::new(),
        max_tokens: 1024,
        cache_affinity_key: None,
        image_blobs: BTreeMap::new(),
        response_schema: None,
    }
}

fn assistant(content: Vec<ContentBlock>) -> Message {
    Message {
        role: Role::Assistant,
        trust: TrustLevel::TrustedSystem,
        content,
    }
}

#[test]
fn a_partial_turn_with_only_unsigned_thinking_is_not_replayed_as_an_assistant_message() {
    // The stream failed after a thinking delta and before its signature.
    let user = |t: &str| Message::text(Role::User, TrustLevel::TrustedUser, t);
    let chat = build_connectllm_chat_request(&request(vec![
        user("first"),
        assistant(vec![ContentBlock::Thinking {
            text: "half a thought".into(),
        }]),
        user("go on"),
    ]));
    assert!(
        chat.messages
            .iter()
            .all(|m| !matches!(m.role, ConnectRole::Assistant)),
        "an assistant message with only unsigned reasoning must be skipped"
    );

    // Anything that carries an answer or a signature still goes out.
    let chat = build_connectllm_chat_request(&request(vec![
        user("first"),
        assistant(vec![
            ContentBlock::Thinking {
                text: "half a thought".into(),
            },
            ContentBlock::text("partial answer"),
        ]),
        assistant(vec![ContentBlock::SignedThinking {
            text: "signed".into(),
            signature: ProviderToken {
                protocol: "anthropic".into(),
                value: "sig".into(),
                item_id: None,
            },
            redacted: false,
            summary: Vec::new(),
        }]),
    ]));
    let assistants = chat
        .messages
        .iter()
        .filter(|m| matches!(m.role, ConnectRole::Assistant))
        .count();
    assert_eq!(assistants, 2);
}
