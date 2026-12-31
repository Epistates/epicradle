//! `OpenTelemetry` `GenAI` Semantic Conventions `OTLP/JSON` exporter over persisted session events.

use std::fmt::Write as _;

use epicradle_policy::SecretRedactor;
use epicradle_storage::SessionSummary;
use epicradle_types::{EventEnvelope, EventKind};
use serde_json::{Value, json};

/// Exports a persisted session and its [`EventEnvelope`] log into OTLP/JSON (`resourceSpans`).
pub fn export_session_otlp_json(session: &SessionSummary, events: &[EventEnvelope]) -> Value {
    let trace_id = format!("{:032x}", session.id.as_ulid().0);
    let root_span_id = span_id_from_seed(0, &session.id.to_string());

    let start_ns = events
        .first()
        .map_or(0, |e| e.timestamp.as_nanosecond().max(0) as u64);
    let end_ns = events
        .last()
        .map_or(start_ns + 1, |e| e.timestamp.as_nanosecond().max(0) as u64);

    let mut spans = vec![json!({
        "traceId": trace_id,
        "spanId": root_span_id,
        "name": "epicradle.session",
        "kind": 1,
        "startTimeUnixNano": start_ns.to_string(),
        "endTimeUnixNano": end_ns.max(start_ns + 1).to_string(),
        "attributes": [
            kv_str("epicradle.session.id", &session.id.to_string()),
            kv_str("epicradle.session.title", &session.title),
            kv_str("gen_ai.request.model", &session.model),
            kv_int("epicradle.event_count", events.len() as i64),
        ]
    })];

    let mut turn_start_ns: Option<u64> = None;
    let mut active_turn_span: Option<String> = None;
    let mut active_refusal: Option<(epicradle_types::TurnRefusalKind, String)> = None;
    let mut active_usage_in = 0i64;
    let mut active_usage_out = 0i64;
    let mut active_cache_read = 0i64;
    let mut active_cost = 0.0_f64;

    for env in events {
        let ts = env.timestamp.as_nanosecond().max(0) as u64;
        match &env.kind {
            EventKind::TurnStarted {
                turn_id, refused, ..
            } => {
                active_refusal = refused.as_ref().map(|r| (r.kind, r.reason.clone()));
                turn_start_ns = Some(ts);
                active_turn_span = Some(span_id_from_seed(env.seq, &turn_id.to_string()));
                active_usage_in = 0;
                active_usage_out = 0;
                active_cache_read = 0;
                active_cost = 0.0;
            }
            EventKind::BudgetRecorded {
                usage, cost_usd, ..
            } => {
                active_usage_in += usage.input_tokens as i64;
                active_usage_out += usage.output_tokens as i64;
                active_cache_read += usage.cache_read_tokens as i64;
                active_cost += *cost_usd;
            }
            EventKind::ToolCallCompleted {
                tool_name,
                output,
                duration_ms,
                ..
            } => {
                let dur_ns = (*duration_ms).saturating_mul(1_000_000).max(1_000);
                let tool_start = ts.saturating_sub(dur_ns);
                let sid = span_id_from_seed(env.seq, tool_name);
                let parent = active_turn_span.as_deref().unwrap_or(root_span_id.as_str());
                spans.push(json!({
                    "traceId": trace_id,
                    "spanId": sid,
                    "parentSpanId": parent,
                    "name": "gen_ai.execute_tool",
                    "kind": 3,
                    "startTimeUnixNano": tool_start.to_string(),
                    "endTimeUnixNano": ts.max(tool_start + 1).to_string(),
                    "attributes": [
                        kv_str("gen_ai.tool.name", tool_name),
                        kv_int("epicradle.tool.duration_ms", *duration_ms as i64),
                        kv_bool("epicradle.tool.is_error", output.is_error),
                    ]
                }));
            }
            EventKind::SwarmNodeUpdated {
                dag_id,
                node_id,
                role,
                status,
                ..
            } => {
                let sid = span_id_from_seed(env.seq, node_id);
                spans.push(json!({
                    "traceId": trace_id,
                    "spanId": sid,
                    "parentSpanId": root_span_id,
                    "name": "epicradle.swarm.node",
                    "kind": 1,
                    "startTimeUnixNano": ts.to_string(),
                    "endTimeUnixNano": (ts + 1000).to_string(),
                    "attributes": [
                        kv_str("epicradle.swarm.dag_id", dag_id),
                        kv_str("epicradle.swarm.node_id", node_id),
                        kv_str("epicradle.swarm.role", role),
                        kv_str("epicradle.swarm.status", status),
                    ]
                }));
            }
            EventKind::TurnCompleted { finish_reason, .. } => {
                let t_start = turn_start_ns.take().unwrap_or(ts);
                let t_span = active_turn_span
                    .take()
                    .unwrap_or_else(|| span_id_from_seed(env.seq, "turn"));
                let mut attributes = vec![
                    kv_str("gen_ai.system", "epicradle"),
                    kv_str("gen_ai.request.model", &session.model),
                    kv_int("gen_ai.usage.input_tokens", active_usage_in),
                    kv_int("gen_ai.usage.output_tokens", active_usage_out),
                    kv_int("gen_ai.usage.cache_read_input_tokens", active_cache_read),
                    kv_double("epicradle.cost_usd", active_cost),
                    kv_str(
                        "gen_ai.response.finish_reasons",
                        &format!("{finish_reason:?}"),
                    ),
                ];
                if let Some((kind, reason)) = active_refusal.take() {
                    attributes.push(kv_str("epicradle.turn.refused", &format!("{kind:?}")));
                    attributes.push(kv_str("epicradle.turn.refused_reason", &reason));
                }
                spans.push(json!({
                    "traceId": trace_id,
                    "spanId": t_span,
                    "parentSpanId": root_span_id,
                    "name": "gen_ai.chat",
                    "kind": 3,
                    "startTimeUnixNano": t_start.to_string(),
                    "endTimeUnixNano": ts.max(t_start + 1).to_string(),
                    "attributes": attributes,
                }));
            }
            _ => {}
        }
    }

    json!({
        "resourceSpans": [{
            "resource": {
                "attributes": [
                    kv_str("service.name", "epicradle"),
                    kv_str("service.version", env!("CARGO_PKG_VERSION")),
                    kv_str("epicradle.workspace", &session.workspace.display().to_string()),
                ]
            },
            "scopeSpans": [{
                "scope": { "name": "epicradle.genai", "version": env!("CARGO_PKG_VERSION") },
                "spans": spans
            }]
        }]
    })
}

