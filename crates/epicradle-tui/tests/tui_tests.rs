use epicradle_codeintel::RepoMap;
use epicradle_harness::{ContextCompiler, load_workspace_harness};
use epicradle_mcp::McpSnapshot;
use epicradle_policy::PolicySnapshot;
use epicradle_runtime::ApprovalMode;
use epicradle_tui::{
    Command, ControlPlaneSnapshot, InspectorTab, Message, Model, ModelInit, RegionId, UiMode,
    map_terminal_event,
};
use epicradle_types::{
    ActionCard, ActionCardKind, ActionCardStatus, ApprovalDecision, ArtifactId, ArtifactKind,
    ArtifactProvenance, ArtifactRecord, AttentionLevel, BlobHash, BudgetLedger, BudgetLimits,
    CardActionOption, CardId, ChannelBridgeRecord, ChannelId, ChannelKind, CrewmateId,
    CrewmateRecord, CrewmateStatus, DeployTargetKind, DeploymentId, DeploymentRecord,
    DeploymentStatus, EventEnvelope, EventId, EventKind, FinishReason, MemoryFact, MemoryFactId,
    MemoryFactStatus, MemoryTier, MeshNodeRecord, MeshTransportKind, Message as ChatMessage,
    MissionConfig, MissionId, MissionRecord, MissionStatus, NodeCapabilities, NodeId, NodeStatus,
    RiskLevel, Role, ScheduleId, ScheduleRecord, ScheduleStatus, SessionId, SharedCrewPrincipal,
    SharedCrewRole, ToolCallId, ToolOutput, TriggerKind, TrustLevel, TurnId, UsageMetrics,
};
use jiff::Timestamp;
use pretty_assertions::assert_eq;
use ratatui::backend::TestBackend;
use ratatui::{Terminal, TerminalOptions, Viewport};
use ratatui_termina::termina::Event as TermEvent;
use ratatui_termina::termina::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, Modifiers};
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
        sandbox_label: "Seatbelt (SBPL) + EnvScrub".into(),
        enterprise_locked: false,
        auto_presets: Vec::new(),
        trust_note: None,
        recent_audits: Vec::new(),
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

#[test]
fn startup_separates_local_instructions_from_session_usage() {
    let mut model = test_model(UiMode::Workspace);
    assert_eq!(model.inspector_tab, InspectorTab::Policy);
    model.update(Message::SelectInspectorTab(InspectorTab::ContextXRay));
    model.model_name = "lmstudio/local".into();
    assert_eq!(model.token_history, Vec::<u64>::new());
    let mut terminal = Terminal::new(TestBackend::new(180, 45)).unwrap();
    terminal.draw(|f| model.view(f)).unwrap();
    let screen = format!("{:?}", terminal.backend().buffer());
    assert!(screen.contains("Local instructions"));
    assert!(screen.contains("No recorded model usage"));
    assert!(screen.contains("Configured · lmstudio/local"));
    assert!(!screen.contains("Context budget"));
    let mut event = EventEnvelope {
        seq: 1,
        id: EventId::new(),
        session_id: model.session_id,
        parent_seq: None,
        timestamp: Timestamp::now(),
        kind: EventKind::BudgetRecorded {
            usage: epicradle_types::UsageMetrics {
                input_tokens: 10,
                cache_read_tokens: 80,
                cache_write_tokens: 10,
                output_tokens: 23,
            },
            cost_usd: 0.0,
            request_id: None,
            provider_usage: None,
        },
    };
    model.update(Message::KernelEvent(Box::new(event.clone())));
    assert_eq!(model.token_history, vec![123]);
    event.seq = 2;
    event.id = EventId::new();
    event.kind = EventKind::UsageUnavailable {
        model: model.model_name.clone(),
    };
    model.update(Message::KernelEvent(Box::new(event)));
    terminal.draw(|f| model.view(f)).unwrap();
    assert!(format!("{:?}", terminal.backend().buffer()).contains("Usage incomplete"));
    model.switch_session(SessionId::new(), Vec::new());
    assert_eq!(model.token_history, Vec::<u64>::new());
}

#[test]
fn default_mode_is_workspace_and_idle_tick_rate_is_none() {
    assert_eq!(UiMode::default(), UiMode::Workspace);
    let mut model = test_model(UiMode::default());
    assert_eq!(model.tick_rate(), None);

    model.update(Message::InputChar('h'));
    model.update(Message::InputChar('i'));
    let cmds = model.update(Message::Submit);
    assert!(
        cmds.iter()
            .any(|c| matches!(c, Command::SubmitPrompt(p) if p == "hi"))
    );
    assert!(model.tick_rate().is_some());

    model.update(Message::KernelEvent(Box::new(EventEnvelope {
        seq: 1,
        id: EventId::new(),
        session_id: model.session_id,
        parent_seq: None,
        timestamp: Timestamp::now(),
        kind: EventKind::TurnCompleted {
            turn_id: TurnId::new(),
            finish_reason: FinishReason::Stop,
        },
    })));
    assert_eq!(model.tick_rate(), None);
}

#[test]
fn raw_mode_flushes_completed_turn_into_test_backend_scrollback() {
    let mut model = test_model(UiMode::Raw);
    let backend = TestBackend::new(80, 20);
    let mut terminal = Terminal::with_options(
        backend,
        TerminalOptions {
            viewport: Viewport::Inline(8),
        },
    )
    .unwrap();

    model.update(Message::KernelEvent(Box::new(EventEnvelope {
        seq: 2,
        id: EventId::new(),
        session_id: model.session_id,
        parent_seq: None,
        timestamp: Timestamp::now(),
        kind: EventKind::AssistantMessage {
            turn_id: TurnId::new(),
            message: ChatMessage::text(
                Role::Assistant,
                TrustLevel::TrustedSystem,
                "RAW_SCROLLBACK_VERIFIED",
            ),
            usage: UsageMetrics::default(),
        },
    })));

    let lines = model.take_pending_scrollback_lines(80);
    let h = lines.len() as u16;
    assert!(h > 0);
    terminal
        .insert_before(h, |buf| Model::render_scrollback_buffer(&lines, buf))
        .unwrap();
    terminal.draw(|f| model.view(f)).unwrap();

    let buf_text = format!("{:?}", terminal.backend().buffer());
    assert!(buf_text.contains("RAW"));
}

#[test]
fn workspace_all_mouse_regions_tabs_splitters_hover_chips_and_modals_work() {
    let mut model = test_model(UiMode::Workspace);
    model.update(Message::KernelEvent(Box::new(EventEnvelope {
        seq: 3,
        id: EventId::new(),
        session_id: model.session_id,
        parent_seq: None,
        timestamp: Timestamp::now(),
        kind: EventKind::ToolCallCompleted {
            turn_id: TurnId::new(),
            call_id: ToolCallId::new(),
            tool_name: "write_file".into(),
            output: ToolOutput {
                content: "Wrote 10 bytes".into(),
                is_error: false,
                trust: TrustLevel::WorkspaceData,
                diff: Some("--- a/foo\n+++ b/foo\n@@ -1 +1 @@\n-old\n+new".into()),
                images: Vec::new(),
            },
            duration_ms: 4,
            full_output: None,
        },
    })));

    let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
    terminal.draw(|f| model.view(f)).unwrap();
    assert!(model.transcript_state.is_following_last());

    // 1. Verify hover + click on every single Inspector tab using exact HitMap rects.
    for tab in InspectorTab::ALL {
        let rect = model.hitmap.rect_of(RegionId::InspectorTab(tab)).unwrap();
        model.update(Message::MouseMove {
            col: rect.x,
            row: rect.y,
        });
        assert_eq!(model.hovered, Some(RegionId::InspectorTab(tab)));
        model.update(Message::MouseClick {
            col: rect.x,
            row: rect.y,
        });
        assert_eq!(model.inspector_tab, tab);
        terminal.draw(|f| model.view(f)).unwrap();
    }

    // 2. Click Trust toggle inside Policy tab -> dispatches SetWorkspaceTrusted(true).
    model.update(Message::SelectInspectorTab(InspectorTab::Policy));
    terminal.draw(|f| model.view(f)).unwrap();
    model.policy_snapshot.trust_note = Some("Review .epicradle/hooks.json".into());
    model.policy_snapshot.enterprise_locked = true;
    terminal.draw(|f| model.view(f)).unwrap();
    let screen = format!("{:?}", terminal.backend().buffer());
    assert!(screen.contains("Review .epicradle/hooks.json"));
    assert!(screen.contains("Enterprise: LOCKED"));
    let trust_rect = model.hitmap.rect_of(RegionId::ToggleTrustButton).unwrap();
    let trust_cmds = model.update(Message::MouseClick {
        col: trust_rect.x,
        row: trust_rect.y,
    });
    assert!(trust_cmds.contains(&Command::SetWorkspaceTrusted(true)));
    assert!(!model.policy_snapshot.repo_trusted, "wait for the kernel");

    // 3. Click Fork inside Events tab -> dispatches ForkSessionAt(3).
    model.update(Message::SelectInspectorTab(InspectorTab::Events));
    terminal.draw(|f| model.view(f)).unwrap();
    let fork_rect = model.hitmap.rect_of(RegionId::ForkAtEventButton).unwrap();
    let fork_cmds = model.update(Message::MouseClick {
        col: fork_rect.x,
        row: fork_rect.y,
    });
    assert!(fork_cmds.contains(&Command::ForkSessionAt(3)));

    // 4. Click collapsed ToolCard entry -> expands it cleanly.
    let tool_rect = model.hitmap.rect_of(RegionId::TranscriptEntry(1)).unwrap();
    model.update(Message::MouseClick {
        col: tool_rect.x,
        row: tool_rect.y,
    });
    assert!(matches!(
        model.entries[1].kind,
        epicradle_tui::app::TranscriptKind::Tool { expanded: true, .. }
    ));

    // 5. Drag VerticalSplitter -> resizes split_x_pct.
    let v_split = model.hitmap.rect_of(RegionId::VerticalSplitter).unwrap();
    model.update(Message::MouseClick {
        col: v_split.x,
        row: v_split.y,
    });
    model.update(Message::MouseDrag {
        col: 50,
        row: v_split.y,
    });
    model.update(Message::MouseUp);
    assert!(model.split_x_pct < 60);

    // 6. Starters are only shown on an empty chat.
    assert!(model.hitmap.rect_of(RegionId::QuickAction(0)).is_none());
    let mut fresh = test_model(UiMode::Workspace);
    terminal.draw(|f| fresh.view(f)).unwrap();
    let chip_rect = fresh.hitmap.rect_of(RegionId::QuickAction(0)).unwrap();
    let chip_cmds = fresh.update(Message::MouseClick {
        col: chip_rect.x,
        row: chip_rect.y,
    });
    assert!(
        chip_cmds
            .iter()
            .any(|c| matches!(c, Command::SubmitPrompt(p) if p.contains("tour of this project")))
    );

    // 7. Open Ctrl+K palette, click outside on ModalBackdrop -> dismisses cleanly!
    model.update(Message::TogglePalette);
    assert!(model.palette_open);
    terminal.draw(|f| model.view(f)).unwrap();
    model.update(Message::MouseClick { col: 0, row: 0 });
    assert!(!model.palette_open);

    // 8. Approval Modal clickable buttons via HitMap.
    model.update(Message::ApprovalArrived(
        epicradle_tui::app::PendingApproval {
            turn_id: TurnId::new(),
            call_id: ToolCallId::new(),
            tool_name: "write_file".into(),
            reason: "write_file `Cargo.toml`".into(),
            risk: RiskLevel::Medium,
            intent: None,
            detail: None,
            suggested_prefix: None,
            access: None,
        },
    ));
    terminal.draw(|f| model.view(f)).unwrap();
    let allow_rect = model
        .hitmap
        .rect_of(RegionId::ApproveButton(ApprovalDecision::AllowSession))
        .unwrap();
    let app_cmds = model.update(Message::MouseClick {
        col: allow_rect.x,
        row: allow_rect.y,
    });
    assert_eq!(
        app_cmds,
        vec![Command::SendApproval(ApprovalDecision::AllowSession)]
    );

    // 9. Click header [WORKSPACE ^G] ModeToggle -> switches to UiMode::Raw!
    terminal.draw(|f| model.view(f)).unwrap();
    let mode_rect = model.hitmap.rect_of(RegionId::ModeToggle).unwrap();
    let mode_cmds = model.update(Message::MouseClick {
        col: mode_rect.x,
        row: mode_rect.y,
    });
    assert_eq!(mode_cmds, vec![Command::SwitchMode(UiMode::Raw)]);
}

#[test]
fn composer_paste_and_cursor_navigation_edit_in_place() {
    let mut model = test_model(UiMode::Workspace);
    model.update(Message::Paste("hello world".into()));
    assert_eq!(model.input, "hello world");

    for _ in 0..5 {
        model.update(Message::CursorLeft);
    }
    model.update(Message::Paste("rust ".into()));
    assert_eq!(model.input, "hello rust world");

    model.update(Message::CursorHome);
    model.update(Message::InputDelete);
    assert_eq!(model.input, "ello rust world");
}

fn make_key(code: KeyCode, modifiers: Modifiers) -> TermEvent {
    TermEvent::Key(KeyEvent {
        code,
        modifiers,
        kind: KeyEventKind::Press,
        state: KeyEventState::NONE,
    })
}

#[test]
fn shift_enter_variants_backslash_and_multiline_cursor_navigation_work() {
    for ev in [
        make_key(KeyCode::Enter, Modifiers::SHIFT),
        make_key(KeyCode::Enter, Modifiers::ALT),
        make_key(KeyCode::Enter, Modifiers::CONTROL),
        make_key(KeyCode::Char('j'), Modifiers::CONTROL),
        make_key(KeyCode::Char('\n'), Modifiers::NONE),
    ] {
        assert_eq!(
            map_terminal_event(&ev, UiMode::Workspace),
            Some(Message::InputNewline),
            "expected InputNewline for {ev:?}"
        );
    }

    assert_eq!(
        map_terminal_event(
            &make_key(KeyCode::Enter, Modifiers::NONE),
            UiMode::Workspace
        ),
        Some(Message::Submit)
    );

    let mut model = test_model(UiMode::Workspace);
    model.update(Message::Paste("line1\\".into()));
    let cmds = model.update(Message::Submit);
    assert!(
        cmds.is_empty(),
        "trailing backslash + Enter inserts newline instead of submitting"
    );
    assert_eq!(model.input, "line1\n");

    model.update(Message::Paste("line2".into()));
    model.update(Message::ScrollUp);
    model.update(Message::InputChar('!'));
    assert!(model.input.starts_with("line1!"));
}

#[test]
fn code_intel_tab_renders_repomap_rows_and_action_pills() {
    use epicradle_codeintel::{RankedFile, SymbolInfo, SymbolKind};
    let mut model = test_model(UiMode::Workspace);
    model.update(Message::RepoMapUpdated(RepoMap {
        files_indexed: 1,
        total_symbols: 1,
        ranked_files: vec![RankedFile {
            path: "src/kernel.rs".into(),
            language: "rust".into(),
            rank: 0.42,
            symbols: vec![SymbolInfo {
                name: "LocalKernel".into(),
                kind: SymbolKind::Struct,
                line: 14,
                signature: "pub struct LocalKernel".into(),
                is_public: true,
            }],
        }],
        summary: "# src/kernel.rs".into(),
        estimated_tokens: 8,
    }));

    let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
    model.update(Message::SelectInspectorTab(InspectorTab::CodeIntel));
    terminal.draw(|f| model.view(f)).unwrap();

    let row_rect = model.hitmap.rect_of(RegionId::RepoMapRow(0)).unwrap();
    model.update(Message::MouseClick {
        col: row_rect.x,
        row: row_rect.y,
    });
    assert_eq!(model.selected_map_file, 0);

    let map_btn = model
        .hitmap
        .rect_of(RegionId::RefreshRepoMapButton)
        .unwrap();
    let map_cmds = model.update(Message::MouseClick {
        col: map_btn.x,
        row: map_btn.y,
    });
    assert_eq!(map_cmds, vec![Command::RefreshRepoMap]);

    let diag_btn = model
        .hitmap
        .rect_of(RegionId::RunDiagnosticsButton)
        .unwrap();
    let diag_cmds = model.update(Message::MouseClick {
        col: diag_btn.x,
        row: diag_btn.y,
    });
    assert_eq!(diag_cmds, vec![Command::RunDiagnostics]);
}

