//! Z-ordered mouse hit-testing registry populated during `Model::view()`.

use epicradle_types::ApprovalDecision;
use ratatui::layout::Rect;

use crate::app::{InspectorTab, PaneId};

/// The content controlled by a vertical scrollbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Track {
    /// Worker board.
    Team,
    /// Bottom-relative worker activity.
    Timeline,
    /// Command and settings lists.
    Palette,
    /// Session list and search results.
    Sessions,
    /// Slash completions.
    Slash,
    /// Pending requests.
    Inbox,
    /// Selected inbox request details.
    InboxDetail,
    /// Patch or policy audit viewport.
    Inspector,
    /// Approval or question body.
    Review,
}

/// Detail pages inside an individual worker.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerPage {
    /// Redacted activity log.
    #[default]
    Activity,
    /// Files and conflicting edits.
    Files,
    /// Recent peer messages.
    Messages,
}

/// Every interactive UI region targetable by SGR mouse clicks, hovers, drags, and scrolls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegionId {
    /// Open the active tab’s control panel.
    Manage,
    /// Select a control panel action.
    ManageItem(usize),
    /// Navigate control panel actions.
    ManageStep(bool),
    /// Apply the pending change.
    ManageConfirm,
    /// Scrollable team board.
    WorkerBoard,
    /// Copy the selected activity log.
    WorkerCopy,
    /// Change the visible worker detail.
    WorkerPage(WorkerPage),
    /// Go to start or resume following.
    WorkerEnd(bool),
    /// Scrollbar and the last reachable position.
    Track(Track, usize),
    /// Open the workspace menu.
    Menu,
    /// Scroll the workspace menu.
    MenuStep(bool),
    /// Inert popup interior.
    Surface,
    /// Close the topmost dialog.
    CloseModal,
    /// Switch between a compact modal and the full terminal.
    ZoomModal,
    /// Position the composer caret.
    InputText,
    /// Queue the composer while a turn is running.
    QueueInput,
    /// Store a note without sending it.
    SaveDraft,
    /// Toggle microphone capture.
    Dictate,
    /// Copy the latest response.
    CopyLatest,
    /// Select an original byte range in a wrapped question.
    QuestionText(usize, usize),
    /// Copy the question (None) or one Markdown snippet, without answering.
    CopyQuestion(Option<usize>),
    /// Select or toggle a question choice.
    QuestionChoice(usize),
    /// Send the current answer or denial reason.
    ConfirmReply,
    /// Skip a question or return to the approval choices.
    CancelReply,
    /// Dismiss the current inbox card.
    DismissCard,
    /// Scrollable request description.
    InboxBody,
    /// Move through inbox actions without executing them.
    InboxStep(bool),
    /// Open the searchable view of this tab.
    Browse,
    /// Select a filtered result.
    BrowseRow(usize),
    /// Copy full detail text.
    BrowseCopy,
    /// Cycle between a tool’s output, request and combined transcript.
    BrowsePart,
    /// Open selection or save source.
    BrowseOpen,
    /// Return to the pane.
    BrowseClose,
    /// Selectable detail viewport.
    BrowseText,
    /// Jump within the detail viewport.
    BrowseTrack,
    /// Scroll to a standing approval.
    GrantPage(usize),
    /// Review the full scope of an approval.
    GrantRow(usize),
    /// Refresh X-Ray from disk.
    ReloadSources,
    /// Edit the selected source.
    EditSource,
    /// Inspect a decision.
    AuditRow(usize),
    /// Inspect a child without switching away from the parent turn.
    InspectWorker(epicradle_types::SessionId),
    /// Copy a tool name and JSON arguments.
    CopyToolCall(usize),
    /// Copy only the tool result.
    CopyToolOutput(usize),
    /// Copy an entire entry.
    CopyAnswer(usize),
    /// Copy a fenced block from the original response.
    CopyCode(usize, usize),
    /// Open a fenced block in its own scrollable reader.
    ExpandCode(usize, usize),
    /// Entry and original byte range of a displayed response row.
    AnswerText(usize, usize, usize),
    /// Expand a run of adjacent calls, keyed by the first transcript entry.
    ToolGroup(usize),
    /// Browse requests and output in this chat.
    Tools,
    /// Inspect the request for this result.
    InspectTool(usize),
    /// Show or hide the inspector beside chat.
    FocusChat,
    /// Search prompt history.
    Prompts,
    /// Jump to the previous or next prompt.
    CyclePrompt(bool),
    /// Focus a workspace pane.
    Pane(PaneId),
    /// Toggle between `Workspace` and `Raw` mode (`Raw ⌃G`).
    ModeToggle,
    /// Cycle `ApprovalMode` (`Ask` → `Plan` → `Auto`) from the header badge.
    PolicyCycle,
    /// Click security / sandbox badge to jump directly to the Policy tab.
    SecurityBadge,
    /// Click header `[⌘ Palette ⌃K]` button.
    OpenPalette,
    /// Pick session models.
    OpenModels,
    /// Open speech settings from the status bar.
    OpenVoice,
    /// Click header `[◎ ⌃O]` sessions switcher button.
    OpenSessions,
    /// Cycle semantic theme (`Dark` / `Light` / `Contrast`).
    ThemeCycle,
    /// Toggle sandboxed shell drawer (`Ctrl+T`).
    ShellDrawerToggle,
    /// Hover/drag the vertical splitter between Conversation and Inspector.
    VerticalSplitter,
    /// Hover/drag the horizontal splitter between Conversation and Composer.
    HorizontalSplitter,
    /// Switch inspector drawer tab.
    InspectorTab(InspectorTab),
    /// Click a transcript item (selects it, and toggles collapse on Thinking/Tool cards).
    TranscriptEntry(usize),
    /// Click `[↓ Follow]` badge when scrolled up to resume tailing.
    FollowLastButton,
    /// Click a quick-action starter chip on the welcome card.
    QuickAction(usize),
    /// Click along the conversation scrollbar track to jump scroll offset.
    ConvScrollbarTrack,
    /// Click Composer `[Send]` / `[Stop]` button.
    ComposerSendOrCancel,
    /// Click `[revoke]` beside a standing approval in the Policy tab.
    RevokeGrant(usize),
    /// Click Composer `[+ New chat]` button.
    ComposerClear,
    /// Click Composer `[↺ Rewind]` button.
    ComposerRewind,
    /// Click an autocomplete entry in the `/` slash popup.
    SlashPopupItem(usize),
    /// Click a row in the X-Ray Provenance table.
    ProvenanceRow(usize),
    /// Select a captured diff in the Diffs tab.
    DiffSelect(usize),
    /// Click `[↺ Rewind Last]` inside the Diffs tab.
    DiffRewindButton,
    /// Click `[Trust: Trusted/Untrusted]` toggle in the Policy tab.
    ToggleTrustButton,
    /// Click an event row inside the Events tab.
    EventRow(usize),
    /// Click `[⑂ Fork @Seq]` inside the Events tab.
    ForkAtEventButton,
    /// Click a ranked file row in the Code/MCP tab.
    RepoMapRow(usize),
    /// Scroll the source preview or symbol detail independently of its file list.
    CodeDetail,
    /// Click `[↻ Map]` in the Code/MCP tab.
    RefreshRepoMapButton,
    /// Click `[⚑ Diag]` in the Code/MCP tab.
    RunDiagnosticsButton,
    /// Click a Spec DAG node row inside the Swarm tab.
    SwarmNodeRow(usize),
    /// Explain a separate manual task graph before launching.
    ManualSwarm,
    /// Cycle between diagrams in this chat.
    CycleDiagram(bool),
    /// Toggle Mermaid text.
    DiagramSource,
    /// Copy the selected Mermaid definition.
    CopyDiagram,
    /// Return to worker activity.
    CloseDiagram,
    /// Launch the manual plan from its preview.
    RunSwarmButton,
    /// Click `[⑂ Mermaid]` inside the Swarm tab.
    ExportSwarmMermaidButton,
    /// Click `[Clear]` inside the Sandboxed Shell Drawer.
    ShellDrawerClear,
    /// Scroll through shell output.
    ShellOutput,
    /// Click `[× Hide]` inside the Sandboxed Shell Drawer.
    ShellDrawerClose,
    /// Click an approval modal action button.
    ApproveButton(ApprovalDecision),
    /// Click `[r] Deny and say why` in the approval modal.
    DenyWithReason,
    /// Click `[u]` in the approval modal of a tainted chat to treat the chat as clean.
    UntaintChat,
    /// Click the "approval waiting" label on the composer to bring up a held prompt.
    HeldPrompt,
    /// Click a queued message to take it back into the composer.
    QueuedEdit(usize),
    /// Click `[×]` to drop a queued message.
    QueuedRemove(usize),
    /// Click a `#` draft to take it back into the composer.
    DraftEdit(usize),
    /// Click `[×]` to drop a `#` draft.
    DraftRemove(usize),
    /// Click an item inside the `Ctrl+K` command palette.
    PaletteItem(usize),
    /// Click a session row inside the `Ctrl+O` session switcher modal.
    SessionItem(usize),
    /// Click an FTS5 search hit row inside the `Ctrl+O` session switcher modal.
    SessionSearchHit(usize),
    /// Click `[+ New Session]` inside the session switcher modal.
    NewSessionButton,
    /// Transparent full-screen modal backdrop (clicks outside dismiss non-blocking modals).
    ModalBackdrop,
    /// Click header `[★ ⌃B]` / `[★N ⌃B]` pill to toggle the `Ctrl+B` `ActionCard` Inbox modal.
    OpenInbox,
    /// Click a pending card row inside the `Ctrl+B` Inbox modal.
    InboxCardRow(usize),
    /// Click an action option button on the selected Inbox card.
    InboxOptionButton(usize),
    /// Click `[📋 Briefing]` inside Inbox or Mesh view.
    InboxBriefingButton,
    /// Click `[↻ Refresh]` to reload V2 control-plane state from `KernelService`.
    RefreshControlPlaneButton,
    /// Click a Crewmate row inside the `Crew` Inspector tab.
    CrewmateRow(usize),
    /// Click `[→ Front Desk]` to switch to the selected Crewmate's Front Desk session.
    OpenCrewmateFrontDesk,
    /// Click a persistent `MemoryFact` row inside the `Crew` Inspector tab.
    MemoryFactRow(usize),
    /// Click `[↑ Promote]` to promote the selected `MemoryFact`.
    PromoteMemoryButton,
    /// Click a `Mission` row inside the `Missions` Inspector tab.
    MissionRow(usize),
    /// Click `[▶ Run/Resume]` to run or resume the selected `Mission`.
    RunMissionButton,
    /// Click a `Schedule` row inside the `Missions` Inspector tab.
    ScheduleRow(usize),
    /// Click `[⚡ Tick]` to trigger an immediate schedule check.
    TickScheduleButton,
    /// Click an `Artifact` row inside the `Missions` Inspector tab.
    ArtifactRow(usize),
    /// Click `[🚀 Deploy]` to propose a `DeployPlan` for the selected `Artifact`.
    DeployArtifactButton,
    /// Click `[♻ Reap]` to reap expired active deployments.
    ReapDeploymentsButton,
    /// Click a `MeshNode` row inside the `Mesh` Inspector tab.
    MeshNodeRow(usize),
}

