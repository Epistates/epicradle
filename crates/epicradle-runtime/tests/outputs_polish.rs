//! Large tool output, the step limit, long commands and injected notes.
//!
//! A scripted provider answers every request and records it, so each test reads exactly what
//! the model was sent.

use std::fmt::Write as _;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use epicradle_harness::load_workspace_harness;
use epicradle_runtime::process_manager::BackgroundProcessManager;
use epicradle_runtime::{
    ApprovalMode, KernelConfig, KernelService, LlmProvider, LocalKernel, ProviderCallContext,
    ProviderDelta, ProviderRequest, ProviderStream, RuntimeError, Tool, ToolContext, ToolExecution,
    ToolRegistry, TurnOptions,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::{
    AgentClass, BudgetLimits, ContentBlock, EventKind, FinishReason, MemoryFact, MemoryFactId,
    MemoryFactStatus, MemoryTier, Role, ToolCall, ToolCallId, ToolOutput, TrustLevel, UsageMetrics,
};
use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};
use tokio_util::sync::CancellationToken;

type Step = Result<ProviderDelta, RuntimeError>;
type Script = dyn Fn(usize, &ProviderRequest, &ProviderCallContext) -> Vec<Step> + Send + Sync;

struct Scripted {
    calls: AtomicUsize,
    requests: Mutex<Vec<ProviderRequest>>,
    forbid_tools: Mutex<Vec<bool>>,
    script: Box<Script>,
}

