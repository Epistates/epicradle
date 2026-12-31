//! A request the provider refuses as too large is retried once after compaction, and the
//! compaction decision rests on token counts corrected by what the provider reports.

use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use epicradle_harness::load_workspace_harness;
use epicradle_runtime::{
    ApprovalMode, KernelConfig, KernelService, LlmProvider, LocalKernel, ProviderDelta,
    ProviderRequest, ProviderStream, RuntimeError, Tool, ToolContext, ToolRegistry,
    tools::ToolFuture,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::{
    BudgetLimits, DiscoveredModel, EventKind, FinishReason, Message, ProviderDiscoveryResult,
    SessionId, ToolDefinition, UsageMetrics,
};
use tempfile::{TempDir, tempdir};
use tokio_util::sync::CancellationToken;

type Step = Result<ProviderDelta, RuntimeError>;
type Script = dyn Fn(usize, &ProviderRequest) -> Result<Vec<Step>, RuntimeError> + Send + Sync;

/// A refusal that names the window but not the provider's count of the request, as some
/// providers send. (A count far above epiCradle's estimate would scale every later estimate up; see
/// `a_refusal_with_the_providers_count_corrects_the_estimate_at_once`.)
fn overflow() -> RuntimeError {
    RuntimeError::ContextOverflow {
        requested: None,
        limit: Some(8000),
        message: "prompt is too long".into(),
    }
}

/// Provider whose script may refuse a call, either when it opens or as its first event.
struct ScriptedProvider {
    window: Option<u64>,
    calls: AtomicUsize,
    requests: Mutex<Vec<Vec<Message>>>,
    script: Box<Script>,
}

impl ScriptedProvider {
    fn new(
        script: impl Fn(usize, &ProviderRequest) -> Result<Vec<Step>, RuntimeError>
        + Send
        + Sync
        + 'static,
    ) -> Arc<Self> {
        Self::with_window(None, script)
    }

    /// A provider that reports `window` as its model's context window.
    fn with_window(
        window: Option<u64>,
        script: impl Fn(usize, &ProviderRequest) -> Result<Vec<Step>, RuntimeError>
        + Send
        + Sync
        + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            window,
            calls: AtomicUsize::new(0),
            requests: Mutex::new(Vec::new()),
            script: Box::new(script),
        })
    }

    fn requests(&self) -> Vec<Vec<Message>> {
        self.requests.lock().unwrap().clone()
    }
}

impl LlmProvider for ScriptedProvider {
    fn name(&self) -> &'static str {
        "mock"
    }

    #[allow(clippy::unnecessary_literal_bound)]
    fn model(&self) -> &str {
        "scripted-model"
    }

    fn model_spec(&self, model: &str) -> String {
        if self.window.is_some() {
            format!("tiny/{model}")
        } else {
            model.to_owned()
        }
    }

    fn discover_models_for_provider(
        &self,
        provider_id: &str,
    ) -> Pin<Box<dyn std::future::Future<Output = ProviderDiscoveryResult> + Send + '_>> {
        let id = provider_id.to_owned();
        let models = match self.window {
            Some(window) if id == "tiny" => vec![DiscoveredModel {
                spec: "tiny/scripted-model".into(),
                provider: "tiny".into(),
                model: "scripted-model".into(),
                local: true,
                loaded: true,
                display_name: None,
                context_window: Some(window),
                max_output_tokens: Some(512),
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

    /// One microdollar per input token, so a refused call costs nothing.
    fn estimate_cost_usd(&self, usage: UsageMetrics) -> f64 {
        usage.input_tokens as f64 / 1_000_000.0
    }

    fn stream_turn(
        &self,
        request: ProviderRequest,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<ProviderStream, RuntimeError>> + Send + '_>>
    {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        self.requests.lock().unwrap().push(request.messages.clone());
        let steps = (self.script)(n, &request);
        Box::pin(async move {
            steps.map(|steps| Box::pin(futures::stream::iter(steps)) as ProviderStream)
        })
    }
}

fn reply(text: &str, input_tokens: u64) -> Vec<Step> {
    vec![
        Ok(ProviderDelta::TextDelta(text.into())),
        Ok(ProviderDelta::Usage(UsageMetrics {
            input_tokens,
            output_tokens: 5,
            ..UsageMetrics::default()
        })),
        Ok(ProviderDelta::Done(FinishReason::Stop)),
    ]
}

fn kernel(dir: &TempDir, provider: Arc<dyn LlmProvider>) -> LocalKernel {
    LocalKernel::new(
        KernelConfig {
            workspace: dir.path().to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AutoApproveAll,
            max_tokens: 512,
        },
        EventStore::open_in_memory().unwrap(),
        CasStore::open(dir.path().join(".cas")).unwrap(),
        provider,
        fixed_tools(),
        load_workspace_harness(dir.path()).unwrap(),
    )
}

/// One tool whose text never changes. The windows in this file are sized against it, so the
/// scenarios do not move when the wording or the number of the real tools changes.
struct FixedSizeTool;

/// About as much text as the built-in tools had when these scenarios were written. Every test
/// here passes from 2,100 to 2,550 words; this is the middle.
const FIXED_TOOL_WORDS: usize = 2325;

impl Tool for FixedSizeTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "fixed_size".into(),
            description: "tool text ".repeat(FIXED_TOOL_WORDS),
            input_schema: serde_json::json!({ "type": "object", "properties": {} }),
            read_only: true,
        }
    }

    fn execute<'a>(&'a self, _ctx: &'a ToolContext, _args: serde_json::Value) -> ToolFuture<'a> {
        Box::pin(async { Err(RuntimeError::Tool("this tool is never called".into())) })
    }
}

