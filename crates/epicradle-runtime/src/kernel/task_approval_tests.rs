//! How the kernel asks about a `task_run` call and what it remembers. The policy itself is
//! Cedar's and is not tested here: these check that a task is described to it, asked about, and
//! remembered by the right key.

use super::*;

const MAKEFILE: &str = ".PHONY: build\n## Build it\nbuild:\n\t@echo building\n";

fn kernel(dir: &std::path::Path) -> LocalKernel {
    std::fs::write(dir.join("Makefile"), MAKEFILE).unwrap();
    LocalKernel::new(
        KernelConfig {
            workspace: dir.into(),
            budget_limits: epicradle_types::BudgetLimits::default(),
            approval_mode: ApprovalMode::AskAllMutating,
            max_tokens: 1024,
        },
        epicradle_storage::EventStore::open_in_memory().unwrap(),
        epicradle_storage::CasStore::open(dir.join(".cas")).unwrap(),
        Arc::new(crate::MockProvider::scripted(Vec::new())),
        crate::ToolRegistry::with_builtins(),
        load_workspace_harness(dir).unwrap(),
    )
}

/// What the person was shown, and the answer given.
struct Asked {
    suggested: Option<String>,
    detail: String,
    risk: RiskLevel,
}

/// Runs the authorization of `args` once. With `answer`, a prompt is answered with it and
/// reported; without, a prompt cannot be shown and counts as a refusal.
async fn authorize(
    kernel: &LocalKernel,
    session: SessionId,
    args: serde_json::Value,
    answer: Option<ApprovalDecision>,
) -> (bool, Option<Asked>) {
    let call = ToolCall::new(ToolCallId::new(), "task_run", args);
    let token = CancellationToken::new();
    let mut last_seq = 0;
    let Some(decision) = answer else {
        let outcome = kernel
            .authorize_tool(
                session,
                TurnId::new(),
                &mut last_seq,
                &call,
                false,
                None,
                &token,
            )
            .await
            .unwrap();
        return (matches!(outcome, AuthOutcome::Permitted), None);
    };
    let (tx, mut rx) = mpsc::channel(1);
    let outcome = kernel.authorize_tool(
        session,
        TurnId::new(),
        &mut last_seq,
        &call,
        false,
        Some(&tx),
        &token,
    );
    let responder = async {
        let request = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .ok()
            .flatten()?;
        let asked = Asked {
            suggested: request.suggested_prefix.clone(),
            detail: request.detail.clone().unwrap_or_default(),
            risk: request.risk,
        };
        assert_eq!(request.tool_name, "task_run");
        request.reply.send(decision).unwrap();
        Some(asked)
    };
    let (outcome, asked) = tokio::join!(outcome, responder);
    (matches!(outcome.unwrap(), AuthOutcome::Permitted), asked)
}

#[tokio::test]
async fn a_task_is_asked_about_with_what_it_runs_and_remembered_by_definition() {
    let dir = tempfile::tempdir().unwrap();
    let kernel = kernel(dir.path());
    let session = kernel.create_session("t".into()).await.unwrap().id;
    let args = serde_json::json!({"task": "build"});

    let (allowed, asked) = authorize(
        &kernel,
        session,
        args.clone(),
        Some(ApprovalDecision::AllowSession),
    )
    .await;
    let asked = asked.expect("a task nobody has approved is asked about");
    assert!(allowed);
    let key = asked
        .suggested
        .expect("the prompt offers what it would remember");
    assert!(
        key.starts_with("task_run:make:build@") && !key.ends_with("+net"),
        "{key}"
    );
    assert!(
        asked.detail.contains("Runs: make build"),
        "{}",
        asked.detail
    );
    assert!(asked.detail.contains("@echo building"), "{}", asked.detail);
    assert_eq!(asked.risk, RiskLevel::Medium);

    // "This chat" covers this definition: not asked again.
    let (again, asked) = authorize(&kernel, session, args.clone(), None).await;
    assert!(again && asked.is_none());
    // It does not cover another chat.
    let other = kernel.create_session("u".into()).await.unwrap().id;
    assert!(!authorize(&kernel, other, args.clone(), None).await.0);

    // Edited: a different definition, so it asks again.
    std::fs::write(
        dir.path().join("Makefile"),
        MAKEFILE.replace("echo building", "echo changed"),
    )
    .unwrap();
    assert!(!authorize(&kernel, session, args.clone(), None).await.0);

    // The chat reads untrusted content: nothing remembered applies any more.
    std::fs::write(dir.path().join("Makefile"), MAKEFILE).unwrap();
    assert!(authorize(&kernel, session, args.clone(), None).await.0);
    untrusted_result(&kernel, session);
    assert!(!authorize(&kernel, session, args, None).await.0);
}

#[tokio::test]
async fn always_is_kept_for_the_workspace_under_the_same_key() {
    let dir = tempfile::tempdir().unwrap();
    let kernel = kernel(dir.path());
    let session = kernel.create_session("t".into()).await.unwrap().id;
    let args = serde_json::json!({"task": "build"});
    let (allowed, asked) = authorize(
        &kernel,
        session,
        args.clone(),
        Some(ApprovalDecision::AllowAlways),
    )
    .await;
    assert!(allowed);
    let key = asked.unwrap().suggested.unwrap();
    assert!(lock(&kernel.command_allowlist).contains(&key));
    // Another chat on this workspace is not asked.
    let other = kernel.create_session("u".into()).await.unwrap().id;
    assert!(authorize(&kernel, other, args, None).await.0);
}

