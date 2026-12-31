//! Operator controls. Each action captures its target when the panel opens.
use super::*;
use epicradle_types::{CrewmateStatus as Crew, MissionChange as Change, MissionStatus};
use jiff::Timestamp;

#[derive(Debug, Clone)]
enum Action {
    Edit(epicradle_types::MissionId, Timestamp, Change),
    Confirm(Command),
    Copy(String),
    Browse,
    Refresh,
}

#[derive(Debug, Clone, Default)]
pub(super) struct Panel {
    title: String,
    detail: String,
    items: Vec<(String, Action)>,
    selected: usize,
    confirm: bool,
    expanded: bool,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Archives {
    pub crew: Vec<CrewmateRecord>,
    pub missions: Vec<MissionRecord>,
}

impl Model {
    pub(super) fn store_archives(&mut self, snapshot: &mut ControlPlaneSnapshot) {
        (self.archives.crew, snapshot.crewmates) = std::mem::take(&mut snapshot.crewmates)
            .into_iter()
            .partition(|c| c.status == Crew::Archived);
        (self.archives.missions, snapshot.missions) = std::mem::take(&mut snapshot.missions)
            .into_iter()
            .partition(|m| m.status == MissionStatus::Archived);
        if let Some(old) = self.control_plane.crewmates.get(self.selected_crewmate)
            && let Some(i) = snapshot.crewmates.iter().position(|c| c.id == old.id)
        {
            self.selected_crewmate = i;
        }
        if let Some(old) = self.control_plane.missions.get(self.selected_mission)
            && let Some(i) = snapshot.missions.iter().position(|m| m.id == old.id)
        {
            self.selected_mission = i;
        }
    }

    pub(super) fn open_management(&mut self) {
        let mut p = Panel::default();
        match self.inspector_tab {
            InspectorTab::Crew => {
                p.title = "Crew archive".into();
                if let Some(c) = self.control_plane.crewmates.get(self.selected_crewmate) {
                    p.title = format!("Crew · {} · {:?}", c.slug, c.status);
                    p.detail = format!(
                        "{} · {} · updated {:.10}\n{}",
                        c.display_name,
                        c.model,
                        c.updated_at.to_string(),
                        c.role
                    );
                    if c.slug != "lead" || c.status != Crew::Active {
                        let action = |status| Action::Confirm(Command::CrewStatus(c.id, status));
                        if c.status == Crew::Active {
                            p.items.push((
                                "Block new turns, schedules and missions".into(),
                                action(Crew::Paused),
                            ));
                        } else {
                            p.items
                                .push(("Unblock · activate".into(), action(Crew::Active)));
                        }
                        p.items.push((
                            "Archive · block and clear from Crew".into(),
                            action(Crew::Archived),
                        ));
                    }
                    p.items.push((
                        "Copy front desk session ID".into(),
                        Action::Copy(c.front_desk_session_id.to_string()),
                    ));
                    p.items
                        .push(("Find crew and memory".into(), Action::Browse));
                }
                for c in &self.archives.crew {
                    p.items.push((
                        format!("Restore blocked · {}", c.slug),
                        Action::Confirm(Command::CrewStatus(c.id, Crew::Paused)),
                    ));
                }
            }
            InspectorTab::Missions => {
                p.title = "Mission archive".into();
                if let Some(m) = self.control_plane.missions.get(self.selected_mission) {
                    p.title = format!("Mission · {} · {:?}", m.slug, m.status);
                    p.detail = format!(
                        "{} · updated {:.10}\n{}",
                        m.title,
                        m.updated_at.to_string(),
                        m.goal
                    );
                    if m.status != MissionStatus::Running {
                        let edit = |field| Action::Edit(m.id, m.updated_at, field);
                        p.items.extend([
                            ("Edit title".into(), edit(Change::Title(m.title.clone()))),
                            (
                                "Edit goal description · keep node prompts".into(),
                                edit(Change::Goal(m.goal.clone())),
                            ),
                            (
                                format!("Parallel nodes · {}", m.config.max_concurrency),
                                edit(Change::Concurrency(m.config.max_concurrency)),
                            ),
                            (
                                format!("Retries per node · {}", m.config.max_retries_per_node),
                                edit(Change::Retries(m.config.max_retries_per_node)),
                            ),
                            (
                                "Archive · clear and keep checkpoints".into(),
                                Action::Confirm(Command::EditMission(
                                    m.id,
                                    m.updated_at,
                                    Change::Archive,
                                )),
                            ),
                        ]);
                    }
                    p.items.push((
                        "Copy plan JSON".into(),
                        Action::Copy(serde_json::to_string_pretty(&m.dag_json).unwrap_or_default()),
                    ));
                    p.items
                        .push(("Find missions and schedules".into(), Action::Browse));
                }
                for m in &self.archives.missions {
                    p.items.push((
                        format!("Restore paused · {}", m.slug),
                        Action::Confirm(Command::EditMission(m.id, m.updated_at, Change::Restore)),
                    ));
                }
            }
            InspectorTab::Swarm => {
                p.title = "Chat workers".into();
                p.detail = format!(
                    "{} workers · {} active · {} flagged",
                    self.workers.rows.len(),
                    self.workers.running,
                    self.workers.tainted
                );
                if let Some(id) = self.workers.selected {
                    p.title = format!("Worker · {id}");
                    p.items.push((
                        "Copy activity".into(),
                        Action::Copy(self.workers.timeline.clone()),
                    ));
                    p.items
                        .push(("Copy worker ID".into(), Action::Copy(id.to_string())));
                    p.items.push((
                        "Stop this worker’s current turn".into(),
                        Action::Confirm(Command::StopWorker(id)),
                    ));
                } else {
                    p.items
                        .push(("Find workers, files and messages".into(), Action::Browse));
                    p.items.push((
                        "Copy team diagram".into(),
                        Action::Copy(self.workers.team.to_mermaid()),
                    ));
                    p.items.push((
                        "Stop all workers in this chat".into(),
                        Action::Confirm(Command::CancelWorkers),
                    ));
                }
            }
            _ => return,
        }
        if self.inspector_tab != InspectorTab::Swarm {
            p.items.push(("Refresh".into(), Action::Refresh));
        }
        self.management = Some(p);
    }

