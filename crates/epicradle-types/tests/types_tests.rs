use epicradle_types::{
    ActionCard, ActionCardKind, ActionCardStatus, ApprovalDecision, ArtifactId, ArtifactKind,
    ArtifactProvenance, ArtifactRecord, AttentionLevel, BlobHash, BudgetError, BudgetLedger,
    BudgetLimits, CardActionOption, CardId, CrewmateId, CrewmateRecord, CrewmateStatus,
    EpiCradleSettings, EventEnvelope, EventId, EventKind, FinishReason, HarnessTree, MemoryFact,
    MemoryFactId, MemoryFactStatus, MemoryTier, MissionConfig, MissionId, MissionRecord,
    MissionStatus, OracleOutcome, OracleStage, ScheduleId, ScheduleRecord, ScheduleStatus,
    SessionId, TriggerKind, TriggerRunId, TriggerRunOutcome, TriggerRunRecord, TrustLevel, TurnId,
    UsageMetrics, VerificationReceipt, validate_slug,
};
use jiff::Timestamp;
use pretty_assertions::assert_eq;
use std::path::PathBuf;

#[test]
fn blob_hash_and_harness_fingerprint_are_deterministic() {
    let h1 = BlobHash::digest(b"epicradle-kernel");
    let h2 = BlobHash::digest(b"epicradle-kernel");
    assert_eq!(h1, h2);
    assert_eq!(h1.as_str().len(), 64);
    assert_eq!(h1.shard_prefix().len(), 2);

    let mut tree_a = HarnessTree::new();
    tree_a.insert("systemprompt.md", "hello");
    tree_a.insert("guardrails.md", "rules");

    let mut tree_b = HarnessTree::new();
    tree_b.insert("guardrails.md", "rules");
    tree_b.insert("systemprompt.md", "hello");

    assert_eq!(tree_a.fingerprint(), tree_b.fingerprint());
}

#[test]
fn budget_ledger_tracks_cache_ratio_and_enforces_limits() {
    let mut ledger = BudgetLedger::new(BudgetLimits {
        max_usd: Some(0.10),
        max_turns: Some(5),
        max_output_tokens: Some(10_000),
    });
    let usage = UsageMetrics {
        input_tokens: 100,
        output_tokens: 50,
        cache_read_tokens: 900,
        cache_write_tokens: 0,
    };
    assert!((usage.cache_hit_ratio() - 0.9).abs() < 1e-9);
    ledger.record_model_call(usage, 0.04);
    ledger.record_turn();
    assert!(ledger.check_within_limits().is_ok());

    ledger.record_model_call(usage, 0.07);
    let err = ledger.check_within_limits().unwrap_err();
    assert!(matches!(err, BudgetError::UsdLimitExceeded { .. }));
}

#[test]
fn event_envelope_round_trips_json() {
    let env = EventEnvelope {
        seq: 1,
        id: EventId::new(),
        session_id: SessionId::new(),
        parent_seq: None,
        timestamp: Timestamp::now(),
        kind: EventKind::SessionCreated {
            workspace: PathBuf::from("/tmp/ws"),
            harness_fingerprint: BlobHash::digest(b"tree"),
            model: "mock-1".into(),
        },
    };
    let json = serde_json::to_string(&env).unwrap();
    let decoded: EventEnvelope = serde_json::from_str(&json).unwrap();
    assert_eq!(env, decoded);

    let done = EventEnvelope {
        seq: 2,
        id: EventId::new(),
        session_id: env.session_id,
        parent_seq: Some(1),
        timestamp: Timestamp::now(),
        kind: EventKind::TurnCompleted {
            turn_id: TurnId::new(),
            finish_reason: FinishReason::Stop,
        },
    };
    let done_json = serde_json::to_string(&done).unwrap();
    let done_decoded: EventEnvelope = serde_json::from_str(&done_json).unwrap();
    assert_eq!(done, done_decoded);

    let decision_json = serde_json::to_string(&ApprovalDecision::AllowSession).unwrap();
    assert_eq!(decision_json, "\"allow_session\"");
    let prefix_json = serde_json::to_string(&ApprovalDecision::AllowPrefix).unwrap();
    assert_eq!(prefix_json, "\"allow_prefix\"");
    assert_eq!(
        serde_json::from_str::<ApprovalDecision>(&prefix_json).unwrap(),
        ApprovalDecision::AllowPrefix
    );
}

