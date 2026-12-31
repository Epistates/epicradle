//! Durable Spec-DAG missions, 4-stage verification gate receipts, and 2-tier reactive
//! schedules / webhook triggers.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::crew::AttentionLevel;
use crate::ids::{
    ArtifactId, BlobHash, CrewmateId, MissionId, ScheduleId, SessionId, TriggerRunId,
};

/// Lifecycle state of a crash-resumable [`MissionRecord`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissionStatus {
    /// Initialized and awaiting execution.
    Pending,
    /// Currently executing DAG waves.
    Running,
    /// Paused awaiting human intervention or resume.
    Paused,
    /// All DAG nodes completed and passed the 4-stage verification gate.
    Completed,
    /// Halted because one or more nodes exhausted retries.
    Failed,
    /// Cancelled by operator or shutdown signal.
    Cancelled,
    /// Hidden from active lists until restored to Paused.
    Archived,
}

/// A single operator change to a saved mission. Node prompts and receipts stay intact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissionChange {
    /// Update the display title.
    Title(String),
    /// Update the goal description.
    Goal(String),
    /// Set the maximum number of concurrent nodes.
    Concurrency(usize),
    /// Set retries per failed node.
    Retries(u32),
    /// Remove from active lists without deleting checkpoints.
    Archive,
    /// Allow manual resumption.
    Restore,
}

/// One of the four sequential verification stages run after a mission node finishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OracleStage {
    /// Stage 1: Deterministic sandboxed command or harness validation check.
    DeterministicCheck,
    /// Stage 2: Structural `CodeIntel` repo-map & symbol sanity check.
    StructuralCodeIntel,
    /// Stage 3: `SecretRedactor` diff scan and Cedar policy audit check.
    SecurityPolicyAudit,
    /// Stage 4: Isolated `ReadOnlyPlan` adversarial diff review.
    AdversarialReview,
}

/// Outcome produced by one [`OracleStage`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OracleOutcome {
    /// Verification stage that produced this outcome.
    pub stage: OracleStage,
    /// Whether the stage succeeded.
    pub passed: bool,
    /// Elapsed wall-clock time in milliseconds.
    pub duration_ms: u64,
    /// Model identifier used (populated for `AdversarialReview`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Concise single-line verdict summary.
    pub summary: String,
    /// Optional structured diagnostic lines.
    #[serde(default)]
    pub details: Vec<String>,
}

/// Aggregated 4-stage verification gate receipt for a single node attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationReceipt {
    /// DAG node identifier.
    pub node_id: String,
    /// 1-based attempt number.
    pub attempt: u32,
    /// `true` when all executed oracle stages passed.
    pub passed: bool,
    /// Optional CAS digest of the node's captured unified patch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch_hash: Option<BlobHash>,
    /// Ordered outcomes for each verification stage.
    pub oracles: Vec<OracleOutcome>,
    /// UTC timestamp when verification finished.
    pub recorded_at: Timestamp,
}

/// Execution configuration attached to a [`MissionRecord`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MissionConfig {
    /// Maximum concurrent DAG nodes per wave.
    pub max_concurrency: usize,
    /// Isolate mutating node executions inside detached `git worktree` checkouts.
    pub isolated: bool,
    /// Maximum retry attempts per node after failure before escalating with a `Blocker` card.
    pub max_retries_per_node: u32,
    /// Optional deterministic shell verification command run in Stage 1 (`SandboxMode::WorkspaceWriteNoNet`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_command: Option<String>,
    /// Optional reviewer model label recorded during Stage 4 adversarial review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer_model: Option<String>,
    /// Whether to execute Stage 4 isolated `ReadOnlyPlan` adversarial diff review.
    pub enable_adversarial_review: bool,
    /// Optional USD budget ceiling for the mission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_usd: Option<f64>,
}

impl Default for MissionConfig {
    fn default() -> Self {
        Self {
            max_concurrency: 3,
            isolated: true,
            max_retries_per_node: 2,
            verify_command: None,
            reviewer_model: None,
            enable_adversarial_review: true,
            budget_usd: None,
        }
    }
}

/// Persisted crash-resumable Spec-DAG mission checkpointed in SQLite WAL.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MissionRecord {
    /// Unique mission identifier.
    pub id: MissionId,
    /// Stable lowercase slug.
    pub slug: String,
    /// Human-readable mission title.
    pub title: String,
    /// High-level engineering goal.
    pub goal: String,
    /// Owning session receiving checkpoint and verification events.
    pub session_id: SessionId,
    /// Optional owning Crewmate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crewmate_id: Option<CrewmateId>,
    /// Current lifecycle state.
    pub status: MissionStatus,
    /// Execution and verification configuration.
    pub config: MissionConfig,
    /// Serialized `SpecDag` snapshot reflecting node statuses and outputs.
    pub dag_json: Value,
    /// Accumulated 4-stage verification receipts across node attempts.
    #[serde(default)]
    pub verification_receipts: Vec<VerificationReceipt>,
    /// Published proof-carrying `EvalReceipt` artifact ID once completed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<ArtifactId>,
    /// Creation timestamp.
    pub created_at: Timestamp,
    /// Last checkpoint timestamp.
    pub updated_at: Timestamp,
}

