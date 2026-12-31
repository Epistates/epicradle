//! The team panel: who is in this chat, what each is doing, which files more than one of them
//! wrote, and what they have said to each other. Every row comes from one [`TeamSnapshot`], the
//! same facts the `team` tool gives a model, so a person and a worker see the same picture.
use super::{Model, RegionId};
use epicradle_runtime::team::ago;
use epicradle_types::{SessionId, TeamSnapshot, TeamState};
use jiff::Timestamp;
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    widgets::{Block, List, ListItem},
};
use std::fmt::Write as _;
use unicode_width::UnicodeWidthChar;

/// How a row is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tone {
    Head,
    Running,
    Idle,
    Dim,
    Warn,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Row {
    pub text: String,
    pub tone: Tone,
    /// Clicking the row opens this worker.
    pub worker: Option<SessionId>,
}

/// `text` cut to `width` terminal cells, with a mark when it was cut.
fn fit(text: &str, width: usize) -> String {
    let mut used = 0;
    let mut out = String::new();
    for c in text.chars().filter(|c| !c.is_control()) {
        let w = c.width().unwrap_or(0);
        if used + w + 1 > width {
            out.push('…');
            return out;
        }
        used += w;
        out.push(c);
    }
    out
}

/// The rows for a snapshot, `you` being the chat the view belongs to.
pub(crate) fn rows(
    snapshot: &TeamSnapshot,
    you: SessionId,
    now: Timestamp,
    width: usize,
) -> Vec<Row> {
    let mut out = Vec::new();
    let mut push = |text: String, tone, worker| {
        out.push(Row {
            text: fit(&text, width),
            tone,
            worker,
        });
    };
    let contested = snapshot.contested().count();
    let mut head = format!(
        "{} sessions · {} running",
        snapshot.members.len(),
        snapshot.running()
    );
    if contested > 0 {
        let _ = write!(
            head,
            " · {contested} file{} written by several",
            if contested == 1 { "" } else { "s" }
        );
    }
    push(head, Tone::Head, None);
    for m in &snapshot.members {
        let glyph = match m.state {
            TeamState::Running => "▶",
            TeamState::Idle => "·",
            TeamState::Archived => "✓",
        };
        let mut line = format!(
            "{glyph} {:<8} {}",
            m.class.as_deref().unwrap_or("chat"),
            m.title
        );
        if let Some(tool) = &m.active_tool {
            let _ = write!(line, " · {tool}");
        }
        if m.files_total > 0 {
            let _ = write!(
                line,
                " · {} file{}",
                m.files_total,
                if m.files_total == 1 { "" } else { "s" }
            );
        }
        if m.unread > 0 {
            let _ = write!(line, " · {} unread", m.unread);
        }
        let tone = match m.state {
            TeamState::Running => Tone::Running,
            TeamState::Idle => Tone::Idle,
            TeamState::Archived => Tone::Dim,
        };
        push(line, tone, (m.session_id != you).then_some(m.session_id));
    }
    if contested > 0 {
        push("Shared files".into(), Tone::Head, None);
        for file in snapshot.contested().take(6) {
            let who: Vec<String> = file
                .writers
                .iter()
                .map(|w| format!("{} {}", w.title, ago(w.at, now)))
                .collect();
            push(
                format!("⚠ {}  {}", file.path, who.join(" · ")),
                Tone::Warn,
                None,
            );
        }
    }
    if !snapshot.messages.is_empty() {
        push("Messages".into(), Tone::Head, None);
        let skip = snapshot.messages.len().saturating_sub(6);
        for m in &snapshot.messages[skip..] {
            let mark = if m.delivered { "✓" } else { "…" };
            push(
                format!(
                    "{mark} {} → {} · {} · {}",
                    m.from_title, m.to_title, m.kind, m.preview
                ),
                Tone::Dim,
                None,
            );
        }
    }
    out
}

impl Model {
    /// Whether the chat has workers worth a panel of their own.
    pub(super) fn has_team(&self) -> bool {
        self.workers.team.members.len() > 1
    }

