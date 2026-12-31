use std::path::Path;

use epicradle_storage::{CasStore, EventStore};
use epicradle_types::{
    ActionCard, ActionCardKind, ActionCardStatus, AgentClass, ArtifactId, ArtifactKind,
    ArtifactProvenance, ArtifactRecord, AttentionLevel, BlobHash, CardActionOption, CardId,
    ChannelBinding, ChannelBridgeRecord, ChannelId, ChannelKind, CrewmateId, CrewmateRecord,
    CrewmateStatus, DeployTargetKind, DeploymentId, DeploymentRecord, DeploymentStatus, EventKind,
    MemoryFact, MemoryFactId, MemoryFactStatus, MemoryTier, MeshNodeRecord, MeshTransportKind,
    Message, MissionConfig, MissionId, MissionRecord, MissionStatus, ModelClassConfig,
    NodeCapabilities, NodeId, NodeStatus, Role, ScheduleId, ScheduleRecord, ScheduleStatus,
    SharedCrewPrincipal, SharedCrewRole, TriggerKind, TriggerRunId, TriggerRunOutcome,
    TriggerRunRecord, TrustLevel, TurnId, UsageMetrics,
};
use jiff::Timestamp;
use pretty_assertions::assert_eq;
use tempfile::tempdir;

#[test]
fn cas_store_deduplicates_and_verifies_integrity() {
    let dir = tempdir().unwrap();
    let cas = CasStore::open(dir.path().join("blobs")).unwrap();

    let payload = b"hello epicradle";
    let h1 = cas.put(payload).unwrap();
    let h2 = cas.put(payload).unwrap();
    assert_eq!(h1, h2);
    assert!(cas.exists(&h1));
    assert_eq!(cas.get(&h1).unwrap().unwrap(), payload);

    // Corrupt the stored blob and ensure integrity check catches it.
    let blob_path = dir
        .path()
        .join("blobs")
        .join(h1.shard_prefix())
        .join(h1.as_str());
    std::fs::write(&blob_path, b"hello epicradLe").unwrap();
    assert!(cas.get(&h1).is_err());
    assert!(cas.verify_blob(&h1).is_err());
    assert_eq!(cas.put(payload).unwrap(), h1);
    assert_eq!(cas.verify_blob(&h1).unwrap(), payload.len() as u64);
    assert_eq!(cas.get(&h1).unwrap().unwrap(), payload);
}

#[test]
fn completion_and_summary_survive_or_roll_back_together() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("events.db");
    let mut store = EventStore::open(&db).unwrap();
    let sid = store
        .create_session(dir.path(), "test", "mock", BlobHash::digest(b"test"))
        .unwrap()
        .id;
    let tid = TurnId::new();
    let start = store
        .append_event(
            &sid,
            None,
            EventKind::TurnStarted {
                turn_id: tid,
                user_prompt: "test".into(),
                images: vec![],
                refused: None,
            },
        )
        .unwrap();
    let other = rusqlite::Connection::open(&db).unwrap();
    other
        .execute_batch(
            "CREATE TRIGGER reject_summary BEFORE UPDATE OF intent_summary ON sessions
         BEGIN SELECT RAISE(ABORT, 'cannot save summary'); END;",
        )
        .unwrap();
    let reason = epicradle_types::FinishReason::Stop;
    assert!(
        store
            .complete_turn(&sid, start.seq, tid, reason, "Ready")
            .is_err()
    );
    assert_eq!(
        store.load_events(&sid, start.seq + 1).unwrap(),
        Vec::<epicradle_types::EventEnvelope>::new()
    );
    assert!(
        store
            .get_session(&sid)
            .unwrap()
            .unwrap()
            .intent_summary
            .is_none()
    );
    other.execute_batch("DROP TRIGGER reject_summary").unwrap();
    let event = store
        .complete_turn(&sid, start.seq, tid, reason, "Ready")
        .unwrap();
    assert_eq!(event.seq, start.seq + 1);
    let observer = EventStore::open(&db).unwrap();
    assert!(observer.verify_session_chain(&sid).unwrap());
    assert_eq!(
        observer
            .get_session(&sid)
            .unwrap()
            .unwrap()
            .intent_summary
            .as_deref(),
        Some("Ready")
    );
}

