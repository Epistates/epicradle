//! Per-session graph history, built from events without launching work or changing chat.
use super::{Command, Model, PaneId, RegionId, SpecDag, cell_rows};
use epicradle_types::{EventKind, SessionId, events::SwarmGraphNode as Node};
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::Line,
    widgets::{Block, Paragraph},
};
use std::fmt::Write as _;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Debug, Default)]
pub(super) struct Diagrams {
    pages: Vec<Page>,
    page: usize,
    source: bool,
    manual: bool,
    pub open: bool,
    pub scroll: usize,
    prompt: String,
    group: Option<usize>,
}

#[derive(Clone, Debug)]
enum Page {
    Team(String, Vec<(SessionId, String)>),
    Plan(String, String, Vec<Node>),
    Block(String),
}

fn label(text: &str) -> String {
    let clean = epicradle_policy::SecretRedactor::redact(text).text;
    clean
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .take(100)
        .collect()
}

fn quoted(text: &str) -> String {
    label(text)
        .replace('#', "＃")
        .replace('"', "'")
        .replace('<', "‹")
        .replace('>', "›")
        .replace('&', "＆")
}

impl Diagrams {
    pub fn close(&mut self) {
        self.open = false;
        self.manual = false;
        self.scroll = 0;
        self.source = false;
    }
    pub fn cycle(&mut self, next: bool) {
        let count = self.pages.len();
        if self.manual || count == 0 {
            return;
        }
        self.page = (self.page + if next { 1 } else { count - 1 }) % count;
        self.scroll = 0;
    }
    pub fn record_run(&mut self, dag: &SpecDag) {
        self.observe(&epicradle_runtime::kernel::swarm_graph_event(dag));
    }
    fn blocks(&mut self, text: &str) {
        let mut lines = text.lines();
        while let Some(line) = lines.next() {
            if line.trim().eq_ignore_ascii_case("```mermaid") {
                let code = lines
                    .by_ref()
                    .take_while(|l| l.trim() != "```")
                    .collect::<Vec<_>>()
                    .join("\n");
                if !code.trim().is_empty() {
                    self.pages.push(Page::Block(
                        epicradle_policy::SecretRedactor::redact(&code).text,
                    ));
                }
            }
        }
    }
    pub fn observe(&mut self, event: &EventKind) {
        match event {
            EventKind::TurnStarted {
                user_prompt,
                refused: None,
                ..
            } => {
                self.prompt = label(user_prompt);
                self.group = None;
                self.blocks(user_prompt);
            }
            EventKind::SubagentStarted {
                child_session_id,
                role,
                task,
            } => {
                let idx = *self.group.get_or_insert_with(|| {
                    self.pages.push(Page::Team(self.prompt.clone(), Vec::new()));
                    self.pages.len() - 1
                });
                if let Page::Team(_, workers) = &mut self.pages[idx] {
                    workers.push((*child_session_id, label(&format!("{role} · {task}"))));
                }
            }
            EventKind::SubagentCompleted {
                agent_name,
                child_session_id,
                summary,
            } => {
                // Older transcripts recorded only the completion.
                if !self.pages.iter().any(|page| matches!(page, Page::Team(_, workers) if workers.iter().any(|(id,_)| id == child_session_id))) {
                    self.observe(&EventKind::SubagentStarted {
                        child_session_id: *child_session_id,
                        role: agent_name.clone(),
                        task: "Completed".into(),
                    });
                }
                self.blocks(summary);
            }
            EventKind::AssistantMessage { message, .. } => self.blocks(&message.joined_text()),
            EventKind::SwarmGraphStarted {
                dag_id,
                title,
                nodes,
            } => {
                if let Some(Page::Plan(_, _, saved)) = self
                    .pages
                    .iter_mut()
                    .find(|p| matches!(p,Page::Plan(id,..) if id==dag_id))
                {
                    saved.clone_from(nodes);
                } else {
                    self.pages
                        .push(Page::Plan(dag_id.clone(), label(title), nodes.clone()));
                }
            }
            EventKind::SwarmNodeUpdated {
                dag_id,
                node_id,
                role,
                status,
                ..
            } => {
                let index = self
                    .pages
                    .iter()
                    .position(|p| matches!(p,Page::Plan(id,..) if id==dag_id))
                    .unwrap_or_else(|| {
                        self.pages.push(Page::Plan(
                            dag_id.clone(),
                            "Earlier run · recorded tasks".into(),
                            vec![],
                        ));
                        self.pages.len() - 1
                    });
                if let Page::Plan(_, _, nodes) = &mut self.pages[index] {
                    if let Some(node) = nodes.iter_mut().find(|n| n.id == *node_id) {
                        node.status.clone_from(status);
                    } else {
                        nodes.push(Node {
                            id: node_id.clone(),
                            title: node_id.replace('_', " "),
                            role: role.clone(),
                            status: status.clone(),
                            depends_on: vec![],
                        });
                    }
                }
            }
            _ => {}
        }
    }
}

