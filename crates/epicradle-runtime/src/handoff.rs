//! A handoff: what a chat knew, written so another chat, or the same one after a crash, a clear
//! or a restart, can carry on. It is built from the chat's event log, not from what the model
//! remembers, so it is there even when the model never wrote one.
//!
//! The file holds text for a person and, at the end, the same facts as JSON in a comment. The
//! text is for reading and diffing; the JSON is what a later chat restores (the checklist
//! most of all).

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use epicradle_policy::SecretRedactor;
use epicradle_types::{
    ChecklistItem, ChecklistStatus, EventEnvelope, EventKind, FinishReason, ToolCallId,
};
use serde::{Deserialize, Serialize};

/// A copy of the handoff written last, for people and tools that want one fixed path. Nothing
/// reads it while the folder below has handoffs.
pub const HANDOFF_FILE: &str = ".epicradle/state/handoff.md";

/// Where the handoffs of a workspace are kept: one file per chat, named after the chat, so a chat
/// only ever rewrites its own and cannot destroy another's.
pub const HANDOFF_DIR: &str = ".epicradle/state/handoffs";

/// The newest handoffs are always kept, whatever their age or state.
const KEEP_NEWEST: usize = 3;
/// Handoffs beyond this many (newest first) are removed, unless the work in them is unfinished.
const KEEP_FINISHED: usize = 10;
/// Handoffs with unfinished work are kept up to this many.
const KEEP_UNFINISHED: usize = 20;
/// A handoff older than this many days is removed, unless the work in it is unfinished.
const MAX_AGE_DAYS: i64 = 14;
/// Unfinished work is removed when older than this many days.
const MAX_UNFINISHED_AGE_DAYS: i64 = 60;

const MARKER_START: &str = "<!-- epicradle-handoff v1";
const MARKER_END: &str = "-->";
const MAX_GOAL_CHARS: usize = 600;
const MAX_FILES: usize = 60;
const MAX_COMMANDS: usize = 25;
const MAX_COMMAND_CHARS: usize = 160;
/// How the message that opens a chat from a handoff starts. A chat that begins with it is a
/// continuation, and its own handoff says which chat it continues.
const CONTINUE_PREFIX: &str = "Continue the work described in this handoff";

/// One command the chat ran, and whether it worked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandRun {
    pub command: String,
    pub ok: bool,
}

/// The facts a handoff carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handoff {
    /// The chat it describes.
    pub session_id: String,
    /// When it was written (UTC, RFC 3339).
    pub written_at: String,
    /// What the user first asked for.
    pub goal: String,
    /// The model's checklist, all items.
    pub checklist: Vec<ChecklistItem>,
    /// Files the chat changed, oldest first.
    pub files_touched: Vec<String>,
    /// The latest shell commands and their outcome: what was checked, and what failed.
    pub commands: Vec<CommandRun>,
    /// What was left hanging: a prompt that never got an answer, a turn that did not finish.
    pub open_items: Vec<String>,
    /// The item being worked on, or the first not started.
    pub next_step: Option<String>,
    /// The chat whose handoff this chat was opened from, when it was. That handoff is then
    /// superseded by this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continues: Option<String>,
}