fn fixed_tools() -> ToolRegistry {
    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(FixedSizeTool));
    tools
}

fn pad(label: &str) -> String {
    format!("{label} {}", "padding text ".repeat(60))
}

async fn say(
    kernel: &LocalKernel,
    session: SessionId,
    prompt: &str,
) -> Result<FinishReason, RuntimeError> {
    kernel
        .submit_turn(session, prompt.to_owned(), CancellationToken::new(), None)
        .await
}

/// The text of the newest message the user wrote. The kernel's own context and meter line come
/// after it as messages of their own.
fn last_text(messages: &[Message]) -> String {
    messages
        .iter()
        .rev()
        .find(|m| {
            m.role == epicradle_types::Role::User
                && m.trust == epicradle_types::TrustLevel::TrustedUser
        })
        .map_or_default(Message::joined_text)
}

/// The `context ~N/W` figures from the meter line of a request.
fn meter(messages: &[Message]) -> (u64, u64) {
    let text = messages
        .iter()
        .rev()
        .map(Message::joined_text)
        .find(|t| t.starts_with("[Meter"))
        .expect("a meter message");
    // Only the operator's system messages may come after it (they stay behind the newest user
    // messages).
    let newest = messages
        .iter()
        .rev()
        .find(|m| m.role != epicradle_types::Role::System)
        .unwrap();
    assert!(
        newest.joined_text().starts_with("[Meter"),
        "the meter is the newest message that is not a system message"
    );
    let at = text.find("context ~").expect("meter line") + 9;
    let rest = &text[at..];
    let (used, rest) = rest.split_once('/').unwrap();
    let window: String = rest.chars().take_while(char::is_ascii_digit).collect();
    (used.parse().unwrap(), window.parse().unwrap())
}

struct Turn {
    compactions: usize,
    assistant_messages: usize,
    errors: Vec<String>,
    budget_records: Vec<(u64, f64)>,
}

async fn last_turn(kernel: &LocalKernel, session: SessionId) -> Turn {
    let events = kernel.load_events(session).await.unwrap();
    let start = events
        .iter()
        .rposition(|e| matches!(e.kind, EventKind::TurnStarted { .. }))
        .unwrap();
    let mut turn = Turn {
        compactions: 0,
        assistant_messages: 0,
        errors: Vec::new(),
        budget_records: Vec::new(),
    };
    for e in &events[start..] {
        match &e.kind {
            EventKind::ContextCompacted { .. } => turn.compactions += 1,
            EventKind::AssistantMessage { .. } => turn.assistant_messages += 1,
            EventKind::ErrorOccurred { message } => turn.errors.push(message.clone()),
            EventKind::BudgetRecorded {
                usage, cost_usd, ..
            } => {
                turn.budget_records.push((usage.input_tokens, *cost_usd));
            }
            _ => {}
        }
    }
    turn
}

