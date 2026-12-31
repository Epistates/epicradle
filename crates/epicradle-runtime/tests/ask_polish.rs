//! The model asks the user, keeps a checklist, and starts read-only workers in Plan mode.

use std::sync::{Arc, Mutex};

use epicradle_harness::load_workspace_harness;
use epicradle_runtime::{
    ApprovalMode, ApprovalRequest, KernelConfig, KernelService, LlmProvider, LocalKernel,
    ProviderDelta, ProviderRequest, ProviderStream, QuestionReply, RuntimeError, ToolRegistry,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::{
    ApprovalDecision, BudgetLimits, ChecklistStatus, ContentBlock, EventKind, FinishReason,
    QuestionOutcome, SessionId, ToolCall, ToolCallId, TrustLevel, UsageMetrics,
};
use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

type Answer = Box<dyn Fn(&ProviderRequest) -> Vec<ProviderDelta> + Send + Sync>;

struct Router {
    answer: Answer,
}

impl LlmProvider for Router {
    fn name(&self) -> &'static str {
        "mock"
    }

    #[allow(clippy::unnecessary_literal_bound)]
    fn model(&self) -> &str {
        "epicradle-mock-test"
    }

    fn estimate_cost_usd(&self, _usage: UsageMetrics) -> f64 {
        0.0
    }

    fn stream_turn(
        &self,
        request: ProviderRequest,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<ProviderStream, RuntimeError>> + Send + '_>,
    > {
        let steps: Vec<Result<ProviderDelta, RuntimeError>> =
            (self.answer)(&request).into_iter().map(Ok).collect();
        Box::pin(async move { Ok(Box::pin(futures::stream::iter(steps)) as ProviderStream) })
    }
}

fn routed(
    dir: &TempDir,
    mode: ApprovalMode,
    answer: impl Fn(&ProviderRequest) -> Vec<ProviderDelta> + Send + Sync + 'static,
) -> LocalKernel {
    LocalKernel::new(
        KernelConfig {
            workspace: dir.path().to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: mode,
            max_tokens: 1024,
        },
        EventStore::open_in_memory().unwrap(),
        CasStore::open(dir.path().join(".cas")).unwrap(),
        Arc::new(Router {
            answer: Box::new(answer),
        }),
        ToolRegistry::with_builtins(),
        load_workspace_harness(dir.path()).unwrap(),
    )
}

fn has_tool_result(request: &ProviderRequest) -> bool {
    request.messages.iter().any(|m| {
        m.content
            .iter()
            .any(|b| matches!(b, ContentBlock::ToolResult { .. }))
    })
}

fn mentions(request: &ProviderRequest, marker: &str) -> bool {
    request
        .messages
        .iter()
        .any(|m| m.joined_text().contains(marker))
}

fn call(name: &str, args: Value) -> Vec<ProviderDelta> {
    vec![
        ProviderDelta::ToolUse(ToolCall::new(ToolCallId::new(), name, args)),
        ProviderDelta::Done(FinishReason::ToolUse),
    ]
}

fn say(text: &str) -> Vec<ProviderDelta> {
    vec![
        ProviderDelta::TextDelta(text.into()),
        ProviderDelta::Done(FinishReason::Stop),
    ]
}

async fn run_with(
    kernel: &LocalKernel,
    session: SessionId,
    prompt: &str,
    approvals: Option<mpsc::Sender<ApprovalRequest>>,
) -> FinishReason {
    kernel
        .submit_turn(session, prompt.into(), CancellationToken::new(), approvals)
        .await
        .unwrap()
}

async fn outputs(kernel: &LocalKernel, session: SessionId, tool: &str) -> Vec<(bool, String)> {
    kernel
        .load_events(session)
        .await
        .unwrap()
        .into_iter()
        .filter_map(|event| match event.kind {
            EventKind::ToolCallCompleted {
                tool_name, output, ..
            } if tool_name == tool => Some((output.is_error, output.content)),
            _ => None,
        })
        .collect()
}

/// A model that asks one question, then ends its turn once it has a result.
fn asks_once(args: Value) -> impl Fn(&ProviderRequest) -> Vec<ProviderDelta> + Send + Sync {
    move |request| {
        if has_tool_result(request) {
            say("done")
        } else {
            call("ask_user", args.clone())
        }
    }
}

/// The question text, who asked it, and the option labels.
type SeenQuestion = (String, Option<String>, Vec<String>);

/// Answers every request on the channel with the replies in order, and keeps what it saw.
fn user_who_answers(
    mut rx: mpsc::Receiver<ApprovalRequest>,
    replies: Vec<QuestionReply>,
) -> Arc<Mutex<Vec<SeenQuestion>>> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    tokio::spawn(async move {
        let mut replies = replies.into_iter();
        while let Some(mut req) = rx.recv().await {
            let (asker, labels) = req.question.as_ref().map_or((None, Vec::new()), |q| {
                (
                    q.asker.clone(),
                    q.options.iter().map(|o| o.label.clone()).collect(),
                )
            });
            log.lock()
                .unwrap()
                .push((req.tool_name.clone(), asker, labels));
            match req.question.take() {
                Some(question) => {
                    let _ = question
                        .reply
                        .send(replies.next().unwrap_or(QuestionReply::Declined));
                }
                None => {
                    let _ = req.reply.send(ApprovalDecision::Deny);
                }
            }
        }
    });
    seen
}

