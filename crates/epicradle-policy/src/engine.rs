//! Embedded Cedar v4 policy engine evaluating tool calls with microsecond diagnostics.

use std::fs;
use std::path::Path;
use std::str::FromStr;
use std::time::Instant;

use cedar_policy::{
    Authorizer, Context, Decision, Entities, EntityId, EntityTypeName, EntityUid, PolicySet,
    Request,
};
use epicradle_types::{MemoryTier, PolicyAuditEntry, PolicyEffect, SharedCrewRole, TrustLevel};
use serde::{Deserialize, Serialize};
use serde_json::json;
use thiserror::Error;

use crate::shell_ast::ShellRiskReport;

/// Default embedded Cedar policies enforcing zero-trust guardrails.
pub const DEFAULT_CEDAR_POLICIES: &str = r#"
@id("forbid-sensitive-paths")
forbid (
    principal,
    action,
    resource
) when {
    context.is_sensitive_path == true
};

@id("forbid-tainted-network-shell")
forbid (
    principal,
    action == Action::"shell",
    resource
) when {
    context.tainted == true &&
    context.confidential_data == true &&
    context.shell_network == true &&
    context.operator_declassified == false
};

@id("forbid-lethal-trifecta-exfil")
forbid (
    principal,
    action,
    resource
) when {
    context.tainted == true &&
    context.confidential_data == true &&
    context.is_egress == true &&
    context.operator_declassified == false
};

@id("forbid-mutating-in-plan-mode")
forbid (
    principal,
    action,
    resource
) when {
    context.plan_mode == true && context.read_only == false &&
    !(action == Action::"session_spawn" ||
      action == Action::"session_send" ||
      action == Action::"session_stop")
};

@id("forbid-mutating-protected-config")
forbid (
    principal,
    action,
    resource
) when {
    context.is_protected_config == true && context.read_only == false
};

// These actions only filter roots supplied by the operator. A permit cannot create a grant.
@id("permit-operator-sandbox-roots")
permit (principal, action == Action::"sandbox_write", resource)
when { context has sandbox_origin && context.sandbox_origin != "" };

@id("permit-readonly-tools")
permit (
    principal,
    action,
    resource
) when {
    context.read_only == true
};

@id("permit-auto-workspace-write")
permit (
    principal,
    action,
    resource
) when {
    context.auto_approve_all == true &&
    context.repo_trusted == true &&
    context.tainted == false &&
    context.shell_dynamic_eval == false &&
    context.shell_destructive == false
};

@id("forbid-agent-policy-directive-write")
forbid (
    principal,
    action == Action::"memory_write",
    resource
) when {
    context.memory_tier == "policy_directive" &&
    context.human_approved == false
};

@id("forbid-tainted-verified-memory-write")
forbid (
    principal,
    action == Action::"memory_write",
    resource
) when {
    context.tainted == true &&
    context.memory_tier != "observed_hypothesis"
};

@id("permit-safe-memory-write")
permit (
    principal,
    action == Action::"memory_write",
    resource
) when {
    context.memory_tier == "observed_hypothesis" ||
    context.human_approved == true ||
    (context.memory_tier == "verified_fact" && context.tainted == false)
};

@id("permit-crew-primitives")
permit (
    principal,
    action,
    resource
) when {
    context.plan_mode == false &&
    context.tainted == false &&
    [Action::"memory_record", Action::"artifact_publish", Action::"card_propose", Action::"mission_plan", Action::"crystallize_skill", Action::"session_spawn", Action::"session_send", Action::"session_stop", Action::"session_cleanup", Action::"session_set_model", Action::"crewmate_spawn", Action::"bot_dispatch", Action::"bot_cleanup", Action::"board_create_tasks", Action::"board_update", Action::"board_run_ready", Action::"board_fork_approaches", Action::"bot_message", Action::"canvas_create", Action::"canvas_update", Action::"canvas_set_data", Action::"schedule_create", Action::"schedule_update", Action::"schedule_delete", Action::"bot_todo_add", Action::"bot_todo_update", Action::"bot_todo_delete", Action::"bot_playbook_update", Action::"knowledge_record"].contains(action)
};

// A worker shares its parent's approval mode and policy, so in Plan mode it is read-only too.
// Starting, messaging and stopping workers therefore changes nothing in the workspace. A tainted
// chat gets no permit here and has to ask the user.
@id("permit-workers-in-plan-mode")
permit (
    principal,
    action,
    resource
) when {
    context.plan_mode == true &&
    context.tainted == false &&
    (action == Action::"session_spawn" ||
     action == Action::"session_send" ||
     action == Action::"session_stop")
};

@id("forbid-untrusted-mesh-dispatch")
forbid (
    principal,
    action == Action::"mesh_dispatch",
    resource
) when {
    context.tainted == true || context.node_trusted == false
};

@id("permit-authorized-mesh-dispatch")
permit (
    principal,
    action == Action::"mesh_dispatch",
    resource
) when {
    context.tainted == false &&
    context.node_trusted == true &&
    (context.human_role == "owner" || context.human_role == "maintainer")
};

@id("forbid-observer-mutation")
forbid (
    principal,
    action == Action::"shared_crew_action",
    resource
) when {
    context.human_role == "observer" && context.is_mutating == true
};

@id("forbid-reviewer-privileged-promotion")
forbid (
    principal,
    action == Action::"shared_crew_action",
    resource
) when {
    (context.action_kind == "policy_directive" ||
     context.action_kind == "skill_promotion" ||
     context.action_kind == "deploy_plan") &&
    context.human_role != "owner" &&
    context.human_role != "maintainer"
};

