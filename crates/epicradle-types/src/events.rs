//! Append-only event-sourced session log types.

use std::path::PathBuf;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::budget::{BudgetLimits, UsageMetrics};
use crate::channels::{ChannelKind, DeployTargetKind, DeploymentStatus};
use crate::checkpoint::CheckpointKind;
use crate::crew::{ActionCardKind, ArtifactKind, AttentionLevel, MemoryTier};
use crate::ids::{
    ArtifactId, BlobHash, CardId, CrewmateId, DeploymentId, EventId, MemoryFactId, MissionId,
    NodeId, ScheduleId, SessionId, ToolCallId, TriggerRunId, TurnId,
};
use crate::mesh::NodeStatus;
use crate::message::{ImageAttachment, Message, ToolCall, ToolOutput};
use crate::mission::{MissionStatus, TriggerRunOutcome};

/// Physical sibling checkout bound to a native write. Never itself a grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepositoryIdentity {
    /// Canonical absolute checkout directory.
    pub root: PathBuf,
    /// Filesystem device at authorization time.
    pub device: u64,
    /// Directory inode at authorization time.
    pub inode: u64,
}

/// Authorization verdict produced by the policy engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyEffect {
    /// Policy explicitly permits execution without prompting.
    Allow,
    /// No explicit permit matched and no explicit forbid matched; prompt operator.
    RequireApproval,
    /// Policy explicitly forbids execution (`forbid`).
    Deny,
}

/// Structured audit record emitted for every policy evaluation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyAuditEntry {
    /// Evaluated tool name.
    pub tool_name: String,
    /// Target path, command, or resource identifier.
    pub target: String,
    /// Resulting policy verdict.
    pub effect: PolicyEffect,
    /// IDs of Cedar policies that determined or contributed to the decision.
    pub matched_policies: Vec<String>,
    /// Human-readable explanation.
    pub reason: String,
    /// Evaluation wall time in microseconds.
    pub eval_micros: u64,
    /// Whether the session carried untrusted external taint during evaluation.
    pub tainted: bool,
    /// How a [`PolicyEffect::RequireApproval`] verdict ended, once it has. `None` for other
    /// verdicts, and while the question is still open. Set on the kernel's recent-decisions
    /// list; the stored `PolicyEvaluated` event keeps the verdict as it was given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled: Option<ApprovalSettlement>,
}

/// How a request for approval was answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalSettlement {
    /// An approval given earlier (for the chat, or for good) covered it, so nobody was asked.
    Standing,
    /// The person was asked and allowed it.
    Approved,
    /// The person was asked and declined, or the turn ended first.
    Declined,
}

/// Risk classification surfaced on approval gates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskLevel {
    /// Read-only inspection.
    Low,
    /// Scoped workspace file mutation.
    Medium,
    /// Shell execution, network egress, or out-of-workspace mutation.
    High,
}

/// A folder outside the workspace that a tool call needs to reach.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FolderAccess {
    /// Absolute path of the folder.
    pub folder: String,
    /// Whether the call needs to change files there. A write grant also allows reading.
    pub write: bool,
}

/// Interactive or policy decision for a pending tool approval request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    /// Allow this single tool invocation.
    AllowOnce,
    /// Allow future safe invocations matching this command prefix for the remainder of the session/workspace.
    AllowPrefix,
    /// Allow matching mutating operations for the remainder of the session.
    AllowSession,
    /// Allow a folder outside the workspace in every chat on this workspace, and remember it.
    /// Only offered with a request for folder access. Anywhere else it counts as `AllowSession`.
    AllowAlways,
    /// Deny execution and feed the denial back to the model.
    Deny,
}

/// One choice offered with a question to the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionOption {
    /// Short text of the choice.
    pub label: String,
    /// One line that says what the choice means.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// How a question to the user ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionOutcome {
    /// The user answered.
    Answered,
    /// The user chose not to answer.
    Declined,
    /// No one was there to ask, so the model went on without an answer.
    Unavailable,
    /// The turn was cancelled while the question was open.
    Interrupted,
}

/// Where one checklist item stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChecklistStatus {
    /// Not started.
    Pending,
    /// Being worked on now. At most one item has this status.
    InProgress,
    /// Finished.
    Done,
}

/// One line of the model's checklist for a chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChecklistItem {
    /// What the item says.
    pub text: String,
    /// Where it stands.
    pub status: ChecklistStatus,
}