impl Scripted {
    fn new(
        script: impl Fn(usize, &ProviderRequest, &ProviderCallContext) -> Vec<Step>
        + Send
        + Sync
        + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            requests: Mutex::new(Vec::new()),
            forbid_tools: Mutex::new(Vec::new()),
            script: Box::new(script),
        })
    }

    fn requests(&self) -> Vec<ProviderRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl LlmProvider for Scripted {
    fn name(&self) -> &'static str {
        "mock"
    }

    #[allow(clippy::unnecessary_literal_bound)]
    fn model(&self) -> &str {
        "claude-sonnet-5-5"
    }

    fn estimate_cost_usd(&self, _usage: UsageMetrics) -> f64 {
        0.0
    }

    fn stream_with_context(
        &self,
        request: ProviderRequest,
        context: ProviderCallContext,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<ProviderStream, RuntimeError>> + Send + '_>>
    {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        self.forbid_tools
            .lock()
            .unwrap()
            .push(context.forbid_tool_calls);
        let steps = (self.script)(n, &request, &context);
        self.requests.lock().unwrap().push(request);
        Box::pin(async move { Ok(Box::pin(futures::stream::iter(steps)) as ProviderStream) })
    }

    fn stream_turn(
        &self,
        request: ProviderRequest,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<ProviderStream, RuntimeError>> + Send + '_>>
    {
        self.stream_with_context(request, ProviderCallContext::new(None))
    }
}

fn say(text: &str) -> Vec<Step> {
    vec![
        Ok(ProviderDelta::TextDelta(text.into())),
        Ok(ProviderDelta::Done(FinishReason::Stop)),
    ]
}

fn call(name: &str, args: Value) -> Vec<Step> {
    vec![
        Ok(ProviderDelta::ToolUse(ToolCall::new(
            ToolCallId::new(),
            name,
            args,
        ))),
        Ok(ProviderDelta::Done(FinishReason::ToolUse)),
    ]
}

fn kernel_over(
    dir: &TempDir,
    provider: Arc<dyn LlmProvider>,
    registry: ToolRegistry,
) -> LocalKernel {
    LocalKernel::new(
        KernelConfig {
            workspace: dir.path().to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AutoApproveAll,
            max_tokens: 512,
        },
        EventStore::open(&dir.path().join("events-test.db")).unwrap(),
        CasStore::open(dir.path().join(".cas")).unwrap(),
        provider,
        registry,
        load_workspace_harness(dir.path()).unwrap(),
    )
}

async fn run(
    kernel: &LocalKernel,
    session: epicradle_types::SessionId,
    prompt: &str,
) -> FinishReason {
    kernel
        .submit_turn(session, prompt.to_owned(), CancellationToken::new(), None)
        .await
        .unwrap()
}

/// The text of the newest tool result in a request.
fn last_tool_result(request: &ProviderRequest) -> String {
    request
        .messages
        .iter()
        .rev()
        .find_map(|m| {
            m.content.iter().find_map(|block| match block {
                ContentBlock::ToolResult { output, .. } if m.role == Role::Tool => {
                    Some(output.content.clone())
                }
                _ => None,
            })
        })
        .expect("a tool result in the request")
}

/// The reference a note about left-out lines gives for `read_output`.
fn reference_in(text: &str) -> String {
    let at = text.find("\"ref\": \"").unwrap_or_else(|| {
        panic!(
            "a read_output reference in: {}",
            &text[..text.len().min(600)]
        )
    }) + 8;
    text[at..].chars().take_while(|c| *c != '"').collect()
}

fn meter_of(request: &ProviderRequest) -> String {
    request
        .messages
        .iter()
        .rev()
        .map(epicradle_types::Message::joined_text)
        .find(|t| t.starts_with("[Meter"))
        .expect("a meter message")
}

fn write_long_file(dir: &TempDir, name: &str, lines: usize) {
    let body = (1..=lines).fold(String::new(), |mut body, n| {
        let _ = writeln!(body, "line {n} payload payload payload");
        body
    });
    std::fs::write(dir.path().join(name), body).unwrap();
}

// ---------------------------------------------------------------------------------------------
// Item 1: one mechanism for large tool output.
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_long_file_read_keeps_its_start_inline_and_the_rest_is_readable() {
    let dir = tempdir().unwrap();
    write_long_file(&dir, "big.txt", 6_000);
    let provider = Scripted::new(|n, req, _| match n {
        0 => call("read_file", json!({"path": "big.txt"})),
        1 => {
            let reference = reference_in(&last_tool_result(req));
            call(
                "read_output",
                json!({"ref": reference, "start_line": 5000, "end_line": 5003}),
            )
        }
        _ => say("read it"),
    });
    let kernel = kernel_over(&dir, provider.clone(), ToolRegistry::with_builtins());
    let session = kernel.create_session("long file".into()).await.unwrap();
    run(&kernel, session.id, "Read big.txt").await;

    let requests = provider.requests();
    let first = last_tool_result(&requests[1]);
    assert!(first.contains("File: big.txt (6000 lines,"), "{first}");
    assert!(
        first.contains("   1: line 1 payload"),
        "the start stays inline"
    );
    assert!(
        !first.contains("line 5000 payload"),
        "the middle is not inline"
    );
    assert!(first.contains("are not shown here"), "{first}");
    assert!(first.contains("read_output"));
    assert!(
        !first.contains("recall"),
        "no instruction the model cannot follow"
    );
    // A file keeps mostly its start: far more of it than of the end.
    assert!(
        first.contains("line 100 payload"),
        "more than a few lines of the start stay"
    );
    let second = last_tool_result(&requests[2]);
    assert!(second.contains("line 5000 payload"), "{second}");
    assert!(second.contains("line 5002 payload"), "{second}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_failing_command_log_keeps_its_errors_inline_and_the_middle_is_searchable() {
    let dir = tempdir().unwrap();
    let provider = Scripted::new(|n, req, _| match n {
        0 => call(
            "shell",
            json!({"command": "seq 1 300000; echo 'error[E0425]: cannot find value x' >&2; exit 1"}),
        ),
        1 => {
            let reference = reference_in(&last_tool_result(req));
            call(
                "read_output",
                json!({"ref": reference, "pattern": "^150000$"}),
            )
        }
        _ => say("found it"),
    });
    let kernel = kernel_over(&dir, provider.clone(), ToolRegistry::with_builtins());
    let session = kernel.create_session("failing log".into()).await.unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel::<epicradle_runtime::ApprovalRequest>(4);
    let approver = tokio::spawn(async move {
        while let Some(request) = rx.recv().await {
            // The shell needs an approval; reading stored output must not.
            assert_eq!(request.tool_name, "shell");
            let _ = request
                .reply
                .send(epicradle_types::ApprovalDecision::AllowOnce);
        }
    });
    kernel
        .submit_turn(
            session.id,
            "Build it".into(),
            CancellationToken::new(),
            Some(tx),
        )
        .await
        .unwrap();
    approver.await.unwrap();

    let requests = provider.requests();
    let log = last_tool_result(&requests[1]);
    assert!(log.contains("exit: 1"), "{log}");
    assert!(
        log.contains("error[E0425]"),
        "the error at the end stays inline"
    );
    assert!(log.contains("300000"), "the end of the output stays inline");
    assert!(!log.contains("\n150000\n"), "the middle is left out");
    assert!(log.contains("are not shown here"));
    let found = last_tool_result(&requests[2]);
    assert!(found.contains("150000"), "{found}");
}

#[tokio::test]
async fn another_session_cannot_read_the_stored_output() {
    let dir = tempdir().unwrap();
    write_long_file(&dir, "big.txt", 6_000);
    let reference = Arc::new(Mutex::new(String::new()));
    let seen = reference.clone();
    let provider = Scripted::new(move |n, req, _| {
        let second_session = req
            .messages
            .iter()
            .any(|m| m.joined_text().contains("SESSION_B"));
        if second_session {
            return if n < 4 && !req.messages.iter().any(|m| m.role == Role::Tool) {
                call(
                    "read_output",
                    json!({"ref": seen.lock().unwrap().clone(), "start_line": 1, "end_line": 5}),
                )
            } else {
                say("done")
            };
        }
        match n {
            0 => call("read_file", json!({"path": "big.txt"})),
            1 => {
                *seen.lock().unwrap() = reference_in(&last_tool_result(req));
                say("done")
            }
            _ => say("done"),
        }
    });
    let kernel = kernel_over(&dir, provider.clone(), ToolRegistry::with_builtins());
    let a = kernel.create_session("a".into()).await.unwrap();
    let b = kernel.create_session("b".into()).await.unwrap();
    run(&kernel, a.id, "Read big.txt").await;
    assert!(!reference.lock().unwrap().is_empty());
    run(&kernel, b.id, "SESSION_B: read the output").await;

    let events = kernel.load_events(b.id).await.unwrap();
    let denied = events.iter().any(|e| {
        matches!(&e.kind, EventKind::ToolCallCompleted { tool_name, output, .. }
            if tool_name == "read_output"
                && output.is_error
                && output.content.contains("No stored result has that reference"))
    });
    assert!(denied, "the other session must not read the output");
    let leaked = events.iter().any(|e| {
        matches!(&e.kind, EventKind::ToolCallCompleted { output, .. }
            if output.content.contains("payload payload"))
    });
    assert!(!leaked);
}

struct UntrustedNoise;

impl Tool for UntrustedNoise {
    fn definition(&self) -> epicradle_types::ToolDefinition {
        epicradle_types::ToolDefinition {
            name: "web_noise".into(),
            description: "Returns long text from outside.".into(),
            input_schema: json!({"type": "object"}),
            read_only: true,
        }
    }

    fn execute<'a>(
        &'a self,
        _ctx: &'a ToolContext,
        _args: Value,
    ) -> epicradle_runtime::tools::ToolFuture<'a> {
        Box::pin(async move {
            let text = (1..=4_000).fold(String::new(), |mut text, n| {
                let _ = writeln!(text, "page line {n} with some words to fill the line");
                text
            });
            let mut output = ToolOutput::ok(text);
            output.trust = TrustLevel::UntrustedExternal;
            Ok(ToolExecution {
                output,
                snapshots: Vec::new(),
            })
        })
    }
}

