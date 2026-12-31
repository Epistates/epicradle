//! On models with preserved thinking, every thinking block is signed against `system`, `tools`
//! and every earlier message. So each request of a session must extend the one before it: the
//! same `system` and `tools`, and the same messages in the same places, with new ones only at
//! the end. A compaction is the one allowed break. These tests record every request a scripted
//! provider receives and check that.

use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use epicradle_harness::load_workspace_harness;
use epicradle_runtime::{
    ApprovalMode, KernelConfig, KernelService, LlmProvider, LocalKernel, ProviderCallContext,
    ProviderDelta, ProviderRequest, ProviderStream, RuntimeError, ToolRegistry, TurnOptions,
    build_connectllm_chat_request,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::{
    BudgetLimits, ContentBlock, EventKind, FinishReason, ImageAttachment, ProviderToken, Role,
    ToolCall, ToolCallId, UsageMetrics,
};
use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};
use tokio_util::sync::CancellationToken;

type Step = Result<ProviderDelta, RuntimeError>;
type Script = dyn Fn(usize, &ProviderRequest, bool) -> Vec<Step> + Send + Sync;

/// A provider that records every request and answers from a script.
struct Recorder {
    preserved: bool,
    calls: AtomicUsize,
    requests: Mutex<Vec<ProviderRequest>>,
    drop_flags: Mutex<Vec<bool>>,
    script: Box<Script>,
}

impl Recorder {
    fn new(
        preserved: bool,
        script: impl Fn(usize, &ProviderRequest, bool) -> Vec<Step> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            preserved,
            calls: AtomicUsize::new(0),
            requests: Mutex::new(Vec::new()),
            drop_flags: Mutex::new(Vec::new()),
            script: Box::new(script),
        })
    }

    fn requests(&self) -> Vec<ProviderRequest> {
        self.requests.lock().unwrap().clone()
    }

    fn respond(&self, request: ProviderRequest, drop_flag: bool) -> Vec<Step> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        self.drop_flags.lock().unwrap().push(drop_flag);
        let steps = (self.script)(n, &request, drop_flag);
        self.requests.lock().unwrap().push(request);
        steps
    }
}

impl LlmProvider for Recorder {
    fn name(&self) -> &'static str {
        "mock"
    }

    #[allow(clippy::unnecessary_literal_bound)]
    fn model(&self) -> &str {
        "claude-sonnet-5-5"
    }

    fn preserved_thinking(&self, _model: &str) -> bool {
        self.preserved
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
        let steps = self.respond(request, context.drop_mismatched_thinking);
        Box::pin(async move { Ok(Box::pin(futures::stream::iter(steps)) as ProviderStream) })
    }

    fn stream_turn(
        &self,
        request: ProviderRequest,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<ProviderStream, RuntimeError>> + Send + '_>>
    {
        let steps = self.respond(request, false);
        Box::pin(async move { Ok(Box::pin(futures::stream::iter(steps)) as ProviderStream) })
    }
}

/// Signed thinking, as a model with preserved thinking streams it.
fn thinking(n: usize) -> Vec<Step> {
    vec![
        Ok(ProviderDelta::ThinkingDelta(format!("thought {n}"))),
        Ok(ProviderDelta::ReasoningSignature {
            token: ProviderToken {
                protocol: "anthropic".into(),
                value: format!("signature-{n}"),
                item_id: None,
            },
            redacted: false,
            attaches_to_thinking: true,
        }),
    ]
}

fn say_text(n: usize, text: &str) -> Vec<Step> {
    let mut steps = thinking(n);
    steps.push(Ok(ProviderDelta::TextDelta(text.into())));
    steps.push(Ok(ProviderDelta::Done(FinishReason::Stop)));
    steps
}

fn call_tool(n: usize, name: &str, args: Value) -> Vec<Step> {
    let mut steps = thinking(n);
    steps.push(Ok(ProviderDelta::ToolUse(ToolCall::new(
        ToolCallId::new(),
        name,
        args,
    ))));
    steps.push(Ok(ProviderDelta::Done(FinishReason::ToolUse)));
    steps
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

fn open_kernel(dir: &TempDir, provider: Arc<dyn LlmProvider>) -> LocalKernel {
    kernel_over(dir, provider, ToolRegistry::with_builtins())
}

async fn say(kernel: &LocalKernel, session: epicradle_types::SessionId, prompt: &str) {
    kernel
        .submit_turn(session, prompt.to_owned(), CancellationToken::new(), None)
        .await
        .unwrap();
}

fn without_cache_marks(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.remove("cache_control");
            map.values_mut().for_each(without_cache_marks);
        }
        Value::Array(items) => items.iter_mut().for_each(without_cache_marks),
        _ => {}
    }
}

