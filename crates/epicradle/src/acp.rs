//! Concurrent Agent Client Protocol (ACP) stdio JSON-RPC 2.0 server (`epicradle acp`).
//!
//! Enables IDEs (Zed, Neovim, `JetBrains`, VS Code extensions) to drive epiCradle sessions,
//! stream responses via `session/update`, decide permissions with `session/request_permission`
//! or the legacy `session/approve` method, cancel turns, fork history, and query repo maps.

pub(super) mod client;
mod v1;

use epicradle_types::sync::lock;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use epicradle_runtime::{ApprovalRequest, KernelService};
use epicradle_tui::SeqCursor;
use epicradle_types::{
    ActionCardStatus, ApprovalDecision, ArtifactKind, CrewmateId, CrewmateSpec, CrewmateStatus,
    EventEnvelope, EventId, EventKind, MemoryFactId, MemoryFactStatus, MemoryTier, MissionConfig,
    MissionStatus, ScheduleSpec, ScheduleStatus, SessionId, ToolCallId,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

static NEXT_ACP_TURN_GEN: AtomicU64 = AtomicU64::new(1);

type ActiveTurns = Arc<Mutex<HashMap<SessionId, (u64, CancellationToken)>>>;
type PendingApprovals =
    Arc<Mutex<HashMap<String, (u64, SessionId, epicradle_runtime::ApprovalReplyTx)>>>;

/// Longest request line the server accepts. Longer lines are skipped and answered with an error.
const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;
/// Messages waiting to be written. A client that stops reading slows the producers down
/// instead of growing memory without limit.
const OUT_QUEUE_LEN: usize = 256;

type Out = mpsc::Sender<Value>;
/// What has already been sent to the client, per session. Several prompt tasks can watch the
/// same session, and this keeps each event from being sent twice.
type Forwarded = Arc<Mutex<HashMap<SessionId, Sent>>>;

/// Live-only events remembered per session, to tell a second watcher's copy apart.
const LIVE_SEEN_LEN: usize = 512;

/// The events of one session already sent to the client.
#[derive(Default)]
struct Sent {
    /// Highest stored sequence sent.
    cursor: SeqCursor,
    /// The newest live-only events sent. They have no sequence, so they go by event id.
    live: VecDeque<EventId>,
}

impl Sent {
    /// Returns true if `env` has not been sent yet, and records it as sent.
    fn admit(&mut self, env: &EventEnvelope) -> bool {
        if env.seq > 0 {
            return self.cursor.admit(env);
        }
        if self.live.contains(&env.id) {
            return false;
        }
        if self.live.len() == LIVE_SEEN_LEN {
            self.live.pop_front();
        }
        self.live.push_back(env.id);
        true
    }
}

/// Methods that can run for a long time. They run as tasks so the read loop keeps handling
/// `session/cancel` and `session/approve`.
fn is_slow_method(method: &str) -> bool {
    matches!(
        method,
        "session/compact"
            | "session/reflect"
            | "mission/run"
            | "schedule/tick"
            | "schedule/webhook"
            | "harness/eval"
            | "repo/map"
    )
}

enum Framed {
    Eof,
    Line(String),
    TooLong,
}

/// Reads newline-terminated lines with a size limit. Keeps its progress in the struct, so
/// a read that is dropped half way (by `select!`) loses nothing.
#[derive(Default)]
struct LineFramer {
    buf: Vec<u8>,
    too_long: bool,
}

impl LineFramer {
    async fn next<R: AsyncBufRead + Unpin>(
        &mut self,
        reader: &mut R,
        max: usize,
    ) -> std::io::Result<Framed> {
        loop {
            let chunk = reader.fill_buf().await?;
            if chunk.is_empty() {
                if self.buf.is_empty() && !self.too_long {
                    return Ok(Framed::Eof);
                }
                return Ok(self.finish());
            }
            let newline = chunk.iter().position(|b| *b == b'\n');
            let take = newline.unwrap_or(chunk.len());
            if !self.too_long {
                if self.buf.len() + take > max {
                    self.too_long = true;
                    self.buf = Vec::new();
                } else {
                    self.buf.extend_from_slice(&chunk[..take]);
                }
            }
            let consumed = newline.map_or(take, |_| take + 1);
            reader.consume(consumed);
            if newline.is_some() {
                return Ok(self.finish());
            }
        }
    }

    fn finish(&mut self) -> Framed {
        let too_long = std::mem::take(&mut self.too_long);
        let buf = std::mem::take(&mut self.buf);
        if too_long {
            Framed::TooLong
        } else {
            Framed::Line(String::from_utf8_lossy(&buf).into_owned())
        }
    }
}

/// Runs the concurrent stdio JSON-RPC 2.0 ACP loop over `reader` and `writer`.
pub async fn run_acp_io<R, W>(
    kernel: Arc<dyn KernelService>,
    reader: R,
    mut writer: W,
    workspace: &std::path::Path,
) -> color_eyre::Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin + Send,
{
    let mut reader = reader;
    let (out_tx, mut out_rx) = mpsc::channel::<Value>(OUT_QUEUE_LEN);
    // The writer runs beside the read loop, so a full queue never blocks the loop that
    // would drain it.
    let write_all = async {
        while let Some(msg) = out_rx.recv().await {
            write_json_line(&mut writer, &msg).await?;
        }
        Ok::<(), std::io::Error>(())
    };
    let serve = serve_requests(kernel, &mut reader, out_tx, workspace);
    let (written, served) = tokio::join!(write_all, serve);
    served?;
    written?;
    Ok(())
}

async fn serve_requests<R: AsyncBufRead + Unpin>(
    kernel: Arc<dyn KernelService>,
    reader: &mut R,
    out_tx: Out,
    workspace: &std::path::Path,
) -> color_eyre::Result<()> {
    let active_turns: ActiveTurns = Arc::new(Mutex::new(HashMap::new()));
    let pending_approvals: PendingApprovals = Arc::new(Mutex::new(HashMap::new()));
    let forwarded: Forwarded = Arc::new(Mutex::new(HashMap::new()));
    let stdin_closed = Arc::new(AtomicBool::new(false));
    let mut prompt_tasks: JoinSet<()> = JoinSet::new();
    let mut framer = LineFramer::default();
    let mut eof = false;

    loop {
        if eof && prompt_tasks.is_empty() {
            break;
        }

        tokio::select! {
            biased;
            // The writer is gone (the client closed stdout): nothing more can be delivered.
            () = out_tx.closed() => break,
            Some(_) = prompt_tasks.join_next(), if !prompt_tasks.is_empty() => {}
            line_res = framer.next(reader, MAX_REQUEST_BYTES), if !eof => {
                let raw = match line_res? {
                    Framed::Eof => {
                        eof = true;
                        stdin_closed.store(true, Ordering::Release);
                        lock(&pending_approvals)
                            .clear();
                        continue;
                    }
                    Framed::TooLong => {
                        send_err(
                            &out_tx,
                            &Value::Null,
                            -32600,
                            &format!("request exceeds {MAX_REQUEST_BYTES} bytes and was skipped"),
                        )
                        .await;
                        continue;
                    }
                    Framed::Line(raw) => raw,
                };
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let req: Value = match serde_json::from_str(trimmed) {
                    Ok(v) => v,
                    Err(err) => {
                        send_err(&out_tx, &Value::Null, -32700, &format!("parse error: {err}"))
                            .await;
                        continue;
                    }
                };
                let Value::Object(_) = &req else {
                    let message = if req.is_array() {
                        "batch requests are not supported; send one request per line"
                    } else {
                        "a request must be a JSON object"
                    };
                    send_err(&out_tx, &Value::Null, -32600, message).await;
                    continue;
                };

                let id = req.get("id").cloned().unwrap_or(Value::Null);
                if req.get("method").is_none() && (req.get("result").is_some() || req.get("error").is_some()) {
                    v1::resolve(&pending_approvals, &req);
                    continue;
                }
                let Some(method) = req.get("method").and_then(Value::as_str) else {
                    send_err(&out_tx, &id, -32600, "missing `method`").await;
                    continue;
                };
                let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

                if method == "session/new"
                    && let Err(message) = v1::check_session(&params, workspace)
                {
                    send_err(&out_tx, &id, -32602, message).await;
                    continue;
                }
                if method == "session/prompt" {
                    let prompt = match Prompt::parse(&params) {
                        Ok(prompt) => prompt,
                        Err((code, msg)) => {
                            send_err(&out_tx, &id, code, &msg).await;
                            continue;
                        }
                    };
                    // Register synchronously so a cancel in the very next frame cannot race startup.
                    if let Some((_, prev)) = lock(&active_turns).insert(prompt.sid, (prompt.generation, prompt.cancel.clone())) {
                        prev.cancel();
                        lock(&pending_approvals).retain(|_, (_, sid, _)| *sid != prompt.sid);
                    }
                    let k = kernel.clone();
                    let tx = out_tx.clone();
                    let turns = active_turns.clone();
                    let approvals = pending_approvals.clone();
                    let closed_flag = stdin_closed.clone();
                    let seen = forwarded.clone();
                    prompt_tasks.spawn(async move {
                        handle_session_prompt(k, id, prompt, tx, turns, approvals, closed_flag, seen)
                            .await;
                    });
                    continue;
                }
                if matches!(method, "harness/evolve" | "session/delegate") {
                    let k = kernel.clone();
                    let tx = out_tx.clone();
                    let m = method.to_owned();
                    prompt_tasks.spawn(async move {
                        handle_async_utility_method(k, id, &m, params, tx).await;
                    });
                    continue;
                }
                if is_slow_method(method) {
                    let k = kernel.clone();
                    let tx = out_tx.clone();
                    let m = method.to_owned();
                    let turns = active_turns.clone();
                    let approvals = pending_approvals.clone();
                    prompt_tasks.spawn(async move {
                        let result =
                            dispatch_sync_method(&k, &m, &params, &turns, &approvals).await;
                        respond(&tx, &id, result).await;
                    });
                    continue;
                }

                let result = dispatch_sync_method(
                    &kernel,
                    method,
                    &params,
                    &active_turns,
                    &pending_approvals,
                )
                .await;
                respond(&out_tx, &id, result).await;
            }
        }
    }
    Ok(())
}

/// Sends the response for `id`, unless the request was a notification (no id).
async fn respond(out_tx: &Out, id: &Value, result: Result<Value, (i64, String)>) {
    match result {
        Ok(result) if !id.is_null() => {
            let _ = out_tx
                .send(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
                .await;
        }
        Ok(_) => {}
        Err((code, msg)) => send_err(out_tx, id, code, &msg).await,
    }
}

/// Runs the ACP server on process `stdin` / `stdout`.
pub async fn run_acp_stdio(
    kernel: Arc<dyn KernelService>,
    workspace: &std::path::Path,
) -> color_eyre::Result<()> {
    let stdin = BufReader::new(tokio::io::stdin());
    let stdout = tokio::io::stdout();
    run_acp_io(kernel, stdin, stdout, workspace).await
}

/// True for the events a client gets as `session/update` notifications.
fn is_streamed(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::AssistantDelta { .. }
            | EventKind::ToolCallCompleted { .. }
            | EventKind::PolicyEvaluated { .. }
    )
}

/// Sends one event to the client, unless an earlier watcher of the session already did.
async fn forward_event(
    out_tx: &Out,
    forwarded: &Forwarded,
    sid: SessionId,
    env: &EventEnvelope,
    blocks: bool,
) {
    if env.session_id != sid || !is_streamed(&env.kind) {
        return;
    }
    let fresh = lock(forwarded).entry(sid).or_default().admit(env);
    if fresh {
        let params = if blocks {
            let Some(update) = v1::update(&env.kind) else {
                return;
            };
            json!({"sessionId":sid, "update":update})
        } else {
            json!({"sessionId":sid, "event":env.kind})
        };
        let _ = out_tx
            .send(json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": params
            }))
            .await;
    }
}