fn span_id_from_seed(seq: u64, tag: &str) -> String {
    let mut h = blake3::Hasher::new();
    h.update(&seq.to_le_bytes());
    h.update(tag.as_bytes());
    let bytes = h.finalize();
    let mut out = String::with_capacity(16);
    for b in &bytes.as_bytes()[..8] {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn kv_str(key: &str, val: &str) -> Value {
    json!({ "key": key, "value": { "stringValue": val } })
}

fn kv_int(key: &str, val: i64) -> Value {
    json!({ "key": key, "value": { "intValue": val.to_string() } })
}

fn kv_bool(key: &str, val: bool) -> Value {
    json!({ "key": key, "value": { "boolValue": val } })
}

fn kv_double(key: &str, val: f64) -> Value {
    json!({ "key": key, "value": { "doubleValue": val } })
}

/// Pushes an `OTLP/JSON` trace payload to an `OTLP/HTTP` collector endpoint (e.g., `/v1/traces`).
pub async fn push_session_otlp_http(
    endpoint: &str,
    payload: &Value,
) -> Result<u16, crate::RuntimeError> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| crate::RuntimeError::Transport(e.to_string()))?;

    let resp = client
        .post(endpoint)
        .header("content-type", "application/json")
        .json(payload)
        .send()
        .await
        .map_err(|e| crate::RuntimeError::Transport(e.to_string()))?;

    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(crate::RuntimeError::Transport(format!(
            "OTLP collector returned HTTP {}: {}",
            status.as_u16(),
            body.trim()
        )));
    }
    Ok(status.as_u16())
}

