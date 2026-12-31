//! Persistent cross-project Kanban + Task DAG board and peer-to-peer Bot swarm mailbox (`~/.epicradle/board.json`).

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::{AgentClass, SessionId};

const fn default_auto_drive() -> bool {
    true
}

const fn default_max_parallel() -> usize {
    4
}

/// Diagnostic error prefix used when a task is blocked due to an epic USD budget cap.
pub const EPIC_BUDGET_EXCEEDED_PREFIX: &str = "Epic USD budget exceeded";

/// Kanban column / lifecycle state for a [`BoardTask`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoardColumn {
    /// Waiting on upstream DAG dependencies or initial scheduling.
    Backlog,
    /// All upstream dependencies are [`BoardColumn::Done`]; eligible for parallel execution.
    Ready,
    /// Currently claimed and executing in a worker session or convergence turn.
    InProgress,
    /// Worker completed and waiting on Orchestrator/Reviewer verification before `Done`.
    InReview,
    /// Verified complete; downstream dependent tasks may unblock.
    Done,
    /// Blocked because at least one upstream dependency is [`BoardColumn::Failed`] or [`BoardColumn::Blocked`].
    Blocked,
    /// Execution failed and requires triage, rework, or retry.
    Failed,
}

impl BoardColumn {
    /// Canonical lowercase `snake_case` label matching serialization.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Backlog => "backlog",
            Self::Ready => "ready",
            Self::InProgress => "in_progress",
            Self::InReview => "in_review",
            Self::Done => "done",
            Self::Blocked => "blocked",
            Self::Failed => "failed",
        }
    }
}

impl FromStr for BoardColumn {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "backlog" => Ok(Self::Backlog),
            "ready" | "todo" => Ok(Self::Ready),
            "in_progress" | "inprogress" | "running" | "working" => Ok(Self::InProgress),
            "in_review" | "inreview" | "review" => Ok(Self::InReview),
            "done" | "completed" | "complete" => Ok(Self::Done),
            "blocked" => Ok(Self::Blocked),
            "failed" | "error" => Ok(Self::Failed),
            other => Err(format!(
                "invalid board column `{other}` (expected backlog, ready, in_progress, in_review, done, blocked, failed)"
            )),
        }
    }
}

/// A unit of work inside the shared cross-project Kanban + Task DAG board.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoardTask {
    /// Unique task identifier within the board (slug or ULID).
    pub id: String,
    /// Optional initiative/epic grouping identifier linking related tasks in one swarm run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epic_id: Option<String>,
    /// Concise task title.
    pub title: String,
    /// Self-contained specification and implementation instructions.
    pub description: String,
    /// Concrete verification checks required before closing this task.
    #[serde(default)]
    pub acceptance_criteria: Vec<String>,
    /// Target workspace project identifier (empty for cross-project Bot synthesis/convergence tasks).
    #[serde(default)]
    pub project_id: String,
    /// Target workspace project display name.
    #[serde(default)]
    pub project_name: String,
    /// Owning Global Bot slug (e.g., `"lead"`, `"cto"`, `"cmo"`).
    pub owner_bot: String,
    /// Optional independent peer Bot designated to review completion (`review_required` gate).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer_bot: Option<String>,
    /// Execution model class (`orchestrator` for convergence/synthesis, `coder` / `lite` / `reviewer` for workers).
    pub agent_class: AgentClass,
    /// Current Kanban column state.
    pub column: BoardColumn,
    /// Upstream [`BoardTask::id`] dependencies that must reach [`BoardColumn::Done`] first.
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// When `true`, worker completion moves to [`BoardColumn::InReview`] and wakes the owning Bot instead of auto-closing.
    #[serde(default)]
    pub review_required: bool,
    /// Advisory flag indicating whether isolated git worktree execution is preferred when running in parallel.
    #[serde(default)]
    pub use_worktree: bool,
    /// Associated project worker session once claimed/dispatched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_session_id: Option<SessionId>,
    /// Concise outcome summary captured on completion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_summary: Option<String>,
    /// Bounded redacted unified diff preview captured when executed inside an isolated worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_preview: Option<String>,
    /// CAS SHA-256/BLAKE3 blob hash storing the full unclipped unified worktree patch for clean landing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch_blob_hash: Option<String>,
    /// Whether the CAS worktree patch has been cleanly landed into the workspace.
    #[serde(default)]
    pub patch_applied: bool,
    /// Failure diagnostic when [`BoardColumn::Failed`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Persistent `ManagedWorktree` checkout path reused across rework turns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<PathBuf>,
    /// Optional checkpoint ID that seeded this task's worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_checkpoint_id: Option<String>,
    /// Optional git tree OID that seeded this task's worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_tree_oid: Option<String>,
    /// Optional per-task hard USD ceiling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_budget_usd: Option<f64>,
    /// Cumulative USD spent by worker/rework sessions for this task.
    #[serde(default)]
    pub spent_usd: f64,
    /// Creation timestamp.
    pub created_at: Timestamp,
    /// Last modification timestamp.
    pub updated_at: Timestamp,
    /// Completion timestamp once [`BoardColumn::Done`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<Timestamp>,
}

