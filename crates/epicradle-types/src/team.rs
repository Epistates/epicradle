//! What the sessions of one chat tree (a chat and the workers it started, and theirs) can know
//! about each other: who is running, which files each one wrote, and the messages they send.
//!
//! The kernel derives all of it from what it already records (tool snapshots, worker sessions),
//! so a person and a model see the same facts. The terminal UI, the web UI and the `team` tool
//! all read a [`TeamSnapshot`].

use std::fmt;
use std::str::FromStr;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::ids::SessionId;

/// What a peer message is for. It decides how the receiver is told, not what it may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PeerKind {
    /// A fact the receiver may want: a finding, a decision, a file now stable.
    #[default]
    Note,
    /// Something the sender needs answered.
    Question,
    /// The reply to a question (`reply_to` names it).
    Answer,
    /// Work the sender passes on, with what the receiver needs to take it up.
    Handoff,
    /// A risk the receiver should not walk into: a conflicting edit, a broken build.
    Warning,
}

impl PeerKind {
    /// Lowercase label matching serialization.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Note => "note",
            Self::Question => "question",
            Self::Answer => "answer",
            Self::Handoff => "handoff",
            Self::Warning => "warning",
        }
    }
}

impl fmt::Display for PeerKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for PeerKind {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "note" | "info" => Ok(Self::Note),
            "question" | "ask" => Ok(Self::Question),
            "answer" | "reply" => Ok(Self::Answer),
            "handoff" | "hand_off" => Ok(Self::Handoff),
            "warning" | "warn" => Ok(Self::Warning),
            other => Err(format!(
                "unknown message kind `{other}`: use note, question, answer, handoff or warning"
            )),
        }
    }
}

/// Where a session is in its work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TeamState {
    /// A turn is running.
    Running,
    /// No turn is running; the session can be sent more work.
    Idle,
    /// Finished and put away.
    Archived,
}

impl TeamState {
    /// Lowercase label matching serialization.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Idle => "idle",
            Self::Archived => "archived",
        }
    }
}

/// One session in the tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamMember {
    pub session_id: SessionId,
    /// What it was asked to do, shortened.
    pub title: String,
    /// `coder`, `lite`, `reviewer`, `orchestrator`; `None` for the chat itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
    /// The session that started it; `None` for the root chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<SessionId>,
    pub state: TeamState,
    /// The tool it is running right now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_tool: Option<String>,
    /// Files it wrote, newest first, up to a small cap.
    #[serde(default)]
    pub files: Vec<String>,
    /// How many files it wrote in all.
    #[serde(default)]
    pub files_total: usize,
    /// Messages waiting for it to read.
    #[serde(default)]
    pub unread: usize,
}

/// One write to one file by one session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamWrite {
    pub session_id: SessionId,
    pub title: String,
    /// The event number of the write in that session's log.
    pub seq: u64,
    pub at: Timestamp,
    /// The functions, methods and types that write changed, by name, when the file is a
    /// language the code graph parses. Empty otherwise.
    #[serde(default)]
    pub entities: Vec<String>,
}

/// A file written by at least one session in the tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamFile {
    pub path: String,
    /// The latest write by each session, newest first.
    pub writers: Vec<TeamWrite>,
}

impl TeamFile {
    /// More than one session wrote it.
    #[must_use]
    pub fn contested(&self) -> bool {
        self.writers.len() > 1
    }

    /// Entities (by name) that more than one session changed: the edits that really collide,
    /// as opposed to two sessions working on different parts of the same file.
    #[must_use]
    pub fn clashing(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for (i, w) in self.writers.iter().enumerate() {
            for name in &w.entities {
                let others = self
                    .writers
                    .iter()
                    .enumerate()
                    .any(|(j, o)| j != i && o.entities.contains(name));
                if others && !out.contains(&name.as_str()) {
                    out.push(name);
                }
            }
        }
        out
    }
}

/// A message as the board remembers it, for views.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamMessageRow {
    pub id: String,
    pub from: SessionId,
    pub from_title: String,
    pub to: SessionId,
    pub to_title: String,
    pub kind: PeerKind,
    /// The first line or so of the body.
    pub preview: String,
    pub at: Timestamp,
    /// The receiver has read it.
    pub delivered: bool,
}

/// Everything one chat tree knows about itself right now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct TeamSnapshot {
    /// The chat the tree hangs from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<SessionId>,
    pub members: Vec<TeamMember>,
    pub files: Vec<TeamFile>,
    /// The latest messages, oldest first.
    pub messages: Vec<TeamMessageRow>,
}

impl TeamSnapshot {
    /// Files more than one session wrote.
    pub fn contested(&self) -> impl Iterator<Item = &TeamFile> {
        self.files.iter().filter(|f| f.contested())
    }

    /// Members with a turn running.
    #[must_use]
    pub fn running(&self) -> usize {
        self.members
            .iter()
            .filter(|m| m.state == TeamState::Running)
            .count()
    }
}