#[tokio::test]
async fn a_run_with_network_is_asked_every_time_and_flagged_high_risk() {
    let dir = tempfile::tempdir().unwrap();
    let kernel = kernel(dir.path());
    let session = kernel.create_session("t".into()).await.unwrap().id;
    let args = serde_json::json!({"task": "build", "network": true});
    let (allowed, asked) = authorize(
        &kernel,
        session,
        args.clone(),
        Some(ApprovalDecision::AllowSession),
    )
    .await;
    let asked = asked.expect("asked");
    assert!(allowed);
    assert_eq!(asked.suggested, None, "nothing offered to remember");
    assert_eq!(asked.risk, RiskLevel::High);
    assert!(asked.detail.contains("NETWORK ALLOWED"), "{}", asked.detail);
    // "This chat" did not stick.
    assert!(!authorize(&kernel, session, args, None).await.0);
    // And it did not widen the offline run either.
    assert!(
        !authorize(&kernel, session, serde_json::json!({"task": "build"}), None)
            .await
            .0
    );
}

#[tokio::test]
async fn a_task_that_cannot_be_found_is_refused_without_asking() {
    let dir = tempfile::tempdir().unwrap();
    let kernel = kernel(dir.path());
    let session = kernel.create_session("t".into()).await.unwrap().id;
    let call = ToolCall::new(
        ToolCallId::new(),
        "task_run",
        serde_json::json!({"task": "biuld"}),
    );
    let mut last_seq = 0;
    let outcome = kernel
        .authorize_tool(
            session,
            TurnId::new(),
            &mut last_seq,
            &call,
            false,
            None,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let AuthOutcome::Denied(message) = outcome else {
        panic!("an unknown task must not be permitted");
    };
    assert!(message.contains("did you mean build"), "{message}");
}

fn untrusted_result(kernel: &LocalKernel, session: SessionId) {
    kernel
        .persist_and_emit(
            &session,
            None,
            EventKind::ToolCallCompleted {
                turn_id: TurnId::new(),
                call_id: ToolCallId::new(),
                tool_name: "web_fetch".into(),
                output: ToolOutput {
                    content: "a web page".into(),
                    is_error: false,
                    trust: TrustLevel::UntrustedExternal,
                    diff: None,
                    images: Vec::new(),
                },
                duration_ms: 1,
                full_output: None,
            },
        )
        .unwrap();
    kernel.record_taint_for_session(session, TrustLevel::UntrustedExternal);
}

#[tokio::test]
async fn overlapping_task_approvals_settle_only_their_own_audits() {
    let dir = tempfile::tempdir().unwrap();
    let kernel = kernel(dir.path());
    let first = kernel.create_session("first".into()).await.unwrap().id;
    let second = kernel.create_session("second".into()).await.unwrap().id;
    let (tx, mut rx) = mpsc::channel(2);
    let run = |session| {
        let kernel = &kernel;
        let tx = &tx;
        async move {
            let call = ToolCall::new(
                ToolCallId::new(),
                "task_run",
                serde_json::json!({"task":"build"}),
            );
            let mut seq = 0;
            kernel
                .authorize_tool(
                    session,
                    TurnId::new(),
                    &mut seq,
                    &call,
                    false,
                    Some(tx),
                    &CancellationToken::new(),
                )
                .await
                .unwrap()
        }
    };
    let respond = async {
        let a = rx.recv().await.unwrap();
        let b = rx.recv().await.unwrap();
        assert_ne!(a.session_id, b.session_id);
        a.reply.send(ApprovalDecision::AllowOnce).unwrap();
        b.reply.send(ApprovalDecision::Deny).unwrap();
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(run(first), run(second), respond);
    })
    .await
    .unwrap();
    let outcomes: Vec<_> = kernel
        .policy_snapshot()
        .recent_audits
        .into_iter()
        .filter(|e| e.tool_name == "task_run")
        .map(|e| e.settled)
        .collect();
    assert_eq!(outcomes.len(), 2);
    assert!(outcomes.contains(&Some(ApprovalSettlement::Declined)));
    assert!(outcomes.contains(&Some(ApprovalSettlement::Approved)));
}