/// Catches up after the broadcast channel dropped events, from the event store.
async fn resync_forward(
    kernel: &Arc<dyn KernelService>,
    out_tx: &Out,
    forwarded: &Forwarded,
    sid: SessionId,
    blocks: bool,
) {
    let mut cursor = lock(forwarded).entry(sid).or_default().cursor;
    for env in epicradle_tui::resync_after(kernel.as_ref(), sid, &mut cursor).await {
        forward_event(out_tx, forwarded, sid, &env, blocks).await;
    }
}

struct Prompt {
    sid: SessionId,
    text: String,
    blocks: bool,
    interactive: bool,
    generation: u64,
    cancel: CancellationToken,
}

impl Prompt {
    fn parse(params: &Value) -> Result<Self, (i64, String)> {
        let sid = parse_session_id(params)?;
        let (text, blocks) = match &params["prompt"] {
            Value::String(text) => (text.clone(), false),
            Value::Array(parts) => (
                v1::text(parts).map_err(|msg| (-32602, msg.to_owned()))?,
                true,
            ),
            _ => return Err((-32602, "expected prompt text or text blocks".into())),
        };
        Ok(Self {
            sid,
            text,
            blocks,
            interactive: blocks || params["interactiveApprovals"].as_bool().unwrap_or(true),
            generation: NEXT_ACP_TURN_GEN.fetch_add(1, Ordering::Relaxed),
            cancel: CancellationToken::new(),
        })
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_session_prompt(
    kernel: Arc<dyn KernelService>,
    id: Value,
    prompt: Prompt,
    out_tx: Out,
    active_turns: ActiveTurns,
    pending_approvals: PendingApprovals,
    stdin_closed: Arc<AtomicBool>,
    forwarded: Forwarded,
) {
    let Prompt {
        sid,
        text,
        blocks,
        interactive,
        generation: turn_gen,
        cancel: turn_cancel,
    } = prompt;
    // Subscribe before reading the last sequence, so no event of this turn falls between.
    let mut rx = kernel.subscribe();
    if let Ok(events) = kernel.load_events(sid).await
        && let Some(last) = events.last().map(|env| env.seq)
    {
        let mut guard = lock(&forwarded);
        let sent = guard.entry(sid).or_default();
        if sent.cursor.last() < last {
            sent.cursor = SeqCursor::new(last);
        }
    }

    let (app_tx, app_bridge) = if interactive {
        let (tx, mut rx) = mpsc::channel::<ApprovalRequest>(16);
        let bridge_tx = out_tx.clone();
        let approvals = pending_approvals.clone();
        let closed_flag = stdin_closed.clone();
        let cancelled = turn_cancel.clone();
        let handle = tokio::spawn(async move {
            while let Some(mut req) = rx.recv().await {
                // The ACP protocol has no message for a question to the user, so the model is told
                // no one is available and carries on.
                if req.refuse_question() {
                    continue;
                }
                if closed_flag.load(Ordering::Acquire) {
                    let _ = req.reply.send(ApprovalDecision::Deny);
                    continue;
                }
                let call_id = req.call_id;
                let key = if blocks {
                    format!("permission-{}", ToolCallId::new())
                } else {
                    call_id.to_string()
                };
                let note = if blocks {
                    v1::permission(&key, sid, &req)
                } else {
                    json!({
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": sid,
                            "event": {
                                "type": "approval_requested",
                                "turn_id": req.turn_id,
                                "call_id": call_id,
                                "tool_name": req.tool_name,
                                "reason": req.reason,
                                "risk": req.risk,
                                "intent": req.intent,
                                "detail": req.detail,
                            }
                        }
                    })
                };
                lock(&approvals).insert(key.clone(), (turn_gen, sid, req.reply));
                if closed_flag.load(Ordering::Acquire) || cancelled.is_cancelled() {
                    lock(&approvals).remove(&key);
                } else {
                    let _ = bridge_tx.send(note).await;
                }
            }
        });
        (Some(tx), Some(handle))
    } else {
        (None, None)
    };

    let k = kernel.clone();
    let mut turn_fut = std::pin::pin!(k.submit_turn(sid, text, turn_cancel.clone(), app_tx));

    let mut final_res = None;
    let mut rx_closed = false;
    while final_res.is_none() {
        tokio::select! {
            res = &mut turn_fut => {
                final_res = Some(res);
            }
            ev = rx.recv(), if !rx_closed => {
                match ev {
                    Ok(env) => forward_event(&out_tx, &forwarded, sid, &env, blocks).await,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        resync_forward(&kernel, &out_tx, &forwarded, sid, blocks).await;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        rx_closed = true;
                    }
                }
            }
        }
    }

