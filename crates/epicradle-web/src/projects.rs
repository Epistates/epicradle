//! Parallel multi-project workspace management, interactive tool approvals,
//! real-time WebSocket event hub, and safe workspace file browsing.

use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use epicradle_policy::is_sensitive_path;
use epicradle_runtime::{ApprovalMode, KernelService, QuestionReply};
use epicradle_types::{
    ApprovalDecision, BotMessage, EventEnvelope, QuestionOption, RiskLevel, SessionId, TurnId,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, oneshot};
use tokio_util::sync::CancellationToken;

use epicradle_types::sync::{lock, read, write};

const MAX_FILE_LIST_ENTRIES: usize = 400;
const MAX_FILE_READ_BYTES: usize = 256 * 1024;
/// Capacity of the shared live-event hub. A slow client lags past this and is told to resync.
const HUB_CAPACITY: usize = 2048;

/// Directories under the home directory that hold credentials or application data. A project
/// can never be opened or browsed inside them unless an allowed root is itself inside one.
const DENIED_HOME_DIRS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    ".config",
    ".epicradle",
    ".password-store",
    ".terraform.d",
    ".gcloud",
    ".local/share/keyrings",
    "Library",
];

/// Environment variable listing allowed project roots (platform path-list separator).
pub const PROJECT_ROOTS_ENV: &str = "EPICRADLE_PROJECT_ROOTS";

/// The directories a Web client may browse and open projects in.
#[derive(Debug, Clone, Default)]
pub struct ProjectRoots {
    roots: Vec<PathBuf>,
    denied: Vec<PathBuf>,
}

impl ProjectRoots {
    /// Builds the root set from `configured` roots, falling back to [`PROJECT_ROOTS_ENV`] and then
    /// to the home directory (minus credential directories such as `~/.ssh` and `~/Library`).
    #[must_use]
    pub fn resolve(configured: &[PathBuf]) -> Self {
        let mut raw: Vec<PathBuf> = configured.to_vec();
        if raw.is_empty()
            && let Some(env) = std::env::var_os(PROJECT_ROOTS_ENV)
        {
            raw = std::env::split_paths(&env)
                .filter(|p| !p.as_os_str().is_empty())
                .collect();
        }
        if raw.is_empty() {
            raw.extend(home_dir());
        }
        let roots: Vec<PathBuf> = raw
            .iter()
            .filter_map(|p| fs::canonicalize(p).ok())
            .collect();
        let denied = home_dir()
            .and_then(|h| fs::canonicalize(h).ok())
            .map_or_default(|home| {
                DENIED_HOME_DIRS
                    .iter()
                    .map(|d| home.join(d))
                    .collect::<Vec<_>>()
            });
        Self { roots, denied }
    }

    /// Returns the roots in use.
    #[must_use]
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// Whether the canonical path `p` is inside an allowed root and outside every denied
    /// directory (unless a root was configured inside that denied directory).
    #[must_use]
    pub fn allows(&self, p: &Path) -> bool {
        let Some(root) = self.roots.iter().find(|r| p.starts_with(r)) else {
            return false;
        };
        !self
            .denied
            .iter()
            .any(|d| p.starts_with(d) && !root.starts_with(d))
    }

    /// Canonicalizes `p` and checks it against the roots. `p` may be missing: the nearest
    /// existing ancestor is resolved (following symlinks) and the missing tail is re-attached, so
    /// a path that does not exist yet cannot escape through a symlinked parent.
    fn resolve_allowed(&self, p: &Path) -> Result<PathBuf, (u16, String)> {
        let denied = || {
            (
                403,
                "that location is outside the allowed project roots".to_owned(),
            )
        };
        if p.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(denied());
        }
        let mut existing = p;
        let mut tail: Vec<&std::ffi::OsStr> = Vec::new();
        while !existing.exists() {
            let (Some(parent), Some(name)) = (existing.parent(), existing.file_name()) else {
                return Err(denied());
            };
            tail.push(name);
            existing = parent;
        }
        let mut resolved = fs::canonicalize(existing).map_err(|_| denied())?;
        for name in tail.into_iter().rev() {
            resolved.push(name);
        }
        if self.allows(&resolved) {
            Ok(resolved)
        } else {
            Err(denied())
        }
    }
}

/// Factory callback that opens or initializes an isolated [`KernelService`] for a workspace path.
pub type KernelFactory = Arc<dyn Fn(&Path) -> Result<Arc<dyn KernelService>, String> + Send + Sync>;