impl BoardTask {
    /// Returns `true` when this task is currently blocked by an epic USD budget ceiling rather than DAG failure.
    #[must_use]
    pub fn is_budget_blocked(&self) -> bool {
        self.error
            .as_deref()
            .is_some_and(|e| e.starts_with(EPIC_BUDGET_EXCEEDED_PREFIX))
    }
}

/// Structured peer-to-peer message exchanged between Global Bots in the swarm mailbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotMessage {
    /// Unique message identifier (ULID).
    pub id: String,
    /// Sender Bot slug (or `"operator"` when sent from Web UI).
    pub from_bot: String,
    /// Recipient Bot slug or `"all"` for swarm-wide broadcast.
    pub to_bot: String,
    /// Message category (`"handoff"`, `"question"`, `"review_request"`, `"decision"`, `"broadcast"`).
    pub kind: String,
    /// Concise message subject.
    pub subject: String,
    /// Structured message body.
    pub body: String,
    /// Optional linked [`BoardTask::id`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub related_task_id: Option<String>,
    /// Swarm wakeup hop counter used for loop prevention.
    #[serde(default)]
    pub hop_count: u8,
    /// Timestamp emitted.
    pub created_at: Timestamp,
    /// Whether the recipient has read/acknowledged this message.
    #[serde(default)]
    pub read: bool,
}

/// Persistent cross-project Kanban + Task DAG board & Bot mailbox (`~/.epicradle/board.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskBoardStore {
    /// Automatically dispatch newly unblocked [`BoardColumn::Ready`] tasks up to concurrency bounds.
    #[serde(default = "default_auto_drive")]
    pub auto_drive: bool,
    /// Maximum concurrent [`BoardColumn::InProgress`] worker tasks allowed across the board (`1..=16`).
    #[serde(default = "default_max_parallel")]
    pub max_parallel_workers: usize,
    /// Hard USD caps per epic ID (`epic_id -> max_usd`).
    #[serde(default)]
    pub epic_budgets: BTreeMap<String, f64>,
    /// Ordered Kanban / DAG task nodes.
    #[serde(default)]
    pub tasks: Vec<BoardTask>,
    /// Retained peer-to-peer Bot mailbox history.
    #[serde(default)]
    pub messages: Vec<BotMessage>,
}

impl Default for TaskBoardStore {
    fn default() -> Self {
        Self {
            auto_drive: default_auto_drive(),
            max_parallel_workers: default_max_parallel(),
            epic_budgets: BTreeMap::new(),
            tasks: Vec::new(),
            messages: Vec::new(),
        }
    }
}

impl TaskBoardStore {
    /// Returns the persistent board file path inside `home_dir` (`~/.epicradle/board.json`).
    #[must_use]
    pub fn path(home_dir: &Path) -> PathBuf {
        home_dir.join("board.json")
    }

