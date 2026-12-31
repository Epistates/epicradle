//! Expanded inspector. A snapshot keeps the selection stable while events arrive.
//! Large payloads (events, diffs and symbols) are resolved only on selection.
use super::{
    Block, BorderType, Clear, Command, Constraint, ContextBundle, EventRecord, Frame, HarnessTree,
    InspectorTab, Layout, Line, List, ListItem, ListState, Message, Model, NodeCapabilities,
    PaneId, Position, Rect, RegionId, Style, Theme, TranscriptKind, UiMode, UnicodeSegmentation,
    UnicodeWidthStr, activity, audit_badge, cell_prefix, cell_rows, cells, grant_text, markdown,
    team,
};
use epicradle_harness::edit::SourceEdit;
use epicradle_types::{MissionChange, MissionId};
use jiff::Timestamp;

#[derive(Debug, Clone)]
struct MissionDraft {
    title: String,
    id: MissionId,
    at: Timestamp,
    field: MissionChange,
    original: String,
}
impl MissionDraft {
    fn parse(&self, text: &str) -> Option<MissionChange> {
        Some(match self.field {
            MissionChange::Title(_) => MissionChange::Title(text.to_owned()),
            MissionChange::Goal(_) => MissionChange::Goal(text.to_owned()),
            MissionChange::Concurrency(_) => MissionChange::Concurrency(text.trim().parse().ok()?),
            MissionChange::Retries(_) => MissionChange::Retries(text.trim().parse().ok()?),
            _ => return None,
        })
    }
}
use ratatui::widgets::{Scrollbar, ScrollbarOrientation, ScrollbarState};

#[derive(Debug, Clone)]
struct Item {
    title: String,
    body: String,
    jump: Option<RegionId>,
}

#[derive(Debug, Clone, Copy)]
enum ToolPart {
    Output,
    Call,
    Both,
}

