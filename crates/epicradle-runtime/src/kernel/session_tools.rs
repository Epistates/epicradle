//! Agent counterparts of selected operator commands. Never parse or execute slash text.
use super::{
    AgentClass, KernelService, LocalKernel, RuntimeError, SessionId, ToolCall, ToolExecution,
    ToolOutput,
};
use serde_json::{Value, json};

// Discovery only, not authorization. Omit specific built-ins, not custom tools or
// entire namespaces. A worker can ask its coordinator for missing capabilities via team.
fn offered_to(role: Option<AgentClass>, name: &str) -> bool {
    let Some(role @ (AgentClass::Lite | AgentClass::Reviewer)) = role else {
        return true;
    };
    match name {
        "write_file" | "edit_file" | "apply_patch" | "file_manage" | "session_spawn"
        | "session_send" | "session_status" | "session_read" | "session_stop"
        | "session_cleanup" | "session_set_model" | "crewmate_spawn" | "mission_plan"
        | "card_propose" | "crystallize_skill" | "memory_record" | "artifact_publish"
        | "ask_user" | "handoff" => false,
        "shell" | "bg_process" | "task_run" | "run_harness_script" | "wait" => {
            role == AgentClass::Reviewer
        }
        _ => true,
    }
}

impl LocalKernel {
    pub(super) fn new_pin_tools(
        &self,
        id: SessionId,
    ) -> Result<Vec<epicradle_types::ToolDefinition>, RuntimeError> {
        let role = self
            .store
            .lock()
            .get_session(&id)?
            .and_then(|s| s.agent_class);
        Ok(self.tools.definitions_matching(|name| {
            offered_to(role, name)
                && match name {
                    "session_spawn" => self.delegation_depth < 3,
                    "handoff" => self.can_publish_handoff(id),
                    _ => true,
                }
        }))
    }

    // Check at dispatch as well as discovery: a pinned tool list may predate a fork.
    pub(super) fn can_publish_handoff(&self, id: SessionId) -> bool {
        self.approval_owner.is_none()
            && self.delegation_depth == 0
            && matches!(self.store.lock().get_session(&id), Ok(Some(session))
                if session.parent_session_id.is_none() && session.agent_class.is_none())
    }

    pub(super) async fn session_tool(&self, id: SessionId, call: &ToolCall) -> ToolExecution {
        let result = match call.name.as_str() {
            "handoff" => self.write_handoff(id).await.map(|path| {
                // Return a stable per-chat reference, never the shared latest copy.
                let path = std::path::Path::new(&path);
                let relative = path.strip_prefix(&self.config.workspace).unwrap_or(path);
                json!({"path":relative, "session_id":id})
            }),
            "session_inspect" => self.inspect_session(id, &call.arguments).await,
            _ => unreachable!("only registered session tools reach this handler"),
        };
        ToolExecution {
            output: match result {
                Ok(value) => ToolOutput::ok(value.to_string()),
                Err(err) => ToolOutput::err(err.to_string()),
            },
            snapshots: Vec::new(),
        }
    }

    async fn context_xray(&self, id: SessionId) -> Result<Value, RuntimeError> {
        use crate::compaction::{estimate_request, estimate_request_owned};

        // A tool call follows a model request, so a pin should already exist. Never
        // substitute today's harness for the one this session actually sent.
        let Some(pin) = self.load_pin(&id)? else {
            return Err(RuntimeError::InvalidInput(
                "Context X-Ray needs this session's pinned request.".into(),
            ));
        };
        let (messages, _) = self.reconstruct_history(&id)?;
        let (total, mut messages) = estimate_request_owned(&pin.system, messages, &pin.tools, None);
        // Attribute marginal costs, including request framing in the system bucket.
        // Bound each subtotal so estimator rounding cannot underflow a bucket.
        let before = messages.len();
        messages.retain(|message| message.role != epicradle_types::Role::Tool);
        let without_results = if before == messages.len() {
            total
        } else {
            estimate_request_owned(&pin.system, messages, &pin.tools, None)
                .0
                .min(total)
        };
        let fixed = estimate_request(&pin.system, &[], &pin.tools, None).min(without_results);
        let system = estimate_request(&pin.system, &[], &[], None).min(fixed);
        let model = self.resolve_model_for_session(&id, epicradle_types::AgentClass::Orchestrator);
        let limits = self.limits_for(&model).await;
        let pressure = context_pressure(
            limits.window,
            self.compact_threshold(limits),
            self.calibrated_tokens(&model, total),
            total - without_results,
            without_results - fixed,
        );
        Ok(json!({"pressure": pressure, "estimated_tokens": {
            "system_and_framing": system,
            "tool_schemas": fixed - system,
            "other_messages": without_results - fixed,
            "tool_results": total - without_results,
            "total": total
        }}))
    }