#[test]
fn blob_hash_deserialization_rejects_malformed_and_traversal_inputs() {
    let valid = BlobHash::digest(b"valid");
    let json = serde_json::to_string(&valid).unwrap();
    let round_trip: BlobHash = serde_json::from_str(&json).unwrap();
    assert_eq!(round_trip, valid);
    assert_eq!(round_trip.short(), &valid.as_str()[..8]);

    for bad in [
        "\"../../../../etc/passwd\"",
        "\"short\"",
        "\"\"",
        &format!("\"{}\"", "A".repeat(64)),
        &format!("\"{}é\"", "a".repeat(62)),
        &format!("\"{}\"", "0".repeat(63)),
    ] {
        assert!(
            serde_json::from_str::<BlobHash>(bad).is_err(),
            "expected BlobHash deserialization failure for {bad}"
        );
    }
}

#[test]
fn crew_primitives_slug_validation_and_event_variants_round_trip() {
    for good in ["ci-steward", "a", "pr_bot_2", "0node"] {
        assert!(validate_slug(good).is_ok(), "expected `{good}` to be valid");
    }
    for bad in [
        "",
        "-leading",
        "_leading",
        "Upper",
        "has space",
        "a/b",
        &"x".repeat(65),
    ] {
        assert!(
            validate_slug(bad).is_err(),
            "expected `{bad}` to be invalid"
        );
    }

    let now = Timestamp::now();
    let sid = SessionId::new();
    let cid = CrewmateId::new();
    let crewmate = CrewmateRecord {
        id: cid,
        slug: "ci-steward".into(),
        display_name: "CI Steward".into(),
        role: "Watches CI".into(),
        workspace: PathBuf::from("/repo"),
        front_desk_session_id: sid,
        model: "claude-sonnet".into(),
        daily_budget_usd: Some(5.0),
        harness_overlay: None,
        status: CrewmateStatus::Active,
        created_at: now,
        updated_at: now,
    };
    let c_rt: CrewmateRecord =
        serde_json::from_str(&serde_json::to_string(&crewmate).unwrap()).unwrap();
    assert_eq!(c_rt, crewmate);

    let fid = MemoryFactId::new();
    let fact = MemoryFact {
        id: fid,
        crewmate_id: Some(cid),
        key: "build_cmd".into(),
        content: "cargo test --locked".into(),
        tier: MemoryTier::VerifiedFact,
        trust: TrustLevel::WorkspaceData,
        status: MemoryFactStatus::Active,
        source_session_id: Some(sid),
        source_seq: Some(3),
        linked_paths: vec!["Cargo.toml".into()],
        created_at: now,
        updated_at: now,
    };
    let f_rt: MemoryFact = serde_json::from_str(&serde_json::to_string(&fact).unwrap()).unwrap();
    assert_eq!(f_rt, fact);
    assert_eq!(
        MemoryTier::PolicyDirective.as_cedar_str(),
        "policy_directive"
    );

    let aid = ArtifactId::new();
    let hash = BlobHash::digest(b"report-bytes");
    let artifact = ArtifactRecord {
        id: aid,
        slug: "nightly-report".into(),
        version: 1,
        title: "Nightly Report".into(),
        kind: ArtifactKind::Report,
        media_type: "text/markdown".into(),
        blob_hash: hash.clone(),
        size_bytes: 12,
        crewmate_id: Some(cid),
        provenance: ArtifactProvenance {
            session_id: sid,
            seq_start: 1,
            seq_end: 4,
            harness_fingerprint: BlobHash::digest(b"hp"),
            cached_prefix_hash: Some(BlobHash::digest(b"cp")),
            model: "mock-1".into(),
            cost_usd: 0.02,
            policy_audit_digest: None,
            tainted: false,
        },
        created_at: now,
    };
    let a_rt: ArtifactRecord =
        serde_json::from_str(&serde_json::to_string(&artifact).unwrap()).unwrap();
    assert_eq!(a_rt, artifact);

    let card_id = CardId::new();
    let card = ActionCard {
        id: card_id,
        session_id: sid,
        crewmate_id: Some(cid),
        kind: ActionCardKind::MemoryPromotion,
        attention: AttentionLevel::ActionRequired,
        status: ActionCardStatus::Pending,
        title: "Promote memory".into(),
        summary: "Promote build_cmd".into(),
        payload_json: serde_json::json!({ "fact_id": fid }),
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
    let card_rt: ActionCard = serde_json::from_str(&serde_json::to_string(&card).unwrap()).unwrap();
    assert_eq!(card_rt, card);

    let new_events = [
        EventKind::CrewmateRegistered {
            crewmate_id: cid,
            slug: "ci-steward".into(),
            role: "Watches CI".into(),
        },
        EventKind::MemoryFactRecorded {
            fact_id: fid,
            key: "build_cmd".into(),
            tier: MemoryTier::ObservedHypothesis,
            tainted: true,
        },
        EventKind::MemoryFactPromoted {
            fact_id: fid,
            from_tier: MemoryTier::ObservedHypothesis,
            to_tier: MemoryTier::VerifiedFact,
            approved_by: "alice".into(),
        },
        EventKind::ArtifactPublished {
            artifact_id: aid,
            slug: "nightly-report".into(),
            version: 1,
            kind: ArtifactKind::Report,
            blob_hash: hash,
        },
        EventKind::ActionCardCreated {
            card_id,
            kind: ActionCardKind::MemoryPromotion,
            attention: AttentionLevel::ActionRequired,
            title: "Promote memory".into(),
        },
        EventKind::ActionCardResolved {
            card_id,
            choice: "approve".into(),
            resolved_by: "alice".into(),
        },
    ];
    for kind in new_events {
        assert_ne!(kind.kind_name(), "");
        assert!(kind.searchable_text().is_some());
        let decoded: EventKind =
            serde_json::from_str(&serde_json::to_string(&kind).unwrap()).unwrap();
        assert_eq!(decoded, kind);
    }
}

#[test]
fn mission_and_scheduler_types_and_events_round_trip_json() {
    let now = Timestamp::now();
    let sid = SessionId::new();
    let mid = MissionId::new();
    let sched_id = ScheduleId::new();
    let run_id = TriggerRunId::new();

    let receipt = VerificationReceipt {
        node_id: "plan".into(),
        attempt: 1,
        passed: true,
        patch_hash: Some(BlobHash::digest(b"diff")),
        oracles: vec![OracleOutcome {
            stage: OracleStage::AdversarialReview,
            passed: true,
            duration_ms: 42,
            model: Some("gemini-2.5-pro".into()),
            summary: "Approved".into(),
            details: Vec::new(),
        }],
        recorded_at: now,
    };
    let mission = MissionRecord {
        id: mid,
        slug: "audit-repo".into(),
        title: "Audit Repo".into(),
        goal: "Verify invariants".into(),
        session_id: sid,
        crewmate_id: None,
        status: MissionStatus::Running,
        config: MissionConfig::default(),
        dag_json: serde_json::json!({ "id": "dag-1", "nodes": [] }),
        verification_receipts: vec![receipt],
        artifact_id: None,
        created_at: now,
        updated_at: now,
    };
    let m_rt: MissionRecord =
        serde_json::from_str(&serde_json::to_string(&mission).unwrap()).unwrap();
    assert_eq!(m_rt, mission);

    let sched = ScheduleRecord {
        id: sched_id,
        slug: "gh-pr".into(),
        title: "GitHub PRs".into(),
        trigger: TriggerKind::Cron {
            expr: "*/15 * * * *".into(),
            timezone: "America/New_York".into(),
        },
        crewmate_id: None,
        session_id: sid,
        predicate_command: Some("git status --short".into()),
        prompt_template: "Review: {{delta}}".into(),
        attention: AttentionLevel::Digest,
        max_budget_usd: Some(1.0),
        taint_on_fire: false,
        status: ScheduleStatus::Active,
        last_state_hash: None,
        consecutive_failures: 0,
        last_fired_at: None,
        next_run_at: Some(now),
        created_at: now,
        updated_at: now,
    };
    let s_rt: ScheduleRecord =
        serde_json::from_str(&serde_json::to_string(&sched).unwrap()).unwrap();
    assert_eq!(s_rt, sched);

    let run = TriggerRunRecord {
        id: run_id,
        schedule_id: sched_id,
        idempotency_key: Some("delivery-9".into()),
        outcome: TriggerRunOutcome::SkippedNoChange,
        llm_invoked: false,
        tainted: false,
        state_hash: Some(BlobHash::digest(b"steady")),
        summary: "No delta".into(),
        duration_ms: 5,
        created_at: now,
    };
    let r_rt: TriggerRunRecord =
        serde_json::from_str(&serde_json::to_string(&run).unwrap()).unwrap();
    assert_eq!(r_rt, run);

    let phase_b_events = [
        EventKind::MissionCheckpointed {
            mission_id: mid,
            slug: "audit-repo".into(),
            status: MissionStatus::Running,
            completed_nodes: 1,
            total_nodes: 3,
        },
        EventKind::VerificationGateCompleted {
            mission_id: mid,
            node_id: "plan".into(),
            attempt: 1,
            passed: true,
            summary: "4/4 ok".into(),
        },
        EventKind::ScheduleRegistered {
            schedule_id: sched_id,
            slug: "gh-pr".into(),
            trigger_label: "cron(*/15 * * * * @ America/New_York)".into(),
        },
        EventKind::TriggerEvaluated {
            schedule_id: sched_id,
            run_id,
            outcome: TriggerRunOutcome::SkippedNoChange,
            llm_invoked: false,
            summary: "unchanged".into(),
        },
        EventKind::WebhookReceived {
            schedule_id: sched_id,
            source: "github".into(),
            idempotency_key: "evt-1".into(),
            verified: true,
        },
    ];
    for kind in phase_b_events {
        assert_ne!(kind.kind_name(), "");
        assert!(kind.searchable_text().is_some());
        let decoded: EventKind =
            serde_json::from_str(&serde_json::to_string(&kind).unwrap()).unwrap();
        assert_eq!(decoded, kind);
    }
}

#[test]
fn update_file_keeps_unknown_keys_and_applies_the_change() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    std::fs::write(
        &path,
        r#"{"model":"a/b","future_flag":{"x":1},"providers":{"ollama_url":"http://h:1","future_url":"u"}}"#,
    )
    .unwrap();
    EpiCradleSettings::update_file(&path, |cfg| {
        cfg.model = Some("c/d".into());
        cfg.providers.ollama_url = None;
        Ok(())
    })
    .unwrap();
    let value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(value["model"], "c/d");
    assert_eq!(value["future_flag"]["x"], 1);
    assert_eq!(value["providers"]["future_url"], "u");
    assert!(value["providers"].get("ollama_url").is_none());
}