fn clip(text: &str, max: usize) -> String {
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= max {
        return one_line;
    }
    let mut out: String = one_line.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// The goal and the source chat of a message made by [`Handoff::as_prompt`]; for any other
/// message, the message itself and no source.
fn unwrap_continuation(prompt: &str) -> (String, Option<String>) {
    if !prompt.starts_with(CONTINUE_PREFIX) {
        return (prompt.to_owned(), None);
    }
    let from = prompt
        .find("from chat `")
        .map(|at| &prompt[at + "from chat `".len()..])
        .and_then(|rest| rest.split('`').next())
        .filter(|id| !id.is_empty())
        .map(str::to_owned);
    let goal = prompt
        .find("## Goal\n\n")
        .map(|at| &prompt[at + "## Goal\n\n".len()..])
        .and_then(|rest| rest.split("\n\n## ").next())
        .filter(|goal| *goal != "(no request recorded)")
        .unwrap_or_default();
    (goal.to_owned(), from)
}

impl Handoff {
    /// Nothing to hand over: no request, checklist, changed file or command. Such a chat writes
    /// no handoff, so a new chat that has done nothing cannot replace a good one.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.goal.is_empty()
            && self.checklist.is_empty()
            && self.files_touched.is_empty()
            && self.commands.is_empty()
    }

    /// When the chat last did something (the time of its last event).
    fn when(&self) -> Option<jiff::Timestamp> {
        self.written_at.parse().ok()
    }

    /// Whether the checklist still has work in it.
    fn unfinished(&self) -> bool {
        self.checklist
            .iter()
            .any(|item| item.status != ChecklistStatus::Done)
    }

    /// Builds the handoff of `session_id` from its events, oldest first.
    #[must_use]
    pub fn from_events(session_id: &str, events: &[EventEnvelope]) -> Self {
        let mut goal = String::new();
        let mut checklist: Vec<ChecklistItem> = Vec::new();
        let mut files: Vec<String> = Vec::new();
        let mut requested: HashMap<ToolCallId, String> = HashMap::new();
        let mut commands: Vec<CommandRun> = Vec::new();
        let mut asking: HashMap<ToolCallId, String> = HashMap::new();
        let mut last_finish: Option<FinishReason> = None;
        let mut turn_open = false;
        let mut written_at = String::new();
        let mut continues: Option<String> = None;

        for env in events {
            written_at = env.timestamp.to_string();
            match &env.kind {
                EventKind::TurnStarted {
                    user_prompt,
                    refused: None,
                    ..
                } => {
                    let (text, from) = unwrap_continuation(user_prompt);
                    if continues.is_none() {
                        continues = from;
                    }
                    if goal.is_empty() {
                        goal = clip(&text, MAX_GOAL_CHARS);
                    }
                    turn_open = true;
                }
                EventKind::TurnCompleted { finish_reason, .. } => {
                    last_finish = Some(*finish_reason);
                    turn_open = false;
                }
                EventKind::ChecklistUpdated { items, .. } => checklist.clone_from(items),
                EventKind::FileSnapshot { path, .. } => {
                    if !files.contains(path) {
                        files.push(path.clone());
                    }
                }
                EventKind::ToolCallRequested { call, .. } if call.name == "shell" => {
                    if let Some(command) = call
                        .arguments
                        .get("command")
                        .and_then(serde_json::Value::as_str)
                    {
                        requested.insert(call.id, clip(command, MAX_COMMAND_CHARS));
                    }
                }
                EventKind::ToolCallCompleted {
                    call_id, output, ..
                } => {
                    if let Some(command) = requested.remove(call_id) {
                        commands.push(CommandRun {
                            command,
                            ok: !output.is_error,
                        });
                    }
                }
                EventKind::ApprovalRequested {
                    call_id, reason, ..
                } => {
                    asking.insert(*call_id, clip(reason, 200));
                }
                EventKind::ApprovalResolved { call_id, .. } => {
                    asking.remove(call_id);
                }
                _ => {}
            }
        }

        let mut open_items: Vec<String> = asking
            .into_values()
            .map(|reason| format!("Waiting for an answer to a prompt: {reason}"))
            .collect();
        open_items.sort();
        if turn_open {
            open_items.push("A turn was still running when this was written.".into());
        } else if let Some(reason) = last_finish
            && !matches!(reason, FinishReason::Stop | FinishReason::ToolUse)
        {
            open_items.push(format!(
                "The last turn ended early ({}).",
                finish_words(reason)
            ));
        }

        let next_step = checklist
            .iter()
            .find(|i| i.status == ChecklistStatus::InProgress)
            .or_else(|| {
                checklist
                    .iter()
                    .find(|i| i.status == ChecklistStatus::Pending)
            })
            .map(|i| i.text.clone());

        if files.len() > MAX_FILES {
            files.drain(..files.len() - MAX_FILES);
        }
        if commands.len() > MAX_COMMANDS {
            commands.drain(..commands.len() - MAX_COMMANDS);
        }
        Self {
            session_id: session_id.to_owned(),
            written_at,
            goal,
            checklist,
            files_touched: files,
            commands,
            open_items,
            next_step,
            continues,
        }
    }

    /// The file's text: for a person first, then the same facts as JSON in a comment.
    /// Secrets are removed from all of it.
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = String::from("# Handoff\n\n");
        let _ = writeln!(
            out,
            "Written {} from chat `{}`. A new chat can pick this up with `/handoff pull`.\n",
            if self.written_at.is_empty() {
                "just now"
            } else {
                &self.written_at
            },
            self.session_id
        );
        if let Some(from) = &self.continues {
            let _ = writeln!(out, "It carries on from the handoff of chat `{from}`.\n");
        }
        out.push_str("## Goal\n\n");
        out.push_str(if self.goal.is_empty() {
            "(no request recorded)"
        } else {
            &self.goal
        });
        out.push_str("\n\n## Checklist\n\n");
        if self.checklist.is_empty() {
            out.push_str("(none)\n");
        }
        for item in &self.checklist {
            let mark = match item.status {
                ChecklistStatus::Done => "[x]",
                ChecklistStatus::InProgress => "[>]",
                ChecklistStatus::Pending => "[ ]",
            };
            let _ = writeln!(out, "- {mark} {}", item.text);
        }
        out.push_str("\n## Next step\n\n");
        out.push_str(
            self.next_step
                .as_deref()
                .unwrap_or("(nothing left on the checklist)"),
        );
        out.push_str("\n\n## Files changed\n\n");
        if self.files_touched.is_empty() {
            out.push_str("(none)\n");
        }
        for file in &self.files_touched {
            let _ = writeln!(out, "- `{file}`");
        }
        out.push_str("\n## Commands run\n\nThese show what was checked and what failed.\n\n");
        if self.commands.is_empty() {
            out.push_str("(none)\n");
        }
        for run in &self.commands {
            let _ = writeln!(
                out,
                "- {} `{}`",
                if run.ok { "ok  " } else { "FAIL" },
                run.command
            );
        }
        out.push_str("\n## Left open\n\n");
        if self.open_items.is_empty() {
            out.push_str("(nothing)\n");
        }
        for item in &self.open_items {
            let _ = writeln!(out, "- {item}");
        }
        // `<!--` and `-->` can only be inside a JSON string, where `\u003c` and `\u003e` mean
        // the same, so the comment cannot be closed or reopened by what the user typed.
        let json = serde_json::to_string_pretty(self)
            .unwrap_or_default()
            .replace("<!--", "\\u003c!--")
            .replace("-->", "--\\u003e");
        let _ = write!(out, "\n{MARKER_START}\n{json}\n{MARKER_END}\n");
        SecretRedactor::redact(&out).text
    }

    /// The facts in a handoff file, or `None` when the file holds none.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let start = text.rfind(MARKER_START)? + MARKER_START.len();
        let body = &text[start..];
        let end = body.rfind(MARKER_END)?;
        serde_json::from_str(body[..end].trim()).ok()
    }

    /// The message that opens a chat that carries on from this handoff.
    #[must_use]
    pub fn as_prompt(&self) -> String {
        let text = self.render();
        // The JSON block is for the program. The model reads the text above it.
        let visible = text
            .rfind(MARKER_START)
            .map_or(text.as_str(), |at| text[..at].trim_end());
        format!(
            "{CONTINUE_PREFIX} from an earlier chat. Its checklist is restored, so keep it up to date with update_checklist. Check the state of the files before relying on it: the handoff says what was done, not what is true now.\n\n{visible}"
        )
    }
}

