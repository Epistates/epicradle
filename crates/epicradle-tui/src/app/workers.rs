use super::{InspectorTab, Model, RegionId, cell_rows};
use crate::hitmap::WorkerPage;
use epicradle_types::{EventEnvelope, EventKind, SessionId};
use ratatui::{
    Frame,
    layout::Rect,
    widgets::{Block, Paragraph},
};

#[derive(Debug, Clone, Default)]
pub(crate) struct WorkerPanel {
    pub rows: Vec<(SessionId, String, u64)>,
    /// Workers working right now, kept current whichever tab is open.
    pub running: usize,
    pub offset: usize,
    pub page: WorkerPage,
    /// Workers flagged as having read untrusted content (they ask for every approval).
    pub tainted: usize,
    pub selected: Option<SessionId>,
    pub loaded: Option<u64>,
    pub timeline: String,
    pub error: Option<String>,
    /// The chat tree: who is running, which files each wrote, and the messages between them.
    pub team: epicradle_types::TeamSnapshot,
}

pub(crate) fn timeline(events: &[EventEnvelope]) -> String {
    use std::fmt::Write;
    let mut text = String::new();
    let preview = |s: &str, limit| {
        epicradle_policy::SecretRedactor::redact(s)
            .text
            .chars()
            .filter(|c| !c.is_control() || *c == '\n')
            .take(limit)
            .collect::<String>()
    };
    for event in events {
        match &event.kind {
            EventKind::ToolCallRequested { call, .. } => {
                let target = ["path", "pattern", "command"]
                    .iter()
                    .find_map(|key| call.arguments.get(*key)?.as_str())
                    .unwrap_or("");
                let _ = writeln!(text, "› {} {}", call.name, preview(target, 180));
            }
            EventKind::ToolCallCompleted {
                tool_name,
                output,
                duration_ms,
                ..
            } => {
                let status = if output.is_error { "Failed" } else { "Done" };
                let _ = writeln!(text, "  {status} · {tool_name} · {duration_ms} ms");
                if output.is_error {
                    let _ = writeln!(text, "{}", preview(&output.content, 600));
                }
            }
            EventKind::ApprovalRequested { tool_name, .. } => {
                let _ = writeln!(text, "Approval requested · {tool_name}");
            }
            EventKind::ApprovalResolved { decision, .. } => {
                let _ = writeln!(text, "Approval {}", crate::words::decision_label(*decision));
            }
            EventKind::QuestionAsked { question, .. } => {
                let _ = writeln!(text, "Question for the user · {}", preview(question, 300));
            }
            EventKind::QuestionResolved { outcome, .. } => {
                let words = match outcome {
                    epicradle_types::QuestionOutcome::Answered => "answered",
                    epicradle_types::QuestionOutcome::Declined => "the user chose not to answer",
                    epicradle_types::QuestionOutcome::Unavailable => "no one was available",
                    epicradle_types::QuestionOutcome::Interrupted => "cancelled",
                };
                let _ = writeln!(text, "Question {words}");
            }
            EventKind::ChecklistUpdated { items, .. } => {
                let done = items
                    .iter()
                    .filter(|i| i.status == epicradle_types::ChecklistStatus::Done)
                    .count();
                let _ = writeln!(text, "Checklist {done}/{}", items.len());
                for item in items {
                    let mark = match item.status {
                        epicradle_types::ChecklistStatus::Done => "[x]",
                        epicradle_types::ChecklistStatus::InProgress => "[>]",
                        epicradle_types::ChecklistStatus::Pending => "[ ]",
                    };
                    let _ = writeln!(text, "  {mark} {}", preview(&item.text, 200));
                }
            }
            EventKind::AssistantMessage { message, .. } => {
                let body = message.joined_text();
                if !body.is_empty() {
                    let _ = writeln!(text, "{}", preview(&body, usize::MAX));
                }
            }
            EventKind::ErrorOccurred { message } => {
                let _ = writeln!(text, "Error · {}", preview(message, 600));
            }
            EventKind::TurnCompleted { finish_reason, .. } => {
                let _ = writeln!(
                    text,
                    "{}",
                    crate::words::finish_notice(*finish_reason).unwrap_or("Finished")
                );
            }
            _ => {}
        }
    }
    if text.is_empty() {
        "Waiting for activity…".into()
    } else {
        text
    }
}

