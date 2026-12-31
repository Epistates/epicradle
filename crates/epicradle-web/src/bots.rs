//! Persistent cross-project Global Bot orchestration, live task tracking,
//! high-signal update routing, and clean session teardown.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::str::FromStr;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use epicradle_policy::SecretRedactor;
use epicradle_runtime::{
    ApprovalMode, ApprovalRequest, BotRuntimeContext, CrossProjectCoordinator, CrossProjectSummary,
    IsolatedTurnOutcome, KernelService, RuntimeError, SessionBoardItem,
};
use epicradle_types::{
    ActionCardStatus, AgentClass, ApprovalDecision, BoardColumn, BoardTask, BotMessage,
    BotScheduleSecrets, BotScheduleStore, BotSignalUpdate, BotTaskLink, BotWorkspaceStore,
    BudgetLimits, CanvasStore, CheckpointKind, EpiCradleCredentials, EventKind, FinishReason,
    ForkApproachSpec, GlobalBotRecord, GlobalBotStore, ModelClassConfig, PolicyEffect,
    ProviderEndpointsConfig, SessionActivityState, SessionId, SwarmKnowledgeStore, TaskBoardStore,
    validate_slug,
};
use jiff::Timestamp;
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;

use crate::projects::{
    PendingApprovalView, PendingWebApproval, ProjectEntry, ProjectManager, WebBroadcastEvent,
};
use epicradle_types::sync::lock;

/// Synthetic WebSocket project channel used for Global Bot front-desk streams & approvals.
pub const BOTS_PROJECT_ID: &str = "__bots__";

const MAX_SIGNALS_RETAINED: usize = 80;
const MAX_BOARD_MESSAGES_RETAINED: usize = 200;
const MAX_BOT_SWARM_HOPS: u8 = 12;
const MAX_MESSAGE_WAKE_HOPS: u8 = 6;

/// Factory callback creating the dedicated cross-project Bot kernel backed by `<data_dir>/bots`.
pub type BotKernelFactory = Arc<
    dyn Fn(Arc<dyn CrossProjectCoordinator>) -> Result<Arc<dyn KernelService>, String>
        + Send
        + Sync,
>;

/// Manages persistent cross-project Global Bots (`lead`, `cto`, `cmo`, etc.)
/// that drive short-lived worker sessions across open workspace projects,
/// plus the shared Kanban + Task DAG board and peer-to-peer Bot mailbox.
pub struct BotManager {
    pub(crate) projects: Arc<ProjectManager>,
    store_path: Option<PathBuf>,
    board_path: Option<PathBuf>,
    pub(crate) canvases_path: Option<PathBuf>,
    pub(crate) schedules_path: Option<PathBuf>,
    pub(crate) schedule_secrets_path: Option<PathBuf>,
    pub(crate) workspace_path: Option<PathBuf>,
    pub(crate) knowledge_path: Option<PathBuf>,
    pub(crate) state: Mutex<GlobalBotStore>,
    pub(crate) board: Mutex<TaskBoardStore>,
    pub(crate) canvases: Mutex<CanvasStore>,
    pub(crate) schedules: Mutex<BotScheduleStore>,
    pub(crate) schedule_secrets: Mutex<BotScheduleSecrets>,
    pub(crate) webhook_replay: crate::webhook::ReplayGuard,
    pub(crate) workspace: Mutex<BotWorkspaceStore>,
    pub(crate) knowledge: Mutex<SwarmKnowledgeStore>,
    signals: Mutex<Vec<BotSignalUpdate>>,
    bot_kernel: OnceLock<Arc<dyn KernelService>>,
    active_turns: Mutex<HashMap<String, CancellationToken>>,
    pending_approvals: Mutex<HashMap<String, PendingWebApproval>>,
    queued_wakes: Mutex<HashMap<String, Vec<String>>>,
    wake_hops: Mutex<HashMap<String, u8>>,
    active_target_project: Mutex<HashMap<String, String>>,
    pub(crate) swarm_event_cooldowns: Mutex<HashMap<String, Timestamp>>,
    self_weak: OnceLock<Weak<Self>>,
    pub(crate) cancel: CancellationToken,
}

impl BotManager {
    /// Initializes [`BotManager`], loading `~/.epicradle/bots.json` and `~/.epicradle/board.json`
    /// if `data_dir` is configured.
    #[must_use]
    pub fn new(
        projects: Arc<ProjectManager>,
        data_dir: Option<&Path>,
        cancel: CancellationToken,
    ) -> Self {
        let store_path = data_dir.map(GlobalBotStore::path);
        let store = store_path
            .as_deref()
            .and_then(|p| GlobalBotStore::load_file(p).ok())
            .unwrap_or_default();
        let board_path = data_dir.map(TaskBoardStore::path);
        let mut board = board_path
            .as_deref()
            .and_then(|p| TaskBoardStore::load_file(p).ok())
            .unwrap_or_default();

        // Recover any orphaned `InProgress` tasks left behind after a server crash or restart.
        let now = Timestamp::now();
        let mut recovered_orphans = false;
        for task in &mut board.tasks {
            if task.column == BoardColumn::InProgress {
                task.column = BoardColumn::Ready;
                task.worker_session_id = None;
                task.error = Some("Recovered to Ready after epiCradle restart".to_owned());
                task.updated_at = now;
                recovered_orphans = true;
            }
        }
        if recovered_orphans {
            board.reconcile_dag();
            if let Some(ref path) = board_path {
                let _ = board.save(path);
            }
        }

        let canvases_path = data_dir.map(CanvasStore::path);
        let canvases = canvases_path
            .as_deref()
            .and_then(|p| CanvasStore::load_file(p).ok())
            .unwrap_or_default();

        let schedules_path = data_dir.map(BotScheduleStore::path);
        let mut schedules = schedules_path
            .as_deref()
            .and_then(|p| BotScheduleStore::load_file(p).ok())
            .unwrap_or_default();
        let mut scheds_updated = false;
        for sched in &mut schedules.schedules {
            if sched.enabled
                && sched.next_run_at.is_none()
                && let Ok(Some(next)) =
                    crate::bot_workspace::compute_schedule_next_run_at(&sched.trigger, now)
            {
                sched.next_run_at = Some(next);
                scheds_updated = true;
            }
        }
        if scheds_updated && let Some(ref path) = schedules_path {
            let _ = schedules.save(path);
        }

        let schedule_secrets_path = data_dir.map(BotScheduleSecrets::path);
        let schedule_secrets = schedule_secrets_path
            .as_deref()
            .and_then(|p| BotScheduleSecrets::load_file(p).ok())
            .unwrap_or_default();

        let workspace_path = data_dir.map(BotWorkspaceStore::path);
        let workspace = workspace_path
            .as_deref()
            .and_then(|p| BotWorkspaceStore::load_file(p).ok())
            .unwrap_or_default();

        let knowledge_path = data_dir.map(SwarmKnowledgeStore::path);
        let knowledge = knowledge_path
            .as_deref()
            .and_then(|p| SwarmKnowledgeStore::load_file(p).ok())
            .unwrap_or_default();

        Self {
            projects,
            store_path,
            board_path,
            canvases_path,
            schedules_path,
            schedule_secrets_path,
            workspace_path,
            knowledge_path,
            state: Mutex::new(store),
            board: Mutex::new(board),
            canvases: Mutex::new(canvases),
            schedules: Mutex::new(schedules),
            schedule_secrets: Mutex::new(schedule_secrets),
            webhook_replay: crate::webhook::ReplayGuard::new(),
            workspace: Mutex::new(workspace),
            knowledge: Mutex::new(knowledge),
            signals: Mutex::new(Vec::new()),
            bot_kernel: OnceLock::new(),
            active_turns: Mutex::new(HashMap::new()),
            pending_approvals: Mutex::new(HashMap::new()),
            queued_wakes: Mutex::new(HashMap::new()),
            wake_hops: Mutex::new(HashMap::new()),
            active_target_project: Mutex::new(HashMap::new()),
            swarm_event_cooldowns: Mutex::new(HashMap::new()),
            self_weak: OnceLock::new(),
            cancel,
        }
    }

    /// Attaches the underlying [`KernelService`] used for Bot front-desk sessions,
    /// forwards its events to WebSocket clients, and starts the high-signal task watcher.
    pub async fn attach_bot_kernel(
        self: &Arc<Self>,
        kernel: Arc<dyn KernelService>,
        seed_lead_now: bool,
    ) {
        let _ = self.self_weak.set(Arc::downgrade(self));
        let _ = self.bot_kernel.set(Arc::clone(&kernel));
        self.spawn_bot_event_forwarder(&kernel);
        self.spawn_signal_watcher();
        self.spawn_schedule_runner();
        if seed_lead_now {
            let _ = self.ensure_default_lead().await;
        }
    }

    pub(crate) fn self_arc(&self) -> Option<Arc<Self>> {
        self.self_weak.get().and_then(Weak::upgrade)
    }

    fn kernel(&self) -> Option<Arc<dyn KernelService>> {
        self.bot_kernel.get().cloned().or_else(|| {
            self.projects
                .resolve(None)
                .map(|entry| Arc::clone(&entry.kernel))
        })
    }

    fn save_locked(&self, store: &GlobalBotStore) -> Result<(), String> {
        if let Some(ref path) = self.store_path {
            store.save(path)?;
        }
        Ok(())
    }

    fn save_board_locked(&self, board: &TaskBoardStore) -> Result<(), String> {
        if let Some(ref path) = self.board_path {
            board.save(path)?;
        }
        Ok(())
    }