impl ToolPart {
    fn cycle(self, forward: bool) -> Self {
        use ToolPart::{Both, Call, Output};
        match (self, forward) {
            (Output, true) | (Both, false) => Call,
            (Call, true) | (Output, false) => Both,
            (Both, true) | (Call, false) => Output,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Output => " ← Output → ",
            Self::Call => " ← Call → ",
            Self::Both => " ← Both → ",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct Browser {
    items: Vec<Item>,
    tool_part: Option<ToolPart>,
    snippet: Option<String>,
    document: Option<markdown::Document>,
    line_numbers: Vec<usize>,
    matches: Vec<usize>,
    query: String,
    list: ListState,
    text: String,
    scroll: usize,
    editor: Option<SourceEdit>,
    mission: Option<MissionDraft>,
    cursor: usize,
    discard: bool,
    follow: bool,
    notice: String,
    viewport: Rect,
    rows: Vec<(usize, usize)>,
    width: u16,
    selection: Option<(usize, usize)>,
    dragging: bool,
}

impl Model {
    pub(super) fn mission_result(
        &mut self,
        id: MissionId,
        at: Timestamp,
        change: &MissionChange,
        result: &Result<(), String>,
    ) {
        if let Some(b) = &mut self.browser
            && let Some(m) = &b.mission
            && m.id == id
            && m.at == at
            && m.parse(&b.text).as_ref() == Some(change)
        {
            if let Err(err) = result {
                b.notice.clone_from(err);
            } else {
                self.browser = None;
            }
        }
    }

    fn catalog(&self) -> Vec<Item> {
        use RegionId as R;
        let mut items = vec![];
        let mut add = |title, body, jump| items.push(Item { title, body, jump });
        let cp = &self.control_plane;
        match self.inspector_tab {
            InspectorTab::ContextXRay => {
                for (i, r) in self.context_bundle.census.provenance.iter().enumerate() {
                    add(
                        format!("{} · {} · {}", r.target_path, r.format, r.source_path),
                        String::new(),
                        Some(R::ProvenanceRow(i)),
                    );
                }
                add(
                    "Compiled system prompt".into(),
                    self.context_bundle.cached_prefix.clone(),
                    None,
                );
                for chunk in &self.context_bundle.dynamic_context {
                    add(
                        format!("Context · {} · {:?}", chunk.label, chunk.trust),
                        chunk.content.clone(),
                        None,
                    );
                }
            }
            InspectorTab::Diffs => {
                for (i, d) in self.diffs.iter().enumerate().rev() {
                    add(
                        format!("#{}  {}  {}", i + 1, d.path().unwrap_or_default(), d.label),
                        String::new(),
                        Some(R::DiffSelect(i)),
                    );
                }
            }
            InspectorTab::Policy => {
                let s = &self.policy_snapshot;
                for a in s.recent_audits.iter().rev() {
                    let badge = audit_badge(a.effect, a.settled).0;
                    add(
                        format!("{badge}  {}  {}", a.tool_name, a.target),
                        format!(
                            "{} · {badge} · {} µs\n{}\n\n{}\n\nMatched policies\n{}\n\nTainted · {}",
                            a.tool_name,
                            a.eval_micros,
                            a.target,
                            a.reason,
                            a.matched_policies.join("\n"),
                            a.tainted
                        ),
                        None,
                    );
                }
                for (i, g) in self.grants.iter().enumerate() {
                    add(
                        format!("Approval · {}", grant_text(g)),
                        grant_text(g),
                        Some(R::GrantPage(i)),
                    );
                }
                add(
                    "Workspace trust & sandbox".into(),
                    format!(
                        "{}\nRepository trusted · {}\nEnterprise lock · {}\nConfidential data · {}\nTainted · {}\nRedactions · {}\nDeclassifications · {}\nPolicies · {}\n\n{}",
                        s.sandbox_label,
                        s.repo_trusted,
                        s.enterprise_locked,
                        s.confidential_data,
                        s.tainted,
                        s.redactions,
                        s.declassifications,
                        s.total_policies,
                        s.trust_note.as_deref().unwrap_or_default()
                    ),
                    None,
                );
            }
            InspectorTab::Events => {
                for (i, e) in self.events.iter().enumerate().rev() {
                    add(
                        format!("#{}  {}", e.seq, e.kind_name),
                        String::new(),
                        Some(R::EventRow(i)),
                    );
                }
            }
            InspectorTab::CodeIntel => {
                for d in &self.diagnostics {
                    add(
                        format!("{:?}  {}:{}", d.severity, d.file, d.line),
                        d.message.clone(),
                        None,
                    );
                }
                for (i, f) in self.repo_map.ranked_files.iter().enumerate() {
                    add(
                        format!("{} · {} symbols", f.path, f.symbols.len()),
                        String::new(),
                        Some(R::RepoMapRow(i)),
                    );
                }
                for s in &self.mcp_snapshot.servers {
                    add(
                        format!("MCP · {}", s.name),
                        format!(
                            "Enabled · {}\nTrusted · {}\nConnected · {}\nTools · {}",
                            s.enabled, s.trusted, s.connected, s.tool_count
                        ),
                        None,
                    );
                }
            }
            InspectorTab::Swarm => {
                if self.has_team() {
                    for row in team::rows(
                        &self.workers.team,
                        self.session_id,
                        jiff::Timestamp::now(),
                        usize::MAX,
                    ) {
                        add(row.text.clone(), row.text, row.worker.map(R::InspectWorker));
                    }
                }
                if self.workers.selected.is_some() {
                    add(
                        "Worker timeline".into(),
                        self.workers.timeline.clone(),
                        None,
                    );
                }
                for (id, label, _) in &self.workers.rows {
                    add(
                        format!("Worker · {label}"),
                        format!("{label}\nSession · {id}\n\nOpen to follow activity."),
                        Some(R::InspectWorker(*id)),
                    );
                }
                if let Some(dag) = &self.swarm_dag {
                    for (i, n) in dag.nodes.iter().enumerate() {
                        add(
                            format!("{} · {}", n.status.label(), n.title),
                            format!(
                                "{} · {}\nDepends on · {}\n\n{}\n\n{}\n{}",
                                n.id,
                                n.role.label(),
                                n.depends_on.join(", "),
                                n.prompt,
                                n.output_summary.as_deref().unwrap_or_default(),
                                n.error.as_deref().unwrap_or_default()
                            ),
                            Some(R::SwarmNodeRow(i)),
                        );
                    }
                }
            }
            InspectorTab::Crew => {
                for (i, c) in cp.crewmates.iter().enumerate() {
                    add(
                        format!("{} · {} · {:?}", c.slug, c.display_name, c.status),
                        format!(
                            "{} · {}\n{}\n{}\nDaily budget · {}\n\n{}",
                            c.display_name,
                            c.model,
                            c.workspace.display(),
                            c.front_desk_session_id,
                            c.daily_budget_usd
                                .map_or_else(|| "Unlimited".into(), |b| format!("${b:.2}")),
                            c.role
                        ),
                        Some(R::CrewmateRow(i)),
                    );
                }
                for (i, f) in cp.memory_facts.iter().enumerate() {
                    add(
                        format!("Memory · {} · {:?}", f.key, f.tier),
                        format!(
                            "{:?} · {:?} · {:?}\nSource · {:?} / {:?}\n{}\n\n{}",
                            f.status,
                            f.trust,
                            f.tier,
                            f.source_session_id,
                            f.source_seq,
                            f.linked_paths.join("\n"),
                            f.content
                        ),
                        Some(R::MemoryFactRow(i)),
                    );
                }
            }
            InspectorTab::Missions => {
                for (i, m) in cp.missions.iter().enumerate() {
                    add(
                        format!("Mission · {} · {:?}", m.slug, m.status),
                        format!(
                            "{}\n{} verification receipts\n\n{}",
                            m.title,
                            m.verification_receipts.len(),
                            m.goal
                        ),
                        Some(R::MissionRow(i)),
                    );
                }
                for (i, s) in cp.schedules.iter().enumerate() {
                    add(
                        format!("Schedule · {} · {:?}", s.slug, s.status),
                        format!("{}\n{:?}\n\n{}", s.title, s.trigger, s.prompt_template),
                        Some(R::ScheduleRow(i)),
                    );
                }
                for (i, a) in cp.artifacts.iter().enumerate() {
                    add(
                        format!("Artifact · {} v{}", a.slug, a.version),
                        format!(
                            "{}\n{} · {} bytes\n{}",
                            a.title,
                            a.media_type,
                            a.size_bytes,
                            a.blob_hash.as_str()
                        ),
                        Some(R::ArtifactRow(i)),
                    );
                }
                for d in &cp.deployments {
                    add(
                        format!("Deployment · {} · {:?}", d.artifact_slug, d.status),
                        format!(
                            "v{} · {:?}\nTTL · {} seconds\nEstimated monthly cost · {} cents\n{}",
                            d.artifact_version,
                            d.target,
                            d.ttl_seconds,
                            d.estimated_monthly_cents,
                            d.preview_url.as_deref().unwrap_or_default()
                        ),
                        None,
                    );
                }
            }
            InspectorTab::Mesh => {
                let capabilities = |c: &NodeCapabilities| {
                    format!(
                        "{} / {} · {} slots\nSandbox · {}\nTags · {}\nModels · {}",
                        c.os,
                        c.arch,
                        c.max_concurrent_slots,
                        c.sandbox_backend,
                        c.tags.join(", "),
                        c.models.join(", ")
                    )
                };
                if let Some(c) = &cp.local_capabilities {
                    add("This machine".into(), capabilities(c), None);
                }
                for (i, n) in cp.mesh_nodes.iter().enumerate() {
                    add(
                        format!("Peer · {} · {:?}", n.slug, n.status),
                        format!(
                            "{} · {:?}\n{} active · last seen {}\n{}",
                            n.display_name,
                            n.trust,
                            n.active_slots,
                            n.last_seen_at,
                            capabilities(&n.capabilities)
                        ),
                        Some(R::MeshNodeRow(i)),
                    );
                }
                for p in &cp.shared_principals {
                    add(
                        format!("Principal · {} · {:?}", p.human_id, p.role),
                        format!("Allowed crewmates\n{}", p.allowed_crewmates.join("\n")),
                        None,
                    );
                }
                for b in &cp.channel_bridges {
                    add(
                        format!("Channel · {} · {}", b.slug, b.kind.as_str()),
                        format!("Active · {}", b.active),
                        None,
                    );
                }
            }
        }
        items
    }

    pub(super) fn browse_tools(&mut self, request: Option<usize>) {
        let items = self
            .entries
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(i, e)| {
                let TranscriptKind::Tool {
                    is_error,
                    duration_ms,
                    ..
                } = e.kind
                else {
                    return None;
                };
                let state = if is_error { "Failed · " } else { "" };
                Some(Item {
                    title: format!("{state}{} · {}", e.title, activity::duration(duration_ms)),
                    body: String::new(),
                    jump: Some(RegionId::TranscriptEntry(i)),
                })
            })
            .collect();
        let mut browser = Browser {
            items,
            tool_part: Some(if request.is_some() {
                ToolPart::Call
            } else {
                ToolPart::Output
            }),
            ..Browser::default()
        };
        browser.matches = (0..browser.items.len()).collect();
        let index = request.and_then(|idx| {
            browser
                .items
                .iter()
                .position(|item| item.jump == Some(RegionId::TranscriptEntry(idx)))
        });
        browser.select(self, index.unwrap_or_default());
        self.browser = Some(browser);
    }

    pub(super) fn browse_at(&mut self, i: usize) {
        self.active_pane = PaneId::Inspector;
        self.browse();
        if let Some(mut b) = self.browser.take() {
            b.select(self, i);
            self.browser = Some(b);
        }
    }
    pub(super) fn browse(&mut self) {
        let mut b = Browser {
            items: self.catalog(),
            ..Browser::default()
        };
        b.filter(self);
        let selected = match self.inspector_tab {
            InspectorTab::ContextXRay => self
                .provenance_state
                .selected()
                .map(RegionId::ProvenanceRow),
            InspectorTab::Diffs => Some(RegionId::DiffSelect(self.selected_diff)),
            InspectorTab::Events => Some(RegionId::EventRow(self.selected_event)),
            InspectorTab::CodeIntel => Some(RegionId::RepoMapRow(self.selected_map_file)),
            InspectorTab::Crew => Some(RegionId::CrewmateRow(self.selected_crewmate)),
            InspectorTab::Missions => Some(RegionId::MissionRow(self.selected_mission)),
            InspectorTab::Mesh => Some(RegionId::MeshNodeRow(self.selected_mesh_node)),
            InspectorTab::Swarm if self.workers.selected.is_none() => {
                Some(RegionId::SwarmNodeRow(self.selected_swarm_node))
            }
            _ => None,
        };
        if let Some(i) = b
            .items
            .iter()
            .position(|item| item.jump.is_some() && item.jump == selected)
        {
            b.select(self, i);
        }
        self.browser = Some(b);
    }
}

impl Browser {
    pub(super) fn snippet(text: &str, language: &str, theme: Theme) -> Self {
        Self {
            snippet: Some(language.to_owned()),
            document: Some(markdown::Document::snippet(text, language, theme)),
            text: text.to_owned(),
            ..Self::default()
        }
    }
    fn item(&self) -> Option<&Item> {
        self.items.get(*self.matches.get(self.list.selected()?)?)
    }
    fn filter(&mut self, m: &Model) {
        if self.tool_part.is_none()
            && m.inspector_tab == InspectorTab::ContextXRay
            && self.query.starts_with('+')
        {
            self.matches.clear();
            self.select(m, 0);
            return;
        }
        let q = self.query.to_lowercase();
        self.matches = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, a)| {
                q.is_empty()
                    || a.title.to_lowercase().contains(&q)
                    || a.body.to_lowercase().contains(&q)
                    || match a.jump {
                        Some(RegionId::RepoMapRow(i)) => {
                            m.repo_map.ranked_files.get(i).is_some_and(|f| {
                                f.symbols
                                    .iter()
                                    .any(|s| s.signature.to_lowercase().contains(&q))
                            })
                        }
                        Some(RegionId::ProvenanceRow(i)) => m
                            .context_bundle
                            .census
                            .provenance
                            .get(i)
                            .and_then(|r| m.harness_tree.get(&r.target_path))
                            .is_some_and(|s| s.to_lowercase().contains(&q)),
                        Some(RegionId::DiffSelect(i)) => m.diffs[i].unified.contains(&self.query),
                        Some(RegionId::TranscriptEntry(i)) => {
                            let e = &m.entries[i];
                            matches!(&e.kind, TranscriptKind::Tool { name, .. } if name.to_lowercase().contains(&q))
                                || e.body.contains(&self.query)
                        }
                        _ => false,
                    }
            })
            .map(|(i, _)| i)
            .collect();
        self.select(m, 0);
    }
    fn select(&mut self, m: &Model, i: usize) {
        self.list
            .select((!self.matches.is_empty()).then(|| i.min(self.matches.len() - 1)));
        self.rows.clear();
        self.scroll = 0;
        self.selection = None;
        self.dragging = false;
        self.notice.clear();
        self.follow = false;
        self.document = None;
        let Some(a) = self.item() else {
            self.text.clear();
            return;
        };
        self.text = match a.jump {
            Some(RegionId::TranscriptEntry(i)) => {
                let e = &m.entries[i];
                match (&e.kind, self.tool_part) {
                    (TranscriptKind::Tool { detail, .. }, Some(ToolPart::Output)) => detail.clone(),
                    (TranscriptKind::Tool { request, .. }, Some(ToolPart::Call)) => request.clone(),
                    _ => e.body.clone(),
                }
            }
            Some(RegionId::ProvenanceRow(i)) => {
                let r = &m.context_bundle.census.provenance[i];
                m.harness_tree
                    .get(&r.target_path)
                    .unwrap_or_default()
                    .to_owned()
            }
            Some(RegionId::DiffSelect(i)) => m.diffs[i].unified.clone(),
            Some(RegionId::EventRow(i)) => m
                .events
                .get(i)
                .filter(|e| a.title == format!("#{}  {}", e.seq, e.kind_name))
                .map_or_else(
                    || "Event history shifted. Reopen Events.".into(),
                    EventRecord::pretty_json,
                ),
            Some(RegionId::RepoMapRow(i)) => m.repo_map.ranked_files.get(i).map_or_default(|f| {
                format!(
                    "{} · {}\n\n{}",
                    f.path,
                    f.language,
                    f.symbols
                        .iter()
                        .map(|s| format!("L{:<5}  {}", s.line, s.signature))
                        .collect::<Vec<_>>()
                        .join("\n")
                )
            }),
            _ => a.body.clone(),
        };
        if self.tool_part.is_some()
            && !self.query.is_empty()
            && let Some(at) = self.text.find(&self.query)
        {
            self.cursor = at;
            self.selection = Some((at, at + self.query.len()));
            self.follow = true;
        }
        if matches!(self.tool_part, Some(ToolPart::Call)) {
            self.document = Some(markdown::Document::snippet(&self.text, "json", m.theme));
        } else if self.tool_part.is_none() && m.inspector_tab == InspectorTab::ContextXRay {
            self.document = Some(markdown::Document::source(&self.text, m.theme));
        }
    }
}