#[test]
fn update_file_serializes_concurrent_writers() {
    let dir = tempfile::tempdir().unwrap();
    let path = std::sync::Arc::new(dir.path().join("config.json"));
    let handles: Vec<_> = (0..8)
        .map(|i| {
            let path = std::sync::Arc::clone(&path);
            std::thread::spawn(move || {
                EpiCradleSettings::update_file(&path, |cfg| {
                    cfg.providers
                        .lmstudio_servers
                        .insert(format!("s{i}"), format!("http://h{i}:1"));
                    Ok(())
                })
                .unwrap();
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    let cfg = EpiCradleSettings::load_file(&path).unwrap();
    assert_eq!(cfg.providers.lmstudio_servers.len(), 8);
}

#[test]
fn approval_resolved_reads_old_events_and_writes_a_reason_only_when_there_is_one() {
    let turn = TurnId::new();
    let call = epicradle_types::ToolCallId::new();
    // Events stored before denial reasons existed have no `reason` field.
    let old = serde_json::json!({
        "type": "approval_resolved",
        "turn_id": turn,
        "call_id": call,
        "decision": "deny",
    });
    let kind: EventKind = serde_json::from_value(old).unwrap();
    assert!(matches!(
        kind,
        EventKind::ApprovalResolved {
            decision: ApprovalDecision::Deny,
            reason: None,
            ..
        }
    ));
    // Without a reason the stored form is unchanged, so old hash chains still verify.
    let plain = serde_json::to_value(&kind).unwrap();
    assert!(plain.get("reason").is_none(), "{plain}");

    let with_reason = EventKind::ApprovalResolved {
        turn_id: turn,
        call_id: call,
        decision: ApprovalDecision::Deny,
        reason: Some("use the helper".into()),
    };
    let stored = serde_json::to_value(&with_reason).unwrap();
    assert_eq!(stored["reason"], "use the helper");
    assert_eq!(
        serde_json::from_value::<EventKind>(stored).unwrap(),
        with_reason
    );
}