#[test]
fn event_store_appends_forks_and_searches_fts() {
    let mut store = EventStore::open_in_memory().unwrap();
    let fp = BlobHash::digest(b"harness-v1");
    let session = store
        .create_session(Path::new("/repo"), "Initial task", "mock-1", fp)
        .unwrap();
    assert_eq!(session.event_count, 1);

    let turn_id = TurnId::new();
    let e2 = store
        .append_event(
            &session.id,
            Some(1),
            EventKind::TurnStarted {
                turn_id,
                user_prompt: "Refactor the authentication middleware".into(),
                images: Vec::new(),
                refused: None,
            },
        )
        .unwrap();
    assert_eq!(e2.seq, 2);

    let e3 = store
        .append_event(
            &session.id,
            Some(2),
            EventKind::AssistantMessage {
                turn_id,
                message: Message::text(
                    Role::Assistant,
                    TrustLevel::TrustedSystem,
                    "Identified JWT verification bottleneck in middleware.",
                ),
                usage: UsageMetrics::default(),
            },
        )
        .unwrap();
    assert_eq!(e3.seq, 3);

    // Fork at seq 2 (before assistant message).
    let forked = store.fork_session(&session.id, 2).unwrap();
    assert_eq!(forked.parent_session_id, Some(session.id));
    assert_eq!(forked.fork_seq, Some(2));
    assert_eq!(forked.event_count, 3); // seq 1, 2, and SessionForked at 3

    let forked_events = store.load_events(&forked.id, 1).unwrap();
    assert_eq!(forked_events.len(), 3);
    assert!(matches!(
        forked_events[2].kind,
        EventKind::SessionForked { from_seq: 2, .. }
    ));

    // FTS5 search finds the original session for "bottleneck".
    let hits = store.search_sessions("bottleneck", 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].session_id, session.id);
    assert_eq!(hits[0].seq, 3);
}

#[test]
fn search_sessions_handles_fts5_punctuation_without_syntax_error() {
    let mut store = EventStore::open_in_memory().unwrap();
    let fp = BlobHash::digest(b"harness-fts");
    let session = store
        .create_session(Path::new("/repo"), "FTS Punctuation", "mock-1", fp)
        .unwrap();
    store
        .append_event(
            &session.id,
            Some(1),
            EventKind::TurnStarted {
                turn_id: TurnId::new(),
                user_prompt: "Inspect foo-bar:baz/qux \"quoted\" (test*) error".into(),
                images: Vec::new(),
                refused: None,
            },
        )
        .unwrap();

    let hits = store.search_sessions("foo-bar:baz", 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].session_id, session.id);
    assert_eq!(store.search_sessions("\"quoted\"", 10).unwrap().len(), 1);
    assert_eq!(store.search_sessions("   ", 10).unwrap().len(), 0);
}

