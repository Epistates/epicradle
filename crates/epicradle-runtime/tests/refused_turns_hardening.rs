//! A turn refused before it runs still logs a start, so every turn id has a start and a
//! completion. The refused prompt never reaches the model, the title or a compaction (K20).

use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use epicradle_harness::load_workspace_harness;
use epicradle_runtime::{
    ApprovalMode, KernelConfig, KernelService, LlmProvider, LocalKernel, ProviderDelta,
    ProviderRequest, ProviderStream, RuntimeError, ToolRegistry,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::{
    BudgetLimits, DiscoveredModel, EventEnvelope, EventKind, FinishReason, Message,
    ProviderDiscoveryResult, TurnRefusalKind, UsageMetrics,
};
use tempfile::{TempDir, tempdir};
use tokio_util::sync::CancellationToken;

struct Recorder {
    window: Option<u64>,
    calls: AtomicUsize,
    requests: Mutex<Vec<Vec<Message>>>,
}

impl Recorder {
    fn new(window: Option<u64>) -> Arc<Self> {
        Arc::new(Self {
            window,
            calls: AtomicUsize::new(0),
            requests: Mutex::new(Vec::new()),
        })
    }

    fn seen_text(&self) -> String {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .flatten()
            .map(Message::joined_text)
            .collect::<Vec<_>>()
            .join("\n---\n")
    }
}

impl LlmProvider for Recorder {
    fn name(&self) -> &'static str {
        "mock"
    }

    #[allow(clippy::unnecessary_literal_bound)]
    fn model(&self) -> &str {
        "rec-model"
    }

    fn model_spec(&self, model: &str) -> String {
        if self.window.is_some() {
            format!("rec/{model}")
        } else {
            model.to_owned()
        }
    }

    fn estimate_cost_usd(&self, _usage: UsageMetrics) -> f64 {
        0.0
    }

    fn discover_models_for_provider(
        &self,
        provider_id: &str,
    ) -> Pin<Box<dyn std::future::Future<Output = ProviderDiscoveryResult> + Send + '_>> {
        let id = provider_id.to_owned();
        let models = match self.window {
            Some(window) if id == "rec" => vec![DiscoveredModel {
                spec: "rec/rec-model".into(),
                provider: "rec".into(),
                model: "rec-model".into(),
                local: true,
                loaded: true,
                display_name: None,
                context_window: Some(window),
                max_output_tokens: Some(256),
                quantization: None,
                is_inference_profile: false,
                supports_tools: Some(true),
            }],
            _ => Vec::new(),
        };
        Box::pin(async move {
            ProviderDiscoveryResult {
                provider: id,
                models,
                error: None,
            }
        })
    }

    fn stream_turn(
        &self,
        request: ProviderRequest,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<ProviderStream, RuntimeError>> + Send + '_>>
    {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.requests.lock().unwrap().push(request.messages);
        let steps: Vec<Result<ProviderDelta, RuntimeError>> = vec![
            Ok(ProviderDelta::TextDelta("fine".into())),
            Ok(ProviderDelta::Done(FinishReason::Stop)),
        ];
        Box::pin(async move { Ok(Box::pin(futures::stream::iter(steps)) as ProviderStream) })
    }
}

fn kernel(
    dir: &TempDir,
    provider: Arc<dyn LlmProvider>,
    limits: BudgetLimits,
    hooks: bool,
) -> LocalKernel {
    if hooks {
        std::fs::create_dir_all(dir.path().join(".epicradle")).unwrap();
        std::fs::write(
            dir.path().join(".epicradle/hooks.json"),
            r#"{ "hooks": { "UserPromptSubmit": [{ "hooks": [{ "type": "command",
              "command": "body=$(cat); case \"$body\" in *BLOCKED*) echo denied >&2; exit 2;; *) exit 0;; esac" }] }] } }"#,
        )
        .unwrap();
    }
    let mut trust = epicradle_policy::TrustStore::in_memory();
    trust.set_trusted(dir.path(), true).unwrap();
    LocalKernel::with_trust_store(
        KernelConfig {
            workspace: dir.path().to_path_buf(),
            budget_limits: limits,
            approval_mode: ApprovalMode::AutoApproveAll,
            max_tokens: 256,
        },
        EventStore::open_in_memory().unwrap(),
        CasStore::open(dir.path().join(".cas")).unwrap(),
        provider,
        ToolRegistry::with_builtins(),
        load_workspace_harness(dir.path()).unwrap(),
        trust,
    )
}