    loop {
        match rx.try_recv() {
            Ok(env) => forward_event(&out_tx, &forwarded, sid, &env, blocks).await,
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {
                resync_forward(&kernel, &out_tx, &forwarded, sid, blocks).await;
            }
            Err(_) => break,
        }
    }

    if let Some(h) = app_bridge {
        h.abort();
        let _ = h.await;
    }
    lock(&pending_approvals).retain(|_, (gen_id, _, _)| *gen_id != turn_gen);
    {
        let mut guard = lock(&active_turns);
        if guard
            .get(&sid)
            .is_some_and(|(gen_id, _)| *gen_id == turn_gen)
        {
            guard.remove(&sid);
        }
    }

    if !id.is_null() {
        let result = final_res.expect("turn future finished");
        if blocks {
            let stop = if turn_cancel.is_cancelled() {
                Ok("cancelled")
            } else {
                result
                    .map_err(|e| e.to_string())
                    .and_then(|reason| v1::stop(reason).map_err(str::to_owned))
            };
            respond(
                &out_tx,
                &id,
                stop.map(|s| json!({"stopReason":s}))
                    .map_err(|e| (-32000, e)),
            )
            .await;
            return;
        }
        match result {
            Ok(finish_reason) => {
                let _ = out_tx
                    .send(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "sessionId": sid,
                            "finishReason": finish_reason,
                        }
                    }))
                    .await;
            }
            Err(err) => send_err(&out_tx, &id, -32000, &err.to_string()).await,
        }
    }
}

async fn send_err(out_tx: &Out, id: &Value, code: i64, message: &str) {
    if !id.is_null() || code == -32700 || code == -32600 {
        let _ = out_tx
            .send(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": code, "message": message }
            }))
            .await;
    }
}

async fn handle_async_utility_method(
    kernel: Arc<dyn KernelService>,
    id: Value,
    method: &str,
    params: Value,
    out_tx: Out,
) {
    let res: Result<Value, (i64, String)> = match method {
        "harness/evolve" => {
            let objective = params
                .get("objective")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let apply = params
                .get("apply")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mode = match params.get("mode").and_then(Value::as_str) {
                Some("probe") => epicradle_evolve::EvolutionMode::Probe,
                _ => epicradle_evolve::EvolutionMode::Static,
            };
            kernel
                .evolve_harness_with_mode(objective, mode, apply)
                .await
                .map(|r| serde_json::to_value(&r).unwrap_or(Value::Null))
                .map_err(|e| (-32000, e.to_string()))
        }
        "session/delegate" => match parse_session_id(&params) {
            Err(err) => Err(err),
            Ok(sid) => {
                let agent = params
                    .get("agent")
                    .and_then(Value::as_str)
                    .unwrap_or("default")
                    .to_owned();
                if let Some(task) = params
                    .get("task")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
                {
                    kernel
                        .delegate_subagent(sid, agent, task, CancellationToken::new())
                        .await
                        .map(|r| serde_json::to_value(&r).unwrap_or(Value::Null))
                        .map_err(|e| (-32000, e.to_string()))
                } else {
                    Err((-32602, "missing `task`".into()))
                }
            }
        },
        _ => Err((-32601, format!("method not found: {method}"))),
    };
    respond(&out_tx, &id, res).await;
}

