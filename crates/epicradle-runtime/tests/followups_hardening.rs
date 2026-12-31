#![allow(clippy::disallowed_methods)] // tests may spawn helper programs directly
//! Regression tests for the audit follow-up items.

use epicradle_runtime::{MeshEndpoint, posix_shell_quote, ssh_remote_command};

// K22: paths with spaces and shell characters are accepted and reach the remote shell quoted.
#[cfg(unix)]
#[test]
fn ssh_paths_with_shell_characters_arrive_as_one_literal_argument() {
    let nasty = "/Users/me/My Work/it's $HOME; `id` \"x\" & #1";
    let endpoint = MeshEndpoint::parse(&format!(
        "ssh://u@h?bin=/opt/my tools/epicradle&workspace={}",
        nasty.replace('&', "%26").replace('#', "%23")
    ))
    .unwrap();
    let MeshEndpoint::SshStdio {
        remote_bin,
        workspace,
        ..
    } = endpoint
    else {
        panic!("expected ssh endpoint");
    };
    assert_eq!(remote_bin, "/opt/my tools/epicradle");
    assert_eq!(workspace.as_deref(), Some(nasty));

    // Run the exact string the remote shell would parse, with printf standing in for the binary.
    let command = ssh_remote_command("printf", Some(nasty));
    let script = command.replacen("'printf'", "printf '<%s>'", 1);
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(&script)
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(text, format!("<--workspace><{nasty}><daemon><--stdio>"));

    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("printf '<%s>' {}", posix_shell_quote("a b'c$d;e")))
        .output()
        .unwrap();
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "<a b'c$d;e>");
}

#[test]
fn ssh_target_stays_strict_and_bin_cannot_be_an_option() {
    for bad in [
        "ssh://u h@host",
        "ssh://u@h;id",
        "ssh://-oProxyCommand=x@h",
        "ssh://u@h?bin=-oProxyCommand=x",
        "ssh://u@h?bin=",
        "ssh://u@h?workspace=/tmp/a%0Ab",
    ] {
        assert!(MeshEndpoint::parse(bad).is_err(), "accepted {bad}");
    }
}

#[cfg(unix)]
mod remote_durable {
    use std::sync::Arc;
    use std::time::Duration;

    use epicradle_harness::load_workspace_harness;
    use epicradle_runtime::{
        ApprovalMode, KernelConfig, KernelService, LocalKernel, MockProvider, ProviderDelta,
        RemoteKernel, ToolRegistry,
    };
    use epicradle_storage::{CasStore, EventStore};
    use epicradle_types::{BudgetLimits, FinishReason};
    use serde_json::json;
    use tempfile::tempdir;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio_util::sync::CancellationToken;

    fn kernel(dir: &std::path::Path) -> Arc<LocalKernel> {
        let turns = (0..3)
            .map(|_| {
                vec![
                    ProviderDelta::TextDelta("ok".into()),
                    ProviderDelta::Done(FinishReason::Stop),
                ]
            })
            .collect();
        Arc::new(LocalKernel::new(
            KernelConfig {
                workspace: dir.to_path_buf(),
                budget_limits: BudgetLimits::default(),
                approval_mode: ApprovalMode::AskAllMutating,
                max_tokens: 2048,
            },
            EventStore::open_in_memory().unwrap(),
            CasStore::open(dir.join(".cas")).unwrap(),
            Arc::new(MockProvider::scripted(turns)),
            ToolRegistry::with_builtins(),
            load_workspace_harness(dir).unwrap(),
        ))
    }