#[derive(Default)]
struct Diagram {
    title: String,
    source: String,
    rows: Vec<(String, Option<SessionId>)>,
}

impl Model {
    fn current_diagram(&self) -> Diagram {
        let mut d = Diagram::default();
        if self.diagrams.manual {
            d.title = "Manual swarm".into();
            d.rows.push(("This runs a separate four-task workflow using your draft as the goal. Chat workers are managed automatically.".into(),None));
            d.rows.push((String::new(), None));
            d.rows.push(("Inspect the goal\n ├─ Map code\n └─ Audit policy\n      ↓\n Verify and combine findings".into(),None));
            let goal = self.input.trim();
            d.rows.push((
                if goal.is_empty() {
                    "Enter a goal in the composer first.".into()
                } else {
                    format!("\nGoal · {goal}")
                },
                None,
            ));
            return d;
        }
        let Some(page) = self.diagrams.pages.get(self.diagrams.page) else {
            d.title = "Mermaid".into();
            d.rows.push(("No diagrams in this chat yet. Worker assignments, task graphs and Mermaid blocks appear here automatically.".into(),None));
            return d;
        };
        d.source = "flowchart LR\n".into();
        match page {
            // Workers that are still in the chat's team show as the live picture: who runs what,
            // which files several of them wrote, who told whom. The source is the same picture
            // as a Mermaid graph.
            Page::Team(_, workers)
                if self.has_team()
                    && workers.iter().any(|(id, _)| {
                        self.workers
                            .team
                            .members
                            .iter()
                            .any(|m| m.session_id == *id)
                    }) =>
            {
                d.title = "Team".into();
                d.source = self.workers.team.to_mermaid();
                let rows = super::team::rows(
                    &self.workers.team,
                    self.session_id,
                    jiff::Timestamp::now(),
                    120,
                );
                d.rows
                    .extend(rows.into_iter().map(|row| (row.text, row.worker)));
            }
            Page::Team(prompt, workers) => {
                d.title = "Chat workers".into();
                let _ = writeln!(d.source, "  lead[\"Orchestrator\"]");
                d.rows.push((format!("◆ Orchestrator\n{prompt}"), None));
                for (i, (id, name)) in workers.iter().enumerate() {
                    let activity = self
                        .workers
                        .rows
                        .iter()
                        .find(|row| row.0 == *id)
                        .and_then(|row| row.1.split(" · ").next());
                    let title =
                        activity.map_or_else(|| name.clone(), |state| format!("{state} · {name}"));
                    let _ = writeln!(d.source, "  lead --> w{i}[\"{}\"]", quoted(&title));
                    let branch = if i + 1 == workers.len() { "└" } else { "├" };
                    d.rows.push((format!("{branch}─▶ {title}"), Some(*id)));
                }
            }
            Page::Plan(_, title, nodes) => {
                d.title.clone_from(title);
                for (i, n) in nodes.iter().enumerate() {
                    let name = label(&format!("{} · {} · {}", n.title, n.role, n.status));
                    let _ = writeln!(d.source, "  n{i}[\"{}\"]", quoted(&name));
                    d.rows.push((format!("◆ {name}"), None));
                    let children = nodes
                        .iter()
                        .enumerate()
                        .filter(|(_, other)| other.depends_on.contains(&n.id))
                        .collect::<Vec<_>>();
                    for (k, (j, child)) in children.iter().enumerate() {
                        let _ = writeln!(d.source, "  n{i} --> n{j}");
                        let branch = if k + 1 == children.len() {
                            "└"
                        } else {
                            "├"
                        };
                        d.rows
                            .push((format!(" {branch}─▶ {}", label(&child.title)), None));
                    }
                }
            }
            Page::Block(code) => {
                d.title = "Conversation diagram".into();
                d.source.clone_from(code);
                // Preserve arbitrary Mermaid syntax for export. Never execute embedded links.
                d.rows.push((
                    code.replace("-->", "──▶")
                        .replace("->>", "──▶")
                        .replace("==>", "══▶"),
                    None,
                ));
            }
        }
        d
    }

