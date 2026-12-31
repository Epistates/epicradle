//! The handoff file follows a chat without anyone asking, and a new chat can pick it up with
//! the checklist intact.

use std::sync::Arc;

use epicradle_harness::load_workspace_harness;
use epicradle_runtime::handoff::{Handoff, chat_handoff_path, handoff_path, list_handoffs};
use epicradle_runtime::{
    ApprovalMode, KernelConfig, KernelService, LocalKernel, MockProvider, ProviderDelta,
    ToolRegistry,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::{
    BudgetLimits, ChecklistItem, ChecklistStatus, EventKind, FinishReason, ToolCall, ToolCallId,
};
use serde_json::json;
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

fn kernel(ws: &std::path::Path, script: Vec<Vec<ProviderDelta>>) -> LocalKernel {
    let provider: Arc<dyn epicradle_runtime::LlmProvider> =
        Arc::new(MockProvider::scripted(script));
    LocalKernel::new(
        KernelConfig {
            workspace: ws.to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AutoApproveAll,
            max_tokens: 2048,
        },
        EventStore::open_in_memory().unwrap(),
        CasStore::open(ws.join(".cas")).unwrap(),
        provider,
        ToolRegistry::with_builtins(),
        load_workspace_harness(ws).unwrap(),
    )
}

fn call(tool: &str, args: serde_json::Value) -> Vec<ProviderDelta> {
    vec![
        ProviderDelta::ToolUse(ToolCall::new(ToolCallId::new(), tool, args)),
        ProviderDelta::Done(FinishReason::ToolUse),
    ]
}

fn stop() -> Vec<ProviderDelta> {
    vec![
        ProviderDelta::TextDelta("ok".into()),
        ProviderDelta::Done(FinishReason::Stop),
    ]
}

fn item(text: &str, status: ChecklistStatus) -> ChecklistItem {
    ChecklistItem {
        text: text.into(),
        status,
    }
}

#[tokio::test]
async fn a_checklist_change_reaches_the_file_before_the_turn_ends() {
    let ws = tempdir().unwrap();
    // The second step reads the handoff while the turn is still running: what a crash right
    // after the checklist update would have left behind.
    let k = kernel(
        ws.path(),
        vec![
            call(
                "update_checklist",
                json!({ "items": [
                    { "text": "write it", "status": "done" },
                    { "text": "test it", "status": "in_progress" },
                ] }),
            ),
            call(
                "read_file",
                json!({ "path": ".epicradle/state/handoff.md" }),
            ),
            stop(),
        ],
    );
    let session = k.create_session("hand".into()).await.unwrap().id;
    k.submit_turn(
        session,
        "build the thing".into(),
        CancellationToken::new(),
        None,
    )
    .await
    .unwrap();

    let events = k.load_events(session).await.unwrap();
    let read = events
        .iter()
        .find_map(|e| match &e.kind {
            EventKind::ToolCallCompleted {
                tool_name, output, ..
            } if tool_name == "read_file" => Some(output.clone()),
            _ => None,
        })
        .expect("the model read the file");
    assert!(!read.is_error, "{}", read.content);
    assert!(read.content.contains("- [>] test it"), "{}", read.content);
    assert!(read.content.contains("build the thing"), "{}", read.content);
}

#[tokio::test]
async fn a_new_chat_picks_the_handoff_up_with_the_same_checklist() {
    let ws = tempdir().unwrap();
    let first = kernel(
        ws.path(),
        vec![
            call(
                "update_checklist",
                json!({ "items": [
                    { "text": "write it", "status": "done" },
                    { "text": "test it", "status": "pending" },
                ] }),
            ),
            stop(),
        ],
    );
    let old = first.create_session("old".into()).await.unwrap().id;
    first
        .submit_turn(
            old,
            "build the thing".into(),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    // The end of the turn wrote it. `write_handoff` (the /handoff command) rewrites it on demand.
    assert!(handoff_path(ws.path()).exists());
    let written = first.write_handoff(old).await.unwrap();
    assert!(
        written.ends_with(&format!(".epicradle/state/handoffs/{old}.md")),
        "{written}"
    );

    // Another chat, even in a new process, restores it.
    let second = kernel(ws.path(), vec![stop()]);
    let fresh = second.create_session("fresh".into()).await.unwrap().id;
    // A chat with nothing in it writes no handoff, and the old one stays as it was.
    let err = second.write_handoff(fresh).await.unwrap_err().to_string();
    assert!(err.contains("Nothing to hand over"), "{err}");
    assert!(!chat_handoff_path(ws.path(), &fresh.to_string()).exists());
    let listing = second.list_handoffs(fresh).await.unwrap();
    assert!(
        listing.contains("1. ") && listing.contains("build the thing"),
        "{listing}"
    );
    let err = second
        .restore_handoff(fresh, Some(2))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("no handoff number 2"), "{err}");
    let prompt = second.restore_handoff(fresh, None).await.unwrap();
    assert!(prompt.contains("build the thing"), "{prompt}");
    assert!(prompt.contains("- [ ] test it"), "{prompt}");

    let restored = second
        .load_events(fresh)
        .await
        .unwrap()
        .into_iter()
        .find_map(|e| match e.kind {
            EventKind::ChecklistUpdated { items, .. } => Some(items),
            _ => None,
        })
        .expect("the checklist was restored");
    assert_eq!(
        restored,
        [
            item("write it", ChecklistStatus::Done),
            item("test it", ChecklistStatus::Pending)
        ]
    );

    // Sending the handoff as the first message makes the new chat's own handoff: it says which
    // chat it continues, keeps the goal, and leaves the old chat's file alone.
    second
        .submit_turn(fresh, prompt, CancellationToken::new(), None)
        .await
        .unwrap();
    let own = std::fs::read_to_string(chat_handoff_path(ws.path(), &fresh.to_string())).unwrap();
    let own = Handoff::parse(&own).unwrap();
    assert_eq!(own.checklist, restored);
    assert_eq!(own.continues.as_deref(), Some(old.to_string().as_str()));
    assert_eq!(own.goal, "build the thing");
    let all = list_handoffs(ws.path());
    assert_eq!(all.len(), 2, "one file per chat: {all:?}");
    // A chat never picks up its own handoff, but the first one can pick up the second's.
    let back = first.restore_handoff(old, None).await.unwrap();
    assert!(
        back.contains("carries on from the handoff of chat"),
        "{back}"
    );
    let copy = std::fs::read_to_string(handoff_path(ws.path())).unwrap();
    assert!(Handoff::parse(&copy).is_some());
}

#[tokio::test]
async fn picking_up_with_no_handoff_says_so() {
    let ws = tempdir().unwrap();
    let k = kernel(ws.path(), vec![stop()]);
    let session = k.create_session("none".into()).await.unwrap().id;
    let err = k
        .restore_handoff(session, None)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("No handoff to pick up"), "{err}");
}

