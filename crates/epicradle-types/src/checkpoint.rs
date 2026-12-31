//! Workspace time-travel checkpoints, coupled rewind previews, and live turn metering.

use std::path::PathBuf;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::ids::{BlobHash, TurnId};

/// Backing storage mechanism for a captured [`WorkspaceCheckpointSummary`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CheckpointKind {
    /// Shadow-index `git write-tree` object (plus optional pinned `refs/epicradle/checkpoints/<id>`).
    GitTree {
        tree_oid: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base_head: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ref_name: Option<String>,
    },
    /// Content-addressed JSON file manifest stored in `CasStore` for non-git directories.
    CasManifest {
        manifest_hash: BlobHash,
        file_count: usize,
        /// Files the capture could not store (too large, or a name that is not valid UTF-8),
        /// each with its reason. A rewind leaves these files as they are. Long lists are cut and
        /// end with a count of the rest.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        skipped: Vec<String>,
    },
}

/// Summary of an immutable workspace state checkpoint captured in SQLite session history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceCheckpointSummary {
    /// Unique checkpoint identifier (ULID or slug).
    pub checkpoint_id: String,
    /// Sequence number of the `WorkspaceCheckpoint` event in the session.
    pub seq: u64,
    /// Turn that triggered the checkpoint.
    pub turn_id: TurnId,
    /// Lifecycle label (e.g. `"pre-turn"`, `"pre-rewind-safety"`, `"fork-base"`).
    pub label: String,
    /// Underlying storage representation.
    pub kind: CheckpointKind,
    /// Timestamp captured.
    pub timestamp: Timestamp,
}

/// Preview of code changes that would be reverted if rewinding to `target_seq`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointDiffPreview {
    /// Selected checkpoint ID when a full workspace checkpoint exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_id: Option<String>,
    /// Target sequence number being rewound to.
    pub target_seq: u64,
    /// Whether the workspace differs from the checkpoint (or snapshots exist to undo).
    pub has_changes: bool,
    /// Sorted list of workspace-relative paths that differ.
    pub changed_files: Vec<String>,
    /// Short human-readable summary (`"3 files changed, +12/-4"`).
    pub summary: String,
    /// Redacted unified diff preview (clipped for UI rendering).
    pub diff_preview: String,
}

/// Result of executing a workspace rollback or safety-checkpoint restore.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RewindReport {
    /// New conversation branch when the workspace was left untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_session_id: Option<crate::SessionId>,
    /// Target checkpoint ID restored (if a workspace checkpoint was used).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_id: Option<String>,
    /// Sequence number rewound to.
    pub target_seq: u64,
    /// Automatic pre-rewind safety checkpoint ID captured before mutating disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safety_checkpoint_id: Option<String>,
    /// Paths restored or removed during rollback.
    pub restored_files: Vec<String>,
    /// Human-readable summary of the rollback outcome.
    pub diff_summary: String,
}

/// Specification for one branch in a `Fork k Approaches from Checkpoint` operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkApproachSpec {
    /// Short label for this approach (e.g., `"Approach A: RwLock"`).
    pub label: String,
    /// Self-contained prompt / instructions for the isolated worker.
    pub prompt: String,
    /// Optional model override for this approach.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// Live FreeHand-inspired telemetry meter for a session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionMeter {
    /// Estimated tokens currently in the projected prompt context.
    pub est_context_tokens: u64,
    /// Effective model context window size.
    pub context_window: u64,
    /// Context occupancy percentage in `[0.0, 100.0+]`.
    pub context_pct: f64,
    /// Cumulative USD spent in this session.
    pub spent_usd: f64,
    /// Hard USD budget ceiling configured for the session, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_budget_usd: Option<f64>,
    /// Completed turns in the session.
    pub turns: u32,
    /// Hard turn limit configured for the session, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<u32>,
    /// Configured cumulative output token ceiling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    /// Elapsed wall time in milliseconds for active/latest turn.
    pub elapsed_ms: u64,
    /// Most recent workspace checkpoint ID in this session, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_checkpoint_id: Option<String>,
    /// Persistent worktree path when running inside a `ManagedWorktree`, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<PathBuf>,
}
