//! Federated zero-trust Crew Mesh domain types, capability matching, CAS delta reports,
//! and multi-principal shared crew roles.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::ids::{BlobHash, MissionId, NodeId, SessionId};
use crate::message::TrustLevel;

/// Transport mechanism used to reach a federated Crew Mesh peer node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeshTransportKind {
    /// Local Unix domain socket (`unix:///path`).
    UnixSocket,
    /// Authenticated SSH stdio multiplex tunnel (`ssh://user@host[:port]`).
    SshStdio,
    /// Authenticated TCP/QUIC mesh endpoint (`tcp://host:port`).
    TcpMesh,
    /// Authenticated Tailscale/WireGuard overlay endpoint (`ts://host:port`).
    Tailscale,
    /// In-process duplex transport for deterministic tests and embedded peers.
    InMemory,
}

/// Live health and scheduling availability of a Crew Mesh peer node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeStatus {
    /// Online and accepting DAG work slots.
    Online,
    /// Reachable with degraded health or elevated latency.
    Degraded,
    /// Currently unreachable or unregistered.
    Offline,
    /// Draining active work; not accepting new remote dispatches.
    Draining,
}

/// Governance role held by a human operator within a Shared Crew.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SharedCrewRole {
    /// Full administrative authority including `PolicyDirective`, `SkillPromotion`, and mesh dispatch.
    Owner,
    /// Operational authority for Crewmates, Missions, `PolicyDirective`, `SkillPromotion`, and mesh dispatch.
    Maintainer,
    /// Can approve normal `ActionCard` decisions/approvals, but cannot promote `PolicyDirective` or `SkillPromotion`.
    Reviewer,
    /// Read-only observer; blocked by Cedar from any mutating Shared Crew action.
    Observer,
}

impl SharedCrewRole {
    /// Canonical lowercase role label passed into Cedar authorization contexts.
    #[must_use]
    pub const fn as_cedar_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Maintainer => "maintainer",
            Self::Reviewer => "reviewer",
            Self::Observer => "observer",
        }
    }
}

/// Advertised compute, OS/arch, sandbox, model, and custom capabilities of a mesh node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeCapabilities {
    /// Target operating system (`macos`, `linux`, etc.).
    pub os: String,
    /// Target CPU architecture (`aarch64`, `x86_64`, etc.).
    pub arch: String,
    /// Explicit capability tags (e.g., `gpu:metal`, `os:macos-aarch64`, `docker`).
    #[serde(default)]
    pub tags: Vec<String>,
    /// Maximum concurrent execution slots permitted on this node.
    pub max_concurrent_slots: u32,
    /// Model identifiers reachable from this node.
    #[serde(default)]
    pub models: Vec<String>,
    /// Active OS sandbox backend label (`seatbelt`, `bwrap`, `docker`, etc.).
    pub sandbox_backend: String,
}

impl NodeCapabilities {
    /// Returns `true` when every capability requirement in `required` is satisfied
    /// (case-insensitive check across `os:<os>`, `arch:<arch>`, `os:<os>-<arch>`,
    /// `model:<m>`, `sandbox:<sandbox_backend>`, or explicit `tags`).
    #[must_use]
    pub fn matches_all(&self, required: &[String]) -> bool {
        if required.is_empty() {
            return true;
        }
        let os_tag = format!("os:{}", self.os).to_ascii_lowercase();
        let arch_tag = format!("arch:{}", self.arch).to_ascii_lowercase();
        let combined_os = format!("os:{}-{}", self.os, self.arch).to_ascii_lowercase();
        let sandbox_tag = format!("sandbox:{}", self.sandbox_backend).to_ascii_lowercase();

        required.iter().all(|raw| {
            let needle = raw.trim().to_ascii_lowercase();
            if needle.is_empty() {
                return true;
            }
            if needle == os_tag
                || needle == arch_tag
                || needle == combined_os
                || needle == sandbox_tag
            {
                return true;
            }
            if let Some(model_req) = needle.strip_prefix("model:") {
                return self
                    .models
                    .iter()
                    .any(|m| m.eq_ignore_ascii_case(model_req));
            }
            self.tags.iter().any(|t| t.eq_ignore_ascii_case(&needle))
        })
    }
}