/// The messages as they go on the wire. A cache breakpoint is not part of what a thinking
/// block is signed against, so it is left out.
fn wire_messages(request: &ProviderRequest) -> Vec<Value> {
    let chat = build_connectllm_chat_request(request);
    chat.messages
        .iter()
        .map(|m| {
            let mut v = serde_json::to_value(m).unwrap();
            without_cache_marks(&mut v);
            v
        })
        .collect()
}

/// Every request extends the one before it, in the stored messages and on the wire.
fn assert_append_only(requests: &[ProviderRequest]) {
    for (i, pair) in requests.windows(2).enumerate() {
        let (a, b) = (&pair[0], &pair[1]);
        assert_eq!(
            a.cached_system_prefix,
            b.cached_system_prefix,
            "`system` changed between request {i} and {}",
            i + 1
        );
        assert_eq!(
            serde_json::to_value(&a.tools).unwrap(),
            serde_json::to_value(&b.tools).unwrap(),
            "`tools` changed between request {i} and {}",
            i + 1
        );
        assert!(
            b.messages.len() >= a.messages.len(),
            "request {} has fewer messages than request {i}",
            i + 1
        );
        for (at, (x, y)) in a.messages.iter().zip(&b.messages).enumerate() {
            assert_eq!(
                x,
                y,
                "message {at} changed between request {i} and {}",
                i + 1
            );
        }
        let (wa, wb) = (wire_messages(a), wire_messages(b));
        let last = wa.len() - 1;
        for (at, (x, y)) in wa.iter().zip(&wb).enumerate() {
            if at < last {
                assert_eq!(
                    x,
                    y,
                    "wire message {at} changed between request {i} and {}",
                    i + 1
                );
            } else {
                // The newest message may only grow.
                let (cx, cy) = (x["content"].as_array(), y["content"].as_array());
                assert!(
                    cx.zip(cy).is_some_and(|(cx, cy)| cy.starts_with(cx)),
                    "wire message {at} was edited between request {i} and {}: {x} -> {y}",
                    i + 1
                );
            }
        }
    }
}

fn signed_thinking(messages: &[epicradle_types::Message]) -> usize {
    messages
        .iter()
        .flat_map(|m| &m.content)
        .filter(|b| matches!(b, ContentBlock::SignedThinking { .. }))
        .count()
}

fn first_text(request: &ProviderRequest) -> String {
    request
        .messages
        .first()
        .map_or_default(epicradle_types::Message::joined_text)
}

/// The requests of the conversation whose first message holds `marker`.
fn conversation(requests: &[ProviderRequest], marker: &str) -> Vec<ProviderRequest> {
    requests
        .iter()
        .filter(|r| first_text(r).contains(marker))
        .cloned()
        .collect()
}

#[tokio::test]
async fn a_session_with_tools_context_meter_and_a_subagent_never_edits_what_it_sent() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("notes.txt"), "alpha\nbeta\n").unwrap();
    let parent_calls = Arc::new(AtomicUsize::new(0));
    let counter = parent_calls.clone();
    let provider = Recorder::new(true, move |n, request, _| {
        if first_text(request).contains("SUBTASK-MARK") {
            return say_text(n, "subtask finished");
        }
        match counter.fetch_add(1, Ordering::SeqCst) {
            0 => call_tool(n, "list_dir", json!({"path": "."})),
            1 | 5 => call_tool(n, "read_file", json!({"path": "notes.txt"})),
            2 => say_text(n, "turn one done"),
            3 => call_tool(
                n,
                "session_spawn",
                json!({"task": "SUBTASK-MARK look at notes.txt", "wait": true}),
            ),
            4 => say_text(n, "turn two done"),
            _ => say_text(n, "turn three done"),
        }
    });
    let kernel = open_kernel(&dir, provider.clone());
    let session = kernel.create_session("append only".into()).await.unwrap();
    say(&kernel, session.id, "turn one: look around").await;
    say(&kernel, session.id, "turn two: delegate").await;
    kernel.set_workspace_trusted(true).unwrap();
    say(&kernel, session.id, "turn three: read again").await;
    kernel.set_workspace_trusted(false).unwrap();
    say(&kernel, session.id, "turn four: just answer").await;

    let requests = provider.requests();
    let parent = conversation(&requests, "turn one");
    assert!(parent.len() >= 8, "{} parent requests", parent.len());
    assert_append_only(&parent);
    let child = conversation(&requests, "SUBTASK-MARK");
    assert!(!child.is_empty());
    assert_append_only(&child);
    // The thinking the model made is still in the last request, where it was.
    assert!(signed_thinking(&parent.last().unwrap().messages) >= 5);
}