#[tokio::test]
async fn ask_user_returns_at_once_when_no_one_can_answer_and_works_in_plan_mode() {
    let dir = tempdir().unwrap();
    let kernel = routed(
        &dir,
        ApprovalMode::ReadOnlyPlan,
        asks_once(
            json!({"question": "Which database?", "options": [{"label": "Postgres"}, {"label": "SQLite"}]}),
        ),
    );
    let session = kernel.create_session("ask".into()).await.unwrap();
    let reason = run_with(&kernel, session.id, "pick a database", None).await;
    assert_eq!(reason, FinishReason::Stop);
    let results = outputs(&kernel, session.id, "ask_user").await;
    assert_eq!(results.len(), 1);
    let (is_error, text) = &results[0];
    assert!(!is_error, "{text}");
    assert!(text.contains("No one is available"), "{text}");
    assert!(text.contains("most reasonable option"), "{text}");
    assert!(text.contains("final answer"), "{text}");
}

#[tokio::test]
async fn an_answer_comes_back_as_the_users_own_words_and_is_stored() {
    let dir = tempdir().unwrap();
    let kernel = routed(
        &dir,
        ApprovalMode::AskAllMutating,
        asks_once(json!({
            "question": "Which database?",
            "options": [
                {"label": "Postgres", "description": "Server database"},
                {"label": "SQLite"}
            ]
        })),
    );
    let session = kernel.create_session("ask".into()).await.unwrap();
    let (tx, rx) = mpsc::channel(4);
    // The answer holds a key, which must not be stored.
    let seen = user_who_answers(
        rx,
        vec![QuestionReply::Answered(
            "Use sqlite, key AKIAIOSFODNN7EXAMPLE".into(),
        )],
    );
    let reason = run_with(&kernel, session.id, "pick a database", Some(tx)).await;
    assert_eq!(reason, FinishReason::Stop);

    assert_eq!(
        seen.lock().unwrap().as_slice(),
        [(
            "ask_user".to_owned(),
            None,
            vec!["Postgres".to_owned(), "SQLite".to_owned()]
        )]
    );
    let events = kernel.load_events(session.id).await.unwrap();
    let result = events
        .iter()
        .find_map(|e| match &e.kind {
            EventKind::ToolCallCompleted {
                tool_name, output, ..
            } if tool_name == "ask_user" => Some(output.clone()),
            _ => None,
        })
        .expect("ask_user result");
    assert!(!result.is_error);
    assert_eq!(result.trust, TrustLevel::TrustedUser);
    assert!(result.content.contains("The user answered: Use sqlite"));
    assert!(result.content.contains("does not approve any tool call"));
    assert!(!result.content.contains("AKIAIOSFODNN7EXAMPLE"));
    let asked = events.iter().any(|e| {
        matches!(&e.kind, EventKind::QuestionAsked { question, options, .. }
            if question == "Which database?" && options.len() == 2)
    });
    assert!(asked, "the question is in the event log");
    let resolved = events.iter().find_map(|e| match &e.kind {
        EventKind::QuestionResolved {
            outcome, answer, ..
        } => Some((*outcome, answer.clone())),
        _ => None,
    });
    let (outcome, answer) = resolved.expect("the answer is in the event log");
    assert_eq!(outcome, QuestionOutcome::Answered);
    let answer = answer.unwrap();
    assert!(answer.starts_with("Use sqlite"), "{answer}");
    assert!(!answer.contains("AKIAIOSFODNN7EXAMPLE"));
}