    pub(super) fn management_input(&mut self, msg: &Message) -> Option<Vec<Command>> {
        use Message as M;
        if self.pending_question.is_some() || self.pending_approval.is_some() {
            return None;
        }
        let p = self.management.as_mut()?;
        let mut out = vec![];
        let mut choose = false;
        let mut close = false;
        let mut confirm = false;
        let mut step = 0;
        match *msg {
            M::CancelOrDismiss | M::Quit => close = true,
            M::MouseClick { col, row } => match self.hitmap.hit_test(col, row) {
                Some(RegionId::ManageItem(i)) if !p.confirm && i < p.items.len() => {
                    p.selected = i;
                    choose = true;
                }
                Some(RegionId::ZoomModal) if !p.confirm => p.expanded = !p.expanded,
                Some(RegionId::ManageConfirm) if p.confirm => confirm = true,
                Some(RegionId::CloseModal) => close = true,
                Some(RegionId::ManageStep(down)) => step = if down { 1 } else { -1 },
                _ => {}
            },
            M::Submit if p.confirm => confirm = true,
            M::Submit => choose = true,
            M::ScrollUp | M::MouseScroll { down: false, .. } => step = -1,
            M::ScrollDown | M::MouseScroll { down: true, .. } | M::CyclePane => step = 1,
            M::InputChar(_)
            | M::InputBackspace
            | M::InputDelete
            | M::InputNewline
            | M::Paste(_)
            | M::MouseDrag { .. }
            | M::CursorLeft
            | M::CursorRight
            | M::CursorHome
            | M::CursorEnd
            | M::KillLine
            | M::DeleteWord
            | M::Dictate
            | M::TogglePalette
            | M::ToggleMode
            | M::ToggleInboxModal
            | M::OpenSessionsModal
            | M::BrowseInspector
            | M::OpenPrompts
            | M::OpenTools
            | M::ToggleFocus
            | M::ShowToolCalls(_)
            | M::SelectInspectorTab(_)
            | M::ToggleShellDrawer
            | M::CyclePrompt(_)
            | M::CopyLatest
            | M::PageTranscript(_) => {}
            _ => return None,
        }
        if close {
            if p.confirm {
                p.confirm = false;
            } else {
                self.management = None;
            }
        } else if !p.confirm && step != 0 {
            p.selected = p
                .selected
                .saturating_add_signed(step)
                .min(p.items.len() - 1);
        } else if choose || confirm {
            let action = p.items[p.selected].1.clone();
            if matches!(action, Action::Confirm(_)) && !confirm {
                p.confirm = true;
                return Some(out);
            }
            let title = p.title.clone();
            self.management = None;
            match action {
                Action::Confirm(c) => out.push(c),
                Action::Copy(text) => out.push(Command::CopyText(text)),
                Action::Refresh => out.push(Command::RefreshControlPlane),
                Action::Browse => return Some(self.update(M::BrowseInspector)),
                Action::Edit(id, at, change) => {
                    self.browser = Some(inspector::Browser::mission(&title, id, at, change));
                }
            }
        }
        Some(out)
    }

