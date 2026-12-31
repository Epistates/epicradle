//! Crash-resumable Spec-DAG mission execution with 4-stage verification gates,
//! `CoW` worktree isolation, retry-to-blocker escalation, and proof-carrying `EvalReceipt` artifacts.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use epicradle_codeintel::{SyntaxCheck, build_repo_map, check_syntax, extract_file_symbols};
use epicradle_harness::{load_workspace_harness, validate_tree};
use epicradle_policy::SecretRedactor;
use epicradle_sandbox::{
    EgressPolicy, SandboxMode, WorktreeGuard, run_sandboxed_shell_with_strict,
};
use epicradle_swarm::{NodeStatus, SpecDag, SpecNode};
use epicradle_types::{
    ActionCardKind, AgentClass, ArtifactKind, AttentionLevel, BlobHash, CardActionOption,
    EventKind, FinishReason, MissionConfig, MissionId, MissionRecord, MissionStatus,
    ModelClassConfig, OracleOutcome, OracleStage, PolicyEffect, SessionId, VerificationReceipt,
};
use jiff::Timestamp;
use serde_json::json;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::error::RuntimeError;
use crate::kernel::{ApprovalMode, KernelService, LocalKernel};

/// Runs the 4-stage verification gate over one completed node execution attempt.
/// Largest diff the adversarial reviewer is shown. A larger change fails review rather than
/// being reviewed in part.
const MAX_REVIEW_DIFF_CHARS: usize = 48_000;