#[test]
fn phase4_six_tabs_fit_at_100x30_plus_theme_shell_swarm_effects_and_kitty_graphics() {
    use epicradle_tui::{TerminalProtocol, ThemePreset};

    // 1. All 6 Inspector tabs fit cleanly and click at compact 100x30 as well as 120x36.
    for (w, h) in [(100u16, 30u16), (120u16, 36u16)] {
        let mut model = test_model(UiMode::Workspace);
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| model.view(f)).unwrap();

        for tab in InspectorTab::ALL {
            let r = model
                .hitmap
                .rect_of(RegionId::InspectorTab(tab))
                .unwrap_or_else(|| panic!("missing tab {tab:?} at {w}x{h}"));
            model.update(Message::MouseClick { col: r.x, row: r.y });
            assert_eq!(model.inspector_tab, tab);
        }
    }

    // 2. Choosing a theme triggers transient animation and decays back to 0% idle CPU.
    let mut model = test_model(UiMode::Workspace);
    let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
    terminal.draw(|f| model.view(f)).unwrap();

    let theme_rect = model.hitmap.rect_of(RegionId::ThemeCycle).unwrap();
    model.update(Message::MouseClick {
        col: theme_rect.x,
        row: theme_rect.y,
    });
    // The pill opens the chooser; nothing is chosen until Enter.
    assert_eq!(model.theme_preset, ThemePreset::Dark);
    model.update(Message::ScrollDown);
    model.update(Message::Submit);
    assert_eq!(model.theme_preset, ThemePreset::Light);
    assert!(
        model.tick_rate().is_some(),
        "transition activates brief tick_rate"
    );
    for _ in 0..8 {
        model.update(Message::Tick);
    }
    assert_eq!(
        model.tick_rate(),
        None,
        "transition decays back to 0% idle CPU"
    );

    // 3. Sandboxed Shell Drawer via header click + `/shell echo hi` + `[Clear]` + `[× Hide]`.
    let shell_btn = model.hitmap.rect_of(RegionId::ShellDrawerToggle).unwrap();
    model.update(Message::MouseClick {
        col: shell_btn.x,
        row: shell_btn.y,
    });
    assert!(model.shell_drawer_open);

    model.update(Message::Paste("/shell echo hi".into()));
    let cmds = model.update(Message::Submit);
    assert_eq!(cmds, vec![Command::RunConsoleShell("echo hi".into())]);
    model.update(Message::ShellCommandCompleted("[exit 0]\nhi".into()));
    assert!(model.shell_history.iter().any(|l| l == "hi"));

    terminal.draw(|f| model.view(f)).unwrap();
    let clear_btn = model.hitmap.rect_of(RegionId::ShellDrawerClear).unwrap();
    model.update(Message::MouseClick {
        col: clear_btn.x,
        row: clear_btn.y,
    });
    let close_btn = model.hitmap.rect_of(RegionId::ShellDrawerClose).unwrap();
    model.update(Message::MouseClick {
        col: close_btn.x,
        row: close_btn.y,
    });
    assert!(!model.shell_drawer_open);

    // 4. Swarm Inspector tab: Run Swarm button, SwarmNodeRow click, Mermaid export.
    model.update(Message::SelectInspectorTab(InspectorTab::Swarm));
    terminal.draw(|f| model.view(f)).unwrap();
    let manual = model.hitmap.rect_of(RegionId::ManualSwarm).unwrap();
    model.update(Message::KillLine);
    assert_eq!(model.update(Message::RunSwarm), Vec::<Command>::new());
    assert!(model.swarm_dag.is_none());
    model.update(Message::Paste("Review the parser".into()));
    let _ = model.update(Message::MouseClick {
        col: manual.x,
        row: manual.y,
    });
    assert!(model.swarm_dag.is_none());
    terminal.draw(|f| model.view(f)).unwrap();
    let run_swarm = model.hitmap.rect_of(RegionId::RunSwarmButton).unwrap();
    let swarm_cmds = model.update(Message::MouseClick {
        col: run_swarm.x,
        row: run_swarm.y,
    });
    // The goal goes to the planner first: nothing runs and no graph shows until it answers.
    assert!(
        swarm_cmds
            .iter()
            .any(|c| matches!(c, Command::PlanSwarm(goal) if goal == "Review the parser"))
    );
    assert!(!swarm_cmds.iter().any(|c| matches!(c, Command::RunSwarm(_))));
    assert!(model.swarm_dag.is_none());
    let planned = model.update(Message::SwarmPlanned(
        epicradle_swarm::SpecDag::fixed_example_for_goal("Review the parser"),
    ));
    assert!(
        planned
            .iter()
            .any(|c| matches!(c, Command::RunSwarm(dag) if Some(dag) == model.swarm_dag.as_ref()))
    );
    assert!(model.swarm_dag.is_some());
    model.update(Message::KillLine);

    terminal.draw(|f| model.view(f)).unwrap();
    let node_row = model.hitmap.rect_of(RegionId::SwarmNodeRow(1)).unwrap();
    model.update(Message::MouseClick {
        col: node_row.x,
        row: node_row.y,
    });
    assert_eq!(model.selected_swarm_node, 1);

    let mmd_btn = model
        .hitmap
        .rect_of(RegionId::ExportSwarmMermaidButton)
        .unwrap();
    model.update(Message::MouseClick {
        col: mmd_btn.x,
        row: mmd_btn.y,
    });
    terminal.draw(|f| model.view(f)).unwrap();
    let copy = model.hitmap.rect_of(RegionId::CopyDiagram).unwrap();
    assert!(
        matches!(&model.update(Message::MouseClick{col:copy.x,row:copy.y})[..],[Command::CopyText(text)] if text.contains("flowchart LR") && text.contains("n0 --> n1"))
    );
    model.update(Message::CancelOrDismiss);

    // 5. Kitty Graphics Protocol RGB encoder.
    let encoded = TerminalProtocol::encode_kitty_rgb_image(2, 1, &[255, 0, 0, 0, 255, 0]);
    assert!(encoded.starts_with("\x1b_Ga=T,f=24,s=2,v=1,m=0;"));
    assert!(encoded.ends_with("\x1b\\"));

    // 6. Phase 5 `/reflect` and `/evolve` slash commands dispatch kernel commands.
    model.update(Message::Paste("/reflect".into()));
    let reflect_cmds = model.update(Message::Submit);
    assert_eq!(reflect_cmds, vec![Command::ReflectSession]);

    model.update(Message::Paste("/evolve".into()));
    let evolve_cmds = model.update(Message::Submit);
    assert_eq!(evolve_cmds, vec![Command::EvolveHarness]);

    model.update(Message::Paste("/compact".into()));
    let compact_cmds = model.update(Message::Submit);
    assert_eq!(compact_cmds, vec![Command::CompactSession]);

    model.update(Message::Paste("/eval".into()));
    let eval_cmds = model.update(Message::Submit);
    assert_eq!(eval_cmds, vec![Command::RunEval]);
}

#[test]
fn session_resume_replays_history_and_shows_enterprise_lock_badge() {
    let mut model = test_model(UiMode::Workspace);
    model.policy_snapshot.enterprise_locked = true;
    model.update(Message::SelectInspectorTab(InspectorTab::Policy));

    let tid = TurnId::new();
    let history = vec![
        EventEnvelope {
            seq: 1,
            id: EventId::new(),
            session_id: model.session_id,
            parent_seq: None,
            timestamp: Timestamp::now(),
            kind: EventKind::TurnStarted {
                turn_id: tid,
                user_prompt: "Resume check prompt".into(),
                images: Vec::new(),
                refused: None,
            },
        },
        EventEnvelope {
            seq: 2,
            id: EventId::new(),
            session_id: model.session_id,
            parent_seq: Some(1),
            timestamp: Timestamp::now(),
            kind: EventKind::TurnCompleted {
                turn_id: tid,
                finish_reason: FinishReason::Stop,
            },
        },
    ];
    model.replay_history(history);
    assert!(!model.is_busy);
    assert_eq!(model.events.len(), 2);
    assert!(
        model
            .entries
            .iter()
            .any(|e| e.body.contains("Resume check prompt"))
    );

    let mut terminal = Terminal::new(TestBackend::new(120, 34)).unwrap();
    terminal.draw(|frame| model.view(frame)).unwrap();
    let text: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect();
    assert!(text.contains("Enterprise: LOCKED"));
}

#[test]
fn session_switcher_modal_renders_lists_and_switches_session_via_mouse() {
    let mut model = test_model(UiMode::Workspace);
    let cmds = model.update(Message::OpenSessionsModal);
    assert!(model.sessions_modal_open);
    assert_eq!(cmds, vec![Command::LoadSessionsList]);

    let target_id = SessionId::new();
    let summaries = vec![epicradle_storage::SessionSummary {
        id: target_id,
        created_at: Timestamp::now(),
        updated_at: Timestamp::now(),
        workspace: std::path::PathBuf::from("/tmp/demo"),
        title: "Investigate OTLP".into(),
        model: "epicradle-mock".into(),
        harness_fingerprint: epicradle_types::BlobHash::digest(b"fp"),
        parent_session_id: None,
        fork_seq: None,
        model_classes: epicradle_types::ModelClassConfig::default(),
        root_session_id: None,
        crewmate_id: None,
        agent_class: None,
        intent_summary: None,
        archived_at: None,
        event_count: 4,
    }];
    model.update(Message::SessionsLoaded(summaries));

    let mut terminal = Terminal::new(TestBackend::new(120, 34)).unwrap();
    terminal.draw(|frame| model.view(frame)).unwrap();

    let row_rect = model
        .hitmap
        .rect_of(RegionId::SessionItem(0))
        .expect("SessionItem(0) must be clickable");
    let switch_cmds = model.update(Message::MouseClick {
        col: row_rect.x + 1,
        row: row_rect.y,
    });
    assert_eq!(switch_cmds, vec![Command::SwitchSession(target_id)]);
    assert!(!model.sessions_modal_open);

    let tid = TurnId::new();
    model.update(Message::SessionSwitched {
        session_id: target_id,
        history: vec![EventEnvelope {
            seq: 1,
            id: EventId::new(),
            session_id: target_id,
            parent_seq: None,
            timestamp: Timestamp::now(),
            kind: EventKind::TurnStarted {
                turn_id: tid,
                user_prompt: "Switched prompt".into(),
                images: Vec::new(),
                refused: None,
            },
        }],
    });
    assert_eq!(model.session_id, target_id);
    assert!(
        model
            .entries
            .iter()
            .any(|e| e.body.contains("Switched prompt"))
    );
}

#[test]
fn header_sessions_pill_and_modal_fts_search_switch_sessions() {
    let mut model = test_model(UiMode::Workspace);
    let mut terminal = Terminal::new(TestBackend::new(120, 34)).unwrap();
    terminal.draw(|frame| model.view(frame)).unwrap();

    // 1. Click header `[◎ ⌃O]` pill to open the Session Switcher modal.
    let pill = model
        .hitmap
        .rect_of(RegionId::OpenSessions)
        .expect("header OpenSessions pill must be clickable");
    let open_cmds = model.update(Message::MouseClick {
        col: pill.x + 1,
        row: pill.y,
    });
    assert!(model.sessions_modal_open);
    assert_eq!(open_cmds, vec![Command::LoadSessionsList]);

    // 2. Typing inside the modal triggers FTS5 SearchSessions.
    let mut last_cmds = Vec::new();
    for ch in "cedar".chars() {
        last_cmds = model.update(Message::InputChar(ch));
    }
    assert_eq!(last_cmds, vec![Command::SearchSessions("cedar".into())]);

    let hit_sid = SessionId::new();
    model.update(Message::SessionSearchResults(vec![
        epicradle_storage::SessionSearchHit {
            session_id: hit_sid,
            title: "Cedar Policy Audit".into(),
            seq: 6,
            snippet: "Blocked by [Cedar] policy".into(),
        },
    ]));

    terminal.draw(|frame| model.view(frame)).unwrap();
    let hit_rect = model
        .hitmap
        .rect_of(RegionId::SessionSearchHit(0))
        .expect("SessionSearchHit(0) must be clickable");
    let switch_cmds = model.update(Message::MouseClick {
        col: hit_rect.x + 1,
        row: hit_rect.y,
    });
    assert_eq!(switch_cmds, vec![Command::SwitchSession(hit_sid)]);
    assert!(!model.sessions_modal_open);
}

#[test]
fn composer_prompt_history_recalls_previous_prompts_and_restores_draft() {
    let mut model = test_model(UiMode::Workspace);
    model.active_pane = epicradle_tui::app::PaneId::Composer;

    // Submit two prompts.
    model.update(Message::Paste("first prompt".into()));
    let _ = model.update(Message::Submit);
    model.is_busy = false;
    model.update(Message::Paste("second prompt".into()));
    let _ = model.update(Message::Submit);
    model.is_busy = false;

    // Start typing a fresh unsent draft.
    model.update(Message::Paste("wip draft".into()));
    assert_eq!(model.input, "wip draft");

    // Up recalls "second prompt", then Up recalls "first prompt".
    model.update(Message::ScrollUp);
    assert_eq!(model.input, "second prompt");
    model.update(Message::ScrollUp);
    assert_eq!(model.input, "first prompt");

    // Down returns to "second prompt", then Down restores unsent draft!
    model.update(Message::ScrollDown);
    assert_eq!(model.input, "second prompt");
    model.update(Message::ScrollDown);
    assert_eq!(model.input, "wip draft");
    assert_eq!(model.history_cursor, None);
}

#[test]
fn evolution_completed_pushes_diff_and_export_and_theme_preset_work() {
    use epicradle_tui::ThemePreset;

    let mut model = test_model(UiMode::Workspace).with_theme(ThemePreset::Light);
    assert_eq!(model.theme_preset, ThemePreset::Light);
    assert_eq!(
        ThemePreset::from_config_str("HIGH-CONTRAST"),
        Some(ThemePreset::HighContrast)
    );
    assert_eq!(ThemePreset::HighContrast.config_key(), "contrast");

    // EvolutionCompleted with a unified diff switches to Diffs tab and selects the new diff.
    let _ = model.update(Message::EvolutionCompleted {
        summary: "Harness Propose-Probe-Compose: 74.5 -> 79.5".into(),
        diff_label: Some("evolve (74.5->79.5)".into()),
        unified_diff: Some(
            "--- a/.epicradle/guardrails.md\n+++ b/.epicradle/guardrails.md\n@@ -1 +1 @@\n-old\n+new\n"
                .into(),
        ),
    });
    assert_eq!(model.inspector_tab, InspectorTab::Diffs);
    assert_eq!(model.diffs.len(), 1);
    assert_eq!(model.diffs[0].label, "evolve (74.5->79.5)");

    // `/export` slash command dispatches Command::ExportSessionMarkdown.
    model.update(Message::Paste("/export".into()));
    let cmds = model.update(Message::Submit);
    assert_eq!(cmds, vec![Command::ExportSessionMarkdown]);
}

