//! Persistent Crewmate actors, provenance-tiered memory facts, proof-carrying CAS artifacts,
//! and cross-surface interactive action cards.

use std::collections::BTreeMap;
use std::path::PathBuf;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ids::{ArtifactId, BlobHash, CardId, CrewmateId, MemoryFactId, SessionId};
use crate::message::TrustLevel;
use crate::mission::ScheduleSpec;

/// Validates a Crewmate or Artifact slug: 1..=64 ASCII chars, starting with `[a-z0-9]`,
/// and containing only `[a-z0-9_-]`.
pub fn validate_slug(slug: &str) -> Result<(), String> {
    if slug.is_empty() || slug.len() > 64 {
        return Err(format!("slug `{slug}` must be between 1 and 64 characters"));
    }
    let mut bytes = slug.bytes();
    let Some(first) = bytes.next() else {
        return Err("slug cannot be empty".into());
    };
    if !matches!(first, b'a'..=b'z' | b'0'..=b'9') {
        return Err(format!(
            "slug `{slug}` must start with lowercase ASCII letter or digit"
        ));
    }
    if !bytes.all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_')) {
        return Err(format!(
            "slug `{slug}` may only contain lowercase ASCII letters, digits, `-`, and `_`"
        ));
    }
    Ok(())
}

/// Operational lifecycle state of a [`CrewmateRecord`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CrewmateStatus {
    /// Active and accepting front-desk turns and scheduled work.
    Active,
    /// Temporarily paused from scheduled wakeups.
    Paused,
    /// Retired from active use while preserving historical records.
    Archived,
}

/// Declarative specification used to register a new Crewmate actor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrewmateSpec {
    /// Stable lowercase slug identifier (e.g., `"ci-steward"`).
    pub slug: String,
    /// Human-readable display name.
    pub display_name: String,
    /// Operational role description.
    pub role: String,
    /// Optional model override (defaults to kernel active model when omitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_override: Option<String>,
    /// Optional daily USD budget cap enforced by `BudgetLedger`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_budget_usd: Option<f64>,
    /// Optional compact `c1..c5` harness overlay prompt snippet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_overlay: Option<String>,
}

/// Persisted Crewmate actor record bound to a dedicated Front Desk session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrewmateRecord {
    /// Unique Crewmate ULID.
    pub id: CrewmateId,
    /// Unique lowercase slug.
    pub slug: String,
    /// Human-readable display name.
    pub display_name: String,
    /// Operational role description.
    pub role: String,
    /// Workspace root path.
    pub workspace: PathBuf,
    /// Persistent Front Desk conversation session owned by this Crewmate.
    pub front_desk_session_id: SessionId,
    /// Configured model identifier.
    pub model: String,
    /// Optional daily USD spend ceiling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_budget_usd: Option<f64>,
    /// Optional compact `c1..c5` harness overlay prompt injected into Front Desk turns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_overlay: Option<String>,
    /// Current lifecycle state.
    pub status: CrewmateStatus,
    /// Creation timestamp.
    pub created_at: Timestamp,
    /// Last update timestamp.
    pub updated_at: Timestamp,
}

/// Epistemic and Cedar-governed authority tier of a [`MemoryFact`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryTier {
    /// Unverified hypothesis or observation; permitted even in tainted sessions.
    ObservedHypothesis,
    /// Fact backed by deterministic verification or untainted observation.
    VerifiedFact,
    /// Standing behavioral directive; strictly forbidden without explicit human approval.
    PolicyDirective,
}

impl MemoryTier {
    /// Stable Cedar context string representation.
    #[must_use]
    pub const fn as_cedar_str(self) -> &'static str {
        match self {
            Self::ObservedHypothesis => "observed_hypothesis",
            Self::VerifiedFact => "verified_fact",
            Self::PolicyDirective => "policy_directive",
        }
    }
}

/// Lifecycle state of a [`MemoryFact`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryFactStatus {
    /// Current and eligible for retrieval.
    Active,
    /// Automatically flagged because one or more `linked_paths` changed or disappeared.
    Stale,
    /// Replaced by a newer fact revision.
    Superseded,
    /// Manually retired.
    Archived,
}