    fn spawn_bot_event_forwarder(&self, kernel: &Arc<dyn KernelService>) {
        let mut rx = kernel.subscribe();
        let hub_projects = Arc::clone(&self.projects);
        let cancel = self.cancel.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = cancel.cancelled() => break,
                    item = rx.recv() => {
                        match item {
                            Ok(envelope) => {
                                hub_projects.broadcast(WebBroadcastEvent::KernelEvent {
                                    project_id: BOTS_PROJECT_ID.to_owned(),
                                    envelope,
                                });
                            }
                            Err(broadcast::error::RecvError::Lagged(_)) => {}
                            Err(broadcast::error::RecvError::Closed) => break,
                        }
                    }
                }
            }
        });
    }

    fn spawn_signal_watcher(self: &Arc<Self>) {
        let mut rx = self.projects.subscribe();
        let mgr = Arc::clone(self);
        let cancel = self.cancel.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = cancel.cancelled() => break,
                    ev = rx.recv() => {
                        match ev {
                            Ok(event) => mgr.handle_hub_event(&event).await,
                            Err(broadcast::error::RecvError::Lagged(_)) => {}
                            Err(broadcast::error::RecvError::Closed) => break,
                        }
                    }
                }
            }
        });
    }

    async fn handle_hub_event(&self, event: &WebBroadcastEvent) {
        match event {
            WebBroadcastEvent::TurnFinished {
                project_id,
                session_id,
                finish_reason,
                error,
            } => {
                if project_id == BOTS_PROJECT_ID {
                    return;
                }
                let link = {
                    let guard = lock(&self.state);
                    guard
                        .tasks
                        .iter()
                        .find(|t| t.session_id == *session_id && t.project_id == *project_id)
                        .cloned()
                };
                let snippet = if error.is_none() {
                    self.latest_assistant_snippet(project_id, *session_id).await
                } else {
                    None
                };

                if let Some(link) = link {
                    let (kind, summary) = if let Some(err) = error {
                        ("error".to_owned(), err.clone())
                    } else {
                        let s = snippet
                            .clone()
                            .unwrap_or_else(|| ended_without_summary(finish_reason));
                        ("completed".to_owned(), s)
                    };
                    self.push_signal(link, kind, summary);
                }

                self.on_worker_session_finished(
                    project_id,
                    *session_id,
                    finish_reason,
                    error.as_deref(),
                    snippet,
                )
                .await;
            }
            WebBroadcastEvent::ApprovalRequested {
                project_id,
                approval,
            } => {
                if project_id == BOTS_PROJECT_ID {
                    return;
                }
                let link = {
                    let guard = lock(&self.state);
                    guard
                        .tasks
                        .iter()
                        .find(|t| {
                            t.session_id == approval.session_id && t.project_id == *project_id
                        })
                        .cloned()
                };
                let Some(link) = link else {
                    return;
                };
                let detail_note = approval
                    .intent
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&approval.reason);
                let summary = format!(
                    "Approval needed for `{}`: {}",
                    approval.tool_name, detail_note
                );
                self.push_signal(link, "needs_approval".to_owned(), summary);
            }
            WebBroadcastEvent::ProjectOpened { project } => {
                if let Some(mgr) = self.self_arc() {
                    let detail = format!("Project opened: {} ({})", project.name, project.id);
                    mgr.fire_swarm_event_schedules("project_opened", detail)
                        .await;
                }
            }
            _ => {}
        }
    }

    async fn latest_assistant_snippet(
        &self,
        project_id: &str,
        session_id: SessionId,
    ) -> Option<String> {
        let entry = self.projects.resolve(Some(project_id))?;
        let events = entry.kernel.load_events(session_id).await.ok()?;
        let text = events.iter().rev().find_map(|env| match &env.kind {
            EventKind::AssistantMessage { message, .. } => {
                let joined = message.joined_text();
                let trimmed = joined.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            }
            _ => None,
        })?;
        let first_line = text.lines().next().unwrap_or(&text).trim();
        let truncated: String = first_line.chars().take(180).collect();
        Some(truncated)
    }

    fn push_signal(&self, link: BotTaskLink, kind: String, summary: String) {
        let signal = BotSignalUpdate {
            id: ulid::Ulid::generate().to_string(),
            bot_slug: link.bot_slug.clone(),
            kind: kind.clone(),
            project_id: link.project_id.clone(),
            project_name: link.project_name.clone(),
            session_id: link.session_id,
            title: link.title.clone(),
            summary: summary.clone(),
            created_at: Timestamp::now(),
            read: false,
        };
        {
            let mut sigs = lock(&self.signals);
            sigs.push(signal);
            if sigs.len() > MAX_SIGNALS_RETAINED {
                let excess = sigs.len() - MAX_SIGNALS_RETAINED;
                sigs.drain(0..excess);
            }
        }
        self.projects.broadcast(WebBroadcastEvent::BotUpdate {
            bot_slug: link.bot_slug,
            kind,
            project_id: link.project_id,
            project_name: link.project_name,
            session_id: link.session_id,
            title: link.title,
            summary,
        });
    }

    /// Ensures the default cross-project `"lead"` Bot exists when no Bots are registered yet.
    pub async fn ensure_default_lead(&self) -> Result<GlobalBotRecord, String> {
        if let Some(existing) = lock(&self.state)
            .bots
            .iter()
            .find(|b| b.slug == "lead")
            .cloned()
        {
            return Ok(existing);
        }
        if !lock(&self.state).bots.is_empty() {
            return Ok(lock(&self.state).bots[0].clone());
        }

        self.create_bot(
            "lead".to_owned(),
            "Lead Bot".to_owned(),
            "Chief cross-project orchestrator decomposing multi-repo goals into parallel task DAGs, coordinating peer Bots, and reviewing deliveries.".to_owned(),
            Some("Coordinate multi-project execution via the shared Kanban + DAG board (`board_create_tasks`, `board_run_ready`, `board_update`), delegate independent tasks in parallel, collaborate with peer Bots (`bot_roster`, `bot_message`), strictly verify diffs/tests before closing `in_review` items, clean up finished workers (`bot_cleanup`), and surface concise high-signal updates.".to_owned()),
            Vec::new(),
            ModelClassConfig::default(),
        )
        .await
        .map_err(|(_, msg)| msg)
    }

    /// Creates and persists a new Global Bot (`cto`, `cmo`, etc.).
    #[allow(clippy::too_many_arguments)]
    pub async fn create_bot(
        &self,
        raw_slug: String,
        display_name: String,
        role: String,
        instructions: Option<String>,
        project_ids: Vec<String>,
        mut model_classes: ModelClassConfig,
    ) -> Result<GlobalBotRecord, (u16, String)> {
        let slug = raw_slug.trim().to_ascii_lowercase();
        validate_slug(&slug).map_err(|e| (400, e))?;
        let name = display_name.trim().to_owned();
        if name.is_empty() {
            return Err((400, "bot display_name cannot be empty".to_owned()));
        }
        let clean_role = role.trim().to_owned();
        if clean_role.is_empty() {
            return Err((400, "bot role cannot be empty".to_owned()));
        }
        {
            let guard = lock(&self.state);
            if guard.bots.iter().any(|b| b.slug == slug) {
                return Err((409, format!("bot `{slug}` already exists")));
            }
        }

        let Some(kernel) = self.kernel() else {
            return Err((500, "bot kernel unavailable".to_owned()));
        };
        let session = kernel
            .create_session(format!("Bot: {name} (@{slug})"))
            .await
            .map_err(|e| (500, e.to_string()))?;

        model_classes.normalize();
        if !model_classes.is_empty() {
            let primary = model_classes
                .orchestrator
                .clone()
                .or_else(|| model_classes.coder.clone())
                .unwrap_or_default();
            if !primary.is_empty() {
                let _ = kernel
                    .set_session_model(session.id, primary, model_classes.clone())
                    .await;
            }
        }

        let rec = GlobalBotRecord {
            slug,
            display_name: name,
            role: clean_role,
            instructions: instructions
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
            project_ids: project_ids
                .into_iter()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect(),
            model_classes,
            front_desk_session_id: session.id,
            status: "ready".into(),
            created_at: Timestamp::now(),
        };

        let mut guard = lock(&self.state);
        if let Some(existing) = guard.bots.iter().find(|b| b.slug == rec.slug).cloned() {
            return Ok(existing);
        }
        guard.bots.push(rec.clone());
        self.save_locked(&guard).map_err(|e| (500, e))?;
        Ok(rec)
    }

    /// Updates an existing Global Bot's role, instructions, project scope, and model classes.
    #[allow(clippy::too_many_arguments)]
    pub async fn update_bot(
        &self,
        slug: &str,
        display_name: Option<String>,
        role: Option<String>,
        instructions: Option<String>,
        project_ids: Option<Vec<String>>,
        model_classes: Option<ModelClassConfig>,
    ) -> Result<GlobalBotRecord, (u16, String)> {
        let (updated, sid) = {
            let mut guard = lock(&self.state);
            let Some(bot) = guard.bots.iter_mut().find(|b| b.slug == slug) else {
                return Err((404, format!("bot `{slug}` not found")));
            };
            if let Some(n) = display_name
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
            {
                bot.display_name = n;
            }
            if let Some(r) = role.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()) {
                bot.role = r;
            }
            if let Some(instr) = instructions {
                let trimmed = instr.trim().to_owned();
                bot.instructions = (!trimmed.is_empty()).then_some(trimmed);
            }
            if let Some(pids) = project_ids {
                bot.project_ids = pids
                    .into_iter()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
            if let Some(mut mc) = model_classes {
                mc.normalize();
                bot.model_classes = mc;
            }
            let cloned = bot.clone();
            self.save_locked(&guard).map_err(|e| (500, e))?;
            (cloned.clone(), cloned.front_desk_session_id)
        };

        if let Some(kernel) = self.kernel() {
            let primary = updated
                .model_classes
                .orchestrator
                .clone()
                .or_else(|| updated.model_classes.coder.clone())
                .unwrap_or_default();
            let _ = kernel
                .set_session_model(sid, primary, updated.model_classes.clone())
                .await;
        }
        Ok(updated)
    }

    /// Removes a non-default Global Bot cleanly from `~/.epicradle/bots.json`,
    /// reassigning any active/pending Kanban board tasks to `@lead`.
    pub fn delete_bot(&self, slug: &str) -> Result<(), (u16, String)> {
        if slug == "lead" {
            return Err((400, "cannot delete the built-in `lead` bot".to_owned()));
        }
        {
            let mut guard = lock(&self.state);
            let before = guard.bots.len();
            guard.bots.retain(|b| b.slug != slug);
            if guard.bots.len() == before {
                return Err((404, format!("bot `{slug}` not found")));
            }
            guard.tasks.retain(|t| t.bot_slug != slug);
            self.save_locked(&guard).map_err(|e| (500, e))?;
        }
        lock(&self.queued_wakes).remove(slug);
        lock(&self.wake_hops).remove(slug);

        let mut reassigned = false;
        {
            let mut board = lock(&self.board);
            let now = Timestamp::now();
            for task in &mut board.tasks {
                if task.owner_bot == slug && task.column != BoardColumn::Done {
                    "lead".clone_into(&mut task.owner_bot);
                    task.updated_at = now;
                    reassigned = true;
                }
            }
            if reassigned {
                let _ = self.save_board_locked(&board);
            }
        }
        if reassigned {
            self.projects.broadcast(WebBroadcastEvent::BoardUpdated {
                reason: "bot_deleted".to_owned(),
                epic_id: None,
            });
        }
        {
            let mut transferred: Vec<(String, u32)> = Vec::new();
            let mut stripped: Vec<(String, String, u32)> = Vec::new();
            {
                let mut canvases = lock(&self.canvases);
                let mut changed = false;
                for c in &mut canvases.canvases {
                    if c.owner_bot == slug {
                        "lead".clone_into(&mut c.owner_bot);
                        transferred.push((c.slug.clone(), c.version));
                        changed = true;
                    } else {
                        let before_col = c.collaborators.len();
                        c.collaborators.retain(|col| col != slug);
                        if c.collaborators.len() != before_col {
                            stripped.push((c.slug.clone(), c.owner_bot.clone(), c.version));
                            changed = true;
                        }
                    }
                    c.collaborators.retain(|col| col != slug);
                }
                if changed {
                    let _ = self.save_canvases_locked(&canvases);
                }
            }
            for (canvas_slug, version) in transferred {
                self.projects.broadcast(WebBroadcastEvent::CanvasUpdated {
                    slug: canvas_slug,
                    owner_bot: "lead".to_owned(),
                    version,
                    reason: "owner_reassigned".to_owned(),
                });
            }
            for (canvas_slug, owner_bot, version) in stripped {
                self.projects.broadcast(WebBroadcastEvent::CanvasUpdated {
                    slug: canvas_slug,
                    owner_bot,
                    version,
                    reason: "collaborator_removed".to_owned(),
                });
            }
        }
        {
            let removed_sched_ids: Vec<String> = {
                let mut scheds = lock(&self.schedules);
                let ids: Vec<String> = scheds
                    .schedules
                    .iter()
                    .filter(|s| s.bot_slug == slug)
                    .map(|s| s.id.clone())
                    .collect();
                if !ids.is_empty() {
                    scheds.schedules.retain(|s| s.bot_slug != slug);
                    let _ = self.save_schedules_locked(&scheds);
                }
                ids
            };
            if !removed_sched_ids.is_empty() {
                {
                    let mut sec = lock(&self.schedule_secrets);
                    let mut sec_changed = false;
                    for id in &removed_sched_ids {
                        if sec.has(id) {
                            sec.set(id, None);
                            sec_changed = true;
                        }
                    }
                    if sec_changed {
                        let _ = self.save_schedule_secrets_locked(&sec);
                    }
                }
                {
                    let mut cooldowns = lock(&self.swarm_event_cooldowns);
                    for id in &removed_sched_ids {
                        let prefix = format!("{id}:");
                        cooldowns.retain(|k, _| !k.starts_with(&prefix));
                    }
                }
                for id in removed_sched_ids {
                    self.projects.broadcast(WebBroadcastEvent::ScheduleUpdated {
                        schedule_id: id,
                        bot_slug: slug.to_owned(),
                        reason: "deleted".to_owned(),
                    });
                }
            }
        }
        {
            let mut ws = lock(&self.workspace);
            let before_todos = ws.todos.len();
            ws.todos.retain(|t| t.bot_slug != slug);
            let pb_removed = ws.playbooks.remove(slug).is_some();
            if ws.todos.len() != before_todos || pb_removed {
                let _ = self.save_workspace_locked(&ws);
            }
        }
        Ok(())
    }

    fn collect_pending_worker_approvals(
        &self,
    ) -> Vec<(String, String, String, bool, PendingApprovalView)> {
        let mut items = Vec::new();
        for entry in self.projects.all_entries() {
            let path = entry
                .path
                .as_ref()
                .map_or_else(|| "remote-daemon".to_owned(), |p| p.display().to_string());
            let repo_trusted = entry.kernel.policy_snapshot().repo_trusted;
            for view in entry.pending_approval_views() {
                items.push((
                    entry.id.clone(),
                    entry.name.clone(),
                    path.clone(),
                    repo_trusted,
                    view,
                ));
            }
        }
        items.sort_by(|a, b| {
            a.4.requested_at_ms
                .cmp(&b.4.requested_at_ms)
                .then_with(|| a.4.call_id.cmp(&b.4.call_id))
        });
        items
    }

    fn sort_approval_json_fifo(list: &mut [Value]) {
        list.sort_by(|a, b| {
            let ta = a
                .get("requested_at_ms")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let tb = b
                .get("requested_at_ms")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let ca = a.get("call_id").and_then(Value::as_str).unwrap_or("");
            let cb = b.get("call_id").and_then(Value::as_str).unwrap_or("");
            ta.cmp(&tb).then_with(|| ca.cmp(cb))
        });
    }

    fn project_has_concurrent_active_turn(
        &self,
        entry: &ProjectEntry,
        exclude_task_id: Option<&str>,
    ) -> bool {
        if !lock(&entry.active_turns).is_empty() {
            return true;
        }
        let board = lock(&self.board);
        board.tasks.iter().any(|t| {
            exclude_task_id != Some(t.id.as_str())
                && t.project_id == entry.id
                && t.column == BoardColumn::InProgress
                && t.agent_class == AgentClass::Coder
        })
    }

    /// Builds the summary list returned by `GET /api/bots`.
    pub async fn list_bots_payload(&self) -> Value {
        let _ = self.ensure_default_lead().await;
        let (bots, tasks) = {
            let guard = lock(&self.state);
            (guard.bots.clone(), guard.tasks.clone())
        };
        let active_set: HashSet<String> = lock(&self.active_turns).keys().cloned().collect();
        let signals = lock(&self.signals).clone();
        let (board_tasks, board_messages) = {
            let guard = lock(&self.board);
            (guard.tasks.clone(), guard.messages.clone())
        };
        let all_todos = lock(&self.workspace).todos.clone();
        let all_schedules = lock(&self.schedules).schedules.clone();
        let all_canvases = lock(&self.canvases).canvases.clone();
        let pending_views = self.collect_pending_worker_approvals();
        let mut pending_counts_by_session: HashMap<SessionId, usize> = HashMap::new();
        for (_, _, _, _, view) in &pending_views {
            *pending_counts_by_session
                .entry(view.session_id)
                .or_insert(0) += 1;
        }

        let boards_by_proj = self.collect_project_boards().await;

        let bot_views: Vec<Value> = bots
            .into_iter()
            .map(|b| {
                let unread_signals = signals
                    .iter()
                    .filter(|s| s.bot_slug == b.slug && !s.read)
                    .count();
                let unread_messages = board_messages
                    .iter()
                    .filter(|m| !m.read && (m.to_bot == b.slug || m.to_bot == "all"))
                    .count();
                let in_review_count = board_tasks
                    .iter()
                    .filter(|t| t.owner_bot == b.slug && t.column == BoardColumn::InReview)
                    .count();

                let mut active_tasks = 0usize;
                let mut total_live_tasks = 0usize;
                let mut pending_worker_approvals = 0usize;
                let mut seen_sessions = HashSet::new();
                for link in tasks.iter().filter(|t| t.bot_slug == b.slug) {
                    if let Some(&cnt) = pending_counts_by_session.get(&link.session_id)
                        && seen_sessions.insert(link.session_id)
                    {
                        pending_worker_approvals += cnt;
                    }
                    if let Some(board) = boards_by_proj.get(&link.project_id)
                        && let Some(item) = board.iter().find(|i| i.session.id == link.session_id)
                        && item.state != SessionActivityState::Archived
                    {
                        total_live_tasks += 1;
                        if item.state == SessionActivityState::Working
                            || item.state == SessionActivityState::NeedsApproval
                        {
                            active_tasks += 1;
                        }
                    }
                }
                for bt in board_tasks.iter().filter(|t| t.owner_bot == b.slug) {
                    if let Some(sid) = bt.worker_session_id
                        && let Some(&cnt) = pending_counts_by_session.get(&sid)
                        && seen_sessions.insert(sid)
                    {
                        pending_worker_approvals += cnt;
                    }
                }
                let running = active_set.contains(&b.slug);
                let open_todos_count = all_todos
                    .iter()
                    .filter(|t| t.bot_slug == b.slug && !t.done)
                    .count();
                let active_schedules_count = all_schedules
                    .iter()
                    .filter(|s| s.bot_slug == b.slug && s.enabled)
                    .count();
                let canvases_count = all_canvases
                    .iter()
                    .filter(|c| {
                        c.owner_bot == b.slug || c.collaborators.iter().any(|col| col == &b.slug)
                    })
                    .count();
                json!({
                    "slug": b.slug,
                    "display_name": b.display_name,
                    "role": b.role,
                    "instructions": b.instructions,
                    "project_ids": b.project_ids,
                    "model_classes": b.model_classes,
                    "front_desk_session_id": b.front_desk_session_id,
                    "status": if running { "working" } else { &b.status },
                    "running": running,
                    "active_tasks_count": active_tasks,
                    "live_tasks_count": total_live_tasks,
                    "unread_signals_count": unread_signals,
                    "unread_messages_count": unread_messages,
                    "in_review_count": in_review_count,
                    "pending_worker_approvals_count": pending_worker_approvals,
                    "open_todos_count": open_todos_count,
                    "active_schedules_count": active_schedules_count,
                    "canvases_count": canvases_count,
                    "created_at": b.created_at,
                })
            })
            .collect();

        json!({ "bots": bot_views })
    }

    /// Builds full detail payload (`bot`, `events`, `tasks`, `signals`, `pending_approvals`) for `GET /api/bots/{slug}`.
    pub async fn bot_detail_payload(&self, slug: &str) -> Result<Value, (u16, String)> {
        self.reconcile_recurring_todos();
        let (bot, tasks) = {
            let guard = lock(&self.state);
            let Some(bot) = guard.bots.iter().find(|b| b.slug == slug).cloned() else {
                return Err((404, format!("bot `{slug}` not found")));
            };
            let tasks: Vec<BotTaskLink> = guard
                .tasks
                .iter()
                .filter(|t| t.bot_slug == slug)
                .cloned()
                .collect();
            (bot, tasks)
        };

        let events = if let Some(kernel) = self.kernel() {
            kernel
                .load_events(bot.front_desk_session_id)
                .await
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let running = lock(&self.active_turns).contains_key(slug);

        let mut pending_approvals: Vec<PendingApprovalView> = lock(&self.pending_approvals)
            .values()
            .filter(|p| p.view.session_id == bot.front_desk_session_id)
            .map(|p| p.view.clone())
            .collect();
        pending_approvals.sort_by(|a, b| {
            a.requested_at_ms
                .cmp(&b.requested_at_ms)
                .then_with(|| a.call_id.cmp(&b.call_id))
        });

        let signals: Vec<BotSignalUpdate> = lock(&self.signals)
            .iter()
            .filter(|s| s.bot_slug == slug)
            .cloned()
            .collect();

        let boards_by_proj = self.collect_project_boards().await;
        let task_views: Vec<Value> = tasks
            .into_iter()
            .rev()
            .map(|link| {
                let board_item = boards_by_proj
                    .get(&link.project_id)
                    .and_then(|b| b.iter().find(|i| i.session.id == link.session_id));
                let state = board_item.map_or(SessionActivityState::Ready, |i| i.state);
                json!({
                    "bot_slug": link.bot_slug,
                    "project_id": link.project_id,
                    "project_name": link.project_name,
                    "session_id": link.session_id,
                    "title": link.title,
                    "agent_class": link.agent_class,
                    "state": state,
                    "active_tool": board_item.and_then(|i| i.active_tool.clone()),
                    "pending_approvals": board_item.map_or(0, |i| i.pending_approvals),
                    "intent_summary": board_item.and_then(|i| i.session.intent_summary.clone()),
                    "model": board_item.map(|i| i.session.model.clone()),
                    "created_at": link.created_at,
                })
            })
            .collect();

        let scoped_projects = self.list_projects(Some(slug));
        let (board_tasks, messages) = {
            let guard = lock(&self.board);
            let b_tasks: Vec<BoardTask> = guard
                .tasks
                .iter()
                .filter(|t| t.owner_bot == slug)
                .cloned()
                .collect();
            let msgs: Vec<BotMessage> = guard
                .messages
                .iter()
                .filter(|m| m.to_bot == slug || m.to_bot == "all" || m.from_bot == slug)
                .rev()
                .take(40)
                .cloned()
                .collect();
            (b_tasks, msgs)
        };

        let pending_views = self.collect_pending_worker_approvals();
        let mut session_titles: HashMap<SessionId, String> = HashMap::new();
        for tv in &task_views {
            if let Some(sid_str) = tv.get("session_id").and_then(Value::as_str)
                && let Ok(sid) = SessionId::from_str(sid_str)
                && let Some(title) = tv.get("title").and_then(Value::as_str)
            {
                session_titles
                    .entry(sid)
                    .or_insert_with(|| title.to_owned());
            }
        }
        for bt in &board_tasks {
            if let Some(sid) = bt.worker_session_id {
                session_titles.insert(sid, bt.title.clone());
            }
        }
        let mut worker_approvals = Vec::new();
        let mut seen_app_ids = HashSet::new();
        for (pid, pname, ppath, repo_trusted, view) in pending_views {
            if let Some(title) = session_titles.get(&view.session_id)
                && seen_app_ids.insert(view.call_id.clone())
            {
                let mut val = serde_json::to_value(&view).unwrap_or_default();
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("project_id".into(), Value::String(pid));
                    obj.insert("project_name".into(), Value::String(pname));
                    obj.insert("project_path".into(), Value::String(ppath));
                    obj.insert("repo_trusted".into(), Value::Bool(repo_trusted));
                    obj.insert("task_title".into(), Value::String(title.clone()));
                }
                worker_approvals.push(val);
            }
        }
        Self::sort_approval_json_fifo(&mut worker_approvals);

        let effective_classes = self.projects.resolve(None).map_or_else(
            || bot.model_classes.clone(),
            |p| p.kernel.model_classes().merge_overlay(&bot.model_classes),
        );
        let global_fallback = self
            .projects
            .resolve(None)
            .map_or_default(|p| p.kernel.model_name());
        let effective_orchestrator =
            effective_classes.resolve(AgentClass::Orchestrator, &global_fallback);
        let effective_worker = effective_classes.resolve(AgentClass::Coder, &global_fallback);

        let todos_val = self.bot_todos_payload(slug, true);
        let schedules_val = self.schedule_list_payload(Some(slug));
        let canvases_val = self.canvas_list_payload(Some(slug), false);
        let playbook_str = lock(&self.workspace)
            .playbooks
            .get(slug)
            .cloned()
            .unwrap_or_default();

        Ok(json!({
            "bot": bot,
            "running": running,
            "events": events,
            "tasks": task_views,
            "board_tasks": board_tasks,
            "messages": messages,
            "signals": signals,
            "pending_approvals": pending_approvals,
            "worker_approvals": worker_approvals,
            "todos": todos_val.get("todos").cloned().unwrap_or_else(|| json!([])),
            "schedules": schedules_val.get("schedules").cloned().unwrap_or_else(|| json!([])),
            "canvases": canvases_val.get("canvases").cloned().unwrap_or_else(|| json!([])),
            "playbook": playbook_str,
            "effective_models": {
                "orchestrator": effective_orchestrator,
                "worker": effective_worker,
            },
            "scoped_projects": scoped_projects,
        }))
    }

    /// Launches a front-desk turn on the Bot's persistent session, resetting automatic swarm hop budget.
    ///
    /// When `target_project` is supplied (id, name, or path), resolves the project and prepends an
    /// explicit `[Target Project: ...]` header so multi-project dispatches stay unambiguous.
    pub fn prompt_bot(
        self: &Arc<Self>,
        slug: &str,
        prompt: &str,
        target_project: Option<&str>,
    ) -> Result<Value, (u16, String)> {
        let trimmed = prompt.trim();
        if trimmed.is_empty() {
            return Err((400, "prompt cannot be empty".to_owned()));
        }
        let resolved_target =
            if let Some(tp) = target_project.map(str::trim).filter(|s| !s.is_empty()) {
                let entry = self
                    .resolve_target_project(tp)
                    .map_err(|e| (400, e.to_string()))?;
                lock(&self.active_target_project).insert(slug.to_owned(), entry.id.clone());
                Some(entry)
            } else {
                let scoped = self.scoped_entries_for_bot(slug);
                if scoped.len() == 1 {
                    let single = Arc::clone(&scoped[0]);
                    lock(&self.active_target_project).insert(slug.to_owned(), single.id.clone());
                    Some(single)
                } else {
                    lock(&self.active_target_project).remove(slug);
                    None
                }
            };
        let final_prompt = if let Some(entry) = resolved_target {
            let path = entry
                .path
                .as_ref()
                .map_or_else(|| "remote-daemon".to_owned(), |p| p.display().to_string());
            format!(
                "[Target Project: {} (id: {}, path: {})]\n\n{}",
                entry.name, entry.id, path, trimmed
            )
        } else {
            trimmed.to_owned()
        };
        self.prompt_bot_internal(slug, &final_prompt, true)
    }

    /// Wakes `slug` with a swarm notification (`in_review`, `failed`, convergence, or peer message),
    /// coalescing updates safely if `slug` already has an active turn running.
    pub fn wake_bot(self: &Arc<Self>, slug: &str, message: String, reset_hops: bool) -> bool {
        if reset_hops {
            lock(&self.wake_hops).insert(slug.to_owned(), 0);
        } else {
            let mut hops = lock(&self.wake_hops);
            let count = hops.entry(slug.to_owned()).or_insert(0);
            if *count >= MAX_BOT_SWARM_HOPS {
                tracing::warn!(bot = %slug, hops = *count, "swarm hop cap reached; suppressing automatic wake");
                return false;
            }
            *count += 1;
        }

        let is_busy = lock(&self.active_turns).contains_key(slug);
        if is_busy {
            lock(&self.queued_wakes)
                .entry(slug.to_owned())
                .or_default()
                .push(message);
            return true;
        }

        self.prompt_bot_internal(slug, &message, false).is_ok()
    }

    fn prompt_bot_internal(
        self: &Arc<Self>,
        slug: &str,
        prompt: &str,
        reset_hops: bool,
    ) -> Result<Value, (u16, String)> {
        let trimmed = prompt.trim().to_owned();
        if trimmed.is_empty() {
            return Err((400, "prompt cannot be empty".to_owned()));
        }
        if reset_hops {
            lock(&self.wake_hops).insert(slug.to_owned(), 0);
        }
        let bot = {
            let guard = lock(&self.state);
            guard
                .bots
                .iter()
                .find(|b| b.slug == slug)
                .cloned()
                .ok_or_else(|| (404, format!("bot `{slug}` not found")))?
        };
        let Some(kernel) = self.kernel() else {
            return Err((500, "bot kernel unavailable".to_owned()));
        };

        {
            let mut active = lock(&self.active_turns);
            if active.contains_key(slug) {
                return Err((409, format!("bot `{slug}` is already processing a turn")));
            }
            active.insert(slug.to_owned(), self.cancel.child_token());
        }
        let turn_cancel = lock(&self.active_turns)
            .get(slug)
            .expect("just inserted")
            .clone();

        let (approval_tx, mut approval_rx) = mpsc::channel::<ApprovalRequest>(16);
        let mgr_for_app = Arc::clone(self);
        tokio::spawn(async move {
            while let Some(mut req) = approval_rx.recv().await {
                // A bot's run has no one watching to ask, so the model carries on without an answer.
                if req.refuse_question() {
                    continue;
                }
                let pending = PendingWebApproval::from_request(req);
                let call_id = pending.view.call_id.clone();
                let view = pending.view.clone();
                lock(&mgr_for_app.pending_approvals).insert(call_id, pending);
                mgr_for_app
                    .projects
                    .broadcast(WebBroadcastEvent::ApprovalRequested {
                        project_id: BOTS_PROJECT_ID.to_owned(),
                        approval: view,
                    });
            }
        });

        let mgr = Arc::clone(self);
        let slug_owned = slug.to_owned();
        let sid = bot.front_desk_session_id;
        tokio::spawn(async move {
            // Merge latest global model_classes beneath Bot overrides so partial overrides
            // (e.g. Worker-only override) still inherit global Orchestrator updates cleanly.
            if let Some(def_proj) = mgr.projects.resolve(None) {
                let merged = def_proj
                    .kernel
                    .model_classes()
                    .merge_overlay(&bot.model_classes);
                let gm = merged.resolve(AgentClass::Orchestrator, &def_proj.kernel.model_name());
                if !gm.trim().is_empty() {
                    let _ = kernel.set_session_model(sid, gm, merged).await;
                }
            }
            let turn_cancel_for_cleanup = turn_cancel.clone();
            let outcome = kernel
                .submit_turn(sid, trimmed, turn_cancel, Some(approval_tx))
                .await;
            if !turn_cancel_for_cleanup.is_cancelled() {
                lock(&mgr.active_turns).remove(&slug_owned);
            }
            {
                let mut approvals = lock(&mgr.pending_approvals);
                let expired: Vec<String> = approvals
                    .iter()
                    .filter(|(_, p)| p.view.session_id == sid)
                    .map(|(k, _)| k.clone())
                    .collect();
                for k in expired {
                    if let Some(p) = approvals.remove(&k) {
                        let _ = p.reply.send(ApprovalDecision::Deny);
                    }
                }
            }
            let was_cancelled = matches!(outcome, Ok(FinishReason::Cancelled));
            match outcome {
                Ok(reason) => {
                    mgr.projects.broadcast(WebBroadcastEvent::TurnFinished {
                        project_id: BOTS_PROJECT_ID.to_owned(),
                        session_id: sid,
                        finish_reason: format!("{reason:?}"),
                        error: None,
                    });
                }
                Err(err) => {
                    mgr.projects.broadcast(WebBroadcastEvent::TurnFinished {
                        project_id: BOTS_PROJECT_ID.to_owned(),
                        session_id: sid,
                        finish_reason: "Error".to_owned(),
                        error: Some(err.to_string()),
                    });
                }
            }

            if was_cancelled {
                lock(&mgr.queued_wakes).remove(&slug_owned);
            } else {
                let pending_wakes = lock(&mgr.queued_wakes)
                    .remove(&slug_owned)
                    .unwrap_or_default();
                if !pending_wakes.is_empty() && !mgr.cancel.is_cancelled() {
                    let batched = format!(
                        "# Queued Swarm Updates\n\n{}",
                        pending_wakes.join("\n\n---\n\n")
                    );
                    let _ = mgr.prompt_bot_internal(&slug_owned, &batched, false);
                }
            }
        });

        Ok(json!({
            "started": true,
            "slug": bot.slug,
            "session_id": bot.front_desk_session_id,
        }))
    }

    /// Cancels any active front-desk turn for `slug` and denies any pending front-desk approvals.
    pub fn cancel_bot(&self, slug: &str) -> bool {
        let mut cancelled = false;
        if let Some(tok) = lock(&self.active_turns).remove(slug) {
            tok.cancel();
            cancelled = true;
        }
        lock(&self.queued_wakes).remove(slug);
        let sid = lock(&self.state)
            .bots
            .iter()
            .find(|b| b.slug == slug)
            .map(|b| b.front_desk_session_id);
        if let (Some(kernel), Some(sid)) = (self.kernel(), sid)
            && kernel.cancel_session_turn(sid)
        {
            cancelled = true;
        }
        if let Some(sid) = sid {
            let drained: Vec<(String, PendingWebApproval)> = {
                let mut approvals = lock(&self.pending_approvals);
                let ids: Vec<String> = approvals
                    .iter()
                    .filter(|(_, p)| p.view.session_id == sid)
                    .map(|(k, _)| k.clone())
                    .collect();
                ids.into_iter()
                    .filter_map(|id| approvals.remove(&id).map(|p| (id, p)))
                    .collect()
            };
            for (call_id, pending) in drained {
                let _ = pending.reply.send(ApprovalDecision::Deny);
                self.projects
                    .broadcast(WebBroadcastEvent::ApprovalResolved {
                        project_id: BOTS_PROJECT_ID.to_owned(),
                        call_id,
                        decision: "deny".to_owned(),
                    });
                cancelled = true;
            }
        }
        cancelled
    }

    /// Forks the Bot's front-desk session before `at_seq`, updates the Bot's active front-desk
    /// session pointer, and re-runs `prompt` cleanly on the branched conversation.
    pub async fn edit_bot_message(
        self: &Arc<Self>,
        slug: &str,
        at_seq: u64,
        prompt: &str,
        target_project: Option<&str>,
    ) -> Result<Value, (u16, String)> {
        let trimmed = prompt.trim();
        if trimmed.is_empty() {
            return Err((400, "prompt cannot be empty".to_owned()));
        }
        let old_sid = {
            let guard = lock(&self.state);
            guard
                .bots
                .iter()
                .find(|b| b.slug == slug)
                .map(|b| b.front_desk_session_id)
                .ok_or_else(|| (404, format!("bot `{slug}` not found")))?
        };
        let Some(kernel) = self.kernel() else {
            return Err((500, "bot kernel unavailable".to_owned()));
        };

        let _ = self.cancel_bot(slug);
        let fork_at = at_seq.saturating_sub(1);
        let forked = kernel
            .fork_session(old_sid, fork_at)
            .await
            .map_err(|e| (400, e.to_string()))?;

        let updated_bot = {
            let mut guard = lock(&self.state);
            let Some(bot) = guard.bots.iter_mut().find(|b| b.slug == slug) else {
                return Err((404, format!("bot `{slug}` not found")));
            };
            bot.front_desk_session_id = forked.id;
            let cloned = bot.clone();
            self.save_locked(&guard).map_err(|e| (500, e))?;
            cloned
        };

        self.prompt_bot(slug, trimmed, target_project)?;
        Ok(json!({
            "started": true,
            "slug": slug,
            "session_id": forked.id,
            "previous_session_id": old_sid,
            "bot": updated_bot,
        }))
    }

    /// Creates a fresh front-desk session for `slug` (used by `/new` on a Bot front desk).
    pub async fn reset_bot_session(self: &Arc<Self>, slug: &str) -> Result<Value, (u16, String)> {
        let (old_sid, display_name, model_classes) = {
            let guard = lock(&self.state);
            let Some(bot) = guard.bots.iter().find(|b| b.slug == slug) else {
                return Err((404, format!("bot `{slug}` not found")));
            };
            (
                bot.front_desk_session_id,
                bot.display_name.clone(),
                bot.model_classes.clone(),
            )
        };
        let Some(kernel) = self.kernel() else {
            return Err((500, "bot kernel unavailable".to_owned()));
        };

        let _ = self.cancel_bot(slug);
        let session = kernel
            .create_session(format!("Bot: {display_name} (@{slug})"))
            .await
            .map_err(|e| (500, e.to_string()))?;
        if !model_classes.is_empty() {
            let primary = model_classes
                .orchestrator
                .clone()
                .or_else(|| model_classes.coder.clone())
                .unwrap_or_default();
            if !primary.is_empty() {
                let _ = kernel
                    .set_session_model(session.id, primary, model_classes)
                    .await;
            }
        }

        let updated_bot = {
            let mut guard = lock(&self.state);
            let Some(bot) = guard.bots.iter_mut().find(|b| b.slug == slug) else {
                return Err((404, format!("bot `{slug}` not found")));
            };
            bot.front_desk_session_id = session.id;
            let cloned = bot.clone();
            self.save_locked(&guard).map_err(|e| (500, e))?;
            cloned
        };

        Ok(json!({
            "slug": slug,
            "session_id": session.id,
            "previous_session_id": old_sid,
            "bot": updated_bot,
        }))
    }

    /// Marks all signals for `slug` as read.
    pub fn clear_signals(&self, slug: &str) {
        let mut sigs = lock(&self.signals);
        for s in sigs.iter_mut() {
            if s.bot_slug == slug {
                s.read = true;
            }
        }
    }

    /// Resolves a pending tool approval on the Bot kernel (`__bots__`).
    pub fn resolve_approval(
        &self,
        call_id: &str,
        decision: ApprovalDecision,
        label: &str,
    ) -> Result<(), (u16, String)> {
        let pending = lock(&self.pending_approvals).remove(call_id);
        let Some(entry) = pending else {
            return Err((404, format!("no pending bot approval `{call_id}`")));
        };
        let _ = entry.reply.send(decision);
        self.projects
            .broadcast(WebBroadcastEvent::ApprovalResolved {
                project_id: BOTS_PROJECT_ID.to_owned(),
                call_id: call_id.to_owned(),
                decision: label.to_owned(),
            });
        Ok(())
    }

    /// Propagates global provider endpoint updates to the Bot kernel if separate.
    pub fn reconfigure_providers(&self, endpoints: ProviderEndpointsConfig) {
        if let Some(kernel) = self.bot_kernel.get() {
            let _ = kernel.reconfigure_providers(endpoints);
        }
    }

    /// Propagates credential updates to the Bot kernel if separate.
    pub fn reconfigure_credentials(&self, credentials: EpiCradleCredentials) {
        if let Some(kernel) = self.bot_kernel.get() {
            let _ = kernel.reconfigure_credentials(credentials);
        }
    }

    /// Propagates global default `ModelClassConfig` updates to the Bot kernel.
    pub fn set_model_classes(&self, classes: ModelClassConfig) {
        if let Some(kernel) = self.bot_kernel.get() {
            let _ = kernel.set_model_classes(classes);
        }
    }

    /// Propagates Cedar `ApprovalMode` changes to the dedicated Bot kernel.
    pub fn set_approval_mode(&self, mode: ApprovalMode) {
        if let Some(kernel) = self.bot_kernel.get() {
            kernel.set_approval_mode(mode);
        }
    }

    /// Returns the filtered cross-project Kanban + Task DAG snapshot for Web UI / API.
    pub fn board_snapshot_payload(
        &self,
        bot: Option<&str>,
        project: Option<&str>,
        epic_id: Option<&str>,
        column: Option<&str>,
    ) -> Value {
        let pending_by_session = self.collect_pending_worker_approvals();
        let project_paths: HashMap<String, String> = self
            .projects
            .all_entries()
            .into_iter()
            .map(|e| {
                let path = e
                    .path
                    .as_ref()
                    .map_or_else(|| "remote-daemon".to_owned(), |p| p.display().to_string());
                (e.id.clone(), path)
            })
            .collect();
        let board = lock(&self.board);
        let counts = board.summary_counts();
        let proj_filter = project.map(str::trim).filter(|s| !s.is_empty());
        let bot_filter = bot.map(str::trim).filter(|s| !s.is_empty());
        let epic_filter = epic_id.map(str::trim).filter(|s| !s.is_empty());
        let col_filter = column
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|c| BoardColumn::from_str(c).ok());

        let tasks: Vec<Value> = board
            .tasks
            .iter()
            .filter(|t| bot_filter.is_none_or(|b| t.owner_bot == b))
            .filter(|t| {
                proj_filter
                    .is_none_or(|p| t.project_id == p || t.project_name.eq_ignore_ascii_case(p))
            })
            .filter(|t| epic_filter.is_none_or(|e| t.epic_id.as_deref() == Some(e)))
            .filter(|t| col_filter.is_none_or(|c| t.column == c))
            .map(|t| {
                let mut val = serde_json::to_value(t).unwrap_or_default();
                if let Some(obj) = val.as_object_mut() {
                    if let Some(ppath) = project_paths.get(&t.project_id) {
                        obj.insert("project_path".into(), Value::String(ppath.clone()));
                    }
                    if let Some(sid) = t.worker_session_id
                        && let Some((pid, pname, ppath, repo_trusted, view)) = pending_by_session
                            .iter()
                            .find(|(_, _, _, _, v)| v.session_id == sid)
                    {
                        let mut app_val = serde_json::to_value(view).unwrap_or_default();
                        if let Some(app_obj) = app_val.as_object_mut() {
                            app_obj.insert("project_id".into(), Value::String(pid.clone()));
                            app_obj.insert("project_name".into(), Value::String(pname.clone()));
                            app_obj.insert("project_path".into(), Value::String(ppath.clone()));
                            app_obj.insert("repo_trusted".into(), Value::Bool(*repo_trusted));
                        }
                        obj.insert("pending_approval".into(), app_val);
                    }
                }
                val
            })
            .collect();

        let messages: Vec<BotMessage> = board
            .messages
            .iter()
            .filter(|m| {
                bot_filter.is_none_or(|b| m.to_bot == b || m.to_bot == "all" || m.from_bot == b)
            })
            .rev()
            .take(50)
            .cloned()
            .collect();

        json!({
            "auto_drive": board.auto_drive,
            "max_parallel_workers": board.max_parallel_workers,
            "epic_budgets": board.epic_budgets,
            "counts": counts,
            "tasks": tasks,
            "messages": messages,
        })
    }

    /// Sets or clears a hard per-epic USD budget ceiling on the Swarm Kanban board.
    pub fn set_epic_budget(
        &self,
        epic_id: &str,
        max_usd: Option<f64>,
    ) -> Result<Value, (u16, String)> {
        let clean_epic = epic_id.trim();
        if clean_epic.is_empty() {
            return Err((400, "`epic_id` cannot be empty".to_owned()));
        }
        let clean_max = max_usd.filter(|v| v.is_finite() && *v > 0.0);
        let budgets = {
            let mut board = lock(&self.board);
            if let Some(limit) = clean_max {
                board.epic_budgets.insert(clean_epic.to_owned(), limit);
            } else {
                board.epic_budgets.remove(clean_epic);
            }
            let epic_spent: f64 = board
                .tasks
                .iter()
                .filter(|t| t.epic_id.as_deref() == Some(clean_epic))
                .map(|t| t.spent_usd)
                .sum();
            if clean_max.is_none_or(|cap| epic_spent < cap) {
                let now = Timestamp::now();
                let mut unblocked = false;
                for task in &mut board.tasks {
                    if task.epic_id.as_deref() == Some(clean_epic)
                        && task.column == BoardColumn::Blocked
                        && task.is_budget_blocked()
                    {
                        task.column = BoardColumn::Backlog;
                        task.error = None;
                        task.updated_at = now;
                        unblocked = true;
                    }
                }
                if unblocked {
                    board.reconcile_dag();
                }
            }
            self.save_board_locked(&board).map_err(|e| (500, e))?;
            board.epic_budgets.clone()
        };
        self.projects.broadcast(WebBroadcastEvent::BoardUpdated {
            reason: "epic_budget_updated".to_owned(),
            epic_id: Some(clean_epic.to_owned()),
        });
        Ok(json!({
            "epic_id": clean_epic,
            "max_usd": clean_max,
            "epic_budgets": budgets,
        }))
    }

    fn task_worktree_dir(&self, project_id: &str, task_id: &str) -> PathBuf {
        let sanitize = |raw: &str| -> String {
            let s: String = raw
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                        c
                    } else {
                        '-'
                    }
                })
                .take(40)
                .collect();
            if s.is_empty() { "item".to_owned() } else { s }
        };
        let base = self
            .board_path
            .as_deref()
            .and_then(Path::parent)
            .map_or_else(
                || std::env::temp_dir().join("epicradle"),
                std::path::Path::to_path_buf,
            );
        base.join("worktrees")
            .join(sanitize(project_id))
            .join(sanitize(task_id))
    }

    fn cleanup_task_worktree(&self, project_id: &str, wt_dir: PathBuf) {
        if let Some(entry) = self.projects.resolve(Some(project_id))
            && let Err(error) = entry.kernel.remove_managed_worktree(wt_dir)
        {
            tracing::warn!(%project_id,%error, "managed worktree cleanup failed");
        }
    }

    /// Forks 1..=4 competing parallel `ManagedWorktree` worker tasks seeded from a session checkpoint.
    #[allow(clippy::too_many_arguments)]
    pub async fn fork_approaches_from_checkpoint(
        &self,
        owner_bot: &str,
        project_query: Option<&str>,
        session_id: Option<SessionId>,
        at_seq: Option<u64>,
        checkpoint_id: Option<&str>,
        approaches: Vec<ForkApproachSpec>,
    ) -> Result<Value, RuntimeError> {
        if approaches.is_empty() || approaches.len() > 4 {
            return Err(RuntimeError::InvalidInput(
                "fork-approaches requires between 1 and 4 approaches".into(),
            ));
        }
        let owner = owner_bot.trim().to_ascii_lowercase();
        let resolved_owner = {
            let guard = lock(&self.state);
            if guard.bots.iter().any(|b| b.slug == owner) {
                owner
            } else {
                guard
                    .bots
                    .first()
                    .map_or_else(|| "lead".to_owned(), |b| b.slug.clone())
            }
        };

        let entry = if let Some(q) = project_query.filter(|s| !s.trim().is_empty()) {
            self.resolve_target_project(q)?
        } else {
            let all = self.projects.all_entries();
            if all.len() == 1 {
                Arc::clone(&all[0])
            } else {
                self.projects
                    .resolve(None)
                    .ok_or_else(|| RuntimeError::InvalidInput("no active project open".into()))?
            }
        };

        // Resolve `(checkpoint_id, tree_oid)` from existing session checkpoint or capture a fresh one.
        let (resolved_cp_id, base_tree_oid) = if let Some(sid) = session_id {
            let checkpoints = entry.kernel.list_checkpoints(sid).await.unwrap_or_default();
            let chosen = if let Some(want_id) = checkpoint_id.filter(|s| !s.trim().is_empty()) {
                checkpoints.into_iter().find(|c| c.checkpoint_id == want_id)
            } else if let Some(seq) = at_seq {
                checkpoints
                    .into_iter()
                    .filter(|c| c.seq <= seq || c.label == "pre-turn")
                    .min_by_key(|c| c.seq.abs_diff(seq))
            } else {
                checkpoints.into_iter().next()
            };
            if let Some(cp) = chosen {
                let tree = match cp.kind {
                    CheckpointKind::GitTree { tree_oid, .. } => Some(tree_oid),
                    CheckpointKind::CasManifest { .. } => None,
                };
                (Some(cp.checkpoint_id), tree)
            } else if let Ok(cp) = entry
                .kernel
                .capture_session_checkpoint(sid, "fork-base".to_owned())
                .await
            {
                let tree = match cp.kind {
                    CheckpointKind::GitTree { tree_oid, .. } => Some(tree_oid),
                    CheckpointKind::CasManifest { .. } => None,
                };
                (Some(cp.checkpoint_id), tree)
            } else {
                (None, None)
            }
        } else if let Ok(Some((cp_id, tree_oid))) =
            entry.kernel.capture_workspace_tree("fork-base".to_owned())
        {
            (
                Some(checkpoint_id.map_or(cp_id, ToOwned::to_owned)),
                Some(tree_oid),
            )
        } else {
            (checkpoint_id.map(ToOwned::to_owned), None)
        };

        let now = Timestamp::now();
        let epic_id = format!(
            "fork-{}",
            ulid::Ulid::generate().to_string()[..8].to_ascii_lowercase()
        );
        let mut created = Vec::with_capacity(approaches.len());
        for (idx, app) in approaches.into_iter().enumerate() {
            let label = app.label.trim().to_owned();
            let prompt = app.prompt.trim().to_owned();
            if label.is_empty() || prompt.is_empty() {
                return Err(RuntimeError::InvalidInput(
                    "each forked approach requires non-empty `label` and `prompt`".into(),
                ));
            }
            let model_note = app
                .model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map_or(String::new(), |m| {
                    format!("\n\nPreferred approach model: `{m}`")
                });
            let tid = format!("{epic_id}-a{}", idx + 1);
            created.push(BoardTask {
                id: tid,
                epic_id: Some(epic_id.clone()),
                title: label,
                description: format!("{prompt}{model_note}"),
                acceptance_criteria: vec![
                    "Changes isolated in ManagedWorktree from shared checkpoint".to_owned(),
                    "Verify relevant checks cleanly before Review Gate".to_owned(),
                ],
                project_id: entry.id.clone(),
                project_name: entry.name.clone(),
                owner_bot: resolved_owner.clone(),
                reviewer_bot: None,
                agent_class: AgentClass::Coder,
                column: BoardColumn::Ready,
                depends_on: Vec::new(),
                review_required: true,
                use_worktree: true,
                worker_session_id: None,
                result_summary: None,
                diff_preview: None,
                patch_blob_hash: None,
                patch_applied: false,
                error: None,
                worktree_path: None,
                base_checkpoint_id: resolved_cp_id.clone(),
                base_tree_oid: base_tree_oid.clone(),
                max_budget_usd: None,
                spent_usd: 0.0,
                created_at: now,
                updated_at: now,
                completed_at: None,
            });
        }

        let created_ids: Vec<String> = created.iter().map(|t| t.id.clone()).collect();
        {
            let mut board = lock(&self.board);
            let mut candidate = board.clone();
            candidate.tasks.extend(created);
            candidate
                .validate_dag()
                .map_err(RuntimeError::InvalidInput)?;
            candidate.reconcile_dag();
            self.save_board_locked(&candidate)
                .map_err(RuntimeError::Tool)?;
            *board = candidate;
        }
        self.projects.broadcast(WebBroadcastEvent::BoardUpdated {
            reason: "fork_approaches_created".to_owned(),
            epic_id: Some(epic_id.clone()),
        });

        let dispatch = self
            .board_run_ready(None, json!({ "epic_id": epic_id }))
            .await?;
        let tasks_out: Vec<BoardTask> = {
            let board = lock(&self.board);
            board
                .tasks
                .iter()
                .filter(|t| created_ids.contains(&t.id))
                .cloned()
                .collect()
        };
        Ok(json!({
            "epic_id": epic_id,
            "checkpoint_id": resolved_cp_id,
            "base_tree_oid": base_tree_oid,
            "tasks": tasks_out,
            "dispatched": dispatch,
        }))
    }

    /// Removes completed `Done` tasks that have no non-`Done` downstream dependents (preserving DAG integrity).
    pub fn clear_done_board_tasks(&self) -> Result<Value, (u16, String)> {
        let (removed_count, cleanup_worktrees) = {
            let mut board = lock(&self.board);
            let protected_deps: HashSet<String> = board
                .tasks
                .iter()
                .filter(|t| t.column != BoardColumn::Done)
                .flat_map(|t| t.depends_on.iter().cloned())
                .collect();
            let cleanup_wts: Vec<(String, PathBuf)> = board
                .tasks
                .iter()
                .filter(|t| t.column == BoardColumn::Done && !protected_deps.contains(&t.id))
                .filter_map(|t| {
                    t.worktree_path
                        .as_ref()
                        .map(|wt| (t.project_id.clone(), wt.clone()))
                })
                .collect();
            let before = board.tasks.len();
            board
                .tasks
                .retain(|t| t.column != BoardColumn::Done || protected_deps.contains(&t.id));
            let removed = before.saturating_sub(board.tasks.len());
            if removed > 0 {
                let remaining: HashSet<String> = board.tasks.iter().map(|t| t.id.clone()).collect();
                for t in &mut board.tasks {
                    t.depends_on.retain(|d| remaining.contains(d));
                }
                self.save_board_locked(&board).map_err(|e| (500, e))?;
            }
            (removed, cleanup_wts)
        };
        for (pid, wt_dir) in cleanup_worktrees {
            self.cleanup_task_worktree(&pid, wt_dir);
        }
        if removed_count > 0 {
            self.projects.broadcast(WebBroadcastEvent::BoardUpdated {
                reason: "done_cleared".to_owned(),
                epic_id: None,
            });
        }
        Ok(json!({ "removed_count": removed_count }))
    }

    /// Updates global Swarm Board execution settings (`auto_drive`, `max_parallel_workers`).
    pub fn update_board_settings(
        &self,
        auto_drive: Option<bool>,
        max_parallel_workers: Option<usize>,
    ) -> Result<Value, (u16, String)> {
        let (ad, mp) = {
            let mut board = lock(&self.board);
            if let Some(v) = auto_drive {
                board.auto_drive = v;
            }
            if let Some(m) = max_parallel_workers {
                board.max_parallel_workers = m.clamp(1, 16);
            }
            self.save_board_locked(&board).map_err(|e| (500, e))?;
            (board.auto_drive, board.max_parallel_workers)
        };
        self.projects.broadcast(WebBroadcastEvent::BoardUpdated {
            reason: "settings_updated".to_owned(),
            epic_id: None,
        });
        Ok(json!({
            "auto_drive": ad,
            "max_parallel_workers": mp,
        }))
    }

    /// Deletes a task from the Kanban board and detaches it from any downstream `depends_on` edges.
    pub fn delete_board_task(&self, task_id: &str) -> Result<Value, (u16, String)> {
        let mut epic_id = None;
        let cleanup_wt: Option<(String, PathBuf)>;
        {
            let mut board = lock(&self.board);
            let before = board.tasks.len();
            if let Some(found) = board.tasks.iter().find(|t| t.id == task_id) {
                epic_id.clone_from(&found.epic_id);
                cleanup_wt = found
                    .worktree_path
                    .as_ref()
                    .map(|wt| (found.project_id.clone(), wt.clone()));
            } else {
                cleanup_wt = None;
            }
            board.tasks.retain(|t| t.id != task_id);
            if board.tasks.len() == before {
                return Err((404, format!("board task `{task_id}` not found")));
            }
            for t in &mut board.tasks {
                t.depends_on.retain(|d| d != task_id);
            }
            board.reconcile_dag();
            self.save_board_locked(&board).map_err(|e| (500, e))?;
        }
        if let Some((pid, wt_dir)) = cleanup_wt {
            self.cleanup_task_worktree(&pid, wt_dir);
        }
        self.projects.broadcast(WebBroadcastEvent::BoardUpdated {
            reason: "task_deleted".to_owned(),
            epic_id,
        });
        Ok(json!({ "deleted": task_id }))
    }

    /// Lists peer mailbox messages filtered optionally by Bot slug (`to_bot` / `"all"` / `from_bot`).
    pub fn list_messages_payload(&self, bot: Option<&str>) -> Value {
        let board = lock(&self.board);
        let filter = bot.map(str::trim).filter(|s| !s.is_empty());
        let messages: Vec<BotMessage> = board
            .messages
            .iter()
            .filter(|m| {
                filter.is_none_or(|b| m.to_bot == b || m.to_bot == "all" || m.from_bot == b)
            })
            .rev()
            .take(80)
            .cloned()
            .collect();
        json!({ "messages": messages })
    }

    /// Reads the full unclipped unified diff stored in CAS for a board task (`diff_preview` fallback).
    pub async fn board_task_patch_payload(&self, task_id: &str) -> Result<Value, (u16, String)> {
        let task = {
            let board = lock(&self.board);
            board
                .tasks
                .iter()
                .find(|t| t.id == task_id)
                .cloned()
                .ok_or_else(|| (404, format!("board task `{task_id}` not found")))?
        };
        let mut full_patch = None;
        if let Some(ref hash) = task.patch_blob_hash
            && let Some(entry) = self.projects.resolve(Some(&task.project_id))
            && let Ok(Some(text)) = entry.kernel.read_cas_patch(hash.clone()).await
        {
            full_patch = Some(text);
        }
        let patch = full_patch
            .or_else(|| task.diff_preview.clone())
            .unwrap_or_default();
        Ok(json!({
            "task_id": task.id,
            "patch_blob_hash": task.patch_blob_hash,
            "patch_applied": task.patch_applied,
            "patch": patch,
        }))
    }

    /// Returns live event stream + running status for the inline Worker Inspector drawer.
    pub async fn board_task_worker_events(&self, task_id: &str) -> Result<Value, (u16, String)> {
        let task = {
            let board = lock(&self.board);
            board
                .tasks
                .iter()
                .find(|t| t.id == task_id)
                .cloned()
                .ok_or_else(|| (404, format!("board task `{task_id}` not found")))?
        };
        let (running, events) = if let Some(sid) = task.worker_session_id
            && let Some(entry) = self.projects.resolve(Some(&task.project_id))
        {
            let is_running = lock(&entry.active_turns).contains_key(&sid);
            let evs = entry.kernel.load_events(sid).await.unwrap_or_default();
            (is_running, evs)
        } else {
            (false, Vec::new())
        };
        Ok(json!({
            "task": task,
            "running": running,
            "events": events,
        }))
    }

    /// Injects operator mid-flight steering guidance onto a Board Task and resumes/redirects its worker session.
    pub async fn steer_board_task(
        self: &Arc<Self>,
        task_id: &str,
        message: &str,
    ) -> Result<Value, (u16, String)> {
        let trimmed = message.trim();
        if trimmed.is_empty() {
            return Err((400, "steering `message` cannot be empty".to_owned()));
        }
        let (task_snapshot, epic_id) = {
            let mut board = lock(&self.board);
            let Some(pos) = board.tasks.iter().position(|t| t.id == task_id) else {
                return Err((404, format!("board task `{task_id}` not found")));
            };
            let _ = write!(
                board.tasks[pos].description,
                "\n\n# Operator Steering Guidance\n{trimmed}"
            );
            board.tasks[pos].updated_at = Timestamp::now();
            if board.tasks[pos].worker_session_id.is_some() {
                board.tasks[pos].column = BoardColumn::InProgress;
                board.tasks[pos].error = None;
            }
            let _ = self.save_board_locked(&board);
            let snap = board.tasks[pos].clone();
            let eid = snap.epic_id.clone();
            (snap, eid)
        };
        self.projects.broadcast(WebBroadcastEvent::BoardUpdated {
            reason: "task_steered".to_owned(),
            epic_id,
        });

        let mut relaunched = false;
        if let Some(sid) = task_snapshot.worker_session_id
            && let Some(entry) = self.projects.resolve(Some(&task_snapshot.project_id))
        {
            let prev_cancel = lock(&entry.active_turns).remove(&sid);
            if let Some(tok) = prev_cancel {
                tok.cancel();
                tokio::time::sleep(std::time::Duration::from_millis(60)).await;
            }
            let steer_prompt = format!(
                "[Operator Mid-Flight Steering Guidance]\n{trimmed}\n\nAdjust your current approach on board task `{}` immediately using this guidance, verify relevant checks/tests, and report concisely.",
                task_snapshot.id
            );

            let turn_cancel = self.cancel.child_token();
            lock(&entry.active_turns).insert(sid, turn_cancel.clone());
            let (approval_tx, approval_rx) = mpsc::channel::<ApprovalRequest>(16);
            self.spawn_approval_forwarder(&entry, approval_rx);
            let pm = Arc::clone(&self.projects);
            let proj = Arc::clone(&entry);
            let wt_opt = task_snapshot.worktree_path.clone();
            let base_tree_opt = task_snapshot.base_tree_oid.clone();
            let task_id_owned = task_snapshot.id.clone();
            let mgr_opt = self.self_arc();
            tokio::spawn(async move {
                let res = if let Some(wt_dir) = wt_opt {
                    proj.kernel
                        .submit_managed_worktree_turn(
                            sid,
                            wt_dir,
                            base_tree_opt,
                            steer_prompt,
                            turn_cancel,
                            Some(approval_tx),
                        )
                        .await
                } else {
                    proj.kernel
                        .submit_turn(sid, steer_prompt, turn_cancel, Some(approval_tx))
                        .await
                        .map(|finish_reason| IsolatedTurnOutcome {
                            finish_reason,
                            diff_preview: None,
                            patch_blob_hash: None,
                        })
                };
                lock(&proj.active_turns).remove(&sid);
                match res {
                    Ok(IsolatedTurnOutcome {
                        finish_reason,
                        diff_preview,
                        patch_blob_hash,
                    }) => {
                        if let Some(ref mgr) = mgr_opt
                            && (diff_preview.is_some() || patch_blob_hash.is_some())
                        {
                            let mut board = lock(&mgr.board);
                            if let Some(t) = board.tasks.iter_mut().find(|x| x.id == task_id_owned)
                            {
                                t.diff_preview = diff_preview;
                                t.patch_blob_hash = patch_blob_hash;
                                t.patch_applied = false;
                                let _ = mgr.save_board_locked(&board);
                            }
                        }
                        pm.broadcast(WebBroadcastEvent::TurnFinished {
                            project_id: proj.id.clone(),
                            session_id: sid,
                            finish_reason: format!("{finish_reason:?}"),
                            error: None,
                        });
                    }
                    Err(err) => pm.broadcast(WebBroadcastEvent::TurnFinished {
                        project_id: proj.id.clone(),
                        session_id: sid,
                        finish_reason: "Error".to_owned(),
                        error: Some(err.to_string()),
                    }),
                }
            });
            relaunched = true;
        }
        Ok(json!({
            "task": task_snapshot,
            "steered": true,
            "relaunched": relaunched,
        }))
    }

    /// Builds the unified cross-project human Attention Queue (approvals, reviews, failures, signals, `ActionCards`).
    #[must_use = "returns unified operator attention triage payload"]
    pub async fn attention_queue_payload(&self) -> Value {
        let mut approvals: Vec<Value> = {
            let guard = lock(&self.pending_approvals);
            guard
                .values()
                .map(|p| {
                    let mut v = serde_json::to_value(&p.view).unwrap_or_default();
                    if let Some(obj) = v.as_object_mut() {
                        obj.insert(
                            "project_id".into(),
                            Value::String(BOTS_PROJECT_ID.to_owned()),
                        );
                        obj.insert(
                            "project_name".into(),
                            Value::String("Bots Front Desk".to_owned()),
                        );
                    }
                    v
                })
                .collect()
        };
        let mut pending_cards: Vec<Value> = Vec::new();
        for entry in self.projects.all_entries() {
            let ppath = entry
                .path
                .as_ref()
                .map_or_else(|| "remote-daemon".to_owned(), |p| p.display().to_string());
            let repo_trusted = entry.kernel.policy_snapshot().repo_trusted;
            for view in entry.pending_approval_views() {
                let mut v = serde_json::to_value(&view).unwrap_or_default();
                if let Some(obj) = v.as_object_mut() {
                    obj.insert("project_id".into(), Value::String(entry.id.clone()));
                    obj.insert("project_name".into(), Value::String(entry.name.clone()));
                    obj.insert("project_path".into(), Value::String(ppath.clone()));
                    obj.insert("repo_trusted".into(), Value::Bool(repo_trusted));
                }
                approvals.push(v);
            }
            if let Ok(cards) = entry
                .kernel
                .list_action_cards(Some(ActionCardStatus::Pending), 50)
                .await
            {
                for card in cards {
                    pending_cards.push(json!({
                        "project_id": entry.id,
                        "project_name": entry.name,
                        "project_path": ppath,
                        "card": card,
                    }));
                }
            }
        }

        Self::sort_approval_json_fifo(&mut approvals);

        let (in_review_tasks, failed_tasks) = {
            let board = lock(&self.board);
            let in_review: Vec<BoardTask> = board
                .tasks
                .iter()
                .filter(|t| t.column == BoardColumn::InReview)
                .cloned()
                .collect();
            let failed: Vec<BoardTask> = board
                .tasks
                .iter()
                .filter(|t| t.column == BoardColumn::Failed)
                .cloned()
                .collect();
            (in_review, failed)
        };
        let unread_signals: Vec<BotSignalUpdate> = lock(&self.signals)
            .iter()
            .filter(|s| !s.read)
            .cloned()
            .collect();

        let total_count = approvals.len()
            + in_review_tasks.len()
            + failed_tasks.len()
            + unread_signals.len()
            + pending_cards.len();

        json!({
            "total_count": total_count,
            "approvals": approvals,
            "in_review_tasks": in_review_tasks,
            "failed_tasks": failed_tasks,
            "unread_signals": unread_signals,
            "pending_cards": pending_cards,
        })
    }

    async fn spawn_board_worker_session(
        &self,
        task: &BoardTask,
        prompt: String,
    ) -> Result<(SessionId, String, String, Option<PathBuf>), RuntimeError> {
        let entry = self.resolve_target_project(&task.project_id)?;
        let bot_classes = {
            let guard = lock(&self.state);
            guard
                .bots
                .iter()
                .find(|b| b.slug == task.owner_bot)
                .map_or_default(|b| b.model_classes.clone())
        };

        let proj_classes = entry.kernel.model_classes();
        let merged = proj_classes.merge_overlay(&bot_classes);
        let resolved_model = merged.resolve(task.agent_class, &entry.kernel.model_name());
        if resolved_model.trim().is_empty() {
            return Err(RuntimeError::InvalidInput(
                "No model selected — configure a provider and model in Web UI or Settings first."
                    .into(),
            ));
        }

        // Automatically isolate concurrent `Coder` workers touching the same repository
        // (including already-active `bot_dispatch` turns, or when `use_worktree` is requested)
        // to prevent conflicting file edits.
        let isolate_worktree = task.use_worktree
            || task.worktree_path.is_some()
            || task.base_tree_oid.is_some()
            || (task.agent_class == AgentClass::Coder
                && self.project_has_concurrent_active_turn(&entry, Some(&task.id)));

        let session_title = format!("[@{}] [{}] {}", task.owner_bot, task.id, task.title);
        let mut session_classes = merged;
        session_classes.orchestrator = Some(resolved_model.clone());
        let session = entry
            .kernel
            .create_worker_session(
                session_title,
                resolved_model.clone(),
                session_classes,
                task.agent_class,
            )
            .await?;

        if let Some(max_usd) = task.max_budget_usd.filter(|v| v.is_finite() && *v > 0.0) {
            let _ = entry
                .kernel
                .set_session_budget(
                    session.id,
                    BudgetLimits {
                        max_usd: Some(max_usd),
                        ..BudgetLimits::default()
                    },
                )
                .await;
        }

        {
            let mut guard = lock(&self.state);
            guard.tasks.push(BotTaskLink {
                bot_slug: task.owner_bot.clone(),
                project_id: entry.id.clone(),
                project_name: entry.name.clone(),
                session_id: session.id,
                title: task.title.clone(),
                agent_class: task.agent_class,
                created_at: Timestamp::now(),
            });
            let _ = self.save_locked(&guard);
        }

        let worktree_dir = isolate_worktree.then(|| {
            task.worktree_path
                .clone()
                .unwrap_or_else(|| self.task_worktree_dir(&entry.id, &task.id))
        });

        let turn_cancel = self.cancel.child_token();
        lock(&entry.active_turns).insert(session.id, turn_cancel.clone());
        let (approval_tx, approval_rx) = mpsc::channel::<ApprovalRequest>(16);
        self.spawn_approval_forwarder(&entry, approval_rx);

        let pm = Arc::clone(&self.projects);
        let proj = Arc::clone(&entry);
        let sid = session.id;
        let task_id_owned = task.id.clone();
        let wt_for_spawn = worktree_dir.clone();
        let base_tree_for_spawn = task.base_tree_oid.clone();
        let mgr_opt = self.self_arc();
        tokio::spawn(async move {
            let outcome = if let Some(wt_dir) = wt_for_spawn {
                proj.kernel
                    .submit_managed_worktree_turn(
                        sid,
                        wt_dir,
                        base_tree_for_spawn,
                        prompt,
                        turn_cancel,
                        Some(approval_tx),
                    )
                    .await
            } else {
                proj.kernel
                    .submit_turn(sid, prompt, turn_cancel, Some(approval_tx))
                    .await
                    .map(|finish_reason| IsolatedTurnOutcome {
                        finish_reason,
                        diff_preview: None,
                        patch_blob_hash: None,
                    })
            };
            lock(&proj.active_turns).remove(&sid);
            match outcome {
                Ok(IsolatedTurnOutcome {
                    finish_reason,
                    diff_preview,
                    patch_blob_hash,
                }) => {
                    if let Some(ref mgr) = mgr_opt
                        && (diff_preview.is_some() || patch_blob_hash.is_some())
                    {
                        let mut board = lock(&mgr.board);
                        if let Some(t) = board.tasks.iter_mut().find(|x| x.id == task_id_owned) {
                            t.diff_preview = diff_preview;
                            t.patch_blob_hash = patch_blob_hash;
                            t.patch_applied = false;
                            let _ = mgr.save_board_locked(&board);
                        }
                    }
                    pm.broadcast(WebBroadcastEvent::TurnFinished {
                        project_id: proj.id.clone(),
                        session_id: sid,
                        finish_reason: format!("{finish_reason:?}"),
                        error: None,
                    });
                }
                Err(err) => pm.broadcast(WebBroadcastEvent::TurnFinished {
                    project_id: proj.id.clone(),
                    session_id: sid,
                    finish_reason: "Error".to_owned(),
                    error: Some(err.to_string()),
                }),
            }
        });

        Ok((session.id, resolved_model, entry.name.clone(), worktree_dir))
    }

    async fn on_worker_session_finished(
        &self,
        project_id: &str,
        session_id: SessionId,
        finish_reason: &str,
        error: Option<&str>,
        snippet: Option<String>,
    ) {
        enum FinishAction {
            WakeReview {
                owner_bot: String,
                reviewer_bot: Option<String>,
                has_patch: bool,
                task_id: String,
                title: String,
                project_name: String,
                summary: String,
                criteria: Vec<String>,
            },
            WakeFailed {
                owner_bot: String,
                task_id: String,
                title: String,
                error: String,
            },
            AutoAdvance {
                archive_sid: SessionId,
                project_id: String,
                cleanup_wt: Option<PathBuf>,
            },
            AutoApplyAndComplete {
                task_id: String,
                owner_bot: String,
                epic_id: Option<String>,
                archive_sid: SessionId,
                project_id: String,
                patch_hash: String,
                auto_drive: bool,
            },
            JustArchive {
                archive_sid: SessionId,
                project_id: String,
                cleanup_wt: Option<PathBuf>,
            },
        }

        let measured_spend = if let Some(entry) = self.projects.resolve(Some(project_id)) {
            entry
                .kernel
                .session_meter(session_id)
                .await
                .ok()
                .map(|m| m.spent_usd)
        } else {
            None
        };

        let (epic_now_done, action) = {
            let mut board = lock(&self.board);
            let Some(pos) = board
                .tasks
                .iter()
                .position(|t| t.worker_session_id == Some(session_id))
            else {
                return;
            };
            if let Some(spent) = measured_spend {
                board.tasks[pos].spent_usd = board.tasks[pos].spent_usd.max(spent);
            }
            let now = Timestamp::now();
            let auto_drive = board.auto_drive;
            let epic_id = board.tasks[pos].epic_id.clone();
            let owner_bot = board.tasks[pos].owner_bot.clone();
            let reviewer_bot = board.tasks[pos].reviewer_bot.clone();
            let has_patch = board.tasks[pos].patch_blob_hash.is_some();
            let task_id = board.tasks[pos].id.clone();
            let title = board.tasks[pos].title.clone();
            let project_name = board.tasks[pos].project_name.clone();
            let criteria = board.tasks[pos].acceptance_criteria.clone();
            let review_required = board.tasks[pos].review_required;

            let act = if let Some(err_msg) = error {
                board.tasks[pos].column = BoardColumn::Failed;
                board.tasks[pos].error = Some(err_msg.to_owned());
                board.tasks[pos].updated_at = now;
                board.reconcile_dag();
                FinishAction::WakeFailed {
                    owner_bot,
                    task_id,
                    title,
                    error: err_msg.to_owned(),
                }
            } else {
                let summary = snippet.unwrap_or_else(|| ended_without_summary(finish_reason));
                board.tasks[pos].result_summary = Some(summary.clone());
                board.tasks[pos].updated_at = now;
                if review_required {
                    board.tasks[pos].column = BoardColumn::InReview;
                    FinishAction::WakeReview {
                        owner_bot,
                        reviewer_bot,
                        has_patch,
                        task_id,
                        title,
                        project_name,
                        summary,
                        criteria,
                    }
                } else if let Some(patch_hash) = board.tasks[pos]
                    .patch_blob_hash
                    .as_ref()
                    .filter(|_| !board.tasks[pos].patch_applied)
                    .cloned()
                {
                    // Defer marking Done until CAS patch lands cleanly outside the mutex lock.
                    FinishAction::AutoApplyAndComplete {
                        task_id,
                        owner_bot,
                        epic_id: epic_id.clone(),
                        archive_sid: session_id,
                        project_id: project_id.to_owned(),
                        patch_hash,
                        auto_drive,
                    }
                } else {
                    board.tasks[pos].column = BoardColumn::Done;
                    board.tasks[pos].completed_at = Some(now);
                    let cleanup_wt = board.tasks[pos].worktree_path.take();
                    board.reconcile_dag();
                    if auto_drive {
                        FinishAction::AutoAdvance {
                            archive_sid: session_id,
                            project_id: project_id.to_owned(),
                            cleanup_wt,
                        }
                    } else {
                        FinishAction::JustArchive {
                            archive_sid: session_id,
                            project_id: project_id.to_owned(),
                            cleanup_wt,
                        }
                    }
                }
            };
            let _ = self.save_board_locked(&board);
            let done_epic = epic_id
                .as_deref()
                .filter(|eid| Self::epic_is_now_done(&board, eid))
                .map(ToOwned::to_owned);
            self.projects.broadcast(WebBroadcastEvent::BoardUpdated {
                reason: "worker_finished".to_owned(),
                epic_id,
            });
            (done_epic, act)
        };

        match action {
            FinishAction::WakeFailed {
                owner_bot,
                task_id,
                title,
                error,
            } => {
                if let Some(mgr) = self.self_arc() {
                    let msg = format!(
                        "[Board Task Failed] `{task_id}` ({title}) in worker session `{session_id}` failed:\n{error}\n\nInspect via `bot_read_session(view=\"trace\", project=\"{project_id}\", session_id=\"{session_id}\")` and either retry via `board_update(task_id=\"{task_id}\", retry=true)` or adjust dependencies."
                    );
                    let _ = mgr.wake_bot(&owner_bot, msg, false);
                    mgr.fire_swarm_event_schedules(
                        "task_failed",
                        format!("Task `{task_id}` ({title}) failed: {error}"),
                    )
                    .await;
                    mgr.drive_board_if_auto().await;
                }
            }
            FinishAction::WakeReview {
                owner_bot,
                reviewer_bot,
                has_patch,
                task_id,
                title,
                project_name,
                summary,
                criteria,
            } => {
                if let Some(mgr) = self.self_arc() {
                    let crit_txt = if criteria.is_empty() {
                        String::new()
                    } else {
                        format!("\nAcceptance criteria:\n- {}", criteria.join("\n- "))
                    };
                    let patch_hint = if has_patch {
                        " Passing `board_update(task_id=..., column=\"done\", apply_patch=true)` (default) lands the isolated worktree patch cleanly into the workspace."
                    } else {
                        ""
                    };
                    let target_reviewer = reviewer_bot
                        .as_deref()
                        .filter(|r| !r.is_empty())
                        .unwrap_or(&owner_bot);
                    let msg = format!(
                        "[Review Gate] Board task `{task_id}` ({title}) finished in `{project_name}` (owner `@{owner_bot}`, session `{session_id}`).\nLatest output: {summary}{crit_txt}\n\nInspect real diffs & tests via `bot_read_session(view=\"trace\", project=\"{project_id}\", session_id=\"{session_id}\")`.{patch_hint} If verified, call `board_update(task_id=\"{task_id}\", column=\"done\", result_summary=...)` (and archive worker cleanly) to unblock downstream tasks."
                    );
                    let _ = mgr.wake_bot(target_reviewer, msg, false);
                    mgr.fire_swarm_event_schedules(
                        "review_waiting",
                        format!(
                            "Task `{task_id}` ({title}) in `{project_name}` is awaiting review by @{target_reviewer}: {summary}"
                        ),
                    )
                    .await;
                    mgr.drive_board_if_auto().await;
                }
            }
            FinishAction::AutoAdvance {
                archive_sid,
                project_id,
                cleanup_wt,
            } => {
                if let Some(wt_dir) = cleanup_wt {
                    self.cleanup_task_worktree(&project_id, wt_dir);
                }
                if let Some(entry) = self.projects.resolve(Some(&project_id)) {
                    let _ = entry.kernel.set_session_archived(archive_sid, true).await;
                }
                let _ = self.board_run_ready(None, json!({})).await;
            }
            FinishAction::AutoApplyAndComplete {
                task_id,
                owner_bot,
                epic_id,
                archive_sid,
                project_id,
                patch_hash,
                auto_drive,
            } => {
                let apply_res = if let Some(entry) = self.projects.resolve(Some(&project_id)) {
                    entry.kernel.apply_cas_patch(archive_sid, patch_hash).await
                } else {
                    Err(RuntimeError::Tool(format!(
                        "project `{project_id}` not found"
                    )))
                };
                match apply_res {
                    Ok(_) => {
                        let cleanup_wt = {
                            let mut board = lock(&self.board);
                            let wt_taken =
                                if let Some(t) = board.tasks.iter_mut().find(|x| x.id == task_id) {
                                    t.patch_applied = true;
                                    t.column = BoardColumn::Done;
                                    t.completed_at = Some(Timestamp::now());
                                    t.error = None;
                                    t.worktree_path.take()
                                } else {
                                    None
                                };
                            board.reconcile_dag();
                            let _ = self.save_board_locked(&board);
                            wt_taken
                        };
                        if let Some(wt_dir) = cleanup_wt {
                            self.cleanup_task_worktree(&project_id, wt_dir);
                        }
                        self.projects.broadcast(WebBroadcastEvent::BoardUpdated {
                            reason: "patch_applied_done".to_owned(),
                            epic_id: epic_id.clone(),
                        });
                        if let Some(entry) = self.projects.resolve(Some(&project_id)) {
                            let _ = entry.kernel.set_session_archived(archive_sid, true).await;
                        }
                        if auto_drive {
                            let _ = self.board_run_ready(None, json!({})).await;
                        }
                    }
                    Err(conflict) => {
                        {
                            let mut board = lock(&self.board);
                            if let Some(t) = board.tasks.iter_mut().find(|x| x.id == task_id) {
                                t.column = BoardColumn::InReview;
                                t.error = Some(format!("Worktree patch conflict: {conflict}"));
                                t.updated_at = Timestamp::now();
                            }
                            let _ = self.save_board_locked(&board);
                        }
                        self.projects.broadcast(WebBroadcastEvent::BoardUpdated {
                            reason: "patch_conflict".to_owned(),
                            epic_id: epic_id.clone(),
                        });
                        if let Some(mgr) = self.self_arc() {
                            let _ = mgr.wake_bot(
                                &owner_bot,
                                format!("[Patch Conflict] Auto-apply for board task `{task_id}` hit a merge conflict ({conflict}). Moved to In Review—inspect/rework cleanly."),
                                false,
                            );
                        }
                        if auto_drive {
                            let _ = self.board_run_ready(None, json!({})).await;
                        }
                    }
                }
            }
            FinishAction::JustArchive {
                archive_sid,
                project_id,
                cleanup_wt,
            } => {
                if let Some(wt_dir) = cleanup_wt {
                    self.cleanup_task_worktree(&project_id, wt_dir);
                }
                if let Some(entry) = self.projects.resolve(Some(&project_id)) {
                    let _ = entry.kernel.set_session_archived(archive_sid, true).await;
                }
            }
        }
        if let Some(eid) = epic_now_done
            && let Some(mgr) = self.self_arc()
        {
            mgr.fire_swarm_event_schedules("epic_completed", format!("Epic `{eid}` completed"))
                .await;
        }
    }

    async fn collect_project_boards(&self) -> HashMap<String, Vec<SessionBoardItem>> {
        let entries = self.projects.all_entries();
        let mut map = HashMap::with_capacity(entries.len());
        for entry in entries {
            if let Ok(board) = entry.kernel.session_board().await {
                map.insert(entry.id.clone(), board);
            }
        }
        map
    }

    /// If `auto_drive` is enabled on the Swarm Board, drains `Ready` tasks into available
    /// worker pool slots up to `max_parallel_workers`.
    pub async fn drive_board_if_auto(&self) {
        let auto_drive = lock(&self.board).auto_drive;
        if auto_drive {
            let _ = self.board_run_ready(None, json!({})).await;
        }
    }

    fn scoped_entries_for_bot(&self, bot_slug: &str) -> Vec<Arc<ProjectEntry>> {
        let project_ids = {
            let guard = lock(&self.state);
            guard
                .bots
                .iter()
                .find(|b| b.slug == bot_slug)
                .map_or_default(|b| b.project_ids.clone())
        };
        let all = self.projects.all_entries();
        if project_ids.is_empty() {
            all
        } else {
            all.into_iter()
                .filter(|p| project_ids.contains(&p.id))
                .collect()
        }
    }

    fn fallback_target_project(&self, bot_slug: &str) -> Option<Arc<ProjectEntry>> {
        let scoped = self.scoped_entries_for_bot(bot_slug);
        if let Some(pinned_id) = lock(&self.active_target_project).get(bot_slug).cloned()
            && let Some(entry) = scoped.iter().find(|e| e.id == pinned_id)
        {
            return Some(Arc::clone(entry));
        }
        if scoped.len() == 1 {
            return Some(Arc::clone(&scoped[0]));
        }
        None
    }

    fn resolve_target_project(&self, query: &str) -> Result<Arc<ProjectEntry>, RuntimeError> {
        let q = query
            .trim()
            .trim_matches(|c| c == '"' || c == '\'')
            .trim_end_matches(['/', '\\']);
        if q.is_empty() {
            return Err(RuntimeError::InvalidInput(
                "target project identifier cannot be empty".to_owned(),
            ));
        }
        let format_choices = |matches: &[Arc<ProjectEntry>]| -> String {
            matches
                .iter()
                .map(|e| {
                    let path = e
                        .path
                        .as_ref()
                        .map_or_else(|| "remote".to_owned(), |p| p.display().to_string());
                    format!("`{}` (id: `{}`, path: `{}`)", e.name, e.id, path)
                })
                .collect::<Vec<_>>()
                .join(", ")
        };

        let entries = self.projects.all_entries();
        if q == "."
            || q == "./"
            || q.eq_ignore_ascii_case("current")
            || q.eq_ignore_ascii_case("cwd")
        {
            if entries.len() == 1 {
                return Ok(Arc::clone(&entries[0]));
            }
            return Err(RuntimeError::InvalidInput(format!(
                "ambiguous project `{q}`; specify an exact open project id, name, or absolute path: {}",
                format_choices(&entries)
            )));
        }
        if let Some(exact_id) = entries.iter().find(|e| e.id == q) {
            return Ok(Arc::clone(exact_id));
        }

        // Only expand/canonicalize explicit paths so relative tokens (e.g. `.` or `../repo`)
        // never resolve silently against the server process CWD.
        let is_explicit_path =
            q.starts_with('/') || q.starts_with('~') || std::path::Path::new(q).is_absolute();
        let candidate_path = if is_explicit_path {
            crate::projects::expand_user_path(q)
                .ok()
                .map(|p| std::fs::canonicalize(&p).unwrap_or(p))
        } else {
            None
        };
        if let Some(exact_path) = entries.iter().find(|e| {
            e.path.as_ref().is_some_and(|p| {
                p.display().to_string().trim_end_matches(['/', '\\']) == q
                    || candidate_path.as_ref().is_some_and(|cp| p == cp)
            })
        }) {
            return Ok(Arc::clone(exact_path));
        }

        let name_matches: Vec<Arc<ProjectEntry>> = entries
            .iter()
            .filter(|e| e.name.eq_ignore_ascii_case(q))
            .cloned()
            .collect();
        if name_matches.len() == 1 {
            return Ok(name_matches.into_iter().next().expect("single match"));
        }
        if name_matches.len() > 1 {
            return Err(RuntimeError::InvalidInput(format!(
                "multiple open projects match `{q}`; specify project id or full path: {}",
                format_choices(&name_matches)
            )));
        }

        let suffix_matches: Vec<Arc<ProjectEntry>> = entries
            .iter()
            .filter(|e| e.path.as_ref().is_some_and(|p| p.ends_with(q)))
            .cloned()
            .collect();
        if suffix_matches.len() == 1 {
            return Ok(suffix_matches.into_iter().next().expect("single match"));
        }
        if suffix_matches.len() > 1 {
            return Err(RuntimeError::InvalidInput(format!(
                "multiple open projects end with `{q}`; specify project id or full path: {}",
                format_choices(&suffix_matches)
            )));
        }

        Err(RuntimeError::InvalidInput(format!(
            "project `{q}` is not open in epiCradle; live open projects: {}",
            format_choices(&entries)
        )))
    }

    fn spawn_approval_forwarder(
        &self,
        entry: &Arc<ProjectEntry>,
        mut approval_rx: mpsc::Receiver<ApprovalRequest>,
    ) {
        let proj = Arc::clone(entry);
        let pm = Arc::clone(&self.projects);
        tokio::spawn(async move {
            while let Some(mut req) = approval_rx.recv().await {
                // A bot's run has no one watching to ask, so the model carries on without an answer.
                if req.refuse_question() {
                    continue;
                }
                let pending = PendingWebApproval::from_request(req);
                let call_id = pending.view.call_id.clone();
                let view = pending.view.clone();
                lock(&proj.pending_approvals).insert(call_id, pending);
                pm.broadcast(WebBroadcastEvent::ApprovalRequested {
                    project_id: proj.id.clone(),
                    approval: view,
                });
            }
        });
    }
}