@id("permit-authorized-shared-crew")
permit (
    principal,
    action == Action::"shared_crew_action",
    resource
) when {
    context.tainted == false &&
    (context.human_role == "owner" ||
     context.human_role == "maintainer" ||
     (context.human_role == "reviewer" &&
      context.action_kind != "policy_directive" &&
      context.action_kind != "skill_promotion" &&
      context.action_kind != "deploy_plan") ||
     (context.human_role == "observer" && context.is_mutating == false))
};

@id("forbid-tainted-deploy")
forbid (
    principal,
    action == Action::"deploy_execute",
    resource
) when {
    context.tainted == true
};

@id("forbid-deploy-budget-exceeded")
forbid (
    principal,
    action == Action::"deploy_execute",
    resource
) when {
    context.estimated_monthly_cents > context.max_deploy_cents
};

@id("forbid-unauthorized-deploy-role")
forbid (
    principal,
    action == Action::"deploy_execute",
    resource
) when {
    context.human_role != "owner" && context.human_role != "maintainer"
};

@id("permit-authorized-deploy")
permit (
    principal,
    action == Action::"deploy_execute",
    resource
) when {
    context.tainted == false &&
    context.estimated_monthly_cents <= context.max_deploy_cents &&
    (context.human_role == "owner" || context.human_role == "maintainer")
};
"#;

/// Errors raised while loading or evaluating Cedar policies or trust files.
#[derive(Debug, Error)]
pub enum PolicyError {
    /// Failed to parse Cedar policy syntax.
    #[error("cedar policy parse error: {0}")]
    CedarParse(String),
    /// Failed to construct Cedar request or context.
    #[error("cedar request error: {0}")]
    CedarRequest(String),
    /// Filesystem I/O failure.
    #[error("policy I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// JSON serialization failure.
    #[error("policy serialization error: {0}")]
    Json(#[from] serde_json::Error),
    /// Cryptographic policy bundle signature failure.
    #[error("invalid policy bundle signature: {0}")]
    InvalidSignature(String),
    /// Workspace attempted to mutate an enterprise-locked policy set.
    #[error("enterprise policy is locked")]
    PolicyLocked,
}

/// Structured inputs handed to [`PolicyEngine::evaluate`].
#[derive(Debug, Clone, Default)]
pub struct PolicyInput {
    /// Agent principal identifier (e.g., `"interactive"`, `"subagent"`).
    pub principal: String,
    /// Tool name (e.g., `"read_file"`, `"write_file"`, `"shell"`).
    pub tool_name: String,
    /// Target path, command string, or resource identifier.
    pub target: String,
    /// Whether the tool is guaranteed read-only.
    pub read_only: bool,
    /// Whether the active workspace has been trusted.
    pub repo_trusted: bool,
    /// Whether external untrusted data has tainted the session.
    pub tainted: bool,
    /// Whether workspace/confidential data has entered the session (Leg 1 of 3-legged IFC).
    pub confidential_data: bool,
    /// Whether this tool call can egress data over the network (Leg 3 of 3-legged IFC).
    pub is_egress: bool,
    /// Whether an operator-authored declassification explicitly permits this call.
    pub operator_declassified: bool,
    /// Whether auto-approve mode is enabled.
    pub auto_approve_all: bool,
    /// Whether read-only Plan mode is active (forbids all non-read-only tools in Cedar).
    pub plan_mode: bool,
    /// Optional shell AST risk analysis when `tool_name == "shell"`.
    pub shell_risk: Option<ShellRiskReport>,
}

/// Multi-principal inputs handed to [`PolicyEngine::evaluate_mesh_dispatch`].
#[derive(Debug, Clone)]
pub struct MeshPolicyInput {
    /// Human operator principal identifier.
    pub human_principal: String,
    /// Shared Crew governance role held by `human_principal`.
    pub human_role: SharedCrewRole,
    /// Owning Crewmate principal identifier.
    pub crewmate_principal: String,
    /// Target mesh peer principal identifier.
    pub node_principal: String,
    /// Whether the target peer is trusted for workspace/system dispatch.
    pub node_trusted: bool,
    /// Whether the dispatching session carries untrusted taint.
    pub tainted: bool,
}

/// Multi-principal inputs handed to [`PolicyEngine::evaluate_shared_crew_action`].
#[derive(Debug, Clone)]
pub struct SharedCrewPolicyInput {
    /// Human operator principal identifier.
    pub human_principal: String,
    /// Shared Crew governance role held by `human_principal`.
    pub human_role: SharedCrewRole,
    /// Owning Crewmate principal identifier.
    pub crewmate_principal: String,
    /// Semantic action category (`"policy_directive"`, `"skill_promotion"`, `"action_card"`, etc.).
    pub action_kind: String,
    /// Whether resolving the action mutates persisted workspace/memory state.
    pub is_mutating: bool,
    /// Whether the session/payload carries untrusted external taint.
    pub tainted: bool,
}

/// Multi-principal inputs handed to [`PolicyEngine::evaluate_deploy_execution`].
#[derive(Debug, Clone)]
pub struct DeployPolicyInput {
    /// Human operator principal identifier.
    pub human_principal: String,
    /// Shared Crew governance role held by `human_principal`.
    pub human_role: SharedCrewRole,
    /// Deployment adapter identifier (`local_sandbox`, `cloudflare_pages`, `fly_io`, `vercel`, `aws_static`).
    pub target_kind: String,
    /// Artifact slug being deployed.
    pub artifact_slug: String,
    /// Estimated monthly spend in USD cents.
    pub estimated_monthly_cents: u64,
    /// Maximum allowed deployment budget ceiling in USD cents.
    pub max_deploy_cents: u64,
    /// Whether the deploying session/artifact carries untrusted external taint.
    pub tainted: bool,
}

/// Live security posture summary surfaced to the TUI Policy Inspector and CLI doctor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicySnapshot {
    /// Number of active Cedar policies loaded.
    pub total_policies: usize,
    /// Whether the current workspace is trusted.
    pub repo_trusted: bool,
    /// Whether session context is tainted by untrusted external data.
    pub tainted: bool,
    /// Highest (least-trusted) provenance observed.
    pub trust_level: TrustLevel,
    /// Cumulative number of secrets scrubbed by [`crate::SecretRedactor`].
    pub redactions: usize,
    /// Active OS sandbox backend label.
    pub sandbox_label: String,
    /// Built-in presets automatically selected for this workspace.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub auto_presets: Vec<String>,
    /// Whether confidential workspace data has entered the session.
    #[serde(default)]
    pub confidential_data: bool,
    /// Count of active operator-authored declassification grants on the session.
    #[serde(default)]
    pub declassifications: usize,
    /// Whether an enterprise-locked signed policy bundle is enforcing policies.
    #[serde(default)]
    pub enterprise_locked: bool,
    /// Why trust was reset (which trust-relevant files changed since approval), when it was.
    #[serde(default)]
    pub trust_note: Option<String>,
    /// Recent authorization audit entries.
    pub recent_audits: Vec<PolicyAuditEntry>,
}