impl Model {
    pub(super) fn inspector_input(&mut self, msg: &Message) -> Option<Vec<Command>> {
        use Message as M;
        if self.pending_approval.is_some()
            || self.pending_question.is_some()
            || self.palette_open
            || self.inbox_modal_open
            || self.sessions_modal_open
        {
            return None;
        }
        if self.browser.is_none() {
            if let M::MouseScroll { col, row, down } = msg
                && let Some(region) = self.hitmap.hit_test(*col, *row)
            {
                let step = |i: usize, n: usize| {
                    if *down {
                        (i + 1).min(n.saturating_sub(1))
                    } else {
                        i.saturating_sub(1)
                    }
                };
                let cp = &self.control_plane;
                let message = match region {
                    RegionId::CodeDetail | RegionId::Track(super::Track::Inspector, _)
                        if matches!(
                            self.inspector_tab,
                            InspectorTab::CodeIntel | InspectorTab::ContextXRay
                        ) =>
                    {
                        self.inspector_scroll = if *down {
                            self.inspector_scroll.saturating_add(3)
                        } else {
                            self.inspector_scroll.saturating_sub(3)
                        };
                        return Some(vec![]);
                    }
                    RegionId::MemoryFactRow(_) => Some(M::SelectMemoryFact(step(
                        self.selected_memory_fact,
                        cp.memory_facts.len(),
                    ))),
                    RegionId::ScheduleRow(_) => Some(M::SelectSchedule(step(
                        self.selected_schedule,
                        cp.schedules.len(),
                    ))),
                    RegionId::ArtifactRow(_) => Some(M::SelectArtifact(step(
                        self.selected_artifact,
                        cp.artifacts.len(),
                    ))),
                    RegionId::RevokeGrant(_) | RegionId::GrantRow(_) => {
                        self.grant_offset = step(self.grant_offset, self.grants.len());
                        return Some(vec![]);
                    }
                    RegionId::AuditRow(_) | RegionId::DiffSelect(_) => {
                        self.active_pane = PaneId::Inspector;
                        None
                    }
                    _ => None,
                };
                if let Some(message) = message {
                    return Some(self.update(message));
                }
            }
            if self.active_pane == PaneId::Inspector
                && self.inspector_tab == InspectorTab::Diffs
                && self.mode == UiMode::Workspace
            {
                match msg {
                    M::CursorLeft => {
                        return Some(
                            self.update(M::SelectDiff(self.selected_diff.saturating_sub(1))),
                        );
                    }
                    M::CursorRight => {
                        return Some(self.update(M::SelectDiff(self.selected_diff + 1)));
                    }
                    M::MouseScroll { col, row, down }
                        if matches!(
                            self.hitmap.hit_test(*col, *row),
                            Some(RegionId::DiffSelect(_))
                        ) =>
                    {
                        return Some(self.update(if *down {
                            M::CursorLeft
                        } else {
                            M::CursorRight
                        }));
                    }
                    _ => {}
                }
            }
            return None;
        }
        if !matches!(
            msg,
            M::InputChar(_)
                | M::Paste(_)
                | M::InputBackspace
                | M::InputDelete
                | M::CursorLeft
                | M::CursorRight
                | M::CursorHome
                | M::CursorEnd
                | M::FollowLast
                | M::ScrollUp
                | M::ScrollDown
                | M::PageTranscript(_)
                | M::MouseScroll { .. }
                | M::MouseClick { .. }
                | M::MouseDrag { .. }
                | M::MouseUp
                | M::KillLine
                | M::DeleteWord
                | M::Submit
                | M::InputNewline
                | M::CopyLatest
                | M::SaveSource
                | M::BrowseInspector
                | M::CancelOrDismiss
                | M::Quit
                | M::CyclePane
                | M::ToggleMode
                | M::TogglePalette
                | M::ToggleInboxModal
                | M::ToggleShellDrawer
                | M::OpenPrompts
                | M::OpenTools
                | M::ToggleFocus
                | M::ShowToolCalls(_)
                | M::OpenSessionsModal
                | M::SelectInspectorTab(_)
                | M::RefreshControlPlane
                | M::CyclePrompt(_)
        ) {
            return None;
        }
        let mut b = self.browser.take()?;
        let mut cmds = vec![];
        let pos = b.list.selected().unwrap_or(0);
        let editing = b.editor.is_some() || b.mission.is_some();
        let mut action = msg.clone();
        if let M::MouseClick { col, row } = msg {
            action = match self.hitmap.hit_test(*col, *row) {
                Some(RegionId::BrowseRow(i)) => {
                    b.select(self, i);
                    M::MouseUp
                }
                Some(RegionId::Dictate) => {
                    self.browser = Some(b);
                    return Some(self.update(M::Dictate));
                }
                Some(RegionId::BrowseCopy) => M::CopyLatest,
                Some(RegionId::BrowsePart) => M::CursorRight,
                Some(RegionId::BrowseClose) => M::CancelOrDismiss,
                Some(RegionId::BrowseOpen) => {
                    if editing {
                        M::SaveSource
                    } else {
                        M::Submit
                    }
                }
                Some(RegionId::BrowseText) => {
                    let at = b.point(*col, *row);
                    b.dragging = true;
                    b.selection = Some((at, at));
                    b.cursor = at;
                    self.browser = Some(b);
                    return Some(cmds);
                }
                Some(RegionId::BrowseTrack) => {
                    b.seek(*row);
                    M::MouseUp
                }
                _ => M::MouseUp,
            };
        }
        let page = usize::from(b.viewport.height.saturating_sub(1).max(1));
        match action {
            M::OpenTools if b.tool_part.is_some() => return Some(cmds),
            M::CursorLeft | M::CursorRight if b.tool_part.is_some() => {
                b.tool_part = b
                    .tool_part
                    .map(|p| p.cycle(matches!(action, M::CursorRight)));
                b.select(self, pos);
            }
            M::CancelOrDismiss | M::Quit | M::BrowseInspector => {
                if !editing {
                    return Some(cmds);
                }
                if b.changed() && !b.discard {
                    b.discard = true;
                    b.notice = "Unsaved changes · Esc again to discard · Ctrl+S to save".into();
                } else {
                    if b.mission.is_some() {
                        return Some(cmds);
                    }
                    b.editor = None;
                    b.discard = false;
                    b.select(self, pos);
                }
            }
            M::CopyLatest => {
                if !b.text.is_empty() {
                    cmds.push(Command::CopyText(b.text.clone()));
                }
            }
            M::MouseDrag { col, row } => {
                if b.dragging
                    && let Some((start, _)) = b.selection
                {
                    let end = b.point(col, row);
                    b.selection = Some((start, end));
                } else if self.hitmap.hit_test(col, row) == Some(RegionId::BrowseTrack) {
                    b.seek(row);
                }
            }
            M::MouseUp => {
                if std::mem::take(&mut b.dragging)
                    && let Some((a, z)) = b.selection
                    && a != z
                {
                    cmds.push(Command::CopyText(b.text[a.min(z)..a.max(z)].to_owned()));
                    b.cursor = z;
                }
                if !editing {
                    b.selection = None;
                }
            }
            M::MouseScroll { col, row, down } => {
                if !editing
                    && matches!(self.hitmap.hit_test(col, row), Some(RegionId::BrowseRow(_)))
                {
                    b.select(self, if down { pos + 1 } else { pos.saturating_sub(1) });
                } else {
                    b.scroll = if down {
                        b.scroll + 3
                    } else {
                        b.scroll.saturating_sub(3)
                    };
                }
            }
            M::PageTranscript(down) => {
                b.scroll = if down {
                    b.scroll + page
                } else {
                    b.scroll.saturating_sub(page)
                }
            }
            M::SaveSource if editing => {
                if let Some(m) = &b.mission {
                    if let Some(change) = m.parse(&b.text) {
                        cmds.push(Command::EditMission(m.id, m.at, change));
                        b.notice = "Saving…".into();
                    } else {
                        b.notice = "Enter a non-negative whole number".into();
                    }
                } else if let Some(edit) = &b.editor {
                    let mut edit = edit.clone();
                    edit.text.clone_from(&b.text);
                    cmds.push(Command::SaveSource(Box::new(edit)));
                }
            }
            _ if b.snippet.is_some() => match action {
                M::ScrollUp => b.scroll = b.scroll.saturating_sub(1),
                M::ScrollDown => b.scroll = b.scroll.saturating_add(1),
                M::CursorHome => b.scroll = 0,
                M::CursorEnd | M::FollowLast => b.scroll = b.rows.len(),
                _ => {}
            },
            _ if editing => b.edit(&action),
            M::InputChar(c) if !c.is_control() => {
                b.query.push(c);
                b.filter(self);
            }
            M::Paste(s) => {
                b.query.push_str(s.trim());
                b.filter(self);
            }
            M::InputBackspace => {
                b.query.pop();
                b.filter(self);
            }
            M::KillLine => {
                b.query.clear();
                b.filter(self);
            }
            M::ScrollUp => b.select(self, pos.saturating_sub(1)),
            M::ScrollDown => b.select(self, pos + 1),
            M::CursorHome => b.select(self, 0),
            M::CursorEnd | M::FollowLast => b.select(self, usize::MAX),
            M::Submit
                if b.tool_part.is_none()
                    && self.inspector_tab == InspectorTab::ContextXRay
                    && b.item().is_none()
                    && !b.query.is_empty() =>
            {
                match SourceEdit::new_skill(b.query.trim_start_matches('+').trim()) {
                    Ok(edit) => {
                        b.rows.clear();
                        b.text.clone_from(&edit.text);
                        b.cursor = b.text.len();
                        b.editor = Some(edit);
                        b.notice.clear();
                        b.follow = true;
                    }
                    Err(e) => b.notice = e.to_string(),
                }
            }
            M::Submit => {
                if let Some(item) = b.item()
                    && let Some(region) = item.jump
                {
                    if let RegionId::TranscriptEntry(i) = region {
                        self.toggle_entry(i, true);
                        return Some(cmds);
                    } else if let RegionId::ProvenanceRow(i) = region {
                        cmds.push(Command::OpenSource(
                            self.context_bundle.census.provenance[i].clone(),
                        ));
                    } else if self
                        .catalog()
                        .iter()
                        .any(|a| a.jump == Some(region) && a.title == item.title)
                    {
                        return Some(self.handle_region_click(region, 0, 0));
                    } else {
                        b.notice = "Data changed · reopen the list".into();
                    }
                }
            }
            M::SelectInspectorTab(tab) => return Some(self.update(M::SelectInspectorTab(tab))),
            _ => {}
        }
        self.browser = Some(b);
        Some(cmds)
    }

