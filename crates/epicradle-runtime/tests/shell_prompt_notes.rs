//! A shell prompt for a chain says which links no prefix can allow, and what is already allowed,
//! so a prompt that offers no prefix is not a puzzle.

use std::sync::{Arc, Mutex};

use epicradle_harness::load_workspace_harness;
use epicradle_runtime::{
    ApprovalMode, ApprovalRequest, KernelConfig, KernelService, LocalKernel, MockProvider,
    ProviderDelta, ToolRegistry,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::{ApprovalDecision, BudgetLimits, FinishReason, ToolCall, ToolCallId};
use serde_json::json;
use tempfile::tempdir;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// What the user was asked: the detail text and the prefix on offer.
type Asked = (String, Option<String>);

/// One turn with the shell `commands` in order. Each prompt is answered "allow the prefix".
async fn run(commands: &[&str]) -> Vec<Asked> {
    let ws = tempdir().unwrap();
    let mut script: Vec<Vec<ProviderDelta>> = commands
        .iter()
        .map(|command| {
            vec![
                ProviderDelta::ToolUse(ToolCall::new(
                    ToolCallId::new(),
                    "shell",
                    json!({ "command": command }),
                )),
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
    let session = kernel.create_session("notes".into()).await.unwrap().id;
    let (tx, mut rx) = mpsc::channel::<ApprovalRequest>(8);
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = asked.clone();
    let responder = tokio::spawn(async move {
        while let Some(req) = rx.recv().await {
            log.lock().unwrap().push((
                req.detail.clone().unwrap_or_default(),
                req.suggested_prefix.clone(),
            ));
            let _ = req.reply.send(ApprovalDecision::AllowPrefix);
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
async fn a_prompt_names_the_links_a_prefix_cannot_allow() {
    let asked = run(&[
        "ls -la; echo exit=$?",
        // `ls` is allowed now. Nothing is left to offer, and the prompt says why it still asks.
        "ls -la; echo exit=$?",
    ])
    .await;
    assert_eq!(asked.len(), 2, "{asked:#?}");

    let (first, offered) = &asked[0];
    assert_eq!(offered.as_deref(), Some("ls"), "{first}");
    assert!(
        first.contains("Choosing a prefix remembers only `ls`, not `echo exit=$?`"),
        "{first}"
    );

    let (second, offered) = &asked[1];
    assert_eq!(offered, &None, "{second}");
    assert!(
        second.contains("Already allowed: `ls`. Still asking because of `echo exit=$?`"),
        "{second}"
    );
}

#[tokio::test]
async fn detected_binaries_are_listed_once_without_builtins() {
    let asked = run(&["export CI=1; ls; ls -la; echo one; echo two"]).await;
    assert_eq!(asked.len(), 1, "{asked:#?}");
    let detail = &asked[0].0;
    assert!(
        detail.contains("Detected binaries: ls, echo\n")
            || detail.ends_with("Detected binaries: ls, echo"),
        "{detail}"
    );
}