/// Embedded AWS Cedar authorization engine.
#[derive(Debug, Clone)]
pub struct PolicyEngine {
    policy_set: PolicySet,
    authorizer: Authorizer,
    enterprise_cedar: Option<String>,
    /// The user's own rules, from `<data_dir>/policy.cedar`: theirs on every project.
    user_cedar: Option<String>,
    locked_enterprise: bool,
    bundle_versions: crate::BundleVersionStore,
}

impl Default for PolicyEngine {
    fn default() -> Self {
        Self::with_defaults().expect("built-in DEFAULT_CEDAR_POLICIES must parse")
    }
}

impl PolicyEngine {
    /// Constructs a [`PolicyEngine`] initialized with [`DEFAULT_CEDAR_POLICIES`].
    pub fn with_defaults() -> Result<Self, PolicyError> {
        let policy_set = PolicySet::from_str(DEFAULT_CEDAR_POLICIES)
            .map_err(|e| PolicyError::CedarParse(e.to_string()))?;
        Ok(Self {
            policy_set,
            authorizer: Authorizer::new(),
            enterprise_cedar: None,
            user_cedar: None,
            locked_enterprise: false,
            bundle_versions: crate::BundleVersionStore::in_memory(),
        })
    }

    /// Number of loaded Cedar policies.
    pub fn policy_count(&self) -> usize {
        self.policy_set.policies().count()
    }

    /// Returns `true` when an enterprise-locked signed bundle is active.
    pub const fn is_locked(&self) -> bool {
        self.locked_enterprise
    }

    /// Persists the highest accepted bundle version per key at `path`, so an old bundle cannot be
    /// replayed after a restart. Without this the floor lives only for this engine's lifetime.
    pub fn track_bundle_versions_at(&mut self, path: &Path) -> Result<(), PolicyError> {
        let mut store = crate::BundleVersionStore::open(path)?;
        for (key_id, version) in self.bundle_versions.floors() {
            store.raise_floor(key_id, version);
        }
        self.bundle_versions = store;
        Ok(())
    }

    /// Verifies and activates a [`crate::SignedPolicyBundle`] against the shared MAC `secret`.
    pub fn load_signed_bundle(
        &mut self,
        signed: &crate::SignedPolicyBundle,
        secret: &[u8],
    ) -> Result<(), PolicyError> {
        self.load_bundle(signed, &crate::BundleKey::Mac(secret.to_vec()))
    }

    /// Strictly verifies and activates an `Ed25519`-signed [`crate::SignedPolicyBundle`] against a
    /// 32-byte verifying public key.
    pub fn load_ed25519_bundle(
        &mut self,
        signed: &crate::SignedPolicyBundle,
        verifying_key: &[u8; 32],
    ) -> Result<(), PolicyError> {
        self.load_bundle(signed, &crate::BundleKey::Ed25519(*verifying_key))
    }

    /// Verifies `signed` against the configured `key`, rejects a rollback to an older version for
    /// the same `key_id`, and activates the bundle.
    pub fn load_bundle(
        &mut self,
        signed: &crate::SignedPolicyBundle,
        key: &crate::BundleKey,
    ) -> Result<(), PolicyError> {
        signed.verify_with(key)?;
        self.bundle_versions.check(signed)?;
        self.activate_bundle(signed)?;
        self.bundle_versions.record(signed)
    }

    /// The built-in rules, then the enterprise bundle's, then the user's own.
    fn base_source(&self) -> String {
        let mut base = String::from(DEFAULT_CEDAR_POLICIES);
        for extra in [&self.enterprise_cedar, &self.user_cedar]
            .into_iter()
            .flatten()
        {
            base.push('\n');
            base.push_str(extra);
        }
        base
    }

    /// Adds the user's own rules from `path` (`<data_dir>/policy.cedar`) to the built-in ones.
    /// They are the user's, so they apply on every project and need no trust step; a missing
    /// file means none. Rules that do not parse are refused whole and leave the engine as it
    /// was. An enterprise-locked engine takes none.
    ///
    /// Returns whether a file was loaded.
    pub fn load_user_policy(&mut self, path: &Path) -> Result<bool, PolicyError> {
        if self.locked_enterprise || !path.is_file() {
            return Ok(false);
        }
        let source = fs::read_to_string(path)?;
        let previous = self.user_cedar.replace(source);
        let combined = self.base_source();
        match PolicySet::from_str(&combined) {
            Ok(set) => {
                self.policy_set = set;
                Ok(true)
            }
            Err(err) => {
                self.user_cedar = previous;
                Err(PolicyError::CedarParse(format!(
                    "{}: {err}",
                    path.display()
                )))
            }
        }
    }