#[test]
fn plan_mode_badge_cycles_and_swarm_patch_event_populates_diffs_tab() {
    use epicradle_types::{BlobHash, EventEnvelope, EventId, EventKind};
    use jiff::Timestamp;

    let mut model = test_model(UiMode::Workspace);
    assert_eq!(model.approval_mode, ApprovalMode::AskAllMutating);

    // Ask -> Plan -> Auto -> Ask
    let cmds_plan = model.update(Message::CycleApprovalMode);
    assert_eq!(model.approval_mode, ApprovalMode::ReadOnlyPlan);
    assert_eq!(
        cmds_plan,
        vec![
            Command::SetApprovalMode(ApprovalMode::ReadOnlyPlan),
            Command::RefreshPolicySnapshot,
        ]
    );

    let mut terminal = Terminal::new(TestBackend::new(140, 30)).unwrap();
    terminal.draw(|f| model.view(f)).unwrap();
    let header_row: String = (0..140)
        .map(|x| terminal.backend().buffer()[(x, 0)].symbol())
        .collect();
    assert!(header_row.contains("[Policy:Plan]"), "{header_row}");

    model.update(Message::CycleApprovalMode);
    assert_eq!(model.approval_mode, ApprovalMode::AutoApproveAll);
    model.update(Message::CycleApprovalMode);
    assert_eq!(model.approval_mode, ApprovalMode::AskAllMutating);

    // SwarmPatchCaptured appends isolated worktree diff to Diffs tab.
    let sid = model.session_id;
    let diff_text = "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-old\n+new\n".to_owned();
    let env = EventEnvelope {
        seq: 1,
        id: EventId::new(),
        session_id: sid,
        parent_seq: None,
        timestamp: Timestamp::now(),
        kind: EventKind::SwarmPatchCaptured {
            dag_id: "dag-1".into(),
            node_id: "implement".into(),
            patch_hash: BlobHash::digest(diff_text.as_bytes()),
            diff: diff_text.clone(),
        },
    };
    model.update(Message::KernelEvent(Box::new(env)));
    assert_eq!(model.diffs.len(), 1);
    assert!(model.diffs[0].label.starts_with("Swarm:implement"));
    assert_eq!(model.diffs[0].unified, diff_text);
}

#[test]
fn narrow_header_preserves_security_badges_and_approval_modal_blocks_enter_and_backdrop() {
    let mut model = test_model(UiMode::Workspace);
    model.policy_snapshot.tainted = true;
    model.approval_mode = ApprovalMode::ReadOnlyPlan;

    let mut terminal = Terminal::new(TestBackend::new(88, 28)).unwrap();
    terminal.draw(|f| model.view(f)).unwrap();

    let header_row: String = (0..88)
        .map(|x| terminal.backend().buffer()[(x, 0)].symbol())
        .collect();
    assert!(header_row.contains("[Policy:Plan]"), "{header_row}");
    assert!(header_row.contains("[TAINTED]"), "{header_row}");
    assert!(model.hitmap.rect_of(RegionId::PolicyCycle).is_some());
    assert!(model.hitmap.rect_of(RegionId::SecurityBadge).is_some());

    model.update(Message::ApprovalArrived(
        epicradle_tui::app::PendingApproval {
            turn_id: TurnId::new(),
            call_id: ToolCallId::new(),
            tool_name: "shell".into(),
            reason: "cargo test".into(),
            risk: RiskLevel::High,
            intent: None,
            detail: None,
            suggested_prefix: None,
            access: None,
        },
    ));
    terminal.draw(|f| model.view(f)).unwrap();

    // Enter must NOT auto-approve!
    let enter_cmds = model.update(Message::Submit);
    assert_eq!(enter_cmds.len(), 0);
    assert!(model.pending_approval.is_some());

    // Ctrl+K / Ctrl+O must NOT open overlays while approval modal is active.
    model.update(Message::TogglePalette);
    model.update(Message::OpenSessionsModal);
    assert!(!model.palette_open);
    assert!(!model.sessions_modal_open);

    // Clicking outside the modal hits ModalBackdrop instead of underlying header buttons.
    let backdrop_cmds = model.update(Message::MouseClick { col: 0, row: 0 });
    assert_eq!(backdrop_cmds.len(), 0);
    assert!(model.pending_approval.is_some());
}

#[test]
fn diff_review_reaches_rows_past_the_paragraph_scroll_limit() {
    let mut model = test_model(UiMode::Workspace);
    model.diffs = vec![epicradle_tui::app::DiffRecord {
        undo_path: None,
        label: "large.rs".into(),
        unified: format!("{}+FINAL ROW", "+a\n".repeat(66_000)),
    }];
    model.active_pane = epicradle_tui::app::PaneId::Inspector;
    model.inspector_tab = InspectorTab::Diffs;
    model.inspector_scroll = 66_000;
    let mut terminal = Terminal::new(TestBackend::new(160, 32)).unwrap();
    terminal.draw(|f| model.view(f)).unwrap();
    assert!(model.inspector_scroll > usize::from(u16::MAX));
    assert!(screen(&terminal).contains("FINAL ROW"));
}

#[test]
fn diffs_scroll_and_scrolled_palette_hitmap_stay_aligned() {
    let mut model = test_model(UiMode::Workspace);
    model.diffs = vec![
        epicradle_tui::app::DiffRecord {
            undo_path: None,
            label: "first.rs".into(),
            unified: "+a\n-b\n".into(),
        },
        epicradle_tui::app::DiffRecord {
            undo_path: None,
            label: "second.rs".into(),
            unified: (0..40)
                .map(|i| format!("+line {i}"))
                .collect::<Vec<_>>()
                .join("\n"),
        },
    ];
    model.selected_diff = 1;
    model.inspector_scroll = 5;
    model.active_pane = epicradle_tui::app::PaneId::Inspector;
    model.inspector_tab = InspectorTab::Diffs;

    // ScrollUp in Diffs must scroll diff viewport, not jump selected_diff.
    model.update(Message::ScrollUp);
    assert_eq!(model.selected_diff, 1);
    assert_eq!(model.inspector_scroll, 4);

    let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
    terminal.draw(|f| model.view(f)).unwrap();

    // Scroll Command Palette down so offset > 0 and verify HitMap aligns to visible offset.
    model.update(Message::TogglePalette);
    assert!(model.palette_open);
    for _ in 0..14 {
        model.update(Message::ScrollDown);
    }
    terminal.draw(|f| model.view(f)).unwrap();
    let offset = model.palette_state.offset();
    assert!(
        offset > 0,
        "expected scrolled palette offset > 0, got {offset}"
    );
    let row0_rect = model
        .hitmap
        .rect_of(RegionId::PaletteItem(offset))
        .expect("scrolled palette HitMap should map top visible row to `offset`");
    let expected_key_cmds = model.update(Message::MouseClick {
        col: row0_rect.x + 1,
        row: row0_rect.y,
    });
    assert!(!model.palette_open);
    let _ = expected_key_cmds;

    // Raw scrollback UTF-8 chunking never corrupts multi-byte characters.
    let mut raw_model = test_model(UiMode::Raw);
    raw_model.entries.push(epicradle_tui::app::TranscriptEntry {
        title: "Unicode".into(),
        body: "日本語🚀─".repeat(12),
        kind: epicradle_tui::app::TranscriptKind::Assistant,
        flushed_to_scrollback: false,
    });
    let wrapped = raw_model.take_pending_scrollback_lines(20);
    assert!(wrapped.len() > 2);
    for line in wrapped {
        let s: String = line.spans.iter().map(|sp| sp.content.as_ref()).collect();
        assert!(
            !s.contains('\u{FFFD}'),
            "corrupted UTF-8 replacement in {s:?}"
        );
    }
}

#[test]
fn phase20_approval_blocks_scroll_raw_slash_fits_and_policy_scrolls() {
    let mut model = test_model(UiMode::Workspace);
    model.active_pane = epicradle_tui::app::PaneId::Conversation;
    model.input = "draft".into();
    model.cursor_byte = 5;

    // 1. TogglePalette closes sessions modal so overlays never stack.
    model.update(Message::OpenSessionsModal);
    assert!(model.sessions_modal_open);
    model.update(Message::TogglePalette);
    assert!(!model.sessions_modal_open);
    assert!(model.palette_open);
    model.update(Message::TogglePalette);

    // 2. Approval modal blocks ScrollUp/ScrollDown/MouseScroll; TurnFailed & switch_session clear it.
    model.update(Message::ApprovalArrived(
        epicradle_tui::app::PendingApproval {
            turn_id: TurnId::new(),
            call_id: ToolCallId::new(),
            tool_name: "write_file".into(),
            reason: "write foo.txt".into(),
            risk: RiskLevel::Medium,
            intent: None,
            detail: None,
            suggested_prefix: None,
            access: None,
        },
    ));
    assert_eq!(model.update(Message::ScrollUp).len(), 0);
    assert_eq!(model.update(Message::ScrollDown).len(), 0);
    assert_eq!(
        model
            .update(Message::MouseScroll {
                col: 5,
                row: 5,
                down: true,
            })
            .len(),
        0
    );
    assert!(model.pending_approval.is_some());

    model.update(Message::TurnFailed("provider error".into()));
    assert!(model.pending_approval.is_none());

    // 3. Policy tab uses persistent audit scroll state bounded by audit count.
    for i in 0..12 {
        model
            .policy_snapshot
            .recent_audits
            .push(epicradle_types::PolicyAuditEntry {
                tool_name: format!("tool_{i}"),
                target: format!("src/f{i}.rs"),
                effect: epicradle_types::PolicyEffect::Allow,
                matched_policies: vec![],
                reason: "ok".into(),
                eval_micros: 12,
                tainted: false,
                settled: None,
            });
    }
    model.active_pane = epicradle_tui::app::PaneId::Inspector;
    model.inspector_tab = InspectorTab::Policy;
    model.update(Message::ScrollDown);
    let mut ws_term = Terminal::new(TestBackend::new(100, 22)).unwrap();
    ws_term.draw(|f| model.view(f)).unwrap();
    assert_eq!(model.policy_audit_state.offset(), model.inspector_scroll);

    // 4. Switching Workspace -> Raw clears stale Workspace left_area and keeps slash popup in bounds.
    model.update(Message::ToggleMode);
    assert_eq!(model.mode, UiMode::Raw);
    assert_eq!(model.last_left_area.width, 0);
    model.update(Message::KillLine);
    model.update(Message::InputChar('/'));
    let mut raw_term = Terminal::new(TestBackend::new(80, 10)).unwrap();
    raw_term.draw(|f| model.view(f)).unwrap();
    let slash_rect = model
        .hitmap
        .rect_of(RegionId::SlashPopupItem(0))
        .expect("slash popup item must fit inside Raw 80x10 frame");
    assert!(slash_rect.bottom() <= 10);
}

#[test]
fn sota_nine_inspector_tabs_fit_and_click_at_compact_and_wide_sizes() {
    let mut model = test_model(UiMode::Workspace);

    for (cols, rows) in [(100, 30), (140, 36)] {
        let mut terminal = Terminal::new(TestBackend::new(cols, rows)).unwrap();
        terminal.draw(|frame| model.view(frame)).unwrap();

        for tab in InspectorTab::ALL {
            let rect = model
                .hitmap
                .rect_of(RegionId::InspectorTab(tab))
                .unwrap_or_else(|| panic!("tab {tab:?} missing at {cols}x{rows}"));
            assert!(
                rect.width > 0 && rect.height == 1,
                "invalid tab rect for {tab:?} at {cols}x{rows}: {rect:?}"
            );
            model.update(Message::MouseClick {
                col: rect.x + rect.width / 2,
                row: rect.y,
            });
            assert_eq!(model.inspector_tab, tab);
        }
    }

    assert_eq!(
        map_terminal_event(
            &TermEvent::Key(KeyEvent {
                code: KeyCode::Char('b'),
                modifiers: Modifiers::CONTROL,
                kind: KeyEventKind::Press,
                state: KeyEventState::NONE,
            }),
            UiMode::Workspace,
        ),
        Some(Message::ToggleInboxModal)
    );
    assert_eq!(
        map_terminal_event(
            &TermEvent::Key(KeyEvent {
                code: KeyCode::Char('r'),
                modifiers: Modifiers::CONTROL,
                kind: KeyEventKind::Press,
                state: KeyEventState::NONE,
            }),
            UiMode::Workspace,
        ),
        Some(Message::RefreshControlPlane)
    );
    assert_eq!(
        map_terminal_event(
            &TermEvent::Key(KeyEvent {
                code: KeyCode::Char('7'),
                modifiers: Modifiers::ALT,
                kind: KeyEventKind::Press,
                state: KeyEventState::NONE,
            }),
            UiMode::Workspace,
        ),
        Some(Message::SelectInspectorTab(InspectorTab::Crew))
    );
    assert_eq!(
        map_terminal_event(
            &TermEvent::Key(KeyEvent {
                code: KeyCode::Char('8'),
                modifiers: Modifiers::ALT,
                kind: KeyEventKind::Press,
                state: KeyEventState::NONE,
            }),
            UiMode::Workspace,
        ),
        Some(Message::SelectInspectorTab(InspectorTab::Missions))
    );
    assert_eq!(
        map_terminal_event(
            &TermEvent::Key(KeyEvent {
                code: KeyCode::Char('9'),
                modifiers: Modifiers::ALT,
                kind: KeyEventKind::Press,
                state: KeyEventState::NONE,
            }),
            UiMode::Workspace,
        ),
        Some(Message::SelectInspectorTab(InspectorTab::Mesh))
    );
}

#[test]
fn inbox_modal_ctrl_b_renders_sorted_cards_and_resolves_via_keyboard_and_mouse() {
    let mut model = test_model(UiMode::Workspace);
    let now = Timestamp::now();
    let digest_id = CardId::new();
    let urgent_id = CardId::new();

    let digest_card = ActionCard {
        id: digest_id,
        session_id: model.session_id,
        crewmate_id: None,
        kind: ActionCardKind::Briefing,
        attention: AttentionLevel::Digest,
        status: ActionCardStatus::Pending,
        title: "Daily Repo Digest".into(),
        summary: "Three tests refactored overnight.".into(),
        payload_json: serde_json::json!({}),
        options: vec![
            CardActionOption {
                id: "ack".into(),
                label: "Ack".into(),
                style: "primary".into(),
            },
            CardActionOption {
                id: "dismiss".into(),
                label: "Dismiss".into(),
                style: "secondary".into(),
            },
        ],
        resolved_choice: None,
        resolved_by: None,
        resolved_note: None,
        created_at: now,
        resolved_at: None,
    };

    let urgent_card = ActionCard {
        id: urgent_id,
        session_id: model.session_id,
        crewmate_id: None,
        kind: ActionCardKind::Blocker,
        attention: AttentionLevel::Urgent,
        status: ActionCardStatus::Pending,
        title: "Cargo Clippy Gate Failing".into(),
        summary: "CI gate blocked on missing Cedar policy rule.".into(),
        payload_json: serde_json::json!({}),
        options: vec![
            CardActionOption {
                id: "approve".into(),
                label: "Approve Fix".into(),
                style: "primary".into(),
            },
            CardActionOption {
                id: "reject".into(),
                label: "Reject".into(),
                style: "danger".into(),
            },
        ],
        resolved_choice: None,
        resolved_by: None,
        resolved_note: None,
        created_at: now,
        resolved_at: None,
    };

    // Feed Digest before Urgent and verify Urgent sorts to slot 0.
    model.update(Message::ControlPlaneUpdated(Box::new(
        ControlPlaneSnapshot {
            pending_cards: vec![digest_card, urgent_card],
            ..ControlPlaneSnapshot::default()
        },
    )));
    assert_eq!(model.control_plane.pending_cards[0].id, urgent_id);

    let open_cmds = model.update(Message::ToggleInboxModal);
    assert!(model.inbox_modal_open);
    assert!(
        open_cmds
            .iter()
            .any(|c| matches!(c, Command::RefreshControlPlane))
    );

    let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
    terminal.draw(|frame| model.view(frame)).unwrap();

    assert!(model.hitmap.rect_of(RegionId::InboxCardRow(0)).is_some());
    let opt0 = model
        .hitmap
        .rect_of(RegionId::InboxOptionButton(0))
        .expect("InboxOptionButton(0) should be in HitMap");
    assert!(
        model
            .hitmap
            .rect_of(RegionId::InboxOptionButton(1))
            .is_some()
    );
    assert!(
        model
            .hitmap
            .rect_of(RegionId::InboxBriefingButton)
            .is_some()
    );

    // Keyboard: CursorRight -> Submit selects option 1 ("reject").
    model.update(Message::CursorRight);
    let key_cmds = model.update(Message::Submit);
    assert!(key_cmds.iter().any(|c| matches!(
        c,
        Command::ResolveActionCard { card_id, choice, .. }
            if *card_id == urgent_id && choice == "reject"
    )));

    // Mouse: click InboxOptionButton(0) resolves with option 0 ("approve").
    let click_cmds = model.update(Message::MouseClick {
        col: opt0.x + 1,
        row: opt0.y,
    });
    assert!(click_cmds.iter().any(|c| matches!(
        c,
        Command::ResolveActionCard { card_id, choice, .. }
            if *card_id == urgent_id && choice == "approve"
    )));

    // A short, narrow window shows one action at a time. Reading or cycling never resolves it.
    model.update(Message::SelectInboxCard(0));
    let mut narrow = Terminal::new(TestBackend::new(34, 16)).unwrap();
    narrow.draw(|frame| model.view(frame)).unwrap();
    let body = model.hitmap.rect_of(RegionId::InboxBody).unwrap();
    let before = screen(&narrow);
    model.update(Message::MouseScroll {
        col: body.x,
        row: body.y,
        down: true,
    });
    narrow.draw(|frame| model.view(frame)).unwrap();
    assert_ne!(screen(&narrow), before);
    assert_eq!(model.inbox_selected, 0);
    let next = model.hitmap.rect_of(RegionId::InboxStep(true)).unwrap();
    assert_eq!(
        model.update(Message::MouseClick {
            col: next.x,
            row: next.y
        }),
        Vec::<Command>::new()
    );
    narrow.draw(|frame| model.view(frame)).unwrap();
    let reject = model
        .hitmap
        .rect_of(RegionId::InboxOptionButton(1))
        .unwrap();
    assert!(
        matches!(model.update(Message::MouseClick{col:reject.x,row:reject.y}).as_slice(),
        [Command::ResolveActionCard {card_id,choice,..}] if *card_id == urgent_id && choice=="reject")
    );

    // Security invariant: ToggleInboxModal is blocked while an approval dialog is active.
    model.update(Message::CancelOrDismiss);
    assert!(!model.inbox_modal_open);
    model.update(Message::ApprovalArrived(
        epicradle_tui::app::PendingApproval {
            turn_id: TurnId::new(),
            call_id: ToolCallId::new(),
            tool_name: "write_file".into(),
            reason: "write protected file".into(),
            risk: RiskLevel::High,
            intent: None,
            detail: None,
            suggested_prefix: None,
            access: None,
        },
    ));
    let blocked_cmds = model.update(Message::ToggleInboxModal);
    assert!(!model.inbox_modal_open);
    assert_eq!(blocked_cmds.len(), 0);
}