    async fn inspect_session(&self, id: SessionId, args: &Value) -> Result<Value, RuntimeError> {
        match args.get("view").and_then(Value::as_str) {
            Some("checklist") => Ok(json!({"items":self.current_checklist(id)})),
            Some("xray") => self.context_xray(id).await,
            Some("meter") => {
                let meter = self.session_meter(id).await?;
                Ok(json!({
                    "est_context_tokens":meter.est_context_tokens, "context_window":meter.context_window,
                    "context_pct":meter.context_pct, "spent_usd":meter.spent_usd,
                    "max_budget_usd":meter.max_budget_usd, "turns":meter.turns,
                    "max_turns":meter.max_turns, "max_output_tokens":meter.max_output_tokens,
                    "latest_checkpoint_id":meter.latest_checkpoint_id
                }))
            }
            Some("checkpoints") => {
                let checkpoints = self.list_checkpoints(id).await?;
                let total = checkpoints.len();
                let recent: Vec<_> = checkpoints.into_iter().take(10).map(|cp| json!({
                    "checkpoint_id":cp.checkpoint_id, "seq":cp.seq, "timestamp":cp.timestamp,
                    "label":cp.label.chars().take(120).collect::<String>()
                })).collect();
                Ok(json!({"total":total, "checkpoints":recent}))
            }
            _ => Err(RuntimeError::InvalidInput(
                "Use view: checklist, meter, xray or checkpoints.".into(),
            )),
        }
    }
}

// Advice is static and opt-in via X-Ray. Never add observations from the conversation.
fn context_pressure(
    window: u64,
    threshold: u64,
    calibrated: u64,
    results: u64,
    other: u64,
) -> Value {
    let remaining = window.min(threshold).saturating_sub(calibrated);
    let mut pressure = json!({
        "context_window": window,
        "compact_threshold": threshold,
        "calibrated_tokens": calibrated,
        "headroom_tokens": remaining,
    });
    if remaining <= crate::compaction::inline_output_budget_tokens(window) as u64 {
        let advice = if remaining == 0 {
            "At the context limit or compaction threshold. Preserve pending decisions before more reads."
        } else if results > other {
            "Tool results dominate history. Narrow searches and read only matching lines."
        } else {
            "Little context remains. Keep replies short and summarize decisions before more work."
        };
        pressure["advice"] = json!(advice);
    }
    pressure
}

#[cfg(test)]
mod tests {
    use super::context_pressure;

    #[test]
    fn worker_schema_budgets() {
        use super::{AgentClass, offered_to};
        use crate::compaction::estimate_request;
        let registry = crate::ToolRegistry::with_builtins();
        let baseline = estimate_request("", &[], &[], None);
        let measure = |role| {
            let tools = registry.definitions_matching(|name| offered_to(role, name));
            let tokens = estimate_request("", &[], &tools, None) - baseline;
            eprintln!(
                "{role:?}: {} tools, {tokens} estimated schema tokens",
                tools.len()
            );
            tokens
        };
        let full = measure(None);
        assert_eq!(measure(Some(AgentClass::Coder)), full);
        assert_eq!(measure(Some(AgentClass::Orchestrator)), full);
        let lite = measure(Some(AgentClass::Lite));
        let reviewer = measure(Some(AgentClass::Reviewer));
        // Based on X-Ray's marginal request estimate, not provider billing. Leave
        // room for small schema changes but catch an accidental full registry.
        assert!(lite <= 5_100 && lite * 2 <= full, "Lite: {lite} of {full}");
        assert!(
            reviewer <= 6_600 && reviewer * 3 <= full * 2,
            "Reviewer: {reviewer} of {full}"
        );
        assert!(full <= 10_700, "Full: {full}");
        for role in [AgentClass::Lite, AgentClass::Reviewer] {
            assert!(offered_to(Some(role), "custom_extension"));
        }
    }

    #[test]
    fn context_pressure_warns_only_within_one_inline_result() {
        let budget = crate::compaction::inline_output_budget_tokens(200_000) as u64;
        let pressure =
            |space, results| context_pressure(200_000, 150_000, 150_000 - space, results, 50_000);
        assert!(pressure(budget + 1, 80_000).get("advice").is_none());
        assert!(
            pressure(budget, 80_000)["advice"]
                .as_str()
                .unwrap()
                .contains("Tool results")
        );
        assert!(
            pressure(budget, 10_000)["advice"]
                .as_str()
                .unwrap()
                .contains("summarize")
        );
        let capped = context_pressure(100_000, 150_000, 100_001, 0, 0);
        assert_eq!(capped["headroom_tokens"], 0);
        assert!(capped["advice"].as_str().unwrap().contains("threshold"));
    }
}