    fn activate_bundle(&mut self, signed: &crate::SignedPolicyBundle) -> Result<(), PolicyError> {
        let mut combined = format!("{DEFAULT_CEDAR_POLICIES}\n{}", signed.bundle.cedar_source);
        if !signed.bundle.locked
            && let Some(user) = &self.user_cedar
        {
            combined.push('\n');
            combined.push_str(user);
        }
        self.policy_set =
            PolicySet::from_str(&combined).map_err(|e| PolicyError::CedarParse(e.to_string()))?;
        self.enterprise_cedar = Some(signed.bundle.cedar_source.clone());
        self.locked_enterprise = signed.bundle.locked;
        Ok(())
    }

    /// Reloads workspace `.epicradle/policy.cedar` according to `repo_trusted`, preserving any
    /// verified enterprise bundle and never mutating an enterprise-locked engine.
    pub fn reload_workspace_policy(
        &mut self,
        workspace: &Path,
        repo_trusted: bool,
    ) -> Result<bool, PolicyError> {
        if self.locked_enterprise {
            return Ok(false);
        }

        let base = self.base_source();

        let custom_path = workspace.join(".epicradle/policy.cedar");
        if repo_trusted && custom_path.is_file() {
            let custom_src = fs::read_to_string(&custom_path)?;
            let combined = format!("{base}\n{custom_src}");
            self.policy_set = PolicySet::from_str(&combined)
                .map_err(|e| PolicyError::CedarParse(e.to_string()))?;
            return Ok(true);
        }

        self.policy_set =
            PolicySet::from_str(&base).map_err(|e| PolicyError::CedarParse(e.to_string()))?;
        Ok(false)
    }

    /// Appends `.epicradle/policy.cedar` from `workspace` **only** when `repo_trusted == true`
    /// and no enterprise-locked bundle is active.
    pub fn load_workspace_policy(
        &mut self,
        workspace: &Path,
        repo_trusted: bool,
    ) -> Result<bool, PolicyError> {
        self.reload_workspace_policy(workspace, repo_trusted)
    }

    /// Evaluates `input` against the active Cedar `PolicySet` and produces an auditable verdict.
    pub fn evaluate(&self, input: &PolicyInput) -> PolicyAuditEntry {
        self.evaluate_with_origin(input, "", "")
    }

    /// Evaluate an operator-selected sandbox root. The resource is its canonical path.
    /// Only the runtime supplies the origin and preset, never tool arguments.
    pub fn evaluate_sandbox_root(
        &self,
        input: &PolicyInput,
        origin: &str,
        preset: &str,
    ) -> PolicyAuditEntry {
        self.evaluate_with_origin(input, origin, preset)
    }

    fn evaluate_with_origin(
        &self,
        input: &PolicyInput,
        origin: &str,
        preset: &str,
    ) -> PolicyAuditEntry {
        let started = Instant::now();
        // A shell command's words are read as paths, except the search pattern of `grep`/`rg`.
        let scanned = input
            .shell_risk
            .as_ref()
            .map_or(std::borrow::Cow::Borrowed(input.target.as_str()), |risk| {
                without_search_patterns(&input.target, &risk.search_patterns)
            });
        let sensitive = is_sensitive_path(&scanned)
            || input
                .shell_risk
                .as_ref()
                .is_some_and(|_| contains_sensitive_token(&scanned));
        let shell_network = input
            .shell_risk
            .as_ref()
            .is_some_and(|s| s.has_network_tool);
        let shell_dynamic_eval = input
            .shell_risk
            .as_ref()
            .is_some_and(|s| s.has_dynamic_eval || s.has_subshell);

        let shell_destructive = input
            .shell_risk
            .as_ref()
            .is_some_and(|s| s.has_destructive_tool);

        let result = (|| -> Result<(PolicyEffect, Vec<String>, String), PolicyError> {
            let principal = make_entity_uid("Agent", &input.principal)?;
            let action = make_entity_uid("Action", &input.tool_name)?;
            let resource = make_entity_uid("Resource", &input.target)?;

            let protected_config = is_protected_config(&scanned)
                || input
                    .shell_risk
                    .as_ref()
                    .is_some_and(|_| contains_protected_token(&scanned));
            let ctx_json = json!({
                "sandbox_origin": origin,
                "sandbox_preset": preset,
                "read_only": input.read_only,
                "repo_trusted": input.repo_trusted,
                "tainted": input.tainted,
                "confidential_data": input.confidential_data,
                "is_egress": input.is_egress,
                "operator_declassified": input.operator_declassified,
                "auto_approve_all": input.auto_approve_all,
                "plan_mode": input.plan_mode,
                "is_sensitive_path": sensitive,
                "is_protected_config": protected_config,
                "shell_network": shell_network,
                "shell_dynamic_eval": shell_dynamic_eval,
                "shell_destructive": shell_destructive,
                "memory_tier": "none",
                "human_approved": false,
            });
            let context = Context::from_json_value(ctx_json, None)
                .map_err(|e| PolicyError::CedarRequest(e.to_string()))?;
            let req = Request::new(principal, action, resource, context, None)
                .map_err(|e| PolicyError::CedarRequest(e.to_string()))?;

            let resp = self
                .authorizer
                .is_authorized(&req, &self.policy_set, &Entities::empty());
            let reasons: Vec<String> = resp
                .diagnostics()
                .reason()
                .map(|pid| {
                    self.policy_set
                        .annotation(pid, "id")
                        .map_or_else(|| pid.to_string(), ToOwned::to_owned)
                })
                .collect();

            // A policy that fails to evaluate (for example Cedar's recursion limit) is skipped by
            // Cedar. A skipped `forbid` would be a hole, and a skipped `permit` silently turns a
            // rule into "ask", so any evaluation error fails closed.
            let eval_errors: Vec<String> = resp
                .diagnostics()
                .errors()
                .map(ToString::to_string)
                .collect();
            if !eval_errors.is_empty() {
                return Err(PolicyError::CedarRequest(format!(
                    "a policy could not be evaluated: {}",
                    eval_errors.join("; ")
                )));
            }

            match resp.decision() {
                Decision::Allow => Ok((
                    PolicyEffect::Allow,
                    reasons.clone(),
                    format!("Permitted by Cedar ({})", reasons.join(", ")),
                )),
                Decision::Deny if !reasons.is_empty() => Ok((
                    PolicyEffect::Deny,
                    reasons.clone(),
                    format!("Forbidden by Cedar ({})", reasons.join(", ")),
                )),
                Decision::Deny => Ok((
                    PolicyEffect::RequireApproval,
                    Vec::new(),
                    "No automatic permit matched; operator approval required".into(),
                )),
            }
        })();

        let eval_micros = started.elapsed().as_micros() as u64;
        match result {
            Ok((effect, matched_policies, reason)) => PolicyAuditEntry {
                tool_name: input.tool_name.clone(),
                target: input.target.clone(),
                effect,
                matched_policies,
                reason,
                eval_micros,
                tainted: input.tainted,
                settled: None,
            },
            Err(err) => PolicyAuditEntry {
                tool_name: input.tool_name.clone(),
                target: input.target.clone(),
                effect: PolicyEffect::Deny,
                matched_policies: vec!["cedar-eval-error".into()],
                reason: format!("Policy eval failed closed ({err})"),
                eval_micros,
                tainted: input.tainted,
                settled: None,
            },
        }
    }

