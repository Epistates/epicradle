#![allow(clippy::disallowed_methods)] // tests may spawn helper programs directly
//! Standing approvals can be listed and revoked.

use std::sync::Arc;

use epicradle_harness::load_workspace_harness;
use epicradle_runtime::{
    ApprovalGrant, ApprovalMode, ApprovalRequest, KernelConfig, KernelService, LocalKernel,
    MockProvider, ProviderDelta, ToolRegistry,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::{ApprovalDecision, BudgetLimits, FinishReason, ToolCall, ToolCallId};
use serde_json::json;
use tempfile::tempdir;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

fn shell_turn(command: &str) -> Vec<Vec<ProviderDelta>> {
    vec![
        vec![
            ProviderDelta::ToolUse(ToolCall::new(
                ToolCallId::new(),
                "shell",
                json!({ "command": command }),
            )),
            ProviderDelta::Done(FinishReason::ToolUse),
        ],
        vec![
            ProviderDelta::TextDelta("done".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ],
    ]
}

async fn run_with_decision(
    command: &str,
    decision: ApprovalDecision,
) -> (LocalKernel, epicradle_types::SessionId, tempfile::TempDir) {
    let dir = tempdir().unwrap();
    let ws = dir.path();
    let cas = CasStore::open(ws.join(".cas")).unwrap();
    let harness = load_workspace_harness(ws).unwrap();
    let provider: Arc<dyn epicradle_runtime::LlmProvider> =
        Arc::new(MockProvider::scripted(shell_turn(command)));
    let kernel = LocalKernel::new(
        KernelConfig {
            workspace: ws.to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AskAllMutating,
            max_tokens: 1024,
        },
        EventStore::open_in_memory().unwrap(),
        cas,
        provider,
        ToolRegistry::with_builtins(),
        harness,
    );
    let session = kernel.create_session("grants".into()).await.unwrap();
    let (tx, mut rx) = mpsc::channel::<ApprovalRequest>(4);
    tokio::spawn(async move {
        while let Some(req) = rx.recv().await {
            let _ = req.reply.send(decision);
        }
    });
    kernel
        .submit_turn(session.id, "go".into(), CancellationToken::new(), Some(tx))
        .await
        .unwrap();
    (kernel, session.id, dir)
}

#[tokio::test]
async fn a_session_wide_allow_is_listed_and_can_be_revoked() {
    let (kernel, sid, _dir) = run_with_decision("printf one", ApprovalDecision::AllowSession).await;
    let grants = kernel.approval_grants(sid).await.unwrap();
    let all_shell = ApprovalGrant::Tool {
        tool: "shell".into(),
    };
    assert_eq!(grants, vec![all_shell.clone()]);
    assert!(
        kernel
            .revoke_approval_grant(sid, all_shell.clone())
            .await
            .unwrap()
    );
    assert_eq!(kernel.approval_grants(sid).await.unwrap(), vec![]);
    assert!(!kernel.revoke_approval_grant(sid, all_shell).await.unwrap());
}

#[tokio::test]
async fn a_prefix_allow_is_listed_and_can_be_revoked() {
    let (kernel, sid, _dir) = run_with_decision("printf one", ApprovalDecision::AllowPrefix).await;
    let grants = kernel.approval_grants(sid).await.unwrap();
    let prefix = ApprovalGrant::Prefix {
        tool: "shell".into(),
        prefix: "printf".into(),
    };
    assert_eq!(grants, vec![prefix.clone()]);
    assert!(kernel.revoke_approval_grant(sid, prefix).await.unwrap());
    assert_eq!(kernel.approval_grants(sid).await.unwrap(), vec![]);
}

#[tokio::test]
async fn one_file_can_be_rewound_without_touching_a_newer_edit() {
    let dir = tempdir().unwrap();
    let ws = dir.path();
    std::fs::write(ws.join("a.txt"), "a0\n").unwrap();
    std::fs::write(ws.join("b.txt"), "b0\n").unwrap();
    let cas = CasStore::open(ws.join(".cas")).unwrap();
    let harness = load_workspace_harness(ws).unwrap();
    let edit = |path: &str, content: &str| {
        vec![
            ProviderDelta::ToolUse(ToolCall::new(
                ToolCallId::new(),
                "write_file",
                json!({ "path": path, "content": content }),
            )),
            ProviderDelta::Done(FinishReason::ToolUse),
        ]
    };
    let provider: Arc<dyn epicradle_runtime::LlmProvider> = Arc::new(MockProvider::scripted(vec![
        edit("a.txt", "a1\n"),
        edit("b.txt", "b1\n"),
        vec![
            ProviderDelta::TextDelta("done".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ],
    ]));
    let kernel = LocalKernel::new(
        KernelConfig {
            workspace: ws.to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AutoApproveAll,
            max_tokens: 512,
        },
        EventStore::open_in_memory().unwrap(),
        cas,
        provider,
        ToolRegistry::with_builtins(),
        harness,
    );
    kernel.set_workspace_trusted(true).unwrap();
    let session = kernel.create_session("one file".into()).await.unwrap();
    kernel
        .submit_turn(
            session.id,
            "edit both".into(),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();

    // The older edit (a.txt) is undone on request; the newer one (b.txt) stays.
    let undone = kernel
        .rewind_file(session.id, "a.txt".into())
        .await
        .unwrap();
    assert_eq!(undone.as_deref(), Some("a.txt"));
    assert_eq!(std::fs::read_to_string(ws.join("a.txt")).unwrap(), "a0\n");
    assert_eq!(std::fs::read_to_string(ws.join("b.txt")).unwrap(), "b1\n");
    // Nothing left to undo for that file.
    assert_eq!(
        kernel
            .rewind_file(session.id, "a.txt".into())
            .await
            .unwrap(),
        None
    );
}