#[tokio::test]
async fn the_meter_is_stored_with_its_step_and_context_is_stored_after_the_prompt() {
    let dir = tempdir().unwrap();
    let provider = Recorder::new(true, |n, _, _| say_text(n, "ok"));
    let kernel = open_kernel(&dir, provider.clone());
    let session = kernel.create_session("stored".into()).await.unwrap();
    say(&kernel, session.id, "first").await;
    say(&kernel, session.id, "second").await;
    let events = kernel.load_events(session.id).await.unwrap();
    let kinds: Vec<&str> = events.iter().map(|e| e.kind.kind_name()).collect();
    let pos = |name: &str, nth: usize| {
        kinds
            .iter()
            .enumerate()
            .filter(|(_, k)| **k == name)
            .nth(nth)
            .map_or_else(|| panic!("no {name} #{nth} in {kinds:?}"), |(i, _)| i)
    };
    // Turn start, then its context, then the meter of its only step, then the answer.
    assert!(pos("turn_started", 0) < pos("model_input", 0));
    assert!(pos("model_input", 0) < pos("model_input", 1));
    assert!(pos("model_input", 1) < pos("assistant_message", 0));
    let requests = provider.requests();
    assert_append_only(&requests);
    // The first request of turn two holds turn one exactly as the second request of it did.
    let meters: Vec<String> = requests[1]
        .messages
        .iter()
        .map(epicradle_types::Message::joined_text)
        .filter(|t| t.starts_with("[Meter"))
        .collect();
    assert_eq!(meters.len(), 2, "one meter per request, none edited away");
}

#[tokio::test]
async fn a_harness_edit_is_announced_in_a_message_and_system_stays_pinned() {
    let dir = tempdir().unwrap();
    let provider = Recorder::new(true, |n, _, _| say_text(n, "ok"));
    let session_id = {
        let kernel = open_kernel(&dir, provider.clone());
        let session = kernel.create_session("resume".into()).await.unwrap();
        say(&kernel, session.id, "turn one").await;
        session.id
    };
    // The user edits the operator's guardrails while the session is closed. (A workspace file
    // such as `CLAUDE.md` is not part of `system`: it is delivered in a message, see
    // `preserved_thinking_hardening.rs`.)
    std::fs::create_dir_all(dir.path().join(".epicradle")).unwrap();
    std::fs::write(
        dir.path().join(".epicradle/guardrails.md"),
        "Always answer in French.\n",
    )
    .unwrap();
    let kernel = open_kernel(&dir, provider.clone());
    say(&kernel, session_id, "turn two").await;
    say(&kernel, session_id, "turn three").await;
    let requests = provider.requests();
    assert_append_only(&requests);
    assert!(!requests[0].cached_system_prefix.contains("French"));
    let announced = |r: &ProviderRequest| {
        r.messages
            .iter()
            .filter(|m| m.joined_text().contains("[Harness update]"))
            .count()
    };
    assert_eq!(announced(&requests[0]), 0);
    assert_eq!(announced(&requests[1]), 1, "announced once");
    assert!(
        requests[1]
            .messages
            .iter()
            .any(|m| m.joined_text().contains("Always answer in French.")),
        "the update states the new instruction"
    );
    assert_eq!(announced(&requests[2]), 1, "and not again");

    // A new session starts with the new harness in `system`.
    let fresh = kernel.create_session("fresh".into()).await.unwrap();
    say(&kernel, fresh.id, "hello").await;
    let last = provider.requests().pop().unwrap();
    assert!(
        last.cached_system_prefix
            .contains("Always answer in French.")
    );
    assert_eq!(announced(&last), 0);

    // A reload inside a running process is announced the same way.
    std::fs::write(
        dir.path().join(".epicradle/guardrails.md"),
        "Always answer in German.\n",
    )
    .unwrap();
    kernel.reload_workspace_harness().unwrap();
    say(&kernel, session_id, "turn four").await;
    let last = provider.requests().pop().unwrap();
    assert_eq!(
        last.cached_system_prefix, requests[0].cached_system_prefix,
        "the session's `system` stays as pinned"
    );
    assert!(
        last.messages
            .iter()
            .any(|m| m.joined_text().contains("Always answer in German.")),
        "the reload is stated in a message"
    );
    let all = provider.requests();
    let mine: Vec<ProviderRequest> = all
        .iter()
        .filter(|r| {
            r.messages
                .iter()
                .any(|m| m.joined_text().contains("turn one"))
        })
        .cloned()
        .collect();
    assert_eq!(mine.len(), 4);
    assert_append_only(&mine);
}