fn finish_words(reason: FinishReason) -> &'static str {
    match reason {
        FinishReason::Cancelled => "cancelled",
        FinishReason::BudgetExceeded => "a budget limit",
        FinishReason::Failed => "an error",
        FinishReason::StepLimit => "the step limit",
        FinishReason::MaxTokens => "the output limit",
        FinishReason::Stop | FinishReason::ToolUse => "finished",
    }
}

/// The path of the copy of the handoff written last.
#[must_use]
pub fn handoff_path(workspace: &Path) -> PathBuf {
    workspace.join(HANDOFF_FILE)
}

/// The folder with one handoff per chat.
#[must_use]
pub fn handoffs_dir(workspace: &Path) -> PathBuf {
    workspace.join(HANDOFF_DIR)
}

/// The file of the chat `session_id`.
#[must_use]
pub fn chat_handoff_path(workspace: &Path, session_id: &str) -> PathBuf {
    let name: String = session_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let name = if name.is_empty() { "chat".into() } else { name };
    handoffs_dir(workspace).join(format!("{name}.md"))
}

fn write_whole(workspace: &Path, path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let rel = path
        .strip_prefix(workspace)
        .map_err(std::io::Error::other)?;
    let path = epicradle_harness::workspace::confined(workspace, rel)?;
    let dir = path.parent().expect("handoff has a parent");
    std::fs::create_dir_all(dir)?;
    // Concurrent chats also update the same latest copy. Give each writer
    // its own private staging file in the destination directory.
    let mut staged = tempfile::NamedTempFile::new_in(dir)?;
    staged.write_all(text.as_bytes())?;
    staged.persist(path).map_err(|e| e.error)?;
    Ok(())
}