async fn say(kernel: &LocalKernel, sid: epicradle_types::SessionId, prompt: &str) -> FinishReason {
    kernel
        .submit_turn(sid, prompt.to_owned(), CancellationToken::new(), None)
        .await
        .unwrap()
}

/// The last turn's events: its start, then the ones that follow it.
fn last_turn(events: &[EventEnvelope]) -> &[EventEnvelope] {
    let start = events
        .iter()
        .rposition(|e| matches!(e.kind, EventKind::TurnStarted { .. }))
        .unwrap();
    &events[start..]
}

/// Every turn id that completes started first, and every start completes.
fn assert_every_turn_has_both(events: &[EventEnvelope]) {
    for env in events {
        match &env.kind {
            EventKind::TurnCompleted { turn_id, .. } => assert!(
                events.iter().any(|e| matches!(
                    &e.kind,
                    EventKind::TurnStarted { turn_id: t, .. } if t == turn_id
                ) && e.seq < env.seq),
                "turn {turn_id} completed without a start"
            ),
            EventKind::TurnStarted { turn_id, .. } => assert!(
                events.iter().any(|e| matches!(
                    &e.kind,
                    EventKind::TurnCompleted { turn_id: t, .. } if t == turn_id
                )),
                "turn {turn_id} started and never completed"
            ),
            _ => {}
        }
    }
}

#[tokio::test]
async fn a_budget_refusal_starts_errors_and_completes_with_one_turn_id() {
    let dir = tempdir().unwrap();
    let provider = Recorder::new(None);
    let kernel = kernel(
        &dir,
        provider.clone(),
        BudgetLimits {
            max_turns: Some(1),
            ..BudgetLimits::default()
        },
        false,
    );
    let session = kernel.create_session("New Chat".into()).await.unwrap();
    assert_eq!(
        say(&kernel, session.id, "first request").await,
        FinishReason::Stop
    );
    let title = kernel.list_sessions(1).await.unwrap()[0].title.clone();
    assert_eq!(
        say(&kernel, session.id, "REFUSED_BUDGET_PROMPT").await,
        FinishReason::BudgetExceeded
    );

    let events = kernel.load_events(session.id).await.unwrap();
    let turn = last_turn(&events);
    assert_eq!(turn.len(), 3, "{turn:#?}");
    let EventKind::TurnStarted {
        turn_id,
        user_prompt,
        refused: Some(refusal),
        ..
    } = &turn[0].kind
    else {
        panic!("not refused");
    };
    assert_eq!(
        user_prompt, "REFUSED_BUDGET_PROMPT",
        "the user can see it and retry"
    );
    assert_eq!(refusal.kind, TurnRefusalKind::Budget);
    assert!(!refusal.prompt_withheld);
    assert!(matches!(turn[1].kind, EventKind::ErrorOccurred { .. }));
    assert!(matches!(
        &turn[2].kind,
        EventKind::TurnCompleted { turn_id: done, finish_reason: FinishReason::BudgetExceeded }
            if done == turn_id
    ));
    assert_every_turn_has_both(&events);
    assert_eq!(kernel.list_sessions(1).await.unwrap()[0].title, title);

    // Lift the limit. The refused prompt is not in the conversation the model now sees.
    kernel
        .set_session_budget(session.id, BudgetLimits::default())
        .await
        .unwrap();
    assert_eq!(
        say(&kernel, session.id, "second request").await,
        FinishReason::Stop
    );
    let seen = provider.seen_text();
    assert!(seen.contains("first request") && seen.contains("second request"));
    assert!(!seen.contains("REFUSED_BUDGET_PROMPT"), "{seen}");
}