/// Renders a persisted session and its [`EventEnvelope`] log into a portable Markdown transcript.
#[must_use]
pub fn export_session_markdown(session: &SessionSummary, events: &[EventEnvelope]) -> String {
    use std::fmt::Write as _;

    let mut out = String::new();
    let _ = writeln!(out, "# epiCradle Session: {}\n", session.title);
    let _ = writeln!(out, "- **Session ID:** `{}`", session.id);
    let _ = writeln!(out, "- **Model:** `{}`", session.model);
    let _ = writeln!(out, "- **Workspace:** `{}`", session.workspace.display());
    let _ = writeln!(out, "- **Events:** {}\n", events.len());
    out.push_str("---\n\n");

    for env in events {
        match &env.kind {
            EventKind::TurnStarted {
                refused: Some(refusal),
                user_prompt,
                ..
            } => {
                let shown = if refusal.prompt_withheld {
                    "(prompt withheld)".to_owned()
                } else {
                    SecretRedactor::redact(user_prompt).text
                };
                let _ = writeln!(
                    out,
                    "## Refused prompt (`#{}`): {}\n\n{}\n",
                    env.seq, refusal.reason, shown
                );
            }
            EventKind::TurnStarted { user_prompt, .. } => {
                let prompt_redacted = SecretRedactor::redact(user_prompt).text;
                let _ = writeln!(out, "## User (`#{}`)\n\n{}\n", env.seq, prompt_redacted);
            }
            EventKind::AssistantMessage { message, .. } => {
                let txt = SecretRedactor::redact(&message.joined_text()).text;
                if !txt.trim().is_empty() {
                    let _ = writeln!(out, "### Assistant (`#{}`)\n\n{}\n", env.seq, txt);
                }
            }
            EventKind::ToolCallCompleted {
                tool_name,
                output,
                duration_ms,
                ..
            } => {
                let status = if output.is_error { "error" } else { "ok" };
                let first_line =
                    SecretRedactor::redact(output.content.lines().next().unwrap_or("")).text;
                let _ = writeln!(
                    out,
                    "- **Tool `{tool_name}`** ({status}, {duration_ms}ms): `{first_line}`",
                );
            }
            EventKind::PolicyEvaluated { audit, .. } => {
                let target_redacted = SecretRedactor::redact(&audit.target).text;
                let reason_redacted = SecretRedactor::redact(&audit.reason).text;
                let _ = writeln!(
                    out,
                    "- **Policy [{:?}]** `{}` on `{target_redacted}` — {reason_redacted}",
                    audit.effect, audit.tool_name,
                );
            }
            EventKind::SubagentCompleted {
                agent_name,
                child_session_id,
                summary,
            } => {
                let summary_redacted = SecretRedactor::redact(summary).text;
                let _ = writeln!(
                    out,
                    "\n> **Subagent `{agent_name}`** (`{child_session_id}`):\n> {}\n",
                    summary_redacted.replace('\n', "\n> ")
                );
            }
            EventKind::ContextCompacted {
                through_seq,
                compacted_events,
                saved_est_tokens,
                summary,
                ..
            } => {
                let summary_redacted = SecretRedactor::redact(summary).text;
                let _ = writeln!(
                    out,
                    "\n> **Context Compacted** through `#{through_seq}` ({compacted_events} events, ~{saved_est_tokens} tokens saved):\n> {}\n",
                    summary_redacted.replace('\n', "\n> ")
                );
            }
            EventKind::SwarmPatchCaptured {
                node_id,
                patch_hash,
                diff,
                ..
            } => {
                let diff_redacted = SecretRedactor::redact(diff).text;
                let _ = writeln!(
                    out,
                    "\n### Swarm Patch `{node_id}` (`{}`)\n\n```diff\n{}\n```\n",
                    patch_hash.short(),
                    diff_redacted.trim_end()
                );
            }
            EventKind::CrewmateRegistered { slug, role, .. } => {
                let _ = writeln!(out, "- **Crewmate Registered** `{slug}` — {role}");
            }
            EventKind::MemoryFactRecorded {
                key, tier, tainted, ..
            } => {
                let _ = writeln!(
                    out,
                    "- **Memory Recorded** `{key}` (`{}`, tainted={tainted})",
                    tier.as_cedar_str()
                );
            }
            EventKind::MemoryFactPromoted {
                fact_id,
                from_tier,
                to_tier,
                approved_by,
            } => {
                let _ = writeln!(
                    out,
                    "- **Memory Promoted** `{fact_id}` ({} -> {}) by `{approved_by}`",
                    from_tier.as_cedar_str(),
                    to_tier.as_cedar_str()
                );
            }
            EventKind::ArtifactPublished {
                slug,
                version,
                kind,
                blob_hash,
                ..
            } => {
                let _ = writeln!(
                    out,
                    "- **Artifact Published** `{slug}` v{version} ({kind:?}, `{}`)",
                    blob_hash.short()
                );
            }
            EventKind::ActionCardCreated {
                kind,
                attention,
                title,
                ..
            } => {
                let title_redacted = SecretRedactor::redact(title).text;
                let _ = writeln!(
                    out,
                    "- **Action Card** [{attention:?}/{kind:?}] {title_redacted}"
                );
            }
            EventKind::ActionCardResolved {
                card_id,
                choice,
                resolved_by,
            } => {
                let _ = writeln!(
                    out,
                    "- **Action Card Resolved** `{card_id}`: `{choice}` by `{resolved_by}`"
                );
            }
            EventKind::MissionCheckpointed {
                slug,
                status,
                completed_nodes,
                total_nodes,
                ..
            } => {
                let _ = writeln!(
                    out,
                    "- **Mission Checkpointed** `{slug}` [{status:?}] ({completed_nodes}/{total_nodes})"
                );
            }
            EventKind::VerificationGateCompleted {
                node_id,
                attempt,
                passed,
                summary,
                ..
            } => {
                let _ = writeln!(
                    out,
                    "- **Verification Gate** `{node_id}` #{attempt} (passed={passed}): {summary}"
                );
            }
            EventKind::ScheduleRegistered {
                slug,
                trigger_label,
                ..
            } => {
                let _ = writeln!(out, "- **Schedule Registered** `{slug}` ({trigger_label})");
            }
            EventKind::TriggerEvaluated {
                outcome,
                llm_invoked,
                summary,
                ..
            } => {
                let _ = writeln!(
                    out,
                    "- **Trigger Evaluated** [{outcome:?}] (llm={llm_invoked}): {summary}"
                );
            }
            EventKind::WebhookReceived {
                source,
                idempotency_key,
                verified,
                ..
            } => {
                let _ = writeln!(
                    out,
                    "- **Webhook Received** `{source}` (`{idempotency_key}`, verified={verified})"
                );
            }
            EventKind::MeshNodeUpdated {
                slug,
                status,
                endpoint,
                ..
            } => {
                let _ = writeln!(out, "- **Mesh Node** `{slug}` [{status:?}] ({endpoint})");
            }
            EventKind::MeshDispatchCompleted {
                slug,
                dag_node_id,
                output_blob_hash,
                duration_ms,
                ..
            } => {
                let hash_label = output_blob_hash
                    .as_ref()
                    .map_or("none", epicradle_types::BlobHash::short);
                let _ = writeln!(
                    out,
                    "- **Mesh Dispatch** `{slug}/{dag_node_id}` artifact=`{hash_label}` ({duration_ms}ms)"
                );
            }
            EventKind::ChannelCallbackProcessed {
                bridge_slug,
                kind,
                human_id,
                card_id,
                choice,
                ..
            } => {
                let _ = writeln!(
                    out,
                    "- **Channel Callback** `{bridge_slug}` ({kind:?}) card `{card_id}` -> `{choice}` by `{human_id}`"
                );
            }
            EventKind::DeploymentUpdated {
                artifact_slug,
                target,
                status,
                preview_url,
                ..
            } => {
                let url = preview_url.as_deref().unwrap_or("none");
                let _ = writeln!(
                    out,
                    "- **Deployment** `{artifact_slug}` [{target:?}/{status:?}] url={url}"
                );
            }
            _ => {}
        }
    }

    out
}