#[test]
fn crew_store_persists_crewmates_artifacts_cards_and_invalidates_stale_memory() {
    let dir = tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let linked_file = ws.join("Cargo.toml");
    std::fs::write(&linked_file, "[package]\nname = \"demo\"\n").unwrap();

    let db_path = dir.path().join("events.db");
    let mut store = EventStore::open(&db_path).unwrap();
    let fp = BlobHash::digest(b"harness-v2");
    let session = store
        .create_session(&ws, "crewmate:ci-steward", "mock-1", fp.clone())
        .unwrap();

    let now = Timestamp::now();
    let cm = CrewmateRecord {
        id: CrewmateId::new(),
        slug: "ci-steward".into(),
        display_name: "CI Steward".into(),
        role: "Triages CI".into(),
        workspace: ws.clone(),
        front_desk_session_id: session.id,
        model: "mock-1".into(),
        daily_budget_usd: Some(2.5),
        harness_overlay: Some("Focus on CI failures".into()),
        status: CrewmateStatus::Active,
        created_at: now,
        updated_at: now,
    };
    store.insert_crewmate(&cm).unwrap();
    assert!(
        store.insert_crewmate(&cm).is_err(),
        "duplicate slug must fail"
    );
    assert_eq!(
        store.get_crewmate_by_slug("ci-steward").unwrap(),
        Some(cm.clone())
    );
    let paused = store
        .set_crewmate_status(&cm.id, CrewmateStatus::Paused)
        .unwrap();
    assert_eq!(paused.status, CrewmateStatus::Paused);
    assert_eq!(
        store
            .list_crewmates(Some(CrewmateStatus::Paused))
            .unwrap()
            .len(),
        1
    );

    // Artifact auto-versioning (v1 -> v2).
    let base_art = ArtifactRecord {
        id: ArtifactId::new(),
        slug: "ci-digest".into(),
        version: 0,
        title: "CI Digest".into(),
        kind: ArtifactKind::Report,
        media_type: "text/markdown".into(),
        blob_hash: BlobHash::digest(b"v1"),
        size_bytes: 2,
        crewmate_id: Some(cm.id),
        provenance: ArtifactProvenance {
            session_id: session.id,
            seq_start: 1,
            seq_end: 1,
            harness_fingerprint: fp,
            cached_prefix_hash: None,
            model: "mock-1".into(),
            cost_usd: 0.01,
            policy_audit_digest: None,
            tainted: false,
        },
        created_at: now,
    };
    let v1 = store.insert_artifact(&base_art).unwrap();
    assert_eq!(v1.version, 1);

    let mut second_art = base_art;
    second_art.id = ArtifactId::new();
    second_art.blob_hash = BlobHash::digest(b"v2");
    let v2 = store.insert_artifact(&second_art).unwrap();
    assert_eq!(v2.version, 2);
    assert_eq!(
        store
            .get_latest_artifact_by_slug("ci-digest")
            .unwrap()
            .unwrap()
            .version,
        2
    );

    // Memory facts + linked_paths staleness detection.
    let fact = MemoryFact {
        id: MemoryFactId::new(),
        crewmate_id: Some(cm.id),
        key: "workspace_manifest".into(),
        content: "Uses Cargo workspace".into(),
        tier: MemoryTier::ObservedHypothesis,
        trust: TrustLevel::UntrustedExternal,
        status: MemoryFactStatus::Active,
        source_session_id: Some(session.id),
        source_seq: Some(1),
        linked_paths: vec!["Cargo.toml".into()],
        created_at: now,
        updated_at: now,
    };
    store.insert_memory_fact(&fact).unwrap();
    assert_eq!(store.invalidate_stale_memory_facts(&ws).unwrap().len(), 0);

    std::fs::remove_file(&linked_file).unwrap();
    let invalidated = store.invalidate_stale_memory_facts(&ws).unwrap();
    assert_eq!(invalidated, vec![fact.id]);
    assert_eq!(
        store.get_memory_fact(&fact.id).unwrap().unwrap().status,
        MemoryFactStatus::Stale
    );

    // ActionCard lifecycle.
    let card = ActionCard {
        id: CardId::new(),
        session_id: session.id,
        crewmate_id: Some(cm.id),
        kind: ActionCardKind::Decision,
        attention: AttentionLevel::ActionRequired,
        status: ActionCardStatus::Pending,
        title: "Merge PR?".into(),
        summary: "All checks green".into(),
        payload_json: serde_json::json!({ "pr": 42 }),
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
    store.insert_action_card(&card).unwrap();
    let resolved = store
        .resolve_action_card(
            &card.id,
            "approve",
            "nick",
            Some("ship it"),
            ActionCardStatus::Resolved,
        )
        .unwrap();
    assert_eq!(resolved.status, ActionCardStatus::Resolved);
    assert_eq!(resolved.resolved_choice.as_deref(), Some("approve"));

    // Reopening the database preserves schema v2 tables & records.
    drop(store);
    let reopened = EventStore::open(&db_path).unwrap();
    assert_eq!(reopened.list_crewmates(None).unwrap().len(), 1);
    assert_eq!(
        reopened
            .list_artifacts(Some("ci-digest"), 10)
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        reopened
            .list_action_cards(Some(ActionCardStatus::Resolved), 10)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn mission_and_schedule_store_checkpoints_secrets_and_dedup_persist_across_reopen() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("events.db");
    let mut store = EventStore::open(&db_path).unwrap();
    let fp = BlobHash::digest(b"harness-v3");
    let session = store
        .create_session(Path::new("/repo"), "mission:m1", "mock-1", fp)
        .unwrap();
    let now = Timestamp::now();

    let mission = MissionRecord {
        id: MissionId::new(),
        slug: "m1".into(),
        title: "Mission 1".into(),
        goal: "Check storage".into(),
        session_id: session.id,
        crewmate_id: None,
        status: MissionStatus::Pending,
        config: MissionConfig::default(),
        dag_json: serde_json::json!({ "nodes": [] }),
        verification_receipts: Vec::new(),
        artifact_id: None,
        created_at: now,
        updated_at: now,
    };
    store.insert_mission(&mission).unwrap();
    let updated = store
        .update_mission_checkpoint(
            &mission.id,
            MissionStatus::Running,
            &serde_json::json!({ "nodes": ["a"] }),
            &[],
            None,
        )
        .unwrap();
    assert_eq!(updated.status, MissionStatus::Running);

    let sched = ScheduleRecord {
        id: ScheduleId::new(),
        slug: "gh-hook".into(),
        title: "GH Hook".into(),
        trigger: TriggerKind::Webhook {
            source: "github".into(),
            has_secret: true,
        },
        crewmate_id: None,
        session_id: session.id,
        predicate_command: None,
        prompt_template: "Handle {{payload}}".into(),
        attention: AttentionLevel::ActionRequired,
        max_budget_usd: None,
        taint_on_fire: true,
        status: ScheduleStatus::Active,
        last_state_hash: None,
        consecutive_failures: 0,
        last_fired_at: None,
        next_run_at: None,
        created_at: now,
        updated_at: now,
    };
    store
        .insert_schedule(&sched, Some("super-secret-hmac"))
        .unwrap();
    let serialized =
        serde_json::to_string(&store.get_schedule(&sched.id).unwrap().unwrap()).unwrap();
    assert!(
        !serialized.contains("super-secret-hmac"),
        "secret must never serialize into ScheduleRecord"
    );
    assert_eq!(
        store
            .get_schedule_webhook_secret(&sched.id)
            .unwrap()
            .as_deref(),
        Some("super-secret-hmac")
    );

    let run = TriggerRunRecord {
        id: TriggerRunId::new(),
        schedule_id: sched.id,
        idempotency_key: Some("deliv-1".into()),
        outcome: TriggerRunOutcome::Fired,
        llm_invoked: true,
        tainted: true,
        state_hash: None,
        summary: "fired".into(),
        duration_ms: 12,
        created_at: now,
    };
    store.insert_trigger_run(&run).unwrap();
    assert!(
        store
            .has_trigger_idempotency_key(&sched.id, "deliv-1")
            .unwrap()
    );
    let dup = TriggerRunRecord {
        id: TriggerRunId::new(),
        ..run
    };
    assert!(
        store.insert_trigger_run(&dup).is_err(),
        "duplicate idempotency key must violate UNIQUE constraint"
    );

    drop(store);
    let reopened = EventStore::open(&db_path).unwrap();
    assert_eq!(
        reopened
            .list_missions(Some(MissionStatus::Running), 10)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(reopened.list_trigger_runs(&sched.id, 10).unwrap().len(), 1);
}

#[test]
fn mesh_nodes_shared_principals_and_cas_missing_hashes_roundtrip() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("events.db");
    let cas = CasStore::open(dir.path().join("blobs")).unwrap();

    let h1 = cas.put(b"chunk-one").unwrap();
    let h2 = BlobHash::digest(b"chunk-missing");
    assert_eq!(
        cas.missing_hashes(&[h1.clone(), h2.clone(), h2.clone()]),
        vec![h2.clone()]
    );
    assert_eq!(cas.list_hashes().unwrap(), vec![h1]);

    let now = Timestamp::now();
    let mut store = EventStore::open(&db_path).unwrap();
    let node = MeshNodeRecord {
        id: NodeId::new(),
        slug: "linux-runner".into(),
        display_name: "Linux Build Box".into(),
        endpoint: "tcp://10.0.0.4:9443".into(),
        transport: MeshTransportKind::TcpMesh,
        principal: "node:linux-runner".into(),
        capabilities: NodeCapabilities {
            os: "linux".into(),
            arch: "x86_64".into(),
            tags: vec!["docker".into()],
            max_concurrent_slots: 8,
            models: vec!["claude-sonnet-4".into()],
            sandbox_backend: "bwrap".into(),
        },
        trust: TrustLevel::WorkspaceData,
        status: NodeStatus::Online,
        active_slots: 1,
        last_seen_at: now,
        created_at: now,
    };
    store
        .insert_or_update_mesh_node(&node, Some("secret-peer-bearer"))
        .unwrap();

    let fetched = store.get_mesh_node("linux-runner").unwrap().unwrap();
    let serialized = serde_json::to_string(&fetched).unwrap();
    assert!(
        !serialized.contains("secret-peer-bearer"),
        "mesh auth token must never leak into MeshNodeRecord JSON"
    );
    assert_eq!(
        store
            .get_mesh_node_auth_token("linux-runner")
            .unwrap()
            .as_deref(),
        Some("secret-peer-bearer")
    );

    let updated = store
        .update_mesh_node_status("linux-runner", NodeStatus::Draining)
        .unwrap();
    assert_eq!(updated.status, NodeStatus::Draining);
    assert_eq!(
        store
            .list_mesh_nodes(Some(NodeStatus::Draining))
            .unwrap()
            .len(),
        1
    );

    let alice = SharedCrewPrincipal {
        human_id: "alice@acme.dev".into(),
        role: SharedCrewRole::Owner,
        allowed_crewmates: vec!["ci-healer".into()],
        created_at: now,
    };
    store.upsert_shared_principal(&alice).unwrap();
    assert_eq!(store.list_shared_principals().unwrap().len(), 1);
    assert_eq!(
        store
            .get_shared_principal("alice@acme.dev")
            .unwrap()
            .unwrap()
            .role,
        SharedCrewRole::Owner
    );
    assert!(store.delete_shared_principal("alice@acme.dev").unwrap());
    assert_eq!(store.list_shared_principals().unwrap().len(), 0);
}

#[test]
fn channel_bridges_bindings_and_deployments_roundtrip_without_secret_leak() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("events.db");
    let mut store = EventStore::open(&db_path).unwrap();
    let now = Timestamp::now();

    let bridge = ChannelBridgeRecord {
        id: ChannelId::new(),
        slug: "ops-slack".into(),
        kind: ChannelKind::Slack,
        display_name: "Ops Slack".into(),
        outbound_url: Some("https://hooks.slack.test/T1/B1".into()),
        min_attention: AttentionLevel::ActionRequired,
        active: true,
        created_at: now,
        updated_at: now,
    };
    store
        .upsert_channel_bridge(&bridge, Some("slack-signing-secret-xyz"))
        .unwrap();
    let fetched = store.get_channel_bridge("ops-slack").unwrap().unwrap();
    let json = serde_json::to_string(&fetched).unwrap();
    assert!(
        !json.contains("slack-signing-secret-xyz"),
        "signing secret must never serialize into ChannelBridgeRecord"
    );
    assert_eq!(
        store
            .get_channel_signing_secret("ops-slack")
            .unwrap()
            .as_deref(),
        Some("slack-signing-secret-xyz")
    );
    assert_eq!(store.list_channel_bridges().unwrap().len(), 1);

    let binding = ChannelBinding {
        channel_kind: ChannelKind::Slack,
        external_user_id: "U999".into(),
        human_id: "alice@acme.dev".into(),
        role: SharedCrewRole::Owner,
        verified: true,
        created_at: now,
    };
    store.upsert_channel_binding(&binding).unwrap();
    assert_eq!(
        store
            .get_channel_binding(ChannelKind::Slack, "U999")
            .unwrap()
            .unwrap()
            .human_id,
        "alice@acme.dev"
    );
    assert_eq!(
        store
            .list_channel_bindings(Some(ChannelKind::Slack))
            .unwrap()
            .len(),
        1
    );

    let dep = DeploymentRecord {
        id: DeploymentId::new(),
        artifact_id: ArtifactId::new(),
        artifact_slug: "web-preview".into(),
        artifact_version: 2,
        blob_hash: BlobHash::digest(b"<html>preview</html>"),
        target: DeployTargetKind::CloudflarePages,
        status: DeploymentStatus::Active,
        estimated_monthly_cents: 0,
        max_deploy_cents: 500,
        ttl_seconds: 60,
        preview_url: Some("https://web-preview.pages.dev".into()),
        bundle_path: Some("/tmp/bundle".into()),
        card_id: Some(CardId::new()),
        created_at: now,
        expires_at: Some(Timestamp::from_second(now.as_second() - 10).unwrap()),
        updated_at: now,
    };
    store.insert_deployment(&dep).unwrap();
    assert_eq!(
        store
            .list_deployments(Some(DeploymentStatus::Active))
            .unwrap()
            .len(),
        1
    );
    assert_eq!(store.list_expired_active_deployments(now).unwrap().len(), 1);
}

#[test]
fn session_model_and_class_overrides_persist_and_fork() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("events.db");
    let mut store = EventStore::open(&db_path).unwrap();

    let fp = BlobHash::digest(b"harness");
    let session = store
        .create_session(Path::new("/tmp/repo"), "Demo", "lmstudio/local-model", fp)
        .unwrap();
    assert!(session.model_classes.is_empty());

    let updated = store
        .set_session_model(
            &session.id,
            "bedrock/us.anthropic.claude-sonnet-4-20250514-v1:0",
            ModelClassConfig {
                orchestrator: Some("bedrock/us.anthropic.claude-sonnet-4-20250514-v1:0".into()),
                coder: Some("lmstudio/qwen/qwen4-35b-a3b".into()),
                lite: Some("lmstudio/qwen3.5-0.8b-weight-space-programming".into()),
                reviewer: None,
                ..ModelClassConfig::default()
            },
        )
        .unwrap();
    assert_eq!(
        updated.model,
        "bedrock/us.anthropic.claude-sonnet-4-20250514-v1:0"
    );
    assert_eq!(
        updated.model_classes.coder.as_deref(),
        Some("lmstudio/qwen/qwen4-35b-a3b")
    );
    assert_eq!(
        updated.model_classes.lite.as_deref(),
        Some("lmstudio/qwen3.5-0.8b-weight-space-programming")
    );

    let listed = store.list_sessions(10).unwrap();
    assert_eq!(listed[0].model_classes, updated.model_classes);

    let forked = store.fork_session(&session.id, 1).unwrap();
    assert_eq!(forked.model, updated.model);
    assert_eq!(forked.model_classes, updated.model_classes);
}