/// Live events fanned out over WebSocket (`/ws/events`) across all open parallel projects.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WebBroadcastEvent {
    /// Emitted whenever any open project's kernel publishes an [`EventEnvelope`].
    #[serde(rename = "event")]
    KernelEvent {
        /// Owning project identifier.
        project_id: String,
        /// Event envelope emitted by the project's kernel.
        envelope: EventEnvelope,
    },
    /// Interactive Cedar tool approval gate waiting for operator decision in the Web UI.
    ApprovalRequested {
        /// Owning project identifier.
        project_id: String,
        /// Pending approval request details.
        approval: PendingApprovalView,
    },
    /// Notification that a pending tool approval was resolved.
    ApprovalResolved {
        /// Owning project identifier.
        project_id: String,
        /// Resolved tool call identifier.
        call_id: String,
        /// Decision chosen by the operator.
        decision: String,
    },
    /// Notification that a background turn finished or failed cleanly.
    TurnFinished {
        /// Owning project identifier.
        project_id: String,
        /// Session whose turn ended.
        session_id: SessionId,
        /// Terminal finish reason label.
        finish_reason: String,
        /// Optional error summary when the turn failed.
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Notification that a parallel workspace project was opened.
    ProjectOpened {
        /// Newly opened project summary.
        project: ProjectSummary,
    },
    /// Notification that a secondary workspace project was closed.
    ProjectClosed {
        /// Closed project identifier.
        project_id: String,
    },
    /// High-signal status update emitted when a Global Bot's spawned task completes, fails, or needs approval.
    BotUpdate {
        /// Owning Global Bot slug.
        bot_slug: String,
        /// Signal category (`"completed"`, `"error"`, `"needs_approval"`).
        kind: String,
        /// Owning project identifier.
        project_id: String,
        /// Owning project display name.
        project_name: String,
        /// Worker session identifier inside that project.
        session_id: SessionId,
        /// Worker task title.
        title: String,
        /// Concise high-signal summary text.
        summary: String,
    },
    /// Notification that the cross-project Kanban + Task DAG board changed.
    BoardUpdated {
        /// Human-readable mutation reason (`tasks_created`, `task_updated`, `wave_dispatched`, `task_completed`, etc.).
        reason: String,
        /// Optional epic identifier affected.
        #[serde(skip_serializing_if = "Option::is_none")]
        epic_id: Option<String>,
    },
    /// Notification that a peer-to-peer Bot mailbox message was posted.
    BotMessagePosted {
        /// Persisted mailbox message payload.
        message: BotMessage,
    },
    /// Notification that a Living Canvas was created, updated, rolled back, or had `data` pushed.
    CanvasUpdated {
        /// Canvas slug identifier.
        slug: String,
        /// Owning Global Bot slug.
        owner_bot: String,
        /// Current revision number.
        version: u32,
        /// Mutation reason (`created`, `updated`, `data_updated`, `rollback`, `deleted`).
        reason: String,
    },
    /// Notification that a Global Bot schedule was created, modified, fired, or deleted.
    ScheduleUpdated {
        /// Schedule identifier.
        schedule_id: String,
        /// Owning Global Bot slug.
        bot_slug: String,
        /// Mutation reason (`created`, `updated`, `fired`, `skipped_zero_token`, `error`, `deleted`).
        reason: String,
    },
    /// Notification that a Bot's personal agenda or playbook changed.
    BotWorkspaceUpdated {
        /// Target Global Bot slug.
        bot_slug: String,
        /// Mutation reason (`todo_added`, `todo_updated`, `todo_deleted`, `playbook_updated`).
        reason: String,
    },
    /// A project's kernel events were dropped before they reached the hub (the forwarder fell
    /// behind). Clients must refetch that project's state.
    Resync {
        /// Project whose events were missed.
        project_id: String,
        /// Number of events dropped.
        skipped: u64,
    },
    /// Notification that cross-project shared Swarm Knowledge changed.
    KnowledgeUpdated {
        /// Knowledge entry ULID.
        entry_id: String,
        /// Mutation reason (`recorded`, `promoted`, `deleted`).
        reason: String,
    },
}

/// A question from the model that waits for the user, shown in place of an approval.
#[derive(Debug, Clone, Serialize)]
pub struct PendingQuestionView {
    /// The question, in one sentence.
    pub question: String,
    /// Choices to offer. The user can always type another answer.
    pub options: Vec<QuestionOption>,
    /// Whether more than one choice may be picked.
    pub multi_select: bool,
    /// The worker that is asking, when it is not the chat itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asker: Option<String>,
}

/// Serializable pending tool approval surfaced in `/api/snapshot` and chat UI.
#[derive(Debug, Clone, Serialize)]
pub struct PendingApprovalView {
    /// Unique tool call identifier string.
    pub call_id: String,
    /// Session awaiting approval.
    pub session_id: SessionId,
    /// Turn awaiting approval.
    pub turn_id: TurnId,
    /// Tool name requested by the model.
    pub tool_name: String,
    /// Human-readable operation summary and target path/command.
    pub reason: String,
    /// Risk tier assigned by Cedar/tool metadata.
    pub risk: RiskLevel,
    /// Plain-English summary of why the agent is requesting execution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    /// Bounded redacted preview of the script, command, or file mutation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Safe command/subcommand prefix suggested for reusable `AllowPrefix` authorization.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_prefix: Option<String>,
    /// Set when the request is for a folder outside the workspace. Answer with `allow_once`
    /// (this turn), `allow_session` (this chat) or `allow_always` (this workspace).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<epicradle_types::FolderAccess>,
    /// Epoch milliseconds when this approval was queued (for strict FIFO ordering).
    #[serde(default)]
    pub requested_at_ms: u64,
    /// Set when this is a question from the model rather than an approval. Answer it with
    /// `POST /api/questions/{call_id}/answer`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<PendingQuestionView>,
}