/// Writes the handoff of its chat to that chat's own file, whole or not at all (a crash during
/// the write leaves the previous one), refreshes the copy at [`HANDOFF_FILE`], and removes the
/// handoffs that are no longer worth keeping (see [`prune_handoffs`]). Returns the chat's file.
///
/// # Errors
/// When the folder or file cannot be written, or when the handoff is empty (nothing to hand
/// over). Removing old files never fails the write.
pub fn write_handoff(workspace: &Path, handoff: &Handoff) -> std::io::Result<PathBuf> {
    if handoff.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "nothing to hand over yet: no request, checklist, file change or command in this chat",
        ));
    }
    let text = handoff.render();
    let path = chat_handoff_path(workspace, &handoff.session_id);
    write_whole(workspace, &path, &text)?;
    // The copy is a convenience; the per-chat file is the record.
    let _ = write_whole(workspace, &handoff_path(workspace), &text);
    prune_handoffs(workspace, &handoff.session_id, jiff::Timestamp::now());
    Ok(path)
}

/// A handoff file and what it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredHandoff {
    pub path: PathBuf,
    pub handoff: Handoff,
}

/// Every handoff of the workspace, newest first. Files that are not handoffs are skipped.
#[must_use]
pub fn list_handoffs(workspace: &Path) -> Vec<StoredHandoff> {
    let Ok(entries) = epicradle_harness::workspace::confined(workspace, Path::new(HANDOFF_DIR))
        .and_then(std::fs::read_dir)
    else {
        return Vec::new();
    };
    let mut found: Vec<StoredHandoff> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .filter_map(|path| {
            let handoff = Handoff::parse(&std::fs::read_to_string(&path).ok()?)?;
            Some(StoredHandoff { path, handoff })
        })
        .collect();
    found.sort_by(|a, b| {
        b.handoff
            .when()
            .cmp(&a.handoff.when())
            .then_with(|| a.path.cmp(&b.path))
    });
    found
}