#[test]
fn crew_missions_and_mesh_tabs_render_v2_primitives_and_emit_action_commands() {
    let mut model = test_model(UiMode::Workspace);
    let now = Timestamp::now();
    let dir = tempdir().unwrap();

    let cm_id = CrewmateId::new();
    let fact_id = MemoryFactId::new();
    let art_id = ArtifactId::new();
    let dep_id = DeploymentId::new();

    model.update(Message::ControlPlaneUpdated(Box::new(
        ControlPlaneSnapshot {
            pending_cards: Vec::new(),
            crewmates: vec![CrewmateRecord {
                id: cm_id,
                slug: "architect".into(),
                display_name: "System Architect".into(),
                role: "Architecture & reviews".into(),
                workspace: dir.path().to_path_buf(),
                front_desk_session_id: model.session_id,
                model: "epicradle-mock".into(),
                daily_budget_usd: Some(5.0),
                harness_overlay: None,
                status: CrewmateStatus::Active,
                created_at: now,
                updated_at: now,
            }],
            memory_facts: vec![MemoryFact {
                id: fact_id,
                crewmate_id: Some(cm_id),
                key: "verify-cmd".into(),
                content: "Always run cargo clippy --workspace".into(),
                tier: MemoryTier::ObservedHypothesis,
                trust: TrustLevel::TrustedSystem,
                status: MemoryFactStatus::Active,
                source_session_id: Some(model.session_id),
                source_seq: Some(1),
                linked_paths: vec!["Cargo.toml".into()],
                created_at: now,
                updated_at: now,
            }],
            missions: vec![MissionRecord {
                id: MissionId::new(),
                slug: "release-prep".into(),
                title: "Release Prep".into(),
                goal: "Verify full workspace build and docs".into(),
                session_id: model.session_id,
                crewmate_id: Some(cm_id),
                status: MissionStatus::Running,
                config: MissionConfig {
                    max_concurrency: 2,
                    isolated: true,
                    max_retries_per_node: 1,
                    verify_command: Some("cargo test".into()),
                    reviewer_model: None,
                    enable_adversarial_review: true,
                    budget_usd: Some(2.0),
                },
                dag_json: serde_json::json!({
                    "nodes": [
                        { "id": "build", "status": "completed" },
                        { "id": "verify", "status": "pending" }
                    ]
                }),
                verification_receipts: Vec::new(),
                artifact_id: None,
                created_at: now,
                updated_at: now,
            }],
            schedules: vec![ScheduleRecord {
                id: ScheduleId::new(),
                slug: "nightly-check".into(),
                title: "Nightly Check".into(),
                trigger: TriggerKind::Cron {
                    expr: "0 2 * * *".into(),
                    timezone: "UTC".into(),
                },
                crewmate_id: Some(cm_id),
                session_id: model.session_id,
                predicate_command: Some("git status --short".into()),
                prompt_template: "Inspect changes".into(),
                attention: AttentionLevel::Digest,
                max_budget_usd: Some(0.5),
                taint_on_fire: false,
                status: ScheduleStatus::Active,
                last_state_hash: None,
                consecutive_failures: 0,
                last_fired_at: None,
                next_run_at: Some(now),
                created_at: now,
                updated_at: now,
            }],
            artifacts: vec![ArtifactRecord {
                id: art_id,
                slug: "eval-report".into(),
                version: 1,
                title: "Eval Gate Receipt".into(),
                kind: ArtifactKind::Report,
                media_type: "text/markdown".into(),
                blob_hash: BlobHash::digest(b"report"),
                size_bytes: 6,
                crewmate_id: Some(cm_id),
                provenance: ArtifactProvenance {
                    session_id: model.session_id,
                    seq_start: 1,
                    seq_end: 5,
                    harness_fingerprint: BlobHash::digest(b"harness"),
                    cached_prefix_hash: None,
                    model: "epicradle-mock".into(),
                    cost_usd: 0.01,
                    policy_audit_digest: None,
                    tainted: false,
                },
                created_at: now,
            }],
            deployments: vec![DeploymentRecord {
                id: dep_id,
                artifact_id: art_id,
                artifact_slug: "eval-report".into(),
                artifact_version: 1,
                blob_hash: BlobHash::digest(b"report"),
                target: DeployTargetKind::LocalSandbox,
                status: DeploymentStatus::Active,
                estimated_monthly_cents: 0,
                max_deploy_cents: 2000,
                ttl_seconds: 3600,
                preview_url: Some("file:///tmp/preview".into()),
                bundle_path: Some("/tmp/preview".into()),
                card_id: None,
                created_at: now,
                expires_at: Some(now),
                updated_at: now,
            }],
            mesh_nodes: vec![MeshNodeRecord {
                id: NodeId::new(),
                slug: "linux-worker".into(),
                display_name: "Linux Runner".into(),
                endpoint: "ssh://runner.internal".into(),
                transport: MeshTransportKind::SshStdio,
                principal: "node:linux-worker".into(),
                capabilities: NodeCapabilities {
                    os: "linux".into(),
                    arch: "x86_64".into(),
                    tags: vec!["docker".into()],
                    max_concurrent_slots: 4,
                    models: vec!["epicradle-mock".into()],
                    sandbox_backend: "bwrap".into(),
                },
                trust: TrustLevel::TrustedSystem,
                status: NodeStatus::Online,
                active_slots: 1,
                last_seen_at: now,
                created_at: now,
            }],
            shared_principals: vec![SharedCrewPrincipal {
                human_id: "alice".into(),
                role: SharedCrewRole::Owner,
                allowed_crewmates: vec![],
                created_at: now,
            }],
            channel_bridges: vec![ChannelBridgeRecord {
                id: ChannelId::new(),
                slug: "ops-slack".into(),
                kind: ChannelKind::Slack,
                display_name: "Ops Slack".into(),
                outbound_url: None,
                min_attention: AttentionLevel::ActionRequired,
                active: true,
                created_at: now,
                updated_at: now,
            }],
            local_capabilities: Some(NodeCapabilities {
                os: "macos".into(),
                arch: "aarch64".into(),
                tags: vec!["seatbelt".into()],
                max_concurrent_slots: 4,
                models: vec!["epicradle-mock".into()],
                sandbox_backend: "seatbelt".into(),
            }),
        },
    )));

    let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();

    // 1. Crew tab + PromoteMemoryButton
    model.update(Message::SelectInspectorTab(InspectorTab::Crew));
    terminal.draw(|frame| model.view(frame)).unwrap();
    assert!(model.hitmap.rect_of(RegionId::CrewmateRow(0)).is_some());
    assert!(model.hitmap.rect_of(RegionId::MemoryFactRow(0)).is_some());
    let promote_btn = model
        .hitmap
        .rect_of(RegionId::PromoteMemoryButton)
        .expect("PromoteMemoryButton missing");
    let promote_cmds = model.update(Message::MouseClick {
        col: promote_btn.x + 1,
        row: promote_btn.y,
    });
    assert!(promote_cmds.iter().any(|c| matches!(
        c,
        Command::PromoteMemoryFact {
            fact_id: fid,
            target_tier: MemoryTier::VerifiedFact,
        } if *fid == fact_id
    )));

    // 2. Missions tab + Run / Tick / Deploy / Reap buttons
    model.update(Message::SelectInspectorTab(InspectorTab::Missions));
    terminal.draw(|frame| model.view(frame)).unwrap();
    let run_btn = model
        .hitmap
        .rect_of(RegionId::RunMissionButton)
        .expect("RunMissionButton missing");
    let tick_btn = model
        .hitmap
        .rect_of(RegionId::TickScheduleButton)
        .expect("TickScheduleButton missing");
    let dep_btn = model
        .hitmap
        .rect_of(RegionId::DeployArtifactButton)
        .expect("DeployArtifactButton missing");
    let reap_btn = model
        .hitmap
        .rect_of(RegionId::ReapDeploymentsButton)
        .expect("ReapDeploymentsButton missing");

    assert!(
        model
            .update(Message::MouseClick {
                col: run_btn.x + 1,
                row: run_btn.y
            })
            .iter()
            .any(|c| matches!(c, Command::RunMission(s) if s == "release-prep"))
    );
    assert!(
        model
            .update(Message::MouseClick {
                col: tick_btn.x + 1,
                row: tick_btn.y
            })
            .iter()
            .any(|c| matches!(c, Command::TickSchedule(s) if s == "nightly-check"))
    );
    assert!(
        model
            .update(Message::MouseClick {
                col: dep_btn.x + 1,
                row: dep_btn.y
            })
            .iter()
            .any(|c| matches!(
                c,
                Command::ProposeDeploy {
                    artifact_id: aid,
                    target: DeployTargetKind::LocalSandbox
                } if *aid == art_id
            ))
    );
    assert!(
        model
            .update(Message::MouseClick {
                col: reap_btn.x + 1,
                row: reap_btn.y
            })
            .iter()
            .any(|c| matches!(c, Command::ReapDeployments))
    );

    // 3. Mesh tab + Peer Row + Inbox + Briefing pills
    model.update(Message::SelectInspectorTab(InspectorTab::Mesh));
    terminal.draw(|frame| model.view(frame)).unwrap();
    assert!(model.hitmap.rect_of(RegionId::MeshNodeRow(0)).is_some());
    // The inbox has its own header button. The tab does not repeat Briefing and Refresh.
    assert!(model.hitmap.rect_of(RegionId::OpenInbox).is_some());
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

#[test]
fn raw_mode_multiline_composer_emits_dynamic_inline_viewport_resize() {
    let mut model = test_model(UiMode::Raw);
    assert_eq!(model.raw_viewport_height, 8);

    let cmds1 = model.update(Message::InputNewline);
    assert!(
        cmds1
            .iter()
            .any(|c| matches!(c, Command::ResizeInlineViewport(h) if *h > 8))
    );

    let cmds2 = model.update(Message::InputNewline);
    let expanded_h = cmds2
        .iter()
        .find_map(|c| match c {
            Command::ResizeInlineViewport(h) => Some(*h),
            _ => None,
        })
        .expect("second newline should emit ResizeInlineViewport");
    assert!(expanded_h >= 10);

    let mut raw_term = Terminal::new(TestBackend::new(80, expanded_h)).unwrap();
    raw_term.draw(|frame| model.view(frame)).unwrap();

    let reset_cmds = model.update(Message::KillLine);
    assert!(
        reset_cmds
            .iter()
            .any(|c| matches!(c, Command::ResizeInlineViewport(8)))
    );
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

fn one_mission(session_id: SessionId) -> MissionRecord {
    let now = Timestamp::now();
    MissionRecord {
        id: MissionId::new(),
        slug: "release-prep".into(),
        title: "Release Prep".into(),
        goal: "Verify full workspace build and docs".into(),
        session_id,
        crewmate_id: None,
        status: MissionStatus::Running,
        config: MissionConfig {
            max_concurrency: 2,
            isolated: true,
            max_retries_per_node: 1,
            verify_command: Some("cargo test".into()),
            reviewer_model: None,
            enable_adversarial_review: true,
            budget_usd: Some(2.0),
        },
        dag_json: serde_json::json!({ "nodes": [{ "id": "build", "status": "pending" }] }),
        verification_receipts: Vec::new(),
        artifact_id: None,
        created_at: now,
        updated_at: now,
    }
}

#[test]
fn responsive_workspace_keeps_navigation_and_actions_reachable() {
    use epicradle_tui::{PaneId, ThemePreset};
    for (width, height) in [
        (40, 20),
        (48, 18),
        (75, 24),
        (76, 24),
        (80, 24),
        (120, 34),
        (180, 45),
    ] {
        for preset in ThemePreset::ALL {
            let mut model = test_model(UiMode::Workspace).with_theme(preset);
            model.model_name = "模型".repeat(80);
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| model.view(frame)).unwrap();
            assert!(screen(&terminal).contains("What shall we build?"));
            assert!(model.hitmap.rect_of(RegionId::SecurityBadge).is_some());
            assert!(model.hitmap.rect_of(RegionId::PolicyCycle).is_some());
            if width < 76 {
                assert!(model.hitmap.rect_of(RegionId::VerticalSplitter).is_none());
                model.update(Message::CyclePane);
                model.update(Message::CyclePane);
                assert_eq!(model.active_pane, PaneId::Inspector);
                terminal.draw(|frame| model.view(frame)).unwrap();
            }
            for tab in InspectorTab::ALL {
                let id = RegionId::InspectorTab(tab);
                let rect = model
                    .hitmap
                    .rect_of(id)
                    .unwrap_or_else(|| panic!("missing {tab:?} at {width}"));
                assert_eq!(model.hitmap.hit_test(rect.right() - 1, rect.y), Some(id));
                model.update(Message::MouseClick {
                    col: rect.x,
                    row: rect.y,
                });
                terminal.draw(|frame| model.view(frame)).unwrap();
                assert_eq!(model.inspector_tab, tab);
                if tab == InspectorTab::Missions {
                    // With nothing to act on, the tab explains itself instead of offering buttons.
                    for action in [
                        RegionId::RunMissionButton,
                        RegionId::TickScheduleButton,
                        RegionId::DeployArtifactButton,
                        RegionId::ReapDeploymentsButton,
                    ] {
                        assert!(model.hitmap.rect_of(action).is_none(), "{action:?}");
                    }
                    // With a mission to act on, every button is reachable at this size.
                    model.update(Message::ControlPlaneUpdated(Box::new(
                        ControlPlaneSnapshot {
                            missions: vec![one_mission(model.session_id)],
                            ..ControlPlaneSnapshot::default()
                        },
                    )));
                    terminal.draw(|frame| model.view(frame)).unwrap();
                    for action in [
                        RegionId::RunMissionButton,
                        RegionId::TickScheduleButton,
                        RegionId::DeployArtifactButton,
                        RegionId::ReapDeploymentsButton,
                    ] {
                        let button = model
                            .hitmap
                            .rect_of(action)
                            .unwrap_or_else(|| panic!("missing {action:?} at {width}"));
                        assert_eq!(
                            model.hitmap.hit_test(button.right() - 1, button.y),
                            Some(action)
                        );
                    }
                    model.update(Message::ControlPlaneUpdated(Box::default()));
                    terminal.draw(|frame| model.view(frame)).unwrap();
                }
            }
            model.update(Message::InputChar('界'));
            terminal.draw(|frame| model.view(frame)).unwrap();
            let composer = model
                .hitmap
                .rect_of(RegionId::Pane(PaneId::Composer))
                .unwrap();
            assert_eq!(terminal.get_cursor_position().unwrap().x, composer.x + 3);
        }
    }
}

#[test]
fn exact_policy_navigation_and_read_only_catalog_preserve_user_state() {
    let mut model = test_model(UiMode::Workspace);
    model.update(Message::Paste("/policy".into()));
    assert_eq!(model.update(Message::Submit), vec![Command::RefreshGrants]);
    assert_eq!(model.approval_mode, ApprovalMode::AskAllMutating);
    assert_eq!(model.inspector_tab, InspectorTab::Policy);
    model.update(Message::TogglePalette);
    model.update(Message::Paste("policy".into()));
    assert_eq!(model.filtered_palette()[0].slash, "/policy");
    model.update(Message::TogglePalette);
    model.update(Message::Paste("unfinished draft".into()));
    model.cli_catalog = vec![("epicradle mesh list".into(), "List peers".into())];
    model.update(Message::TogglePalette);
    model.update(Message::Paste("mesh list".into()));
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|frame| model.view(frame)).unwrap();
    assert!(screen(&terminal).contains("Help  epicradle mesh list"));
    assert_eq!(model.update(Message::Submit), Vec::<Command>::new());
    assert_eq!(model.input, "unfinished draft");
    assert!(
        model
            .entries
            .last()
            .unwrap()
            .body
            .contains("epicradle mesh list --help")
    );
    assert!(!model.is_busy);
}