#[tokio::test]
async fn worker_profiles_are_selected_once_and_survive_reopening() {
    for role in ["lite", "reviewer", "coder"] {
        let dir = tempdir().unwrap();
        let provider = Recorder::new(true, |n, _, _| say_text(n, "done"));
        let child = {
            let kernel = open_kernel(&dir, provider.clone());
            let parent = kernel.create_session("owner".into()).await.unwrap();
            kernel
                .delegate_subagent(
                    parent.id,
                    role.into(),
                    "inspect".into(),
                    CancellationToken::new(),
                )
                .await
                .unwrap()
                .child_session_id
        };
        let kernel = kernel_over(
            &dir,
            provider.clone(),
            ToolRegistry::with_builtins().with_bot_tools(),
        );
        say(&kernel, child, "check again").await;
        let requests = provider.requests();
        assert_eq!(requests.len(), 2, "{role}");
        assert_append_only(&requests);
        let has = |name: &str| requests[0].tools.iter().any(|t| t.name == name);
        for name in [
            "team",
            "code_graph",
            "read_file",
            "git_inspect",
            "session_inspect",
            "task_list",
        ] {
            assert!(has(name), "{role}: {name}");
        }
        for name in [
            "edit_file",
            "write_file",
            "apply_patch",
            "file_manage",
            "session_spawn",
            "mission_plan",
        ] {
            assert_eq!(has(name), role == "coder", "{role}: {name}");
        }
        for name in ["shell", "task_run", "bg_process", "run_harness_script"] {
            assert_eq!(has(name), role != "lite", "{role}: {name}");
        }
        assert!(!has("handoff"));
    }
}

#[tokio::test]
async fn tools_are_pinned_for_the_session_even_when_the_registry_changes() {
    let dir = tempdir().unwrap();
    let provider = Recorder::new(true, |n, _, _| say_text(n, "ok"));
    let session_id = {
        let kernel = open_kernel(&dir, provider.clone());
        let session = kernel.create_session("tools".into()).await.unwrap();
        say(&kernel, session.id, "one").await;
        session.id
    };
    let kernel = kernel_over(
        &dir,
        provider.clone(),
        ToolRegistry::with_builtins().with_bot_tools(),
    );
    say(&kernel, session_id, "two").await;
    let requests = provider.requests();
    assert!(requests[0].tools.len() > 1);
    assert_append_only(&requests);
}

#[tokio::test]
async fn run_harness_script_stays_listed_when_trust_changes() {
    let dir = tempdir().unwrap();
    let provider = Recorder::new(true, |n, _, _| say_text(n, "ok"));
    let kernel = open_kernel(&dir, provider.clone());
    let session = kernel.create_session("trust".into()).await.unwrap();
    kernel.set_workspace_trusted(false).unwrap();
    say(&kernel, session.id, "one").await;
    kernel.set_workspace_trusted(true).unwrap();
    say(&kernel, session.id, "two").await;
    let requests = provider.requests();
    for r in &requests {
        assert!(r.tools.iter().any(|t| t.name == "run_harness_script"));
    }
    assert_append_only(&requests);
}