impl WorkerPanel {
    pub(super) fn content(&self) -> std::borrow::Cow<'_, str> {
        use std::fmt::Write;
        let Some(id) = self.selected else {
            return "".into();
        };
        let mut text = String::new();
        match self.page {
            WorkerPage::Activity => return self.timeline.as_str().into(),
            WorkerPage::Files => {
                if let Some(member) = self.team.members.iter().find(|m| m.session_id == id) {
                    let _ = writeln!(text, "{} files written · newest first", member.files_total);
                    for path in &member.files {
                        let shared = self
                            .team
                            .files
                            .iter()
                            .find(|f| f.path == *path && f.contested());
                        if let Some(file) = shared {
                            let _ = writeln!(text, "⚠ {path} · {} writers", file.writers.len());
                            for symbol in file.clashing() {
                                let _ = writeln!(text, "  ⚠ {symbol}");
                            }
                        } else {
                            let _ = writeln!(text, "› {path}");
                        }
                    }
                }
            }
            WorkerPage::Messages => {
                for m in self
                    .team
                    .messages
                    .iter()
                    .filter(|m| m.from == id || m.to == id)
                {
                    let mark = if m.delivered { "✓" } else { "…" };
                    let _ = writeln!(
                        text,
                        "{mark} {} → {} · {}
  {}",
                        m.from_title, m.to_title, m.kind, m.preview
                    );
                }
            }
        }
        if text.is_empty() {
            return "No recent entries".into();
        }
        epicradle_policy::SecretRedactor::redact(&text).text.into()
    }
}

