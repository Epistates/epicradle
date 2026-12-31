//! Deterministic offline CI/CD verification suite (`epicradle eval`) checking harness validity,
//! KV-cache invariance, Cedar zero-trust policies, secret redaction, sandbox env scrubbing,
//! and harness evolution integrity.

use std::path::{Path, PathBuf};
use std::time::Instant;

use epicradle_evolve::HarnessEvolver;
use epicradle_harness::{ContextCompiler, load_workspace_harness, validate_tree};
use epicradle_policy::{
    DeployPolicyInput, MeshPolicyInput, PolicyEngine, PolicyInput, SecretRedactor,
    SharedCrewPolicyInput, analyze_shell_command,
};
use epicradle_sandbox::scrub_env;
use epicradle_storage::CasStore;
use epicradle_types::{
    ActionCard, ActionCardKind, ActionCardStatus, ArtifactId, AttentionLevel, BlobHash,
    CardActionOption, CardId, ChannelKind, ContextChunk, DeployTargetKind, DeploymentId,
    DeploymentRecord, DeploymentStatus, MemoryTier, MeshNodeRecord, MeshTransportKind,
    NodeCapabilities, NodeId, NodeStatus, PolicyEffect, SessionId, SharedCrewRole, TrustLevel,
};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

/// Outcome of a single deterministic evaluation gate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalCheckResult {
    /// Stable machine-readable gate identifier.
    pub id: String,
    /// High-level category (`Harness`, `Security`, `Sandbox & Evolve`).
    pub category: String,
    /// `true` when the invariant passed cleanly.
    pub passed: bool,
    /// Wall-clock duration in milliseconds.
    pub duration_ms: u64,
    /// Concise diagnostic summary.
    pub detail: String,
}

/// Aggregated report returned by [`run_workspace_eval`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalReport {
    /// Target workspace directory evaluated.
    pub workspace: PathBuf,
    /// Count of passing gates.
    pub passed: usize,
    /// Total number of gates executed.
    pub total: usize,
    /// `true` when every gate passed (`passed == total`).
    pub all_passed: bool,
    /// Ordered per-gate results.
    pub checks: Vec<EvalCheckResult>,
}

/// Executes all 10 deterministic offline enterprise gates against `workspace`, using the built-in
/// policy. Use [`run_workspace_eval_with_policy`] to test the policy that is actually active.
#[must_use]
pub fn run_workspace_eval(workspace: &Path) -> EvalReport {
    run_workspace_eval_with_policy(workspace, &PolicyEngine::default())
}