#[test]
fn transcript_follows_wrapped_rows_and_survives_resize_and_session_switch() {
    use epicradle_tui::app::{TranscriptEntry, TranscriptKind};
    let mut model = test_model(UiMode::Workspace);
    model.entries.push(TranscriptEntry {
        title: "Assistant".into(),
        body: format!(
            "FIRST\n{}\n{}LAST",
            "example\n".repeat(80),
            "界".repeat(300)
        ),
        kind: TranscriptKind::Assistant,
        flushed_to_scrollback: false,
    });
    for width in [80, 140, 48] {
        let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
        terminal.draw(|frame| model.view(frame)).unwrap();
        assert!(screen(&terminal).contains("LAST"));
        let track = model.hitmap.rect_of(RegionId::ConvScrollbarTrack).unwrap();
        model.update(Message::MouseClick {
            col: track.x,
            row: track.y,
        });
        terminal.draw(|frame| model.view(frame)).unwrap();
        assert!(screen(&terminal).contains("FIRST"));
        model.update(Message::MouseDrag {
            col: 0,
            row: track.bottom() + 1,
        });
        model.update(Message::MouseUp);
        terminal.draw(|frame| model.view(frame)).unwrap();
        assert!(screen(&terminal).contains("LAST"));
    }
    model.switch_session(SessionId::new(), Vec::new());
    let mut terminal = Terminal::new(TestBackend::new(48, 24)).unwrap();
    model.update(Message::SystemNotice("fresh".into()));
    terminal.draw(|frame| model.view(frame)).unwrap();
    assert!(screen(&terminal).contains("fresh"));
}

#[test]
fn approval_review_scrolls_to_end_without_moving_background() {
    let mut model = test_model(UiMode::Workspace);
    model.update(Message::TogglePalette);
    model.update(Message::ApprovalArrived(
        epicradle_tui::app::PendingApproval {
            turn_id: TurnId::new(),
            call_id: ToolCallId::new(),
            tool_name: "write_file".into(),
            reason: "update".into(),
            risk: RiskLevel::Medium,
            intent: None,
            detail: Some(format!("{}FINAL DETAIL", "long preview\n".repeat(30))),
            suggested_prefix: None,
            access: None,
        },
    ));
    let mut terminal = Terminal::new(TestBackend::new(48, 18)).unwrap();
    terminal.draw(|frame| model.view(frame)).unwrap();
    assert!(!model.palette_open);
    assert!(screen(&terminal).contains("Review"));
    for _ in 0..40 {
        assert_eq!(model.update(Message::ScrollDown), Vec::<Command>::new());
    }
    terminal.draw(|frame| model.view(frame)).unwrap();
    assert!(screen(&terminal).contains("FINAL DETAIL"));
    assert!(model.pending_approval.is_some());
    assert!(model.transcript_state.is_following_last());
}

#[test]
fn checkpoint_and_meter_commands_do_not_submit_turns_or_restore_files() {
    let mut model = test_model(UiMode::Workspace);
    for (input, expected) in [
        ("/meter", Command::SessionMeter),
        (
            "/checkpoint before edits",
            Command::CaptureCheckpoint("before edits".into()),
        ),
        ("/preview 42", Command::PreviewRewind(42)),
        ("/checkpoints", Command::ListCheckpoints),
    ] {
        model.update(Message::Paste(input.into()));
        assert_eq!(model.update(Message::Submit), vec![expected]);
        assert!(!model.is_busy);
    }
    model.update(Message::Paste("/preview".into()));
    assert_eq!(model.update(Message::Submit).len(), 0);
    assert_eq!(model.input, "/preview ");
    model.update(Message::Paste("invalid".into()));
    assert_eq!(model.update(Message::Submit).len(), 0);
    assert!(!model.is_busy);
}

#[test]
fn quit_aliases_take_precedence_over_fuzzy_actions() {
    let mut model = test_model(UiMode::Workspace);
    for alias in ["/exit", "/quit", "/q"] {
        model.update(Message::Paste(alias.into()));
        assert_eq!(model.update(Message::Submit), vec![Command::Quit]);
    }
}

#[test]
fn provider_selection_in_chat_is_scoped_to_one_picker() {
    let mut model = test_model(UiMode::Workspace);
    model.model_name = "ollama/local".into();
    model.update(Message::Paste("/models OpenAI-Responses,xai xai".into()));
    model.update(Message::Submit);
    model.update(Message::ScrollDown);
    assert_eq!(
        model.update(Message::Submit),
        vec![Command::DiscoverModels(vec!["openai".into(), "xai".into()])]
    );
    model.update(Message::ModelsLoaded(vec!["xai/test".into()]));
    assert_eq!(
        model.update(Message::Submit),
        vec![Command::SetRoleModel(
            epicradle_types::AgentClass::Coder,
            "xai/test".into()
        )]
    );
    model.update(Message::Paste("/model".into()));
    model.update(Message::Submit);
    assert_eq!(
        model.update(Message::Submit),
        vec![Command::DiscoverModels(vec![])]
    );
}

#[test]
fn session_model_picker_supports_discovered_and_manual_models() {
    use epicradle_types::AgentClass;
    let mut model = test_model(UiMode::Workspace);
    let mut terminal = Terminal::new(TestBackend::new(88, 26)).unwrap();
    terminal.draw(|f| model.view(f)).unwrap();
    model.update(Message::Paste(
        "/studio lab http://192.168.2.15:1234".into(),
    ));
    assert_eq!(
        model.update(Message::Submit),
        vec![Command::Studio("lab http://192.168.2.15:1234".into())]
    );
    let button = model.hitmap.rect_of(RegionId::OpenModels).unwrap();
    model.update(Message::MouseClick {
        col: button.x,
        row: button.y,
    });
    terminal.draw(|f| model.view(f)).unwrap();
    let text = screen(&terminal);
    assert!(text.contains("Orchestrator") && text.contains("Worker"));
    model.update(Message::ScrollDown);
    assert_eq!(
        model.update(Message::Submit),
        vec![Command::DiscoverModels(vec![])]
    );
    model.update(Message::ModelsLoaded(vec![
        "lmstudio/team/model".into(),
        "lmstudio@lab/team/model".into(),
    ]));
    model.update(Message::InputChar('b'));
    assert_eq!(
        model.update(Message::Submit),
        vec![Command::SetRoleModel(
            AgentClass::Coder,
            "lmstudio@lab/team/model".into()
        )]
    );
    model.update(Message::Paste("/model".into()));
    model.update(Message::Submit);
    assert_eq!(
        model.update(Message::Submit),
        vec![Command::DiscoverModels(vec![])]
    );
    model.update(Message::ModelsLoaded(vec![]));
    model.update(Message::Paste("lmstudio/team/model".into()));
    assert_eq!(
        model.update(Message::Submit),
        vec![Command::SetRoleModel(
            AgentClass::Orchestrator,
            "lmstudio/team/model".into()
        )]
    );
}

#[test]
fn conversation_only_pauses_on_scroll_and_resumes_at_bottom() {
    let mut model = test_model(UiMode::Workspace);
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
    model.update(Message::SystemNotice("short".into()));
    terminal.draw(|f| model.view(f)).unwrap();
    model.update(Message::PageTranscript(false));
    assert!(model.transcript_state.is_following_last());
    model.streaming_text = format!("{}tail", "streaming\n".repeat(60));
    terminal.draw(|f| model.view(f)).unwrap();
    assert!(screen(&terminal).contains("tail"));
    model.update(Message::ToggleEntry(1));
    assert!(model.transcript_state.is_following_last());
    model.update(Message::PageTranscript(false));
    let offset = model.transcript_state.offset();
    model.streaming_text.push_str("\nlatest");
    terminal.draw(|f| model.view(f)).unwrap();
    assert_eq!(model.transcript_state.offset(), offset);
    assert!(!screen(&terminal).contains("latest"));
    let jump = model.hitmap.rect_of(RegionId::FollowLastButton).unwrap();
    model.update(Message::MouseClick {
        col: jump.x,
        row: jump.y,
    });
    terminal.draw(|f| model.view(f)).unwrap();
    assert!(screen(&terminal).contains("latest"));
    model.update(Message::PageTranscript(false));
    model.update(Message::PageTranscript(true));
    assert!(model.transcript_state.is_following_last());
    model.streaming_text.push_str("\nlive");
    terminal.draw(|f| model.view(f)).unwrap();
    assert!(screen(&terminal).contains("live"));
}

#[test]
fn shell_approval_shows_command_once_and_keeps_decisions_visible() {
    let mut model = test_model(UiMode::Workspace);
    let command = "go build ./... && go vet ./... && go test ./... 2>&1 | tail -20";
    model.update(Message::ApprovalArrived(epicradle_tui::app::PendingApproval {
        turn_id: TurnId::new(),
        call_id: ToolCallId::new(),
        tool_name: "shell".into(),
        reason: format!("shell `{command}`"),
        risk: RiskLevel::High,
        intent: Some("Verify the project builds and tests pass".into()),
        detail: Some(format!("Command (timeout 120s):\n{command}\nDetected binaries: go, tail\nRisk signals: output redirection")),
        suggested_prefix: None,
        access: None,
    }));
    let mut terminal = Terminal::new(TestBackend::new(92, 24)).unwrap();
    terminal.draw(|f| model.view(f)).unwrap();
    let text = screen(&terminal);
    assert_eq!(text.matches("go build").count(), 1);
    for label in [
        "Intent",
        "Command (timeout 120s)",
        "Risk signals",
        "[a] Allow this one call",
        "[s] Allow every `shell` call in this chat",
        "[d] Deny",
    ] {
        assert!(text.contains(label), "{text}");
    }
    assert!(!text.contains("[p]"), "no prefix was suggested: {text}");
    let mut narrow = Terminal::new(TestBackend::new(34, 14)).unwrap();
    narrow.draw(|f| model.view(f)).unwrap();
    let text = screen(&narrow);
    for label in [
        "[a] Allow once",
        "[s] Allow all shell",
        "[d] Deny",
        "Review",
    ] {
        assert!(text.contains(label), "{text}");
    }
}

#[test]
fn prompt_rewind_matches_turns_and_clear_starts_fresh_chat() {
    let mut model = test_model(UiMode::Workspace);
    let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
    for (i, text) in ["first change", "missing checkpoint", "last change"]
        .into_iter()
        .enumerate()
    {
        let turn_id = TurnId::new();
        let mut ev = EventEnvelope {
            seq: 1 + 2 * i as u64,
            id: EventId::new(),
            session_id: model.session_id,
            parent_seq: None,
            timestamp: Timestamp::now(),
            kind: EventKind::TurnStarted {
                turn_id,
                user_prompt: text.into(),
                images: vec![],
                refused: None,
            },
        };
        model.update(Message::KernelEvent(Box::new(ev.clone())));
        if i != 1 {
            ev.seq += 1;
            ev.id = EventId::new();
            ev.kind = EventKind::WorkspaceCheckpoint {
                turn_id,
                checkpoint_id: format!("hidden-{i}"),
                label: "pre-turn".into(),
                kind: epicradle_types::CheckpointKind::GitTree {
                    tree_oid: "tree".into(),
                    base_head: None,
                    ref_name: Some("test".into()),
                },
            };
            model.update(Message::KernelEvent(Box::new(ev)));
        }
    }
    terminal.draw(|f| model.view(f)).unwrap();
    let btn = model.hitmap.rect_of(RegionId::ComposerRewind).unwrap();
    model.update(Message::MouseClick {
        col: btn.x,
        row: btn.y,
    });
    terminal.draw(|f| model.view(f)).unwrap();
    let rendered = screen(&terminal);
    assert!(rendered.contains("#5  last change") && rendered.contains("#1  first change"));
    assert!(!rendered.contains("#3  missing checkpoint"));
    model.update(Message::ScrollDown);
    assert_eq!(model.update(Message::Submit), Vec::<Command>::new());
    assert_eq!(
        model.update(Message::Submit),
        vec![Command::RewindPrompt(1, "first change".into())]
    );
    terminal.draw(|f| model.view(f)).unwrap();
    let btn = model.hitmap.rect_of(RegionId::ComposerClear).unwrap();
    assert_eq!(
        model.update(Message::MouseClick {
            col: btn.x,
            row: btn.y
        }),
        vec![Command::CreateNewSession]
    );
    model.switch_session(SessionId::new(), vec![]);
    model.update(Message::Paste("/rewind".into()));
    model.update(Message::Submit);
    terminal.draw(|f| model.view(f)).unwrap();
    assert!(screen(&terminal).contains("No matching prompts"));
}