/// Provenance-tiered, code-aware persistent memory entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryFact {
    /// Unique fact identifier.
    pub id: MemoryFactId,
    /// Optional owning Crewmate (or `None` for workspace-shared memory).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crewmate_id: Option<CrewmateId>,
    /// Short structured topic/key.
    pub key: String,
    /// Concise memory body.
    pub content: String,
    /// Governance tier enforced by Cedar.
    pub tier: MemoryTier,
    /// Provenance trust level recorded at creation/promotion.
    pub trust: TrustLevel,
    /// Current lifecycle state.
    pub status: MemoryFactStatus,
    /// Originating session identifier, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_session_id: Option<SessionId>,
    /// Originating session event sequence number, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_seq: Option<u64>,
    /// Workspace-relative file paths monitored for automatic staleness invalidation.
    #[serde(default)]
    pub linked_paths: Vec<String>,
    /// Creation timestamp.
    pub created_at: Timestamp,
    /// Last modification timestamp.
    pub updated_at: Timestamp,
}

/// Category of a proof-carrying CAS [`ArtifactRecord`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    /// Unified patch or diff bundle.
    DiffBundle,
    /// Standalone or previewable web application bundle.
    WebApp,
    /// Structured markdown/text report or briefing.
    Report,
    /// Mermaid/SVG/visual diagram.
    Diagram,
    /// Performance or eval benchmark output.
    Benchmark,
    /// Signed/deterministic evaluation receipt.
    EvalReceipt,
    /// Portable session replay bundle.
    ReplayBundle,
    /// Arbitrary binary or raw blob artifact.
    Raw,
}

/// Cryptographic and telemetry provenance bound to an [`ArtifactRecord`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArtifactProvenance {
    /// Session that produced the artifact.
    pub session_id: SessionId,
    /// First event sequence covered by this artifact.
    pub seq_start: u64,
    /// Last event sequence covered by this artifact.
    pub seq_end: u64,
    /// Canonical `c1..c8` harness fingerprint active during generation.
    pub harness_fingerprint: BlobHash,
    /// Immutable KV-cache prefix hash active during generation, if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_prefix_hash: Option<BlobHash>,
    /// Model identifier that produced the artifact.
    pub model: String,
    /// Cumulative USD cost recorded in the producing session up to creation.
    pub cost_usd: f64,
    /// BLAKE3 digest over policy audit entries in the session, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_audit_digest: Option<BlobHash>,
    /// Whether the producing session carried untrusted external taint.
    pub tainted: bool,
}

/// Versioned, content-addressed deliverable stored in BLAKE3 CAS and indexed in SQLite.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArtifactRecord {
    /// Unique artifact identifier.
    pub id: ArtifactId,
    /// Stable lowercase slug (shared across versions `v1`, `v2`, ...).
    pub slug: String,
    /// Monotonic 1-based version within `slug`.
    pub version: u32,
    /// Human-readable artifact title.
    pub title: String,
    /// Artifact category.
    pub kind: ArtifactKind,
    /// MIME media type (e.g., `"text/markdown"`, `"text/html"`, `"application/json"`).
    pub media_type: String,
    /// BLAKE3 content hash stored in `CasStore`.
    pub blob_hash: BlobHash,
    /// Exact byte length of the stored payload.
    pub size_bytes: u64,
    /// Optional owning Crewmate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crewmate_id: Option<CrewmateId>,
    /// Cryptographic provenance binding this artifact to its producing event stream.
    pub provenance: ArtifactProvenance,
    /// Creation timestamp.
    pub created_at: Timestamp,
}

/// Semantic kind of an interactive [`ActionCard`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionCardKind {
    /// Tool or capability approval gate.
    Approval,
    /// Operator design or branching choice.
    Decision,
    /// Proposed execution plan or spec change.
    PlanProposal,
    /// Request to promote an observed/verified memory fact to a higher tier.
    MemoryPromotion,
    /// Request to promote a crystallized/evolved skill after eval gates.
    SkillPromotion,
    /// Mission or task blocker requiring intervention.
    Blocker,
    /// Artifact deployment plan awaiting confirmation.
    DeployPlan,
    /// Consolidated signal-only digest or morning briefing.
    Briefing,
}

/// Resolution state of an [`ActionCard`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionCardStatus {
    /// Awaiting operator action.
    Pending,
    /// Completed with an explicit choice.
    Resolved,
    /// Dismissed without executing a positive action.
    Dismissed,
    /// Timed out or superseded.
    Expired,
}

/// Signal priority determining where and how an event or card notifies the operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionLevel {
    /// Audit log only; never interrupts.
    Silent,
    /// Batched into periodic briefings.
    Digest,
    /// Surfaced in the Inbox awaiting operator decision.
    ActionRequired,
    /// Immediate notification across active channels.
    Urgent,
}