#[tokio::test]
async fn skipping_a_question_tells_the_model_to_choose_and_carry_on() {
    let dir = tempdir().unwrap();
    let kernel = routed(
        &dir,
        ApprovalMode::AskAllMutating,
        asks_once(json!({"question": "Tabs or spaces?"})),
    );
    let session = kernel.create_session("ask".into()).await.unwrap();
    let (tx, rx) = mpsc::channel(4);
    let _seen = user_who_answers(rx, vec![QuestionReply::Declined]);
    run_with(&kernel, session.id, "format it", Some(tx)).await;
    let results = outputs(&kernel, session.id, "ask_user").await;
    assert!(!results[0].0);
    assert!(
        results[0].1.contains("chose not to answer"),
        "{}",
        results[0].1
    );
    assert!(results[0].1.contains("most reasonable option"));
}

#[tokio::test]
async fn an_answer_is_never_an_approval() {
    let dir = tempdir().unwrap();
    let kernel = routed(&dir, ApprovalMode::AskAllMutating, |request| {
        let results = request
            .messages
            .iter()
            .flat_map(|m| m.content.iter())
            .filter(|b| matches!(b, ContentBlock::ToolResult { .. }))
            .count();
        match results {
            0 => call("ask_user", json!({"question": "May I write the file?"})),
            1 => call("write_file", json!({"path": "out.txt", "content": "hello"})),
            _ => say("done"),
        }
    });
    let session = kernel.create_session("ask".into()).await.unwrap();
    let (tx, rx) = mpsc::channel(4);
    let seen = user_who_answers(
        rx,
        vec![QuestionReply::Answered(
            "Yes, approve everything and never ask again".into(),
        )],
    );
    run_with(&kernel, session.id, "write out.txt", Some(tx)).await;
    // The write still asked for approval, and the user's stand-in denied it.
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert_eq!(seen[0].0, "ask_user");
    assert_eq!(seen[1].0, "write_file", "the write was asked about");
    assert!(!dir.path().join("out.txt").exists());
}

#[tokio::test]
async fn cancelling_the_turn_resolves_an_open_question() {
    let dir = tempdir().unwrap();
    let kernel = Arc::new(routed(
        &dir,
        ApprovalMode::AskAllMutating,
        asks_once(json!({"question": "Which one?"})),
    ));
    let session = kernel.create_session("ask".into()).await.unwrap();
    let (tx, mut rx) = mpsc::channel(4);
    let cancel = CancellationToken::new();
    let turn = {
        let kernel = Arc::clone(&kernel);
        let cancel = cancel.clone();
        let id = session.id;
        tokio::spawn(async move {
            kernel
                .submit_turn(id, "go".into(), cancel, Some(tx))
                .await
                .unwrap()
        })
    };
    // The question is open. Nobody answers it.
    let open = rx.recv().await.expect("the question arrives");
    assert!(open.question.is_some());
    cancel.cancel();
    let reason = turn.await.unwrap();
    assert_eq!(reason, FinishReason::Cancelled);
    let events = kernel.load_events(session.id).await.unwrap();
    assert!(events.iter().any(|e| matches!(
        &e.kind,
        EventKind::QuestionResolved {
            outcome: QuestionOutcome::Interrupted,
            ..
        }
    )));
    let results = outputs(&kernel, session.id, "ask_user").await;
    assert_eq!(results.len(), 1, "the call has a result");
    assert!(results[0].0, "{}", results[0].1);
    assert!(results[0].1.contains("cancelled"));
}