#[tokio::test]
async fn web_release_is_exact_interactive_and_never_reusable() {
    let dir = tempfile::tempdir().unwrap();
    let kernel = kernel(dir.path());
    let session = kernel.create_session("research".into()).await.unwrap().id;
    kernel.record_taint_for_session(session, TrustLevel::WorkspaceData);
    untrusted_result(&kernel, session);
    assert!(kernel.taint_for(session).has_trifecta_inputs());
    kernel.set_approval_mode(ApprovalMode::AutoApproveAll);
    for (tool, args, target) in [
        (
            "web_search",
            serde_json::json!({"query":"  iroh relay docs  ", "path":"decoy", "url":"decoy"}),
            "iroh relay docs",
        ),
        (
            "web_fetch",
            serde_json::json!({"url":"https://example.org/guide", "command":"decoy"}),
            "https://example.org/guide",
        ),
    ] {
        for decision in [
            ApprovalDecision::AllowOnce,
            ApprovalDecision::Deny,
            ApprovalDecision::AllowSession,
            ApprovalDecision::AllowAlways,
        ] {
            let call = ToolCall::new(ToolCallId::new(), tool, args.clone());
            let token = CancellationToken::new();
            let (tx, mut rx) = mpsc::channel(1);
            let mut seq = 0;
            let auth = kernel.authorize_tool(
                session,
                TurnId::new(),
                &mut seq,
                &call,
                true,
                Some(&tx),
                &token,
            );
            let respond = async {
                let request = rx.recv().await.unwrap();
                assert!(request.reason.contains(target));
                assert!(!request.reason.contains("decoy"));
                assert!(request.suggested_prefix.is_none());
                assert_eq!(request.risk, RiskLevel::High);
                request.reply.send(decision).unwrap();
            };
            let (outcome, ()) = tokio::time::timeout(Duration::from_secs(3), async {
                tokio::join!(auth, respond)
            })
            .await
            .unwrap();
            assert_eq!(
                matches!(outcome.unwrap(), AuthOutcome::Permitted),
                decision == ApprovalDecision::AllowOnce
            );
            assert_eq!(kernel.taint_for(session).declassifications(), []);
            assert!(kernel.taint_for(session).has_trifecta_inputs());
            let next = ToolCall::new(ToolCallId::new(), tool, args.clone());
            assert!(matches!(
                kernel
                    .authorize_tool(session, TurnId::new(), &mut seq, &next, true, None, &token)
                    .await
                    .unwrap(),
                AuthOutcome::Denied(_)
            ));
        }
    }
}

#[tokio::test]
async fn lite_research_inherits_only_same_model_provider_search() {
    let dir = tempfile::tempdir().unwrap();
    let kernel = kernel(dir.path());
    let parent = kernel.create_session("owner".into()).await.unwrap();
    let model = "openai/test";
    kernel
        .set_session_role_model(parent.id, AgentClass::Orchestrator, model.into())
        .unwrap();
    kernel
        .set_session_model_setting(parent.id, "web_search", "on")
        .unwrap();
    for (role, name, expected) in [
        (AgentClass::Lite, model, Some(true)),
        (AgentClass::Lite, "other/model", None),
        (AgentClass::Coder, model, None),
    ] {
        let worker = kernel
            .store
            .lock()
            .create_child_session(
                dir.path(),
                "check",
                name,
                ModelClassConfig {
                    orchestrator: Some(name.into()),
                    ..Default::default()
                },
                kernel.loaded_harness().tree.fingerprint(),
                parent.id,
                parent.id,
                None,
                Some(role),
            )
            .unwrap();
        assert_eq!(
            kernel.session_model_settings(worker.id).web_search,
            expected
        );
        kernel
            .set_session_model_setting(worker.id, "web_search", "off")
            .unwrap();
        assert_eq!(
            kernel.session_model_settings(worker.id).web_search,
            Some(false)
        );
    }
}

#[tokio::test]
async fn web_review_never_offers_an_unsafe_preview_or_overrides_another_forbid() {
    let dir = tempfile::tempdir().unwrap();
    let settings = tempfile::tempdir().unwrap();
    std::fs::write(
        settings.path().join("policy.cedar"),
        r#"@id("no-search") forbid(principal, action == Action::"web_search", resource);"#,
    )
    .unwrap();
    let kernel = kernel(dir.path()).with_global_settings(settings.path());
    let session = kernel.create_session("review".into()).await.unwrap().id;
    kernel.record_taint_for_session(session, TrustLevel::WorkspaceData);
    untrusted_result(&kernel, session);
    for (tool, args) in [
        (
            "web_search",
            serde_json::json!({"query":"public documentation"}),
        ),
        (
            "web_fetch",
            serde_json::json!({"url":"https://user@example.org/"}),
        ),
        (
            "web_fetch",
            serde_json::json!({"url":"https://example.org/a\nb"}),
        ),
        (
            "web_fetch",
            serde_json::json!({"url":format!("https://example.org/{}", "x".repeat(600))}),
        ),
    ] {
        let call = ToolCall::new(ToolCallId::new(), tool, args);
        let (tx, mut rx) = mpsc::channel(1);
        let token = CancellationToken::new();
        let mut seq = 0;
        let outcome = tokio::time::timeout(
            Duration::from_secs(2),
            kernel.authorize_tool(
                session,
                TurnId::new(),
                &mut seq,
                &call,
                true,
                Some(&tx),
                &token,
            ),
        )
        .await
        .expect("unsafe request must not prompt")
        .unwrap();
        let AuthOutcome::Denied(reason) = outcome else {
            panic!("unexpected permission");
        };
        if tool == "web_search" {
            assert!(reason.contains("no-search"), "{reason}");
        }
        assert!(rx.try_recv().is_err());
    }
}