    /// Evaluates a provenance-tiered persistent memory write against the active Cedar `PolicySet`.
    pub fn evaluate_memory_write(
        &self,
        principal: &str,
        key: &str,
        tier: MemoryTier,
        tainted: bool,
        human_approved: bool,
    ) -> PolicyAuditEntry {
        let started = Instant::now();
        let result = (|| -> Result<(PolicyEffect, Vec<String>, String), PolicyError> {
            let principal_uid = make_entity_uid("Agent", principal)?;
            let action_uid = make_entity_uid("Action", "memory_write")?;
            let resource_uid = make_entity_uid("Resource", key)?;

            let ctx_json = json!({
                "read_only": false,
                "repo_trusted": true,
                "tainted": tainted,
                "confidential_data": false,
                "is_egress": false,
                "operator_declassified": false,
                "auto_approve_all": false,
                "plan_mode": false,
                "is_sensitive_path": false,
                "is_protected_config": false,
                "shell_network": false,
                "shell_dynamic_eval": false,
                "shell_destructive": false,
                "memory_tier": tier.as_cedar_str(),
                "human_approved": human_approved,
            });
            let context = Context::from_json_value(ctx_json, None)
                .map_err(|e| PolicyError::CedarRequest(e.to_string()))?;
            let req = Request::new(principal_uid, action_uid, resource_uid, context, None)
                .map_err(|e| PolicyError::CedarRequest(e.to_string()))?;

            let resp = self
                .authorizer
                .is_authorized(&req, &self.policy_set, &Entities::empty());
            let reasons: Vec<String> = resp
                .diagnostics()
                .reason()
                .map(|pid| {
                    self.policy_set
                        .annotation(pid, "id")
                        .map_or_else(|| pid.to_string(), ToOwned::to_owned)
                })
                .collect();

            match resp.decision() {
                Decision::Allow => Ok((
                    PolicyEffect::Allow,
                    reasons.clone(),
                    format!("Permitted by Cedar ({})", reasons.join(", ")),
                )),
                Decision::Deny if !reasons.is_empty() => Ok((
                    PolicyEffect::Deny,
                    reasons.clone(),
                    format!("Forbidden by Cedar ({})", reasons.join(", ")),
                )),
                Decision::Deny => Ok((
                    PolicyEffect::Deny,
                    vec!["cedar-default-deny".into()],
                    "No explicit Cedar permit matched memory_write".into(),
                )),
            }
        })();

        let eval_micros = started.elapsed().as_micros() as u64;
        match result {
            Ok((effect, matched_policies, reason)) => PolicyAuditEntry {
                tool_name: "memory_write".into(),
                target: key.to_owned(),
                effect,
                matched_policies,
                reason,
                eval_micros,
                tainted,
                settled: None,
            },
            Err(err) => PolicyAuditEntry {
                tool_name: "memory_write".into(),
                target: key.to_owned(),
                effect: PolicyEffect::Deny,
                matched_policies: vec!["cedar-eval-error".into()],
                reason: format!("Policy eval failed closed ({err})"),
                eval_micros,
                tainted,
                settled: None,
            },
        }
    }

    /// Evaluates federated Crew Mesh dispatch authorization across `(HumanPrincipal, CrewmatePrincipal, NodePrincipal)`.
    pub fn evaluate_mesh_dispatch(&self, input: &MeshPolicyInput) -> PolicyAuditEntry {
        let ctx = json!({
            "read_only": false,
            "repo_trusted": true,
            "tainted": input.tainted,
            "confidential_data": false,
            "is_egress": false,
            "operator_declassified": false,
            "auto_approve_all": false,
            "plan_mode": false,
            "is_sensitive_path": false,
            "is_protected_config": false,
            "shell_network": false,
            "shell_dynamic_eval": false,
                "shell_destructive": false,
            "human_principal": input.human_principal,
            "human_role": input.human_role.as_cedar_str(),
            "crewmate_principal": input.crewmate_principal,
            "node_principal": input.node_principal,
            "node_trusted": input.node_trusted,
        });
        self.evaluate_action_with_context(
            &input.human_principal,
            "mesh_dispatch",
            &input.node_principal,
            ctx,
            input.tainted,
        )
    }