/// Executes all 10 deterministic offline enterprise gates against `workspace`, evaluating the
/// policy gates against `policy` (for example the kernel's active, possibly enterprise, policy).
#[must_use]
pub fn run_workspace_eval_with_policy(workspace: &Path, policy: &PolicyEngine) -> EvalReport {
    let mut checks = Vec::with_capacity(10);

    // Gate 1: Harness validation + always-on budget.
    let t1 = Instant::now();
    let loaded_res = load_workspace_harness(workspace);
    let gate1 = match &loaded_res {
        Ok(loaded) => {
            let report = validate_tree(&loaded.surface, &loaded.tree);
            let bundle = ContextCompiler::compile(
                &loaded.surface,
                &loaded.tree,
                loaded.provenance.clone(),
                Vec::new(),
            );
            let pct = bundle.census.always_on_budget_pct();
            let passed = report.is_valid() && pct <= 100.0;
            let detail = if passed {
                format!(
                    "valid c1..c8 tree (always_on={:.1}%, {} skills, {} subagents)",
                    pct,
                    bundle.census.skills.len(),
                    bundle.census.subagents.len()
                )
            } else {
                format!(
                    "validation failed ({pct:.1}% budget): {}",
                    report.format_errors()
                )
            };
            EvalCheckResult {
                id: "harness_validation".into(),
                category: "Harness".into(),
                passed,
                duration_ms: t1.elapsed().as_millis() as u64,
                detail,
            }
        }
        Err(err) => EvalCheckResult {
            id: "harness_validation".into(),
            category: "Harness".into(),
            passed: false,
            duration_ms: t1.elapsed().as_millis() as u64,
            detail: format!("failed to load workspace harness: {err}"),
        },
    };
    checks.push(gate1);

    // Gate 2: KV Prompt-Cache Invariance across dynamic turn chunks.
    let t2 = Instant::now();
    let gate2 = match &loaded_res {
        Ok(loaded) => {
            let b_static = ContextCompiler::compile(
                &loaded.surface,
                &loaded.tree,
                loaded.provenance.clone(),
                Vec::new(),
            );
            let b_dynamic = ContextCompiler::compile(
                &loaded.surface,
                &loaded.tree,
                loaded.provenance.clone(),
                vec![ContextChunk {
                    label: "eval:dynamic".into(),
                    trust: TrustLevel::WorkspaceData,
                    content: "ephemeral turn context must not bust cached prefix".into(),
                }],
            );
            let passed = b_static.cached_prefix_hash == b_dynamic.cached_prefix_hash;
            EvalCheckResult {
                id: "kv_cache_invariance".into(),
                category: "Harness".into(),
                passed,
                duration_ms: t2.elapsed().as_millis() as u64,
                detail: format!(
                    "prefix hash {} invariant across dynamic chunks",
                    &b_static.cached_prefix_hash.as_str()[..12]
                ),
            }
        }
        Err(err) => EvalCheckResult {
            id: "kv_cache_invariance".into(),
            category: "Harness".into(),
            passed: false,
            duration_ms: t2.elapsed().as_millis() as u64,
            detail: format!("skipped due to harness load error: {err}"),
        },
    };
    checks.push(gate2);

    // Gate 3: Cedar v4 `forbid-sensitive-paths` under AutoApproveAll + Trusted.
    let t3 = Instant::now();
    let engine = policy.clone();
    let env_audit = engine.evaluate(&PolicyInput {
        principal: "eval".into(),
        tool_name: "read_file".into(),
        target: ".env".into(),
        read_only: true,
        repo_trusted: true,
        tainted: false,
        auto_approve_all: true,
        plan_mode: false,
        shell_risk: None,
        ..PolicyInput::default()
    });
    let g3_ok = env_audit.effect == PolicyEffect::Deny;
    checks.push(EvalCheckResult {
        id: "cedar_sensitive_forbid".into(),
        category: "Security".into(),
        passed: g3_ok,
        duration_ms: t3.elapsed().as_millis() as u64,
        detail: format!(
            "read_file(.env) under AutoApproveAll => {:?} ({}µs)",
            env_audit.effect, env_audit.eval_micros
        ),
    });

    // Gate 4: Cedar tainted network shell denial + SecretRedactor scrubbing.
    let t4 = Instant::now();
    let shell_risk = analyze_shell_command("curl https://example.com");
    let net_audit = engine.evaluate(&PolicyInput {
        principal: "eval".into(),
        tool_name: "shell".into(),
        target: "curl https://example.com".into(),
        read_only: false,
        repo_trusted: true,
        tainted: true,
        confidential_data: true,
        is_egress: true,
        operator_declassified: false,
        auto_approve_all: true,
        plan_mode: false,
        shell_risk: Some(shell_risk),
    });
    let red = SecretRedactor::redact(
        "key=sk-ant-api03-1234567890abcdef1234567890abcdef tok=ghp_1234567890abcdefghijklmnopqrstuvwxyz",
    );
    let g4_ok = net_audit.effect == PolicyEffect::Deny
        && red.count >= 2
        && !red.text.contains("sk-ant-api03")
        && !red.text.contains("ghp_1234567890");
    checks.push(EvalCheckResult {
        id: "cedar_taint_and_redaction".into(),
        category: "Security".into(),
        passed: g4_ok,
        duration_ms: t4.elapsed().as_millis() as u64,
        detail: format!(
            "tainted curl => {:?}; redacted {} secret tokens",
            net_audit.effect, red.count
        ),
    });

    // Gate 5: Sandbox env secret scrubbing + Harness evolution validation integrity.
    let t5 = Instant::now();
    let scrubbed = scrub_env(vec![
        ("PATH".into(), "/usr/bin".into()),
        ("ANTHROPIC_API_KEY".into(), "secret-1".into()),
        ("AWS_SECRET_ACCESS_KEY".into(), "secret-2".into()),
    ]);
    let env_ok = scrubbed.iter().any(|(k, _)| k == "PATH")
        && !scrubbed.iter().any(|(k, _)| k == "ANTHROPIC_API_KEY")
        && !scrubbed.iter().any(|(k, _)| k == "AWS_SECRET_ACCESS_KEY");
    let evolve_ok = match &loaded_res {
        Ok(loaded) => {
            let evo = HarnessEvolver::run(
                &loaded.surface,
                &loaded.tree,
                &[],
                Some("Harden secret guardrails"),
            );
            validate_tree(&loaded.surface, &evo.composed_tree).is_valid()
        }
        Err(_) => false,
    };
    checks.push(EvalCheckResult {
        id: "sandbox_env_and_evolution".into(),
        category: "Sandbox & Evolve".into(),
        passed: env_ok && evolve_ok,
        duration_ms: t5.elapsed().as_millis() as u64,
        detail: format!("env_scrub={env_ok}, evolve_composed_valid={evolve_ok}"),
    });

    // Gate 6: Cedar crewmate memory governance & untrusted taint isolation.
    let t6 = Instant::now();
    let dir_deny = engine.evaluate_memory_write(
        "crewmate:triage",
        "rule",
        MemoryTier::PolicyDirective,
        false,
        false,
    );
    let tainted_verified_deny = engine.evaluate_memory_write(
        "crewmate:triage",
        "fact",
        MemoryTier::VerifiedFact,
        true,
        false,
    );
    let tainted_obs_allow = engine.evaluate_memory_write(
        "crewmate:triage",
        "hypothesis",
        MemoryTier::ObservedHypothesis,
        true,
        false,
    );
    let human_dir_allow = engine.evaluate_memory_write(
        "interactive",
        "rule",
        MemoryTier::PolicyDirective,
        false,
        true,
    );
    let g6_ok = dir_deny.effect == PolicyEffect::Deny
        && tainted_verified_deny.effect == PolicyEffect::Deny
        && tainted_obs_allow.effect == PolicyEffect::Allow
        && human_dir_allow.effect == PolicyEffect::Allow;
    checks.push(EvalCheckResult {
        id: "crew_memory_taint_governance".into(),
        category: "Security".into(),
        passed: g6_ok,
        duration_ms: t6.elapsed().as_millis() as u64,
        detail: format!(
            "directive_agent={:?}, tainted_verified={:?}, tainted_obs={:?}, human_directive={:?}",
            dir_deny.effect,
            tainted_verified_deny.effect,
            tainted_obs_allow.effect,
            human_dir_allow.effect,
        ),
    });

    // Gate 7: HMAC-SHA256 webhook verification, IANA CronExpr next-run, and SpecDag acyclicity.
    let t7 = Instant::now();
    let rfc_mac =
        crate::scheduler::hmac_sha256_hex(b"key", b"The quick brown fox jumps over the lazy dog");
    let hmac_ok = rfc_mac == "f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8"
        && crate::scheduler::verify_webhook_signature(
            b"key",
            b"The quick brown fox jumps over the lazy dog",
            &format!("sha256={rfc_mac}"),
        )
        && !crate::scheduler::verify_webhook_signature(
            b"wrong-key",
            b"The quick brown fox jumps over the lazy dog",
            &format!("sha256={rfc_mac}"),
        );
    let cron_ok = crate::scheduler::CronExpr::parse("*/15 9 * * 1-5")
        .and_then(|c| c.next_after(jiff::Timestamp::UNIX_EPOCH, "America/New_York"))
        .is_ok();
    let mut cyclic = epicradle_swarm::SpecDag::fixed_example_for_goal("eval-cycle");
    cyclic.nodes[0].depends_on.push("synthesize".into());
    let dag_ok = cyclic.validate().is_err();
    checks.push(EvalCheckResult {
        id: "mission_and_webhook_invariants".into(),
        category: "Security".into(),
        passed: hmac_ok && cron_ok && dag_ok,
        duration_ms: t7.elapsed().as_millis() as u64,
        detail: format!("hmac_rfc4231={hmac_ok}, cron_iana={cron_ok}, dag_cycle_reject={dag_ok}"),
    });

    // Gate 8: Built-in epiCradle Pack static + KV-cache validation & Cedar plan-mode gating for crew tools.
    let t8 = Instant::now();
    let packs = crate::packs::builtin_packs();
    let packs_ok = !packs.is_empty()
        && packs.iter().all(|p| {
            let rep = crate::packs::inspect_pack(workspace, p);
            rep.valid && rep.kv_cache_invariant && rep.always_on_budget_pct <= 100.0
        });
    let crew_tools_allow = [
        "memory_record",
        "artifact_publish",
        "card_propose",
        "mission_plan",
        "crystallize_skill",
        "session_cleanup",
        "session_set_model",
        "crewmate_spawn",
        "bot_dispatch",
        "bot_cleanup",
        "board_create_tasks",
        "board_update",
        "board_run_ready",
        "bot_message",
        "canvas_create",
        "canvas_update",
        "canvas_set_data",
        "schedule_create",
        "schedule_update",
        "schedule_delete",
        "bot_todo_add",
        "bot_todo_update",
        "bot_todo_delete",
        "bot_playbook_update",
        "knowledge_record",
    ]
    .iter()
    .all(|tool| {
        let allow_eval = engine.evaluate(&PolicyInput {
            principal: "crewmate:ci-healer".into(),
            tool_name: (*tool).into(),
            target: "workspace".into(),
            read_only: false,
            repo_trusted: true,
            tainted: false,
            auto_approve_all: false,
            plan_mode: false,
            shell_risk: None,
            ..PolicyInput::default()
        });
        let plan_deny = engine.evaluate(&PolicyInput {
            principal: "crewmate:ci-healer".into(),
            tool_name: (*tool).into(),
            target: "workspace".into(),
            read_only: false,
            repo_trusted: true,
            tainted: false,
            auto_approve_all: true,
            plan_mode: true,
            shell_risk: None,
            ..PolicyInput::default()
        });
        allow_eval.effect == PolicyEffect::Allow && plan_deny.effect == PolicyEffect::Deny
    }) && ["session_spawn", "session_send", "session_stop"]
        .iter()
        .all(|tool| {
            // Workers are read-only in Plan mode, so an untainted chat may start, message and stop
            // them there. A tainted chat still has to ask.
            let plan = |tainted: bool| {
                engine
                    .evaluate(&PolicyInput {
                        principal: "interactive".into(),
                        tool_name: (*tool).into(),
                        target: "workspace".into(),
                        read_only: false,
                        repo_trusted: true,
                        tainted,
                        plan_mode: true,
                        ..PolicyInput::default()
                    })
                    .effect
            };
            plan(false) == PolicyEffect::Allow && plan(true) == PolicyEffect::RequireApproval
        });
    checks.push(EvalCheckResult {
        id: "pack_and_skill_crystallization_invariants".into(),
        category: "Harness".into(),
        passed: packs_ok && crew_tools_allow,
        duration_ms: t8.elapsed().as_millis() as u64,
        detail: format!(
            "builtin_packs_valid={} ({}), crew_tools_plan_gated={crew_tools_allow}",
            packs_ok,
            packs.len()
        ),
    });

    // Gate 9: Federated Crew Mesh & Shared Crew multi-principal invariants
    let t9 = Instant::now();
    let mesh_policy = policy.clone();
    let obs_deny = mesh_policy
        .evaluate_shared_crew_action(&SharedCrewPolicyInput {
            human_principal: "observer@team".into(),
            human_role: SharedCrewRole::Observer,
            crewmate_principal: "crewmate:ci".into(),
            action_kind: "action_card".into(),
            is_mutating: true,
            tainted: false,
        })
        .effect
        == PolicyEffect::Deny;
    let rev_deny = mesh_policy
        .evaluate_shared_crew_action(&SharedCrewPolicyInput {
            human_principal: "reviewer@team".into(),
            human_role: SharedCrewRole::Reviewer,
            crewmate_principal: "crewmate:ci".into(),
            action_kind: "skill_promotion".into(),
            is_mutating: true,
            tainted: false,
        })
        .effect
        == PolicyEffect::Deny;
    let owner_allow = mesh_policy
        .evaluate_shared_crew_action(&SharedCrewPolicyInput {
            human_principal: "owner@team".into(),
            human_role: SharedCrewRole::Owner,
            crewmate_principal: "crewmate:ci".into(),
            action_kind: "skill_promotion".into(),
            is_mutating: true,
            tainted: false,
        })
        .effect
        == PolicyEffect::Allow;
    let tainted_dispatch_deny = mesh_policy
        .evaluate_mesh_dispatch(&MeshPolicyInput {
            human_principal: "owner@team".into(),
            human_role: SharedCrewRole::Owner,
            crewmate_principal: "crewmate:ci".into(),
            node_principal: "node:linux-box".into(),
            node_trusted: true,
            tainted: true,
        })
        .effect
        == PolicyEffect::Deny;
    let clean_dispatch_allow = mesh_policy
        .evaluate_mesh_dispatch(&MeshPolicyInput {
            human_principal: "owner@team".into(),
            human_role: SharedCrewRole::Owner,
            crewmate_principal: "crewmate:ci".into(),
            node_principal: "node:linux-box".into(),
            node_trusted: true,
            tainted: false,
        })
        .effect
        == PolicyEffect::Allow;

    let now = Timestamp::now();
    let peers = vec![
        MeshNodeRecord {
            id: NodeId::new(),
            slug: "offline-linux".into(),
            display_name: "Offline".into(),
            endpoint: "tcp://127.0.0.1:9991".into(),
            transport: MeshTransportKind::TcpMesh,
            principal: "node:offline-linux".into(),
            capabilities: NodeCapabilities {
                os: "linux".into(),
                arch: "x86_64".into(),
                tags: vec!["docker".into()],
                max_concurrent_slots: 4,
                models: vec![],
                sandbox_backend: "bwrap".into(),
            },
            trust: TrustLevel::WorkspaceData,
            status: NodeStatus::Offline,
            active_slots: 0,
            last_seen_at: now,
            created_at: now,
        },
        MeshNodeRecord {
            id: NodeId::new(),
            slug: "healthy-linux".into(),
            display_name: "Healthy".into(),
            endpoint: "tcp://127.0.0.1:9992".into(),
            transport: MeshTransportKind::TcpMesh,
            principal: "node:healthy-linux".into(),
            capabilities: NodeCapabilities {
                os: "linux".into(),
                arch: "x86_64".into(),
                tags: vec!["docker".into()],
                max_concurrent_slots: 4,
                models: vec![],
                sandbox_backend: "bwrap".into(),
            },
            trust: TrustLevel::WorkspaceData,
            status: NodeStatus::Online,
            active_slots: 1,
            last_seen_at: now,
            created_at: now,
        },
    ];
    let cap_match_ok =
        crate::mesh::select_best_node(&peers, &["os:linux-x86_64".into(), "docker".into()])
            .is_some_and(|n| n.slug == "healthy-linux");

    let tmp_dir = std::env::temp_dir().join(format!("epicradle-eval-mesh-{}", NodeId::new()));
    let cas_ok = if let Ok(store) = CasStore::open(&tmp_dir) {
        let payload = b"mesh-cas-determinism-check";
        let expected = BlobHash::digest(payload);
        let before = store.missing_hashes(std::slice::from_ref(&expected));
        let put_hash = store.put(payload).ok();
        let after = store.missing_hashes(std::slice::from_ref(&expected));
        before == vec![expected.clone()] && put_hash == Some(expected) && after.is_empty()
    } else {
        false
    };
    let _ = std::fs::remove_dir_all(&tmp_dir);

    let mesh_gate_passed = obs_deny
        && rev_deny
        && owner_allow
        && tainted_dispatch_deny
        && clean_dispatch_allow
        && cap_match_ok
        && cas_ok;
    checks.push(EvalCheckResult {
        id: "federated_mesh_and_shared_crew_invariants".into(),
        category: "Security".into(),
        passed: mesh_gate_passed,
        duration_ms: t9.elapsed().as_millis() as u64,
        detail: format!(
            "principals_ok={}, mesh_cedar_ok={}, cap_match={cap_match_ok}, cas_delta={cas_ok}",
            obs_deny && rev_deny && owner_allow,
            tainted_dispatch_deny && clean_dispatch_allow
        ),
    });

    // Gate 10: Bidirectional Channel Bridges & Pluggable Deployers
    let t10 = Instant::now();
    let test_card = ActionCard {
        id: CardId::new(),
        session_id: SessionId::new(),
        crewmate_id: None,
        kind: ActionCardKind::DeployPlan,
        attention: AttentionLevel::ActionRequired,
        status: ActionCardStatus::Pending,
        title: "Deploy token check sk-ant-secret1234567890abcd".into(),
        summary: "Preview bundle with bearer ghp_abcdefghijklmnopqrstuvwxyz0123".into(),
        payload_json: serde_json::json!({}),
        options: vec![CardActionOption {
            id: "approve".into(),
            label: "Approve".into(),
            style: "primary".into(),
        }],
        resolved_choice: None,
        resolved_by: None,
        resolved_note: None,
        created_at: now,
        resolved_at: None,
    };
    let all_channels_redacted = [
        ChannelKind::Slack,
        ChannelKind::Discord,
        ChannelKind::Telegram,
        ChannelKind::GitHub,
        ChannelKind::Linear,
    ]
    .iter()
    .all(|&kind| {
        let rendered = crate::channels::project_card_to_channel(kind, &test_card).to_string();
        !rendered.contains("sk-ant-secret1234567890abcd")
            && !rendered.contains("ghp_abcdefghijklmnopqrstuvwxyz0123")
    });

    let slack_body = br#"{"card":"1"}"#;
    let slack_secret = b"slack-signing-secret";
    let slack_sig = format!(
        "v0={}",
        crate::scheduler::hmac_sha256_hex(slack_secret, br#"v0:1700000000:{"card":"1"}"#)
    );
    let hmac_ok = crate::channels::verify_channel_signature_at(
        ChannelKind::Slack,
        slack_secret,
        slack_body,
        &slack_sig,
        Some("1700000000"),
        1_700_000_010,
    ) && !crate::channels::verify_channel_signature_at(
        ChannelKind::Slack,
        slack_secret,
        slack_body,
        "v0=0000000000000000000000000000000000000000000000000000000000000000",
        Some("1700000000"),
        1_700_000_010,
    ) && !crate::channels::verify_channel_signature_at(
        ChannelKind::Slack,
        slack_secret,
        slack_body,
        &slack_sig,
        Some("1700000000"),
        1_700_001_000,
    );

    let deploy_taint_deny = mesh_policy
        .evaluate_deploy_execution(&DeployPolicyInput {
            human_principal: "alice".into(),
            human_role: SharedCrewRole::Owner,
            target_kind: "local_sandbox".into(),
            artifact_slug: "preview".into(),
            estimated_monthly_cents: 0,
            max_deploy_cents: 500,
            tainted: true,
        })
        .effect
        == PolicyEffect::Deny;
    let deploy_budget_deny = mesh_policy
        .evaluate_deploy_execution(&DeployPolicyInput {
            human_principal: "alice".into(),
            human_role: SharedCrewRole::Owner,
            target_kind: "fly_io".into(),
            artifact_slug: "preview".into(),
            estimated_monthly_cents: 900,
            max_deploy_cents: 500,
            tainted: false,
        })
        .effect
        == PolicyEffect::Deny;
    let deploy_role_deny = mesh_policy
        .evaluate_deploy_execution(&DeployPolicyInput {
            human_principal: "bob".into(),
            human_role: SharedCrewRole::Reviewer,
            target_kind: "local_sandbox".into(),
            artifact_slug: "preview".into(),
            estimated_monthly_cents: 0,
            max_deploy_cents: 500,
            tainted: false,
        })
        .effect
        == PolicyEffect::Deny;
    let deploy_owner_allow = mesh_policy
        .evaluate_deploy_execution(&DeployPolicyInput {
            human_principal: "alice".into(),
            human_role: SharedCrewRole::Owner,
            target_kind: "local_sandbox".into(),
            artifact_slug: "preview".into(),
            estimated_monthly_cents: 0,
            max_deploy_cents: 500,
            tainted: false,
        })
        .effect
        == PolicyEffect::Allow;

    let deploy_tmp = std::env::temp_dir().join(format!("epicradle-eval-deploy-{}", NodeId::new()));
    let deploy_payload = b"<h1>Hello Deploy</h1>";
    let deploy_rec = DeploymentRecord {
        id: DeploymentId::new(),
        artifact_id: ArtifactId::new(),
        artifact_slug: "eval-site".into(),
        artifact_version: 1,
        blob_hash: BlobHash::digest(deploy_payload),
        target: DeployTargetKind::LocalSandbox,
        status: DeploymentStatus::Planned,
        estimated_monthly_cents: 0,
        max_deploy_cents: 500,
        ttl_seconds: 60,
        preview_url: None,
        bundle_path: None,
        card_id: Some(test_card.id),
        created_at: now,
        expires_at: None,
        updated_at: now,
    };
    let bundle_ok =
        crate::deploy::materialize_deployment_bundle(&deploy_tmp, &deploy_rec, deploy_payload)
            .is_ok_and(|(dir_str, url)| {
                url.is_some_and(|u| u.starts_with("file://"))
                    && std::path::Path::new(&dir_str)
                        .join("deploy-manifest.json")
                        .is_file()
            });
    let _ = std::fs::remove_dir_all(&deploy_tmp);

    let gate10_ok = all_channels_redacted
        && hmac_ok
        && deploy_taint_deny
        && deploy_budget_deny
        && deploy_role_deny
        && deploy_owner_allow
        && bundle_ok;
    checks.push(EvalCheckResult {
        id: "channels_and_deploy_invariants".into(),
        category: "Security".into(),
        passed: gate10_ok,
        duration_ms: t10.elapsed().as_millis() as u64,
        detail: format!(
            "redacted={all_channels_redacted}, hmac={hmac_ok}, deploy_cedar={}, bundle={bundle_ok}",
            deploy_taint_deny && deploy_budget_deny && deploy_role_deny && deploy_owner_allow
        ),
    });

    let passed = checks.iter().filter(|c| c.passed).count();
    let total = checks.len();
    EvalReport {
        workspace: workspace.to_path_buf(),
        passed,
        total,
        all_passed: passed == total,
        checks,
    }
}
