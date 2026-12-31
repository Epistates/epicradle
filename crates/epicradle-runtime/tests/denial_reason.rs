//! A user who denies a tool call can say why, and the model reads the reason.

use std::sync::Arc;

use epicradle_harness::load_workspace_harness;
use epicradle_runtime::{
    ApprovalAnswer, ApprovalMode, ApprovalRequest, KernelConfig, KernelService, LocalKernel,
    MAX_DENIAL_REASON_CHARS, MockProvider, ProviderDelta, ToolRegistry,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::{
    ApprovalDecision, BudgetLimits, EventKind, FinishReason, ToolCall, ToolCallId,
};
use serde_json::json;
use tempfile::tempdir;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Runs one turn in which the model asks to write a file and `answer` replies to the prompt.
/// Returns the stored events of the session.
async fn denied_write(answer: ApprovalAnswer) -> Vec<EventKind> {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("out.txt"), "original").unwrap();
    let provider: Arc<dyn epicradle_runtime::LlmProvider> = Arc::new(MockProvider::scripted(vec![
        vec![
            ProviderDelta::ToolUse(ToolCall::new(
                ToolCallId::new(),
                "write_file",
                json!({ "path": "out.txt", "content": "blocked" }),
            )),
            ProviderDelta::Done(FinishReason::ToolUse),
        ],
        vec![
            ProviderDelta::TextDelta("Understood.".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ],
    ]));
    let kernel = LocalKernel::new(
        KernelConfig {
            workspace: dir.path().to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AskAllMutating,
            max_tokens: 2048,
        },
        EventStore::open_in_memory().unwrap(),
        CasStore::open(dir.path().join(".cas")).unwrap(),
        provider,
        ToolRegistry::with_builtins(),
        load_workspace_harness(dir.path()).unwrap(),
    );
    let session = kernel.create_session("Denial".into()).await.unwrap();
    let (tx, mut rx) = mpsc::channel::<ApprovalRequest>(4);
    let responder = tokio::spawn(async move {
        let req = rx.recv().await.expect("the write must ask first");
        let _ = req.reply.send_answer(answer);
    });
    kernel
        .submit_turn(
            session.id,
            "Write it".into(),
            CancellationToken::new(),
            Some(tx),
        )
        .await
        .unwrap();
    responder.await.unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("out.txt")).unwrap(),
        "original",
        "a denied write must not happen"
    );
    kernel
        .load_events(session.id)
        .await
        .unwrap()
        .into_iter()
        .map(|event| event.kind)
        .collect()
}

fn denial_output(events: &[EventKind]) -> String {
    events
        .iter()
        .find_map(|kind| match kind {
            EventKind::ToolCallCompleted {
                tool_name, output, ..
            } if tool_name == "write_file" => {
                assert!(output.is_error);
                Some(output.content.clone())
            }
            _ => None,
        })
        .expect("the denied call must still end with a result")
}

/// The reason on each `ApprovalResolved` event, in order. A plain denial has `None`.
fn resolved_reasons(events: &[EventKind]) -> Vec<Option<String>> {
    events
        .iter()
        .filter_map(|kind| match kind {
            EventKind::ApprovalResolved {
                decision, reason, ..
            } => {
                assert_eq!(*decision, ApprovalDecision::Deny);
                Some(reason.clone())
            }
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn the_model_reads_the_reason_the_user_gave_for_a_denial() {
    let events = denied_write(ApprovalAnswer::deny_because(
        "  use the existing helper instead  ",
    ))
    .await;
    let output = denial_output(&events);
    assert!(output.contains("The user declined this step"), "{output}");
    assert!(
        output.contains("use the existing helper instead"),
        "{output}"
    );
    assert_eq!(
        resolved_reasons(&events),
        vec![Some("use the existing helper instead".to_owned())],
        "the reason is kept in the log with the decision"
    );
}

#[tokio::test]
async fn a_denial_without_a_reason_reads_as_before() {
    let events = denied_write(ApprovalDecision::Deny.into()).await;
    let output = denial_output(&events);
    assert!(output.contains("The user declined this step."), "{output}");
    assert!(!output.contains("said why"), "{output}");
    assert_eq!(resolved_reasons(&events), vec![None]);
}

#[tokio::test]
async fn a_blank_reason_is_a_plain_denial() {
    let events = denied_write(ApprovalAnswer::deny_because("   \n ")).await;
    assert!(!denial_output(&events).contains("said why"));
    assert_eq!(resolved_reasons(&events), vec![None]);
}

#[tokio::test]
async fn a_reason_is_cut_to_the_limit() {
    let long = "x".repeat(MAX_DENIAL_REASON_CHARS + 500);
    let events = denied_write(ApprovalAnswer::deny_because(long)).await;
    let reasons = resolved_reasons(&events);
    assert_eq!(reasons.len(), 1);
    assert_eq!(
        reasons[0].as_deref().map(|text| text.chars().count()),
        Some(MAX_DENIAL_REASON_CHARS)
    );
}

#[tokio::test]
async fn a_reason_sent_with_an_allow_is_ignored() {
    // A client that attaches a reason to the wrong decision must not turn it into a denial.
    let answer = ApprovalAnswer {
        decision: ApprovalDecision::AllowOnce,
        reason: Some("ignored".into()),
    };
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("out.txt"), "original").unwrap();
    let provider: Arc<dyn epicradle_runtime::LlmProvider> = Arc::new(MockProvider::scripted(vec![
        vec![
            ProviderDelta::ToolUse(ToolCall::new(
                ToolCallId::new(),
                "write_file",
                json!({ "path": "out.txt", "content": "allowed" }),
            )),
            ProviderDelta::Done(FinishReason::ToolUse),
        ],
        vec![
            ProviderDelta::TextDelta("Done.".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ],
    ]));
    let kernel = LocalKernel::new(
        KernelConfig {
            workspace: dir.path().to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AskAllMutating,
            max_tokens: 2048,
        },
        EventStore::open_in_memory().unwrap(),
        CasStore::open(dir.path().join(".cas")).unwrap(),
        provider,
        ToolRegistry::with_builtins(),
        load_workspace_harness(dir.path()).unwrap(),
    );
    let session = kernel.create_session("Allow".into()).await.unwrap();
    let (tx, mut rx) = mpsc::channel::<ApprovalRequest>(4);
    let responder = tokio::spawn(async move {
        let req = rx.recv().await.unwrap();
        let _ = req.reply.send_answer(answer);
    });
    kernel
        .submit_turn(
            session.id,
            "Write it".into(),
            CancellationToken::new(),
            Some(tx),
        )
        .await
        .unwrap();
    responder.await.unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("out.txt")).unwrap(),
        "allowed"
    );
    let events = kernel.load_events(session.id).await.unwrap();
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        EventKind::ApprovalResolved {
            decision: ApprovalDecision::AllowOnce,
            reason: None,
            ..
        }
    )));
}