    /// The panel, filling `area`. Rows that name a worker open it when clicked.
    pub(super) fn render_team(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let width = usize::from(area.width.saturating_sub(2));
        let rows = rows(&self.workers.team, self.session_id, Timestamp::now(), width);
        self.hitmap.push(area, RegionId::WorkerBoard);
        let max = rows
            .len()
            .saturating_sub(usize::from(area.height.saturating_sub(2)));
        self.workers.offset = self.workers.offset.min(max);
        let mut items = Vec::new();
        for (y, row) in
            (area.y + 1..area.bottom().saturating_sub(1)).zip(rows.iter().skip(self.workers.offset))
        {
            let style = match row.tone {
                Tone::Head => Style::new().fg(self.theme.secondary).bold(),
                Tone::Running => Style::new().fg(self.theme.ok),
                Tone::Idle => Style::new().fg(self.theme.text),
                Tone::Dim => self.theme.muted_style(),
                Tone::Warn => Style::new().fg(self.theme.warn),
            };
            if let Some(id) = row.worker {
                let region = RegionId::InspectWorker(id);
                self.hitmap
                    .push(Rect::new(area.x, y, area.width, 1), region);
            }
            items.push(ListItem::new(row.text.clone()).style(style));
        }
        frame.render_widget(
            List::new(items).block(
                Block::bordered()
                    .border_style(self.theme.inactive_border())
                    .title(format!(
                        " Team · {} running · {} flagged ",
                        self.workers.running, self.workers.tainted
                    )),
            ),
            area,
        );
        if max > 0 && area.width > 1 && area.height > 2 {
            self.track(
                frame,
                Rect::new(area.right() - 1, area.y + 1, 1, area.height - 2),
                super::Track::Team,
                max,
            );
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use epicradle_types::{PeerKind, TeamFile, TeamMember, TeamMessageRow, TeamWrite};

    pub(in crate::app) fn snapshot() -> (TeamSnapshot, SessionId, SessionId, SessionId) {
        let (root, a, b) = (SessionId::new(), SessionId::new(), SessionId::new());
        let now = Timestamp::now();
        let member =
            |id, class: Option<&str>, title: &str, state, tool: Option<&str>, n| TeamMember {
                session_id: id,
                title: title.into(),
                class: class.map(Into::into),
                parent: None,
                state,
                active_tool: tool.map(Into::into),
                files: Vec::new(),
                files_total: n,
                unread: 0,
            };
        let snapshot = TeamSnapshot {
            root: Some(root),
            members: vec![
                member(root, None, "the lead", TeamState::Idle, None, 0),
                member(
                    a,
                    Some("coder"),
                    "api work",
                    TeamState::Running,
                    Some("edit_file"),
                    3,
                ),
                member(b, Some("lite"), "ui work", TeamState::Archived, None, 1),
            ],
            files: vec![TeamFile {
                path: "src/x.rs".into(),
                writers: vec![
                    TeamWrite {
                        session_id: a,
                        title: "api work".into(),
                        seq: 1,
                        at: now,
                        entities: Vec::new(),
                    },
                    TeamWrite {
                        session_id: b,
                        title: "ui work".into(),
                        seq: 2,
                        at: now,
                        entities: Vec::new(),
                    },
                ],
            }],
            messages: vec![TeamMessageRow {
                id: "m1".into(),
                from: a,
                from_title: "api work".into(),
                to: b,
                to_title: "ui work".into(),
                kind: PeerKind::Question,
                preview: "who owns Foo?".into(),
                at: now,
                delivered: true,
            }],
        };
        (snapshot, root, a, b)
    }

    #[test]
    fn the_panel_lists_members_shared_files_and_messages() {
        let (snapshot, root, a, _) = snapshot();
        let rows = rows(&snapshot, root, Timestamp::now(), 100);
        let text: Vec<&str> = rows.iter().map(|r| r.text.as_str()).collect();
        assert!(
            text[0].starts_with("3 sessions · 1 running · 1 file written by several"),
            "{text:?}"
        );
        assert!(
            text.iter()
                .any(|t| t.starts_with("▶ coder") && t.contains("edit_file · 3 files")),
            "{text:?}"
        );
        assert!(text.iter().any(|t| t.starts_with("✓ lite")));
        assert!(text.iter().any(|t| t.starts_with("⚠ src/x.rs")
            && t.contains("api work")
            && t.contains("ui work")));
        assert!(
            text.iter()
                .any(|t| t.contains("api work → ui work · question · who owns Foo?"))
        );
        // Only workers open; the chat itself does not.
        let clickable: Vec<_> = rows.iter().filter_map(|r| r.worker).collect();
        assert!(clickable.contains(&a) && !clickable.contains(&root));
    }

    #[test]
    fn rows_are_cut_to_the_width_and_never_wrap() {
        let (snapshot, root, ..) = snapshot();
        for row in rows(&snapshot, root, Timestamp::now(), 24) {
            let cells: usize = row.text.chars().map(|c| c.width().unwrap_or(0)).sum();
            assert!(cells <= 24, "{:?}", row.text);
        }
    }
}