/// Returns the current wall-clock timestamp in Unix epoch milliseconds.
#[must_use]
pub(crate) fn current_epoch_ms() -> u64 {
    u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

/// Internal pending approval record pairing UI view with the runtime `oneshot::Sender`.
pub struct PendingWebApproval {
    /// Serializable UI projection.
    pub view: PendingApprovalView,
    /// Channel back to `LocalKernel::submit_turn`.
    pub reply: epicradle_runtime::ApprovalReplyTx,
    /// Where the answer goes when this is a question from the model.
    pub question_reply: Option<oneshot::Sender<QuestionReply>>,
}

impl PendingWebApproval {
    /// Builds a timestamped [`PendingWebApproval`] from a runtime [`epicradle_runtime::ApprovalRequest`].
    #[must_use]
    pub(crate) fn from_request(req: epicradle_runtime::ApprovalRequest) -> Self {
        let (question, question_reply) = match req.question {
            Some(q) => (
                Some(PendingQuestionView {
                    question: q.question,
                    options: q.options,
                    multi_select: q.multi_select,
                    asker: q.asker,
                }),
                Some(q.reply),
            ),
            None => (None, None),
        };
        let view = PendingApprovalView {
            call_id: req.call_id.to_string(),
            session_id: req.session_id,
            turn_id: req.turn_id,
            tool_name: req.tool_name,
            reason: req.reason,
            risk: req.risk,
            intent: req.intent,
            detail: req.detail,
            suggested_prefix: req.suggested_prefix,
            access: req.access,
            requested_at_ms: current_epoch_ms(),
            question,
        };
        Self {
            view,
            reply: req.reply,
            question_reply,
        }
    }
}

/// Summary metadata for one open workspace project in Web Mission Control.
#[derive(Debug, Clone, Serialize)]
pub struct ProjectSummary {
    /// Deterministic identifier derived from the canonical workspace path.
    pub id: String,
    /// Display name (workspace folder basename or explicit name).
    pub name: String,
    /// Canonical filesystem path (or placeholder label when attached remotely).
    pub path: String,
    /// Active model name on this project's kernel.
    pub model_name: String,
    /// Active approval mode (`ask`, `plan`, or `auto`).
    pub approval_mode: &'static str,
    /// Whether this workspace has been explicitly trusted for auto-approve, MCP, LSP, and c7 scripts.
    pub repo_trusted: bool,
    /// Count of currently executing assistant turns in this project.
    pub running_turns: usize,
    /// Count of pending interactive tool approvals in this project.
    pub pending_approvals: usize,
    /// Whether this was the initial project launched with `epicradle web`.
    pub is_default: bool,
    /// Whether this project exposes safe local directory browsing & file reading.
    pub has_local_files: bool,
}

/// Running state for one open workspace project.
pub struct ProjectEntry {
    /// Deterministic project identifier.
    pub id: String,
    /// Human-readable project name.
    pub name: String,
    /// Canonical workspace directory path (when local).
    pub path: Option<PathBuf>,
    /// Kernel instance serving this project.
    pub kernel: Arc<dyn KernelService>,
    /// Active turn cancellation tokens keyed by [`SessionId`].
    pub active_turns: Mutex<HashMap<SessionId, CancellationToken>>,
    /// Pending tool approval gates keyed by `call_id`.
    pub pending_approvals: Mutex<HashMap<String, PendingWebApproval>>,
    /// Whether this is currently the primary/default open project.
    pub is_default: AtomicBool,
    /// Cancellation token stopping this project's broadcast forwarder.
    forward_cancel: CancellationToken,
}

impl ProjectEntry {
    /// Returns a live [`ProjectSummary`] reflecting active turns & pending approvals.
    #[must_use]
    pub fn summary(&self) -> ProjectSummary {
        let running_turns = lock(&self.active_turns).len();
        let pending_approvals = lock(&self.pending_approvals).len();
        let repo_trusted = self.kernel.policy_snapshot().repo_trusted;
        ProjectSummary {
            id: self.id.clone(),
            name: self.name.clone(),
            path: self
                .path
                .as_ref()
                .map_or_else(|| "remote-daemon".to_owned(), |p| p.display().to_string()),
            model_name: self.kernel.model_name(),
            approval_mode: match self.kernel.approval_mode() {
                ApprovalMode::AskAllMutating => "ask",
                ApprovalMode::ReadOnlyPlan => "plan",
                ApprovalMode::AutoApproveAll => "auto",
            },
            repo_trusted,
            running_turns,
            pending_approvals,
            is_default: self.is_default.load(Ordering::Relaxed),
            has_local_files: self.path.is_some(),
        }
    }

    /// Lists all pending tool approvals currently waiting in this project in strict FIFO order.
    #[must_use]
    pub fn pending_approval_views(&self) -> Vec<PendingApprovalView> {
        let mut views: Vec<PendingApprovalView> = lock(&self.pending_approvals)
            .values()
            .map(|p| p.view.clone())
            .collect();
        views.sort_by(|a, b| {
            a.requested_at_ms
                .cmp(&b.requested_at_ms)
                .then_with(|| a.call_id.cmp(&b.call_id))
        });
        views
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedProjectRecord {
    path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedProjectsFile {
    #[serde(default)]
    projects: Vec<PersistedProjectRecord>,
}

/// Manages one or more parallel workspace projects inside Web Mission Control.
pub struct ProjectManager {
    projects: RwLock<Vec<Arc<ProjectEntry>>>,
    default_project_id: RwLock<String>,
    active_approval_mode: RwLock<Option<ApprovalMode>>,
    kernel_factory: Option<KernelFactory>,
    store_path: Option<PathBuf>,
    roots: ProjectRoots,
    hub_tx: broadcast::Sender<WebBroadcastEvent>,
    cancel: CancellationToken,
}

impl ProjectManager {
    /// Creates a new [`ProjectManager`] seeded with the initial `default_kernel`,
    /// restoring any previously opened secondary projects recorded under `data_dir`.
    #[must_use]
    pub fn new(
        default_kernel: Arc<dyn KernelService>,
        workspace_path: Option<&Path>,
        data_dir: Option<&Path>,
        kernel_factory: Option<KernelFactory>,
        project_roots: &[PathBuf],
        cancel: CancellationToken,
    ) -> Self {
        let (hub_tx, _) = broadcast::channel(HUB_CAPACITY);
        let canonical =
            workspace_path.map(|p| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()));
        let default_id = canonical
            .as_ref()
            .map_or_else(|| "default".to_owned(), |p| project_id_for_path(p));
        let default_name = canonical
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("default")
            .to_owned();

        let forward_cancel = cancel.child_token();
        spawn_kernel_forwarder(
            default_id.clone(),
            &default_kernel,
            hub_tx.clone(),
            forward_cancel.clone(),
        );

        let default_mode = default_kernel.approval_mode();
        let entry = Arc::new(ProjectEntry {
            id: default_id.clone(),
            name: default_name,
            path: canonical,
            kernel: default_kernel,
            active_turns: Mutex::new(HashMap::new()),
            pending_approvals: Mutex::new(HashMap::new()),
            is_default: AtomicBool::new(true),
            forward_cancel,
        });

        let mgr = Self {
            projects: RwLock::new(vec![entry]),
            default_project_id: RwLock::new(default_id),
            active_approval_mode: RwLock::new(Some(default_mode)),
            kernel_factory,
            store_path: data_dir.map(|d| d.join("projects.json")),
            roots: ProjectRoots::resolve(project_roots),
            hub_tx,
            cancel,
        };
        mgr.restore_persisted_projects();
        mgr
    }

    fn save_persisted_projects(&self) {
        let Some(ref path) = self.store_path else {
            return;
        };
        let records: Vec<PersistedProjectRecord> = {
            let guard = read(&self.projects);
            guard
                .iter()
                .filter_map(|p| {
                    p.path.as_ref().map(|dir| PersistedProjectRecord {
                        path: dir.clone(),
                        name: Some(p.name.clone()),
                    })
                })
                .collect()
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let file = PersistedProjectsFile { projects: records };
        if let Ok(json) = serde_json::to_vec_pretty(&file)
            && let Err(err) = epicradle_types::write_file_atomic(path, &json, 0o600)
        {
            tracing::warn!(path = %path.display(), error = %err, "failed to save projects.json");
        }
    }

    fn restore_persisted_projects(&self) {
        let (Some(store_path), Some(factory)) = (&self.store_path, &self.kernel_factory) else {
            return;
        };
        let Ok(raw) = fs::read_to_string(store_path) else {
            return;
        };
        let Ok(parsed) = serde_json::from_str::<PersistedProjectsFile>(&raw) else {
            tracing::warn!(path = %store_path.display(), "failed to parse persisted projects.json");
            return;
        };
        for rec in parsed.projects {
            if !rec.path.is_dir() {
                continue;
            }
            let Ok(canonical) = fs::canonicalize(&rec.path) else {
                continue;
            };
            if !self.roots.allows(&canonical) {
                tracing::warn!(path = %canonical.display(), "skipping persisted project outside the allowed roots");
                continue;
            }
            let id = project_id_for_path(&canonical);
            {
                let guard = read(&self.projects);
                if guard.iter().any(|p| p.id == id) {
                    continue;
                }
            }
            let kernel = match factory(&canonical) {
                Ok(k) => k,
                Err(err) => {
                    tracing::warn!(path = %canonical.display(), error = %err, "failed to restore persisted project");
                    continue;
                }
            };
            let display_name = rec
                .name
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    canonical
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(ToOwned::to_owned)
                })
                .unwrap_or_else(|| id.clone());
            let forward_cancel = self.cancel.child_token();
            spawn_kernel_forwarder(
                id.clone(),
                &kernel,
                self.hub_tx.clone(),
                forward_cancel.clone(),
            );
            let entry = Arc::new(ProjectEntry {
                id: id.clone(),
                name: display_name,
                path: Some(canonical),
                kernel,
                active_turns: Mutex::new(HashMap::new()),
                pending_approvals: Mutex::new(HashMap::new()),
                is_default: AtomicBool::new(false),
                forward_cancel,
            });
            let mut guard = write(&self.projects);
            if guard.iter().any(|p| p.id == id) {
                entry.forward_cancel.cancel();
            } else {
                guard.push(entry);
            }
        }
    }

    /// Records the Web UI's active default [`ApprovalMode`] so runtime-opened projects inherit it.
    pub fn set_default_approval_mode(&self, mode: ApprovalMode) {
        *write(&self.active_approval_mode) = Some(mode);
    }

    /// Returns the active default project identifier.
    #[must_use]
    pub fn default_project_id(&self) -> String {
        read(&self.default_project_id).clone()
    }

    /// Returns the allowed project roots for browsing and opening projects.
    #[must_use]
    pub fn roots(&self) -> &ProjectRoots {
        &self.roots
    }

    /// Returns whether dynamically opening/creating additional projects is supported.
    #[must_use]
    pub fn can_open_projects(&self) -> bool {
        self.kernel_factory.is_some()
    }

    /// Subscribes to the unified cross-project live WebSocket event hub.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<WebBroadcastEvent> {
        self.hub_tx.subscribe()
    }

    /// Broadcasts a structured Web UI event to all connected WebSocket clients.
    pub fn broadcast(&self, event: WebBroadcastEvent) {
        let _ = self.hub_tx.send(event);
    }

    /// Resolves a project by explicit `project_id` or returns the default project when `None`.
    #[must_use]
    pub fn resolve(&self, project_id: Option<&str>) -> Option<Arc<ProjectEntry>> {
        let guard = read(&self.projects);
        match project_id.map(str::trim).filter(|s| !s.is_empty()) {
            None => {
                let default_id = read(&self.default_project_id).clone();
                guard
                    .iter()
                    .find(|p| p.id == default_id)
                    .or_else(|| guard.first())
                    .cloned()
            }
            Some(target) => guard.iter().find(|p| p.id == target).cloned(),
        }
    }

    /// Returns [`ProjectSummary`] snapshots for all currently open projects.
    #[must_use]
    pub fn list_summaries(&self) -> Vec<ProjectSummary> {
        read(&self.projects).iter().map(|p| p.summary()).collect()
    }

    /// Returns handles to all currently open [`ProjectEntry`] instances.
    #[must_use]
    pub fn all_entries(&self) -> Vec<Arc<ProjectEntry>> {
        read(&self.projects).clone()
    }

    /// Opens an existing workspace directory or creates a new project folder, optionally
    /// running `git init`, scaffolding `.epicradle/AGENTS.md`, and (only when asked) trusting the workspace,
    /// then boots an isolated kernel. The path must be inside the allowed project roots.
    ///
    /// This does blocking I/O (git, kernel boot): call it from `spawn_blocking`.
    #[allow(clippy::too_many_arguments)]
    pub fn open_or_create_project(
        &self,
        raw_path: &str,
        name_override: Option<String>,
        create_if_missing: bool,
        init_git: bool,
        scaffold_harness: bool,
        trust_workspace: Option<bool>,
    ) -> Result<ProjectSummary, (u16, String)> {
        let Some(factory) = &self.kernel_factory else {
            return Err((
                400,
                "opening additional projects is unavailable when attached to a remote daemon"
                    .to_owned(),
            ));
        };

        // Resolve and check the location before anything is created on disk.
        let expanded = self.roots.resolve_allowed(&expand_user_path(raw_path)?)?;
        if expanded.exists() {
            if !expanded.is_dir() {
                return Err((
                    400,
                    format!("path `{}` is not a directory", expanded.display()),
                ));
            }
        } else if create_if_missing {
            fs::create_dir_all(&expanded).map_err(|e| {
                (
                    400,
                    format!("failed to create `{}`: {e}", expanded.display()),
                )
            })?;
        } else {
            return Err((
                404,
                format!("directory `{}` does not exist", expanded.display()),
            ));
        }

        if init_git && !expanded.join(".git").exists() {
            let status = epicradle_types::process::std_command("git")
                .arg("init")
                .current_dir(&expanded)
                .output();
            if let Ok(out) = status
                && !out.status.success()
            {
                return Err((
                    500,
                    format!(
                        "git init failed: {}",
                        String::from_utf8_lossy(&out.stderr).trim()
                    ),
                ));
            }
        }

        if scaffold_harness {
            let epicradle_dir = expanded.join(".epicradle");
            fs::create_dir_all(&epicradle_dir)
                .map_err(|e| (500, format!("failed creating .epicradle: {e}")))?;
            let agents_md = epicradle_dir.join("AGENTS.md");
            if !agents_md.exists() {
                let title = name_override
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| expanded.file_name().and_then(|n| n.to_str()))
                    .unwrap_or("Project");
                let content = format!(
                    "# {title}\n\nWorkspace managed with epiCradle. Keep edits focused, minimal, and verified.\n"
                );
                fs::write(&agents_md, content)
                    .map_err(|e| (500, format!("failed writing AGENTS.md: {e}")))?;
            }
        }

        let canonical = fs::canonicalize(&expanded)
            .map_err(|e| (400, format!("failed to canonicalize path: {e}")))?;
        let id = project_id_for_path(&canonical);

        {
            let guard = read(&self.projects);
            if let Some(existing) = guard.iter().find(|p| p.id == id) {
                if let Some(mode) = *read(&self.active_approval_mode) {
                    existing.kernel.set_approval_mode(mode);
                }
                if trust_workspace == Some(true) {
                    existing
                        .kernel
                        .set_workspace_trusted(true)
                        .map_err(|e| (400, format!("Could not trust workspace. {e}")))?;
                }
                return Ok(existing.summary());
            }
        }

        let kernel = factory(&canonical).map_err(|e| (500, e))?;
        if let Some(mode) = *read(&self.active_approval_mode) {
            kernel.set_approval_mode(mode);
        }
        // A new project starts untrusted like any other; only an explicit request trusts it.
        let should_trust = trust_workspace.unwrap_or(false);
        if should_trust {
            kernel
                .set_workspace_trusted(true)
                .map_err(|e| (400, format!("Could not trust workspace. {e}")))?;
        }
        let display_name = name_override
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                canonical
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(ToOwned::to_owned)
            })
            .unwrap_or_else(|| id.clone());

        let forward_cancel = self.cancel.child_token();
        spawn_kernel_forwarder(
            id.clone(),
            &kernel,
            self.hub_tx.clone(),
            forward_cancel.clone(),
        );

        let entry = Arc::new(ProjectEntry {
            id,
            name: display_name,
            path: Some(canonical),
            kernel,
            active_turns: Mutex::new(HashMap::new()),
            pending_approvals: Mutex::new(HashMap::new()),
            is_default: AtomicBool::new(false),
            forward_cancel,
        });
        let summary = entry.summary();

        {
            let mut guard = write(&self.projects);
            if let Some(existing) = guard.iter().find(|p| p.id == entry.id) {
                entry.forward_cancel.cancel();
                return Ok(existing.summary());
            }
            guard.push(entry);
        }

        self.save_persisted_projects();
        let _ = self.hub_tx.send(WebBroadcastEvent::ProjectOpened {
            project: summary.clone(),
        });
        Ok(summary)
    }

    /// Closes an open project tab, cancelling any running turns on that project.
    pub fn close_project(&self, project_id: &str) -> Result<(), (u16, String)> {
        let mut guard = write(&self.projects);
        if guard.len() <= 1 {
            return Err((400, "cannot close the last active project".to_owned()));
        }
        let Some(pos) = guard.iter().position(|p| p.id == project_id) else {
            return Err((404, format!("unknown project `{project_id}`")));
        };
        let removed = guard.remove(pos);
        if removed.is_default.swap(false, Ordering::Relaxed)
            && let Some(next_default) = guard.first()
        {
            next_default.is_default.store(true, Ordering::Relaxed);
            write(&self.default_project_id).clone_from(&next_default.id);
        }
        drop(guard);
        self.save_persisted_projects();

        removed.forward_cancel.cancel();
        for (_, tok) in lock(&removed.active_turns).drain() {
            tok.cancel();
        }
        for (_, pending) in lock(&removed.pending_approvals).drain() {
            let _ = pending.reply.send(ApprovalDecision::Deny);
        }

        let _ = self.hub_tx.send(WebBroadcastEvent::ProjectClosed {
            project_id: project_id.to_owned(),
        });
        Ok(())
    }
}