impl Model {
    pub(super) fn render_worker(&mut self, frame: &mut Frame<'_>, area: Rect, id: SessionId) {
        use super::Track;
        use ratatui::{style::Style, text::Line};
        if area.is_empty() {
            return;
        }
        let t = self.theme;
        let mut x = area.x;
        for (label, id, color) in [
            (
                "← Team",
                RegionId::InspectorTab(InspectorTab::Swarm),
                t.secondary,
            ),
            ("Manage", RegionId::Manage, t.accent),
            ("Copy", RegionId::WorkerCopy, t.ok),
            ("Top", RegionId::WorkerEnd(false), t.muted),
            ("Live", RegionId::WorkerEnd(true), t.ok),
        ] {
            let w = label.chars().count() as u16 + 1;
            if x + w > area.right() {
                break;
            }
            self.button(frame, Rect::new(x, area.y, w, 1), label, id, color);
            x += w + 1;
        }
        if area.height < 3 {
            return;
        }
        let mut x = area.x;
        for (label, page) in [
            ("Activity", WorkerPage::Activity),
            ("Files", WorkerPage::Files),
            ("Messages", WorkerPage::Messages),
        ] {
            let w = label.len() as u16 + 1;
            if x + w > area.right() {
                break;
            }
            let rect = Rect::new(x, area.y + 1, w, 1);
            let region = RegionId::WorkerPage(page);
            if self.workers.page == page {
                frame.render_widget(Line::styled(label, t.highlight_style()).centered(), rect);
                self.hitmap.push(rect, region);
            } else {
                self.button(frame, rect, label, region, t.secondary);
            }
            x += w + 1;
        }
        let body_area = Rect::new(area.x, area.y + 2, area.width, area.height - 2);
        let block = Block::bordered().border_style(t.inactive_border());
        let inner = block.inner(body_area);
        if inner.is_empty() {
            return;
        }
        let title = self
            .workers
            .rows
            .iter()
            .find(|row| row.0 == id)
            .map_or("Worker activity", |row| row.1.as_str());
        let body = self.workers.content();
        let rows = cell_rows(&body, usize::from(inner.width)).collect::<Vec<_>>();
        let end = rows.len().saturating_sub(usize::from(inner.height));
        self.inspector_scroll = self.inspector_scroll.min(end);
        let start = end - self.inspector_scroll;
        let state = if self.inspector_scroll == 0 {
            "● Live".into()
        } else {
            format!("↑ {} below", self.inspector_scroll)
        };
        frame.render_widget(
            block.title(format!(" {title} ")).title_bottom(
                Line::styled(format!(" {state} "), Style::new().fg(t.accent)).right_aligned(),
            ),
            body_area,
        );
        let lines = rows[start..]
            .iter()
            .take(usize::from(inner.height))
            .map(|row| {
                let text = row.trim_start();
                let color = if text.starts_with("Failed") || text.starts_with("Error") {
                    t.danger
                } else if text.starts_with("Done") {
                    t.ok
                } else if text.starts_with('›') {
                    t.accent
                } else if text.starts_with('⚠')
                    || text.starts_with("Approval")
                    || text.starts_with("Question")
                {
                    t.warn
                } else {
                    t.text
                };
                Line::styled(*row, Style::new().fg(color))
            })
            .collect::<Vec<_>>();
        frame.render_widget(Paragraph::new(lines), inner);
        if end > 0 {
            self.track(
                frame,
                Rect::new(inner.right(), inner.y, 1, inner.height),
                Track::Timeline,
                end,
            );
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use crate::{Command, Message, Model, ModelInit, UiMode};
    use epicradle_codeintel::RepoMap;
    use epicradle_harness::{ContextCompiler, load_workspace_harness};
    use epicradle_mcp::McpSnapshot;
    use epicradle_policy::PolicySnapshot;
    use epicradle_runtime::ApprovalMode;
    use epicradle_types::{BudgetLedger, BudgetLimits, SessionId, TrustLevel};

    pub(crate) fn model() -> Model {
        let dir = tempfile::tempdir().unwrap();
        let loaded = load_workspace_harness(dir.path()).unwrap();
        let bundle =
            ContextCompiler::compile(&loaded.surface, &loaded.tree, loaded.provenance, vec![]);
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

    #[test]
    fn worker_pages_scope_content_and_confirm_stops() {
        use crate::{RegionId, hitmap::WorkerPage};
        use ratatui::{Terminal, backend::TestBackend};
        let (mut team, root, a, _) = crate::app::team::tests::snapshot();
        team.members
            .iter_mut()
            .find(|m| m.session_id == a)
            .unwrap()
            .files
            .push("src/x.rs".into());
        let mut m = model();
        m.session_id = root;
        m.workers.team = team;
        m.update(Message::SelectInspectorTab(crate::InspectorTab::Swarm));
        let mut terminal = Terminal::new(TestBackend::new(140, 40)).unwrap();
        let mut click = |m: &mut Model, id: RegionId| {
            terminal.draw(|f| m.view(f)).unwrap();
            let r = m
                .hitmap
                .rect_of(id)
                .unwrap_or_else(|| panic!("missing {id:?}"));
            m.update(Message::MouseClick { col: r.x, row: r.y })
        };
        click(&mut m, RegionId::InspectWorker(a));
        click(&mut m, RegionId::WorkerPage(WorkerPage::Files));
        assert!(m.workers.content().contains("⚠ src/x.rs · 2 writers"));
        click(&mut m, RegionId::WorkerPage(WorkerPage::Messages));
        assert!(m.workers.content().contains("who owns Foo?"));
        click(&mut m, RegionId::Manage);
        assert_eq!(
            click(&mut m, RegionId::ManageItem(2)),
            Vec::<Command>::new()
        );
        assert_eq!(
            click(&mut m, RegionId::ManageConfirm),
            vec![Command::StopWorker(a)]
        );
    }

    #[test]
    fn esc_while_idle_stops_running_workers_after_the_draft_is_cleared() {
        let mut model = model();
        // Nothing running: Esc does nothing.
        assert_eq!(
            model.update(Message::CancelOrDismiss),
            Vec::<Command>::new()
        );
        model.workers.running = 2;
        // A draft goes first, so a stray Esc never kills background work.
        model.update(Message::Paste("half a thought".into()));
        assert_eq!(
            model.update(Message::CancelOrDismiss),
            Vec::<Command>::new()
        );
        assert_eq!(model.input, "");
        assert_eq!(
            model.update(Message::CancelOrDismiss),
            vec![Command::CancelWorkers]
        );
    }
}