/// Three quiet turns, then a fourth the provider refuses `refusals` times in a row. How it
/// refuses: when the call opens, or as the first event of the stream.
async fn refused_session(
    refusals: usize,
    at_open: bool,
) -> (
    Arc<ScriptedProvider>,
    LocalKernel,
    SessionId,
    Result<FinishReason, RuntimeError>,
    TempDir,
) {
    let dir = tempdir().unwrap();
    let refused = Arc::new(AtomicUsize::new(0));
    let provider = ScriptedProvider::new(move |_, req| {
        if last_text(&req.messages).starts_with("TRIGGER")
            && refused.fetch_add(1, Ordering::SeqCst) < refusals
        {
            return if at_open {
                Err(overflow())
            } else {
                Ok(vec![Err(overflow())])
            };
        }
        Ok(reply("noted", 700))
    });
    let kernel = kernel(&dir, provider.clone());
    let session = kernel.create_session("overflow".into()).await.unwrap();
    for i in 1..=3 {
        say(&kernel, session.id, &pad(&format!("Earlier turn {i}.")))
            .await
            .unwrap();
    }
    let result = say(&kernel, session.id, &pad("TRIGGER")).await;
    (provider, kernel, session.id, result, dir)
}

#[tokio::test]
async fn an_overflow_is_compacted_and_retried_once() {
    for at_open in [true, false] {
        let (provider, kernel, session, result, _dir) = refused_session(1, at_open).await;
        assert!(result.is_ok(), "at_open={at_open}: {result:?}");
        let turn = last_turn(&kernel, session).await;
        assert_eq!(turn.compactions, 1, "one compaction event");
        assert_eq!(
            turn.assistant_messages, 1,
            "no message from the refused call"
        );
        assert!(turn.errors.is_empty(), "{:?}", turn.errors);
        // The refused call is recorded with no usage and no cost. The retry pays once.
        assert_eq!(turn.budget_records.len(), 2, "{:?}", turn.budget_records);
        assert_eq!(turn.budget_records[0], (0, 0.0));
        assert_eq!(turn.budget_records[1].0, 700);
        let sent: Vec<_> = provider
            .requests()
            .into_iter()
            .filter(|r| last_text(r).starts_with("TRIGGER"))
            .collect();
        assert_eq!(sent.len(), 2, "the step is sent exactly twice");
        let seen = |r: &[Message]| r.iter().map(Message::joined_text).collect::<Vec<_>>();
        assert_ne!(
            seen(&sent[0]),
            seen(&sent[1]),
            "the retry is rebuilt after compaction"
        );
        assert!(
            last_text(&sent[1]).starts_with("TRIGGER"),
            "the prompt is kept"
        );
        // The provider's limit is smaller than the assumed window: the meter shows it.
        assert_eq!(meter(&sent[1]).1, 8000);
        assert_eq!(meter(&sent[0]).1, 128_000);
    }
}

#[tokio::test]
async fn a_second_overflow_fails_the_turn_without_looping() {
    for at_open in [true, false] {
        let (provider, kernel, session, result, _dir) = refused_session(usize::MAX, at_open).await;
        let err = result.expect_err("the turn fails");
        assert!(
            matches!(err, RuntimeError::ContextOverflow { .. }),
            "{err:?}"
        );
        let text = err.to_string();
        assert!(
            text.contains("larger than the model's context window"),
            "{text}"
        );
        assert!(
            text.contains("choose a model with a larger window"),
            "{text}"
        );
        let sent = provider
            .requests()
            .into_iter()
            .filter(|r| last_text(r).starts_with("TRIGGER"))
            .count();
        assert_eq!(sent, 2, "one try and one retry");
        let turn = last_turn(&kernel, session).await;
        assert_eq!(turn.compactions, 1);
        assert_eq!(turn.assistant_messages, 0, "no orphan assistant message");
        assert_eq!(turn.errors.len(), 1, "{:?}", turn.errors);
        assert!(turn.errors[0].contains("context window"));
    }
}

