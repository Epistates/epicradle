//! Monotonic session taint tracking across 3-legged IFC provenance and operator declassification.

use epicradle_types::TrustLevel;
use serde::{Deserialize, Serialize};

/// Explicit operator-authored declassification scope (never forgeable by an agent).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclassificationGrant {
    /// Scope specifier: `"all"`, a tool name (e.g. `"shell"`, `"web_fetch"`), or `"tool:prefix"`.
    pub scope: String,
    /// Operator-written justification recorded on the immutable audit log.
    pub justification: String,
    /// Principal or surface granting declassification (e.g. `"operator"`, `"web-ui"`).
    pub granted_by: String,
}

/// Tracks the highest (least-trusted) provenance, confidential data exposure, and
/// operator-granted declassifications observed in a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaintTracker {
    level: TrustLevel,
    saw_workspace_data: bool,
    saw_untrusted_external: bool,
    declassifications: Vec<DeclassificationGrant>,
}

impl Default for TaintTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl TaintTracker {
    /// Initializes a clean tracker at [`TrustLevel::TrustedSystem`].
    pub const fn new() -> Self {
        Self {
            level: TrustLevel::TrustedSystem,
            saw_workspace_data: false,
            saw_untrusted_external: false,
            declassifications: Vec::new(),
        }
    }

    /// Monotonically latches onto observed data provenance legs.
    pub fn observe(&mut self, incoming: TrustLevel) {
        if incoming > self.level {
            self.level = incoming;
        }
        match incoming {
            TrustLevel::WorkspaceData => self.saw_workspace_data = true,
            TrustLevel::UntrustedExternal => self.saw_untrusted_external = true,
            TrustLevel::TrustedSystem | TrustLevel::TrustedUser => {}
        }
    }

    /// Forgets that untrusted external content entered the context, after the operator reviewed
    /// it and said so. Workspace data already seen stays recorded, so the trifecta checks still
    /// know the session held it. New untrusted content taints the session again.
    pub fn clear_untrusted(&mut self) {
        self.saw_untrusted_external = false;
        self.level = if self.saw_workspace_data {
            TrustLevel::WorkspaceData
        } else {
            TrustLevel::TrustedUser
        };
    }

    /// Returns the active cumulative trust level.
    pub const fn level(&self) -> TrustLevel {
        self.level
    }

    /// Returns `true` when external untrusted content has entered the context window.
    pub const fn is_tainted(&self) -> bool {
        self.saw_untrusted_external || matches!(self.level, TrustLevel::UntrustedExternal)
    }

    /// Returns `true` when workspace/confidential data has entered the context window.
    pub const fn has_confidential_data(&self) -> bool {
        self.saw_workspace_data
    }

    /// Returns `true` when both Leg 1 (confidential workspace data) and Leg 2 (untrusted external input)
    /// are present so any network egress completes the 3-legged Lethal Trifecta.
    pub const fn has_trifecta_inputs(&self) -> bool {
        self.saw_workspace_data && self.saw_untrusted_external
    }

    /// Records an operator-authored scoped declassification.
    pub fn grant_declassification(&mut self, grant: DeclassificationGrant) {
        self.declassifications.push(grant);
    }

    /// Returns the recorded operator declassification grants.
    pub fn declassifications(&self) -> &[DeclassificationGrant] {
        &self.declassifications
    }

    /// Returns `true` when an operator declassification covers `(tool_name, target)`.
    pub fn is_declassified_for(&self, tool_name: &str, target: &str) -> bool {
        self.declassifications.iter().any(|g| {
            let scope = g.scope.trim();
            if scope.eq_ignore_ascii_case("all") || scope == "*" {
                return true;
            }
            if scope == tool_name {
                return true;
            }
            if let Some((scope_tool, prefix)) = scope.split_once(':') {
                let clean_prefix = prefix.trim();
                return !clean_prefix.is_empty()
                    && scope_tool.trim() == tool_name
                    && prefix_covers(clean_prefix, target);
            }
            false
        })
    }
}

/// Returns `true` when `target` starts with `prefix` at a component boundary, so a grant for
/// `https://api.good.com` covers `https://api.good.com/v1` but not `https://api.good.com.evil.net`
/// or `https://api.good.com@evil.net`, and a grant for `src` does not cover `src-secrets/`.
fn prefix_covers(prefix: &str, target: &str) -> bool {
    let Some(rest) = target.strip_prefix(prefix) else {
        return false;
    };
    rest.is_empty()
        || prefix.ends_with(['/', '?', '#', '&', '='])
        || rest.starts_with(['/', '?', '#'])
}