/// Trigger mechanism driving a [`ScheduleRecord`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TriggerKind {
    /// 5-field POSIX cron expression evaluated in an IANA timezone.
    Cron { expr: String, timezone: String },
    /// Fixed-interval watcher polling every `interval_secs`.
    IntervalWatch { interval_secs: u64 },
    /// Inbound HTTP/CLI webhook source (never stores raw secret material).
    Webhook { source: String, has_secret: bool },
}

impl TriggerKind {
    /// Concise human-readable trigger summary.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Cron { expr, timezone } => format!("cron({expr} @ {timezone})"),
            Self::IntervalWatch { interval_secs } => format!("watch({interval_secs}s)"),
            Self::Webhook { source, has_secret } => {
                if *has_secret {
                    format!("webhook({source}, hmac)")
                } else {
                    format!("webhook({source})")
                }
            }
        }
    }
}

/// Operational state of a [`ScheduleRecord`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleStatus {
    /// Eligible for due evaluation and webhook dispatch.
    Active,
    /// Temporarily paused.
    Paused,
    /// Permanently disabled.
    Disabled,
}

/// Specification used to register a durable 2-tier schedule or webhook trigger.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduleSpec {
    /// Stable lowercase slug.
    pub slug: String,
    /// Human-readable schedule title.
    pub title: String,
    /// Cron, interval watcher, or webhook trigger configuration.
    pub trigger: TriggerKind,
    /// Optional owning Crewmate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crewmate_id: Option<CrewmateId>,
    /// Optional Tier-1 zero-token sandboxed predicate command (`exit 10` or unchanged stdout hash skips LLM).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub predicate_command: Option<String>,
    /// Prompt template handed to the LLM on fire (`{{delta}}` or `{{payload}}` substituted).
    pub prompt_template: String,
    /// Signal priority level for consolidated briefings/cards.
    pub attention: AttentionLevel,
    /// Optional per-trigger USD cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_budget_usd: Option<f64>,
    /// Whether firing taints the target session as `UntrustedExternal`.
    pub taint_on_fire: bool,
}

/// Persisted 2-tier reactive schedule / webhook registration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduleRecord {
    /// Unique schedule identifier.
    pub id: ScheduleId,
    /// Stable lowercase slug.
    pub slug: String,
    /// Human-readable title.
    pub title: String,
    /// Trigger configuration (secret redacted).
    pub trigger: TriggerKind,
    /// Optional owning Crewmate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crewmate_id: Option<CrewmateId>,
    /// Session receiving trigger events and LLM turns.
    pub session_id: SessionId,
    /// Optional Tier-1 deterministic predicate command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub predicate_command: Option<String>,
    /// Prompt template executed when Tier-1 detects material change or webhook fires.
    pub prompt_template: String,
    /// Signal attention level.
    pub attention: AttentionLevel,
    /// Optional per-run USD cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_budget_usd: Option<f64>,
    /// Whether firing taints the target session as `UntrustedExternal`.
    pub taint_on_fire: bool,
    /// Operational status.
    pub status: ScheduleStatus,
    /// Last Tier-1 deterministic stdout BLAKE3 hash used for zero-token change detection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_state_hash: Option<BlobHash>,
    /// Consecutive Tier-1 or execution failures driving exponential backoff.
    pub consecutive_failures: u32,
    /// Last timestamp when Tier-2 LLM execution fired.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_fired_at: Option<Timestamp>,
    /// Next scheduled UTC evaluation timestamp (for cron/interval triggers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run_at: Option<Timestamp>,
    /// Creation timestamp.
    pub created_at: Timestamp,
    /// Last update timestamp.
    pub updated_at: Timestamp,
}

/// Outcome of a single Tier-1/Tier-2 trigger evaluation or webhook delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerRunOutcome {
    /// Tier-1 predicate reported no material change (`0` LLM tokens spent).
    SkippedNoChange,
    /// Trigger fired and executed a Tier-2 LLM turn.
    Fired,
    /// Inbound webhook matched an existing `idempotency_key` (`0` LLM tokens spent).
    Deduplicated,
    /// Inbound webhook failed HMAC-SHA256 verification.
    DeniedInvalidSignature,
    /// Predicate or execution failed; exponential backoff applied.
    Failed,
}

/// Persisted audit record for a single schedule evaluation or webhook dispatch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriggerRunRecord {
    /// Unique run identifier.
    pub id: TriggerRunId,
    /// Parent schedule identifier.
    pub schedule_id: ScheduleId,
    /// Optional idempotency key (enforced unique per `schedule_id` in SQLite).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    /// Evaluation outcome.
    pub outcome: TriggerRunOutcome,
    /// Whether an LLM turn was invoked (`false` on skipped/deduped/denied runs).
    pub llm_invoked: bool,
    /// Whether the session carried `UntrustedExternal` taint.
    pub tainted: bool,
    /// Optional Tier-1 state hash observed during this run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_hash: Option<BlobHash>,
    /// Concise summary of the evaluation or failure.
    pub summary: String,
    /// Wall-clock duration in milliseconds.
    pub duration_ms: u64,
    /// Creation timestamp.
    pub created_at: Timestamp,
}