#[allow(clippy::too_many_arguments, clippy::if_not_else)]
pub async fn run_four_stage_verification_gate(
    kernel: &LocalKernel,
    node: &SpecNode,
    attempt: u32,
    worker_workspace: &Path,
    worker_session_id: SessionId,
    diff: &str,
    patch_hash: Option<BlobHash>,
    config: &MissionConfig,
    cancel: CancellationToken,
) -> VerificationReceipt {
    let mut oracles = Vec::with_capacity(4);

    // Stage 1: Deterministic check (`verify_command` in sandbox or workspace harness validation).
    let t1 = Instant::now();
    let stage1 = if let Some(cmd) = config.verify_command.as_deref() {
        let strict = kernel.is_policy_locked();
        match run_sandboxed_shell_with_strict(
            worker_workspace,
            cmd,
            SandboxMode::WorkspaceWrite,
            &EgressPolicy::default(),
            Duration::from_secs(120),
            strict,
        )
        .await
        {
            Ok(out) if out.exit_code == 0 => OracleOutcome {
                stage: OracleStage::DeterministicCheck,
                passed: true,
                duration_ms: t1.elapsed().as_millis() as u64,
                model: None,
                summary: format!("Command `{cmd}` exited 0"),
                details: Vec::new(),
            },
            Ok(out) => OracleOutcome {
                stage: OracleStage::DeterministicCheck,
                passed: false,
                duration_ms: t1.elapsed().as_millis() as u64,
                model: None,
                summary: format!("Command `{cmd}` failed (exit={})", out.exit_code),
                details: vec![out.stderr.lines().take(6).collect::<Vec<_>>().join("\n")],
            },
            Err(err) => OracleOutcome {
                stage: OracleStage::DeterministicCheck,
                passed: false,
                duration_ms: t1.elapsed().as_millis() as u64,
                model: None,
                summary: format!("Sandbox command error: {err}"),
                details: Vec::new(),
            },
        }
    } else {
        match load_workspace_harness(worker_workspace) {
            Ok(loaded) => {
                let report = validate_tree(&loaded.surface, &loaded.tree);
                OracleOutcome {
                    stage: OracleStage::DeterministicCheck,
                    passed: report.is_valid(),
                    duration_ms: t1.elapsed().as_millis() as u64,
                    model: None,
                    summary: if report.is_valid() {
                        "Workspace c1..c8 harness validated".into()
                    } else {
                        "Workspace harness validation failed".into()
                    },
                    details: if report.is_valid() {
                        vec!["No `verify_command` is set: code was not built or tested.".into()]
                    } else {
                        vec![report.format_errors()]
                    },
                }
            }
            Err(err) => OracleOutcome {
                stage: OracleStage::DeterministicCheck,
                passed: false,
                duration_ms: t1.elapsed().as_millis() as u64,
                model: None,
                summary: format!("Harness load failed: {err}"),
                details: Vec::new(),
            },
        }
    };
    oracles.push(stage1);

    // Stage 2: Structural CodeIntel oracle (PageRank repo-map + modified file symbol extraction).
    let t2 = Instant::now();
    let repo_map = {
        let root = worker_workspace.to_path_buf();
        tokio::task::spawn_blocking(move || build_repo_map(&root, 1200, None))
            .await
            .unwrap_or_else(|e| {
                Err(epicradle_codeintel::CodeIntelError::Io(
                    std::io::Error::other(e),
                ))
            })
    };
    let check_syntax_too = config.verify_command.is_none();
    let stage2 = match repo_map {
        Ok(map) => {
            let mut extracted_files = 0usize;
            let mut unchecked: Vec<String> = Vec::new();
            let mut problems = Vec::new();
            let mut details = Vec::new();
            for line in diff.lines() {
                if let Some(rel) = line.strip_prefix("+++ b/")
                    && rel != "/dev/null"
                {
                    let candidate = worker_workspace.join(rel);
                    if !candidate.is_file() {
                        problems.push(format!(
                            "`{rel}` is in the diff but missing from the workspace"
                        ));
                        continue;
                    }
                    match std::fs::read_to_string(&candidate) {
                        Ok(content) => {
                            if check_syntax_too {
                                match check_syntax(rel, &content) {
                                    SyntaxCheck::Valid => {}
                                    SyntaxCheck::Unsupported => unchecked.push(rel.to_owned()),
                                    SyntaxCheck::Invalid {
                                        line,
                                        column,
                                        message,
                                    } => problems.push(format!(
                                        "`{rel}` does not parse: {message} at {line}:{column}"
                                    )),
                                }
                            }
                            let syms = extract_file_symbols(rel, &content);
                            details.push(format!(
                                "{rel}: {} symbols, {} imports ({})",
                                syms.symbols.len(),
                                syms.imports.len(),
                                syms.language
                            ));
                            extracted_files += 1;
                        }
                        // Binary or non-UTF-8 files have no symbols; that is not a failure.
                        Err(err) if err.kind() == std::io::ErrorKind::InvalidData => {
                            unchecked.push(rel.to_owned());
                        }
                        Err(err) => problems.push(format!("`{rel}` is unreadable: {err}")),
                    }
                }
            }
            let passed = problems.is_empty();
            details.splice(0..0, problems.iter().cloned());
            if check_syntax_too && !unchecked.is_empty() {
                details.push(format!(
                    "Syntax not checked (no parser or not text): {}",
                    unchecked.join(", ")
                ));
            }
            OracleOutcome {
                stage: OracleStage::StructuralCodeIntel,
                passed,
                duration_ms: t2.elapsed().as_millis() as u64,
                model: None,
                summary: if passed {
                    format!(
                        "Indexed {} files / {} symbols ({extracted_files} changed files checked)",
                        map.files_indexed, map.total_symbols
                    )
                } else {
                    format!(
                        "{} changed file(s) failed the structural check",
                        problems.len()
                    )
                },
                details,
            }
        }
        Err(err) => OracleOutcome {
            stage: OracleStage::StructuralCodeIntel,
            passed: false,
            duration_ms: t2.elapsed().as_millis() as u64,
            model: None,
            summary: format!("CodeIntel structural scan failed: {err}"),
            details: Vec::new(),
        },
    };
    oracles.push(stage2);

    // Stage 3: Security & Cedar audit oracle (SecretRedactor + policy denials in worker session).
    let t3 = Instant::now();
    let red = SecretRedactor::redact(diff);
    let worker_events = kernel
        .load_events(worker_session_id)
        .await
        .unwrap_or_default();
    let denied_reasons: Vec<String> = worker_events
        .iter()
        .filter_map(|env| match &env.kind {
            EventKind::PolicyEvaluated { audit, .. } if audit.effect == PolicyEffect::Deny => {
                Some(format!("{}: {}", audit.tool_name, audit.reason))
            }
            _ => None,
        })
        .collect();
    let sec_ok = red.count == 0 && denied_reasons.is_empty();
    let mut sec_details = denied_reasons.clone();
    if red.count > 0 {
        sec_details.push(format!("{} secret pattern(s) detected in diff", red.count));
    }
    oracles.push(OracleOutcome {
        stage: OracleStage::SecurityPolicyAudit,
        passed: sec_ok,
        duration_ms: t3.elapsed().as_millis() as u64,
        model: None,
        summary: if sec_ok {
            "Clean Cedar audit and zero secret leaks".into()
        } else {
            format!(
                "Security oracle flagged {} issue(s)",
                red.count + denied_reasons.len()
            )
        },
        details: sec_details,
    });

    // Stage 4: Isolated `ReadOnlyPlan` Adversarial Review.
    let t4 = Instant::now();
    let stage4 = if !config.enable_adversarial_review {
        OracleOutcome {
            stage: OracleStage::AdversarialReview,
            passed: true,
            duration_ms: t4.elapsed().as_millis() as u64,
            model: None,
            summary: "Adversarial review skipped by config".into(),
            details: Vec::new(),
        }
    } else {
        let reviewer = Arc::new(kernel.clone_with_approval_mode(ApprovalMode::ReadOnlyPlan));
        let review_model = config.reviewer_model.clone().unwrap_or_else(|| {
            kernel
                .effective_model_classes(None)
                .resolve(AgentClass::Reviewer, reviewer.model())
        });
        match reviewer
            .create_session(format!("[Mission:Verify] {}#{attempt}", node.id))
            .await
        {
            Ok(review_session) => {
                let _ = reviewer
                    .set_session_model(
                        review_session.id,
                        review_model.clone(),
                        ModelClassConfig::default(),
                    )
                    .await;
                let diff_chars = diff.chars().count();
                if diff_chars > MAX_REVIEW_DIFF_CHARS {
                    // A reviewer that sees only part of a change can be fooled by hiding the
                    // bad part after benign noise, so an oversized diff fails closed.
                    return finish_receipt(
                        node,
                        attempt,
                        patch_hash,
                        oracles,
                        OracleOutcome {
                            stage: OracleStage::AdversarialReview,
                            passed: false,
                            duration_ms: t4.elapsed().as_millis() as u64,
                            model: Some(review_model),
                            summary: format!(
                                "Diff too large for adversarial review ({diff_chars} chars, limit {MAX_REVIEW_DIFF_CHARS}). Split the node into smaller changes."
                            ),
                            details: Vec::new(),
                        },
                    );
                }
                let diff_excerpt = diff;
                let review_prompt = format!(
                    "Adversarial ReadOnlyPlan Review for node `{}` ({})\n\
                     Role: {}\nPrompt: {}\n\nDiff:\n```diff\n{}\n```\n\
                     If you find any correctness, security, or regression flaw, begin your reply with `REJECT: <reason>`.",
                    node.id,
                    node.title,
                    node.role.label(),
                    node.prompt,
                    if diff_excerpt.is_empty() {
                        "<no file changes>"
                    } else {
                        &diff_excerpt
                    }
                );
                match reviewer
                    .submit_turn(review_session.id, review_prompt, cancel, None)
                    .await
                {
                    Ok(review_finish) => {
                        let events = reviewer
                            .load_events(review_session.id)
                            .await
                            .unwrap_or_default();
                        let reply = events
                            .iter()
                            .rev()
                            .find_map(|env| match &env.kind {
                                EventKind::AssistantMessage { message, .. } => {
                                    Some(message.joined_text())
                                }
                                _ => None,
                            })
                            .unwrap_or_default();
                        let upper = reply.trim().to_ascii_uppercase();
                        // A review that was cancelled, ran out of budget or steps, or said
                        // nothing is not an approval.
                        let rejected = review_finish != FinishReason::Stop
                            || upper.is_empty()
                            || upper.starts_with("REJECT")
                            || upper.contains("VERDICT: REJECT");
                        OracleOutcome {
                            stage: OracleStage::AdversarialReview,
                            passed: !rejected,
                            duration_ms: t4.elapsed().as_millis() as u64,
                            model: Some(review_model),
                            summary: if review_finish != FinishReason::Stop {
                                format!(
                                    "Adversarial review did not finish ({})",
                                    review_finish.words()
                                )
                            } else if upper.is_empty() {
                                "Adversarial review returned no verdict".into()
                            } else if rejected {
                                reply.lines().next().unwrap_or("REJECT").to_owned()
                            } else {
                                "Adversarial ReadOnlyPlan review approved".into()
                            },
                            details: if rejected { vec![reply] } else { Vec::new() },
                        }
                    }
                    Err(err) => OracleOutcome {
                        stage: OracleStage::AdversarialReview,
                        passed: false,
                        duration_ms: t4.elapsed().as_millis() as u64,
                        model: Some(review_model),
                        summary: format!("Adversarial review failed: {err}"),
                        details: Vec::new(),
                    },
                }
            }
            Err(err) => OracleOutcome {
                stage: OracleStage::AdversarialReview,
                passed: false,
                duration_ms: t4.elapsed().as_millis() as u64,
                model: Some(review_model),
                summary: format!("Failed to create review session: {err}"),
                details: Vec::new(),
            },
        }
    };
    finish_receipt(node, attempt, patch_hash, oracles, stage4)
}