#[test]
fn copy_answer_and_drag_preserve_original_unicode_and_newlines() {
    use epicradle_tui::app::{TranscriptEntry, TranscriptKind};
    let mut model = test_model(UiMode::Workspace);
    let text = "a界e\u{301}z\nsecond";
    model.entries.push(TranscriptEntry {
        title: "Assistant".into(),
        kind: TranscriptKind::Assistant,
        body: text.into(),
        flushed_to_scrollback: false,
    });
    let mut terminal = Terminal::new(TestBackend::new(110, 32)).unwrap();
    terminal.draw(|f| model.view(f)).unwrap();
    let copy = model.hitmap.rect_of(RegionId::CopyAnswer(1)).unwrap();
    assert_eq!(
        model.update(Message::MouseClick {
            col: copy.x,
            row: copy.y
        }),
        vec![Command::CopyText(text.into())]
    );
    assert_eq!(
        model.update(Message::CopyLatest),
        vec![Command::CopyText(text.into())]
    );
    let first = model.hitmap.rect_of(RegionId::AnswerText(1, 0, 8)).unwrap();
    model.update(Message::MouseClick {
        col: first.x + 2,
        row: first.y,
    });
    model.update(Message::MouseDrag {
        col: first.x + 2,
        row: first.y + 1,
    });
    terminal.draw(|f| model.view(f)).unwrap();
    assert_eq!(
        model.update(Message::MouseUp),
        vec![Command::CopyText("界e\u{301}z\nsec".into())]
    );
    model.update(Message::MouseClick {
        col: first.x + 3,
        row: first.y,
    });
    model.update(Message::MouseDrag {
        col: first.x + 1,
        row: first.y,
    });
    assert_eq!(
        model.update(Message::MouseUp),
        vec![Command::CopyText("界e\u{301}".into())]
    );
}

#[test]
fn prompt_navigation_searches_and_wraps_without_touching_draft() {
    let mut model = test_model(UiMode::Workspace);
    for idx in 1..=3 {
        model.update(Message::KernelEvent(Box::new(EventEnvelope {
            seq: idx,
            id: EventId::new(),
            session_id: model.session_id,
            parent_seq: None,
            timestamp: Timestamp::now(),
            kind: EventKind::TurnStarted {
                turn_id: TurnId::new(),
                user_prompt: format!("Request {idx}{}", "\ncontext".repeat(36)),
                images: vec![],
                refused: None,
            },
        })));
    }
    let mut terminal = Terminal::new(TestBackend::new(140, 30)).unwrap();
    model.update(Message::Paste("draft".into()));
    terminal.draw(|f| model.view(f)).unwrap();
    let btn = model.hitmap.rect_of(RegionId::Prompts).unwrap();
    model.update(Message::MouseClick {
        col: btn.x,
        row: btn.y,
    });
    model.update(Message::InputChar('2'));
    model.update(Message::Submit);
    for expected in [2, 3, 1] {
        terminal.draw(|f| model.view(f)).unwrap();
        assert!(screen(&terminal).contains(&format!("Request {expected}")));
        assert_eq!(model.input, "draft");
        model.update(Message::CyclePrompt(true));
    }
}

#[test]
fn worker_link_opens_swarm_without_switching_or_cancelling_parent() {
    let mut model = test_model(UiMode::Workspace);
    let parent = model.session_id;
    let child = SessionId::new();
    model.update(Message::KernelEvent(Box::new(EventEnvelope {
        seq: 1,
        id: EventId::new(),
        session_id: parent,
        parent_seq: None,
        timestamp: Timestamp::now(),
        kind: EventKind::SubagentStarted {
            child_session_id: child,
            role: "lite".into(),
            task: "Check imports".into(),
        },
    })));
    let mut terminal = Terminal::new(TestBackend::new(150, 40)).unwrap();
    terminal.draw(|f| model.view(f)).unwrap();
    let link = model
        .hitmap
        .rect_of(RegionId::InspectWorker(child))
        .unwrap();
    assert_eq!(
        model.update(Message::MouseClick {
            col: link.x,
            row: link.y
        }),
        Vec::<Command>::new()
    );
    assert_eq!(model.inspector_tab, InspectorTab::Swarm);
    assert_eq!(model.session_id, parent);
    terminal.draw(|f| model.view(f)).unwrap();
    assert!(format!("{:?}", terminal.backend()).contains("Loading worker activity"));
}

#[test]
fn user_prompts_have_a_badge_and_continuous_gutter_in_every_theme() {
    let mut model = test_model(UiMode::Workspace);
    model.update(Message::KernelEvent(Box::new(EventEnvelope {
        seq: 1,
        id: EventId::new(),
        session_id: model.session_id,
        parent_seq: None,
        timestamp: Timestamp::now(),
        kind: EventKind::TurnStarted {
            turn_id: TurnId::new(),
            user_prompt: "First line\nSecond line".into(),
            images: vec![],
            refused: None,
        },
    })));
    let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
    for _ in 0..3 {
        terminal.draw(|f| model.view(f)).unwrap();
        let cells = terminal.backend().buffer().content();
        assert_eq!(
            cells
                .iter()
                .filter(|c| c.symbol() == "▌"
                    && c.fg == model.theme.accent
                    && c.bg == model.theme.chip_bg)
                .count(),
            2
        );
        assert!(cells.iter().any(|c| c.symbol() == "Y"
            && c.bg == model.theme.accent
            && c.fg == model.theme.canvas));
        model.update(Message::CycleTheme);
    }
}

#[test]
fn mermaid_browses_replayed_workers_and_messages_without_starting_a_swarm() {
    let mut model = test_model(UiMode::Workspace);
    let child = SessionId::new();
    let mut terminal = Terminal::new(TestBackend::new(138, 40)).unwrap();
    let events = [
        EventKind::SubagentStarted {
            child_session_id: child,
            role: "lite".into(),
            task: "Map callers".into(),
        },
        EventKind::TurnStarted {
            turn_id: TurnId::new(),
            user_prompt: "```mermaid\nflowchart TD\nA --> B\n```".into(),
            images: vec![],
            refused: None,
        },
    ];
    model.replay_history(
        events
            .into_iter()
            .enumerate()
            .map(|(i, kind)| EventEnvelope {
                seq: i as u64 + 1,
                id: EventId::new(),
                session_id: model.session_id,
                parent_seq: None,
                timestamp: Timestamp::now(),
                kind,
            })
            .collect(),
    );
    let original = model.entries.clone();
    model.update(Message::ExportSwarmMermaid);
    terminal.draw(|f| model.view(f)).unwrap();
    assert!(
        model
            .hitmap
            .rect_of(RegionId::InspectWorker(child))
            .is_some()
    );
    let next = model.hitmap.rect_of(RegionId::CycleDiagram(true)).unwrap();
    model.update(Message::MouseClick {
        col: next.x,
        row: next.y,
    });
    terminal.draw(|f| model.view(f)).unwrap();
    let copy = model.hitmap.rect_of(RegionId::CopyDiagram).unwrap();
    assert_eq!(
        model.update(Message::MouseClick {
            col: copy.x,
            row: copy.y
        }),
        vec![Command::CopyText("flowchart TD\nA --> B".into())]
    );
    model.update(Message::CursorRight);
    assert!(
        matches!(&model.update(Message::MouseClick{col:copy.x,row:copy.y})[..],[Command::CopyText(text)] if text.contains("Map callers"))
    );
    assert_eq!(model.entries, original);
    assert!(model.swarm_dag.is_none());
    model.switch_session(SessionId::new(), vec![]);
    model.update(Message::ExportSwarmMermaid);
    terminal.draw(|f| model.view(f)).unwrap();
    assert!(model.hitmap.rect_of(RegionId::CopyDiagram).is_none());
}

#[test]
fn copy_tool_inputs_and_results_and_fold_only_identical_polls() {
    let mut model = test_model(UiMode::Workspace);
    let turn_id = TurnId::new();
    let mut seq = 0;
    for text in ["waiting", "waiting", "complete"] {
        let call_id = ToolCallId::new();
        for kind in [
            EventKind::ToolCallRequested {
                turn_id,
                call: epicradle_types::ToolCall::new(
                    call_id,
                    "session_read",
                    serde_json::json!({"wait_ms":30000}),
                ),
            },
            EventKind::ToolCallCompleted {
                turn_id,
                call_id,
                tool_name: "session_read".into(),
                output: ToolOutput {
                    content: text.into(),
                    is_error: false,
                    trust: TrustLevel::WorkspaceData,
                    diff: None,
                    images: vec![],
                },
                duration_ms: 77,
                full_output: None,
            },
        ] {
            seq += 1;
            model.update(Message::KernelEvent(Box::new(EventEnvelope {
                seq,
                id: EventId::new(),
                session_id: model.session_id,
                parent_seq: None,
                timestamp: Timestamp::now(),
                kind,
            })));
        }
    }
    assert_eq!(model.events.len(), 6);
    assert_eq!(model.entries.len(), 3);
    assert!(model.entries[1].title.contains("×2"));
    let mut terminal = Terminal::new(TestBackend::new(125, 32)).unwrap();
    terminal.draw(|f| model.view(f)).unwrap();
    assert!(screen(&terminal).contains("3 polls"));
    assert!(model.hitmap.rect_of(RegionId::CopyToolCall(2)).is_none());
    for id in [RegionId::ToolGroup(1), RegionId::TranscriptEntry(2)] {
        let pos = model.hitmap.rect_of(id).unwrap();
        model.update(Message::MouseClick {
            col: pos.x,
            row: pos.y,
        });
        terminal.draw(|f| model.view(f)).unwrap();
    }
    assert!(screen(&terminal).contains("×2"));
    for (region, expected) in [
        (RegionId::CopyToolCall(2), "30000"),
        (RegionId::CopyToolOutput(2), "complete"),
        (RegionId::CopyAnswer(2), "Output [ok"),
    ] {
        let pos = model.hitmap.rect_of(region).unwrap();
        assert!(
            matches!(&model.update(Message::MouseClick{col:pos.x,row:pos.y})[..],[Command::CopyText(text)] if text.contains(expected))
        );
    }
    model.update(Message::EmitBriefing);
    model.update(Message::EmitBriefing);
    assert_eq!(model.entries.len(), 4);
}

#[test]
fn fresh_chat_recalls_multiline_history_without_sending_or_losing_draft() {
    let mut model = test_model(UiMode::Workspace);
    model.prompt_history = vec!["older".into(), "two\nlines".into()];
    model.update(Message::Paste("draft".into()));
    // A recalled prompt of two lines leaves the cursor on its last row. Up moves through its
    // rows first and only from the first row reaches back to an earlier prompt.
    for (msg, expected) in [
        (Message::ScrollUp, "two\nlines"),
        (Message::ScrollUp, "two\nlines"),
        (Message::ScrollUp, "older"),
        (Message::ScrollDown, "two\nlines"),
        (Message::ScrollDown, "draft"),
    ] {
        model.update(msg);
        assert_eq!(model.input, expected);
    }
    assert_eq!(model.entries.len(), 1);
    model.input = "/resume".into();
    model.cursor_byte = model.input.len();
    assert_eq!(
        model.update(Message::Submit),
        vec![Command::LoadSessionsList]
    );
}

#[test]
fn approval_keys_ignore_typing_that_lands_as_the_prompt_opens() {
    let mut model = test_model(UiMode::Workspace);
    model.update(Message::ApprovalArrived(
        epicradle_tui::app::PendingApproval {
            turn_id: TurnId::new(),
            call_id: ToolCallId::new(),
            tool_name: "shell".into(),
            reason: "shell `rm -rf build`".into(),
            risk: RiskLevel::High,
            intent: None,
            detail: None,
            suggested_prefix: None,
            access: None,
        },
    ));
    // The user was mid-word in the composer when the prompt appeared.
    let cmds = model.update(Message::InputChar('s'));
    assert!(cmds.is_empty(), "{cmds:?}");
    assert!(model.pending_approval.is_some());

    std::thread::sleep(std::time::Duration::from_millis(450));
    let cmds = model.update(Message::InputChar('d'));
    assert_eq!(cmds, vec![Command::SendApproval(ApprovalDecision::Deny)]);
}

fn model_with_open_approval() -> Model {
    let mut model = test_model(UiMode::Workspace);
    model.update(Message::ApprovalArrived(
        epicradle_tui::app::PendingApproval {
            turn_id: TurnId::new(),
            call_id: ToolCallId::new(),
            tool_name: "shell".into(),
            reason: "shell `rm -rf build`".into(),
            risk: RiskLevel::High,
            intent: None,
            detail: None,
            suggested_prefix: None,
            access: None,
        },
    ));
    std::thread::sleep(std::time::Duration::from_millis(450));
    model
}

#[test]
fn r_opens_a_reason_line_and_enter_denies_with_what_was_typed() {
    let mut model = model_with_open_approval();
    let cmds = model.update(Message::InputChar('r'));
    assert!(cmds.is_empty(), "{cmds:?}");
    assert_eq!(model.denial_note.as_deref(), Some(""));
    // Keys that answer an approval are text while a reason is typed.
    for ch in "ad ok".chars() {
        let cmds = model.update(Message::InputChar(ch));
        assert!(cmds.is_empty(), "{cmds:?}");
    }
    model.update(Message::InputBackspace);
    model.update(Message::Paste("k\nnow".into()));
    assert_eq!(model.denial_note.as_deref(), Some("ad ok now"));
    assert!(model.pending_approval.is_some(), "nothing is answered yet");
    let cmds = model.update(Message::Submit);
    assert_eq!(cmds, vec![Command::SendDenial("ad ok now".into())]);
    assert!(model.pending_approval.is_none());
    assert!(model.denial_note.is_none());
}

#[test]
fn esc_in_the_reason_line_goes_back_to_the_choices() {
    let mut model = model_with_open_approval();
    model.update(Message::InputChar('r'));
    model.update(Message::InputChar('x'));
    let cmds = model.update(Message::CancelOrDismiss);
    assert!(cmds.is_empty(), "{cmds:?}");
    assert!(model.denial_note.is_none());
    assert!(model.pending_approval.is_some(), "Esc must not deny here");
    // The choices work again.
    let cmds = model.update(Message::InputChar('a'));
    assert_eq!(
        cmds,
        vec![Command::SendApproval(ApprovalDecision::AllowOnce)]
    );
}

#[test]
fn an_empty_reason_is_a_plain_denial() {
    let mut model = model_with_open_approval();
    model.update(Message::InputChar('r'));
    model.update(Message::InputChar(' '));
    let cmds = model.update(Message::Submit);
    assert_eq!(cmds, vec![Command::SendApproval(ApprovalDecision::Deny)]);
}

#[test]
fn a_new_approval_discards_a_half_typed_reason() {
    let mut model = model_with_open_approval();
    model.update(Message::InputChar('r'));
    model.update(Message::InputChar('x'));
    model.update(Message::ApprovalArrived(
        epicradle_tui::app::PendingApproval {
            turn_id: TurnId::new(),
            call_id: ToolCallId::new(),
            tool_name: "write_file".into(),
            reason: "write a.txt".into(),
            risk: RiskLevel::Medium,
            intent: None,
            detail: None,
            suggested_prefix: None,
            access: None,
        },
    ));
    assert!(model.denial_note.is_none());
}

#[test]
fn desktop_notifications_cannot_smuggle_terminal_escapes() {
    use epicradle_tui::TerminalProtocol;
    let mut out = Vec::new();
    TerminalProtocol::notify(&mut out, "approve?\x07\x1b]52;c;ZXZpbA==\x07").unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(text.matches('\x07').count(), 1, "{text:?}");
    assert_eq!(text.matches('\x1b').count(), 1, "{text:?}");
    assert!(text.starts_with("\x1b]9;approve?"));
}

#[test]
fn voice_dictation_is_editable_and_cancel_discards_late_results() {
    for mode in [UiMode::Workspace, UiMode::Raw] {
        let mut model = test_model(mode);
        let key = make_key(KeyCode::Char('v'), Modifiers::CONTROL);
        let toggle = map_terminal_event(&key, mode).unwrap();
        voice_setting(&mut model, "polish on");
        model.update(Message::Paste("α β".into()));
        model.update(Message::CursorLeft);
        assert_eq!(model.update(toggle.clone()), vec![Command::Record]);
        assert_eq!(model.update(toggle.clone()), vec![Command::FinishRecording]);
        let commands = model.update(Message::VoiceResult(Ok(Some(("xyz".into(), true)))));
        assert!(
            !commands
                .iter()
                .any(|cmd| matches!(cmd, Command::SubmitPrompt(_)))
        );
        assert_eq!(model.input, "α xyz β");
        assert!(model.status_line.contains("original"));
        model.update(toggle);
        assert_eq!(
            model.update(Message::CancelOrDismiss),
            vec![Command::CancelVoice]
        );
        model.update(Message::VoiceResult(Ok(Some(("late".into(), false)))));
        assert_eq!(model.input, "α xyz β");
    }
}