    pub(crate) fn clipboard_status(&mut self, notice: String) {
        if let Some(b) = &mut self.browser {
            b.notice.clone_from(&notice);
        }
        self.status_line = notice;
    }
    pub(crate) fn source_opened(&mut self, result: Result<SourceEdit, String>) {
        if let Some(b) = &mut self.browser {
            match result {
                Ok(edit) => {
                    b.rows.clear();
                    b.text.clone_from(&edit.text);
                    b.selection = None;
                    b.editor = Some(edit);
                    b.cursor = 0;
                    b.scroll = 0;
                    b.notice.clear();
                }
                Err(e) => b.notice = e,
            }
        }
    }

    pub(crate) fn source_result(&mut self, result: Result<(ContextBundle, HarnessTree), String>) {
        match result {
            Ok((context, tree)) => {
                let path = self
                    .browser
                    .as_ref()
                    .and_then(|b| b.editor.as_ref())
                    .map(|e| e.path.clone());
                self.browser = None;
                self.context_bundle = context;
                self.harness_tree = tree;
                let records = &self.context_bundle.census.provenance;
                self.provenance_state.select(
                    records
                        .iter()
                        .position(|r| Some(&r.source_path) == path.as_ref())
                        .or_else(|| (!records.is_empty()).then_some(0)),
                );
                self.status_line = path.map_or_else(
                    || "X-Ray reloaded".into(),
                    |p| {
                        if p.ends_with("hooks.json") {
                            format!("Saved {p} · restart epiCradle to load hooks")
                        } else {
                            format!("Saved {p} · context reloaded")
                        }
                    },
                );
            }
            Err(e) => {
                if let Some(b) = &mut self.browser {
                    b.notice = e;
                } else {
                    self.status_line = e;
                }
            }
        }
    }
}