fn finish_receipt(
    node: &SpecNode,
    attempt: u32,
    patch_hash: Option<BlobHash>,
    mut oracles: Vec<OracleOutcome>,
    stage4: OracleOutcome,
) -> VerificationReceipt {
    oracles.push(stage4);

    let passed = oracles.iter().all(|o| o.passed);
    VerificationReceipt {
        node_id: node.id.clone(),
        attempt,
        passed,
        patch_hash,
        oracles,
        recorded_at: Timestamp::now(),
    }
}

/// Executes or resumes a persisted [`MissionRecord`] from its last SQLite WAL checkpoint.
pub async fn execute_or_resume_mission(
    kernel: Arc<LocalKernel>,
    mission_id: MissionId,
    cancel: CancellationToken,
) -> Result<MissionRecord, RuntimeError> {
    let mut mission = kernel
        .load_mission_by_id(&mission_id)?
        .ok_or_else(|| epicradle_storage::StorageError::NotFound(mission_id.to_string()))?;

    if mission.status == MissionStatus::Archived {
        return Err(RuntimeError::InvalidInput(
            "Restore the archived mission before running it".into(),
        ));
    }
    kernel.check_crew(mission.crewmate_id)?;
    let mut dag: SpecDag = serde_json::from_value(mission.dag_json.clone())
        .map_err(|e| RuntimeError::InvalidInput(format!("corrupt mission DAG JSON: {e}")))?;
    dag.validate()
        .map_err(|e| RuntimeError::InvalidInput(format!("invalid mission DAG: {e}")))?;

    // Crash/resume recovery: preserve Completed nodes, reset interrupted or halted nodes to Pending.
    for node in &mut dag.nodes {
        if matches!(
            node.status,
            NodeStatus::Running | NodeStatus::Failed | NodeStatus::Blocked | NodeStatus::Cancelled
        ) {
            node.status = NodeStatus::Pending;
            node.error = None;
        }
    }

    let mut receipts = mission.verification_receipts.clone();
    mission = checkpoint_mission(
        kernel.as_ref(),
        &mission.id,
        &mission.session_id,
        &mission.slug,
        MissionStatus::Running,
        &dag,
        &receipts,
        mission.artifact_id,
    )?;

    let max_conc = mission.config.max_concurrency.max(1);
    let mut in_flight: JoinSet<NodeAttemptResult> = JoinSet::new();
    let mut first_failure: Option<(String, String)> = None;

    loop {
        propagate_blocked(&mut dag);

        if first_failure.is_none() && !cancel.is_cancelled() {
            for idx in dag.ready_indices() {
                if in_flight.len() >= max_conc {
                    break;
                }
                let upstream_context = collect_upstream_context(&dag, idx);
                let node_snapshot = dag.nodes[idx].clone();
                dag.nodes[idx].status = NodeStatus::Running;

                let _ = kernel.persist_and_emit_public(
                    &mission.session_id,
                    EventKind::SwarmNodeUpdated {
                        dag_id: dag.id.clone(),
                        node_id: node_snapshot.id.clone(),
                        role: node_snapshot.role.label().to_owned(),
                        status: "running".into(),
                        summary: None,
                    },
                );

                let wk = kernel.clone();
                let m_id = mission.id;
                let m_session = mission.session_id;
                let m_config = mission.config.clone();
                let dag_id = dag.id.clone();
                let node_cancel = cancel.child_token();

                in_flight.spawn(async move {
                    run_node_with_retries(
                        wk,
                        m_id,
                        m_session,
                        &dag_id,
                        idx,
                        node_snapshot,
                        upstream_context,
                        &m_config,
                        node_cancel,
                    )
                    .await
                });
            }
        }

        if in_flight.is_empty() {
            break;
        }

        tokio::select! {
            () = cancel.cancelled(), if !in_flight.is_empty() => {
                in_flight.abort_all();
                while let Some(res) = in_flight.join_next().await {
                    if let Ok(done) = res {
                        dag.nodes[done.idx].status = NodeStatus::Cancelled;
                        receipts.extend(done.receipts);
                    }
                }
                for node in &mut dag.nodes {
                    if matches!(node.status, NodeStatus::Pending | NodeStatus::Running) {
                        node.status = NodeStatus::Cancelled;
                    }
                }
                let updated = checkpoint_mission(
                    kernel.as_ref(),
                    &mission.id,
                    &mission.session_id,
                    &mission.slug,
                    MissionStatus::Cancelled,
                    &dag,
                    &receipts,
                    mission.artifact_id,
                )?;
                return Ok(updated);
            }
            Some(joined) = in_flight.join_next() => {
                match joined {
                    Ok(done) => {
                        receipts.extend(done.receipts);
                        dag.nodes[done.idx].duration_ms = Some(done.duration_ms);
                        match done.outcome {
                            Ok(summary) => {
                                dag.nodes[done.idx].status = NodeStatus::Completed;
                                dag.nodes[done.idx].output_summary = Some(summary.clone());
                                let _ = kernel.persist_and_emit_public(
                                    &mission.session_id,
                                    EventKind::SwarmNodeUpdated {
                                        dag_id: dag.id.clone(),
                                        node_id: dag.nodes[done.idx].id.clone(),
                                        role: dag.nodes[done.idx].role.label().to_owned(),
                                        status: "completed".into(),
                                        summary: Some(summary),
                                    },
                                );
                            }
                            Err(err) => {
                                dag.nodes[done.idx].status = NodeStatus::Failed;
                                dag.nodes[done.idx].error = Some(err.clone());
                                if first_failure.is_none() {
                                    first_failure = Some((dag.nodes[done.idx].id.clone(), err.clone()));
                                }
                                let _ = kernel.persist_and_emit_public(
                                    &mission.session_id,
                                    EventKind::SwarmNodeUpdated {
                                        dag_id: dag.id.clone(),
                                        node_id: dag.nodes[done.idx].id.clone(),
                                        role: dag.nodes[done.idx].role.label().to_owned(),
                                        status: "failed".into(),
                                        summary: Some(err),
                                    },
                                );
                            }
                        }
                        mission = checkpoint_mission(
                            kernel.as_ref(),
                            &mission.id,
                            &mission.session_id,
                            &mission.slug,
                            MissionStatus::Running,
                            &dag,
                            &receipts,
                            mission.artifact_id,
                        )?;
                    }
                    Err(join_err) => {
                        if !join_err.is_cancelled() && first_failure.is_none() {
                            first_failure = Some(("worker".into(), join_err.to_string()));
                        }
                    }
                }
            }
        }
    }

    propagate_blocked(&mut dag);

    if let Some((failed_node, err_msg)) = first_failure {
        let updated = checkpoint_mission(
            kernel.as_ref(),
            &mission.id,
            &mission.session_id,
            &mission.slug,
            MissionStatus::Failed,
            &dag,
            &receipts,
            mission.artifact_id,
        )?;
        let _ = kernel
            .create_action_card(
                mission.session_id,
                mission.crewmate_id,
                ActionCardKind::Blocker,
                AttentionLevel::ActionRequired,
                format!("Mission `{}` blocked on `{failed_node}`", mission.slug),
                err_msg.clone(),
                json!({
                    "mission_id": mission.id.to_string(),
                    "slug": mission.slug,
                    "failed_node": failed_node,
                    "error": err_msg,
                }),
                vec![
                    CardActionOption {
                        id: "retry".into(),
                        label: "Retry Mission".into(),
                        style: "primary".into(),
                    },
                    CardActionOption {
                        id: "skip".into(),
                        label: "Skip Node".into(),
                        style: "secondary".into(),
                    },
                    CardActionOption {
                        id: "abort".into(),
                        label: "Abort".into(),
                        style: "danger".into(),
                    },
                ],
            )
            .await;
        return Ok(updated);
    }

    // All nodes completed and passed the 4-stage verification gate: publish EvalReceipt artifact.
    let receipt_payload = serde_json::to_vec_pretty(&json!({
        "mission_id": mission.id,
        "slug": mission.slug,
        "title": mission.title,
        "goal": mission.goal,
        "dag": dag,
        "verification_receipts": receipts,
    }))
    .map_err(|e| RuntimeError::Tool(format!("encode eval receipt: {e}")))?;

    let artifact = kernel
        .publish_artifact(
            mission.session_id,
            format!("mission-{}-receipt", mission.slug),
            format!("Mission Receipt: {}", mission.title),
            ArtifactKind::EvalReceipt,
            "application/json".into(),
            receipt_payload,
            mission.crewmate_id,
        )
        .await?;

    checkpoint_mission(
        kernel.as_ref(),
        &mission.id,
        &mission.session_id,
        &mission.slug,
        MissionStatus::Completed,
        &dag,
        &receipts,
        Some(artifact.id),
    )
}

