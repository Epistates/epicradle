//! One operator-approved retry of a failed foreground command.
use super::{
    ApprovalMode, ApprovalRequest, AuthOutcome, CancellationToken, KernelService, LocalKernel,
    RuntimeError, SessionId, ToolCall, ToolCallId, TurnId, lock, mpsc,
};
use epicradle_sandbox::access::Root;

impl LocalKernel {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn approve_cache_retry(
        &self,
        session: SessionId,
        turn: TurnId,
        seq: &mut u64,
        call: &ToolCall,
        cache: Root,
        tx: &mpsc::Sender<ApprovalRequest>,
        cancel: &CancellationToken,
    ) -> Result<AuthOutcome, RuntimeError> {
        let skip = || AuthOutcome::Denied("No cache retry was performed.".into());
        let eligible = || {
            !cancel.is_cancelled()
                && self.is_repo_trusted()
                && self.approval_mode() != ApprovalMode::ReadOnlyPlan
                && !self.taint_for(session).is_tainted()
        };
        if !eligible()
            || self
                .folder_access(session, turn, false)
                .covers(&cache.path, true)
        {
            return Ok(skip());
        }
        // An explicit folder grant must not work around a policy blocking this preset.
        let allowed = || {
            let mut configured = epicradle_sandbox::access::Resolved {
                roots: vec![cache.clone()],
                problems: Vec::new(),
            };
            crate::sandbox_access::SandboxPolicy {
                engine: &lock(&self.policy),
                trusted: true,
                tainted: false,
                plan_mode: false,
            }
            .filter(&mut configured, &mut Vec::new())
            .is_empty()
        };
        if !allowed() || cache.path.canonicalize().as_ref().ok() != Some(&cache.path) {
            return Ok(skip());
        }
        let command = call.arguments["command"].as_str().unwrap_or_default();
        let cwd = call.arguments["cwd"].as_str().unwrap_or(".");
        let reason = format!(
            "Retry `{command}` in `{cwd}` once. The command reported a cache write failure. Earlier changes may repeat."
        );
        if reason.chars().count() > 240 || reason.chars().any(char::is_control) {
            return Ok(skip());
        }
        let request = ToolCall::new(
            ToolCallId::new(),
            "request_folder_access",
            serde_json::json!({
                "path": cache.path,
                "write": true,
                "reason": reason,
            }),
        );
        if self.pack_permission_denial(session, &request).is_some() {
            return Ok(skip());
        }
        let result = self
            .authorize_folder_request(
                session,
                turn,
                seq,
                &request,
                false,
                false,
                Some(tx),
                cancel,
                true,
            )
            .await?;
        if let AuthOutcome::Denied(reason) = result {
            return Ok(AuthOutcome::Denied(format!(
                "Cache retry declined or unavailable. {reason} Do not repeat this request."
            )));
        }
        // A one-time command approval has already been consumed. Check it again.
        if !eligible() {
            return Ok(skip());
        }
        let authorization = self
            .authorize_tool(session, turn, seq, call, false, Some(tx), cancel)
            .await?;
        if !eligible()
            || !allowed()
            || !self
                .folder_access(session, turn, false)
                .covers(&cache.path, true)
        {
            return Ok(skip());
        }
        Ok(authorization)
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use super::Root;
    use crate::tools::ToolFuture;
    use std::sync::atomic::AtomicUsize;

    struct FailedBuild {
        cache: PathBuf,
        attempts: AtomicUsize,
        fails_again: bool,
    }

    impl Tool for FailedBuild {
        fn definition(&self) -> epicradle_types::ToolDefinition {
            ToolRegistry::with_builtins()
                .get("shell")
                .unwrap()
                .definition()
        }

        fn execute<'a>(&'a self, ctx: &'a ToolContext, args: serde_json::Value) -> ToolFuture<'a> {
            Box::pin(async move {
                self.execute_with_cache_diagnostic(ctx, args, &mut None)
                    .await
            })
        }

        fn execute_with_cache_diagnostic<'a>(
            &'a self,
            ctx: &'a ToolContext,
            args: serde_json::Value,
            diagnostic: &'a mut Option<epicradle_sandbox::access::Root>,
        ) -> ToolFuture<'a> {
            Box::pin(async move {
                assert_eq!(args["command"], "cargo check");
                let attempt = self.attempts.fetch_add(1, Ordering::Relaxed);
                assert_eq!(ctx.extra_write_roots.contains(&self.cache), attempt == 1);
                let output = if attempt == 0 || self.fails_again {
                    *diagnostic = Some(Root {
                        path: self.cache.clone(),
                        write: true,
                        origin: epicradle_sandbox::access::Origin::Project,
                        source: "preset rust".into(),
                    });
                    ToolOutput::err("failed to create cache index")
                } else {
                    ToolOutput::ok("build passed")
                };
                Ok(ToolExecution {
                    output,
                    snapshots: Vec::new(),
                })
            })
        }
    }

    #[tokio::test]
    async fn cache_retry_requires_approval_and_runs_at_most_once() {
        let cache = tempfile::tempdir().unwrap();
        for (trusted, approve, fails_again, blocked) in [
            (true, true, false, false),
            (true, true, true, false),
            (true, false, false, false),
            (false, false, false, false),
            (true, false, false, true),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let shell = Arc::new(FailedBuild {
                cache: cache.path().canonicalize().unwrap(),
                attempts: AtomicUsize::new(0),
                fails_again,
            });
            let mut tools = ToolRegistry::with_builtins();
            tools.register(shell.clone());
            let provider = crate::MockProvider::scripted(vec![
                vec![
                    ProviderDelta::ToolUse(ToolCall::new(
                        ToolCallId::new(),
                        "shell",
                        serde_json::json!({"command":"cargo check"}),
                    )),
                    ProviderDelta::Done(FinishReason::ToolUse),
                ],
                vec![
                    ProviderDelta::TextDelta("done".into()),
                    ProviderDelta::Done(FinishReason::Stop),
                ],
            ]);
            let kernel = LocalKernel::new(
                KernelConfig {
                    workspace: dir.path().into(),
                    budget_limits: BudgetLimits::default(),
                    approval_mode: ApprovalMode::AutoApproveAll,
                    max_tokens: 1024,
                },
                EventStore::open_in_memory().unwrap(),
                CasStore::open(dir.path().join(".cas")).unwrap(),
                Arc::new(provider),
                tools,
                load_workspace_harness(dir.path()).unwrap(),
            );
            if blocked {
                std::fs::create_dir_all(dir.path().join(".epicradle")).unwrap();
                std::fs::write(
                    dir.path().join(".epicradle/policy.cedar"),
                    r#"
                    forbid (principal, action == Action::"sandbox_write", resource)
                    when { context.sandbox_preset == "rust" };
                "#,
                )
                .unwrap();
            }
            kernel.set_workspace_trusted(trusted).unwrap();
            let session = kernel.create_session("cache retry".into()).await.unwrap();
            let (tx, mut rx) = mpsc::channel::<ApprovalRequest>(4);
            let respond = async {
                let mut prompts = 0;
                while let Some(req) = rx.recv().await {
                    let mut decision = ApprovalDecision::AllowOnce;
                    if let Some(access) = req.access {
                        assert!(access.write);
                        assert_eq!(Path::new(&access.folder), shell.cache);
                        assert!(req.intent.unwrap().contains("cargo check"));
                        prompts += 1;
                        if !approve {
                            decision = ApprovalDecision::Deny;
                        }
                    }
                    let _ = req.reply.send(decision);
                }
                prompts
            };
            let (result, prompts) = tokio::join!(
                kernel.submit_turn(
                    session.id,
                    "check".into(),
                    CancellationToken::new(),
                    Some(tx)
                ),
                respond
            );
            result.unwrap();
            assert_eq!(prompts, usize::from(trusted && !blocked));
            assert_eq!(
                shell.attempts.load(Ordering::Relaxed),
                1 + usize::from(approve)
            );
            let events = kernel.load_events(session.id).await.unwrap();
            assert!(events.iter().any(|e| matches!(&e.kind, EventKind::ToolCallCompleted {output, ..}
                if output.is_error == (!approve || fails_again) && output.content.contains("Retried once") == approve)));
        }
    }
}