impl Browser {
    pub(super) fn mission(title: &str, id: MissionId, at: Timestamp, field: MissionChange) -> Self {
        let (name, text) = match &field {
            MissionChange::Title(v) => ("Title", v.clone()),
            MissionChange::Goal(v) => ("Goal description", v.clone()),
            MissionChange::Concurrency(n) => ("Parallel nodes", n.to_string()),
            MissionChange::Retries(n) => ("Retries", n.to_string()),
            _ => unreachable!(),
        };
        Self {
            mission: Some(MissionDraft {
                title: format!("{name} · {title}"),
                id,
                at,
                field,
                original: text.clone(),
            }),
            cursor: text.len(),
            selection: Some((0, text.len())),
            text,
            ..Self::default()
        }
    }
    fn changed(&self) -> bool {
        if let Some(m) = &self.mission {
            return m.original != self.text;
        }
        self.editor.as_ref().is_some_and(|e| e.text != self.text)
    }
    fn point(&self, x: u16, y: u16) -> usize {
        let row = usize::from(y.saturating_sub(self.viewport.y)) + self.scroll;
        let Some(&(a, z)) = self.rows.get(row) else {
            return self.text.len();
        };
        a + cell_prefix(
            &self.text[a..z],
            usize::from(x.saturating_sub(self.viewport.x)),
        )
        .len()
    }
    fn seek(&mut self, row: u16) {
        let h = usize::from(self.viewport.height);
        self.scroll = self.rows.len().saturating_sub(h)
            * usize::from(row.saturating_sub(self.viewport.y))
            / h.saturating_sub(1).max(1);
    }
    pub(super) fn voice_input(&self) -> (Option<&str>, &str, &str, bool) {
        let Some(edit) = &self.editor else {
            return (None, &self.query, "", false);
        };
        let (a, b) = self.selection.unwrap_or((self.cursor, self.cursor));
        (
            Some(&edit.path),
            &self.text[..a.min(b)],
            &self.text[a.max(b)..],
            a != b,
        )
    }

    fn edit(&mut self, msg: &Message) {
        use Message as M;
        self.discard = false;
        self.notice.clear();
        if let Some((a, z)) = self.selection.take()
            && a != z
            && matches!(
                msg,
                M::InputChar(_)
                    | M::Paste(_)
                    | M::Submit
                    | M::InputNewline
                    | M::InputDelete
                    | M::InputBackspace
            )
        {
            self.text.drain(a.min(z)..a.max(z));
            self.cursor = a.min(z);
            self.rows.clear();
            self.follow = true;
            if matches!(msg, M::InputDelete | M::InputBackspace) {
                return;
            }
        }
        let at = self.cursor;
        let before = &self.text[..at];
        let after = &self.text[at..];
        let prev = before
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(i, _)| i);
        let next = at + after.graphemes(true).next().map_or(0, str::len);
        let home = before.rfind('\n').map_or(0, |i| i + 1);
        let end = at + after.find('\n').unwrap_or(after.len());
        match msg {
            M::InputChar(c) if !c.is_control() => {
                self.text.insert(at, *c);
                self.cursor += c.len_utf8();
            }
            M::Paste(s) => {
                self.text.insert_str(at, s);
                self.cursor += s.len();
            }
            M::Submit | M::InputNewline => {
                self.text.insert(at, '\n');
                self.cursor += 1;
            }
            M::CyclePane => {
                self.text.insert(at, '\t');
                self.cursor += 1;
            }
            M::InputBackspace => {
                self.text.drain(prev..at);
                self.cursor = prev;
            }
            M::InputDelete => {
                self.text.drain(at..next);
            }
            M::KillLine => {
                self.text.drain(home..at);
                self.cursor = home;
            }
            M::CursorLeft => self.cursor = prev,
            M::CursorRight => self.cursor = next,
            M::CursorHome => self.cursor = home,
            M::CursorEnd | M::FollowLast => self.cursor = end,
            M::ScrollUp | M::ScrollDown => {
                let row = self
                    .rows
                    .partition_point(|&(a, _)| a <= at)
                    .saturating_sub(1);
                let dst = if *msg == M::ScrollUp {
                    row.saturating_sub(1)
                } else {
                    row + 1
                };
                if let (Some(&(start, _)), Some(&(a, z))) = (self.rows.get(row), self.rows.get(dst))
                {
                    self.cursor =
                        a + cell_prefix(&self.text[a..z], cells::width(&self.text[start..at]))
                            .len();
                }
            }
            _ => return,
        }
        if matches!(
            msg,
            M::InputChar(_)
                | M::Paste(_)
                | M::Submit
                | M::InputNewline
                | M::CyclePane
                | M::InputBackspace
                | M::InputDelete
                | M::KillLine
        ) {
            self.rows.clear();
        }
        self.selection = None;
        self.follow = true;
    }
}