fn spawn_kernel_forwarder(
    project_id: String,
    kernel: &Arc<dyn KernelService>,
    hub_tx: broadcast::Sender<WebBroadcastEvent>,
    cancel: CancellationToken,
) {
    let mut rx = kernel.subscribe();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                () = cancel.cancelled() => break,
                item = rx.recv() => {
                    match item {
                        Ok(envelope) => {
                            let _ = hub_tx.send(WebBroadcastEvent::KernelEvent {
                                project_id: project_id.clone(),
                                envelope,
                            });
                        }
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            // Events were lost between the kernel and the hub: say so, so
                            // clients refetch instead of silently showing a gap.
                            let _ = hub_tx.send(WebBroadcastEvent::Resync {
                                project_id: project_id.clone(),
                                skipped,
                            });
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    });
}

fn project_id_for_path(canonical: &Path) -> String {
    let hex = blake3::hash(canonical.to_string_lossy().as_bytes()).to_hex();
    hex.as_str()[..12].to_owned()
}

pub(crate) fn expand_user_path(raw: &str) -> Result<PathBuf, (u16, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err((400, "project path cannot be empty".to_owned()));
    }
    if trimmed == "~" {
        return home_dir().ok_or_else(|| (400, "HOME directory is not set".to_owned()));
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        let home = home_dir().ok_or_else(|| (400, "HOME directory is not set".to_owned()))?;
        return Ok(home.join(rest));
    }
    Ok(PathBuf::from(trimmed))
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// Child directory entry returned by [`browse_directory`].
#[derive(Debug, Clone, Serialize)]
pub struct BrowseDirEntry {
    /// Directory name.
    pub name: String,
    /// Full canonical filesystem path.
    pub path: String,
    /// Whether `.git` or `.epicradle` exists inside this directory.
    pub is_repo: bool,
}