/// A label safe inside a quoted Mermaid node: one line, no markup, no quotes.
fn mermaid_text(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .take(60)
        .collect::<String>()
        .replace('"', "'")
        .replace('#', "＃")
        .replace('<', "‹")
        .replace('>', "›")
        .replace('&', "＆")
        .replace('|', "¦")
}

impl TeamSnapshot {
    /// The tree as a Mermaid flowchart that says something: who started whom (solid), who told
    /// whom what (dotted, with the kind), and the files more than one session wrote (hexagons
    /// tied to each writer). Running sessions are filled; idle ones are plain.
    #[must_use]
    pub fn to_mermaid(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::from("flowchart LR\n");
        let index = |id: SessionId| self.members.iter().position(|m| m.session_id == id);
        for (i, m) in self.members.iter().enumerate() {
            let glyph = match m.state {
                TeamState::Running => "▶",
                TeamState::Idle => "·",
                TeamState::Archived => "✓",
            };
            let who = m.class.as_deref().unwrap_or("chat");
            let mut label = format!("{glyph} {who} · {}", mermaid_text(&m.title));
            if let Some(tool) = &m.active_tool {
                let _ = write!(label, "<br/>{}", mermaid_text(tool));
            }
            if m.files_total > 0 {
                let _ = write!(
                    label,
                    "<br/>{} file{} written",
                    m.files_total,
                    if m.files_total == 1 { "" } else { "s" }
                );
            }
            let _ = writeln!(out, "  s{i}[\"{label}\"]");
            if m.state == TeamState::Running {
                let _ = writeln!(out, "  class s{i} running");
            }
        }
        for (i, m) in self.members.iter().enumerate() {
            if let Some(parent) = m.parent.and_then(index) {
                let _ = writeln!(out, "  s{parent} --> s{i}");
            }
        }
        let recent = self.messages.len().saturating_sub(12);
        for message in &self.messages[recent..] {
            if let (Some(from), Some(to)) = (index(message.from), index(message.to)) {
                let _ = writeln!(out, "  s{from} -. {} .-> s{to}", message.kind);
            }
        }
        for (n, file) in self.contested().take(8).enumerate() {
            let _ = writeln!(out, "  f{n}{{{{\"{}\"}}}}", mermaid_text(&file.path));
            for writer in &file.writers {
                if let Some(i) = index(writer.session_id) {
                    let _ = writeln!(out, "  s{i} === f{n}");
                }
            }
        }
        out.push_str("  classDef running fill:#2d6a4f,color:#fff\n");
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_parse_by_name_and_by_common_alias() {
        assert_eq!("warn".parse::<PeerKind>(), Ok(PeerKind::Warning));
        assert_eq!(" Question ".parse::<PeerKind>(), Ok(PeerKind::Question));
        assert!(
            "shout"
                .parse::<PeerKind>()
                .unwrap_err()
                .contains("use note")
        );
        assert_eq!(PeerKind::default(), PeerKind::Note);
    }

    #[test]
    fn the_mermaid_graph_shows_spawns_messages_and_contested_files() {
        let (root, a, b) = (SessionId::new(), SessionId::new(), SessionId::new());
        let member =
            |id, parent, class: Option<&str>, title: &str, state, tool: Option<&str>| TeamMember {
                session_id: id,
                title: title.into(),
                class: class.map(Into::into),
                parent,
                state,
                active_tool: tool.map(Into::into),
                files: vec!["src/x.rs".into()],
                files_total: 1,
                unread: 0,
            };
        let now = Timestamp::now();
        let write = |id, title: &str| TeamWrite {
            session_id: id,
            title: title.into(),
            seq: 1,
            at: now,
            entities: Vec::new(),
        };
        let snapshot = TeamSnapshot {
            root: Some(root),
            members: vec![
                member(root, None, None, "the \"lead\" <b>", TeamState::Idle, None),
                member(
                    a,
                    Some(root),
                    Some("coder"),
                    "api",
                    TeamState::Running,
                    Some("edit_file"),
                ),
                member(b, Some(root), Some("lite"), "ui", TeamState::Idle, None),
            ],
            files: vec![TeamFile {
                path: "src/x.rs".into(),
                writers: vec![write(a, "api"), write(b, "ui")],
            }],
            messages: vec![TeamMessageRow {
                id: "m1".into(),
                from: a,
                from_title: "api".into(),
                to: b,
                to_title: "ui".into(),
                kind: PeerKind::Question,
                preview: "who owns Foo?".into(),
                at: now,
                delivered: false,
            }],
        };
        let text = snapshot.to_mermaid();
        assert!(text.starts_with("flowchart LR"), "{text}");
        assert!(
            text.contains("s0 --> s1") && text.contains("s0 --> s2"),
            "{text}"
        );
        assert!(text.contains("s1 -. question .-> s2"), "{text}");
        assert!(
            text.contains("s1 === f0") && text.contains("s2 === f0"),
            "{text}"
        );
        assert!(
            text.contains("class s1 running") && text.contains("edit_file"),
            "{text}"
        );
        assert!(
            !text.contains("<b>") && !text.contains("\"lead\""),
            "{text}"
        );
    }
}