/// Reason a turn stopped executing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    /// Model completed its answer normally.
    Stop,
    /// Model requested tool calls and expects follow-up observations.
    ToolUse,
    /// Output token limit reached.
    MaxTokens,
    /// Session budget circuit breaker tripped.
    BudgetExceeded,
    /// Cancelled by operator or signal.
    Cancelled,
    /// Execution failed before a normal stop.
    Failed,
    /// Agent exhausted its tool-step allowance.
    StepLimit,
}

/// Why a turn was refused before it ran.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnRefusal {
    /// What refused the turn.
    pub kind: TurnRefusalKind,
    /// Short reason a person can read.
    pub reason: String,
    /// True when the prompt text is deliberately not stored. A hook can block a prompt because
    /// it holds a secret, so the text of a hook-blocked prompt is never written to the log.
    #[serde(default)]
    pub prompt_withheld: bool,
}

/// What refused a turn before it ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnRefusalKind {
    /// A budget or spending limit (session limits or a crewmate's daily cap).
    Budget,
    /// A `UserPromptSubmit` hook blocked the prompt.
    Hook,
    /// The session's model is not one its provider offers, and no one could be asked to choose
    /// another.
    Model,
}

/// Canonical event envelope stored in SQLite and broadcast to live clients.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventEnvelope {
    /// Monotonic 1-based sequence number within `session_id`.
    pub seq: u64,
    /// Globally unique event ULID.
    pub id: EventId,
    /// Owning session identifier.
    pub session_id: SessionId,
    /// Optional causal parent sequence number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_seq: Option<u64>,
    /// UTC timestamp when the event was committed.
    pub timestamp: Timestamp,
    /// Event payload variant.
    pub kind: EventKind,
}

/// Accounting details for providers with partial or estimated usage reports.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderUsage {
    pub input_reported: bool,
    pub output_reported: bool,
    pub estimated: bool,
    pub reasoning_tokens: Option<u64>,
    pub cache_write_5m_tokens: Option<u64>,
    pub cache_write_1h_tokens: Option<u64>,
    pub cost_microdollars: Option<u64>,
    pub resolved_model: Option<String>,
    pub resolved_endpoint: Option<String>,
    pub attempt_count: Option<u32>,
    /// The provider's id for this request, for a support ticket or a bill dispute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// A fallback model answered because the requested one refused.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub served_by_fallback: bool,
    /// Why generation stopped, as the provider explains it (a refusal's category, for example).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_details: Option<serde_json::Value>,
    /// What the provider changed or ignored in the request, in its own words.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Calls the provider ran for the model, by tool (`web_search`, `web_fetch`, ...).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub server_tool_calls: std::collections::BTreeMap<String, u64>,
    /// The capacity tier that served the call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<String>,
    /// The rate limit closest to running out, as the provider reported it with this response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit: Option<ProviderRateLimit>,
}

/// One rate-limit bucket (requests, tokens, ...) as a provider reported it on a response.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderRateLimit {
    /// Which bucket: `requests`, `tokens`, `input_tokens` or `output_tokens`.
    pub bucket: String,
    /// The most the key may use in a window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
    /// What is left of it now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<u64>,
    /// Milliseconds until it is full again, counted from the response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_in_ms: Option<u64>,
}

/// Display metadata for a task graph. Excludes prompts and worker outputs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmGraphNode {
    pub id: String,
    pub title: String,
    pub role: String,
    pub status: String,
    pub depends_on: Vec<String>,
}

/// Why the kernel added a [`EventKind::ModelInput`] message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelInputSource {
    /// Context built when a turn started: role guidance, memory facts, hook notes, skills.
    TurnContext,
    /// The meter line sent with one request.
    Meter,
    /// Text that people other than the operator can edit (workspace instruction files, stored
    /// memory facts), sent as a tool call and its result or as a user message.
    WorkspaceText,
    /// An instruction from the operator (role guidance, a worker limit, a team assignment), sent
    /// as a system message that stays in place.
    OperatorNote,
    /// A message the user typed while the turn was running, delivered before the next model
    /// request so it can steer the work in progress.
    QueuedUserMessage,
    /// What another session in the chat tree sent or did, delivered before the next model
    /// request: a peer message, or a note that someone else changed a file this session wrote.
    TeamUpdate,
}