#[tokio::test]
async fn untrusted_output_stays_untrusted_when_read_back() {
    let dir = tempdir().unwrap();
    let provider = Scripted::new(|n, req, _| match n {
        0 => call("web_noise", json!({})),
        1 => {
            let reference = reference_in(&last_tool_result(req));
            call(
                "read_output",
                json!({"ref": reference, "start_line": 2000, "end_line": 2002}),
            )
        }
        _ => say("done"),
    });
    let mut registry = ToolRegistry::with_builtins();
    registry.register(Arc::new(UntrustedNoise));
    let kernel = kernel_over(&dir, provider.clone(), registry);
    let session = kernel.create_session("web".into()).await.unwrap();
    run(&kernel, session.id, "Look at the page").await;

    let events = kernel.load_events(session.id).await.unwrap();
    let read_back = events
        .iter()
        .find_map(|e| match &e.kind {
            EventKind::ToolCallCompleted {
                tool_name, output, ..
            } if tool_name == "read_output" => Some(output.clone()),
            _ => None,
        })
        .expect("read_output ran");
    assert!(!read_back.is_error, "{}", read_back.content);
    assert!(read_back.content.contains("page line 2000"));
    assert_eq!(read_back.trust, TrustLevel::UntrustedExternal);
    // The message the model receives carries the same trust level.
    let last = provider.requests().pop().unwrap();
    let tool_message = last
        .messages
        .iter()
        .rev()
        .find(|m| m.role == Role::Tool)
        .unwrap();
    assert_eq!(tool_message.trust, TrustLevel::UntrustedExternal);
}