    /// Evaluates Shared Crew card resolution or promotion authorization across `(HumanPrincipal, SharedCrewRole, CrewmatePrincipal)`.
    pub fn evaluate_shared_crew_action(&self, input: &SharedCrewPolicyInput) -> PolicyAuditEntry {
        let ctx = json!({
            "read_only": false,
            "repo_trusted": true,
            "tainted": input.tainted,
            "confidential_data": false,
            "is_egress": false,
            "operator_declassified": false,
            "auto_approve_all": false,
            "plan_mode": false,
            "is_sensitive_path": false,
            "is_protected_config": false,
            "shell_network": false,
            "shell_dynamic_eval": false,
                "shell_destructive": false,
            "human_principal": input.human_principal,
            "human_role": input.human_role.as_cedar_str(),
            "crewmate_principal": input.crewmate_principal,
            "action_kind": input.action_kind,
            "is_mutating": input.is_mutating,
        });
        self.evaluate_action_with_context(
            &input.human_principal,
            "shared_crew_action",
            &input.crewmate_principal,
            ctx,
            input.tainted,
        )
    }

    /// Evaluates pluggable artifact deployment authorization across `(HumanPrincipal, SharedCrewRole)`,
    /// session taint, and USD cent cost ceilings.
    pub fn evaluate_deploy_execution(&self, input: &DeployPolicyInput) -> PolicyAuditEntry {
        let est = input.estimated_monthly_cents.min(i64::MAX as u64) as i64;
        let max = input.max_deploy_cents.min(i64::MAX as u64) as i64;
        let ctx = json!({
            "read_only": false,
            "repo_trusted": true,
            "tainted": input.tainted,
            "confidential_data": false,
            "is_egress": false,
            "operator_declassified": false,
            "auto_approve_all": false,
            "plan_mode": false,
            "is_sensitive_path": false,
            "is_protected_config": false,
            "shell_network": false,
            "shell_dynamic_eval": false,
                "shell_destructive": false,
            "human_principal": input.human_principal,
            "human_role": input.human_role.as_cedar_str(),
            "target_kind": input.target_kind,
            "estimated_monthly_cents": est,
            "max_deploy_cents": max,
        });
        self.evaluate_action_with_context(
            &input.human_principal,
            "deploy_execute",
            &format!("deploy:{}:{}", input.target_kind, input.artifact_slug),
            ctx,
            input.tainted,
        )
    }

    fn evaluate_action_with_context(
        &self,
        principal: &str,
        action_name: &str,
        resource: &str,
        ctx_json: serde_json::Value,
        tainted: bool,
    ) -> PolicyAuditEntry {
        let started = Instant::now();
        let result = (|| -> Result<(PolicyEffect, Vec<String>, String), PolicyError> {
            let principal_uid = make_entity_uid("Agent", principal)?;
            let action_uid = make_entity_uid("Action", action_name)?;
            let resource_uid = make_entity_uid("Resource", resource)?;

            let context = Context::from_json_value(ctx_json, None)
                .map_err(|e| PolicyError::CedarRequest(e.to_string()))?;
            let req = Request::new(principal_uid, action_uid, resource_uid, context, None)
                .map_err(|e| PolicyError::CedarRequest(e.to_string()))?;

            let resp = self
                .authorizer
                .is_authorized(&req, &self.policy_set, &Entities::empty());
            let reasons: Vec<String> = resp
                .diagnostics()
                .reason()
                .map(|pid| {
                    self.policy_set
                        .annotation(pid, "id")
                        .map_or_else(|| pid.to_string(), ToOwned::to_owned)
                })
                .collect();

            match resp.decision() {
                Decision::Allow => Ok((
                    PolicyEffect::Allow,
                    reasons.clone(),
                    format!("Permitted by Cedar ({})", reasons.join(", ")),
                )),
                Decision::Deny if !reasons.is_empty() => Ok((
                    PolicyEffect::Deny,
                    reasons.clone(),
                    format!("Forbidden by Cedar ({})", reasons.join(", ")),
                )),
                Decision::Deny => Ok((
                    PolicyEffect::Deny,
                    vec!["cedar-default-deny".into()],
                    format!("No explicit Cedar permit matched {action_name}"),
                )),
            }
        })();

        let eval_micros = started.elapsed().as_micros() as u64;
        match result {
            Ok((effect, matched_policies, reason)) => PolicyAuditEntry {
                tool_name: action_name.to_owned(),
                target: resource.to_owned(),
                effect,
                matched_policies,
                reason,
                eval_micros,
                tainted,
                settled: None,
            },
            Err(err) => PolicyAuditEntry {
                tool_name: action_name.to_owned(),
                target: resource.to_owned(),
                effect: PolicyEffect::Deny,
                matched_policies: vec!["cedar-eval-error".into()],
                reason: format!("Policy eval failed closed ({err})"),
                eval_micros,
                tainted,
                settled: None,
            },
        }
    }
}

fn normalize_policy_path(path: &str) -> String {
    let mut norm = path.trim().replace('\\', "/").to_ascii_lowercase();
    while let Some(stripped) = norm.strip_prefix("./") {
        norm = stripped.to_owned();
    }
    while norm.len() > 1 && norm.ends_with('/') {
        norm.pop();
    }
    norm
}

fn has_path_segment(norm: &str, segment: &str) -> bool {
    norm == segment
        || norm.starts_with(&format!("{segment}/"))
        || norm.contains(&format!("/{segment}/"))
        || norm.ends_with(&format!("/{segment}"))
}

/// Credential-bearing directories, matched as path segments.
const SENSITIVE_DIRS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".kube",
    ".docker",
    ".azure",
    ".okta",
    ".oci",
    ".password-store",
    ".config/gh",
    ".config/gcloud",
    ".config/git/credentials",
    ".gem/credentials",
    ".config/gem/credentials",
    ".config/composer/auth.json",
    ".composer/auth.json",
    ".config/pypoetry/auth.toml",
    "library/application support/pypoetry/auth.toml",
    ".julia/servers",
    ".hex/hex.config",
    ".config/hub",
    ".config/op",
    ".config/sops",
    ".config/doctl",
    ".config/helm",
    ".terraform.d",
    ".local/share/keyrings",
    "library/keychains",
    ".git/config",
    ".git/hooks",
];