/// Ordered list of `(bounding_rect, region)` pairs scanned in reverse z-order.
#[derive(Debug, Default, Clone)]
pub struct HitMap {
    regions: Vec<(Rect, RegionId)>,
}

impl HitMap {
    /// Clears registered regions before drawing the next frame.
    pub fn clear(&mut self) {
        self.regions.clear();
    }

    /// Registers an interactive bounding box (later registrations sit higher in z-order).
    pub fn push(&mut self, rect: Rect, id: RegionId) {
        if rect.width > 0 && rect.height > 0 {
            self.regions.push((rect, id));
        }
    }

    /// Finds the topmost region containing `(col, row)`.
    pub fn hit_test(&self, col: u16, row: u16) -> Option<RegionId> {
        self.regions.iter().rev().find_map(|(rect, id)| {
            let within_x = col >= rect.x && col < rect.x.saturating_add(rect.width);
            let within_y = row >= rect.y && row < rect.y.saturating_add(rect.height);
            (within_x && within_y).then_some(*id)
        })
    }

    /// Returns the bounding box of the most recently registered region matching `id`.
    pub fn rect_of(&self, id: RegionId) -> Option<Rect> {
        self.regions
            .iter()
            .rev()
            .find_map(|(rect, reg)| (*reg == id).then_some(*rect))
    }
}