    /// Loads `board.json` from `path`, returning defaults when absent.
    pub fn load_file(path: &Path) -> Result<Self, String> {
        match fs::read(path) {
            Ok(bytes) => {
                let mut store: Self = serde_json::from_slice(&bytes)
                    .map_err(|e| format!("parse board store {}: {e}", path.display()))?;
                store.max_parallel_workers = store.max_parallel_workers.clamp(1, 16);
                Ok(store)
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(format!("read board store {}: {err}", path.display())),
        }
    }

    /// Atomically writes `board.json` to `path` via temp file + rename.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)
                .map_err(|e| format!("create board dir {}: {e}", parent.display()))?;
        }
        let body =
            serde_json::to_vec_pretty(self).map_err(|e| format!("serialize board store: {e}"))?;
        crate::config::write_file_atomic(path, &body, 0o600)
            .map_err(|e| format!("write board store {}: {e}", path.display()))
    }

    /// Validates unique task IDs, known dependency references, and strict DAG acyclicity (Kahn's algorithm).
    pub fn validate_dag(&self) -> Result<(), String> {
        let mut by_id: HashMap<&str, usize> = HashMap::with_capacity(self.tasks.len());
        for (idx, task) in self.tasks.iter().enumerate() {
            if task.id.trim().is_empty() {
                return Err("board task id must not be empty".to_owned());
            }
            if by_id.insert(task.id.as_str(), idx).is_some() {
                return Err(format!("duplicate board task id `{}`", task.id));
            }
        }

        let mut indegree = vec![0usize; self.tasks.len()];
        let mut outgoing: Vec<Vec<usize>> = vec![Vec::new(); self.tasks.len()];

        for (idx, task) in self.tasks.iter().enumerate() {
            let mut seen_deps: HashSet<&str> = HashSet::new();
            for dep in &task.depends_on {
                let Some(&dep_idx) = by_id.get(dep.as_str()) else {
                    return Err(format!(
                        "board task `{}` references unknown dependency `{dep}`",
                        task.id
                    ));
                };
                if dep_idx == idx {
                    return Err(format!(
                        "cycle detected: board task `{}` depends on itself",
                        task.id
                    ));
                }
                if seen_deps.insert(dep.as_str()) {
                    outgoing[dep_idx].push(idx);
                    indegree[idx] += 1;
                }
            }
        }

        let mut queue: VecDeque<usize> = indegree
            .iter()
            .enumerate()
            .filter_map(|(idx, &deg)| (deg == 0).then_some(idx))
            .collect();
        let mut visited = 0usize;

        while let Some(cur) = queue.pop_front() {
            visited += 1;
            for &next in &outgoing[cur] {
                indegree[next] -= 1;
                if indegree[next] == 0 {
                    queue.push_back(next);
                }
            }
        }

        if visited == self.tasks.len() {
            Ok(())
        } else {
            Err("cycle detected in Kanban task dependency graph".to_owned())
        }
    }

    /// Reconciles Kanban columns against upstream dependency states:
    /// 1. Clears `Blocked` tasks whose dependencies have recovered (`!Failed && !Blocked`).
    /// 2. Promotes `Backlog` tasks to `Ready` when all `depends_on` tasks are `Done`.
    /// 3. Propagates `Blocked` iteratively to `Backlog`/`Ready` tasks depending on `Failed`/`Blocked` tasks.
    ///
    /// Returns IDs of tasks newly promoted into [`BoardColumn::Ready`].
    pub fn reconcile_dag(&mut self) -> Vec<String> {
        let now = Timestamp::now();
        let mut newly_ready = Vec::new();

        // Phase 1: Unblock tasks whose upstream blockers recovered (e.g., via retry).
        loop {
            let halted_ids: HashSet<String> = self
                .tasks
                .iter()
                .filter(|t| matches!(t.column, BoardColumn::Failed | BoardColumn::Blocked))
                .map(|t| t.id.clone())
                .collect();

            let mut recovered_any = false;
            for task in &mut self.tasks {
                if task.column == BoardColumn::Blocked
                    && !task.depends_on.is_empty()
                    && !task.is_budget_blocked()
                    && !task.depends_on.iter().any(|d| halted_ids.contains(d))
                {
                    task.column = BoardColumn::Backlog;
                    task.updated_at = now;
                    recovered_any = true;
                }
            }
            if !recovered_any {
                break;
            }
        }

        // Phase 2: Snapshot Done and Halted IDs for promotion & blocking passes.
        let done_ids: HashSet<String> = self
            .tasks
            .iter()
            .filter(|t| t.column == BoardColumn::Done)
            .map(|t| t.id.clone())
            .collect();

        for task in &mut self.tasks {
            if task.column == BoardColumn::Backlog
                && task.depends_on.iter().all(|d| done_ids.contains(d))
            {
                task.column = BoardColumn::Ready;
                task.updated_at = now;
                newly_ready.push(task.id.clone());
            }
        }

        // Phase 3: Propagate Blocked downstream from any Failed or Blocked task.
        loop {
            let halted_ids: HashSet<String> = self
                .tasks
                .iter()
                .filter(|t| matches!(t.column, BoardColumn::Failed | BoardColumn::Blocked))
                .map(|t| t.id.clone())
                .collect();

            let mut blocked_any = false;
            for task in &mut self.tasks {
                if matches!(task.column, BoardColumn::Backlog | BoardColumn::Ready)
                    && task.depends_on.iter().any(|d| halted_ids.contains(d))
                {
                    if task.column == BoardColumn::Ready {
                        newly_ready.retain(|id| id != &task.id);
                    }
                    task.column = BoardColumn::Blocked;
                    task.updated_at = now;
                    blocked_any = true;
                }
            }
            if !blocked_any {
                break;
            }
        }

        newly_ready
    }

    /// Formats completed upstream dependency outputs for fan-in injection into `task_id`.
    #[must_use]
    pub fn upstream_context_for(&self, task_id: &str) -> String {
        let Some(target) = self.tasks.iter().find(|t| t.id == task_id) else {
            return String::new();
        };
        if target.depends_on.is_empty() {
            return String::new();
        }
        let by_id: HashMap<&str, &BoardTask> =
            self.tasks.iter().map(|t| (t.id.as_str(), t)).collect();
        let mut out = String::new();
        for dep_id in &target.depends_on {
            if let Some(up) = by_id.get(dep_id.as_str()) {
                let summary = up
                    .result_summary
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("(completed with no summary)");
                if !out.is_empty() {
                    out.push_str("\n\n");
                }
                let proj = if up.project_name.trim().is_empty() {
                    "cross-project"
                } else {
                    up.project_name.as_str()
                };
                let _ = write!(
                    out,
                    "[{} | {} | @{} | {}] {}",
                    up.id, up.title, up.owner_bot, proj, summary
                );
            }
        }
        out
    }

    /// Counts tasks per [`BoardColumn`] key (`backlog`, `ready`, `in_progress`, etc.).
    #[must_use]
    pub fn summary_counts(&self) -> BTreeMap<String, usize> {
        let mut counts = BTreeMap::new();
        for col in [
            BoardColumn::Backlog,
            BoardColumn::Ready,
            BoardColumn::InProgress,
            BoardColumn::InReview,
            BoardColumn::Done,
            BoardColumn::Blocked,
            BoardColumn::Failed,
        ] {
            counts.insert(col.as_str().to_owned(), 0usize);
        }
        for task in &self.tasks {
            *counts.entry(task.column.as_str().to_owned()).or_insert(0) += 1;
        }
        counts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_task(id: &str, deps: &[&str], col: BoardColumn) -> BoardTask {
        let now = Timestamp::now();
        BoardTask {
            id: id.to_owned(),
            epic_id: Some("epic-1".to_owned()),
            title: format!("Task {id}"),
            description: format!("Execute {id}"),
            acceptance_criteria: vec!["Tests pass".to_owned()],
            project_id: "proj-1".to_owned(),
            project_name: "alpha".to_owned(),
            owner_bot: "cto".to_owned(),
            reviewer_bot: None,
            agent_class: AgentClass::Coder,
            column: col,
            depends_on: deps.iter().map(|d| (*d).to_owned()).collect(),
            review_required: false,
            use_worktree: false,
            worker_session_id: None,
            result_summary: None,
            diff_preview: None,
            patch_blob_hash: None,
            patch_applied: false,
            error: None,
            worktree_path: None,
            base_checkpoint_id: None,
            base_tree_oid: None,
            max_budget_usd: None,
            spent_usd: 0.0,
            created_at: now,
            updated_at: now,
            completed_at: None,
        }
    }

    #[test]
    fn dag_validation_rejects_cycles_self_loops_and_unknown_deps() {
        let mut self_loop = TaskBoardStore::default();
        self_loop
            .tasks
            .push(mk_task("a", &["a"], BoardColumn::Backlog));
        assert!(
            self_loop
                .validate_dag()
                .unwrap_err()
                .contains("depends on itself")
        );

        let mut cycle = TaskBoardStore::default();
        cycle.tasks.push(mk_task("a", &["b"], BoardColumn::Backlog));
        cycle.tasks.push(mk_task("b", &["a"], BoardColumn::Backlog));
        assert!(cycle.validate_dag().unwrap_err().contains("cycle detected"));

        let mut unknown = TaskBoardStore::default();
        unknown
            .tasks
            .push(mk_task("a", &["missing"], BoardColumn::Backlog));
        assert!(
            unknown
                .validate_dag()
                .unwrap_err()
                .contains("unknown dependency")
        );
    }

    #[test]
    fn reconciliation_promotes_converges_blocks_and_unblocks_on_retry() {
        let mut board = TaskBoardStore::default();
        let mut a = mk_task("a", &[], BoardColumn::Done);
        a.result_summary = Some("Schema migrated".to_owned());
        let b = mk_task("b", &[], BoardColumn::InProgress);
        let c = mk_task("c", &["a", "b"], BoardColumn::Backlog);
        let d = mk_task("d", &["c"], BoardColumn::Backlog);
        board.tasks = vec![a, b, c, d];

        board.validate_dag().expect("diamond DAG valid");
        let promoted = board.reconcile_dag();
        assert!(promoted.is_empty(), "c must wait until b finishes");

        // Fail b -> c and d both cascade to Blocked.
        board.tasks[1].column = BoardColumn::Failed;
        board.reconcile_dag();
        assert_eq!(board.tasks[2].column, BoardColumn::Blocked);
        assert_eq!(board.tasks[3].column, BoardColumn::Blocked);

        // Retry b -> Complete b -> c promotes to Ready, d returns to Backlog.
        board.tasks[1].column = BoardColumn::Done;
        board.tasks[1].result_summary = Some("API updated".to_owned());
        let promoted_after = board.reconcile_dag();
        assert_eq!(promoted_after, vec!["c".to_owned()]);
        assert_eq!(board.tasks[2].column, BoardColumn::Ready);
        assert_eq!(board.tasks[3].column, BoardColumn::Backlog);

        let fan_in = board.upstream_context_for("c");
        assert!(fan_in.contains("Schema migrated"));
        assert!(fan_in.contains("API updated"));
    }

    #[test]
    fn board_store_persists_atomically_to_disk() {
        let dir =
            std::env::temp_dir().join(format!("epicradle-board-test-{}", ulid::Ulid::generate()));
        let path = TaskBoardStore::path(&dir);
        let mut store = TaskBoardStore::default();
        store.tasks.push(mk_task("t1", &[], BoardColumn::Ready));
        store.messages.push(BotMessage {
            id: ulid::Ulid::generate().to_string(),
            from_bot: "lead".to_owned(),
            to_bot: "cto".to_owned(),
            kind: "handoff".to_owned(),
            subject: "Schema contract".to_owned(),
            body: "Please implement backend changes".to_owned(),
            related_task_id: Some("t1".to_owned()),
            hop_count: 1,
            created_at: Timestamp::now(),
            read: false,
        });
        store.save(&path).expect("save board");
        let loaded = TaskBoardStore::load_file(&path).expect("load board");
        assert_eq!(loaded.tasks.len(), 1);
        assert_eq!(loaded.messages.len(), 1);
        assert_eq!(loaded.messages[0].subject, "Schema contract");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reconciliation_preserves_epic_budget_blocked_tasks_even_when_deps_done() {
        let mut board = TaskBoardStore::default();
        let a = mk_task("a", &[], BoardColumn::Done);
        let mut b = mk_task("b", &["a"], BoardColumn::Blocked);
        b.error = Some(format!("{EPIC_BUDGET_EXCEEDED_PREFIX} ($1.2000 >= $1.00)"));
        let c = mk_task("c", &["b"], BoardColumn::Backlog);
        board.tasks = vec![a, b, c];

        let promoted = board.reconcile_dag();
        assert!(
            promoted.is_empty(),
            "budget-blocked tasks must not promote: {promoted:?}"
        );
        assert_eq!(board.tasks[1].column, BoardColumn::Blocked);
        assert_eq!(board.tasks[2].column, BoardColumn::Blocked);
    }
}