#[tokio::test]
async fn an_overflow_with_nothing_to_fold_fails_at_once() {
    let dir = tempdir().unwrap();
    let provider = ScriptedProvider::new(|_, _| Err(overflow()));
    let kernel = kernel(&dir, provider.clone());
    let session = kernel.create_session("single".into()).await.unwrap();
    let err = say(&kernel, session.id, "one short prompt")
        .await
        .unwrap_err();
    assert!(
        matches!(err, RuntimeError::ContextOverflow { .. }),
        "{err:?}"
    );
    assert_eq!(provider.requests().len(), 1, "no retry when nothing folds");
    let turn = last_turn(&kernel, session.id).await;
    assert_eq!(turn.compactions, 0);
    assert_eq!(turn.assistant_messages, 0);
}

/// Runs six turns and returns what each request's meter said, and how many compactions ran.
async fn run_turns(reported_input: Option<u64>, threshold: Option<usize>) -> (Vec<u64>, usize) {
    let dir = tempdir().unwrap();
    let provider = ScriptedProvider::new(move |_, _| {
        Ok(reported_input.map_or_else(
            || {
                vec![
                    Ok(ProviderDelta::TextDelta("noted".into())),
                    Ok(ProviderDelta::Done(FinishReason::Stop)),
                ]
            },
            |n| reply("noted", n),
        ))
    });
    let mut kernel = kernel(&dir, provider.clone());
    if let Some(t) = threshold {
        kernel = kernel.with_auto_compact_tokens(t);
    }
    let session = kernel.create_session("calibration".into()).await.unwrap();
    for i in 1..=6 {
        let prompt = format!("Turn {i}. {}", "padding text ".repeat(600));
        say(&kernel, session.id, &prompt).await.unwrap();
    }
    let events = kernel.load_events(session.id).await.unwrap();
    let compactions = events
        .iter()
        .filter(|e| matches!(e.kind, EventKind::ContextCompacted { .. }))
        .count();
    let meters = provider.requests().iter().map(|r| meter(r).0).collect();
    (meters, compactions)
}

#[tokio::test]
async fn calibration_triggers_compaction_earlier_than_the_raw_estimate() {
    // Learn how large the raw estimate gets, then set a threshold twice as high.
    let (raw, _) = run_turns(Some(1), None).await;
    let threshold = usize::try_from(raw.last().unwrap() * 2).unwrap();
    let (_, uncalibrated) = run_turns(Some(1), Some(threshold)).await;
    assert_eq!(
        uncalibrated, 0,
        "the raw estimate stays under the threshold"
    );
    // The provider reports far more input than estimated: the multiplier rises (to its 4x cap).
    let (meters, calibrated) = run_turns(Some(1_000_000), Some(threshold)).await;
    assert!(calibrated >= 1, "calibrated estimate crosses the threshold");
    assert!(
        meters[0] <= raw[0],
        "nothing is calibrated before the first report"
    );
}

#[tokio::test]
async fn calibration_never_lowers_the_estimate_below_the_raw_one() {
    let (without_usage, _) = run_turns(None, None).await;
    let (tiny_usage, _) = run_turns(Some(1), None).await;
    assert_eq!(without_usage, tiny_usage);
}

/// Three turns whose replies are long, so history is large and a fold shrinks it.
async fn heavy_history(kernel: &LocalKernel) -> SessionId {
    let session = kernel.create_session("reply space".into()).await.unwrap();
    for i in 1..=3 {
        say(kernel, session.id, &format!("Earlier turn {i}."))
            .await
            .unwrap();
    }
    session.id
}

fn long_reply() -> Vec<Step> {
    let text = "padding text ".repeat(600);
    vec![
        Ok(ProviderDelta::TextDelta(text)),
        Ok(ProviderDelta::Done(FinishReason::Stop)),
    ]
}

#[tokio::test]
async fn no_reply_space_is_fixed_by_compaction_before_the_call() {
    let dir = tempdir().unwrap();
    let provider = ScriptedProvider::with_window(Some(12_000), |_, req| {
        if last_text(&req.messages).starts_with("TRIGGER") {
            Ok(reply("done", 100))
        } else {
            Ok(long_reply())
        }
    });
    let kernel = kernel(&dir, provider.clone()).with_auto_compact_tokens(1_000_000);
    let session = heavy_history(&kernel).await;
    let result = say(&kernel, session, "TRIGGER now").await;
    assert!(result.is_ok(), "{result:?}");
    let turn = last_turn(&kernel, session).await;
    assert_eq!(turn.compactions, 1);
    assert!(turn.errors.is_empty(), "{:?}", turn.errors);
    let sent = provider
        .requests()
        .iter()
        .filter(|r| last_text(r).starts_with("TRIGGER"))
        .count();
    assert_eq!(sent, 1, "nothing is sent before the fold");
}

