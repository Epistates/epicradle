//! `bg_process` prompts say what the action is and to what, each action is approved on its
//! own, and `list` and `read` never ask.

use std::sync::{Arc, Mutex};

use epicradle_harness::load_workspace_harness;
use epicradle_runtime::{
    ApprovalMode, ApprovalRequest, KernelConfig, KernelService, LocalKernel, MockProvider,
    ProviderDelta, ToolRegistry,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::{ApprovalDecision, BudgetLimits, FinishReason, ToolCall, ToolCallId};
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone)]
struct Asked {
    tool_name: String,
    reason: String,
    intent: Option<String>,
    detail: String,
    suggested_prefix: Option<String>,
}

/// One turn in which the model makes `calls` in order. `start` is answered "allow every call
/// of this action in this chat"; everything else is denied. Returns what the user was asked.
async fn run(calls: Vec<Value>) -> Vec<Asked> {
    run_answering(calls, ApprovalDecision::AllowSession).await
}

/// Like [`run`], with `start_answer` for a `bg_process start` prompt.
async fn run_answering(calls: Vec<Value>, start_answer: ApprovalDecision) -> Vec<Asked> {
    let ws = tempdir().unwrap();
    let mut script: Vec<Vec<ProviderDelta>> = calls
        .into_iter()
        .map(|args| {
            vec![
                ProviderDelta::ToolUse(ToolCall::new(ToolCallId::new(), "bg_process", args)),
                ProviderDelta::Done(FinishReason::ToolUse),
            ]
        })
        .collect();
    script.push(vec![
        ProviderDelta::TextDelta("done".into()),
        ProviderDelta::Done(FinishReason::Stop),
    ]);
    let provider: Arc<dyn epicradle_runtime::LlmProvider> =
        Arc::new(MockProvider::scripted(script));
    let kernel = LocalKernel::new(
        KernelConfig {
            workspace: ws.path().to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AskAllMutating,
            max_tokens: 2048,
        },
        EventStore::open_in_memory().unwrap(),
        CasStore::open(ws.path().join(".cas")).unwrap(),
        provider,
        ToolRegistry::with_builtins(),
        load_workspace_harness(ws.path()).unwrap(),
    );
    let session = kernel.create_session("bg".into()).await.unwrap().id;
    let (tx, mut rx) = mpsc::channel::<ApprovalRequest>(8);
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = asked.clone();
    let responder = tokio::spawn(async move {
        while let Some(req) = rx.recv().await {
            log.lock().unwrap().push(Asked {
                tool_name: req.tool_name.clone(),
                reason: req.reason.clone(),
                intent: req.intent.clone(),
                detail: req.detail.clone().unwrap_or_default(),
                suggested_prefix: req.suggested_prefix.clone(),
            });
            let _ = req.reply.send(if req.tool_name == "bg_process start" {
                start_answer
            } else {
                ApprovalDecision::Deny
            });
        }
    });
    kernel
        .submit_turn(session, "go".into(), CancellationToken::new(), Some(tx))
        .await
        .unwrap();
    responder.await.unwrap();
    asked.lock().unwrap().clone()
}

#[tokio::test]
async fn each_action_is_asked_and_approved_on_its_own() {
    let asked = run(vec![
        json!({ "action": "list" }),
        json!({ "action": "read", "process_id": "proc-nope" }),
        json!({ "action": "start", "command": "sleep 30", "label": "nap", "cwd": "." }),
        // Covered by "allow every `bg_process start` call".
        json!({ "action": "start", "command": "sleep 31" }),
        // Not covered: a different action.
        json!({ "action": "stop", "process_id": "proc-nope" }),
        json!({ "action": "write", "process_id": "proc-nope", "input": "hello\n" }),
        json!({ "action": "list" }),
    ])
    .await;

    let names: Vec<&str> = asked.iter().map(|a| a.tool_name.as_str()).collect();
    assert_eq!(
        names,
        ["bg_process start", "bg_process stop", "bg_process write"],
        "{asked:#?}"
    );

    let start = &asked[0];
    assert_eq!(start.suggested_prefix.as_deref(), Some("sleep"));
    assert!(start.reason.contains("sleep 30"), "{}", start.reason);
    let intent = start.intent.as_deref().unwrap();
    assert!(intent.contains("in the background"), "{intent}");
    assert!(
        start.detail.contains("Command:\nsleep 30"),
        "{}",
        start.detail
    );
    assert!(
        start.detail.contains("Runs in: the workspace root") || start.detail.contains("Runs in: .")
    );
    assert!(start.detail.contains("Label: nap"), "{}", start.detail);
    assert!(
        start.detail.contains("Detected binaries: sleep"),
        "{}",
        start.detail
    );
    assert!(
        !start.detail.contains("No choice to allow"),
        "{}",
        start.detail
    );

    let stop = &asked[1];
    assert!(stop.reason.contains("proc-nope"), "{}", stop.reason);
    assert!(
        stop.detail.contains("not one this chat started"),
        "{}",
        stop.detail
    );

    let write = &asked[2];
    assert!(write.detail.contains("hello"), "{}", write.detail);
    assert!(write.intent.as_deref().unwrap().contains("standard input"));
}

#[tokio::test]
async fn a_start_with_no_prefix_says_why() {
    let asked = run(vec![
        json!({ "action": "start", "command": "echo $? > out.log" }),
    ])
    .await;
    assert_eq!(asked.len(), 1, "{asked:#?}");
    assert_eq!(asked[0].suggested_prefix, None);
    assert!(
        asked[0]
            .detail
            .contains("No choice to allow this kind of command: it writes output to a file"),
        "{}",
        asked[0].detail
    );
    assert!(asked[0].detail.contains("every `bg_process start` call"));
}

#[tokio::test]
async fn a_command_with_an_unapprovable_part_still_lets_the_rest_be_remembered() {
    let asked = run_answering(
        vec![
            json!({ "action": "start", "command": "cargo test > out.log 2>&1" }),
            // The remembered prefix does not approve a command that is not all approvable.
            json!({ "action": "start", "command": "cargo test > again.log" }),
            // But it approves the plain command.
            json!({ "action": "start", "command": "cargo test -p epicradle-web" }),
        ],
        ApprovalDecision::AllowPrefix,
    )
    .await;
    assert_eq!(asked.len(), 2, "{asked:#?}");
    assert_eq!(asked[0].suggested_prefix.as_deref(), Some("cargo test"));
    assert!(
        asked[0].detail.contains("remembers only `cargo test`"),
        "{}",
        asked[0].detail
    );
    assert!(!asked[0].detail.contains("No choice to allow"));
    // Nothing left to remember the second time.
    assert_eq!(asked[1].suggested_prefix, None);
}