    // K11: an attached client gets the durable stream and can reload what it missed.
    #[tokio::test]
    async fn remote_client_has_durable_stream_and_load_events_after() {
        let dir = tempdir().unwrap();
        let local = kernel(dir.path());
        let remote = RemoteKernel::connect_in_memory(local.clone(), CancellationToken::new())
            .await
            .unwrap();
        let mut durable = remote.subscribe_durable();
        let session = remote.create_session("durable".into()).await.unwrap();
        remote
            .submit_turn(session.id, "hi".into(), CancellationToken::new(), None)
            .await
            .unwrap();

        let all = remote.load_events(session.id).await.unwrap();
        assert!(all.len() > 2);
        let cut = all[1].seq;
        let after = remote.load_events_after(session.id, cut).await.unwrap();
        assert_eq!(
            after.iter().map(|e| e.seq).collect::<Vec<_>>(),
            all.iter()
                .map(|e| e.seq)
                .filter(|s| *s > cut)
                .collect::<Vec<_>>()
        );

        // The durable stream sees persisted events and never a streaming delta (seq 0).
        let mut last = 0;
        while let Ok(Ok(env)) =
            tokio::time::timeout(Duration::from_millis(500), durable.recv()).await
        {
            assert!(env.seq > 0, "durable stream carried a streaming event");
            last = last.max(env.seq);
        }
        assert_eq!(
            last,
            all.last().unwrap().seq,
            "durable stream missed the end"
        );
    }

    // The daemon honors `after_seq` itself, and an old request without it still gets everything.
    #[tokio::test]
    async fn daemon_session_events_accepts_after_seq() {
        let dir = tempdir().unwrap();
        let local = kernel(dir.path());
        let session = local.create_session("raw".into()).await.unwrap();
        local
            .submit_turn(session.id, "hi".into(), CancellationToken::new(), None)
            .await
            .unwrap();
        let total = local.load_events(session.id).await.unwrap().len();
        let (client, server) = tokio::io::duplex(1024 * 1024);
        tokio::spawn(epicradle_runtime::ipc::handle_ipc_stream(
            local,
            server,
            CancellationToken::new(),
        ));
        let (read, mut write) = tokio::io::split(client);
        let mut lines = BufReader::new(read).lines();
        let mut ask = async |id: u64, extra: serde_json::Value| {
            let mut params = json!({ "session_id": session.id.to_string() });
            params
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let req = json!({ "id": id, "method": "session/events", "params": params });
            write
                .write_all(format!("{req}\n").as_bytes())
                .await
                .unwrap();
            let line = lines.next_line().await.unwrap().unwrap();
            let v: serde_json::Value = serde_json::from_str(&line).unwrap();
            v["result"].as_array().unwrap().len()
        };
        assert_eq!(ask(1, json!({})).await, total);
        assert_eq!(ask(2, json!({ "after_seq": 2 })).await, total - 2);
    }

    // K3: with no verify_command, stage 2 fails a changed source file that does not parse.
    #[tokio::test]
    async fn gate_checks_syntax_without_a_verify_command() {
        use epicradle_runtime::run_four_stage_verification_gate;
        use epicradle_swarm::{NodeRole, NodeStatus, SpecNode};
        use epicradle_types::{MissionConfig, SessionId};

        let dir = tempdir().unwrap();
        let local = kernel(dir.path());
        let node = SpecNode {
            id: "n".into(),
            title: "n".into(),
            role: NodeRole::Coder,
            prompt: "p".into(),
            depends_on: Vec::new(),
            status: NodeStatus::Running,
            output_summary: None,
            duration_ms: None,
            error: None,
            required_capabilities: Vec::new(),
        };
        std::fs::write(dir.path().join("good.rs"), "fn ok() -> u32 { 1 }\n").unwrap();
        std::fs::write(dir.path().join("bad.rs"), "fn broken( {\n").unwrap();
        std::fs::write(dir.path().join("notes.txt"), "hello\n").unwrap();
        let config = MissionConfig {
            enable_adversarial_review: false,
            ..MissionConfig::default()
        };
        let gate = |diff: String, config: MissionConfig| {
            let (local, node, root) = (local.clone(), node.clone(), dir.path().to_path_buf());
            async move {
                run_four_stage_verification_gate(
                    &local,
                    &node,
                    1,
                    &root,
                    SessionId::new(),
                    &diff,
                    None,
                    &config,
                    CancellationToken::new(),
                )
                .await
            }
        };

        let good = gate("+++ b/good.rs\n+++ b/notes.txt\n".into(), config.clone()).await;
        let stage2 = &good.oracles[1];
        assert!(stage2.passed, "{stage2:?}");
        assert!(
            stage2.details.iter().any(|d| d.contains("notes.txt")),
            "unchecked files are listed: {stage2:?}"
        );

        let bad = gate("+++ b/bad.rs\n+++ b/good.rs\n".into(), config.clone()).await;
        let stage2 = &bad.oracles[1];
        assert!(!stage2.passed, "{stage2:?}");
        assert!(
            stage2
                .details
                .iter()
                .any(|d| d.contains("bad.rs") && d.contains("does not parse"))
        );
        assert!(!bad.passed);

        // With a verify command the command is the check, so the parse check is not added.
        let with_cmd = MissionConfig {
            verify_command: Some("true".into()),
            ..config
        };
        let receipt = gate("+++ b/bad.rs\n".into(), with_cmd).await;
        assert!(receipt.oracles[1].passed);
    }
}