impl Model {
    pub(super) fn render_browser(&mut self, frame: &mut Frame<'_>) {
        let mic_label = self.mic_label();
        let Some(browser) = &mut self.browser else {
            return;
        };
        let area = if browser.tool_part.is_some() {
            frame.area().centered(
                Constraint::Length(frame.area().width.min(128)),
                Constraint::Length(frame.area().height.saturating_sub(2).min(40)),
            )
        } else {
            frame.area().inner(ratatui::layout::Margin::new(1, 1))
        };
        let theme = self.theme;
        frame.render_widget(Clear, area);
        self.hitmap.clear();
        let editing = browser.editor.is_some() || browser.mission.is_some();
        let snippet = browser.snippet.is_some();
        let title = if let Some(language) = &browser.snippet {
            format!(" Code · {language} ")
        } else if let Some(m) = &browser.mission {
            format!(" {} {} ", m.title, if browser.changed() { "●" } else { "" })
        } else if let Some(e) = &browser.editor {
            format!(
                " {} {} {} ",
                if e.original.is_none() {
                    "Create"
                } else {
                    "Edit"
                },
                e.path,
                if browser.changed() { "●" } else { "" }
            )
        } else {
            format!(
                " {} · {} of {} ",
                if browser.tool_part.is_some() {
                    "Tools"
                } else {
                    self.inspector_tab.title()
                },
                browser.matches.len(),
                browser.items.len()
            )
        };
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme.active_border())
            .title(title);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if !snippet && browser.mission.is_none() && area.width >= 32 {
            let mic = Rect::new(area.right() - 10, area.y, 9, 1);
            frame.render_widget(
                Line::styled(
                    mic_label,
                    theme.pill_style(theme.secondary, self.hovered == Some(RegionId::Dictate)),
                )
                .centered(),
                mic,
            );
            self.hitmap.push(mic, RegionId::Dictate);
        }
        if inner.width < 8 || inner.height < 4 {
            return;
        }
        let [bar, main, footer] = inner.layout(&Layout::vertical([
            Constraint::Length(1),
            Constraint::Fill(1),
            Constraint::Length(1),
        ]));
        let mut x = bar.right();
        let open = if snippet {
            ""
        } else if editing {
            "[Save ^S]"
        } else if browser.tool_part.is_some() && browser.item().is_some() {
            "[Jump ↵]"
        } else if browser.tool_part.is_none()
            && self.inspector_tab == InspectorTab::ContextXRay
            && browser.item().is_none()
            && !browser.query.is_empty()
        {
            "[+ Skill ↵]"
        } else if matches!(
            browser.item().and_then(|i| i.jump),
            Some(RegionId::ProvenanceRow(_))
        ) {
            "[Edit source]"
        } else if browser.item().is_some_and(|begin| begin.jump.is_some()) {
            "[Open ↵]"
        } else {
            ""
        };
        for (label, id) in [
            ("[Esc]", RegionId::BrowseClose),
            ("[Copy ^Y]", RegionId::BrowseCopy),
            (open, RegionId::BrowseOpen),
        ] {
            if label.is_empty()
                || x - bar.x < label.width() as u16 + if editing || snippet { 0 } else { 10 }
            {
                continue;
            }
            x -= label.width() as u16;
            let r = Rect::new(x, bar.y, label.width() as u16, 1);
            frame.render_widget(
                Line::styled(
                    label,
                    theme.pill_style(theme.accent, self.hovered == Some(id)),
                ),
                r,
            );
            self.hitmap.push(r, id);
            x = x.saturating_sub(1).max(bar.x);
        }
        let label = if snippet {
            format!("{} lines", browser.text.lines().count())
        } else if editing {
            format!(
                "Line {} · {} bytes",
                browser.text[..browser.cursor].lines().count()
                    + usize::from(
                        browser.text[..browser.cursor].ends_with('\n') || browser.cursor == 0
                    ),
                browser.text.len()
            )
        } else {
            let room = usize::from(x.saturating_sub(bar.x + 8));
            let mut used = 0;
            let query = browser
                .query
                .grapheme_indices(true)
                .rev()
                .take_while(|(_, g)| {
                    used += g.width();
                    used <= room
                })
                .last()
                .map_or("", |(i, _)| &browser.query[i..]);
            format!("Find › {query}▏")
        };
        frame.render_widget(
            Line::styled(label, theme.active_border()),
            Rect::new(bar.x, bar.y, x - bar.x, 1),
        );
        let detail = if editing || snippet {
            main
        } else {
            let [index, detail] = main.layout(&if main.width >= 82 {
                Layout::horizontal([Constraint::Percentage(35), Constraint::Fill(1)])
            } else {
                Layout::vertical([Constraint::Percentage(36), Constraint::Fill(1)])
            });
            let list = List::new(browser.matches.iter().map(|&i| {
                let item = &browser.items[i];
                let mut row = ListItem::new(Line::raw(item.title.as_str()));
                if let Some(RegionId::TranscriptEntry(idx)) = item.jump
                    && matches!(
                        self.entries[idx].kind,
                        TranscriptKind::Tool { is_error: true, .. }
                    )
                {
                    row = row.style(Style::new().fg(theme.danger));
                }
                row
            }))
            .highlight_symbol("▸ ")
            .highlight_style(theme.highlight_style())
            .scroll_padding(1);
            frame.render_stateful_widget(list, index, &mut browser.list);
            for (y, i) in
                (index.y..index.bottom()).zip(browser.list.offset()..browser.matches.len())
            {
                self.hitmap.push(
                    Rect::new(index.x, y, index.width, 1),
                    RegionId::BrowseRow(i),
                );
            }
            if browser.matches.is_empty() {
                frame.render_widget(
                    Line::styled(
                        if browser.items.is_empty() && browser.tool_part.is_some() {
                            "No completed tools in this chat"
                        } else if browser.items.is_empty() {
                            "No records yet"
                        } else {
                            "No matches · ^U clear"
                        },
                        theme.muted_style(),
                    ),
                    index,
                );
            }
            detail
        };
        let title = browser.item().map_or("", |begin| {
            if let Some(RegionId::TranscriptEntry(i)) = begin.jump
                && let TranscriptKind::Tool { name, .. } = &self.entries[i].kind
            {
                name.as_str()
            } else {
                begin.title.as_str()
            }
        });
        let mut block = Block::bordered()
            .border_style(theme.inactive_border())
            .title(if browser.mission.is_some() {
                " Value "
            } else if editing {
                " Source "
            } else {
                title
            });
        if let Some(part) = browser.tool_part
            && browser.item().is_some()
            && detail.width >= 15
            && detail.height > 0
        {
            let w = part.label().width() as u16;
            let id = RegionId::BrowsePart;
            let style = theme.pill_style(theme.accent, self.hovered == Some(id));
            block = Block::bordered()
                .border_style(theme.inactive_border())
                .title(Line::styled(part.label(), style))
                .title(cell_prefix(
                    title,
                    usize::from(detail.width.saturating_sub(w + 3)),
                ));
            self.hitmap
                .push(Rect::new(detail.x + 1, detail.y, w, 1), id);
        }
        let mut viewport = block.inner(detail);
        frame.render_widget(block, detail);
        viewport.width = viewport.width.saturating_sub(1);
        let gutter = if snippet && viewport.width >= 22 {
            6
        } else {
            0
        };
        viewport.x += gutter;
        viewport.width -= gutter;
        browser.viewport = viewport;
        if viewport.is_empty() {
            return;
        }
        self.hitmap.push(viewport, RegionId::BrowseText);
        if browser.rows.is_empty() || browser.width != viewport.width {
            browser.width = viewport.width;
            browser.line_numbers.clear();
            let mut number = 0;
            // The fence delimiter requires a newline. Keep it for copying, but
            // don't number it as another source line.
            let display = if snippet {
                browser.text.strip_suffix('\n').unwrap_or(&browser.text)
            } else {
                &browser.text
            };
            browser.rows = cell_rows(display, usize::from(viewport.width))
                .map(|line_text| {
                    let begin = line_text.as_ptr() as usize - browser.text.as_ptr() as usize;
                    if snippet {
                        let first = begin == 0 || browser.text.as_bytes()[begin - 1] == b'\n';
                        if first {
                            number += 1;
                        }
                        browser.line_numbers.push(if first { number } else { 0 });
                    }
                    (begin, begin + line_text.len())
                })
                .collect();
        }
        let height = usize::from(viewport.height);
        let cursor_row = browser
            .rows
            .partition_point(|&(begin, _)| begin <= browser.cursor)
            .saturating_sub(1);
        if browser.follow {
            browser.scroll = browser
                .scroll
                .clamp((cursor_row + 1).saturating_sub(height), cursor_row);
            browser.follow = false;
        }
        browser.scroll = browser
            .scroll
            .min(browser.rows.len().saturating_sub(height));
        for (y, (i, &(begin, end))) in (viewport.y..viewport.bottom())
            .zip(browser.rows.iter().enumerate().skip(browser.scroll))
        {
            let line_text = &browser.text[begin..end];
            let style = if !snippet
                && browser.tool_part.is_none()
                && self.inspector_tab == InspectorTab::Diffs
            {
                match line_text.chars().next() {
                    Some('+') => Style::new().fg(theme.ok),
                    Some('-') => Style::new().fg(theme.danger),
                    Some('@') => theme.active_border(),
                    _ => Style::new(),
                }
            } else {
                Style::new()
            };
            frame.render_widget(
                Line::styled(cells::expand(line_text), style),
                Rect::new(viewport.x, y, viewport.width, 1),
            );
            if gutter > 0 {
                let label = match browser.line_numbers[i] {
                    0 => "    ┊ ".to_owned(),
                    n => format!("{n:>4} │"),
                };
                frame.render_widget(
                    Line::styled(label, theme.muted_style()),
                    Rect::new(viewport.x - gutter, y, gutter, 1),
                );
            }
            if !editing && let Some(doc) = &browser.document {
                doc.paint(
                    frame,
                    Rect::new(viewport.x, y, viewport.width, 1),
                    &browser.text,
                    begin..end,
                    theme,
                );
            }
            if let Some((anchor, tip)) = browser.selection {
                let start = anchor.min(tip).clamp(begin, end);
                let stop = anchor.max(tip).clamp(begin, end);
                frame.buffer_mut().set_style(
                    Rect::new(
                        viewport.x + cells::width(&browser.text[begin..start]) as u16,
                        y,
                        cells::width(&browser.text[begin..stop])
                            .saturating_sub(cells::width(&browser.text[begin..start]))
                            as u16,
                        1,
                    ),
                    theme.highlight_style(),
                );
            }
            if editing && cursor_row == i {
                frame.set_cursor_position(Position::new(
                    (viewport.x
                        + cells::width(&browser.text[begin..browser.cursor.min(end)]) as u16)
                        .min(viewport.right() - 1),
                    y,
                ));
            }
        }
        if browser.tool_part.is_some() && browser.item().is_some() && browser.text.is_empty() {
            frame.render_widget(Line::styled("No output", theme.muted_style()), viewport);
        }
        if browser.rows.len() > height {
            let track = Rect::new(viewport.right(), viewport.y, 1, viewport.height);
            let mut state = ScrollbarState::new(browser.rows.len() - height + 1)
                .viewport_content_length(height)
                .position(browser.scroll);
            frame.render_stateful_widget(
                Scrollbar::new(ScrollbarOrientation::VerticalRight)
                    .thumb_style(theme.active_border()),
                track,
                &mut state,
            );
            self.hitmap.push(track, RegionId::BrowseTrack);
        }
        let help = if browser.notice.is_empty() {
            format!(
                "{}–{}/{}  {}",
                browser.scroll + 1,
                (browser.scroll + height).min(browser.rows.len()),
                browser.rows.len(),
                if snippet {
                    "Wheel scroll · drag to copy · Esc close"
                } else if editing {
                    "Arrows move · Enter newline · paste · drag to copy"
                } else if browser.tool_part.is_some() {
                    "↑↓ select · ←→ output / call / both · ^Y copy · Enter jump"
                } else if self.inspector_tab == InspectorTab::ContextXRay {
                    "↑↓ select · Enter edit · +name then Enter creates a skill"
                } else {
                    "↑↓ select · PgUp/Dn read · drag to copy · type to filter"
                }
            )
        } else {
            browser.notice.replace('\n', " ")
        };
        frame.render_widget(
            Line::styled(
                help,
                if browser.notice.is_empty() {
                    theme.muted_style()
                } else {
                    Style::new().fg(theme.warn)
                },
            ),
            footer,
        );
    }
}