/// Credential file names, matched on the final path component.
const SENSITIVE_BASENAMES: &[&str] = &[
    "id_rsa",
    "id_ed25519",
    "id_ecdsa",
    "id_dsa",
    "credentials.json",
    "credentials.toml",
    "credentials.tfrc.json",
    "client_secret.json",
    "service-account.json",
    "serviceaccount.json",
    ".netrc",
    "_netrc",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
    ".pgpass",
    ".my.cnf",
    ".boto",
    ".s3cfg",
    ".htpasswd",
    ".dockercfg",
    ".vault-token",
    ".terraformrc",
    ".yarnrc.yml",
    "pub-credentials.json",
    "credentials.clj.gpg",
    "adbkey",
    ".renviron",
    "terraform.tfstate",
];

/// Credential file extensions.
const SENSITIVE_EXTENSIONS: &[&str] = &[
    "pem", "key", "p12", "pfx", "jks", "keystore", "kdbx", "ppk", "p8", "asc",
];

/// Representative sensitive paths used to decide whether a glob could expand to one.
const SENSITIVE_SAMPLES: &[&str] = &[
    ".env",
    ".env.local",
    ".env.production",
    ".ssh/id_rsa",
    ".ssh/id_ed25519",
    ".ssh/config",
    ".ssh/authorized_keys",
    ".aws/credentials",
    ".aws/config",
    ".gnupg/private-keys-v1.d/key.key",
    ".kube/config",
    ".docker/config.json",
    ".azure/accesstokens.json",
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
    ".pgpass",
    ".vault-token",
    ".git/config",
    ".git/hooks/pre-commit",
    "id_rsa",
    "id_ed25519",
    "server.pem",
    "server.key",
    ".config/gh/hosts.yml",
    ".config/gcloud/credentials.db",
    "library/keychains/login.keychain-db",
    ".cargo/credentials.toml",
    ".config/gem/credentials",
    ".gem/credentials",
    ".config/composer/auth.json",
    ".composer/auth.json",
    ".config/pypoetry/auth.toml",
    ".config/dart/pub-credentials.json",
    ".pub-cache/credentials.json",
    ".android/adbkey",
    ".android/debug.keystore",
    ".lein/credentials.clj.gpg",
    ".hex/hex.config",
    ".renviron",
    ".julia/servers/example/auth.toml",
    ".password-store/site.gpg",
    ".oci/config",
    "keystore.jks",
    "cert.p12",
    "cert.pfx",
];

/// Representative protected-config paths used to decide whether a glob could expand to one.
const PROTECTED_SAMPLES: &[&str] = &[
    ".epicradle/policy.cedar",
    ".epicradle/hooks.json",
    ".epicradle/mcp.json",
    ".epicradle/config.json",
    ".mcp.json",
    // Imported as hooks when the workspace has no `.epicradle/hooks.json`.
    ".codex/hooks.json",
];

/// Returns `true` when `path` targets common credential, secret, git hook/config, or SSH key
/// paths. A path containing glob characters counts when it could expand to such a path.
pub fn is_sensitive_path(path: &str) -> bool {
    let norm = normalize_policy_path(path);
    if norm.is_empty() {
        return false;
    }
    if is_sensitive_literal(&norm) {
        return true;
    }
    has_glob_chars(&norm) && glob_may_match_any(&norm, SENSITIVE_SAMPLES)
}

fn is_sensitive_literal(norm: &str) -> bool {
    let basename = norm.rsplit('/').next().unwrap_or(norm);
    if basename == ".env"
        || (basename.starts_with(".env.")
            && !matches!(
                basename,
                ".env.example" | ".env.sample" | ".env.template" | ".env.dist"
            ))
    {
        return true;
    }
    if SENSITIVE_BASENAMES.contains(&basename)
        || (basename.starts_with("id_") && !basename.contains('.'))
        || (basename == "credentials" && has_path_segment(norm, ".cargo"))
    {
        return true;
    }
    if std::path::Path::new(basename)
        .extension()
        .is_some_and(|ext| {
            SENSITIVE_EXTENSIONS
                .iter()
                .any(|e| ext.eq_ignore_ascii_case(e))
        })
    {
        return true;
    }
    SENSITIVE_DIRS.iter().any(|dir| has_path_segment(norm, dir))
}

/// Returns `true` when `path` targets workspace security policy, hook, MCP, or config manifests
/// whose runtime mutation must be forbidden by Cedar. A path containing glob characters counts
/// when it could expand to one of them.
pub fn is_protected_config(path: &str) -> bool {
    let norm = normalize_policy_path(path);
    if norm.is_empty() {
        return false;
    }
    if PROTECTED_SAMPLES
        .iter()
        .any(|cfg| has_path_segment(&norm, cfg))
    {
        return true;
    }
    has_glob_chars(&norm) && glob_may_match_any(&norm, PROTECTED_SAMPLES)
}

fn has_glob_chars(s: &str) -> bool {
    s.contains(['*', '?', '[', '{'])
}

