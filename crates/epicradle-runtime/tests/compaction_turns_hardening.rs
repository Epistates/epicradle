//! Compaction keeps the newest turns word for word, cuts only at turn and step starts, and
//! also runs inside a long turn (K14).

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
    BudgetLimits, ContentBlock, DiscoveredModel, EventKind, FinishReason, Message,
    ProviderDiscoveryResult, Role, ToolCall, ToolCallId, UsageMetrics,
};
use serde_json::json;
use tempfile::{TempDir, tempdir};
use tokio_util::sync::CancellationToken;

type Step = Result<ProviderDelta, RuntimeError>;
type Script = dyn Fn(usize, &ProviderRequest) -> Vec<Step> + Send + Sync;

/// Provider with a chosen context window. Records every request it is sent.
struct WindowProvider {
    window: Option<u64>,
    calls: AtomicUsize,
    requests: Mutex<Vec<Vec<Message>>>,
    script: Box<Script>,
}

impl WindowProvider {
    fn new(
        window: Option<u64>,
        script: impl Fn(usize, &ProviderRequest) -> Vec<Step> + Send + Sync + 'static,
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

impl LlmProvider for WindowProvider {
    fn name(&self) -> &'static str {
        "mock"
    }

    #[allow(clippy::unnecessary_literal_bound)]
    fn model(&self) -> &str {
        "tiny-model"
    }

    fn model_spec(&self, model: &str) -> String {
        if self.window.is_some() {
            format!("tiny/{model}")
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
            Some(window) if id == "tiny" => vec![DiscoveredModel {
                spec: "tiny/tiny-model".into(),
                provider: "tiny".into(),
                model: "tiny-model".into(),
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

    fn stream_turn(
        &self,
        request: ProviderRequest,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<ProviderStream, RuntimeError>> + Send + '_>>
    {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        self.requests.lock().unwrap().push(request.messages.clone());
        let steps = (self.script)(n, &request);
        Box::pin(async move { Ok(Box::pin(futures::stream::iter(steps)) as ProviderStream) })
    }
}

fn stop(text: &str) -> Vec<Step> {
    vec![
        Ok(ProviderDelta::TextDelta(text.into())),
        Ok(ProviderDelta::Done(FinishReason::Stop)),
    ]
}

fn tool(name: &str, args: serde_json::Value) -> Vec<Step> {
    vec![
        Ok(ProviderDelta::ToolUse(ToolCall::new(
            ToolCallId::new(),
            name,
            args,
        ))),
        Ok(ProviderDelta::Done(FinishReason::ToolUse)),
    ]
}

fn kernel(dir: &TempDir, provider: Arc<dyn LlmProvider>) -> LocalKernel {
    kernel_with_tools(dir, provider, ToolRegistry::with_builtins())
}

fn kernel_with_tools(
    dir: &TempDir,
    provider: Arc<dyn LlmProvider>,
    tools: ToolRegistry,
) -> LocalKernel {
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
        tools,
        load_workspace_harness(dir.path()).unwrap(),
    )
}

async fn say(kernel: &LocalKernel, session: epicradle_types::SessionId, prompt: &str) {
    kernel
        .submit_turn(session, prompt.to_owned(), CancellationToken::new(), None)
        .await
        .unwrap();
}

/// Every provider rejects a tool result without its call, and a call without its result when
/// the conversation goes on.
fn assert_valid_request(messages: &[Message]) {
    assert!(
        messages.first().is_some_and(|m| m.role == Role::User),
        "a request starts with a user message"
    );
    let mut open: Vec<ToolCallId> = Vec::new();
    let mut seen: Vec<ToolCallId> = Vec::new();
    for message in messages {
        for block in &message.content {
            match block {
                ContentBlock::ToolUse { call } => {
                    assert!(
                        open.is_empty(),
                        "a new assistant message started before earlier tool calls had results"
                    );
                    open.push(call.id);
                    seen.push(call.id);
                }
                ContentBlock::ToolResult { call_id, .. } => {
                    assert!(seen.contains(call_id), "orphan tool result {call_id}");
                    open.retain(|id| id != call_id);
                }
                _ => {}
            }
        }
        if message.role == Role::Assistant && !open.is_empty() {
            // Calls opened by this message; they must be answered by the messages that follow.
        }
    }
    assert!(open.is_empty(), "tool calls without results: {open:?}");
}

/// What the kernel adds to the model's input besides the conversation: the turn's context and
/// the meter line. Each is stored where it was first sent, and tests that follow the
/// conversation itself leave them out.
fn is_injected(message: &Message) -> bool {
    // The operator's instructions are system messages. A request with one has it behind the
    // newest user messages.
    message.role == Role::System
        || (message.role == Role::User
            && message.trust == epicradle_types::TrustLevel::TrustedSystem
            && !message
                .joined_text()
                .starts_with("# Compacted Session History"))
}

fn texts(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .filter(|m| !is_injected(m))
        .map(Message::joined_text)
        .collect()
}

/// A threshold that makes the tail budget `tail` estimated tokens.
const fn threshold_for_tail(tail: usize) -> usize {
    tail * 4
}

#[tokio::test]
async fn explicit_compaction_keeps_the_newest_turns_word_for_word() {
    let dir = tempdir().unwrap();
    let provider = WindowProvider::new(None, |_, _| stop("noted"));
    let prompts: Vec<String> = (1..=5)
        .map(|i| {
            format!(
                "Turn {i} request: change `src/mod_{i}.rs` and keep error code E0{i}00.\n{}",
                "context words ".repeat(200)
            )
        })
        .collect();
    // Each turn is about 740 tokens, and the first also holds the kernel's own context (about
    // 210 tokens). The tail must hold two turns (1,480 tokens) but not turns 4, 5 and the short
    // turn 6 together (about 1,700), so the scenario holds from 1,480 to 1,680. This is the
    // middle. The upper end rises if the kernel's context grows.
    // The tool descriptions take part in the size estimate and change with the tool set, so the
    // scenario runs without tools: only the turns decide where the cut falls.
    let kernel = kernel_with_tools(&dir, provider.clone(), ToolRegistry::new())
        .with_auto_compact_tokens(threshold_for_tail(1580));
    let session = kernel.create_session("tail".into()).await.unwrap();
    for prompt in &prompts {
        say(&kernel, session.id, prompt).await;
    }
    let report = kernel.compact_session(session.id).await.unwrap();
    assert!(report.folded, "{}", report.summary);

    let events = kernel.load_events(session.id).await.unwrap();
    let starts: Vec<u64> = events
        .iter()
        .filter(|e| matches!(e.kind, EventKind::TurnStarted { .. }))
        .map(|e| e.seq)
        .collect();
    assert_eq!(starts.len(), 5);
    assert_eq!(
        report.through_seq,
        starts[3] - 1,
        "the cut is right before the fourth turn"
    );
    // The folded turns are quoted word for word in the checkpoint.
    for prompt in &prompts[..3] {
        assert!(report.summary.contains(prompt.trim()), "{}", report.summary);
    }
    // The next request replays the kept turns as they were, then the new prompt.
    say(&kernel, session.id, "Turn 6 request").await;
    let last = provider.requests().pop().unwrap();
    let seen = texts(&last);
    assert!(seen[0].contains("Compacted Session History"));
    assert_eq!(seen[1], prompts[3]);
    assert_eq!(seen[3], prompts[4]);
    assert!(seen.last().unwrap().starts_with("Turn 6 request"));
    assert!(
        !seen[1..].iter().any(|t| *t == prompts[0]),
        "a folded turn is not replayed as its own message"
    );
    assert_valid_request(&last);

    // Compacting again folds what no longer fits the tail and keeps the rest word for word. Turn
    // 6 holds the kernel's context again, because the first fold took the copy from turn 1, so
    // only turns 5 and 6 fit. Every folded request stays quoted word for word.
    let again = kernel.compact_session(session.id).await.unwrap();
    assert!(again.folded, "{}", again.summary);
    let events = kernel.load_events(session.id).await.unwrap();
    let second_newest_start = events
        .iter()
        .rev()
        .filter(|e| matches!(e.kind, EventKind::TurnStarted { .. }))
        .nth(1)
        .map(|e| e.seq)
        .unwrap();
    assert_eq!(
        again.through_seq,
        second_newest_start - 1,
        "{}",
        again.summary
    );
    for prompt in &prompts[..4] {
        assert!(again.summary.contains(prompt.trim()), "{}", again.summary);
    }
    assert!(
        !again.summary.contains(prompts[4].trim()) && !again.summary.contains("Turn 6 request"),
        "the newest turns are not folded: {}",
        again.summary
    );
    say(&kernel, session.id, "Turn 7 request").await;
    let last = provider.requests().pop().unwrap();
    let seen = texts(&last);
    assert!(seen[0].contains("Compacted Session History"));
    assert_eq!(seen[1], prompts[4]);
    assert_eq!(seen[2], "noted");
    assert_eq!(seen[3], "Turn 6 request");
    assert_eq!(seen[4], "noted");
    assert!(seen.last().unwrap().starts_with("Turn 7 request"));
    assert!(
        !seen[1..]
            .iter()
            .any(|t| prompts[..4].iter().any(|p| t.contains(p.trim()))),
        "a folded turn is not replayed as its own message: {seen:?}"
    );
    assert_valid_request(&last);
}

#[tokio::test]
async fn compacting_again_when_the_rest_fits_the_tail_folds_all_but_the_newest_turn() {
    let dir = tempdir().unwrap();
    let provider = WindowProvider::new(None, |_, _| stop("noted"));
    let prompts: Vec<String> = (1..=5)
        .map(|i| {
            format!(
                "Turn {i} request: change `src/mod_{i}.rs` and keep error code E0{i}00.\n{}",
                "context words ".repeat(200)
            )
        })
        .collect();
    // Each turn is about 850 tokens. A 2,400-token tail keeps the last two after the first fold,
    // and still holds turns 4, 5 and 6 together, because turn 6 is small even with the kernel's
    // context sent again after the fold.
    let kernel = kernel(&dir, provider.clone()).with_auto_compact_tokens(threshold_for_tail(2400));
    let session = kernel.create_session("fits".into()).await.unwrap();
    for prompt in &prompts {
        say(&kernel, session.id, prompt).await;
    }
    let first = kernel.compact_session(session.id).await.unwrap();
    assert!(first.folded, "{}", first.summary);
    say(&kernel, session.id, "Turn 6 request").await;

    // The rest fits the tail, yet an explicit compaction folds everything older than the newest
    // turn, which stays word for word. Every folded request stays quoted word for word.
    let again = kernel.compact_session(session.id).await.unwrap();
    assert!(again.folded, "{}", again.summary);
    let events = kernel.load_events(session.id).await.unwrap();
    let newest_start = events
        .iter()
        .rev()
        .find(|e| matches!(e.kind, EventKind::TurnStarted { .. }))
        .map(|e| e.seq)
        .unwrap();
    assert_eq!(again.through_seq, newest_start - 1, "{}", again.summary);
    for prompt in &prompts {
        assert!(again.summary.contains(prompt.trim()), "{}", again.summary);
    }
    assert!(
        !again.summary.contains("Turn 6 request"),
        "the newest turn is not folded: {}",
        again.summary
    );
    say(&kernel, session.id, "Turn 7 request").await;
    let last = provider.requests().pop().unwrap();
    let seen = texts(&last);
    assert_eq!(seen.len(), 4, "{seen:?}");
    assert!(seen[0].contains("Compacted Session History"));
    assert_eq!(seen[1], "Turn 6 request");
    assert_eq!(seen[2], "noted");
    assert!(seen[3].starts_with("Turn 7 request"));
    assert_valid_request(&last);
}

#[tokio::test]
async fn a_short_session_has_nothing_to_fold() {
    let dir = tempdir().unwrap();
    let kernel = kernel(&dir, WindowProvider::new(None, |_, _| stop("ok")));
    let session = kernel.create_session("short".into()).await.unwrap();
    say(&kernel, session.id, "only turn").await;
    let report = kernel.compact_session(session.id).await.unwrap();
    assert!(!report.folded);
    let events = kernel.load_events(session.id).await.unwrap();
    assert!(
        !events
            .iter()
            .any(|e| matches!(e.kind, EventKind::ContextCompacted { .. }))
    );
}

#[tokio::test]
async fn auto_compaction_before_a_turn_keeps_the_latest_turns_verbatim() {
    let dir = tempdir().unwrap();
    let provider = WindowProvider::new(None, |_, _| stop("noted"));
    let kernel = kernel(&dir, provider.clone()).with_auto_compact_tokens(threshold_for_tail(600));
    let session = kernel.create_session("auto".into()).await.unwrap();
    let prompts: Vec<String> = (1..=6)
        .map(|i| {
            format!(
                "Auto turn {i}: `path/to/file_{i}.txt` {}",
                "padding text ".repeat(70)
            )
        })
        .collect();
    for prompt in &prompts {
        say(&kernel, session.id, prompt).await;
    }
    let events = kernel.load_events(session.id).await.unwrap();
    let compactions: Vec<u64> = events
        .iter()
        .filter_map(|e| match e.kind {
            EventKind::ContextCompacted { through_seq, .. } => Some(through_seq),
            _ => None,
        })
        .collect();
    assert!(!compactions.is_empty(), "auto compaction ran");
    for through in compactions {
        let next = events.iter().find(|e| e.seq == through + 1).unwrap();
        assert!(
            matches!(next.kind, EventKind::TurnStarted { .. }),
            "an auto cut falls where a turn starts, found {:?}",
            next.kind.kind_name()
        );
    }
    let last = provider.requests().pop().unwrap();
    let seen = texts(&last);
    // The latest completed turn, the one before the new prompt, is replayed word for word.
    assert!(seen.iter().any(|t| *t == prompts[4]), "{seen:?}");
    assert!(seen.last().unwrap().starts_with(&prompts[5]));
    assert_valid_request(&last);
}

#[tokio::test]
async fn compaction_never_splits_a_tool_call_from_its_result() {
    let dir = tempdir().unwrap();
    for i in 0..4 {
        std::fs::write(
            dir.path().join(format!("f{i}.txt")),
            format!("file {i} body ").repeat(120),
        )
        .unwrap();
    }
    // Each prompt runs one tool call, then answers.
    let provider = WindowProvider::new(None, |_, request| {
        // Requests end with a meter message. Looking only at the last role
        // makes the mock repeat a read until the step limit on every turn.
        let answered = request
            .messages
            .iter()
            .rev()
            .find(|m| !matches!(&m.content[..], [ContentBlock::Text { text, .. }] if text.starts_with("[Meter |")))
            .is_some_and(|m| m.role == Role::Tool);
        if answered {
            stop("done")
        } else if request.tools.is_empty() {
            stop("summary")
        } else {
            let n = request
                .messages
                .iter()
                .filter(|m| m.role == Role::User)
                .count();
            tool("read_file", json!({ "path": format!("f{}.txt", n % 4) }))
        }
    });
    let kernel = kernel(&dir, provider.clone()).with_auto_compact_tokens(threshold_for_tail(700));
    let session = kernel.create_session("pairs".into()).await.unwrap();
    for i in 0..6 {
        say(&kernel, session.id, &format!("read a file, round {i}")).await;
    }
    kernel.compact_session(session.id).await.unwrap();
    let events = kernel.load_events(session.id).await.unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.kind, EventKind::ToolCallCompleted { .. }))
            .count(),
        6
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(
                e.kind,
                EventKind::TurnCompleted {
                    finish_reason: FinishReason::Stop,
                    ..
                }
            ))
            .count(),
        6
    );
    let through = events
        .iter()
        .rev()
        .find_map(|e| match e.kind {
            EventKind::ContextCompacted { through_seq, .. } => Some(through_seq),
            _ => None,
        })
        .unwrap();
    // No tool call is requested on one side of the cut and completed on the other.
    let mut requested_before = std::collections::HashSet::new();
    for env in events.iter().filter(|e| e.seq <= through) {
        if let EventKind::ToolCallRequested { call, .. } = &env.kind {
            requested_before.insert(call.id);
        }
    }
    for env in events.iter().filter(|e| e.seq > through) {
        if let EventKind::ToolCallCompleted { call_id, .. } = &env.kind {
            assert!(!requested_before.contains(call_id), "a pair was split");
        }
    }
    say(&kernel, session.id, "one more").await;
    for request in provider.requests() {
        assert_valid_request(&request);
    }
}

/// A prompt of about `n` tokens that is easy to recognise.
fn long_prompt(label: &str, n: usize) -> String {
    format!(
        "{label}\nKeep `src/{label}.rs` and `fn handle_{label}()` exactly.\n  two  spaces  and\ttabs stay.\nFail with error[E0599] at line 4711.\n{}",
        "detail ".repeat(n)
    )
}

#[tokio::test]
async fn user_prompts_survive_three_chained_compactions_word_for_word() {
    let dir = tempdir().unwrap();
    let provider = WindowProvider::new(None, |_, _| stop("ok"));
    let kernel = kernel(&dir, provider.clone()).with_auto_compact_tokens(threshold_for_tail(300));
    let session = kernel.create_session("chain".into()).await.unwrap();
    let prompts: Vec<String> = [
        "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf",
    ]
    .iter()
    .map(|label| long_prompt(label, 120))
    .collect();
    let mut summaries = Vec::new();
    for (i, prompt) in prompts.iter().enumerate() {
        say(&kernel, session.id, prompt).await;
        if i >= 2 && i % 2 == 0 {
            let report = kernel.compact_session(session.id).await.unwrap();
            if report.folded {
                summaries.push(report.summary);
            }
        }
    }
    assert!(summaries.len() >= 3, "three chained compactions ran");
    let last = summaries.last().unwrap();
    // Every prompt that was folded appears in the newest summary exactly as it was written,
    // with its spacing, even after three rounds of summary on summary.
    let events = kernel.load_events(session.id).await.unwrap();
    let through = events
        .iter()
        .rev()
        .find_map(|e| match e.kind {
            EventKind::ContextCompacted { through_seq, .. } => Some(through_seq),
            _ => None,
        })
        .unwrap();
    let mut folded = 0;
    for env in events.iter().filter(|e| e.seq <= through) {
        if let EventKind::TurnStarted { user_prompt, .. } = &env.kind {
            assert!(
                last.contains(user_prompt.trim()),
                "lost a request after chained compactions: {}\n{last}",
                &user_prompt[..20]
            );
            folded += 1;
        }
    }
    assert!(folded >= 3);
}

/// Window small enough that a long tool loop cannot fit, but large enough for any three steps.
const TINY_WINDOW: u64 = 30_000;

fn write_files(dir: &TempDir, count: usize) {
    for i in 0..count {
        let body = (0..160)
            .map(|line| format!("file {i} line {line} with some words to count"))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(dir.path().join(format!("f{i}.txt")), body).unwrap();
    }
}

#[tokio::test]
async fn in_turn_compaction_lets_a_long_tool_loop_finish_in_a_small_window() {
    const STEPS: usize = 20;
    let dir = tempdir().unwrap();
    write_files(&dir, STEPS);
    let prompt =
        "Read every file f0..f19 in order and report the totals. KEEP_THIS_PROMPT_EXACTLY_7731";
    let provider = WindowProvider::new(Some(TINY_WINDOW), |_, request| {
        if request.tools.is_empty() {
            return stop("summary of the work");
        }
        let results = request
            .messages
            .iter()
            .filter(|m| m.role == Role::Tool)
            .count();
        // The step number is kept in the file name the model asked for last.
        let last_read = request
            .messages
            .iter()
            .flat_map(|m| &m.content)
            .filter_map(|b| match b {
                ContentBlock::ToolUse { call } => {
                    call.arguments["path"].as_str().map(str::to_owned)
                }
                _ => None,
            })
            .next_back();
        let next = last_read
            .and_then(|p| {
                p.trim_start_matches('f')
                    .trim_end_matches(".txt")
                    .parse::<usize>()
                    .ok()
            })
            .map_or(0, |n| n + 1);
        let _ = results;
        if next >= STEPS {
            stop("all files read")
        } else {
            tool("read_file", json!({ "path": format!("f{next}.txt") }))
        }
    });
    let kernel = kernel(&dir, provider.clone());
    let session = kernel.create_session("loop".into()).await.unwrap();
    let finish = kernel
        .submit_turn(session.id, prompt.into(), CancellationToken::new(), None)
        .await
        .unwrap();
    assert_eq!(finish, FinishReason::Stop);

    let events = kernel.load_events(session.id).await.unwrap();
    let compactions: Vec<&epicradle_types::EventEnvelope> = events
        .iter()
        .filter(|e| matches!(e.kind, EventKind::ContextCompacted { .. }))
        .collect();
    assert!(!compactions.is_empty(), "the turn compacted itself");
    let turn_start = events
        .iter()
        .find(|e| matches!(e.kind, EventKind::TurnStarted { .. }))
        .unwrap()
        .seq;
    for env in &compactions {
        assert!(env.seq > turn_start, "compacted inside the turn");
        let EventKind::ContextCompacted { through_seq, .. } = &env.kind else {
            unreachable!()
        };
        let next = events.iter().find(|e| e.seq == through_seq + 1).unwrap();
        assert!(
            matches!(next.kind, EventKind::AssistantMessage { .. }),
            "an in-turn cut falls where a step starts, found {}",
            next.kind.kind_name()
        );
    }
    // No ErrorOccurred, and every request the provider saw was valid and kept the prompt.
    assert!(
        !events
            .iter()
            .any(|e| matches!(e.kind, EventKind::ErrorOccurred { .. })),
        "{events:#?}"
    );
    let requests = provider.requests();
    for request in &requests {
        assert_valid_request(request);
        let seen = texts(request);
        assert!(
            seen.iter().any(|t| t.contains(prompt)),
            "the request lost the user's prompt"
        );
    }
    // After a compaction the prompt comes back labelled and unchanged, then the newest steps.
    let after = requests
        .iter()
        .find(|r| texts(r)[0].contains("Compacted Session History"))
        .expect("a request used the checkpoint");
    let seen = texts(after);
    let current = seen
        .iter()
        .position(|t| t.contains("Current request"))
        .unwrap_or_else(|| panic!("the prompt is re-injected: {seen:?}"));
    assert!(seen[current].ends_with(prompt));
    assert_eq!(after[current].role, Role::User);
    assert!(
        after
            .iter()
            .any(|m| m.role == Role::Assistant && !m.content.is_empty()),
        "the newest steps stay"
    );
}

#[tokio::test]
async fn fold_context_folds_older_steps_and_keeps_the_newest_ones() {
    let dir = tempdir().unwrap();
    write_files(&dir, 6);
    let prompt = "Read f0..f5, then fold your context, then finish. FOLD_PROMPT_9912";
    let provider = WindowProvider::new(Some(TINY_WINDOW), |_, request| {
        if request.tools.is_empty() {
            return stop("summary");
        }
        let reads = request
            .messages
            .iter()
            .flat_map(|m| &m.content)
            .filter(|b| matches!(b, ContentBlock::ToolResult { .. }))
            .count();
        match reads {
            0..=5 => tool("read_file", json!({ "path": format!("f{reads}.txt") })),
            6 => tool("fold_context", json!({ "summary_focus": "file totals" })),
            _ => stop("finished"),
        }
    });
    // The window leaves room for all six reads, so only fold_context compacts. Its tail budget
    // of 6,000 tokens keeps the newest three.
    let kernel = kernel(&dir, provider.clone());
    let session = kernel.create_session("fold".into()).await.unwrap();
    say(&kernel, session.id, prompt).await;
    let events = kernel.load_events(session.id).await.unwrap();
    let fold = events
        .iter()
        .find_map(|e| match &e.kind {
            EventKind::ToolCallCompleted {
                tool_name, output, ..
            } if tool_name == "fold_context" => Some(output.content.clone()),
            _ => None,
        })
        .expect("fold_context ran");
    assert!(fold.contains("\"folded\":true"), "{fold}");
    let last = provider.requests().pop().unwrap();
    assert_valid_request(&last);
    let seen = texts(&last);
    assert!(seen[0].contains("Compacted Session History"), "{seen:?}");
    let current = seen
        .iter()
        .position(|t| t.contains("Current request"))
        .unwrap_or_else(|| panic!("the prompt is re-injected: {seen:?}"));
    assert!(seen[current].ends_with(prompt));
    // The step that called fold_context and its result are kept.
    let tail_results = last
        .iter()
        .flat_map(|m| &m.content)
        .filter(|b| matches!(b, ContentBlock::ToolResult { .. }))
        .count();
    assert!(tail_results >= 1);
}

/// What a request holds of tool results and text, whole.
fn everything(messages: &[Message]) -> String {
    let mut out = String::new();
    for message in messages {
        for block in &message.content {
            match block {
                ContentBlock::Text { text, .. } => out.push_str(text),
                ContentBlock::ToolResult { output, .. } => out.push_str(&output.content),
                _ => {}
            }
        }
        out.push('\n');
    }
    out
}

#[tokio::test]
async fn one_long_finished_turn_is_folded_in_part_and_the_report_says_how_much_context_is_left() {
    let dir = tempdir().unwrap();
    for i in 0..10 {
        let line = "let value = compute(argument, \"some text\");\n";
        let body: String = (0..900)
            .map(|n| format!("{n}: {line}"))
            .collect::<Vec<_>>()
            .concat();
        std::fs::write(
            dir.path().join(format!("f{i}.rs")),
            format!("// FILE_{i}_MARK\n{body}"),
        )
        .unwrap();
    }
    let provider = WindowProvider::new(Some(1_000_000), |n, _| {
        if n < 10 {
            tool("read_file", json!({"path": format!("f{n}.rs")}))
        } else {
            stop("Read all ten files.")
        }
    });
    let kernel = kernel(&dir, provider.clone());
    let session = kernel.create_session("long".into()).await.unwrap();
    say(
        &kernel,
        session.id,
        "Read all ten files and tell me what they do.",
    )
    .await;
    let before = kernel.session_meter(session.id).await.unwrap();
    assert!(
        before.est_context_tokens > 100_000,
        "one turn of ten big reads: {}",
        before.est_context_tokens
    );

    let report = kernel.compact_session(session.id).await.unwrap();
    assert!(report.folded, "{}", report.summary);
    assert_eq!(report.context_before_tokens, before.est_context_tokens);
    let after = kernel.session_meter(session.id).await.unwrap();
    assert_eq!(report.context_after_tokens, after.est_context_tokens);
    assert_eq!(report.context_window, 1_000_000);
    assert!(
        after.est_context_tokens + 50_000 < before.est_context_tokens,
        "the context drops by more than 50k: {} -> {}",
        before.est_context_tokens,
        after.est_context_tokens
    );
    let said = report.describe();
    assert!(said.contains('→') && said.contains("% of 1.0M"), "{said}");

    // Folding again straight away has nothing left to take.
    let again = kernel.compact_session(session.id).await.unwrap();
    assert!(!again.folded, "{}", again.summary);
    assert_eq!(again.context_after_tokens, again.context_before_tokens);
    assert!(again.describe().contains("Context stays at"));

    // The next request is valid, keeps the newest reads word for word, drops the oldest, and
    // still carries the request the long turn answered.
    say(&kernel, session.id, "And now the next question.").await;
    let last = provider.requests().pop().unwrap();
    assert_valid_request(&last);
    let seen = everything(&last);
    assert!(seen.contains("FILE_9_MARK"), "the newest read is kept");
    assert!(!seen.contains("FILE_0_MARK"), "the oldest read is folded");
    assert!(
        seen.contains("Read all ten files and tell me what they do."),
        "the request survives the fold"
    );
    assert!(seen.contains("Current request at the checkpoint"));
}