/// Selectable button/choice attached to an [`ActionCard`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardActionOption {
    /// Machine-readable choice identifier (e.g., `"approve"`, `"reject"`).
    pub id: String,
    /// Human-readable button label.
    pub label: String,
    /// Visual style hint (e.g., `"primary"`, `"danger"`, `"secondary"`).
    pub style: String,
}

/// Cross-surface interactive card rendered identically across TUI, Web, ACP, and chat channels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionCard {
    /// Unique card identifier.
    pub id: CardId,
    /// Associated session identifier.
    pub session_id: SessionId,
    /// Optional originating Crewmate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crewmate_id: Option<CrewmateId>,
    /// Card category.
    pub kind: ActionCardKind,
    /// Signal priority level.
    pub attention: AttentionLevel,
    /// Current resolution state.
    pub status: ActionCardStatus,
    /// Short card headline.
    pub title: String,
    /// Concise human-readable summary.
    pub summary: String,
    /// Typed structured payload specific to `kind`.
    pub payload_json: Value,
    /// Interactive choices offered to the operator.
    #[serde(default)]
    pub options: Vec<CardActionOption>,
    /// Selected option `id` once resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_choice: Option<String>,
    /// Principal identifier that resolved the card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_by: Option<String>,
    /// Optional operator note attached at resolution time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_note: Option<String>,
    /// Creation timestamp.
    pub created_at: Timestamp,
    /// Resolution timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<Timestamp>,
}

/// Upfront capability and authorization summary declared by a `EpiCradlePackManifest`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackPermissionManifest {
    /// Workspace-relative paths the pack intends to read.
    #[serde(default)]
    pub read_paths: Vec<String>,
    /// Workspace-relative paths the pack intends to mutate.
    #[serde(default)]
    pub write_paths: Vec<String>,
    /// Whether the pack invokes sandboxed shell commands.
    pub allow_shell: bool,
    /// Whether the pack requests outbound network access.
    pub allow_network: bool,
    /// Optional daily USD spend cap declared for the pack's Crewmate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_daily_budget_usd: Option<f64>,
    /// Persistent memory tiers the pack expects to read/write.
    #[serde(default)]
    pub requested_memory_tiers: Vec<MemoryTier>,
}

/// Declarative, capability-manifested bundle unifying a Crewmate, `c6` skills,
/// 2-tier schedules, and upfront Cedar permissions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EpiCradlePackManifest {
    /// Unique lowercase pack slug (e.g., `"ci-healer"`).
    pub slug: String,
    /// Semantic version string.
    pub version: String,
    /// Human-readable display name.
    pub name: String,
    /// Concise summary of what the pack owns.
    pub description: String,
    /// Crewmate actor specification provisioned by this pack.
    pub crewmate: CrewmateSpec,
    /// Map of `<skill_slug>` -> complete `SKILL.md` contents (`c6`).
    #[serde(default)]
    pub skills: BTreeMap<String, String>,
    /// 2-tier zero-token schedules or webhooks provisioned by this pack.
    #[serde(default)]
    pub schedules: Vec<ScheduleSpec>,
    /// Upfront permission manifest surfaced by `epicradle pack inspect`.
    pub permissions: PackPermissionManifest,
}

/// Static pre-flight validation and KV-cache budget report produced by `inspect_pack`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackInspectionReport {
    /// Pack slug.
    pub slug: String,
    /// `true` when slugs, `validate_tree()`, budget caps, and KV-cache invariance all pass.
    pub valid: bool,
    /// Additional always-on characters added by auto-triggered skill links.
    pub always_on_delta_chars: usize,
    /// Resulting percentage of the always-on character budget.
    pub always_on_budget_pct: f64,
    /// `true` when `cached_prefix_hash` stays invariant across dynamic turn chunks.
    pub kv_cache_invariant: bool,
    /// Diagnostic errors or warnings discovered during pre-flight validation.
    #[serde(default)]
    pub issues: Vec<String>,
    /// Copy of the upfront permission manifest for operator review.
    pub permissions: PackPermissionManifest,
}

/// Outcome returned after installing a validated [`EpiCradlePackManifest`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackInstallResult {
    /// Installed pack slug.
    pub slug: String,
    /// Provisioned or existing [`CrewmateRecord`].
    pub crewmate: CrewmateRecord,
    /// Skill slugs written into `.epicradle/skills/<slug>/SKILL.md`.
    #[serde(default)]
    pub installed_skills: Vec<String>,
    /// Schedule slugs registered in SQLite.
    #[serde(default)]
    pub registered_schedules: Vec<String>,
    /// Pre-flight inspection report that authorized installation.
    pub inspection: PackInspectionReport,
}