    pub(super) fn diagram_click(&mut self, region: RegionId) -> Vec<Command> {
        self.active_pane = PaneId::Inspector;
        match region {
            RegionId::ManualSwarm => {
                self.diagrams.close();
                self.diagrams.open = true;
                self.diagrams.manual = true;
            }
            RegionId::CycleDiagram(next) => self.diagrams.cycle(next),
            RegionId::CloseDiagram => {
                self.diagrams.close();
                self.status_line = "Chat workers".into();
            }
            RegionId::DiagramSource => {
                self.diagrams.source = !self.diagrams.source;
                self.diagrams.scroll = 0;
            }
            RegionId::CopyDiagram => return vec![Command::CopyText(self.current_diagram().source)],
            _ => {}
        }
        vec![]
    }

    pub(super) fn render_diagrams(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let diagram = self.current_diagram();
        let count = self.diagrams.pages.len();
        let mut controls = vec![("[Back]", RegionId::CloseDiagram)];
        if self.diagrams.manual {
            if !self.input.trim().is_empty() && !self.is_busy {
                controls.push(("[Run draft]", RegionId::RunSwarmButton));
            }
        } else if count > 0 {
            if count > 1 {
                controls.extend([
                    ("[←]", RegionId::CycleDiagram(false)),
                    ("[→]", RegionId::CycleDiagram(true)),
                ]);
            }
            controls.push((
                if self.diagrams.source {
                    "[Graph]"
                } else {
                    "[Source]"
                },
                RegionId::DiagramSource,
            ));
            controls.push(("[Copy]", RegionId::CopyDiagram));
        }
        let (mut x, mut y) = (area.x, area.y);
        for (text, reg) in controls {
            let width = text.width() as u16;
            if x + width > area.right() {
                x = area.x;
                y += 1;
            }
            let rect = Rect::new(x, y, width, 1).intersection(area);
            frame.render_widget(
                Line::styled(
                    text,
                    self.theme
                        .pill_style(self.theme.accent, self.hovered == Some(reg)),
                ),
                rect,
            );
            self.hitmap.push(rect, reg);
            x += width + 1;
        }
        let body = Rect::new(
            area.x,
            y + 1,
            area.width,
            area.bottom().saturating_sub(y + 1),
        );
        let title = if self.diagrams.manual || count == 0 {
            diagram.title
        } else {
            format!("{}/{} · {}", self.diagrams.page + 1, count, diagram.title)
        };
        let block = Block::bordered()
            .title(format!(" {title} "))
            .border_style(self.theme.inactive_border());
        let inner = block.inner(body);
        frame.render_widget(block, body);
        let rows = if self.diagrams.source && !diagram.source.is_empty() {
            vec![(diagram.source, None)]
        } else {
            diagram.rows
        };
        let wrapped = rows
            .iter()
            .flat_map(|(text, id)| {
                cell_rows(text, usize::from(inner.width)).map(move |line| (line, *id))
            })
            .collect::<Vec<_>>();
        let max = wrapped.len().saturating_sub(usize::from(inner.height));
        self.diagrams.scroll = self.diagrams.scroll.min(max);
        for (row, (text, worker)) in
            (inner.y..inner.bottom()).zip(wrapped.into_iter().skip(self.diagrams.scroll))
        {
            let rect = Rect::new(inner.x, row, inner.width, 1);
            let mut style = Style::new().fg(self.theme.text);
            if let Some(id) = worker {
                let reg = RegionId::InspectWorker(id);
                style = style.fg(if self.hovered == Some(reg) {
                    self.theme.hover
                } else {
                    self.theme.accent
                });
                self.hitmap.push(rect, reg);
            } else if text.starts_with('◆') {
                style = style.fg(self.theme.secondary).bold();
            }
            frame.render_widget(Paragraph::new(text).style(style), rect);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{team::tests::snapshot, workers::tests::model};
    use epicradle_types::EventKind;

    #[test]
    fn workers_still_in_the_team_show_as_the_live_picture_with_a_useful_graph() {
        let mut model = model();
        let (snapshot, _, worker, _) = snapshot();
        model.diagrams.observe(&EventKind::SubagentStarted {
            child_session_id: worker,
            role: "coder".into(),
            task: "api work".into(),
        });
        // Before the snapshot arrives it is the plain list of workers.
        assert_eq!(model.current_diagram().title, "Chat workers");
        model.workers.team = snapshot;
        let diagram = model.current_diagram();
        assert_eq!(diagram.title, "Team");
        assert!(
            diagram
                .rows
                .iter()
                .any(|(text, id)| text.contains("api work") && *id == Some(worker))
        );
        assert!(diagram.source.contains("s1 === f0"), "{}", diagram.source);
        assert!(
            diagram.source.contains("-. question .->"),
            "{}",
            diagram.source
        );
    }
}
