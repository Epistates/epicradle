use std::sync::Arc;

use epicradle_codeintel::RepoMap;
use epicradle_harness::{ContextCompiler, load_workspace_harness};
use epicradle_mcp::McpSnapshot;
use epicradle_policy::PolicySnapshot;
use epicradle_runtime::{
    ApprovalMode, KernelConfig, KernelService, LocalKernel, MockProvider, ProviderDelta,
    ToolRegistry,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_tui::{Command, Message, Model, ModelInit, SeqCursor, UiMode, resync_after};
use epicradle_types::{
    BudgetLedger, BudgetLimits, EventEnvelope, EventId, EventKind, FinishReason, SessionId,
    TrustLevel, TurnId,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tempfile::tempdir;

fn test_model(mode: UiMode) -> Model {
    let dir = tempdir().unwrap();
    let loaded = load_workspace_harness(dir.path()).unwrap();
    let bundle = ContextCompiler::compile(&loaded.surface, &loaded.tree, loaded.provenance, vec![]);
    let snapshot = PolicySnapshot {
        total_policies: 4,
        repo_trusted: false,
        tainted: false,
        confidential_data: false,
        trust_level: TrustLevel::TrustedSystem,
        redactions: 0,
        declassifications: 0,
        sandbox_label: "test".into(),
        enterprise_locked: false,
        recent_audits: Vec::new(),
        auto_presets: Vec::new(),
        trust_note: None,
    };
    Model::new(ModelInit {
        session_id: SessionId::new(),
        model_name: "epicradle-mock".into(),
        mode,
        context_bundle: bundle,
        harness_tree: loaded.tree,
        policy_snapshot: snapshot,
        repo_map: RepoMap::default(),
        mcp_snapshot: McpSnapshot::default(),
        approval_mode: ApprovalMode::AskAllMutating,
        ledger: BudgetLedger::new(BudgetLimits::default()),
    })
}

fn screen(terminal: &Terminal<TestBackend>) -> String {
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect()
}

fn event(session_id: SessionId, seq: u64, kind: EventKind) -> EventEnvelope {
    EventEnvelope {
        seq,
        id: EventId::new(),
        session_id,
        parent_seq: None,
        timestamp: jiff::Timestamp::now(),
        kind,
    }
}

fn type_and_submit(model: &mut Model, text: &str) -> Vec<Command> {
    model.update(Message::Paste(text.into()));
    model.update(Message::Submit)
}

#[test]
fn quit_cancels_a_running_turn_first_and_a_second_quit_exits() {
    let mut model = test_model(UiMode::Workspace);
    type_and_submit(&mut model, "hello");
    assert!(model.is_busy);
    assert_eq!(model.update(Message::Quit), vec![Command::CancelTurn]);
    assert_eq!(model.update(Message::Quit), vec![Command::Quit]);

    // After the turn ends, one quit is enough.
    let mut idle = test_model(UiMode::Workspace);
    assert_eq!(idle.update(Message::Quit), vec![Command::Quit]);
}

#[test]
fn a_new_turn_rearms_the_cancel_first_quit() {
    let mut model = test_model(UiMode::Workspace);
    type_and_submit(&mut model, "one");
    model.update(Message::Quit);
    model.update(Message::TurnFinished(FinishReason::Cancelled));
    type_and_submit(&mut model, "two");
    assert_eq!(model.update(Message::Quit), vec![Command::CancelTurn]);
}

#[test]
fn unknown_slash_commands_are_not_sent_to_the_model() {
    let mut model = test_model(UiMode::Workspace);
    let cmds = type_and_submit(&mut model, "/definitely-not-a-command now");
    assert!(
        !cmds.iter().any(|c| matches!(c, Command::SubmitPrompt(_))),
        "{cmds:?}"
    );
    assert!(!model.is_busy);
    assert!(model.status_line.contains("Unknown command"));

    // Paths and escaped slashes are ordinary prompts.
    let cmds = type_and_submit(&mut model, "/etc/hosts explain this");
    assert!(
        cmds.iter()
            .any(|c| matches!(c, Command::SubmitPrompt(p) if p == "/etc/hosts explain this"))
    );
    let mut model = test_model(UiMode::Workspace);
    let cmds = type_and_submit(&mut model, "//literal slash");
    assert!(
        cmds.iter()
            .any(|c| matches!(c, Command::SubmitPrompt(p) if p == "/literal slash"))
    );
}

#[test]
fn rewind_with_a_label_needs_confirmation_before_restoring() {
    let mut model = test_model(UiMode::Workspace);
    let cmds = type_and_submit(&mut model, "/rewind before-refactor");
    assert!(cmds.is_empty(), "{cmds:?}");
    assert!(model.status_line.contains("/rewind confirm"));
    let cmds = type_and_submit(&mut model, "/rewind confirm");
    assert_eq!(
        cmds,
        vec![Command::RestoreCheckpoint("before-refactor".into())]
    );
    // Nothing is left to confirm.
    let cmds = type_and_submit(&mut model, "/rewind confirm");
    assert_eq!(cmds, Vec::<Command>::new());
    // An event number needs the same confirmation as a checkpoint name.
    let cmds = type_and_submit(&mut model, "/rewind 12");
    assert_eq!(cmds, Vec::<Command>::new());
    let cmds = type_and_submit(&mut model, "/rewind confirm");
    assert_eq!(cmds, vec![Command::RewindToSeq(12)]);
}

#[test]
fn export_force_is_a_separate_command() {
    let mut model = test_model(UiMode::Workspace);
    assert_eq!(
        type_and_submit(&mut model, "/export --force"),
        vec![Command::ExportSessionMarkdownOverwrite]
    );
}

#[test]
fn the_cursor_moves_and_deletes_by_grapheme() {
    let mut model = test_model(UiMode::Workspace);
    // "e" + combining acute, a family emoji joined with ZWJ, then "x".
    let text = "e\u{301}\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}x";
    model.update(Message::Paste(text.into()));
    model.update(Message::CursorLeft);
    assert_eq!(model.cursor_byte, text.len() - 1);
    model.update(Message::CursorLeft);
    assert_eq!(model.cursor_byte, "e\u{301}".len(), "the emoji is one step");
    model.update(Message::InputBackspace);
    assert_eq!(
        model.input, "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}x",
        "the accented letter goes in one step"
    );
    model.update(Message::InputDelete);
    assert_eq!(model.input, "x", "the whole emoji goes in one step");
}

#[test]
fn the_event_log_is_capped_and_keeps_the_users_selection() {
    let mut model = test_model(UiMode::Workspace);
    let sid = model.session_id;
    let deltas = |range: std::ops::Range<u64>| {
        range
            .map(|seq| {
                event(
                    sid,
                    seq,
                    EventKind::AssistantDelta {
                        turn_id: TurnId::new(),
                        text: "x".into(),
                        thinking: false,
                    },
                )
            })
            .collect::<Vec<_>>()
    };
    for ev in deltas(1..101) {
        model.update(Message::KernelEvent(Box::new(ev)));
    }
    // The newest row is followed while it is selected.
    assert_eq!(model.selected_event, 99);
    // The user selects an old row.
    model.selected_event = 10;
    let selected_seq = model.events[10].seq;
    for ev in deltas(101..201) {
        model.update(Message::KernelEvent(Box::new(ev)));
    }
    assert_eq!(
        model.selected_event, 10,
        "new events must not move the selection"
    );
    assert_eq!(model.events[model.selected_event].seq, selected_seq);

    // A long chat cannot grow the list without limit.
    for ev in deltas(201..6001) {
        model.update(Message::KernelEvent(Box::new(ev)));
    }
    assert!(model.events.len() <= 2000 + 256, "{}", model.events.len());
    assert_eq!(model.events.last().unwrap().seq, 6000);
}

#[test]
fn raw_mode_shows_the_end_of_streaming_text() {
    let mut model = test_model(UiMode::Raw);
    model.streaming_text = (0..500)
        .map(|n| format!("line number {n}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut terminal = Terminal::new(TestBackend::new(60, 14)).unwrap();
    terminal.draw(|f| model.view(f)).unwrap();
    let shown = screen(&terminal);
    assert!(shown.contains("line number 499"), "{shown}");
    assert!(
        !shown.contains("line number 0 "),
        "the top must not be shown"
    );
    // Appending keeps showing the newest text.
    model.streaming_text.push_str("\nfresh tail");
    terminal.draw(|f| model.view(f)).unwrap();
    assert!(screen(&terminal).contains("fresh tail"));
    // Replacing the text starts over instead of showing stale rows.
    model.streaming_text = "brand new answer".into();
    terminal.draw(|f| model.view(f)).unwrap();
    let shown = screen(&terminal);
    assert!(shown.contains("brand new answer"));
    assert!(!shown.contains("line number"));
}

#[test]
fn workspace_streaming_view_handles_very_long_text_and_wraps_long_lines() {
    let mut model = test_model(UiMode::Workspace);
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    model.streaming_text = "a long single line without breaks ".repeat(20_000);
    model.streaming_text.push_str("THE-END");
    let started = std::time::Instant::now();
    for _ in 0..20 {
        model.streaming_text.push_str(" more");
        terminal.draw(|f| model.view(f)).unwrap();
    }
    assert!(screen(&terminal).contains("more"));
    assert!(
        started.elapsed() < std::time::Duration::from_secs(20),
        "frames of a 680 KB stream are not incremental: {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn resync_reloads_the_events_a_lagged_receiver_missed() {
    let dir = tempdir().unwrap();
    let provider = MockProvider::scripted(vec![vec![
        ProviderDelta::TextDelta("hello".into()),
        ProviderDelta::Done(FinishReason::Stop),
    ]]);
    let kernel: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: dir.path().to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AskAllMutating,
            max_tokens: 256,
        },
        EventStore::open_in_memory().unwrap(),
        CasStore::open(dir.path().join(".cas")).unwrap(),
        Arc::new(provider),
        ToolRegistry::with_builtins(),
        load_workspace_harness(dir.path()).unwrap(),
    ));
    let sid = kernel.create_session("t".into()).await.unwrap().id;
    let before = kernel.load_events(sid).await.unwrap();
    let mut cursor = SeqCursor::new(before.last().map_or(0, |e| e.seq));
    kernel
        .submit_turn(
            sid,
            "hi".into(),
            tokio_util::sync::CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    // The receiver saw nothing (it "lagged"). The store has everything after the cursor.
    let missed = resync_after(kernel.as_ref(), sid, &mut cursor).await;
    assert!(
        missed
            .iter()
            .any(|e| matches!(e.kind, EventKind::TurnCompleted { .. }))
    );
    assert!(missed.windows(2).all(|w| w[0].seq < w[1].seq));
    // A second resync has nothing new.
    let again = resync_after(kernel.as_ref(), sid, &mut cursor).await;
    assert_eq!(again.len(), 0);
}
