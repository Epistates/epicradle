//! Core domain types, canonical `c1..c8` Harness IR, event schemas, and budget accounting for epiCradle.

pub mod board;
pub mod bot_workspace;
pub mod budget;
pub mod channels;
pub mod checkpoint;
pub mod config;
pub mod crew;
pub mod events;
pub mod finish;
pub mod harness;
pub mod ids;
pub mod mesh;
pub mod message;
pub mod mission;
pub mod model_settings;
pub mod process;
pub mod sync;
pub mod team;

pub use board::{BoardColumn, BoardTask, BotMessage, TaskBoardStore};
pub use bot_workspace::{
    BotScheduleRecord, BotScheduleRun, BotScheduleSecrets, BotScheduleStore, BotScheduleTrigger,
    BotTodoItem, BotTodoPriority, BotTodoRecurrence, BotWorkspaceStore, CanvasRecord,
    CanvasRevision, CanvasStore, MAX_CANVAS_REVISIONS, MAX_SCHEDULE_RUN_HISTORY,
    SwarmKnowledgeEntry, SwarmKnowledgeStore, SwarmKnowledgeTier,
};
pub use budget::{BudgetError, BudgetLedger, BudgetLimits, UsageMetrics, compact_tokens};
pub use channels::{
    ChannelBinding, ChannelBridgeRecord, ChannelBridgeSpec, ChannelKind, DeployTargetKind,
    DeploymentRecord, DeploymentStatus,
};
pub use checkpoint::{
    CheckpointDiffPreview, CheckpointKind, ForkApproachSpec, RewindReport, SessionMeter,
    WorkspaceCheckpointSummary,
};
pub use config::{
    AgentClass, BotSignalUpdate, BotTaskLink, CredentialStorageBackend, CustomProvider,
    DiscoveredModel, EpiCradleCredentials, EpiCradleSettings, GlobalBotRecord, GlobalBotStore,
    ModelClassConfig, OsKeyringBackend, ProviderDiscoveryResult, ProviderEndpointsConfig,
    ProviderInfo, ProviderProtocol, SandboxSettings, SecretBackend, SessionActivityState,
    THEME_KEYS, normalize_theme_key, should_use_os_keyring, theme_keys_list, write_file_atomic,
};
pub use crew::{
    ActionCard, ActionCardKind, ActionCardStatus, ArtifactKind, ArtifactProvenance, ArtifactRecord,
    AttentionLevel, CardActionOption, CrewmateRecord, CrewmateSpec, CrewmateStatus,
    EpiCradlePackManifest, MemoryFact, MemoryFactStatus, MemoryTier, PackInspectionReport,
    PackInstallResult, PackPermissionManifest, validate_slug,
};
pub use events::{
    ApprovalDecision, ApprovalSettlement, ChecklistItem, ChecklistStatus, EventEnvelope, EventKind,
    FinishReason, FolderAccess, ModelInputSource, PolicyAuditEntry, PolicyEffect, QuestionOption,
    QuestionOutcome, RiskLevel, TurnRefusal, TurnRefusalKind,
};
pub use harness::{
    ComponentKind, ContextBundle, ContextChunk, HarnessCensus, HarnessTree, ProvenanceRecord,
    SurfaceSpec,
};
pub use ids::{
    ArtifactId, BlobHash, CardId, ChannelId, CrewmateId, DeploymentId, EventId, MemoryFactId,
    MissionId, NodeId, ScheduleId, SessionId, ToolCallId, TriggerRunId, TurnId,
};
pub use mesh::{
    CasSyncReport, MeshDispatchReceipt, MeshNodeRecord, MeshNodeSpec, MeshTransportKind,
    NodeCapabilities, NodePlacement, NodeStatus, SharedCrewPrincipal, SharedCrewRole,
};
pub use message::{
    ContentBlock, ImageAttachment, Message, ProviderToken, Role, ToolCall, ToolDefinition,
    ToolOutput, TrustLevel,
};
pub use mission::{
    MissionChange, MissionConfig, MissionRecord, MissionStatus, OracleOutcome, OracleStage,
    ScheduleRecord, ScheduleSpec, ScheduleStatus, TriggerKind, TriggerRunOutcome, TriggerRunRecord,
    VerificationReceipt,
};
pub use model_settings::{Effort, EffortPolicy, ModelSettings, ServiceTier, Speed, Verbosity};
pub use team::{
    PeerKind, TeamFile, TeamMember, TeamMessageRow, TeamSnapshot, TeamState, TeamWrite,
};
