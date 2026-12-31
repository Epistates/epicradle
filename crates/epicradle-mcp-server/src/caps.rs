//! Risk classes of tools and the capability sets of clients.

use serde::{Deserialize, Serialize};

/// What a tool can do, and so what a client must hold to call it. Every tool in the table has one;
/// there is no default, so a new tool cannot be added without deciding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Risk {
    /// Reads state. Changes nothing.
    Read,
    /// Drives the normal flow: chats, prompts, cancel, queue, fork, compact, workers, notes. Whatever
    /// the model then does still goes through policy and approvals.
    Drive,
    /// Changes configuration, budgets or files in the workspace, or manages MCP servers and clients.
    Admin,
    /// Makes (or lets someone skip) a human decision: approvals, grants, trust, declassification,
    /// promotions, card resolutions, and adding a server that runs a command.
    Approve,
}

impl Risk {
    /// Stable lowercase name used in the audit log and tool metadata.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Drive => "drive",
            Self::Admin => "admin",
            Self::Approve => "approve",
        }
    }

    /// The capability name a client must hold for this class.
    #[must_use]
    pub const fn capability(self) -> &'static str {
        self.as_str()
    }
}

/// How much of the normal flow a client gets. `approve` is a separate flag and is never part of a preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Preset {
    /// Queries only.
    #[default]
    Read,
    /// Queries plus driving chats.
    Drive,
    /// Drive plus configuration, rewind and management.
    Admin,
}

impl Preset {
    /// Parses `read`, `drive` or `admin`.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "read" | "read-only" | "readonly" => Some(Self::Read),
            "drive" => Some(Self::Drive),
            "admin" => Some(Self::Admin),
            _ => None,
        }
    }

    /// The name used in files and listings.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Drive => "drive",
            Self::Admin => "admin",
        }
    }
}

/// The capability set of one client, derived from its preset and its `approve` flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Capabilities {
    /// May call `read` tools.
    pub read: bool,
    /// May call `drive` tools.
    pub drive: bool,
    /// May call `admin` tools.
    pub admin: bool,
    /// May call `approve` tools (make human decisions). Off unless the user turned it on for this client.
    pub approve: bool,
}

impl Capabilities {
    /// The set a preset gives, plus the explicit `approve` flag.
    #[must_use]
    pub const fn from_preset(preset: Preset, approve: bool) -> Self {
        Self {
            read: true,
            drive: matches!(preset, Preset::Drive | Preset::Admin),
            admin: matches!(preset, Preset::Admin),
            approve,
        }
    }

    /// Whether a tool of class `risk` may be called. `approve` alone is not enough: the client
    /// must also be able to read what it is deciding about.
    #[must_use]
    pub const fn allows(&self, risk: Risk) -> bool {
        match risk {
            Risk::Read => self.read,
            Risk::Drive => self.drive,
            Risk::Admin => self.admin,
            Risk::Approve => self.approve && self.read,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_never_include_approve() {
        for preset in [Preset::Read, Preset::Drive, Preset::Admin] {
            assert!(!Capabilities::from_preset(preset, false).allows(Risk::Approve));
        }
        let admin = Capabilities::from_preset(Preset::Admin, false);
        assert!(admin.allows(Risk::Admin) && admin.allows(Risk::Drive) && admin.allows(Risk::Read));
    }

    #[test]
    fn read_only_cannot_drive_or_administer() {
        let read = Capabilities::from_preset(Preset::Read, false);
        assert!(read.allows(Risk::Read));
        assert!(!read.allows(Risk::Drive));
        assert!(!read.allows(Risk::Admin));
        assert!(!read.allows(Risk::Approve));
    }

    #[test]
    fn the_approve_flag_adds_only_approval_tools() {
        let drive = Capabilities::from_preset(Preset::Drive, true);
        assert!(drive.allows(Risk::Approve));
        assert!(!drive.allows(Risk::Admin));
    }

    #[test]
    fn preset_names_round_trip() {
        assert_eq!(Preset::parse("Read-Only"), Some(Preset::Read));
        assert_eq!(Preset::parse("drive"), Some(Preset::Drive));
        assert_eq!(Preset::parse("root"), None);
    }
}