#[tokio::test]
async fn no_reply_space_after_the_fold_fails_without_looping() {
    let dir = tempdir().unwrap();
    let provider = ScriptedProvider::with_window(Some(12_000), |_, _| Ok(long_reply()));
    let kernel = kernel(&dir, provider.clone()).with_auto_compact_tokens(1_000_000);
    let session = heavy_history(&kernel).await;
    let calls_before = provider.requests().len();
    let big = "padding text ".repeat(6000);
    let err = say(&kernel, session, &big).await.unwrap_err();
    assert!(
        err.to_string().contains("leaves no response space"),
        "{err}"
    );
    assert_eq!(provider.requests().len(), calls_before, "no call was made");
    let turn = last_turn(&kernel, session).await;
    assert_eq!(turn.compactions, 1);
    assert_eq!(turn.assistant_messages, 0);
    assert_eq!(turn.errors.len(), 1, "{:?}", turn.errors);
}

#[tokio::test]
async fn a_reported_limit_that_is_not_smaller_leaves_the_window_alone() {
    let dir = tempdir().unwrap();
    let refused = Arc::new(AtomicUsize::new(0));
    let provider = ScriptedProvider::new(move |_, req| {
        if last_text(&req.messages).starts_with("TRIGGER")
            && refused.fetch_add(1, Ordering::SeqCst) == 0
        {
            return Err(RuntimeError::ContextOverflow {
                requested: Some(600_000),
                limit: Some(500_000),
                message: "prompt is too long".into(),
            });
        }
        Ok(reply("noted", 700))
    });
    let kernel = kernel(&dir, provider.clone());
    let session = kernel.create_session("bigger".into()).await.unwrap();
    for i in 1..=3 {
        say(&kernel, session.id, &pad(&format!("Earlier turn {i}.")))
            .await
            .unwrap();
    }
    say(&kernel, session.id, &pad("TRIGGER")).await.unwrap();
    let sent: Vec<_> = provider
        .requests()
        .into_iter()
        .filter(|r| last_text(r).starts_with("TRIGGER"))
        .collect();
    assert_eq!(sent.len(), 2);
    assert_eq!(meter(&sent[0]).1, 128_000);
    assert_eq!(
        meter(&sent[1]).1,
        128_000,
        "a larger reported window changes nothing"
    );
}

/// The meter of the request after one the provider refused, when the refusal carried the
/// provider's own count of the request (or not). Replies report no usage, so nothing else
/// calibrates.
async fn meter_after_refusal(requested: Option<u64>) -> u64 {
    let dir = tempdir().unwrap();
    let provider = ScriptedProvider::new(move |call, _| {
        if call == 0 {
            return Err(RuntimeError::ContextOverflow {
                requested,
                limit: None,
                message: "prompt is too long".into(),
            });
        }
        Ok(vec![
            Ok(ProviderDelta::TextDelta("noted".into())),
            Ok(ProviderDelta::Done(FinishReason::Stop)),
        ])
    });
    let kernel = kernel(&dir, provider.clone());
    let session = kernel.create_session("refusal".into()).await.unwrap();
    assert!(say(&kernel, session.id, &pad("REFUSED")).await.is_err());
    say(&kernel, session.id, &pad("NEXT")).await.unwrap();
    let requests = provider.requests();
    meter(requests.last().unwrap()).0
}

#[tokio::test]
async fn a_refusal_with_the_providers_count_corrects_the_estimate_at_once() {
    let uncounted = meter_after_refusal(None).await;
    let counted = meter_after_refusal(Some(1_000_000)).await;
    // One refusal is enough: an ordinary reading waits for several before it moves anything.
    assert!(
        counted >= uncounted * 3,
        "counted {counted}, uncounted {uncounted}"
    );
}
