//! A turn runs only on a model its provider offers: a worker falls back to the model of the
//! chat that started it, the user is asked to choose when there is one to ask, and a run with no
//! user is refused with the list of what is available.

use std::sync::{Arc, Mutex};

use epicradle_harness::load_workspace_harness;
use epicradle_runtime::{
    ApprovalMode, ApprovalRequest, KernelConfig, KernelService, LlmProvider, LocalKernel,
    ProviderDelta, ProviderRequest, ProviderStream, QuestionReply, RuntimeError, ToolRegistry,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::{
    AgentClass, BudgetLimits, DiscoveredModel, EventKind, FinishReason, QuestionOutcome, SessionId,
    ToolCall, ToolCallId, TurnRefusalKind, UsageMetrics,
};
use serde_json::json;
use tempfile::{TempDir, tempdir};
use tokio_util::sync::CancellationToken;

const GONE: &str = "lmstudio/gone-model";
const MAIN: &str = "lmstudio/qwen/qwen4";
const OTHER: &str = "lmstudio/other";

/// A local server that lists `listed` and records the model of every request it gets.
struct Server {
    listed: Vec<&'static str>,
    seen: Arc<Mutex<Vec<String>>>,
}

impl LlmProvider for Server {
    fn name(&self) -> &'static str {
        "lmstudio"
    }

    #[allow(clippy::unnecessary_literal_bound)]
    fn model(&self) -> &str {
        MAIN
    }

    fn estimate_cost_usd(&self, _usage: UsageMetrics) -> f64 {
        0.0
    }

    fn discover_models(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Vec<DiscoveredModel>> + Send + '_>>
    {
        let models = self
            .listed
            .iter()
            .enumerate()
            .map(|(i, spec)| DiscoveredModel {
                spec: (*spec).into(),
                provider: "lmstudio".into(),
                model: spec.trim_start_matches("lmstudio/").into(),
                local: true,
                loaded: i == 0,
                display_name: None,
                context_window: None,
                max_output_tokens: None,
                quantization: None,
                is_inference_profile: false,
                supports_tools: None,
            })
            .collect();
        Box::pin(async move { models })
    }

    fn stream_turn(
        &self,
        request: ProviderRequest,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<ProviderStream, RuntimeError>> + Send + '_>,
    > {
        self.seen.lock().unwrap().push(request.model.clone());
        let spawn = request
            .messages
            .iter()
            .any(|m| m.joined_text().contains("SPAWN"));
        let worker = request
            .messages
            .iter()
            .any(|m| m.joined_text().contains("WORKER-TASK"));
        let has_result = request.messages.iter().any(|m| {
            m.content
                .iter()
                .any(|b| matches!(b, epicradle_types::ContentBlock::ToolResult { .. }))
        });
        let steps = if spawn && !worker && !has_result {
            vec![
                ProviderDelta::ToolUse(ToolCall::new(
                    ToolCallId::new(),
                    "session_spawn",
                    json!({"task": "WORKER-TASK say ok", "agent_class": "coder", "wait": true}),
                )),
                ProviderDelta::Done(FinishReason::ToolUse),
            ]
        } else {
            vec![
                ProviderDelta::TextDelta("ok".into()),
                ProviderDelta::Done(FinishReason::Stop),
            ]
        };
        Box::pin(async move {
            Ok(Box::pin(futures::stream::iter(steps.into_iter().map(Ok))) as ProviderStream)
        })
    }
}

fn kernel(dir: &TempDir, listed: Vec<&'static str>) -> (LocalKernel, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let kernel = LocalKernel::new(
        KernelConfig {
            workspace: dir.path().to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AutoApproveAll,
            max_tokens: 1024,
        },
        EventStore::open_in_memory().unwrap(),
        CasStore::open(dir.path().join(".cas")).unwrap(),
        Arc::new(Server {
            listed,
            seen: seen.clone(),
        }),
        ToolRegistry::with_builtins(),
        load_workspace_harness(dir.path()).unwrap(),
    );
    (kernel, seen)
}

async fn session_on(kernel: &LocalKernel, model: &str) -> SessionId {
    let id = kernel.create_session("models".into()).await.unwrap().id;
    kernel
        .set_session_role_model(id, AgentClass::Orchestrator, model.into())
        .unwrap();
    id
}

#[tokio::test]
async fn a_run_with_no_user_is_refused_and_names_the_models_that_are_available() {
    let dir = tempdir().unwrap();
    let (kernel, seen) = kernel(&dir, vec![MAIN, OTHER]);
    let id = session_on(&kernel, GONE).await;
    let reason = kernel
        .submit_turn(id, "hi".into(), CancellationToken::new(), None)
        .await
        .unwrap();
    assert_eq!(reason, FinishReason::Failed);
    assert!(
        seen.lock().unwrap().is_empty(),
        "the provider was not called"
    );
    let events = kernel.load_events(id).await.unwrap();
    let refusal = events
        .iter()
        .find_map(|e| match &e.kind {
            EventKind::TurnStarted {
                refused: Some(r), ..
            } => Some(r.clone()),
            _ => None,
        })
        .expect("the turn was refused");
    assert_eq!(refusal.kind, TurnRefusalKind::Model);
    for needle in ["gone-model", "qwen/qwen4", "other", "/model"] {
        assert!(refusal.reason.contains(needle), "{}", refusal.reason);
    }
}

#[tokio::test]
async fn the_user_chooses_among_the_available_models_and_the_chat_keeps_the_choice() {
    let dir = tempdir().unwrap();
    let (kernel, seen) = kernel(&dir, vec![MAIN, OTHER]);
    let id = session_on(&kernel, GONE).await;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<ApprovalRequest>(4);
    let asked = tokio::spawn(async move {
        let request = rx.recv().await.expect("the user was asked");
        let question = request.question.expect("a question, not an approval");
        let labels: Vec<String> = question.options.iter().map(|o| o.label.clone()).collect();
        question
            .reply
            .send(QuestionReply::Answered("other".into()))
            .unwrap();
        labels
    });
    let reason = kernel
        .submit_turn(id, "hi".into(), CancellationToken::new(), Some(tx))
        .await
        .unwrap();
    assert_eq!(reason, FinishReason::Stop);
    assert_eq!(asked.await.unwrap(), ["qwen/qwen4", "other"]);
    assert_eq!(*seen.lock().unwrap(), [OTHER]);
    assert_eq!(kernel.session_model_spec(id).as_deref(), Some(OTHER));
    let events = kernel.load_events(id).await.unwrap();
    assert!(events.iter().any(|e| matches!(
        &e.kind,
        EventKind::QuestionResolved {
            outcome: QuestionOutcome::Answered,
            ..
        }
    )));
    // The choice stands: the next message does not ask again.
    kernel
        .submit_turn(id, "again".into(), CancellationToken::new(), None)
        .await
        .unwrap();
    assert_eq!(*seen.lock().unwrap(), [OTHER, OTHER]);
}

#[tokio::test]
async fn declining_to_choose_stops_the_turn_without_calling_the_model() {
    let dir = tempdir().unwrap();
    let (kernel, seen) = kernel(&dir, vec![MAIN]);
    let id = session_on(&kernel, GONE).await;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<ApprovalRequest>(4);
    let asked = tokio::spawn(async move {
        let question = rx.recv().await.unwrap().question.unwrap();
        // One model is left, so the choices are that model and a way out.
        let labels: Vec<String> = question.options.iter().map(|o| o.label.clone()).collect();
        question
            .reply
            .send(QuestionReply::Answered("Cancel this message".into()))
            .unwrap();
        labels
    });
    let reason = kernel
        .submit_turn(id, "hi".into(), CancellationToken::new(), Some(tx))
        .await
        .unwrap();
    assert_eq!(reason, FinishReason::Failed);
    assert_eq!(asked.await.unwrap(), ["qwen/qwen4", "Cancel this message"]);
    assert!(seen.lock().unwrap().is_empty());
    assert_eq!(kernel.session_model_spec(id).as_deref(), Some(GONE));
}

#[tokio::test]
async fn a_model_the_provider_lists_runs_without_a_question() {
    let dir = tempdir().unwrap();
    let (kernel, seen) = kernel(&dir, vec![MAIN, OTHER]);
    let id = session_on(&kernel, OTHER).await;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<ApprovalRequest>(4);
    let reason = kernel
        .submit_turn(id, "hi".into(), CancellationToken::new(), Some(tx))
        .await
        .unwrap();
    assert_eq!(reason, FinishReason::Stop);
    assert!(rx.try_recv().is_err(), "no one was asked");
    assert_eq!(*seen.lock().unwrap(), [OTHER]);
}

#[tokio::test]
async fn a_server_that_lists_nothing_is_left_to_report_its_own_error() {
    let dir = tempdir().unwrap();
    let (kernel, seen) = kernel(&dir, vec![]);
    let id = session_on(&kernel, GONE).await;
    kernel
        .submit_turn(id, "hi".into(), CancellationToken::new(), None)
        .await
        .unwrap();
    // The server could not be asked what it has, so the call goes ahead and its error is the
    // one the user sees.
    assert_eq!(*seen.lock().unwrap(), [GONE]);
}

#[tokio::test]
async fn a_worker_whose_model_is_not_offered_uses_the_model_of_the_chat_that_started_it() {
    let dir = tempdir().unwrap();
    let (kernel, seen) = kernel(&dir, vec![MAIN, OTHER]);
    let parent = session_on(&kernel, MAIN).await;
    kernel
        .set_session_role_model(parent, AgentClass::Coder, GONE.into())
        .unwrap();
    kernel
        .submit_turn(parent, "SPAWN".into(), CancellationToken::new(), None)
        .await
        .unwrap();
    let seen = seen.lock().unwrap().clone();
    assert!(!seen.is_empty(), "no model request was made");
    assert!(
        seen.iter().all(|m| m == MAIN),
        "the worker never used the missing model: {seen:?}"
    );
    assert!(seen.len() >= 3, "parent, worker and parent again: {seen:?}");
    let events = kernel.load_events(parent).await.unwrap();
    let child = events
        .iter()
        .find_map(|e| match e.kind {
            EventKind::SubagentStarted {
                child_session_id, ..
            } => Some(child_session_id),
            _ => None,
        })
        .unwrap();
    let note = kernel
        .load_events(child)
        .await
        .unwrap()
        .into_iter()
        .find_map(|e| match e.kind {
            EventKind::ProviderNotice { message, .. } => Some(message),
            _ => None,
        })
        .expect("the worker says which model it uses");
    assert!(
        note.contains("gone-model") && note.contains("qwen/qwen4"),
        "{note}"
    );
}