#[test]
fn child_session_tree_intent_summary_and_archive_revive_persist() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("events.db");
    let mut store = EventStore::open(&db_path).unwrap();

    let fp = BlobHash::digest(b"harness");
    let root = store
        .create_session(
            Path::new("/tmp/repo"),
            "Lead Bot",
            "lmstudio/35b",
            fp.clone(),
        )
        .unwrap();
    let cid = CrewmateId::new();
    store
        .set_session_crewmate(&root.id, cid, Some(AgentClass::Orchestrator))
        .unwrap();

    let child = store
        .create_child_session(
            Path::new("/tmp/repo"),
            "Scan auth module",
            "lmstudio/0.8b",
            ModelClassConfig::default(),
            fp,
            root.id,
            root.id,
            Some(cid),
            Some(AgentClass::Lite),
        )
        .unwrap();
    assert_eq!(child.parent_session_id, Some(root.id));
    assert_eq!(child.root_session_id, Some(root.id));
    assert_eq!(child.crewmate_id, Some(cid));
    assert_eq!(child.agent_class, Some(AgentClass::Lite));

    store
        .set_session_intent_summary(&child.id, "Indexed 14 auth files")
        .unwrap();
    let archived = store.set_session_archived(&child.id, true).unwrap();
    assert!(archived.archived_at.is_some());
    assert_eq!(
        archived.intent_summary.as_deref(),
        Some("Indexed 14 auth files")
    );

    let revived = store.set_session_archived(&child.id, false).unwrap();
    assert!(revived.archived_at.is_none());

    let children = store.list_child_sessions(&root.id).unwrap();
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].id, child.id);
}