/// Removes the handoffs that are no longer worth keeping. Never the file of `current`, the
/// chat that is writing, and never the newest few. Of the rest, a handoff goes when a later chat
/// has carried on from it (it is superseded), when it is older than 14 days or
/// beyond the newest 10. A handoff with unfinished checklist items lasts longer
/// (up to 60 days and 20 files) unless superseded.
pub fn prune_handoffs(workspace: &Path, current: &str, now: jiff::Timestamp) {
    let all = list_handoffs(workspace);
    let superseded: Vec<&str> = all
        .iter()
        .filter_map(|stored| stored.handoff.continues.as_deref())
        .collect();
    for (rank, stored) in all.iter().enumerate() {
        let handoff = &stored.handoff;
        if handoff.session_id == current || rank < KEEP_NEWEST {
            continue;
        }
        let age_days = handoff.when().map_or(i64::MAX, |when| {
            (now.as_second() - when.as_second()) / 86_400
        });
        let unfinished = handoff.unfinished();
        let (max_rank, max_age) = if unfinished {
            (KEEP_UNFINISHED, MAX_UNFINISHED_AGE_DAYS)
        } else {
            (KEEP_FINISHED, MAX_AGE_DAYS)
        };
        if superseded.contains(&handoff.session_id.as_str())
            || rank >= max_rank
            || age_days > max_age
        {
            let _ = std::fs::remove_file(&stored.path);
        }
    }
}

/// The handoffs a chat can pick up: those of other chats, newest first. A workspace that only
/// has the older single file at [`HANDOFF_FILE`] offers that.
#[must_use]
pub fn pullable_handoffs(workspace: &Path, current: &str) -> Vec<StoredHandoff> {
    let mut all = list_handoffs(workspace);
    all.retain(|stored| stored.handoff.session_id != current);
    if all.is_empty()
        && let Ok(text) = epicradle_harness::workspace::confined(workspace, Path::new(HANDOFF_FILE))
            .and_then(std::fs::read_to_string)
        && let Some(handoff) = Handoff::parse(&text)
        && handoff.session_id != current
    {
        all.push(StoredHandoff {
            path: handoff_path(workspace),
            handoff,
        });
    }
    all
}

/// The handoff of another chat: the newest, or the `pick`th (counting from 1) of
/// [`pullable_handoffs`].
///
/// # Errors
/// A message when there is none, or `pick` is out of range.
pub fn pick_handoff(
    workspace: &Path,
    current: &str,
    pick: Option<usize>,
) -> Result<StoredHandoff, String> {
    let mut all = pullable_handoffs(workspace, current);
    if all.is_empty() {
        return Err(format!(
            "No handoff to pick up: there is none from another chat in {HANDOFF_DIR}. Write one with /handoff in that chat."
        ));
    }
    let n = pick.unwrap_or(1);
    if n == 0 || n > all.len() {
        return Err(format!(
            "There is no handoff number {n}: {} to choose from. See them with /handoff list.",
            all.len()
        ));
    }
    Ok(all.swap_remove(n - 1))
}