async fn dispatch_sync_method(
    kernel: &Arc<dyn KernelService>,
    method: &str,
    params: &Value,
    active_turns: &ActiveTurns,
    pending_approvals: &PendingApprovals,
) -> Result<Value, (i64, String)> {
    match method {
        "initialize" => Ok(json!({
            "protocolVersion": 1,
            "agentCapabilities":{"promptCapabilities":{}},
            "authMethods":[],
            "agentInfo": {
                "name": "epicradle",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "capabilities": {
                "sessions": true,
                "streaming": true,
                "approvals": true,
                "repoMap": true,
                "mcp": true,
                "policy": true,
            }
        })),
        "session/new" => {
            let title = params
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("ACP Session")
                .to_owned();
            let summary = kernel
                .create_session(title)
                .await
                .map_err(|e| (-32000, e.to_string()))?;
            Ok(json!({ "sessionId": summary.id, "summary": summary }))
        }
        "session/list" => {
            let limit = params.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize;
            let list = kernel
                .list_sessions(limit)
                .await
                .map_err(|e| (-32000, e.to_string()))?;
            Ok(json!({ "sessions": list }))
        }
        "session/fork" => {
            let sid = parse_session_id(params)?;
            let at_seq = params
                .get("atSeq")
                .and_then(Value::as_u64)
                .ok_or_else(|| (-32602, "missing `atSeq`".into()))?;
            let forked = kernel
                .fork_session(sid, at_seq)
                .await
                .map_err(|e| (-32000, e.to_string()))?;
            Ok(json!({ "sessionId": forked.id, "summary": forked }))
        }
        "session/approve" => {
            let raw_call = params
                .get("callId")
                .or_else(|| params.get("call_id"))
                .and_then(Value::as_str)
                .ok_or_else(|| (-32602, "missing `callId`".into()))?;
            let call_id: ToolCallId = raw_call
                .parse()
                .map_err(|e| (-32602, format!("invalid callId: {e}")))?;
            let expected_sid = params
                .get("sessionId")
                .or_else(|| params.get("session_id"))
                .and_then(Value::as_str)
                .map(str::parse::<SessionId>)
                .transpose()
                .map_err(|e| (-32602, format!("invalid sessionId: {e}")))?;
            let decision: ApprovalDecision = serde_json::from_value(
                params
                    .get("decision")
                    .cloned()
                    .ok_or_else(|| (-32602, "missing `decision`".into()))?,
            )
            .map_err(|e| (-32602, format!("invalid decision: {e}")))?;
            let sender = {
                let mut guard = lock(pending_approvals);
                let call_id = call_id.to_string();
                let matches_sid = match (guard.get(&call_id), expected_sid) {
                    (Some((_, entry_sid, _)), Some(exp)) => *entry_sid == exp,
                    (Some(_), None) => true,
                    (None, _) => false,
                };
                if matches_sid {
                    guard.remove(&call_id).map(|(_, _, tx)| tx)
                } else {
                    None
                }
            };
            // Why the user denied the call, if they said. The model reads it with the denial.
            let answer = match (decision, params.get("reason").and_then(Value::as_str)) {
                (ApprovalDecision::Deny, Some(reason)) => {
                    epicradle_runtime::ApprovalAnswer::deny_because(reason)
                }
                _ => decision.into(),
            };
            let resolved = sender.is_some_and(|tx| tx.send_answer(answer).is_ok());
            Ok(json!({ "resolved": resolved }))
        }
        "session/cancel" => {
            let sid = parse_session_id(params)?;
            let token = lock(active_turns).get(&sid).map(|(_, tok)| tok.clone());
            let cancelled = token.is_some_and(|tok| {
                tok.cancel();
                true
            });
            lock(pending_approvals).retain(|_, (_, entry_sid, _)| *entry_sid != sid);
            Ok(json!({ "cancelled": cancelled }))
        }
        "repo/map" => {
            let map = kernel.repo_map();
            Ok(serde_json::to_value(&map).unwrap_or(Value::Null))
        }
        "swarm/plan" => {
            let goal = params
                .get("goal")
                .and_then(Value::as_str)
                .ok_or_else(|| (-32602, "missing `goal`".into()))?;
            let sid = match parse_session_id(params) {
                Ok(sid) => sid,
                Err(_) => {
                    kernel
                        .create_session(format!(
                            "Plan: {}",
                            goal.chars().take(48).collect::<String>()
                        ))
                        .await
                        .map_err(|e| (-32000, e.to_string()))?
                        .id
                }
            };
            let dag = kernel
                .plan_swarm(sid, goal.to_owned())
                .await
                .map_err(|e| (-32000, e.to_string()))?;
            let mermaid = dag.to_mermaid();
            Ok(json!({ "dag": dag, "mermaid": mermaid }))
        }
        "session/reflect" => {
            let sid = parse_session_id(params)?;
            let lessons = kernel
                .reflect_session(sid)
                .await
                .map_err(|e| (-32000, e.to_string()))?;
            Ok(json!({ "lessons": lessons }))
        }
        "session/search" => {
            let query = params
                .get("query")
                .and_then(Value::as_str)
                .ok_or_else(|| (-32602, "missing `query`".into()))?
                .to_owned();
            let limit = params
                .get("limit")
                .and_then(Value::as_u64)
                .map_or(20, |v| v as usize);
            let hits = kernel
                .search_sessions(query, limit)
                .await
                .map_err(|e| (-32000, e.to_string()))?;
            Ok(json!({ "hits": hits }))
        }
        "harness/eval" => {
            let report = kernel.run_eval();
            Ok(serde_json::to_value(&report).unwrap_or(Value::Null))
        }
        "session/compact" => {
            let sid = parse_session_id(params)?;
            let report = kernel
                .compact_session(sid)
                .await
                .map_err(|e| (-32000, e.to_string()))?;
            Ok(serde_json::to_value(&report).unwrap_or(Value::Null))
        }
        "crewmate/register" => {
            let spec: CrewmateSpec = serde_json::from_value(
                params
                    .get("spec")
                    .cloned()
                    .unwrap_or_else(|| params.clone()),
            )
            .map_err(|e| (-32602, format!("invalid crewmate spec: {e}")))?;
            let rec = kernel
                .register_crewmate(spec)
                .await
                .map_err(|e| (-32000, e.to_string()))?;
            Ok(serde_json::to_value(&rec).unwrap_or(Value::Null))
        }
        "crewmate/list" => {
            let status: Option<CrewmateStatus> = params
                .get("status")
                .filter(|v| !v.is_null())
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| (-32602, format!("invalid status: {e}")))?;
            let list = kernel
                .list_crewmates(status)
                .await
                .map_err(|e| (-32000, e.to_string()))?;
            Ok(json!({ "crewmates": list }))
        }
        "memory/record" => {
            let sid = parse_session_id(params)?;
            let crewmate_id: Option<CrewmateId> = params
                .get("crewmateId")
                .or_else(|| params.get("crewmate_id"))
                .and_then(Value::as_str)
                .map(str::parse)
                .transpose()
                .map_err(|e| (-32602, format!("invalid crewmateId: {e}")))?;
            let key = params
                .get("key")
                .and_then(Value::as_str)
                .ok_or_else(|| (-32602, "missing `key`".into()))?
                .to_owned();
            let content = params
                .get("content")
                .and_then(Value::as_str)
                .ok_or_else(|| (-32602, "missing `content`".into()))?
                .to_owned();
            let tier: MemoryTier = params
                .get("tier")
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| (-32602, format!("invalid tier: {e}")))?
                .unwrap_or(MemoryTier::VerifiedFact);
            let linked_paths: Vec<String> = params
                .get("linkedPaths")
                .or_else(|| params.get("linked_paths"))
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| (-32602, format!("invalid linkedPaths: {e}")))?
                .unwrap_or_default();
            let human_approved = params
                .get("humanApproved")
                .or_else(|| params.get("human_approved"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let fact = kernel
                .record_memory_fact(
                    sid,
                    crewmate_id,
                    key,
                    content,
                    tier,
                    linked_paths,
                    human_approved,
                )
                .await
                .map_err(|e| (-32000, e.to_string()))?;
            Ok(serde_json::to_value(&fact).unwrap_or(Value::Null))
        }
        "memory/list" => {
            let crewmate_id: Option<CrewmateId> = params
                .get("crewmateId")
                .or_else(|| params.get("crewmate_id"))
                .and_then(Value::as_str)
                .map(str::parse)
                .transpose()
                .map_err(|e| (-32602, format!("invalid crewmateId: {e}")))?;
            let status: Option<MemoryFactStatus> = params
                .get("status")
                .filter(|v| !v.is_null())
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| (-32602, format!("invalid status: {e}")))?;
            let check_staleness = params
                .get("checkStaleness")
                .or_else(|| params.get("check_staleness"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let list = kernel
                .list_memory_facts(crewmate_id, status, check_staleness)
                .await
                .map_err(|e| (-32000, e.to_string()))?;
            Ok(json!({ "facts": list }))
        }
        "memory/promote" => {
            let fact_id: MemoryFactId = params
                .get("factId")
                .or_else(|| params.get("fact_id"))
                .and_then(Value::as_str)
                .ok_or_else(|| (-32602, "missing `factId`".into()))?
                .parse()
                .map_err(|e| (-32602, format!("invalid factId: {e}")))?;
            let target_tier: MemoryTier = params
                .get("targetTier")
                .or_else(|| params.get("target_tier"))
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| (-32602, format!("invalid targetTier: {e}")))?
                .unwrap_or(MemoryTier::VerifiedFact);
            let approved_by = params
                .get("approvedBy")
                .or_else(|| params.get("approved_by"))
                .and_then(Value::as_str)
                .unwrap_or("acp-operator")
                .to_owned();
            let fact = kernel
                .promote_memory_fact(fact_id, target_tier, approved_by)
                .await
                .map_err(|e| (-32000, e.to_string()))?;
            Ok(serde_json::to_value(&fact).unwrap_or(Value::Null))
        }
        "artifact/publish" => {
            let sid = parse_session_id(params)?;
            let slug = params
                .get("slug")
                .and_then(Value::as_str)
                .ok_or_else(|| (-32602, "missing `slug`".into()))?
                .to_owned();
            let title = params
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or(&slug)
                .to_owned();
            let kind: ArtifactKind = params
                .get("kind")
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| (-32602, format!("invalid kind: {e}")))?
                .unwrap_or(ArtifactKind::Report);
            let media_type = params
                .get("mediaType")
                .or_else(|| params.get("media_type"))
                .and_then(Value::as_str)
                .unwrap_or("text/markdown")
                .to_owned();
            let content = params
                .get("content")
                .and_then(Value::as_str)
                .ok_or_else(|| (-32602, "missing `content`".into()))?
                .as_bytes()
                .to_vec();
            let crewmate_id: Option<CrewmateId> = params
                .get("crewmateId")
                .or_else(|| params.get("crewmate_id"))
                .and_then(Value::as_str)
                .map(str::parse)
                .transpose()
                .map_err(|e| (-32602, format!("invalid crewmateId: {e}")))?;
            let rec = kernel
                .publish_artifact(sid, slug, title, kind, media_type, content, crewmate_id)
                .await
                .map_err(|e| (-32000, e.to_string()))?;
            Ok(serde_json::to_value(&rec).unwrap_or(Value::Null))
        }
        "artifact/list" => {
            let slug = params
                .get("slug")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let limit = params
                .get("limit")
                .and_then(Value::as_u64)
                .map_or(50, |v| v as usize);
            let list = kernel
                .list_artifacts(slug, limit)
                .await
                .map_err(|e| (-32000, e.to_string()))?;
            Ok(json!({ "artifacts": list }))
        }
        "card/list" => {
            let status: Option<ActionCardStatus> = params
                .get("status")
                .filter(|v| !v.is_null())
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| (-32602, format!("invalid status: {e}")))?;
            let limit = params
                .get("limit")
                .and_then(Value::as_u64)
                .map_or(50, |v| v as usize);
            let list = kernel
                .list_action_cards(status, limit)
                .await
                .map_err(|e| (-32000, e.to_string()))?;
            Ok(json!({ "cards": list }))
        }
        "card/resolve" => {
            let card_id = params
                .get("cardId")
                .or_else(|| params.get("card_id"))
                .and_then(Value::as_str)
                .ok_or_else(|| (-32602, "missing `cardId`".into()))?
                .parse()
                .map_err(|e| (-32602, format!("invalid cardId: {e}")))?;
            let choice = params
                .get("choice")
                .and_then(Value::as_str)
                .ok_or_else(|| (-32602, "missing `choice`".into()))?
                .to_owned();
            let resolved_by = params
                .get("resolvedBy")
                .or_else(|| params.get("resolved_by"))
                .and_then(Value::as_str)
                .unwrap_or("acp-operator")
                .to_owned();
            let note = params
                .get("note")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let card = kernel
                .resolve_action_card(card_id, choice, resolved_by, note)
                .await
                .map_err(|e| (-32000, e.to_string()))?;
            Ok(serde_json::to_value(&card).unwrap_or(Value::Null))
        }
        "mission/create" => {
            let slug = params
                .get("slug")
                .and_then(Value::as_str)
                .ok_or_else(|| (-32602, "missing `slug`".into()))?
                .to_owned();
            let title = params
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or(&slug)
                .to_owned();
            let goal = params
                .get("goal")
                .and_then(Value::as_str)
                .unwrap_or(&title)
                .to_owned();
            let dag: epicradle_swarm::SpecDag = if let Some(v) = params.get("dag").cloned() {
                serde_json::from_value(v).map_err(|e| (-32602, format!("invalid dag: {e}")))?
            } else {
                {
                    let planning = kernel
                        .create_session(format!(
                            "Plan: {}",
                            goal.chars().take(48).collect::<String>()
                        ))
                        .await
                        .map_err(|e| (-32000, e.to_string()))?;
                    let planned = kernel.plan_swarm(planning.id, goal.clone()).await;
                    // The scratch session only carries the cost of this one call.
                    let _ = kernel.set_session_archived(planning.id, true).await;
                    planned.map_err(|e| (-32000, e.to_string()))?
                }
            };
            let crewmate_id: Option<CrewmateId> = params
                .get("crewmateId")
                .or_else(|| params.get("crewmate_id"))
                .and_then(Value::as_str)
                .map(str::parse)
                .transpose()
                .map_err(|e| (-32602, format!("invalid crewmateId: {e}")))?;
            let config: MissionConfig = params
                .get("config")
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| (-32602, format!("invalid config: {e}")))?
                .unwrap_or_default();
            let rec = kernel
                .create_mission(slug, title, goal, dag, crewmate_id, config)
                .await
                .map_err(|e| (-32000, e.to_string()))?;
            Ok(serde_json::to_value(&rec).unwrap_or(Value::Null))
        }
        "mission/list" => {
            let status: Option<MissionStatus> = params
                .get("status")
                .filter(|v| !v.is_null())
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| (-32602, format!("invalid status: {e}")))?;
            let limit = params
                .get("limit")
                .and_then(Value::as_u64)
                .map_or(50, |v| v as usize);
            let list = kernel
                .list_missions(status, limit)
                .await
                .map_err(|e| (-32000, e.to_string()))?;
            Ok(json!({ "missions": list }))
        }
        "mission/run" => {
            let slug_or_id = params
                .get("slugOrId")
                .or_else(|| params.get("slug_or_id"))
                .or_else(|| params.get("slug"))
                .and_then(Value::as_str)
                .ok_or_else(|| (-32602, "missing `slugOrId`".into()))?
                .to_owned();
            let rec = kernel
                .run_mission(slug_or_id, CancellationToken::new())
                .await
                .map_err(|e| (-32000, e.to_string()))?;
            Ok(serde_json::to_value(&rec).unwrap_or(Value::Null))
        }
        "schedule/register" => {
            let spec: ScheduleSpec = serde_json::from_value(
                params
                    .get("spec")
                    .cloned()
                    .unwrap_or_else(|| params.clone()),
            )
            .map_err(|e| (-32602, format!("invalid schedule spec: {e}")))?;
            let webhook_secret = params
                .get("webhookSecret")
                .or_else(|| params.get("webhook_secret"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let rec = kernel
                .register_schedule(spec, webhook_secret)
                .await
                .map_err(|e| (-32000, e.to_string()))?;
            Ok(serde_json::to_value(&rec).unwrap_or(Value::Null))
        }
        "schedule/list" => {
            let status: Option<ScheduleStatus> = params
                .get("status")
                .filter(|v| !v.is_null())
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| (-32602, format!("invalid status: {e}")))?;
            let list = kernel
                .list_schedules(status)
                .await
                .map_err(|e| (-32000, e.to_string()))?;
            Ok(json!({ "schedules": list }))
        }
        "schedule/tick" => {
            let slug_or_id = params
                .get("slugOrId")
                .or_else(|| params.get("slug_or_id"))
                .or_else(|| params.get("slug"))
                .and_then(Value::as_str)
                .ok_or_else(|| (-32602, "missing `slugOrId`".into()))?
                .to_owned();
            let force = params
                .get("force")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let run = kernel
                .evaluate_schedule_tick(slug_or_id, force, CancellationToken::new())
                .await
                .map_err(|e| (-32000, e.to_string()))?;
            Ok(serde_json::to_value(&run).unwrap_or(Value::Null))
        }
        "schedule/webhook" => {
            let slug_or_id = params
                .get("slugOrId")
                .or_else(|| params.get("slug_or_id"))
                .or_else(|| params.get("slug"))
                .and_then(Value::as_str)
                .ok_or_else(|| (-32602, "missing `slugOrId`".into()))?
                .to_owned();
            let payload = params
                .get("payload")
                .and_then(Value::as_str)
                .ok_or_else(|| (-32602, "missing `payload`".into()))?
                .as_bytes()
                .to_vec();
            let signature = params
                .get("signature")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let idempotency_key = params
                .get("idempotencyKey")
                .or_else(|| params.get("idempotency_key"))
                .and_then(Value::as_str)
                .ok_or_else(|| (-32602, "missing `idempotencyKey`".into()))?
                .to_owned();
            let run = kernel
                .dispatch_webhook(
                    slug_or_id,
                    payload,
                    signature,
                    idempotency_key,
                    CancellationToken::new(),
                )
                .await
                .map_err(|e| (-32000, e.to_string()))?;
            Ok(serde_json::to_value(&run).unwrap_or(Value::Null))
        }
        other => Err((-32601, format!("method not found: {other}"))),
    }
}