#[test]
fn fork_session_at_zero_preserves_lineage_with_empty_prefix() {
    let mut store = EventStore::open_in_memory().unwrap();
    let fp = BlobHash::digest(b"harness-zero-fork");
    let session = store
        .create_session(Path::new("/repo"), "First Turn", "mock-1", fp)
        .unwrap();
    let turn_id = TurnId::new();
    store
        .append_event(
            &session.id,
            None,
            EventKind::TurnStarted {
                turn_id,
                user_prompt: "initial prompt".into(),
                images: Vec::new(),
                refused: None,
            },
        )
        .unwrap();

    let forked = store.fork_session(&session.id, 0).unwrap();
    assert_eq!(forked.parent_session_id, Some(session.id));
    assert_eq!(forked.fork_seq, Some(0));
    assert_eq!(forked.event_count, 1);

    let events = store.load_events(&forked.id, 1).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].parent_seq, None);
    assert!(matches!(
        events[0].kind,
        EventKind::SessionForked {
            from_session,
            from_seq: 0,
        } if from_session == session.id
    ));
}

#[test]
fn workspace_recall_excludes_workers_blank_chats_and_copied_turns() {
    let mut store = EventStore::open_in_memory().unwrap();
    let ws = Path::new("/repo");
    let fp = BlobHash::digest(b"harness");
    let chat = store
        .create_session(ws, "Saved", "demo", fp.clone())
        .unwrap();
    let other = store
        .create_session(Path::new("/other"), "Other", "demo", fp.clone())
        .unwrap();
    let worker = store
        .create_child_session(
            ws,
            "Worker",
            "demo",
            ModelClassConfig::default(),
            fp.clone(),
            chat.id,
            chat.id,
            None,
            Some(AgentClass::Lite),
        )
        .unwrap();
    for (sid, text) in [
        (chat.id, "first"),
        (other.id, "unrelated"),
        (worker.id, "worker task"),
        (chat.id, "second\nline"),
    ] {
        store
            .append_event(
                &sid,
                None,
                EventKind::TurnStarted {
                    turn_id: TurnId::new(),
                    user_prompt: text.into(),
                    images: vec![],
                    refused: None,
                },
            )
            .unwrap();
    }
    let fork = store.fork_session(&chat.id, 3).unwrap();
    store.create_session(ws, "Empty", "demo", fp).unwrap();
    let history = store.chat_history(ws).unwrap();
    assert_eq!(history.prompts, vec!["first", "second\nline"]);
    assert_eq!(history.chats.len(), 2);
    assert!(
        history
            .chats
            .iter()
            .all(|s| s.id == fork.id || s.id == chat.id)
    );
}

