//! The model's questions and checklist in the terminal UI.

use epicradle_codeintel::RepoMap;
use epicradle_harness::{ContextCompiler, load_workspace_harness};
use epicradle_mcp::McpSnapshot;
use epicradle_policy::PolicySnapshot;
use epicradle_runtime::{ApprovalMode, QuestionReply};
use epicradle_tui::app::{PendingApproval, PendingQuestion};
use epicradle_tui::{Command, Message, Model, ModelInit, UiMode};
use epicradle_types::{
    BudgetLedger, BudgetLimits, ChecklistItem, ChecklistStatus, EventEnvelope, EventId, EventKind,
    QuestionOption, RiskLevel, SessionId, ToolCallId, TrustLevel, TurnId,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tempfile::tempdir;

fn model() -> Model {
    let dir = tempdir().unwrap();
    let loaded = load_workspace_harness(dir.path()).unwrap();
    let bundle = ContextCompiler::compile(&loaded.surface, &loaded.tree, loaded.provenance, vec![]);
    Model::new(ModelInit {
        session_id: SessionId::new(),
        model_name: "epicradle-mock".into(),
        mode: UiMode::Workspace,
        context_bundle: bundle,
        harness_tree: loaded.tree,
        policy_snapshot: PolicySnapshot {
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
        },
        repo_map: RepoMap::default(),
        mcp_snapshot: McpSnapshot::default(),
        approval_mode: ApprovalMode::AskAllMutating,
        ledger: BudgetLedger::new(BudgetLimits::default()),
    })
}

fn screen(terminal: &Terminal<TestBackend>) -> String {
    let buffer = terminal.backend().buffer();
    let width = usize::from(buffer.area.width);
    buffer
        .content
        .chunks(width)
        .map(|row| {
            row.iter()
                .map(ratatui::buffer::Cell::symbol)
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn draw(model: &mut Model, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| model.view(frame)).unwrap();
    screen(&terminal)
}

fn event(model: &Model, seq: u64, kind: EventKind) -> Message {
    Message::KernelEvent(Box::new(EventEnvelope {
        seq,
        id: EventId::new(),
        session_id: model.session_id,
        parent_seq: None,
        timestamp: jiff::Timestamp::now(),
        kind,
    }))
}

fn options(labels: &[&str]) -> Vec<QuestionOption> {
    labels
        .iter()
        .map(|label| QuestionOption {
            label: (*label).into(),
            description: None,
        })
        .collect()
}

fn ask(model: &mut Model, labels: &[&str], multi_select: bool, asker: Option<&str>) {
    let approval = PendingApproval {
        turn_id: TurnId::new(),
        call_id: ToolCallId::new(),
        tool_name: "ask_user".into(),
        reason: "Which database?".into(),
        risk: RiskLevel::Low,
        intent: None,
        detail: None,
        suggested_prefix: None,
        access: None,
    };
    let question = PendingQuestion::new(
        "Which database?".into(),
        options(labels),
        multi_select,
        asker.map(Into::into),
    );
    model.update(Message::QuestionArrived(approval, question));
    // Keys are ignored for a moment after a prompt opens. Wait it out.
    std::thread::sleep(std::time::Duration::from_millis(450));
}

fn press(model: &mut Model, ch: char) -> Vec<Command> {
    model.update(Message::InputChar(ch))
}

fn sent_answer(commands: &[Command]) -> Option<QuestionReply> {
    commands.iter().find_map(|c| match c {
        Command::SendAnswer(reply) => Some(reply.clone()),
        _ => None,
    })
}

#[test]
fn a_question_shows_its_choices_and_the_worker_that_asks() {
    let mut model = model();
    ask(
        &mut model,
        &["Postgres", "SQLite"],
        false,
        Some("Schema worker"),
    );
    let screen = draw(&mut model, 100, 30);
    assert!(screen.contains("Question from Schema worker"), "{screen}");
    assert!(screen.contains("Which database?"));
    assert!(screen.contains("1 (•) Postgres"));
    assert!(screen.contains("2 ( ) SQLite"));
    assert!(screen.contains("Esc skips"));
}

#[test]
fn number_keys_and_arrows_choose_and_enter_sends_the_label() {
    let mut model = model();
    ask(&mut model, &["Postgres", "SQLite", "MySQL"], false, None);
    press(&mut model, '2');
    let out = model.update(Message::Submit);
    assert_eq!(
        sent_answer(&out),
        Some(QuestionReply::Answered("SQLite".into()))
    );
    assert!(model.pending_question.is_none() && model.pending_approval.is_none());

    ask(&mut model, &["Postgres", "SQLite", "MySQL"], false, None);
    model.update(Message::ScrollDown);
    model.update(Message::ScrollDown);
    model.update(Message::ScrollDown); // stays on the last choice
    let out = model.update(Message::Submit);
    assert_eq!(
        sent_answer(&out),
        Some(QuestionReply::Answered("MySQL".into()))
    );
}

#[test]
fn typing_gives_a_free_answer_and_overrides_the_highlighted_choice() {
    let mut model = model();
    ask(&mut model, &["Postgres", "SQLite"], false, None);
    for ch in "DuckDB 1.0".chars() {
        press(&mut model, ch);
    }
    model.update(Message::InputBackspace);
    let out = model.update(Message::Submit);
    assert_eq!(
        sent_answer(&out),
        Some(QuestionReply::Answered("DuckDB 1.".into()))
    );
}

#[test]
fn several_choices_can_be_picked_when_the_model_allows_it() {
    let mut model = model();
    ask(&mut model, &["Logs", "Metrics", "Traces"], true, None);
    press(&mut model, '1');
    press(&mut model, '3');
    press(&mut model, '1'); // picks it off again
    press(&mut model, '2');
    let out = model.update(Message::Submit);
    assert_eq!(
        sent_answer(&out),
        Some(QuestionReply::Answered("Metrics, Traces".into()))
    );
}

#[test]
fn escape_declines_and_the_question_never_becomes_an_approval() {
    let mut model = model();
    ask(&mut model, &["Postgres", "SQLite"], false, None);
    // An approval key does not approve anything: it is part of a typed answer, and nothing is
    // sent until Enter.
    let out = press(&mut model, 'a');
    assert!(out.iter().all(|c| !matches!(c, Command::SendApproval(_))));
    assert!(model.pending_question.is_some());
    let out = model.update(Message::CancelOrDismiss);
    assert_eq!(sent_answer(&out), Some(QuestionReply::Declined));
    assert!(model.pending_approval.is_none());
}

#[test]
fn a_question_with_nothing_chosen_or_typed_says_what_to_do() {
    let mut model = model();
    ask(&mut model, &[], false, None);
    let out = model.update(Message::Submit);
    assert!(sent_answer(&out).is_none());
    assert!(
        model.status_line.contains("Type an answer"),
        "{}",
        model.status_line
    );
}

fn checklist(model: &mut Model, items: &[(&str, ChecklistStatus)]) {
    let items = items
        .iter()
        .map(|(text, status)| ChecklistItem {
            text: (*text).into(),
            status: *status,
        })
        .collect();
    let message = event(
        model,
        9,
        EventKind::ChecklistUpdated {
            turn_id: TurnId::new(),
            items,
        },
    );
    model.update(message);
}

#[test]
fn the_checklist_strip_is_one_line_when_space_is_short_and_a_list_when_there_is_room() {
    let mut model = model();
    let before = draw(&mut model, 100, 40);
    assert!(!before.contains("Checklist"), "no list, no strip");

    checklist(
        &mut model,
        &[
            ("Map the code", ChecklistStatus::Done),
            ("Fix the bug", ChecklistStatus::InProgress),
            ("Add a test", ChecklistStatus::Pending),
        ],
    );
    let tall = draw(&mut model, 100, 40);
    assert!(tall.contains("Checklist 1/3 · Fix the bug"), "{tall}");
    assert!(tall.contains("[x] Map the code"), "{tall}");
    assert!(tall.contains("[>] Fix the bug"));
    assert!(tall.contains("[ ] Add a test"));

    let short = draw(&mut model, 100, 16);
    assert!(short.contains("Checklist 1/3 · Fix the bug"), "{short}");
    assert!(!short.contains("[ ] Add a test"), "{short}");
}

#[test]
fn the_checklist_follows_new_events_and_the_command_lists_it() {
    let mut model = model();
    model.update(Message::SystemNotice("clear".into()));
    checklist(&mut model, &[("One", ChecklistStatus::InProgress)]);
    checklist(
        &mut model,
        &[
            ("One", ChecklistStatus::Done),
            ("Two", ChecklistStatus::InProgress),
        ],
    );
    assert_eq!(model.checklist.len(), 2);
    model.update(Message::Paste("/checklist".into()));
    model.update(Message::Submit);
    let shown = model.entries.last().unwrap();
    assert!(shown.body.contains("Checklist 1/2 · Two"), "{}", shown.body);
    assert!(shown.body.contains("[x] One") && shown.body.contains("[>] Two"));
}

#[test]
fn a_chat_without_a_checklist_says_so() {
    let mut model = model();
    model.update(Message::Paste("/checklist".into()));
    model.update(Message::Submit);
    let shown = model.entries.last().unwrap();
    assert!(shown.body.contains("No checklist yet"), "{}", shown.body);
}

fn click(model: &mut Model, id: epicradle_tui::RegionId) -> Vec<Command> {
    let r = model
        .hitmap
        .rect_of(id)
        .unwrap_or_else(|| panic!("missing {id:?}"));
    assert_eq!(model.hitmap.hit_test(r.x, r.y), Some(id));
    model.update(Message::MouseClick { col: r.x, row: r.y })
}

#[test]
fn mouse_question_scroll_and_confirm_are_separate() {
    use epicradle_tui::RegionId::*;
    let mut m = model();
    ask(&mut m, &["One", "Two", "Three", "Four"], true, None);
    draw(&mut m, 40, 10);
    assert_eq!(click(&mut m, QuestionChoice(0)), Vec::<Command>::new());
    for _ in 0..4 {
        m.update(Message::MouseScroll {
            col: 10,
            row: 4,
            down: true,
        });
    }
    draw(&mut m, 40, 10);
    assert_eq!(click(&mut m, QuestionChoice(3)), Vec::<Command>::new());
    assert_eq!(
        sent_answer(&click(&mut m, ConfirmReply)),
        Some(QuestionReply::Answered("One, Four".into()))
    );
    ask(&mut m, &[], false, None);
    draw(&mut m, 40, 10);
    assert_eq!(
        sent_answer(&click(&mut m, CancelReply)),
        Some(QuestionReply::Declined)
    );
}

#[test]
fn narrow_workspace_menu_round_trips_every_tab_and_protects_the_draft() {
    use epicradle_tui::{InspectorTab, PaneId, RegionId};
    let mut m = model();
    m.update(Message::Paste("keep me".into()));
    for tab in InspectorTab::ALL {
        draw(&mut m, 40, 18);
        click(&mut m, RegionId::Menu);
        draw(&mut m, 40, 18);
        click(&mut m, RegionId::InspectorTab(tab));
        draw(&mut m, 40, 18);
        assert_eq!(m.active_pane, PaneId::Inspector);
        assert_eq!(m.inspector_tab, tab);
        click(&mut m, RegionId::Menu);
        draw(&mut m, 40, 18);
        click(&mut m, RegionId::Pane(PaneId::Composer));
        assert_eq!(m.active_pane, PaneId::Composer);
        assert_eq!(m.input, "keep me");
    }
}

#[test]
fn caret_clicks_respect_wide_graphemes_and_scrolled_rows() {
    use epicradle_tui::RegionId;
    let mut m = model();
    m.update(Message::Paste(format!(
        "{}界e\u{301}nd",
        "line\n".repeat(20)
    )));
    draw(&mut m, 60, 20);
    let r = m.hitmap.rect_of(RegionId::InputText).unwrap();
    m.update(Message::MouseClick {
        col: r.x + 3,
        row: r.bottom() - 1,
    });
    m.update(Message::InputChar('!'));
    assert!(m.input.ends_with("界e\u{301}!nd"), "{}", m.input);
}

#[test]
fn palette_drag_never_runs_a_command_and_blank_chrome_is_inert() {
    use epicradle_tui::{RegionId, hitmap::Track};
    let mut m = model();
    m.update(Message::TogglePalette);
    draw(&mut m, 80, 22);
    assert_eq!(click(&mut m, RegionId::Surface), Vec::<Command>::new());
    assert!(m.palette_open);
    let max = m.filtered_palette().len() - 1;
    assert_eq!(
        click(&mut m, RegionId::Track(Track::Palette, max)),
        Vec::<Command>::new()
    );
    assert_eq!(
        m.update(Message::MouseDrag { col: 0, row: 99 }),
        Vec::<Command>::new()
    );
    m.update(Message::MouseUp);
    draw(&mut m, 80, 22);
    assert_eq!(m.palette_state.selected(), Some(max));
    click(&mut m, RegionId::CloseModal);
    assert!(!m.palette_open);
}

#[test]
fn mouse_dictation_needs_confirmation_in_a_question() {
    use epicradle_tui::RegionId;
    let mut m = model();
    ask(&mut m, &[], false, None);
    draw(&mut m, 60, 18);
    assert_eq!(click(&mut m, RegionId::Dictate), vec![Command::Record]);
    draw(&mut m, 60, 18);
    assert_eq!(
        click(&mut m, RegionId::Dictate),
        vec![Command::FinishRecording]
    );
    m.update(Message::VoiceResult(Ok(Some(("SQLite".into(), false)))));
    draw(&mut m, 60, 18);
    assert!(m.pending_question.is_some());
    assert_eq!(
        sent_answer(&click(&mut m, RegionId::ConfirmReply)),
        Some(QuestionReply::Answered("SQLite".into()))
    );
}

#[test]
fn menu_saves_draft_and_queue_is_independent_of_stop() {
    use epicradle_tui::RegionId;
    let mut m = model();
    m.update(Message::Paste("remember".into()));
    draw(&mut m, 90, 28);
    click(&mut m, RegionId::Menu);
    draw(&mut m, 90, 28);
    assert_eq!(click(&mut m, RegionId::SaveDraft), Vec::<Command>::new());
    assert_eq!(m.drafts, vec!["remember"]);
    m.update(Message::Paste("start".into()));
    m.update(Message::Submit);
    m.update(Message::Paste("continue".into()));
    draw(&mut m, 90, 28);
    assert!(
        matches!(click(&mut m,RegionId::QueueInput).as_slice(),[Command::QueueMessage{text,..}] if text=="continue")
    );
    assert!(m.is_busy);
}

#[test]
fn menu_scroll_survives_resize_and_keeps_the_workspace_inert() {
    use epicradle_tui::{InspectorTab, RegionId};
    let mut m = model();
    draw(&mut m, 80, 24);
    click(&mut m, RegionId::Menu);
    draw(&mut m, 28, 9);
    assert!(m.hitmap.rect_of(RegionId::ComposerSendOrCancel).is_none());
    for _ in 0..12 {
        click(&mut m, RegionId::MenuStep(true));
        draw(&mut m, 28, 9);
    }
    click(&mut m, RegionId::InspectorTab(InspectorTab::Mesh));
    assert_eq!(m.inspector_tab, InspectorTab::Mesh);
}

#[test]
fn copy_question_or_individual_commands_without_submitting_or_changing_a_draft() {
    use epicradle_tui::RegionId::CopyQuestion;
    let mut m = model();
    ask(&mut m, &["One", "Two"], false, None);
    let prompt = "Run `git status --short` or this?\n```sh\necho '世界'\nprintf hello\n```";
    m.pending_question.as_mut().unwrap().question = prompt.into();
    m.update(Message::Paste("my answer".into()));
    let before = m.pending_question.clone();
    let shown = draw(&mut m, 42, 22);
    assert!(shown.contains("Copy code"), "{shown}");
    for (index, expected) in [
        (None, prompt),
        (Some(0), "git status --short"),
        (Some(1), "echo '世界'\nprintf hello"),
    ] {
        assert_eq!(
            click(&mut m, CopyQuestion(index)),
            vec![Command::CopyText(expected.into())]
        );
        assert_eq!(m.pending_question, before);
    }
}

#[test]
fn question_drag_preserves_unicode_and_real_not_visual_line_breaks() {
    use epicradle_tui::RegionId::QuestionText;
    let mut m = model();
    ask(&mut m, &[], false, None);
    let prompt = "界abcdefghijklmnopqrstuvwxyz0123456789\nlast";
    m.pending_question.as_mut().unwrap().question = prompt.into();
    draw(&mut m, 30, 16);
    let last = m
        .hitmap
        .rect_of(QuestionText(prompt.len() - 4, prompt.len()))
        .unwrap();
    m.update(Message::MouseClick {
        col: last.x + 3,
        row: last.y,
    });
    m.update(Message::MouseDrag {
        col: last.x + 1,
        row: last.y - 2,
    });
    draw(&mut m, 30, 16);
    assert_eq!(
        m.update(Message::MouseUp),
        vec![Command::CopyText(prompt.into())]
    );
    assert!(m.pending_question.is_some());
}

#[test]
fn long_free_answers_follow_the_caret_across_resize_and_keep_the_full_value() {
    let mut m = model();
    ask(&mut m, &["Yes", "No"], false, None);
    let answer = format!("{} END", "界e\u{301} long word ".repeat(40));
    m.update(Message::Paste(answer.clone()));
    for (w, h) in [(80, 26), (32, 10), (24, 8), (100, 30)] {
        let shown = draw(&mut m, w, h);
        assert!(shown.contains("END▏"), "{shown}");
        assert!(shown.contains("Send"), "{shown}");
    }
    m.update(Message::InputBackspace);
    assert!(draw(&mut m, 32, 10).contains("EN▏"));
    press(&mut m, 'D');
    assert_eq!(
        sent_answer(&m.update(Message::Submit)),
        Some(QuestionReply::Answered(answer))
    );
}