#[test]
fn voice_settings_validate_and_only_speak_successful_final_text_once() {
    let mut model = test_model(UiMode::Workspace);
    for cmd in [
        "/voice speed 1.2",
        "/voice speed NaN",
        "/voice language fr",
        "/voice polish on",
        "/voice tts on",
        "/voice status",
    ] {
        model.update(Message::Paste(cmd.into()));
        let out = model.update(Message::Submit);
        assert!(!out.iter().any(|c| matches!(c, Command::SubmitPrompt(_))));
    }
    let help = &model.entries.last().unwrap().body;
    for value in ["(1.2)", "(fr)", "polish on|off (on)", "tts on|off (on)"] {
        assert!(help.contains(value), "{help}");
    }
    let session_id = model.session_id;
    let event = |seq, kind| EventEnvelope {
        seq,
        id: EventId::new(),
        session_id,
        parent_seq: None,
        timestamp: Timestamp::now(),
        kind,
    };
    let mut seq = 0;
    for finish_reason in [FinishReason::Cancelled, FinishReason::Stop] {
        let turn_id = TurnId::new();
        for text in ["progress", "final answer"] {
            seq += 1;
            let cmds = model.update(Message::KernelEvent(Box::new(event(
                seq,
                EventKind::AssistantMessage {
                    turn_id,
                    message: ChatMessage::text(Role::Assistant, TrustLevel::TrustedSystem, text),
                    usage: UsageMetrics::default(),
                },
            ))));
            assert!(!cmds.iter().any(|c| matches!(c, Command::Speak(_))));
        }
        seq += 1;
        let completed = event(
            seq,
            EventKind::TurnCompleted {
                turn_id,
                finish_reason,
            },
        );
        let cmds = model.update(Message::KernelEvent(Box::new(completed.clone())));
        assert_eq!(
            cmds.contains(&Command::Speak("final answer".into())),
            finish_reason == FinishReason::Stop
        );
        assert!(
            !model
                .update(Message::TurnFinished(finish_reason))
                .iter()
                .any(|c| matches!(c, Command::Speak(_)))
        );
    }
    model.update(Message::Paste("/voice tts off".into()));
    assert!(
        model
            .update(Message::Submit)
            .contains(&Command::CancelVoice)
    );
}

fn voice_setting(model: &mut Model, setting: &str) {
    model.update(Message::Paste(format!("/voice {setting}")));
    let cmds = model.update(Message::Submit);
    assert!(!cmds.iter().any(|c| matches!(c, Command::SubmitPrompt(_))));
}

#[test]
fn disabled_polish_ignores_late_fallback_notice_and_keeps_text_for_review() {
    let mut m = test_model(UiMode::Workspace);
    voice_setting(&mut m, "send on");
    voice_setting(&mut m, "tts on");
    m.update(Message::Dictate);
    m.update(Message::Dictate);
    let history = m.entries.len();
    m.update(Message::VoicePolishing("late".into()));
    let cmds = m.update(Message::VoiceResult(Ok(Some(("original".into(), true)))));
    assert_eq!(m.entries.len(), history);
    assert_eq!(m.input, "original");
    assert_eq!(m.status_line, "Review dictation · Enter sends");
    assert!(!cmds.iter().any(|c| matches!(c, Command::SubmitPrompt(_))));
}

#[test]
fn voice_space_and_send_are_independent_of_polish() {
    for polish in ["on", "off"] {
        for send in ["on", "off"] {
            let mut m = test_model(UiMode::Workspace);
            voice_setting(&mut m, "key space");
            voice_setting(&mut m, &format!("polish {polish}"));
            voice_setting(&mut m, &format!("send {send}"));
            assert_eq!(m.update(Message::InputChar(' ')), vec![Command::Record]);
            assert_eq!(
                m.update(Message::InputChar(' ')),
                vec![Command::FinishRecording]
            );
            let cmds = m.update(Message::VoiceResult(Ok(Some((
                "Let's do xyz.".into(),
                false,
            )))));
            assert_eq!(
                cmds.contains(&Command::SubmitPrompt("Let's do xyz.".into())),
                send == "on"
            );
            if send == "off" {
                m.update(Message::InputChar(' '));
                assert_eq!(m.input, "Let's do xyz. ");
            } else {
                assert_eq!(m.input, "");
            }
        }
    }
}

#[test]
fn voice_send_leaves_commands_fallback_timeout_and_edits_for_review() {
    for (text, fallback, stop, edit) in [
        ("/quit", false, true, ""),
        ("unpolished", true, true, ""),
        ("timeout", false, false, ""),
        ("voice", false, true, "draft"),
    ] {
        let mut m = test_model(UiMode::Raw);
        voice_setting(&mut m, "send on");
        m.update(Message::Dictate);
        if stop {
            m.update(Message::Dictate);
        }
        if !edit.is_empty() {
            m.update(Message::Paste(edit.into()));
        }
        let cmds = m.update(Message::VoiceResult(Ok(Some((text.into(), fallback)))));
        assert!(!cmds.iter().any(|cmd| matches!(
            cmd,
            Command::SubmitPrompt(_) | Command::Quit | Command::QueueMessage { .. }
        )));
        assert!(m.input.starts_with(edit) && m.input.ends_with(text));
    }
}

#[test]
fn voice_previews_are_transient_in_both_views_and_never_submit() {
    for mode in [UiMode::Workspace, UiMode::Raw] {
        let mut m = test_model(mode);
        voice_setting(&mut m, "send on");
        voice_setting(&mut m, "polish on");
        let mut terminal = Terminal::new(TestBackend::new(110, 26)).unwrap();
        let history = m.entries.len();
        m.update(Message::Dictate);
        for draft in ["oldphrase", "livephrase"] {
            assert_eq!(m.update(Message::VoicePreview(draft.into())), vec![]);
        }
        terminal.draw(|frame| m.view(frame)).unwrap();
        let screen = format!("{:?}", terminal.backend().buffer());
        assert!(
            screen.contains("livephrase") && !screen.contains("oldphrase"),
            "{screen}"
        );
        assert_eq!(m.input, "");
        assert_eq!(m.entries.len(), history);
        m.update(Message::Dictate);
        m.update(Message::VoicePolishing("correctedphrase".into()));
        terminal.draw(|frame| m.view(frame)).unwrap();
        let screen = format!("{:?}", terminal.backend().buffer());
        assert!(
            screen.contains("correctedphrase") && screen.contains("Polishing"),
            "{screen}"
        );
        m.update(Message::CancelOrDismiss);
        m.update(Message::VoicePreview("latephrase".into()));
        terminal.draw(|frame| m.view(frame)).unwrap();
        let screen = format!("{:?}", terminal.backend().buffer());
        assert!(!screen.contains("latephrase") && !screen.contains("correctedphrase"));
        assert_eq!(m.input, "");
    }
}

#[test]
fn voice_modal_loads_metadata_changes_settings_and_saves_without_sending() {
    let mut m = test_model(UiMode::Workspace);
    let mut term = Terminal::new(TestBackend::new(105, 32)).unwrap();
    let mut render = |m: &mut Model| {
        term.draw(|frame| m.view(frame)).unwrap();
        format!("{:?}", term.backend().buffer())
    };
    m.update(Message::Paste("/voice".into()));
    let commands = m.update(Message::Submit);
    assert!(commands.contains(&Command::DiscoverVoice));
    assert!(commands.contains(&Command::LoadVoice(false)));
    assert!(commands.contains(&Command::LoadVoice(true)));
    let initial = render(&mut m);
    assert!(
        initial.contains("Loading model")
            && initial
                .lines()
                .any(|row| row.contains("Polish with Lite") && row.contains("Off"))
            && initial.contains("Save as global defaults"),
        "{initial}"
    );
    m.update(Message::VoiceLoaded(
        false,
        "nano".into(),
        Ok(("cohere".into(), vec!["fr".into(), "en".into()])),
    ));
    m.update(Message::VoiceLoaded(
        true,
        "auto".into(),
        Ok(("kokoro".into(), vec!["af_heart".into(), "bf_emma".into()])),
    ));
    for name in ["polish", "pauses", "speaker"] {
        m.update(Message::Paste(name.into()));
        m.update(Message::Submit);
        if name != "speaker" {
            for _ in name.chars() {
                m.update(Message::InputBackspace);
            }
        }
    }
    assert!(render(&mut m).contains("bf_emma"));
    m.update(Message::Paste("emma".into()));
    m.update(Message::Submit);
    let updated = render(&mut m);
    assert!(
        updated.contains("bf_emma") && !updated.contains("Loading model"),
        "{updated}"
    );
    m.update(Message::Paste("save".into()));
    assert_eq!(m.update(Message::Submit), vec![Command::SaveVoice]);
    assert!(!m.palette_open);
    voice_setting(&mut m, "status");
    let info = &m.entries.last().unwrap().body;
    assert!(
        info.contains("polish on|off (on)")
            && info.contains("pauses on|off (on)")
            && info.contains("bf_emma"),
        "{info}"
    );
}

#[test]
fn model_picker_routes_speech_selections_locally_and_ignores_late_loads() {
    let mut m = test_model(UiMode::Workspace);
    let mut term = Terminal::new(TestBackend::new(105, 32)).unwrap();
    m.update(Message::Paste("/model".into()));
    m.update(Message::Submit);
    for (query, tts, checkpoint) in [
        ("stt", false, "example/transcribe"),
        ("tts", true, "example/kokoro"),
    ] {
        m.update(Message::Paste(query.into()));
        assert_eq!(m.update(Message::Submit), vec![Command::DiscoverVoice]);
        m.update(Message::VoiceCatalog(
            vec!["example/transcribe".into()],
            vec!["example/kokoro".into()],
        ));
        m.update(Message::Paste("example".into()));
        assert_eq!(m.update(Message::Submit), vec![Command::LoadVoice(tts)]);
        m.update(Message::VoiceLoaded(
            tts,
            "auto".into(),
            Err("stale".into()),
        ));
        term.draw(|frame| m.view(frame)).unwrap();
        let view = format!("{:?}", term.backend().buffer());
        assert!(
            view.contains(checkpoint) && !view.contains("stale"),
            "{view}"
        );
        m.update(Message::VoiceLoaded(
            tts,
            checkpoint.into(),
            Ok((checkpoint.into(), vec![])),
        ));
    }
    m.update(Message::CancelOrDismiss);
    assert!(!m.palette_open);
}

#[test]
fn think_aloud_reads_visible_updates_only_and_yields_to_final_summary() {
    use epicradle_types::{ContentBlock, ToolCall};
    let mut m = test_model(UiMode::Workspace);
    let session_id = m.session_id;
    let turn_id = TurnId::new();
    let event = |seq, kind| EventEnvelope {
        seq,
        id: EventId::new(),
        session_id,
        parent_seq: None,
        timestamp: Timestamp::now(),
        kind,
    };
    let assistant = |seq, text, progress| {
        let mut message = ChatMessage::text(Role::Assistant, TrustLevel::TrustedSystem, text);
        if progress {
            message.content.push(ContentBlock::Thinking {
                text: "trace".into(),
            });
            message.content.push(ContentBlock::ToolUse {
                call: ToolCall::new(
                    ToolCallId::new(),
                    "example",
                    serde_json::json!({"arg": "hidden"}),
                ),
            });
        }
        event(
            seq,
            EventKind::AssistantMessage {
                turn_id,
                message,
                usage: UsageMetrics::default(),
            },
        )
    };
    let update = |seq| assistant(seq, "Checking the build.", true);
    let deliver = |m: &mut Model, ev| m.update(Message::KernelEvent(Box::new(ev)));
    voice_setting(&mut m, "tts on");
    assert!(
        !deliver(&mut m, update(1))
            .iter()
            .any(|c| matches!(c, Command::SpeakProgress(_)))
    );
    let mut term = Terminal::new(TestBackend::new(110, 32)).unwrap();
    term.draw(|f| m.view(f)).unwrap();
    let chip = m.hitmap.rect_of(RegionId::OpenVoice).unwrap();
    m.update(Message::MouseClick {
        col: chip.x,
        row: chip.y,
    });
    assert!(m.palette_open);
    m.update(Message::Paste("think".into()));
    m.update(Message::Submit);
    m.update(Message::CancelOrDismiss);
    m.replay_history(vec![update(2)]);
    let progress = Command::SpeakProgress("Checking the build.".into());
    assert!(deliver(&mut m, update(3)).contains(&progress));
    assert!(!deliver(&mut m, update(4)).contains(&progress));
    deliver(&mut m, assistant(5, "Build succeeded.", false));
    let cmds = deliver(
        &mut m,
        event(
            6,
            EventKind::TurnCompleted {
                turn_id,
                finish_reason: FinishReason::Stop,
            },
        ),
    );
    assert!(cmds.contains(&Command::CancelVoice));
    assert!(cmds.contains(&Command::Speak("Build succeeded.".into())));
    m.update(Message::VoicePreview("Build passed.".into()));
    term.draw(|f| m.view(f)).unwrap();
    let frame = format!("{:?}", term.backend().buffer());
    assert!(
        frame.contains("Build passed.") && frame.contains("Speaking summary"),
        "{frame}"
    );
    m.update(Message::VoiceResult(Ok(None)));
    term.draw(|f| m.view(f)).unwrap();
    assert!(!format!("{:?}", term.backend().buffer()).contains("Build passed."));
    voice_setting(&mut m, "tts off");
    assert!(deliver(&mut m, update(7)).contains(&progress));
    m.update(Message::Paste("/voice think off".into()));
    assert!(m.update(Message::Submit).contains(&Command::CancelVoice));
}

#[test]
fn speaker_sample_runs_without_enabling_summaries() {
    let mut m = test_model(UiMode::Workspace);
    m.update(Message::Paste("/voice".into()));
    m.update(Message::Submit);
    m.update(Message::Paste("test speaker".into()));
    assert_eq!(
        m.update(Message::Submit),
        vec![Command::SpeakProgress(
            "epiCradle speech is working.".into()
        )]
    );
    assert!(!m.palette_open);
    assert_eq!(
        m.update(Message::CancelOrDismiss),
        vec![Command::CancelVoice]
    );
    voice_setting(&mut m, "status");
    assert!(m.entries.last().unwrap().body.contains("tts on|off (off)"));
}

#[test]
fn voice_worker_stop_and_background_switch_are_distinct() {
    let mut m = test_model(UiMode::Workspace);
    for cmd in [
        "/voice stop",
        "/voice background off",
        "/voice background on",
    ] {
        m.update(Message::Paste(cmd.into()));
        let effects = m.update(Message::Submit);
        assert_eq!(
            effects.contains(&Command::StartVoiceService),
            cmd.ends_with(" on")
        );
        assert_eq!(
            effects.contains(&Command::StopVoiceService),
            !cmd.ends_with(" on")
        );
    }
    m.update(Message::Paste("/voice".into()));
    m.update(Message::Submit);
    m.update(Message::Paste("stop".into()));
    assert_eq!(m.update(Message::Submit), vec![Command::StopVoiceService]);
    assert!(!m.palette_open);
    m.update(Message::Paste("/voice".into()));
    assert_eq!(m.update(Message::Submit), vec![Command::DiscoverVoice]);
    m.update(Message::Paste("background".into()));
    assert_eq!(m.update(Message::Submit), vec![Command::StopVoiceService]);
    assert!(m.palette_open);
}