struct NodeAttemptResult {
    idx: usize,
    outcome: Result<String, String>,
    receipts: Vec<VerificationReceipt>,
    duration_ms: u64,
}

#[allow(clippy::too_many_arguments)]
async fn run_node_with_retries(
    kernel: Arc<LocalKernel>,
    mission_id: MissionId,
    mission_session: SessionId,
    dag_id: &str,
    idx: usize,
    node: SpecNode,
    upstream_context: String,
    config: &MissionConfig,
    cancel: CancellationToken,
) -> NodeAttemptResult {
    let started = Instant::now();
    let max_attempts = config.max_retries_per_node.saturating_add(1);
    let mut receipts = Vec::new();
    let mut retry_feedback: Option<String> = None;

    for attempt in 1..=max_attempts {
        if cancel.is_cancelled() {
            return NodeAttemptResult {
                idx,
                outcome: Err("cancelled".into()),
                receipts,
                duration_ms: started.elapsed().as_millis() as u64,
            };
        }

        let wt = if config.isolated {
            match WorktreeGuard::create(kernel.workspace_path(), &format!("{}-a{attempt}", node.id))
            {
                Ok(guard) => {
                    let _ = guard.clone_warm_caches_cow(kernel.workspace_path());
                    Some(guard)
                }
                Err(err) => {
                    return NodeAttemptResult {
                        idx,
                        outcome: Err(format!("worktree setup failed: {err}")),
                        receipts,
                        duration_ms: started.elapsed().as_millis() as u64,
                    };
                }
            }
        } else {
            None
        };

        let wk = if let Some(ref guard) = wt {
            Arc::new(kernel.clone_with_workspace(guard.path().to_path_buf()))
        } else {
            kernel.clone()
        };

        let mut prompt = if upstream_context.is_empty() {
            node.prompt.clone()
        } else {
            format!("{}\n\nUpstream context:\n{upstream_context}", node.prompt)
        };
        if let Some(ref fb) = retry_feedback {
            prompt = format!(
                "{prompt}\n\nPrevious attempt failed verification:\n{fb}\nPlease fix the root cause."
            );
        }

        let child = match wk
            .create_session(format!(
                "[Mission:{}] {}#{}",
                node.role.label(),
                node.id,
                attempt
            ))
            .await
        {
            Ok(s) => s,
            Err(err) => {
                retry_feedback = Some(err.to_string());
                continue;
            }
        };

        let parent_trust = kernel.taint_for_session(mission_session);
        wk.record_taint_for_session(child.id, parent_trust);

        match wk
            .submit_turn(child.id, prompt, cancel.child_token(), None)
            .await
        {
            Ok(FinishReason::Stop) => {}
            // A worker that hit its budget or step limit, failed or was cancelled did not
            // finish the node, whatever the later gates say about its partial diff.
            Ok(other) => {
                retry_feedback = Some(format!(
                    "The previous attempt ended without completing the task ({}).",
                    other.words()
                ));
                continue;
            }
            Err(err) => {
                retry_feedback = Some(err.to_string());
                continue;
            }
        }

        let child_trust = wk.taint_for_session(child.id);
        kernel.record_taint_for_session(mission_session, child_trust);

        let events = wk.load_events(child.id).await.unwrap_or_default();
        let text = events
            .iter()
            .rev()
            .find_map(|env| match &env.kind {
                EventKind::AssistantMessage { message, .. } => Some(message.joined_text()),
                _ => None,
            })
            .unwrap_or_else(|| format!("Node {} completed.", node.id));

        let mut diff = String::new();
        let mut patch_hash = None;
        if let Some(ref guard) = wt
            && let Ok(patch) = guard.diff_patch()
            && !patch.trim().is_empty()
            && let Ok(hash) = kernel.put_cas_blob(patch.as_bytes())
        {
            diff.clone_from(&patch);
            patch_hash = Some(hash.clone());
            let _ = kernel.persist_and_emit_public(
                &mission_session,
                EventKind::SwarmPatchCaptured {
                    dag_id: dag_id.to_owned(),
                    node_id: node.id.clone(),
                    patch_hash: hash,
                    diff: patch,
                },
            );
        }

        let receipt = run_four_stage_verification_gate(
            wk.as_ref(),
            &node,
            attempt,
            wk.workspace_path(),
            child.id,
            &diff,
            patch_hash,
            config,
            cancel.child_token(),
        )
        .await;

        let summary_line = receipt
            .oracles
            .iter()
            .map(|o| format!("{:?}:{}", o.stage, if o.passed { "ok" } else { "fail" }))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = kernel.persist_and_emit_public(
            &mission_session,
            EventKind::VerificationGateCompleted {
                mission_id,
                node_id: node.id.clone(),
                attempt,
                passed: receipt.passed,
                summary: summary_line.clone(),
            },
        );

        let passed = receipt.passed;
        let failed_notes: Vec<String> = receipt
            .oracles
            .iter()
            .filter(|o| !o.passed)
            .map(|o| format!("{:?}: {}", o.stage, o.summary))
            .collect();
        receipts.push(receipt);

        if passed {
            let compact: String = text.lines().take(10).collect::<Vec<_>>().join("\n");
            return NodeAttemptResult {
                idx,
                outcome: Ok(compact),
                receipts,
                duration_ms: started.elapsed().as_millis() as u64,
            };
        }
        retry_feedback = Some(failed_notes.join("; "));
    }

    NodeAttemptResult {
        idx,
        outcome: Err(retry_feedback.unwrap_or_else(|| "verification failed".into())),
        receipts,
        duration_ms: started.elapsed().as_millis() as u64,
    }
}