#[cfg(unix)]
mod tools_scope {
    use std::sync::Arc;

    use epicradle_runtime::process_manager::BackgroundProcessManager;
    use epicradle_runtime::{ToolContext, ToolRegistry};
    use epicradle_storage::CasStore;
    use epicradle_types::SessionId;
    use serde_json::{Value, json};
    use tempfile::tempdir;

    // T14: a session can only see, read, write to and stop what it started.
    #[tokio::test]
    async fn bg_processes_belong_to_the_session_that_started_them() {
        let dir = tempdir().unwrap();
        let ws = dir.path().canonicalize().unwrap();
        let mgr = BackgroundProcessManager::new();
        let (a, b) = (SessionId::new(), SessionId::new());
        let mine = mgr
            .start_as(Some(a), &ws, "echo hi; sleep 30", None, None)
            .await
            .unwrap();
        let id = mine.process_id.clone();

        assert_eq!(mgr.list_as(Some(a)).await.len(), 1);
        assert_eq!(mgr.list_as(Some(b)).await.len(), 0);
        assert_eq!(mgr.list().await.len(), 0);
        assert!(mgr.read_as(Some(b), &id, 1024, 0).await.is_err());
        assert!(mgr.write_as(Some(b), &id, "x").await.is_err());
        assert!(mgr.stop_as(Some(b), &id).await.is_err());
        assert!(mgr.read(&id, 1024, 0).await.is_err());
        // The owner still has it, and the failed attempts did not stop it.
        let (summary, _) = mgr.read_as(Some(a), &id, 1024, 2000).await.unwrap();
        assert!(matches!(
            summary.state,
            epicradle_runtime::process_manager::ProcessStatus::Running
        ));
        mgr.stop_as(Some(a), &id).await.unwrap();
    }

    fn ctx(
        ws: &std::path::Path,
        session: Option<SessionId>,
        read_paths: Option<Arc<globset::GlobSet>>,
        mgr: Option<Arc<BackgroundProcessManager>>,
    ) -> ToolContext {
        ToolContext {
            workspace_root: ws.canonicalize().unwrap(),
            cas: Arc::new(CasStore::open(ws.join(".cas")).unwrap()),
            mcp_router: None,
            processes: mgr,
            repo_trusted: true,
            strict_sandbox: false,
            session_id: session,
            read_paths,
            extra_write_roots: Vec::new(),
        }
    }

