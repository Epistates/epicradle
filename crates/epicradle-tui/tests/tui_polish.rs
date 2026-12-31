//! First-run guidance, plain wording, one name per command, safe leaving, queued messages,
//! standing approvals, worker counts and the start screen.

use epicradle_codeintel::RepoMap;
use epicradle_harness::{ContextCompiler, load_workspace_harness};
use epicradle_mcp::McpSnapshot;
use epicradle_policy::PolicySnapshot;
use epicradle_runtime::{ApprovalGrant, ApprovalMode};
use epicradle_tui::app::{DiffRecord, PendingApproval, TranscriptKind};
use epicradle_tui::{
    Command, InspectorTab, Message, Model, ModelInit, PaneId, RegionId, UiMode, map_terminal_event,
};
use epicradle_types::{
    ApprovalDecision, BudgetLedger, BudgetLimits, EventEnvelope, EventId, EventKind, FinishReason,
    RiskLevel, SessionId, ToolCallId, TrustLevel, TurnId,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui_termina::termina::Event;
use ratatui_termina::termina::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, Modifiers};
use tempfile::tempdir;

fn model_named(name: &str, mode: UiMode) -> Model {
    let dir = tempdir().unwrap();
    let loaded = load_workspace_harness(dir.path()).unwrap();
    let bundle = ContextCompiler::compile(&loaded.surface, &loaded.tree, loaded.provenance, vec![]);
    Model::new(ModelInit {
        session_id: SessionId::new(),
        model_name: name.into(),
        mode,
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

fn model() -> Model {
    model_named("epicradle-mock", UiMode::Workspace)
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

fn say(model: &mut Model, text: &str) -> Vec<Command> {
    model.update(Message::Paste(text.into()));
    model.update(Message::Submit)
}

fn errors(model: &Model) -> Vec<&str> {
    model
        .entries
        .iter()
        .filter(|e| e.title == "Error")
        .map(|e| e.body.as_str())
        .collect()
}

fn approval(prefix: Option<&str>) -> PendingApproval {
    PendingApproval {
        turn_id: TurnId::new(),
        call_id: ToolCallId::new(),
        tool_name: "shell".into(),
        reason: "shell `cargo test -p x`".into(),
        risk: RiskLevel::High,
        intent: None,
        detail: None,
        suggested_prefix: prefix.map(Into::into),
        access: None,
    }
}

fn open_approval(model: &mut Model, prefix: Option<&str>) {
    model.update(Message::ApprovalArrived(approval(prefix)));
    // Keys are ignored for a moment after a prompt opens. Wait it out.
    std::thread::sleep(std::time::Duration::from_millis(450));
}

// ---- 1. first run and errors ----

#[test]
fn a_missing_model_shows_one_message_that_points_to_the_model_command() {
    let mut model = model_named("", UiMode::Workspace);
    say(&mut model, "hello");
    let kernel_text =
        "No model selected. Choose a provider and model for this session, then try again.";
    model.update(event(
        &model,
        2,
        EventKind::ErrorOccurred {
            message: kernel_text.into(),
        },
    ));
    model.update(Message::TurnFailed(format!("invalid input: {kernel_text}")));
    let shown = errors(&model);
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert!(shown[0].contains("/model"), "{shown:?}");
    assert!(!shown[0].contains("invalid input"), "{shown:?}");
    assert!(!model.is_busy);
}

#[test]
fn a_provider_error_is_not_shown_twice() {
    let mut model = model();
    say(&mut model, "hello");
    model.update(event(
        &model,
        2,
        EventKind::ErrorOccurred {
            message: "provider error: rate limited".into(),
        },
    ));
    model.update(Message::TurnFailed("provider error: rate limited".into()));
    assert_eq!(errors(&model), vec!["provider error: rate limited"]);
    // A different failure on the next turn is still shown.
    say(&mut model, "again");
    model.update(Message::TurnFailed("provider error: offline".into()));
    assert_eq!(errors(&model).len(), 2);
}

#[test]
fn every_unusual_ending_says_what_to_do_next_in_plain_words() {
    for (reason, must_contain) in [
        (FinishReason::StepLimit, "step limit"),
        (FinishReason::MaxTokens, "cut off"),
        (FinishReason::Failed, "failed"),
        (FinishReason::BudgetExceeded, "/meter"),
    ] {
        let mut model = model();
        say(&mut model, "work");
        model.update(event(
            &model,
            3,
            EventKind::TurnCompleted {
                turn_id: TurnId::new(),
                finish_reason: reason,
            },
        ));
        let notice = model
            .entries
            .iter()
            .find(|e| e.title == "Turn stopped")
            .unwrap_or_else(|| panic!("no notice for {reason:?}"));
        assert!(notice.body.contains(must_contain), "{}", notice.body);
        assert!(!model.status_line.contains(&format!("{reason:?}")));
        assert!(!notice.body.contains(&format!("{reason:?}")));
    }
}

#[test]
fn approval_answers_are_described_not_printed_as_internal_names() {
    let mut model = model();
    open_approval(&mut model, None);
    model.update(Message::ResolveApproval(ApprovalDecision::AllowSession));
    assert!(model.status_line.contains("every `shell` call"));
    assert!(!model.status_line.contains("AllowSession"));
}

#[test]
fn long_commands_show_a_status_and_the_spinner_until_they_finish() {
    for (command, shown) in [
        ("/compact", "Compacting"),
        ("/eval", "self-check"),
        ("/evolve", "Improving"),
        ("/reflect", "Reflecting"),
        ("/export", "Exporting"),
        ("/checkpoints", "Listing"),
    ] {
        let mut model = model();
        assert!(!model.is_working());
        let cmds = say(&mut model, command);
        assert_eq!(cmds.len(), 1, "{command}");
        assert!(model.status_line.contains(shown), "{}", model.status_line);
        assert!(model.is_working(), "{command}");
        assert!(model.tick_rate().is_some(), "{command}");
        model.update(Message::TaskFinished("done".into()));
        assert!(!model.is_working(), "{command}");
    }
}

// ---- 2. commands ----

#[test]
fn help_lists_every_command_from_the_palette_table() {
    let mut model = model();
    say(&mut model, "/help");
    let help = &model.entries.last().unwrap().body;
    for slash in [
        "/model", "/plan", "/ask", "/auto", "/policy", "/workers", "/resume", "/exit",
    ] {
        assert!(help.contains(slash), "{slash} missing from {help}");
    }
    assert!(!help.contains("/policy-cycle"));
    // `?` on an empty composer shows the same text.
    let mut model = self::model();
    model.update(Message::InputChar('?'));
    assert_eq!(model.input, "");
    assert_eq!(&model.entries.last().unwrap().body, help);
    // A question mark inside text is just text.
    model.update(Message::Paste("why".into()));
    model.update(Message::InputChar('?'));
    assert_eq!(model.input, "why?");
}

#[test]
fn three_commands_set_the_approval_mode_and_the_cycle_commands_are_gone() {
    let mut model = model();
    for (command, mode) in [
        ("/plan", ApprovalMode::ReadOnlyPlan),
        ("/plan", ApprovalMode::ReadOnlyPlan),
        ("/auto", ApprovalMode::AutoApproveAll),
        ("/ask", ApprovalMode::AskAllMutating),
    ] {
        let cmds = say(&mut model, command);
        assert_eq!(model.approval_mode, mode, "{command}");
        assert!(cmds.contains(&Command::SetApprovalMode(mode)));
    }
    for gone in ["/policy-cycle", "/policy-auto"] {
        say(&mut model, gone);
        assert!(
            model
                .entries
                .last()
                .unwrap()
                .body
                .contains("Unknown command"),
            "{gone}"
        );
    }
    // `/policy` only opens the inspector.
    say(&mut model, "/policy");
    assert_eq!(model.inspector_tab, InspectorTab::Policy);
    assert_eq!(model.approval_mode, ApprovalMode::AskAllMutating);
}

#[test]
fn duplicate_names_are_aliases_and_each_action_has_one_visible_row() {
    let mut model = model();
    let cmds = say(&mut model, "/sessions");
    assert!(model.sessions_modal_open && cmds.contains(&Command::LoadSessionsList));
    assert_eq!(
        say(&mut model_named("m", UiMode::Workspace), "/quit"),
        vec![Command::Quit]
    );
    assert_eq!(
        say(&mut model_named("m", UiMode::Workspace), "/q"),
        vec![Command::Quit]
    );
    let mut m = self::model();
    say(&mut m, "/swarm");
    assert_eq!(m.inspector_tab, InspectorTab::Swarm);
    assert_eq!(InspectorTab::Swarm.title(), "Workers");
    // The palette lists /resume and /exit once and never the alias.
    let mut m = self::model();
    m.update(Message::TogglePalette);
    for alias in ["/sessions", "/quit", "/swarm", "/policy-cycle"] {
        m.palette_query = alias.into();
        assert!(
            m.filtered_palette().iter().all(|a| a.slash != alias),
            "{alias} is listed"
        );
    }
    m.palette_query.clear();
    let all = m.filtered_palette();
    for slash in ["/resume", "/exit"] {
        assert_eq!(all.iter().filter(|a| a.slash == slash).count(), 1);
    }
}

#[test]
fn the_palette_footer_names_what_enter_does_on_each_page() {
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    let mut model = model();
    model.update(Message::TogglePalette);
    terminal.draw(|f| model.view(f)).unwrap();
    let text = screen(&terminal);
    assert!(text.contains("Enter run"), "{text}");
    assert!(!text.contains("Enter resume"));
    model.update(Message::TogglePalette);
    model.update(Message::OpenPrompts);
    terminal.draw(|f| model.view(f)).unwrap();
    assert!(screen(&terminal).contains("Enter jump to prompt"));
}

#[test]
fn alt_keys_do_what_their_commands_do() {
    let alt = |c: char| {
        map_terminal_event(
            &Event::Key(KeyEvent {
                code: KeyCode::Char(c),
                modifiers: Modifiers::ALT,
                kind: KeyEventKind::Press,
                state: KeyEventState::NONE,
            }),
            UiMode::Workspace,
        )
        .unwrap()
    };
    for (key, command) in [
        ('5', "/map"),
        ('7', "/crew"),
        ('8', "/missions"),
        ('9', "/mesh"),
    ] {
        let mut by_key = model();
        let mut by_command = model();
        let from_key = by_key.update(alt(key));
        let from_command = say(&mut by_command, command);
        assert_eq!(from_key, from_command, "Alt+{key} and {command}");
        assert!(
            from_key
                .iter()
                .any(|c| matches!(c, Command::RefreshRepoMap | Command::RefreshControlPlane)),
            "{command} refreshes"
        );
    }
}

#[test]
fn raw_mode_keeps_history_recall_and_says_when_a_tab_key_switches_view() {
    let mut model = model_named("m", UiMode::Raw);
    model.update(Message::Paste("earlier".into()));
    model.update(Message::Submit);
    model.update(Message::TurnFinished(FinishReason::Stop));
    model.update(Message::CyclePane);
    assert_eq!(model.active_pane, PaneId::Composer);
    model.update(Message::ScrollUp);
    assert_eq!(model.input, "earlier");
    // Alt+N leaves Raw for Workspace and says so.
    model.update(Message::SelectInspectorTab(InspectorTab::Diffs));
    assert_eq!(model.mode, UiMode::Workspace);
    assert!(
        model.status_line.contains("Workspace") && model.status_line.contains("Ctrl+G"),
        "{}",
        model.status_line
    );
}

// ---- 3. destructive and surprising actions ----

#[test]
fn the_composer_button_is_named_for_what_it_does() {
    let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
    let mut model = model();
    terminal.draw(|f| model.view(f)).unwrap();
    let text = screen(&terminal);
    assert!(text.contains("New chat"), "{text}");
    assert!(!text.contains("[Clear]"));
}

#[test]
fn leaving_a_running_turn_asks_first_and_the_same_request_confirms() {
    let mut model = model();
    say(&mut model, "work");
    assert!(model.is_busy);
    let first = model.update(Message::CreateNewSession);
    assert!(first.is_empty(), "{first:?}");
    assert!(
        model.status_line.contains("Do it again"),
        "{}",
        model.status_line
    );
    let second = model.update(Message::CreateNewSession);
    assert_eq!(second, vec![Command::CreateNewSession]);
    // /clear, Ctrl+O and [+ New Session] all follow the same rule.
    let mut model = self::model();
    say(&mut model, "work");
    assert_eq!(say(&mut model, "/clear"), Vec::<Command>::new());
    let other = SessionId::new();
    assert_eq!(
        model.update(Message::SwitchToSession(other)),
        Vec::<Command>::new()
    );
    assert_eq!(
        model.update(Message::SwitchToSession(other)),
        vec![Command::SwitchSession(other)]
    );
}

#[test]
fn ctrl_c_and_esc_keep_a_draft_recoverable_and_a_second_ctrl_c_quits() {
    let mut model = model();
    model.update(Message::Paste("a long draft".into()));
    assert_eq!(model.update(Message::Quit), Vec::<Command>::new());
    assert_eq!(model.input, "");
    model.update(Message::ScrollUp);
    assert_eq!(model.input, "a long draft");
    // Esc clears too, and Up brings it back.
    model.update(Message::CancelOrDismiss);
    assert_eq!(model.input, "");
    model.update(Message::ScrollUp);
    assert_eq!(model.input, "a long draft");
    model.update(Message::KillLine);
    // With nothing in the composer Ctrl+C quits at once.
    assert_eq!(model.update(Message::Quit), vec![Command::Quit]);
    // During a turn the first Ctrl+C still cancels.
    let mut busy = self::model();
    say(&mut busy, "work");
    assert_eq!(busy.update(Message::Quit), vec![Command::CancelTurn]);
}

#[test]
fn a_message_typed_during_a_turn_is_queued_shown_and_sent_when_the_turn_ends() {
    let mut model = model();
    say(&mut model, "first");
    assert!(model.is_busy);
    let cmds = say(&mut model, "and also this");
    // The kernel is offered the message so the turn can read it between tool calls.
    assert!(
        matches!(&cmds[..], [Command::QueueMessage { text, .. }] if text == "and also this"),
        "{cmds:?}"
    );
    let texts = |m: &Model| {
        m.queued_prompts
            .iter()
            .map(|q| q.text.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(texts(&model), vec!["and also this".to_owned()]);
    assert!(
        model.status_line.contains("Queued"),
        "{}",
        model.status_line
    );
    let done = model.update(event(
        &model,
        5,
        EventKind::TurnCompleted {
            turn_id: TurnId::new(),
            finish_reason: FinishReason::Stop,
        },
    ));
    assert!(
        done.iter()
            .any(|c| matches!(c, Command::SubmitPrompt(p) if p == "and also this")),
        "{done:?}"
    );
    assert!(model.is_busy);
    assert_eq!(texts(&model), Vec::<String>::new());
    // The late echo of the first turn's end must not end the second turn.
    model.update(Message::TurnFinished(FinishReason::Stop));
    assert!(model.is_busy);
}

#[test]
fn a_message_that_leads_with_hash_is_kept_as_a_draft_and_never_sent() {
    let mut model = model();
    // Idle: nothing is sent, nothing is queued, the composer empties.
    let cmds = say(&mut model, "# remember to rename the helper");
    assert_eq!(cmds, Vec::<Command>::new());
    assert!(!model.is_busy);
    assert_eq!(model.input, "");
    assert_eq!(
        model.drafts,
        vec!["remember to rename the helper".to_owned()]
    );
    assert_eq!(model.queued_prompts.len(), 0);
    // During a turn it is a draft too, not a queued message.
    say(&mut model, "work");
    assert!(model.is_busy);
    let cmds = say(&mut model, "# second thought");
    assert_eq!(cmds, Vec::<Command>::new());
    assert_eq!(model.drafts.len(), 2);
    assert_eq!(model.queued_prompts.len(), 0);
    // The turn ending does not send drafts.
    let done = model.update(event(
        &model,
        5,
        EventKind::TurnCompleted {
            turn_id: TurnId::new(),
            finish_reason: FinishReason::Stop,
        },
    ));
    assert!(
        !done.iter().any(|c| matches!(c, Command::SubmitPrompt(_))),
        "{done:?}"
    );
    // They show above the composer.
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|f| model.view(f)).unwrap();
    let text = screen(&terminal);
    assert!(text.contains("Drafts (2)"), "{text}");
    assert!(text.contains("second thought"), "{text}");
    // A bare # saves nothing and keeps what was typed.
    assert_eq!(say(&mut model, "#"), Vec::<Command>::new());
    assert_eq!(model.drafts.len(), 2);
    assert_eq!(model.input, "#");
    model.update(Message::KillLine);
    // Editing brings it back still led by `# `, so Enter keeps it again.
    model.update(Message::EditDraft(0));
    assert_eq!(model.input, "# remember to rename the helper");
    assert_eq!(model.drafts.len(), 1);
    model.update(Message::Submit);
    assert_eq!(model.drafts.len(), 2);
    model.update(Message::RemoveDraft(0));
    assert_eq!(model.drafts.len(), 1);
    // A hash not followed by a space is an ordinary message (`#123`, a heading, a shebang).
    for text in ["#123 fix this", "## Heading", "#!/bin/sh"] {
        let mut model = self::model();
        let cmds = say(&mut model, text);
        assert!(
            cmds.iter()
                .any(|c| matches!(c, Command::SubmitPrompt(p) if p == text)),
            "{text}: {cmds:?}"
        );
    }
    // `\#` sends a message that really starts with a hash.
    let cmds = say(&mut model, "\\#1 priority");
    assert!(
        cmds.iter()
            .any(|c| matches!(c, Command::SubmitPrompt(p) if p == "#1 priority")),
        "{cmds:?}"
    );
    // /drafts <n> edits, /drafts clear drops all.
    say(&mut model, "/drafts 1");
    assert!(model.input.starts_with("# "), "{}", model.input);
    model.update(Message::KillLine);
    say(&mut model, "/drafts clear");
    assert_eq!(model.drafts.len(), 0);
}

#[test]
fn a_queued_message_comes_back_to_the_composer_when_the_turn_is_cancelled() {
    let mut model = model();
    say(&mut model, "first");
    say(&mut model, "queued text");
    model.update(event(
        &model,
        5,
        EventKind::TurnCompleted {
            turn_id: TurnId::new(),
            finish_reason: FinishReason::Cancelled,
        },
    ));
    assert!(!model.is_busy);
    assert_eq!(model.input, "queued text");
}

#[test]
fn untaint_explains_first_and_acts_only_when_asked_again() {
    let mut model = model();
    // A chat that never read untrusted content has nothing to clear.
    // It says so, and asks the kernel in case this view is behind.
    assert_eq!(
        say(&mut model, "/untaint"),
        vec![Command::RefreshPolicySnapshot]
    );
    assert!(
        model.status_line.contains("has not read untrusted"),
        "{}",
        model.status_line
    );

    model.policy_snapshot.tainted = true;
    model.policy_snapshot.trust_note =
        Some("This chat read untrusted content (`web_fetch`)".into());
    let first = say(&mut model, "/untaint");
    assert!(
        !first.contains(&Command::Untaint),
        "the first request only explains: {first:?}"
    );
    let shown = &model.entries.last().unwrap().body;
    assert!(
        shown.contains("web_fetch") && shown.contains("again"),
        "{shown}"
    );

    let second = say(&mut model, "/untaint");
    assert!(second.contains(&Command::Untaint), "{second:?}");
}

#[test]
fn handoff_writes_the_file_and_pull_sends_it_as_the_first_message() {
    let mut model = model();
    assert_eq!(say(&mut model, "/handoff"), vec![Command::WriteHandoff]);
    assert_eq!(
        say(&mut model, "/handoff pull"),
        vec![Command::PullHandoff(None)]
    );
    assert_eq!(
        say(&mut model, "/handoff pull 2"),
        vec![Command::PullHandoff(Some(2))]
    );
    assert_eq!(
        say(&mut model, "/handoff list"),
        vec![Command::ListHandoffs]
    );
    // A bad number is said, not sent.
    let bad = say(&mut model, "/handoff pull two");
    assert!(
        !bad.iter().any(|c| matches!(c, Command::PullHandoff(_))),
        "{bad:?}"
    );
    assert!(
        model
            .entries
            .last()
            .unwrap()
            .body
            .contains("not a handoff number"),
        "{}",
        model.entries.last().unwrap().body
    );

    // What the kernel returns becomes the message of a new turn.
    let sent = model.update(Message::HandoffPulled(Ok("Continue the work".into())));
    assert!(
        sent.contains(&Command::SubmitPrompt("Continue the work".into())),
        "{sent:?}"
    );

    // No handoff: say why and send nothing.
    let mut model = self::model();
    let none = model.update(Message::HandoffPulled(Err("No handoff to pick up".into())));
    assert!(
        !none.iter().any(|c| matches!(c, Command::SubmitPrompt(_))),
        "{none:?}"
    );
    assert!(
        model.entries.last().unwrap().body.contains("No handoff"),
        "{}",
        model.entries.last().unwrap().body
    );
}

#[test]
fn allow_gives_a_folder_or_a_command_ahead_of_time_and_reports_the_answer() {
    let mut model = model();
    assert_eq!(
        say(&mut model, "/allow ~/notes --write"),
        vec![Command::GrantApproval(ApprovalGrant::Folder {
            path: "~/notes".into(),
            write: true,
            always: false,
        })]
    );
    assert_eq!(
        say(&mut model, "/allow command cargo check"),
        vec![Command::GrantApproval(ApprovalGrant::AlwaysCommand {
            prefix: "cargo check".into(),
        })]
    );
    // Nothing to allow: the usage shows and nothing is sent.
    assert_eq!(say(&mut model, "/allow"), Vec::<Command>::new());
    assert!(
        model
            .entries
            .last()
            .unwrap()
            .body
            .contains("/allow command"),
        "{}",
        model.entries.last().unwrap().body
    );

    // The kernel's answer is said in plain words and refreshes the Policy tab.
    let given = ApprovalGrant::AlwaysCommand {
        prefix: "cargo check".into(),
    };
    let cmds = model.update(Message::GrantGiven(Ok(given)));
    assert_eq!(cmds, vec![Command::RefreshGrants]);
    let shown = &model.entries.last().unwrap().body;
    assert!(
        shown.contains("cargo check") && shown.contains("/revoke"),
        "{shown}"
    );
    let cmds = model.update(Message::GrantGiven(Err(
        "`/` is the top of the disk and cannot be allowed.".into(),
    )));
    assert_eq!(cmds, Vec::<Command>::new());
    assert!(
        model
            .entries
            .last()
            .unwrap()
            .body
            .contains("top of the disk")
    );
}

#[test]
fn a_remembering_answer_says_when_the_chat_is_tainted_and_it_will_not_be_kept() {
    let mut model = model();
    model.policy_snapshot.tainted = true;
    model.update(Message::ApprovalArrived(approval(None)));
    std::thread::sleep(std::time::Duration::from_millis(450));
    let cmds = model.update(Message::InputChar('s'));
    assert_eq!(
        cmds,
        vec![Command::SendApproval(ApprovalDecision::AllowSession)]
    );
    assert!(
        model.status_line.contains("not remembered"),
        "{}",
        model.status_line
    );
}

#[test]
fn u_in_the_prompt_of_a_tainted_chat_untaints_after_asking_twice_and_leaves_the_prompt_open() {
    let mut model = model();
    // A clean chat offers no [u], and the key does nothing.
    model.update(Message::ApprovalArrived(approval(None)));
    std::thread::sleep(std::time::Duration::from_millis(450));
    assert_eq!(model.update(Message::InputChar('u')), Vec::<Command>::new());
    model.update(Message::ResolveApproval(ApprovalDecision::Deny));

    model.policy_snapshot.tainted = true;
    model.update(Message::ApprovalArrived(approval(None)));
    std::thread::sleep(std::time::Duration::from_millis(450));
    let mut terminal = Terminal::new(TestBackend::new(110, 40)).unwrap();
    terminal.draw(|f| model.view(f)).unwrap();
    let text = screen(&terminal);
    assert!(text.contains("[u] Treat this chat as clean"), "{text}");
    // The first press explains. It does not answer the prompt.
    let first = model.update(Message::InputChar('u'));
    assert_eq!(first, Vec::<Command>::new());
    assert!(model.pending_approval.is_some());
    assert!(model.status_line.contains("again"), "{}", model.status_line);
    // The second marks the chat clean, and the prompt stays for its own answer.
    let second = model.update(Message::InputChar('U'));
    assert!(second.contains(&Command::Untaint), "{second:?}");
    assert!(model.pending_approval.is_some());
}

#[test]
fn an_approval_that_arrives_while_typing_waits_and_keys_cannot_answer_it() {
    let mut model = model();
    // The user is in the middle of a message.
    for ch in "writing a note".chars() {
        model.update(Message::InputChar(ch));
    }
    model.update(Message::ApprovalArrived(approval(None)));
    assert!(model.pending_approval.is_none(), "it is not on screen yet");
    assert!(model.held_prompt.is_some(), "it waits");

    // More typing goes to the composer, whatever the letters are.
    for ch in "asdf".chars() {
        let cmds = model.update(Message::InputChar(ch));
        assert!(
            !cmds.iter().any(|c| matches!(c, Command::SendApproval(_))),
            "{cmds:?}"
        );
    }
    assert_eq!(model.input, "writing a noteasdf");

    // Tab brings it up on request, and its keys then wait a moment as for any new prompt.
    model.update(Message::CyclePane);
    assert!(model.pending_approval.is_some());
    assert!(model.held_prompt.is_none());
    let cmds = model.update(Message::InputChar('a'));
    assert!(
        !cmds.iter().any(|c| matches!(c, Command::SendApproval(_))),
        "a key typed as the prompt appears does not answer it: {cmds:?}"
    );
}

#[test]
fn messages_queued_during_a_turn_can_be_taken_back_or_edited() {
    let mut model = model();
    say(&mut model, "first");
    assert!(model.is_busy);
    say(&mut model, "second");
    say(&mut model, "third");
    assert_eq!(model.queued_prompts.len(), 2);

    // The kernel took the first one: removing it afterwards asks the kernel to give it back.
    let local = model.queued_prompts[0].local;
    model.update(Message::QueueAck { local, id: 41 });
    let cmds = model.update(Message::RemoveQueued(0));
    assert_eq!(cmds, vec![Command::UnqueueMessage(41)]);
    assert_eq!(model.queued_prompts.len(), 1);

    // Up in an empty composer brings the newest back for editing.
    assert_eq!(model.input, "");
    model.update(Message::ScrollUp);
    assert_eq!(model.input, "third");
    assert_eq!(model.queued_prompts.len(), 0);

    // An acknowledgement for a message that was edited away in the meantime is given back.
    let stray = model.update(Message::QueueAck { local: 999, id: 7 });
    assert_eq!(stray, vec![Command::UnqueueMessage(7)]);
}

#[test]
fn a_queued_message_the_turn_read_leaves_the_queue_and_shows_in_the_conversation() {
    let mut model = model();
    say(&mut model, "first");
    say(&mut model, "also this");
    assert_eq!(model.queued_prompts.len(), 1);
    let delivered = epicradle_types::Message::text(
        epicradle_types::Role::User,
        epicradle_types::TrustLevel::TrustedUser,
        format!("{}\nalso this", epicradle_runtime::QUEUED_MESSAGE_PREFIX),
    );
    model.update(event(
        &model,
        6,
        EventKind::ModelInput {
            turn_id: TurnId::new(),
            source: epicradle_types::ModelInputSource::QueuedUserMessage,
            message: delivered,
        },
    ));
    assert_eq!(model.queued_prompts.len(), 0);
    let last = model.entries.last().unwrap();
    assert_eq!(last.body, "also this");
    assert!(last.title.contains("between tool calls"), "{}", last.title);
}

#[test]
fn thinking_streams_into_the_conversation_and_stays_open_when_it_ends() {
    let mut model = model();
    say(&mut model, "think about it");
    let turn = TurnId::new();
    model.update(event(
        &model,
        2,
        EventKind::AssistantDelta {
            turn_id: turn,
            text: "weighing the first option against the second".into(),
            thinking: true,
        },
    ));
    let mut terminal = Terminal::new(TestBackend::new(110, 30)).unwrap();
    terminal.draw(|f| model.view(f)).unwrap();
    let live = screen(&terminal);
    assert!(live.contains("Thinking"), "{live}");
    assert!(
        live.contains("weighing the first option"),
        "the thinking shows as it streams in, not only a label"
    );

    // When the message completes, the trace is kept and stays open.
    model.update(event(
        &model,
        3,
        EventKind::AssistantMessage {
            turn_id: turn,
            message: epicradle_types::Message::text(
                epicradle_types::Role::Assistant,
                TrustLevel::TrustedSystem,
                "My answer.",
            ),
            usage: epicradle_types::UsageMetrics::default(),
        },
    ));
    let trace = model
        .entries
        .iter()
        .find(|e| matches!(e.kind, TranscriptKind::Thinking { .. }))
        .expect("the thinking trace is kept");
    assert_eq!(trace.kind, TranscriptKind::Thinking { expanded: true });
    terminal.draw(|f| model.view(f)).unwrap();
    assert!(screen(&terminal).contains("weighing the first option"));
}

#[test]
fn the_title_of_an_open_entry_floats_at_the_top_while_its_header_is_off_screen() {
    let mut model = model();
    let body = (1..=80)
        .map(|n| format!("reasoning line {n}"))
        .collect::<Vec<_>>()
        .join("\n");
    model.entries.push(epicradle_tui::app::TranscriptEntry {
        title: "Thinking".into(),
        body,
        kind: TranscriptKind::Thinking { expanded: true },
        flushed_to_scrollback: false,
    });
    let mut terminal = Terminal::new(TestBackend::new(110, 30)).unwrap();
    terminal.draw(|f| model.view(f)).unwrap();
    // Scroll up into the middle of the long entry: the header is far above the window.
    model.update(Message::FocusPane(PaneId::Conversation));
    for _ in 0..30 {
        model.update(Message::ScrollUp);
    }
    terminal.draw(|f| model.view(f)).unwrap();
    let shown = screen(&terminal);
    assert!(shown.contains("click to collapse"), "{shown}");
    let rect = model
        .hitmap
        .rect_of(RegionId::TranscriptEntry(1))
        .expect("the entry has a clickable row");
    assert_eq!(
        model.hitmap.hit_test(rect.x + 2, rect.y),
        Some(RegionId::TranscriptEntry(1)),
        "the floating title can be clicked"
    );

    // Clicking it closes the entry from wherever the view is.
    let cmds = model.update(Message::ToggleEntry(1));
    assert!(cmds.is_empty(), "{cmds:?}");
    assert_eq!(
        model.entries[1].kind,
        TranscriptKind::Thinking { expanded: false }
    );
}

#[test]
fn rewinds_need_confirmation_and_say_how_to_undo() {
    let mut model = model();
    assert_eq!(say(&mut model, "/rewind 7"), Vec::<Command>::new());
    assert_eq!(
        say(&mut model, "/rewind confirm"),
        vec![Command::RewindToSeq(7)]
    );
    // After a restore the safety checkpoint is one command away, and also confirmed.
    model.update(Message::Restored {
        notice: "Restored 2 files".into(),
        undo: Some("cp-safety".into()),
    });
    assert_eq!(say(&mut model, "/rewind undo"), Vec::<Command>::new());
    assert_eq!(
        say(&mut model, "/rewind confirm"),
        vec![Command::RestoreCheckpoint("cp-safety".into())]
    );
    assert!(!model.entries.iter().any(|e| e.body.contains("cp-safety")));
}

#[test]
fn undo_edit_acts_on_the_selected_diff_and_is_labelled_for_it() {
    let mut model = model();
    model.diffs = vec![
        DiffRecord {
            label: "write_file".into(),
            undo_path: Some("src/a.rs".into()),
            unified: "--- a/src/a.rs\n+++ b/src/a.rs\n@@\n-x\n+y\n".into(),
        },
        DiffRecord {
            label: "write_file".into(),
            undo_path: Some("src/b.rs".into()),
            unified: "--- a/src/b.rs\n+++ b/src/b.rs\n@@\n-x\n+y\n".into(),
        },
    ];
    model.update(Message::SelectInspectorTab(InspectorTab::Diffs));
    model.update(Message::SelectDiff(0));
    let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
    terminal.draw(|f| model.view(f)).unwrap();
    assert!(screen(&terminal).contains("Undo edit to a.rs"));
    let button = model.hitmap.rect_of(RegionId::DiffRewindButton).unwrap();
    let cmds = model.update(Message::MouseClick {
        col: button.x,
        row: button.y,
    });
    assert_eq!(cmds, vec![Command::RewindFile("src/a.rs".into())]);
}

#[test]
fn sibling_diff_undo_uses_the_snapshot_not_the_patch_header() {
    let mut m = model();
    let turn_id = TurnId::new();
    let path = "/work/other/src/lib.rs";
    m.update(event(
        &m,
        1,
        EventKind::FileSnapshot {
            turn_id,
            path: path.into(),
            before: None,
            after: Some(epicradle_types::BlobHash::digest(b"hello")),
            repository: Some(epicradle_types::events::RepositoryIdentity {
                root: "/work/other".into(),
                device: 1,
                inode: 2,
            }),
        },
    ));
    let complete = |name: &str| {
        let mut output = epicradle_types::ToolOutput::ok("ok");
        output.diff = Some("--- a/src/lib.rs\n+++ b/src/lib.rs\n@@\n+hello\n".into());
        EventKind::ToolCallCompleted {
            turn_id,
            call_id: ToolCallId::new(),
            tool_name: name.into(),
            output,
            duration_ms: 1,
            full_output: None,
        }
    };
    m.update(event(&m, 2, complete("write_file")));
    assert_eq!(m.diffs[0].path(), Some(path));
    m.update(event(&m, 3, complete("git_inspect")));
    assert_eq!(m.diffs[1].path(), None);
    m.update(event(
        &m,
        4,
        EventKind::FileRewound {
            path: path.into(),
            restored_hash: None,
        },
    ));
    assert_eq!(m.diffs[0].path(), None);
}

// ---- 4. approvals ----

#[test]
fn task_approval_never_accepts_the_hidden_session_shortcut() {
    for (tool, width, prefix) in [
        ("task_run", 48, None),
        ("task_run", 110, Some("task:opaque-key")),
        ("request_effort", 80, None),
        ("edit_file (sibling)", 80, None),
        ("web_fetch", 80, None),
        ("web_search", 80, None),
    ] {
        let mut model = model();
        let mut req = approval(prefix);
        req.tool_name = tool.into();
        model.pending_approval = Some(req);
        let mut terminal = Terminal::new(TestBackend::new(width, 30)).unwrap();
        terminal.draw(|f| model.view(f)).unwrap();
        assert!(
            model
                .hitmap
                .rect_of(RegionId::ApproveButton(ApprovalDecision::AllowSession))
                .is_none()
        );
        for msg in [
            Message::InputChar('s'),
            Message::InputChar('S'),
            Message::ResolveApproval(ApprovalDecision::AllowSession),
        ] {
            assert_eq!(model.update(msg), Vec::<Command>::new());
            assert!(model.pending_approval.is_some());
        }
        if prefix.is_some() {
            assert_eq!(
                model.update(Message::InputChar('p')),
                vec![Command::SendApproval(ApprovalDecision::AllowPrefix)]
            );
            assert!(model.status_line.contains("task and arguments"));
            assert!(!model.status_line.contains("opaque-key"));
        } else {
            assert_eq!(model.update(Message::InputChar('p')), Vec::<Command>::new());
            assert_eq!(model.update(Message::InputChar('f')), Vec::<Command>::new());
            assert_eq!(
                model.update(Message::InputChar('a')),
                vec![Command::SendApproval(ApprovalDecision::AllowOnce)]
            );
        }
    }
}

#[test]
fn p_allows_the_suggested_prefix_and_the_prompt_shows_the_exact_prefix() {
    let mut model = model();
    open_approval(&mut model, Some("cargo test"));
    let mut terminal = Terminal::new(TestBackend::new(110, 30)).unwrap();
    terminal.draw(|f| model.view(f)).unwrap();
    let text = screen(&terminal);
    assert!(text.contains("`cargo test …`"), "{text}");
    assert!(
        text.contains("Allow every `shell` call in this chat"),
        "{text}"
    );
    let cmds = model.update(Message::InputChar('p'));
    assert_eq!(
        cmds,
        vec![Command::SendApproval(ApprovalDecision::AllowPrefix)]
    );
    assert!(
        model.status_line.contains("cargo test"),
        "{}",
        model.status_line
    );
}

#[test]
fn p_does_nothing_when_there_is_no_safe_prefix() {
    let mut model = model();
    open_approval(&mut model, None);
    let cmds = model.update(Message::InputChar('p'));
    assert_eq!(cmds, Vec::<Command>::new());
    assert!(model.pending_approval.is_some());
}

#[test]
fn standing_approvals_are_listed_in_the_policy_tab_and_can_be_revoked() {
    let mut model = model();
    let grants = vec![
        ApprovalGrant::Tool {
            tool: "shell".into(),
        },
        ApprovalGrant::Prefix {
            tool: "shell".into(),
            prefix: "cargo test".into(),
        },
    ];
    model.update(Message::SelectInspectorTab(InspectorTab::Policy));
    model.update(Message::GrantsUpdated(grants.clone()));
    let mut terminal = Terminal::new(TestBackend::new(140, 40)).unwrap();
    terminal.draw(|f| model.view(f)).unwrap();
    let text = screen(&terminal);
    assert!(text.contains("every `shell` call"), "{text}");
    assert!(text.contains("`cargo test …` commands"), "{text}");
    let button = model.hitmap.rect_of(RegionId::RevokeGrant(1)).unwrap();
    let cmds = model.update(Message::MouseClick {
        col: button.x,
        row: button.y,
    });
    assert_eq!(cmds, vec![Command::RevokeGrant(grants[1].clone())]);
    assert_eq!(
        say(&mut model, "/revoke 1"),
        vec![Command::RevokeGrant(grants[0].clone())]
    );
    // Opening the tab asks the kernel for the current list.
    let mut fresh = self::model();
    assert!(
        fresh
            .update(Message::SelectInspectorTab(InspectorTab::Policy))
            .contains(&Command::RefreshGrants)
    );
}

#[test]
fn the_policy_tab_says_how_each_ask_ended_so_an_old_approval_is_not_shown_as_a_question() {
    use epicradle_types::{ApprovalSettlement, PolicyAuditEntry, PolicyEffect};
    let entry = |tool: &str, effect, settled| PolicyAuditEntry {
        tool_name: tool.into(),
        target: format!("{tool}-target"),
        effect,
        matched_policies: vec![],
        reason: String::new(),
        eval_micros: 5,
        tainted: false,
        settled,
    };
    let mut model = model();
    model.policy_snapshot.recent_audits = vec![
        entry("t_open", PolicyEffect::RequireApproval, None),
        entry(
            "t_standing",
            PolicyEffect::RequireApproval,
            Some(ApprovalSettlement::Standing),
        ),
        entry(
            "t_approved",
            PolicyEffect::RequireApproval,
            Some(ApprovalSettlement::Approved),
        ),
        entry(
            "t_declined",
            PolicyEffect::RequireApproval,
            Some(ApprovalSettlement::Declined),
        ),
        entry("t_allow", PolicyEffect::Allow, None),
        entry("t_deny", PolicyEffect::Deny, None),
    ];
    model.update(Message::SelectInspectorTab(InspectorTab::Policy));
    let mut terminal = Terminal::new(TestBackend::new(140, 48)).unwrap();
    terminal.draw(|f| model.view(f)).unwrap();
    // One string per screen row, so a badge is checked on the row of its own tool.
    let buffer = terminal.backend().buffer();
    let width = usize::from(buffer.area.width);
    let rows: Vec<String> = buffer
        .content
        .chunks(width)
        .map(|cells| cells.iter().map(ratatui::buffer::Cell::symbol).collect())
        .collect();
    let row = |tool: &str| {
        rows.iter()
            .find(|line| line.contains(tool))
            .unwrap_or_else(|| panic!("no row for {tool}\n{}", rows.join("\n")))
            .clone()
    };
    for (tool, badge) in [
        ("t_open", "ASK"),
        ("t_standing", "STANDING"),
        ("t_approved", "APPROVED"),
        ("t_declined", "DECLINED"),
        ("t_allow", "ALLOW"),
        ("t_deny", "DENY"),
    ] {
        assert!(row(tool).contains(badge), "{tool}: {}", row(tool));
    }
    assert!(
        !row("t_standing").contains("ASK"),
        "a call an earlier approval covered is not shown as a question: {}",
        row("t_standing")
    );
}

// ---- 5. workers ----

#[test]
fn running_workers_are_counted_in_both_modes_whatever_tab_is_open() {
    for mode in [UiMode::Workspace, UiMode::Raw] {
        let mut model = model_named("m", mode);
        model.update(event(
            &model,
            2,
            EventKind::SubagentStarted {
                child_session_id: SessionId::new(),
                role: "coder".into(),
                task: "fix it".into(),
            },
        ));
        assert_eq!(model.inspector_tab, InspectorTab::Policy);
        assert!(model.watches_workers(), "keeps polling while workers run");
        let mut terminal = Terminal::new(TestBackend::new(140, 30)).unwrap();
        terminal.draw(|f| model.view(f)).unwrap();
        assert!(screen(&terminal).contains("1 worker running"), "{mode:?}");
    }
}

#[test]
fn one_word_for_the_delegated_agent_and_coder_for_the_role() {
    let mut model = model();
    let child = SessionId::new();
    model.update(event(
        &model,
        2,
        EventKind::SubagentStarted {
            child_session_id: child,
            role: "coder".into(),
            task: "fix".into(),
        },
    ));
    model.update(event(
        &model,
        3,
        EventKind::SubagentCompleted {
            agent_name: "coder".into(),
            child_session_id: child,
            summary: "done".into(),
        },
    ));
    let titles: Vec<_> = model
        .entries
        .iter()
        .filter(|e| matches!(e.kind, TranscriptKind::Worker(_)))
        .map(|e| e.title.as_str())
        .collect();
    assert!(titles.iter().all(|t| t.starts_with("Worker")), "{titles:?}");
    assert!(titles.iter().all(|t| !t.contains("Subagent")), "{titles:?}");
    assert_eq!(model.worker_badge(), None);
    model.update(Message::TogglePalette);
    model.update(Message::TogglePalette);
    model.update(Message::Paste("/model".into()));
    model.update(Message::Submit);
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|f| model.view(f)).unwrap();
    let text = screen(&terminal);
    assert!(text.contains("Coder"), "{text}");
}

// ---- 6. start screen and empty tabs ----

#[test]
fn the_start_screen_leads_with_a_model_then_resume_then_examples() {
    let mut terminal = Terminal::new(TestBackend::new(100, 34)).unwrap();
    let mut model = model_named("", UiMode::Workspace);
    assert_eq!(model.quick_actions()[0], ("Choose model", "/model"));
    terminal.draw(|f| model.view(f)).unwrap();
    let text = screen(&terminal);
    assert!(text.contains("Choose model"), "{text}");
    assert!(text.contains("Explain this project"));
    assert!(!text.contains("Cargo.toml"));
    assert!(!text.contains("0 crew"), "zero counts are hidden: {text}");
    assert!(!text.contains("0 missions") && !text.contains("0 pending"));
    // With a model set the chip is gone. With earlier chats, Resume leads.
    let mut model = model_named("epicradle-mock", UiMode::Workspace);
    assert_ne!(model.quick_actions()[0].0, "Choose model");
    model.prompt_history.push("earlier".into());
    assert_eq!(model.quick_actions()[0], ("Resume last chat", "/resume"));
    // Choosing the model chip opens the model picker.
    let mut bare = model_named("", UiMode::Workspace);
    terminal.draw(|f| bare.view(f)).unwrap();
    let chip = bare.hitmap.rect_of(RegionId::QuickAction(0)).unwrap();
    bare.update(Message::MouseClick {
        col: chip.x,
        row: chip.y,
    });
    terminal.draw(|f| bare.view(f)).unwrap();
    assert!(screen(&terminal).contains("Session models"));
}

#[test]
fn empty_crew_missions_and_mesh_tabs_explain_themselves_without_repeating_buttons() {
    let mut terminal = Terminal::new(TestBackend::new(140, 40)).unwrap();
    for (tab, phrase, command) in [
        (
            InspectorTab::Crew,
            "long-lived helpers",
            "epicradle crewmate --help",
        ),
        (
            InspectorTab::Missions,
            "multi-step jobs",
            "epicradle mission --help",
        ),
        (
            InspectorTab::Mesh,
            "other machines",
            "epicradle mesh --help",
        ),
    ] {
        let mut model = model();
        model.update(Message::SelectInspectorTab(tab));
        terminal.draw(|f| model.view(f)).unwrap();
        let text = screen(&terminal);
        // The text wraps inside the narrow inspector, so look for its words.
        for word in phrase.split_whitespace().chain(command.split_whitespace()) {
            assert!(text.contains(word), "{tab:?} {word}: {text}");
        }
        assert!(
            model
                .hitmap
                .rect_of(RegionId::InboxBriefingButton)
                .is_none()
        );
        assert!(
            model
                .hitmap
                .rect_of(RegionId::RefreshControlPlaneButton)
                .is_none()
        );
    }
}

#[test]
fn the_theme_chooser_previews_keeps_on_enter_and_goes_back_on_escape() {
    use epicradle_tui::{Theme, ThemePreset};

    let mut model = model();
    assert_eq!(model.theme_preset, ThemePreset::Dark);
    let dark = model.theme;
    assert_ne!(dark, Theme::for_preset(ThemePreset::Light));

    // `/theme` opens a list on the current theme; nothing is cycled.
    say(&mut model, "/theme");
    assert_eq!(model.theme_preset, ThemePreset::Dark);
    assert_eq!(model.theme, dark);

    // Moving shows each theme as it is highlighted, but the choice is still Dark.
    model.update(Message::ScrollDown);
    assert_eq!(model.theme, Theme::for_preset(ThemePreset::Light));
    assert_eq!(model.theme_preset, ThemePreset::Dark);
    model.update(Message::ScrollDown);
    assert_eq!(model.theme, Theme::for_preset(ThemePreset::HighContrast));

    // Escape goes back to the theme that was chosen before.
    model.update(Message::CancelOrDismiss);
    assert_eq!(model.theme, dark);
    assert_eq!(model.theme_preset, ThemePreset::Dark);

    // Typing narrows the list, the preview follows, Enter keeps it.
    say(&mut model, "/theme");
    for c in "nord".chars() {
        model.update(Message::Paste(c.to_string()));
    }
    assert_eq!(model.theme, Theme::for_preset(ThemePreset::Nord));
    model.update(Message::Submit);
    assert_eq!(model.theme_preset, ThemePreset::Nord);
    assert_eq!(model.theme, Theme::for_preset(ThemePreset::Nord));

    // The chooser opens on the chosen theme, and closing another way also goes back.
    say(&mut model, "/theme");
    model.update(Message::ScrollUp);
    assert_ne!(model.theme, Theme::for_preset(ThemePreset::Nord));
    model.update(Message::TogglePalette);
    assert_eq!(model.theme, Theme::for_preset(ThemePreset::Nord));
}

// ---- the context gauge ----

#[test]
fn the_status_bar_shows_the_size_of_the_context_now_and_it_drops_after_a_compaction() {
    let mut model = model();
    model.update(Message::ContextMeasured {
        tokens: 504_000,
        window: 1_000_000,
    });
    let mut terminal = Terminal::new(TestBackend::new(160, 40)).unwrap();
    terminal.draw(|f| model.view(f)).unwrap();
    let shown = screen(&terminal);
    assert!(shown.contains("context 504k/1.0M"), "{shown}");
    assert!(shown.contains("50%"), "{shown}");

    // The fold is announced as an event; the gauge is measured again, not guessed.
    let cmds = model.update(event(
        &model,
        1,
        EventKind::ContextCompacted {
            summary: "folded".into(),
            through_seq: 1,
            projection: None,
            compacted_events: 40,
            saved_est_tokens: 430_000,
        },
    ));
    assert!(cmds.contains(&Command::MeasureContext), "{cmds:?}");
    model.update(Message::ContextMeasured {
        tokens: 71_536,
        window: 1_000_000,
    });
    terminal.draw(|f| model.view(f)).unwrap();
    let shown = screen(&terminal);
    assert!(shown.contains("context 72k/1.0M"), "{shown}");
    assert!(!shown.contains("504k"), "{shown}");

    // A finished turn measures it again, and another chat does not show this chat's size.
    let cmds = model.update(event(
        &model,
        2,
        EventKind::TurnCompleted {
            turn_id: TurnId::new(),
            finish_reason: FinishReason::Stop,
        },
    ));
    assert!(cmds.contains(&Command::MeasureContext), "{cmds:?}");
    model.switch_session(SessionId::new(), Vec::new());
    terminal.draw(|f| model.view(f)).unwrap();
    assert!(!screen(&terminal).contains("context 72k"));
}

#[test]
fn typing_slash_untaint_in_an_approval_never_approves_the_call() {
    let mut model = model();
    model.policy_snapshot.tainted = true;
    model.update(Message::ApprovalArrived(approval(None)));
    std::thread::sleep(std::time::Duration::from_millis(450));
    for confirmation in [false, true] {
        for ch in "/untaint".chars() {
            assert_eq!(model.update(Message::InputChar(ch)), Vec::<Command>::new());
            assert!(model.pending_approval.is_some());
        }
        let commands = model.update(Message::Submit);
        assert_eq!(commands.contains(&Command::Untaint), confirmation);
        assert!(model.pending_approval.is_some());
    }
}

#[test]
fn u_in_the_prompt_and_slash_untaint_do_not_arm_each_other() {
    let mut model = model();
    model.policy_snapshot.tainted = true;
    // `u` once, then the prompt is answered: a later single /untaint only explains.
    model.update(Message::ApprovalArrived(approval(None)));
    std::thread::sleep(std::time::Duration::from_millis(450));
    assert_eq!(model.update(Message::InputChar('u')), Vec::<Command>::new());
    model.update(Message::ResolveApproval(ApprovalDecision::Deny));
    let cmds = say(&mut model, "/untaint");
    assert!(!cmds.contains(&Command::Untaint), "{cmds:?}");
    // /untaint once, then `u` once in a new prompt: still only explains.
    model.update(Message::ApprovalArrived(approval(None)));
    std::thread::sleep(std::time::Duration::from_millis(450));
    let cmds = model.update(Message::InputChar('u'));
    assert!(!cmds.contains(&Command::Untaint), "{cmds:?}");
}

#[test]
fn untaint_works_in_the_middle_of_a_response_after_the_chat_read_outside_text() {
    let mut model = model();
    say(&mut model, "fetch the docs");
    assert!(model.is_busy, "the turn is running");
    // The fetch finishes; the model is now streaming its answer. The policy view must follow.
    let cmds = model.update(event(
        &model,
        2,
        EventKind::ToolCallCompleted {
            turn_id: TurnId::new(),
            call_id: epicradle_types::ToolCallId::new(),
            tool_name: "web_fetch".into(),
            output: epicradle_types::ToolOutput {
                content: "a page".into(),
                is_error: false,
                trust: epicradle_types::TrustLevel::UntrustedExternal,
                diff: None,
                images: Vec::new(),
            },
            duration_ms: 1,
            full_output: None,
        },
    ));
    assert!(cmds.contains(&Command::RefreshPolicySnapshot), "{cmds:?}");
    let mut snapshot = model.policy_snapshot.clone();
    snapshot.tainted = true;
    snapshot.trust_note = Some("This chat read untrusted content (`web_fetch`)".into());
    model.update(Message::PolicySnapshotUpdated(snapshot));

    let first = say(&mut model, "/untaint");
    assert!(!first.contains(&Command::Untaint), "{first:?}");
    let second = say(&mut model, "/untaint");
    assert!(second.contains(&Command::Untaint), "{second:?}");
    assert!(model.is_busy, "the turn goes on");
}

#[test]
fn inspector_search_reaches_old_diffs_and_copies_unwrapped_text() {
    let mut m = model();
    m.update(Message::Paste("unsent".into()));
    m.diffs = (0..100)
        .map(|i| DiffRecord {
            undo_path: None,
            label: format!("change {i}"),
            unified: format!("+++ b/file-{i}.rs\n+{}", "界".repeat(130)),
        })
        .collect();
    m.update(Message::SelectInspectorTab(InspectorTab::Diffs));
    m.update(Message::SelectDiff(99));
    let mut terminal = Terminal::new(TestBackend::new(105, 27)).unwrap();
    terminal.draw(|f| m.view(f)).unwrap();
    assert!(m.hitmap.rect_of(RegionId::DiffSelect(99)).is_some());
    let button = m.hitmap.rect_of(RegionId::Browse).unwrap();
    m.update(Message::MouseClick {
        col: button.x,
        row: button.y,
    });
    m.update(Message::Paste("file-13.".into()));
    terminal.draw(|f| m.view(f)).unwrap();
    let area = m.hitmap.rect_of(RegionId::BrowseText).unwrap();
    m.update(Message::MouseClick {
        col: area.x,
        row: area.y + 1,
    });
    m.update(Message::MouseDrag {
        col: area.x + 5,
        row: area.y + 1,
    });
    assert_eq!(
        m.update(Message::MouseUp),
        vec![Command::CopyText("+界界".into())]
    );
    assert_eq!(
        m.update(Message::CopyLatest),
        vec![Command::CopyText(m.diffs[13].unified.clone())]
    );
    m.update(Message::Submit);
    assert_eq!(m.selected_diff, 13);
    assert_eq!(m.input, "unsent");
    terminal.draw(|f| m.view(f)).unwrap();
    assert!(m.hitmap.rect_of(RegionId::DiffSelect(13)).is_some());
    m.update(Message::CursorLeft);
    assert_eq!(m.selected_diff, 12);
}

#[test]
fn all_expanded_inspectors_fit_and_release_modal_input() {
    for (w, h) in [(40, 12), (80, 24), (144, 42)] {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        let mut m = model();
        for tab in InspectorTab::ALL {
            m.update(Message::SelectInspectorTab(tab));
            m.update(Message::BrowseInspector);
            terminal.draw(|f| m.view(f)).unwrap();
            assert!(m.hitmap.rect_of(RegionId::BrowseClose).is_some());
            m.update(Message::Paste("absent".into()));
            m.update(Message::ScrollDown);
            terminal.draw(|f| m.view(f)).unwrap();
            m.update(Message::CancelOrDismiss);
            assert_eq!(m.input, "");
            terminal.draw(|f| m.view(f)).unwrap();
            assert!(m.hitmap.rect_of(RegionId::Browse).is_some());
        }
    }
}

mod tool_activity {
    use super::*;
    use epicradle_types::{ToolCall, ToolOutput};
    use serde_json::json;

    fn push(m: &mut Model, kind: EventKind) {
        m.update(event(m, m.last_event_seq() + 1, kind));
    }

    fn call(m: &mut Model, name: &str, args: serde_json::Value, output: ToolOutput) {
        let turn_id = TurnId::new();
        let call_id = ToolCallId::new();
        push(
            m,
            EventKind::ToolCallRequested {
                turn_id,
                call: ToolCall::new(call_id, name, args),
            },
        );
        push(
            m,
            EventKind::ToolCallCompleted {
                turn_id,
                call_id,
                tool_name: name.into(),
                output,
                duration_ms: 375,
                full_output: None,
            },
        );
    }

    fn draw(m: &mut Model, w: u16, h: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|frame| m.view(frame)).unwrap();
        screen(&terminal)
    }

    fn click(m: &mut Model, id: RegionId) -> Vec<Command> {
        let r = m
            .hitmap
            .rect_of(id)
            .unwrap_or_else(|| panic!("missing {id:?}"));
        assert_eq!(m.hitmap.hit_test(r.x, r.y), Some(id));
        m.update(Message::MouseClick { col: r.x, row: r.y })
    }

    fn key(c: char, modifiers: Modifiers) -> Message {
        map_terminal_event(
            &Event::Key(KeyEvent {
                code: KeyCode::Char(c),
                modifiers,
                kind: KeyEventKind::Press,
                state: KeyEventState::NONE,
            }),
            UiMode::Workspace,
        )
        .unwrap()
    }

    #[test]
    fn folds_adjacent_calls_live_keeps_errors_visible_and_stops_at_prose() {
        let mut m = model();
        call(
            &mut m,
            "read_file",
            json!({"path":"src/lib.rs"}),
            ToolOutput::ok("hello"),
        );
        assert!(draw(&mut m, 80, 22).contains("Read src/lib.rs"));
        call(
            &mut m,
            "edit_file",
            json!({"path":"src/lib.rs"}),
            ToolOutput::ok("updated"),
        );
        call(
            &mut m,
            "shell",
            json!({"command":"cargo test"}),
            ToolOutput::err("\ncompilation failed\nmore details"),
        );
        push(
            &mut m,
            EventKind::AssistantMessage {
                turn_id: TurnId::new(),
                message: epicradle_types::Message::text(
                    epicradle_types::Role::Assistant,
                    TrustLevel::TrustedSystem,
                    "Checking imports.",
                ),
                usage: epicradle_types::UsageMetrics::default(),
            },
        );
        call(
            &mut m,
            "read_file",
            json!({"path":"next.rs"}),
            ToolOutput::ok("visible on demand"),
        );
        for w in [38, 52, 76, 105, 165] {
            let text = draw(&mut m, w, 25);
            assert!(text.contains("3 calls · 1 failed"), "{text}");
            assert!(text.contains("Failed · Run cargo test"));
            assert!(text.contains("compilation failed") && !text.contains("more details"));
            assert!(text.contains("Checking imports.") && text.contains("Read next.rs"));
            assert!(!text.contains("src/lib.rs") && !text.contains("expand [Call]"));
            assert!(m.hitmap.rect_of(RegionId::CopyToolCall(3)).is_none());
        }
        click(&mut m, RegionId::ToolGroup(1));
        let text = draw(&mut m, 105, 25);
        assert!(text.contains("Read src/lib.rs") && text.contains("Edit src/lib.rs"));
        assert!(m.hitmap.rect_of(RegionId::CopyToolCall(2)).is_none());
        click(&mut m, RegionId::TranscriptEntry(3));
        assert!(draw(&mut m, 105, 25).contains("more details"));
        assert_eq!(
            click(&mut m, RegionId::CopyToolOutput(3)),
            vec![Command::CopyText(
                "\ncompilation failed\nmore details".into()
            )]
        );
        click(&mut m, RegionId::ToolGroup(1));
        assert!(!draw(&mut m, 105, 25).contains("src/lib.rs"));
        assert_eq!(m.events.len(), 9);
        assert_eq!(
            say(&mut m, "/copy-tool"),
            vec![Command::CopyText(m.entries[5].body.clone())]
        );
        m.switch_session(SessionId::new(), vec![]);
        assert!(draw(&mut m, 105, 25).contains("What shall we build?"));
        assert!(m.hitmap.rect_of(RegionId::Tools).is_none());
    }

    #[test]
    fn keyboard_search_copies_each_part_and_reveals_a_folded_result_without_losing_a_draft() {
        let mut m = model();
        m.update(Message::SelectInspectorTab(InspectorTab::ContextXRay));
        call(
            &mut m,
            "read_file",
            json!({"path":"src/界.rs"}),
            ToolOutput::ok("first\n\tneedle\r\nlast"),
        );
        call(
            &mut m,
            "shell",
            json!({"command":"cargo check"}),
            ToolOutput::ok("done"),
        );
        m.update(Message::Paste("keep drafting".into()));
        m.update(key('l', Modifiers::CONTROL));
        assert!(draw(&mut m, 100, 24).contains("Tools · 2 of 2"));
        assert_eq!(
            m.update(Message::CopyLatest),
            vec![Command::CopyText("done".into())]
        );
        m.update(Message::Paste("+no results".into()));
        assert!(draw(&mut m, 50, 19).contains("No matches"));
        assert_eq!(m.update(Message::Submit), Vec::<Command>::new());
        m.update(Message::KillLine);
        m.update(Message::Paste("needle".into()));
        assert!(draw(&mut m, 50, 19).contains("Tools · 1 of 2"));
        assert_eq!(
            m.update(Message::CopyLatest),
            vec![Command::CopyText("first\n\tneedle\r\nlast".into())]
        );
        m.update(Message::CursorRight);
        let [Command::CopyText(request)] = &m.update(Message::CopyLatest)[..] else {
            panic!("no request")
        };
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(request).unwrap()["arguments"]["path"],
            "src/界.rs"
        );
        m.update(Message::CursorRight);
        assert_eq!(
            m.update(Message::CopyLatest),
            vec![Command::CopyText(m.entries[1].body.clone())]
        );
        assert_eq!(m.update(Message::Submit), Vec::<Command>::new());
        let text = draw(&mut m, 110, 30);
        assert!(text.contains("needle") && !text.contains("Tools · 1 of 2"));
        assert_eq!(m.active_pane, PaneId::Conversation);
        assert_eq!(m.inspector_tab, InspectorTab::ContextXRay);
        assert_eq!(m.input, "keep drafting");
        assert!(m.hitmap.rect_of(RegionId::CopyToolCall(1)).is_some());
        click(&mut m, RegionId::InspectTool(1));
        assert!(draw(&mut m, 96, 24).contains("← Call →"));
        assert_eq!(
            click(&mut m, RegionId::BrowseCopy),
            vec![Command::CopyText(request.clone())]
        );
    }

    #[test]
    fn open_result_survives_growth_and_scroll_and_focus_preserve_the_draft() {
        let mut m = model();
        let text = format!("start\n{}end", "long output\n".repeat(5000));
        call(
            &mut m,
            "shell",
            json!({"command":"run checks"}),
            ToolOutput::ok(text),
        );
        draw(&mut m, 110, 25);
        click(&mut m, RegionId::TranscriptEntry(1));
        assert!(draw(&mut m, 110, 25).contains("start"));
        call(
            &mut m,
            "read_file",
            json!({"path":"config"}),
            ToolOutput::ok("done"),
        );
        assert!(draw(&mut m, 110, 25).contains("start"));
        m.update(Message::FollowLast);
        assert!(draw(&mut m, 110, 25).contains("end"));
        click(&mut m, RegionId::TranscriptEntry(1));
        assert!(!draw(&mut m, 110, 25).contains("long output"));
        m.update(Message::Paste("a long draft ".repeat(9)));
        let draft = m.input.clone();
        let split = m.split_x_pct;
        m.update(key('0', Modifiers::ALT));
        assert!(draw(&mut m, 110, 25).contains("Split"));
        assert!(m.hitmap.rect_of(RegionId::VerticalSplitter).is_none());
        m.update(Message::SelectInspectorTab(InspectorTab::Diffs));
        assert!(draw(&mut m, 110, 25).contains("Tab to return"));
        m.update(Message::CyclePane);
        draw(&mut m, 110, 25);
        click(&mut m, RegionId::FocusChat);
        draw(&mut m, 110, 25);
        assert!(m.hitmap.rect_of(RegionId::VerticalSplitter).is_some());
        assert_eq!(m.input, draft);
        assert_eq!(m.split_x_pct, split);
    }

    #[test]
    fn replay_preserves_parallel_call_identity_and_can_switch_density() {
        let mut m = model();
        let turn_id = TurnId::new();
        let ids = [ToolCallId::new(), ToolCallId::new()];
        for (i, id) in ids.iter().enumerate() {
            push(
                &mut m,
                EventKind::ToolCallRequested {
                    turn_id,
                    call: ToolCall::new(*id, "read_file", json!({"path":format!("source{i}.rs")})),
                },
            );
        }
        assert!(m.status_line.contains("2 tools"));
        for i in [1, 0] {
            push(
                &mut m,
                EventKind::ToolCallCompleted {
                    turn_id,
                    call_id: ids[i],
                    tool_name: "read_file".into(),
                    output: ToolOutput::ok(format!("result{i}")),
                    duration_ms: 250,
                    full_output: None,
                },
            );
            if i == 1 {
                assert!(m.status_line.contains("source0.rs"));
            }
        }
        let events = m
            .events
            .iter()
            .map(|e| EventEnvelope {
                session_id: m.session_id,
                seq: e.seq,
                id: EventId::new(),
                timestamp: jiff::Timestamp::now(),
                parent_seq: None,
                kind: e.kind.clone(),
            })
            .collect();
        m.switch_session(m.session_id, events);
        let compact = draw(&mut m, 76, 22);
        assert!(compact.contains("2 reads") && compact.contains("Σ 500ms"));
        assert!(!compact.contains("source0.rs"));
        assert_eq!(say(&mut m, "/unfold"), Vec::<Command>::new());
        let expanded = draw(&mut m, 76, 22);
        assert!(expanded.contains("source1.rs") && expanded.contains("source0.rs"));
        click(&mut m, RegionId::TranscriptEntry(1));
        let details = draw(&mut m, 76, 22);
        assert!(details.contains("result1") && !details.contains("result0"));
        assert_eq!(say(&mut m, "/fold"), Vec::<Command>::new());
        assert!(!draw(&mut m, 76, 22).contains("result1"));
        assert_eq!(m.events.len(), 4);
    }

    #[test]
    fn search_scrolls_to_a_match_in_large_output_and_escape_keeps_chat_folded() {
        let mut m = model();
        let text = format!(
            "{}matching line\n{}",
            "before\n".repeat(1000),
            "after\n".repeat(20)
        );
        call(
            &mut m,
            "shell",
            json!({"command":"cargo test"}),
            ToolOutput::ok(text),
        );
        draw(&mut m, 100, 25);
        click(&mut m, RegionId::Tools);
        m.update(Message::Paste("matching".into()));
        assert!(draw(&mut m, 100, 25).contains("matching line"));
        m.update(Message::CancelOrDismiss);
        assert!(!draw(&mut m, 100, 25).contains("matching line"));
        assert!(m.transcript_state.is_following_last());
    }

    #[test]
    fn request_labels_and_clipboard_only_use_redacted_data() {
        let mut m = model();
        let fake = format!("sk-{}", "x".repeat(30));
        call(
            &mut m,
            "shell",
            json!({"command":format!("echo {fake}")}),
            ToolOutput::ok("done"),
        );
        let shown = draw(&mut m, 140, 24);
        assert!(!shown.contains(&fake) && shown.contains("REDACTED"));
        assert_eq!(say(&mut m, "/tools"), Vec::<Command>::new());
        m.update(Message::CursorRight);
        assert!(
            matches!(&m.update(Message::CopyLatest)[..], [Command::CopyText(s)] if !s.contains(&fake) && s.contains("REDACTED"))
        );
    }
}

#[test]
fn inline_markdown_closes_gaps_while_selection_stays_on_source_bytes() {
    let mut m = model();
    let body = "Use **one** or `two`, then *three*.";
    let mut terminal = Terminal::new(TestBackend::new(120, 26)).unwrap();
    m.streaming_text = body.into();
    terminal.draw(|f| m.view(f)).unwrap();
    assert!(screen(&terminal).contains("Use one or two, then three."));
    m.streaming_text.clear();
    m.entries.push(epicradle_tui::app::TranscriptEntry {
        title: "Assistant".into(),
        body: body.into(),
        kind: TranscriptKind::Assistant,
        flushed_to_scrollback: false,
    });
    terminal.draw(|f| m.view(f)).unwrap();
    assert!(screen(&terminal).contains("Use one or two, then three."));
    let rect = m
        .hitmap
        .rect_of(RegionId::AnswerText(1, 0, body.len()))
        .unwrap();
    for (start, end, expected) in [
        (4, 6, "one"),
        (11, 13, "two"),
        (21, 25, "three"),
        (0, 26, body),
    ] {
        m.update(Message::MouseClick {
            col: rect.x + start,
            row: rect.y,
        });
        m.update(Message::MouseDrag {
            col: rect.x + end,
            row: rect.y,
        });
        assert_eq!(
            m.update(Message::MouseUp),
            vec![Command::CopyText(expected.into())]
        );
    }
}
