//! Pure TEA (The Elm Architecture) UI state, messages, commands, and Ratatui rendering.

use std::fmt::Write as _;
use std::time::Duration;

use epicradle_codeintel::{Diagnostic, DiagnosticSeverity, RepoMap};
use epicradle_mcp::McpSnapshot;
use epicradle_policy::PolicySnapshot;
use epicradle_runtime::{ApprovalGrant, ApprovalMode, QuestionReply, build_briefing_markdown};
use epicradle_storage::{SessionSearchHit, SessionSummary};
use epicradle_swarm::{NodeStatus, SpecDag};
use epicradle_types::{
    ActionCard, ApprovalDecision, ApprovalSettlement, ArtifactId, ArtifactRecord, AttentionLevel,
    BudgetLedger, CardId, ChannelBridgeRecord, ChecklistItem, ChecklistStatus, ContextBundle,
    CrewmateRecord, DeployTargetKind, DeploymentRecord, EventEnvelope, EventKind, FinishReason,
    HarnessTree, MemoryFact, MemoryFactId, MemoryTier, MeshNodeRecord, MissionRecord,
    ModelInputSource, NodeCapabilities, PolicyEffect, QuestionOption, QuestionOutcome, RiskLevel,
    ScheduleRecord, SessionId, SharedCrewPrincipal, ToolCallId, TurnId,
};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Offset, Position, Rect, Spacing};
use ratatui::style::{Style, Stylize};
use ratatui::symbols::merge::MergeStrategy;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{
    Block, BorderType, Cell as TableCell, Clear, Gauge, List, ListItem, ListState, Paragraph, Row,
    Shadow, Sparkline, Table, TableState, Wrap, dimmed,
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::effects::{TransitionState, lerp_color};
use crate::hitmap::{HitMap, RegionId, Track};
use crate::theme::{Theme, ThemePreset};

mod activity;
mod allow;
mod cells;
mod markdown;
mod syntax;
pub(crate) mod voice;
mod voice_menu;
mod widgets;
use voice::Phase;
use voice_menu::Field;
mod conversation;
pub use conversation::TranscriptState;
mod diagrams;
mod inspector;
mod manage;
mod question;
mod team;
pub(crate) mod workers;
use epicradle_types::AgentClass;

// These rows are already wrapped. Slice before rendering so large reviews
// and diffs can scroll beyond the u16 offset accepted by Paragraph.
pub(crate) fn visible_rows(lines: Vec<Line<'_>>, offset: usize, height: u16) -> Paragraph<'_> {
    Paragraph::new(Text::from_iter(
        lines.into_iter().skip(offset).take(usize::from(height)),
    ))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PalettePage {
    #[default]
    Commands,
    Roles,
    Models(AgentClass),
    Effort,
    Voice,
    VoiceTiming,
    VoicePick(Field, bool),
    Rewind,
    ConfirmRewind(u64),
    Prompts,
    /// The theme chooser: the highlighted theme is shown while you move; Enter keeps it, Esc
    /// goes back to the one you had.
    Themes,
}

/// A restore of workspace files that waits for `/rewind confirm`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PendingRestore {
    /// Files as they were at an event number.
    Event(u64),
    /// A saved checkpoint, by id.
    Checkpoint(String),
}

/// Where the operator is going while a turn runs. Going there stops the turn, so the first
/// request only asks and the same request again confirms.
#[derive(Debug, Clone, PartialEq, Eq)]
enum LeaveTarget {
    NewChat,
    Chat(SessionId),
}

/// The first line of an approval prompt: how risky the step is, said for what it does.
fn approval_headline(req: &PendingApproval) -> String {
    if let Some(access) = &req.access {
        return if access.write {
            "Wants to read and write a folder outside the workspace".into()
        } else {
            "Wants to read a folder outside the workspace".into()
        };
    }
    let shell = matches!(req.tool_name.as_str(), "shell" | "bg_process");
    match (req.risk, shell) {
        (RiskLevel::Low, true) => "Low risk (a read-only command)".into(),
        (RiskLevel::Low, false) => "Low risk (reads only)".into(),
        (RiskLevel::Medium, true) => "Medium risk (runs a command in the sandbox)".into(),
        (RiskLevel::Medium, false) => {
            if matches!(
                req.tool_name.as_str(),
                "write_file" | "edit_file" | "apply_patch" | "file_manage"
            ) {
                "Medium risk (changes files in the workspace)".into()
            } else {
                "Medium risk".into()
            }
        }
        (RiskLevel::High, _) => {
            "High risk (runs commands, reaches the network or leaves the workspace)".into()
        }
    }
}

// Slice on grapheme boundaries. Both the text and cursor must use terminal cells.
fn cell_prefix(text: &str, width: usize) -> &str {
    let mut remaining = width;
    for (i, g) in text.grapheme_indices(true) {
        let Some(next) = remaining.checked_sub(cells::advance(width - remaining, g)) else {
            return &text[..i];
        };
        remaining = next;
    }
    text
}

/// How many bytes of `text` (one line, no newline) make the next row of `width` cells.
///
/// A row ends after a space when one falls inside the row, so a word is not cut in two. With no
/// space, it ends after a `/` or `-`, so a long path breaks at a folder. With neither, the row is
/// cut where it is full. Rows are contiguous slices of the text: the break space stays at the end
/// of its row, where it takes no room that shows.
fn wrap_len(text: &str, width: usize) -> usize {
    let width = width.max(1);
    let hard = cell_prefix(text, width).len();
    if hard == text.len() {
        return text.len();
    }
    // The cell just past a full row may be the space that ends the last word.
    let window_end = text[hard..]
        .chars()
        .next()
        .filter(|c| *c != '\t' && c.is_whitespace())
        .map_or(hard, |c| hard + c.len_utf8());
    let window = &text[..window_end];
    let mut after_space = None;
    let mut after_punct = None;
    for (i, c) in window.char_indices() {
        if c.is_whitespace() {
            after_space = Some(i + c.len_utf8());
        } else if matches!(c, '/' | '-') {
            after_punct = Some(i + c.len_utf8());
        }
    }
    // Breaking right after leading spaces (an indent) would leave an empty row.
    let worth = |end: usize| !text[..end].trim().is_empty();
    if let Some(end) = after_space.filter(|end| worth(*end)) {
        return end;
    }
    if let Some(end) = after_punct.filter(|end| *end > 0 && *end < window_end) {
        return end;
    }
    if hard == 0 {
        return text.graphemes(true).next().map_or(0, str::len);
    }
    hard
}

/// Wraps `text` into rows of `width` cells, breaking at spaces where it can. Every row is a
/// slice of `text`, and the rows of a line follow each other without a gap.
pub(crate) fn cell_rows(text: &str, width: usize) -> impl Iterator<Item = &str> {
    text.split('\n').flat_map(move |line| {
        let mut rest = Some(line.trim_end_matches('\r'));
        std::iter::from_fn(move || {
            let s = rest.take()?;
            let len = wrap_len(s, width);
            if len < s.len() {
                rest = Some(&s[len..]);
            }
            Some(&s[..len])
        })
    })
}

/// Longest body shown in the raw preview of a finished entry.
const MAX_RAW_PREVIEW_BYTES: usize = 16 * 1024;

fn truncate_to_boundary(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Builds the preview lines, with the spinner in front of the first one.
fn preview_rows<'a>(spinner: &'a str, rows: Vec<&'a str>, style: Style) -> Text<'a> {
    Text::from(
        rows.into_iter()
            .enumerate()
            .map(|(i, row)| {
                if i == 0 && !spinner.is_empty() {
                    Line::from(vec![
                        Span::raw(spinner),
                        Span::styled(cells::expand(row), style),
                    ])
                } else {
                    Line::styled(cells::expand(row), style)
                }
            })
            .collect::<Vec<_>>(),
    )
}

const STREAM_TICK_RATE: Duration = Duration::from_millis(80);
const TRANSITION_TICK_RATE: Duration = Duration::from_millis(40);
/// Delay before a newly shown approval prompt accepts its a / s / d keys.
const APPROVAL_KEY_DELAY: Duration = Duration::from_millis(400);
/// A prompt that arrives within this long of the last keystroke in the composer is held back.
const TYPING_GRACE: Duration = Duration::from_millis(1500);
/// With a draft in the composer, a prompt stays held until the user has not typed for this long.
const DRAFT_IDLE: Duration = Duration::from_secs(8);
const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

/// Active UI presentation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UiMode {
    /// Alt-screen multi-pane Workspace (default; full SGR mouse, hover, drag splitters).
    #[default]
    Workspace,
    /// Bottom-anchored Raw inline viewport (`ScrollByRegion` scrollback, SGR mouse OFF).
    Raw,
}

/// Interactive panes inside [`UiMode::Workspace`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PaneId {
    /// Streaming conversation & tool cards.
    Conversation,
    /// Tabbed X-Ray / Diffs / Policy / Events drawer.
    Inspector,
    /// Multi-line prompt composer.
    Composer,
}

/// Tabs inside the right-hand inspector drawer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InspectorTab {
    /// `c1..c8` budget breakdown, token sparkline, provenance table, and file preview.
    ContextXRay,
    /// Unified diffs captured from `FileSnapshot`s / `ToolOutput::diff` plus CAS rewind.
    Diffs,
    /// Embedded Cedar policy engine posture, trust toggle, redactions, and audit log.
    Policy,
    /// Live event-sourced log entries (`seq`, kind, JSON detail) plus session forking.
    Events,
    /// `PageRank` repo-map, symbol outlines, MCP pack router status, and Cargo diagnostics.
    CodeIntel,
    /// Unified Spec DAG planner & bounded parallel Swarm execution monitor.
    Swarm,
    /// Persistent Crewmates (`Front-Desk` loop) and provenance-tiered `MemoryFact`s.
    Crew,
    /// Durable multi-node Missions, 2-tier reactive Schedules, Artifacts, and Deployments.
    Missions,
    /// Federated Crew Mesh peers, capabilities, Shared Crew principals, and Channel bridges.
    Mesh,
}

impl InspectorTab {
    /// Ordered list of inspector tabs.
    pub const ALL: [Self; 9] = [
        Self::ContextXRay,
        Self::Diffs,
        Self::Policy,
        Self::Events,
        Self::CodeIntel,
        Self::Swarm,
        Self::Crew,
        Self::Missions,
        Self::Mesh,
    ];

    /// The tab's label.
    pub const fn title(self) -> &'static str {
        match self {
            Self::ContextXRay => "X-Ray",
            Self::Diffs => "Diffs",
            Self::Policy => "Policy",
            Self::Events => "Events",
            Self::CodeIntel => "Code",
            Self::Swarm => "Workers",
            Self::Crew => "Crew",
            Self::Missions => "Missions",
            Self::Mesh => "Mesh",
        }
    }
}

/// Starting points that suit any repository. A label that starts with `/` in the prompt
/// column runs that command instead of sending text.
const EXAMPLE_PROMPTS: &[(&str, &str)] = &[
    (
        "Explain this project",
        "Give me a short tour of this project: what it does, how it is organized, and how to build and test it.",
    ),
    (
        "Find likely bugs",
        "Look through the code for likely bugs or risky spots and explain what you find. Do not change anything yet.",
    ),
    (
        "Suggest improvements",
        "Suggest the three most useful improvements to this project, with the reason for each.",
    ),
];

/// Role/kind of one item rendered in the conversation stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscriptKind {
    /// User prompt entry.
    User,
    /// Link to a delegated session.
    Worker(SessionId),
    /// Assistant prose entry.
    Assistant,
    /// Collapsible thinking trace.
    Thinking { expanded: bool },
    /// Collapsible tool execution card.
    Tool {
        name: String,
        is_error: bool,
        expanded: bool,
        detail: String,
        request: String,
        occurrences: usize,
        duration_ms: u64,
    },
    /// Welcome / system notice (supports clickable starter chips when `show_quick_actions` is set).
    System { show_quick_actions: bool },
}

/// One entry in the session transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptEntry {
    /// Display header / summary line.
    pub title: String,
    /// Body text.
    pub body: String,
    /// Entry classification.
    pub kind: TranscriptKind,
    /// Whether this entry has already been pushed to raw inline scrollback.
    pub flushed_to_scrollback: bool,
}

/// A message typed while a turn was running, waiting to be read by it or sent after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedMessage {
    /// What the user typed.
    pub text: String,
    /// Identifies the message here, whether or not the kernel holds it yet.
    pub local: u64,
    /// The kernel's id for it once the kernel holds it, so it can be taken back before the turn
    /// reads it. `None` while it is only waiting here.
    pub id: Option<u64>,
}

/// Active approval modal payload shown to the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingApproval {
    /// Turn identifier.
    pub turn_id: TurnId,
    /// Tool call identifier.
    pub call_id: ToolCallId,
    /// Tool requesting authorization.
    pub tool_name: String,
    /// Target path or command summary.
    pub reason: String,
    /// Risk badge.
    pub risk: RiskLevel,
    /// Plain-English summary of why the agent is requesting execution.
    pub intent: Option<String>,
    /// Bounded redacted preview of the script, command, or file mutation.
    pub detail: Option<String>,
    /// Command prefix that "Allow prefix" would allow for good, for example `cargo test`.
    pub suggested_prefix: Option<String>,
    /// Set when the request is for a folder outside the workspace.
    pub access: Option<epicradle_types::FolderAccess>,
}

impl PendingApproval {
    fn offers_session(&self) -> bool {
        self.access.is_some()
            || (!self.tool_name.ends_with(" (sibling)")
                && !matches!(
                    self.tool_name.as_str(),
                    "task_run" | "request_effort" | "web_search" | "web_fetch"
                ))
    }
}

/// A question from the model that the operator is answering. It sits beside the
/// [`PendingApproval`] that holds its place in the queue of prompts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingQuestion {
    /// The question, in one sentence.
    pub question: String,
    /// Choices the model offered. The operator can always type another answer.
    pub options: Vec<QuestionOption>,
    /// Whether more than one choice may be picked.
    pub multi_select: bool,
    /// The worker that is asking, when it is not the chat itself.
    pub asker: Option<String>,
    /// The highlighted choice.
    pub selected: usize,
    /// The choices picked so far when `multi_select` is set.
    pub picked: std::collections::BTreeSet<usize>,
    /// What the operator has typed instead of picking a choice.
    pub typed: String,
}

impl PendingQuestion {
    /// Starts an unanswered question.
    #[must_use]
    pub fn new(
        question: String,
        options: Vec<QuestionOption>,
        multi_select: bool,
        asker: Option<String>,
    ) -> Self {
        Self {
            question,
            options,
            multi_select,
            asker,
            selected: 0,
            picked: std::collections::BTreeSet::new(),
            typed: String::new(),
        }
    }

    /// The answer the keys so far make, or `None` when nothing is chosen or typed.
    fn answer(&self) -> Option<String> {
        let typed = self.typed.trim();
        if !typed.is_empty() {
            return Some(typed.to_owned());
        }
        if self.options.is_empty() {
            return None;
        }
        if self.multi_select {
            let mut chosen: Vec<usize> = self.picked.iter().copied().collect();
            if chosen.is_empty() {
                chosen.push(self.selected);
            }
            let labels: Vec<&str> = chosen
                .into_iter()
                .filter_map(|i| self.options.get(i))
                .map(|o| o.label.as_str())
                .collect();
            return Some(labels.join(", "));
        }
        self.options.get(self.selected).map(|o| o.label.clone())
    }
}

/// Captured diff entry rendered in the Diffs inspector tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffRecord {
    /// Short label (e.g. `write_file`).
    pub label: String,
    /// Unified diff text.
    pub unified: String,
    /// Exact pending snapshot identity, absolute for siblings. Never inferred from diff text.
    pub undo_path: Option<String>,
}

impl DiffRecord {
    /// Only durable snapshot events can supply a rewind target.
    pub fn path(&self) -> Option<&str> {
        self.undo_path.as_deref()
    }
}

/// Compact event summary stored for the Events tab & session forking.
#[derive(Debug, Clone, PartialEq)]
pub struct EventRecord {
    /// Monotonic persisted sequence number.
    pub seq: u64,
    /// Discriminant name.
    pub kind_name: String,
    /// The event payload. Its pretty JSON is only built when the row is selected.
    pub kind: EventKind,
}

impl EventRecord {
    /// Pretty JSON representation of the payload.
    pub fn pretty_json(&self) -> String {
        serde_json::to_string_pretty(&self.kind).unwrap_or_else(|_| format!("{:?}", self.kind))
    }
}

/// Most event rows the Events tab keeps. Older rows are dropped in blocks of
/// [`EVENT_LOG_TRIM`], so a long session cannot grow the list or the per-frame work.
const MAX_EVENT_RECORDS: usize = 2000;
const EVENT_LOG_TRIM: usize = 256;

/// Active mouse splitter drag target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragTarget {
    /// Dragging left/right pane boundary.
    Vertical,
    /// Dragging conversation/composer boundary.
    Horizontal,
    /// Scrub through the transcript.
    Transcript,
    /// Drag without activating the highlighted row.
    Scroll(Track, usize),
}

/// Palette / slash command definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaletteAction {
    /// Heading `/help` lists the command under.
    pub group: &'static str,
    /// Display title.
    pub title: &'static str,
    /// Slash alias.
    pub slash: &'static str,
    /// Shortcut hint.
    pub shortcut: &'static str,
    /// Dispatch identifier.
    pub key: &'static str,
}

/// Other names that run a command in [`PALETTE_ACTIONS`]. They are accepted but not listed.
const SLASH_ALIASES: &[(&str, &str)] = &[
    ("/sessions", "/resume"),
    ("/quit", "/exit"),
    ("/q", "/exit"),
    ("/models", "/model"),
    ("/swarm", "/workers"),
    ("/new", "/clear"),
    ("/session", "/resume"),
];

/// The canonical name of a typed command.
fn canonical_slash(word: &str) -> &str {
    SLASH_ALIASES
        .iter()
        .find(|(alias, _)| *alias == word)
        .map_or(word, |(_, name)| name)
}

const PALETTE_ACTIONS: &[PaletteAction] = &[
    PaletteAction {
        group: "Chat",
        title: "Show every command and key",
        slash: "/help",
        shortcut: "?",
        key: "help",
    },
    PaletteAction {
        group: "Chat",
        title: "Start a new chat",
        slash: "/clear",
        shortcut: "",
        key: "clear_chat",
    },
    PaletteAction {
        group: "Chat",
        title: "Resume or search earlier chats",
        slash: "/resume",
        shortcut: "Ctrl+O",
        key: "open_sessions",
    },
    PaletteAction {
        group: "Chat",
        title: "Search and jump to one of your prompts",
        slash: "/prompts",
        shortcut: "Ctrl+P",
        key: "prompts",
    },
    PaletteAction {
        group: "Chat",
        title: "Search tool calls, failures and output",
        slash: "/tools",
        shortcut: "Ctrl+L",
        key: "tools",
    },
    PaletteAction {
        group: "Chat",
        title: "Fold tool calls and close results",
        slash: "/fold",
        shortcut: "Alt+←",
        key: "fold_tools",
    },
    PaletteAction {
        group: "Chat",
        title: "Show individual tool calls",
        slash: "/unfold",
        shortcut: "Alt+→",
        key: "unfold_tools",
    },
    PaletteAction {
        group: "Chat",
        title: "Toggle full-width chat",
        slash: "/focus",
        shortcut: "Alt+0",
        key: "focus",
    },
    PaletteAction {
        group: "Chat",
        title: "Copy the latest assistant reply",
        slash: "/copy",
        shortcut: "Ctrl+Y",
        key: "copy",
    },
    PaletteAction {
        group: "Chat",
        title: "Copy the latest tool call and its output",
        slash: "/copy-tool",
        shortcut: "",
        key: "copy_tool",
    },
    PaletteAction {
        group: "Chat",
        title: "Follow the newest messages",
        slash: "/follow",
        shortcut: "End",
        key: "follow_last",
    },
    PaletteAction {
        group: "Chat",
        title: "Compact this chat's history (recent messages are kept)",
        slash: "/compact",
        shortcut: "",
        key: "compact_session",
    },
    PaletteAction {
        group: "Chat",
        title: "Treat this chat as clean again after reviewing the outside content it read",
        slash: "/untaint",
        shortcut: "",
        key: "untaint_session",
    },
    PaletteAction {
        group: "Chat",
        title: "Notes kept above the composer and never sent: start a message with #, then /drafts <number> to edit one",
        slash: "/drafts",
        shortcut: "",
        key: "drafts",
    },
    PaletteAction {
        group: "Chat",
        title: "Write this chat's handoff (goal, checklist, files, commands) for the next chat",
        slash: "/handoff",
        shortcut: "",
        key: "handoff",
    },
    PaletteAction {
        group: "Chat",
        title: "Carry on from the newest handoff of another chat: restore its checklist and send it as the first message",
        slash: "/handoff pull",
        shortcut: "",
        key: "handoff_pull",
    },
    PaletteAction {
        group: "Chat",
        title: "List the handoffs of other chats (pick one with /handoff pull <number>)",
        slash: "/handoff list",
        shortcut: "",
        key: "handoff_list",
    },
    PaletteAction {
        group: "Chat",
        title: "Save this chat as a Markdown file",
        slash: "/export",
        shortcut: "",
        key: "export_session",
    },
    PaletteAction {
        group: "Chat",
        title: "Show spend, context use and turn limits",
        slash: "/meter",
        shortcut: "",
        key: "session_meter",
    },
    PaletteAction {
        group: "Models and approvals",
        title: "Allow a folder outside the workspace or a command ahead of time (/allow <folder> or /allow command <cmd>)",
        slash: "/allow",
        shortcut: "",
        key: "allow",
    },
    PaletteAction {
        group: "Models and approvals",
        title: "Choose orchestrator, coder, lite, reviewer, STT and TTS models",
        slash: "/model",
        shortcut: "",
        key: "models",
    },
    PaletteAction {
        group: "Models and approvals",
        title: "Dictation, polish and spoken summaries",
        slash: "/voice",
        shortcut: "Ctrl+V",
        key: "voice",
    },
    PaletteAction {
        group: "Models and approvals",
        title: "Choose reasoning effort for this session",
        slash: "/effort",
        shortcut: "",
        key: "effort",
    },
    PaletteAction {
        group: "Models and approvals",
        title: "Other model settings: /set speed, service_tier, inference_geo, verbosity, web_search, x_search, web_fetch, file_search, code_execution, refusal_fallback",
        slash: "/set",
        shortcut: "",
        key: "model_setting",
    },
    PaletteAction {
        group: "Models and approvals",
        title: "Add or change an LM Studio server: /studio NAME URL",
        slash: "/studio",
        shortcut: "",
        key: "studio",
    },
    PaletteAction {
        group: "Models and approvals",
        title: "Ask before changing files or running commands",
        slash: "/ask",
        shortcut: "Header",
        key: "mode_ask",
    },
    PaletteAction {
        group: "Models and approvals",
        title: "Plan mode: read-only, nothing is changed",
        slash: "/plan",
        shortcut: "Header",
        key: "mode_plan",
    },
    PaletteAction {
        group: "Models and approvals",
        title: "Auto mode: run without asking in a trusted workspace",
        slash: "/auto",
        shortcut: "Header",
        key: "mode_auto",
    },
    PaletteAction {
        group: "Models and approvals",
        title: "Remove a standing approval (listed in Policy): /revoke N",
        slash: "/revoke",
        shortcut: "",
        key: "revoke_grant",
    },
    PaletteAction {
        group: "History and files",
        title: "Go back to before one of your prompts",
        slash: "/rewind",
        shortcut: "",
        key: "rewind_prompt",
    },
    PaletteAction {
        group: "History and files",
        title: "List saved checkpoints",
        slash: "/checkpoints",
        shortcut: "",
        key: "list_checkpoints",
    },
    PaletteAction {
        group: "History and files",
        title: "Save a checkpoint of the workspace: /checkpoint NAME",
        slash: "/checkpoint",
        shortcut: "",
        key: "capture_checkpoint",
    },
    PaletteAction {
        group: "History and files",
        title: "See what restoring an event would change: /preview N",
        slash: "/preview",
        shortcut: "",
        key: "preview_rewind",
    },
    PaletteAction {
        group: "Inspect",
        title: "Inspector: context X-Ray",
        slash: "/xray",
        shortcut: "Alt+1",
        key: "tab_xray",
    },
    PaletteAction {
        group: "Inspect",
        title: "Inspector: file changes",
        slash: "/diff",
        shortcut: "Alt+2",
        key: "tab_diffs",
    },
    PaletteAction {
        group: "Inspect",
        title: "Inspector: policy, trust and standing approvals",
        slash: "/policy",
        shortcut: "Alt+3",
        key: "tab_policy",
    },
    PaletteAction {
        group: "Inspect",
        title: "Inspector: event log",
        slash: "/events",
        shortcut: "Alt+4",
        key: "tab_events",
    },
    PaletteAction {
        group: "Inspect",
        title: "Inspector: code map, tool servers and diagnostics",
        slash: "/map",
        shortcut: "Alt+5",
        key: "tab_code",
    },
    PaletteAction {
        group: "Inspect",
        title: "Show the model's checklist for this chat",
        slash: "/checklist",
        shortcut: "",
        key: "show_checklist",
    },
    PaletteAction {
        group: "Inspect",
        title: "Inspector: workers",
        slash: "/workers",
        shortcut: "Alt+6",
        key: "tab_swarm",
    },
    PaletteAction {
        group: "Inspect",
        title: "Inspector: crew and memory",
        slash: "/crew",
        shortcut: "Alt+7",
        key: "tab_crew",
    },
    PaletteAction {
        group: "Inspect",
        title: "Inspector: missions, schedules and deployments",
        slash: "/missions",
        shortcut: "Alt+8",
        key: "tab_missions",
    },
    PaletteAction {
        group: "Inspect",
        title: "Inspector: other machines and channels",
        slash: "/mesh",
        shortcut: "Alt+9",
        key: "tab_mesh",
    },
    PaletteAction {
        group: "Inspect",
        title: "Browse worker, task and conversation diagrams",
        slash: "/mermaid",
        shortcut: "",
        key: "swarm_mermaid",
    },
    PaletteAction {
        group: "Inspect",
        title: "Open the inbox of requests waiting for you",
        slash: "/inbox",
        shortcut: "Ctrl+B",
        key: "toggle_inbox",
    },
    PaletteAction {
        group: "Inspect",
        title: "Post a summary of waiting requests in the chat",
        slash: "/briefing",
        shortcut: "",
        key: "emit_briefing",
    },
    PaletteAction {
        group: "Tools",
        title: "Check the workspace for compiler errors",
        slash: "/diag",
        shortcut: "",
        key: "run_diag",
    },
    PaletteAction {
        group: "Tools",
        title: "Reload the MCP tool servers",
        slash: "/mcp",
        shortcut: "",
        key: "refresh_mcp",
    },
    PaletteAction {
        group: "Tools",
        title: "Reload crew, missions, mesh and inbox",
        slash: "/refresh",
        shortcut: "Ctrl+R",
        key: "refresh_control_plane",
    },
    PaletteAction {
        group: "Tools",
        title: "Open or hide the sandboxed console: /shell COMMAND",
        slash: "/shell",
        shortcut: "Ctrl+T",
        key: "toggle_shell",
    },
    PaletteAction {
        group: "Tools",
        title: "Run the built-in self-checks",
        slash: "/eval",
        shortcut: "",
        key: "run_eval",
    },
    PaletteAction {
        group: "Tools",
        title: "Draft improvements to this workspace's instructions from saved lessons",
        slash: "/evolve",
        shortcut: "",
        key: "evolve_harness",
    },
    PaletteAction {
        group: "Tools",
        title: "Save lessons from this chat for future chats",
        slash: "/reflect",
        shortcut: "",
        key: "reflect_session",
    },
    PaletteAction {
        group: "View",
        title: "Switch between Workspace view and Raw view",
        slash: "/raw",
        shortcut: "Ctrl+G",
        key: "toggle_mode",
    },
    PaletteAction {
        group: "View",
        title: "Choose a theme (the list previews each one)",
        slash: "/theme",
        shortcut: "Header",
        key: "choose_theme",
    },
    PaletteAction {
        group: "Quit",
        title: "Quit epiCradle",
        slash: "/exit",
        shortcut: "Ctrl+C",
        key: "quit",
    },
];

/// How a policy decision is coloured in the Policy tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AuditTone {
    /// Allowed.
    Good,
    /// Waiting for the person.
    Open,
    /// Refused.
    Bad,
}

/// The word the Policy tab shows for a decision. A request for approval says how it ended: an
/// earlier approval covered it (`STANDING`, nobody was asked), or the person allowed or declined.
const fn audit_badge(
    effect: PolicyEffect,
    settled: Option<ApprovalSettlement>,
) -> (&'static str, AuditTone) {
    match (effect, settled) {
        (PolicyEffect::Allow, _) => ("ALLOW", AuditTone::Good),
        (PolicyEffect::Deny, _) => ("DENY", AuditTone::Bad),
        (PolicyEffect::RequireApproval, None) => ("ASK", AuditTone::Open),
        (PolicyEffect::RequireApproval, Some(ApprovalSettlement::Standing)) => {
            ("STANDING", AuditTone::Good)
        }
        (PolicyEffect::RequireApproval, Some(ApprovalSettlement::Approved)) => {
            ("APPROVED", AuditTone::Good)
        }
        (PolicyEffect::RequireApproval, Some(ApprovalSettlement::Declined)) => {
            ("DECLINED", AuditTone::Bad)
        }
    }
}

/// One standing approval in plain words.
fn grant_text(grant: &ApprovalGrant) -> String {
    match grant {
        ApprovalGrant::Worker { worker, grant, .. } => {
            let held = match &**grant {
                ApprovalGrant::Tool { tool } => format!("every `{tool}` call"),
                ApprovalGrant::Prefix { tool, prefix } => {
                    format!("`{prefix} …` commands in `{tool}`")
                }
                other => grant_text(other),
            };
            format!("{held}, held by worker “{worker}”")
        }
        ApprovalGrant::Tool { tool } => format!("every `{tool}` call in this chat"),
        ApprovalGrant::Prefix { tool, prefix } => {
            format!("`{prefix} …` commands in `{tool}` in this chat")
        }
        ApprovalGrant::AlwaysCommand { prefix } => {
            format!("`{prefix} …` commands, always on this workspace")
        }
        ApprovalGrant::Folder {
            path,
            write,
            always,
        } => format!(
            "{} `{path}`, {}",
            if *write {
                "reading and writing"
            } else {
                "reading"
            },
            if *always {
                "always on this workspace"
            } else {
                "in this chat"
            }
        ),
    }
}

/// What an approval mode means, in a few words.
const fn approval_mode_text(mode: ApprovalMode) -> &'static str {
    match mode {
        ApprovalMode::AskAllMutating => "Ask (you approve changes and commands)",
        ApprovalMode::ReadOnlyPlan => "Plan (read-only, nothing is changed)",
        ApprovalMode::AutoApproveAll => "Auto (runs without asking in a trusted workspace)",
    }
}

/// Pure UI state following Ratatui's TEA pattern.
#[derive(Debug, Clone)]
pub struct Model {
    pub(crate) voice: voice::Voice,
    /// Active session id.
    pub session_id: SessionId,
    /// Active model name.
    pub model_name: String,
    /// Result of the most recent local model discovery, if attempted.
    pub(crate) effort: Option<epicradle_types::Effort>,
    pub model_status: &'static str,
    /// Estimated tokens in the next request of this chat, and the model's window. Zero until
    /// first measured. This is the size of the conversation now, not what the chat has used in
    /// all: compaction lowers it.
    context_tokens: u64,
    context_window: u64,
    usage_incomplete: bool,
    default_limits: epicradle_types::BudgetLimits,
    /// Current presentation mode (`Workspace` default or `Raw`).
    pub mode: UiMode,
    /// Focused pane in Workspace mode.
    pub active_pane: PaneId,
    /// Selected tab in the inspector drawer.
    pub inspector_tab: InspectorTab,
    browser: Option<inspector::Browser>,
    pane_text: inspector::PaneText,
    grant_offset: usize,
    /// Compiled `c1..c8` context bundle for X-Ray.
    pub context_bundle: ContextBundle,
    /// Loaded canonical harness file tree for live X-Ray preview.
    pub harness_tree: HarnessTree,
    /// Live policy, sandbox and trust snapshot.
    pub policy_snapshot: PolicySnapshot,
    /// Standing approvals given in this chat (and command prefixes), listed in the Policy tab.
    pub grants: Vec<ApprovalGrant>,
    /// An approval was just answered with a standing allow. The list needs a fresh look.
    grants_dirty: bool,
    /// Cached `PageRank` repository structural map.
    pub repo_map: RepoMap,
    /// Selected row inside `repo_map.ranked_files`.
    pub selected_map_file: usize,
    /// Live MCP server pack router snapshot.
    pub mcp_snapshot: McpSnapshot,
    /// Latest compiler diagnostics collected via `/diag` or `[⚑ Diag]`.
    pub diagnostics: Vec<Diagnostic>,
    /// Active or latest Spec DAG executed by the Swarm orchestrator.
    pub swarm_dag: Option<SpecDag>,
    diagrams: diagrams::Diagrams,
    /// Selected node index inside the Swarm Inspector tab.
    pub selected_swarm_node: usize,
    /// Toggleable sandboxed interactive shell drawer visibility.
    pub shell_drawer_open: bool,
    /// Output history lines shown in the Sandboxed Shell Drawer.
    pub shell_history: Vec<String>,
    shell_scroll: usize,
    /// Last command executed in the Sandboxed Shell Drawer.
    pub shell_last_cmd: String,
    /// Active approval mode mirrored from kernel.
    pub approval_mode: ApprovalMode,
    /// Cumulative session budget ledger.
    pub ledger: BudgetLedger,
    /// Token throughput history plotted in the X-Ray `Sparkline`.
    pub token_history: Vec<u64>,
    /// Transcript entries.
    pub entries: Vec<TranscriptEntry>,
    /// Live streaming assistant buffer for the current in-flight turn.
    pub streaming_text: String,
    /// Live streaming thinking buffer for the current in-flight turn.
    pub streaming_thinking: String,
    /// Captured unified diffs for the Diffs tab.
    pub diffs: Vec<DiffRecord>,
    /// Active diff selection index.
    pub selected_diff: usize,
    /// Persisted event records for the Events tab.
    pub events: Vec<EventRecord>,
    /// Selected event index in the Events tab.
    pub selected_event: usize,
    /// Events seen in this chat, including rows dropped from `events`.
    events_total: usize,
    /// Payload JSON of the selected event, built once per selection.
    event_detail: Option<(u64, String)>,
    /// Highest event sequence applied to this model.
    last_event_seq: u64,
    /// Provenance table state in the X-Ray tab.
    pub provenance_state: TableState,
    /// Persistent table scroll state for Recent Cedar Evaluations in the Policy tab.
    pub policy_audit_state: TableState,
    /// Persistent list state for the Events tab.
    pub events_list_state: ListState,
    /// Persistent table state for the `CodeIntel` Repo-Map tab.
    pub repo_map_state: TableState,
    /// Persistent table state for the Swarm Spec Nodes tab.
    pub swarm_table_state: TableState,
    /// Conversation list state (`follow_last()` enabled by default).
    pub transcript_state: TranscriptState,
    transcript_index: conversation::RowIndex,
    /// Wrapped rows of `streaming_text`, kept between frames.
    stream_wrap: conversation::StreamWrap,
    /// Wrapped rows of `streaming_thinking` for the raw preview.
    thinking_wrap: conversation::StreamWrap,
    selection: Option<conversation::Selection>,
    prompt_focus: Option<usize>,
    transcript_height: usize,
    focus_chat: bool,
    /// Vertical scroll offset for inspector sub-views.
    pub inspector_scroll: usize,
    /// Multi-line prompt composer buffer.
    pub input: String,
    /// UTF-8 byte cursor position inside `input`.
    pub cursor_byte: usize,
    /// Submitted prompt history for Up/Down recall in the Composer.
    pub prompt_history: Vec<String>,
    /// Current index inside `prompt_history` during Up/Down recall.
    pub history_cursor: Option<usize>,
    history_draft: String,
    pending_calls: std::collections::HashMap<ToolCallId, activity::Pending>,
    /// Whether a turn is currently executing.
    pub is_busy: bool,
    /// Long commands (compact, eval, export, ...) still running.
    background_work: usize,
    /// Messages typed while a turn was running. The turn reads them between tool calls. Any
    /// it did not read are sent in order when it ends.
    pub queued_prompts: Vec<QueuedMessage>,
    next_queued_local: u64,
    /// Notes saved with a leading `#`. They stay above the composer and are never sent.
    pub drafts: Vec<String>,
    /// Turn-ended events seen whose runner echo ([`Message::TurnFinished`]) is still due.
    turn_end_acks: usize,
    /// The first quit request during a turn cancelled it; the next one exits.
    quit_armed: bool,
    /// Spinner frame index (advances only while `is_busy`).
    pub spinner_tick: usize,
    /// Pending interactive approval prompt, if any.
    pub pending_approval: Option<PendingApproval>,
    /// Set together with `pending_approval` when the prompt is a question from the model.
    pub pending_question: Option<PendingQuestion>,
    /// The reason being typed for denying the approval on screen. `None` while the operator
    /// is choosing an answer, `Some` once they pressed `r` to say why they are denying it.
    pub denial_note: Option<String>,
    /// The model's checklist for this chat, as of the latest event.
    pub checklist: Vec<ChecklistItem>,
    /// When the approval keys start working for the prompt on screen. A key typed into the
    /// composer just as the prompt appears must not approve something the user never read.
    approval_armed_at: Option<std::time::Instant>,
    approval_scroll: usize,
    /// An approval or question that arrived while the user was typing. It waits here, out of
    /// sight of the answer keys, so a keystroke meant for the composer cannot answer it. Tab (or
    /// a pause in typing) brings it up. The kernel keeps waiting for the answer meanwhile.
    pub held_prompt: Option<(PendingApproval, Option<PendingQuestion>)>,
    /// `/untaint` was asked once and waits for a second to confirm.
    untaint_armed: bool,
    /// `[u]` in an approval prompt: armed by the first press, separately from `/untaint`.
    untaint_prompt_armed: bool,
    /// While typing a slash command at an approval, letters are never decision shortcuts.
    approval_slash: Option<String>,
    /// When the user last typed in the composer.
    last_typed_at: Option<std::time::Instant>,
    /// Width in cells of the composer's text area at the last draw, for moving the cursor by
    /// wrapped rows.
    composer_text_width: u16,
    /// Whether the `Ctrl+K` command palette is open.
    pub palette_open: bool,
    palette_page: PalettePage,
    rewind_prompts: Vec<(TurnId, u64, String, bool)>,
    /// Restore named by `/rewind`, waiting for `/rewind confirm`.
    pending_restore: Option<PendingRestore>,
    /// Checkpoint that undoes the latest restore, for `/rewind undo`.
    undo_checkpoint: Option<String>,
    /// Chat switch that is waiting for a second request because it would stop a turn.
    leave_armed: Option<LeaveTarget>,
    pub(crate) workers: workers::WorkerPanel,
    pub(crate) worker_spec: String,
    pub(crate) lite_spec: String,
    pub(crate) reviewer_spec: String,
    discovery_providers: Vec<String>,
    discovered_specs: Option<Vec<String>>,
    /// Command palette filter query.
    pub palette_query: String,
    /// Read-only reference supplied by the CLI, never dispatched as shell input.
    pub cli_catalog: Vec<(String, String)>,
    /// Selected item inside the command palette.
    pub palette_state: ListState,
    /// Whether the `Ctrl+O` session switcher modal is open.
    pub sessions_modal_open: bool,
    /// Live search query typed inside the `Ctrl+O` session switcher modal.
    pub sessions_query: String,
    /// Cached list of persisted sessions shown in the session switcher modal.
    pub sessions_list: Vec<SessionSummary>,
    /// Live SQLite FTS5 search hits for `sessions_query`.
    pub sessions_hits: Vec<SessionSearchHit>,
    /// Selected row inside the session switcher modal.
    pub sessions_selected: usize,
    /// Persistent list scroll state for the Session Switcher modal.
    pub sessions_list_state: ListState,
    /// Selected item inside the `/` slash autocomplete popup.
    pub slash_selected: usize,
    /// Persistent list scroll state for the `/` slash autocomplete popup.
    pub slash_list_state: ListState,
    /// Latest status notice shown in the footer ribbon.
    pub status_line: String,
    /// The theme the operator chose (`Dark` / `Light` / `HighContrast` …). While the chooser is
    /// open the screen shows the highlighted one instead; this stays until Enter.
    pub theme_preset: ThemePreset,
    /// Semantic UI theme, the one on screen.
    pub theme: Theme,
    /// The preset `theme` was built from, so a preview is rebuilt only when it changes.
    theme_shown: ThemePreset,
    /// Idle-safe UI transition decay state (0% idle CPU once expired).
    pub transitions: TransitionState,
    /// Mouse hit-test map refreshed on every `view()`.
    pub hitmap: HitMap,
    /// Currently hovered region under the pointer.
    pub hovered: Option<RegionId>,
    menu_offset: Option<usize>,
    /// Active splitter drag operation.
    pub dragging: Option<DragTarget>,
    /// Left pane width percentage in Workspace mode (`30..=80`).
    pub split_x_pct: u16,
    /// Bottom composer height in rows (`4..=14`).
    pub composer_height: u16,
    /// Last rendered main workspace area (for proportional splitter drag).
    pub last_main_area: Rect,
    /// Last rendered left column area (for vertical composer drag).
    pub last_left_area: Rect,
    /// Whether the terminal window currently holds OS focus.
    pub window_focused: bool,
    /// Live V2 control-plane snapshot projected into Inbox, Crew, Missions, and Mesh views.
    pub control_plane: ControlPlaneSnapshot,
    management: Option<manage::Panel>,
    pub(crate) modal_zoom: bool,
    pub(crate) archives: manage::Archives,
    /// Whether the `Ctrl+B` floating `ActionCard` Inbox modal is open.
    pub inbox_modal_open: bool,
    /// Selected card index in the `Ctrl+B` Inbox modal.
    pub inbox_selected: usize,
    pub(crate) inbox_detail: Option<CardId>,
    pub(crate) inbox_scroll: usize,
    /// Selected action option index on the active Inbox card.
    pub inbox_option_selected: usize,
    /// Persistent list scroll state for the Inbox modal queue.
    pub inbox_list_state: ListState,
    /// Selected Crewmate index in `InspectorTab::Crew`.
    pub selected_crewmate: usize,
    /// Selected `MemoryFact` index in `InspectorTab::Crew`.
    pub selected_memory_fact: usize,
    /// Selected `Mission` index in `InspectorTab::Missions`.
    pub selected_mission: usize,
    /// Selected `Schedule` index in `InspectorTab::Missions`.
    pub selected_schedule: usize,
    /// Selected `Artifact` index in `InspectorTab::Missions`.
    pub selected_artifact: usize,
    /// Selected `MeshNode` index in `InspectorTab::Mesh`.
    pub selected_mesh_node: usize,
    /// Dynamic inline viewport height used in `UiMode::Raw` (`6..=14`).
    pub raw_viewport_height: u16,
}

/// Live V2 control-plane snapshot surfaced across Inbox, Crew, Missions, and Mesh views.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ControlPlaneSnapshot {
    /// Pending [`ActionCard`]s sorted Urgent-first for operator triage.
    pub pending_cards: Vec<ActionCard>,
    /// Persistent Crewmates (`Front-Desk` loop actors).
    pub crewmates: Vec<CrewmateRecord>,
    /// Provenance-tiered [`MemoryFact`]s.
    pub memory_facts: Vec<MemoryFact>,
    /// Registered durable [`MissionRecord`]s.
    pub missions: Vec<MissionRecord>,
    /// Registered 2-tier reactive [`ScheduleRecord`]s.
    pub schedules: Vec<ScheduleRecord>,
    /// Published CAS [`ArtifactRecord`]s.
    pub artifacts: Vec<ArtifactRecord>,
    /// Preview / environment [`DeploymentRecord`]s.
    pub deployments: Vec<DeploymentRecord>,
    /// Federated Crew Mesh peers.
    pub mesh_nodes: Vec<MeshNodeRecord>,
    /// Shared Crew RBAC human principals.
    pub shared_principals: Vec<SharedCrewPrincipal>,
    /// Registered bidirectional channel bridges.
    pub channel_bridges: Vec<ChannelBridgeRecord>,
    /// Detected local hardware and sandbox capabilities.
    pub local_capabilities: Option<NodeCapabilities>,
}

/// Every state transition event handled by [`Model::update`].
#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    /// Result of a mission edit.
    MissionEdited(
        epicradle_types::MissionId,
        jiff::Timestamp,
        epicradle_types::MissionChange,
        Result<(), String>,
    ),
    /// Installed STT and TTS checkpoints from the local client.
    VoiceCatalog(Vec<String>, Vec<String>),
    /// Task, selected checkpoint and loaded model metadata (languages or voices).
    VoiceLoaded(bool, String, Result<(String, Vec<String>), String>),
    /// Toggle microphone capture.
    Dictate,
    /// Local engine selected for this recording.
    VoiceEngine(String),
    /// Provisional speech text, separate from the editable composer.
    VoicePreview(String),
    /// Final local transcript awaiting the optional model rewrite.
    VoicePolishing(String),
    /// Optional transcript and whether polishing fell back to raw text.
    VoiceResult(Result<Option<(String, bool)>, String>),
    /// Search and expand the active inspector tab.
    BrowseInspector,
    /// Save an open X-Ray draft.
    SaveSource,
    /// Copy the last completed assistant response.
    CopyLatest,
    /// Search all user prompts without rewinding.
    OpenPrompts,
    /// Search the requests and results in this chat.
    OpenTools,
    /// Give chat the entire workspace, retaining the split preference.
    ToggleFocus,
    /// Show all individual calls, or fold them back into summaries.
    ShowToolCalls(bool),
    /// Move between prompts, wrapping at the ends.
    CyclePrompt(bool),
    /// Available chat models from configured providers.
    ModelsLoaded(Vec<String>),
    /// Page the conversation independently of composer history.
    PageTranscript(bool),
    /// Insert character at cursor (or palette search when open).
    InputChar(char),
    /// Insert newline inside composer (`Shift+Enter`).
    InputNewline,
    /// Paste arbitrary text (bracketed paste).
    Paste(String),
    /// Delete character before cursor.
    InputBackspace,
    /// Delete character at cursor.
    InputDelete,
    /// Move composer cursor left by one character.
    CursorLeft,
    /// Move composer cursor right by one character.
    CursorRight,
    /// Move composer cursor to start (`Home` / `Ctrl+A`).
    CursorHome,
    /// Move composer cursor to end (`End` / `Ctrl+E`).
    CursorEnd,
    /// Clear composer line (`Ctrl+U`).
    KillLine,
    /// Delete word before cursor (`Ctrl+W`).
    DeleteWord,
    /// Submit composer text (or execute selected palette/slash action).
    Submit,
    /// Toggle `UiMode::Workspace` ↔ `UiMode::Raw`.
    ToggleMode,
    /// Open or close the `Ctrl+K` command palette.
    TogglePalette,
    /// Focus a specific pane.
    FocusPane(PaneId),
    /// Cycle focus to next pane (`Tab`).
    CyclePane,
    /// Switch inspector drawer tab.
    SelectInspectorTab(InspectorTab),
    /// Scroll active list/pane up.
    ScrollUp,
    /// Scroll active list/pane down.
    ScrollDown,
    /// Re-enable `TranscriptState::follow_last()` auto-tailing.
    FollowLast,
    /// Toggle expansion of a transcript entry (`Thinking` or `Tool` card).
    ToggleEntry(usize),
    /// Select a provenance row in X-Ray.
    SelectProvenance(usize),
    /// Select a diff record in Diffs.
    SelectDiff(usize),
    /// Select an event record in Events.
    SelectEvent(usize),
    /// Select a `PageRank` file row inside the Code/MCP Inspector tab.
    SelectRepoMapFile(usize),
    /// Request a fresh `PageRank` repository map from kernel.
    RefreshRepoMap,
    /// Receive refreshed `PageRank` [`RepoMap`] from kernel.
    RepoMapUpdated(RepoMap),
    /// Request Cargo JSON compiler diagnostics from kernel.
    RunDiagnostics,
    /// Receive completed compiler diagnostics from kernel.
    DiagnosticsUpdated(Vec<Diagnostic>),
    /// Receive refreshed MCP router snapshot from kernel.
    McpSnapshotUpdated(McpSnapshot),
    /// Cycle theme preset (`Dark` -> `Light` -> `HighContrast`). The interface opens the chooser
    /// instead ([`Message::OpenThemes`]); this stays for callers that want one step.
    CycleTheme,
    /// Open the theme chooser (`/theme`, or a click on the header pill).
    OpenThemes,
    /// Toggle Sandboxed Interactive Shell Drawer (`Ctrl+T` / `[>_ Shell]`).
    ToggleShellDrawer,
    /// Run a sandboxed console command via `/shell <cmd>` or drawer.
    RunShellCommand(String),
    /// Append sandboxed shell output into drawer history.
    ShellCommandCompleted(String),
    /// Select a node row in the Swarm Inspector tab.
    SelectSwarmNode(usize),
    /// Launch bounded parallel diamond Swarm DAG orchestration.
    RunSwarm,
    /// The model finished planning a graph for a draft goal: show it and run it.
    SwarmPlanned(SpecDag),
    /// Update `swarm_dag` when orchestration finishes or progresses.
    SwarmUpdated(SpecDag),
    /// Browse the current session’s diagrams and Mermaid source.
    ExportSwarmMermaid,
    /// Execute command palette item by filtered index.
    ExecutePaletteIndex(usize),
    /// Execute slash popup item by filtered index.
    ExecuteSlashIndex(usize),
    /// Cycle `ApprovalMode` (`AskAllMutating` → `ReadOnlyPlan` → `AutoApproveAll`).
    CycleApprovalMode,
    /// Toggle workspace trust in `TrustStore`.
    ToggleWorkspaceTrust,
    /// Choose a prompt to rewind to.
    OpenRewind,
    /// Restore the selected prompt in the composer.
    DraftPrompt(String),
    /// Fork the active session at the currently selected event sequence.
    ForkAtSelectedEvent,
    /// Resolve pending approval modal.
    ResolveApproval(ApprovalDecision),
    /// The kernel took a queued message and gave it this id.
    QueueAck { local: u64, id: u64 },
    /// Take a queued message back into the composer to edit it.
    EditQueued(usize),
    /// Drop a queued message.
    RemoveQueued(usize),
    /// Take a `#` draft back into the composer to edit it.
    EditDraft(usize),
    /// Drop a `#` draft.
    RemoveDraft(usize),
    /// Start typing a reason for denying the approval on screen.
    BeginDenialReason,
    /// Deny the approval on screen and tell the model why. A blank reason is a plain denial.
    DenyWithReason(String),
    /// The model asked the operator a question. The approval holds its place in the queue.
    QuestionArrived(PendingApproval, PendingQuestion),
    /// Answer the question on screen.
    AnswerQuestion(QuestionReply),
    /// Receive live event from `KernelService`.
    KernelEvent(Box<EventEnvelope>),
    /// The standing approvals in force, from the kernel.
    GrantsUpdated(Vec<ApprovalGrant>),
    /// Remove the standing approval at this position in the Policy tab list.
    RevokeGrant(usize),
    /// The kernel's answer to `/allow`: the approval as recorded, or why it was refused.
    GrantGiven(Result<ApprovalGrant, String>),
    /// The kernel's answer to `/handoff pull`: the message that carries on from the handoff, or
    /// why there is none.
    HandoffPulled(Result<String, String>),
    /// Receive refreshed security snapshot from `KernelService`.
    PolicySnapshotUpdated(PolicySnapshot),
    /// Surface a runtime notice in the status bar / transcript.
    SystemNotice(String),
    /// Files were restored. `undo` names the checkpoint that reverses it.
    Restored {
        notice: String,
        undo: Option<String>,
    },
    /// A long command ended. Shows its result like [`Message::SystemNotice`] and stops its
    /// spinner.
    TaskFinished(String),
    /// The estimated size of this chat's next request, and the model's window, as the kernel
    /// measures them.
    ContextMeasured { tokens: u64, window: u64 },
    /// Surface a turn submission/execution failure and clear `is_busy`.
    TurnFailed(String),
    /// Fallback turn-completion notice when broadcast `TurnCompleted` was lagged.
    TurnFinished(FinishReason),
    /// Surface a harness evolution summary and optional unified diff into the Diffs tab.
    EvolutionCompleted {
        summary: String,
        diff_label: Option<String>,
        unified_diff: Option<String>,
    },
    /// Receive pending approval request from `KernelService`.
    ApprovalArrived(PendingApproval),
    /// Advance spinner while streaming (`80ms` tick).
    Tick,
    /// Terminal window resized.
    WindowResized,
    /// Terminal window focus changed.
    FocusChanged(bool),
    /// Mouse pointer moved (for hover feedback).
    MouseMove { col: u16, row: u16 },
    /// Mouse dragged with left button held.
    MouseDrag { col: u16, row: u16 },
    /// Mouse button released.
    MouseUp,
    /// Left mouse click at `(col, row)`.
    MouseClick { col: u16, row: u16 },
    /// Mouse wheel scroll up/down at `(col, row)`.
    MouseScroll { col: u16, row: u16, down: bool },
    /// Cancel active generation or dismiss modal.
    CancelOrDismiss,
    /// Open or toggle the floating session switcher modal (`Ctrl+O` / `/sessions`).
    OpenSessionsModal,
    /// Receive persisted sessions from kernel for the session switcher modal.
    SessionsLoaded(Vec<SessionSummary>),
    /// Receive SQLite FTS5 search hits for the active session modal query.
    SessionSearchResults(Vec<SessionSearchHit>),
    /// Request switching to a persisted session by ID.
    SwitchToSession(SessionId),
    /// Request creating a brand-new session from the session switcher modal.
    CreateNewSession,
    /// Complete session switch and replay persisted history into the TUI.
    SessionSwitched {
        session_id: SessionId,
        history: Vec<EventEnvelope>,
    },
    /// Toggle the `Ctrl+B` floating `ActionCard` Inbox overlay.
    ToggleInboxModal,
    /// Request a fresh V2 [`ControlPlaneSnapshot`] from [`epicradle_runtime::KernelService`].
    RefreshControlPlane,
    /// Apply an updated [`ControlPlaneSnapshot`] from the async runner.
    ControlPlaneUpdated(Box<ControlPlaneSnapshot>),
    /// Select card `idx` inside the Inbox queue.
    SelectInboxCard(usize),
    /// Cycle the highlighted action option left on the active Inbox card.
    InboxOptionLeft,
    /// Cycle the highlighted action option right on the active Inbox card.
    InboxOptionRight,
    /// Resolve the active Inbox card (`None` uses the currently highlighted option).
    ResolveSelectedInboxCard(Option<String>),
    /// Emit a redacted daily briefing summary into the conversation transcript.
    EmitBriefing,
    /// Select Crewmate `idx` in `InspectorTab::Crew`.
    SelectCrewmate(usize),
    /// Open or ping the selected Crewmate in a Front-Desk prompt turn.
    OpenSelectedCrewmateFrontDesk,
    /// Select `MemoryFact` `idx` in `InspectorTab::Crew`.
    SelectMemoryFact(usize),
    /// Promote the selected `MemoryFact` one provenance tier higher.
    PromoteSelectedMemoryFact,
    /// Select `Mission` `idx` in `InspectorTab::Missions`.
    SelectMission(usize),
    /// Execute the selected `Mission` via the kernel.
    RunSelectedMission,
    /// Select `Schedule` `idx` in `InspectorTab::Missions`.
    SelectSchedule(usize),
    /// Force-evaluate one tick of the selected reactive `Schedule`.
    TickSelectedSchedule,
    /// Select `Artifact` `idx` in `InspectorTab::Missions`.
    SelectArtifact(usize),
    /// Propose a `LocalSandbox` deployment for the selected `Artifact`.
    DeploySelectedArtifact,
    /// Reap expired deployments via the kernel TTL reaper.
    ReapExpiredDeployments,
    /// Select `MeshNode` `idx` in `InspectorTab::Mesh`.
    SelectMeshNode(usize),
    /// Quit application.
    Quit,
}

/// Side-effect commands returned by [`Model::update`] for [`crate::runner::run_tui`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Update a saved mission by identity and version.
    EditMission(
        epicradle_types::MissionId,
        jiff::Timestamp,
        epicradle_types::MissionChange,
    ),
    /// Block, archive, or reactivate a crewmate.
    CrewStatus(epicradle_types::CrewmateId, epicradle_types::CrewmateStatus),
    /// Stop one owned worker.
    StopWorker(SessionId),
    /// Scan installed Epichord snapshots.
    DiscoverVoice,
    /// Load speech metadata and start background warm-up (true for TTS).
    LoadVoice(bool),
    /// Start or reconnect to the local speech process.
    StartVoiceService,
    /// Shut down the shared local speech process for all clients.
    StopVoiceService,
    /// Store voice settings in the global configuration.
    SaveVoice,
    /// Begin local dictation.
    Record,
    /// Stop the microphone and transcribe.
    FinishRecording,
    /// Cancel recording, inference or playback.
    CancelVoice,
    /// Summarize the final reply and speak it.
    Speak(String),
    /// Read a visible progress update locally.
    SpeakProgress(String),
    /// Read an editable workspace source.
    OpenSource(epicradle_types::ProvenanceRecord),
    /// Validate and persist an operator edit.
    SaveSource(Box<epicradle_harness::edit::SourceEdit>),
    /// Recompile the active workspace.
    ReloadSources,
    /// User-requested clipboard transfer.
    CopyText(String),
    /// Load model options asynchronously.
    DiscoverModels(Vec<String>),
    /// List or change a global LM Studio endpoint.
    Studio(String),
    /// Change one model setting for this session (`effort`, `speed`, ...), or show them all when
    /// the key is empty.
    ModelSetting(String, String),
    /// Persist one role in this session.
    SetRoleModel(AgentClass, String),
    /// Switch terminal between Workspace and Raw viewports.
    SwitchMode(UiMode),
    /// Submit a user prompt to [`epicradle_runtime::KernelService`].
    SubmitPrompt(String),
    /// Resolve the pending approval oneshot with `ApprovalDecision`.
    SendApproval(ApprovalDecision),
    /// Deny the pending approval and pass the operator's reason to the model.
    SendDenial(String),
    /// Hand a message typed during a turn to the kernel, which gives it to the turn before its
    /// next model request. The runner answers with [`Message::QueueAck`].
    QueueMessage {
        local: u64,
        text: String,
    },
    /// Take a message back from the kernel before the turn reads it.
    UnqueueMessage(u64),
    /// The user reviewed the untrusted content this chat read: end the chat's taint.
    Untaint,
    /// Write this chat's handoff file (`/handoff`).
    WriteHandoff,
    /// Take the handoff of another chat (the newest, or the numbered one of `/handoff list`) and
    /// restore its checklist here (`/handoff pull [n]`). The runner answers with
    /// [`Message::HandoffPulled`].
    PullHandoff(Option<usize>),
    /// List the handoffs of other chats (`/handoff list`).
    ListHandoffs,
    /// Send the operator's answer to the model's question.
    SendAnswer(QuestionReply),
    /// Update kernel approval mode.
    SetApprovalMode(ApprovalMode),
    /// Update kernel workspace trust flag.
    SetWorkspaceTrusted(bool),
    /// Restore the workspace and branch just before a user prompt.
    RewindPrompt(u64, String),
    /// Undo the latest edit of one file (workspace-relative path) from Diffs.
    RewindFile(String),
    /// List captured workspace checkpoints for the active session.
    ListCheckpoints,
    /// Read the current session budget and context utilization.
    /// Measure the size of the chat's next request for the status bar.
    MeasureContext,
    SessionMeter,
    /// Snapshot this workspace with an operator-supplied label.
    CaptureCheckpoint(String),
    /// Preview changes without restoring any files.
    PreviewRewind(u64),
    /// Rewind active session workspace to checkpoint at or before `seq`.
    RewindToSeq(u64),
    /// Restore active session workspace to a specific checkpoint id.
    RestoreCheckpoint(String),
    /// Fork active session at `seq`.
    ForkSessionAt(u64),
    /// Refresh [`PolicySnapshot`] from kernel.
    RefreshPolicySnapshot,
    /// Ask the kernel for the standing approvals in force.
    RefreshGrants,
    /// Remove one standing approval.
    RevokeGrant(ApprovalGrant),
    /// Give a standing approval ahead of any prompt (`/allow`).
    GrantApproval(ApprovalGrant),
    /// Recompute workspace `PageRank` [`RepoMap`] via kernel.
    RefreshRepoMap,
    /// Execute workspace compiler diagnostics via kernel.
    RunDiagnostics,
    /// Refresh live [`McpSnapshot`] from kernel.
    RefreshMcpSnapshot,
    /// Ask the model to plan a task graph for the goal. The answer arrives as
    /// [`Message::SwarmPlanned`] or as a notice when planning fails.
    PlanSwarm(String),
    /// Orchestrate a bounded parallel [`SpecDag`] run on kernel.
    RunSwarm(SpecDag),
    /// Mine session events into the passive experience library.
    ReflectSession,
    /// Run harness Propose–Probe–Compose evolution against the active harness.
    EvolveHarness,
    /// Append a lossless context compaction checkpoint for the active session.
    CompactSession,
    /// Run the 5-gate offline harness & security evaluation suite.
    RunEval,
    /// Export the active persisted session to a Markdown file. Refuses to replace a file.
    ExportSessionMarkdown,
    /// Same as [`Command::ExportSessionMarkdown`], replacing an existing file (`/export --force`).
    ExportSessionMarkdownOverwrite,
    /// Execute a sandboxed shell command via kernel console runner.
    RunConsoleShell(String),
    /// Flush newly finalized transcript lines into raw inline scrollback (`insert_before`).
    FlushRawScrollback,
    /// Cancel the active turn's `CancellationToken`.
    CancelTurn,
    /// Stop the workers this chat started (Esc while idle with workers running).
    CancelWorkers,
    /// Update OSC 9;4 terminal progress bar (`state`, `percent`).
    SetTerminalProgress(u8, u8),
    /// Emit OSC 9 desktop notification if window is unfocused.
    DesktopNotify(String),
    /// Trigger terminal autoresize.
    ResizeTerminal,
    /// Fetch recent persisted sessions for the session switcher modal.
    LoadSessionsList,
    /// Run SQLite FTS5 full-text search over persisted session events.
    SearchSessions(String),
    /// Switch active TUI session to an existing persisted session ID.
    SwitchSession(SessionId),
    /// Create a fresh persisted session and switch to it.
    CreateNewSession,
    /// Refresh the live V2 [`ControlPlaneSnapshot`] from kernel.
    RefreshControlPlane,
    /// Resolve an [`ActionCard`] by ID with choice + operator principal.
    ResolveActionCard {
        card_id: CardId,
        choice: String,
        resolved_by: String,
    },
    /// Promote a [`MemoryFact`] to a higher provenance tier.
    PromoteMemoryFact {
        fact_id: MemoryFactId,
        target_tier: MemoryTier,
    },
    /// Trigger execution of a persisted Mission by slug or ID.
    RunMission(String),
    /// Evaluate one tick of a persisted Schedule by slug or ID.
    TickSchedule(String),
    /// Propose a deployment for an artifact ID and target kind.
    ProposeDeploy {
        artifact_id: ArtifactId,
        target: DeployTargetKind,
    },
    /// Clean up expired deployments via the kernel TTL reaper.
    ReapDeployments,
    /// Dynamically resize the `UiMode::Raw` Ratatui inline viewport height.
    ResizeInlineViewport(u16),
    /// Exit the TUI cleanly.
    Quit,
}

/// Initialization bundle passed to [`Model::new`].
#[derive(Debug, Clone)]
pub struct ModelInit {
    /// Active session identifier.
    pub session_id: SessionId,
    /// Display name of the active model.
    pub model_name: String,
    /// Initial UI presentation mode (Workspace default or Raw scrollback).
    pub mode: UiMode,
    /// Compiled `c1..c8` context bundle.
    pub context_bundle: ContextBundle,
    /// Validated harness directory tree.
    pub harness_tree: HarnessTree,
    /// Initial Cedar policy snapshot.
    pub policy_snapshot: PolicySnapshot,
    /// Initial `PageRank` repository map.
    pub repo_map: RepoMap,
    /// Initial MCP router status snapshot.
    pub mcp_snapshot: McpSnapshot,
    /// Operator approval mode.
    pub approval_mode: ApprovalMode,
    /// Initial token and USD budget ledger.
    pub ledger: BudgetLedger,
}

impl Model {
    /// Initializes a fresh TEA model for `init.session_id` (defaulting to [`UiMode::Workspace`]).
    pub fn new(init: ModelInit) -> Self {
        let status_line = if init.policy_snapshot.auto_presets.is_empty() {
            "Ready".into()
        } else {
            format!(
                "Auto-selected sandbox presets: {}",
                init.policy_snapshot.auto_presets.join(", ")
            )
        };
        let mut palette_state = ListState::default();
        palette_state.select(Some(0));
        let mut provenance_state = TableState::default();
        if !init.context_bundle.census.provenance.is_empty() {
            provenance_state.select(Some(0));
        }

        Self {
            voice: voice::Voice::default(),
            session_id: init.session_id,
            model_name: init.model_name,
            effort: None,
            model_status: "Configured",
            usage_incomplete: false,
            context_tokens: 0,
            context_window: 0,
            mode: init.mode,
            active_pane: PaneId::Composer,
            inspector_tab: InspectorTab::Policy,
            browser:None,grant_offset:0,pane_text:inspector::PaneText::default(),
            context_bundle: init.context_bundle,
            harness_tree: init.harness_tree,
            policy_snapshot: init.policy_snapshot,
            grants: Vec::new(),
            grants_dirty: false,
            repo_map: init.repo_map,
            selected_map_file: 0,
            mcp_snapshot: init.mcp_snapshot,
            diagnostics: Vec::new(),
            swarm_dag: None,
            diagrams: diagrams::Diagrams::default(),
            selected_swarm_node: 0,
            shell_drawer_open: false,
            shell_scroll: 0,
            shell_history: vec!["Sandboxed Console ready. Run `/shell <cmd>` or toggle with Ctrl+T.".into()],
            shell_last_cmd: String::new(),
            approval_mode: init.approval_mode,
            default_limits: init.ledger.limits,
            ledger: init.ledger,
            token_history: Vec::new(),
            entries: vec![TranscriptEntry {
                title: "epiCradle Workspace Ready".into(),
                body: "Click a quick starter below or type a prompt. Drag dividers to resize panes, click tabs or tool cards, or press Ctrl+G for Raw mode.".into(),
                kind: TranscriptKind::System {
                    show_quick_actions: true,
                },
                flushed_to_scrollback: init.mode == UiMode::Workspace,
            }],
            streaming_text: String::new(),
            streaming_thinking: String::new(),
            diffs: Vec::new(),
            selected_diff: 0,
            events: Vec::new(),
            selected_event: 0,
            events_total: 0,
            event_detail: None,
            last_event_seq: 0,
            provenance_state,
            policy_audit_state: TableState::default(),
            events_list_state: ListState::default(),
            repo_map_state: TableState::default(),
            swarm_table_state: TableState::default(),
            transcript_state: TranscriptState::default(),
            transcript_index: conversation::RowIndex::default(),
            stream_wrap: conversation::StreamWrap::default(),
            thinking_wrap: conversation::StreamWrap::default(),
            selection: None,
            prompt_focus: None,
            transcript_height: 0,
            focus_chat: false,
            inspector_scroll: 0,
            input: String::new(),
            cursor_byte: 0,
            prompt_history: Vec::new(),
            history_cursor: None,
            history_draft: String::new(),
            pending_calls: std::collections::HashMap::new(),
            is_busy: false,
            background_work: 0,
            queued_prompts: Vec::new(),
            next_queued_local: 1,
            drafts: Vec::new(),
            turn_end_acks: 0,
            spinner_tick: 0,
            pending_approval: None,
            pending_question: None,
            denial_note: None,
            checklist: Vec::new(),
            approval_armed_at: None,
            approval_scroll: 0,
            held_prompt: None,
            untaint_armed: false,
            untaint_prompt_armed: false,
            approval_slash: None,
            last_typed_at: None,
            composer_text_width: 0,
            palette_open: false,
            palette_page: PalettePage::Commands,
            rewind_prompts: Vec::new(),
            pending_restore: None,
            undo_checkpoint: None,
            leave_armed: None,
            quit_armed: false,
            workers: workers::WorkerPanel::default(),
            worker_spec: String::new(),
            lite_spec: String::new(),
            reviewer_spec: String::new(),
            discovery_providers: Vec::new(),
            discovered_specs: None,
            palette_query: String::new(),
            cli_catalog: Vec::new(),
            palette_state,
            sessions_modal_open: false,
            sessions_query: String::new(),
            sessions_list: Vec::new(),
            sessions_hits: Vec::new(),
            sessions_selected: 0,
            sessions_list_state: ListState::default(),
            slash_selected: 0,
            slash_list_state: ListState::default(),
            status_line,
            theme_preset: ThemePreset::default(),
            theme: Theme::default(),
            theme_shown: ThemePreset::default(),
            transitions: TransitionState::default(),
            hitmap: HitMap::default(),
            hovered: None,
            menu_offset: None,
            dragging: None,
            split_x_pct: 60,
            composer_height: 4,
            last_main_area: Rect::default(),
            last_left_area: Rect::default(),
            window_focused: true,
            control_plane: ControlPlaneSnapshot::default(),
            management: None,
            modal_zoom: false,
            archives: manage::Archives::default(),
            inbox_modal_open: false,
            inbox_selected: 0,
            inbox_detail: None,
            inbox_scroll: 0,
            inbox_option_selected: 0,
            inbox_list_state: ListState::default(),
            selected_crewmate: 0,
            selected_memory_fact: 0,
            selected_mission: 0,
            selected_schedule: 0,
            selected_artifact: 0,
            selected_mesh_node: 0,
            raw_viewport_height: 8,
        }
    }

    /// Sets the initial semantic [`ThemePreset`] on this UI model.
    #[must_use]
    pub const fn with_theme(mut self, preset: ThemePreset) -> Self {
        self.theme_preset = preset;
        self.theme_shown = preset;
        self.theme = Theme::for_preset(preset);
        self
    }

    /// Highest event sequence this model has applied.
    pub fn last_event_seq(&self) -> u64 {
        self.last_event_seq
    }

    /// Replays persisted [`EventEnvelope`] history into the TUI model when resuming a session.
    pub fn replay_history(&mut self, events: Vec<EventEnvelope>) {
        if events.is_empty() {
            return;
        }
        let tts = std::mem::take(&mut self.voice.settings.tts);
        let think = std::mem::take(&mut self.voice.settings.think_aloud);
        for ev in events {
            let _ = self.update(Message::KernelEvent(Box::new(ev)));
        }
        self.voice.settings.tts = tts;
        self.voice.settings.think_aloud = think;
        self.is_busy = false;
        self.streaming_text.clear();
        self.streaming_thinking.clear();
        self.status_line = format!("Resumed chat ({} events)", self.events.len());
    }

    /// Switches the active TUI session and replays persisted events (or resets to welcome card).
    pub fn switch_session(&mut self, session_id: SessionId, history: Vec<EventEnvelope>) {
        self.voice.reset();
        self.voice.answer = None;
        self.session_id = session_id;
        self.browser = None;
        self.grants.clear();
        self.grant_offset = 0;
        self.untaint_armed = false;
        self.untaint_prompt_armed = false;
        self.rewind_prompts.clear();
        self.management = None;
        self.workers = workers::WorkerPanel::default();
        self.input.clear();
        self.cursor_byte = 0;
        self.slash_selected = 0;
        self.palette_open = false;
        self.sessions_modal_open = false;
        self.inbox_modal_open = false;
        self.clear_approval();
        self.checklist.clear();
        self.is_busy = false;
        self.queued_prompts.clear();
        self.pending_restore = None;
        self.undo_checkpoint = None;
        self.leave_armed = None;
        self.background_work = 0;
        self.turn_end_acks = 0;
        self.history_cursor = None;
        self.history_draft.clear();
        self.prompt_history.clear();
        self.pending_calls.clear();
        self.active_pane = PaneId::Composer;
        self.streaming_text.clear();
        self.streaming_thinking.clear();
        self.diffs.clear();
        self.selected_diff = 0;
        self.events.clear();
        self.events_total = 0;
        self.event_detail = None;
        self.last_event_seq = 0;
        self.token_history.clear();
        self.usage_incomplete = false;
        self.context_tokens = 0;
        self.context_window = 0;
        self.swarm_dag = None;
        self.diagrams = diagrams::Diagrams::default();
        self.selected_swarm_node = 0;
        self.selected_event = 0;
        self.events_list_state = ListState::default();
        self.ledger = BudgetLedger::new(self.default_limits);
        self.transcript_index = conversation::RowIndex::default();
        self.selection = None;
        self.prompt_focus = None;
        self.transcript_state = TranscriptState::default();
        self.transcript_height = 0;
        self.entries = vec![TranscriptEntry {
            title: "epiCradle Ready".into(),
            body: "Press Ctrl+O to switch sessions or Ctrl+K for Command Palette.".into(),
            kind: TranscriptKind::System {
                show_quick_actions: true,
            },
            flushed_to_scrollback: self.mode == UiMode::Workspace,
        }];
        if history.is_empty() {
            self.status_line = "New chat".into();
        } else {
            self.replay_history(history);
        }
    }

    /// Whether the worker list needs polling: its tab is open, a turn is running, or a
    /// worker was running at the last look.
    pub fn watches_workers(&self) -> bool {
        self.inspector_tab == InspectorTab::Swarm || self.is_busy || self.workers.running > 0
    }

    /// "2 workers running" while any are. Shown in both modes.
    pub fn worker_badge(&self) -> Option<String> {
        match self.workers.running {
            0 => None,
            1 => Some("1 worker running".into()),
            n => Some(format!("{n} workers running")),
        }
    }

    /// True while a turn or a long command is running, for the spinner.
    pub const fn is_working(&self) -> bool {
        self.is_busy || self.background_work > 0
    }

    /// Starts a long command: shows `label` in the status line and keeps the spinner going
    /// until the matching [`Message::TaskFinished`] arrives.
    fn start_task(&mut self, label: &str, command: Command) -> Vec<Command> {
        self.background_work += 1;
        self.status_line = label.into();
        vec![command]
    }

    /// What the start screen offers: choosing a model when none is set, resuming the last
    /// chat when there is one, then example prompts.
    pub fn quick_actions(&self) -> Vec<(&'static str, &'static str)> {
        let mut actions = Vec::new();
        if self.model_name.is_empty() {
            actions.push(("Choose model", "/model"));
        }
        if !self.prompt_history.is_empty() {
            actions.push(("Resume last chat", "/resume"));
        }
        actions.extend_from_slice(EXAMPLE_PROMPTS);
        actions
    }

    /// Elm subscription: returns `None` when idle (**0% CPU**), `Some(80ms)` while streaming,
    /// or `Some(40ms)` briefly while an accent transition decays.
    pub const fn tick_rate(&self) -> Option<Duration> {
        if self.is_busy || self.background_work > 0 || self.held_prompt.is_some() {
            Some(STREAM_TICK_RATE)
        } else if self.transitions.is_active() {
            Some(TRANSITION_TICK_RATE)
        } else {
            None
        }
    }

    /// Filtered command palette actions matching `palette_query`.
    pub fn filtered_palette(&self) -> Vec<&'static PaletteAction> {
        let q = self.palette_query.trim().to_ascii_lowercase();
        let q = canonical_slash(&q).to_owned();
        if let Some(exact) = PALETTE_ACTIONS.iter().find(|a| a.slash == q) {
            return vec![exact];
        }
        let mut actions: Vec<_> = PALETTE_ACTIONS
            .iter()
            .filter(|a| {
                q.is_empty()
                    || a.title.to_ascii_lowercase().contains(&q)
                    || a.slash.contains(&q)
                    || a.shortcut.to_ascii_lowercase().contains(&q)
            })
            .collect();
        // "policy" must open the inspector before offering to change policy.
        actions.sort_by_key(|action| action.slash.strip_prefix('/') != Some(q.as_str()));
        actions
    }

    fn matching_commands(&self) -> impl Iterator<Item = &(String, String)> {
        let q = self.palette_query.trim().to_ascii_lowercase();
        self.cli_catalog.iter().filter(move |(name, about)| {
            name.contains(&q) || about.to_ascii_lowercase().contains(&q)
        })
    }

    /// Returns slash autocomplete candidates when `input` starts with `/` (single-line).
    pub fn slash_matches(&self) -> Vec<&'static PaletteAction> {
        if !self.input.starts_with('/') || self.input.contains(char::is_whitespace) {
            return Vec::new();
        }
        let q = self.input.trim().to_ascii_lowercase();
        let q = canonical_slash(&q).to_owned();
        if let Some(exact) = PALETTE_ACTIONS.iter().find(|a| a.slash == q) {
            return vec![exact];
        }

        PALETTE_ACTIONS
            .iter()
            .filter(|a| {
                a.slash.starts_with(&q)
                    || a.title
                        .to_ascii_lowercase()
                        .contains(q.trim_start_matches('/'))
            })
            .collect()
    }

    /// Pure state transition returning side-effect [`Command`]s for the async runtime.
    pub fn update(&mut self, msg: Message) -> Vec<Command> {
        if let Some(commands) = self.management_input(&msg) {
            return commands;
        }
        if let Some(commands) = self.menu_input(&msg) {
            return commands;
        }
        if matches!(msg, Message::CancelOrDismiss)
            && (!self.palette_open
                || matches!(self.voice.phase, Phase::Recording | Phase::Processing))
            && self.voice.phase != Phase::Idle
        {
            self.voice.reset();
            self.status_line = "Voice cancelled".into();
            return vec![Command::CancelVoice];
        }
        if matches!(msg, Message::FocusChanged(false)) || !self.input.is_empty() {
            self.voice.auto_send = false;
        }
        if matches!(msg, Message::InputChar(' '))
            && self.space_dictates()
            && !(self.pending_approval.is_some() && self.approval_keys_wait())
        {
            return self.dictate();
        }
        let before = (self.selected_map_file, self.provenance_state.selected());
        let mut cmds = if let Some(out) = self.inspector_input(&msg) {
            out
        } else {
            let cmds = self.update_state(msg);
            self.sync_theme_preview();
            cmds
        };
        if (self.inspector_tab == InspectorTab::CodeIntel && before.0 != self.selected_map_file)
            || (self.inspector_tab == InspectorTab::ContextXRay
                && before.1 != self.provenance_state.selected())
        {
            self.inspector_scroll = 0;
        }
        if self.pending_approval.is_some()
            || self.browser.is_some()
            || self.palette_open
            || self.inbox_modal_open
            || self.sessions_modal_open
            || self.mode == UiMode::Raw
        {
            self.menu_offset = None;
        }
        if self.voice_target_changed() {
            self.voice.reset();
            cmds.push(Command::CancelVoice);
        }
        cmds
    }

    /// The themes the chooser lists: those whose name has the typed text in it.
    fn theme_choices(&self) -> Vec<ThemePreset> {
        let query = self
            .palette_query
            .to_lowercase()
            .replace([' ', '_', '-'], "");
        let alias = ThemePreset::from_config_str(&self.palette_query);
        ThemePreset::ALL
            .into_iter()
            .filter(|preset| {
                Some(*preset) == alias || preset.config_key().replace('-', "").contains(&query)
            })
            .collect()
    }

    /// Shows the highlighted theme while the chooser is open, and the chosen one otherwise, so
    /// closing the chooser any way at all (Esc, a click outside, another modal) puts it back.
    fn sync_theme_preview(&mut self) {
        let shown = if self.palette_open && matches!(self.palette_page, PalettePage::Themes) {
            self.palette_state
                .selected()
                .and_then(|idx| self.theme_choices().get(idx).copied())
                .unwrap_or(self.theme_preset)
        } else {
            self.theme_preset
        };
        if shown != self.theme_shown {
            self.theme_shown = shown;
            self.theme = Theme::for_preset(shown);
        }
    }

    fn update_state(&mut self, msg: Message) -> Vec<Command> {
        let mut cmds = Vec::new();
        if self.diagrams.open
            && self.inspector_tab == InspectorTab::Swarm
            && self.active_pane == PaneId::Inspector
            && self.pending_approval.is_none()
            && !self.palette_open
            && !self.sessions_modal_open
            && !self.inbox_modal_open
        {
            match msg {
                Message::CursorLeft | Message::CursorRight => {
                    self.diagrams.cycle(matches!(msg, Message::CursorRight));
                    return cmds;
                }
                Message::ScrollUp => {
                    self.diagrams.scroll = self.diagrams.scroll.saturating_sub(2);
                    return cmds;
                }
                Message::ScrollDown => {
                    self.diagrams.scroll = self.diagrams.scroll.saturating_add(2);
                    return cmds;
                }
                Message::CancelOrDismiss => {
                    self.diagrams.close();
                    self.status_line = "Chat workers".into();
                    return cmds;
                }
                _ => {}
            }
        }
        match msg {
            Message::BrowseInspector
                if self.mode == UiMode::Workspace
                    && self.pending_approval.is_none()
                    && self.pending_question.is_none()
                    && !self.palette_open
                    && !self.sessions_modal_open
                    && !self.inbox_modal_open =>
            {
                self.active_pane = PaneId::Inspector;
                self.browse();
            }
            Message::VoiceCatalog(stt, tts) => {
                self.voice.discovering = false;
                self.voice.stt_models = stt;
                self.voice.tts_models = tts;
            }
            Message::VoiceLoaded(tts, key, result) => {
                let current = if tts {
                    self.voice.settings.synthesizer()
                } else {
                    self.voice.settings.recognizer()
                };
                if current == key {
                    let i = usize::from(tts);
                    self.voice.loading[i] = false;
                    match result {
                        Ok((name, choices)) => {
                            self.voice.details[i] = name;
                            if tts {
                                self.voice.speakers = choices;
                            } else {
                                self.voice.languages = choices;
                            }
                        }
                        Err(err) => {
                            self.voice.details[i] = format!("Unavailable · {err}");
                            self.status_line = self.voice.details[i].clone();
                        }
                    }
                }
            }
            Message::Dictate => return self.dictate(),
            Message::VoiceEngine(backend) => self.voice.backend = backend,
            Message::VoicePreview(text) => {
                if self.voice.phase != Phase::Idle && self.voice.polishing.is_none() {
                    self.voice.preview = text;
                }
            }
            Message::VoicePolishing(text) => {
                if self.voice.settings.polish
                    && matches!(self.voice.phase, Phase::Recording | Phase::Processing)
                {
                    if self.voice.phase == Phase::Recording {
                        // A clip that reached the recording limit was not explicitly sent.
                        self.voice.auto_send = false;
                    }
                    self.voice.phase = Phase::Processing;
                    self.voice.polishing = Some(std::time::Instant::now());
                    self.voice.preview = text;
                }
            }
            Message::VoiceResult(result) => return self.voice_result(result),
            Message::CopyLatest => {
                if let Some(entry) = self
                    .entries
                    .iter()
                    .rev()
                    .find(|e| matches!(e.kind, TranscriptKind::Assistant))
                {
                    cmds.push(Command::CopyText(entry.body.clone()));
                } else {
                    self.status_line = "No completed response to copy".into();
                }
            }
            Message::OpenTools | Message::ToggleFocus | Message::ShowToolCalls(_) => {
                if self.pending_approval.is_some()
                    || self.palette_open
                    || self.sessions_modal_open
                    || self.inbox_modal_open
                    || self.browser.is_some()
                {
                    return cmds;
                }
                if self.mode == UiMode::Raw {
                    cmds.extend(self.update(Message::ToggleMode));
                }
                if let Message::ShowToolCalls(open) = msg {
                    self.show_tool_calls(open);
                } else if matches!(msg, Message::OpenTools) {
                    self.browse_tools(None);
                } else {
                    self.focus_chat = !self.focus_chat;
                    if self.active_pane == PaneId::Inspector {
                        self.active_pane = PaneId::Composer;
                    }
                }
            }
            Message::OpenPrompts if self.pending_approval.is_none() => {
                self.palette_page = PalettePage::Prompts;
                self.palette_open = true;
                self.palette_query.clear();
                self.palette_state = ListState::default().with_selected(Some(0));
            }
            Message::CyclePrompt(next)
                if self.pending_approval.is_none()
                    && !self.palette_open
                    && !self.sessions_modal_open
                    && !self.inbox_modal_open =>
            {
                let entries: Vec<_> = self
                    .entries
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, e)| matches!(e.kind, TranscriptKind::User).then_some(idx))
                    .collect();
                if entries.is_empty() {
                    self.status_line = "No prompts in this chat".into();
                } else {
                    let current = self
                        .prompt_focus
                        .and_then(|idx| entries.iter().position(|&i| i == idx));
                    let pos = if next {
                        current.map_or(0, |i| (i + 1) % entries.len())
                    } else {
                        current
                            .unwrap_or(entries.len())
                            .checked_sub(1)
                            .unwrap_or(entries.len() - 1)
                    };
                    self.jump_to_prompt(entries[pos], &mut cmds);
                }
            }
            Message::OpenPrompts
            | Message::CyclePrompt(_)
            | Message::BrowseInspector
            | Message::SaveSource => {}
            Message::ModelsLoaded(models) => self.discovered_specs = Some(models),
            Message::PageTranscript(down) => {
                if self.pending_approval.is_none()
                    && !self.palette_open
                    && !self.sessions_modal_open
                    && !self.inbox_modal_open
                {
                    self.scroll_transcript(down, self.transcript_height.saturating_sub(1).max(1));
                }
            }
            Message::Quit => {
                // Ctrl-C stops a running turn first. A second one leaves.
                if self.is_busy && !self.quit_armed {
                    self.quit_armed = true;
                    self.status_line = "Cancelling turn… press Ctrl-C again to quit".into();
                    cmds.push(Command::CancelTurn);
                } else if !self.is_busy && !self.input.trim().is_empty() {
                    self.stash_draft();
                    self.status_line =
                        "Draft cleared (↑ brings it back). Press Ctrl-C again to quit.".into();
                } else {
                    cmds.push(Command::Quit);
                }
            }
            Message::WindowResized => cmds.push(Command::ResizeTerminal),
            Message::FocusChanged(focused) => self.window_focused = focused,
            Message::ToggleMode => {
                self.mode = match self.mode {
                    UiMode::Workspace => UiMode::Raw,
                    UiMode::Raw => UiMode::Workspace,
                };
                self.hovered = None;
                self.dragging = None;
                if self.mode == UiMode::Raw {
                    self.active_pane = PaneId::Composer;
                }
                self.last_left_area = Rect::default();
                self.transitions.trigger();
                self.status_line = format!(
                    "Mode: {}",
                    if self.mode == UiMode::Workspace {
                        "Workspace"
                    } else {
                        "Raw"
                    }
                );
                cmds.push(Command::SwitchMode(self.mode));
            }
            Message::TogglePalette => {
                if self.pending_approval.is_some() {
                    return cmds;
                }
                self.sessions_modal_open = false;
                self.inbox_modal_open = false;
                self.palette_page = PalettePage::Commands;
                self.palette_open = !self.palette_open;
                self.palette_query.clear();
                self.palette_state.select(Some(0));
            }
            Message::FocusPane(pane) => self.active_pane = pane,
            // Raw mode has one place to type. Panes only exist in Workspace.
            // A prompt that waited for the user to stop typing comes up on request.
            Message::CyclePane if self.held_prompt.is_some() => {
                self.surface_held_prompt();
            }
            Message::CyclePane if self.mode == UiMode::Raw => {}
            Message::CyclePane => {
                self.active_pane = match self.active_pane {
                    PaneId::Composer => PaneId::Conversation,
                    PaneId::Conversation => PaneId::Inspector,
                    PaneId::Inspector => PaneId::Composer,
                };
            }
            Message::SelectInspectorTab(tab) => {
                let from_raw = self.mode == UiMode::Raw;
                if from_raw {
                    cmds.extend(self.update(Message::ToggleMode));
                }
                self.active_pane = PaneId::Inspector;
                self.inspector_tab = tab;
                self.diagrams.close();
                self.workers.selected = None;
                self.inspector_scroll = 0;
                self.transitions.trigger();
                // Opening a tab brings its data up to date, whichever way it was opened.
                match tab {
                    InspectorTab::Policy => cmds.push(Command::RefreshGrants),
                    InspectorTab::CodeIntel => {
                        cmds.push(Command::RefreshRepoMap);
                        cmds.push(Command::RefreshMcpSnapshot);
                    }
                    InspectorTab::Crew | InspectorTab::Missions | InspectorTab::Mesh => {
                        cmds.push(Command::RefreshControlPlane);
                    }
                    _ => {}
                }
                if from_raw {
                    self.status_line = format!(
                        "Switched to Workspace view to show {}. Press Ctrl+G to go back to Raw.",
                        tab.title()
                    );
                }
            }
            Message::FollowLast => {
                self.prompt_focus = None;
                self.transcript_state.follow_last();
            }
            Message::ScrollUp => {
                if let Some(question) = self.pending_question.as_mut() {
                    question.selected = question.selected.saturating_sub(1);
                    return cmds;
                }
                if self.pending_approval.is_some() {
                    self.approval_scroll = self.approval_scroll.saturating_sub(1);
                    return cmds;
                }
                if self.inbox_modal_open {
                    self.inbox_selected = self.inbox_selected.saturating_sub(1);
                    self.inbox_option_selected = 0;
                } else if self.sessions_modal_open {
                    self.sessions_selected = self.sessions_selected.saturating_sub(1);
                } else if self.palette_open {
                    self.palette_state.select_previous();
                } else if !self.slash_matches().is_empty() {
                    self.slash_selected = self.slash_selected.saturating_sub(1);
                } else if self.active_pane == PaneId::Composer && self.move_cursor_visual(-1) {
                    // The cursor moved up a row of what is being typed. Only from the first
                    // row does Up reach back to an earlier prompt.
                } else if self.active_pane == PaneId::Composer
                    && self.input.is_empty()
                    && !self.queued_prompts.is_empty()
                {
                    // With messages queued, Up takes the newest back to edit it.
                    let last = self.queued_prompts.len() - 1;
                    return self.edit_queued(last);
                } else if self.active_pane == PaneId::Composer && !self.prompt_history.is_empty() {
                    let next_idx = match self.history_cursor {
                        None => {
                            self.history_draft.clone_from(&self.input);
                            self.prompt_history.len() - 1
                        }
                        Some(idx) => idx.saturating_sub(1),
                    };
                    self.history_cursor = Some(next_idx);
                    self.input.clone_from(&self.prompt_history[next_idx]);
                    self.cursor_byte = self.input.len();
                    self.slash_selected = 0;
                } else if self.active_pane == PaneId::Inspector {
                    match self.inspector_tab {
                        InspectorTab::ContextXRay => self.provenance_state.select_previous(),
                        InspectorTab::Diffs => {
                            self.inspector_scroll = self.inspector_scroll.saturating_sub(1);
                        }
                        InspectorTab::Events => {
                            self.selected_event = self.selected_event.saturating_sub(1);
                        }
                        InspectorTab::CodeIntel => {
                            self.selected_map_file = self.selected_map_file.saturating_sub(1);
                        }
                        InspectorTab::Swarm if self.workers.selected.is_some() => {
                            self.inspector_scroll = self.inspector_scroll.saturating_add(2);
                        }
                        InspectorTab::Swarm => {
                            self.selected_swarm_node = self.selected_swarm_node.saturating_sub(1);
                        }
                        InspectorTab::Crew => {
                            self.selected_crewmate = self.selected_crewmate.saturating_sub(1);
                        }
                        InspectorTab::Missions => {
                            self.selected_mission = self.selected_mission.saturating_sub(1);
                        }
                        InspectorTab::Mesh => {
                            self.selected_mesh_node = self.selected_mesh_node.saturating_sub(1);
                        }
                        InspectorTab::Policy => {
                            self.inspector_scroll = self.inspector_scroll.saturating_sub(2);
                        }
                    }
                } else {
                    self.scroll_transcript(false, 1);
                }
            }
            Message::ScrollDown => {
                if let Some(question) = self.pending_question.as_mut() {
                    question.selected =
                        (question.selected + 1).min(question.options.len().saturating_sub(1));
                    return cmds;
                }
                if self.pending_approval.is_some() {
                    self.approval_scroll = self.approval_scroll.saturating_add(1);
                    return cmds;
                }
                if self.inbox_modal_open {
                    let max = self.control_plane.pending_cards.len().saturating_sub(1);
                    self.inbox_selected = (self.inbox_selected + 1).min(max);
                    self.inbox_option_selected = 0;
                } else if self.sessions_modal_open {
                    let count = if self.sessions_query.trim().is_empty() {
                        self.sessions_list.len()
                    } else {
                        self.sessions_hits.len()
                    };
                    let max = count.saturating_sub(1);
                    self.sessions_selected = (self.sessions_selected + 1).min(max);
                } else if self.palette_open {
                    self.palette_state.select_next();
                } else if !self.slash_matches().is_empty() {
                    let max = self.slash_matches().len().saturating_sub(1);
                    self.slash_selected = (self.slash_selected + 1).min(max);
                } else if self.active_pane == PaneId::Composer && self.move_cursor_visual(1) {
                    // The cursor moved down a row of what is being typed.
                } else if self.active_pane == PaneId::Composer
                    && let Some(idx) = self.history_cursor
                {
                    if idx + 1 < self.prompt_history.len() {
                        let next_idx = idx + 1;
                        self.history_cursor = Some(next_idx);
                        self.input.clone_from(&self.prompt_history[next_idx]);
                    } else {
                        self.history_cursor = None;
                        self.input = std::mem::take(&mut self.history_draft);
                    }
                    self.cursor_byte = self.input.len();
                    self.slash_selected = 0;
                } else if self.active_pane == PaneId::Inspector {
                    match self.inspector_tab {
                        InspectorTab::ContextXRay => self.provenance_state.select_next(),
                        InspectorTab::Diffs | InspectorTab::Policy => {
                            self.inspector_scroll = self.inspector_scroll.saturating_add(2);
                        }
                        InspectorTab::Events => {
                            let max = self.events.len().saturating_sub(1);
                            self.selected_event = (self.selected_event + 1).min(max);
                        }
                        InspectorTab::CodeIntel => {
                            let max = self.repo_map.ranked_files.len().saturating_sub(1);
                            self.selected_map_file = (self.selected_map_file + 1).min(max);
                        }
                        InspectorTab::Swarm if self.workers.selected.is_some() => {
                            self.inspector_scroll = self.inspector_scroll.saturating_sub(2);
                        }
                        InspectorTab::Swarm => {
                            let max = self
                                .swarm_dag
                                .as_ref()
                                .map_or(0, |d| d.nodes.len().saturating_sub(1));
                            self.selected_swarm_node = (self.selected_swarm_node + 1).min(max);
                        }
                        InspectorTab::Crew => {
                            let max = self.control_plane.crewmates.len().saturating_sub(1);
                            self.selected_crewmate = (self.selected_crewmate + 1).min(max);
                        }
                        InspectorTab::Missions => {
                            let max = self.control_plane.missions.len().saturating_sub(1);
                            self.selected_mission = (self.selected_mission + 1).min(max);
                        }
                        InspectorTab::Mesh => {
                            let max = self.control_plane.mesh_nodes.len().saturating_sub(1);
                            self.selected_mesh_node = (self.selected_mesh_node + 1).min(max);
                        }
                    }
                } else {
                    self.scroll_transcript(true, 1);
                }
            }
            Message::ToggleEntry(idx) => self.toggle_entry(idx, false),
            Message::SelectProvenance(idx) => {
                self.provenance_state.select(Some(idx));
            }
            Message::SelectDiff(idx) => {
                if idx < self.diffs.len() {
                    self.selected_diff = idx;
                    self.inspector_scroll = 0;
                }
            }
            Message::SelectEvent(idx) => {
                if idx < self.events.len() {
                    self.selected_event = idx;
                }
            }
            Message::SelectRepoMapFile(idx) => {
                if idx < self.repo_map.ranked_files.len() {
                    self.selected_map_file = idx;
                }
            }
            Message::RefreshRepoMap => {
                self.status_line = "Rebuilding PageRank repo-map…".into();
                cmds.push(Command::RefreshRepoMap);
            }
            Message::RepoMapUpdated(map) => {
                self.selected_map_file = self
                    .selected_map_file
                    .min(map.ranked_files.len().saturating_sub(1));
                self.status_line = format!(
                    "Repo-map: {} files, {} symbols (~{} tok)",
                    map.files_indexed, map.total_symbols, map.estimated_tokens
                );
                self.repo_map = map;
            }
            Message::RunDiagnostics => {
                self.status_line = "Running workspace Cargo diagnostics…".into();
                cmds.push(Command::RunDiagnostics);
            }
            Message::DiagnosticsUpdated(diags) => {
                self.status_line = format!("Diagnostics: {} messages", diags.len());
                self.diagnostics = diags;
            }
            Message::McpSnapshotUpdated(snap) => {
                self.mcp_snapshot = snap;
            }
            Message::CycleTheme => {
                self.theme_preset = self.theme_preset.next();
                self.theme_shown = self.theme_preset;
                self.theme = Theme::for_preset(self.theme_preset);
                self.transitions.trigger();
                self.status_line = format!("Theme: {}", self.theme_preset.label());
            }
            Message::OpenThemes => {
                if self.pending_approval.is_some() {
                    return cmds;
                }
                self.sessions_modal_open = false;
                self.inbox_modal_open = false;
                self.palette_open = true;
                self.palette_page = PalettePage::Themes;
                self.palette_query.clear();
                let current = ThemePreset::ALL
                    .iter()
                    .position(|preset| *preset == self.theme_preset);
                self.palette_state = ListState::default().with_selected(current.or(Some(0)));
            }
            Message::ToggleShellDrawer => {
                self.shell_drawer_open = !self.shell_drawer_open;
                self.transitions.trigger();
                self.status_line = if self.shell_drawer_open {
                    "Sandboxed Shell Drawer open (run `/shell <cmd>`)"
                } else {
                    "Sandboxed Shell Drawer hidden"
                }
                .into();
            }
            Message::RunShellCommand(cmd) => {
                self.shell_drawer_open = true;
                self.shell_last_cmd.clone_from(&cmd);
                self.shell_scroll = 0;
                self.shell_history.push(format!("$ {cmd}"));
                self.status_line = format!("Running sandboxed shell `{cmd}`…");
                cmds.push(Command::RunConsoleShell(cmd));
            }
            Message::ShellCommandCompleted(output) => {
                for line in output.lines().take(24) {
                    self.shell_history.push(line.to_owned());
                }
                if self.shell_history.len() > 80 {
                    let excess = self.shell_history.len() - 80;
                    self.shell_history.drain(..excess);
                }
                self.transitions.trigger();
                self.status_line = format!("Shell finished: `{}`", self.shell_last_cmd);
            }
            Message::SelectSwarmNode(idx) => {
                let len = self.swarm_dag.as_ref().map_or(0, |d| d.nodes.len());
                if idx < len {
                    self.selected_swarm_node = idx;
                }
            }
            Message::RunSwarm => {
                let goal = self.input.trim().to_owned();
                if goal.is_empty() {
                    self.status_line = "Enter a swarm goal in the composer first".into();
                    return cmds;
                }
                self.status_line = format!("Planning: {goal}");
                cmds.push(Command::PlanSwarm(goal));
            }
            Message::SwarmPlanned(dag) => {
                let goal = dag.goal.clone();
                self.diagrams.close();
                self.diagrams.record_run(&dag);
                self.swarm_dag = Some(dag.clone());
                self.selected_swarm_node = 0;
                self.active_pane = PaneId::Inspector;
                self.inspector_tab = InspectorTab::Swarm;
                self.transitions.trigger();
                self.status_line = format!("Running plan: {goal}");
                cmds.push(Command::RunSwarm(dag));
            }
            Message::SwarmUpdated(dag) => {
                let (done, _, halted, total) = dag.progress();
                self.status_line =
                    format!("Workflow: {done}/{total} steps done ({halted} stopped)");
                self.diagrams.record_run(&dag);
                self.swarm_dag = Some(dag);
                self.transitions.trigger();
            }
            Message::ExportSwarmMermaid => {
                cmds.extend(self.update(Message::SelectInspectorTab(InspectorTab::Swarm)));
                self.diagrams.open = true;
                self.status_line = "Diagrams · ←/→ cycle · ↑/↓ scroll · Esc back".into();
            }
            Message::InputChar(ch) => {
                if self.pending_question.is_some() {
                    if self.approval_keys_wait() {
                        return cmds;
                    }
                    self.question_char(ch);
                    return cmds;
                }
                if self.pending_approval.is_some() {
                    // Catch the slash even during the opening key delay. Otherwise
                    // the 'a' in /untaint could be interpreted as Allow once.
                    if self.denial_note.is_none() && (ch == '/' || self.approval_slash.is_some()) {
                        let text = self.approval_slash.get_or_insert_with(String::new);
                        if text.len() <= "/untaint".len() {
                            text.push(ch);
                        }
                        self.status_line = "Approval paused · Enter submits /untaint or clears other typed commands".into();
                        return cmds;
                    }
                    if self
                        .approval_armed_at
                        .is_some_and(|armed| std::time::Instant::now() < armed)
                    {
                        self.status_line =
                            "Approval prompt just opened · read it, then choose an answer".into();
                        return cmds;
                    }
                    if let Some(note) = self.denial_note.as_mut() {
                        if !ch.is_control() {
                            note.push(ch);
                        }
                        return cmds;
                    }
                    match ch {
                        'r' | 'R' => return self.update(Message::BeginDenialReason),
                        'a' | 'A' => {
                            return self
                                .update(Message::ResolveApproval(ApprovalDecision::AllowOnce));
                        }
                        's' | 'S' => {
                            return self
                                .update(Message::ResolveApproval(ApprovalDecision::AllowSession));
                        }
                        'p' | 'P' => {
                            return self
                                .update(Message::ResolveApproval(ApprovalDecision::AllowPrefix));
                        }
                        'f' | 'F' => {
                            return self
                                .update(Message::ResolveApproval(ApprovalDecision::AllowAlways));
                        }
                        'd' | 'D' => {
                            return self.update(Message::ResolveApproval(ApprovalDecision::Deny));
                        }
                        'u' | 'U' if self.untaint_applies() => {
                            return self.untaint_from_prompt();
                        }
                        _ => {}
                    }
                } else if self.inbox_modal_open {
                    match ch {
                        'd' | 'D' => {
                            return self
                                .update(Message::ResolveSelectedInboxCard(Some("dismiss".into())));
                        }
                        'r' | 'R' => return self.update(Message::RefreshControlPlane),
                        'b' | 'B' => return self.update(Message::EmitBriefing),
                        _ => {}
                    }
                } else if self.sessions_modal_open {
                    self.sessions_query.push(ch);
                    self.sessions_selected = 0;
                    let q = self.sessions_query.trim().to_owned();
                    if !q.is_empty() {
                        cmds.push(Command::SearchSessions(q));
                    }
                } else if self.palette_open {
                    self.palette_query.push(ch);
                    self.palette_state.select(Some(0));
                } else if ch == '?' && self.input.is_empty() && !self.is_busy {
                    // A lone ? on an empty composer lists the commands.
                    return self.dispatch_action_key("help");
                } else {
                    self.active_pane = PaneId::Composer;
                    self.history_cursor = None;
                    self.last_typed_at = Some(std::time::Instant::now());
                    self.insert_str_at_cursor(&ch.to_string());
                    self.slash_selected = 0;
                }
            }
            Message::InputNewline => {
                if !self.palette_open
                    && !self.sessions_modal_open
                    && !self.inbox_modal_open
                    && self.pending_approval.is_none()
                {
                    self.insert_str_at_cursor("\n");
                    self.sync_raw_viewport_height(&mut cmds);
                }
            }
            Message::Paste(text) => {
                if self.sessions_modal_open {
                    let flat = text.replace(['\r', '\n'], " ");
                    self.sessions_query.push_str(flat.trim());
                    self.sessions_selected = 0;
                    let q = self.sessions_query.trim().to_owned();
                    if q.is_empty() {
                        self.sessions_hits.clear();
                    } else {
                        cmds.push(Command::SearchSessions(q));
                    }
                } else if self.palette_open {
                    self.palette_query.push_str(&text.replace('\n', " "));
                    self.palette_state.select(Some(0));
                } else if let Some(question) = self.pending_question.as_mut() {
                    question
                        .typed
                        .push_str(text.replace(['\r', '\n'], " ").trim());
                } else if let Some(note) = self.denial_note.as_mut() {
                    note.push_str(text.replace(['\r', '\n'], " ").trim());
                } else if !self.inbox_modal_open && self.pending_approval.is_none() {
                    self.active_pane = PaneId::Composer;
                    self.history_cursor = None;
                    self.slash_selected = 0;
                    self.last_typed_at = Some(std::time::Instant::now());
                    self.insert_str_at_cursor(&text);
                    self.sync_raw_viewport_height(&mut cmds);
                }
            }
            Message::InputBackspace => {
                if self.sessions_modal_open {
                    self.sessions_query.pop();
                    self.sessions_selected = 0;
                    let q = self.sessions_query.trim().to_owned();
                    if q.is_empty() {
                        self.sessions_hits.clear();
                    } else {
                        cmds.push(Command::SearchSessions(q));
                    }
                } else if self.palette_open {
                    self.palette_query.pop();
                    self.palette_state.select(Some(0));
                } else if let Some(question) = self.pending_question.as_mut() {
                    question.typed.pop();
                } else if let Some(note) = self.denial_note.as_mut() {
                    note.pop();
                } else if !self.inbox_modal_open
                    && self.pending_approval.is_none()
                    && self.cursor_byte > 0
                {
                    self.history_cursor = None;
                    self.last_typed_at = Some(std::time::Instant::now());
                    let prev = self.prev_char_boundary(self.cursor_byte);
                    self.input.replace_range(prev..self.cursor_byte, "");
                    self.cursor_byte = prev;
                    self.slash_selected = 0;
                    self.sync_raw_viewport_height(&mut cmds);
                }
            }
            Message::InputDelete => {
                if !self.palette_open
                    && !self.sessions_modal_open
                    && !self.inbox_modal_open
                    && self.pending_approval.is_none()
                    && self.cursor_byte < self.input.len()
                {
                    self.history_cursor = None;
                    let next = self.next_char_boundary(self.cursor_byte);
                    self.input.replace_range(self.cursor_byte..next, "");
                    self.sync_raw_viewport_height(&mut cmds);
                }
            }
            Message::CursorLeft => {
                if self.inbox_modal_open {
                    return self.update(Message::InboxOptionLeft);
                } else if !self.palette_open
                    && !self.sessions_modal_open
                    && self.pending_approval.is_none()
                    && self.cursor_byte > 0
                {
                    self.cursor_byte = self.prev_char_boundary(self.cursor_byte);
                }
            }
            Message::CursorRight => {
                if self.inbox_modal_open {
                    return self.update(Message::InboxOptionRight);
                } else if !self.palette_open
                    && !self.sessions_modal_open
                    && self.pending_approval.is_none()
                    && self.cursor_byte < self.input.len()
                {
                    self.cursor_byte = self.next_char_boundary(self.cursor_byte);
                }
            }
            Message::CursorHome => {
                if !self.palette_open
                    && !self.sessions_modal_open
                    && !self.inbox_modal_open
                    && self.pending_approval.is_none()
                {
                    self.cursor_byte = 0;
                }
            }
            Message::CursorEnd => {
                if !self.palette_open
                    && !self.sessions_modal_open
                    && !self.inbox_modal_open
                    && self.pending_approval.is_none()
                {
                    self.cursor_byte = self.input.len();
                }
            }
            Message::KillLine => {
                if !self.palette_open
                    && !self.sessions_modal_open
                    && !self.inbox_modal_open
                    && self.pending_approval.is_none()
                {
                    self.history_cursor = None;
                    self.input.clear();
                    self.cursor_byte = 0;
                    self.slash_selected = 0;
                    self.sync_raw_viewport_height(&mut cmds);
                }
            }
            Message::DeleteWord => {
                if !self.palette_open
                    && !self.sessions_modal_open
                    && !self.inbox_modal_open
                    && self.pending_approval.is_none()
                    && self.cursor_byte > 0
                {
                    let mut start = self.cursor_byte;
                    while start > 0 {
                        let prev = self.prev_char_boundary(start);
                        if !self.input[prev..start].chars().all(char::is_whitespace) {
                            break;
                        }
                        start = prev;
                    }
                    while start > 0 {
                        let prev = self.prev_char_boundary(start);
                        if self.input[prev..start].chars().all(char::is_whitespace) {
                            break;
                        }
                        start = prev;
                    }
                    self.input.replace_range(start..self.cursor_byte, "");
                    self.cursor_byte = start;
                    self.sync_raw_viewport_height(&mut cmds);
                }
            }
            Message::Submit => {
                if self.inbox_modal_open {
                    return self.update(Message::ResolveSelectedInboxCard(None));
                } else if self.sessions_modal_open {
                    if !self.sessions_query.trim().is_empty() {
                        if let Some(hit) = self.sessions_hits.get(self.sessions_selected) {
                            let sid = hit.session_id;
                            return self.update(Message::SwitchToSession(sid));
                        }
                    } else if let Some(sel) = self.sessions_list.get(self.sessions_selected) {
                        let sid = sel.id;
                        return self.update(Message::SwitchToSession(sid));
                    }
                } else if self.palette_open {
                    if let Some(idx) = self.palette_state.selected() {
                        return self.update(Message::ExecutePaletteIndex(idx));
                    }
                } else if self.pending_question.is_some() {
                    return self.submit_answer();
                } else if let Some(note) = self.denial_note.clone() {
                    if self.approval_keys_wait() {
                        return cmds;
                    }
                    return self.update(Message::DenyWithReason(note));
                } else if self.pending_approval.is_some() {
                    if let Some(command) = self.approval_slash.take() {
                        if command == "/untaint" && self.untaint_applies() {
                            return self.untaint_from_prompt();
                        }
                        self.status_line = "Command ignored · approval still pending".into();
                        return cmds;
                    }
                    self.status_line =
                        "Approval required: [a] allow once, [d]/[Esc] deny, [r] deny with a reason"
                            .into();
                } else if !self.slash_matches().is_empty() {
                    return self.update(Message::ExecuteSlashIndex(self.slash_selected));
                } else if self.cursor_byte > 0 && self.input[..self.cursor_byte].ends_with('\\') {
                    let slash_pos = self.cursor_byte - 1;
                    self.input.replace_range(slash_pos..self.cursor_byte, "\n");
                    self.cursor_byte = slash_pos + 1;
                    self.slash_selected = 0;
                    self.sync_raw_viewport_height(&mut cmds);
                } else {
                    let mut prompt = self.input.trim().to_owned();
                    if let Some(note) = prompt
                        .strip_prefix('#')
                        .filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
                    {
                        // `#` or `# text` is kept as a draft, never sent. `#123`, `#!/bin/sh` and
                        // `## Heading` are ordinary messages.
                        let note = note.to_owned();
                        return self.save_draft(&note);
                    }
                    if let Some(rest) = prompt.strip_prefix("\\#") {
                        // `\#` sends a message that really starts with `#`.
                        prompt = format!("#{rest}");
                    }
                    if !prompt.is_empty() {
                        self.history_cursor = None;
                        self.history_draft.clear();
                        self.input.clear();
                        self.cursor_byte = 0;
                        if self.is_busy {
                            return self.queue_prompt(prompt);
                        }
                        let mut out = self.dispatch_prompt(prompt);
                        self.sync_raw_viewport_height(&mut out);
                        return out;
                    }
                }
            }
            Message::ExecutePaletteIndex(idx) => {
                match self.palette_page {
                    PalettePage::Prompts => {
                        let chosen = self.prompt_choices().nth(idx).map(|(i, _)| i);
                        if let Some(entry) = chosen {
                            self.palette_open = false;
                            self.palette_query.clear();
                            self.jump_to_prompt(entry, &mut cmds);
                        }
                        return cmds;
                    }
                    PalettePage::Rewind => {
                        let seq = self.rewind_choices().nth(idx).map(|p| p.1);
                        if let Some(seq) = seq {
                            self.palette_page = PalettePage::ConfirmRewind(seq);
                            self.palette_state = ListState::default().with_selected(Some(0));
                            self.palette_query.clear();
                        }
                        return cmds;
                    }
                    PalettePage::ConfirmRewind(seq) => {
                        self.palette_open = false;
                        if idx == 0
                            && !self.is_busy
                            && let Some(row) = self.rewind_prompts.iter().find(|p| p.1 == seq)
                        {
                            cmds.push(Command::RewindPrompt(seq, row.2.clone()));
                        }
                        return cmds;
                    }
                    PalettePage::Voice | PalettePage::VoiceTiming => {
                        return self.voice_menu_action(idx);
                    }
                    PalettePage::VoicePick(field, from_models) => {
                        return self.choose_voice(field, from_models, idx);
                    }
                    PalettePage::Roles => {
                        if let Some((page, _)) = self.role_choices().get(idx) {
                            let page = *page;
                            if page == PalettePage::Effort {
                                self.open_effort();
                                return cmds;
                            }
                            self.voice_page(page, 0);
                            if matches!(page, PalettePage::VoicePick(..)) {
                                self.voice.discovering = true;
                                return vec![Command::DiscoverVoice];
                            }
                            self.discovered_specs = None;
                            return vec![Command::DiscoverModels(self.discovery_providers.clone())];
                        }
                        return cmds;
                    }
                    PalettePage::Effort => {
                        if let Some((level, _)) = self.effort_choices().get(idx).copied() {
                            self.palette_open = false;
                            self.palette_query.clear();
                            return vec![Command::ModelSetting("effort".into(), level.into())];
                        }
                        return cmds;
                    }
                    PalettePage::Models(role) => {
                        if let Some(spec) = self.model_choices().get(idx) {
                            self.palette_open = false;
                            self.palette_query.clear();
                            return vec![Command::SetRoleModel(role, spec.clone())];
                        }
                        return cmds;
                    }
                    PalettePage::Themes => {
                        if let Some(preset) = self.theme_choices().get(idx).copied() {
                            self.theme_preset = preset;
                            self.palette_open = false;
                            self.palette_query.clear();
                            self.transitions.trigger();
                            self.status_line = format!("Theme: {}", preset.label());
                        }
                        return cmds;
                    }
                    PalettePage::Commands => {}
                }
                let actions = self.filtered_palette();
                if let Some(action) = actions.get(idx).copied() {
                    self.palette_open = false;
                    self.palette_query.clear();
                    return self.dispatch_action_key(action.key);
                }
                let command = self.matching_commands().nth(idx - actions.len()).cloned();
                if let Some((name, about)) = command {
                    self.palette_open = false;
                    self.palette_query.clear();
                    let out = self.update(Message::SystemNotice(format!("{name} --help\n{about}")));
                    self.status_line = "CLI reference · Run in a separate terminal".into();
                    self.active_pane = PaneId::Conversation;
                    self.transcript_state.follow_last();
                    return out;
                }
            }
            Message::ExecuteSlashIndex(idx) => {
                let matches = self.slash_matches();
                if let Some(action) = matches.get(idx).copied() {
                    self.input.clear();
                    self.cursor_byte = 0;
                    self.slash_selected = 0;
                    return self.dispatch_action_key(action.key);
                }
            }
            Message::CycleApprovalMode => {
                let next = match self.approval_mode {
                    ApprovalMode::AskAllMutating => ApprovalMode::ReadOnlyPlan,
                    ApprovalMode::ReadOnlyPlan => ApprovalMode::AutoApproveAll,
                    ApprovalMode::AutoApproveAll => ApprovalMode::AskAllMutating,
                };
                return self.set_approval_mode(next);
            }
            Message::ToggleWorkspaceTrust => {
                let next = !self.policy_snapshot.repo_trusted;
                self.status_line = "Updating workspace trust…".into();
                cmds.push(Command::SetWorkspaceTrusted(next));
                cmds.push(Command::RefreshPolicySnapshot);
                cmds.push(Command::RefreshMcpSnapshot);
            }
            Message::DraftPrompt(prompt) => {
                self.input = prompt;
                self.cursor_byte = self.input.len();
                self.active_pane = PaneId::Composer;
                self.sync_raw_viewport_height(&mut cmds);
            }
            Message::OpenRewind => {
                if self.is_busy {
                    self.status_line = "Wait for this turn to finish before rewinding".into();
                    return cmds;
                }
                self.palette_open = true;
                self.palette_page = PalettePage::Rewind;
                self.palette_state = ListState::default().with_selected(Some(0));
                self.palette_query.clear();
            }
            Message::ForkAtSelectedEvent => {
                if let Some(ev) = self.events.get(self.selected_event) {
                    cmds.push(Command::ForkSessionAt(ev.seq));
                }
            }
            Message::QueueAck { local, id } => {
                if let Some(message) = self.queued_prompts.iter_mut().find(|m| m.local == local) {
                    message.id = Some(id);
                } else {
                    // It was edited or removed before the kernel answered. Take it back.
                    cmds.push(Command::UnqueueMessage(id));
                }
            }
            Message::EditQueued(index) => return self.edit_queued(index),
            Message::EditDraft(index) => return self.edit_draft(index),
            Message::RemoveDraft(index) => {
                if index < self.drafts.len() {
                    self.drafts.remove(index);
                    self.status_line = "Draft removed".into();
                }
            }
            Message::RemoveQueued(index) => {
                if self.take_queued(index, &mut cmds).is_some() {
                    self.status_line = "Queued message removed".into();
                }
            }
            Message::BeginDenialReason => {
                if self.pending_approval.is_some() && self.pending_question.is_none() {
                    self.denial_note = Some(String::new());
                    self.status_line =
                        "Type why you are denying this · Enter denies and sends it · Esc goes back"
                            .into();
                }
            }
            Message::DenyWithReason(reason) => {
                self.denial_note = None;
                let reason = reason.trim().to_owned();
                if reason.is_empty() {
                    return self.update(Message::ResolveApproval(ApprovalDecision::Deny));
                }
                if let Some(done) = self.pending_approval.take() {
                    self.status_line =
                        crate::words::decision_text(ApprovalDecision::Deny, &done.tool_name, None)
                            + " · the model will see your reason";
                    cmds.push(Command::SendDenial(reason));
                }
            }
            Message::ResolveApproval(decision) => {
                self.untaint_prompt_armed = false;
                self.untaint_armed = false;
                if let Some(done) = self.pending_approval.take() {
                    self.denial_note = None;
                    if decision == ApprovalDecision::AllowSession && !done.offers_session() {
                        self.status_line = "Choose one of the approvals shown, or deny it.".into();
                        self.pending_approval = Some(done);
                        return cmds;
                    }
                    let nothing_to_remember = match decision {
                        ApprovalDecision::AllowPrefix => done.suggested_prefix.is_none(),
                        ApprovalDecision::AllowAlways => {
                            done.suggested_prefix.is_none() && done.access.is_none()
                        }
                        _ => false,
                    };
                    if nothing_to_remember {
                        // Nothing to remember by prefix or folder. Keep asking.
                        self.status_line =
                            "There is nothing safe to remember for this request. Allow it once, or deny it."
                                .into();
                        self.pending_approval = Some(done);
                        return cmds;
                    }
                    self.status_line = crate::words::decision_text(
                        decision,
                        &done.tool_name,
                        done.suggested_prefix.as_deref(),
                    );
                    if matches!(
                        decision,
                        ApprovalDecision::AllowSession
                            | ApprovalDecision::AllowPrefix
                            | ApprovalDecision::AllowAlways
                    ) {
                        if self.policy_snapshot.tainted && done.access.is_none() {
                            // The kernel will not keep it: say so, or it looks like the answer
                            // was lost and the same prompt comes back.
                            self.status_line = "Allowed this call only · this chat read untrusted content, so approvals are not remembered. /untaint ends that after you review it".into();
                        }
                        self.grants_dirty = true;
                    }
                    cmds.push(Command::SendApproval(decision));
                }
            }
            Message::ApprovalArrived(req) => {
                if !self.window_focused {
                    cmds.push(Command::DesktopNotify(format!(
                        "epiCradle requires approval: {}",
                        req.reason
                    )));
                }
                if self.user_is_typing() {
                    self.status_line = format!(
                        "Approval waiting for {} · press Tab to review it (your typing is safe)",
                        req.tool_name
                    );
                    self.held_prompt = Some((req, None));
                    return cmds;
                }
                self.status_line = format!("Awaiting approval · {}", req.tool_name);
                self.palette_open = false;
                self.sessions_modal_open = false;
                self.inbox_modal_open = false;
                self.dragging = None;
                self.approval_scroll = 0;
                self.hitmap.clear();
                self.approval_armed_at = Some(std::time::Instant::now() + APPROVAL_KEY_DELAY);
                self.denial_note = None;
                self.approval_slash = None;
                self.pending_approval = Some(req);
            }
            Message::QuestionArrived(approval, question) => {
                let who = question
                    .asker
                    .as_ref()
                    .map_or_else(String::new, |name| format!(" from {name}"));
                if !self.window_focused {
                    cmds.push(Command::DesktopNotify(format!(
                        "epiCradle has a question: {}",
                        question.question
                    )));
                }
                if self.user_is_typing() {
                    self.status_line = format!(
                        "Question{who} waiting · press Tab to answer it (your typing is safe)"
                    );
                    self.held_prompt = Some((approval, Some(question)));
                    return cmds;
                }
                self.status_line = format!("Question{who} · answer to continue");
                self.palette_open = false;
                self.sessions_modal_open = false;
                self.inbox_modal_open = false;
                self.dragging = None;
                self.approval_scroll = 0;
                self.hitmap.clear();
                self.approval_armed_at = Some(std::time::Instant::now() + APPROVAL_KEY_DELAY);
                self.pending_approval = Some(approval);
                self.pending_question = Some(question);
            }
            Message::AnswerQuestion(reply) => {
                if self.pending_question.take().is_some() {
                    self.pending_approval = None;
                    self.status_line = match &reply {
                        QuestionReply::Answered(_) => "Answer sent".into(),
                        QuestionReply::Declined => "You chose not to answer".into(),
                        QuestionReply::Unavailable => "No answer sent".into(),
                    };
                    cmds.push(Command::SendAnswer(reply));
                }
            }
            Message::KernelEvent(env) => {
                self.apply_kernel_event(&env, &mut cmds);
            }
            Message::GrantsUpdated(grants) => {
                self.grants_dirty = false;
                self.grants = grants;
            }
            Message::GrantGiven(result) => {
                let notice = match result {
                    Ok(grant) => {
                        cmds.push(Command::RefreshGrants);
                        format!(
                            "Allowed: {}. Remove it from the Policy tab, or with /revoke <number>.",
                            grant_text(&grant)
                        )
                    }
                    Err(why) => why,
                };
                return {
                    let mut more = self.update(Message::SystemNotice(notice));
                    cmds.append(&mut more);
                    cmds
                };
            }
            Message::HandoffPulled(result) => {
                self.background_work = self.background_work.saturating_sub(1);
                match result {
                    Ok(_) if self.is_busy => {
                        return self.update(Message::SystemNotice(
                            "A turn is running. Run /handoff pull again when it ends.".into(),
                        ));
                    }
                    Ok(prompt) => {
                        // The checklist is restored; the handoff is the first message.
                        return self.dispatch_prompt(prompt);
                    }
                    Err(why) => return self.update(Message::SystemNotice(why)),
                }
            }
            Message::RevokeGrant(idx) => {
                if let Some(grant) = self.grants.get(idx).cloned() {
                    self.status_line = format!("Removing: {}", grant_text(&grant));
                    cmds.push(Command::RevokeGrant(grant));
                } else {
                    self.status_line =
                        "No standing approval with that number. See the Policy tab.".into();
                }
            }
            Message::PolicySnapshotUpdated(snap) => {
                if !snap.auto_presets.is_empty()
                    && snap.auto_presets != self.policy_snapshot.auto_presets
                {
                    self.status_line = format!(
                        "Auto-selected sandbox presets: {}",
                        snap.auto_presets.join(", ")
                    );
                }
                self.policy_snapshot = snap;
            }
            Message::Restored { notice, undo } => {
                self.background_work = self.background_work.saturating_sub(1);
                self.undo_checkpoint = undo;
                return self.update(Message::SystemNotice(notice));
            }
            Message::ContextMeasured { tokens, window } => {
                self.context_tokens = tokens;
                if window > 0 {
                    self.context_window = window;
                }
            }
            Message::TaskFinished(notice) => {
                self.background_work = self.background_work.saturating_sub(1);
                return self.update(Message::SystemNotice(notice));
            }
            Message::SystemNotice(notice) => {
                notice
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .clone_into(&mut self.status_line);
                self.entries.push(TranscriptEntry {
                    title: "System".into(),
                    body: notice,
                    kind: TranscriptKind::System {
                        show_quick_actions: false,
                    },
                    flushed_to_scrollback: false,
                });
                if self.mode == UiMode::Raw {
                    cmds.push(Command::FlushRawScrollback);
                }
            }
            Message::TurnFailed(message) => {
                self.pending_calls.clear();
                let message = crate::words::plain_error(&message);
                self.is_busy = false;
                self.clear_approval();
                self.streaming_text.clear();
                self.streaming_thinking.clear();
                // The kernel usually reports the same failure as an event first. Show it once.
                if !self.error_already_shown(&message) {
                    self.entries.push(TranscriptEntry {
                        title: "Error".into(),
                        body: message.clone(),
                        kind: TranscriptKind::System {
                            show_quick_actions: false,
                        },
                        flushed_to_scrollback: false,
                    });
                }
                self.status_line = format!("Error: {message}");
                self.restore_queued();
                cmds.push(Command::SetTerminalProgress(2, 100));
                if self.mode == UiMode::Raw {
                    cmds.push(Command::FlushRawScrollback);
                }
            }
            Message::TurnFinished(finish_reason) => {
                // The turn-ended event normally arrives first and already ended this turn. Its
                // late echo must not end the next one.
                if self.turn_end_acks > 0 {
                    self.turn_end_acks -= 1;
                } else if self.is_busy || self.pending_approval.is_some() {
                    self.is_busy = false;
                    self.clear_approval();
                    self.streaming_text.clear();
                    self.streaming_thinking.clear();
                    self.ledger.record_turn();
                    self.finish_turn(finish_reason, &mut cmds);
                    cmds.push(Command::SetTerminalProgress(0, 0));
                    if self.mode == UiMode::Raw {
                        cmds.push(Command::FlushRawScrollback);
                    }
                }
            }
            Message::EvolutionCompleted {
                summary,
                diff_label,
                unified_diff,
            } => {
                self.background_work = self.background_work.saturating_sub(1);
                self.status_line.clone_from(&summary);
                self.entries.push(TranscriptEntry {
                    title: "Harness evolution".into(),
                    body: summary,
                    kind: TranscriptKind::System {
                        show_quick_actions: false,
                    },
                    flushed_to_scrollback: false,
                });
                if let Some(unified) = unified_diff
                    && !unified.trim().is_empty()
                {
                    self.diffs.push(DiffRecord {
                        undo_path: None,
                        label: diff_label.unwrap_or_else(|| "Harness Evolution".into()),
                        unified,
                    });
                    self.selected_diff = self.diffs.len().saturating_sub(1);
                    if self.browser.is_none() {
                        self.inspector_tab = InspectorTab::Diffs;
                    }
                    self.transitions.trigger();
                }
                if self.mode == UiMode::Raw {
                    cmds.push(Command::FlushRawScrollback);
                }
            }
            Message::Tick => {
                self.spinner_tick = self.spinner_tick.wrapping_add(1);
                self.transitions.step();
                if self.held_prompt.is_some() && !self.user_is_typing() {
                    self.surface_held_prompt();
                }
            }
            Message::MouseMove { col, row } => {
                if self.mode == UiMode::Workspace {
                    self.hovered = self.hitmap.hit_test(col, row);
                    if self.palette_open
                        && matches!(self.palette_page, PalettePage::Themes)
                        && let Some(RegionId::PaletteItem(idx)) = self.hovered
                    {
                        self.palette_state.select(Some(idx));
                    }
                }
            }
            Message::MouseDrag { col, row } => {
                if self.pane_text.extend(col, row) {
                    return cmds;
                }
                if self.selection.is_some() {
                    self.extend_selection(col, row);
                    return cmds;
                }
                if self.mode == UiMode::Workspace {
                    match self.dragging {
                        Some(DragTarget::Scroll(track, max)) => self.seek_track(track, max, row),
                        Some(DragTarget::Transcript) => {
                            return self.handle_region_click(
                                RegionId::ConvScrollbarTrack,
                                col,
                                row,
                            );
                        }
                        Some(DragTarget::Vertical) if self.last_main_area.width > 0 => {
                            let rel = col.saturating_sub(self.last_main_area.x);
                            let pct = ((u32::from(rel) * 100)
                                / u32::from(self.last_main_area.width))
                                as u16;
                            self.split_x_pct = pct.clamp(30, 80);
                        }
                        Some(DragTarget::Horizontal) if self.last_left_area.height > 8 => {
                            let bottom = self.last_left_area.bottom();
                            let desired = bottom.saturating_sub(row).clamp(4, 14);
                            self.composer_height = desired;
                        }
                        _ => {}
                    }
                }
            }
            Message::MouseUp => {
                if let Some(text) = self.pane_text.finish() {
                    cmds.push(Command::CopyText(text));
                }
                if let Some(selection) = self.selection.take()
                    && let Some(text) = selection.text(self)
                    && !text.is_empty()
                {
                    cmds.push(Command::CopyText(text.to_owned()));
                }
                self.dragging = None;
            }
            Message::MouseClick { col, row } => {
                self.selection = None;
                self.dragging = None;
                if let Some(region) = self.hitmap.hit_test(col, row) {
                    if matches!(
                        region,
                        RegionId::Pane(PaneId::Inspector)
                            | RegionId::ProvenanceRow(_)
                            | RegionId::DiffSelect(_)
                            | RegionId::EventRow(_)
                            | RegionId::CodeDetail
                            | RegionId::RepoMapRow(_)
                            | RegionId::SwarmNodeRow(_)
                            | RegionId::CrewmateRow(_)
                            | RegionId::MemoryFactRow(_)
                            | RegionId::MissionRow(_)
                            | RegionId::ScheduleRow(_)
                            | RegionId::ArtifactRow(_)
                            | RegionId::MeshNodeRow(_)
                    ) {
                        self.active_pane = PaneId::Inspector;
                        self.pane_text.start(col, row);
                    }
                    return self.handle_region_click(region, col, row);
                }
            }
            Message::MouseScroll { col, row, down } => {
                if self.inbox_modal_open
                    && matches!(
                        self.hitmap.hit_test(col, row),
                        Some(RegionId::InboxBody | RegionId::Track(Track::InboxDetail, _))
                    )
                {
                    self.inbox_scroll = if down {
                        self.inbox_scroll.saturating_add(1)
                    } else {
                        self.inbox_scroll.saturating_sub(1)
                    };
                    return cmds;
                }
                if self.pending_question.is_some() {
                    self.approval_scroll = if down {
                        self.approval_scroll.saturating_add(1)
                    } else {
                        self.approval_scroll.saturating_sub(1)
                    };
                    return cmds;
                }
                if self.pending_approval.is_none()
                    && !self.palette_open
                    && !self.sessions_modal_open
                    && !self.inbox_modal_open
                    && self.slash_matches().is_empty()
                {
                    if self.hitmap.hit_test(col, row) == Some(RegionId::ShellOutput) {
                        self.shell_scroll = if down {
                            self.shell_scroll.saturating_sub(1)
                        } else {
                            self.shell_scroll.saturating_add(1)
                        };
                        return cmds;
                    }
                    if self
                        .hitmap
                        .rect_of(RegionId::WorkerBoard)
                        .is_some_and(|r| r.contains(Position::new(col, row)))
                    {
                        self.workers.offset =
                            self.workers
                                .offset
                                .saturating_add_signed(if down { 2 } else { -2 });
                        return cmds;
                    }
                    // Child controls inherit the wheel behavior of their containing pane.
                    let Some(pane) = [PaneId::Composer, PaneId::Inspector, PaneId::Conversation]
                        .into_iter()
                        .find(|p| {
                            self.hitmap
                                .rect_of(RegionId::Pane(*p))
                                .is_some_and(|r| r.contains(Position::new(col, row)))
                        })
                    else {
                        return cmds;
                    };
                    self.active_pane = pane;
                    if pane == PaneId::Composer {
                        self.move_cursor_visual(if down { 1 } else { -1 });
                        return cmds;
                    }
                }
                return self.update(if down {
                    Message::ScrollDown
                } else {
                    Message::ScrollUp
                });
            }
            Message::CancelOrDismiss => {
                if self.inbox_modal_open {
                    self.inbox_modal_open = false;
                } else if self.sessions_modal_open {
                    self.sessions_modal_open = false;
                } else if self.palette_open {
                    if let PalettePage::VoicePick(field, from_models) = self.palette_page {
                        self.back_from_voice_choice(field, from_models);
                    } else if matches!(self.palette_page, PalettePage::VoiceTiming) {
                        self.back_from_voice_choice(Field::Timing, false);
                    } else {
                        self.palette_open = false;
                        self.palette_query.clear();
                    }
                } else if self.pending_question.is_some() {
                    return self.update(Message::AnswerQuestion(QuestionReply::Declined));
                } else if self.denial_note.take().is_some() {
                    // Back to the choices. Nothing was answered yet.
                    self.status_line = "Approval required · choose an answer".into();
                } else if self.pending_approval.is_some() {
                    return self.update(Message::ResolveApproval(ApprovalDecision::Deny));
                } else if self.is_busy {
                    self.status_line = "Cancelling turn…".into();
                    cmds.push(Command::CancelTurn);
                } else if !self.input.trim().is_empty() {
                    self.stash_draft();
                    self.status_line = "Draft cleared (↑ brings it back)".into();
                } else if self.workers.running > 0 {
                    self.status_line = "Stopping workers…".into();
                    cmds.push(Command::CancelWorkers);
                } else {
                    self.input.clear();
                    self.cursor_byte = 0;
                    self.slash_selected = 0;
                }
            }
            Message::OpenSessionsModal => {
                if self.pending_approval.is_some() {
                    return cmds;
                }
                self.sessions_modal_open = !self.sessions_modal_open;
                self.sessions_query.clear();
                self.sessions_hits.clear();
                if self.sessions_modal_open {
                    self.palette_open = false;
                    self.inbox_modal_open = false;
                    self.sessions_selected = 0;
                    self.sessions_list_state = ListState::default();
                    self.status_line = "Loading persisted sessions…".into();
                    cmds.push(Command::LoadSessionsList);
                }
            }
            Message::SessionsLoaded(list) => {
                self.sessions_selected = list
                    .iter()
                    .position(|s| s.id == self.session_id)
                    .unwrap_or(0);
                self.sessions_list = list;
                self.status_line = format!(
                    "Loaded {} persisted sessions (Enter/Click to switch)",
                    self.sessions_list.len()
                );
            }
            Message::SessionSearchResults(hits) => {
                self.sessions_selected = 0;
                self.sessions_hits = hits;
            }
            Message::SwitchToSession(sid) => {
                if sid != self.session_id
                    && !self.may_leave_turn(LeaveTarget::Chat(sid), "Opening another chat")
                {
                    return cmds;
                }
                self.sessions_modal_open = false;
                self.status_line = "Opening chat…".into();
                cmds.push(Command::SwitchSession(sid));
            }
            Message::CreateNewSession => {
                if !self.may_leave_turn(LeaveTarget::NewChat, "Starting a new chat") {
                    return cmds;
                }
                self.sessions_modal_open = false;
                self.status_line = "Starting a new chat…".into();
                cmds.push(Command::CreateNewSession);
            }
            Message::SessionSwitched {
                session_id,
                history,
            } => {
                self.switch_session(session_id, history);
                cmds.push(Command::MeasureContext);
            }
            Message::ToggleInboxModal => {
                if self.pending_approval.is_some() {
                    return cmds;
                }
                self.inbox_modal_open = !self.inbox_modal_open;
                if self.inbox_modal_open {
                    self.palette_open = false;
                    self.sessions_modal_open = false;
                    self.inbox_selected = 0;
                    self.inbox_detail = None;
                    self.inbox_option_selected = 0;
                    self.sort_pending_cards();
                    self.status_line =
                        format!("Inbox ({} waiting)", self.control_plane.pending_cards.len());
                    cmds.push(Command::RefreshControlPlane);
                }
            }
            Message::RefreshControlPlane => {
                self.status_line = "Refreshing crew, missions, mesh and inbox…".into();
                cmds.push(Command::RefreshControlPlane);
            }
            Message::MissionEdited(id, at, change, result) => {
                self.mission_result(id, at, &change, &result);
                self.status_line = result.err().unwrap_or_else(|| "Mission saved".to_owned());
            }
            Message::ControlPlaneUpdated(mut snap) => {
                self.store_archives(&mut snap);
                self.control_plane = *snap;
                self.sort_pending_cards();
                if self.control_plane.pending_cards.is_empty() {
                    self.inbox_selected = 0;
                    self.inbox_option_selected = 0;
                } else {
                    let max_idx = self.control_plane.pending_cards.len() - 1;
                    self.inbox_selected = self.inbox_selected.min(max_idx);
                    let opt_len = self.control_plane.pending_cards[self.inbox_selected]
                        .options
                        .len();
                    self.inbox_option_selected =
                        self.inbox_option_selected.min(opt_len.saturating_sub(1));
                }
                self.selected_crewmate = self
                    .selected_crewmate
                    .min(self.control_plane.crewmates.len().saturating_sub(1));
                self.selected_memory_fact = self
                    .selected_memory_fact
                    .min(self.control_plane.memory_facts.len().saturating_sub(1));
                self.selected_mission = self
                    .selected_mission
                    .min(self.control_plane.missions.len().saturating_sub(1));
                self.selected_schedule = self
                    .selected_schedule
                    .min(self.control_plane.schedules.len().saturating_sub(1));
                self.selected_artifact = self
                    .selected_artifact
                    .min(self.control_plane.artifacts.len().saturating_sub(1));
                self.selected_mesh_node = self
                    .selected_mesh_node
                    .min(self.control_plane.mesh_nodes.len().saturating_sub(1));
                self.transitions.trigger();
            }
            Message::SelectInboxCard(idx) => {
                if !self.control_plane.pending_cards.is_empty() {
                    self.inbox_selected = idx.min(self.control_plane.pending_cards.len() - 1);
                    self.inbox_option_selected = 0;
                }
            }
            Message::InboxOptionLeft => {
                if let Some(card) = self.control_plane.pending_cards.get(self.inbox_selected)
                    && !card.options.is_empty()
                {
                    self.inbox_option_selected = self
                        .inbox_option_selected
                        .checked_sub(1)
                        .unwrap_or(card.options.len() - 1);
                }
            }
            Message::InboxOptionRight => {
                if let Some(card) = self.control_plane.pending_cards.get(self.inbox_selected)
                    && !card.options.is_empty()
                {
                    self.inbox_option_selected =
                        (self.inbox_option_selected + 1) % card.options.len();
                }
            }
            Message::ResolveSelectedInboxCard(explicit_choice) => {
                if self.pending_approval.is_some() {
                    return cmds;
                }
                if let Some(card) = self.control_plane.pending_cards.get(self.inbox_selected) {
                    let choice = explicit_choice.unwrap_or_else(|| {
                        card.options
                            .get(self.inbox_option_selected)
                            .map_or_else(|| "approve".to_owned(), |o| o.id.clone())
                    });
                    let card_id = card.id;
                    self.status_line = format!("Resolving request · {choice}…");
                    cmds.push(Command::ResolveActionCard {
                        card_id,
                        choice,
                        resolved_by: "tui-operator".into(),
                    });
                } else {
                    self.status_line = "Inbox is empty — nothing is waiting for you".into();
                }
            }
            Message::EmitBriefing => {
                let md = build_briefing_markdown(&self.control_plane.pending_cards);
                self.inbox_modal_open = false;
                if self
                    .entries
                    .iter()
                    .rev()
                    .take_while(|e| !matches!(e.kind, TranscriptKind::User))
                    .find(|e| e.title == "Summary of waiting requests")
                    .is_some_and(|e| e.body == md)
                {
                    self.status_line = "The summary has not changed".into();
                    return cmds;
                }
                self.entries.push(TranscriptEntry {
                    title: "Summary of waiting requests".into(),
                    body: md,
                    kind: TranscriptKind::System {
                        show_quick_actions: false,
                    },
                    flushed_to_scrollback: false,
                });
                self.transcript_state.follow_last();
                self.inbox_modal_open = false;
                self.status_line = "Posted a summary of waiting requests".into();
                if self.mode == UiMode::Raw {
                    cmds.push(Command::FlushRawScrollback);
                }
            }
            Message::SelectCrewmate(idx) => {
                self.selected_crewmate =
                    idx.min(self.control_plane.crewmates.len().saturating_sub(1));
            }
            Message::OpenSelectedCrewmateFrontDesk => {
                if self.pending_approval.is_some() || self.is_busy {
                    return cmds;
                }
                if let Some(cm) = self.control_plane.crewmates.get(self.selected_crewmate) {
                    if cm.status != epicradle_types::CrewmateStatus::Active {
                        self.status_line = "Crewmate blocked · choose Manage to unblock".into();
                        return cmds;
                    }
                    let prompt = format!(
                        "@{} Provide a concise Front-Desk status briefing and check your pending cards.",
                        cm.slug
                    );
                    return self.dispatch_prompt(prompt);
                }
                self.status_line = "No Crewmate selected".into();
            }
            Message::SelectMemoryFact(idx) => {
                self.selected_memory_fact =
                    idx.min(self.control_plane.memory_facts.len().saturating_sub(1));
            }
            Message::PromoteSelectedMemoryFact => {
                if self.pending_approval.is_some() {
                    return cmds;
                }
                if let Some(fact) = self
                    .control_plane
                    .memory_facts
                    .get(self.selected_memory_fact)
                {
                    let next_tier = match fact.tier {
                        MemoryTier::ObservedHypothesis => Some(MemoryTier::VerifiedFact),
                        MemoryTier::VerifiedFact => Some(MemoryTier::PolicyDirective),
                        MemoryTier::PolicyDirective => None,
                    };
                    if let Some(target_tier) = next_tier {
                        self.status_line = format!(
                            "Promoting memory `{}` to {}…",
                            fact.key,
                            target_tier.as_cedar_str()
                        );
                        cmds.push(Command::PromoteMemoryFact {
                            fact_id: fact.id,
                            target_tier,
                        });
                    } else {
                        self.status_line =
                            format!("Memory `{}` is already PolicyDirective", fact.key);
                    }
                } else {
                    self.status_line = "No MemoryFact selected".into();
                }
            }
            Message::SelectMission(idx) => {
                self.selected_mission =
                    idx.min(self.control_plane.missions.len().saturating_sub(1));
            }
            Message::RunSelectedMission => {
                if self.pending_approval.is_some() {
                    return cmds;
                }
                if let Some(m) = self.control_plane.missions.get(self.selected_mission) {
                    self.status_line = format!("Running mission `{}`…", m.slug);
                    cmds.push(Command::RunMission(m.slug.clone()));
                } else {
                    self.status_line = "No Mission selected".into();
                }
            }
            Message::SelectSchedule(idx) => {
                self.selected_schedule =
                    idx.min(self.control_plane.schedules.len().saturating_sub(1));
            }
            Message::TickSelectedSchedule => {
                if self.pending_approval.is_some() {
                    return cmds;
                }
                if let Some(s) = self.control_plane.schedules.get(self.selected_schedule) {
                    self.status_line = format!("Evaluating schedule `{}`…", s.slug);
                    cmds.push(Command::TickSchedule(s.slug.clone()));
                } else {
                    self.status_line = "No Schedule selected".into();
                }
            }
            Message::SelectArtifact(idx) => {
                self.selected_artifact =
                    idx.min(self.control_plane.artifacts.len().saturating_sub(1));
            }
            Message::DeploySelectedArtifact => {
                if self.pending_approval.is_some() {
                    return cmds;
                }
                if let Some(art) = self.control_plane.artifacts.get(self.selected_artifact) {
                    self.status_line = format!("Proposing LocalSandbox deploy for `{}`…", art.slug);
                    cmds.push(Command::ProposeDeploy {
                        artifact_id: art.id,
                        target: DeployTargetKind::LocalSandbox,
                    });
                } else {
                    self.status_line = "No Artifact selected".into();
                }
            }
            Message::ReapExpiredDeployments => {
                if self.pending_approval.is_some() {
                    return cmds;
                }
                self.status_line = "Reaping expired deployments…".into();
                cmds.push(Command::ReapDeployments);
            }
            Message::SelectMeshNode(idx) => {
                self.selected_mesh_node =
                    idx.min(self.control_plane.mesh_nodes.len().saturating_sub(1));
            }
        }
        cmds
    }

    /// Clears the composer but keeps the text one ↑ away, like a sent prompt.
    fn stash_draft(&mut self) {
        let draft = std::mem::take(&mut self.input);
        self.push_prompt_history(&draft);
        self.cursor_byte = 0;
        self.slash_selected = 0;
        self.history_cursor = None;
        self.history_draft.clear();
    }

    /// Asks before an action that would stop the running turn. Returns `true` when the
    /// action may go ahead now.
    fn may_leave_turn(&mut self, target: LeaveTarget, what: &str) -> bool {
        if !self.is_busy || self.leave_armed.as_ref() == Some(&target) {
            self.leave_armed = None;
            return true;
        }
        self.leave_armed = Some(target);
        self.status_line =
            format!("A turn is still running. {what} would stop it. Do it again to confirm.");
        false
    }

    /// Removes the approval or question on screen.
    fn clear_approval(&mut self) {
        self.pending_approval = None;
        self.pending_question = None;
        self.held_prompt = None;
        self.denial_note = None;
    }

    /// True while the user is typing: a keystroke in the last moment, or a draft they touched
    /// recently. A prompt that arrives then waits instead of taking their next key.
    fn user_is_typing(&self) -> bool {
        let Some(at) = self.last_typed_at else {
            return false;
        };
        let since = at.elapsed();
        since < TYPING_GRACE || (!self.input.trim().is_empty() && since < DRAFT_IDLE)
    }

    /// Brings up the prompt that waited for the user to stop typing. Its keys wait a moment,
    /// as for any new prompt.
    fn surface_held_prompt(&mut self) -> bool {
        let Some((approval, question)) = self.held_prompt.take() else {
            return false;
        };
        self.palette_open = false;
        self.sessions_modal_open = false;
        self.inbox_modal_open = false;
        self.dragging = None;
        self.approval_scroll = 0;
        self.hitmap.clear();
        self.approval_armed_at = Some(std::time::Instant::now() + APPROVAL_KEY_DELAY);
        self.denial_note = None;
        self.status_line = if question.is_some() {
            "Question · answer to continue".into()
        } else {
            format!("Awaiting approval · {}", approval.tool_name)
        };
        self.approval_slash = None;
        self.pending_approval = Some(approval);
        self.pending_question = question;
        true
    }

    /// True while the prompt that just opened ignores keys, so a key typed into the composer
    /// a moment ago cannot answer something the user never read.
    fn approval_keys_wait(&mut self) -> bool {
        let waiting = self
            .approval_armed_at
            .is_some_and(|armed| std::time::Instant::now() < armed);
        if waiting {
            self.status_line = "Prompt just opened · read it, then answer".into();
        }
        waiting
    }

    /// A key typed while a question is open: a number or space picks a choice, anything else
    /// is part of a typed answer.
    fn question_char(&mut self, ch: char) {
        let Some(question) = self.pending_question.as_mut() else {
            return;
        };
        if question.typed.is_empty() {
            if let Some(index) = ch
                .to_digit(10)
                .and_then(|d| usize::try_from(d).ok())
                .and_then(|d| d.checked_sub(1))
                .filter(|index| *index < question.options.len())
            {
                question.selected = index;
                if question.multi_select && !question.picked.remove(&index) {
                    question.picked.insert(index);
                }
                return;
            }
            if ch == ' ' && !question.options.is_empty() {
                if question.multi_select {
                    let index = question.selected;
                    if !question.picked.remove(&index) {
                        question.picked.insert(index);
                    }
                }
                return;
            }
        }
        if !ch.is_control() {
            question.typed.push(ch);
        }
    }

    /// Sends what the operator picked or typed, or says what is missing.
    fn submit_answer(&mut self) -> Vec<Command> {
        if self.approval_keys_wait() {
            return Vec::new();
        }
        if let Some(answer) = self
            .pending_question
            .as_ref()
            .and_then(PendingQuestion::answer)
        {
            self.update(Message::AnswerQuestion(QuestionReply::Answered(answer)))
        } else {
            self.status_line =
                "Type an answer and press Enter, or press Esc to skip the question".into();
            Vec::new()
        }
    }

    /// Holds a message typed during a turn. Commands that only look or change a setting
    /// still run at once. Anything else waits and is sent when the turn ends.
    fn queue_prompt(&mut self, prompt: String) -> Vec<Command> {
        if prompt.starts_with('/') && !prompt.starts_with("//") {
            let word = prompt
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_owned();
            if matches!(
                word.as_str(),
                "/compact" | "/rewind" | "/evolve" | "/reflect" | "/clear" | "/new" | "/checkpoint"
            ) {
                self.input = prompt;
                self.cursor_byte = self.input.len();
                self.status_line = format!(
                    "{word} changes the chat or the files. Wait for the turn to end, or press Esc to stop it."
                );
                return Vec::new();
            }
            if let Some(out) = self.try_handle_slash(&prompt) {
                return out;
            }
        }
        let local = self.next_queued_local;
        self.next_queued_local += 1;
        self.queued_prompts.push(QueuedMessage {
            text: prompt.clone(),
            local,
            id: None,
        });
        let waiting = self.queued_prompts.len();
        self.status_line = if waiting == 1 {
            "Queued · the model reads it after its current tool call · ↑ edits it (Esc stops the turn)"
                .into()
        } else {
            format!(
                "{waiting} messages queued · the model reads them in order between tool calls · ↑ edits the last"
            )
        };
        let mut out = vec![Command::QueueMessage {
            local,
            text: prompt,
        }];
        self.sync_raw_viewport_height(&mut out);
        out
    }

    /// Takes the queued message at `index` out of the queue and returns it, with the command
    /// that takes it back from the kernel when the kernel holds it.
    fn take_queued(&mut self, index: usize, cmds: &mut Vec<Command>) -> Option<String> {
        if index >= self.queued_prompts.len() {
            return None;
        }
        let message = self.queued_prompts.remove(index);
        if let Some(id) = message.id {
            cmds.push(Command::UnqueueMessage(id));
        }
        Some(message.text)
    }

    /// Moves a queued message back into the composer so it can be edited. What is already in
    /// the composer stays after it.
    fn edit_queued(&mut self, index: usize) -> Vec<Command> {
        let mut cmds = Vec::new();
        let Some(mut text) = self.take_queued(index, &mut cmds) else {
            return cmds;
        };
        if !self.input.trim().is_empty() {
            text.push_str("\n\n");
            text.push_str(&self.input);
        }
        self.input = text;
        self.cursor_byte = self.input.len();
        self.active_pane = PaneId::Composer;
        self.status_line = "Editing a queued message · Enter queues it again".into();
        self.sync_raw_viewport_height(&mut cmds);
        cmds
    }

    /// Keeps a message that led with `#` as a draft above the composer. It is never sent.
    fn save_draft(&mut self, note: &str) -> Vec<Command> {
        let note = note.trim();
        if note.is_empty() {
            self.status_line =
                "Type your note after the # · Enter keeps it as a draft that is never sent".into();
            return Vec::new();
        }
        self.drafts.push(note.to_owned());
        self.history_cursor = None;
        self.history_draft.clear();
        self.input.clear();
        self.cursor_byte = 0;
        self.status_line = format!(
            "Draft {} kept, never sent · click it or /drafts to edit · \\# starts a real message with #",
            self.drafts.len()
        );
        let mut out = Vec::new();
        self.sync_raw_viewport_height(&mut out);
        out
    }

    /// True when `/untaint` has something to clear: this chat read untrusted content, or a
    /// worker it started carries the flag.
    fn untaint_applies(&self) -> bool {
        self.policy_snapshot.tainted || self.workers.tainted > 0
    }

    /// `u` in an approval prompt of a tainted chat: the first press says what it does, the
    /// second marks the chat clean. The prompt stays open and still needs its own answer.
    fn untaint_from_prompt(&mut self) -> Vec<Command> {
        if !self.untaint_applies() {
            return Vec::new();
        }
        if self.untaint_prompt_armed {
            self.untaint_prompt_armed = false;
            return self.start_task("Marking this chat as clean…", Command::Untaint);
        }
        self.untaint_prompt_armed = true;
        self.status_line = "Press u again to treat this chat as clean: approvals are remembered again and network commands unblock. The outside text stays in the history. This prompt still needs your answer.".into();
        Vec::new()
    }

    /// Moves a draft back into the composer, still led by `# `, so Enter keeps it again. Delete
    /// the `# ` to send it. Refused while the composer holds text, so nothing is merged or lost.
    fn edit_draft(&mut self, index: usize) -> Vec<Command> {
        if index >= self.drafts.len() {
            return Vec::new();
        }
        if !self.input.trim().is_empty() {
            // Merging would reorder what the user is typing. Nothing moves until they choose.
            self.status_line =
                "The composer has text · send or clear it, then open the draft".into();
            return Vec::new();
        }
        self.input = format!("# {}", self.drafts.remove(index));
        self.cursor_byte = self.input.len();
        self.active_pane = PaneId::Composer;
        self.status_line =
            "Editing a draft · Enter keeps it again · delete the # to send it".into();
        let mut cmds = Vec::new();
        self.sync_raw_viewport_height(&mut cmds);
        cmds
    }

    /// `/drafts` lists the drafts, `/drafts <n>` edits one, `/drafts clear` drops them all.
    fn drafts_command(&mut self, args: &str) -> Vec<Command> {
        let args = args.trim();
        if args == "clear" {
            let count = std::mem::take(&mut self.drafts).len();
            self.status_line = format!("{count} drafts removed");
            return Vec::new();
        }
        if self.drafts.is_empty() {
            self.status_line =
                "No drafts yet · start a message with # and press Enter to keep it without sending"
                    .into();
            return Vec::new();
        }
        if args.is_empty() {
            let list = self
                .drafts
                .iter()
                .enumerate()
                .map(|(i, d)| format!("{}. {}", i + 1, d.lines().next().unwrap_or_default()))
                .collect::<Vec<_>>()
                .join("\n");
            return self.update(Message::SystemNotice(format!(
                "Drafts (never sent). Edit one with /drafts <number>, drop all with /drafts clear.\n{list}"
            )));
        }
        match args.parse::<usize>() {
            Ok(n) if n >= 1 && n <= self.drafts.len() => self.edit_draft(n - 1),
            _ => {
                self.status_line = format!("`{args}` is not a draft number · /drafts lists them");
                Vec::new()
            }
        }
    }

    /// True when the latest entry of this turn already shows `message`.
    fn error_already_shown(&self, message: &str) -> bool {
        self.entries
            .iter()
            .rev()
            .take_while(|e| !matches!(e.kind, TranscriptKind::User))
            .any(|e| {
                e.title == "Error"
                    && !e.body.is_empty()
                    && (e.body.contains(message) || message.contains(&e.body))
            })
    }

    /// Ends the running turn: sets the status line, explains an unusual ending, and sends
    /// the next queued message.
    fn finish_turn(&mut self, reason: FinishReason, cmds: &mut Vec<Command>) {
        self.pending_calls.clear();
        self.status_line = crate::words::finish_status(reason).into();
        if let Some(notice) = crate::words::finish_notice(reason)
            && reason != FinishReason::Cancelled
            && !self
                .entries
                .last()
                .is_some_and(|e| e.title == "Turn stopped" && e.body == notice)
        {
            self.entries.push(TranscriptEntry {
                title: "Turn stopped".into(),
                body: notice.into(),
                kind: TranscriptKind::System {
                    show_quick_actions: false,
                },
                flushed_to_scrollback: false,
            });
        }
        if matches!(
            reason,
            FinishReason::Cancelled | FinishReason::Failed | FinishReason::BudgetExceeded
        ) {
            self.restore_queued();
        } else {
            cmds.extend(self.send_queued());
        }
    }

    /// Puts messages that were waiting for the turn back in the composer, unsent. Used when
    /// the turn failed or was stopped, so the text is not lost and not sent into a failure.
    fn restore_queued(&mut self) {
        if self.queued_prompts.is_empty() {
            return;
        }
        let mut draft = std::mem::take(&mut self.queued_prompts)
            .into_iter()
            .map(|message| message.text)
            .collect::<Vec<_>>()
            .join("\n\n");
        if !self.input.is_empty() {
            draft.push_str("\n\n");
            draft.push_str(&self.input);
        }
        self.input = draft;
        self.cursor_byte = self.input.len();
        self.status_line
            .push_str(" · your queued message is back in the composer");
    }

    /// Sends the oldest message typed while the turn was running.
    fn send_queued(&mut self) -> Vec<Command> {
        if self.is_busy || self.queued_prompts.is_empty() {
            return Vec::new();
        }
        let next = self.queued_prompts.remove(0);
        let mut cmds = self.dispatch_prompt(next.text);
        // The rest wait behind the new turn. The kernel forgot what was queued behind the
        // last one, so hand it over again.
        for message in &mut self.queued_prompts {
            message.id = None;
            cmds.push(Command::QueueMessage {
                local: message.local,
                text: message.text.clone(),
            });
        }
        cmds
    }

    fn push_prompt_history(&mut self, prompt: &str) {
        let trimmed = prompt.trim();
        if trimmed.is_empty() {
            return;
        }
        if self.prompt_history.last().is_some_and(|p| p == trimmed) {
            return;
        }
        self.prompt_history.push(trimmed.to_owned());
        if self.prompt_history.len() > 100 {
            self.prompt_history.remove(0);
        }
    }

    fn dispatch_prompt(&mut self, prompt: String) -> Vec<Command> {
        if let Some(inline_cmd) = self.try_handle_slash(&prompt) {
            return inline_cmd;
        }
        // `//text` sends `/text` to the model.
        let prompt = match prompt.strip_prefix("//") {
            Some(rest) => format!("/{rest}"),
            None => prompt,
        };
        self.push_prompt_history(&prompt);
        self.quit_armed = false;
        self.is_busy = true;
        self.streaming_text.clear();
        self.streaming_thinking.clear();
        self.status_line = "Running turn…".into();
        self.transcript_state.follow_last();
        vec![
            Command::SetTerminalProgress(3, 50),
            Command::SubmitPrompt(prompt),
        ]
    }

    fn handle_region_click(&mut self, region: RegionId, col: u16, row: u16) -> Vec<Command> {
        match region {
            RegionId::Track(track, max) => {
                self.dragging = Some(DragTarget::Scroll(track, max));
                self.seek_track(track, max, row);
                vec![]
            }
            RegionId::Menu => {
                self.menu_offset = Some(0);
                self.hitmap.clear();
                vec![]
            }
            RegionId::ZoomModal => {
                self.modal_zoom = !self.modal_zoom;
                Vec::new()
            }
            RegionId::CloseModal
                if self.palette_open || self.inbox_modal_open || self.sessions_modal_open =>
            {
                self.update(Message::CancelOrDismiss)
            }
            RegionId::InputText => {
                self.click_input(col, row);
                vec![]
            }
            RegionId::CopyLatest => self.update(Message::CopyLatest),
            RegionId::Dictate => self.update(Message::Dictate),
            RegionId::SaveDraft => self.save_draft(&self.input.clone()),
            RegionId::QueueInput => {
                if self.is_busy {
                    self.update(Message::Submit)
                } else {
                    vec![]
                }
            }
            RegionId::DismissCard => {
                self.update(Message::ResolveSelectedInboxCard(Some("dismiss".into())))
            }
            RegionId::InboxStep(next) => self.update(if next {
                Message::CursorRight
            } else {
                Message::CursorLeft
            }),
            RegionId::QuestionText(..) => {
                self.begin_selection(col, row);
                vec![]
            }
            RegionId::CopyQuestion(index) => self
                .pending_question
                .as_ref()
                .and_then(|q| match index {
                    None => Some(q.question.clone()),
                    Some(i) => question::snippets(&q.question).into_iter().nth(i),
                })
                .map(Command::CopyText)
                .into_iter()
                .collect(),
            RegionId::QuestionChoice(i) => {
                if let Some(q) = self.pending_question.as_mut()
                    && i < q.options.len()
                {
                    q.selected = i;
                    q.typed.clear();
                    if q.multi_select && !q.picked.remove(&i) {
                        q.picked.insert(i);
                    }
                }
                vec![]
            }
            RegionId::ConfirmReply
                if self.pending_question.is_some() || self.denial_note.is_some() =>
            {
                self.update(Message::Submit)
            }
            RegionId::CancelReply
                if self.pending_question.is_some() || self.denial_note.is_some() =>
            {
                self.update(Message::CancelOrDismiss)
            }
            RegionId::Browse => self.update(Message::BrowseInspector),
            RegionId::MenuStep(_)
            | RegionId::Surface
            | RegionId::CloseModal
            | RegionId::CodeDetail
            | RegionId::InboxBody
            | RegionId::ShellOutput
            | RegionId::ConfirmReply
            | RegionId::CancelReply
            | RegionId::BrowseRow(_)
            | RegionId::BrowseText
            | RegionId::BrowseTrack
            | RegionId::BrowseClose
            | RegionId::BrowsePart
            | RegionId::BrowseCopy
            | RegionId::BrowseOpen => vec![],
            RegionId::AuditRow(i) => {
                self.browse_at(i);
                vec![]
            }
            RegionId::GrantRow(i) => {
                self.browse_at(self.policy_snapshot.recent_audits.len() + i);
                vec![]
            }
            RegionId::GrantPage(i) => {
                self.grant_offset = i;
                vec![]
            }
            RegionId::ReloadSources => vec![Command::ReloadSources],
            RegionId::EditSource => {
                self.browse();
                self.update(Message::Submit)
            }
            RegionId::ModalBackdrop => {
                if self.inbox_modal_open {
                    self.inbox_modal_open = false;
                }
                if self.sessions_modal_open {
                    self.sessions_modal_open = false;
                }
                if self.palette_open {
                    self.palette_open = false;
                    self.palette_query.clear();
                }
                Vec::new()
            }
            RegionId::Pane(p) => {
                self.active_pane = p;
                Vec::new()
            }
            RegionId::ModeToggle => self.update(Message::ToggleMode),
            RegionId::PolicyCycle => self.update(Message::CycleApprovalMode),
            RegionId::SecurityBadge => {
                self.active_pane = PaneId::Inspector;
                self.update(Message::SelectInspectorTab(InspectorTab::Policy))
            }
            RegionId::OpenVoice => self.voice_command(""),
            RegionId::OpenModels => self.dispatch_action_key("models"),
            RegionId::OpenPalette => self.update(Message::TogglePalette),
            RegionId::OpenSessions => self.update(Message::OpenSessionsModal),
            RegionId::ThemeCycle => self.update(Message::OpenThemes),
            RegionId::ShellDrawerToggle => self.update(Message::ToggleShellDrawer),
            RegionId::VerticalSplitter => {
                self.dragging = Some(DragTarget::Vertical);
                Vec::new()
            }
            RegionId::HorizontalSplitter => {
                self.dragging = Some(DragTarget::Horizontal);
                Vec::new()
            }
            RegionId::Manage => {
                self.open_management();
                Vec::new()
            }
            RegionId::WorkerEnd(end) => {
                self.inspector_scroll = if end { 0 } else { usize::MAX };
                Vec::new()
            }
            RegionId::WorkerCopy => vec![Command::CopyText(self.workers.content().into_owned())],
            RegionId::WorkerPage(page) => {
                self.workers.page = page;
                self.inspector_scroll = if page == crate::hitmap::WorkerPage::Files {
                    usize::MAX
                } else {
                    0
                };
                Vec::new()
            }
            RegionId::WorkerBoard
            | RegionId::ManageItem(_)
            | RegionId::ManageStep(_)
            | RegionId::ManageConfirm => Vec::new(),
            RegionId::InspectWorker(id) => {
                let cmds = self.update(Message::SelectInspectorTab(InspectorTab::Swarm));
                self.workers.page = crate::hitmap::WorkerPage::Activity;
                self.workers.selected = Some(id);
                self.workers.timeline = "Loading worker activity…".into();
                self.workers.loaded = None;
                cmds
            }
            RegionId::InspectorTab(t) => {
                self.active_pane = PaneId::Inspector;
                self.update(Message::SelectInspectorTab(t))
            }
            RegionId::Prompts => self.update(Message::OpenPrompts),
            RegionId::Tools => self.update(Message::OpenTools),
            RegionId::InspectTool(idx) => {
                self.browse_tools(Some(idx));
                vec![]
            }
            RegionId::FocusChat => self.update(Message::ToggleFocus),
            RegionId::ToolGroup(start) => {
                self.toggle_group(start);
                vec![]
            }
            RegionId::CyclePrompt(next) => self.update(Message::CyclePrompt(next)),
            RegionId::CopyCode(idx, block) | RegionId::ExpandCode(idx, block) => {
                if let Some(info) = self.transcript_index.block(idx, block)
                    && let Some(text) = self
                        .entries
                        .get(idx)
                        .and_then(|e| e.body.get(info.body.clone()))
                {
                    if matches!(region, RegionId::CopyCode(..)) {
                        return vec![Command::CopyText(text.to_owned())];
                    }
                    self.browser = Some(inspector::Browser::snippet(
                        text,
                        &info.language,
                        self.theme,
                    ));
                }
                vec![]
            }
            RegionId::CopyAnswer(idx) => self
                .entries
                .get(idx)
                .map(|entry| Command::CopyText(entry.body.clone()))
                .into_iter()
                .collect(),
            RegionId::CopyToolCall(idx) | RegionId::CopyToolOutput(idx) => {
                if let Some(TranscriptEntry {
                    kind:
                        TranscriptKind::Tool {
                            request, detail, ..
                        },
                    ..
                }) = self.entries.get(idx)
                {
                    let value = if matches!(region, RegionId::CopyToolCall(_)) {
                        request
                    } else {
                        detail
                    };
                    vec![Command::CopyText(value.clone())]
                } else {
                    Vec::new()
                }
            }
            RegionId::AnswerText(..) => {
                self.active_pane = PaneId::Conversation;
                self.begin_selection(col, row);
                Vec::new()
            }
            RegionId::TranscriptEntry(idx) => {
                self.active_pane = PaneId::Conversation;
                self.update(Message::ToggleEntry(idx))
            }
            RegionId::FollowLastButton => self.update(Message::FollowLast),
            RegionId::QuickAction(idx) => {
                if let Some((_, prompt)) = self.quick_actions().get(idx).copied() {
                    if let Some(commands) = self.try_handle_slash(prompt) {
                        return commands;
                    }
                    if !self.is_busy {
                        return self.dispatch_prompt(prompt.to_owned());
                    }
                }
                Vec::new()
            }
            RegionId::ConvScrollbarTrack => {
                if let Some(track) = self.hitmap.rect_of(RegionId::ConvScrollbarTrack)
                    && track.height > 0
                    && !self.entries.is_empty()
                {
                    self.dragging = Some(DragTarget::Transcript);
                    let rel = usize::from(row.saturating_sub(track.y).min(track.height - 1));
                    let max = self
                        .transcript_state
                        .rows
                        .saturating_sub(usize::from(track.height));
                    let target = rel * max / usize::from(track.height.saturating_sub(1).max(1));
                    self.seek_transcript(target);
                }
                Vec::new()
            }
            RegionId::ComposerSendOrCancel => {
                if self.is_busy {
                    self.update(Message::CancelOrDismiss)
                } else {
                    self.update(Message::Submit)
                }
            }
            RegionId::ComposerClear => self.dispatch_action_key("clear_chat"),
            RegionId::RevokeGrant(idx) => self.update(Message::RevokeGrant(idx)),
            RegionId::DiffRewindButton => {
                if let Some(path) = self
                    .diffs
                    .get(self.selected_diff)
                    .and_then(DiffRecord::path)
                {
                    vec![Command::RewindFile(path.to_owned())]
                } else {
                    self.status_line = "This diff does not belong to a single file edit.".into();
                    Vec::new()
                }
            }
            RegionId::ComposerRewind => self.update(Message::OpenRewind),
            RegionId::SlashPopupItem(idx) => self.update(Message::ExecuteSlashIndex(idx)),
            RegionId::ProvenanceRow(idx) => self.update(Message::SelectProvenance(idx)),
            RegionId::DiffSelect(idx) => self.update(Message::SelectDiff(idx)),
            RegionId::ToggleTrustButton => self.update(Message::ToggleWorkspaceTrust),
            RegionId::EventRow(idx) => self.update(Message::SelectEvent(idx)),
            RegionId::ForkAtEventButton => self.update(Message::ForkAtSelectedEvent),
            RegionId::RepoMapRow(idx) => self.update(Message::SelectRepoMapFile(idx)),
            RegionId::RefreshRepoMapButton => self.update(Message::RefreshRepoMap),
            RegionId::RunDiagnosticsButton => self.update(Message::RunDiagnostics),
            RegionId::SwarmNodeRow(idx) => self.update(Message::SelectSwarmNode(idx)),
            RegionId::ManualSwarm
            | RegionId::CycleDiagram(_)
            | RegionId::DiagramSource
            | RegionId::CopyDiagram
            | RegionId::CloseDiagram => self.diagram_click(region),
            RegionId::RunSwarmButton => self.update(Message::RunSwarm),
            RegionId::ExportSwarmMermaidButton => self.update(Message::ExportSwarmMermaid),
            RegionId::ShellDrawerClear => {
                self.shell_scroll = 0;
                self.shell_history.clear();
                self.shell_history.push("Console cleared.".into());
                Vec::new()
            }
            RegionId::ShellDrawerClose => {
                self.shell_drawer_open = false;
                self.transitions.trigger();
                Vec::new()
            }
            RegionId::ApproveButton(d) => self.update(Message::ResolveApproval(d)),
            RegionId::UntaintChat => self.untaint_from_prompt(),
            RegionId::DenyWithReason => self.update(Message::BeginDenialReason),
            RegionId::QueuedEdit(idx) => self.update(Message::EditQueued(idx)),
            RegionId::QueuedRemove(idx) => self.update(Message::RemoveQueued(idx)),
            RegionId::DraftEdit(idx) => self.update(Message::EditDraft(idx)),
            RegionId::DraftRemove(idx) => self.update(Message::RemoveDraft(idx)),
            RegionId::HeldPrompt => {
                self.surface_held_prompt();
                Vec::new()
            }
            RegionId::PaletteItem(idx) => self.update(Message::ExecutePaletteIndex(idx)),
            RegionId::SessionItem(idx) => {
                if let Some(s) = self.sessions_list.get(idx) {
                    let sid = s.id;
                    self.update(Message::SwitchToSession(sid))
                } else {
                    Vec::new()
                }
            }
            RegionId::SessionSearchHit(idx) => {
                if let Some(hit) = self.sessions_hits.get(idx) {
                    let sid = hit.session_id;
                    self.update(Message::SwitchToSession(sid))
                } else {
                    Vec::new()
                }
            }
            RegionId::NewSessionButton => self.update(Message::CreateNewSession),
            RegionId::OpenInbox => self.update(Message::ToggleInboxModal),
            RegionId::InboxCardRow(idx) => self.update(Message::SelectInboxCard(idx)),
            RegionId::InboxOptionButton(opt_idx) => {
                self.inbox_option_selected = opt_idx;
                self.update(Message::ResolveSelectedInboxCard(None))
            }
            RegionId::InboxBriefingButton => self.update(Message::EmitBriefing),
            RegionId::RefreshControlPlaneButton => self.update(Message::RefreshControlPlane),
            RegionId::CrewmateRow(idx) => self.update(Message::SelectCrewmate(idx)),
            RegionId::OpenCrewmateFrontDesk => self.update(Message::OpenSelectedCrewmateFrontDesk),
            RegionId::MemoryFactRow(idx) => self.update(Message::SelectMemoryFact(idx)),
            RegionId::PromoteMemoryButton => self.update(Message::PromoteSelectedMemoryFact),
            RegionId::MissionRow(idx) => self.update(Message::SelectMission(idx)),
            RegionId::RunMissionButton => self.update(Message::RunSelectedMission),
            RegionId::ScheduleRow(idx) => self.update(Message::SelectSchedule(idx)),
            RegionId::TickScheduleButton => self.update(Message::TickSelectedSchedule),
            RegionId::ArtifactRow(idx) => self.update(Message::SelectArtifact(idx)),
            RegionId::DeployArtifactButton => self.update(Message::DeploySelectedArtifact),
            RegionId::ReapDeploymentsButton => self.update(Message::ReapExpiredDeployments),
            RegionId::MeshNodeRow(idx) => self.update(Message::SelectMeshNode(idx)),
        }
    }

    fn try_handle_slash(&mut self, prompt: &str) -> Option<Vec<Command>> {
        let (word, rest) = prompt
            .split_once(char::is_whitespace)
            .map_or((prompt, ""), |(word, rest)| (word, rest));
        let canonical = canonical_slash(word);
        let aliased;
        let prompt = if canonical == word {
            prompt
        } else {
            aliased = if rest.is_empty() {
                canonical.to_owned()
            } else {
                format!("{canonical} {rest}")
            };
            aliased.as_str()
        };
        if canonical == "/model" {
            let commands = self.dispatch_action_key("models");
            self.discovery_providers = epicradle_runtime::provider::provider_ids(
                rest.split(|c: char| c == ',' || c.is_whitespace())
                    .map(str::to_owned),
            );
            return Some(commands);
        }
        if word == "/voice" {
            return Some(self.voice_command(rest));
        }
        if let Some(level) = prompt.strip_prefix("/effort ") {
            return Some(vec![Command::ModelSetting(
                "effort".into(),
                level.trim().to_owned(),
            )]);
        }
        if let Some(args) = prompt.strip_prefix("/set ") {
            let (key, value) = args
                .trim()
                .split_once(char::is_whitespace)
                .map_or_else(|| (args.trim(), ""), |(key, value)| (key, value.trim()));
            return Some(vec![Command::ModelSetting(
                key.to_owned(),
                value.to_owned(),
            )]);
        }
        if let Some(args) = prompt.strip_prefix("/studio ") {
            return Some(vec![Command::Studio(args.trim().to_owned())]);
        }
        if let Some(label) = prompt.strip_prefix("/checkpoint ") {
            return Some(self.start_task(
                "Saving checkpoint…",
                Command::CaptureCheckpoint(label.trim().to_owned()),
            ));
        }
        if prompt == "/handoff list" {
            return Some(self.start_task("Listing handoffs…", Command::ListHandoffs));
        }
        let pull_args = prompt
            .strip_prefix("/handoff pull")
            .or_else(|| prompt.strip_prefix("/handoff continue"));
        if let Some(args) = pull_args
            && (args.is_empty() || args.starts_with(' '))
        {
            let args = args.trim();
            let pick = if args.is_empty() {
                None
            } else if let Ok(n) = args.parse::<usize>()
                && n > 0
            {
                Some(n)
            } else {
                return Some(self.update(Message::SystemNotice(format!(
                    "`{args}` is not a handoff number. See them with /handoff list."
                ))));
            };
            return Some(self.start_task("Reading the handoff…", Command::PullHandoff(pick)));
        }
        if prompt == "/drafts" || prompt.starts_with("/drafts ") {
            let args = prompt.strip_prefix("/drafts").unwrap_or_default();
            return Some(self.drafts_command(args));
        }
        if prompt == "/allow" || prompt.starts_with("/allow ") {
            let args = prompt.strip_prefix("/allow").unwrap_or_default();
            return Some(self.allow_command(args));
        }
        if let Some(n) = prompt.strip_prefix("/revoke ") {
            return Some(if let Ok(n) = n.trim().parse::<usize>() {
                self.update(Message::RevokeGrant(n.saturating_sub(1)))
            } else {
                self.status_line =
                    "Use /revoke followed by the number shown in the Policy tab".into();
                Vec::new()
            });
        }
        if let Some(seq) = prompt.strip_prefix("/preview ") {
            return Some(if let Ok(seq) = seq.trim().parse::<u64>() {
                self.start_task("Previewing the restore…", Command::PreviewRewind(seq))
            } else {
                self.status_line = "Use /preview followed by an event number".into();
                Vec::new()
            });
        }
        if let Some(cmd) = prompt.strip_prefix("/shell ") {
            let trimmed = cmd.trim();
            if !trimmed.is_empty() {
                return Some(self.update(Message::RunShellCommand(trimmed.to_owned())));
            }
        }
        if prompt == "/export --force" {
            return Some(self.start_task(
                "Exporting this chat…",
                Command::ExportSessionMarkdownOverwrite,
            ));
        }
        if let Some(arg) = prompt.strip_prefix("/rewind ") {
            let trimmed = arg.trim();
            if !trimmed.is_empty() {
                return Some(self.rewind_argument(trimmed));
            }
        }
        for action in PALETTE_ACTIONS {
            if prompt == action.slash {
                return Some(self.dispatch_action_key(action.key));
            }
        }
        if prompt == "/workspace" && self.mode == UiMode::Raw {
            return Some(self.update(Message::ToggleMode));
        }
        self.unknown_slash_command(prompt)
    }

    /// `/allow ...`: asks the kernel to give the approval named, or says how to use it.
    fn allow_command(&mut self, args: &str) -> Vec<Command> {
        match allow::parse_allow(args) {
            Ok(grant) => {
                self.status_line = format!("Allowing {}…", grant_text(&grant));
                vec![Command::GrantApproval(grant)]
            }
            Err(usage) => self.update(Message::SystemNotice(usage)),
        }
    }

    /// `/rewind <n>`, `/rewind <checkpoint>` and `/rewind undo` overwrite workspace files, so
    /// each is only staged until `/rewind confirm`.
    fn rewind_argument(&mut self, arg: &str) -> Vec<Command> {
        if arg == "confirm" {
            return match self.pending_restore.take() {
                Some(PendingRestore::Event(seq)) => {
                    self.background_work += 1;
                    self.status_line = "Restoring files…".into();
                    vec![Command::RewindToSeq(seq)]
                }
                Some(PendingRestore::Checkpoint(id)) => {
                    self.background_work += 1;
                    self.status_line = "Restoring files…".into();
                    vec![Command::RestoreCheckpoint(id)]
                }
                None => {
                    self.status_line = "Nothing to confirm. Use /rewind <event number>.".into();
                    Vec::new()
                }
            };
        }
        let (pending, what) = if arg == "undo" {
            let Some(id) = self.undo_checkpoint.clone() else {
                self.status_line =
                    "Nothing to undo. A restore saves your earlier files so it can be undone."
                        .into();
                return Vec::new();
            };
            (
                PendingRestore::Checkpoint(id),
                "Put your files back the way they were before the last restore?".to_owned(),
            )
        } else if let Ok(seq) = arg.parse::<u64>() {
            (
                PendingRestore::Event(seq),
                format!(
                    "Restore your files to how they were at event #{seq}? See what would change first with /preview {seq}."
                ),
            )
        } else {
            (
                PendingRestore::Checkpoint(arg.to_owned()),
                format!("Restore the checkpoint `{arg}`?"),
            )
        };
        self.pending_restore = Some(pending);
        self.update(Message::SystemNotice(format!(
            "{what} This overwrites files in your workspace. Type /rewind confirm to go ahead. Your current files are saved first, so you can undo it with /rewind undo."
        )))
    }

    /// A prompt of the form `/word ...` that matches no command is an operator typo, not a
    /// message for the model. Returns the "unknown command" reply, or `None` for ordinary
    /// text (including paths such as `/etc/hosts`).
    fn unknown_slash_command(&mut self, prompt: &str) -> Option<Vec<Command>> {
        let word = prompt.split_whitespace().next()?;
        let name = word.strip_prefix('/')?;
        let looks_like_command = name.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
        if !looks_like_command {
            return None;
        }
        Some(self.update(Message::SystemNotice(format!(
            "Unknown command {word}. Type / to list commands. To send text that starts with a slash, begin it with //."
        ))))
    }

    /// Sets the approval mode and says what it means.
    fn set_approval_mode(&mut self, mode: ApprovalMode) -> Vec<Command> {
        self.approval_mode = mode;
        self.status_line = format!("Approval mode: {}", approval_mode_text(mode));
        vec![
            Command::SetApprovalMode(mode),
            Command::RefreshPolicySnapshot,
        ]
    }

    /// Every command and key, grouped, built from the same table as the command palette.
    pub fn help_text(&self) -> String {
        use std::fmt::Write as _;
        let mut text = String::from("Commands (type / to search them, Ctrl+K opens the palette)\n");
        let mut group = "";
        for action in PALETTE_ACTIONS {
            if action.group != group {
                group = action.group;
                let _ = write!(text, "\n{group}\n");
            }
            let key = if action.shortcut.is_empty() {
                String::new()
            } else {
                format!("  [{}]", action.shortcut)
            };
            let _ = writeln!(text, "  {:<13}{}{key}", action.slash, action.title);
        }
        text.push_str(
            "\nKeys\n  Enter sends (or queues while a turn runs)  ·  Shift+Enter new line  ·  Esc stops a turn or clears the draft  ·  Tab switches panes (Workspace)  ·  ↑ recalls earlier prompts\n\nTo send text that starts with a slash, begin it with //.",
        );
        text
    }

    fn dispatch_action_key(&mut self, key: &str) -> Vec<Command> {
        match key {
            "prompts" => self.update(Message::OpenPrompts),
            "tools" => self.update(Message::OpenTools),
            "focus" => self.update(Message::ToggleFocus),
            "fold_tools" => self.update(Message::ShowToolCalls(false)),
            "unfold_tools" => self.update(Message::ShowToolCalls(true)),
            "voice" => self.voice_command(""),
            "copy" => self.update(Message::CopyLatest),
            "studio" => vec![Command::Studio(String::new())],
            "effort" => {
                self.open_effort();
                Vec::new()
            }
            "model_setting" => {
                vec![Command::ModelSetting(String::new(), String::new())]
            }
            "models" => {
                self.discovery_providers.clear();
                self.palette_open = true;
                self.palette_page = PalettePage::Roles;
                self.palette_query.clear();
                self.palette_state = ListState::default().with_selected(Some(0));
                Vec::new()
            }
            "toggle_mode" => self.update(Message::ToggleMode),
            "revoke_grant" => {
                if self.input.is_empty() {
                    self.input.push_str("/revoke ");
                    self.cursor_byte = self.input.len();
                    self.active_pane = PaneId::Composer;
                }
                let out = self.update(Message::SelectInspectorTab(InspectorTab::Policy));
                self.active_pane = PaneId::Composer;
                self.status_line = "Type the number of the approval to remove, then Enter".into();
                out
            }
            "mode_ask" => self.set_approval_mode(ApprovalMode::AskAllMutating),
            "mode_plan" => self.set_approval_mode(ApprovalMode::ReadOnlyPlan),
            "mode_auto" => self.set_approval_mode(ApprovalMode::AutoApproveAll),
            "help" => {
                let text = self.help_text();
                self.update(Message::SystemNotice(text))
            }
            "rewind_prompt" => self.update(Message::OpenRewind),
            "list_checkpoints" => self.start_task("Listing checkpoints…", Command::ListCheckpoints),
            "session_meter" => vec![Command::SessionMeter],
            "show_checklist" => self.update(Message::SystemNotice(self.checklist_text())),
            "swarm_mermaid" => self.update(Message::ExportSwarmMermaid),
            "capture_checkpoint" | "preview_rewind" => {
                let (prefix, hint) = if key == "capture_checkpoint" {
                    ("/checkpoint ", "Name this checkpoint")
                } else {
                    ("/preview ", "Enter an event number to preview")
                };
                if self.input.is_empty() {
                    self.input.push_str(prefix);
                    self.cursor_byte = self.input.len();
                    self.active_pane = PaneId::Composer;
                    self.status_line = hint.into();
                } else {
                    self.status_line = format!("Draft preserved · {prefix}<value>");
                }
                Vec::new()
            }
            "tab_xray" => self.update(Message::SelectInspectorTab(InspectorTab::ContextXRay)),
            "tab_diffs" => self.update(Message::SelectInspectorTab(InspectorTab::Diffs)),
            "tab_policy" => self.update(Message::SelectInspectorTab(InspectorTab::Policy)),
            "tab_events" => self.update(Message::SelectInspectorTab(InspectorTab::Events)),
            "tab_code" => self.update(Message::SelectInspectorTab(InspectorTab::CodeIntel)),
            "tab_swarm" => self.update(Message::SelectInspectorTab(InspectorTab::Swarm)),
            "tab_crew" => self.update(Message::SelectInspectorTab(InspectorTab::Crew)),
            "tab_missions" => self.update(Message::SelectInspectorTab(InspectorTab::Missions)),
            "tab_mesh" => self.update(Message::SelectInspectorTab(InspectorTab::Mesh)),
            "toggle_inbox" => self.update(Message::ToggleInboxModal),
            "emit_briefing" => self.update(Message::EmitBriefing),
            "refresh_control_plane" => self.update(Message::RefreshControlPlane),
            "toggle_shell" => self.update(Message::ToggleShellDrawer),
            "choose_theme" => self.update(Message::OpenThemes),
            "run_diag" => {
                self.active_pane = PaneId::Inspector;
                let mut out = self.update(Message::SelectInspectorTab(InspectorTab::CodeIntel));
                out.extend(self.update(Message::RunDiagnostics));
                out
            }
            "refresh_mcp" => {
                self.active_pane = PaneId::Inspector;
                let mut out = self.update(Message::SelectInspectorTab(InspectorTab::CodeIntel));
                out.push(Command::RefreshMcpSnapshot);
                out
            }
            "reflect_session" => {
                self.start_task("Reflecting on this chat…", Command::ReflectSession)
            }
            "evolve_harness" => self.start_task(
                "Improving the harness (this can take a while)…",
                Command::EvolveHarness,
            ),
            "compact_session" => {
                self.start_task("Compacting this chat's history…", Command::CompactSession)
            }
            "allow" => self.allow_command(""),
            "drafts" => self.drafts_command(""),
            "handoff" => self.start_task("Writing the handoff…", Command::WriteHandoff),
            "handoff_pull" => self.start_task("Reading the handoff…", Command::PullHandoff(None)),
            "handoff_list" => self.start_task("Listing handoffs…", Command::ListHandoffs),
            "untaint_session" => {
                if !self.untaint_applies() {
                    self.status_line = "This chat has not read untrusted content.".into();
                    // The view may be behind the kernel: ask it, so a second try sees the truth.
                    vec![Command::RefreshPolicySnapshot]
                } else if !self.untaint_armed {
                    self.untaint_armed = true;
                    let why = self.policy_snapshot.trust_note.clone().unwrap_or_default();
                    self.update(Message::SystemNotice(format!(
                        "Not cleared yet · run /untaint again to confirm after review.\n\n{why}\n\nOutside text stays in history. New web results flag the chat again. This does not retry blocked calls or clear workers that read outside content themselves."
                    )))
                } else {
                    self.untaint_armed = false;
                    self.start_task("Marking this chat as clean…", Command::Untaint)
                }
            }
            "run_eval" => self.start_task("Running the self-check suite…", Command::RunEval),
            "export_session" => {
                self.start_task("Exporting this chat…", Command::ExportSessionMarkdown)
            }
            "copy_tool" => {
                if let Some(entry) = self
                    .entries
                    .iter()
                    .rev()
                    .find(|e| matches!(e.kind, TranscriptKind::Tool { .. }))
                {
                    vec![Command::CopyText(entry.body.clone())]
                } else {
                    self.status_line = "No tool calls to copy".into();
                    Vec::new()
                }
            }
            "open_sessions" => self.update(Message::OpenSessionsModal),
            "follow_last" => self.update(Message::FollowLast),
            "clear_chat" => self.update(Message::CreateNewSession),
            "quit" => self.update(Message::Quit),
            _ => Vec::new(),
        }
    }

    fn apply_kernel_event(&mut self, env: &EventEnvelope, cmds: &mut Vec<Command>) {
        self.diagrams.observe(&env.kind);
        self.last_event_seq = self.last_event_seq.max(env.seq);
        if env.seq > 0 {
            // Keep the user's selection while events arrive. Only a selection on the newest
            // row follows new events.
            let following = self.events.is_empty() || self.selected_event + 1 >= self.events.len();
            self.events.push(EventRecord {
                seq: env.seq,
                kind_name: env.kind.kind_name().to_owned(),
                kind: env.kind.clone(),
            });
            self.events_total += 1;
            if self.events.len() > MAX_EVENT_RECORDS + EVENT_LOG_TRIM {
                self.events.drain(..EVENT_LOG_TRIM);
                self.selected_event = self.selected_event.saturating_sub(EVENT_LOG_TRIM);
            }
            if following {
                self.selected_event = self.events.len().saturating_sub(1);
            }
        }

        match &env.kind {
            // A refused turn never ran. Show what was refused and why. It is not a prompt to
            // rewind to or recall, and a withheld prompt has no text to show.
            EventKind::TurnStarted {
                user_prompt,
                refused: Some(refusal),
                ..
            } => {
                let shown = if refusal.prompt_withheld {
                    "(prompt withheld)".to_owned()
                } else {
                    user_prompt.clone()
                };
                self.entries.push(TranscriptEntry {
                    title: "Refused".into(),
                    body: format!("{shown}\n{}", refusal.reason),
                    kind: TranscriptKind::System {
                        show_quick_actions: false,
                    },
                    flushed_to_scrollback: false,
                });
                if self.mode == UiMode::Raw {
                    cmds.push(Command::FlushRawScrollback);
                }
            }
            EventKind::TurnStarted {
                turn_id,
                user_prompt,
                ..
            } => {
                self.rewind_prompts
                    .push((*turn_id, env.seq, user_prompt.clone(), false));
                self.prompt_focus = None;
                self.push_prompt_history(user_prompt);
                self.entries.push(TranscriptEntry {
                    title: "You".into(),
                    body: user_prompt.clone(),
                    kind: TranscriptKind::User,
                    flushed_to_scrollback: false,
                });
                if self.mode == UiMode::Raw {
                    cmds.push(Command::FlushRawScrollback);
                }
            }
            // The turn read a message the user queued. It is no longer waiting: show it where
            // it landed in the conversation.
            EventKind::ModelInput {
                source: ModelInputSource::QueuedUserMessage,
                message,
                ..
            } => {
                let joined = message.joined_text();
                let text = joined
                    .strip_prefix(epicradle_runtime::QUEUED_MESSAGE_PREFIX)
                    .map_or(joined.as_str(), str::trim_start)
                    .to_owned();
                if let Some(at) = self
                    .queued_prompts
                    .iter()
                    .position(|m| m.text.trim() == text)
                {
                    self.queued_prompts.remove(at);
                }
                self.push_prompt_history(&text);
                self.entries.push(TranscriptEntry {
                    title: "You (read between tool calls)".into(),
                    body: text,
                    kind: TranscriptKind::User,
                    flushed_to_scrollback: false,
                });
                if self.mode == UiMode::Raw {
                    cmds.push(Command::FlushRawScrollback);
                }
            }
            EventKind::AssistantDelta { text, thinking, .. } => {
                if *thinking {
                    self.streaming_thinking.push_str(text);
                } else {
                    self.streaming_text.push_str(text);
                }
            }
            EventKind::AssistantMessage {
                turn_id, message, ..
            } => {
                let text = message.joined_text();
                // Only plain, visible assistant text can be narrated. Tool arguments
                // and thinking blocks never enter the audio path.
                let progress = message
                    .content
                    .iter()
                    .any(|block| matches!(block, epicradle_types::ContentBlock::ToolUse { .. }));
                self.voice.answer =
                    (self.voice.settings.tts && !progress && !text.trim().is_empty())
                        .then(|| (*turn_id, text.clone()));
                if progress
                    && self.voice.settings.think_aloud
                    && self.voice.phase == Phase::Idle
                    && let Some(line) = text
                        .split("```")
                        .next()
                        .and_then(|s| s.lines().map(str::trim).find(|s| !s.is_empty()))
                {
                    self.voice.phase = Phase::Narrating;
                    cmds.push(Command::SpeakProgress(line.chars().take(320).collect()));
                }
                self.streaming_text.clear();
                if !self.streaming_thinking.is_empty() {
                    let trace = std::mem::take(&mut self.streaming_thinking);
                    self.entries.push(TranscriptEntry {
                        title: "Thinking".into(),
                        body: trace,
                        // Open by default: it streamed in open, and stays readable.
                        kind: TranscriptKind::Thinking { expanded: true },
                        flushed_to_scrollback: false,
                    });
                }
                if !text.is_empty() {
                    self.entries.push(TranscriptEntry {
                        title: "Assistant".into(),
                        body: text,
                        kind: TranscriptKind::Assistant,
                        flushed_to_scrollback: false,
                    });
                }
                if self.mode == UiMode::Raw {
                    cmds.push(Command::FlushRawScrollback);
                }
            }
            // An outside client marked the chat: the policy view changes the moment it is written.
            EventKind::SessionTainted { .. } => {
                cmds.push(Command::RefreshPolicySnapshot);
            }
            EventKind::PolicyEvaluated { audit, .. } => {
                if audit.effect == PolicyEffect::Deny {
                    self.status_line =
                        format!("Policy blocked `{}`: {}", audit.tool_name, audit.target);
                }
                cmds.push(Command::RefreshPolicySnapshot);
            }
            EventKind::ContextCompacted {
                through_seq,
                compacted_events,
                saved_est_tokens,
                summary,
                ..
            } => {
                cmds.push(Command::MeasureContext);
                self.entries.push(TranscriptEntry {
                    title: format!(
                        "Context Compacted (#{through_seq}, {compacted_events} evs, ~{saved_est_tokens} tok saved)"
                    ),
                    body: summary.clone(),
                    kind: TranscriptKind::System {
                        show_quick_actions: false,
                    },
                    flushed_to_scrollback: false,
                });
                if self.mode == UiMode::Raw {
                    cmds.push(Command::FlushRawScrollback);
                }
            }
            EventKind::SubagentStarted {
                child_session_id,
                role,
                task,
            } => {
                self.workers.running += 1;
                self.entries.push(TranscriptEntry {
                    title: format!("Worker started · {role}  [View in Workers ↗]"),
                    body: task.clone(),
                    kind: TranscriptKind::Worker(*child_session_id),
                    flushed_to_scrollback: false,
                });
                if self.mode == UiMode::Raw {
                    cmds.push(Command::FlushRawScrollback);
                }
            }
            EventKind::SubagentCompleted {
                agent_name,
                summary,
                child_session_id,
            } => {
                self.workers.running = self.workers.running.saturating_sub(1);
                self.entries.push(TranscriptEntry {
                    title: format!("Worker finished · {agent_name}  [View in Workers ↗]"),
                    body: summary.clone(),
                    kind: TranscriptKind::Worker(*child_session_id),
                    flushed_to_scrollback: false,
                });
                if self.mode == UiMode::Raw {
                    cmds.push(Command::FlushRawScrollback);
                }
            }
            EventKind::ToolCallRequested { call, .. } => {
                let json = serde_json::json!({"name":call.name, "arguments":call.arguments});
                let request = serde_json::to_string_pretty(&json).unwrap_or_default();
                let request = epicradle_policy::SecretRedactor::redact(&request).text;
                self.pending_calls
                    .insert(call.id, activity::Pending::new(&call.name, request));
                self.status_line = self.running_tools();
            }
            EventKind::ToolCallCompleted {
                turn_id,
                call_id,
                tool_name,
                output,
                duration_ms,
                ..
            } => {
                if let Some(diff) = &output.diff {
                    // The kernel persists the file snapshots just before completion.
                    // Never turn a relative patch header (or a read-only Git diff)
                    // into an undo command for an unrelated primary file.
                    let mut paths = Vec::new();
                    if matches!(
                        tool_name.as_str(),
                        "write_file" | "edit_file" | "apply_patch" | "file_manage"
                    ) {
                        let mut next = env.seq;
                        for event in self.events.iter().rev().skip(1) {
                            let EventKind::FileSnapshot {
                                turn_id: owner,
                                path,
                                ..
                            } = &event.kind
                            else {
                                break;
                            };
                            if owner != turn_id || event.seq.checked_add(1) != Some(next) {
                                break;
                            }
                            next = event.seq;
                            paths.push(path.clone());
                        }
                    }
                    let following = self.selected_diff + 1 >= self.diffs.len();
                    let undo_path = if paths.len() == 1 { paths.pop() } else { None };
                    for path in paths.into_iter().rev() {
                        self.diffs.push(DiffRecord {
                            label: tool_name.clone(),
                            unified: format!("{path}\nUndo affects this file only. See the combined diff below for the full patch."),
                            undo_path: Some(path),
                        });
                    }
                    self.diffs.push(DiffRecord {
                        label: tool_name.clone(),
                        unified: diff.clone(),
                        undo_path,
                    });
                    if following {
                        self.selected_diff = self.diffs.len() - 1;
                        if self.inspector_tab == InspectorTab::Diffs {
                            self.inspector_scroll = 0;
                        }
                    }
                }
                if output.trust == epicradle_types::TrustLevel::UntrustedExternal {
                    // This chat just read outside text: the Policy tab and `/untaint` must know now,
                    // not at the next tool call or the end of the turn.
                    cmds.push(Command::RefreshPolicySnapshot);
                }
                let status = if output.is_error { "err" } else { "ok" };
                let activity::Pending { request, title } =
                    self.pending_calls.remove(call_id).unwrap_or_else(|| {
                        activity::Pending::new(tool_name, format!("Tool `{tool_name}`"))
                    });
                let detail = output.content.clone();
                if self.status_line.starts_with("Running · ") {
                    self.status_line = if !self.pending_calls.is_empty() {
                        self.running_tools()
                    } else if output.is_error {
                        format!("Failed · {title}")
                    } else {
                        "Working…".into()
                    };
                }
                // Collapse only identical adjacent read polls in the view. The
                // event log, individual durations and model context stay intact.
                if matches!(tool_name.as_str(), "session_read" | "session_status")
                    && !output.is_error
                    && output.diff.is_none()
                    && let Some(TranscriptEntry {
                        title: previous_title,
                        kind:
                            TranscriptKind::Tool {
                                duration_ms: elapsed,
                                request: prior,
                                detail: previous,
                                occurrences,
                                is_error: false,
                                ..
                            },
                        ..
                    }) = self.entries.last_mut()
                    && prior == &request
                    && previous == &detail
                {
                    *occurrences += 1;
                    *previous_title = format!("{title} ×{occurrences}");
                    *elapsed = elapsed.saturating_add(*duration_ms);
                    self.transcript_index.record_tool(
                        self.entries.len() - 1,
                        tool_name,
                        false,
                        *duration_ms,
                    );
                    return;
                }
                self.transcript_index.record_tool(
                    self.entries.len(),
                    tool_name,
                    output.is_error,
                    *duration_ms,
                );
                self.entries.push(TranscriptEntry {
                    title,
                    body: format!("{request}\n\nOutput [{status}, {duration_ms}ms]\n{detail}"),
                    kind: TranscriptKind::Tool {
                        name: tool_name.clone(),
                        is_error: output.is_error,
                        expanded: false,
                        duration_ms: *duration_ms,
                        detail,
                        request,
                        occurrences: 1,
                    },
                    flushed_to_scrollback: false,
                });
                cmds.push(Command::RefreshPolicySnapshot);
                if self.grants_dirty {
                    cmds.push(Command::RefreshGrants);
                }
                if self.mode == UiMode::Raw {
                    cmds.push(Command::FlushRawScrollback);
                }
            }
            EventKind::FileRewound { path, .. } => {
                if let Some(diff) = self
                    .diffs
                    .iter_mut()
                    .rev()
                    .find(|d| d.path() == Some(path.as_str()))
                {
                    diff.undo_path = None;
                }
                self.status_line = format!("Restored `{path}` to its earlier content");
                self.transitions.trigger();
                self.entries.push(TranscriptEntry {
                    title: format!("Restored `{path}`"),
                    body: format!("`{path}` is back to the content it had before the edit."),
                    kind: TranscriptKind::System {
                        show_quick_actions: false,
                    },
                    flushed_to_scrollback: false,
                });
                cmds.push(Command::RefreshPolicySnapshot);
                if self.mode == UiMode::Raw {
                    cmds.push(Command::FlushRawScrollback);
                }
            }
            EventKind::SwarmNodeUpdated {
                dag_id,
                node_id,
                status,
                summary,
                ..
            } => {
                self.transitions.trigger();
                self.status_line = format!("Swarm task · {status}");
                if let Some(dag) = self.swarm_dag.as_mut()
                    && dag.id == *dag_id
                    && let Some(node) = dag.nodes.iter_mut().find(|n| n.id == *node_id)
                {
                    self.status_line = format!("{} · {status}", node.title);
                    node.status = match status.as_str() {
                        "running" => NodeStatus::Running,
                        "completed" => NodeStatus::Completed,
                        "failed" => NodeStatus::Failed,
                        "blocked" => NodeStatus::Blocked,
                        "cancelled" => NodeStatus::Cancelled,
                        _ => NodeStatus::Pending,
                    };
                    if let Some(sum) = summary {
                        node.output_summary = Some(sum.clone());
                    }
                }
            }
            EventKind::SwarmPatchCaptured {
                node_id,
                patch_hash,
                diff,
                ..
            } => {
                let short_hash = patch_hash.short();
                self.diffs.push(DiffRecord {
                    undo_path: None,
                    label: format!("Swarm:{node_id} ({short_hash})"),
                    unified: diff.clone(),
                });
                if self.selected_diff + 2 >= self.diffs.len() {
                    self.selected_diff = self.diffs.len() - 1;
                    if self.inspector_tab == InspectorTab::Diffs {
                        self.inspector_scroll = 0;
                    }
                }
                self.status_line = format!("Captured isolated patch for `{node_id}`");
                self.transitions.trigger();
            }
            EventKind::ChecklistUpdated { items, .. } => {
                self.checklist.clone_from(items);
            }
            EventKind::QuestionAsked {
                question,
                options,
                asker,
                ..
            } => {
                let mut body = question.clone();
                for (index, option) in options.iter().enumerate() {
                    let _ = write!(body, "\n{}. {}", index + 1, option.label);
                }
                self.entries.push(TranscriptEntry {
                    title: asker.as_ref().map_or_else(
                        || "Question".to_owned(),
                        |name| format!("Question from {name}"),
                    ),
                    body,
                    kind: TranscriptKind::System {
                        show_quick_actions: false,
                    },
                    flushed_to_scrollback: false,
                });
                if self.mode == UiMode::Raw {
                    cmds.push(Command::FlushRawScrollback);
                }
            }
            EventKind::QuestionResolved {
                outcome, answer, ..
            } => {
                let body = match (outcome, answer) {
                    (QuestionOutcome::Answered, Some(text)) => format!("You answered: {text}"),
                    (QuestionOutcome::Declined, _) => "You chose not to answer.".to_owned(),
                    (QuestionOutcome::Unavailable, _) => {
                        "No one was available to answer, so the model carried on.".to_owned()
                    }
                    _ => "The question was cancelled.".to_owned(),
                };
                self.entries.push(TranscriptEntry {
                    title: "Answer".into(),
                    body,
                    kind: TranscriptKind::System {
                        show_quick_actions: false,
                    },
                    flushed_to_scrollback: false,
                });
                if self.mode == UiMode::Raw {
                    cmds.push(Command::FlushRawScrollback);
                }
            }
            EventKind::UsageUnavailable { .. } => self.usage_incomplete = true,
            EventKind::BudgetRecorded {
                usage, cost_usd, ..
            } => {
                self.ledger.record_model_call(*usage, *cost_usd);
                // The prompt of the newest call is the size of the conversation at that step.
                if usage.total_prompt_tokens() > 0 {
                    self.context_tokens = usage.total_prompt_tokens();
                }
                self.token_history
                    .push(usage.total_prompt_tokens() + usage.output_tokens);
                if self.token_history.len() > 24 {
                    self.token_history.remove(0);
                }
            }
            EventKind::TurnCompleted {
                turn_id,
                finish_reason,
            } => {
                cmds.extend(self.stop_narration());
                if let Some((id, text)) = self.voice.answer.take()
                    && id == *turn_id
                    && *finish_reason == FinishReason::Stop
                    && self.voice.phase == Phase::Idle
                {
                    self.voice.phase = Phase::Speaking;
                    cmds.push(Command::Speak(text));
                }
                if self.is_busy {
                    self.turn_end_acks += 1;
                }
                self.is_busy = false;
                self.clear_approval();
                self.ledger.record_turn();
                self.finish_turn(*finish_reason, cmds);
                cmds.push(Command::MeasureContext);
                cmds.push(Command::SetTerminalProgress(0, 0));
                if !self.window_focused {
                    cmds.push(Command::DesktopNotify("epiCradle turn finished".into()));
                }
                if self.mode == UiMode::Raw {
                    cmds.push(Command::FlushRawScrollback);
                }
            }
            EventKind::ProviderNotice { message, .. } => {
                self.entries.push(TranscriptEntry {
                    title: "Note".into(),
                    body: message.clone(),
                    kind: TranscriptKind::System {
                        show_quick_actions: false,
                    },
                    flushed_to_scrollback: false,
                });
                if self.mode == UiMode::Raw {
                    cmds.push(Command::FlushRawScrollback);
                }
            }
            EventKind::ErrorOccurred { message } => {
                let message = &crate::words::plain_error(message);
                self.is_busy = false;
                self.clear_approval();
                self.entries.push(TranscriptEntry {
                    title: "Error".into(),
                    body: message.clone(),
                    kind: TranscriptKind::System {
                        show_quick_actions: false,
                    },
                    flushed_to_scrollback: false,
                });
                self.status_line = format!("Error: {message}");
                cmds.push(Command::SetTerminalProgress(2, 100));
                if self.mode == UiMode::Raw {
                    cmds.push(Command::FlushRawScrollback);
                }
            }
            EventKind::CrewmateRegistered { slug, role, .. } => {
                self.entries.push(TranscriptEntry {
                    title: format!("Crewmate `{slug}`"),
                    body: format!("Registered persistent crewmate: {role}"),
                    kind: TranscriptKind::System {
                        show_quick_actions: false,
                    },
                    flushed_to_scrollback: false,
                });
                self.status_line = format!("Registered crewmate `{slug}`");
                cmds.push(Command::RefreshControlPlane);
            }
            EventKind::MemoryFactRecorded {
                key, tier, tainted, ..
            } => {
                self.entries.push(TranscriptEntry {
                    title: format!("Memory `{key}`"),
                    body: format!(
                        "Saved as {}{}",
                        crate::words::words(tier),
                        if *tainted {
                            " (came from untrusted content)"
                        } else {
                            ""
                        }
                    ),
                    kind: TranscriptKind::System {
                        show_quick_actions: false,
                    },
                    flushed_to_scrollback: false,
                });
                self.status_line = format!("Recorded memory `{key}`");
                cmds.push(Command::RefreshControlPlane);
            }
            EventKind::MemoryFactPromoted {
                fact_id: _,
                from_tier,
                to_tier,
                approved_by,
            } => {
                self.entries.push(TranscriptEntry {
                    title: "Memory promoted".into(),
                    body: format!(
                        "{} -> {} (approved by {approved_by})",
                        from_tier.as_cedar_str(),
                        to_tier.as_cedar_str()
                    ),
                    kind: TranscriptKind::System {
                        show_quick_actions: false,
                    },
                    flushed_to_scrollback: false,
                });
                self.status_line = "Memory promoted".into();
                cmds.push(Command::RefreshControlPlane);
            }
            EventKind::ArtifactPublished {
                slug,
                version,
                kind,
                ..
            } => {
                self.entries.push(TranscriptEntry {
                    title: format!("Artifact `{slug}` v{version}"),
                    body: format!("Type: {}", crate::words::words(kind)),
                    kind: TranscriptKind::System {
                        show_quick_actions: false,
                    },
                    flushed_to_scrollback: false,
                });
                self.status_line = format!("Published artifact `{slug}` v{version}");
                cmds.push(Command::RefreshControlPlane);
            }
            EventKind::ActionCardCreated {
                card_id: _,
                kind,
                attention,
                title,
            } => {
                self.entries.push(TranscriptEntry {
                    title: format!(
                        "Request · {} · {}",
                        crate::words::words(kind),
                        crate::words::words(attention)
                    ),
                    body: title.clone(),
                    kind: TranscriptKind::System {
                        show_quick_actions: false,
                    },
                    flushed_to_scrollback: false,
                });
                self.status_line = format!("New request: {title}");
                cmds.push(Command::RefreshControlPlane);
            }
            EventKind::ActionCardResolved {
                card_id: _,
                choice,
                resolved_by,
            } => {
                self.entries.push(TranscriptEntry {
                    title: "Request resolved".into(),
                    body: format!("Choice `{choice}` by {resolved_by}"),
                    kind: TranscriptKind::System {
                        show_quick_actions: false,
                    },
                    flushed_to_scrollback: false,
                });
                self.status_line = format!("Request resolved · {choice}");
                cmds.push(Command::RefreshControlPlane);
            }
            EventKind::MissionCheckpointed {
                slug,
                status,
                completed_nodes,
                total_nodes,
                ..
            } => {
                self.entries.push(TranscriptEntry {
                    title: format!("Mission `{slug}`"),
                    body: format!(
                        "{} ({completed_nodes}/{total_nodes} steps done)",
                        crate::words::sentence(&crate::words::words(status))
                    ),
                    kind: TranscriptKind::System {
                        show_quick_actions: false,
                    },
                    flushed_to_scrollback: false,
                });
                self.status_line = format!(
                    "Mission `{slug}` · {} · {completed_nodes}/{total_nodes} steps done",
                    crate::words::words(status)
                );
                cmds.push(Command::RefreshControlPlane);
            }
            EventKind::VerificationGateCompleted {
                node_id,
                attempt,
                passed,
                summary,
                ..
            } => {
                self.entries.push(TranscriptEntry {
                    title: format!("Verify `{node_id}` #{attempt}"),
                    body: format!("Passed={passed}: {summary}"),
                    kind: TranscriptKind::System {
                        show_quick_actions: false,
                    },
                    flushed_to_scrollback: false,
                });
                self.status_line = format!("Verify `{node_id}` #{attempt}: {passed}");
            }
            EventKind::ScheduleRegistered {
                slug,
                trigger_label,
                ..
            } => {
                self.entries.push(TranscriptEntry {
                    title: format!("Schedule `{slug}`"),
                    body: format!("Registered trigger: {trigger_label}"),
                    kind: TranscriptKind::System {
                        show_quick_actions: false,
                    },
                    flushed_to_scrollback: false,
                });
                self.status_line = format!("Registered schedule `{slug}`");
                cmds.push(Command::RefreshControlPlane);
            }
            EventKind::TriggerEvaluated {
                outcome,
                llm_invoked,
                summary,
                ..
            } => {
                self.entries.push(TranscriptEntry {
                    title: format!("Schedule check · {}", crate::words::words(outcome)),
                    body: if *llm_invoked {
                        format!("The model ran. {summary}")
                    } else {
                        summary.clone()
                    },
                    kind: TranscriptKind::System {
                        show_quick_actions: false,
                    },
                    flushed_to_scrollback: false,
                });
                self.status_line = format!("Schedule check · {}", crate::words::words(outcome));
                cmds.push(Command::RefreshControlPlane);
            }
            EventKind::WebhookReceived {
                source,
                idempotency_key,
                verified,
                ..
            } => {
                self.entries.push(TranscriptEntry {
                    title: format!("Webhook `{source}`"),
                    body: format!("key={idempotency_key} verified={verified}"),
                    kind: TranscriptKind::System {
                        show_quick_actions: false,
                    },
                    flushed_to_scrollback: false,
                });
                self.status_line = format!("Webhook `{source}` verified={verified}");
                cmds.push(Command::RefreshControlPlane);
            }
            EventKind::MeshNodeUpdated {
                slug,
                status,
                endpoint,
                ..
            } => {
                self.entries.push(TranscriptEntry {
                    title: format!("Mesh Node `{slug}`"),
                    body: format!("{} · {endpoint}", crate::words::words(status)),
                    kind: TranscriptKind::System {
                        show_quick_actions: false,
                    },
                    flushed_to_scrollback: false,
                });
                self.status_line = format!("Mesh node `{slug}` · {}", crate::words::words(status));
                cmds.push(Command::RefreshControlPlane);
            }
            EventKind::MeshDispatchCompleted {
                slug,
                dag_node_id,
                duration_ms,
                ..
            } => {
                self.entries.push(TranscriptEntry {
                    title: format!("Mesh Dispatch `{slug}/{dag_node_id}`"),
                    body: format!("Completed in {duration_ms}ms"),
                    kind: TranscriptKind::System {
                        show_quick_actions: false,
                    },
                    flushed_to_scrollback: false,
                });
                self.status_line = format!("Mesh dispatch `{slug}/{dag_node_id}` done");
            }
            EventKind::ChannelCallbackProcessed {
                bridge_slug,
                human_id,
                choice,
                ..
            } => {
                self.entries.push(TranscriptEntry {
                    title: format!("Channel `{bridge_slug}`"),
                    body: format!("Resolved `{choice}` by `{human_id}`"),
                    kind: TranscriptKind::System {
                        show_quick_actions: false,
                    },
                    flushed_to_scrollback: false,
                });
                self.status_line = format!("Channel `{bridge_slug}` -> {choice}");
                cmds.push(Command::RefreshControlPlane);
            }
            EventKind::DeploymentUpdated {
                artifact_slug,
                target,
                status,
                preview_url,
                ..
            } => {
                self.entries.push(TranscriptEntry {
                    title: format!("Deploy `{artifact_slug}` · {}", crate::words::words(target)),
                    body: format!(
                        "{} · {}",
                        crate::words::sentence(&crate::words::words(status)),
                        preview_url.as_deref().unwrap_or("pending")
                    ),
                    kind: TranscriptKind::System {
                        show_quick_actions: false,
                    },
                    flushed_to_scrollback: false,
                });
                self.status_line =
                    format!("Deploy `{artifact_slug}` · {}", crate::words::words(status));
                cmds.push(Command::RefreshControlPlane);
            }
            EventKind::WorkspaceCheckpoint { turn_id, label, .. } => {
                if label == "pre-turn" {
                    if let Some(row) = self
                        .rewind_prompts
                        .iter_mut()
                        .rev()
                        .find(|p| p.0 == *turn_id)
                    {
                        row.3 = true;
                    }
                } else {
                    let name = if label == "pre-rewind-safety" {
                        "Before rewind"
                    } else {
                        label
                    };
                    self.status_line = format!("Checkpoint saved · {name}");
                }
            }
            EventKind::WorkspaceRewound { restored_files, .. } => {
                self.status_line = format!("Workspace restored · {} files", restored_files.len());
                cmds.push(Command::RefreshPolicySnapshot);
            }
            EventKind::BudgetLimitsUpdated { limits } => {
                self.ledger.limits = *limits;
                let usd = limits
                    .max_usd
                    .map_or_else(|| "unlimited".to_owned(), |v| format!("${v:.2}"));
                let turns = limits
                    .max_turns
                    .map_or_else(|| "∞".to_owned(), |v| v.to_string());
                let tokens = limits
                    .max_output_tokens
                    .map_or_else(|| "∞".to_owned(), |v| v.to_string());
                self.entries.push(TranscriptEntry {
                    title: "Budget Limits Updated".into(),
                    body: format!("USD cap={usd} | max_turns={turns} | max_out_tokens={tokens}"),
                    kind: TranscriptKind::System {
                        show_quick_actions: false,
                    },
                    flushed_to_scrollback: false,
                });
                self.status_line = format!("Budget cap: {usd} ({turns} turns)");
            }
            EventKind::DeclassificationGranted {
                scope,
                justification,
                granted_by,
            } => {
                self.entries.push(TranscriptEntry {
                    title: format!("Declassification `{scope}`"),
                    body: format!("Granted by {granted_by}: {justification}"),
                    kind: TranscriptKind::System {
                        show_quick_actions: false,
                    },
                    flushed_to_scrollback: false,
                });
                self.status_line = format!("Declassified `{scope}` ({granted_by})");
                cmds.push(Command::RefreshPolicySnapshot);
            }
            _ => {}
        }
    }

    fn sort_pending_cards(&mut self) {
        fn rank(a: AttentionLevel) -> u8 {
            match a {
                AttentionLevel::Urgent => 0,
                AttentionLevel::ActionRequired => 1,
                AttentionLevel::Digest => 2,
                AttentionLevel::Silent => 3,
            }
        }
        self.control_plane
            .pending_cards
            .sort_by_key(|c| (rank(c.attention), std::cmp::Reverse(c.created_at)));
    }

    fn sync_raw_viewport_height(&mut self, cmds: &mut Vec<Command>) {
        if self.mode != UiMode::Raw {
            return;
        }
        let lines = (self.input.lines().count().max(1) + usize::from(self.input.ends_with('\n')))
            .min(6) as u16;
        let desired = (lines + 7).clamp(8, 14);
        if desired != self.raw_viewport_height {
            self.raw_viewport_height = desired;
            cmds.push(Command::ResizeInlineViewport(desired));
        }
    }

    fn insert_str_at_cursor(&mut self, s: &str) {
        let pos = self.cursor_byte.min(self.input.len());
        self.input.insert_str(pos, s);
        self.cursor_byte = pos + s.len();
    }

    // The cursor moves by grapheme cluster, so an emoji or an accented letter made of several
    // code points is one step, and Backspace removes the whole cluster.
    fn prev_char_boundary(&self, idx: usize) -> usize {
        let end = idx.min(self.input.len());
        let mut end = end;
        while !self.input.is_char_boundary(end) {
            end -= 1;
        }
        self.input[..end]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(start, _)| start)
    }

    fn next_char_boundary(&self, idx: usize) -> usize {
        let mut start = idx.min(self.input.len());
        while !self.input.is_char_boundary(start) {
            start += 1;
        }
        start
            + self.input[start..]
                .graphemes(true)
                .next()
                .map_or(0, str::len)
    }

    fn move_cursor_vertical(&mut self, delta: isize) {
        let cur = self.cursor_byte.min(self.input.len());
        let line_start = self.input[..cur].rfind('\n').map_or(0, |i| i + 1);
        let col_chars = self.input[line_start..cur].graphemes(true).count();

        if delta < 0 {
            if line_start == 0 {
                return;
            }
            let prev_end = line_start - 1;
            let prev_start = self.input[..prev_end].rfind('\n').map_or(0, |i| i + 1);
            let target_off: usize = self.input[prev_start..prev_end]
                .graphemes(true)
                .take(col_chars)
                .map(str::len)
                .sum();
            self.cursor_byte = prev_start + target_off;
        } else {
            let Some(rel_nl) = self.input[cur..].find('\n') else {
                return;
            };
            let next_start = cur + rel_nl + 1;
            let next_end = self.input[next_start..]
                .find('\n')
                .map_or(self.input.len(), |i| next_start + i);
            let target_off: usize = self.input[next_start..next_end]
                .graphemes(true)
                .take(col_chars)
                .map(str::len)
                .sum();
            self.cursor_byte = next_start + target_off;
        }
    }

    /// Moves the cursor one wrapped row up (`delta < 0`) or down, keeping its column as far as
    /// the row allows. Returns `false` when it is already on the first or the last row, so the
    /// caller can do something else (recall an earlier prompt) instead.
    fn move_cursor_visual(&mut self, delta: isize) -> bool {
        let width = usize::from(self.composer_text_width);
        if width == 0 {
            // Not drawn yet, so the wrapping is unknown: move by lines of text.
            let before = self.cursor_byte;
            self.move_cursor_vertical(delta);
            return self.cursor_byte != before;
        }
        let base = self.input.as_ptr() as usize;
        // Byte range of every wrapped row, the same rows the composer draws.
        let rows: Vec<(usize, usize)> = cell_rows(&self.input, width)
            .map(|row| {
                let start = (row.as_ptr() as usize).saturating_sub(base);
                (start, start + row.len())
            })
            .collect();
        let cursor = self.cursor_byte.min(self.input.len());
        let Some(current) = rows.iter().rposition(|(start, _)| *start <= cursor) else {
            return false;
        };
        let target = if delta < 0 {
            let Some(target) = current.checked_sub(1) else {
                return false;
            };
            target
        } else if current + 1 < rows.len() {
            current + 1
        } else {
            return false;
        };
        let column = cells::width(&self.input[rows[current].0..cursor]);
        let (start, end) = rows[target];
        let wraps = rows.get(target + 1).is_some_and(|(next, _)| *next == end);
        self.cursor_byte = start + Self::row_offset(&self.input[start..end], column, wraps);
        true
    }

    /// At a soft break, the byte after the last grapheme belongs to the next row.
    fn row_offset(line: &str, column: usize, wraps: bool) -> usize {
        let prefix = cell_prefix(line, column);
        if wraps
            && prefix.len() == line.len()
            && let Some(last) = line.graphemes(true).next_back()
        {
            return line.len() - last.len();
        }
        prefix.len()
    }

    /// The wrapped row and column of the cursor, from the wrapping of the whole text (a word
    /// that has not been typed yet can move the end of a row).
    fn composer_visual_cursor(&self, width: u16) -> (u16, u16) {
        if width == 0 {
            return (0, 0);
        }
        let base = self.input.as_ptr() as usize;
        let cursor = self.cursor_byte.min(self.input.len());
        let mut found = (0u16, 0u16);
        for (index, row) in cell_rows(&self.input, usize::from(width)).enumerate() {
            let start = (row.as_ptr() as usize).saturating_sub(base);
            if start > cursor {
                break;
            }
            let upto = (cursor - start).min(row.len());
            found = (
                u16::try_from(index).unwrap_or(u16::MAX),
                u16::try_from(cells::width(&row[..upto])).unwrap_or(u16::MAX),
            );
        }
        let (row, col) = found;
        if col >= width && cursor == self.input.len() {
            // The row is full: the next character starts a new one.
            (row.saturating_add(1), 0)
        } else {
            (row, col.min(width))
        }
    }

    fn effective_composer_height(&self, max_h: u16) -> u16 {
        let width = self.last_left_area.width.saturating_sub(2).max(1);
        let rows = cell_rows(&self.input, usize::from(width)).take(7).count() as u16;
        let auto_h = rows.saturating_add(3).min(10);
        self.composer_height.max(auto_h).clamp(4, max_h.max(4))
    }

    /// Collects un-flushed transcript entries and marks them flushed for `insert_before()`.
    pub fn take_pending_scrollback_lines(&mut self, width: u16) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        for entry in &mut self.entries {
            if entry.flushed_to_scrollback {
                continue;
            }
            entry.flushed_to_scrollback = true;
            if matches!(entry.kind, TranscriptKind::User) {
                let t = self.theme;
                lines.push(Line::styled(
                    "  You  ",
                    Style::new().fg(t.on_accent()).bg(t.accent).bold(),
                ));
                lines.extend(
                    cell_rows(&entry.body, usize::from(width.saturating_sub(2))).map(|l| {
                        Line::from(vec![
                            Span::styled("▌ ", Style::new().fg(t.accent)),
                            Span::styled(
                                cells::expand(l).into_owned(),
                                Style::new().fg(t.text).bg(t.chip_bg),
                            ),
                        ])
                    }),
                );
                lines.push(Line::raw(""));
                continue;
            }
            lines.push(Line::styled(
                format!("── {} ──", entry.title),
                Style::new().fg(self.theme.accent).bold(),
            ));
            lines.extend(
                cell_rows(&entry.body, usize::from(width))
                    .map(|l| Line::raw(cells::expand(l).into_owned())),
            );
            lines.push(Line::raw(""));
        }
        lines
    }

    /// Renders a prepared slice of scrollback [`Line`]s into a [`Buffer`] for `Terminal::insert_before`.
    pub fn render_scrollback_buffer(lines: &[Line<'static>], buf: &mut Buffer) {
        let para = Paragraph::new(Text::from(lines.to_vec()));
        ratatui::widgets::Widget::render(para, buf.area, buf);
    }

    /// Master Ratatui view function dispatching Workspace vs. Raw + floating shadow modals.
    pub fn view(&mut self, frame: &mut Frame<'_>) {
        self.hitmap.clear();
        let area = frame.area();
        frame
            .buffer_mut()
            .set_style(area, Style::new().bg(self.theme.canvas).fg(self.theme.text));
        match self.mode {
            UiMode::Workspace => self.view_workspace(frame),
            UiMode::Raw => self.view_raw(frame),
        }
        if !self.palette_open
            && !self.sessions_modal_open
            && !self.inbox_modal_open
            && self.pending_approval.is_none()
            && !self.slash_matches().is_empty()
        {
            self.render_slash_popup(frame);
        }
        if self.inbox_modal_open
            || self.palette_open
            || self.sessions_modal_open
            || self.browser.is_some()
            || self.pending_approval.is_some()
        {
            frame.buffer_mut().set_style(area, Style::new().dim());
        }
        if self.inbox_modal_open {
            self.render_inbox_overlay(frame);
        }
        if self.palette_open {
            self.render_palette_overlay(frame);
        }
        if self.sessions_modal_open {
            self.render_sessions_overlay(frame);
        }
        if self.browser.is_some()
            && self.pending_question.is_none()
            && self.pending_approval.is_none()
        {
            self.render_browser(frame);
        }
        if self.pending_question.is_none() && self.pending_approval.is_none() {
            self.render_management(frame);
        }
        if let Some(question) = self.pending_question.clone() {
            self.render_question_overlay(frame, &question);
        } else if let Some(approval) = self.pending_approval.clone() {
            self.render_approval_overlay(frame, &approval);
        }
        if let Some(offset) = self.menu_offset {
            frame.buffer_mut().set_style(area, Style::new().dim());
            self.render_menu(frame, offset);
        }
        self.highlight_pointer_row(frame);
        // Overlays can cover both the usual status bar and the composer preview.
        if self.voice.recording_in_overlay() && area.height > 0 {
            let line = Rect::new(area.x, area.bottom() - 1, area.width, 1);
            self.hitmap.push(line, RegionId::Surface);
            frame.render_widget(Clear, line);
            frame.render_widget(
                Line::styled(
                    format!(
                        " {}{}",
                        self.voice.label(),
                        self.voice.preview.replace(['\r', '\n'], " ")
                    ),
                    self.theme.active_border(),
                ),
                line,
            );
        }
    }

    fn model_label(&self) -> String {
        if self.model_name.is_empty() {
            "Model unset".to_owned()
        } else {
            let mut label = format!("{} · {}", self.model_status, self.model_name);
            if let Some(effort) = self.effort {
                let _ = write!(label, " · {effort}");
            }
            label
        }
    }

    fn voice_preview(&self, area: Rect) -> Paragraph<'_> {
        let rows: Vec<_> = cell_rows(&self.voice.preview, usize::from(area.width.max(1))).collect();
        let skip = rows.len().saturating_sub(usize::from(area.height));
        Paragraph::new(Text::from(
            rows.into_iter()
                .skip(skip)
                .map(Line::raw)
                .collect::<Vec<_>>(),
        ))
        .style(Style::new().fg(self.theme.accent).italic())
    }

    fn view_raw(&mut self, frame: &mut Frame<'_>) {
        let area = frame.area();
        let raw_lines =
            (self.input.lines().count().max(1) + usize::from(self.input.ends_with('\n')) + 2)
                .clamp(3, 8) as u16;
        let max_input = area.height.saturating_sub(3).max(3);
        let input_h = raw_lines.min(max_input);
        let [stream_area, input_area, status_area] = area.layout(&Layout::vertical([
            Constraint::Min(2),
            Constraint::Length(input_h),
            Constraint::Length(1),
        ]));

        let spinner = if self.is_working() {
            format!("{} ", SPINNER[self.spinner_tick % SPINNER.len()])
        } else {
            String::new()
        };
        let policy_label = match self.approval_mode {
            ApprovalMode::AskAllMutating => "[Policy:Ask]",
            ApprovalMode::ReadOnlyPlan => "[Policy:Plan]",
            ApprovalMode::AutoApproveAll => "[Policy:Auto]",
        };
        let sec_label = if self.policy_snapshot.tainted {
            "[TAINTED]"
        } else if self.policy_snapshot.repo_trusted {
            "[Trusted]"
        } else {
            "[Untrusted]"
        };
        let sec_color = if self.policy_snapshot.tainted {
            self.theme.danger
        } else if self.policy_snapshot.repo_trusted {
            self.theme.ok
        } else {
            self.theme.muted
        };
        let pending_count = self.control_plane.pending_cards.len();
        let mut title_spans = vec![
            Span::styled(" epiCradle ", Style::new().fg(self.theme.accent).bold()),
            Span::styled("[RAW] ", Style::new().fg(self.theme.muted)),
            Span::styled(
                format!("{policy_label} "),
                Style::new().fg(self.theme.accent),
            ),
            Span::styled(format!("{sec_label} "), Style::new().fg(sec_color)),
        ];
        if pending_count > 0 {
            title_spans.push(Span::styled(
                format!("[★{pending_count} ⌃B] "),
                Style::new().fg(self.theme.warn).bold(),
            ));
        }
        title_spans.push(Span::styled(self.model_label(), self.theme.muted_style()));
        if let Some(badge) = self.worker_badge() {
            title_spans.push(Span::styled(
                format!(" · {badge}"),
                Style::new().fg(self.theme.warn),
            ));
        }
        let preview_block = Block::bordered()
            .title(Line::from(title_spans))
            .border_style(self.theme.active_border());
        let preview_inner = preview_block.inner(stream_area);
        let (view_width, view_height) = (
            usize::from(preview_inner.width),
            usize::from(preview_inner.height),
        );
        // Streaming output shows its newest rows. Only those are wrapped, so the cost of a
        // frame does not grow with the length of the answer.
        let preview = if !self.voice.preview.is_empty() {
            self.voice_preview(preview_inner)
        } else if !self.streaming_text.is_empty() {
            let rows = self
                .stream_wrap
                .tail(&self.streaming_text, view_width, view_height);
            Paragraph::new(preview_rows(&spinner, rows, Style::new()))
        } else if !self.streaming_thinking.is_empty() {
            let rows = self
                .thinking_wrap
                .tail(&self.streaming_thinking, view_width, view_height);
            Paragraph::new(preview_rows(
                &spinner,
                rows,
                self.theme.muted_style().italic(),
            ))
        } else {
            let text = if let Some(last) = self.entries.last() {
                let body = truncate_to_boundary(&last.body, MAX_RAW_PREVIEW_BYTES);
                format!("{}: {body}", last.title)
            } else {
                "epiCradle Raw inline viewport ready.".into()
            };
            Paragraph::new(format!("{spinner}{}", cells::expand(&text))).wrap(Wrap { trim: false })
        }
        .block(preview_block);
        frame.render_widget(preview, stream_area);

        let composer_block = Block::bordered()
            .title(" Prompt   Enter send   Ctrl+G Workspace ")
            .border_style(self.theme.inactive_border());
        let inner = composer_block.inner(input_area);
        let (cur_row, _) = self.composer_visual_cursor(inner.width);
        let scroll_y = cur_row.saturating_sub(inner.height.saturating_sub(1));
        let composer = Paragraph::new(Text::from(
            cell_rows(&self.input, usize::from(inner.width))
                .map(|line| Line::raw(cells::expand(line)))
                .collect::<Vec<_>>(),
        ))
        .scroll((scroll_y, 0))
        .block(composer_block);
        frame.render_widget(composer, input_area);
        if !self.palette_open
            && !self.sessions_modal_open
            && !self.inbox_modal_open
            && self.pending_approval.is_none()
        {
            self.place_input_cursor_with_scroll(frame, inner, scroll_y);
        }

        self.render_status_bar(frame, status_area);
    }

    fn view_workspace(&mut self, frame: &mut Frame<'_>) {
        let area = frame.area();
        let [header_area, main_area, status_area] = area.layout(&Layout::vertical([
            Constraint::Length(1),
            Constraint::Fill(1),
            Constraint::Length(1),
        ]));
        self.last_main_area = main_area;

        self.render_header(frame, header_area);

        // Tab can still reach every inspector while chat uses the full width.
        let single = self.focus_chat || area.width < 76;
        if single && self.active_pane == PaneId::Inspector {
            self.last_left_area = Rect::default();
            self.hitmap
                .push(main_area, RegionId::Pane(PaneId::Inspector));
            self.render_workspace_pane(
                frame,
                PaneId::Inspector,
                Rect::default(),
                main_area,
                Rect::default(),
                true,
            );
            self.render_status_bar(frame, status_area);
            return;
        }
        let [left_area, inspector_area] = if single {
            [main_area, Rect::default()]
        } else {
            let left =
                (u32::from(area.width) * u32::from(self.split_x_pct.clamp(30, 80)) / 100) as u16;
            main_area.layout(
                &Layout::horizontal([
                    Constraint::Length(left.clamp(36, area.width - 31)),
                    Constraint::Fill(1),
                ])
                .spacing(Spacing::Overlap(1)),
            )
        };
        self.last_left_area = left_area;

        let comp_h = self.effective_composer_height(left_area.height.saturating_sub(4));
        let (conv_area, shell_area, composer_area) =
            if self.shell_drawer_open && left_area.height >= comp_h + 10 {
                let [conv, shell, comp] = left_area.layout(
                    &Layout::vertical([
                        Constraint::Fill(1),
                        Constraint::Length(6),
                        Constraint::Length(comp_h),
                    ])
                    .spacing(Spacing::Overlap(1)),
                );
                (conv, Some(shell), comp)
            } else {
                let [conv, comp] = left_area.layout(
                    &Layout::vertical([Constraint::Fill(1), Constraint::Length(comp_h)])
                        .spacing(Spacing::Overlap(1)),
                );
                (conv, None, comp)
            };

        // Keep speech drafts out of history, queues, slash completion and approval inputs.
        let conv_area = if !self.voice.preview.is_empty() && conv_area.height >= 3 {
            let height = (conv_area.height - 2).min(3);
            let [conversation, preview] = conv_area.layout(&Layout::vertical([
                Constraint::Fill(1),
                Constraint::Length(height),
            ]));
            let text = preview.inner(ratatui::layout::Margin {
                horizontal: 1,
                vertical: 0,
            });
            frame.render_widget(self.voice_preview(text), text);
            conversation
        } else {
            conv_area
        };

        // Drafts (`#` notes) sit right above the composer, then the queue above them.
        let draft_h = self.draft_strip_height(conv_area.height);
        let (conv_area, draft_area) = if draft_h > 0 {
            let [conv, strip] = conv_area.layout(&Layout::vertical([
                Constraint::Fill(1),
                Constraint::Length(draft_h),
            ]));
            (conv, Some(strip))
        } else {
            (conv_area, None)
        };
        if let Some(strip) = draft_area {
            self.render_draft_strip(frame, strip);
        }

        // Messages waiting for the running turn sit right above the composer.
        let queue_h = self.queue_strip_height(conv_area.height);
        let (conv_area, queue_area) = if queue_h > 0 {
            let [conv, strip] = conv_area.layout(&Layout::vertical([
                Constraint::Fill(1),
                Constraint::Length(queue_h),
            ]));
            (conv, Some(strip))
        } else {
            (conv_area, None)
        };
        if let Some(strip) = queue_area {
            self.render_queue_strip(frame, strip);
        }

        // The model's checklist sits between the conversation and the composer.
        let strip_h = self.checklist_strip_height(conv_area.height);
        let (conv_area, strip_area) = if strip_h > 0 {
            let [conv, strip] = conv_area.layout(&Layout::vertical([
                Constraint::Fill(1),
                Constraint::Length(strip_h),
            ]));
            (conv, Some(strip))
        } else {
            (conv_area, None)
        };
        if let Some(strip) = strip_area {
            self.render_checklist_strip(frame, strip);
        }

        self.hitmap
            .push(conv_area, RegionId::Pane(PaneId::Conversation));
        self.hitmap
            .push(inspector_area, RegionId::Pane(PaneId::Inspector));
        self.hitmap
            .push(composer_area, RegionId::Pane(PaneId::Composer));

        // Render inactive panes first, active pane last (for thick collapsed borders).
        let panes = [PaneId::Conversation, PaneId::Inspector, PaneId::Composer];
        for pane in panes {
            if pane != self.active_pane && !(pane == PaneId::Inspector && inspector_area.is_empty())
            {
                self.render_workspace_pane(
                    frame,
                    pane,
                    conv_area,
                    inspector_area,
                    composer_area,
                    false,
                );
            }
        }
        self.render_workspace_pane(
            frame,
            self.active_pane,
            conv_area,
            inspector_area,
            composer_area,
            true,
        );
        if let Some(s_area) = shell_area {
            self.render_shell_drawer(frame, s_area);
        }

        // Register draggable splitter zones on top of pane borders (with hover highlight).
        if inspector_area.x > 0 && main_area.height > 2 {
            let v_split = Rect::new(inspector_area.x, main_area.y, 1, main_area.height);
            self.hitmap.push(v_split, RegionId::VerticalSplitter);
            if self.hovered == Some(RegionId::VerticalSplitter)
                || self.dragging == Some(DragTarget::Vertical)
            {
                for y in v_split.top()..v_split.bottom() {
                    if let Some(cell) = frame.buffer_mut().cell_mut((v_split.x, y)) {
                        cell.set_fg(self.theme.hover);
                    }
                }
            }
        }
        if composer_area.y > conv_area.y && left_area.width > 2 {
            let h_split = Rect::new(left_area.x, composer_area.y, left_area.width, 1);
            self.hitmap.push(h_split, RegionId::HorizontalSplitter);
            if let Some(prompt) = self.hitmap.rect_of(RegionId::HeldPrompt) {
                self.hitmap.push(prompt, RegionId::HeldPrompt);
            }
            if self.hovered == Some(RegionId::HorizontalSplitter)
                || self.dragging == Some(DragTarget::Horizontal)
            {
                for x in h_split.left()..h_split.right() {
                    if let Some(cell) = frame.buffer_mut().cell_mut((x, h_split.y)) {
                        cell.set_fg(self.theme.hover);
                    }
                }
            }
        }

        self.render_status_bar(frame, status_area);
    }

    /// Rows the queue strip takes: none without queued messages, otherwise a header and up to
    /// three messages. The composer's border covers the last row, so there is one spare row.
    fn queue_strip_height(&self, conversation_rows: u16) -> u16 {
        if self.queued_prompts.is_empty() || conversation_rows < 8 {
            0
        } else {
            u16::try_from(self.queued_prompts.len().min(3) + 2).unwrap_or(5)
        }
    }

    /// Rows the draft strip takes: none without drafts, otherwise a header and up to three.
    fn draft_strip_height(&self, conversation_rows: u16) -> u16 {
        if self.drafts.is_empty() || conversation_rows < 8 {
            0
        } else {
            u16::try_from(self.drafts.len().min(3) + 2).unwrap_or(5)
        }
    }

    /// The messages the user typed during the turn, each with a way to edit or drop it.
    fn render_queue_strip(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let header = format!(
            " Queued ({}) · the model reads these between tool calls · click to edit, × removes · ↑ edits the last",
            self.queued_prompts.len()
        );
        let items: Vec<(String, Option<&'static str>)> = self
            .queued_prompts
            .iter()
            .map(|m| (m.text.clone(), m.id.is_none().then_some("(waiting)")))
            .collect();
        self.render_note_strip(
            frame,
            area,
            header,
            &items,
            RegionId::QueuedEdit,
            RegionId::QueuedRemove,
        );
    }

    /// The `#` drafts: kept for the user, never sent.
    fn render_draft_strip(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let header = format!(
            " Drafts ({}) · never sent · click to edit, × removes · /drafts lists them",
            self.drafts.len()
        );
        let items: Vec<(String, Option<&'static str>)> =
            self.drafts.iter().map(|d| (d.clone(), None)).collect();
        self.render_note_strip(
            frame,
            area,
            header,
            &items,
            RegionId::DraftEdit,
            RegionId::DraftRemove,
        );
    }

    /// A header and one row per note, each with a click target to edit it and a `[×]` to drop it.
    /// `items` are the note text and an optional trailing tag.
    fn render_note_strip(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        mut header: String,
        items: &[(String, Option<&'static str>)],
        edit_region: fn(usize) -> RegionId,
        remove_region: fn(usize) -> RegionId,
    ) {
        let area = Rect::new(area.x, area.y, area.width, area.height.saturating_sub(1));
        if area.height < 2 {
            return;
        }
        frame
            .buffer_mut()
            .set_style(area, Style::new().bg(self.theme.surface_bg));
        let width = usize::from(area.width);
        let rows = usize::from(area.height) - 1;
        let extra = items.len().saturating_sub(rows);
        if extra > 0 {
            let _ = write!(header, " · +{extra} more");
        }
        frame.render_widget(
            Line::styled(
                cell_prefix(&header, width).to_owned(),
                Style::new().fg(self.theme.accent).bold(),
            ),
            Rect::new(area.x, area.y, area.width, 1),
        );
        let remove_label = "[×]";
        let remove_w = remove_label.width() as u16;
        for (idx, (text, tag)) in items.iter().take(rows).enumerate() {
            let y = area.y + 1 + idx as u16;
            let first_line = text.lines().next().unwrap_or_default();
            let more = if text.contains('\n') { " …" } else { "" };
            let text_w = width.saturating_sub(usize::from(remove_w) + 1);
            let tag = tag.map_or_default(|t| format!("  {t}"));
            let label = format!("  {}. {first_line}{more}{tag}", idx + 1);
            let row = Rect::new(area.x, y, area.width.saturating_sub(remove_w + 1), 1);
            self.hitmap.push(row, edit_region(idx));
            frame.render_widget(
                Line::styled(cell_prefix(&label, text_w).to_owned(), Style::new()),
                row,
            );
            let x = area.right().saturating_sub(remove_w);
            let remove = Rect::new(x, y, remove_w, 1);
            self.hitmap.push(remove, remove_region(idx));
            frame.render_widget(
                Line::styled(
                    remove_label,
                    self.theme
                        .pill_style(self.theme.danger, self.hovered == Some(remove_region(idx))),
                ),
                remove,
            );
        }
    }

    /// Rows the checklist strip takes above the composer: none without a checklist, one line when
    /// space is short, and the list itself (up to six items) when the conversation keeps room.
    /// The composer's border covers the last row, so each strip has one spare row.
    fn checklist_strip_height(&self, conversation_rows: u16) -> u16 {
        if self.checklist.is_empty() || conversation_rows < 8 {
            0
        } else if conversation_rows >= 18 {
            u16::try_from(self.checklist.len().min(6) + 2).unwrap_or(8)
        } else {
            2
        }
    }

    /// `2/5 done` and the item being worked on, for the one-line strip and the status line.
    fn checklist_summary(&self) -> String {
        let done = self
            .checklist
            .iter()
            .filter(|i| i.status == ChecklistStatus::Done)
            .count();
        let current = self
            .checklist
            .iter()
            .find(|i| i.status == ChecklistStatus::InProgress)
            .or_else(|| {
                self.checklist
                    .iter()
                    .find(|i| i.status == ChecklistStatus::Pending)
            })
            .map_or("all done", |i| i.text.as_str());
        format!("Checklist {done}/{} · {current}", self.checklist.len())
    }

    fn render_checklist_strip(&self, frame: &mut Frame<'_>, area: Rect) {
        let area = Rect::new(area.x, area.y, area.width, area.height.saturating_sub(1));
        if area.is_empty() {
            return;
        }
        frame
            .buffer_mut()
            .set_style(area, Style::new().bg(self.theme.surface_bg));
        let width = usize::from(area.width);
        if area.height == 1 {
            frame.render_widget(
                Line::styled(
                    cell_prefix(&format!(" {}", self.checklist_summary()), width).to_owned(),
                    Style::new().fg(self.theme.accent),
                ),
                area,
            );
            return;
        }
        let rows = usize::from(area.height) - 1;
        let current = self
            .checklist
            .iter()
            .position(|i| i.status == ChecklistStatus::InProgress)
            .or_else(|| {
                self.checklist
                    .iter()
                    .position(|i| i.status == ChecklistStatus::Pending)
            })
            .unwrap_or(0);
        let start = current
            .saturating_sub(rows / 2)
            .min(self.checklist.len().saturating_sub(rows));
        let mut lines = vec![Line::styled(
            cell_prefix(&format!(" {}", self.checklist_summary()), width).to_owned(),
            Style::new().fg(self.theme.accent).bold(),
        )];
        for item in self.checklist.iter().skip(start).take(rows) {
            let (mark, style) = match item.status {
                ChecklistStatus::Done => ("[x]", self.theme.muted_style()),
                ChecklistStatus::InProgress => ("[>]", Style::new().bold()),
                ChecklistStatus::Pending => ("[ ]", Style::new()),
            };
            lines.push(Line::styled(
                cell_prefix(&format!("  {mark} {}", item.text), width).to_owned(),
                style,
            ));
        }
        frame.render_widget(Paragraph::new(lines), area);
    }

    /// The whole checklist as text, for `/checklist`.
    fn checklist_text(&self) -> String {
        if self.checklist.is_empty() {
            return "No checklist yet. The model keeps one for work with several parts.".into();
        }
        let mut text = self.checklist_summary();
        for item in &self.checklist {
            let mark = match item.status {
                ChecklistStatus::Done => "[x]",
                ChecklistStatus::InProgress => "[>]",
                ChecklistStatus::Pending => "[ ]",
            };
            let _ = write!(text, "\n{mark} {}", item.text);
        }
        text
    }

    fn render_header(&mut self, frame: &mut Frame<'_>, area: Rect) {
        if area.is_empty() {
            return;
        }
        let brand = if area.width < 37 {
            " ☰ "
        } else {
            " epiCradle ▾ "
        };
        let left_width = brand.width().min(usize::from(area.width));
        frame
            .buffer_mut()
            .set_style(area, Style::new().bg(self.theme.surface_bg));
        let logo = Rect::new(area.x, area.y, left_width as u16, 1);
        self.hitmap.push(logo, RegionId::Menu);
        frame.render_widget(
            Line::styled(
                brand,
                Style::new()
                    .fg(self.theme.on_accent())
                    .bg(if self.hovered == Some(RegionId::Menu) {
                        self.theme.hover
                    } else {
                        self.theme.accent
                    })
                    .bold(),
            ),
            logo,
        );

        let policy_label = match self.approval_mode {
            ApprovalMode::AskAllMutating => "[Policy:Ask]",
            ApprovalMode::ReadOnlyPlan => "[Policy:Plan]",
            ApprovalMode::AutoApproveAll => "[Policy:Auto]",
        };
        let sec_label = if self.policy_snapshot.tainted {
            "[TAINTED]"
        } else if self.policy_snapshot.repo_trusted {
            "[Trusted]"
        } else {
            "[Untrusted]"
        };
        let theme_label = self.theme_preset.label();
        let inbox_count = self.control_plane.pending_cards.len();
        let has_urgent_inbox = self
            .control_plane
            .pending_cards
            .iter()
            .any(|c| c.attention == AttentionLevel::Urgent);
        let inbox_label = if inbox_count == 0 {
            "Inbox ⌃B".into()
        } else {
            format!("★ {inbox_count} ⌃B")
        };
        let shell_label = "Shell ⌃T";
        let sessions_label = "Resume ⌃O";
        let palette_label = "Commands ⌃K";
        let mode_label = "Raw ⌃G";

        // Visual left-to-right order (slot 0 = leftmost right-side pill, slot 7 = rightmost).
        let visual_buttons: [(&str, RegionId, ratatui::style::Color, u8); 8] = [
            (
                policy_label,
                RegionId::PolicyCycle,
                match self.approval_mode {
                    ApprovalMode::AskAllMutating => self.theme.ok,
                    ApprovalMode::ReadOnlyPlan => self.theme.accent,
                    ApprovalMode::AutoApproveAll => self.theme.warn,
                },
                0, // highest priority
            ),
            (
                sec_label,
                RegionId::SecurityBadge,
                if self.policy_snapshot.tainted {
                    self.theme.danger
                } else if self.policy_snapshot.repo_trusted {
                    self.theme.ok
                } else {
                    self.theme.muted
                },
                1,
            ),
            (
                inbox_label.as_str(),
                RegionId::OpenInbox,
                if has_urgent_inbox {
                    self.theme.danger
                } else if inbox_count > 0 {
                    self.theme.warn
                } else {
                    self.theme.muted
                },
                if inbox_count > 0 { 2 } else { 5 },
            ),
            (theme_label, RegionId::ThemeCycle, self.theme.accent, 7),
            (
                shell_label,
                RegionId::ShellDrawerToggle,
                if self.shell_drawer_open {
                    self.theme.warn
                } else {
                    self.theme.muted
                },
                6,
            ),
            (
                sessions_label,
                RegionId::OpenSessions,
                self.theme.secondary,
                4,
            ),
            (
                palette_label,
                RegionId::OpenPalette,
                self.theme.accent,
                if inbox_count > 0 { 5 } else { 2 },
            ),
            (mode_label, RegionId::ModeToggle, self.theme.secondary, 3),
        ];

        let avail = usize::from(area.width).saturating_sub(left_width);
        let mut selected = [false; 8];
        // Keep the model picker visible alongside the security badges.
        let mut used = avail.saturating_sub(36).min(22);
        for prio in 0..8u8 {
            if let Some(idx) = visual_buttons.iter().position(|b| b.3 == prio) {
                let w = visual_buttons[idx].0.width();
                let needed = w + 1;
                if used + needed <= avail {
                    selected[idx] = true;
                    used += needed;
                }
            }
        }

        let mut cursor_x = area.right();
        let min_x = area.x.saturating_add(left_width as u16);
        for (idx, (label, region, color, _)) in visual_buttons.into_iter().enumerate().rev() {
            if !selected[idx] {
                continue;
            }
            let w = label.width() as u16;
            if cursor_x < min_x.saturating_add(w + 1) {
                break;
            }
            let x = cursor_x - w;
            let rect = Rect::new(x, area.y, w, 1);
            let is_hov = self.hovered == Some(region);
            let mut style = self.theme.pill_style(color, is_hov);
            if (matches!(region, RegionId::SecurityBadge) && self.policy_snapshot.tainted)
                || (matches!(region, RegionId::OpenInbox) && has_urgent_inbox)
            {
                style = style.underlined().underline_color(self.theme.danger);
            } else if matches!(region, RegionId::PolicyCycle)
                && self.approval_mode == ApprovalMode::ReadOnlyPlan
            {
                style = style.underlined().underline_color(self.theme.accent);
            }
            frame.render_widget(Line::styled(label, style), rect);
            self.hitmap.push(rect, region);
            cursor_x = x.saturating_sub(1);
        }
        let room = cursor_x.saturating_sub(min_x);
        if room >= 8 && left_width > 0 {
            let mut meta = format!(" {} ▾", self.model_label());
            if meta.width() > usize::from(room) && !self.model_name.is_empty() {
                let name = self
                    .model_name
                    .split_once('/')
                    .map_or(self.model_name.as_str(), |(_, name)| name);
                meta = format!(" {name} ▾");
                if let Some(effort) = self.effort {
                    let _ = write!(meta, " · {effort}");
                }
            }
            self.hitmap
                .push(Rect::new(min_x, area.y, room, 1), RegionId::OpenModels);
            if meta.width() > usize::from(room) {
                meta = format!("{}…", cell_prefix(&meta, usize::from(room - 1)));
            } else if let Some(badge) = self.worker_badge() {
                let badge = format!("  ·  {badge}");
                if meta.width() + badge.width() <= usize::from(room) {
                    meta.push_str(&badge);
                }
            }
            frame.render_widget(
                Line::styled(meta, self.theme.muted_style()),
                Rect::new(min_x, area.y, room, 1),
            );
        }
    }

    fn render_workspace_pane(
        &mut self,
        frame: &mut Frame<'_>,
        pane: PaneId,
        conv_area: Rect,
        inspector_area: Rect,
        composer_area: Rect,
        active: bool,
    ) {
        let mut block = Block::bordered()
            .merge_borders(MergeStrategy::Exact)
            .title_style(
                Style::new()
                    .fg(if active {
                        self.theme.accent
                    } else {
                        self.theme.text
                    })
                    .bold(),
            );
        if pane != PaneId::Conversation {
            block = block.bg(self.theme.surface_bg);
        }
        if active {
            let pulse_fg = lerp_color(
                self.theme.accent,
                self.theme.hover,
                self.transitions.intensity(),
            );
            block = block
                .border_type(BorderType::Thick)
                .border_style(Style::new().fg(pulse_fg));
        } else {
            block = block.border_style(self.theme.inactive_border());
        }

        match pane {
            PaneId::Conversation => self.render_conversation_pane(frame, conv_area, block),
            PaneId::Inspector => self.render_inspector_pane(frame, inspector_area, block),
            PaneId::Composer => self.render_composer_pane(frame, composer_area, block, active),
        }
    }

    fn render_inspector_pane(&mut self, frame: &mut Frame<'_>, area: Rect, block: Block<'_>) {
        let inner = block.inner(area);
        let title = if area.width < 40 {
            " Inspector "
        } else if self.last_left_area.is_empty() {
            " Inspector · Tab to return "
        } else {
            " Inspector · Alt 1–9 "
        };
        frame.render_widget(block.title(title), area);
        let label = if area.width >= title.width() as u16 + 20 {
            "[Find / expand ^F]"
        } else {
            "[Find ^F]"
        };
        if area.width > label.width() as u16 + 2 {
            let w = label.width() as u16;
            let rect = Rect::new(area.right() - w - 1, area.y, w, 1);
            frame.render_widget(
                Line::styled(
                    label,
                    self.theme
                        .pill_style(self.theme.accent, self.hovered == Some(RegionId::Browse)),
                ),
                rect,
            );
            self.hitmap.push(rect, RegionId::Browse);
        }

        if inner.height < 4 || inner.width < 10 {
            return;
        }
        let [tabs_area, body_area] = inner.layout(&Layout::vertical([
            Constraint::Length(2),
            Constraint::Fill(1),
        ]));

        self.render_inspector_tabs_adaptive(frame, tabs_area);

        match self.inspector_tab {
            InspectorTab::ContextXRay => self.render_context_xray(frame, body_area),
            InspectorTab::Diffs => self.render_diffs_tab(frame, body_area),
            InspectorTab::Policy => self.render_policy_tab(frame, body_area),
            InspectorTab::Events => self.render_events_tab(frame, body_area),
            InspectorTab::CodeIntel => self.render_code_intel_tab(frame, body_area),
            InspectorTab::Swarm => self.render_swarm_tab(frame, body_area),
            InspectorTab::Crew => self.render_crew_tab(frame, body_area),
            InspectorTab::Missions => self.render_missions_tab(frame, body_area),
            InspectorTab::Mesh => self.render_mesh_tab(frame, body_area),
        }
        self.pane_text
            .draw(frame, body_area, self.theme.highlight_style());
    }

    fn render_context_xray(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let area = area.inner(ratatui::layout::Margin::new(1, 0));
        if area.height < 4 {
            return;
        }
        let [instructions_area, spark_area, table_area, preview_area] =
            area.layout(&Layout::vertical([
                Constraint::Length(3),
                Constraint::Length(if area.height >= 16 { 3 } else { 0 }),
                Constraint::Length(if area.height >= 23 { 7 } else { 4 }),
                Constraint::Fill(1),
            ]));

        let census = &self.context_bundle.census;
        let t = self.theme;
        let [label, detail, activity] =
            instructions_area.layout(&Layout::vertical([Constraint::Length(1); 3]));
        frame.render_widget(
            Line::styled(
                if area.width < 34 {
                    "Context"
                } else {
                    "Local instructions"
                },
                t.active_border(),
            ),
            label,
        );
        frame.render_widget(
            Line::styled(
                format!(
                    "{}/{} chars · ~{} tok",
                    census.always_on_chars, census.always_on_max_chars, census.always_on_est_tokens
                ),
                t.muted_style(),
            ),
            detail,
        );
        let usage_label = if self.usage_incomplete {
            "Usage incomplete".to_owned()
        } else if self.token_history.is_empty() {
            "No recorded model usage".to_owned()
        } else {
            format!(
                "Session · {} in · {} out",
                self.ledger.usage.total_prompt_tokens(),
                self.ledger.usage.output_tokens
            )
        };
        frame.render_widget(Line::styled(usage_label, t.muted_style()), activity);
        if !spark_area.is_empty() {
            if self.token_history.iter().any(|v| *v > 0) {
                let (lo, hi) = self
                    .token_history
                    .iter()
                    .fold((u64::MAX, 0), |(lo, hi), v| (lo.min(*v), hi.max(*v)));
                let mut spark = Sparkline::default()
                    .block(Block::default().title("Token activity"))
                    .data(&self.token_history)
                    .style(t.active_border());
                if lo == hi {
                    // All samples equal: auto-scaling would fill every bar.
                    // Pin the scale so a flat series draws a half-height line.
                    spark = spark.max(hi.saturating_mul(2));
                }
                frame.render_widget(spark, spark_area);
            } else {
                frame.render_widget(
                    Line::styled(self.model_label(), t.muted_style()),
                    Rect::new(spark_area.x, spark_area.y + 1, spark_area.width, 1),
                );
            }
        }
        for (label, id, offset) in [
            ("[Edit]", RegionId::EditSource, 6),
            ("[Reload]", RegionId::ReloadSources, 15),
        ] {
            if instructions_area.width > offset + 10 {
                let rect = Rect::new(
                    instructions_area.right() - offset,
                    instructions_area.y,
                    label.width() as u16,
                    1,
                );
                frame.render_widget(
                    Line::styled(label, t.pill_style(t.accent, self.hovered == Some(id))),
                    rect,
                );
                self.hitmap.push(rect, id);
            }
        }
        let wide = table_area.width >= 42;
        let prov_rows = census.provenance.iter().enumerate().map(|(idx, rec)| {
            let mut cells = vec![
                TableCell::from(rec.target_path.as_str()),
                TableCell::from(rec.format.as_str()),
            ];
            if wide {
                cells.push(TableCell::from(crate::words::words(&rec.component)));
            }
            Row::new(cells).bg(if idx % 2 == 0 { t.canvas } else { t.surface_bg })
        });
        let (header, widths) = if wide {
            (
                vec!["Target", "Source", "Component"],
                vec![
                    Constraint::Fill(1),
                    Constraint::Length(8),
                    Constraint::Length(13),
                ],
            )
        } else {
            (
                vec!["Target", "Source"],
                vec![Constraint::Fill(1), Constraint::Length(8)],
            )
        };
        let prov_table = Table::new(prov_rows, widths)
            .header(Row::new(header).fg(t.secondary).bold())
            .row_highlight_style(Style::new().fg(t.on_accent()).bg(t.accent).bold());
        frame.render_stateful_widget(prov_table, table_area, &mut self.provenance_state);
        let inner_t = table_area;
        let start_row = self.provenance_state.offset();
        for i in 0..census.provenance.len().saturating_sub(start_row) {
            let y = inner_t.y + 1 + (i as u16); // +1 skips table header row
            if y >= inner_t.bottom() {
                break;
            }
            self.hitmap.push(
                Rect::new(inner_t.x, y, inner_t.width, 1),
                RegionId::ProvenanceRow(start_row + i),
            );
        }

        let preview_content = self
            .provenance_state
            .selected()
            .and_then(|idx| census.provenance.get(idx))
            .and_then(|rec| self.harness_tree.get(&rec.target_path))
            .unwrap_or("(select a provenance row to inspect compiled file content)");
        let title = self
            .provenance_state
            .selected()
            .and_then(|i| census.provenance.get(i))
            .map_or_else(
                || " Compiled preview ".into(),
                |r| format!(" {} · compiled ", r.source_path),
            );
        let lines = cell_rows(
            preview_content,
            usize::from(preview_area.width.saturating_sub(2)),
        )
        .map(|text| Line::raw(cells::expand(text).into_owned()))
        .collect();
        self.code_view(frame, preview_area, &title, lines);
    }

    fn render_diffs_tab(&mut self, frame: &mut Frame<'_>, area: Rect) {
        if area.height < 5 {
            return;
        }
        let count = self.diffs.len();
        let visible = usize::from((area.height / 3).clamp(1, 9)).min(count);
        let [bar_area, history, body_area] = area.layout(&Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(visible as u16),
            Constraint::Fill(1),
        ]));

        let selected_path = self
            .diffs
            .get(self.selected_diff)
            .and_then(DiffRecord::path)
            .filter(|path| {
                !self
                    .diffs
                    .iter()
                    .skip(self.selected_diff + 1)
                    .any(|d| d.path() == Some(*path))
            })
            .map(str::to_owned);
        let rewind_lbl = selected_path.as_deref().map_or_else(String::new, |path| {
            let name = path.rsplit('/').next().unwrap_or(path);
            format!("[↺ Undo edit to {}]", cell_prefix(name, 24))
        });
        let rw = rewind_lbl.width() as u16;
        if rw > 0 && bar_area.width > rw + 2 {
            let rw_rect = Rect::new(bar_area.right() - rw, bar_area.y, rw, 1);
            let is_hov = self.hovered == Some(RegionId::DiffRewindButton);
            frame.render_widget(
                Line::styled(
                    rewind_lbl.as_str(),
                    self.theme.pill_style(self.theme.warn, is_hov),
                ),
                rw_rect,
            );
            self.hitmap.push(rw_rect, RegionId::DiffRewindButton);
        }

        if count > 0 {
            let sel = self.selected_diff.min(count - 1);
            let first = sel.saturating_sub(visible / 2).min(count - visible);
            let label = format!("← {}/{} →", sel + 1, count);
            let width = label.width() as u16;
            if width + rw < bar_area.width || rw + 2 >= bar_area.width && width <= bar_area.width {
                if sel > 0 {
                    self.hitmap.push(
                        Rect::new(bar_area.x, bar_area.y, 2, 1),
                        RegionId::DiffSelect(sel - 1),
                    );
                }
                if sel + 1 < count {
                    self.hitmap.push(
                        Rect::new(bar_area.x + width - 2, bar_area.y, 2, 1),
                        RegionId::DiffSelect(sel + 1),
                    );
                }
            }
            frame.render_widget(
                Line::styled(label, self.theme.active_border()),
                Rect::new(
                    bar_area.x,
                    bar_area.y,
                    bar_area
                        .width
                        .saturating_sub(if rw + 2 < bar_area.width { rw + 1 } else { 0 }),
                    1,
                ),
            );
            for (y, i) in (history.y..history.bottom()).zip((first..first + visible).rev()) {
                let d = &self.diffs[i];
                let id = RegionId::DiffSelect(i);
                let style = if i == sel {
                    self.theme.highlight_style()
                } else if self.hovered == Some(id) {
                    self.theme.active_border()
                } else {
                    self.theme.muted_style()
                };
                let r = Rect::new(history.x, y, history.width, 1);
                let text = format!(
                    "{} #{}  {}",
                    if i == sel { "▸" } else { " " },
                    i + 1,
                    d.path().unwrap_or(&d.label)
                );
                frame.render_widget(Line::styled(text, style), r);
                self.hitmap.push(r, id);
            }
        }

        if let Some(rec) = self.diffs.get(self.selected_diff) {
            let block = Block::bordered().title(format!(" Diff: {} ", rec.label));
            let inner = block.inner(body_area);
            let content = Rect::new(
                inner.x,
                inner.y,
                inner.width.saturating_sub(1),
                inner.height,
            );
            let mut styled = Vec::new();
            for line in rec.unified.lines() {
                let style = if line.starts_with('+') && !line.starts_with("+++") {
                    Style::new().fg(self.theme.ok)
                } else if line.starts_with('-') && !line.starts_with("---") {
                    Style::new().fg(self.theme.danger)
                } else if line.starts_with("@@") {
                    Style::new().fg(self.theme.accent).bold()
                } else {
                    Style::new()
                };
                styled.extend(
                    cell_rows(line, usize::from(content.width))
                        .map(|row| Line::styled(cells::expand(row), style)),
                );
            }
            let total_lines = styled.len();
            frame.render_widget(block, body_area);
            let max_scroll = total_lines.saturating_sub(usize::from(inner.height.max(1)));
            self.inspector_scroll = self.inspector_scroll.min(max_scroll);

            frame.render_widget(
                visible_rows(styled, self.inspector_scroll, content.height),
                content,
            );
            if total_lines > usize::from(inner.height) && inner.width > 2 && inner.height > 0 {
                let sb_area = Rect::new(inner.right().saturating_sub(1), inner.y, 1, inner.height);
                self.track(frame, sb_area, Track::Inspector, max_scroll);
            }
        } else {
            frame.render_widget(
                Paragraph::new("No changes yet. File snapshots and swarm patches appear here.")
                    .block(Block::bordered().title(" Diffs "))
                    .wrap(Wrap { trim: true }),
                body_area,
            );
        }
    }

    fn render_policy_tab(&mut self, frame: &mut Frame<'_>, area: Rect) {
        if area.height < 7 {
            return;
        }
        let btn_row = 2 + u16::from(self.policy_snapshot.enterprise_locked);
        let base = btn_row + 3;
        let available = area.height.saturating_sub(base + 4).min(5);
        let cache_note = if !self.policy_snapshot.repo_trusted {
            Some("Trust may allow writes to shared toolchain caches.".to_owned())
        } else if self.policy_snapshot.auto_presets.is_empty() {
            None
        } else {
            Some(format!(
                "Auto-selected sandbox presets: {}",
                self.policy_snapshot.auto_presets.join(", ")
            ))
        };
        let notes = self
            .policy_snapshot
            .trust_note
            .as_deref()
            .into_iter()
            .chain(cache_note.as_deref())
            .flat_map(|text| cell_rows(text, usize::from(area.width.saturating_sub(2))))
            .take(usize::from(available))
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let summary_h = base + notes.len() as u16;
        let grants_h = u16::try_from(self.grants.len().clamp(1, 4) + 2)
            .unwrap_or(6)
            .min(area.height.saturating_sub(summary_h + 4));
        let [summary_area, grants_area, audits_area] = area.layout(&Layout::vertical([
            Constraint::Length(summary_h),
            Constraint::Length(grants_h),
            Constraint::Fill(1),
        ]));
        self.render_grants(frame, grants_area);

        let snap = &self.policy_snapshot;
        let trust_btn = if area.width < 38 {
            if snap.repo_trusted {
                "[Trusted · revoke]"
            } else {
                "[Untrusted · trust]"
            }
        } else if snap.repo_trusted {
            "[Trust: TRUSTED (click to revoke)]"
        } else {
            "[Trust: UNTRUSTED (click to trust)]"
        };
        let mut summary_lines = vec![
            Line::from(vec![
                Span::styled("Sandbox: ", self.theme.muted_style()),
                Span::styled(
                    &snap.sandbox_label,
                    Style::new().fg(self.theme.accent).bold(),
                ),
            ]),
            Line::from(vec![
                Span::styled(
                    if snap.tainted {
                        "Tainted".into()
                    } else {
                        crate::words::sentence(&crate::words::words(&snap.trust_level))
                    },
                    Style::new().fg(if snap.tainted {
                        self.theme.warn
                    } else {
                        self.theme.text
                    }),
                ),
                Span::raw(format!(
                    " · {} rules · {} hidden",
                    snap.total_policies, snap.redactions
                )),
            ]),
        ];
        if snap.enterprise_locked {
            summary_lines.push(Line::from(vec![
                Span::styled("Policy Lock: ", self.theme.muted_style()),
                Span::styled(
                    "Enterprise: LOCKED",
                    Style::new().fg(self.theme.accent).bold(),
                ),
            ]));
        }
        summary_lines.push(Line::raw(""));
        summary_lines.extend(
            notes
                .into_iter()
                .map(|line| Line::styled(line, self.theme.muted_style())),
        );
        frame.render_widget(
            Paragraph::new(summary_lines).block(Block::bordered().title(" Security ")),
            summary_area,
        );

        let inner_s = summary_area.inner(ratatui::layout::Margin::new(1, 1));
        if inner_s.height > btn_row {
            let tw = (trust_btn.width() as u16).min(inner_s.width);
            let btn_rect = Rect::new(inner_s.x, inner_s.y + btn_row, tw, 1);
            let is_hov = self.hovered == Some(RegionId::ToggleTrustButton);
            let col = if snap.repo_trusted {
                self.theme.ok
            } else {
                self.theme.warn
            };
            frame.render_widget(
                Line::styled(trust_btn, self.theme.pill_style(col, is_hov)),
                btn_rect,
            );
            self.hitmap.push(btn_rect, RegionId::ToggleTrustButton);
        }

        let rows: Vec<Row<'_>> = snap
            .recent_audits
            .iter()
            .rev()
            .map(|a| {
                let (badge, tone) = audit_badge(a.effect, a.settled);
                let col = match tone {
                    AuditTone::Good => self.theme.ok,
                    AuditTone::Open => self.theme.warn,
                    AuditTone::Bad => self.theme.danger,
                };
                Row::new([
                    TableCell::from(Span::styled(badge, Style::new().fg(col).bold())),
                    TableCell::from(a.tool_name.as_str()),
                    TableCell::from(a.target.as_str()),
                    TableCell::from(format!("{}µs", a.eval_micros)),
                ])
            })
            .collect();

        let total_audits = rows.len();
        if total_audits == 0 {
            frame.render_widget(
                Paragraph::new("No decisions yet. Select a call here to see which rules applied.")
                    .style(self.theme.muted_style())
                    .wrap(Wrap { trim: true })
                    .block(Block::bordered().title(" Recent policy decisions ")),
                audits_area,
            );
            return;
        }
        let inner_a = audits_area.inner(ratatui::layout::Margin::new(1, 1));
        let vis_rows = usize::from(inner_a.height.saturating_sub(1)).max(1);
        let max_scroll = total_audits.saturating_sub(vis_rows);
        self.inspector_scroll = self.inspector_scroll.min(max_scroll);
        *self.policy_audit_state.offset_mut() = self.inspector_scroll;

        let table = Table::new(
            rows,
            [
                Constraint::Length(9),
                Constraint::Length(11),
                Constraint::Fill(1),
                Constraint::Length(if audits_area.width >= 46 { 8 } else { 0 }),
            ],
        )
        .header(Row::new(["Verdict", "Tool", "Target", "Time"]).bold())
        .block(
            Block::bordered()
                .title(format!(" Recent policy decisions · {total_audits} "))
                .title_bottom(" ASK: waiting · STANDING: earlier approval "),
        );
        frame.render_stateful_widget(table, audits_area, &mut self.policy_audit_state);
        for (y, i) in (inner_a.y + 1..inner_a.bottom()).zip(self.inspector_scroll..total_audits) {
            self.hitmap.push(
                Rect::new(inner_a.x, y, inner_a.width, 1),
                RegionId::AuditRow(i),
            );
        }
        if total_audits > vis_rows && inner_a.width > 2 && inner_a.height > 1 {
            let sb_area = Rect::new(
                inner_a.right().saturating_sub(1),
                inner_a.y + 1,
                1,
                inner_a.height.saturating_sub(1),
            );
            self.track(frame, sb_area, Track::Inspector, max_scroll);
        }
    }

    /// The standing approvals, each with a `[revoke]` button.
    fn render_grants(&mut self, frame: &mut Frame<'_>, area: Rect) {
        if area.height < 3 {
            return;
        }
        let block =
            Block::bordered().title(format!(" Standing approvals · {} ", self.grants.len()));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if self.grants.is_empty() {
            frame.render_widget(
                Paragraph::new("No standing approvals.")
                    .style(self.theme.muted_style())
                    .wrap(Wrap { trim: true }),
                inner,
            );
            return;
        }
        self.grant_offset = self
            .grant_offset
            .min(self.grants.len().saturating_sub(usize::from(inner.height)));
        let button = "[revoke]";
        let bw = button.width() as u16;
        for (idx, grant) in self
            .grants
            .iter()
            .enumerate()
            .skip(self.grant_offset)
            .take(usize::from(inner.height))
        {
            let y = inner.y + (idx - self.grant_offset) as u16;
            self.hitmap.push(
                Rect::new(inner.x, y, inner.width, 1),
                RegionId::GrantRow(idx),
            );
            let text = format!("{}. Allows {}", idx + 1, grant_text(grant));
            let text_w = usize::from(inner.width.saturating_sub(bw + 1));
            frame.render_widget(
                Line::raw(cell_prefix(&text, text_w).to_owned()),
                Rect::new(inner.x, y, inner.width, 1),
            );
            if inner.width > bw {
                let rect = Rect::new(inner.right() - bw, y, bw, 1);
                let hov = self.hovered == Some(RegionId::RevokeGrant(idx));
                frame.render_widget(
                    Line::styled(button, self.theme.pill_style(self.theme.danger, hov)),
                    rect,
                );
                self.hitmap.push(rect, RegionId::RevokeGrant(idx));
            }
        }
    }

    fn render_events_tab(&mut self, frame: &mut Frame<'_>, area: Rect) {
        if area.height < 6 {
            return;
        }
        let [bar_area, list_area, detail_area] = area.layout(&Layout::vertical([
            Constraint::Length(1),
            Constraint::Percentage(45),
            Constraint::Fill(1),
        ]));

        let fork_label = self.events.get(self.selected_event).map_or_else(
            || "[⑂ Fork]".to_owned(),
            |ev| format!("[⑂ Fork @#{}]", ev.seq),
        );
        let fw = fork_label.width() as u16;
        if bar_area.width >= fw {
            let fork_rect = Rect::new(bar_area.right() - fw, bar_area.y, fw, 1);
            let is_hov = self.hovered == Some(RegionId::ForkAtEventButton);
            frame.render_widget(
                Line::styled(
                    fork_label,
                    self.theme.pill_style(self.theme.secondary, is_hov),
                ),
                fork_rect,
            );
            self.hitmap.push(fork_rect, RegionId::ForkAtEventButton);
        }
        let label_w = bar_area.width.saturating_sub(fw + 1);
        if label_w > 4 {
            frame.render_widget(
                Line::styled(
                    if self.events_total > self.events.len() {
                        format!(
                            " last {} of {} persisted events",
                            self.events.len(),
                            self.events_total
                        )
                    } else {
                        format!(" {} persisted events", self.events.len())
                    },
                    self.theme.muted_style(),
                ),
                Rect::new(bar_area.x, bar_area.y, label_w, 1),
            );
        }

        // Build only the rows that fit. The window follows the selection and otherwise stays
        // where it is, so the cost of a frame does not depend on how many events exist.
        let rows_visible = usize::from(list_area.height.saturating_sub(2)).max(1);
        let selected = self.selected_event.min(self.events.len().saturating_sub(1));
        let mut first = self.events_list_state.offset().min(self.events.len());
        if selected < first {
            first = selected;
        } else if selected >= first + rows_visible {
            first = selected + 1 - rows_visible;
        }
        let last = (first + rows_visible).min(self.events.len());
        let items: Vec<ListItem<'_>> = self.events[first..last]
            .iter()
            .enumerate()
            .map(|(row, ev)| {
                let i = first + row;
                let st = if i == self.selected_event {
                    self.theme.highlight_style()
                } else if self.hovered == Some(RegionId::EventRow(i)) {
                    Style::new().fg(self.theme.hover)
                } else {
                    Style::new().fg(self.theme.text)
                };
                ListItem::new(Line::styled(
                    format!("#{:>04}  {}", ev.seq, ev.kind_name),
                    st,
                ))
            })
            .collect();
        // The list shows exactly the slice above, so its own offset stays at zero.
        self.events_list_state = ListState::default()
            .with_selected((!self.events.is_empty()).then(|| selected.saturating_sub(first)));
        frame.render_stateful_widget(
            List::new(items).block(Block::bordered().title(" Event Log (click row) ")),
            list_area,
            &mut self.events_list_state,
        );
        // `ListState` offset is reused as the first row of the slice for the next frame.
        *self.events_list_state.offset_mut() = first;

        let inner_l = list_area.inner(ratatui::layout::Margin::new(1, 1));
        for i in 0..last - first {
            let y = inner_l.y + (i as u16);
            if y >= inner_l.bottom() {
                break;
            }
            self.hitmap.push(
                Rect::new(inner_l.x, y, inner_l.width, 1),
                RegionId::EventRow(first + i),
            );
        }

        let detail_seq = self.events.get(self.selected_event).map(|e| e.seq);
        if self.event_detail.as_ref().map(|(seq, _)| *seq) != detail_seq {
            self.event_detail = self
                .events
                .get(self.selected_event)
                .map(|e| (e.seq, e.pretty_json()));
        }
        let detail = self
            .event_detail
            .as_ref()
            .map_or("Select an event to inspect its payload.", |(_, json)| {
                json.as_str()
            });
        frame.render_widget(
            Paragraph::new(detail)
                .block(Block::bordered().title(" Payload "))
                .wrap(Wrap { trim: false }),
            detail_area,
        );
    }

    fn render_code_intel_tab(&mut self, frame: &mut Frame<'_>, area: Rect) {
        if area.height < 6 {
            return;
        }
        let map_rows = u16::try_from(self.repo_map.ranked_files.len())
            .unwrap_or(u16::MAX)
            .saturating_add(3)
            .min((u32::from(area.height) * 45 / 100) as u16);
        let [bar_area, map_area, detail_area] = area.layout(&Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(map_rows),
            Constraint::Fill(1),
        ]));

        let map_btn = "[↻ Map]";
        let diag_btn = "[⚑ Diag]";
        let mut bx = bar_area.right();
        let mut btn_width = 0u16;
        for (lbl, reg, col) in [
            (diag_btn, RegionId::RunDiagnosticsButton, self.theme.warn),
            (map_btn, RegionId::RefreshRepoMapButton, self.theme.accent),
        ] {
            let w = lbl.width() as u16;
            if bx < bar_area.x + w + 1 {
                break;
            }
            let r = Rect::new(bx - w, bar_area.y, w, 1);
            let is_hov = self.hovered == Some(reg);
            frame.render_widget(Line::styled(lbl, self.theme.pill_style(col, is_hov)), r);
            self.hitmap.push(r, reg);
            bx = bx.saturating_sub(w + 1);
            btn_width = btn_width.saturating_add(w + 1);
        }

        let summary_w = bar_area.width.saturating_sub(btn_width);
        if summary_w > 4 {
            let summary_line = format!(
                " {}f/{}sym │ {} MCP │ {} diag",
                self.repo_map.files_indexed,
                self.repo_map.total_symbols,
                self.mcp_snapshot.servers.len(),
                self.diagnostics.len(),
            );
            frame.render_widget(
                Line::styled(summary_line, self.theme.muted_style()),
                Rect::new(bar_area.x, bar_area.y, summary_w, 1),
            );
        }

        let rows: Vec<Row<'_>> = self
            .repo_map
            .ranked_files
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let st = if self.hovered == Some(RegionId::RepoMapRow(i)) {
                    Style::new().fg(self.theme.hover)
                } else {
                    Style::new().fg(self.theme.text)
                };
                Row::new([
                    TableCell::from(f.path.as_str()),
                    TableCell::from(f.language.as_str()),
                    TableCell::from(format!("{:.3}", f.rank)),
                    TableCell::from(f.symbols.len().to_string()),
                ])
                .style(st)
            })
            .collect();

        if self.repo_map.ranked_files.is_empty() {
            self.repo_map_state.select(None);
        } else {
            self.repo_map_state.select(Some(
                self.selected_map_file
                    .min(self.repo_map.ranked_files.len().saturating_sub(1)),
            ));
        }

        let table = Table::new(
            rows,
            [
                Constraint::Fill(1),
                Constraint::Length(10),
                Constraint::Length(6),
                Constraint::Length(5),
            ],
        )
        .header(Row::new(["File", "Lang", "Rank", "Syms"]).bold())
        .row_highlight_style(self.theme.highlight_style())
        .block(Block::bordered().title(" PageRank Repo-Map (click row) "));
        frame.render_stateful_widget(table, map_area, &mut self.repo_map_state);

        let inner_t = map_area.inner(ratatui::layout::Margin::new(1, 1));
        if inner_t.height > 1 {
            let body_y = inner_t.y + 1;
            let off = self.repo_map_state.offset();
            for row_idx in 0..self.repo_map.ranked_files.len().saturating_sub(off) {
                let ry = body_y + (row_idx as u16);
                if ry >= inner_t.bottom() {
                    break;
                }
                self.hitmap.push(
                    Rect::new(inner_t.x, ry, inner_t.width, 1),
                    RegionId::RepoMapRow(off + row_idx),
                );
            }
        }

        let mut detail_lines = Vec::new();
        let width = usize::from(detail_area.width.saturating_sub(2)).max(1);
        let add = |rows: &mut Vec<Line<'static>>, text: &str, style: Style| {
            rows.extend(
                cell_rows(text, width)
                    .map(|row| Line::styled(cells::expand(row).into_owned(), style)),
            );
        };
        if let Some(file) = self.repo_map.ranked_files.get(self.selected_map_file) {
            add(
                &mut detail_lines,
                &format!("Symbols in {} ({}):", file.path, file.symbols.len()),
                Style::new().fg(self.theme.accent).bold(),
            );
            if file.symbols.is_empty() {
                add(
                    &mut detail_lines,
                    "  (no top-level symbols)",
                    self.theme.muted_style(),
                );
            }
            let digits = file
                .symbols
                .iter()
                .map(|s| s.line)
                .max()
                .unwrap_or(1)
                .to_string()
                .len();
            for sym in &file.symbols {
                let gutter = format!("L{:>digits$} │ ", sym.line);
                let indent = gutter.width().min(width.saturating_sub(1));
                let signature = cells::expand(&sym.signature);
                for (i, row) in cell_rows(&signature, width - indent).enumerate() {
                    let lead = if i == 0 {
                        gutter.clone()
                    } else {
                        format!("{:>indent$}", "┊ ")
                    };
                    let mut line = Line::from(Span::styled(lead, self.theme.muted_style()));
                    if let Some((left, right)) = row.split_once(&sym.name) {
                        line.push_span(left.to_owned());
                        line.push_span(Span::styled(
                            sym.name.clone(),
                            Style::new().fg(self.theme.secondary).bold(),
                        ));
                        line.push_span(right.to_owned());
                    } else {
                        line.push_span(row.to_owned());
                    }
                    detail_lines.push(line);
                }
            }
        } else {
            add(
                &mut detail_lines,
                "No source files indexed yet. Click [↻ Map] to scan.",
                self.theme.muted_style(),
            );
        }
        detail_lines.push(Line::default());
        add(
            &mut detail_lines,
            &format!(
                "MCP Pack Router: {} servers ({} connected, {} tools)",
                self.mcp_snapshot.servers.len(),
                self.mcp_snapshot.connected_count,
                self.mcp_snapshot.total_tools
            ),
            Style::new().fg(self.theme.secondary).bold(),
        );
        for srv in &self.mcp_snapshot.servers {
            let status = if !srv.trusted {
                "blocked (untrusted)"
            } else if srv.connected {
                "connected"
            } else if !srv.enabled {
                "disabled"
            } else {
                "standby (lazy)"
            };
            add(
                &mut detail_lines,
                &format!("  {} [{}] — {} tools", srv.name, status, srv.tool_count),
                Style::new(),
            );
        }

        if !self.diagnostics.is_empty() {
            detail_lines.push(Line::raw(""));
            add(
                &mut detail_lines,
                &format!("Compiler Diagnostics ({}):", self.diagnostics.len()),
                Style::new().fg(self.theme.warn).bold(),
            );
            for d in &self.diagnostics {
                let (tag, col) = match d.severity {
                    DiagnosticSeverity::Error => ("ERR", self.theme.danger),
                    DiagnosticSeverity::Warning => ("WARN", self.theme.warn),
                    DiagnosticSeverity::Note => ("NOTE", self.theme.muted),
                };
                add(
                    &mut detail_lines,
                    &format!("  [{tag}] {}:{} {}", d.file, d.line, d.message),
                    Style::new().fg(col),
                );
            }
        }
        self.code_view(
            frame,
            detail_area,
            " Symbols, MCP & Diagnostics ",
            detail_lines,
        );
    }

    fn render_swarm_tab(&mut self, frame: &mut Frame<'_>, area: Rect) {
        if area.height < 8 {
            return;
        }
        if self.diagrams.open {
            self.render_diagrams(frame, area);
            return;
        }
        if let Some(id) = self.workers.selected {
            self.render_worker(frame, area, id);
            return;
        }
        let area = if self.swarm_dag.is_none()
            || (!self.workers.rows.is_empty() && area.height >= 15)
        {
            let height = if self.swarm_dag.is_none() {
                area.height.saturating_sub(2)
            } else {
                7
            };
            let [controls, workers] = area.layout(&Layout::vertical([
                Constraint::Fill(1),
                Constraint::Length(height),
            ]));
            if self.has_team() && self.workers.error.is_none() {
                self.render_team(frame, workers);
            } else {
                let rows = if let Some(err) = &self.workers.error {
                    vec![err.clone()]
                } else if self.workers.rows.is_empty() {
                    vec![
                        "No delegated workers in this chat yet.".to_owned(),
                        "Your assistant manages workers here.".to_owned(),
                    ]
                } else {
                    self.hitmap.push(workers, RegionId::WorkerBoard);
                    let max = self
                        .workers
                        .rows
                        .len()
                        .saturating_sub(usize::from(workers.height.saturating_sub(2)));
                    self.workers.offset = self.workers.offset.min(max);
                    let mut rows = Vec::new();
                    for (y, (id, label, _)) in (workers.y + 1..workers.bottom().saturating_sub(1))
                        .zip(self.workers.rows.iter().skip(self.workers.offset))
                    {
                        self.hitmap.push(
                            Rect::new(workers.x, y, workers.width, 1),
                            RegionId::InspectWorker(*id),
                        );
                        rows.push(format!("↗ {label}"));
                    }
                    rows
                };
                frame.render_widget(
                    List::new(rows)
                        .block(Block::bordered().title(" Chat workers · recent activity ")),
                    workers,
                );
                let max = self
                    .workers
                    .rows
                    .len()
                    .saturating_sub(usize::from(workers.height.saturating_sub(2)));
                if max > 0
                    && workers.width > 1
                    && workers.height > 2
                    && self.workers.error.is_none()
                {
                    self.track(
                        frame,
                        Rect::new(workers.right() - 1, workers.y + 1, 1, workers.height - 2),
                        Track::Team,
                        max,
                    );
                }
            }
            controls
        } else {
            area
        };
        let [bar_area, gauge_area, table_area, detail_area] = area.layout(&Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(3),
            Constraint::Percentage(42),
            Constraint::Fill(1),
        ]));

        let run_lbl = "[Manual…]";
        let mermaid_lbl = "[⑂ Mermaid]";
        let mut bx = bar_area.right();
        let mut btn_w = 0u16;
        for (lbl, reg, col) in [
            (
                mermaid_lbl,
                RegionId::ExportSwarmMermaidButton,
                self.theme.secondary,
            ),
            ("[Manage]", RegionId::Manage, self.theme.accent),
            (run_lbl, RegionId::ManualSwarm, self.theme.muted),
        ] {
            let w = lbl.width() as u16;
            if bx < bar_area.x + w + 1 {
                break;
            }
            let r = Rect::new(bx - w, bar_area.y, w, 1);
            let is_hov = self.hovered == Some(reg);
            frame.render_widget(Line::styled(lbl, self.theme.pill_style(col, is_hov)), r);
            self.hitmap.push(r, reg);
            bx = bx.saturating_sub(w + 1);
            btn_w = btn_w.saturating_add(w + 1);
        }

        if self.swarm_dag.is_none() {
            return;
        }
        let (done, running, halted, total, pct, title_txt) = if let Some(dag) = &self.swarm_dag {
            let (d, r, h, t) = dag.progress();
            (d, r, h, t, dag.progress_pct(), dag.title.as_str())
        } else {
            (0, 0, 0, 0, 0, "No workflow running")
        };

        let left_w = bar_area.width.saturating_sub(btn_w);
        if left_w > 4 {
            frame.render_widget(
                Line::styled(format!(" {title_txt}"), self.theme.muted_style()),
                Rect::new(bar_area.x, bar_area.y, left_w, 1),
            );
        }

        let gauge = Gauge::default()
            .block(Block::bordered().title(" Workflow progress "))
            .gauge_style(Style::new().fg(if halted > 0 {
                self.theme.warn
            } else {
                self.theme.ok
            }))
            .percent(pct)
            .label(format!(
                "{done}/{total} done │ {running} running │ {halted} halted"
            ));
        frame.render_widget(gauge, gauge_area);

        let rows: Vec<Row<'_>> = self.swarm_dag.as_ref().map_or_else(Vec::new, |dag| {
            dag.nodes
                .iter()
                .enumerate()
                .map(|(i, n)| {
                    let st_col = match n.status {
                        NodeStatus::Pending => self.theme.muted,
                        NodeStatus::Running => self.theme.accent,
                        NodeStatus::Completed => self.theme.ok,
                        NodeStatus::Failed => self.theme.danger,
                        NodeStatus::Blocked | NodeStatus::Cancelled => self.theme.warn,
                    };
                    let deps = if n.depends_on.is_empty() {
                        "—".to_owned()
                    } else {
                        n.depends_on
                            .iter()
                            .map(|id| {
                                dag.nodes
                                    .iter()
                                    .find(|n| n.id == *id)
                                    .map_or(id.as_str(), |n| n.title.as_str())
                            })
                            .collect::<Vec<_>>()
                            .join(", ")
                    };
                    let row_st = if self.hovered == Some(RegionId::SwarmNodeRow(i)) {
                        Style::new().fg(self.theme.hover)
                    } else {
                        Style::new().fg(self.theme.text)
                    };
                    Row::new([
                        TableCell::from(n.title.as_str()),
                        TableCell::from(n.role.label()),
                        TableCell::from(Span::styled(
                            format!("{} {}", n.status.icon(), n.status.label()),
                            Style::new().fg(st_col).bold(),
                        )),
                        TableCell::from(deps),
                    ])
                    .style(row_st)
                })
                .collect()
        });

        let node_count = self.swarm_dag.as_ref().map_or(0, |d| d.nodes.len());
        if node_count > 0 {
            self.swarm_table_state
                .select(Some(self.selected_swarm_node.min(node_count - 1)));
        } else {
            self.swarm_table_state.select(None);
        }
        let table = Table::new(
            rows,
            [
                Constraint::Length(13),
                Constraint::Length(11),
                Constraint::Length(10),
                Constraint::Fill(1),
            ],
        )
        .header(Row::new(["Node", "Role", "State", "Deps"]).bold())
        .row_highlight_style(self.theme.highlight_style())
        .block(Block::bordered().title(" Spec Nodes (click row) "));
        frame.render_stateful_widget(table, table_area, &mut self.swarm_table_state);

        let inner_t = table_area.inner(ratatui::layout::Margin::new(1, 1));
        if inner_t.height > 1 && node_count > 0 {
            let body_y = inner_t.y + 1;
            let off = self.swarm_table_state.offset();
            for row_idx in 0..node_count.saturating_sub(off) {
                let ry = body_y + (row_idx as u16);
                if ry >= inner_t.bottom() {
                    break;
                }
                self.hitmap.push(
                    Rect::new(inner_t.x, ry, inner_t.width, 1),
                    RegionId::SwarmNodeRow(off + row_idx),
                );
            }
        }

        let detail = self
            .swarm_dag
            .as_ref()
            .and_then(|d| d.nodes.get(self.selected_swarm_node))
            .map_or_else(
                || "Select a task to inspect its details.".to_owned(),
                |n| {
                    let dur = n
                        .duration_ms
                        .map_or_else(|| "—".into(), |ms| format!("{ms}ms"));
                    let body = n
                        .error
                        .as_deref()
                        .or(n.output_summary.as_deref())
                        .unwrap_or("(awaiting execution)");
                    format!(
                        "{} [{}] ({dur})\nPrompt: {}\n\nOutput:\n{body}",
                        n.title,
                        n.role.label(),
                        n.prompt
                    )
                },
            );
        frame.render_widget(
            Paragraph::new(detail)
                .block(Block::bordered().title(" Node Detail "))
                .wrap(Wrap { trim: false }),
            detail_area,
        );
    }

    fn render_shell_drawer(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let block = Block::bordered()
            .title(" Sandboxed Console (Ctrl+T • /shell <cmd>) ")
            .merge_borders(MergeStrategy::Exact)
            .border_style(Style::new().fg(self.theme.warn));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.height == 0 || inner.width < 12 {
            return;
        }

        let visible_rows = usize::from(inner.height);
        self.hitmap.push(inner, RegionId::ShellOutput);
        let max = self.shell_history.len().saturating_sub(visible_rows);
        self.shell_scroll = self.shell_scroll.min(max);
        let skip = max - self.shell_scroll;
        let lines: Vec<Line<'_>> = self.shell_history[skip..]
            .iter()
            .map(|s| {
                let st = if s.starts_with('$') {
                    Style::new().fg(self.theme.accent).bold()
                } else {
                    Style::new().fg(self.theme.text)
                };
                Line::styled(s.as_str(), st)
            })
            .collect();
        frame.render_widget(Paragraph::new(Text::from(lines)), inner);

        let clear_lbl = "[Clear]";
        let close_lbl = "[× Hide]";
        let mut bx = inner.right();
        for (lbl, reg, col) in [
            (close_lbl, RegionId::ShellDrawerClose, self.theme.danger),
            (clear_lbl, RegionId::ShellDrawerClear, self.theme.muted),
        ] {
            let w = lbl.width() as u16;
            if bx < inner.x + w + 1 {
                break;
            }
            let r = Rect::new(bx - w, area.y, w, 1);
            self.button(frame, r, lbl, reg, col);
            bx = bx.saturating_sub(w + 1);
        }
    }

    fn render_composer_pane(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        block: Block<'_>,
        active: bool,
    ) {
        let title = if self.is_busy {
            format!(
                " Composer ({} running — Enter queues a message, Esc stops) ",
                SPINNER[self.spinner_tick % SPINNER.len()]
            )
        } else if area.width >= 51 {
            " Prompt   / commands   ⇧Enter newline ".into()
        } else {
            " Prompt   / commands ".into()
        };
        let block = if let Some((_, question)) = &self.held_prompt {
            // A prompt is waiting for the user to stop typing. Say so where they are looking.
            let label = format!(
                " ⚠ {} waiting — press Tab to review ",
                if question.is_some() {
                    "Question"
                } else {
                    "Approval"
                }
            );
            let width = label.width() as u16;
            if area.width > 2 {
                self.hitmap.push(
                    Rect::new(area.x + 1, area.y, width.min(area.width - 2), 1),
                    RegionId::HeldPrompt,
                );
            }
            block.title(Line::styled(
                label,
                Style::new()
                    .fg(self.theme.on_accent())
                    .bg(self.theme.warn)
                    .bold(),
            ))
        } else {
            block.title(title)
        };
        let inner = block.inner(area);
        frame.render_widget(block, area);

        if inner.height == 0 || inner.width == 0 {
            return;
        }
        self.composer_text_width = inner.width;
        let [text_area, action_bar] = if inner.height >= 2 {
            inner.layout(&Layout::vertical([
                Constraint::Fill(1),
                Constraint::Length(1),
            ]))
        } else {
            [inner, Rect::default()]
        };

        self.hitmap.push(text_area, RegionId::InputText);
        let (cur_row, _) = self.composer_visual_cursor(text_area.width);
        let scroll_y = cur_row.saturating_sub(text_area.height.saturating_sub(1));
        frame.render_widget(
            Paragraph::new(Text::from(
                cell_rows(&self.input, usize::from(text_area.width))
                    .map(|line| Line::raw(cells::expand(line)))
                    .collect::<Vec<_>>(),
            ))
            .scroll((scroll_y, 0)),
            text_area,
        );
        if self.input.is_empty() && text_area.width >= 24 && !self.is_busy {
            frame.render_widget(
                Line::styled("  Ask about this workspace…", self.theme.muted_style()),
                text_area,
            );
        }
        if active
            && self.browser.is_none()
            && self.menu_offset.is_none()
            && !self.palette_open
            && !self.sessions_modal_open
            && !self.inbox_modal_open
            && self.pending_approval.is_none()
        {
            self.place_input_cursor_with_scroll(frame, text_area, scroll_y);
        }

        if action_bar.height == 1 && action_bar.width > 12 {
            let send_lbl = if self.is_busy {
                "[■ Stop]"
            } else {
                "[↵ Send]"
            };
            let clear_lbl = "[+ New chat]";
            let rewind_lbl = "[↺ Rewind]";

            let mut bx = action_bar.right();
            for (lbl, reg, col) in [
                (send_lbl, RegionId::ComposerSendOrCancel, self.theme.accent),
                if self.is_busy {
                    ("[Queue]", RegionId::QueueInput, self.theme.ok)
                } else {
                    (clear_lbl, RegionId::ComposerClear, self.theme.muted)
                },
                (rewind_lbl, RegionId::ComposerRewind, self.theme.warn),
            ] {
                let w = lbl.width() as u16;
                if bx < action_bar.x + w + 1 {
                    break;
                }
                let r = Rect::new(bx - w, action_bar.y, w, 1);
                self.button(frame, r, lbl, reg, col);
                bx = bx.saturating_sub(w + 1);
            }
            if bx.saturating_sub(action_bar.x) >= 9 {
                self.button(
                    frame,
                    Rect::new(action_bar.x, action_bar.y, 9, 1),
                    self.mic_label(),
                    RegionId::Dictate,
                    self.theme.secondary,
                );
            }
            if !self.input.is_empty() && bx.saturating_sub(action_bar.x) >= 22 {
                self.button(
                    frame,
                    Rect::new(action_bar.x + 10, action_bar.y, 12, 1),
                    " Save draft ",
                    RegionId::SaveDraft,
                    self.theme.secondary,
                );
            }
        }
    }

    fn place_input_cursor_with_scroll(&self, frame: &mut Frame<'_>, area: Rect, scroll_y: u16) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let (row, col) = self.composer_visual_cursor(area.width);
        let vis_row = row.saturating_sub(scroll_y);
        let x = area
            .x
            .saturating_add(col)
            .min(area.right().saturating_sub(1));
        let y = area
            .y
            .saturating_add(vis_row)
            .min(area.bottom().saturating_sub(1));
        frame.set_cursor_position(Position::new(x, y));
    }

    fn render_slash_popup(&mut self, frame: &mut Frame<'_>) {
        let matches = self.slash_matches();
        if matches.is_empty() {
            return;
        }
        let (anchor, comp_h) = if self.mode == UiMode::Workspace && self.last_left_area.width > 10 {
            let a = self.last_left_area;
            let ch = self.effective_composer_height(a.height.saturating_sub(4));
            (a, ch)
        } else {
            // Raw inline viewport: status bar (1) + composer (3) sit at the bottom 4 rows.
            (frame.area(), 4)
        };
        let avail_above = anchor.height.saturating_sub(comp_h);
        if avail_above < 3 || anchor.width < 6 {
            return;
        }
        let popup_h = (matches.len() as u16 + 2).min(8).min(avail_above);
        let y = anchor.bottom().saturating_sub(comp_h + popup_h);
        let popup = Rect::new(
            anchor.x + 1,
            y,
            anchor.width.saturating_sub(2).min(56),
            popup_h,
        );

        frame.render_widget(Clear, popup);
        let block = Block::bordered()
            .title(" Slash Commands ")
            .style(Style::new().fg(self.theme.text).bg(self.theme.surface_bg))
            .border_style(self.theme.active_border())
            .shadow(Shadow::custom(dimmed()).offset(Offset::new(2, 1)));
        let inner = block.inner(popup);
        frame.render_widget(block, popup);
        self.hitmap.push(popup, RegionId::Surface);

        let count = matches.len();
        let items: Vec<ListItem<'_>> = matches
            .iter()
            .map(|a| ListItem::new(format!("{:<14} {}", a.slash, a.title)))
            .collect();
        let (list_rect, sb_rect) = if count > usize::from(inner.height) && inner.width > 3 {
            let [l, s] = inner.layout(&Layout::horizontal([
                Constraint::Fill(1),
                Constraint::Length(1),
            ]));
            (l, Some(s))
        } else {
            (inner, None)
        };
        self.slash_list_state
            .select(Some(self.slash_selected.min(count - 1)));
        frame.render_stateful_widget(
            List::new(items).highlight_style(self.theme.highlight_style()),
            list_rect,
            &mut self.slash_list_state,
        );
        let offset = self.slash_list_state.offset();
        for row in 0..usize::from(list_rect.height) {
            let idx = offset + row;
            if idx >= count {
                break;
            }
            self.hitmap.push(
                Rect::new(list_rect.x, list_rect.y + row as u16, list_rect.width, 1),
                RegionId::SlashPopupItem(idx),
            );
        }
        if let Some(sr) = sb_rect {
            self.track(frame, sr, Track::Slash, count.saturating_sub(1));
        }
    }

    /// The status bar's context gauge, and whether the chat is close to compaction. Empty until
    /// the size is known.
    fn context_label(&self) -> (String, bool) {
        if self.context_tokens == 0 {
            return (String::new(), false);
        }
        let used = epicradle_types::compact_tokens(self.context_tokens);
        if self.context_window == 0 {
            return (format!(" context {used}  "), false);
        }
        let pct = self.context_tokens as f64 / self.context_window as f64 * 100.0;
        (
            format!(
                " context {used}/{} · {pct:.0}%  ",
                epicradle_types::compact_tokens(self.context_window)
            ),
            pct >= 75.0,
        )
    }

    fn render_status_bar(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let spinner = if self.is_working() {
            SPINNER[self.spinner_tick % SPINNER.len()]
        } else {
            '●'
        };
        let usage = &self.ledger.usage;
        let mut status = format!(" {spinner} {}{}", self.voice.label(), self.status_line);
        let speech = match (self.voice.settings.tts, self.voice.settings.think_aloud) {
            (true, true) => " TTS final + updates ",
            (true, false) => " TTS final ",
            (false, true) => " TTS updates ",
            (false, false) => " TTS off ",
        };
        if let Some(badge) = self.worker_badge() {
            status.push_str(" · ");
            status.push_str(&badge);
        }
        if !self.window_focused {
            status.push_str(" · unfocused");
        }
        let cost = if self.usage_incomplete || self.token_history.is_empty() {
            String::new()
        } else {
            format!(" ${:.4} ", self.ledger.total_usd)
        };
        let tokens = if self.usage_incomplete {
            " usage incomplete ".to_owned()
        } else if self.token_history.is_empty() {
            String::new()
        } else {
            format!(
                " total ↓ {}  ↑ {}  ·  {:.0}% cache  ",
                usage.total_prompt_tokens(),
                usage.output_tokens,
                usage.cache_hit_ratio() * 100.0
            )
        };
        let (context, context_hot) = self.context_label();
        let keys = if self.mode == UiMode::Raw {
            " ⌃G Workspace  "
        } else if self.focus_chat && self.active_pane != PaneId::Inspector {
            " Alt+0 split  "
        } else {
            " Tab panes  "
        };
        let mut end = area.right();
        frame
            .buffer_mut()
            .set_style(area, Style::new().bg(self.theme.surface_bg));
        let width = speech.width() as u16;
        if area.width >= width + 32 && area.height > 0 {
            end -= width;
            let badge = Rect::new(end, area.y, width, 1);
            frame.render_widget(
                Line::styled(speech, self.theme.pill_style(self.theme.secondary, false)),
                badge,
            );
            self.hitmap.push(badge, RegionId::OpenVoice);
        }
        for (text, style) in [
            (
                context.as_str(),
                if context_hot {
                    Style::new().fg(self.theme.warn)
                } else {
                    self.theme.muted_style()
                },
            ),
            (
                cost.as_str(),
                self.theme.pill_style(self.theme.secondary, false),
            ),
            (tokens.as_str(), self.theme.muted_style()),
            (keys, self.theme.muted_style()),
        ] {
            if text.is_empty() || text.width() + status.width() + 1 > usize::from(end - area.x) {
                continue;
            }
            let w = text.width() as u16;
            end -= w;
            frame.render_widget(
                Line::styled(text, style),
                Rect::new(end, area.y, w, area.height),
            );
        }
        frame.render_widget(
            Line::styled(
                status,
                Style::new().fg(if self.is_busy {
                    self.theme.warn
                } else {
                    self.theme.ok
                }),
            ),
            Rect::new(area.x, area.y, end - area.x, area.height),
        );
    }

    fn render_sessions_overlay(&mut self, frame: &mut Frame<'_>) {
        self.hitmap.push(frame.area(), RegionId::ModalBackdrop);

        let popup = frame.area().centered(
            Constraint::Length(frame.area().width.saturating_sub(4).min(90)),
            Constraint::Length(15),
        );
        let popup = if self.modal_zoom { frame.area() } else { popup };
        frame.render_widget(Clear, popup);

        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .padding(ratatui::widgets::Padding::horizontal(1))
            .title(" Resume chat · Ctrl+O ")
            .title_bottom(" ↑↓ select   Enter resume   Esc close ")
            .style(Style::new().fg(self.theme.text).bg(self.theme.surface_bg))
            .border_style(self.theme.active_border())
            .shadow(Shadow::custom(dimmed()).offset(Offset::new(2, 1)));
        let inner = block.inner(popup);
        frame.render_widget(block, popup);
        self.modal_controls(frame, popup);
        self.modal_mic(frame, popup);

        if inner.height < 3 {
            return;
        }
        let [top_bar, list_area] = inner.layout(&Layout::vertical([
            Constraint::Length(2),
            Constraint::Fill(1),
        ]));

        let new_lbl = "[+ New Session]";
        let nw = new_lbl.width() as u16;
        if top_bar.width >= nw + 4 {
            let btn_rect = Rect::new(top_bar.right() - nw, top_bar.y, nw, 1);
            let is_hov = self.hovered == Some(RegionId::NewSessionButton);
            frame.render_widget(
                Line::styled(new_lbl, self.theme.pill_style(self.theme.accent, is_hov)),
                btn_rect,
            );
            self.hitmap.push(btn_rect, RegionId::NewSessionButton);
        }

        let search_text = if self.sessions_query.is_empty() {
            "Search: (type to search)".to_owned()
        } else {
            format!("Search: {}", self.sessions_query)
        };
        let search_w = top_bar.width.saturating_sub(nw + 2);
        if search_w > 4 {
            frame.render_widget(
                Paragraph::new(search_text).style(if self.sessions_query.is_empty() {
                    self.theme.muted_style()
                } else {
                    Style::new().fg(self.theme.text)
                }),
                Rect::new(top_bar.x, top_bar.y, search_w, 1),
            );
        }

        let searching = !self.sessions_query.trim().is_empty();
        if searching {
            if self.sessions_hits.is_empty() {
                frame.render_widget(
                    Paragraph::new("No chats match that search.").style(self.theme.muted_style()),
                    list_area,
                );
                return;
            }
            let count = self.sessions_hits.len();
            let items: Vec<ListItem<'_>> = self
                .sessions_hits
                .iter()
                .map(|h| {
                    let flat = h.snippet.replace('\n', " ");
                    ListItem::new(format!("{}  ·  #{} — {flat}", h.title, h.seq))
                })
                .collect();
            let (list_rect, sb_rect) =
                if count > usize::from(list_area.height) && list_area.width > 3 {
                    let [l, s] = list_area.layout(&Layout::horizontal([
                        Constraint::Fill(1),
                        Constraint::Length(1),
                    ]));
                    (l, Some(s))
                } else {
                    (list_area, None)
                };
            let selected = self.sessions_selected.min(count.saturating_sub(1));
            self.sessions_list_state.select(Some(selected));
            frame.render_stateful_widget(
                List::new(items).highlight_style(self.theme.highlight_style()),
                list_rect,
                &mut self.sessions_list_state,
            );
            let offset = self.sessions_list_state.offset();
            for row in 0..usize::from(list_rect.height) {
                let idx = offset + row;
                if idx >= count {
                    break;
                }
                self.hitmap.push(
                    Rect::new(list_rect.x, list_rect.y + row as u16, list_rect.width, 1),
                    RegionId::SessionSearchHit(idx),
                );
            }
            if let Some(sr) = sb_rect {
                self.track(frame, sr, Track::Sessions, count.saturating_sub(1));
            }
            return;
        }

        if self.sessions_list.is_empty() {
            frame.render_widget(
                Paragraph::new("No persisted sessions found yet.").style(self.theme.muted_style()),
                list_area,
            );
            return;
        }

        let count = self.sessions_list.len();
        let items: Vec<ListItem<'_>> = self
            .sessions_list
            .iter()
            .map(|s| {
                let marker = if s.id == self.session_id { "●" } else { " " };
                let archived = if s.archived_at.is_some() {
                    " · archived"
                } else {
                    ""
                };
                ListItem::new(format!(
                    "{marker} {}  ·  {}{archived}",
                    crate::words::local_time(s.updated_at),
                    s.title
                ))
            })
            .collect();
        let (list_rect, sb_rect) = if count > usize::from(list_area.height) && list_area.width > 3 {
            let [l, s] = list_area.layout(&Layout::horizontal([
                Constraint::Fill(1),
                Constraint::Length(1),
            ]));
            (l, Some(s))
        } else {
            (list_area, None)
        };
        let selected = self.sessions_selected.min(count.saturating_sub(1));
        self.sessions_list_state.select(Some(selected));
        frame.render_stateful_widget(
            List::new(items).highlight_style(self.theme.highlight_style()),
            list_rect,
            &mut self.sessions_list_state,
        );
        let offset = self.sessions_list_state.offset();
        for row in 0..usize::from(list_rect.height) {
            let idx = offset + row;
            if idx >= count {
                break;
            }
            self.hitmap.push(
                Rect::new(list_rect.x, list_rect.y + row as u16, list_rect.width, 1),
                RegionId::SessionItem(idx),
            );
        }
        if let Some(sr) = sb_rect {
            self.track(frame, sr, Track::Sessions, count.saturating_sub(1));
        }
    }

    fn prompt_choices(&self) -> impl Iterator<Item = (usize, &str)> {
        let query = self.palette_query.to_lowercase();
        self.entries
            .iter()
            .enumerate()
            .rev()
            .filter_map(move |(idx, e)| {
                (matches!(e.kind, TranscriptKind::User) && e.body.to_lowercase().contains(&query))
                    .then_some((idx, e.body.as_str()))
            })
    }

    fn rewind_choices(&self) -> impl Iterator<Item = &(TurnId, u64, String, bool)> {
        let query = self.palette_query.to_lowercase();
        self.rewind_prompts
            .iter()
            .rev()
            .filter(move |p| p.3 && p.2.to_lowercase().contains(&query))
    }

    fn role_choices(&self) -> Vec<(PalettePage, String)> {
        let query = self.palette_query.trim().to_lowercase();
        [
            (AgentClass::Orchestrator, "Orchestrator", &self.model_name),
            (AgentClass::Coder, "Coder", &self.worker_spec),
            (AgentClass::Lite, "Lite", &self.lite_spec),
            (AgentClass::Reviewer, "Reviewer", &self.reviewer_spec),
        ]
        .into_iter()
        .map(|(role, label, spec)| {
            let name = if spec.is_empty() {
                "Default"
            } else {
                spec.as_str()
            };
            let label = if role == AgentClass::Coder {
                format!(
                    "Coder (up to {} workers)",
                    epicradle_runtime::kernel::worker_limit()
                )
            } else {
                label.to_owned()
            };
            (PalettePage::Models(role), format!("{label:<25} {name}"))
        })
        .chain([(
            PalettePage::Effort,
            format!(
                "{:<25} {}",
                "Reasoning effort",
                self.effort
                    .map_or("default", epicradle_types::Effort::as_str)
            ),
        )])
        .chain([Field::Stt, Field::Tts].map(|field| {
            let name = if field == Field::Stt {
                self.voice.settings.recognizer()
            } else {
                self.voice.settings.synthesizer()
            };
            (
                PalettePage::VoicePick(field, true),
                format!("{:<25} {name}", field.title()),
            )
        }))
        .filter(|(_, line)| line.to_lowercase().contains(&query))
        .collect()
    }

    pub(crate) fn open_effort(&mut self) {
        self.palette_open = true;
        self.palette_page = PalettePage::Effort;
        self.palette_query.clear();
        let current = self
            .effort
            .map_or("default", epicradle_types::Effort::as_str);
        let index = self
            .effort_choices()
            .iter()
            .position(|(level, _)| *level == current)
            .unwrap_or(0);
        self.palette_state = ListState::default().with_selected(Some(index));
    }

    fn effort_choices(&self) -> Vec<(&'static str, &'static str)> {
        let query = self.palette_query.trim().to_ascii_lowercase();
        let astra = matches!(
            self.model_name.as_str(),
            "openai/gpt-6.3-astra" | "openai-chat/gpt-6.3-astra"
        );
        [
            ("default", "Use configured or model default"),
            ("none", "Turn off reasoning"),
            ("minimal", "Least reasoning"),
            ("low", "Quick answers"),
            ("medium", "Balance speed and depth"),
            ("high", "More time for complex tasks"),
            ("xhigh", "Extra reasoning for hard problems"),
            ("max", "Highest effort and cost"),
        ]
        .into_iter()
        .filter(|(level, _)| {
            !(astra && matches!(*level, "none" | "minimal")) && level.contains(&query)
        })
        .collect()
    }

    fn model_choices(&self) -> Vec<String> {
        let query = self.palette_query.trim();
        let lower = query.to_lowercase();
        let mut choices: Vec<_> = self
            .discovered_specs
            .iter()
            .flatten()
            .filter(|spec| spec.to_lowercase().contains(&lower))
            .cloned()
            .collect();
        if !query.contains(char::is_whitespace)
            && query
                .split_once('/')
                .is_some_and(|(provider, name)| !provider.is_empty() && !name.is_empty())
        {
            // Prefer an exact typed spec over longer catalog matches.
            choices.retain(|spec| spec != query);
            choices.insert(0, query.to_owned());
        }
        if query.is_empty()
            && matches!(
                self.palette_page,
                PalettePage::Models(AgentClass::Coder | AgentClass::Lite | AgentClass::Reviewer)
            )
            && let Some((provider, _)) = self.model_name.split_once('/')
            && (self.discovery_providers.is_empty()
                || self.discovery_providers.iter().any(|id| id == provider))
        {
            choices.retain(|spec| spec != &self.model_name);
            choices.insert(0, self.model_name.clone());
        }
        choices
    }

    fn render_palette_overlay(&mut self, frame: &mut Frame<'_>) {
        // Clicking anywhere outside the palette card hits ModalBackdrop and dismisses it.
        self.hitmap.push(frame.area(), RegionId::ModalBackdrop);

        let voice_menu = matches!(self.palette_page, PalettePage::Voice);
        let popup = frame.area().centered(
            Constraint::Length(frame.area().width.saturating_sub(4).min(84)),
            Constraint::Length(if voice_menu { 31 } else { 15 }),
        );
        let popup = if self.modal_zoom { frame.area() } else { popup };
        frame.render_widget(Clear, popup);

        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .padding(ratatui::widgets::Padding::horizontal(1))
            .title(match self.palette_page {
                PalettePage::Prompts => " Jump to prompt · chat and files unchanged ",
                PalettePage::Rewind => " Rewind to before a prompt ",
                PalettePage::ConfirmRewind(_) => " Restore files and branch chat? ",
                PalettePage::Commands => " Commands · Ctrl+K ",
                PalettePage::Voice => " Voice · dictation & playback ",
                PalettePage::VoiceTiming => " Timing · dictation & playback ",
                PalettePage::VoicePick(field, _) => field.title(),
                PalettePage::Roles => " Session models ",
                PalettePage::Effort => " Reasoning effort · this session ",
                PalettePage::Models(AgentClass::Coder) => " Coder model ",
                PalettePage::Models(AgentClass::Lite) => " Lite model ",
                PalettePage::Models(AgentClass::Reviewer) => " Reviewer model ",
                PalettePage::Models(AgentClass::Orchestrator) => " Orchestrator model ",
                PalettePage::Themes => " Theme · the screen shows the highlighted one ",
            })
            .title_bottom(match self.palette_page {
                PalettePage::Commands => " ↑↓ select   Enter run   Esc close ",
                PalettePage::Prompts => " ↑↓ select   Enter jump to prompt   Esc close ",
                PalettePage::Rewind => " ↑↓ select   Enter choose prompt   Esc close ",
                PalettePage::ConfirmRewind(_) => " ↑↓ select   Enter confirm   Esc cancel ",
                PalettePage::Voice => " ↑↓ select   Enter change   Esc close ",
                PalettePage::VoiceTiming => " ↑↓ select   Enter change   Esc back ",
                PalettePage::VoicePick(..) => " ↑↓ select   Enter apply   Esc back ",
                PalettePage::Roles => " ↑↓ select   Enter choose role   Esc close ",
                PalettePage::Effort => " ↑↓ select   Enter apply   Esc keep current ",
                PalettePage::Models(_) => " ↑↓ select   Enter use model   Esc close ",
                PalettePage::Themes => " ↑↓ preview   Enter keep   Esc go back ",
            })
            .style(Style::new().fg(self.theme.text).bg(self.theme.surface_bg))
            .border_style(self.theme.active_border())
            .shadow(Shadow::custom(dimmed()).offset(Offset::new(2, 1)));
        let inner = block.inner(popup);
        frame.render_widget(block, popup);
        self.modal_controls(frame, popup);
        self.modal_mic(frame, popup);

        if inner.height < 3 {
            return;
        }
        let inner = if voice_menu && inner.height >= 9 {
            let [body, footer] = inner.layout(&Layout::vertical([
                Constraint::Fill(1),
                Constraint::Length(4),
            ]));
            let mut lines = vec![];
            for (i, label) in ["STT", "TTS"].into_iter().enumerate() {
                let state = if self.voice.loading[i] {
                    "Loading model…"
                } else {
                    &self.voice.details[i]
                };
                lines.push(Line::styled(
                    format!("{label} · {state}"),
                    self.theme.muted_style(),
                ));
            }
            lines.push(Line::styled(
                self.voice.last_latency.clone(),
                self.theme.muted_style(),
            ));
            lines.push(Line::styled(
                "Polish sends dictated text to Lite before review.",
                Style::new().fg(self.theme.warn),
            ));
            frame.render_widget(Paragraph::new(lines), footer);
            body
        } else {
            inner
        };
        let [query_area, list_area] = inner.layout(&Layout::vertical([
            Constraint::Length(2),
            Constraint::Fill(1),
        ]));

        let list_area = if matches!(self.palette_page, PalettePage::Themes)
            && list_area.width >= 69
            && list_area.height >= 9
        {
            let [choices, preview] = list_area.layout(
                &Layout::horizontal([Constraint::Length(40), Constraint::Fill(1)]).spacing(1),
            );
            let t = self.theme;
            let sample = Paragraph::new(vec![
                Line::styled("  // Preview", t.muted_style()),
                Line::from(vec![
                    Span::styled("  fn ", Style::new().fg(t.accent).bold()),
                    Span::styled("listen", Style::new().fg(t.secondary)),
                    Span::raw("() {"),
                ]),
                Line::from(vec![
                    Span::styled("    let ", Style::new().fg(t.accent).bold()),
                    Span::raw("port = "),
                    Span::styled("8080", Style::new().fg(t.warn)),
                    Span::raw(";"),
                ]),
                Line::from(vec![
                    Span::raw("    print!("),
                    Span::styled("\"{port}\"", Style::new().fg(t.ok)),
                    Span::raw(");"),
                ]),
                Line::raw("  }"),
                Line::default(),
                Line::from(vec![
                    Span::styled("  ✓ Pass", Style::new().fg(t.ok)),
                    Span::styled("  ! Warn", Style::new().fg(t.warn)),
                    Span::styled("  × Fail", Style::new().fg(t.danger)),
                ]),
            ])
            .style(Style::new().fg(t.text).bg(t.canvas))
            .block(
                Block::bordered()
                    .border_style(Style::new().fg(t.border_dim))
                    .title(Span::styled(
                        format!(" {} ", self.theme_shown.display_name()),
                        Style::new().fg(t.accent),
                    )),
            );
            frame.render_widget(sample, preview);
            choices
        } else {
            list_area
        };

        let mut query = self.palette_query.as_str();
        let mut cells = query.width();
        while cells + 3 > usize::from(query_area.width) && !query.is_empty() {
            let first = query.graphemes(true).next().unwrap_or_default();
            cells = cells.saturating_sub(first.width());
            query = &query[first.len()..];
        }
        let prompt = if self.palette_query.is_empty() {
            Span::styled(
                match self.palette_page {
                    PalettePage::Prompts => "Search user prompts…",
                    PalettePage::Rewind => "Search prompts with checkpoints…",
                    PalettePage::ConfirmRewind(_) => {
                        "Original chat and a safety checkpoint will be kept"
                    }
                    PalettePage::Commands => "Search actions and CLI help…",
                    PalettePage::Voice => "Find a voice setting…",
                    PalettePage::VoiceTiming => "Find a timing setting…",
                    PalettePage::VoicePick(field, _) if field.is_timing() => {
                        "Select or type a value in the units shown…"
                    }
                    PalettePage::VoicePick(Field::Stt | Field::Tts, _)
                        if self.voice.discovering =>
                    {
                        "Finding installed speech models…"
                    }
                    PalettePage::VoicePick(Field::Speaker, _) if self.voice.loading[1] => {
                        "Loading model…"
                    }
                    PalettePage::VoicePick(Field::Language, _) if self.voice.loading[0] => {
                        "Loading model…"
                    }
                    PalettePage::VoicePick(..) => "Filter choices…",
                    PalettePage::Roles => "Select a role to change its model",
                    PalettePage::Effort => "Filter effort levels…",
                    PalettePage::Models(_) => "Search or type provider/model…",
                    PalettePage::Themes => "Search themes…",
                },
                self.theme.muted_style(),
            )
        } else {
            Span::raw(query)
        };
        frame.render_widget(
            Line::from(vec![Span::styled("› ", self.theme.active_border()), prompt]),
            query_area,
        );
        let qx = (query_area.x + 2 + cells as u16).min(query_area.right().saturating_sub(1));
        frame.set_cursor_position(Position::new(qx, query_area.y));

        let items = match self.palette_page {
            PalettePage::Prompts => self
                .prompt_choices()
                .map(|(_, text)| ListItem::new(text.replace(['\n', '\r'], " ")))
                .collect(),
            PalettePage::Rewind => self
                .rewind_choices()
                .map(|p| {
                    ListItem::new(format!(
                        "#{}  {}",
                        p.1,
                        p.2.split_whitespace().collect::<Vec<_>>().join(" ")
                    ))
                })
                .collect(),
            PalettePage::ConfirmRewind(seq) => vec![
                ListItem::new(format!(
                    "Restore before “{}”",
                    self.rewind_prompts
                        .iter()
                        .find(|p| p.1 == seq)
                        .map_or(String::new(), |p| p.2.replace(['\n', '\r'], " "))
                )),
                ListItem::new("Cancel"),
            ],
            PalettePage::Voice | PalettePage::VoiceTiming => self
                .voice
                .rows(
                    &self.palette_query,
                    matches!(self.palette_page, PalettePage::VoiceTiming),
                )
                .into_iter()
                .map(|(_, label)| ListItem::new(label))
                .collect(),
            PalettePage::VoicePick(field, _) => self
                .voice
                .choices(field, &self.palette_query)
                .into_iter()
                .map(|(_, label)| ListItem::new(label))
                .collect(),
            PalettePage::Effort => self
                .effort_choices()
                .into_iter()
                .map(|(level, hint)| {
                    let mark = if self
                        .effort
                        .map_or("default", epicradle_types::Effort::as_str)
                        == level
                    {
                        "●"
                    } else {
                        " "
                    };
                    ListItem::new(format!("{mark} {level:<10} {hint}"))
                })
                .collect(),
            PalettePage::Roles => self
                .role_choices()
                .into_iter()
                .map(|(_, line)| ListItem::new(line))
                .collect(),
            PalettePage::Models(_) => self
                .model_choices()
                .into_iter()
                .map(|spec| {
                    if spec == self.model_name {
                        ListItem::new(format!("{spec} · current orchestrator"))
                    } else {
                        ListItem::new(spec)
                    }
                })
                .collect(),
            PalettePage::Themes => self
                .theme_choices()
                .into_iter()
                .map(|preset| {
                    let theme = Theme::for_preset(preset);
                    let mut row = Line::default();
                    if list_area.width >= 36 {
                        for color in [
                            theme.accent,
                            theme.secondary,
                            theme.ok,
                            theme.warn,
                            theme.danger,
                        ] {
                            row.push_span(Span::styled(
                                "▰",
                                Style::new().fg(color).bg(theme.canvas).not_reversed(),
                            ));
                        }
                        row.push_span("  ");
                    }
                    row.push_span(preset.display_name());
                    if preset == self.theme_preset {
                        row.push_span(" · current");
                    }
                    ListItem::new(row)
                })
                .collect(),
            PalettePage::Commands => {
                let actions = self.filtered_palette();
                let mut items: Vec<ListItem<'_>> = actions
                    .iter()
                    .map(|a| {
                        let key = if a.shortcut.contains('+') || a.shortcut == "End" {
                            a.shortcut
                        } else {
                            ""
                        };
                        let text = if list_area.width >= 68 {
                            format!("{:<15} {:<43} {key}", a.slash, a.title)
                        } else {
                            format!("{:<15} {}", a.slash, a.title)
                        };
                        ListItem::new(text)
                    })
                    .collect();
                items.extend(
                    self.matching_commands()
                        .map(|(name, about)| ListItem::new(format!("Help  {name}  ·  {about}"))),
                );
                items
            }
        };
        let count = items.len();
        if count == 0 {
            frame.render_widget(
                Line::styled(
                    match self.palette_page {
                        PalettePage::Models(_) if self.discovered_specs.is_none() => {
                            "Looking for models…"
                        }
                        PalettePage::Models(_) if self.palette_query.is_empty() => "No models found. Check credentials with epicradle models or type provider/model.",
                        PalettePage::Effort => "No matching effort level.",
                        PalettePage::Models(_) => "No matches. Enter provider/model manually.",
                        PalettePage::VoicePick(Field::Prepare | Field::Endpoint, _) => {
                            "Preparation must precede the endpoint after rounding up to 10 ms."
                        }
                        PalettePage::VoicePick(Field::Onset | Field::Cap, _) => {
                            "Use 1–3600 seconds for a segment, longer than onset and silence."
                        }
                        PalettePage::VoicePick(Field::Sentence | Field::Paragraph, _) => {
                            "Choose a preset or enter 0–60000 ms."
                        }
                        PalettePage::Voice
                        | PalettePage::VoiceTiming
                        | PalettePage::VoicePick(..) => {
                            "No matches. Clear the filter to see all choices."
                        }
                        PalettePage::Themes => "No theme has that in its name.",
                        PalettePage::Prompts => "No matching user prompts.",
                        PalettePage::Rewind => "No matching prompts with pre-turn checkpoints.",
                        _ => "No matches. Try a command or topic.",
                    },
                    self.theme.muted_style(),
                ),
                list_area,
            );
            return;
        }
        let (list_rect, sb_rect) = if count > usize::from(list_area.height) && list_area.width > 3 {
            let [l, s] = list_area.layout(&Layout::horizontal([
                Constraint::Fill(1),
                Constraint::Length(1),
            ]));
            (l, Some(s))
        } else {
            (list_area, None)
        };
        let max_offset = count.saturating_sub(usize::from(list_rect.height));
        *self.palette_state.offset_mut() = self.palette_state.offset().min(max_offset);
        let list = List::new(items).highlight_style(self.theme.highlight_style());
        frame.render_stateful_widget(list, list_rect, &mut self.palette_state);
        let offset = self.palette_state.offset();
        for row in 0..usize::from(list_rect.height) {
            let idx = offset + row;
            if idx >= count {
                break;
            }
            self.hitmap.push(
                Rect::new(list_rect.x, list_rect.y + row as u16, list_rect.width, 1),
                RegionId::PaletteItem(idx),
            );
        }
        if let Some(sr) = sb_rect {
            self.track(frame, sr, Track::Palette, count.saturating_sub(1));
        }
    }

    /// The prompt for a question from the model: its choices, a line to type another answer, and
    /// what each key does.
    fn render_question_overlay(&mut self, frame: &mut Frame<'_>, question: &PendingQuestion) {
        self.hitmap.push(frame.area(), RegionId::ModalBackdrop);
        let area = frame.area();
        let padding = if area.width >= 60 { 2 } else { 1 };
        let popup_width = if self.modal_zoom {
            area.width
        } else {
            area.width.saturating_sub(2).min(96)
        };
        let width = usize::from(popup_width.saturating_sub(2 + 2 * padding)).max(1);
        let mut rows = Vec::new();
        let mut lines: Vec<Line<'static>> = cell_rows(&question.question, width)
            .map(|row| {
                let start = row.as_ptr() as usize - question.question.as_ptr() as usize;
                rows.push(start..start + row.len());
                Line::styled(cells::expand(row).into_owned(), Style::new().bold())
            })
            .collect();
        let snippets = question::snippets(&question.question);
        for snippet in &snippets {
            let preview = snippet.lines().next().unwrap_or_default();
            lines.push(Line::styled(
                format!("          {preview}"),
                self.theme.muted_style(),
            ));
        }
        if !question.options.is_empty() {
            lines.push(Line::default());
        }
        let mut choices = Vec::new();
        for (index, option) in question.options.iter().enumerate() {
            let start = lines.len();
            let mark = if question.multi_select {
                if question.picked.contains(&index) {
                    "[x]"
                } else {
                    "[ ]"
                }
            } else if index == question.selected {
                "(•)"
            } else {
                "( )"
            };
            let text = option.description.as_ref().map_or_else(
                || format!("{} {mark} {}", index + 1, option.label),
                |d| format!("{} {mark} {} · {d}", index + 1, option.label),
            );
            let style = if self.hovered == Some(RegionId::QuestionChoice(index)) {
                self.theme.highlight_style()
            } else if index == question.selected {
                Style::new().fg(self.theme.accent).bold()
            } else {
                Style::new()
            };
            lines.extend(cell_rows(&text, width).map(|row| Line::styled(row.to_owned(), style)));
            choices.push(start..lines.len());
        }
        let hint = if question.options.is_empty() {
            "Type your answer"
        } else {
            "Or type your own answer"
        };
        // Reserve borders, a prompt row and the actions before growing the answer.
        let available = if self.modal_zoom {
            area.height
        } else {
            area.height.saturating_sub(2)
        };
        let limit = usize::from(available.saturating_sub(5).max(1));
        let mut footer = self.reply_rows(
            &question.typed,
            hint,
            width,
            if self.modal_zoom {
                limit / 2 + 1
            } else {
                limit.min(5)
            },
        );
        footer.push(Line::styled(
            if question.options.is_empty() {
                "Enter sends it · Esc skips the question"
            } else if question.multi_select {
                "↑↓ move · 1-4 or Space pick · Enter sends · Esc skips"
            } else {
                "↑↓ or 1-4 choose · Enter sends · Esc skips"
            },
            self.theme.muted_style(),
        ));
        let height = u16::try_from(lines.len() + footer.len())
            .unwrap_or(u16::MAX)
            .saturating_add(3);
        let popup = area.centered(
            Constraint::Length(popup_width),
            Constraint::Length(height.min(area.height.saturating_sub(2))),
        );
        let popup = if self.modal_zoom { frame.area() } else { popup };
        frame.render_widget(Clear, popup);
        let title = question.asker.as_ref().map_or_else(
            || " Question ".to_owned(),
            |name| format!(" Question from {name} "),
        );
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .padding(ratatui::widgets::Padding::horizontal(padding))
            .title(title)
            .style(Style::new().fg(self.theme.text).bg(self.theme.surface_bg))
            .border_style(Style::new().fg(self.theme.accent))
            .shadow(Shadow::custom(dimmed()).offset(Offset::new(2, 1)));
        let inner = block.inner(popup);
        frame.render_widget(block, popup);
        self.modal_zoom_button(frame, popup, 8);
        if inner.is_empty() {
            return;
        }
        if popup.width >= 26 {
            self.button(
                frame,
                Rect::new(popup.right() - 14, popup.y, 5, 1),
                "Copy",
                RegionId::CopyQuestion(None),
                self.theme.secondary,
            );
        }
        footer.truncate(usize::from(inner.height.saturating_sub(2).max(1)));
        let [body, hints, actions] = inner.layout(&Layout::vertical([
            Constraint::Fill(1),
            Constraint::Length(footer.len() as u16),
            Constraint::Length(1),
        ]));
        let max = lines.len().saturating_sub(usize::from(body.height));
        self.approval_scroll = self.approval_scroll.min(max);
        for (i, range) in choices.into_iter().enumerate() {
            let top = range.start.saturating_sub(self.approval_scroll);
            let end = range
                .end
                .saturating_sub(self.approval_scroll)
                .min(usize::from(body.height));
            if top < end {
                self.hitmap.push(
                    Rect::new(body.x, body.y + top as u16, body.width, (end - top) as u16),
                    RegionId::QuestionChoice(i),
                );
            }
        }
        frame.render_widget(visible_rows(lines, self.approval_scroll, body.height), body);
        if max > 0 {
            self.track(
                frame,
                Rect::new(inner.right(), body.y, 1, body.height),
                Track::Review,
                max,
            );
            frame.render_widget(
                Line::styled(
                    format!(" ↕ {}/{} ", self.approval_scroll + 1, max + 1),
                    self.theme.active_border(),
                )
                .centered(),
                Rect::new(inner.x, popup.bottom() - 1, inner.width, 1),
            );
        }
        self.question_targets(frame, body, &question.question, &rows, snippets.len());
        frame.render_widget(Paragraph::new(footer), hints);
        self.reply_buttons(frame, actions, false);
    }

    fn reply_buttons(&mut self, frame: &mut Frame<'_>, area: Rect, denial: bool) {
        let [left, mic, right] = area.layout(
            &Layout::horizontal([
                Constraint::Fill(1),
                Constraint::Length(if area.width >= 20 { 9 } else { 0 }),
                Constraint::Fill(1),
            ])
            .spacing(1),
        );
        self.button(
            frame,
            mic,
            self.mic_label(),
            RegionId::Dictate,
            self.theme.warn,
        );
        self.button(
            frame,
            left,
            if denial { "Back" } else { "Skip" },
            RegionId::CancelReply,
            self.theme.secondary,
        );
        self.button(
            frame,
            right,
            if denial { "Deny" } else { "Send" },
            RegionId::ConfirmReply,
            if denial {
                self.theme.danger
            } else {
                self.theme.accent
            },
        );
    }

    fn render_approval_overlay(&mut self, frame: &mut Frame<'_>, req: &PendingApproval) {
        // (headline helper lives at module level: `approval_headline`)
        self.hitmap.push(frame.area(), RegionId::ModalBackdrop);
        let area = frame.area();
        let padding = if area.width >= 60 { 2 } else { 1 };
        let popup_width = if self.modal_zoom {
            area.width
        } else {
            area.width.saturating_sub(2).min(96)
        };
        let width = usize::from(popup_width.saturating_sub(2 + 2 * padding)).max(1);
        let heading = Style::new().fg(self.theme.accent).bold();
        let mut body = vec![Line::styled(
            format!("{} · {}", approval_headline(req), req.tool_name),
            Style::new().fg(self.theme.warn).bold(),
        )];
        let mut section = |label: &str, text: &str, style: Style| {
            if area.height >= 14 {
                body.push(Line::default());
            }
            if !label.is_empty() {
                body.push(Line::styled(label.to_owned(), heading));
            }
            for line in text.split('\n') {
                let mut rest = line;
                loop {
                    let prefix = cell_prefix(rest, width);
                    let row = if prefix.len() == rest.len() {
                        prefix
                    } else if prefix.is_empty() {
                        rest.graphemes(true).next().unwrap_or_default()
                    } else {
                        // Keep whitespace and long tokens intact in command previews.
                        prefix
                            .rfind(' ')
                            .filter(|i| *i > 0)
                            .map_or(prefix, |i| &prefix[..=i])
                    };
                    body.push(Line::styled(row.to_owned(), style));
                    rest = &rest[row.len()..];
                    if rest.is_empty() {
                        break;
                    }
                }
            }
        };
        if let Some(intent) = &req.intent {
            section("Intent", intent, Style::new());
        }
        let shell = req.tool_name == "shell"
            && req.reason.starts_with("shell `")
            && req
                .detail
                .as_deref()
                .is_some_and(|text| text.starts_with("Command (timeout ") && text.contains('\n'));
        if !shell {
            section("Action", &req.reason, Style::new());
        }
        if let Some(detail) = &req.detail {
            if shell {
                let (label, command) = detail.split_once('\n').unwrap_or_default();
                // Keep the risk report visually separate from the command itself.
                let (preview, report) = command
                    .rsplit_once("\nDetected binaries: ")
                    .map_or((command, None), |(preview, report)| (preview, Some(report)));
                section(label.trim_end_matches(':'), preview, Style::new().bold());
                if let Some(report) = report {
                    section("", &format!("Detected binaries: {report}"), Style::new());
                }
            } else {
                section("Details", detail, Style::new());
            }
        }

        if self.policy_snapshot.tainted && req.access.is_none() && area.height >= 18 {
            section(
                "",
                "Approvals apply once. After reviewing outside content, press U twice to mark the chat clean. New web results flag it again.",
                Style::new().fg(self.theme.warn),
            );
        }
        let gap = u16::from(area.height >= 12);
        let compact = width < 54;
        // One answer per row. The labels say exactly what each answer allows.
        let mut answers: Vec<(String, RegionId, ratatui::style::Color)> = Vec::new();
        if req.access.is_some() {
            // A folder outside the workspace: how long the folder stays allowed.
            answers.push((
                if compact {
                    "[a] This turn only".into()
                } else {
                    "[a] Allow it for this turn only".into()
                },
                RegionId::ApproveButton(ApprovalDecision::AllowOnce),
                self.theme.ok,
            ));
            answers.push((
                if compact {
                    "[s] This chat".into()
                } else {
                    "[s] Allow it for this chat".into()
                },
                RegionId::ApproveButton(ApprovalDecision::AllowSession),
                self.theme.accent,
            ));
            answers.push((
                if compact {
                    "[f] Always".into()
                } else {
                    "[f] Always allow it on this workspace".into()
                },
                RegionId::ApproveButton(ApprovalDecision::AllowAlways),
                self.theme.accent,
            ));
        } else {
            answers.push((
                if compact {
                    "[a] Allow once".into()
                } else {
                    "[a] Allow this one call".into()
                },
                RegionId::ApproveButton(ApprovalDecision::AllowOnce),
                self.theme.ok,
            ));
            // A project task is remembered as this exact definition, never as the whole tool.
            let task = req.tool_name == "task_run";
            if let Some(prefix) = &req.suggested_prefix {
                answers.push((
                    if task {
                        "[p] Allow this task and arguments in this chat".to_owned()
                    } else {
                        format!("[p] Allow `{prefix} …` in this chat")
                    },
                    RegionId::ApproveButton(ApprovalDecision::AllowPrefix),
                    self.theme.accent,
                ));
                answers.push((
                    if task {
                        "[f] Always allow this task and arguments here".to_owned()
                    } else {
                        format!("[f] Always allow `{prefix} …` on this workspace")
                    },
                    RegionId::ApproveButton(ApprovalDecision::AllowAlways),
                    self.theme.accent,
                ));
            }
            if req.offers_session() {
                answers.push((
                    if compact {
                        format!("[s] Allow all {}", req.tool_name)
                    } else {
                        format!("[s] Allow every `{}` call in this chat", req.tool_name)
                    },
                    RegionId::ApproveButton(ApprovalDecision::AllowSession),
                    self.theme.accent,
                ));
            }
        }
        answers.push((
            "[d] Deny".into(),
            RegionId::ApproveButton(ApprovalDecision::Deny),
            self.theme.danger,
        ));
        answers.push((
            if compact {
                "[r] Deny, say why".into()
            } else {
                "[r] Deny and tell the model why".into()
            },
            RegionId::DenyWithReason,
            self.theme.danger,
        ));
        if self.untaint_applies() && req.access.is_none() {
            answers.push((
                if compact && self.untaint_prompt_armed {
                    "[u] Confirm clean".into()
                } else if compact {
                    "[u] Mark clean".into()
                } else if self.untaint_prompt_armed {
                    "[u] Press u again to treat this chat as clean".into()
                } else {
                    "[u] Treat this chat as clean (asks twice, same as /untaint)".into()
                },
                RegionId::UntaintChat,
                self.theme.warn,
            ));
        }
        // While a reason is being typed the answers give way to a text line and its keys.
        // The popup keeps its height, so it does not jump when the reason line opens.
        let buttons = u16::try_from(answers.len()).unwrap_or(4);
        let typing = self.denial_note.clone();
        if typing.is_some() {
            answers.clear();
        }
        let height = u16::try_from(body.len())
            .unwrap_or(u16::MAX)
            .saturating_add(2 + buttons + gap);
        let popup = area.centered(
            Constraint::Length(popup_width),
            Constraint::Length(height.min(area.height.saturating_sub(2 * gap))),
        );
        let popup = if self.modal_zoom { frame.area() } else { popup };
        frame.render_widget(Clear, popup);
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .padding(ratatui::widgets::Padding::horizontal(padding))
            .title(if req.access.is_some() {
                " Folder access needed "
            } else {
                " Approval needed "
            })
            .style(Style::new().fg(self.theme.text).bg(self.theme.surface_bg))
            .border_style(Style::new().fg(self.theme.warn))
            .shadow(Shadow::custom(dimmed()).offset(Offset::new(2, 1)));
        let inner = block.inner(popup);
        frame.render_widget(block, popup);
        self.modal_zoom_button(frame, popup, 8);
        if inner.height < 2 {
            return;
        }
        let [body_area, _, btn_area] = inner.layout(&Layout::vertical([
            Constraint::Fill(1),
            Constraint::Length(gap),
            Constraint::Length(buttons),
        ]));
        let max = body.len().saturating_sub(usize::from(body_area.height));
        self.approval_scroll = self.approval_scroll.min(max);
        if max > 0 {
            self.track(
                frame,
                Rect::new(inner.right(), body_area.y, 1, body_area.height),
                Track::Review,
                max,
            );
            let hint = format!(" ↑↓ Review  {}/{} ", self.approval_scroll + 1, max + 1);
            frame.render_widget(
                Line::styled(hint, self.theme.active_border()).centered(),
                Rect::new(inner.x, popup.bottom() - 1, inner.width, 1),
            );
        }
        frame.render_widget(
            visible_rows(body, self.approval_scroll, body_area.height),
            body_area,
        );
        if let Some(note) = typing {
            let reason_width = usize::from(btn_area.width).saturating_sub(8).max(1);
            // Show the end of a long reason, where the cursor is.
            let shown: String = {
                let chars: Vec<char> = note.chars().collect();
                chars[chars.len().saturating_sub(reason_width)..]
                    .iter()
                    .collect()
            };
            frame.render_widget(
                Line::from(vec![
                    Span::styled("Why? ", Style::new().fg(self.theme.danger).bold()),
                    Span::styled(shown, Style::new().fg(self.theme.text)),
                    Span::styled("▏", Style::new().fg(self.theme.accent)),
                ]),
                Rect::new(btn_area.x, btn_area.y, btn_area.width, 1),
            );
            if btn_area.height > 1 {
                frame.render_widget(
                    Line::styled(
                        "Enter denies and sends this to the model · Esc goes back",
                        self.theme.muted_style(),
                    ),
                    Rect::new(btn_area.x, btn_area.y + 1, btn_area.width, 1),
                );
            }
            if btn_area.height > 1 {
                self.reply_buttons(
                    frame,
                    Rect::new(btn_area.x, btn_area.bottom() - 1, btn_area.width, 1),
                    true,
                );
            }
            return;
        }
        for (row, (label, region, color)) in answers.into_iter().enumerate() {
            let Some(rect) = u16::try_from(row)
                .ok()
                .map(|r| Rect::new(btn_area.x, btn_area.y + r, btn_area.width, 1))
                .filter(|r| r.bottom() <= btn_area.bottom())
            else {
                break;
            };
            self.button(frame, rect, &label, region, color);
        }
    }
}