/// Response returned by [`browse_directory`].
#[derive(Debug, Clone, Serialize)]
pub struct BrowseResult {
    /// Canonical directory currently listed.
    pub current_path: String,
    /// Parent directory path, if any.
    pub parent_path: Option<String>,
    /// Immediate visible subdirectories sorted alphabetically.
    pub entries: Vec<BrowseDirEntry>,
}

/// Lists subdirectories at `raw_path` for the Project Launcher modal. Only directories inside
/// (or leading to) the allowed `roots` are shown. With no path it starts in the current directory
/// when allowed, otherwise in the first root.
pub fn browse_directory(
    roots: &ProjectRoots,
    raw_path: Option<&str>,
) -> Result<BrowseResult, (u16, String)> {
    let target = match raw_path.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => expand_user_path(p)?,
        None => std::env::current_dir()
            .ok()
            .and_then(|cwd| fs::canonicalize(cwd).ok())
            .filter(|cwd| roots.allows(cwd))
            .or_else(|| roots.roots().first().cloned())
            .ok_or_else(|| (500, "no allowed project roots are available".to_owned()))?,
    };
    let canonical = fs::canonicalize(&target)
        .map_err(|_| (404, "that directory cannot be opened".to_owned()))?;
    if !roots.allows(&canonical) {
        return Err((
            403,
            "that location is outside the allowed project roots".to_owned(),
        ));
    }
    if !canonical.is_dir() {
        return Err((400, "that path is not a directory".to_owned()));
    }

    let mut entries = Vec::new();
    let rd =
        fs::read_dir(&canonical).map_err(|_| (403, "that directory cannot be read".to_owned()))?;
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let child = entry.path();
        if !roots.allows(&child) {
            continue;
        }
        let is_repo = child.join(".git").exists() || child.join(".epicradle").exists();
        entries.push(BrowseDirEntry {
            name,
            path: child.display().to_string(),
            is_repo,
        });
    }
    entries.sort_by_key(|a| a.name.to_ascii_lowercase());

    Ok(BrowseResult {
        current_path: canonical.display().to_string(),
        parent_path: canonical
            .parent()
            .filter(|p| roots.allows(p))
            .map(|p| p.display().to_string()),
        entries,
    })
}

