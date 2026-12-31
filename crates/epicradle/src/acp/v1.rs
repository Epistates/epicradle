//! ACP v1 text turns. Plain string prompts retain the original epiCradle wire format.
use super::{
    ApprovalDecision, ApprovalRequest, EventKind, PendingApprovals, SessionId, Value, json, lock,
};
use epicradle_types::FinishReason;

/// The process has one workspace. Never silently accept a request for a different project.
pub(super) fn check_session(
    params: &Value,
    workspace: &std::path::Path,
) -> Result<(), &'static str> {
    if let Some(cwd) = params.get("cwd") {
        let path = std::path::Path::new(cwd.as_str().ok_or("expected a workspace path")?);
        if !path.is_absolute() || path.canonicalize().as_deref().ok() != Some(workspace) {
            return Err("cwd must match the workspace used to start epiCradle");
        }
    }
    if let Some(servers) = params.get("mcpServers")
        && !servers.as_array().is_some_and(Vec::is_empty)
    {
        return Err("configure MCP servers in epiCradle before starting the session");
    }
    Ok(())
}

pub(super) fn text(blocks: &[Value]) -> Result<String, &'static str> {
    if blocks.is_empty() {
        return Err("expected at least one text block");
    }
    let mut text = String::new();
    for block in blocks {
        if block["type"] != "text" {
            return Err("only ACP text blocks are supported");
        }
        text.push_str(
            block["text"]
                .as_str()
                .ok_or("missing text in prompt block")?,
        );
    }
    Ok(text)
}

pub(super) fn update(event: &EventKind) -> Option<Value> {
    match event {
        EventKind::AssistantDelta { text, thinking, .. } => Some(json!({
            "sessionUpdate": if *thinking { "agent_thought_chunk" } else { "agent_message_chunk" },
            "content": {"type":"text", "text":text}
        })),
        EventKind::ToolCallCompleted {
            call_id,
            tool_name,
            output,
            ..
        } => Some(json!({
            "sessionUpdate":"tool_call", "toolCallId":call_id, "title":tool_name,
            "status": if output.is_error { "failed" } else { "completed" },
            "content":[{"type":"content","content":{"type":"text","text":output.content}}]
        })),
        _ => None,
    }
}

pub(super) fn permission(id: &str, sid: SessionId, req: &ApprovalRequest) -> Value {
    let mut description = req.reason.clone();
    if let Some(detail) = &req.detail {
        description.push('\n');
        description.push_str(detail);
    }
    json!({
        "jsonrpc":"2.0", "id":id, "method":"session/request_permission",
        "params":{
            "sessionId":sid,
            "toolCall":{
                "toolCallId":req.call_id, "title":format!("{}: {}", req.tool_name, req.reason),
                "status":"pending",
                "content":[{"type":"content","content":{"type":"text","text":description}}]
            },
            "options":[
                {"optionId":"allow-once","name":"Allow once","kind":"allow_once"},
                {"optionId":"reject-once","name":"Deny","kind":"reject_once"}
            ]
        }
    })
}

// Only a complete selected response to the outstanding server request grants access.
// A stale reply cannot authorize a subsequent call, even if a tool ID is reused.
pub(super) fn resolve(pending: &PendingApprovals, message: &Value) {
    let Some(id) = message["id"]
        .as_str()
        .filter(|id| id.starts_with("permission-"))
    else {
        return;
    };
    let Some((_, _, sender)) = lock(pending).remove(id) else {
        return;
    };
    let outcome = &message["result"]["outcome"];
    let decision = if message["jsonrpc"] == "2.0"
        && message.get("error").is_none()
        && outcome["outcome"] == "selected"
        && outcome["optionId"] == "allow-once"
    {
        ApprovalDecision::AllowOnce
    } else {
        ApprovalDecision::Deny
    };
    let _ = sender.send(decision);
}

pub(super) fn stop(reason: FinishReason) -> Result<&'static str, &'static str> {
    match reason {
        FinishReason::Stop => Ok("end_turn"),
        FinishReason::MaxTokens => Ok("max_tokens"),
        FinishReason::BudgetExceeded | FinishReason::StepLimit => Ok("max_turn_requests"),
        FinishReason::Cancelled => Ok("cancelled"),
        FinishReason::Failed | FinishReason::ToolUse => Err("turn did not complete"),
    }
}