fn long_prompt(i: usize) -> String {
    format!(
        "Turn {i} request: change `src/mod_{i}.rs` and keep error code E0{i}00.\n{}",
        "context words ".repeat(600)
    )
}

/// Folds the first turns and returns the requests of the turns after it.
async fn session_with_a_compaction(preserved: bool) -> Vec<ProviderRequest> {
    let dir = tempdir().unwrap();
    let provider = Recorder::new(preserved, |n, _, _| say_text(n, "noted"));
    let kernel = open_kernel(&dir, provider.clone()).with_auto_compact_tokens(20_000);
    let session = kernel.create_session("compact".into()).await.unwrap();
    for i in 1..=5 {
        say(&kernel, session.id, &long_prompt(i)).await;
    }
    let before = provider.requests().len();
    let report = kernel.compact_session(session.id).await.unwrap();
    assert!(report.folded, "{}", report.summary);
    say(&kernel, session.id, "Turn 6 request").await;
    say(&kernel, session.id, "Turn 7 request").await;
    provider.requests().split_off(before)
}

#[tokio::test]
async fn after_a_compaction_the_kept_turns_thinking_is_dropped_on_a_preserved_thinking_model() {
    let after = session_with_a_compaction(true).await;
    let first = &after[0];
    assert!(first_text(first).contains("Compacted Session History"));
    assert_eq!(
        signed_thinking(&first.messages),
        0,
        "kept turns were signed against history that is gone"
    );
    // The new turn's own thinking is valid, and stays.
    assert_eq!(signed_thinking(&after[1].messages), 1);
    assert_append_only(&after);
    // The kept turns keep their context where it was sent: right after the prompt.
    let at = first
        .messages
        .iter()
        .position(|m| m.joined_text().starts_with("Turn 5 request"))
        .unwrap();
    assert_eq!(first.messages[at + 1].role, Role::User);
    assert_ne!(first.messages[at + 1].joined_text(), "");
}

#[tokio::test]
async fn after_a_compaction_older_models_keep_the_kept_turns_thinking() {
    let after = session_with_a_compaction(false).await;
    assert!(signed_thinking(&after[0].messages) >= 1);
}

