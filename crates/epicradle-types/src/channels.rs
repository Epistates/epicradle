//! Bidirectional chat/issue channel bridge types and cloud-agnostic pluggable
//! artifact deployment domain records.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::crew::AttentionLevel;
use crate::ids::{ArtifactId, BlobHash, CardId, ChannelId, DeploymentId};
use crate::mesh::SharedCrewRole;

/// Supported bidirectional messaging, PR/issue, and chat surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    /// Slack Block Kit interactive webhook bridge.
    Slack,
    /// Discord interactive message component bridge.
    Discord,
    /// Telegram Bot API inline-keyboard bridge.
    Telegram,
    /// GitHub Issue / Pull Request comment + `/epicradle` command bridge.
    #[serde(rename = "github")]
    GitHub,
    /// Linear issue comment bridge.
    Linear,
}

impl ChannelKind {
    /// Canonical lowercase storage/Cedar identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Slack => "slack",
            Self::Discord => "discord",
            Self::Telegram => "telegram",
            Self::GitHub => "github",
            Self::Linear => "linear",
        }
    }
}

/// Configuration specification used to register or update a [`ChannelBridgeRecord`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelBridgeSpec {
    /// Unique lowercase slug identifier (e.g., `"ops-slack"`).
    pub slug: String,
    /// Target external platform kind.
    pub kind: ChannelKind,
    /// Human-readable display label.
    pub display_name: String,
    /// Optional outbound webhook URL for proactive card delivery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outbound_url: Option<String>,
    /// Minimum [`AttentionLevel`] required before forwarding notifications.
    pub min_attention: AttentionLevel,
    /// Whether this bridge is currently enabled.
    pub active: bool,
}

/// Persisted bidirectional channel bridge record (signing secrets stay isolated in SQLite).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelBridgeRecord {
    /// Unique bridge ULID.
    pub id: ChannelId,
    /// Unique lowercase slug.
    pub slug: String,
    /// Target platform kind.
    pub kind: ChannelKind,
    /// Human-readable display label.
    pub display_name: String,
    /// Optional outbound webhook URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outbound_url: Option<String>,
    /// Minimum [`AttentionLevel`] threshold for outbound notifications.
    pub min_attention: AttentionLevel,
    /// Whether this bridge accepts callbacks and sends notifications.
    pub active: bool,
    /// Creation timestamp.
    pub created_at: Timestamp,
    /// Last update timestamp.
    pub updated_at: Timestamp,
}

/// Signed binding between a remote channel user ID and an internal Shared Crew [`SharedCrewRole`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelBinding {
    /// Channel platform kind.
    pub channel_kind: ChannelKind,
    /// Platform-specific user identifier (e.g., Slack `U12345` or GitHub handle).
    pub external_user_id: String,
    /// Internal epiCradle human principal identifier.
    pub human_id: String,
    /// Shared Crew authorization role enforced by Cedar on interactive callbacks.
    pub role: SharedCrewRole,
    /// Whether this binding is verified to resolve cards.
    pub verified: bool,
    /// Creation timestamp.
    pub created_at: Timestamp,
}

/// Target deployment runtime supported by epiCradle's pluggable `DeployPlan` adapters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeployTargetKind {
    /// Local sandbox directory preview (`file://...`).
    LocalSandbox,
    /// Cloudflare Pages static bundle + `wrangler.json`.
    CloudflarePages,
    /// Fly.io micro-VM bundle + `fly.toml`.
    FlyIo,
    /// Vercel static deployment bundle + `vercel.json`.
    Vercel,
    /// AWS S3 + `CloudFront` static distribution descriptor (`aws-s3-cloudfront.json`).
    AwsStatic,
}

impl DeployTargetKind {
    /// Canonical lowercase storage/Cedar identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LocalSandbox => "local_sandbox",
            Self::CloudflarePages => "cloudflare_pages",
            Self::FlyIo => "fly_io",
            Self::Vercel => "vercel",
            Self::AwsStatic => "aws_static",
        }
    }
}

/// Operational lifecycle state of a [`DeploymentRecord`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeploymentStatus {
    /// Proposed via `ActionCardKind::DeployPlan` awaiting operator approval.
    Planned,
    /// Approved by Cedar & materialized on disk with active TTL reaper tracking.
    Active,
    /// Reaped automatically after `expires_at` elapsed.
    Expired,
    /// Deployment authorization or bundle verification failed.
    Failed,
    /// Explicitly torn down prior to TTL expiration.
    Destroyed,
}

/// Proof-carrying artifact deployment record tracked with cost bounds and TTL reaping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeploymentRecord {
    /// Unique deployment ULID.
    pub id: DeploymentId,
    /// Source CAS [`ArtifactId`].
    pub artifact_id: ArtifactId,
    /// Source artifact slug.
    pub artifact_slug: String,
    /// Source artifact version.
    pub artifact_version: u32,
    /// BLAKE3 digest of the deployed payload verified prior to materialization.
    pub blob_hash: BlobHash,
    /// Selected deployer adapter kind.
    pub target: DeployTargetKind,
    /// Current lifecycle state.
    pub status: DeploymentStatus,
    /// Estimated recurring monthly spend in USD cents.
    pub estimated_monthly_cents: u64,
    /// Operator-configured maximum USD cents ceiling enforced by Cedar.
    pub max_deploy_cents: u64,
    /// Time-to-live in seconds before automatic bundle reaping.
    pub ttl_seconds: u64,
    /// Target preview URL once materialized.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_url: Option<String>,
    /// Local materialized deployment bundle directory path, if active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_path: Option<String>,
    /// Linked `ActionCardKind::DeployPlan` identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_id: Option<CardId>,
    /// Creation timestamp.
    pub created_at: Timestamp,
    /// Computed expiration timestamp (`created_at/activated_at + ttl_seconds`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<Timestamp>,
    /// Last update timestamp.
    pub updated_at: Timestamp,
}