#[tokio::test]
async fn replayed_output_is_identical_after_the_session_changes_model() {
    let dir = tempdir().unwrap();
    write_long_file(&dir, "big.txt", 6_000);
    let provider = Scripted::new(|n, _, _| match n {
        0 => call("read_file", json!({"path": "big.txt"})),
        _ => say("done"),
    });
    let kernel = kernel_over(&dir, provider.clone(), ToolRegistry::with_builtins());
    let session = kernel.create_session("switch".into()).await.unwrap();
    run(&kernel, session.id, "Read big.txt").await;
    kernel
        .set_session_role_model(
            session.id,
            AgentClass::Orchestrator,
            "mock/some-small-model".into(),
        )
        .unwrap();
    run(&kernel, session.id, "And now?").await;

    let requests = provider.requests();
    let before = last_tool_result(&requests[1]);
    let after = requests
        .last()
        .unwrap()
        .messages
        .iter()
        .find_map(|m| {
            m.content.iter().find_map(|block| match block {
                ContentBlock::ToolResult { output, .. } => Some(output.content.clone()),
                _ => None,
            })
        })
        .unwrap();
    assert!(before.contains("are not shown here"));
    assert_eq!(before, after, "a replay is byte for byte what was sent");
    // The budget does depend on the window, so only the stored text keeps this stable.
    assert_ne!(
        epicradle_runtime::compaction::inline_output_budget_tokens(16_000),
        epicradle_runtime::compaction::inline_output_budget_tokens(1_000_000)
    );
}

#[test]
fn an_event_stored_before_the_change_still_loads() {
    let old = json!({
        "type": "tool_call_completed",
        "turn_id": epicradle_types::TurnId::new(),
        "call_id": ToolCallId::new(),
        "tool_name": "shell",
        "output": ToolOutput::ok("exit: 0"),
        "duration_ms": 3
    });
    let kind: EventKind = serde_json::from_value(old).expect("an old event loads");
    match kind {
        EventKind::ToolCallCompleted {
            output,
            full_output,
            ..
        } => {
            assert_eq!(output.content, "exit: 0");
            assert!(full_output.is_none());
        }
        other => panic!("unexpected event {other:?}"),
    }
    // An event without a stored copy does not write the field.
    let new = EventKind::ToolCallCompleted {
        turn_id: epicradle_types::TurnId::new(),
        call_id: ToolCallId::new(),
        tool_name: "shell".into(),
        output: ToolOutput::ok("x"),
        duration_ms: 1,
        full_output: None,
    };
    assert!(!serde_json::to_string(&new).unwrap().contains("full_output"));
}

#[test]
fn the_inline_budget_follows_the_window_within_its_bounds() {
    use epicradle_runtime::compaction::inline_output_budget_tokens as budget;
    assert_eq!(budget(200_000), 5_000);
    assert_eq!(budget(32_000), 4_000);
    assert_eq!(budget(1_000_000), 20_000);
    assert_eq!(budget(10_000_000), 20_000);
    // A tiny window never gives a result more than an eighth of it.
    assert_eq!(budget(8_000), 1_000);
}

// ---------------------------------------------------------------------------------------------
// Item 2: the step limit.
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_turn_that_runs_out_of_steps_ends_with_a_final_answer() {
    let dir = tempdir().unwrap();
    let provider = Scripted::new(|_, _, ctx| {
        if ctx.forbid_tool_calls {
            say("Done: A. Remaining: B. Continue with C.")
        } else {
            call("list_dir", json!({"path": "."}))
        }
    });
    let kernel =
        kernel_over(&dir, provider.clone(), ToolRegistry::with_builtins()).with_max_steps(3);
    let session = kernel.create_session("limit".into()).await.unwrap();
    let reason = run(&kernel, session.id, "Keep going").await;
    assert_eq!(reason, FinishReason::StepLimit);

    let requests = provider.requests();
    assert_eq!(requests.len(), 4, "three steps with tools, then the answer");
    assert_eq!(
        *provider.forbid_tools.lock().unwrap(),
        vec![false, false, false, true]
    );
    assert!(meter_of(&requests[0]).contains("step 1 of 3"));
    assert!(meter_of(&requests[1]).contains("step 2 of 3"));
    assert!(meter_of(&requests[1]).contains("1 more step with tools"));
    assert!(meter_of(&requests[2]).contains("step 3 of 3"));
    assert!(meter_of(&requests[2]).contains("last step"));
    let last_meter = meter_of(&requests[3]);
    assert!(last_meter.contains("no tools"), "{last_meter}");
    assert!(last_meter.contains("what is done, what remains and how to continue"));
    for gone in ["cp ", "wall ", "cost $"] {
        assert!(
            !last_meter.contains(gone),
            "the meter carries only what the model can act on: {last_meter}"
        );
    }
    let events = kernel.load_events(session.id).await.unwrap();
    let answer = events
        .iter()
        .rev()
        .find_map(|e| match &e.kind {
            EventKind::AssistantMessage { message, .. } => Some(message.joined_text()),
            _ => None,
        })
        .unwrap();
    assert_eq!(answer, "Done: A. Remaining: B. Continue with C.");
}