#[tokio::test]
async fn a_rejected_thinking_block_is_retried_once_with_drop_block_and_stays_on() {
    let dir = tempdir().unwrap();
    let failures = Arc::new(AtomicUsize::new(0));
    let seen = failures.clone();
    let provider = Recorder::new(true, move |n, _, drop_flag| {
        if n == 1 && !drop_flag && seen.fetch_add(1, Ordering::SeqCst) == 0 {
            return vec![Err(RuntimeError::ThinkingBindingMismatch {
                path: Some("messages.1.content.0".into()),
                message: "The block is bound to a different conversation".into(),
            })];
        }
        say_text(n, "ok")
    });
    let kernel = open_kernel(&dir, provider.clone());
    let session = kernel.create_session("recover".into()).await.unwrap();
    say(&kernel, session.id, "one").await;
    say(&kernel, session.id, "two").await;
    say(&kernel, session.id, "three").await;
    let flags = provider.drop_flags.lock().unwrap().clone();
    assert_eq!(flags, vec![false, false, true, true], "{flags:?}");
    let events = kernel.load_events(session.id).await.unwrap();
    let recoveries: Vec<_> = events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::ThinkingRecovery { path, .. } => Some(path.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(recoveries, vec![Some("messages.1.content.0".to_owned())]);

    // The choice survives a restart.
    drop(kernel);
    let kernel = open_kernel(&dir, provider.clone());
    say(&kernel, session.id, "four").await;
    assert_eq!(provider.drop_flags.lock().unwrap().last(), Some(&true));
}

#[tokio::test]
async fn a_second_rejection_with_drop_block_on_is_an_error() {
    let dir = tempdir().unwrap();
    let provider = Recorder::new(true, |_, _, _| {
        vec![Err(RuntimeError::ThinkingBindingMismatch {
            path: None,
            message: "bound to a different conversation".into(),
        })]
    });
    let kernel = open_kernel(&dir, provider.clone());
    let session = kernel.create_session("fails".into()).await.unwrap();
    let result = kernel
        .submit_turn(session.id, "one".into(), CancellationToken::new(), None)
        .await;
    assert!(matches!(
        result,
        Err(RuntimeError::ThinkingBindingMismatch { .. })
    ));
    assert_eq!(
        provider.drop_flags.lock().unwrap().clone(),
        vec![false, true]
    );
}

#[tokio::test]
async fn thinking_after_the_legacy_scrub_is_not_replayed() {
    let dir = tempdir().unwrap();
    let provider = Recorder::new(true, |n, _, _| say_text(n, "ok"));
    let session_id = {
        let kernel = open_kernel(&dir, provider.clone());
        let session = kernel.create_session("scrubbed".into()).await.unwrap();
        say(&kernel, session.id, "turn one").await;
        say(&kernel, session.id, "turn two").await;
        session.id
    };
    // What the scrub leaves behind when it rewrites an event of turn two.
    let second_turn = {
        let store = EventStore::open(&dir.path().join("events-test.db")).unwrap();
        store
            .load_events(&session_id, 1)
            .unwrap()
            .iter()
            .filter(|e| matches!(e.kind, EventKind::TurnStarted { .. }))
            .nth(1)
            .unwrap()
            .seq
    };
    rusqlite::Connection::open(dir.path().join("events-test.db"))
        .unwrap()
        .execute(
            "INSERT INTO schema_meta (key, value) VALUES (?1, ?2)",
            [
                format!("legacy_scrub_first_seq:{session_id}"),
                second_turn.to_string(),
            ],
        )
        .unwrap();
    let kernel = open_kernel(&dir, provider.clone());
    say(&kernel, session_id, "turn three").await;
    let last = provider.requests().pop().unwrap();
    // Turn one's thinking was signed before the rewrite and stays. Turn two's is gone.
    let kept: Vec<String> = last
        .messages
        .iter()
        .flat_map(|m| &m.content)
        .filter_map(|b| match b {
            ContentBlock::SignedThinking { signature, .. } => Some(signature.value.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(kept, vec!["signature-0".to_owned()]);
}

fn put_image(dir: &TempDir, size: usize, fill: u8) -> ImageAttachment {
    let cas = CasStore::open(dir.path().join(".cas")).unwrap();
    let hash = cas.put(&vec![fill; size]).unwrap();
    ImageAttachment {
        blob_hash: hash,
        mime_type: "image/png".into(),
        alt: String::new(),
    }
}

#[tokio::test]
async fn an_image_the_budget_left_out_stays_out_after_a_compaction_frees_room() {
    let dir = tempdir().unwrap();
    let provider = Recorder::new(true, |n, _, _| say_text(n, "seen"));
    let kernel = open_kernel(&dir, provider.clone()).with_auto_compact_tokens(2400 * 4);
    let session = kernel.create_session("images".into()).await.unwrap();
    let nine_mb = 9 * 1024 * 1024;
    let (a, b, c) = (
        put_image(&dir, nine_mb, 1),
        put_image(&dir, nine_mb, 2),
        put_image(&dir, nine_mb, 3),
    );
    let turn = |images: Vec<ImageAttachment>| TurnOptions {
        images,
        response_schema: None,
    };
    kernel
        .submit_turn_with_options(
            session.id,
            "look at these two".into(),
            turn(vec![a.clone(), b.clone()]),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    kernel
        .submit_turn_with_options(
            session.id,
            "and this one".into(),
            turn(vec![c.clone()]),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    let requests = provider.requests();
    let sent = |r: &ProviderRequest| r.image_blobs.keys().cloned().collect::<Vec<_>>();
    assert_eq!(sent(&requests[0]).len(), 2);
    assert!(
        !sent(&requests[1]).contains(&c.blob_hash),
        "over budget in the second turn"
    );
    // Turn one is folded; there is room now, but the model already read turn two without it.
    let report = kernel.compact_session(session.id).await.unwrap();
    assert!(report.folded, "{}", report.summary);
    say(&kernel, session.id, "once more").await;
    let last = provider.requests().pop().unwrap();
    assert!(
        !sent(&last).contains(&c.blob_hash),
        "an image that was left out never shows up later"
    );
    let _: BTreeMap<_, _> = last.image_blobs;
}