/// Specification used to register or update a peer [`MeshNodeRecord`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeshNodeSpec {
    /// Stable lowercase slug identifying the peer (`linux-runner`, `gpu-box`, etc.).
    pub slug: String,
    /// Human-readable display label.
    pub display_name: String,
    /// Transport endpoint URI (`unix:///...`, `tcp://...`, `ts://...`, `ssh://...`).
    pub endpoint: String,
    /// Protocol transport kind.
    pub transport: MeshTransportKind,
    /// Advertised node capabilities.
    pub capabilities: NodeCapabilities,
    /// Zero-trust provenance classification of this peer (`TrustedSystem`, `WorkspaceData`, or `UntrustedExternal`).
    pub trust: TrustLevel,
}

/// Persisted Crew Mesh peer node directory entry (tokens are stored separately and never serialized).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeshNodeRecord {
    /// Unique peer node ULID.
    pub id: NodeId,
    /// Unique lowercase peer slug.
    pub slug: String,
    /// Human-readable display name.
    pub display_name: String,
    /// Peer transport endpoint URI.
    pub endpoint: String,
    /// Transport protocol kind.
    pub transport: MeshTransportKind,
    /// Cedar principal identifier for this node (e.g., `node:linux-runner`).
    pub principal: String,
    /// Advertised hardware/runtime capabilities.
    pub capabilities: NodeCapabilities,
    /// Trust provenance classification.
    pub trust: TrustLevel,
    /// Current availability state.
    pub status: NodeStatus,
    /// Number of currently occupied execution slots.
    pub active_slots: u32,
    /// Timestamp of last heartbeat or registration update.
    pub last_seen_at: Timestamp,
    /// Registration timestamp.
    pub created_at: Timestamp,
}

/// Shared Crew human identity binding `(human_id, SharedCrewRole)` evaluated by Cedar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedCrewPrincipal {
    /// Stable human principal identifier (e.g., `alice`, `alice@example.com`).
    pub human_id: String,
    /// Role governing permissions over Crewmates, `ActionCard`s, and Mesh dispatches.
    pub role: SharedCrewRole,
    /// Optional Crewmate slug allow-list (empty means all workspace Crewmates).
    #[serde(default)]
    pub allowed_crewmates: Vec<String>,
    /// Registration timestamp.
    pub created_at: Timestamp,
}

/// Content-addressed BLAKE3 delta synchronization summary between two peers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CasSyncReport {
    /// Number of unique digests requested for synchronization.
    pub requested: usize,
    /// Number of digests already present on the target store (skipped over the wire).
    pub already_present: usize,
    /// Number of missing blobs transferred and verified.
    pub transferred: usize,
    /// Total raw payload bytes transmitted.
    pub bytes_transferred: u64,
    /// Complete list of SHA/BLAKE3 verified digests synchronized.
    #[serde(default)]
    pub verified_hashes: Vec<BlobHash>,
}

/// Proof-carrying summary returned after dispatching one DAG node to a remote mesh peer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeshDispatchReceipt {
    /// Target peer ULID.
    pub node_id: NodeId,
    /// Target peer slug.
    pub node_slug: String,
    /// Optional parent mission ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<MissionId>,
    /// Dispatched DAG node identifier.
    pub dag_node_id: String,
    /// Session identifier created on the remote peer.
    pub remote_session_id: SessionId,
    /// Number of input blobs pushed to the peer via CAS delta sync.
    pub input_blobs_synced: usize,
    /// Number of output artifact blobs pulled back from the peer.
    pub output_blobs_synced: usize,
    /// Proof-carrying CAS digest of the remote execution summary artifact, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_artifact_hash: Option<BlobHash>,
    /// End-to-end dispatch duration in milliseconds.
    pub duration_ms: u64,
    /// Whether Cedar authorization and BLAKE3 digest verification succeeded.
    pub verified: bool,
}

/// Planned execution placement for a single `SpecNode` across local or federated mesh peers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodePlacement {
    /// Spec DAG node identifier.
    pub dag_node_id: String,
    /// Assigned node slug (`"local"` or peer node slug).
    pub target_node_slug: String,
    /// Capability constraints that drove placement.
    #[serde(default)]
    pub required_capabilities: Vec<String>,
}