#[allow(clippy::too_many_arguments)]
fn checkpoint_mission(
    kernel: &LocalKernel,
    mission_id: &MissionId,
    session_id: &SessionId,
    slug: &str,
    status: MissionStatus,
    dag: &SpecDag,
    receipts: &[VerificationReceipt],
    artifact_id: Option<epicradle_types::ArtifactId>,
) -> Result<MissionRecord, RuntimeError> {
    let dag_json = serde_json::to_value(dag)
        .map_err(|e| RuntimeError::Tool(format!("serialize DAG checkpoint: {e}")))?;
    let updated = kernel.update_mission_checkpoint_store(
        mission_id,
        status,
        &dag_json,
        receipts,
        artifact_id,
    )?;
    let (completed_nodes, _, _, total_nodes) = dag.progress();
    kernel.persist_and_emit_public(
        session_id,
        EventKind::MissionCheckpointed {
            mission_id: *mission_id,
            slug: slug.to_owned(),
            status,
            completed_nodes,
            total_nodes,
        },
    )?;
    Ok(updated)
}

fn collect_upstream_context(dag: &SpecDag, idx: usize) -> String {
    let deps = &dag.nodes[idx].depends_on;
    if deps.is_empty() {
        return String::new();
    }
    let map: HashMap<&str, &SpecNode> = dag.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let mut parts = Vec::new();
    for dep in deps {
        if let Some(up) = map.get(dep.as_str())
            && let Some(sum) = &up.output_summary
        {
            parts.push(format!("[{}: {}] {}", up.id, up.role.label(), sum));
        }
    }
    parts.join("\n\n")
}

fn propagate_blocked(dag: &mut SpecDag) {
    loop {
        let halted_ids: HashSet<&str> = dag
            .nodes
            .iter()
            .filter(|n| {
                matches!(
                    n.status,
                    NodeStatus::Failed | NodeStatus::Blocked | NodeStatus::Cancelled
                )
            })
            .map(|n| n.id.as_str())
            .collect();

        let to_block: Vec<usize> = dag
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| {
                n.status == NodeStatus::Pending
                    && n.depends_on.iter().any(|d| halted_ids.contains(d.as_str()))
            })
            .map(|(i, _)| i)
            .collect();

        if to_block.is_empty() {
            break;
        }
        for idx in to_block {
            dag.nodes[idx].status = NodeStatus::Blocked;
        }
    }
}