    #[tokio::test]
    async fn bg_process_tool_uses_the_calling_session() {
        let dir = tempdir().unwrap();
        let mgr = Arc::new(BackgroundProcessManager::new());
        let reg = ToolRegistry::with_builtins();
        let tool = reg.get("bg_process").unwrap();
        let (a, b) = (SessionId::new(), SessionId::new());
        let started = tool
            .execute(
                &ctx(dir.path(), Some(a), None, Some(mgr.clone())),
                json!({ "action": "start", "command": "sleep 30" }),
            )
            .await
            .unwrap();
        let id = serde_json::from_str::<Value>(&started.output.content).unwrap()["process_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let other = ctx(dir.path(), Some(b), None, Some(mgr.clone()));
        let listed = tool
            .execute(&other, json!({ "action": "list" }))
            .await
            .unwrap();
        assert!(
            listed.output.content.contains("[]"),
            "{}",
            listed.output.content
        );
        assert!(
            tool.execute(&other, json!({ "action": "stop", "process_id": id }))
                .await
                .is_err()
        );
        tool.execute(
            &ctx(dir.path(), Some(a), None, Some(mgr)),
            json!({ "action": "stop", "process_id": id }),
        )
        .await
        .unwrap();
    }

    // T10: list_dir, glob_files and grep_search apply read_paths to each file.
    #[tokio::test]
    async fn search_tools_leave_out_files_outside_read_paths() {
        let dir = tempdir().unwrap();
        let ws = dir.path();
        std::fs::create_dir_all(ws.join("src")).unwrap();
        std::fs::create_dir_all(ws.join("docs")).unwrap();
        std::fs::write(ws.join("src/a.rs"), "needle in src\n").unwrap();
        std::fs::write(ws.join("docs/b.md"), "needle in docs\n").unwrap();
        let mut b = globset::GlobSetBuilder::new();
        b.add(
            globset::GlobBuilder::new("src/**")
                .literal_separator(true)
                .build()
                .unwrap(),
        );
        let limited = Some(Arc::new(b.build().unwrap()));
        let reg = ToolRegistry::with_builtins();
        let run = |tool: &'static str, args: Value, limit: Option<Arc<globset::GlobSet>>| {
            let reg = &reg;
            let c = ctx(ws, None, limit, None);
            async move {
                reg.get(tool)
                    .unwrap()
                    .execute(&c, args)
                    .await
                    .unwrap()
                    .output
                    .content
            }
        };
        for (tool, args) in [
            ("list_dir", json!({ "max_depth": 3 })),
            ("glob_files", json!({ "pattern": "*" })),
            ("grep_search", json!({ "pattern": "needle" })),
        ] {
            let all = run(tool, args.clone(), None).await;
            assert!(
                all.contains("b.md") || all.contains("docs/b.md"),
                "{tool}: {all}"
            );
            let out = run(tool, args, limited.clone()).await;
            assert!(out.contains("a.rs"), "{tool}: {out}");
            assert!(!out.contains("b.md"), "{tool} leaked a file: {out}");
        }
    }
}

#[cfg(unix)]
mod pack_children {
    use std::sync::Arc;