#[test]
fn voice_timing_picker_validates_frame_boundaries_and_preserves_zero_pauses() {
    let mut m = test_model(UiMode::Workspace);
    voice_setting(&mut m, "timing");
    for (name, value) in [
        ("end after", "750"),
        ("prepare after", "741"),
        ("sentence pause", "0"),
        ("paragraph pause", "525"),
    ] {
        m.update(Message::Paste(name.into()));
        m.update(Message::Submit);
        m.update(Message::Paste(value.into()));
        m.update(Message::Submit);
        if value == "741" {
            // Both 741 and 750 round up to the same confirmation frame.
            m.update(Message::CancelOrDismiss);
        }
    }
    m.update(Message::Paste("ssml".into()));
    m.update(Message::Submit);
    m.update(Message::CancelOrDismiss);
    assert!(m.palette_open);
    m.update(Message::CancelOrDismiss);
    voice_setting(&mut m, "status");
    let info = &m.entries.last().unwrap().body;
    for (label, value) in [
        ("End after", "750"),
        ("Prepare after", "240"),
        ("Sentence pause", "0"),
        ("Paragraph pause", "525"),
        ("SSML", "On"),
    ] {
        assert!(
            info.lines()
                .any(|l| l.starts_with(label) && l.ends_with(value)),
            "{info}"
        );
    }
}

#[test]
fn voice_denial_reason_requires_explicit_confirmation() {
    let mut m = test_model(UiMode::Workspace);
    voice_setting(&mut m, "key space");
    voice_setting(&mut m, "send on");
    m.pending_approval = model_with_open_approval().pending_approval;
    assert_eq!(m.update(Message::Dictate), Vec::<Command>::new());
    m.update(Message::BeginDenialReason);
    assert_eq!(m.update(Message::InputChar(' ')), vec![Command::Record]);
    assert_eq!(
        m.update(Message::InputChar(' ')),
        vec![Command::FinishRecording]
    );
    assert_eq!(
        m.update(Message::VoiceResult(Ok(Some((
            "allow\nonly reads".into(),
            false
        ))))),
        Vec::<Command>::new()
    );
    assert_eq!(m.denial_note.as_deref(), Some("allow only reads"));
    assert!(m.pending_approval.is_some());
    assert_eq!(m.input, "");
    assert_eq!(
        m.update(Message::Submit),
        vec![Command::SendDenial("allow only reads".into())]
    );
}

#[test]
fn code_wheel_tracks_the_pointer_and_preserves_chat_focus() {
    use epicradle_codeintel::{RankedFile, SymbolInfo, SymbolKind};
    use epicradle_tui::PaneId;
    let mut m = test_model(UiMode::Workspace);
    let file = RankedFile {
        path: "a.rs".into(),
        language: "rust".into(),
        rank: 1.0,
        symbols: (1..=60)
            .map(|line| SymbolInfo {
                line,
                kind: SymbolKind::Function,
                name: format!("step{line}"),
                signature: format!("\tfn step{line}()"),
                is_public: true,
            })
            .collect(),
    };
    m.repo_map.ranked_files = vec![
        file.clone(),
        RankedFile {
            path: "b.rs".into(),
            ..file
        },
    ];
    m.update(Message::SelectInspectorTab(InspectorTab::CodeIntel));
    m.update(Message::FocusPane(PaneId::Composer));
    let mut terminal = Terminal::new(TestBackend::new(132, 32)).unwrap();
    terminal.draw(|f| m.view(f)).unwrap();
    let detail = m.hitmap.rect_of(RegionId::CodeDetail).unwrap();
    let wheel = Message::MouseScroll {
        col: detail.x + 2,
        row: detail.y + 2,
        down: true,
    };
    assert!(screen(&terminal).contains("fn step1()"));
    m.update(wheel.clone());
    terminal.draw(|f| m.view(f)).unwrap();
    assert_eq!(m.active_pane, PaneId::Composer);
    assert_eq!(m.selected_map_file, 0);
    assert!(!screen(&terminal).contains("fn step1()"));
    for _ in 0..60 {
        m.update(wheel.clone());
    }
    terminal.draw(|f| m.view(f)).unwrap();
    assert!(screen(&terminal).contains("MCP Pack Router"));
    let list = m.hitmap.rect_of(RegionId::RepoMapRow(0)).unwrap();
    m.update(Message::MouseScroll {
        col: list.x,
        row: list.y,
        down: true,
    });
    assert_eq!(m.selected_map_file, 1);
    assert_eq!(m.inspector_scroll, 0);
}

#[test]
fn markdown_blocks_keep_source_bytes_and_open_an_independent_reader() {
    use epicradle_tui::app::{TranscriptEntry, TranscriptKind};
    let mut m = test_model(UiMode::Workspace);
    let code = "fn main() {\n\tlet 界 = 12;\n\t\t// nested\n}\n";
    let body = format!("# Build\n- [x] **Done** with `cargo`\n\n```rust\n{code}```\n\nEnd");
    m.entries.push(TranscriptEntry {
        kind: TranscriptKind::Assistant,
        title: "Assistant".into(),
        body: body.clone(),
        flushed_to_scrollback: false,
    });
    let mut terminal = Terminal::new(TestBackend::new(132, 36)).unwrap();
    terminal.draw(|f| m.view(f)).unwrap();
    let text = screen(&terminal);
    assert!(text.contains("• [✓]"), "{text}");
    assert!(text.contains("        // nested"));
    let start = body.find("\tlet").unwrap();
    let rect = m
        .hitmap
        .rect_of(RegionId::AnswerText(
            1,
            start,
            start + "\tlet 界 = 12;".len(),
        ))
        .unwrap();
    assert_eq!(
        terminal.backend().buffer()[(rect.x + 4, rect.y)].symbol(),
        "l"
    );
    assert_eq!(
        terminal.backend().buffer()[(rect.x + 4, rect.y)].fg,
        m.theme.accent
    );
    m.update(Message::MouseClick {
        col: rect.x + 2,
        row: rect.y,
    });
    m.update(Message::MouseDrag {
        col: rect.x + 6,
        row: rect.y,
    });
    assert_eq!(
        m.update(Message::MouseUp),
        vec![Command::CopyText("\tlet".into())]
    );
    let click = |m: &mut Model, id| {
        let r = m.hitmap.rect_of(id).unwrap();
        m.update(Message::MouseClick { col: r.x, row: r.y })
    };
    assert_eq!(
        click(&mut m, RegionId::CopyCode(1, 0)),
        vec![Command::CopyText(code.into())]
    );
    click(&mut m, RegionId::ExpandCode(1, 0));
    terminal.draw(|f| m.view(f)).unwrap();
    assert!(screen(&terminal).contains("Code · rust"));
    assert_eq!(
        click(&mut m, RegionId::BrowseCopy),
        vec![Command::CopyText(code.into())]
    );
    click(&mut m, RegionId::BrowseClose);
    assert_eq!(m.update(Message::CopyLatest), vec![Command::CopyText(body)]);
}

#[test]
fn markdown_tables_align_without_inserting_clipboard_padding() {
    use epicradle_tui::app::{TranscriptEntry, TranscriptKind};
    let mut m = test_model(UiMode::Workspace);
    let text = "| Name | Result |\n| --- | --- |\n| 界 | pass |\n| compiler | warn |\n";
    m.entries.push(TranscriptEntry {
        kind: TranscriptKind::Assistant,
        title: "Assistant".into(),
        body: text.into(),
        flushed_to_scrollback: false,
    });
    let mut terminal = Terminal::new(TestBackend::new(120, 28)).unwrap();
    terminal.draw(|f| m.view(f)).unwrap();
    let start = text.find("| 界").unwrap();
    let row = m
        .hitmap
        .rect_of(RegionId::AnswerText(
            1,
            start,
            start + "| 界 | pass |".len(),
        ))
        .unwrap();
    for y in row.y - 2..=row.y + 1 {
        let expected = if y == row.y - 1 { "┼" } else { "│" };
        assert_eq!(
            terminal.backend().buffer()[(row.x + 11, y)].symbol(),
            expected
        );
    }
    m.update(Message::MouseClick {
        col: row.x + 13,
        row: row.y,
    });
    m.update(Message::MouseDrag {
        col: row.x + 16,
        row: row.y,
    });
    assert_eq!(
        m.update(Message::MouseUp),
        vec![Command::CopyText("pass".into())]
    );
}

#[test]
fn streaming_markdown_handles_partial_fences_tabs_and_unicode() {
    let mut m = test_model(UiMode::Workspace);
    let mut terminal = Terminal::new(TestBackend::new(110, 30)).unwrap();
    for part in [
        "## Status\n",
        "~界~ **built**\n",
        "> Note\n\n",
        "~~~py\n",
        "\tprint('**literal**')\n",
        "~~~",
    ] {
        m.streaming_text.push_str(part);
        terminal.draw(|f| m.view(f)).unwrap();
    }
    let text = screen(&terminal);
    assert!(text.contains("Status") && text.contains("▎ Note"), "{text}");
    assert!(!text.contains("**built**"));
    assert!(text.contains("    print('**literal**')"));
}

#[test]
fn expanded_code_scrolls_without_moving_the_conversation() {
    use epicradle_tui::app::{TranscriptEntry, TranscriptKind};
    let mut m = test_model(UiMode::Workspace);
    let code = format!("{}last_line\n", "\tlet a = 0;\n".repeat(90));
    m.entries.push(TranscriptEntry {
        kind: TranscriptKind::Assistant,
        title: "Answer".into(),
        body: format!("~~~rust\n{code}~~~"),
        flushed_to_scrollback: false,
    });
    let mut terminal = Terminal::new(TestBackend::new(112, 26)).unwrap();
    terminal.draw(|f| m.view(f)).unwrap();
    let track = m.hitmap.rect_of(RegionId::ConvScrollbarTrack).unwrap();
    m.update(Message::MouseClick {
        col: track.x,
        row: track.y,
    });
    m.update(Message::MouseUp);
    terminal.draw(|f| m.view(f)).unwrap();
    let expand = m.hitmap.rect_of(RegionId::ExpandCode(1, 0)).unwrap();
    m.update(Message::MouseClick {
        col: expand.x,
        row: expand.y,
    });
    terminal.draw(|f| m.view(f)).unwrap();
    let pane = m.hitmap.rect_of(RegionId::BrowseText).unwrap();
    assert!(!screen(&terminal).contains("last_line"));
    for _ in 0..40 {
        m.update(Message::MouseScroll {
            col: pane.x,
            row: pane.y,
            down: true,
        });
    }
    terminal.draw(|f| m.view(f)).unwrap();
    assert!(screen(&terminal).contains("last_line"));
    m.update(Message::CancelOrDismiss);
    terminal.draw(|f| m.view(f)).unwrap();
    assert_eq!(m.hitmap.rect_of(RegionId::ExpandCode(1, 0)), Some(expand));
}

#[test]
fn manage_mission_keeps_targets_and_drafts_stable_across_refreshes() {
    use epicradle_types::MissionChange;
    let mut model = test_model(UiMode::Workspace);
    let mut terminal = Terminal::new(TestBackend::new(118, 32)).unwrap();
    let mut m = one_mission(model.session_id);
    m.status = MissionStatus::Pending;
    let snapshot = |missions| {
        Message::ControlPlaneUpdated(Box::new(ControlPlaneSnapshot {
            missions,
            ..Default::default()
        }))
    };
    let mut click = |model: &mut Model, id: RegionId| {
        terminal.draw(|frame| model.view(frame)).unwrap();
        let r = model
            .hitmap
            .rect_of(id)
            .unwrap_or_else(|| panic!("missing {id:?}"));
        model.update(Message::MouseClick { col: r.x, row: r.y })
    };
    model.update(snapshot(vec![m.clone()]));
    model.update(Message::SelectInspectorTab(InspectorTab::Missions));
    click(&mut model, RegionId::Manage);
    click(&mut model, RegionId::ManageItem(0));
    model.update(Message::Paste("New name".into()));
    let change = MissionChange::Title("New name".into());
    let cmd = Command::EditMission(m.id, m.updated_at, change.clone());
    assert_eq!(click(&mut model, RegionId::BrowseOpen), vec![cmd.clone()]);
    model.update(Message::MissionEdited(
        m.id,
        m.updated_at,
        change.clone(),
        Err("conflict".into()),
    ));
    assert_eq!(model.update(Message::SaveSource), vec![cmd]);
    model.update(Message::MissionEdited(m.id, m.updated_at, change, Ok(())));
    click(&mut model, RegionId::Manage);
    assert_eq!(
        click(&mut model, RegionId::ManageItem(4)),
        Vec::<Command>::new()
    );
    model.update(snapshot(vec![one_mission(model.session_id)]));
    assert_eq!(
        click(&mut model, RegionId::ManageConfirm),
        vec![Command::EditMission(
            m.id,
            m.updated_at,
            MissionChange::Archive
        )]
    );
    m.status = MissionStatus::Archived;
    model.update(snapshot(vec![m.clone()]));
    assert_eq!(model.control_plane.missions, Vec::<MissionRecord>::new());
    click(&mut model, RegionId::Manage);
    click(&mut model, RegionId::ManageItem(0));
    assert_eq!(
        click(&mut model, RegionId::ManageConfirm),
        vec![Command::EditMission(
            m.id,
            m.updated_at,
            MissionChange::Restore
        )]
    );
}

#[test]
fn theme_hover_previews_then_escape_restores() {
    use epicradle_tui::{Theme, ThemePreset};
    let mut model = test_model(UiMode::Workspace);
    let mut terminal = Terminal::new(TestBackend::new(132, 40)).unwrap();
    terminal.draw(|frame| model.view(frame)).unwrap();
    let r = model.hitmap.rect_of(RegionId::ThemeCycle).unwrap();
    model.update(Message::MouseClick { col: r.x, row: r.y });
    terminal.draw(|frame| model.view(frame)).unwrap();
    let r = model.hitmap.rect_of(RegionId::PaletteItem(1)).unwrap();
    model.update(Message::MouseMove { col: r.x, row: r.y });
    assert_eq!(
        model.theme.canvas,
        Theme::for_preset(ThemePreset::Light).canvas
    );
    assert_eq!(model.theme_preset, ThemePreset::Dark);
    model.update(Message::CancelOrDismiss);
    assert_eq!(
        model.theme.canvas,
        Theme::for_preset(ThemePreset::Dark).canvas
    );
}

#[test]
fn expanded_palette_preserves_the_filter_and_draft() {
    let mut model = test_model(UiMode::Workspace);
    model.update(Message::Paste("unsent".into()));
    model.update(Message::TogglePalette);
    model.update(Message::InputChar('t'));
    let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
    for expanded in [false, true, false] {
        terminal.draw(|frame| model.view(frame)).unwrap();
        let r = model.hitmap.rect_of(RegionId::ZoomModal).unwrap();
        assert_eq!(r.y == 0, expanded);
        assert_eq!(model.palette_query, "t");
        model.update(Message::MouseClick { col: r.x, row: r.y });
    }
    model.update(Message::CancelOrDismiss);
    assert_eq!(model.input, "unsent");
}

#[test]
fn effort_modal_filters_levels_and_supports_keyboard_and_direct_commands() {
    let mut model = test_model(UiMode::Workspace);
    model.model_name = "openai/gpt-6.3-astra".into();
    let mut term = Terminal::new(TestBackend::new(105, 32)).unwrap();
    model.update(Message::Paste("/effort".into()));
    assert_eq!(model.update(Message::Submit), Vec::<Command>::new());
    term.draw(|f| model.view(f)).unwrap();
    let text = screen(&term);
    assert!(
        text.contains("Reasoning effort") && text.contains("medium"),
        "{text}"
    );
    assert!(!text.contains("minimal"));
    model.update(Message::Paste("xh".into()));
    assert_eq!(
        model.update(Message::Submit),
        vec![Command::ModelSetting("effort".into(), "xhigh".into())]
    );
    assert!(!model.palette_open);
    model.update(Message::Paste("/model".into()));
    model.update(Message::Submit);
    model.update(Message::Paste("effort".into()));
    assert_eq!(model.update(Message::Submit), Vec::<Command>::new());
    assert_eq!(
        model.update(Message::CancelOrDismiss),
        Vec::<Command>::new()
    );
    assert!(!model.palette_open);
    model.update(Message::Paste("/effort low".into()));
    assert_eq!(
        model.update(Message::Submit),
        vec![Command::ModelSetting("effort".into(), "low".into())]
    );
}