/// File or directory entry returned by [`list_project_files`].
#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceFileEntry {
    /// File or directory basename.
    pub name: String,
    /// Workspace-relative slash-normalized path.
    pub path: String,
    /// `"dir"` or `"file"`.
    pub kind: &'static str,
    /// Byte size for regular files.
    pub size_bytes: u64,
    /// Whether epiCradle classifies this path as sensitive (`.env`, keys, etc.).
    pub sensitive: bool,
}

/// Directory listing payload returned by `GET /api/files`.
#[derive(Debug, Clone, Serialize)]
pub struct FileListResult {
    /// Relative directory currently listed (`"."` for project root).
    pub dir: String,
    /// Parent relative directory (`None` when at project root).
    pub parent_dir: Option<String>,
    /// Sorted directory & file entries.
    pub entries: Vec<WorkspaceFileEntry>,
}

/// File preview payload returned by `GET /api/files/read`.
#[derive(Debug, Clone, Serialize)]
pub struct FileReadResult {
    /// Workspace-relative file path.
    pub path: String,
    /// UTF-8 file text (capped to `256 KiB`).
    pub content: String,
    /// True if file exceeded `256 KiB`.
    pub truncated: bool,
    /// True if file contained invalid UTF-8 bytes.
    pub is_binary: bool,
    /// Total file size on disk in bytes.
    pub size_bytes: usize,
}