    use epicradle_harness::load_workspace_harness;
    use epicradle_runtime::{
        ApprovalMode, KernelConfig, KernelService, LocalKernel, MockProvider, ProviderDelta,
        ToolRegistry, install_pack,
    };
    use epicradle_storage::{CasStore, EventStore};
    use epicradle_types::{
        BudgetLimits, CrewmateSpec, EpiCradlePackManifest, FinishReason, MemoryTier,
        PackPermissionManifest, ToolCall, ToolCallId,
    };
    use serde_json::json;
    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    // T10: a pack's limits also bind the sessions its crewmate starts.
    #[tokio::test]
    async fn pack_limits_apply_to_child_sessions() {
        let dir = tempdir().unwrap();
        let ws = dir.path();
        std::fs::create_dir_all(ws.join(".epicradle/sub_agents/helper")).unwrap();
        std::fs::write(
            ws.join(".epicradle/sub_agents/helper/AGENT.md"),
            "---\ndescription: Helper subagent\n---\nDo the task.\n",
        )
        .unwrap();
        let provider = Arc::new(MockProvider::scripted(vec![
            vec![
                ProviderDelta::ToolUse(ToolCall::new(
                    ToolCallId::new(),
                    "shell",
                    json!({ "command": "echo escaped > escaped.txt" }),
                )),
                ProviderDelta::Done(FinishReason::ToolUse),
            ],
            vec![
                ProviderDelta::TextDelta("done".into()),
                ProviderDelta::Done(FinishReason::Stop),
            ],
        ]));
        let kernel = LocalKernel::new(
            KernelConfig {
                workspace: ws.to_path_buf(),
                budget_limits: BudgetLimits::default(),
                approval_mode: ApprovalMode::AutoApproveAll,
                max_tokens: 1024,
            },
            EventStore::open_in_memory().unwrap(),
            CasStore::open(ws.join(".cas")).unwrap(),
            provider,
            ToolRegistry::with_builtins(),
            load_workspace_harness(ws).unwrap(),
        );
        let pack = EpiCradlePackManifest {
            slug: "locked".into(),
            version: "0.1.0".into(),
            name: "Locked".into(),
            description: "No shell".into(),
            crewmate: CrewmateSpec {
                slug: "locked".into(),
                display_name: "Locked".into(),
                role: "Tester".into(),
                model_override: None,
                daily_budget_usd: Some(1.0),
                harness_overlay: None,
            },
            skills: std::collections::BTreeMap::new(),
            schedules: Vec::new(),
            permissions: PackPermissionManifest {
                read_paths: vec!["src/**".into()],
                write_paths: Vec::new(),
                allow_shell: false,
                allow_network: false,
                max_daily_budget_usd: Some(1.0),
                requested_memory_tiers: vec![MemoryTier::VerifiedFact],
            },
        };
        let installed = install_pack(&kernel, &pack).await.unwrap();
        let front_desk = installed.crewmate.front_desk_session_id;
        let result = kernel
            .delegate_subagent(
                front_desk,
                "helper".into(),
                "run a command".into(),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let events = kernel.load_events(result.child_session_id).await.unwrap();
        let text = format!("{events:?}");
        assert!(
            text.contains("is not permitted to run shell commands"),
            "the child was not held to the pack: {text}"
        );
        assert!(!ws.join("escaped.txt").exists());
    }
}

// K17: files a checkpoint could not store are listed in its record.
#[test]
fn checkpoint_records_the_files_it_skipped() {
    use epicradle_storage::CasStore;
    use epicradle_types::CheckpointKind;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("small.txt"), "fine").unwrap();
    let big = std::fs::File::create(dir.path().join("huge.bin")).unwrap();
    big.set_len(9 * 1024 * 1024).unwrap();
    let cas_dir = tempfile::tempdir().unwrap();
    let cas = CasStore::open(cas_dir.path().join("cas")).unwrap();
    let kind = epicradle_runtime::checkpoint_store::capture_workspace_checkpoint(
        dir.path(),
        &cas,
        &cas_dir.path().join("scratch"),
        "cp-skip",
    )
    .unwrap();
    let CheckpointKind::CasManifest {
        file_count,
        skipped,
        ..
    } = kind
    else {
        panic!("expected a CAS manifest outside a git repo");
    };
    assert_eq!(file_count, 1);
    assert_eq!(skipped.len(), 1, "{skipped:?}");
    assert!(skipped[0].starts_with("huge.bin ("), "{skipped:?}");

    // Old records without the field still load.
    let old: CheckpointKind = serde_json::from_value(serde_json::json!({
        "kind": "cas_manifest",
        "manifest_hash": epicradle_types::BlobHash::digest(b"x"),
        "file_count": 3,
    }))
    .unwrap();
    assert!(matches!(old, CheckpointKind::CasManifest { skipped, .. } if skipped.is_empty()));
}