impl CrossProjectCoordinator for BotManager {
    fn bot_context_for_session(&self, session_id: SessionId) -> Option<BotRuntimeContext> {
        let (bot, peer_bots) = {
            let guard = lock(&self.state);
            let bot = guard
                .bots
                .iter()
                .find(|b| b.front_desk_session_id == session_id)
                .cloned()?;
            let peers = guard
                .bots
                .iter()
                .filter(|b| b.slug != bot.slug)
                .map(|b| (b.slug.clone(), b.display_name.clone(), b.role.clone()))
                .collect();
            (bot, peers)
        };
        let scoped_projects: Vec<(String, String, String)> = self
            .projects
            .list_summaries()
            .into_iter()
            .filter(|p| bot.project_ids.is_empty() || bot.project_ids.contains(&p.id))
            .map(|p| (p.id, p.name, p.path))
            .collect();
        let (board_digest, unread_messages_digest) = {
            let board = lock(&self.board);
            let digest = if board.tasks.is_empty() {
                String::new()
            } else {
                let c = board.summary_counts();
                format!(
                    "auto_drive={}, max_parallel={}, ready={}, in_progress={}, in_review={}, done={}, blocked={}, failed={}",
                    board.auto_drive,
                    board.max_parallel_workers,
                    c.get("ready").copied().unwrap_or(0),
                    c.get("in_progress").copied().unwrap_or(0),
                    c.get("in_review").copied().unwrap_or(0),
                    c.get("done").copied().unwrap_or(0),
                    c.get("blocked").copied().unwrap_or(0),
                    c.get("failed").copied().unwrap_or(0),
                )
            };
            let unread = board
                .messages
                .iter()
                .filter(|m| !m.read && (m.to_bot == bot.slug || m.to_bot == "all"))
                .rev()
                .take(8)
                .map(|m| {
                    format!(
                        "[{} from @{}] {}: {}",
                        m.kind, m.from_bot, m.subject, m.body
                    )
                })
                .collect();
            (digest, unread)
        };
        let (playbook, open_todos_digest, schedules_digest, canvases_digest) =
            self.workspace_prompt_digests(&bot.slug);
        let knowledge_digest = self.knowledge_prompt_digest(None);
        Some(BotRuntimeContext {
            slug: bot.slug,
            display_name: bot.display_name,
            role: bot.role,
            instructions: bot.instructions,
            scoped_projects,
            peer_bots,
            unread_messages_digest,
            board_digest,
            playbook,
            open_todos_digest,
            schedules_digest,
            canvases_digest,
            knowledge_digest,
        })
    }