async fn results(
    k: &LocalKernel,
    id: epicradle_types::SessionId,
) -> Vec<epicradle_types::ToolOutput> {
    k.load_events(id)
        .await
        .unwrap()
        .into_iter()
        .filter_map(|event| match event.kind {
            EventKind::ToolCallCompleted { output, .. } => Some(output),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn agent_handoff_writes_the_native_file_before_the_turn_ends() {
    let ws = tempdir().unwrap();
    let k = kernel(
        ws.path(),
        vec![
            call("handoff", json!({})),
            call("read_file", json!({"path":".epicradle/state/handoff.md"})),
            stop(),
        ],
    );
    let id = k.create_session("current".into()).await.unwrap().id;
    k.set_approval_mode(ApprovalMode::AskAllMutating);
    let (tx, mut rx) = tokio::sync::mpsc::channel::<epicradle_runtime::ApprovalRequest>(1);
    let approve = async {
        let req = rx.recv().await.unwrap();
        assert_eq!(req.tool_name, "handoff");
        assert_eq!(req.risk, epicradle_types::RiskLevel::Medium);
        assert!(req.detail.unwrap().contains(".epicradle/state/handoffs"));
        req.reply
            .send(epicradle_types::ApprovalDecision::AllowOnce)
            .unwrap();
    };
    let turn = k.submit_turn(
        id,
        "prepare a fresh chat".into(),
        CancellationToken::new(),
        Some(tx),
    );
    let (result, ()) = tokio::join!(turn, approve);
    result.unwrap();
    let outputs = results(&k, id).await;
    assert_eq!(outputs.len(), 2);
    assert!(!outputs[0].is_error, "{}", outputs[0].content);
    let receipt: serde_json::Value = serde_json::from_str(&outputs[0].content).unwrap();
    assert_eq!(receipt["session_id"], json!(id));
    assert_eq!(
        receipt["path"],
        format!(".epicradle/state/handoffs/{id}.md")
    );
    assert!(outputs[1].content.contains("prepare a fresh chat"));
    assert!(outputs[1].content.contains("A turn was still running"));
    let new_id = k.create_session("next".into()).await.unwrap().id;
    let prompt = k.restore_handoff(new_id, None).await.unwrap();
    assert!(prompt.contains("prepare a fresh chat"));
    assert!(!prompt.contains("A turn was still running"));
}

#[tokio::test]
async fn session_inspection_is_read_only_and_handoff_cannot_be_redirected() {
    let ws = tempdir().unwrap();
    let k = kernel(
        ws.path(),
        vec![
            call(
                "update_checklist",
                json!({"items":[{"text":"verify", "status":"pending"}]}),
            ),
            call("session_inspect", json!({"view":"checklist"})),
            call("session_inspect", json!({"view":"meter"})),
            call("session_inspect", json!({"view":"checkpoints"})),
            call(
                "session_inspect",
                json!({"view":"meter", "session_id":"other"}),
            ),
            call("session_inspect", json!({"view":"rewind"})),
            call("handoff", json!({"path":"elsewhere"})),
            call("handoff", json!({})),
            stop(),
        ],
    );
    let id = k.create_session("plan".into()).await.unwrap().id;
    k.set_approval_mode(ApprovalMode::ReadOnlyPlan);
    k.submit_turn(id, "plan".into(), CancellationToken::new(), None)
        .await
        .unwrap();
    let outputs = results(&k, id).await;
    assert_eq!(outputs.len(), 8);
    let parse =
        |idx: usize| serde_json::from_str::<serde_json::Value>(&outputs[idx].content).unwrap();
    assert_eq!(parse(1)["items"][0]["text"], "verify");
    assert!(parse(2)["context_window"].is_number());
    assert!(parse(3)["checkpoints"].is_array());
    assert!(outputs[4..].iter().all(|o| o.is_error));
    assert!(outputs[4].content.contains("accepts only view"));
    assert!(outputs[6].content.contains("accepts no arguments"));
    assert!(
        outputs[7].content.contains("Plan mode"),
        "{}",
        outputs[7].content
    );
    assert!(!ws.path().join("elsewhere").exists());
}

#[tokio::test]
async fn xray_reports_token_buckets_and_headroom_for_this_session() {
    let ws = tempdir().unwrap();
    std::fs::write(ws.path().join("sample.txt"), "example text\n".repeat(100)).unwrap();
    let k = kernel(
        ws.path(),
        vec![
            call("session_inspect", json!({"view":"xray"})),
            call("read_file", json!({"path":"sample.txt"})),
            call("session_inspect", json!({"view":"xray"})),
            call(
                "session_inspect",
                json!({"view":"xray", "session_id":"other"}),
            ),
            stop(),
        ],
    );
    let id = k.create_session("xray".into()).await.unwrap().id;
    k.set_approval_mode(ApprovalMode::ReadOnlyPlan);
    k.submit_turn(id, "inspect context".into(), CancellationToken::new(), None)
        .await
        .unwrap();
    let outputs = results(&k, id).await;
    assert_eq!(outputs.len(), 4);
    assert!(!outputs[1].is_error);
    let counts = |idx: usize| {
        let value: serde_json::Value = serde_json::from_str(&outputs[idx].content).unwrap();
        assert_eq!(value.as_object().unwrap().len(), 2);
        let pressure = &value["pressure"];
        assert_eq!(pressure.as_object().unwrap().len(), 4);
        let window = pressure["context_window"].as_u64().unwrap();
        let calibrated = pressure["calibrated_tokens"].as_u64().unwrap();
        assert_eq!(pressure["compact_threshold"], window * 9 / 10);
        assert_eq!(pressure["headroom_tokens"], window * 9 / 10 - calibrated);
        let tokens = &value["estimated_tokens"];
        assert!(calibrated >= tokens["total"].as_u64().unwrap());
        assert_eq!(tokens.as_object().unwrap().len(), 5);
        let count = |key: &str| tokens[key].as_u64().unwrap();
        let fixed = count("system_and_framing") + count("tool_schemas");
        assert!(count("tool_schemas") > 0 && count("other_messages") > 0);
        assert_eq!(
            count("total"),
            fixed + count("tool_results") + count("other_messages")
        );
        (fixed, count("tool_results"))
    };
    let before = counts(0);
    let after = counts(2);
    assert_eq!(before.0, after.0);
    assert!(after.1 > before.1 + 100);
    assert!(outputs[3].is_error && outputs[3].content.contains("accepts only view"));
}

#[tokio::test]
async fn a_child_cannot_replace_the_latest_handoff_even_if_it_calls_the_tool() {
    let ws = tempdir().unwrap();
    let k = kernel(ws.path(), vec![stop(), call("handoff", json!({})), stop()]);
    let parent = k.create_session("parent".into()).await.unwrap().id;
    k.submit_turn(parent, "parent goal".into(), CancellationToken::new(), None)
        .await
        .unwrap();
    let before = std::fs::read(handoff_path(ws.path())).unwrap();
    let child = k.fork_session(parent, 1).await.unwrap().id;
    k.submit_turn(child, "child goal".into(), CancellationToken::new(), None)
        .await
        .unwrap();
    let outputs = results(&k, child).await;
    assert!(outputs.last().unwrap().content.contains("top-level chat"));
    assert_eq!(std::fs::read(handoff_path(ws.path())).unwrap(), before);
}

#[tokio::test]
async fn standalone_workers_can_inspect_but_cannot_publish_a_handoff() {
    let ws = tempdir().unwrap();
    let k = kernel(
        ws.path(),
        vec![
            call("session_inspect", json!({"view":"checkpoints"})),
            call("handoff", json!({})),
            stop(),
        ],
    );
    let id = k
        .create_worker_session(
            "worker".into(),
            "mock".into(),
            epicradle_types::ModelClassConfig::default(),
            epicradle_types::AgentClass::Lite,
        )
        .await
        .unwrap()
        .id;
    for i in 0..11 {
        k.capture_session_checkpoint(id, format!("test-{i}"))
            .await
            .unwrap();
    }
    k.submit_turn(id, "inspect".into(), CancellationToken::new(), None)
        .await
        .unwrap();
    let outputs = results(&k, id).await;
    let summary: serde_json::Value = serde_json::from_str(&outputs[0].content).unwrap();
    let expected = k.list_checkpoints(id).await.unwrap();
    assert_eq!(summary["total"], expected.len());
    let recent = summary["checkpoints"].as_array().unwrap();
    assert_eq!(recent.len(), 10);
    for (row, cp) in recent.iter().zip(expected) {
        assert_eq!(row["checkpoint_id"], cp.checkpoint_id);
        assert!(row.get("kind").is_none());
    }
    assert!(outputs[1].content.contains("top-level chat"));
    assert!(!handoff_path(ws.path()).exists());
}