#[test]
fn cas_rewrites_a_blob_left_truncated_by_a_crash() {
    let dir = tempdir().unwrap();
    let cas = CasStore::open(dir.path().join("blobs")).unwrap();
    let hash = cas.put(b"complete snapshot body").unwrap();
    let blob_path = dir
        .path()
        .join("blobs")
        .join(hash.shard_prefix())
        .join(hash.as_str());
    std::fs::write(&blob_path, b"compl").unwrap();
    assert!(cas.get(&hash).is_err());

    assert_eq!(cas.put(b"complete snapshot body").unwrap(), hash);
    assert_eq!(cas.get(&hash).unwrap().unwrap(), b"complete snapshot body");
}

#[test]
fn event_store_refuses_a_database_from_a_newer_schema() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("events.db");
    drop(EventStore::open(&db_path).unwrap());
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "UPDATE schema_meta SET value='99' WHERE key='schema_version'",
            [],
        )
        .unwrap();
    }
    let Err(err) = EventStore::open(&db_path) else {
        panic!("newer schema must not open");
    };
    assert!(err.to_string().contains("newer epiCradle"), "{err}");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let version: String = conn
        .query_row(
            "SELECT value FROM schema_meta WHERE key='schema_version'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(version, "99", "the newer version must not be stamped back");
}

#[test]
fn two_connections_can_append_to_one_session_concurrently() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("events.db");
    let mut first = EventStore::open(&db_path).unwrap();
    let session = first
        .create_session(dir.path(), "shared", "mock-1", BlobHash::digest(b"h"))
        .unwrap();
    let sid = session.id;
    let path = db_path.clone();
    let writer = std::thread::spawn(move || {
        let mut second = EventStore::open(&path).unwrap();
        for _ in 0..40 {
            second
                .append_event(
                    &sid,
                    None,
                    EventKind::TurnStarted {
                        turn_id: TurnId::new(),
                        user_prompt: "from the second connection".into(),
                        images: Vec::new(),
                        refused: None,
                    },
                )
                .unwrap();
        }
    });
    for _ in 0..40 {
        first
            .append_event(
                &sid,
                None,
                EventKind::TurnStarted {
                    turn_id: TurnId::new(),
                    user_prompt: "from the first connection".into(),
                    images: Vec::new(),
                    refused: None,
                },
            )
            .unwrap();
    }
    writer.join().unwrap();
    let events = first.load_events(&sid, 1).unwrap();
    assert!(events.len() >= 80, "{}", events.len());
}