fn parse_session_id(params: &Value) -> Result<SessionId, (i64, String)> {
    let raw_id = params
        .get("sessionId")
        .or_else(|| params.get("session_id"))
        .and_then(Value::as_str)
        .ok_or_else(|| (-32602, "missing `sessionId`".into()))?;
    raw_id
        .parse()
        .map_err(|e| (-32602, format!("invalid sessionId: {e}")))
}

async fn write_json_line<W: AsyncWrite + Unpin + Send>(
    writer: &mut W,
    val: &Value,
) -> Result<(), std::io::Error> {
    let mut line = serde_json::to_string(val).unwrap_or_else(|_| "{}".into());
    line.push('\n');
    writer.write_all(line.as_bytes()).await?;
    writer.flush().await
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Arc;

    use epicradle_harness::load_workspace_harness;
    use epicradle_runtime::{
        ApprovalMode, KernelConfig, KernelService, LocalKernel, MockProvider, ProviderDelta,
        ToolRegistry,
    };
    use epicradle_storage::{CasStore, EventStore};
    use epicradle_types::{
        BudgetLimits, EventEnvelope, EventId, EventKind, FinishReason, SessionId, ToolCall,
        ToolCallId,
    };
    use serde_json::json;
    use tempfile::tempdir;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    async fn run_acp_io(
        kernel: Arc<dyn KernelService>,
        reader: impl tokio::io::AsyncBufRead + Unpin,
        writer: impl tokio::io::AsyncWrite + Unpin + Send,
    ) -> color_eyre::Result<()> {
        super::run_acp_io(kernel, reader, writer, std::path::Path::new(".")).await
    }

    #[tokio::test]
    async fn acp_initialize_session_prompt_and_repo_map_work() {
        let dir = tempdir().unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/main.rs"), "pub fn acp_entry() {}\n").unwrap();

        let store = EventStore::open_in_memory().unwrap();
        let cas = CasStore::open(dir.path().join(".cas")).unwrap();
        let harness = load_workspace_harness(dir.path()).unwrap();
        let kernel: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
            KernelConfig {
                workspace: dir.path().to_path_buf(),
                budget_limits: BudgetLimits::default(),
                approval_mode: ApprovalMode::AskAllMutating,
                max_tokens: 2048,
            },
            store,
            cas,
            Arc::new(MockProvider::demo()),
            ToolRegistry::with_builtins(),
            harness,
        ));

        let sid = kernel.create_session("ACP".into()).await.unwrap().id;
        let input = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}}\n\
             {{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"repo/map\"}}\n\
             {{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"swarm/plan\",\"params\":{{\"goal\":\"Audit runtime\"}}}}\n\
             {{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"session/prompt\",\"params\":{{\"sessionId\":\"{sid}\",\"prompt\":\"Build repo map\"}}}}\n\
             {{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"session/reflect\",\"params\":{{\"sessionId\":\"{sid}\"}}}}\n\
             {{\"jsonrpc\":\"2.0\",\"id\":6,\"method\":\"harness/evolve\",\"params\":{{\"objective\":\"Harden guardrails\",\"apply\":false}}}}\n"
        );

        let reader = BufReader::new(input.as_bytes());
        let mut out = Vec::<u8>::new();
        run_acp_io(kernel, reader, &mut out).await.unwrap();

        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("\"protocolVersion\":1"));
        assert!(text.contains("src/main.rs"));
        assert!(text.contains("flowchart LR"));
        assert!(text.contains("\"finishReason\":\"stop\""));
        assert!(text.contains("\"lessons\""));
        assert!(text.contains("\"baseline_score\""));
    }

    #[tokio::test]
    async fn acp_streams_reply_text_to_the_client_once() {
        let dir = tempdir().unwrap();
        let ws = dir.path();
        let harness = load_workspace_harness(ws).unwrap();
        let provider = MockProvider::scripted(vec![vec![
            ProviderDelta::TextDelta("streamed ".into()),
            ProviderDelta::TextDelta("reply".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ]]);
        let kernel: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
            KernelConfig {
                workspace: ws.to_path_buf(),
                budget_limits: BudgetLimits::default(),
                approval_mode: ApprovalMode::AskAllMutating,
                max_tokens: 1024,
            },
            EventStore::open_in_memory().unwrap(),
            CasStore::open(ws.join(".cas")).unwrap(),
            Arc::new(provider),
            ToolRegistry::with_builtins(),
            harness,
        ));
        let sid = kernel.create_session("ACP Stream".into()).await.unwrap().id;
        let input = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"session/prompt\",\"params\":{{\"sessionId\":\"{sid}\",\"prompt\":\"Say it\"}}}}\n"
        );
        let mut out = Vec::<u8>::new();
        run_acp_io(kernel, BufReader::new(input.as_bytes()), &mut out)
            .await
            .unwrap();

        // Streamed text is live-only (sequence 0). It still has to reach the client, in order.
        let streamed: Vec<String> = String::from_utf8(out)
            .unwrap()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|msg| msg["method"] == "session/update")
            .filter(|msg| msg["params"]["event"]["type"] == "assistant_delta")
            .map(|msg| msg["params"]["event"]["text"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(streamed, ["streamed ", "reply"]);
    }

    #[test]
    fn a_second_watcher_does_not_resend_a_live_event() {
        let live = |id| EventEnvelope {
            seq: 0,
            id,
            session_id: SessionId::new(),
            parent_seq: None,
            timestamp: jiff::Timestamp::now(),
            kind: EventKind::ErrorOccurred {
                message: String::new(),
            },
        };
        let mut sent = super::Sent::default();
        let (first, second) = (EventId::new(), EventId::new());
        assert!(sent.admit(&live(first)));
        assert!(sent.admit(&live(second)));
        assert!(!sent.admit(&live(first)), "another watcher's copy");
        assert!(!sent.admit(&live(second)));
        assert_eq!(sent.cursor.last(), 0);
    }

    fn writing_kernel(ws: &std::path::Path) -> Arc<dyn KernelService> {
        let harness = load_workspace_harness(ws).unwrap();

        let provider = MockProvider::scripted(vec![
            vec![
                ProviderDelta::ToolUse(ToolCall::new(
                    ToolCallId::new(),
                    "write_file",
                    json!({ "path": "acp_note.txt", "content": "approved via ACP!" }),
                )),
                ProviderDelta::Done(FinishReason::ToolUse),
            ],
            vec![
                ProviderDelta::TextDelta("acp write complete".into()),
                ProviderDelta::Done(FinishReason::Stop),
            ],
        ]);

        Arc::new(LocalKernel::new(
            KernelConfig {
                workspace: ws.to_path_buf(),
                budget_limits: BudgetLimits::default(),
                approval_mode: ApprovalMode::AskAllMutating,
                max_tokens: 1024,
            },
            EventStore::open_in_memory().unwrap(),
            CasStore::open(ws.join(".cas")).unwrap(),
            Arc::new(provider),
            ToolRegistry::with_builtins(),
            harness,
        ))
    }

    #[tokio::test]
    async fn acp_concurrent_session_approve_resolves_live_mutating_tool() {
        let dir = tempdir().unwrap();
        let ws = dir.path();
        let kernel = writing_kernel(ws);
        let sid = kernel
            .create_session("ACP Approve".into())
            .await
            .unwrap()
            .id;

        let (client_in_read, mut client_in_write) = tokio::io::duplex(8192);
        let (mut client_out_read, mut client_out_write) = tokio::io::duplex(8192);

        let server = tokio::spawn(async move {
            run_acp_io(
                kernel,
                BufReader::new(client_in_read),
                &mut client_out_write,
            )
            .await
            .unwrap();
        });

        let req = json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "session/prompt",
            "params": {
                "sessionId": sid,
                "prompt": "Write acp_note.txt"
            }
        });
        let mut line = serde_json::to_string(&req).unwrap();
        line.push('\n');
        client_in_write.write_all(line.as_bytes()).await.unwrap();
        client_in_write.flush().await.unwrap();

        let mut reader = BufReader::new(&mut client_out_read);
        let mut saw_finish = false;
        let mut buf = String::new();
        while reader.read_line(&mut buf).await.unwrap() > 0 {
            let val: serde_json::Value = serde_json::from_str(buf.trim()).unwrap();
            buf.clear();
            if val
                .pointer("/params/event/type")
                .and_then(serde_json::Value::as_str)
                == Some("approval_requested")
            {
                let call_id = val["params"]["event"]["call_id"].as_str().unwrap();
                let approve = json!({
                    "jsonrpc": "2.0",
                    "id": 11,
                    "method": "session/approve",
                    "params": {
                        "callId": call_id,
                        "decision": "allow_once"
                    }
                });
                let mut app_line = serde_json::to_string(&approve).unwrap();
                app_line.push('\n');
                client_in_write
                    .write_all(app_line.as_bytes())
                    .await
                    .unwrap();
                client_in_write.flush().await.unwrap();
            } else if val.get("id").and_then(serde_json::Value::as_u64) == Some(10) {
                assert_eq!(val["result"]["finishReason"], "stop");
                saw_finish = true;
                drop(client_in_write);
                break;
            }
        }

        assert!(saw_finish);
        server.await.unwrap();
        assert_eq!(
            fs::read_to_string(ws.join("acp_note.txt")).unwrap(),
            "approved via ACP!"
        );
    }

    #[tokio::test]
    async fn client_cannot_switch_workspaces_or_add_servers() {
        let root = tempdir().unwrap();
        let other = tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap();
        let kernel = writing_kernel(&workspace);
        let mut input = String::new();
        for (id, params) in [
            json!({"cwd":other.path(),"mcpServers":[]}),
            json!({"cwd":workspace,"mcpServers":[{"name":"unexpected"}]}),
            json!({"cwd":workspace,"mcpServers":[]}),
        ]
        .into_iter()
        .enumerate()
        {
            input.push_str(
                &json!({"jsonrpc":"2.0","method":"session/new","id":id,"params":params})
                    .to_string(),
            );
            input.push('\n');
        }
        let mut output = Vec::new();
        super::run_acp_io(kernel, input.as_bytes(), &mut output, &workspace)
            .await
            .unwrap();
        let replies: Vec<serde_json::Value> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(replies[0]["error"]["code"], -32602);
        assert_eq!(replies[1]["error"]["code"], -32602);
        assert!(replies[2]["result"]["sessionId"].is_string());
    }

    #[tokio::test]
    async fn v1_immediate_cancel_cannot_miss_a_queued_prompt() {
        let dir = tempdir().unwrap();
        let kernel = writing_kernel(dir.path());
        let sid = kernel.create_session("cancel".into()).await.unwrap().id;
        let prompt = json!({"jsonrpc":"2.0", "id":1, "method":"session/prompt",
            "params":{"sessionId":sid, "prompt":[{"type":"text","text":"write"}]}});
        let cancel =
            json!({"jsonrpc":"2.0", "method":"session/cancel", "params":{"sessionId":sid}});
        let input = format!("{prompt}\n{cancel}\n");
        let mut output = Vec::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            run_acp_io(kernel, input.as_bytes(), &mut output),
        )
        .await
        .unwrap()
        .unwrap();
        let messages: Vec<serde_json::Value> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(
            messages.last().unwrap()["result"]["stopReason"],
            "cancelled"
        );
        assert!(
            !messages
                .iter()
                .any(|msg| msg["method"] == "session/request_permission")
        );
        assert!(!dir.path().join("acp_note.txt").exists());
    }

    #[test]
    fn v1_text_blocks_are_ordered_and_mixed_content_is_rejected() {
        let parts = [
            json!({"type":"text","text":"a "}),
            json!({"type":"text","text":"b"}),
        ];
        assert_eq!(super::v1::text(&parts).unwrap(), "a b");
        assert!(super::v1::text(&[parts[0].clone(), json!({"type":"image"})]).is_err());
        assert!(super::v1::text(&[]).is_err());
    }

    #[tokio::test]
    async fn v1_permission_round_trip_is_correlated_and_single_use() {
        for (outcome, permitted) in [
            (json!({"outcome":"selected","optionId":"allow-once"}), true),
            (
                json!({"outcome":"selected","optionId":"reject-once"}),
                false,
            ),
            (json!({"outcome":"cancelled"}), false),
            (
                json!({"outcome":"selected","optionId":"allow-always"}),
                false,
            ),
        ] {
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                let dir = tempdir().unwrap();
                let kernel = writing_kernel(dir.path());
                let sid = kernel.create_session("ACP v1".into()).await.unwrap().id;
                let (client, server) = tokio::io::duplex(16384);
                let (input, output) = tokio::io::split(server);
                let server = tokio::spawn(run_acp_io(kernel, BufReader::new(input), output));
                let (read, mut write) = tokio::io::split(client);
                let mut lines = BufReader::new(read).lines();
                super::write_json_line(
                    &mut write,
                    &json!({
                        "jsonrpc":"2.0","id":1,"method":"session/prompt",
                        "params":{"sessionId":sid,"prompt":[{"type":"text","text":"write"}]}
                    }),
                )
                .await
                .unwrap();
                let mut requests = 0;
                let mut answer = String::new();
                while let Some(line) = lines.next_line().await.unwrap() {
                    let msg: serde_json::Value = serde_json::from_str(&line).unwrap();
                    if msg["id"] == 1 {
                        assert_eq!(msg["result"]["stopReason"], "end_turn", "{msg}");
                        break;
                    }
                    assert_eq!(msg["params"]["sessionId"], json!(sid));
                    match msg["method"].as_str() {
                        Some("session/request_permission") => {
                            requests += 1;
                            assert_eq!(msg["params"]["options"][0]["kind"], "allow_once");
                            assert_eq!(msg["params"]["options"][1]["kind"], "reject_once");
                            let allow = json!({"outcome":"selected","optionId":"allow-once"});
                            for (id, choice) in [
                                (json!("permission-stale"), allow.clone()),
                                (msg["id"].clone(), outcome.clone()),
                                (msg["id"].clone(), allow),
                            ] {
                                super::write_json_line(
                                    &mut write,
                                    &json!({
                                        "jsonrpc":"2.0","id":id,"result":{"outcome":choice}
                                    }),
                                )
                                .await
                                .unwrap();
                            }
                        }
                        Some("session/update") => {
                            let update = &msg["params"]["update"];
                            if update["sessionUpdate"] == "agent_message_chunk" {
                                answer.push_str(update["content"]["text"].as_str().unwrap());
                            }
                        }
                        _ => panic!("unexpected frame {msg}"),
                    }
                }
                write.shutdown().await.unwrap();
                server.await.unwrap().unwrap();
                assert_eq!(requests, 1);
                assert_eq!(answer, "acp write complete");
                assert_eq!(dir.path().join("acp_note.txt").exists(), permitted);
            })
            .await
            .unwrap();
        }
    }

    #[tokio::test]
    async fn acp_stdin_eof_and_session_cancel_unblock_pending_approvals() {
        let dir = tempdir().unwrap();
        let ws = dir.path();
        let harness = load_workspace_harness(ws).unwrap();

        let provider = MockProvider::scripted(vec![
            vec![
                ProviderDelta::ToolUse(ToolCall::new(
                    ToolCallId::new(),
                    "write_file",
                    json!({ "path": "eof_blocked.txt", "content": "nope" }),
                )),
                ProviderDelta::Done(FinishReason::ToolUse),
            ],
            vec![
                ProviderDelta::TextDelta("denied on eof".into()),
                ProviderDelta::Done(FinishReason::Stop),
            ],
            vec![
                ProviderDelta::ToolUse(ToolCall::new(
                    ToolCallId::new(),
                    "write_file",
                    json!({ "path": "cancel_blocked.txt", "content": "nope" }),
                )),
                ProviderDelta::Done(FinishReason::ToolUse),
            ],
        ]);

        let kernel: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
            KernelConfig {
                workspace: ws.to_path_buf(),
                budget_limits: BudgetLimits::default(),
                approval_mode: ApprovalMode::AskAllMutating,
                max_tokens: 1024,
            },
            EventStore::open_in_memory().unwrap(),
            CasStore::open(ws.join(".cas")).unwrap(),
            Arc::new(provider),
            ToolRegistry::with_builtins(),
            harness,
        ));
        let sid_eof = kernel.create_session("ACP EOF".into()).await.unwrap().id;
        let sid_cancel = kernel.create_session("ACP Cancel".into()).await.unwrap().id;

        // 1. Stdin EOF while awaiting session/approve must exit cleanly (not deadlock).
        let (eof_rx, mut eof_tx) = tokio::io::duplex(8192);
        let (mut eof_out_rx, mut eof_out_tx) = tokio::io::duplex(8192);
        let k1 = kernel.clone();
        let server1 = tokio::spawn(async move {
            run_acp_io(k1, BufReader::new(eof_rx), &mut eof_out_tx)
                .await
                .unwrap();
        });
        let req1 = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "session/prompt",
            "params": { "sessionId": sid_eof, "prompt": "write" }
        });
        eof_tx
            .write_all(format!("{req1}\n").as_bytes())
            .await
            .unwrap();
        eof_tx.flush().await.unwrap();

        let mut reader1 = BufReader::new(&mut eof_out_rx);
        let mut line = String::new();
        while reader1.read_line(&mut line).await.unwrap() > 0 {
            let val: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
            line.clear();
            if val
                .pointer("/params/event/type")
                .and_then(serde_json::Value::as_str)
                == Some("approval_requested")
            {
                drop(eof_tx);
                break;
            }
        }
        tokio::time::timeout(std::time::Duration::from_secs(5), server1)
            .await
            .expect("ACP server must exit cleanly on stdin EOF while awaiting approval")
            .unwrap();
        assert!(!ws.join("eof_blocked.txt").exists());

        // 2. session/cancel while awaiting session/approve resolves turn with Cancelled.
        let (cancel_rx, mut cancel_tx) = tokio::io::duplex(8192);
        let (mut cancel_out_rx, mut cancel_out_tx) = tokio::io::duplex(8192);
        let server2 = tokio::spawn(async move {
            run_acp_io(kernel, BufReader::new(cancel_rx), &mut cancel_out_tx)
                .await
                .unwrap();
        });
        let req2 = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/prompt",
            "params": { "sessionId": sid_cancel, "prompt": "write" }
        });
        cancel_tx
            .write_all(format!("{req2}\n").as_bytes())
            .await
            .unwrap();
        cancel_tx.flush().await.unwrap();

        let mut reader2 = BufReader::new(&mut cancel_out_rx);
        let mut saw_cancelled = false;
        while reader2.read_line(&mut line).await.unwrap() > 0 {
            let val: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
            line.clear();
            if val
                .pointer("/params/event/type")
                .and_then(serde_json::Value::as_str)
                == Some("approval_requested")
            {
                let cancel_req = json!({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "session/cancel",
                    "params": { "sessionId": sid_cancel }
                });
                cancel_tx
                    .write_all(format!("{cancel_req}\n").as_bytes())
                    .await
                    .unwrap();
                cancel_tx.flush().await.unwrap();
            } else if val.get("id").and_then(serde_json::Value::as_u64) == Some(2) {
                assert_eq!(val["result"]["finishReason"], "cancelled");
                saw_cancelled = true;
                drop(cancel_tx);
                break;
            }
        }
        assert!(saw_cancelled);
        tokio::time::timeout(std::time::Duration::from_secs(5), server2)
            .await
            .unwrap()
            .unwrap();
        assert!(!ws.join("cancel_blocked.txt").exists());
    }

    #[tokio::test]
    async fn acp_harness_evolve_supports_probe_mode_async() {
        let dir = tempdir().unwrap();
        let harness = load_workspace_harness(dir.path()).unwrap();
        let kernel: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
            KernelConfig {
                workspace: dir.path().to_path_buf(),
                budget_limits: BudgetLimits::default(),
                approval_mode: ApprovalMode::AskAllMutating,
                max_tokens: 1024,
            },
            EventStore::open_in_memory().unwrap(),
            CasStore::open(dir.path().join(".cas")).unwrap(),
            Arc::new(MockProvider::demo()),
            ToolRegistry::with_builtins(),
            harness,
        ));
        let input = "{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"harness/evolve\",\"params\":{\"objective\":\"Use probe gates\",\"mode\":\"probe\",\"apply\":false}}\n";
        let mut out = Vec::<u8>::new();
        run_acp_io(kernel, BufReader::new(input.as_bytes()), &mut out)
            .await
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.contains("eval_gates="),
            "expected Probe mode note in {text}"
        );
    }

    #[tokio::test]
    async fn acp_supports_crewmate_memory_artifact_and_card_methods() {
        let dir = tempdir().unwrap();
        let harness = load_workspace_harness(dir.path()).unwrap();
        let kernel: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
            KernelConfig {
                workspace: dir.path().to_path_buf(),
                budget_limits: BudgetLimits::default(),
                approval_mode: ApprovalMode::AskAllMutating,
                max_tokens: 1024,
            },
            EventStore::open_in_memory().unwrap(),
            CasStore::open(dir.path().join(".cas")).unwrap(),
            Arc::new(MockProvider::demo()),
            ToolRegistry::with_builtins(),
            harness,
        ));
        let sid = kernel.create_session("ACP Crew".into()).await.unwrap().id;
        let input = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"crewmate/register\",\"params\":{{\"slug\":\"triage-bot\",\"display_name\":\"Triage Bot\",\"role\":\"Issue triage\"}}}}\n\
             {{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"memory/record\",\"params\":{{\"sessionId\":\"{sid}\",\"key\":\"test_cmd\",\"content\":\"cargo test\",\"tier\":\"verified_fact\"}}}}\n\
             {{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"artifact/publish\",\"params\":{{\"sessionId\":\"{sid}\",\"slug\":\"summary\",\"title\":\"Summary\",\"content\":\"all good\"}}}}\n\
             {{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"card/list\",\"params\":{{\"limit\":10}}}}\n"
        );
        let mut out = Vec::<u8>::new();
        run_acp_io(kernel, BufReader::new(input.as_bytes()), &mut out)
            .await
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("\"slug\":\"triage-bot\""), "{text}");
        assert!(text.contains("\"key\":\"test_cmd\""), "{text}");
        assert!(text.contains("\"slug\":\"summary\""), "{text}");
        assert!(text.contains("\"cards\":[]"), "{text}");
    }

    #[tokio::test]
    async fn acp_supports_mission_and_schedule_methods() {
        let dir = tempdir().unwrap();
        let harness = load_workspace_harness(dir.path()).unwrap();
        let kernel: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
            KernelConfig {
                workspace: dir.path().to_path_buf(),
                budget_limits: BudgetLimits::default(),
                approval_mode: ApprovalMode::AskAllMutating,
                max_tokens: 1024,
            },
            EventStore::open_in_memory().unwrap(),
            CasStore::open(dir.path().join(".cas")).unwrap(),
            Arc::new(MockProvider::demo()),
            ToolRegistry::with_builtins(),
            harness,
        ));
        let input = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"mission/create\",\"params\":{\"slug\":\"acp-mission\",\"title\":\"ACP Mission\",\"goal\":\"Audit\",\"config\":{\"max_concurrency\":1,\"isolated\":false,\"max_retries_per_node\":0,\"enable_adversarial_review\":false}}}\n\
             {\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"mission/run\",\"params\":{\"slugOrId\":\"acp-mission\"}}\n\
             {\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"schedule/register\",\"params\":{\"slug\":\"acp-watch\",\"title\":\"ACP Watch\",\"trigger\":{\"type\":\"interval_watch\",\"interval_secs\":60},\"prompt_template\":\"Check {{delta}}\",\"attention\":\"digest\",\"taint_on_fire\":false}}\n\
             {\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"schedule/tick\",\"params\":{\"slugOrId\":\"acp-watch\"}}\n";
        let mut out = Vec::<u8>::new();
        run_acp_io(kernel, BufReader::new(input.as_bytes()), &mut out)
            .await
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("\"slug\":\"acp-mission\""), "{text}");
        assert!(text.contains("\"status\":\"completed\""), "{text}");
        assert!(text.contains("\"slug\":\"acp-watch\""), "{text}");
        assert!(text.contains("\"outcome\":\"fired\""), "{text}");
    }

    #[tokio::test]
    async fn line_framer_bounds_lines_and_resumes_after_an_oversize_one() {
        use super::{Framed, LineFramer};

        let data = b"short\nxxxxxxxxxxxxxxxxxxxxxxxx\nnext\ntail";
        let mut reader = BufReader::with_capacity(4, &data[..]);
        let mut framer = LineFramer::default();
        let mut seen = Vec::new();
        loop {
            match framer.next(&mut reader, 10).await.unwrap() {
                Framed::Eof => break,
                Framed::Line(l) => seen.push(format!("line:{l}")),
                Framed::TooLong => seen.push("too_long".into()),
            }
        }
        assert_eq!(seen, ["line:short", "too_long", "line:next", "line:tail"]);
    }

    #[tokio::test]
    async fn streamed_events_are_forwarded_once_even_with_two_watchers() {
        use super::{Forwarded, forward_event};
        use epicradle_types::{EventEnvelope, EventId, EventKind, SessionId, TurnId};

        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let forwarded: Forwarded = Forwarded::default();
        let sid = SessionId::new();
        let env = EventEnvelope {
            seq: 5,
            id: EventId::new(),
            session_id: sid,
            parent_seq: None,
            timestamp: jiff::Timestamp::now(),
            kind: EventKind::AssistantDelta {
                turn_id: TurnId::new(),
                text: "hi".into(),
                thinking: false,
            },
        };
        forward_event(&tx, &forwarded, sid, &env, false).await;
        forward_event(&tx, &forwarded, sid, &env, false).await;
        drop(tx);
        assert!(rx.recv().await.is_some());
        assert!(rx.recv().await.is_none());
    }

    #[test]
    fn long_running_methods_run_as_tasks() {
        for method in ["session/compact", "session/reflect", "mission/run"] {
            assert!(super::is_slow_method(method), "{method}");
        }
        for method in ["session/cancel", "session/approve", "initialize"] {
            assert!(!super::is_slow_method(method), "{method}");
        }
    }
}