    fn list_projects(&self, bot_slug: Option<&str>) -> Vec<CrossProjectSummary> {
        let allowed_ids: Vec<String> = if let Some(slug) = bot_slug {
            lock(&self.state)
                .bots
                .iter()
                .find(|b| b.slug == slug)
                .map_or_default(|b| b.project_ids.clone())
        } else {
            Vec::new()
        };
        self.projects
            .list_summaries()
            .into_iter()
            .filter(|p| allowed_ids.is_empty() || allowed_ids.contains(&p.id))
            .map(|p| CrossProjectSummary {
                id: p.id,
                name: p.name,
                path: p.path,
                running_turns: p.running_turns,
                pending_approvals: p.pending_approvals,
            })
            .collect()
    }

    fn inspect_project(
        &self,
        bot_slug: String,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let scoped = self.scoped_entries_for_bot(&bot_slug);
            let entry = if let Some(proj_q) = args
                .get("project")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let resolved = self.resolve_target_project(proj_q)?;
                if !scoped.iter().any(|p| p.id == resolved.id) {
                    return Err(RuntimeError::InvalidInput(format!(
                        "project `{}` is outside `@{}'s` scoped projects",
                        resolved.name, bot_slug
                    )));
                }
                resolved
            } else if let Some(fallback) = self.fallback_target_project(&bot_slug) {
                fallback
            } else {
                let choices = scoped
                    .iter()
                    .map(|p| format!("`{}` (id: `{}`)", p.name, p.id))
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(RuntimeError::InvalidInput(format!(
                    "multiple projects are open; specify `project` on `bot_inspect_project` ({choices})"
                )));
            };