#[tokio::test]
async fn the_step_limit_is_read_from_the_global_settings_only() {
    let dir = tempdir().unwrap();
    let home = tempdir().unwrap();
    std::fs::write(home.path().join("config.json"), r#"{"max_steps": 2}"#).unwrap();
    let provider = Scripted::new(|_, _, ctx| {
        if ctx.forbid_tool_calls {
            say("stopped")
        } else {
            call("list_dir", json!({"path": "."}))
        }
    });
    let kernel = kernel_over(&dir, provider.clone(), ToolRegistry::with_builtins())
        .with_global_settings(home.path());
    let session = kernel.create_session("config".into()).await.unwrap();
    assert_eq!(
        run(&kernel, session.id, "Go").await,
        FinishReason::StepLimit
    );
    assert_eq!(provider.requests().len(), 3);
}

#[tokio::test]
async fn a_worker_that_hits_the_step_limit_returns_its_final_answer_with_a_note() {
    let dir = tempdir().unwrap();
    let provider = Scripted::new(|_, req, ctx| {
        let is_worker = req
            .messages
            .iter()
            .any(|m| m.joined_text().contains("WORKER_TASK"));
        if is_worker {
            return if ctx.forbid_tool_calls {
                say("WORKER_FINAL: half done, the rest is the parser")
            } else {
                call("list_dir", json!({"path": "."}))
            };
        }
        if req.messages.iter().any(|m| m.role == Role::Tool) {
            say("parent done")
        } else {
            call(
                "session_spawn",
                json!({"task": "WORKER_TASK: map the code", "wait": true}),
            )
        }
    });
    let kernel =
        kernel_over(&dir, provider.clone(), ToolRegistry::with_builtins()).with_max_steps(2);
    let session = kernel.create_session("parent".into()).await.unwrap();
    run(&kernel, session.id, "PARENT_TASK").await;

    let events = kernel.load_events(session.id).await.unwrap();
    let result = events
        .iter()
        .find_map(|e| match &e.kind {
            EventKind::ToolCallCompleted {
                tool_name, output, ..
            } if tool_name == "session_spawn" => Some(output.clone()),
            _ => None,
        })
        .expect("the delegation finished");
    assert!(!result.is_error, "{}", result.content);
    assert!(
        result.content.contains("WORKER_FINAL: half done"),
        "{}",
        result.content
    );
    assert!(
        result.content.contains("step limit"),
        "the note says it stopped at the limit: {}",
        result.content
    );
}

// ---------------------------------------------------------------------------------------------
// Item 3: long-running commands.
// ---------------------------------------------------------------------------------------------

fn tool_context(dir: &std::path::Path) -> ToolContext {
    ToolContext {
        workspace_root: std::fs::canonicalize(dir).unwrap(),
        cas: Arc::new(CasStore::open(dir.join(".cas")).unwrap()),
        mcp_router: None,
        processes: Some(Arc::new(BackgroundProcessManager::new())),
        repo_trusted: true,
        strict_sandbox: false,
        session_id: None,
        read_paths: None,
        extra_write_roots: Vec::new(),
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_command_that_times_out_returns_what_it_wrote_and_what_to_do() {
    let dir = tempdir().unwrap();
    let ctx = tool_context(dir.path());
    let shell = ToolRegistry::with_builtins().get("shell").unwrap();
    let started = Instant::now();
    let done = shell
        .execute(
            &ctx,
            json!({"command": "echo partial-line; echo to-stderr >&2; sleep 30", "timeout_secs": 1}),
        )
        .await
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "the process tree is killed at the timeout"
    );
    assert!(done.output.is_error);
    let text = &done.output.content;
    assert!(text.contains("partial-line"), "{text}");
    assert!(text.contains("to-stderr"), "{text}");
    assert!(text.contains("timed out after 1s"), "{text}");
    assert!(text.contains("timeout_secs"), "{text}");
    assert!(text.contains("bg_process"), "{text}");
}

#[test]
fn the_shell_accepts_up_to_an_hour_and_says_what_it_really_does() {
    let def = ToolRegistry::with_builtins()
        .get("shell")
        .unwrap()
        .definition();
    assert_eq!(
        def.input_schema["properties"]["timeout_secs"]["maximum"],
        3600
    );
    let words = &def.description;
    assert!(words.contains("no network"), "{words}");
    assert!(words.contains("120"));
    assert!(words.contains("3600"));
    assert!(words.contains("bg_process"));
    assert!(words.contains("read_output"));
    assert!(!words.contains("Do NOT use `shell`"));
    let script = ToolRegistry::with_builtins()
        .get("run_harness_script")
        .unwrap()
        .definition();
    assert_eq!(
        script.input_schema["properties"]["timeout_secs"]["maximum"],
        3600
    );
}

#[cfg(unix)]
#[tokio::test]
async fn waiting_on_a_background_process_returns_when_it_exits() {
    let dir = tempdir().unwrap();
    let ctx = tool_context(dir.path());
    let bg = ToolRegistry::with_builtins().get("bg_process").unwrap();
    let started = bg
        .execute(
            &ctx,
            json!({"action": "start", "command": "sleep 1; echo build-finished"}),
        )
        .await
        .unwrap();
    assert!(!started.output.is_error, "{}", started.output.content);
    let id = serde_json::from_str::<Value>(&started.output.content).unwrap()["process_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let waited = Instant::now();
    let read = bg
        .execute(
            &ctx,
            json!({"action": "read", "process_id": id, "wait_ms": 100_000}),
        )
        .await
        .unwrap();
    assert!(
        waited.elapsed() < Duration::from_secs(30),
        "one read waits out a short job, took {:?}",
        waited.elapsed()
    );
    assert!(
        read.output.content.contains("build-finished"),
        "{}",
        read.output.content
    );
    assert!(
        read.output.content.contains("exited"),
        "{}",
        read.output.content
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_background_read_returns_as_soon_as_new_output_arrives() {
    let dir = tempdir().unwrap();
    let ctx = tool_context(dir.path());
    let bg = ToolRegistry::with_builtins().get("bg_process").unwrap();
    let started = bg
        .execute(
            &ctx,
            json!({"action": "start", "command": "sleep 1; echo first-line; sleep 60"}),
        )
        .await
        .unwrap();
    let id = serde_json::from_str::<Value>(&started.output.content).unwrap()["process_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let waited = Instant::now();
    let read = bg
        .execute(
            &ctx,
            json!({"action": "read", "process_id": id, "wait_ms": 100_000}),
        )
        .await
        .unwrap();
    assert!(
        waited.elapsed() < Duration::from_secs(20),
        "returned on new output, took {:?}",
        waited.elapsed()
    );
    assert!(read.output.content.contains("first-line"));
    assert!(read.output.content.contains("running"));
    bg.execute(&ctx, json!({"action": "stop", "process_id": id}))
        .await
        .unwrap();
}

// ---------------------------------------------------------------------------------------------
// Item 4: injected notes.
// ---------------------------------------------------------------------------------------------

fn skill_workspace(dir: &TempDir, body: &str) {
    let skill = dir.path().join(".agents/skills/report");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        format!("---\nname: report\ndescription: Make a report\n---\n{body}\n"),
    )
    .unwrap();
}

fn count_text(request: &ProviderRequest, needle: &str) -> usize {
    request
        .messages
        .iter()
        .filter(|m| m.joined_text().contains(needle))
        .count()
}

#[tokio::test]
async fn a_skill_is_sent_again_only_when_it_changed_or_was_folded_away() {
    let dir = tempdir().unwrap();
    skill_workspace(&dir, "REPORT_STEPS_V1");
    let provider = Scripted::new(|_, _, _| say("ok"));
    let kernel = kernel_over(&dir, provider.clone(), ToolRegistry::new());
    let session = kernel.create_session("skills".into()).await.unwrap();
    run(&kernel, session.id, "/skill report\nfirst").await;
    run(&kernel, session.id, "/skill report\nsecond").await;
    let requests = provider.requests();
    assert_eq!(
        count_text(&requests[1], "REPORT_STEPS_V1"),
        1,
        "the second turn does not repeat the skill"
    );

    // Changed text is sent again.
    skill_workspace(&dir, "REPORT_STEPS_V2");
    kernel.reload_workspace_harness().unwrap();
    run(&kernel, session.id, "/skill report\nthird").await;
    let requests = provider.requests();
    let last = requests.last().unwrap();
    assert_eq!(
        count_text(last, "REPORT_STEPS_V2"),
        1,
        "the new text arrives"
    );

    // After a compaction folds the copies away, the skill is sent once more.
    kernel.compact_session(session.id).await.unwrap();
    run(&kernel, session.id, "/skill report\nfourth").await;
    let requests = provider.requests();
    let last = requests.last().unwrap();
    assert_eq!(
        count_text(last, "REPORT_STEPS_V2"),
        1,
        "the folded copy is replaced by a fresh one"
    );
}

#[tokio::test]
async fn memory_facts_beyond_the_limit_are_reported_not_dropped_silently() {
    let dir = tempdir().unwrap();
    let mut store = EventStore::open(&dir.path().join("events-test.db")).unwrap();
    let now = jiff::Timestamp::now();
    for n in 0..30 {
        store
            .insert_memory_fact(&MemoryFact {
                id: MemoryFactId::new(),
                crewmate_id: None,
                key: format!("fact_{n:02}"),
                content: format!("content {n}"),
                tier: MemoryTier::VerifiedFact,
                trust: TrustLevel::WorkspaceData,
                status: MemoryFactStatus::Active,
                source_session_id: None,
                source_seq: None,
                linked_paths: Vec::new(),
                created_at: now,
                updated_at: now,
            })
            .unwrap();
    }
    drop(store);
    let provider = Scripted::new(|_, _, _| say("ok"));
    let kernel = kernel_over(&dir, provider.clone(), ToolRegistry::new());
    let session = kernel.create_session("facts".into()).await.unwrap();
    run(&kernel, session.id, "hello").await;
    let request = provider.requests().remove(0);
    let facts = request
        .messages
        .iter()
        .flat_map(|m| &m.content)
        .filter_map(|block| match block {
            ContentBlock::Text { text, .. } => Some(text.clone()),
            ContentBlock::ToolResult { output, .. } => Some(output.content.clone()),
            _ => None,
        })
        .find(|t| t.contains("Active Persistent Memory Facts"))
        .expect("the facts are sent");
    assert!(
        facts.contains("6 more active facts are not shown here"),
        "{facts}"
    );
    assert!(facts.contains("memory_query"));
}

#[tokio::test]
async fn images_the_size_limits_leave_out_are_named_to_the_model() {
    let dir = tempdir().unwrap();
    let cas = CasStore::open(dir.path().join(".cas")).unwrap();
    let mut images = Vec::new();
    for n in 0..3u8 {
        // Three images of 9 MB: the third no longer fits in 20 MB.
        let mut bytes = vec![n; 9 * 1024 * 1024];
        bytes[0] = n;
        let hash = cas.put(&bytes).unwrap();
        images.push(epicradle_types::ImageAttachment {
            blob_hash: hash,
            mime_type: "image/png".into(),
            alt: format!("shot {n}"),
        });
    }
    drop(cas);
    let provider = Scripted::new(|_, _, _| say("ok"));
    let kernel = kernel_over(&dir, provider.clone(), ToolRegistry::new());
    let session = kernel.create_session("images".into()).await.unwrap();
    kernel
        .submit_turn_with_options(
            session.id,
            "Look at these".into(),
            TurnOptions {
                images,
                response_schema: None,
            },
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    let request = provider.requests().remove(0);
    let meter = meter_of(&request);
    assert!(
        meter.contains("1 image in this conversation was not sent to you"),
        "{meter}"
    );
    assert_eq!(request.image_blobs.len(), 2);
}

#[tokio::test]
async fn effort_changes_are_turn_local_and_expire_after_the_requested_calls() {
    use epicradle_types::Effort;
    let dir = tempdir().unwrap();
    let provider = Scripted::new(|n, req, ctx| {
        let expected = match n {
            1 => Effort::Low,
            3 => Effort::High,
            _ => Effort::XHigh,
        };
        assert_eq!(ctx.settings.effort, Some(expected), "step {n}");
        match n {
            0 => call("request_effort", json!({"effort":"low", "tool_calls":1})),
            1 => {
                assert!(last_tool_result(req).contains("low effort"));
                assert!(meter_of(req).contains("Effort: low; policy: lower; 1 call or"));
                call("file_info", json!({"path":"."}))
            }
            2 => call("request_effort", json!({"effort":"high"})),
            _ => say("finished"),
        }
    });
    let kernel = kernel_over(&dir, provider.clone(), ToolRegistry::with_builtins());
    let session = kernel.create_session("effort".into()).await.unwrap().id;
    kernel
        .set_session_model_setting(session, "effort", "xhigh")
        .unwrap();
    kernel
        .set_session_model_setting(session, "effort_policy", "lower")
        .unwrap();
    assert_eq!(run(&kernel, session, "adapt").await, FinishReason::Stop);
    assert_eq!(run(&kernel, session, "again").await, FinishReason::Stop);
    assert_eq!(provider.requests().len(), 5);
    assert_eq!(
        kernel.session_model_settings(session).effort,
        Some(Effort::XHigh)
    );
}

#[tokio::test]
async fn effort_spawn_inherits_only_the_selected_role_and_manual_without_a_user_fails_closed() {
    use epicradle_types::Effort;
    let dir = tempdir().unwrap();
    let provider = Scripted::new(|n, _, ctx| {
        let expected = match n {
            1 | 2 => Effort::Low,
            _ => Effort::High,
        };
        assert_eq!(ctx.settings.effort, Some(expected), "step {n}");
        match n {
            0 => call(
                "session_spawn",
                json!({"task":"inspect", "agent_class":"lite", "wait":true}),
            ),
            1 => call("request_effort", json!({"effort":"max"})),
            _ => say("done"),
        }
    });
    let kernel = kernel_over(&dir, provider.clone(), ToolRegistry::with_builtins());
    let session = kernel.create_session("parent".into()).await.unwrap().id;
    kernel
        .set_session_model_setting(session, "effort", "high")
        .unwrap();
    kernel
        .set_session_model_setting(session, "effort_policy", "bounded:max")
        .unwrap();
    kernel
        .set_session_model_setting(session, "lite_effort", "low")
        .unwrap();
    assert_eq!(run(&kernel, session, "delegate").await, FinishReason::Stop);
    assert_eq!(provider.requests().len(), 4);
}

#[tokio::test]
async fn effort_worker_cannot_raise_its_cap_or_reuse_an_approval_even_in_auto_mode() {
    use epicradle_types::Effort;
    let dir = tempdir().unwrap();
    let provider = Scripted::new(|n, _, ctx| {
        let expected = match n {
            0 | 3 => Effort::Low,
            1 => Effort::Medium,
            _ => Effort::High,
        };
        assert_eq!(ctx.settings.effort, Some(expected), "step {n}");
        match n {
            0 => call("request_effort", json!({"effort":"medium"})),
            1 | 2 => call("request_effort", json!({"effort":"high", "tool_calls":1})),
            _ => say("done"),
        }
    });
    let kernel = kernel_over(&dir, provider.clone(), ToolRegistry::with_builtins());
    let mut defaults = epicradle_types::ModelSettings::default();
    defaults.set("coder_effort", "low").unwrap();
    defaults
        .set("coder_effort_policy", "bounded:medium")
        .unwrap();
    kernel.set_default_model_settings(defaults);
    let session = kernel
        .create_worker_session(
            "worker".into(),
            "mock".into(),
            epicradle_types::ModelClassConfig::default(),
            AgentClass::Coder,
        )
        .await
        .unwrap()
        .id;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<epicradle_runtime::ApprovalRequest>(2);
    let approver = tokio::spawn(async move {
        let mut count = 0;
        while let Some(req) = rx.recv().await {
            assert_eq!(req.tool_name, "request_effort");
            assert!(req.reason.contains("high effort"));
            assert!(req.suggested_prefix.is_none());
            req.reply
                .send(if count == 0 {
                    epicradle_types::ApprovalDecision::AllowOnce
                } else {
                    epicradle_types::ApprovalDecision::Deny
                })
                .unwrap();
            count += 1;
        }
        count
    });
    kernel
        .submit_turn(session, "adapt".into(), CancellationToken::new(), Some(tx))
        .await
        .unwrap();
    assert_eq!(approver.await.unwrap(), 2);
    assert_eq!(provider.requests().len(), 4);
}