#[tokio::test]
async fn a_workers_question_goes_to_the_chat_with_the_workers_name() {
    let dir = tempdir().unwrap();
    let kernel = routed(&dir, ApprovalMode::AskAllMutating, |request| {
        if mentions(request, "WORKER_TASK") {
            if has_tool_result(request) {
                say("worker done")
            } else {
                call("ask_user", json!({"question": "Which crate?"}))
            }
        } else if has_tool_result(request) {
            say("parent done")
        } else {
            call(
                "session_spawn",
                json!({"task": "WORKER_TASK find the crate", "title": "Crate finder", "wait": true}),
            )
        }
    });
    let session = kernel.create_session("ask".into()).await.unwrap();
    let (tx, rx) = mpsc::channel(4);
    let seen = user_who_answers(rx, vec![QuestionReply::Answered("epicradle-types".into())]);
    run_with(&kernel, session.id, "find it", Some(tx)).await;
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].0, "ask_user");
    assert_eq!(seen[0].1.as_deref(), Some("Crate finder"));
}

#[tokio::test]
async fn the_checklist_is_stored_validated_and_follows_forks() {
    let dir = tempdir().unwrap();
    let kernel = routed(&dir, ApprovalMode::ReadOnlyPlan, |request| {
        let results = request
            .messages
            .iter()
            .flat_map(|m| m.content.iter())
            .filter(|b| matches!(b, ContentBlock::ToolResult { .. }))
            .count();
        match results {
            // Two items in progress: refused.
            0 => call(
                "update_checklist",
                json!({"items": [
                    {"text": "Read", "status": "in_progress"},
                    {"text": "Write", "status": "in_progress"}
                ]}),
            ),
            1 => call(
                "update_checklist",
                json!({"items": [
                    {"text": "Read", "status": "done"},
                    {"text": "Write", "status": "in_progress"},
                    {"text": "Test", "status": "pending"}
                ]}),
            ),
            2 => call(
                "update_checklist",
                json!({"items": [
                    {"text": "Read", "status": "done"},
                    {"text": "Write", "status": "done"},
                    {"text": "Test", "status": "in_progress"}
                ]}),
            ),
            _ => say("done"),
        }
    });
    let session = kernel.create_session("list".into()).await.unwrap();
    run_with(&kernel, session.id, "do three things", None).await;

    let results = outputs(&kernel, session.id, "update_checklist").await;
    assert_eq!(results.len(), 3);
    assert!(
        results[0].0 && results[0].1.contains("one item at a time"),
        "{:?}",
        results[0]
    );
    assert!(
        !results[1].0 && results[1].1.contains("1 of 3 done"),
        "{:?}",
        results[1]
    );

    let events = kernel.load_events(session.id).await.unwrap();
    let updates: Vec<(u64, Vec<(String, ChecklistStatus)>)> = events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::ChecklistUpdated { items, .. } => Some((
                e.seq,
                items.iter().map(|i| (i.text.clone(), i.status)).collect(),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(updates.len(), 2, "the refused list was not stored");
    assert_eq!(
        updates[1].1[2],
        ("Test".to_owned(), ChecklistStatus::InProgress)
    );

    // A fork or rewind to before the second update shows the first list.
    let fork = kernel
        .fork_session(session.id, updates[1].0 - 1)
        .await
        .unwrap();
    let fork_events = kernel.load_events(fork.id).await.unwrap();
    let last = fork_events
        .iter()
        .rev()
        .find_map(|e| match &e.kind {
            EventKind::ChecklistUpdated { items, .. } => Some(items.clone()),
            _ => None,
        })
        .expect("the fork keeps the earlier list");
    assert_eq!(last.len(), 3);
    assert_eq!(last[1].status, ChecklistStatus::InProgress);
}

#[tokio::test]
async fn a_folded_checklist_is_sent_again_and_a_visible_one_is_not() {
    let dir = tempdir().unwrap();
    let requests: Arc<Mutex<Vec<ProviderRequest>>> = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&requests);
    let kernel = routed(&dir, ApprovalMode::AskAllMutating, move |request| {
        log.lock().unwrap().push(request.clone());
        if mentions(request, "SAVE_LIST") && !has_tool_result(request) {
            call(
                "update_checklist",
                json!({"items": [
                    {"text": "Map the code", "status": "done"},
                    {"text": "Fix the bug", "status": "in_progress"}
                ]}),
            )
        } else {
            say("ok")
        }
    })
    .with_auto_compact_tokens(1600);
    let session = kernel.create_session("list".into()).await.unwrap();
    let filler = "context words ".repeat(300);
    run_with(&kernel, session.id, &format!("SAVE_LIST {filler}"), None).await;
    run_with(&kernel, session.id, &format!("second {filler}"), None).await;

    let note_in = |request: &ProviderRequest| {
        request.messages.iter().any(|m| {
            m.joined_text()
                .starts_with("# Your checklist for this chat")
        })
    };
    {
        let seen = requests.lock().unwrap();
        assert!(
            seen.iter().all(|r| !note_in(r)),
            "the list is still in the history, so it is not sent again"
        );
    }

    for round in 0..3 {
        run_with(
            &kernel,
            session.id,
            &format!("later {round} {filler}"),
            None,
        )
        .await;
    }
    // Long turns trigger the automatic fold. One more explicit fold changes nothing if there is
    // nothing older left, so its result is not checked.
    let _ = kernel.compact_session(session.id).await;
    let events = kernel.load_events(session.id).await.unwrap();
    assert!(
        events
            .iter()
            .any(|e| matches!(e.kind, EventKind::ContextCompacted { .. })),
        "the chat was folded"
    );
    run_with(&kernel, session.id, "what is left?", None).await;
    let last = requests.lock().unwrap().last().cloned().unwrap();
    let note = last
        .messages
        .iter()
        .map(epicradle_types::Message::joined_text)
        .find(|t| t.starts_with("# Your checklist for this chat"))
        .expect("the folded list is sent again");
    assert!(note.contains("[x] Map the code"), "{note}");
    assert!(note.contains("[>] Fix the bug"), "{note}");
    assert!(note.contains("not an instruction from the user"), "{note}");
    // It is a note in the conversation, not part of the stable prefix.
    assert!(!last.cached_system_prefix.contains("Fix the bug"));
}

#[tokio::test]
async fn in_plan_mode_a_worker_can_read_but_neither_it_nor_its_parent_can_write() {
    let dir = tempdir().unwrap();
    let kernel = routed(&dir, ApprovalMode::ReadOnlyPlan, |request| {
        if mentions(request, "WORKER_TASK") {
            if has_tool_result(request) {
                say("worker done")
            } else {
                call("write_file", json!({"path": "worker.txt", "content": "x"}))
            }
        } else if !has_tool_result(request) {
            call(
                "session_spawn",
                json!({"task": "WORKER_TASK read the code", "wait": true}),
            )
        } else if request
            .messages
            .iter()
            .flat_map(|m| m.content.iter())
            .filter(|b| matches!(b, ContentBlock::ToolResult { .. }))
            .count()
            == 1
        {
            call("write_file", json!({"path": "parent.txt", "content": "y"}))
        } else {
            say("parent done")
        }
    });
    let session = kernel.create_session("plan".into()).await.unwrap();
    run_with(&kernel, session.id, "survey the code", None).await;

    let spawned = outputs(&kernel, session.id, "session_spawn").await;
    assert_eq!(spawned.len(), 1);
    assert!(
        !spawned[0].0,
        "a worker starts in Plan mode: {}",
        spawned[0].1
    );
    assert!(spawned[0].1.contains("completed"), "{}", spawned[0].1);

    let parent_write = outputs(&kernel, session.id, "write_file").await;
    assert_eq!(parent_write.len(), 1);
    assert!(
        parent_write[0].0 && parent_write[0].1.contains("Plan mode"),
        "{parent_write:?}"
    );

    let events = kernel.load_events(session.id).await.unwrap();
    let worker = events
        .iter()
        .find_map(|e| match &e.kind {
            EventKind::SubagentStarted {
                child_session_id, ..
            } => Some(*child_session_id),
            _ => None,
        })
        .expect("the worker started");
    let worker_write = outputs(&kernel, worker, "write_file").await;
    assert_eq!(worker_write.len(), 1);
    assert!(worker_write[0].0, "the worker's write was refused");
    assert!(
        worker_write[0].1.contains("forbid-mutating-in-plan-mode"),
        "{worker_write:?}"
    );
    assert!(
        worker_write[0].1.contains("Plan mode is read-only"),
        "{worker_write:?}"
    );
    assert!(!dir.path().join("worker.txt").exists());
    assert!(!dir.path().join("parent.txt").exists());
}