            let Some(ws_root) = entry.path.clone() else {
                return Err(RuntimeError::Tool(format!(
                    "project `{}` is attached remotely and has no local workspace root",
                    entry.name
                )));
            };

            let action = args
                .get("action")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| RuntimeError::InvalidInput("`action` is required".to_owned()))?
                .to_owned();

            if !matches!(
                action.as_str(),
                "list_dir"
                    | "read_file"
                    | "file_info"
                    | "glob_files"
                    | "grep_search"
                    | "git_inspect"
                    | "workspace_info"
                    | "repo_map"
                    | "symbol_outline"
            ) {
                return Err(RuntimeError::InvalidInput(format!(
                    "unsupported `bot_inspect_project` action `{action}`"
                )));
            }

            let mut check_targets = Vec::new();
            if let Some(p) = args
                .get("path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let canon = epicradle_runtime::tools::canonicalize_tool_target(&ws_root, p)
                    .map_err(|e| RuntimeError::PathEscape(e.to_string()))?;
                check_targets.push(canon);
            }
            if let Some(arr) = args.get("paths").and_then(Value::as_array) {
                for item in arr.iter().take(50) {
                    if let Some(p) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        let canon = epicradle_runtime::tools::canonicalize_tool_target(&ws_root, p)
                            .map_err(|e| RuntimeError::PathEscape(e.to_string()))?;
                        check_targets.push(canon);
                    }
                }
            }
            if action == "git_inspect"
                && let Some(rev) = args.get("rev").and_then(Value::as_str)
                && let Some((_, file_part)) = rev.trim().split_once(':')
                && !file_part.trim().is_empty()
            {
                let canon = epicradle_runtime::tools::canonicalize_tool_target(&ws_root, file_part)
                    .map_err(|e| RuntimeError::PathEscape(e.to_string()))?;
                check_targets.push(canon);
            }
            if check_targets.is_empty() {
                check_targets.push(".".to_owned());
            }

            for tgt in &check_targets {
                let audit = entry.kernel.check_readonly_tool_policy(&action, tgt);
                if audit.effect == PolicyEffect::Deny {
                    return Err(RuntimeError::Tool(format!(
                        "Blocked by Cedar policy [{}]: {}",
                        audit.matched_policies.join(", "),
                        audit.reason
                    )));
                }
            }

            let mut tool_args = if args.is_object() {
                args.clone()
            } else {
                json!({})
            };
            if action == "git_inspect" {
                let git_sub = args
                    .get("git_action")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("status");
                tool_args["action"] = json!(git_sub);
            }

            let output =
                epicradle_runtime::tools::run_readonly_workspace_tool(&ws_root, &action, tool_args)
                    .await?;
            let redacted = SecretRedactor::redact(&output.content);
            Ok(json!({
                "project_id": entry.id,
                "project_name": entry.name,
                "project_path": ws_root.display().to_string(),
                "action": action,
                "is_error": output.is_error,
                "output": redacted.text,
            }))
        })
    }

    fn dispatch_project_task(
        &self,
        bot_slug: String,
        project: String,
        task: String,
        title: Option<String>,
        agent_class: AgentClass,
        wait: bool,
        auto_archive: bool,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let bot = {
                let guard = lock(&self.state);
                guard
                    .bots
                    .iter()
                    .find(|b| b.slug == bot_slug)
                    .cloned()
                    .ok_or_else(|| {
                        RuntimeError::InvalidInput(format!("bot `{bot_slug}` not found"))
                    })?
            };
            let entry = self.resolve_target_project(&project)?;
            if !bot.project_ids.is_empty() && !bot.project_ids.contains(&entry.id) {
                return Err(RuntimeError::PolicyDenied(format!(
                    "bot `@{}` is not scoped to project `{}`",
                    bot.slug, entry.name
                )));
            }

            let proj_classes = entry.kernel.model_classes();
            let merged = proj_classes.merge_overlay(&bot.model_classes);
            let resolved_model = merged.resolve(agent_class, &entry.kernel.model_name());
            if resolved_model.trim().is_empty() {
                return Err(RuntimeError::InvalidInput(
                    "No model selected — configure a provider and model in Web UI or Settings first."
                        .into(),
                ));
            }

            let short_title = title.unwrap_or_else(|| {
                let clipped: String = task.trim().chars().take(48).collect();
                if clipped.is_empty() {
                    "Worker Task".to_owned()
                } else {
                    clipped
                }
            });
            let session_title = format!("[@{}] {short_title}", bot.slug);
            let mut session_classes = merged;
            session_classes.orchestrator = Some(resolved_model.clone());
            let session = entry
                .kernel
                .create_worker_session(
                    session_title.clone(),
                    resolved_model.clone(),
                    session_classes,
                    agent_class,
                )
                .await?;

            {
                let mut guard = lock(&self.state);
                guard.tasks.push(BotTaskLink {
                    bot_slug: bot.slug.clone(),
                    project_id: entry.id.clone(),
                    project_name: entry.name.clone(),
                    session_id: session.id,
                    title: short_title.clone(),
                    agent_class,
                    created_at: Timestamp::now(),
                });
                let _ = self.save_locked(&guard);
            }

            let concurrent_warning = (agent_class == AgentClass::Coder
                && self.project_has_concurrent_active_turn(&entry, None))
            .then(|| {
                "Another worker session or active turn is already running in this project directory. Avoid concurrent non-isolated edits; prefer `board_create_tasks` (with worktree isolation) for parallel coder tasks.".to_owned()
            });

            let turn_cancel = self.cancel.child_token();
            lock(&entry.active_turns).insert(session.id, turn_cancel.clone());
            let (approval_tx, approval_rx) = mpsc::channel::<ApprovalRequest>(16);
            self.spawn_approval_forwarder(&entry, approval_rx);

            if wait {
                let outcome = entry
                    .kernel
                    .submit_turn(session.id, task, turn_cancel, Some(approval_tx))
                    .await;
                lock(&entry.active_turns).remove(&session.id);
                let sid = session.id;
                let outcome = outcome.and_then(|reason| match reason {
                    FinishReason::Stop => Ok(()),
                    _ => Err(RuntimeError::Tool(format!(
                        "Worker ended without completing its task ({})",
                        reason.words()
                    ))),
                });
                if let Err(err) = outcome {
                    self.projects.broadcast(WebBroadcastEvent::TurnFinished {
                        project_id: entry.id.clone(),
                        session_id: sid,
                        finish_reason: "Error".to_owned(),
                        error: Some(err.to_string()),
                    });
                    if auto_archive {
                        let _ = entry.kernel.set_session_archived(sid, true).await;
                    }
                    return Err(err);
                }
                let events = entry.kernel.load_events(sid).await.unwrap_or_default();
                let reply = epicradle_runtime::kernel::WorkerView::Result.render(&events, false);
                let archived =
                    auto_archive && entry.kernel.set_session_archived(sid, true).await.is_ok();
                self.projects.broadcast(WebBroadcastEvent::TurnFinished {
                    project_id: entry.id.clone(),
                    session_id: sid,
                    finish_reason: "Stop".to_owned(),
                    error: None,
                });
                Ok(json!({
                    "bot_slug": bot.slug,
                    "project_id": entry.id,
                    "project_name": entry.name,
                    "session_id": sid,
                    "title": short_title,
                    "model": resolved_model,
                    "agent_class": agent_class.as_str(),
                    "status": "completed",
                    "archived": archived,
                    "reply": reply,
                    "warning": concurrent_warning,
                }))
            } else {
                let pm = Arc::clone(&self.projects);
                let proj = Arc::clone(&entry);
                let sid = session.id;
                let bot_slug_out = bot.slug.clone();
                tokio::spawn(async move {
                    let outcome = proj
                        .kernel
                        .submit_turn(sid, task, turn_cancel, Some(approval_tx))
                        .await;
                    lock(&proj.active_turns).remove(&sid);
                    if auto_archive {
                        let _ = proj.kernel.set_session_archived(sid, true).await;
                    }
                    match outcome {
                        Ok(reason) => pm.broadcast(WebBroadcastEvent::TurnFinished {
                            project_id: proj.id.clone(),
                            session_id: sid,
                            finish_reason: format!("{reason:?}"),
                            error: None,
                        }),
                        Err(err) => pm.broadcast(WebBroadcastEvent::TurnFinished {
                            project_id: proj.id.clone(),
                            session_id: sid,
                            finish_reason: "Error".to_owned(),
                            error: Some(err.to_string()),
                        }),
                    }
                });
                Ok(json!({
                    "bot_slug": bot_slug_out,
                    "project_id": entry.id,
                    "project_name": entry.name,
                    "session_id": session.id,
                    "title": short_title,
                    "model": resolved_model,
                    "agent_class": agent_class.as_str(),
                    "status": "running",
                    "auto_archive": auto_archive,
                    "warning": concurrent_warning,
                }))
            }
        })
    }

    fn list_bot_tasks(
        &self,
        bot_slug: Option<String>,
        include_archived: bool,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let tasks = {
                let guard = lock(&self.state);
                guard
                    .tasks
                    .iter()
                    .filter(|t| bot_slug.as_deref().is_none_or(|slug| t.bot_slug == slug))
                    .cloned()
                    .collect::<Vec<_>>()
            };
            let boards = self.collect_project_boards().await;
            let mut rows = Vec::new();
            for link in tasks {
                let board_item = boards
                    .get(&link.project_id)
                    .and_then(|b| b.iter().find(|i| i.session.id == link.session_id));
                let state = board_item.map_or(SessionActivityState::Ready, |i| i.state);
                if !include_archived && state == SessionActivityState::Archived {
                    continue;
                }
                rows.push(json!({
                    "bot_slug": link.bot_slug,
                    "project_id": link.project_id,
                    "project_name": link.project_name,
                    "session_id": link.session_id,
                    "title": link.title,
                    "agent_class": link.agent_class,
                    "state": state,
                    "active_tool": board_item.and_then(|i| i.active_tool.clone()),
                    "pending_approvals": board_item.map_or(0, |i| i.pending_approvals),
                    "intent_summary": board_item.and_then(|i| i.session.intent_summary.clone()),
                }));
            }
            Ok(json!({ "tasks": rows }))
        })
    }

    fn read_project_session(
        &self,
        project: String,
        session_id: SessionId,
        view: epicradle_runtime::kernel::WorkerView,
        archive: bool,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let entry = self.resolve_target_project(&project)?;
            let events = entry.kernel.load_events(session_id).await?;
            let is_active = lock(&entry.active_turns).contains_key(&session_id);
            let mut transcript = view.render(&events, is_active);
            let mut archived = false;
            if archive
                && !is_active
                && entry
                    .kernel
                    .set_session_archived(session_id, true)
                    .await
                    .is_ok()
            {
                archived = true;
                let _ = write!(transcript, "\n\n[Session {session_id} archived]");
            }
            let tainted = entry.kernel.policy_snapshot().tainted;
            Ok(json!({
                "project_id": entry.id,
                "project_name": entry.name,
                "session_id": session_id,
                "archived": archived,
                "tainted": tainted,
                "transcript": transcript,
            }))
        })
    }

    fn cleanup_bot_tasks(
        &self,
        bot_slug: Option<String>,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let tasks = {
                let guard = lock(&self.state);
                guard
                    .tasks
                    .iter()
                    .filter(|t| bot_slug.as_deref().is_none_or(|slug| t.bot_slug == slug))
                    .cloned()
                    .collect::<Vec<_>>()
            };
            let boards = self.collect_project_boards().await;
            let mut archived_session_ids = Vec::new();
            let mut still_running_count = 0usize;

            for link in tasks {
                let Some(entry) = self.projects.resolve(Some(&link.project_id)) else {
                    continue;
                };
                let board_item = boards
                    .get(&link.project_id)
                    .and_then(|b| b.iter().find(|i| i.session.id == link.session_id));
                let state = board_item.map_or(SessionActivityState::Ready, |i| i.state);
                if state == SessionActivityState::Archived {
                    continue;
                }
                let is_active = lock(&entry.active_turns).contains_key(&link.session_id);
                let has_approvals = board_item.is_some_and(|i| i.pending_approvals > 0);
                if is_active
                    || has_approvals
                    || state == SessionActivityState::Working
                    || state == SessionActivityState::NeedsApproval
                {
                    still_running_count += 1;
                    continue;
                }
                if entry
                    .kernel
                    .set_session_archived(link.session_id, true)
                    .await
                    .is_ok()
                {
                    archived_session_ids.push(link.session_id);
                }
            }

            Ok(json!({
                "archived_count": archived_session_ids.len(),
                "archived_session_ids": archived_session_ids,
                "still_running_count": still_running_count,
            }))
        })
    }

    fn board_create_tasks(
        &self,
        bot_slug: String,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let epic_id = args
                .get("epic_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .or_else(|| Some(format!("epic-{}", ulid::Ulid::generate())));
            let auto_run_arg = args.get("auto_run").and_then(Value::as_bool);
            let Some(items) = args.get("tasks").and_then(Value::as_array) else {
                return Err(RuntimeError::InvalidInput(
                    "board_create_tasks requires a `tasks` array".into(),
                ));
            };
            if items.is_empty() {
                return Err(RuntimeError::InvalidInput(
                    "board_create_tasks `tasks` array cannot be empty".into(),
                ));
            }

            let known_bots: HashSet<String> = {
                let guard = lock(&self.state);
                guard.bots.iter().map(|b| b.slug.clone()).collect()
            };
            let now = Timestamp::now();
            let mut created = Vec::with_capacity(items.len());

            for item in items {
                let Some(title) = item
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                else {
                    return Err(RuntimeError::InvalidInput(
                        "each board task requires non-empty `title`".into(),
                    ));
                };
                let Some(description) = item
                    .get("description")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                else {
                    return Err(RuntimeError::InvalidInput(
                        "each board task requires non-empty `description`".into(),
                    ));
                };

                let id = item
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map_or_else(
                        || format!("task-{}", ulid::Ulid::generate()),
                        ToOwned::to_owned,
                    );

                let owner_bot = item
                    .get("owner_bot")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| bot_slug.clone());
                if !known_bots.contains(&owner_bot) {
                    return Err(RuntimeError::InvalidInput(format!(
                        "owner_bot `@{owner_bot}` is not registered"
                    )));
                }

                let depends_on: Vec<String> = item
                    .get("depends_on")
                    .and_then(Value::as_array)
                    .map_or_default(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned)
                            .collect()
                    });

                let requested_class = item
                    .get("agent_class")
                    .and_then(Value::as_str)
                    .map(AgentClass::from_str)
                    .transpose()
                    .map_err(RuntimeError::InvalidInput)?;

                let explicit_proj = item
                    .get("project")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());

                let (project_id, project_name) = if let Some(raw_proj) = explicit_proj {
                    let entry = self.resolve_target_project(raw_proj)?;
                    (entry.id.clone(), entry.name.clone())
                } else if requested_class == Some(AgentClass::Orchestrator) {
                    (String::new(), String::new())
                } else if let Some(entry) = self.fallback_target_project(&bot_slug) {
                    if requested_class.is_some() || depends_on.is_empty() {
                        (entry.id.clone(), entry.name.clone())
                    } else {
                        (String::new(), String::new())
                    }
                } else if let Some(cls) = requested_class {
                    let choices = self
                        .scoped_entries_for_bot(&bot_slug)
                        .iter()
                        .map(|e| {
                            let path = e.path.as_ref().map_or_else(
                                || "remote-daemon".to_owned(),
                                |p| p.display().to_string(),
                            );
                            format!("`{}` (id: `{}`, path: `{}`)", e.name, e.id, path)
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    return Err(RuntimeError::InvalidInput(format!(
                        "task `{title}` with agent_class `{}` requires `project` because multiple open projects exist ({choices})",
                        cls.as_str()
                    )));
                } else {
                    (String::new(), String::new())
                };

                let agent_class = requested_class.unwrap_or(if project_id.is_empty() {
                    AgentClass::Orchestrator
                } else {
                    AgentClass::Coder
                });

                let acceptance_criteria: Vec<String> = item
                    .get("acceptance_criteria")
                    .and_then(Value::as_array)
                    .map_or_default(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned)
                            .collect()
                    });

                let review_required = item
                    .get("review_required")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let use_worktree = item
                    .get("use_worktree")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let reviewer_bot = item
                    .get("reviewer_bot")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty());
                if let Some(ref rb) = reviewer_bot
                    && !known_bots.contains(rb)
                {
                    return Err(RuntimeError::InvalidInput(format!(
                        "reviewer_bot `@{rb}` is not registered"
                    )));
                }

                let max_budget_usd = item
                    .get("max_budget_usd")
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite() && *v > 0.0);
                created.push(BoardTask {
                    id,
                    epic_id: epic_id.clone(),
                    title,
                    description,
                    acceptance_criteria,
                    project_id,
                    project_name,
                    owner_bot,
                    reviewer_bot,
                    agent_class,
                    column: BoardColumn::Backlog,
                    depends_on,
                    review_required,
                    use_worktree,
                    worker_session_id: None,
                    result_summary: None,
                    diff_preview: None,
                    patch_blob_hash: None,
                    patch_applied: false,
                    error: None,
                    worktree_path: None,
                    base_checkpoint_id: None,
                    base_tree_oid: None,
                    max_budget_usd,
                    spent_usd: 0.0,
                    created_at: now,
                    updated_at: now,
                    completed_at: None,
                });
            }

            let created_ids: Vec<String> = created.iter().map(|t| t.id.clone()).collect();
            let should_auto_run = {
                let mut board = lock(&self.board);
                let mut candidate = board.clone();
                candidate.tasks.extend(created);
                candidate
                    .validate_dag()
                    .map_err(RuntimeError::InvalidInput)?;
                candidate.reconcile_dag();
                self.save_board_locked(&candidate)
                    .map_err(RuntimeError::Tool)?;
                let auto_run = auto_run_arg.unwrap_or(candidate.auto_drive);
                *board = candidate;
                auto_run
            };

            self.projects.broadcast(WebBroadcastEvent::BoardUpdated {
                reason: "tasks_created".to_owned(),
                epic_id: epic_id.clone(),
            });

            let dispatch_result = if should_auto_run {
                Some(
                    self.board_run_ready(None, json!({ "epic_id": epic_id }))
                        .await?,
                )
            } else {
                None
            };

            let board = lock(&self.board);
            let tasks_out: Vec<&BoardTask> = board
                .tasks
                .iter()
                .filter(|t| created_ids.contains(&t.id))
                .collect();
            Ok(json!({
                "epic_id": epic_id,
                "created_count": tasks_out.len(),
                "tasks": tasks_out,
                "dispatched": dispatch_result,
            }))
        })
    }

    fn board_list(
        &self,
        _bot_slug: Option<String>,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let bot = args.get("bot").and_then(Value::as_str);
            let project = args.get("project").and_then(Value::as_str);
            let epic_id = args.get("epic_id").and_then(Value::as_str);
            let column = args.get("column").and_then(Value::as_str);
            Ok(self.board_snapshot_payload(bot, project, epic_id, column))
        })
    }

    fn board_update(
        &self,
        _bot_slug: String,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let Some(task_id) = args
                .get("task_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
            else {
                return Err(RuntimeError::InvalidInput(
                    "board_update requires `task_id`".into(),
                ));
            };

            let new_column = match args
                .get("column")
                .and_then(Value::as_str)
                .map(BoardColumn::from_str)
                .transpose()
            {
                Ok(c) => c,
                Err(e) => return Err(RuntimeError::InvalidInput(e)),
            };
            let retry = args.get("retry").and_then(Value::as_bool).unwrap_or(false);
            let rework_feedback = args
                .get("rework_feedback")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let result_summary = args
                .get("result_summary")
                .and_then(Value::as_str)
                .map(str::trim)
                .map(ToOwned::to_owned);
            let error_msg = args
                .get("error")
                .and_then(Value::as_str)
                .map(str::trim)
                .map(ToOwned::to_owned);
            let owner_bot = args
                .get("owner_bot")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            let reviewer_bot_arg: Option<Option<String>> =
                args.get("reviewer_bot").and_then(Value::as_str).map(|s| {
                    let norm = s.trim().to_ascii_lowercase();
                    (!norm.is_empty()).then_some(norm)
                });
            let apply_patch = args
                .get("apply_patch")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let description = args
                .get("description")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let depends_on: Option<Vec<String>> =
                args.get("depends_on").and_then(Value::as_array).map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                        .collect()
                });

            {
                let guard = lock(&self.state);
                if let Some(ref ob) = owner_bot
                    && !guard.bots.iter().any(|b| b.slug == *ob)
                {
                    return Err(RuntimeError::InvalidInput(format!(
                        "owner_bot `@{ob}` is not registered"
                    )));
                }
                if let Some(Some(ref rb)) = reviewer_bot_arg
                    && !guard.bots.iter().any(|b| b.slug == *rb)
                {
                    return Err(RuntimeError::InvalidInput(format!(
                        "reviewer_bot `@{rb}` is not registered"
                    )));
                }
            }

            let mut applied_files: Option<Vec<String>> = None;
            let mut mark_patch_applied = false;
            if rework_feedback.is_none()
                && !retry
                && new_column == Some(BoardColumn::Done)
                && apply_patch
            {
                let patch_info = {
                    let board = lock(&self.board);
                    let t = board
                        .tasks
                        .iter()
                        .find(|t| t.id == task_id)
                        .ok_or_else(|| {
                            RuntimeError::InvalidInput(format!("board task `{task_id}` not found"))
                        })?;
                    t.patch_blob_hash
                        .as_ref()
                        .filter(|_| !t.patch_applied)
                        .map(|h| {
                            (
                                t.project_id.clone(),
                                t.worker_session_id,
                                h.clone(),
                                t.owner_bot.clone(),
                                t.epic_id.clone(),
                            )
                        })
                };
                if let Some((proj_id, worker_sid_opt, hash, task_owner, task_epic)) = patch_info {
                    let entry = self.resolve_target_project(&proj_id)?;
                    let sid = worker_sid_opt.unwrap_or_else(SessionId::new);
                    match entry.kernel.apply_cas_patch(sid, hash).await {
                        Ok(files) => {
                            applied_files = Some(files);
                            mark_patch_applied = true;
                        }
                        Err(conflict) => {
                            let conflict_task = {
                                let mut board = lock(&self.board);
                                if let Some(t) = board.tasks.iter_mut().find(|x| x.id == task_id) {
                                    let _ = write!(
                                        t.description,
                                        "\n\n# Patch Merge Conflict\n{conflict}\nRe-read the latest workspace files and re-apply your changes cleanly."
                                    );
                                    t.column = BoardColumn::Backlog;
                                    t.error = Some(format!("Patch merge conflict: {conflict}"));
                                    t.diff_preview = None;
                                    t.patch_blob_hash = None;
                                    t.patch_applied = false;
                                    t.worker_session_id = None;
                                    t.updated_at = Timestamp::now();
                                }
                                board.reconcile_dag();
                                let _ = self.save_board_locked(&board);
                                board.tasks.iter().find(|x| x.id == task_id).cloned()
                            };
                            self.projects.broadcast(WebBroadcastEvent::BoardUpdated {
                                reason: "patch_conflict".to_owned(),
                                epic_id: task_epic,
                            });
                            if let Some(mgr) = self.self_arc() {
                                let _ = mgr.wake_bot(
                                    &task_owner,
                                    format!(
                                        "[Patch Merge Conflict] Worktree patch for `{task_id}` conflicted ({conflict}). Task has been requeued with conflict details."
                                    ),
                                    false,
                                );
                            }
                            return Ok(json!({
                                "task": conflict_task,
                                "patch_conflict": conflict.to_string(),
                                "requeued": true,
                            }));
                        }
                    }
                }
            }

            let (
                updated_task,
                promoted,
                should_drive,
                epic_id,
                epic_done_name,
                became_in_review,
                cleanup_wt_after_done,
            ) = {
                let mut board = lock(&self.board);
                let mut candidate = board.clone();
                let Some(pos) = candidate.tasks.iter().position(|t| t.id == task_id) else {
                    return Err(RuntimeError::InvalidInput(format!(
                        "board task `{task_id}` not found"
                    )));
                };
                let prev_col = candidate.tasks[pos].column;
                let now = Timestamp::now();
                let mut cleanup_wt = None;
                {
                    let t = &mut candidate.tasks[pos];
                    if let Some(sum) = result_summary {
                        t.result_summary = (!sum.is_empty()).then_some(sum);
                    }
                    if let Some(err) = error_msg {
                        t.error = (!err.is_empty()).then_some(err);
                    }
                    if let Some(ob) = owner_bot {
                        t.owner_bot = ob;
                    }
                    if let Some(rb_opt) = reviewer_bot_arg {
                        t.reviewer_bot = rb_opt;
                    }
                    if let Some(desc) = description {
                        t.description = desc;
                    }
                    if let Some(deps) = depends_on {
                        t.depends_on = deps;
                    }
                    if mark_patch_applied {
                        t.patch_applied = true;
                    }
                    if let Some(fb) = rework_feedback {
                        let _ = write!(t.description, "\n\n# Reviewer Feedback\n{fb}");
                        t.column = BoardColumn::Backlog;
                        t.error = None;
                        t.diff_preview = None;
                        t.patch_blob_hash = None;
                        t.patch_applied = false;
                        t.worker_session_id = None;
                        t.completed_at = None;
                    } else if retry {
                        t.column = BoardColumn::Backlog;
                        t.error = None;
                        t.diff_preview = None;
                        t.patch_blob_hash = None;
                        t.patch_applied = false;
                        t.worker_session_id = None;
                        t.completed_at = None;
                    } else if let Some(col) = new_column {
                        t.column = col;
                        if col == BoardColumn::Done {
                            t.completed_at = Some(now);
                            t.error = None;
                            cleanup_wt = t.worktree_path.take();
                        }
                    }
                    t.updated_at = now;
                }

                candidate
                    .validate_dag()
                    .map_err(RuntimeError::InvalidInput)?;
                let promoted = candidate.reconcile_dag();
                self.save_board_locked(&candidate)
                    .map_err(RuntimeError::Tool)?;
                let updated = candidate.tasks[pos].clone();
                let became_in_review =
                    prev_col != BoardColumn::InReview && updated.column == BoardColumn::InReview;
                let epic_id = updated.epic_id.clone();
                let epic_done = if updated.column == BoardColumn::Done {
                    epic_id
                        .as_deref()
                        .filter(|eid| Self::epic_is_now_done(&candidate, eid))
                        .map(ToOwned::to_owned)
                } else {
                    None
                };
                let drive = candidate.auto_drive
                    && (!promoted.is_empty() || updated.column == BoardColumn::Ready);
                *board = candidate;
                (
                    updated,
                    promoted,
                    drive,
                    epic_id,
                    epic_done,
                    became_in_review,
                    cleanup_wt,
                )
            };

            if let Some(wt_dir) = cleanup_wt_after_done {
                self.cleanup_task_worktree(&updated_task.project_id, wt_dir);
            }

            self.projects.broadcast(WebBroadcastEvent::BoardUpdated {
                reason: "task_updated".to_owned(),
                epic_id: epic_id.clone(),
            });

            if let Some(mgr) = self.self_arc() {
                if updated_task.column == BoardColumn::Failed {
                    mgr.fire_swarm_event_schedules(
                        "task_failed",
                        format!(
                            "Board task `{}` ({}) marked failed",
                            updated_task.id, updated_task.title
                        ),
                    )
                    .await;
                } else if became_in_review {
                    mgr.fire_swarm_event_schedules(
                        "review_waiting",
                        format!(
                            "Board task `{}` ({}) moved to In Review",
                            updated_task.id, updated_task.title
                        ),
                    )
                    .await;
                } else if let Some(eid) = epic_done_name {
                    mgr.fire_swarm_event_schedules(
                        "epic_completed",
                        format!("Epic `{eid}` completed"),
                    )
                    .await;
                }
            }

            if should_drive {
                let _ = self.board_run_ready(None, json!({})).await;
            }

            Ok(json!({
                "task": updated_task,
                "newly_ready": promoted,
                "applied_files": applied_files,
            }))
        })
    }

    fn board_run_ready(
        &self,
        bot_slug: Option<String>,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let bot_filter = args
                .get("bot")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .or_else(|| {
                    // Only filter by explicit arg; when called automatically bot_slug is None.
                    let _ = bot_slug;
                    None
                });
            let epic_filter = args
                .get("epic_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let task_id_filter = args
                .get("task_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);

            let mut to_launch: Vec<(BoardTask, String)> = Vec::new();
            let mut budget_blocked: Vec<(String, String, String, String)> = Vec::new();
            {
                let mut board = lock(&self.board);
                board.reconcile_dag();
                let in_progress_count = board
                    .tasks
                    .iter()
                    .filter(|t| t.column == BoardColumn::InProgress)
                    .count();
                let slots = board.max_parallel_workers.saturating_sub(in_progress_count);
                if slots > 0 {
                    let ready_indices: Vec<usize> = board
                        .tasks
                        .iter()
                        .enumerate()
                        .filter(|(_, t)| t.column == BoardColumn::Ready)
                        .filter(|(_, t)| task_id_filter.as_deref().is_none_or(|id| t.id == id))
                        .filter(|(_, t)| bot_filter.as_deref().is_none_or(|b| t.owner_bot == b))
                        .filter(|(_, t)| {
                            epic_filter
                                .as_deref()
                                .is_none_or(|e| t.epic_id.as_deref() == Some(e))
                        })
                        .collect::<Vec<_>>()
                        .into_iter()
                        .map(|(i, _)| i)
                        .collect();
                    let now = Timestamp::now();
                    let mut launched = 0usize;
                    let mut board_changed = false;
                    for idx in ready_indices {
                        if launched >= slots {
                            break;
                        }
                        if let Some(eid) = board.tasks[idx].epic_id.clone()
                            && let Some(&max_usd) = board.epic_budgets.get(&eid)
                        {
                            let epic_spent: f64 = board
                                .tasks
                                .iter()
                                .filter(|t| t.epic_id.as_deref() == Some(eid.as_str()))
                                .map(|t| t.spent_usd)
                                .sum();
                            if epic_spent >= max_usd {
                                let msg = format!(
                                    "Epic USD budget exceeded (${epic_spent:.4} >= ${max_usd:.2})"
                                );
                                let owner = board.tasks[idx].owner_bot.clone();
                                let tid = board.tasks[idx].id.clone();
                                board.tasks[idx].column = BoardColumn::Blocked;
                                board.tasks[idx].error = Some(msg.clone());
                                board.tasks[idx].updated_at = now;
                                board_changed = true;
                                budget_blocked.push((owner, tid, eid, msg));
                                continue;
                            }
                        }
                        let task_id = board.tasks[idx].id.clone();
                        let upstream_ctx = board.upstream_context_for(&task_id);
                        board.tasks[idx].column = BoardColumn::InProgress;
                        board.tasks[idx].error = None;
                        board.tasks[idx].updated_at = now;
                        to_launch.push((board.tasks[idx].clone(), upstream_ctx));
                        launched += 1;
                        board_changed = true;
                    }
                    if !budget_blocked.is_empty() {
                        board.reconcile_dag();
                    }
                    if board_changed {
                        let _ = self.save_board_locked(&board);
                    }
                }
            }
            if !budget_blocked.is_empty() {
                self.projects.broadcast(WebBroadcastEvent::BoardUpdated {
                    reason: "epic_budget_blocked".to_owned(),
                    epic_id: budget_blocked.first().map(|(_, _, e, _)| e.clone()),
                });
                if let Some(mgr) = self.self_arc() {
                    for (owner, tid, eid, msg) in budget_blocked {
                        let _ = mgr.wake_bot(
                            &owner,
                            format!(
                                "[Epic Budget Exceeded] Refused to dispatch `{tid}` (epic `{eid}`): {msg}. Increase epic budget or close tasks cleanly."
                            ),
                            false,
                        );
                    }
                }
            }

            let mut started_tasks = Vec::new();
            for (task, upstream_ctx) in to_launch {
                let crit_block = if task.acceptance_criteria.is_empty() {
                    String::new()
                } else {
                    format!(
                        "\n\n# Acceptance Criteria\n- {}",
                        task.acceptance_criteria.join("\n- ")
                    )
                };
                let up_block = if upstream_ctx.trim().is_empty() {
                    String::new()
                } else {
                    format!("\n\n# Completed Upstream Dependencies (Fan-In)\n{upstream_ctx}")
                };

                if task.agent_class == AgentClass::Orchestrator || task.project_id.trim().is_empty()
                {
                    let wake_msg = format!(
                        "[Convergence Board Task Ready: `{}`] {}\n\n# Brief\n{}{}{}\n\nSynthesize upstream findings, verify cross-project invariants, and close this task via `board_update(task_id=\"{}\", column=\"done\", result_summary=...)`.",
                        task.id, task.title, task.description, crit_block, up_block, task.id
                    );
                    let woke = self
                        .self_arc()
                        .is_some_and(|mgr| mgr.wake_bot(&task.owner_bot, wake_msg, false));
                    if woke {
                        started_tasks.push(json!({
                            "task_id": task.id,
                            "mode": "orchestrator_convergence",
                            "owner_bot": task.owner_bot,
                            "status": "in_progress",
                        }));
                    } else {
                        let mut board = lock(&self.board);
                        if let Some(t) = board.tasks.iter_mut().find(|x| x.id == task.id) {
                            t.column = BoardColumn::Failed;
                            t.error = Some(format!(
                                "failed to wake @{} (bot missing or swarm hop limit exceeded)",
                                task.owner_bot
                            ));
                            t.updated_at = Timestamp::now();
                        }
                        board.reconcile_dag();
                        let _ = self.save_board_locked(&board);
                    }
                } else {
                    let directives = self.knowledge_prompt_digest(Some(&task.project_name));
                    let know_block = if directives.is_empty() {
                        String::new()
                    } else {
                        format!(
                            "\n\n# Shared Swarm Knowledge (Cross-Project)\n- {}",
                            directives.join("\n- ")
                        )
                    };
                    let worker_prompt = format!(
                        "# Board Task `{}`: {}\n{}{}{}{}",
                        task.id, task.title, task.description, crit_block, up_block, know_block
                    );
                    match self.spawn_board_worker_session(&task, worker_prompt).await {
                        Ok((sid, model, proj_name, wt_dir)) => {
                            let mut board = lock(&self.board);
                            if let Some(t) = board.tasks.iter_mut().find(|x| x.id == task.id) {
                                t.worker_session_id = Some(sid);
                                t.project_name.clone_from(&proj_name);
                                if wt_dir.is_some() {
                                    t.worktree_path.clone_from(&wt_dir);
                                }
                                t.updated_at = Timestamp::now();
                            }
                            let _ = self.save_board_locked(&board);
                            started_tasks.push(json!({
                                "task_id": task.id,
                                "mode": "worker_session",
                                "owner_bot": task.owner_bot,
                                "project_id": task.project_id,
                                "project_name": proj_name,
                                "session_id": sid,
                                "model": model,
                                "status": "in_progress",
                            }));
                        }
                        Err(err) => {
                            let mut board = lock(&self.board);
                            if let Some(t) = board.tasks.iter_mut().find(|x| x.id == task.id) {
                                t.column = BoardColumn::Failed;
                                t.error = Some(err.to_string());
                                t.updated_at = Timestamp::now();
                            }
                            board.reconcile_dag();
                            let _ = self.save_board_locked(&board);
                        }
                    }
                }
            }

            if !started_tasks.is_empty() {
                self.projects.broadcast(WebBroadcastEvent::BoardUpdated {
                    reason: "wave_dispatched".to_owned(),
                    epic_id: epic_filter,
                });
            }

            Ok(json!({
                "started_count": started_tasks.len(),
                "started": started_tasks,
            }))
        })
    }

    fn board_fork_approaches(
        &self,
        bot_slug: String,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let project_query = args
                .get("project")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let checkpoint_id = args
                .get("checkpoint_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let at_seq = args.get("at_seq").and_then(Value::as_u64);
            let approaches: Vec<ForkApproachSpec> =
                serde_json::from_value(args.get("approaches").cloned().unwrap_or(Value::Null))
                    .map_err(|e| {
                        RuntimeError::InvalidInput(format!("invalid `approaches`: {e}"))
                    })?;

            self.fork_approaches_from_checkpoint(
                &bot_slug,
                project_query.as_deref(),
                None,
                at_seq,
                checkpoint_id.as_deref(),
                approaches,
            )
            .await
        })
    }

    fn bot_roster(&self) -> Vec<Value> {
        let bots = lock(&self.state).bots.clone();
        let active_set: HashSet<String> = lock(&self.active_turns).keys().cloned().collect();
        bots.into_iter()
            .map(|b| {
                json!({
                    "slug": b.slug,
                    "display_name": b.display_name,
                    "role": b.role,
                    "project_ids": b.project_ids,
                    "status": if active_set.contains(&b.slug) { "working" } else { &b.status },
                })
            })
            .collect()
    }

    fn send_bot_message(
        &self,
        from_bot: String,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let Some(to_bot) = args
                .get("to_bot")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
            else {
                return Err(RuntimeError::InvalidInput(
                    "bot_message requires `to_bot`".into(),
                ));
            };
            let Some(subject) = args
                .get("subject")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
            else {
                return Err(RuntimeError::InvalidInput(
                    "bot_message requires `subject`".into(),
                ));
            };
            let Some(body) = args
                .get("body")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
            else {
                return Err(RuntimeError::InvalidInput(
                    "bot_message requires `body`".into(),
                ));
            };
            let kind = args
                .get("kind")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "handoff".to_owned());
            let related_task_id = args
                .get("related_task_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let wake = args.get("wake").and_then(Value::as_bool).unwrap_or(true);
            let hop_count = args
                .get("hop_count")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .min(u64::from(u8::MAX)) as u8;

            let recipients: Vec<String> = {
                let guard = lock(&self.state);
                if to_bot == "all" {
                    guard
                        .bots
                        .iter()
                        .filter(|b| b.slug != from_bot)
                        .map(|b| b.slug.clone())
                        .collect()
                } else if guard.bots.iter().any(|b| b.slug == to_bot) {
                    vec![to_bot.clone()]
                } else {
                    return Err(RuntimeError::InvalidInput(format!(
                        "recipient bot `@{to_bot}` does not exist"
                    )));
                }
            };

            let msg = BotMessage {
                id: ulid::Ulid::generate().to_string(),
                from_bot: from_bot.clone(),
                to_bot: to_bot.clone(),
                kind: kind.clone(),
                subject: subject.clone(),
                body: body.clone(),
                related_task_id: related_task_id.clone(),
                hop_count: hop_count.saturating_add(1),
                created_at: Timestamp::now(),
                read: false,
            };

            {
                let mut board = lock(&self.board);
                board.messages.push(msg.clone());
                if board.messages.len() > MAX_BOARD_MESSAGES_RETAINED {
                    let excess = board.messages.len() - MAX_BOARD_MESSAGES_RETAINED;
                    board.messages.drain(0..excess);
                }
                self.save_board_locked(&board).map_err(RuntimeError::Tool)?;
            }

            self.projects
                .broadcast(WebBroadcastEvent::BotMessagePosted {
                    message: msg.clone(),
                });

            let mut woken = Vec::new();
            if wake
                && hop_count < MAX_MESSAGE_WAKE_HOPS
                && let Some(mgr) = self.self_arc()
            {
                let rel = related_task_id
                    .as_deref()
                    .map_or(String::new(), |t| format!(" (task: `{t}`)"));
                let wake_prompt = format!(
                    "[Peer Message ({kind}) from `@{from_bot}`{rel}] {subject}\n\n{body}\n\nReply via `bot_message(to_bot=\"{from_bot}\", ...)` or act via the Kanban board if needed."
                );
                for slug in recipients {
                    if mgr.wake_bot(&slug, wake_prompt.clone(), false) {
                        woken.push(slug);
                    }
                }
            }

            Ok(json!({
                "message": msg,
                "woken_bots": woken,
            }))
        })
    }

    fn read_bot_inbox(
        &self,
        bot_slug: String,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let unread_only = args
                .get("unread_only")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mark_read = args
                .get("mark_read")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(20)
                .clamp(1, 100) as usize;

            let mut board = lock(&self.board);
            let matching_ids: Vec<String> = board
                .messages
                .iter()
                .rev()
                .filter(|m| m.to_bot == bot_slug || m.to_bot == "all")
                .filter(|m| !unread_only || !m.read)
                .take(limit)
                .map(|m| m.id.clone())
                .collect();

            let messages: Vec<BotMessage> = board
                .messages
                .iter()
                .filter(|m| matching_ids.contains(&m.id))
                .cloned()
                .collect();

            if mark_read && !matching_ids.is_empty() {
                let mut changed = false;
                for m in &mut board.messages {
                    if m.to_bot == bot_slug && matching_ids.contains(&m.id) && !m.read {
                        m.read = true;
                        changed = true;
                    }
                }
                if changed {
                    let _ = self.save_board_locked(&board);
                }
            }

            Ok(json!({
                "bot_slug": bot_slug,
                "count": messages.len(),
                "messages": messages,
            }))
        })
    }

    fn canvas_list(
        &self,
        bot_slug: Option<String>,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RuntimeError>> + Send + '_>> {
        Box::pin(async move { Ok(self.coord_canvas_list(bot_slug, &args)) })
    }

    fn canvas_read(
        &self,
        _bot_slug: String,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RuntimeError>> + Send + '_>> {
        Box::pin(async move { self.coord_canvas_read(&args) })
    }

    fn canvas_create(
        &self,
        bot_slug: String,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RuntimeError>> + Send + '_>> {
        Box::pin(async move { self.coord_canvas_create(&bot_slug, &args) })
    }

    fn canvas_update(
        &self,
        bot_slug: String,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RuntimeError>> + Send + '_>> {
        Box::pin(async move { self.coord_canvas_update(&bot_slug, &args) })
    }

    fn canvas_set_data(
        &self,
        bot_slug: String,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RuntimeError>> + Send + '_>> {
        Box::pin(async move { self.coord_canvas_set_data(&bot_slug, &args) })
    }

    fn schedule_list(
        &self,
        bot_slug: Option<String>,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RuntimeError>> + Send + '_>> {
        Box::pin(async move { Ok(self.coord_schedule_list(bot_slug, &args)) })
    }

    fn schedule_create(
        &self,
        bot_slug: String,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RuntimeError>> + Send + '_>> {
        Box::pin(async move { self.coord_schedule_create(&bot_slug, &args) })
    }

    fn schedule_update(
        &self,
        bot_slug: String,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RuntimeError>> + Send + '_>> {
        Box::pin(async move { self.coord_schedule_update(&bot_slug, &args) })
    }

    fn schedule_delete(
        &self,
        bot_slug: String,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RuntimeError>> + Send + '_>> {
        Box::pin(async move { self.coord_schedule_delete(&bot_slug, &args) })
    }

    fn bot_todo_list(
        &self,
        bot_slug: String,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RuntimeError>> + Send + '_>> {
        Box::pin(async move { Ok(self.coord_bot_todo_list(&bot_slug, &args)) })
    }

    fn bot_todo_add(
        &self,
        bot_slug: String,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RuntimeError>> + Send + '_>> {
        Box::pin(async move { self.coord_bot_todo_add(&bot_slug, &args) })
    }

    fn bot_todo_update(
        &self,
        bot_slug: String,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RuntimeError>> + Send + '_>> {
        Box::pin(async move { self.coord_bot_todo_update(&bot_slug, &args).await })
    }

    fn bot_todo_delete(
        &self,
        bot_slug: String,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RuntimeError>> + Send + '_>> {
        Box::pin(async move { self.coord_bot_todo_delete(&bot_slug, &args) })
    }

    fn bot_playbook_update(
        &self,
        bot_slug: String,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RuntimeError>> + Send + '_>> {
        Box::pin(async move { self.coord_bot_playbook_update(&bot_slug, &args) })
    }

    fn knowledge_query(
        &self,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RuntimeError>> + Send + '_>> {
        Box::pin(async move { Ok(self.coord_knowledge_query(&args)) })
    }

    fn knowledge_record(
        &self,
        bot_slug: String,
        tainted: bool,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RuntimeError>> + Send + '_>> {
        Box::pin(async move { self.coord_knowledge_record(&bot_slug, tainted, &args) })
    }
}

/// The summary for a task whose worker left no reply to quote. `reason` is the variant name
/// the hub carries.
fn ended_without_summary(reason: &str) -> String {
    match FinishReason::from_variant_name(reason) {
        Some(FinishReason::Stop) => "Finished, with no summary from the worker.".into(),
        Some(other) => format!("Ended because {}, with no summary.", other.words()),
        None => "Ended, with no summary from the worker.".into(),
    }
}