#[tokio::test]
async fn a_hook_block_stores_no_prompt_text_and_is_never_replayed() {
    let dir = tempdir().unwrap();
    let provider = Recorder::new(None);
    let kernel = kernel(&dir, provider.clone(), BudgetLimits::default(), true);
    let session = kernel.create_session("New Chat".into()).await.unwrap();
    say(&kernel, session.id, "BLOCKED sk-live-0123456789abcdef").await;

    let events = kernel.load_events(session.id).await.unwrap();
    let turn = last_turn(&events);
    let EventKind::TurnStarted {
        turn_id,
        user_prompt,
        images,
        refused: Some(refusal),
    } = &turn[0].kind
    else {
        panic!("not refused");
    };
    assert!(user_prompt.is_empty() && images.is_empty());
    assert_eq!(refusal.kind, TurnRefusalKind::Hook);
    assert!(refusal.prompt_withheld);
    let kinds: Vec<&str> = turn.iter().map(|e| e.kind.kind_name()).collect();
    assert_eq!(
        kinds,
        [
            "turn_started",
            "policy_evaluated",
            "error_occurred",
            "turn_completed"
        ]
    );
    assert!(matches!(
        &turn[3].kind,
        EventKind::TurnCompleted { turn_id: done, .. } if done == turn_id
    ));
    assert_every_turn_has_both(&events);
    for env in &events {
        let raw = serde_json::to_string(env).unwrap();
        assert!(
            !raw.contains("BLOCKED") && !raw.contains("sk-live"),
            "{raw}"
        );
    }
    // Not searchable either, and no title came from it.
    assert!(
        kernel
            .search_sessions("sk-live".into(), 10)
            .await
            .map_or(true, |hits| hits.is_empty())
    );
    assert_eq!(kernel.list_sessions(1).await.unwrap()[0].title, "New Chat");

    say(&kernel, session.id, "a clean request").await;
    assert!(!provider.seen_text().contains("BLOCKED"));
    assert_eq!(
        provider.calls.load(Ordering::SeqCst),
        1,
        "the blocked prompt never reached the model"
    );
}

#[tokio::test]
async fn refused_turns_stay_out_of_a_compaction() {
    let dir = tempdir().unwrap();
    let provider = Recorder::new(None);
    let kernel = kernel(&dir, provider, BudgetLimits::default(), true);
    let kernel = kernel.with_compact_tail_tokens(1);
    let session = kernel.create_session("compact".into()).await.unwrap();
    say(&kernel, session.id, "first real request").await;
    say(&kernel, session.id, "BLOCKED by hook").await;
    say(&kernel, session.id, "second real request").await;
    say(&kernel, session.id, "third real request").await;
    let report = kernel.compact_session(session.id).await.unwrap();
    assert!(report.folded, "{report:?}");
    assert!(report.summary.contains("first real request"));
    assert!(report.summary.contains("second real request"));
    assert!(!report.summary.contains("BLOCKED"), "{}", report.summary);
}

#[tokio::test]
async fn a_refused_prompt_is_not_a_prompt_to_rewind_to() {
    let dir = tempdir().unwrap();
    let kernel = kernel(
        &dir,
        Recorder::new(None),
        BudgetLimits {
            max_turns: Some(0),
            ..BudgetLimits::default()
        },
        false,
    );
    let session = kernel.create_session("rewind".into()).await.unwrap();
    say(&kernel, session.id, "refused").await;
    let events = kernel.load_events(session.id).await.unwrap();
    let seq = events
        .iter()
        .find(|e| matches!(e.kind, EventKind::TurnStarted { .. }))
        .unwrap()
        .seq;
    assert!(kernel.rewind_prompt(session.id, seq).await.is_err());
}

#[tokio::test]
async fn refusals_before_a_turn_exists_write_no_events() {
    let dir = tempdir().unwrap();
    let kernel = kernel(&dir, Recorder::new(None), BudgetLimits::default(), false);
    let session = kernel.create_session("admission".into()).await.unwrap();
    let before = kernel.load_events(session.id).await.unwrap();

    let unknown = kernel
        .submit_turn(
            session.id,
            "/skill no-such-skill".into(),
            CancellationToken::new(),
            None,
        )
        .await;
    assert!(unknown.is_err());

    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let reason = kernel
        .submit_turn(session.id, "never starts".into(), cancelled, None)
        .await
        .unwrap();
    assert_eq!(reason, FinishReason::Cancelled);
    assert_eq!(kernel.load_events(session.id).await.unwrap(), before);
}

#[tokio::test]
async fn a_reply_limit_error_records_the_error_between_start_and_completion() {
    let dir = tempdir().unwrap();
    // A window too small for the tool definitions leaves no room for a reply.
    let kernel = kernel(
        &dir,
        Recorder::new(Some(2_000)),
        BudgetLimits::default(),
        false,
    );
    let session = kernel.create_session("tiny".into()).await.unwrap();
    let result = kernel
        .submit_turn(session.id, "hello".into(), CancellationToken::new(), None)
        .await;
    assert!(result.is_err());
    let events = kernel.load_events(session.id).await.unwrap();
    let turn = last_turn(&events);
    let kinds: Vec<&str> = turn.iter().map(|e| e.kind.kind_name()).collect();
    assert!(kinds.contains(&"error_occurred"), "{kinds:?}");
    assert_eq!(kinds.last(), Some(&"turn_completed"));
    assert!(matches!(
        &turn[0].kind,
        EventKind::TurnStarted { refused: None, .. }
    ));
    assert_every_turn_has_both(&events);
}