/// Discriminated domain event payloads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventKind {
    /// Initial event recording session metadata and initial harness fingerprint.
    SessionCreated {
        workspace: PathBuf,
        harness_fingerprint: BlobHash,
        model: String,
    },
    /// Records that this session branched from an ancestor session at `from_seq`.
    SessionForked {
        from_session: SessionId,
        from_seq: u64,
    },
    /// User submitted a prompt starting a new turn.
    ///
    /// A turn refused before it ran (a budget limit, a blocking hook) also starts with this
    /// event, so every turn id has a start and a completion. `refused` is set for those. A
    /// refused turn never reaches the model and is never replayed as a user message.
    TurnStarted {
        turn_id: TurnId,
        user_prompt: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageAttachment>,
        /// Set when the turn was refused before it ran. `None` for a turn that ran.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refused: Option<TurnRefusal>,
    },
    /// Streaming token delta from the model (not persisted on every token in SQLite;
    /// streamed live on the event bus while finalized [`Self::AssistantMessage`] is persisted).
    AssistantDelta {
        turn_id: TurnId,
        text: String,
        thinking: bool,
    },
    /// Finalized assistant message plus provider token usage.
    AssistantMessage {
        turn_id: TurnId,
        message: Message,
        usage: UsageMetrics,
    },
    /// Model requested a tool execution.
    ToolCallRequested { turn_id: TurnId, call: ToolCall },
    /// Kernel paused waiting for operator approval.
    ApprovalRequested {
        turn_id: TurnId,
        call_id: ToolCallId,
        tool_name: String,
        reason: String,
        risk: RiskLevel,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        intent: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        suggested_prefix: Option<String>,
        /// Set when the request is for access to a folder outside the workspace.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        access: Option<FolderAccess>,
    },
    /// Operator or policy resolved an approval request.
    ApprovalResolved {
        turn_id: TurnId,
        call_id: ToolCallId,
        decision: ApprovalDecision,
        /// Why the user denied the call, in their own words. Set only on a denial where the
        /// user gave one, and the model reads it with the denial.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// The model asked the user a question and the turn is waiting for the answer.
    QuestionAsked {
        turn_id: TurnId,
        call_id: ToolCallId,
        question: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        options: Vec<QuestionOption>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        multi_select: bool,
        /// Name of the worker that asked, when it was not the chat itself.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        asker: Option<String>,
    },
    /// A question to the user ended. `answer` holds the user's words, with secrets removed, when
    /// `outcome` is [`QuestionOutcome::Answered`].
    QuestionResolved {
        turn_id: TurnId,
        call_id: ToolCallId,
        outcome: QuestionOutcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answer: Option<String>,
    },
    /// The model replaced its checklist for this chat. `items` is the whole list.
    ChecklistUpdated {
        turn_id: TurnId,
        items: Vec<ChecklistItem>,
    },
    /// Tool execution finished with output and elapsed wall time.
    ToolCallCompleted {
        turn_id: TurnId,
        call_id: ToolCallId,
        tool_name: String,
        output: ToolOutput,
        duration_ms: u64,
        /// The whole redacted output, kept in the blob store, when `output` holds only its
        /// start and end because it was too long to send to the model in full. `output` is
        /// exactly what the model sees, so a replay never depends on the model in use later.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        full_output: Option<BlobHash>,
    },
    /// Content-addressed pre/post file snapshot captured on workspace writes.
    FileSnapshot {
        turn_id: TurnId,
        /// Relative for the primary workspace; absolute for an identified sibling.
        path: String,
        /// Absent on primary and legacy snapshots, preserving their serialized bytes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repository: Option<RepositoryIdentity>,
        before: Option<BlobHash>,
        after: Option<BlobHash>,
    },
    /// Cedar authorization audit event recorded prior to tool dispatch.
    PolicyEvaluated {
        turn_id: TurnId,
        audit: PolicyAuditEntry,
    },
    /// Operator rewound a workspace file to a prior CAS snapshot (or removed a created file).
    FileRewound {
        path: String,
        restored_hash: Option<BlobHash>,
    },
    /// The dependency graph at launch, for session-scoped history and replay.
    SwarmGraphStarted {
        dag_id: String,
        title: String,
        nodes: Vec<SwarmGraphNode>,
    },
    /// Swarm Spec DAG node transitioned state during orchestrated execution.
    SwarmNodeUpdated {
        dag_id: String,
        node_id: String,
        role: String,
        status: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    /// Cumulative usage & USD cost accounting entry.
    BudgetRecorded {
        usage: UsageMetrics,
        cost_usd: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<EventId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_usage: Option<Box<ProviderUsage>>,
    },
    /// Provider did not supply usage before termination.
    UsageUnavailable { model: String },
    /// Turn completed.
    TurnCompleted {
        turn_id: TurnId,
        finish_reason: FinishReason,
    },
    /// Non-fatal or terminal error recorded during execution.
    ErrorOccurred { message: String },
    /// Lossless context compaction checkpoint (raw history remains immutable in SQLite).
    ContextCompacted {
        summary: String,
        through_seq: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        projection: Option<BlobHash>,
        compacted_events: usize,
        saved_est_tokens: usize,
    },
    /// A chat worker was created. Its session holds the detailed tool timeline.
    SubagentStarted {
        child_session_id: SessionId,
        role: String,
        task: String,
    },
    /// Isolated `c5` subagent completed its child session and returned its result.
    SubagentCompleted {
        agent_name: String,
        child_session_id: SessionId,
        summary: String,
    },
    /// This session sent a message to another session in its chat tree. The receiver reads it as
    /// a `ModelInput` of source `TeamUpdate` at its next step.
    PeerMessageSent {
        message_id: String,
        to_session: SessionId,
        to_label: String,
        kind: crate::team::PeerKind,
        body: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_to: Option<String>,
    },
    /// Unified diff captured from an isolated Swarm `git worktree` worker and stored in CAS.
    SwarmPatchCaptured {
        dag_id: String,
        node_id: String,
        patch_hash: BlobHash,
        diff: String,
    },
    /// Persistent Crewmate actor registered with its Front Desk session.
    CrewmateRegistered {
        crewmate_id: CrewmateId,
        slug: String,
        role: String,
    },
    /// Provenance-tiered memory fact recorded under Cedar governance.
    MemoryFactRecorded {
        fact_id: MemoryFactId,
        key: String,
        tier: MemoryTier,
        tainted: bool,
    },
    /// Memory fact promoted to a higher epistemic/authority tier.
    MemoryFactPromoted {
        fact_id: MemoryFactId,
        from_tier: MemoryTier,
        to_tier: MemoryTier,
        approved_by: String,
    },
    /// Proof-carrying CAS artifact published.
    ArtifactPublished {
        artifact_id: ArtifactId,
        slug: String,
        version: u32,
        kind: ArtifactKind,
        blob_hash: BlobHash,
    },
    /// Interactive `ActionCard` created for cross-surface triage.
    ActionCardCreated {
        card_id: CardId,
        kind: ActionCardKind,
        attention: AttentionLevel,
        title: String,
    },
    /// Interactive `ActionCard` resolved or dismissed by an operator.
    ActionCardResolved {
        card_id: CardId,
        choice: String,
        resolved_by: String,
    },
    /// Durable mission checkpoint persisted to SQLite WAL.
    MissionCheckpointed {
        mission_id: MissionId,
        slug: String,
        status: MissionStatus,
        completed_nodes: usize,
        total_nodes: usize,
    },
    /// 4-stage verification gate finished for one mission node attempt.
    VerificationGateCompleted {
        mission_id: MissionId,
        node_id: String,
        attempt: u32,
        passed: bool,
        summary: String,
    },
    /// Durable 2-tier schedule or webhook trigger registered.
    ScheduleRegistered {
        schedule_id: ScheduleId,
        slug: String,
        trigger_label: String,
    },
    /// Schedule or watcher tick evaluated (tracks whether Tier-2 LLM woke up).
    TriggerEvaluated {
        schedule_id: ScheduleId,
        run_id: TriggerRunId,
        outcome: TriggerRunOutcome,
        llm_invoked: bool,
        summary: String,
    },
    /// Inbound webhook payload received and verified (or rejected).
    WebhookReceived {
        schedule_id: ScheduleId,
        source: String,
        idempotency_key: String,
        verified: bool,
    },
    /// Federated Crew Mesh peer node registered or updated availability status.
    MeshNodeUpdated {
        node_id: NodeId,
        slug: String,
        status: NodeStatus,
        endpoint: String,
    },
    /// Remote DAG node execution completed on a federated Crew Mesh peer.
    MeshDispatchCompleted {
        node_id: NodeId,
        slug: String,
        dag_node_id: String,
        output_blob_hash: Option<BlobHash>,
        duration_ms: u64,
    },
    /// Interactive channel callback verified, authorized, and applied to an `ActionCard`.
    ChannelCallbackProcessed {
        bridge_slug: String,
        kind: ChannelKind,
        external_user_id: String,
        human_id: String,
        card_id: CardId,
        choice: String,
    },
    /// Artifact deployment lifecycle state updated or reaped.
    DeploymentUpdated {
        deployment_id: DeploymentId,
        artifact_slug: String,
        target: DeployTargetKind,
        status: DeploymentStatus,
        preview_url: Option<String>,
    },
    /// Immutable workspace checkpoint captured before a turn or destructive rollback.
    WorkspaceCheckpoint {
        checkpoint_id: String,
        turn_id: TurnId,
        label: String,
        kind: CheckpointKind,
    },
    /// Workspace restored to a prior checkpoint (with automatic pre-rewind safety checkpoint).
    WorkspaceRewound {
        checkpoint_id: String,
        target_seq: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        safety_checkpoint_id: Option<String>,
        restored_files: Vec<String>,
    },
    /// Session-level hard budget limits updated by operator or orchestrator.
    BudgetLimitsUpdated { limits: BudgetLimits },
    /// Operator-authored scoped declassification relaxing 3-legged IFC for this session.
    DeclassificationGranted {
        scope: String,
        justification: String,
        granted_by: String,
    },
    /// A message the kernel added to the model's input and stored where it was first sent, so
    /// every later request replays it unchanged. Replay puts it right after the events before it.
    ModelInput {
        turn_id: TurnId,
        source: ModelInputSource,
        message: Message,
    },
    /// The harness changed after the session pinned its `system` text. `message` states what is
    /// new or changed against the pinned text, and `system_hash` is the compiled text it
    /// describes, so the kernel announces a change once. A later update replaces an earlier one.
    HarnessUpdated {
        turn_id: TurnId,
        system_hash: BlobHash,
        message: Message,
    },
    /// The `system` text and tool list this session sends on every request, as CAS blobs. Written
    /// before the session's first request, or before the next one for an older session. A harness
    /// that changes later does not change them: the change is sent as a [`Self::ModelInput`].
    ///
    /// `workspace_text_in_messages` is `true` for a session whose `system` leaves out the
    /// workspace instruction files (`AGENTS.md`, `CLAUDE.md` and the like), which are sent in
    /// messages instead. A session pinned before that has them in `system` and keeps them there.
    RequestPinned {
        system: BlobHash,
        tools: BlobHash,
        #[serde(default)]
        workspace_text_in_messages: bool,
    },
    /// The model settings in force for this session from here on: effort, speed, tier, geography,
    /// verbosity and provider-run tools. The latest one wins; a setting it leaves unset falls
    /// back to the operator's defaults.
    SessionSettingsChanged { settings: crate::ModelSettings },
    /// Something the provider told us that is not part of the answer: why a reply was refused,
    /// a setting it ignored, a provider-run tool at work.
    ProviderNotice { turn_id: TurnId, message: String },
    /// Images the request budget left out. They stay out of every later request, so an image
    /// never appears in a message the model has already read. The list holds every one so far.
    ImagesExcluded { blob_hashes: Vec<BlobHash> },
    /// The provider rejected a thinking block as bound to a different conversation. From here the
    /// session asks the provider to drop such blocks instead of failing.
    ThinkingRecovery {
        turn_id: TurnId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        message: String,
    },
    /// An outside caller (for example an MCP client that sends the prompts) marked this chat as
    /// holding untrusted input. Written so the mark outlives a restart: replay observes it like
    /// untrusted tool output, and an operator declassification after it clears it.
    SessionTainted { origin: String },
    /// An event written by a newer build whose kind this build does not know.
    ///
    /// The raw JSON is kept as written, so the event survives a rewrite and history building
    /// can skip it.
    #[serde(untagged)]
    Unknown(serde_json::Value),
}

impl EventKind {
    /// Returns `true` for an event whose kind this build does not know.
    pub const fn is_unknown(&self) -> bool {
        matches!(self, Self::Unknown(_))
    }

    /// Returns a stable `snake_case` discriminant name for indexing and telemetry.
    pub const fn kind_name(&self) -> &'static str {
        match self {
            Self::SessionCreated { .. } => "session_created",
            Self::SessionForked { .. } => "session_forked",
            Self::TurnStarted { .. } => "turn_started",
            Self::AssistantDelta { .. } => "assistant_delta",
            Self::AssistantMessage { .. } => "assistant_message",
            Self::ToolCallRequested { .. } => "tool_call_requested",
            Self::ApprovalRequested { .. } => "approval_requested",
            Self::ApprovalResolved { .. } => "approval_resolved",
            Self::QuestionAsked { .. } => "question_asked",
            Self::QuestionResolved { .. } => "question_resolved",
            Self::ChecklistUpdated { .. } => "checklist_updated",
            Self::ToolCallCompleted { .. } => "tool_call_completed",
            Self::FileSnapshot { .. } => "file_snapshot",
            Self::PolicyEvaluated { .. } => "policy_evaluated",
            Self::FileRewound { .. } => "file_rewound",
            Self::SwarmGraphStarted { .. } => "swarm_graph_started",
            Self::SwarmNodeUpdated { .. } => "swarm_node_updated",
            Self::BudgetRecorded { .. } => "budget_recorded",
            Self::UsageUnavailable { .. } => "usage_unavailable",
            Self::TurnCompleted { .. } => "turn_completed",
            Self::ErrorOccurred { .. } => "error_occurred",
            Self::ContextCompacted { .. } => "context_compacted",
            Self::SubagentStarted { .. } => "subagent_started",
            Self::SubagentCompleted { .. } => "subagent_completed",
            Self::PeerMessageSent { .. } => "peer_message_sent",
            Self::SwarmPatchCaptured { .. } => "swarm_patch_captured",
            Self::CrewmateRegistered { .. } => "crewmate_registered",
            Self::MemoryFactRecorded { .. } => "memory_fact_recorded",
            Self::MemoryFactPromoted { .. } => "memory_fact_promoted",
            Self::ArtifactPublished { .. } => "artifact_published",
            Self::ActionCardCreated { .. } => "action_card_created",
            Self::ActionCardResolved { .. } => "action_card_resolved",
            Self::MissionCheckpointed { .. } => "mission_checkpointed",
            Self::VerificationGateCompleted { .. } => "verification_gate_completed",
            Self::ScheduleRegistered { .. } => "schedule_registered",
            Self::TriggerEvaluated { .. } => "trigger_evaluated",
            Self::WebhookReceived { .. } => "webhook_received",
            Self::MeshNodeUpdated { .. } => "mesh_node_updated",
            Self::MeshDispatchCompleted { .. } => "mesh_dispatch_completed",
            Self::ChannelCallbackProcessed { .. } => "channel_callback_processed",
            Self::DeploymentUpdated { .. } => "deployment_updated",
            Self::WorkspaceCheckpoint { .. } => "workspace_checkpoint",
            Self::WorkspaceRewound { .. } => "workspace_rewound",
            Self::BudgetLimitsUpdated { .. } => "budget_limits_updated",
            Self::DeclassificationGranted { .. } => "declassification_granted",
            Self::ModelInput { .. } => "model_input",
            Self::HarnessUpdated { .. } => "harness_updated",
            Self::RequestPinned { .. } => "request_pinned",
            Self::SessionSettingsChanged { .. } => "session_settings_changed",
            Self::ProviderNotice { .. } => "provider_notice",
            Self::ImagesExcluded { .. } => "images_excluded",
            Self::ThinkingRecovery { .. } => "thinking_recovery",
            Self::SessionTainted { .. } => "session_tainted",
            Self::Unknown(_) => "unknown",
        }
    }

    /// The refusal marker when this is the start of a turn that was refused before it ran.
    #[must_use]
    pub const fn turn_refusal(&self) -> Option<&TurnRefusal> {
        match self {
            Self::TurnStarted { refused, .. } => refused.as_ref(),
            _ => None,
        }
    }

    /// Extracts human-searchable text for FTS5 indexing, if applicable.
    pub fn searchable_text(&self) -> Option<String> {
        match self {
            Self::TurnStarted { user_prompt, .. } => Some(user_prompt.clone()),
            Self::AssistantMessage { message, .. } => {
                let txt = message.joined_text();
                (!txt.is_empty()).then_some(txt)
            }
            Self::ToolCallCompleted {
                tool_name, output, ..
            } => Some(format!("{tool_name}: {}", output.content)),
            Self::PolicyEvaluated { audit, .. } => {
                Some(format!("policy {}: {}", audit.tool_name, audit.reason))
            }
            Self::FileRewound { path, .. } => Some(format!("rewound {path}")),
            Self::SwarmGraphStarted { title, .. } => Some(title.clone()),
            Self::SwarmNodeUpdated {
                dag_id,
                node_id,
                status,
                summary,
                ..
            } => Some(format!(
                "swarm {dag_id}/{node_id} [{status}]: {}",
                summary.as_deref().unwrap_or("")
            )),
            Self::ErrorOccurred { message } => Some(message.clone()),
            Self::ContextCompacted {
                summary,
                through_seq,
                ..
            } => Some(format!("compacted through #{through_seq}: {summary}")),
            Self::SubagentStarted { role, task, .. } => Some(format!("Worker {role}: {task}")),
            Self::SubagentCompleted {
                agent_name,
                summary,
                ..
            } => Some(format!("subagent {agent_name}: {summary}")),
            Self::PeerMessageSent {
                to_label,
                kind,
                body,
                ..
            } => Some(format!("to {to_label} ({kind}): {body}")),
            Self::SwarmPatchCaptured {
                dag_id, node_id, ..
            } => Some(format!("swarm patch {dag_id}/{node_id}")),
            Self::CrewmateRegistered { slug, role, .. } => Some(format!("crewmate {slug}: {role}")),
            Self::MemoryFactRecorded { key, .. } => Some(format!("memory fact {key}")),
            Self::MemoryFactPromoted { approved_by, .. } => {
                Some(format!("memory promoted by {approved_by}"))
            }
            Self::ArtifactPublished { slug, version, .. } => {
                Some(format!("artifact {slug} v{version}"))
            }
            Self::ActionCardCreated { title, .. } => Some(format!("action card: {title}")),
            Self::ActionCardResolved {
                choice,
                resolved_by,
                ..
            } => Some(format!("action card resolved ({choice}) by {resolved_by}")),
            Self::MissionCheckpointed {
                slug,
                status,
                completed_nodes,
                total_nodes,
                ..
            } => Some(format!(
                "mission {slug} [{status:?}] {completed_nodes}/{total_nodes}"
            )),
            Self::VerificationGateCompleted {
                node_id,
                attempt,
                passed,
                summary,
                ..
            } => Some(format!(
                "verify {node_id}#{attempt} passed={passed}: {summary}"
            )),
            Self::ScheduleRegistered {
                slug,
                trigger_label,
                ..
            } => Some(format!("schedule {slug}: {trigger_label}")),
            Self::TriggerEvaluated {
                outcome,
                llm_invoked,
                summary,
                ..
            } => Some(format!(
                "trigger {outcome:?} (llm={llm_invoked}): {summary}"
            )),
            Self::WebhookReceived {
                source,
                idempotency_key,
                verified,
                ..
            } => Some(format!(
                "webhook {source} key={idempotency_key} verified={verified}"
            )),
            Self::MeshNodeUpdated {
                slug,
                status,
                endpoint,
                ..
            } => Some(format!("mesh node {slug} [{status:?}] {endpoint}")),
            Self::MeshDispatchCompleted {
                slug,
                dag_node_id,
                duration_ms,
                ..
            } => Some(format!(
                "mesh dispatch {slug}/{dag_node_id} ({duration_ms}ms)"
            )),
            Self::ChannelCallbackProcessed {
                bridge_slug,
                human_id,
                choice,
                ..
            } => Some(format!(
                "channel callback {bridge_slug} by {human_id}: {choice}"
            )),
            Self::DeploymentUpdated {
                artifact_slug,
                target,
                status,
                ..
            } => Some(format!("deploy {artifact_slug} [{target:?}/{status:?}]")),
            Self::WorkspaceCheckpoint {
                checkpoint_id,
                label,
                ..
            } => Some(format!("checkpoint {checkpoint_id} ({label})")),
            Self::WorkspaceRewound {
                checkpoint_id,
                target_seq,
                restored_files,
                ..
            } => Some(format!(
                "rewound to {checkpoint_id}@{target_seq} ({} files)",
                restored_files.len()
            )),
            Self::DeclassificationGranted {
                scope,
                justification,
                granted_by,
            } => Some(format!(
                "declassified `{scope}` by {granted_by}: {justification}"
            )),
            _ => None,
        }
    }
}
