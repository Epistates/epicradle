//! Strongly typed identifier newtypes backed by ULIDs and BLAKE3 digests.

use std::fmt;
use std::str::FromStr;

use compact_str::CompactString;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;
use ulid::Ulid;

/// Errors raised when parsing a typed identifier or digest.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum IdParseError {
    /// Failed to parse ULID string.
    #[error("invalid ULID identifier: {0}")]
    InvalidUlid(String),
    /// Failed to parse 64-char hex BLAKE3 digest.
    #[error("invalid BLAKE3 hex digest (expected 64 lowercase hex chars): {0}")]
    InvalidHash(String),
}

macro_rules! ulid_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(Ulid);

        impl $name {
            /// Generates a new monotonic-friendly random ULID identifier.
            pub fn new() -> Self {
                Self(Ulid::generate())
            }

            /// Creates an identifier from an explicit [`Ulid`].
            pub const fn from_ulid(id: Ulid) -> Self {
                Self(id)
            }

            /// Returns the underlying [`Ulid`].
            pub const fn as_ulid(self) -> Ulid {
                self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}", self.0)
            }
        }

        impl FromStr for $name {
            type Err = IdParseError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Ulid::from_string(s)
                    .map(Self)
                    .map_err(|_| IdParseError::InvalidUlid(s.to_owned()))
            }
        }
    };
}

ulid_id!(
    /// Unique identifier for an interactive or headless epiCradle session.
    SessionId
);
ulid_id!(
    /// Unique identifier for a persisted event envelope.
    EventId
);
ulid_id!(
    /// Unique identifier for a user-initiated conversation turn.
    TurnId
);
ulid_id!(
    /// Unique identifier for an LLM-requested tool invocation.
    ToolCallId
);
ulid_id!(
    /// Unique identifier for a persistent policy-scoped Crewmate actor.
    CrewmateId
);
ulid_id!(
    /// Unique identifier for a provenance-tiered persistent memory fact.
    MemoryFactId
);
ulid_id!(
    /// Unique identifier for a proof-carrying CAS artifact record.
    ArtifactId
);
ulid_id!(
    /// Unique identifier for a cross-surface interactive action card.
    CardId
);
ulid_id!(
    /// Unique identifier for a crash-resumable Spec-DAG mission.
    MissionId
);
ulid_id!(
    /// Unique identifier for a durable reactive schedule or webhook trigger.
    ScheduleId
);
ulid_id!(
    /// Unique identifier for a single trigger evaluation or webhook dispatch run.
    TriggerRunId
);
ulid_id!(
    /// Unique identifier for a federated Crew Mesh peer node.
    NodeId
);
ulid_id!(
    /// Unique identifier for a registered bidirectional channel bridge.
    ChannelId
);
ulid_id!(
    /// Unique identifier for a pluggable artifact deployment record.
    DeploymentId
);

/// Content-addressed 256-bit BLAKE3 digest encoded as 64 lowercase hex characters.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BlobHash(CompactString);

impl Serialize for BlobHash {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.0.as_str())
    }
}

impl<'de> Deserialize<'de> for BlobHash {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        raw.parse::<Self>().map_err(serde::de::Error::custom)
    }
}

impl BlobHash {
    /// Computes the BLAKE3 digest of `bytes`.
    #[must_use]
    pub fn digest(bytes: &[u8]) -> Self {
        let hash = blake3::hash(bytes);
        Self(CompactString::from(hash.to_hex().as_str()))
    }

    /// Returns the digest as a lowercase hex string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    /// Returns an 8-character short prefix suitable for UI labels and summaries.
    #[must_use]
    pub fn short(&self) -> &str {
        self.0.get(..8).unwrap_or(self.0.as_str())
    }

    /// Returns the two-character shard prefix used for CAS directory fan-out.
    #[must_use]
    pub fn shard_prefix(&self) -> &str {
        self.0.get(..2).unwrap_or(self.0.as_str())
    }
}

impl fmt::Display for BlobHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0.as_str())
    }
}

impl FromStr for BlobHash {
    type Err = IdParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.len() != 64 || !s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(IdParseError::InvalidHash(s.to_owned()));
        }
        Ok(Self(CompactString::from(s)))
    }
}