/// Expands `{a,b}` groups (nested allowed, bounded) into plain patterns.
fn expand_braces(pattern: &str) -> Vec<String> {
    const MAX_EXPANSIONS: usize = 64;
    let mut done = Vec::new();
    let mut work = vec![pattern.to_owned()];
    while let Some(p) = work.pop() {
        if done.len() + work.len() > MAX_EXPANSIONS {
            // Too many alternatives to enumerate: stay conservative with the raw pattern.
            done.push(p);
            continue;
        }
        let Some(open) = p.find('{') else {
            done.push(p);
            continue;
        };
        let mut depth = 0usize;
        let mut close = None;
        let mut commas = Vec::new();
        for (i, c) in p[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(open + i);
                        break;
                    }
                }
                ',' if depth == 1 => commas.push(open + i),
                _ => {}
            }
        }
        let Some(close) = close else {
            done.push(p);
            continue;
        };
        let mut bounds = vec![open];
        bounds.extend(commas);
        bounds.push(close);
        for w in bounds.windows(2) {
            let alt = &p[w[0] + 1..w[1]];
            work.push(format!("{}{}{}", &p[..open], alt, &p[close + 1..]));
        }
    }
    done
}

/// Shell-style match of one path component. A leading `.` in `text` is only matched by a literal
/// `.` in the pattern, as shells do.
fn component_matches(pat: &[char], text: &[char]) -> bool {
    fn go(p: &[char], t: &[char]) -> bool {
        match p.first() {
            None => t.is_empty(),
            Some('*') => (0..=t.len()).any(|i| go(&p[1..], &t[i..])),
            Some('?') => !t.is_empty() && go(&p[1..], &t[1..]),
            Some('[') => {
                let Some(end) = p.iter().skip(2).position(|&c| c == ']').map(|i| i + 2) else {
                    return !t.is_empty() && t[0] == '[' && go(&p[1..], &t[1..]);
                };
                let Some(&tc) = t.first() else {
                    return false;
                };
                let set = &p[1..end];
                let (negate, set) = match set.first() {
                    Some('!' | '^') => (true, &set[1..]),
                    _ => (false, set),
                };
                let mut hit = false;
                let mut i = 0;
                while i < set.len() {
                    if i + 2 < set.len() && set[i + 1] == '-' {
                        hit |= set[i] <= tc && tc <= set[i + 2];
                        i += 3;
                    } else {
                        hit |= set[i] == tc;
                        i += 1;
                    }
                }
                hit != negate && go(&p[end + 1..], &t[1..])
            }
            Some(&c) => t.first() == Some(&c) && go(&p[1..], &t[1..]),
        }
    }

    if text.first() == Some(&'.') && pat.first() != Some(&'.') {
        return false;
    }
    go(pat, text)
}

fn glob_path_matches(pattern: &[&str], text: &[&str]) -> bool {
    match pattern.split_first() {
        None => text.is_empty(),
        Some((&"**", rest)) => (0..=text.len()).any(|i| glob_path_matches(rest, &text[i..])),
        Some((pat, rest)) => text.split_first().is_some_and(|(first, remaining)| {
            let p: Vec<char> = pat.chars().collect();
            let t: Vec<char> = first.chars().collect();
            component_matches(&p, &t) && glob_path_matches(rest, remaining)
        }),
    }
}

/// Returns `true` when `glob` could expand to any of `samples`, with any directory prefix.
fn glob_may_match_any(glob: &str, samples: &[&str]) -> bool {
    const PREFIXES: &[&str] = &[
        "",
        "~/",
        "/",
        "x/",
        "x/y/",
        "x/y/z/",
        "/users/u/",
        "/home/u/",
        "/root/",
        "/users/u/proj/",
        "/home/u/proj/",
    ];
    for pattern in expand_braces(glob) {
        let pat_parts: Vec<&str> = pattern.split('/').filter(|p| !p.is_empty()).collect();
        // A pattern that is only wildcards (`*`, `?*`) names nothing in particular.
        let has_literal = pat_parts
            .iter()
            .any(|part| part.chars().any(|c| !matches!(c, '*' | '?' | '[' | ']')));
        if !has_literal {
            continue;
        }
        for sample in samples {
            for prefix in PREFIXES {
                let candidate = format!("{prefix}{sample}");
                let text: Vec<&str> = candidate.split('/').filter(|p| !p.is_empty()).collect();
                if glob_path_matches(&pat_parts, &text) {
                    return true;
                }
            }
        }
    }
    false
}

/// `cmd` with each search-pattern word replaced by a space, so a regex such as `'a.*b'` is not
/// read as a glob that could name `.env`. A word whose text appears more than once is kept: only
/// a single occurrence is certainly the pattern itself and not a file name elsewhere.
fn without_search_patterns<'a>(cmd: &'a str, patterns: &[String]) -> std::borrow::Cow<'a, str> {
    let mut out = std::borrow::Cow::Borrowed(cmd);
    for pattern in patterns {
        if !pattern.is_empty() && cmd.matches(pattern.as_str()).count() == 1 {
            out = std::borrow::Cow::Owned(out.replacen(pattern.as_str(), " ", 1));
        }
    }
    out
}

fn contains_sensitive_token(cmd: &str) -> bool {
    shell_tokens_match(cmd, is_sensitive_path)
}

/// Returns `true` when any word or redirect target of a shell command names a protected
/// config file, so `echo x > .mcp.json` is caught as well as a bare path target.
fn contains_protected_token(cmd: &str) -> bool {
    shell_tokens_match(cmd, is_protected_config)
}

fn shell_tokens_match(cmd: &str, matches: fn(&str) -> bool) -> bool {
    cmd.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '<' | '>' | ';' | '|' | '&' | '(' | ')' | '`' | '=' | '{' | '}' | ','
            )
    })
    .any(|tok| {
        let unquoted: String = tok
            .chars()
            .filter(|&c| c != '\'' && c != '"' && c != '\\')
            .collect();
        matches(&unquoted)
    })
}

fn make_entity_uid(type_name: &str, raw_id: &str) -> Result<EntityUid, PolicyError> {
    let ty = EntityTypeName::from_str(type_name)
        .map_err(|e| PolicyError::CedarRequest(e.to_string()))?;
    let clamped: String = raw_id.chars().take(180).collect();
    Ok(EntityUid::from_type_name_and_id(ty, EntityId::new(clamped)))
}