/// Compact panes mix tables, badges and wrapped prose. Keep a cell-accurate
/// copy of only the visible rows, so a drag never includes the conversation.
#[derive(Default, Debug, Clone)]
pub(super) struct PaneText {
    rect: Rect,
    lines: Vec<String>,
    anchor: Option<(u16, u16)>,
    end: Option<(u16, u16)>,
}

impl PaneText {
    pub(super) fn draw(&mut self, frame: &mut Frame<'_>, area: Rect, highlight: Style) {
        if self.rect != area {
            self.anchor = None;
            self.end = None;
        }
        self.rect = area;
        let buffer = frame.buffer_mut();
        self.lines.clear();
        for y in area.y..area.bottom() {
            let mut line = String::new();
            let mut x = area.x;
            while x < area.right() {
                let s = buffer[(x, y)].symbol();
                line.push_str(s);
                x = x.saturating_add(s.width().max(1) as u16);
            }
            self.lines.push(line);
        }
        if let Some((start, end)) = self.range() {
            for y in start.0..=end.0 {
                let left = if y == start.0 { start.1 } else { area.x };
                let right = if y == end.0 { end.1 } else { area.right() };
                buffer.set_style(Rect::new(left, y, right - left, 1), highlight);
            }
        }
    }
    pub(super) fn start(&mut self, col: u16, row: u16) {
        self.anchor = self
            .rect
            .contains(Position::new(col, row))
            .then_some((row, col));
        self.end = None;
    }
    pub(super) fn extend(&mut self, col: u16, row: u16) -> bool {
        if self.anchor.is_none() {
            return false;
        }
        self.end = Some((
            row.clamp(self.rect.y, self.rect.bottom() - 1),
            col.clamp(self.rect.x, self.rect.right()),
        ));
        true
    }
    fn range(&self) -> Option<((u16, u16), (u16, u16))> {
        let (a, b) = (self.anchor?, self.end?);
        (a != b).then_some((a.min(b), a.max(b)))
    }
    pub(super) fn finish(&mut self) -> Option<String> {
        let range = self.range();
        self.anchor = None;
        self.end = None;
        let (start, end) = range?;
        let mut rows = vec![];
        for y in start.0..=end.0 {
            let s = &self.lines[usize::from(y - self.rect.y)];
            let a = if y == start.0 {
                cell_prefix(s, usize::from(start.1 - self.rect.x)).len()
            } else {
                0
            };
            let z = if y == end.0 {
                cell_prefix(s, usize::from(end.1 - self.rect.x)).len()
            } else {
                s.len()
            };
            rows.push(s[a..z].trim_end());
        }
        let text = rows.join("\n");
        (!text.is_empty()).then_some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::{Command, InspectorTab, Message, RegionId, SourceEdit};
    use crate::app::workers::tests::model;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn editor_replaces_drag_selection_and_keeps_chat_separate() {
        let mut m = model();
        m.update(Message::Paste("unsent".into()));
        m.update(Message::SelectInspectorTab(InspectorTab::ContextXRay));
        let mut terminal = Terminal::new(TestBackend::new(132, 32)).unwrap();
        terminal.draw(|f| m.view(f)).unwrap();
        let edit = m.hitmap.rect_of(RegionId::EditSource).unwrap();
        let commands = m.update(Message::MouseClick {
            col: edit.x,
            row: edit.y,
        });
        let [Command::OpenSource(source)] = commands.as_slice() else {
            panic!("missing open source")
        };
        let dir = tempfile::tempdir().unwrap();
        let mut draft = SourceEdit::open(dir.path(), source).unwrap();
        draft.text = "alpha βeta".into();
        m.source_opened(Ok(draft));
        terminal.draw(|f| m.view(f)).unwrap();
        let body = m.hitmap.rect_of(RegionId::BrowseText).unwrap();
        m.update(Message::MouseClick {
            col: body.x,
            row: body.y,
        });
        m.update(Message::MouseDrag {
            col: body.x + 5,
            row: body.y,
        });
        assert_eq!(
            m.update(Message::MouseUp),
            vec![Command::CopyText("alpha".into())]
        );
        m.update(Message::Paste("👋".into()));
        m.update(Message::Submit);
        terminal.draw(|f| m.view(f)).unwrap();
        let commands = m.update(Message::SaveSource);
        let [Command::SaveSource(edit)] = commands.as_slice() else {
            panic!("missing save")
        };
        assert_eq!(edit.text, "👋\n βeta");
        m.source_result(Err("write failed".into()));
        m.update(Message::CancelOrDismiss);
        assert_eq!(
            m.update(Message::CopyLatest),
            vec![Command::CopyText(edit.text.clone())]
        );
        m.update(Message::CancelOrDismiss);
        m.update(Message::CancelOrDismiss);
        assert_eq!(m.input, "unsent");
        assert!(m.browser.is_none());
    }

    #[test]
    fn dictate_into_skill_at_unicode_cursor_without_saving() {
        let mut m = model();
        m.voice.settings.send = true;
        m.update(Message::SelectInspectorTab(InspectorTab::ContextXRay));
        m.update(Message::BrowseInspector);
        m.update(Message::Paste("+review".into()));
        m.update(Message::Submit);
        m.update(Message::Paste("αβ".into()));
        m.update(Message::CursorLeft);
        assert_eq!(m.update(Message::Dictate), vec![Command::Record]);
        assert_eq!(m.update(Message::Dictate), vec![Command::FinishRecording]);
        assert_eq!(
            m.update(Message::VoiceResult(Ok(Some(("word".into(), false)))))
                .len(),
            0
        );
        assert!(m.browser.as_ref().unwrap().text.ends_with("α word β"));
        assert_eq!(m.input, "");
    }

    #[test]
    fn blank_source_accepts_space_and_ctrl_v_replaces_a_selection() {
        let mut m = model();
        m.voice.settings.key = crate::app::voice::VoiceKey::Space;
        m.update(Message::SelectInspectorTab(InspectorTab::ContextXRay));
        m.update(Message::BrowseInspector);
        m.update(Message::Paste("+review".into()));
        m.update(Message::Submit);
        let b = m.browser.as_mut().unwrap();
        assert!(b.editor.is_some());
        b.text.clear();
        b.cursor = 0;
        assert_eq!(m.update(Message::InputChar(' ')), vec![Command::Record]);
        assert_eq!(
            m.update(Message::InputChar(' ')),
            vec![Command::FinishRecording]
        );
        m.update(Message::VoiceResult(Ok(Some(("first line".into(), false)))));
        m.browser.as_mut().unwrap().selection = Some((5, 0));
        m.update(Message::Dictate);
        m.update(Message::Dictate);
        m.update(Message::VoiceResult(Ok(Some(("second".into(), false)))));
        assert_eq!(m.browser.as_ref().unwrap().text, "second line");
        assert_eq!(m.input, "");
    }

    #[test]
    fn create_skill_requires_explicit_save() {
        let mut m = model();
        m.update(Message::SelectInspectorTab(InspectorTab::ContextXRay));
        m.update(Message::BrowseInspector);
        m.update(Message::Paste("+review".into()));
        assert_eq!(m.update(Message::Submit), vec![]);
        m.update(Message::Paste("Review changes.".into()));
        let commands = m.update(Message::SaveSource);
        let [Command::SaveSource(edit)] = commands.as_slice() else {
            panic!("missing save")
        };
        assert_eq!(edit.path, ".epicradle/skills/review/SKILL.md");
        assert!(edit.text.ends_with("Review changes."));
    }
}
