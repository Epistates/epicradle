//! A message the user types while a turn runs is read by the turn between tool calls, and can
//! be taken back until then.

use std::sync::Arc;

use epicradle_harness::load_workspace_harness;
use epicradle_runtime::{
    ApprovalMode, ApprovalRequest, KernelConfig, KernelService, LocalKernel, MockProvider,
    ProviderDelta, ToolRegistry,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::{
    ApprovalDecision, BudgetLimits, EventKind, FinishReason, ModelInputSource, SessionId, ToolCall,
    ToolCallId,
};
use serde_json::json;
use tempfile::tempdir;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// A turn whose first step writes a file (which asks the user) and whose second step ends it.
fn kernel(ws: &std::path::Path) -> Arc<LocalKernel> {
    let provider: Arc<dyn epicradle_runtime::LlmProvider> = Arc::new(MockProvider::scripted(vec![
        vec![
            ProviderDelta::ToolUse(ToolCall::new(
                ToolCallId::new(),
                "write_file",
                json!({ "path": "out.txt", "content": "hi" }),
            )),
            ProviderDelta::Done(FinishReason::ToolUse),
        ],
        vec![
            ProviderDelta::TextDelta("done".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ],
    ]));
    Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: ws.to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AskAllMutating,
            max_tokens: 2048,
        },
        EventStore::open_in_memory().unwrap(),
        CasStore::open(ws.join(".cas")).unwrap(),
        provider,
        ToolRegistry::with_builtins(),
        load_workspace_harness(ws).unwrap(),
    ))
}

/// Runs the turn. While the write waits for approval, `during` runs with the kernel and the
/// session, which is when the user types.
async fn run<F, Fut>(kernel: &Arc<LocalKernel>, session: SessionId, during: F) -> Vec<EventKind>
where
    F: FnOnce(Arc<LocalKernel>, SessionId) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let (tx, mut rx) = mpsc::channel::<ApprovalRequest>(4);
    let k = kernel.clone();
    let responder = tokio::spawn(async move {
        let mut during = Some(during);
        while let Some(req) = rx.recv().await {
            if let Some(during) = during.take() {
                during(k.clone(), session).await;
            }
            let _ = req.reply.send(ApprovalDecision::AllowOnce);
        }
    });
    kernel
        .submit_turn(
            session,
            "write it".into(),
            CancellationToken::new(),
            Some(tx),
        )
        .await
        .unwrap();
    responder.await.unwrap();
    kernel
        .load_events(session)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.kind)
        .collect()
}

fn delivered(events: &[EventKind]) -> Vec<String> {
    events
        .iter()
        .filter_map(|kind| match kind {
            EventKind::ModelInput {
                source: ModelInputSource::QueuedUserMessage,
                message,
                ..
            } => Some(message.joined_text()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_message_typed_during_a_turn_is_read_after_the_tool_call_and_before_the_next_step() {
    let dir = tempdir().unwrap();
    let kernel = kernel(dir.path());
    let session = kernel.create_session("Queue".into()).await.unwrap().id;
    let events = run(&kernel, session, |k, sid| async move {
        k.queue_user_message(sid, "  also fix the typo  ".into())
            .await
            .unwrap();
    })
    .await;

    let texts = delivered(&events);
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert!(
        texts[0].starts_with(epicradle_runtime::QUEUED_MESSAGE_PREFIX),
        "{texts:?}"
    );
    assert!(texts[0].ends_with("also fix the typo"), "{texts:?}");

    // It sits after the tool result the model already had, so nothing sent earlier changes.
    let result_at = events
        .iter()
        .position(|k| matches!(k, EventKind::ToolCallCompleted { .. }))
        .unwrap();
    let message_at = events
        .iter()
        .position(|k| {
            matches!(
                k,
                EventKind::ModelInput {
                    source: ModelInputSource::QueuedUserMessage,
                    ..
                }
            )
        })
        .unwrap();
    assert!(message_at > result_at, "{events:#?}");
    assert!(std::fs::read_to_string(dir.path().join("out.txt")).is_ok());

    // The next turn starts clean: nothing is left queued.
    let again = kernel.queue_user_message(session, "late".into()).await;
    assert!(
        again.is_err(),
        "no turn is running, so there is nothing to queue behind"
    );
}

#[tokio::test]
async fn a_queued_message_can_be_taken_back_until_the_turn_reads_it() {
    let dir = tempdir().unwrap();
    let kernel = kernel(dir.path());
    let session = kernel.create_session("Queue".into()).await.unwrap().id;
    let events = run(&kernel, session, |k, sid| async move {
        let first = k.queue_user_message(sid, "first".into()).await.unwrap();
        let second = k.queue_user_message(sid, "second".into()).await.unwrap();
        assert_ne!(first, second);
        assert!(k.unqueue_user_message(sid, first).await.unwrap());
        assert!(
            !k.unqueue_user_message(sid, first).await.unwrap(),
            "taking it back twice finds nothing"
        );
    })
    .await;
    let texts = delivered(&events);
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert!(texts[0].ends_with("second"), "{texts:?}");
}

#[tokio::test]
async fn messages_are_delivered_in_the_order_they_were_typed() {
    let dir = tempdir().unwrap();
    let kernel = kernel(dir.path());
    let session = kernel.create_session("Queue".into()).await.unwrap().id;
    let events = run(&kernel, session, |k, sid| async move {
        for text in ["one", "two", "three"] {
            k.queue_user_message(sid, text.into()).await.unwrap();
        }
    })
    .await;
    let texts: Vec<String> = delivered(&events)
        .into_iter()
        .map(|t| t.rsplit('\n').next().unwrap().to_owned())
        .collect();
    assert_eq!(texts, ["one", "two", "three"]);
}

#[tokio::test]
async fn an_empty_message_is_refused() {
    let dir = tempdir().unwrap();
    let kernel = kernel(dir.path());
    let session = kernel.create_session("Queue".into()).await.unwrap().id;
    let events = run(&kernel, session, |k, sid| async move {
        assert!(k.queue_user_message(sid, "   \n".into()).await.is_err());
    })
    .await;
    assert_eq!(delivered(&events), Vec::<String>::new());
}