    pub(super) fn render_management(&mut self, frame: &mut Frame<'_>) {
        let Some(p) = &self.management else { return };
        let t = self.theme;
        let screen = frame.area();
        let expanded = p.expanded && !p.confirm;
        let w = if expanded {
            screen.width
        } else {
            screen.width.min(72)
        };
        let h = screen.height.min(if expanded {
            screen.height
        } else if p.confirm {
            9
        } else {
            (p.items.len().min(12) + 7) as u16
        });
        let area = Rect::new(
            screen.x + (screen.width - w) / 2,
            screen.y + (screen.height - h) / 2,
            w,
            h,
        );
        self.hitmap.clear();
        frame.buffer_mut().set_style(screen, Style::new().dim());
        frame.render_widget(Clear, area);
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(t.active_border())
            .style(Style::new().bg(t.surface_bg).fg(t.text))
            .title(format!(" {} ", p.title));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let [info, list, bar] = inner.layout(&Layout::vertical([
            Constraint::Length(if expanded {
                inner.height / 3
            } else {
                inner.height.saturating_sub(2).min(3)
            }),
            Constraint::Fill(1),
            Constraint::Length(1),
        ]));
        frame.render_widget(
            Paragraph::new(if p.confirm {
                match &p.items[p.selected].1 {
                    Action::Confirm(Command::CrewStatus(_, Crew::Paused | Crew::Archived)) => "New work stays blocked until you unblock this crewmate. Existing turns can finish.",
                    Action::Confirm(Command::EditMission(_,_,Change::Restore)) => "This mission returns to the list in Paused state. Start it separately.",
                    Action::Confirm(Command::EditMission(_,_,Change::Archive)) => "Keep checkpoints, receipts and artifacts. Restore from Manage when needed.",
                    _=>p.detail.as_str()
                }
            } else {p.detail.as_str()})
                .style(t.muted_style())
                .wrap(ratatui::widgets::Wrap { trim: true }),
            info,
        );
        if p.confirm {
            frame.render_widget(
                Paragraph::new(p.items[p.selected].0.as_str())
                    .style(Style::new().fg(t.warn).bold())
                    .wrap(ratatui::widgets::Wrap { trim: true }),
                list,
            );
            let [yes, no] = bar.layout(&Layout::horizontal([
                Constraint::Percentage(50),
                Constraint::Fill(1),
            ]));
            self.hitmap.push(area, RegionId::Surface);
            self.button(frame, yes, "Confirm", RegionId::ManageConfirm, t.warn);
            self.button(frame, no, "Cancel", RegionId::CloseModal, t.accent);
        } else {
            let first = (p.selected + 1).saturating_sub(usize::from(list.height));
            for (y, (i, (label, _))) in
                (list.y..list.bottom()).zip(p.items.iter().enumerate().skip(first))
            {
                let rect = Rect::new(list.x, y, list.width, 1);
                let region = RegionId::ManageItem(i);
                let st = if self.hovered == Some(region) {
                    Style::new().fg(t.hover).bg(t.chip_bg)
                } else if i == p.selected {
                    t.highlight_style()
                } else {
                    Style::new().fg(t.text)
                };
                frame.render_widget(
                    Line::styled(
                        format!("{} {label}", if i == p.selected { "›" } else { " " }),
                        st,
                    ),
                    rect,
                );
                self.hitmap.push(rect, region);
            }
            frame.render_widget(
                Line::styled(
                    format!(" {}/{}  Enter · select", p.selected + 1, p.items.len()),
                    t.muted_style(),
                ),
                bar,
            );
            let [_, up, down, close] = bar.layout(&Layout::horizontal([
                Constraint::Fill(1),
                Constraint::Length(4),
                Constraint::Length(4),
                Constraint::Length(7),
            ]));
            // Register the border close button without covering the row hit targets.
            self.button(frame, up, "↑", RegionId::ManageStep(false), t.accent);
            self.button(frame, down, "↓", RegionId::ManageStep(true), t.accent);
            self.button(frame, close, "Close", RegionId::CloseModal, t.secondary);
            if w >= 30 {
                self.button(
                    frame,
                    Rect::new(area.right() - 11, area.y, 6, 1),
                    if expanded { "Shrink" } else { "Expand" },
                    RegionId::ZoomModal,
                    t.accent,
                );
            }
            if w >= 6 {
                self.button(
                    frame,
                    Rect::new(area.right() - 4, area.y, 3, 1),
                    " × ",
                    RegionId::CloseModal,
                    t.secondary,
                );
            }
        }
    }
}