fn resolve_contained_dir_or_file(
    root: &Path,
    raw: &str,
) -> Result<(PathBuf, String), (u16, String)> {
    let canonical_root =
        fs::canonicalize(root).map_err(|e| (500, format!("workspace root unavailable: {e}")))?;
    let trimmed = raw.trim().trim_start_matches('/');
    let rel = if trimmed.is_empty() { "." } else { trimmed };
    let candidate = Path::new(rel);
    if candidate.is_absolute()
        || candidate.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err((400, format!("path `{raw}` escapes workspace root")));
    }

    let joined = if rel == "." {
        canonical_root.clone()
    } else {
        canonical_root.join(candidate)
    };
    let canonical =
        fs::canonicalize(&joined).map_err(|e| (404, format!("path `{rel}` not found: {e}")))?;
    if !canonical.starts_with(&canonical_root) {
        return Err((400, format!("path `{raw}` escapes workspace root")));
    }
    let clean_rel = canonical.strip_prefix(&canonical_root).map_or_else(
        |_| rel.to_owned(),
        |p| {
            let s = p.to_string_lossy().replace('\\', "/");
            if s.is_empty() { ".".to_owned() } else { s }
        },
    );
    Ok((canonical, clean_rel))
}

/// Lists non-ignored files and folders inside `project_root` under `rel_dir`.
pub fn list_project_files(
    project_root: &Path,
    rel_dir: Option<&str>,
) -> Result<FileListResult, (u16, String)> {
    let requested = rel_dir.unwrap_or(".");
    let (target_dir, clean_dir) = resolve_contained_dir_or_file(project_root, requested)?;
    if !target_dir.is_dir() {
        return Err((400, format!("`{clean_dir}` is not a directory")));
    }

    let mut entries = Vec::new();
    let rd = fs::read_dir(&target_dir).map_err(|e| (500, format!("read_dir failed: {e}")))?;
    for item in rd.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        if matches!(
            name.as_str(),
            ".git" | "target" | "node_modules" | ".DS_Store"
        ) {
            continue;
        }
        let Ok(meta) = item.metadata() else {
            continue;
        };
        let is_dir = meta.is_dir();
        let entry_rel = if clean_dir == "." {
            name.clone()
        } else {
            format!("{clean_dir}/{name}")
        };
        let sensitive = is_sensitive_path(&entry_rel);
        entries.push(WorkspaceFileEntry {
            name,
            path: entry_rel,
            kind: if is_dir { "dir" } else { "file" },
            size_bytes: if is_dir { 0 } else { meta.len() },
            sensitive,
        });
        if entries.len() >= MAX_FILE_LIST_ENTRIES {
            break;
        }
    }

    entries.sort_by(|a, b| {
        let kind_ord = (b.kind == "dir").cmp(&(a.kind == "dir"));
        kind_ord.then_with(|| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
        })
    });

    let parent_dir = if clean_dir == "." {
        None
    } else {
        Path::new(&clean_dir)
            .parent()
            .map(|p| {
                let s = p.to_string_lossy().replace('\\', "/");
                if s.is_empty() { ".".to_owned() } else { s }
            })
            .or_else(|| Some(".".to_owned()))
    };

    Ok(FileListResult {
        dir: clean_dir,
        parent_dir,
        entries,
    })
}