/// A numbered list of the handoffs a chat can pick up, newest first, for `/handoff list`.
#[must_use]
pub fn describe_handoffs(workspace: &Path, current: &str) -> String {
    let all = pullable_handoffs(workspace, current);
    if all.is_empty() {
        return "No handoffs from other chats. Write one with /handoff in a chat.".into();
    }
    let mut out = String::from("Handoffs from other chats (newest first):\n");
    for (n, stored) in all.iter().enumerate() {
        let h = &stored.handoff;
        let done = h
            .checklist
            .iter()
            .filter(|i| i.status == ChecklistStatus::Done)
            .count();
        let goal = if h.goal.is_empty() {
            "(no request recorded)"
        } else {
            &h.goal
        };
        let _ = writeln!(
            out,
            "{}. {} · {} · checklist {}/{} done · {}",
            n + 1,
            h.written_at,
            h.session_id,
            done,
            h.checklist.len(),
            clip(goal, 70)
        );
    }
    out.push_str("Pick one with /handoff pull <number>; /handoff pull takes the first.");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use epicradle_types::{EventId, SessionId, ToolCall, ToolOutput, TrustLevel, TurnId};
    use serde_json::json;

    fn env(seq: u64, session: SessionId, kind: EventKind) -> EventEnvelope {
        EventEnvelope {
            seq,
            id: EventId::new(),
            session_id: session,
            parent_seq: None,
            timestamp: "2026-12-17T20:00:00Z".parse().unwrap(),
            kind,
        }
    }

    fn output(is_error: bool) -> ToolOutput {
        ToolOutput {
            content: String::new(),
            is_error,
            trust: TrustLevel::WorkspaceData,
            diff: None,
            images: Vec::new(),
        }
    }

    #[test]
    fn a_handoff_round_trips_and_names_the_next_step() {
        let session = SessionId::new();
        let turn = TurnId::new();
        let ok = ToolCall::new(
            ToolCallId::new(),
            "shell",
            json!({ "command": "cargo check" }),
        );
        let bad = ToolCall::new(
            ToolCallId::new(),
            "shell",
            json!({ "command": "cargo test" }),
        );
        let events = vec![
            env(
                1,
                session,
                EventKind::TurnStarted {
                    turn_id: turn,
                    user_prompt: "Add a   handoff\nto the app".into(),
                    images: Vec::new(),
                    refused: None,
                },
            ),
            env(
                2,
                session,
                EventKind::ChecklistUpdated {
                    turn_id: turn,
                    items: vec![
                        ChecklistItem {
                            text: "write it".into(),
                            status: ChecklistStatus::Done,
                        },
                        ChecklistItem {
                            text: "test it".into(),
                            status: ChecklistStatus::Pending,
                        },
                    ],
                },
            ),
            env(
                3,
                session,
                EventKind::FileSnapshot {
                    turn_id: turn,
                    repository: None,
                    path: "src/a.rs".into(),
                    before: None,
                    after: None,
                },
            ),
            env(
                4,
                session,
                EventKind::ToolCallRequested {
                    turn_id: turn,
                    call: ok.clone(),
                },
            ),
            env(
                5,
                session,
                EventKind::ToolCallCompleted {
                    turn_id: turn,
                    call_id: ok.id,
                    tool_name: "shell".into(),
                    output: output(false),
                    duration_ms: 1,
                    full_output: None,
                },
            ),
            env(
                6,
                session,
                EventKind::ToolCallRequested {
                    turn_id: turn,
                    call: bad.clone(),
                },
            ),
            env(
                7,
                session,
                EventKind::ToolCallCompleted {
                    turn_id: turn,
                    call_id: bad.id,
                    tool_name: "shell".into(),
                    output: output(true),
                    duration_ms: 1,
                    full_output: None,
                },
            ),
            env(
                8,
                session,
                EventKind::TurnCompleted {
                    turn_id: turn,
                    finish_reason: FinishReason::Cancelled,
                },
            ),
        ];
        let handoff = Handoff::from_events(&session.to_string(), &events);
        assert_eq!(handoff.goal, "Add a handoff to the app");
        assert_eq!(handoff.next_step.as_deref(), Some("test it"));
        assert_eq!(handoff.files_touched, ["src/a.rs"]);
        assert_eq!(
            handoff.commands,
            [
                CommandRun {
                    command: "cargo check".into(),
                    ok: true
                },
                CommandRun {
                    command: "cargo test".into(),
                    ok: false
                },
            ]
        );
        assert_eq!(
            handoff.open_items,
            ["The last turn ended early (cancelled)."]
        );

        let text = handoff.render();
        assert!(text.contains("- [x] write it"), "{text}");
        assert!(text.contains("- [ ] test it"), "{text}");
        assert!(text.contains("FAIL `cargo test`"), "{text}");
        assert_eq!(Handoff::parse(&text), Some(handoff.clone()));

        let prompt = handoff.as_prompt();
        assert!(prompt.contains("update_checklist"));
        assert!(prompt.contains("- [ ] test it"));
        assert!(
            !prompt.contains("epicradle-handoff v1"),
            "the JSON is not for the model"
        );
    }

    #[test]
    fn an_unanswered_prompt_and_a_missing_file_are_reported() {
        let session = SessionId::new();
        let turn = TurnId::new();
        let call = ToolCallId::new();
        let events = vec![
            env(
                1,
                session,
                EventKind::TurnStarted {
                    turn_id: turn,
                    user_prompt: "go".into(),
                    images: Vec::new(),
                    refused: None,
                },
            ),
            env(
                2,
                session,
                EventKind::ApprovalRequested {
                    turn_id: turn,
                    call_id: call,
                    tool_name: "shell".into(),
                    reason: "shell `cargo test`".into(),
                    risk: epicradle_types::RiskLevel::Medium,
                    intent: None,
                    detail: None,
                    suggested_prefix: None,
                    access: None,
                },
            ),
        ];
        let handoff = Handoff::from_events("s", &events);
        assert_eq!(handoff.open_items.len(), 2, "{:?}", handoff.open_items);
        assert!(handoff.open_items[0].contains("shell `cargo test`"));

        let dir = tempfile::tempdir().unwrap();
        let err = pick_handoff(dir.path(), "other", None).unwrap_err();
        assert!(err.contains("No handoff to pick up"), "{err}");
        let path = write_handoff(dir.path(), &handoff).unwrap();
        assert!(path.starts_with(handoffs_dir(dir.path())), "{path:?}");
        assert!(handoff_path(dir.path()).exists(), "the copy of the newest");
        assert_eq!(
            pick_handoff(dir.path(), "other", None).unwrap().handoff,
            handoff
        );
        // A chat never picks up its own handoff.
        assert!(pick_handoff(dir.path(), "s", None).is_err());
        std::fs::write(&path, "# my notes").unwrap();
        assert_eq!(list_handoffs(dir.path()).len(), 0);
    }

    fn stored(session: &str, when: &str, open: bool, continues: Option<&str>) -> Handoff {
        Handoff {
            session_id: session.into(),
            written_at: when.into(),
            goal: format!("goal of {session}"),
            checklist: vec![ChecklistItem {
                text: "step".into(),
                status: if open {
                    ChecklistStatus::Pending
                } else {
                    ChecklistStatus::Done
                },
            }],
            files_touched: Vec::new(),
            commands: Vec::new(),
            open_items: Vec::new(),
            next_step: None,
            continues: continues.map(str::to_owned),
        }
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut found: Vec<String> = list_handoffs(dir)
            .into_iter()
            .map(|s| s.handoff.session_id)
            .collect();
        found.sort();
        found
    }

    #[test]
    fn concurrent_writers_publish_only_whole_handoffs() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path();
        let now = jiff::Timestamp::now().to_string();
        let records: Vec<_> = (0..8)
            .map(|i| stored(&i.to_string(), &now, true, None))
            .collect();
        std::thread::scope(|scope| {
            for record in &records {
                scope.spawn(move || write_handoff(ws, record).unwrap());
            }
        });
        let latest = std::fs::read_to_string(handoff_path(ws)).unwrap();
        assert!(records.contains(&Handoff::parse(&latest).unwrap()));
        assert_eq!(list_handoffs(ws).len(), records.len());
    }

    #[test]
    fn linked_state_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".epicradle")).unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join(".epicradle/state")).unwrap();
        let record = stored("s", "2026-12-17T10:00:00Z", true, None);
        assert!(write_handoff(dir.path(), &record).is_err());
        assert!(std::fs::read_dir(outside.path()).unwrap().next().is_none());
    }

    #[test]
    fn each_chat_keeps_its_own_file_and_an_empty_chat_writes_none() {
        let dir = tempfile::tempdir().unwrap();
        let a = stored("a", "2026-12-17T10:00:00Z", true, None);
        let b = stored("b", "2026-12-17T11:00:00Z", true, None);
        write_handoff(dir.path(), &a).unwrap();
        write_handoff(dir.path(), &b).unwrap();
        // Writing b again does not touch a.
        write_handoff(dir.path(), &b).unwrap();
        assert_eq!(names(dir.path()), ["a", "b"]);

        // The newest other chat comes first; `pick` chooses another.
        let from_c = |pick| {
            pick_handoff(dir.path(), "c", pick)
                .unwrap()
                .handoff
                .session_id
        };
        assert_eq!(from_c(None), "b");
        assert_eq!(from_c(Some(2)), "a");
        assert!(pick_handoff(dir.path(), "c", Some(3)).is_err());
        assert!(pick_handoff(dir.path(), "c", Some(0)).is_err());
        let listing = describe_handoffs(dir.path(), "c");
        assert!(
            listing.contains("1. ") && listing.contains("goal of b"),
            "{listing}"
        );
        assert!(!describe_handoffs(dir.path(), "a").contains("goal of a"));

        // A chat with nothing to hand over writes nothing and leaves the others alone.
        let empty = Handoff::from_events("fresh", &[]);
        assert!(empty.is_empty());
        let err = write_handoff(dir.path(), &empty).unwrap_err();
        assert!(err.to_string().contains("nothing to hand over"), "{err}");
        assert_eq!(names(dir.path()), ["a", "b"]);
        let newest = std::fs::read_to_string(handoff_path(dir.path())).unwrap();
        assert!(newest.contains("goal of b"));
    }

    #[test]
    fn old_superseded_and_surplus_handoffs_are_removed_but_unfinished_work_lasts() {
        let dir = tempfile::tempdir().unwrap();
        let now: jiff::Timestamp = "2026-12-17T12:00:00Z".parse().unwrap();
        let put = |h: &Handoff| {
            write_whole(
                dir.path(),
                &chat_handoff_path(dir.path(), &h.session_id),
                &h.render(),
            )
            .unwrap();
        };
        // Newest first by time. Three newest are always kept.
        put(&stored("n1", "2026-12-17T11:00:00Z", false, None));
        put(&stored("n2", "2026-12-17T10:00:00Z", false, None));
        put(&stored("n3", "2026-12-17T09:00:00Z", false, None));
        // Finished and old, finished and 3 days old but superseded, finished and recent.
        put(&stored("old_done", "2026-11-01T00:00:00Z", false, None));
        put(&stored("old_open", "2026-11-01T00:00:00Z", true, None));
        put(&stored("ancient_open", "2026-08-01T00:00:00Z", true, None));
        put(&stored("first", "2026-12-14T00:00:00Z", false, None));
        put(&stored(
            "second",
            "2026-12-15T00:00:00Z",
            false,
            Some("first"),
        ));
        put(&stored("recent_done", "2026-12-16T00:00:00Z", false, None));
        prune_handoffs(dir.path(), "second", now);
        assert_eq!(
            names(dir.path()),
            ["n1", "n2", "n3", "old_open", "recent_done", "second"],
            "superseded `first`, `old_done` and `ancient_open` go"
        );

        // More than ten finished ones: the surplus goes, never the writer's own.
        let dir2 = tempfile::tempdir().unwrap();
        for n in 0..14 {
            let h = stored(
                &format!("c{n:02}"),
                &format!("2026-12-17T{n:02}:00:00Z"),
                false,
                None,
            );
            write_whole(
                dir2.path(),
                &chat_handoff_path(dir2.path(), &h.session_id),
                &h.render(),
            )
            .unwrap();
        }
        prune_handoffs(dir2.path(), "c00", now);
        let kept = names(dir2.path());
        assert_eq!(kept.len(), 11, "{kept:?}");
        assert!(kept.contains(&"c00".to_owned()) && kept.contains(&"c13".to_owned()));
    }

    #[test]
    fn a_chat_opened_from_a_handoff_says_which_one_and_keeps_its_goal() {
        let source = stored("old-chat", "2026-12-17T10:00:00Z", true, None);
        let prompt = source.as_prompt();
        let session = SessionId::new();
        let turn = TurnId::new();
        let events = vec![env(
            1,
            session,
            EventKind::TurnStarted {
                turn_id: turn,
                user_prompt: prompt,
                images: Vec::new(),
                refused: None,
            },
        )];
        let carried = Handoff::from_events(&session.to_string(), &events);
        assert_eq!(carried.continues.as_deref(), Some("old-chat"));
        assert_eq!(carried.goal, "goal of old-chat");
        assert!(
            carried
                .render()
                .contains("carries on from the handoff of chat `old-chat`")
        );
        assert_eq!(Handoff::parse(&carried.render()), Some(carried));
    }
}