/// Reads a bounded preview of a workspace file while blocking path traversal and sensitive files.
pub fn read_project_file(
    project_root: &Path,
    rel_path: &str,
) -> Result<FileReadResult, (u16, String)> {
    let (target_file, clean_rel) = resolve_contained_dir_or_file(project_root, rel_path)?;
    if is_sensitive_path(&clean_rel) {
        return Err((
            403,
            format!("access to sensitive file `{clean_rel}` blocked by epiCradle policy"),
        ));
    }
    if !target_file.is_file() {
        return Err((400, format!("`{clean_rel}` is not a regular file")));
    }

    // Read at most the preview size so a multi-gigabyte file cannot exhaust memory.
    let file = fs::File::open(&target_file).map_err(|e| (500, format!("read failed: {e}")))?;
    let total = file
        .metadata()
        .map_err(|e| (500, format!("read failed: {e}")))?
        .len() as usize;
    let mut bytes = Vec::with_capacity(total.min(MAX_FILE_READ_BYTES));
    std::io::Read::read_to_end(
        &mut std::io::Read::take(file, MAX_FILE_READ_BYTES as u64),
        &mut bytes,
    )
    .map_err(|e| (500, format!("read failed: {e}")))?;
    let truncated = total > bytes.len();
    let slice = &bytes[..];
    // A preview cut mid-character is still text; only an invalid sequence marks binary.
    let is_binary =
        slice.contains(&0) || std::str::from_utf8(slice).is_err_and(|e| e.error_len().is_some());
    let content = if is_binary {
        format!("[Binary file: {total} bytes]")
    } else {
        String::from_utf8_lossy(slice).into_owned()
    };

    Ok(FileReadResult {
        path: clean_rel,
        content,
        truncated,
        is_binary,
        size_bytes: total,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roots(root: &Path, denied: &[&Path]) -> ProjectRoots {
        ProjectRoots {
            roots: vec![root.to_path_buf()],
            denied: denied.iter().map(|d| d.to_path_buf()).collect(),
        }
    }

    #[test]
    fn home_credential_dirs_are_denied_but_other_dirs_are_allowed() {
        let home = tempfile::tempdir().unwrap();
        let home = fs::canonicalize(home.path()).unwrap();
        for d in [".ssh", "Library/Keychains", ".config/gcloud", "code/app"] {
            fs::create_dir_all(home.join(d)).unwrap();
        }
        let r = roots(
            &home,
            &[
                &home.join(".ssh"),
                &home.join("Library"),
                &home.join(".config"),
            ],
        );
        assert!(r.allows(&home.join("code/app")));
        assert!(!r.allows(&home.join(".ssh")));
        assert!(!r.allows(&home.join("Library/Keychains")));
        assert!(!r.allows(&home.join(".config/gcloud")));
        assert!(!r.allows(home.parent().unwrap()));
        assert!(r.resolve_allowed(&home.join("code/app")).is_ok());
        assert!(r.resolve_allowed(&home.join(".ssh/new")).is_err());
        assert!(r.resolve_allowed(&home.join("code/../.ssh")).is_err());
    }

    #[test]
    fn a_root_configured_inside_a_denied_dir_is_honored() {
        let home = tempfile::tempdir().unwrap();
        let home = fs::canonicalize(home.path()).unwrap();
        let inner = home.join(".config/mine");
        fs::create_dir_all(&inner).unwrap();
        let r = roots(&inner, &[&home.join(".config")]);
        assert!(r.allows(&inner.join("sub")));
        assert!(!r.allows(&home.join(".config/gcloud")));
    }
}
