//! Multi-client Unix domain socket daemon server and [`RemoteKernel`] implementing
//! [`KernelService`] with full in-process / daemon symmetry.

use epicradle_types::sync::lock;
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use epicradle_codeintel::{Diagnostic, RepoMap};
use epicradle_evolve::{EvolutionMode, EvolutionReport, ExperienceLesson};
use epicradle_mcp::McpSnapshot;
use epicradle_policy::PolicySnapshot;
use epicradle_storage::{SessionSearchHit, SessionSummary};
use epicradle_swarm::SpecDag;
use epicradle_types::{
    ActionCard, ActionCardKind, ActionCardStatus, ApprovalDecision, ArtifactId, ArtifactKind,
    ArtifactRecord, AttentionLevel, BlobHash, CardActionOption, CardId, ChannelBinding,
    ChannelBridgeRecord, ChannelBridgeSpec, ChannelKind, ContextBundle, CrewmateId, CrewmateRecord,
    CrewmateSpec, CrewmateStatus, DeployTargetKind, DeploymentRecord, DeploymentStatus,
    EventEnvelope, EventKind, FinishReason, HarnessTree, MemoryFact, MemoryFactId,
    MemoryFactStatus, MemoryTier, MeshNodeRecord, MeshNodeSpec, MissionConfig, MissionRecord,
    MissionStatus, NodeCapabilities, NodeStatus, ScheduleRecord, ScheduleSpec, ScheduleStatus,
    SessionId, SharedCrewPrincipal, ToolCallId, TriggerRunRecord,
};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, DuplexStream,
};
use tokio::net::{TcpListener, TcpStream, UnixListener, UnixStream};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::error::RuntimeError;
use crate::eval::EvalReport;
use crate::kernel::{
    ApprovalAnswer, ApprovalMode, ApprovalReplyTx, ApprovalRequest, CompactionReport,
    KernelService, QuestionReply, QuestionRequest, SubagentResult,
};
use crate::mesh::MeshEndpoint;

static NEXT_TURN_GEN: AtomicU64 = AtomicU64::new(1);

/// Longest request line the daemon accepts. Prompts and mesh specs fit easily; the cap stops
/// a client (or anything that reaches a loopback TCP port) from growing one line without end.
const MAX_IPC_REQUEST_LINE_BYTES: usize = 16 * 1024 * 1024;
/// Longest response line a client accepts. Whole-session event loads are the largest replies.
const MAX_IPC_RESPONSE_LINE_BYTES: usize = 512 * 1024 * 1024;
/// How long a TCP peer has to complete `mesh/auth` before the daemon drops it, and how long a
/// client waits to connect and be acknowledged.
const TCP_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Most TCP mesh connections the daemon serves at once; further peers are turned away.
const MAX_TCP_CONNECTIONS: usize = 256;

/// Newline-framed reader with a per-line byte limit.
///
/// `next_line` is cancel-safe: partial input is kept in `buf` between calls, so it can sit in a
/// `tokio::select!` arm the way `tokio::io::Lines::next_line` does.
struct BoundedLines<R> {
    reader: BufReader<R>,
    buf: Vec<u8>,
    max: usize,
}

impl<R: AsyncRead + Unpin> BoundedLines<R> {
    fn new(reader: R, max: usize) -> Self {
        Self {
            reader: BufReader::new(reader),
            buf: Vec::new(),
            max,
        }
    }

    async fn next_line(&mut self) -> std::io::Result<Option<String>> {
        loop {
            let available = self.reader.fill_buf().await?;
            if available.is_empty() {
                if self.buf.is_empty() {
                    return Ok(None);
                }
                return Self::finish(std::mem::take(&mut self.buf)).map(Some);
            }
            let (take, done) = match available.iter().position(|&b| b == b'\n') {
                Some(pos) => (pos, true),
                None => (available.len(), false),
            };
            if self.buf.len() + take > self.max {
                self.buf.clear();
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("line exceeds the {} byte limit", self.max),
                ));
            }
            self.buf.extend_from_slice(&available[..take]);
            self.reader.consume(if done { take + 1 } else { take });
            if done {
                return Self::finish(std::mem::take(&mut self.buf)).map(Some);
            }
        }
    }

    fn finish(mut line: Vec<u8>) -> std::io::Result<String> {
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        String::from_utf8(line).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }
}

type ActiveTurns = Arc<Mutex<HashMap<SessionId, (u64, CancellationToken)>>>;
type PendingApprovals = Arc<ApprovalRegistry>;

/// Where the answer to a pending request goes: an approval or a question to the user.
enum PendingReply {
    Approval(ApprovalReplyTx),
    Question(oneshot::Sender<QuestionReply>),
}

/// Splits a request from the kernel into the call it belongs to and where its answer goes.
fn pending_reply(req: ApprovalRequest) -> (ToolCallId, PendingReply) {
    let reply = match req.question {
        Some(question) => PendingReply::Question(question.reply),
        None => PendingReply::Approval(req.reply),
    };
    (req.call_id, reply)
}

type ApprovalEntry = (u64, SessionId, PendingReply);

/// How long `session/approve` waits for the turn to register the approval it answers.
const APPROVAL_REGISTRATION_WAIT: Duration = Duration::from_secs(10);

/// Approvals a turn is waiting on, keyed by tool call.
///
/// An approval event can reach a client before the turn has registered its reply channel here.
/// `take_waiting` therefore waits for the registration instead of failing the first time.
#[derive(Default)]
struct ApprovalRegistry {
    map: Mutex<HashMap<ToolCallId, ApprovalEntry>>,
    registered: tokio::sync::Notify,
}

impl ApprovalRegistry {
    fn new() -> PendingApprovals {
        Arc::new(Self::default())
    }

    fn insert(&self, call_id: ToolCallId, entry: ApprovalEntry) {
        lock(&self.map).insert(call_id, entry);
        self.registered.notify_waiters();
    }

    fn remove_generation(&self, generation: u64) {
        lock(&self.map).retain(|_, (gen_id, _, _)| *gen_id != generation);
    }

    fn remove_session(&self, sid: SessionId) {
        lock(&self.map).retain(|_, (_, entry_sid, _)| *entry_sid != sid);
    }

    fn take(&self, call_id: ToolCallId, expected_sid: Option<SessionId>) -> Option<PendingReply> {
        let mut guard = lock(&self.map);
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
    }

    /// Takes the reply channel for `call_id`, waiting for the turn to register it while the
    /// session still has a turn running.
    async fn take_waiting(
        &self,
        call_id: ToolCallId,
        expected_sid: Option<SessionId>,
        active_turns: &ActiveTurns,
    ) -> Option<PendingReply> {
        let deadline = tokio::time::Instant::now() + APPROVAL_REGISTRATION_WAIT;
        loop {
            // Subscribe before checking so a registration between the check and the wait is seen.
            let notified = self.registered.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(tx) = self.take(call_id, expected_sid) {
                return Some(tx);
            }
            let turn_running = {
                let turns = lock(active_turns);
                match expected_sid {
                    Some(sid) => turns.contains_key(&sid),
                    None => !turns.is_empty(),
                }
            };
            if !turn_running {
                return None;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return self.take(call_id, expected_sid);
            }
        }
    }
}

struct ActiveTurnGuard {
    session_id: SessionId,
    generation: u64,
    active_turns: ActiveTurns,
}

impl ActiveTurnGuard {
    fn register(
        active_turns: &ActiveTurns,
        session_id: SessionId,
        token: CancellationToken,
    ) -> Result<Self, String> {
        let generation = NEXT_TURN_GEN.fetch_add(1, Ordering::Relaxed);
        let mut guard = lock(active_turns);
        if guard.contains_key(&session_id) {
            return Err("session already has an active turn".into());
        }
        guard.insert(session_id, (generation, token));
        Ok(Self {
            session_id,
            generation,
            active_turns: active_turns.clone(),
        })
    }
}

impl Drop for ActiveTurnGuard {
    fn drop(&mut self) {
        let mut guard = lock(&self.active_turns);
        if guard
            .get(&self.session_id)
            .is_some_and(|(gen_id, _)| *gen_id == self.generation)
        {
            guard.remove(&self.session_id);
        }
    }
}

struct PendingApprovalsGuard {
    generation: u64,
    pending_approvals: PendingApprovals,
}

impl Drop for PendingApprovalsGuard {
    fn drop(&mut self) {
        self.pending_approvals.remove_generation(self.generation);
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct BootstrapPayload {
    model_name: String,
    context_bundle: ContextBundle,
    harness_tree: HarnessTree,
    approval_mode: ApprovalMode,
    policy_snapshot: PolicySnapshot,
    repo_map: RepoMap,
    mcp_snapshot: McpSnapshot,
    swarm_snapshot: Option<SpecDag>,
    local_capabilities: NodeCapabilities,
}

fn constant_time_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    use subtle::ConstantTimeEq as _;
    bool::from(a.ct_eq(b))
}

fn spawn_scheduler_loop(
    kernel: Arc<dyn KernelService>,
    cancel: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(15));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = cancel.cancelled() => break,
                _ = interval.tick() => {
                    if let Ok(active) = kernel.list_schedules(Some(ScheduleStatus::Active)).await {
                        let now = Timestamp::now();
                        for sched in active {
                            if sched.next_run_at.is_some_and(|next| next <= now) {
                                let _ = kernel
                                    .evaluate_schedule_tick(sched.slug, false, cancel.child_token())
                                    .await;
                            }
                        }
                    }
                    let _ = kernel.reap_expired_deployments().await;
                }
            }
        }
    })
}

async fn verify_tcp_handshake(
    stream: &mut TcpStream,
    expected_token: &str,
) -> Result<(), RuntimeError> {
    let mut buf = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    loop {
        let n = stream
            .read(&mut byte)
            .await
            .map_err(|e| RuntimeError::Transport(format!("auth read: {e}")))?;
        if n == 0 {
            return Err(RuntimeError::Transport("EOF before mesh/auth".into()));
        }
        if byte[0] == b'\n' {
            break;
        }
        buf.push(byte[0]);
        if buf.len() > 8192 {
            return Err(RuntimeError::Transport(
                "mesh/auth handshake line too large".into(),
            ));
        }
    }
    let req: Value = serde_json::from_slice(&buf)
        .map_err(|e| RuntimeError::Transport(format!("invalid mesh/auth JSON: {e}")))?;
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let token = req
        .get("params")
        .and_then(|p| p.get("token"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if method != "mesh/auth" || !constant_time_eq_bytes(token.as_bytes(), expected_token.as_bytes())
    {
        let _ = write_line(
            stream,
            &error_response(
                &id,
                "unauthorized: invalid mesh auth token",
                RpcErrorCode::Unauthorized,
            ),
        )
        .await;
        return Err(RuntimeError::PolicyDenied("invalid mesh auth token".into()));
    }
    write_line(
        stream,
        &json!({ "id": id, "result": { "authenticated": true } }),
    )
    .await
}

/// Reads one handshake line a byte at a time, so nothing after it is consumed.
async fn read_handshake_line<S: AsyncRead + Unpin>(
    stream: &mut S,
    what: &str,
) -> Result<Value, RuntimeError> {
    let mut line = Vec::with_capacity(128);
    let mut byte = [0u8; 1];
    loop {
        let n = stream
            .read(&mut byte)
            .await
            .map_err(|e| RuntimeError::Transport(format!("{what}: {e}")))?;
        if n == 0 {
            return Err(RuntimeError::Transport(format!("EOF waiting for {what}")));
        }
        if byte[0] == b'\n' {
            break;
        }
        line.push(byte[0]);
        if line.len() > 8192 {
            return Err(RuntimeError::Transport(format!("{what} too large")));
        }
    }
    serde_json::from_slice(&line)
        .map_err(|e| RuntimeError::Transport(format!("invalid {what}: {e}")))
}

/// How long a TCP connection may sit idle before the OS probes it, and how often it probes after
/// that. A peer that vanished without closing the socket (a network partition, a powered-off
/// host) is then noticed by the OS within about a minute instead of never.
const TCP_KEEPALIVE_IDLE: Duration = Duration::from_secs(30);
const TCP_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(10);

/// Turns on TCP keepalive for `stream`. A failure only costs the early warning, so it is logged.
fn enable_tcp_keepalive(stream: &TcpStream) {
    let keepalive = socket2::TcpKeepalive::new()
        .with_time(TCP_KEEPALIVE_IDLE)
        .with_interval(TCP_KEEPALIVE_INTERVAL);
    if let Err(err) = socket2::SockRef::from(stream).set_tcp_keepalive(&keepalive) {
        tracing::debug!("could not enable TCP keepalive: {err}");
    }
}

/// Opens a TCP connection and, when there is a token, passes the `mesh/auth` handshake.
async fn connect_tcp_authenticated(
    addr: &str,
    auth_token: Option<&str>,
) -> Result<TcpStream, RuntimeError> {
    let mut stream = TcpStream::connect(addr)
        .await
        .map_err(|e| RuntimeError::Transport(format!("connect tcp `{addr}`: {e}")))?;
    enable_tcp_keepalive(&stream);
    if let Some(token) = auth_token {
        write_line(
            &mut stream,
            &json!({ "id": 0, "method": "mesh/auth", "params": { "token": token } }),
        )
        .await?;
        let resp = read_handshake_line(&mut stream, "mesh/auth ack").await?;
        if let Some(err) = resp.get("error").and_then(Value::as_str) {
            return Err(RuntimeError::PolicyDenied(err.to_owned()));
        }
    }
    Ok(stream)
}

/// Version of the multiplexed protocol this build speaks. The daemon names its own in the
/// `daemon/mux` acknowledgment (`protocol`; a daemon that sends none speaks version 1). A client
/// refuses a daemon with a lower number, so a later change to the protocol is caught here and
/// not as a confusing failure on some later call.
const MUX_PROTOCOL: u64 = 1;

/// Tells the user what to do when the daemon on the other end is older than this client.
const OLD_DAEMON_ADVICE: &str = "the running daemon is older than this client and does not speak \
    the shared connection protocol. Stop it (end the `epicradle daemon` process, or restart the \
    service that runs it) and start `epicradle daemon` again from this version. For a remote \
    daemon, update epiCradle there and restart it";

/// Tells the user what to do when the epiCradle at the far end of a stream (an SSH child) is older.
fn old_peer_advice(version: Option<&str>) -> String {
    let which = version.map_or_else(String::new, |v| format!(" (version {v})"));
    format!(
        "the epiCradle on the other end of this connection{which} is older than this client and does \
         not speak the shared connection protocol. Update epiCradle on the remote host to this \
         version, then connect again"
    )
}

/// Checks the peer of a freshly opened stream with `daemon/hello`: one round trip, bounded by
/// [`TCP_HANDSHAKE_TIMEOUT`]. It is for streams that speak the multiplexed protocol from the
/// first byte (the SSH `epicradle daemon --stdio` child), which have no `daemon/mux` step to catch
/// an older peer.
///
/// A peer that does not know `daemon/hello`, or speaks a lower protocol, is reported as
/// [`RuntimeError::IncompatibleDaemon`]. That error is final: asking again cannot help.
async fn check_stream_hello<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
) -> Result<(), RuntimeError> {
    const REQUEST_ID: u64 = 1;
    let exchange = async {
        write_line(
            stream,
            &json!({ "id": REQUEST_ID, "method": "daemon/hello", "params": {} }),
        )
        .await?;
        read_handshake_line(stream, "daemon/hello reply").await
    };
    let reply = tokio::time::timeout(TCP_HANDSHAKE_TIMEOUT, exchange)
        .await
        .map_err(|_| RuntimeError::Transport("no daemon/hello reply in time".into()))??;
    if is_method_not_found(&reply) {
        return Err(RuntimeError::IncompatibleDaemon(old_peer_advice(None)));
    }
    let result = parse_rpc_response(&reply)?;
    if reply.get("id").and_then(Value::as_u64) != Some(REQUEST_ID) {
        return Err(RuntimeError::Transport(format!(
            "unexpected daemon/hello reply: {reply}"
        )));
    }
    let version = result.get("version").and_then(Value::as_str);
    let protocol = result.get("protocol").and_then(Value::as_u64).unwrap_or(1);
    if protocol < MUX_PROTOCOL {
        return Err(RuntimeError::IncompatibleDaemon(old_peer_advice(version)));
    }
    Ok(())
}

/// Whether a daemon error means the daemon does not know the method (an older build).
fn is_method_not_found(response: &Value) -> bool {
    let code = response.get("error_code").and_then(Value::as_str);
    let message = response.get("error").and_then(Value::as_str).unwrap_or("");
    code == Some("method_not_found")
        || message.starts_with("unknown daemon method")
        || message.starts_with("unknown method")
}

/// Asks the daemon to switch this connection to the multiplexed protocol and checks its answer.
/// The connection must already be authenticated.
///
/// A daemon that does not know `daemon/mux`, or speaks an older protocol, is reported as
/// [`RuntimeError::IncompatibleDaemon`]. That error is final: asking again cannot help.
async fn switch_to_mux<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
) -> Result<(), RuntimeError> {
    const REQUEST_ID: u64 = 1;
    write_line(
        stream,
        &json!({ "id": REQUEST_ID, "method": "daemon/mux", "params": {} }),
    )
    .await?;
    let ack = read_handshake_line(stream, "daemon/mux ack").await?;
    if is_method_not_found(&ack) {
        return Err(RuntimeError::IncompatibleDaemon(OLD_DAEMON_ADVICE.into()));
    }
    let result = parse_rpc_response(&ack)?;
    if ack.get("id").and_then(Value::as_u64) != Some(REQUEST_ID)
        || result.get("mux").and_then(Value::as_bool) != Some(true)
    {
        return Err(RuntimeError::Transport(format!(
            "unexpected daemon/mux acknowledgment: {ack}"
        )));
    }
    let daemon_protocol = result.get("protocol").and_then(Value::as_u64).unwrap_or(1);
    if daemon_protocol < MUX_PROTOCOL {
        return Err(RuntimeError::IncompatibleDaemon(OLD_DAEMON_ADVICE.into()));
    }
    Ok(())
}

fn unix_connector(socket_path: PathBuf) -> StreamConnector {
    Arc::new(move || {
        let socket_path = socket_path.clone();
        Box::pin(async move {
            let mut stream = UnixStream::connect(&socket_path).await.map_err(|e| {
                RuntimeError::Transport(format!("connect {}: {e}", socket_path.display()))
            })?;
            switch_to_mux(&mut stream).await?;
            Ok(Box::new(stream) as BoxedStream)
        })
    })
}

fn tcp_connector(addr: String, auth_token: Option<String>) -> StreamConnector {
    Arc::new(move || {
        let addr = addr.clone();
        let auth_token = auth_token.clone();
        Box::pin(async move {
            let mut stream = connect_tcp_authenticated(&addr, auth_token.as_deref()).await?;
            switch_to_mux(&mut stream).await?;
            Ok(Box::new(stream) as BoxedStream)
        })
    })
}

/// Connects to `kernel` over an in-memory duplex that speaks the same protocol as a Unix socket.
fn in_memory_connector(
    kernel: Arc<dyn KernelService>,
    cancel: CancellationToken,
    active_turns: ActiveTurns,
    pending_approvals: PendingApprovals,
) -> StreamConnector {
    Arc::new(move || {
        let (mut client_stream, server_stream): (DuplexStream, DuplexStream) =
            tokio::io::duplex(64 * 1024);
        let k = kernel.clone();
        let c = cancel.child_token();
        let turns = active_turns.clone();
        let approvals = pending_approvals.clone();
        tokio::spawn(async move {
            let _ = handle_ipc_stream_with_state(k, server_stream, c, turns, approvals).await;
        });
        Box::pin(async move {
            switch_to_mux(&mut client_stream).await?;
            Ok(Box::new(client_stream) as BoxedStream)
        })
    })
}

struct StdioDuplex {
    stdin: tokio::io::Stdin,
    stdout: tokio::io::Stdout,
}

impl AsyncRead for StdioDuplex {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        Pin::new(&mut self.stdin).poll_read(cx, buf)
    }
}

impl AsyncWrite for StdioDuplex {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        Pin::new(&mut self.stdout).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        Pin::new(&mut self.stdout).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        Pin::new(&mut self.stdout).poll_shutdown(cx)
    }
}

struct ChildStdioStream {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
}

impl Drop for ChildStdioStream {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

impl AsyncRead for ChildStdioStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        Pin::new(&mut self.stdout).poll_read(cx, buf)
    }
}

impl AsyncWrite for ChildStdioStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        Pin::new(&mut self.stdin).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        Pin::new(&mut self.stdin).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        Pin::new(&mut self.stdin).poll_shutdown(cx)
    }
}

/// Quotes one word for a POSIX shell. The word stays literal: spaces, quotes, `$`, `;` and
/// backticks are not interpreted. A leading `~/` is left unquoted so the remote home still expands.
#[must_use]
pub fn posix_shell_quote(word: &str) -> String {
    let (tilde, rest) = match word.strip_prefix("~/") {
        Some(rest) => ("~/", rest),
        None => ("", word),
    };
    if tilde.is_empty() && word == "~" {
        return "~".to_owned();
    }
    format!("{tilde}'{}'", rest.replace('\'', "'\\''"))
}

/// Builds the single command string that ssh hands to the remote shell. ssh joins its arguments
/// with spaces and the remote shell re-parses them, so every user value is quoted here.
#[must_use]
pub fn ssh_remote_command(remote_bin: &str, workspace: Option<&str>) -> String {
    let mut command = posix_shell_quote(remote_bin);
    if let Some(ws) = workspace {
        command.push_str(" --workspace ");
        command.push_str(&posix_shell_quote(ws));
    }
    command.push_str(" daemon --stdio");
    command
}

fn spawn_ssh_stdio_stream(
    target: &str,
    port: Option<u16>,
    remote_bin: &str,
    workspace: Option<&str>,
) -> Result<ChildStdioStream, RuntimeError> {
    let mut cmd = epicradle_types::process::command("ssh");
    cmd.arg("-T").arg("-o").arg("BatchMode=yes");
    if let Some(p) = port {
        cmd.arg("-p").arg(p.to_string());
    }
    cmd.arg(target);
    cmd.arg(ssh_remote_command(remote_bin, workspace));
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());

    let mut child = cmd
        .spawn()
        .map_err(|e| RuntimeError::Transport(format!("spawn ssh stdio tunnel `{target}`: {e}")))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| RuntimeError::Transport("missing piped ssh stdin".into()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| RuntimeError::Transport("missing piped ssh stdout".into()))?;
    Ok(ChildStdioStream {
        child,
        stdin,
        stdout,
    })
}

/// Runs a single-stream stdio JSON-RPC daemon server over `stdin`/`stdout` (used as the peer side
/// of zero-port SSH stdio multiplex tunnels).
pub async fn run_stdio_daemon_server(
    kernel: Arc<dyn KernelService>,
    cancel: CancellationToken,
) -> Result<(), RuntimeError> {
    let stream = StdioDuplex {
        stdin: tokio::io::stdin(),
        stdout: tokio::io::stdout(),
    };
    handle_ipc_mux_stream(kernel, stream, cancel).await
}

/// How long shutdown waits for connection handlers to finish before abandoning them.
const SHUTDOWN_JOIN_TIMEOUT: Duration = Duration::from_secs(5);

/// Cancels `tasks` and waits for them, so a handler never outlives the daemon that started it.
async fn join_handlers(tasks: &mut tokio::task::JoinSet<()>) {
    let drained = tokio::time::timeout(SHUTDOWN_JOIN_TIMEOUT, async {
        while tasks.join_next().await.is_some() {}
    })
    .await;
    if drained.is_err() {
        tracing::warn!(
            "daemon handlers did not stop within {SHUTDOWN_JOIN_TIMEOUT:?}; aborting them"
        );
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
    }
}

/// Options for [`run_tcp_daemon_server_with_options`].
#[derive(Clone, Default)]
pub struct TcpDaemonOptions {
    /// Shared secret every peer must present with `mesh/auth`. When unset, a random one is
    /// generated, even on loopback, so another local user cannot reach the daemon.
    pub auth_token: Option<String>,
    /// Allow binding a non-loopback address. The token and all traffic then cross the network
    /// unencrypted, so only enable this on a network you trust (a Tailscale or VPN interface), or
    /// put the daemon behind an SSH tunnel and bind loopback instead.
    pub allow_cleartext_remote: bool,
    /// Where to write a generated token (owner-only) so local clients can find it.
    pub token_file: Option<PathBuf>,
}

impl std::fmt::Debug for TcpDaemonOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TcpDaemonOptions")
            .field(
                "auth_token",
                &self.auth_token.as_ref().map(|_| "<redacted>"),
            )
            .field("allow_cleartext_remote", &self.allow_cleartext_remote)
            .field("token_file", &self.token_file)
            .finish()
    }
}

/// Returns a fresh random mesh token (256 bits, hex).
#[must_use]
pub fn generate_mesh_token() -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("OS randomness unavailable");
    encode_hex(&bytes)
}

/// Location of the token file a loopback TCP daemon writes under `data_dir`.
#[must_use]
pub fn tcp_token_file(data_dir: &Path) -> PathBuf {
    data_dir.join("daemon-tcp.token")
}

/// Reads the token a local TCP daemon stored under `data_dir`, if there is one.
#[must_use]
pub fn read_tcp_token_file(data_dir: &Path) -> Option<String> {
    fs::read_to_string(tcp_token_file(data_dir))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// The stored local daemon token for `uri`, but only when `uri` is a loopback TCP endpoint.
///
/// A remote daemon must never be sent a token that was generated for this machine.
#[must_use]
pub fn local_tcp_token_for(uri: &str, data_dir: &Path) -> Option<String> {
    let MeshEndpoint::Tcp { addr, .. } = MeshEndpoint::parse(uri).ok()? else {
        return None;
    };
    let host = addr
        .rsplit_once(':')
        .map_or(addr.as_str(), |(host, _)| host);
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    loopback.then(|| read_tcp_token_file(data_dir)).flatten()
}

/// Writes `token` to `path` readable by the owner only.
pub fn write_tcp_token_file(path: &Path, token: &str) -> Result<(), RuntimeError> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| RuntimeError::Transport(e.to_string()))?;
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| RuntimeError::Transport(format!("write token file: {e}")))?;
    // `mode` only applies on creation; tighten a file that already existed.
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|e| RuntimeError::Transport(format!("protect token file: {e}")))?;
    file.write_all(token.as_bytes())
        .map_err(|e| RuntimeError::Transport(format!("write token file: {e}")))
}

/// Runs a multi-client TCP/Tailscale JSON-RPC 2.0 daemon backed by `kernel`.
///
/// Every peer must authenticate with the token. Binding a non-loopback address without a token
/// returns [`RuntimeError::PolicyDenied`], and so does binding one without
/// [`TcpDaemonOptions::allow_cleartext_remote`]. This wrapper never allows cleartext remote binds.
pub async fn run_tcp_daemon_server(
    kernel: Arc<dyn KernelService>,
    bind_addr: std::net::SocketAddr,
    auth_token: Option<String>,
    cancel: CancellationToken,
) -> Result<(), RuntimeError> {
    run_tcp_daemon_server_with_options(
        kernel,
        bind_addr,
        TcpDaemonOptions {
            auth_token,
            ..TcpDaemonOptions::default()
        },
        cancel,
    )
    .await
}

/// Like [`run_tcp_daemon_server`], with explicit [`TcpDaemonOptions`].
pub async fn run_tcp_daemon_server_with_options(
    kernel: Arc<dyn KernelService>,
    bind_addr: std::net::SocketAddr,
    options: TcpDaemonOptions,
    cancel: CancellationToken,
) -> Result<(), RuntimeError> {
    let configured = options
        .auth_token
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    if !bind_addr.ip().is_loopback() {
        if configured.is_none() {
            return Err(RuntimeError::PolicyDenied(format!(
                "non-loopback TCP mesh daemon bind `{bind_addr}` requires a non-empty auth token"
            )));
        }
        if !options.allow_cleartext_remote {
            return Err(RuntimeError::PolicyDenied(format!(
                "TCP mesh daemon bind `{bind_addr}` would send the auth token and all traffic \
                 unencrypted; bind loopback and tunnel over SSH, or opt in explicitly with \
                 allow_cleartext_remote (`--allow-cleartext-remote`) on a trusted network"
            )));
        }
    }
    let token = if let Some(token) = configured {
        token
    } else {
        let token = generate_mesh_token();
        if let Some(path) = &options.token_file {
            write_tcp_token_file(path, &token)?;
        } else {
            tracing::warn!(
                "tcp mesh daemon has no auth token; generated one that no client can read. \
                 Pass a token or a token file"
            );
        }
        token
    };

    let listener = TcpListener::bind(bind_addr)
        .await
        .map_err(|e| RuntimeError::Transport(format!("bind tcp mesh {bind_addr}: {e}")))?;
    let active_turns: ActiveTurns = Arc::new(Mutex::new(HashMap::new()));
    let pending_approvals: PendingApprovals = ApprovalRegistry::new();
    let sched_task = spawn_scheduler_loop(kernel.clone(), cancel.child_token());
    let slots = Arc::new(tokio::sync::Semaphore::new(MAX_TCP_CONNECTIONS));
    let mut handlers = tokio::task::JoinSet::new();

    loop {
        tokio::select! {
            () = cancel.cancelled() => break,
            Some(_) = handlers.join_next(), if !handlers.is_empty() => {}
            accept_res = listener.accept() => {
                match accept_res {
                    Ok((mut stream, peer)) => {
                        enable_tcp_keepalive(&stream);
                        let Ok(slot) = slots.clone().try_acquire_owned() else {
                            tracing::warn!("tcp mesh refused {peer}: {MAX_TCP_CONNECTIONS} connections already open");
                            continue;
                        };
                        let k = kernel.clone();
                        let c = cancel.child_token();
                        let turns = active_turns.clone();
                        let approvals = pending_approvals.clone();
                        let expected = token.clone();
                        handlers.spawn(async move {
                            let _slot = slot;
                            let verified = tokio::time::timeout(
                                TCP_HANDSHAKE_TIMEOUT,
                                verify_tcp_handshake(&mut stream, &expected),
                            )
                            .await;
                            if !matches!(verified, Ok(Ok(()))) {
                                tracing::warn!("tcp mesh peer {peer} failed mesh/auth");
                                return;
                            }
                            let _ = handle_ipc_stream_with_state(k, stream, c, turns, approvals).await;
                        });
                    }
                    Err(err) => {
                        tracing::warn!("tcp mesh accept error: {err}");
                    }
                }
            }
        }
    }

    sched_task.abort();
    // Stop accepting first, so a client that retries meanwhile is refused instead of left waiting.
    drop(listener);
    join_handlers(&mut handlers).await;
    Ok(())
}

/// Binds `socket_path` for a new daemon without disturbing a live one.
///
/// A live daemon on the path is an error. A stale socket file is replaced. The socket is created
/// inside a private `0700` directory and moved into place only after its mode is `0600`, so no
/// other user can connect in between.
fn bind_private_unix_socket(socket_path: &Path) -> Result<UnixListener, RuntimeError> {
    use std::os::unix::fs::DirBuilderExt as _;
    if socket_path.exists() {
        match std::os::unix::net::UnixStream::connect(socket_path) {
            Ok(_) => {
                return Err(RuntimeError::Transport(format!(
                    "a daemon is already listening on {}",
                    socket_path.display()
                )));
            }
            Err(err) if err.kind() == std::io::ErrorKind::ConnectionRefused => {
                fs::remove_file(socket_path)
                    .map_err(|e| RuntimeError::Transport(format!("remove stale socket: {e}")))?;
            }
            Err(err) => {
                return Err(RuntimeError::Transport(format!(
                    "cannot reuse {}: {err}",
                    socket_path.display()
                )));
            }
        }
    }
    let parent = socket_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let staging = parent.join(format!(".epicradle-sock-{}", std::process::id()));
    let _ = fs::remove_dir_all(&staging);
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&staging)
        .map_err(|e| RuntimeError::Transport(format!("create socket staging dir: {e}")))?;
    let staged = staging.join("s");
    let bound = (|| {
        let listener = std::os::unix::net::UnixListener::bind(&staged)
            .map_err(|e| RuntimeError::Transport(format!("bind unix socket: {e}")))?;
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o600))
            .map_err(|e| RuntimeError::Transport(format!("protect unix socket: {e}")))?;
        fs::rename(&staged, socket_path)
            .map_err(|e| RuntimeError::Transport(format!("publish unix socket: {e}")))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| RuntimeError::Transport(e.to_string()))?;
        UnixListener::from_std(listener).map_err(|e| RuntimeError::Transport(e.to_string()))
    })();
    let _ = fs::remove_dir_all(&staging);
    bound
}

/// Runs a multi-client Unix domain socket JSON-RPC 2.0 daemon backed by `kernel`.
///
/// The socket is owner-only (`0o600`) from the moment it appears, only connections from the
/// daemon's own user are served, a live daemon on the same path is never displaced, and the
/// socket file is removed on shutdown.
pub async fn run_daemon_server(
    kernel: Arc<dyn KernelService>,
    socket_path: &Path,
    cancel: CancellationToken,
) -> Result<(), RuntimeError> {
    if let Some(parent) = socket_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| RuntimeError::Transport(e.to_string()))?;
    }
    let listener = bind_private_unix_socket(socket_path)?;
    let owner_uid = fs::metadata(socket_path)
        .map_err(|e| RuntimeError::Transport(e.to_string()))
        .map(|m| std::os::unix::fs::MetadataExt::uid(&m))?;
    let active_turns: ActiveTurns = Arc::new(Mutex::new(HashMap::new()));
    let pending_approvals: PendingApprovals = ApprovalRegistry::new();
    let sched_task = spawn_scheduler_loop(kernel.clone(), cancel.child_token());
    let mut handlers = tokio::task::JoinSet::new();

    loop {
        tokio::select! {
            () = cancel.cancelled() => break,
            Some(_) = handlers.join_next(), if !handlers.is_empty() => {}
            accept_res = listener.accept() => {
                match accept_res {
                    Ok((stream, _)) => {
                        if !peer_is_owner(&stream, owner_uid) {
                            tracing::warn!("daemon refused a connection from another user");
                            continue;
                        }
                        let k = kernel.clone();
                        let c = cancel.child_token();
                        let turns = active_turns.clone();
                        let approvals = pending_approvals.clone();
                        handlers.spawn(async move {
                            let _ = handle_ipc_stream_with_state(k, stream, c, turns, approvals).await;
                        });
                    }
                    Err(err) => {
                        tracing::warn!("daemon accept error: {err}");
                    }
                }
            }
        }
    }

    sched_task.abort();
    // Stop accepting first, so a client that retries meanwhile is refused instead of left waiting.
    drop(listener);
    join_handlers(&mut handlers).await;
    let _ = fs::remove_file(socket_path);
    Ok(())
}

/// `true` when the peer of `stream` runs as `owner_uid` or as root. Peers whose credentials
/// cannot be read are refused.
fn peer_is_owner(stream: &UnixStream, owner_uid: u32) -> bool {
    stream
        .peer_cred()
        .is_ok_and(|cred| cred.uid() == owner_uid || cred.uid() == 0)
}

/// Handles one NDJSON JSON-RPC 2.0 daemon client over any bidirectional async stream.
pub async fn handle_ipc_stream<S>(
    kernel: Arc<dyn KernelService>,
    stream: S,
    cancel: CancellationToken,
) -> Result<(), RuntimeError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    handle_ipc_stream_with_state(
        kernel,
        stream,
        cancel,
        Arc::new(Mutex::new(HashMap::new())),
        ApprovalRegistry::new(),
    )
    .await
}

/// The daemon's JSON-RPC method table, called in-process over any [`KernelService`] without a
/// socket.
///
/// It owns what one daemon connection owns (the running turns and the pending approval
/// requests) so `session/prompt` with `interactive_approvals` and a later `session/approve`
/// work the same way as over a socket. Adapters such as the MCP server use it when no daemon
/// is attached.
#[derive(Clone)]
pub struct LocalRpc {
    kernel: Arc<dyn KernelService>,
    active_turns: ActiveTurns,
    pending_approvals: PendingApprovals,
    cancel: CancellationToken,
}

impl LocalRpc {
    /// Wraps `kernel`. `cancel` ends every turn started through this value when it fires.
    #[must_use]
    pub fn new(kernel: Arc<dyn KernelService>, cancel: CancellationToken) -> Self {
        Self {
            kernel,
            active_turns: Arc::new(Mutex::new(HashMap::new())),
            pending_approvals: ApprovalRegistry::new(),
            cancel,
        }
    }

    /// The wrapped kernel.
    #[must_use]
    pub fn kernel(&self) -> &Arc<dyn KernelService> {
        &self.kernel
    }

    /// Calls one daemon method. The error is the daemon's own error text.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        self.call_cancellable(method, params, &self.cancel).await
    }

    /// Like [`Self::call`], with `cancel` as the token a started turn is a child of.
    pub async fn call_cancellable(
        &self,
        method: &str,
        params: Value,
        cancel: &CancellationToken,
    ) -> Result<Value, String> {
        dispatch_rpc(
            &self.kernel,
            method,
            &params,
            cancel,
            &self.active_turns,
            &self.pending_approvals,
        )
        .await
    }
}

/// Stable, machine-readable error codes. They travel as `error_code` next to the human-readable
/// `error` text, so old clients that only read `error` keep working.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RpcErrorCode {
    ParseError,
    MethodNotFound,
    InvalidParams,
    PolicyDenied,
    Unauthorized,
    Cancelled,
    Conflict,
    Busy,
    Planning,
    Internal,
}

impl RpcErrorCode {
    fn as_str(self) -> &'static str {
        match self {
            Self::ParseError => "parse_error",
            Self::MethodNotFound => "method_not_found",
            Self::InvalidParams => "invalid_params",
            Self::PolicyDenied => "policy_denied",
            Self::Unauthorized => "unauthorized",
            Self::Cancelled => "cancelled",
            Self::Conflict => "conflict",
            Self::Busy => "busy",
            Self::Planning => "planning_failed",
            Self::Internal => "internal",
        }
    }

    fn parse(code: &str) -> Option<Self> {
        Some(match code {
            "parse_error" => Self::ParseError,
            "method_not_found" => Self::MethodNotFound,
            "invalid_params" => Self::InvalidParams,
            "policy_denied" => Self::PolicyDenied,
            "unauthorized" => Self::Unauthorized,
            "cancelled" => Self::Cancelled,
            "conflict" => Self::Conflict,
            "busy" => Self::Busy,
            "planning_failed" => Self::Planning,
            "internal" => Self::Internal,
            _ => return None,
        })
    }

    /// Picks the code for an error message produced by `dispatch_rpc`.
    fn classify(message: &str) -> Self {
        if message.starts_with("unknown daemon method") {
            Self::MethodNotFound
        } else if message.starts_with("missing `")
            || message.starts_with("invalid `")
            || message.starts_with("invalid input:")
        {
            Self::InvalidParams
        } else if message.starts_with("policy denied:") {
            Self::PolicyDenied
        } else if message == "cancelled" {
            Self::Cancelled
        } else if message.starts_with("session already has an active turn") {
            Self::Conflict
        } else if message.starts_with("Planning failed:") {
            Self::Planning
        } else {
            Self::Internal
        }
    }

    /// Rebuilds the runtime error a client should see for a daemon error.
    fn into_runtime_error(code: Option<Self>, message: &str) -> RuntimeError {
        match code {
            Some(Self::PolicyDenied | Self::Unauthorized) => RuntimeError::PolicyDenied(
                message
                    .strip_prefix("policy denied: ")
                    .unwrap_or(message)
                    .to_owned(),
            ),
            Some(Self::InvalidParams) => RuntimeError::InvalidInput(message.to_owned()),
            Some(Self::Cancelled) => RuntimeError::Cancelled,
            Some(Self::Planning) => RuntimeError::Planning(message.to_owned()),
            _ => RuntimeError::Transport(message.to_owned()),
        }
    }
}

fn error_response(id: &Value, message: &str, code: RpcErrorCode) -> Value {
    json!({ "id": id, "error": message, "error_code": code.as_str() })
}

fn rpc_response(id: &Value, result: Result<Value, String>) -> Value {
    match result {
        Ok(result) => json!({ "id": id, "result": result }),
        Err(err) => {
            let code = RpcErrorCode::classify(&err);
            error_response(id, &err, code)
        }
    }
}

/// Optional narrowing of an event subscription (`params.session_id`).
fn subscription_filter(params: &Value) -> Result<Option<SessionId>, String> {
    match params.get("session_id") {
        None | Some(Value::Null) => Ok(None),
        Some(_) => parse_sid(params).map(Some),
    }
}

/// Events a lagging subscriber missed, re-read from the event store.
///
/// Sessions the subscriber already saw resume after their last sequence number. Sessions with a
/// running turn that it has not seen yet only get their still-open approval requests, because
/// those are the events a client cannot do without.
async fn resync_events(
    kernel: &Arc<dyn KernelService>,
    last_seq: &HashMap<SessionId, u64>,
    active_sessions: &[SessionId],
    filter: Option<SessionId>,
) -> Vec<EventEnvelope> {
    let mut sessions: Vec<SessionId> = last_seq.keys().copied().collect();
    for sid in active_sessions {
        if !last_seq.contains_key(sid) {
            sessions.push(*sid);
        }
    }
    let mut replay = Vec::new();
    for sid in sessions {
        if filter.is_some_and(|only| only != sid) {
            continue;
        }
        let Ok(events) = kernel.load_events(sid).await else {
            continue;
        };
        if let Some(seen) = last_seq.get(&sid) {
            replay.extend(events.into_iter().filter(|env| env.seq > *seen));
        } else {
            replay.extend(open_approval_requests(events));
        }
    }
    replay
}

/// Streams kernel events into `tx` until cancelled or the receiver goes away.
///
/// When the broadcast channel overflows, the missed events are re-read from the event store, so
/// a subscriber never loses an approval request.
///
/// `rx` must come from `kernel.subscribe()` called before the subscription is acknowledged, so
/// no event can fall between the acknowledgment and the first read.
async fn run_event_subscription(
    kernel: Arc<dyn KernelService>,
    mut rx: broadcast::Receiver<EventEnvelope>,
    active_turns: ActiveTurns,
    filter: Option<SessionId>,
    tx: mpsc::Sender<Value>,
    cancel: CancellationToken,
) {
    let mut last_seq: HashMap<SessionId, u64> = HashMap::new();
    // After a resync, live events at or below these numbers were already replayed.
    let mut replayed_to: HashMap<SessionId, u64> = HashMap::new();
    loop {
        let batch = tokio::select! {
            () = cancel.cancelled() => return,
            ev = rx.recv() => match ev {
                Ok(env) => vec![env],
                Err(broadcast::error::RecvError::Lagged(missed)) => {
                    tracing::warn!("event subscriber lagged by {missed} events; resyncing from the event store");
                    let active: Vec<SessionId> = lock(&active_turns)
                        .keys()
                        .copied()
                        .collect();
                    let replay = resync_events(&kernel, &last_seq, &active, filter).await;
                    for env in &replay {
                        if last_seq.contains_key(&env.session_id) {
                            let floor = replayed_to.entry(env.session_id).or_insert(0);
                            *floor = (*floor).max(env.seq);
                        }
                    }
                    replay
                }
                Err(broadcast::error::RecvError::Closed) => return,
            },
        };
        for env in batch {
            if filter.is_some_and(|only| only != env.session_id) {
                continue;
            }
            if replayed_to
                .get(&env.session_id)
                .is_some_and(|floor| env.seq <= *floor)
                && last_seq
                    .get(&env.session_id)
                    .is_some_and(|seen| env.seq <= *seen)
            {
                // Already delivered by the replay or before the lag.
                continue;
            }
            let seen = last_seq.entry(env.session_id).or_insert(0);
            *seen = (*seen).max(env.seq);
            if tx.send(json!({ "event": env })).await.is_err() {
                return;
            }
        }
    }
}

async fn handle_ipc_stream_with_state<S>(
    kernel: Arc<dyn KernelService>,
    stream: S,
    cancel: CancellationToken,
    active_turns: ActiveTurns,
    pending_approvals: PendingApprovals,
) -> Result<(), RuntimeError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut lines = BoundedLines::new(read_half, MAX_IPC_REQUEST_LINE_BYTES);
    let mut buffered_line: Option<String> = None;

    loop {
        let raw = if let Some(next) = buffered_line.take() {
            next
        } else {
            match lines.next_line().await {
                Ok(Some(line)) => line,
                Ok(None) => break,
                Err(err) => {
                    // An oversized or non-UTF-8 line leaves the stream out of frame; say why
                    // and drop the connection rather than guessing where the next request starts.
                    let _ = write_line(
                        &mut write_half,
                        &error_response(
                            &Value::Null,
                            &format!("request rejected: {err}"),
                            RpcErrorCode::ParseError,
                        ),
                    )
                    .await;
                    return Err(RuntimeError::Transport(err.to_string()));
                }
            }
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                write_line(
                    &mut write_half,
                    &error_response(
                        &Value::Null,
                        &format!("parse error: {err}"),
                        RpcErrorCode::ParseError,
                    ),
                )
                .await?;
                continue;
            }
        };

        let id = req.get("id").cloned().unwrap_or(Value::Null);
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        if method == "daemon/mux" {
            // Switch this connection to the multiplexed protocol. Whatever the client sent after
            // this line is already in `lines`, so nothing is lost in the switch.
            write_line(
                &mut write_half,
                &json!({ "id": id, "result": { "mux": true, "protocol": MUX_PROTOCOL } }),
            )
            .await?;
            return serve_mux(
                kernel,
                lines,
                write_half,
                cancel,
                active_turns,
                pending_approvals,
            )
            .await;
        }

        if method == "events/subscribe" {
            let filter = match subscription_filter(&params) {
                Ok(filter) => filter,
                Err(message) => {
                    write_line(
                        &mut write_half,
                        &error_response(&id, &message, RpcErrorCode::InvalidParams),
                    )
                    .await?;
                    continue;
                }
            };
            let (tx, mut events_rx) = mpsc::channel::<Value>(256);
            let sub_cancel = cancel.child_token();
            let sub_task = tokio::spawn(run_event_subscription(
                kernel.clone(),
                kernel.subscribe(),
                active_turns.clone(),
                filter,
                tx,
                sub_cancel.clone(),
            ));
            let outcome = async {
                write_line(
                    &mut write_half,
                    &json!({ "id": id, "result": { "subscribed": true } }),
                )
                .await?;
                loop {
                    tokio::select! {
                        () = cancel.cancelled() => break,
                        ev = events_rx.recv() => {
                            let Some(ev) = ev else { break };
                            write_line(&mut write_half, &ev).await?;
                        }
                        // The subscriber sends nothing more; a read that ends means it left.
                        line = lines.next_line() => {
                            if !matches!(line, Ok(Some(_))) {
                                break;
                            }
                        }
                    }
                }
                Ok::<(), RuntimeError>(())
            }
            .await;
            sub_cancel.cancel();
            sub_task.abort();
            return outcome;
        }

        // Run the request while watching the connection: a client that disconnects cancels
        // whatever its request started (turns, delegations, swarms, missions).
        let conn_cancel = cancel.child_token();
        let mut rpc_fut = std::pin::pin!(dispatch_rpc(
            &kernel,
            method,
            &params,
            &conn_cancel,
            &active_turns,
            &pending_approvals,
        ));
        let mut eof = false;
        let rpc_res = loop {
            tokio::select! {
                res = &mut rpc_fut => break res,
                line_res = lines.next_line(), if !eof && buffered_line.is_none() => {
                    if let Ok(Some(extra)) = line_res {
                        if !extra.trim().is_empty() {
                            buffered_line = Some(extra);
                        }
                    } else {
                        eof = true;
                        conn_cancel.cancel();
                    }
                }
            }
        };

        write_line(&mut write_half, &rpc_response(&id, rpc_res)).await?;
    }

    Ok(())
}

/// Most requests one multiplexed stream may have in flight at once.
const MAX_MUX_INFLIGHT: usize = 64;

/// Extra requests a multiplexed stream accepts for short control methods (cancel, approve, ping).
/// They have a pool of their own, so a stream full of long calls can still be cancelled.
const MAX_MUX_CONTROL_INFLIGHT: usize = 32;

fn is_control_method(method: &str) -> bool {
    matches!(
        method,
        "session/cancel" | "session/approve" | "daemon/ping" | "daemon/cancel_request"
    )
}

/// Removes a finished request's token from the connection's map.
struct RequestTokenGuard {
    tokens: Arc<Mutex<HashMap<u64, CancellationToken>>>,
    key: Option<u64>,
}

impl Drop for RequestTokenGuard {
    fn drop(&mut self) {
        if let Some(key) = self.key {
            lock(&self.tokens).remove(&key);
        }
    }
}

/// Serves one multiplexed NDJSON stream: requests run concurrently and each response carries its
/// request id, so one connection can run a turn while it also cancels, approves and streams events.
///
/// This is what `epicradle daemon --stdio` speaks, so a single SSH child can serve a whole session.
pub async fn handle_ipc_mux_stream<S>(
    kernel: Arc<dyn KernelService>,
    stream: S,
    cancel: CancellationToken,
) -> Result<(), RuntimeError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (read_half, write_half) = tokio::io::split(stream);
    serve_mux(
        kernel,
        BoundedLines::new(read_half, MAX_IPC_REQUEST_LINE_BYTES),
        write_half,
        cancel,
        Arc::new(Mutex::new(HashMap::new())),
        ApprovalRegistry::new(),
    )
    .await
}

/// The multiplexed request loop. Unix and TCP connections enter it through `daemon/mux`, with
/// the registries every connection of the daemon shares, so an approval or cancel sent on one
/// connection reaches a turn started on another.
async fn serve_mux<R, W>(
    kernel: Arc<dyn KernelService>,
    mut lines: BoundedLines<R>,
    mut write_half: W,
    cancel: CancellationToken,
    active_turns: ActiveTurns,
    pending_approvals: PendingApprovals,
) -> Result<(), RuntimeError>
where
    R: AsyncRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (out_tx, mut out_rx) = mpsc::channel::<Value>(256);
    let writer = tokio::spawn(async move {
        while let Some(value) = out_rx.recv().await {
            if write_line(&mut write_half, &value).await.is_err() {
                break;
            }
        }
    });
    let conn_cancel = cancel.child_token();
    let inflight = Arc::new(tokio::sync::Semaphore::new(MAX_MUX_INFLIGHT));
    let control_inflight = Arc::new(tokio::sync::Semaphore::new(MAX_MUX_CONTROL_INFLIGHT));
    // Each running request's own token, by request id, for `daemon/cancel_request`.
    let request_tokens: Arc<Mutex<HashMap<u64, CancellationToken>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let mut tasks = tokio::task::JoinSet::new();
    let mut subscribed = false;
    let mut result = Ok(());

    loop {
        let line = tokio::select! {
            () = conn_cancel.cancelled() => break,
            Some(_) = tasks.join_next(), if !tasks.is_empty() => continue,
            line = lines.next_line() => line,
        };
        let raw = match line {
            Ok(Some(raw)) => raw,
            Ok(None) => break,
            Err(err) => {
                let _ = out_tx
                    .send(error_response(
                        &Value::Null,
                        &format!("request rejected: {err}"),
                        RpcErrorCode::ParseError,
                    ))
                    .await;
                result = Err(RuntimeError::Transport(err.to_string()));
                break;
            }
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                let _ = out_tx
                    .send(error_response(
                        &Value::Null,
                        &format!("parse error: {err}"),
                        RpcErrorCode::ParseError,
                    ))
                    .await;
                continue;
            }
        };
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        let method = req
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        if method == "events/subscribe" {
            let reply = match subscription_filter(&params) {
                _ if subscribed => error_response(
                    &id,
                    "this connection is already subscribed",
                    RpcErrorCode::Conflict,
                ),
                Err(message) => error_response(&id, &message, RpcErrorCode::InvalidParams),
                Ok(filter) => {
                    subscribed = true;
                    let events = kernel.subscribe();
                    let _ = out_tx
                        .send(json!({ "id": id, "result": { "subscribed": true } }))
                        .await;
                    tasks.spawn(run_event_subscription(
                        kernel.clone(),
                        events,
                        active_turns.clone(),
                        filter,
                        out_tx.clone(),
                        conn_cancel.clone(),
                    ));
                    continue;
                }
            };
            let _ = out_tx.send(reply).await;
            continue;
        }

        if method == "daemon/cancel_request" {
            // Handled here, in arrival order, so it takes effect before any request the client
            // sends after it. It cancels one request and nothing else.
            let target = params.get("id").and_then(Value::as_u64);
            let token = target.and_then(|t| lock(&request_tokens).get(&t).cloned());
            let cancelled = token.is_some();
            if let Some(token) = token {
                token.cancel();
            }
            let _ = out_tx
                .send(json!({ "id": id, "result": { "cancelled": cancelled } }))
                .await;
            continue;
        }
        let pool = if is_control_method(&method) {
            &control_inflight
        } else {
            &inflight
        };
        let Ok(permit) = pool.clone().try_acquire_owned() else {
            let _ = out_tx
                .send(error_response(
                    &id,
                    "too many requests in flight on this connection",
                    RpcErrorCode::Busy,
                ))
                .await;
            continue;
        };
        let kernel = kernel.clone();
        let active_turns = active_turns.clone();
        let pending_approvals = pending_approvals.clone();
        let request_cancel = conn_cancel.child_token();
        let request_key = id.as_u64();
        if let Some(key) = request_key {
            lock(&request_tokens).insert(key, request_cancel.clone());
        }
        let request_tokens = request_tokens.clone();
        let out_tx = out_tx.clone();
        tasks.spawn(async move {
            let _permit = permit;
            let _forget = RequestTokenGuard {
                tokens: request_tokens,
                key: request_key,
            };
            let res = dispatch_rpc(
                &kernel,
                &method,
                &params,
                &request_cancel,
                &active_turns,
                &pending_approvals,
            )
            .await;
            let _ = out_tx.send(rpc_response(&id, res)).await;
        });
    }

    // The peer is gone (or we are shutting down): stop everything it started.
    conn_cancel.cancel();
    drop(out_tx);
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    if tokio::time::timeout(Duration::from_secs(2), writer)
        .await
        .is_err()
    {
        tracing::debug!("mux writer did not finish within 2s");
    }
    result
}

async fn dispatch_rpc(
    kernel: &Arc<dyn KernelService>,
    method: &str,
    params: &Value,
    cancel: &CancellationToken,
    active_turns: &ActiveTurns,
    pending_approvals: &PendingApprovals,
) -> Result<Value, String> {
    match method {
        "daemon/bootstrap" => {
            // Building the repo map walks the workspace, so it must not run on a worker thread.
            let map_kernel = kernel.clone();
            let repo_map = tokio::task::spawn_blocking(move || map_kernel.repo_map())
                .await
                .map_err(|e| format!("repo map task failed: {e}"))?;
            let payload = BootstrapPayload {
                model_name: kernel.model_name(),
                context_bundle: kernel.context_bundle(),
                harness_tree: kernel.harness_tree(),
                approval_mode: kernel.approval_mode(),
                policy_snapshot: kernel.policy_snapshot(),
                repo_map,
                mcp_snapshot: kernel.mcp_snapshot(),
                swarm_snapshot: kernel.swarm_snapshot(),
                local_capabilities: kernel.local_capabilities(),
            };
            serde_json::to_value(payload).map_err(|e| e.to_string())
        }
        "mesh/auth" => Ok(json!({ "authenticated": true })),
        // Answered at once, so a client can tell a live connection from a half-open one.
        "daemon/ping" => Ok(json!({ "pong": true })),
        // Lets a client of a stream that has no `daemon/mux` step check the protocol version.
        "daemon/hello" => Ok(json!({
            "protocol": MUX_PROTOCOL,
            "version": env!("CARGO_PKG_VERSION"),
        })),
        "session/create" => {
            let title = params
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("Remote Session")
                .to_owned();
            let s = kernel
                .create_session(title)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(s).map_err(|e| e.to_string())
        }
        "session/board" => {
            let board = kernel.session_board().await.map_err(|e| e.to_string())?;
            serde_json::to_value(board).map_err(|e| e.to_string())
        }
        "session/history" => {
            let history = kernel.chat_history().await.map_err(|err| err.to_string())?;
            serde_json::to_value(history).map_err(|err| err.to_string())
        }
        "session/list" => {
            let limit = params
                .get("limit")
                .and_then(Value::as_u64)
                .map_or(20, |v| v as usize);
            let list = kernel
                .list_sessions(limit)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(list).map_err(|e| e.to_string())
        }
        "session/search" => {
            let query = params
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let limit = params
                .get("limit")
                .and_then(Value::as_u64)
                .map_or(20, |v| v as usize);
            let hits = kernel
                .search_sessions(query, limit)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(hits).map_err(|e| e.to_string())
        }
        "session/events" => {
            let sid = parse_sid(params)?;
            let evs = match params.get("after_seq").and_then(Value::as_u64) {
                Some(after) => kernel.load_events_after(sid, after).await,
                None => kernel.load_events(sid).await,
            }
            .map_err(|e| e.to_string())?;
            serde_json::to_value(evs).map_err(|e| e.to_string())
        }
        "session/fork" => {
            let sid = parse_sid(params)?;
            let at_seq = params
                .get("at_seq")
                .and_then(Value::as_u64)
                .ok_or_else(|| "missing `at_seq`".to_owned())?;
            let forked = kernel
                .fork_session(sid, at_seq)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(forked).map_err(|e| e.to_string())
        }
        "session/prompt" => {
            let sid = parse_sid(params)?;
            let prompt = params
                .get("prompt")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `prompt`".to_owned())?
                .to_owned();
            let interactive_approvals = params
                .get("interactive_approvals")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let turn_cancel = cancel.child_token();
            let guard = ActiveTurnGuard::register(active_turns, sid, turn_cancel.clone())?;
            let turn_gen = guard.generation;
            let _approvals_guard = PendingApprovalsGuard {
                generation: turn_gen,
                pending_approvals: pending_approvals.clone(),
            };

            let (app_tx, forward_handle) = if interactive_approvals {
                let (tx, mut rx) = mpsc::channel::<ApprovalRequest>(16);
                let map = pending_approvals.clone();
                let handle = tokio::spawn(async move {
                    while let Some(req) = rx.recv().await {
                        let (call_id, reply) = pending_reply(req);
                        map.insert(call_id, (turn_gen, sid, reply));
                    }
                });
                (Some(tx), Some(handle))
            } else {
                (None, None)
            };

            let options = params
                .get("options")
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| e.to_string())?
                .unwrap_or_default();
            let reason = kernel
                .submit_turn_with_options(sid, prompt, options, turn_cancel, app_tx)
                .await
                .map_err(|e| e.to_string())?;
            if let Some(h) = forward_handle {
                h.abort();
            }
            serde_json::to_value(reason).map_err(|e| e.to_string())
        }
        "session/approve" => {
            let raw_call_id = params
                .get("call_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `call_id`".to_owned())?;
            let call_id: ToolCallId = raw_call_id
                .parse()
                .map_err(|e| format!("invalid `call_id`: {e}"))?;
            let expected_sid = params
                .get("session_id")
                .and_then(Value::as_str)
                .map(str::parse::<SessionId>)
                .transpose()
                .map_err(|e| format!("invalid `session_id`: {e}"))?;
            let decision: ApprovalDecision = serde_json::from_value(
                params
                    .get("decision")
                    .cloned()
                    .ok_or_else(|| "missing `decision`".to_owned())?,
            )
            .map_err(|e| e.to_string())?;
            // Why the user denied the call, when they said. Older clients send none.
            let reason = params.get("reason").and_then(Value::as_str);
            let answer = match (decision, reason) {
                (ApprovalDecision::Deny, Some(reason)) => ApprovalAnswer::deny_because(reason),
                _ => decision.into(),
            };
            let sender = pending_approvals
                .take_waiting(call_id, expected_sid, active_turns)
                .await;
            let resolved = match sender {
                Some(PendingReply::Approval(tx)) => tx.send_answer(answer).is_ok(),
                _ => false,
            };
            Ok(json!({ "resolved": resolved }))
        }
        "session/answer" => {
            let raw_call_id = params
                .get("call_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `call_id`".to_owned())?;
            let call_id: ToolCallId = raw_call_id
                .parse()
                .map_err(|e| format!("invalid `call_id`: {e}"))?;
            let expected_sid = params
                .get("session_id")
                .and_then(Value::as_str)
                .map(str::parse::<SessionId>)
                .transpose()
                .map_err(|e| format!("invalid `session_id`: {e}"))?;
            let reply: QuestionReply = serde_json::from_value(
                params
                    .get("reply")
                    .cloned()
                    .ok_or_else(|| "missing `reply`".to_owned())?,
            )
            .map_err(|e| e.to_string())?;
            let sender = pending_approvals
                .take_waiting(call_id, expected_sid, active_turns)
                .await;
            let resolved = match sender {
                Some(PendingReply::Question(tx)) => tx.send(reply).is_ok(),
                _ => false,
            };
            Ok(json!({ "resolved": resolved }))
        }
        "session/cancel" => {
            let sid = parse_sid(params)?;
            let token = lock(active_turns).get(&sid).map(|(_, tok)| tok.clone());
            pending_approvals.remove_session(sid);
            let cancelled = if let Some(tok) = token {
                tok.cancel();
                true
            } else {
                false
            };
            Ok(json!({ "cancelled": cancelled }))
        }
        "session/reflect" => {
            let sid = parse_sid(params)?;
            let lessons = kernel
                .reflect_session(sid)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(lessons).map_err(|e| e.to_string())
        }
        "session/telemetry" => {
            let sid = parse_sid(params)?;
            kernel
                .export_telemetry(sid)
                .await
                .map_err(|e| e.to_string())
        }
        "session/rewind" => {
            let sid = parse_sid(params)?;
            let rewound = match params.get("path").and_then(Value::as_str) {
                Some(path) => kernel.rewind_file(sid, path.to_owned()).await,
                None => kernel.rewind_last_snapshot(sid).await,
            }
            .map_err(|e| e.to_string())?;
            serde_json::to_value(rewound).map_err(|e| e.to_string())
        }
        "session/voice" => {
            let sid = parse_sid(params)?;
            let task = serde_json::from_value(params["task"].clone()).map_err(|e| e.to_string())?;
            let text = params["text"].as_str().ok_or("missing text")?;
            Ok(json!(kernel.voice_text(sid, task, text.to_owned()).await))
        }
        "session/compact" => {
            let sid = parse_sid(params)?;
            let report = kernel
                .compact_session(sid)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(report).map_err(|e| e.to_string())
        }
        "checkpoints/list" => {
            let sid = parse_sid(params)?;
            let list = kernel
                .list_checkpoints(sid)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(list).map_err(|e| e.to_string())
        }
        "checkpoints/capture" => {
            let sid = parse_sid(params)?;
            let label = params
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or("manual")
                .to_owned();
            let cp = kernel
                .capture_session_checkpoint(sid, label)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(cp).map_err(|e| e.to_string())
        }
        "checkpoints/preview" => {
            let sid = parse_sid(params)?;
            let at_seq = params
                .get("at_seq")
                .and_then(Value::as_u64)
                .ok_or_else(|| "missing `at_seq`".to_owned())?;
            let preview = kernel
                .preview_rewind_to_seq(sid, at_seq)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(preview).map_err(|e| e.to_string())
        }
        "checkpoints/rewind" => {
            let sid = parse_sid(params)?;
            let at_seq = params
                .get("at_seq")
                .and_then(Value::as_u64)
                .ok_or_else(|| "missing `at_seq`".to_owned())?;
            let restore_code = params
                .get("restore_code")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let report = kernel
                .rewind_to_seq(sid, at_seq, restore_code)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(report).map_err(|e| e.to_string())
        }
        "checkpoints/restore" => {
            let sid = parse_sid(params)?;
            let checkpoint_id = params
                .get("checkpoint_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `checkpoint_id`".to_owned())?
                .to_owned();
            let report = kernel
                .restore_checkpoint(sid, checkpoint_id)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(report).map_err(|e| e.to_string())
        }
        "session/meter" => {
            let sid = parse_sid(params)?;
            let meter = kernel.session_meter(sid).await.map_err(|e| e.to_string())?;
            serde_json::to_value(meter).map_err(|e| e.to_string())
        }
        "session/budget" => {
            let sid = parse_sid(params)?;
            let limits: epicradle_types::BudgetLimits =
                serde_json::from_value(params.get("limits").cloned().unwrap_or(Value::Null))
                    .map_err(|e| format!("invalid `limits`: {e}"))?;
            let saved = kernel
                .set_session_budget(sid, limits)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(saved).map_err(|e| e.to_string())
        }
        "session/declassify" => {
            let sid = parse_sid(params)?;
            let scope = params
                .get("scope")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `scope`".to_owned())?
                .to_owned();
            let justification = params
                .get("justification")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let granted_by = params
                .get("granted_by")
                .and_then(Value::as_str)
                .unwrap_or("operator")
                .to_owned();
            kernel
                .grant_declassification(sid, scope, justification, granted_by)
                .await
                .map_err(|e| e.to_string())?;
            Ok(json!({ "ok": true }))
        }
        "session/delegate" => {
            let sid = parse_sid(params)?;
            let agent_name = params
                .get("agent_name")
                .and_then(Value::as_str)
                .unwrap_or("default")
                .to_owned();
            let task = params
                .get("task")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `task`".to_owned())?
                .to_owned();
            let turn_cancel = cancel.child_token();
            let _guard = ActiveTurnGuard::register(active_turns, sid, turn_cancel.clone())?;
            let res = kernel
                .delegate_subagent(sid, agent_name, task, turn_cancel)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(res).map_err(|e| e.to_string())
        }
        "harness/evolve" => {
            let objective = params
                .get("objective")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let mode: EvolutionMode = params
                .get("mode")
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| e.to_string())?
                .unwrap_or_default();
            let apply = params
                .get("apply")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let report = kernel
                .evolve_harness_with_mode(objective, mode, apply)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(report).map_err(|e| e.to_string())
        }
        "harness/eval" => serde_json::to_value(kernel.run_eval()).map_err(|e| e.to_string()),
        "policy/snapshot" => {
            serde_json::to_value(kernel.policy_snapshot()).map_err(|e| e.to_string())
        }
        "policy/set_approval" => {
            let mode: ApprovalMode = serde_json::from_value(
                params
                    .get("mode")
                    .cloned()
                    .ok_or_else(|| "missing `mode`".to_owned())?,
            )
            .map_err(|e| e.to_string())?;
            kernel.set_approval_mode(mode);
            Ok(json!({ "ok": true }))
        }
        "policy/grants" => {
            let sid = parse_sid(params)?;
            let grants = kernel
                .approval_grants(sid)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(grants).map_err(|e| e.to_string())
        }
        "policy/revoke_grant" => {
            let sid = parse_sid(params)?;
            let grant: crate::kernel::ApprovalGrant =
                serde_json::from_value(params.get("grant").cloned().unwrap_or(Value::Null))
                    .map_err(|e| format!("invalid `grant`: {e}"))?;
            let removed = kernel
                .revoke_approval_grant(sid, grant)
                .await
                .map_err(|e| e.to_string())?;
            Ok(json!({ "removed": removed }))
        }
        "policy/grant" => {
            let sid = parse_sid(params)?;
            let grant: crate::kernel::ApprovalGrant =
                serde_json::from_value(params.get("grant").cloned().unwrap_or(Value::Null))
                    .map_err(|e| format!("invalid `grant`: {e}"))?;
            let recorded = kernel
                .grant_approval(sid, grant)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(recorded).map_err(|e| e.to_string())
        }
        "session/taint" => {
            let sid = parse_sid(params)?;
            let origin = params
                .get("origin")
                .and_then(Value::as_str)
                .unwrap_or("an external client")
                .to_owned();
            kernel
                .taint_session(sid, origin)
                .await
                .map_err(|e| e.to_string())?;
            Ok(json!({ "ok": true }))
        }
        "session/queue_message" => {
            let sid = parse_sid(params)?;
            let text = params
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `text`".to_owned())?;
            let id = kernel
                .queue_user_message(sid, text.to_owned())
                .await
                .map_err(|e| e.to_string())?;
            Ok(json!({ "id": id }))
        }
        "session/team" => {
            let sid = parse_sid(params)?;
            serde_json::to_value(kernel.team_snapshot(sid).await).map_err(|e| e.to_string())
        }
        "session/cancel_workers" => {
            let sid = parse_sid(params)?;
            let stopped = kernel.cancel_session_workers(sid).await;
            Ok(json!({ "stopped": stopped }))
        }
        "session/write_handoff" => {
            let sid = parse_sid(params)?;
            let path = kernel.write_handoff(sid).await.map_err(|e| e.to_string())?;
            Ok(json!({ "path": path }))
        }
        "session/restore_handoff" => {
            let sid = parse_sid(params)?;
            let pick = params
                .get("pick")
                .and_then(Value::as_u64)
                .and_then(|n| usize::try_from(n).ok());
            let prompt = kernel
                .restore_handoff(sid, pick)
                .await
                .map_err(|e| e.to_string())?;
            Ok(json!({ "prompt": prompt }))
        }
        "session/list_handoffs" => {
            let sid = parse_sid(params)?;
            let text = kernel.list_handoffs(sid).await.map_err(|e| e.to_string())?;
            Ok(json!({ "text": text }))
        }
        "session/unqueue_message" => {
            let sid = parse_sid(params)?;
            let id = params
                .get("id")
                .and_then(Value::as_u64)
                .ok_or_else(|| "missing `id`".to_owned())?;
            let removed = kernel
                .unqueue_user_message(sid, id)
                .await
                .map_err(|e| e.to_string())?;
            Ok(json!({ "removed": removed }))
        }
        "policy/set_trust" => {
            let trusted = params
                .get("trusted")
                .and_then(Value::as_bool)
                .ok_or_else(|| "missing `trusted`".to_owned())?;
            kernel
                .update_workspace_trust(trusted)
                .await
                .map_err(|e| e.to_string())?;
            Ok(
                json!({ "ok": true, "policy": kernel.policy_snapshot(), "mcp": kernel.mcp_snapshot() }),
            )
        }
        "codeintel/refresh_map" => {
            let map_kernel = kernel.clone();
            let map = tokio::task::spawn_blocking(move || map_kernel.refresh_repo_map())
                .await
                .map_err(|e| format!("repo map task failed: {e}"))?;
            serde_json::to_value(map).map_err(|e| e.to_string())
        }
        "codeintel/diagnostics" => {
            let diags = kernel.run_diagnostics().await;
            serde_json::to_value(diags).map_err(|e| e.to_string())
        }
        "mcp/snapshot" => serde_json::to_value(kernel.mcp_snapshot()).map_err(|e| e.to_string()),
        "swarm/snapshot" => {
            serde_json::to_value(kernel.swarm_snapshot()).map_err(|e| e.to_string())
        }
        "swarm/plan" => {
            let sid = parse_sid(params)?;
            let goal = params
                .get("goal")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `goal`".to_owned())?
                .to_owned();
            let dag = kernel
                .plan_swarm(sid, goal)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(dag).map_err(|e| e.to_string())
        }
        "swarm/run" => {
            let sid = parse_sid(params)?;
            let dag: SpecDag = serde_json::from_value(
                params
                    .get("dag")
                    .cloned()
                    .ok_or_else(|| "missing `dag`".to_owned())?,
            )
            .map_err(|e| e.to_string())?;
            let max_concurrency = params
                .get("max_concurrency")
                .and_then(Value::as_u64)
                .map_or(2, |v| v as usize);
            let isolated = params
                .get("isolated")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let turn_cancel = cancel.child_token();
            let _guard = ActiveTurnGuard::register(active_turns, sid, turn_cancel.clone())?;
            let done = kernel
                .run_swarm_dag_isolated(sid, dag, max_concurrency, isolated, turn_cancel)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(done).map_err(|e| e.to_string())
        }
        "console/shell" => {
            let command = params
                .get("command")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `command`".to_owned())?
                .to_owned();
            let out = kernel
                .run_console_shell(command)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(out).map_err(|e| e.to_string())
        }
        "crewmate/register" => {
            let spec: CrewmateSpec = serde_json::from_value(
                params
                    .get("spec")
                    .cloned()
                    .ok_or_else(|| "missing `spec`".to_owned())?,
            )
            .map_err(|e| e.to_string())?;
            let rec = kernel
                .register_crewmate(spec)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(rec).map_err(|e| e.to_string())
        }
        "crewmate/list" => {
            let status: Option<CrewmateStatus> = params
                .get("status")
                .filter(|v| !v.is_null())
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| e.to_string())?;
            let list = kernel
                .list_crewmates(status)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(list).map_err(|e| e.to_string())
        }
        "crewmate/get" => {
            let slug_or_id = params
                .get("slug_or_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `slug_or_id`".to_owned())?
                .to_owned();
            let rec = kernel
                .get_crewmate(slug_or_id)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(rec).map_err(|e| e.to_string())
        }
        "crewmate/status" => {
            let id: CrewmateId = params
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `id`".to_owned())?
                .parse()
                .map_err(|e| format!("invalid `id`: {e}"))?;
            let status: CrewmateStatus = serde_json::from_value(
                params
                    .get("status")
                    .cloned()
                    .ok_or_else(|| "missing `status`".to_owned())?,
            )
            .map_err(|e| e.to_string())?;
            let rec = kernel
                .set_crewmate_status(id, status)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(rec).map_err(|e| e.to_string())
        }
        "memory/record" => {
            let sid = parse_sid(params)?;
            let crewmate_id: Option<CrewmateId> = params
                .get("crewmate_id")
                .and_then(Value::as_str)
                .map(str::parse)
                .transpose()
                .map_err(|e| format!("invalid `crewmate_id`: {e}"))?;
            let key = params
                .get("key")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `key`".to_owned())?
                .to_owned();
            let content = params
                .get("content")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `content`".to_owned())?
                .to_owned();
            let tier: MemoryTier = serde_json::from_value(
                params
                    .get("tier")
                    .cloned()
                    .ok_or_else(|| "missing `tier`".to_owned())?,
            )
            .map_err(|e| e.to_string())?;
            let linked_paths: Vec<String> = params
                .get("linked_paths")
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| e.to_string())?
                .unwrap_or_default();
            let human_approved = params
                .get("human_approved")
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
                .map_err(|e| e.to_string())?;
            serde_json::to_value(fact).map_err(|e| e.to_string())
        }
        "memory/list" => {
            let crewmate_id: Option<CrewmateId> = params
                .get("crewmate_id")
                .and_then(Value::as_str)
                .map(str::parse)
                .transpose()
                .map_err(|e| format!("invalid `crewmate_id`: {e}"))?;
            let status: Option<MemoryFactStatus> = params
                .get("status")
                .filter(|v| !v.is_null())
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| e.to_string())?;
            let check_staleness = params
                .get("check_staleness")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let list = kernel
                .list_memory_facts(crewmate_id, status, check_staleness)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(list).map_err(|e| e.to_string())
        }
        "memory/promote" => {
            let fact_id: MemoryFactId = params
                .get("fact_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `fact_id`".to_owned())?
                .parse()
                .map_err(|e| format!("invalid `fact_id`: {e}"))?;
            let target_tier: MemoryTier = serde_json::from_value(
                params
                    .get("target_tier")
                    .cloned()
                    .ok_or_else(|| "missing `target_tier`".to_owned())?,
            )
            .map_err(|e| e.to_string())?;
            let approved_by = params
                .get("approved_by")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `approved_by`".to_owned())?
                .to_owned();
            let fact = kernel
                .promote_memory_fact(fact_id, target_tier, approved_by)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(fact).map_err(|e| e.to_string())
        }
        "artifact/publish" => {
            let sid = parse_sid(params)?;
            let slug = params
                .get("slug")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `slug`".to_owned())?
                .to_owned();
            let title = params
                .get("title")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `title`".to_owned())?
                .to_owned();
            let kind: ArtifactKind = serde_json::from_value(
                params
                    .get("kind")
                    .cloned()
                    .ok_or_else(|| "missing `kind`".to_owned())?,
            )
            .map_err(|e| e.to_string())?;
            let media_type = params
                .get("media_type")
                .and_then(Value::as_str)
                .unwrap_or("text/plain")
                .to_owned();
            let content_hex = params
                .get("content_hex")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `content_hex`".to_owned())?;
            let content = decode_hex(content_hex)?;
            let crewmate_id: Option<CrewmateId> = params
                .get("crewmate_id")
                .and_then(Value::as_str)
                .map(str::parse)
                .transpose()
                .map_err(|e| format!("invalid `crewmate_id`: {e}"))?;
            let rec = kernel
                .publish_artifact(sid, slug, title, kind, media_type, content, crewmate_id)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(rec).map_err(|e| e.to_string())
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
                .map_err(|e| e.to_string())?;
            serde_json::to_value(list).map_err(|e| e.to_string())
        }
        "artifact/read" => {
            let id_or_slug = params
                .get("id_or_slug")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `id_or_slug`".to_owned())?
                .to_owned();
            let (rec, bytes) = kernel
                .read_artifact(id_or_slug)
                .await
                .map_err(|e| e.to_string())?;
            Ok(json!({
                "record": rec,
                "content_hex": encode_hex(&bytes),
            }))
        }
        "card/create" => {
            let sid = parse_sid(params)?;
            let crewmate_id: Option<CrewmateId> = params
                .get("crewmate_id")
                .and_then(Value::as_str)
                .map(str::parse)
                .transpose()
                .map_err(|e| format!("invalid `crewmate_id`: {e}"))?;
            let kind: ActionCardKind = serde_json::from_value(
                params
                    .get("kind")
                    .cloned()
                    .ok_or_else(|| "missing `kind`".to_owned())?,
            )
            .map_err(|e| e.to_string())?;
            let attention: AttentionLevel = serde_json::from_value(
                params
                    .get("attention")
                    .cloned()
                    .ok_or_else(|| "missing `attention`".to_owned())?,
            )
            .map_err(|e| e.to_string())?;
            let title = params
                .get("title")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `title`".to_owned())?
                .to_owned();
            let summary = params
                .get("summary")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `summary`".to_owned())?
                .to_owned();
            let payload_json = params
                .get("payload_json")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let options: Vec<CardActionOption> = params
                .get("options")
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| e.to_string())?
                .unwrap_or_default();
            let card = kernel
                .create_action_card(
                    sid,
                    crewmate_id,
                    kind,
                    attention,
                    title,
                    summary,
                    payload_json,
                    options,
                )
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(card).map_err(|e| e.to_string())
        }
        "card/list" => {
            let status: Option<ActionCardStatus> = params
                .get("status")
                .filter(|v| !v.is_null())
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| e.to_string())?;
            let limit = params
                .get("limit")
                .and_then(Value::as_u64)
                .map_or(50, |v| v as usize);
            let list = kernel
                .list_action_cards(status, limit)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(list).map_err(|e| e.to_string())
        }
        "card/resolve" => {
            let card_id: CardId = params
                .get("card_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `card_id`".to_owned())?
                .parse()
                .map_err(|e| format!("invalid `card_id`: {e}"))?;
            let choice = params
                .get("choice")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `choice`".to_owned())?
                .to_owned();
            let resolved_by = params
                .get("resolved_by")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `resolved_by`".to_owned())?
                .to_owned();
            let note = params
                .get("note")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let card = kernel
                .resolve_action_card(card_id, choice, resolved_by, note)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(card).map_err(|e| e.to_string())
        }
        "mission/create" => {
            let slug = params
                .get("slug")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `slug`".to_owned())?
                .to_owned();
            let title = params
                .get("title")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `title`".to_owned())?
                .to_owned();
            let goal = params
                .get("goal")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `goal`".to_owned())?
                .to_owned();
            let dag: SpecDag = serde_json::from_value(
                params
                    .get("dag")
                    .cloned()
                    .ok_or_else(|| "missing `dag`".to_owned())?,
            )
            .map_err(|e| e.to_string())?;
            let crewmate_id: Option<CrewmateId> = params
                .get("crewmate_id")
                .and_then(Value::as_str)
                .map(str::parse)
                .transpose()
                .map_err(|e| format!("invalid `crewmate_id`: {e}"))?;
            let config: MissionConfig = params
                .get("config")
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| e.to_string())?
                .unwrap_or_default();
            let rec = kernel
                .create_mission(slug, title, goal, dag, crewmate_id, config)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(rec).map_err(|e| e.to_string())
        }
        "mission/get" => {
            let slug_or_id = params
                .get("slug_or_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `slug_or_id`".to_owned())?
                .to_owned();
            let rec = kernel
                .get_mission(slug_or_id)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(rec).map_err(|e| e.to_string())
        }
        "mission/list" => {
            let status: Option<MissionStatus> = params
                .get("status")
                .filter(|v| !v.is_null())
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| e.to_string())?;
            let limit = params
                .get("limit")
                .and_then(Value::as_u64)
                .map_or(50, |v| v as usize);
            let list = kernel
                .list_missions(status, limit)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(list).map_err(|e| e.to_string())
        }
        "mission/edit" => {
            let (id, expected, change) =
                serde_json::from_value(params.clone()).map_err(|e| e.to_string())?;
            kernel
                .edit_mission(id, expected, change)
                .await
                .map_err(|e| e.to_string())?;
            Ok(Value::Null)
        }
        "session/stop_worker" => {
            let (parent, worker) =
                serde_json::from_value(params.clone()).map_err(|e| e.to_string())?;
            kernel
                .stop_worker(parent, worker)
                .await
                .map(Value::Bool)
                .map_err(|e| e.to_string())
        }
        "mission/run" => {
            let slug_or_id = params
                .get("slug_or_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `slug_or_id`".to_owned())?
                .to_owned();
            let rec = kernel
                .run_mission(slug_or_id, cancel.child_token())
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(rec).map_err(|e| e.to_string())
        }
        "schedule/register" => {
            let spec: ScheduleSpec = serde_json::from_value(
                params
                    .get("spec")
                    .cloned()
                    .ok_or_else(|| "missing `spec`".to_owned())?,
            )
            .map_err(|e| e.to_string())?;
            let webhook_secret = params
                .get("webhook_secret")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let rec = kernel
                .register_schedule(spec, webhook_secret)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(rec).map_err(|e| e.to_string())
        }
        "schedule/list" => {
            let status: Option<ScheduleStatus> = params
                .get("status")
                .filter(|v| !v.is_null())
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| e.to_string())?;
            let list = kernel
                .list_schedules(status)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(list).map_err(|e| e.to_string())
        }
        "schedule/status" => {
            let slug_or_id = params
                .get("slug_or_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `slug_or_id`".to_owned())?
                .to_owned();
            let status: ScheduleStatus = serde_json::from_value(
                params
                    .get("status")
                    .cloned()
                    .ok_or_else(|| "missing `status`".to_owned())?,
            )
            .map_err(|e| e.to_string())?;
            let rec = kernel
                .set_schedule_status(slug_or_id, status)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(rec).map_err(|e| e.to_string())
        }
        "schedule/tick" => {
            let slug_or_id = params
                .get("slug_or_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `slug_or_id`".to_owned())?
                .to_owned();
            let force = params
                .get("force")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let run = kernel
                .evaluate_schedule_tick(slug_or_id, force, cancel.child_token())
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(run).map_err(|e| e.to_string())
        }
        "schedule/webhook" => {
            let slug_or_id = params
                .get("slug_or_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `slug_or_id`".to_owned())?
                .to_owned();
            let payload_hex = params
                .get("payload_hex")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `payload_hex`".to_owned())?;
            let payload = decode_hex(payload_hex)?;
            let signature_header = params
                .get("signature_header")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let idempotency_key = params
                .get("idempotency_key")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `idempotency_key`".to_owned())?
                .to_owned();
            let run = kernel
                .dispatch_webhook(
                    slug_or_id,
                    payload,
                    signature_header,
                    idempotency_key,
                    cancel.child_token(),
                )
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(run).map_err(|e| e.to_string())
        }
        "schedule/runs" => {
            let slug_or_id = params
                .get("slug_or_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `slug_or_id`".to_owned())?
                .to_owned();
            let limit = params
                .get("limit")
                .and_then(Value::as_u64)
                .map_or(30, |v| v as usize);
            let runs = kernel
                .list_trigger_runs(slug_or_id, limit)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(runs).map_err(|e| e.to_string())
        }
        "mesh/node/register" => {
            let spec: MeshNodeSpec = serde_json::from_value(
                params
                    .get("spec")
                    .cloned()
                    .ok_or_else(|| "missing `spec`".to_owned())?,
            )
            .map_err(|e| e.to_string())?;
            let auth_token = params
                .get("auth_token")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let rec = kernel
                .register_mesh_node(spec, auth_token)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(rec).map_err(|e| e.to_string())
        }
        "mesh/node/list" => {
            let status: Option<NodeStatus> = params
                .get("status")
                .filter(|v| !v.is_null())
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| e.to_string())?;
            let list = kernel
                .list_mesh_nodes(status)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(list).map_err(|e| e.to_string())
        }
        "mesh/node/status" => {
            let slug_or_id = params
                .get("slug_or_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `slug_or_id`".to_owned())?
                .to_owned();
            let status: NodeStatus = serde_json::from_value(
                params
                    .get("status")
                    .cloned()
                    .ok_or_else(|| "missing `status`".to_owned())?,
            )
            .map_err(|e| e.to_string())?;
            let rec = kernel
                .set_mesh_node_status(slug_or_id, status)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(rec).map_err(|e| e.to_string())
        }
        "mesh/principal/register" => {
            let principal: SharedCrewPrincipal = serde_json::from_value(
                params
                    .get("principal")
                    .cloned()
                    .ok_or_else(|| "missing `principal`".to_owned())?,
            )
            .map_err(|e| e.to_string())?;
            let rec = kernel
                .register_shared_principal(principal)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(rec).map_err(|e| e.to_string())
        }
        "mesh/principal/list" => {
            let list = kernel
                .list_shared_principals()
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(list).map_err(|e| e.to_string())
        }
        "cas/missing" => {
            let hashes: Vec<BlobHash> = serde_json::from_value(
                params
                    .get("hashes")
                    .cloned()
                    .ok_or_else(|| "missing `hashes`".to_owned())?,
            )
            .map_err(|e| e.to_string())?;
            let missing = kernel
                .cas_missing_hashes(hashes)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(missing).map_err(|e| e.to_string())
        }
        "cas/get" => {
            let hash: BlobHash = params
                .get("hash")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `hash`".to_owned())?
                .parse()
                .map_err(|e: epicradle_types::ids::IdParseError| e.to_string())?;
            let bytes = kernel.cas_get_blob(hash).await.map_err(|e| e.to_string())?;
            Ok(json!({ "bytes_hex": bytes.map(|b| encode_hex(&b)) }))
        }
        "cas/put" => {
            let bytes_hex = params
                .get("bytes_hex")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `bytes_hex`".to_owned())?;
            let bytes = decode_hex(bytes_hex)?;
            let hash = kernel
                .cas_put_blob(bytes)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(hash).map_err(|e| e.to_string())
        }
        "channel/bridge/register" => {
            let spec: ChannelBridgeSpec = serde_json::from_value(
                params
                    .get("spec")
                    .cloned()
                    .ok_or_else(|| "missing `spec`".to_owned())?,
            )
            .map_err(|e| e.to_string())?;
            let signing_secret = params
                .get("signing_secret")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let rec = kernel
                .register_channel_bridge(spec, signing_secret)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(rec).map_err(|e| e.to_string())
        }
        "channel/bridge/list" => {
            let list = kernel
                .list_channel_bridges()
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(list).map_err(|e| e.to_string())
        }
        "channel/binding/add" => {
            let binding: ChannelBinding = serde_json::from_value(
                params
                    .get("binding")
                    .cloned()
                    .ok_or_else(|| "missing `binding`".to_owned())?,
            )
            .map_err(|e| e.to_string())?;
            let rec = kernel
                .bind_channel_principal(binding)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(rec).map_err(|e| e.to_string())
        }
        "channel/binding/list" => {
            let kind: Option<ChannelKind> = params
                .get("kind")
                .filter(|v| !v.is_null())
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| e.to_string())?;
            let list = kernel
                .list_channel_bindings(kind)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(list).map_err(|e| e.to_string())
        }
        "channel/callback" => {
            let bridge_slug = params
                .get("bridge_slug")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `bridge_slug`".to_owned())?
                .to_owned();
            let external_user_id = params
                .get("external_user_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `external_user_id`".to_owned())?
                .to_owned();
            let card_id: CardId = params
                .get("card_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `card_id`".to_owned())?
                .parse()
                .map_err(|e| format!("invalid `card_id`: {e}"))?;
            let choice = params
                .get("choice")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `choice`".to_owned())?
                .to_owned();
            let raw_payload = decode_hex(
                params
                    .get("payload_hex")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing `payload_hex`".to_owned())?,
            )?;
            let signature_header = params
                .get("signature_header")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `signature_header`".to_owned())?
                .to_owned();
            let timestamp_header = params
                .get("timestamp_header")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let note = params
                .get("note")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let card = kernel
                .process_channel_callback(
                    bridge_slug,
                    external_user_id,
                    card_id,
                    choice,
                    raw_payload,
                    signature_header,
                    timestamp_header,
                    note,
                )
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(card).map_err(|e| e.to_string())
        }
        "deploy/propose" => {
            let artifact_id: ArtifactId = params
                .get("artifact_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing `artifact_id`".to_owned())?
                .parse()
                .map_err(|e| format!("invalid `artifact_id`: {e}"))?;
            let target: DeployTargetKind = serde_json::from_value(
                params
                    .get("target")
                    .cloned()
                    .ok_or_else(|| "missing `target`".to_owned())?,
            )
            .map_err(|e| e.to_string())?;
            let ttl_seconds = params
                .get("ttl_seconds")
                .and_then(Value::as_u64)
                .unwrap_or(3600);
            let estimated_monthly_cents = params
                .get("estimated_monthly_cents")
                .and_then(Value::as_u64);
            let max_deploy_cents = params
                .get("max_deploy_cents")
                .and_then(Value::as_u64)
                .unwrap_or(1000);
            let (rec, card) = kernel
                .propose_deployment(
                    artifact_id,
                    target,
                    ttl_seconds,
                    estimated_monthly_cents,
                    max_deploy_cents,
                )
                .await
                .map_err(|e| e.to_string())?;
            Ok(json!({ "deployment": rec, "card": card }))
        }
        "deploy/list" => {
            let status: Option<DeploymentStatus> = params
                .get("status")
                .filter(|v| !v.is_null())
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| e.to_string())?;
            let list = kernel
                .list_deployments(status)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(list).map_err(|e| e.to_string())
        }
        "deploy/reap" => {
            let reaped = kernel
                .reap_expired_deployments()
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_value(reaped).map_err(|e| e.to_string())
        }
        other => Err(format!("unknown daemon method `{other}`")),
    }
}

fn parse_sid(params: &Value) -> Result<SessionId, String> {
    params
        .get("session_id")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing `session_id`".to_owned())?
        .parse::<SessionId>()
        .map_err(|e| format!("invalid `session_id`: {e}"))
}

async fn write_line<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    value: &Value,
) -> Result<(), RuntimeError> {
    let mut bytes =
        serde_json::to_vec(value).map_err(|e| RuntimeError::Transport(e.to_string()))?;
    bytes.push(b'\n');
    writer
        .write_all(&bytes)
        .await
        .map_err(|e| RuntimeError::Transport(e.to_string()))?;
    writer
        .flush()
        .await
        .map_err(|e| RuntimeError::Transport(e.to_string()))?;
    Ok(())
}

/// Where a remote client delivers the events it reads from the daemon.
///
/// `all` carries every event, including streaming deltas, on a small lossy channel. `durable`
/// carries only persisted events (`seq > 0`) on a larger channel, like the local kernel's.
#[derive(Clone)]
struct EventSinks {
    all: broadcast::Sender<EventEnvelope>,
    durable: broadcast::Sender<EventEnvelope>,
}

impl EventSinks {
    fn new() -> Self {
        Self {
            all: broadcast::channel(512).0,
            durable: broadcast::channel(crate::kernel::DURABLE_EVENT_BUFFER).0,
        }
    }

    fn send(&self, env: EventEnvelope) {
        if env.seq > 0 {
            let _ = self.durable.send(env.clone());
        }
        let _ = self.all.send(env);
    }
}

/// Any bidirectional byte stream a client can speak the daemon protocol over.
trait IpcStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> IpcStream for T {}
type BoxedStream = Box<dyn IpcStream>;
type StreamFuture = Pin<Box<dyn Future<Output = Result<BoxedStream, RuntimeError>> + Send>>;
type StreamConnector = Arc<dyn Fn() -> StreamFuture + Send + Sync>;

/// How long a client waits for the answer to a short request. Long-running requests (turns,
/// swarms, missions, evolution) are not limited here; their callers cancel them.
const SHORT_RPC_TIMEOUT: Duration = Duration::from_secs(120);

fn response_timeout(method: &str) -> Option<Duration> {
    matches!(
        method,
        "daemon/bootstrap"
            | "events/subscribe"
            | "policy/snapshot"
            | "policy/set_approval"
            | "policy/set_trust"
            | "policy/grants"
            | "policy/revoke_grant"
            | "policy/grant"
            | "session/create"
            | "session/board"
            | "session/history"
            | "session/list"
            | "session/search"
            | "session/cancel"
            | "session/cancel_workers"
            | "session/team"
            | "session/approve"
            | "session/meter"
            | "session/budget"
            | "mcp/snapshot"
            | "swarm/snapshot"
            | "checkpoints/list"
    )
    .then_some(SHORT_RPC_TIMEOUT)
}

/// How long a client waits between a lost event stream and the next reconnect attempt, at most.
const MAX_RECONNECT_BACKOFF: Duration = Duration::from_secs(10);

fn lost_connection(what: &str) -> RuntimeError {
    RuntimeError::Transport(format!("connection to the daemon was lost ({what})"))
}

/// Turns a daemon response line into the result or the typed error it carries.
fn parse_rpc_response(resp: &Value) -> Result<Value, RuntimeError> {
    if let Some(err) = resp.get("error").and_then(Value::as_str) {
        let code = resp
            .get("error_code")
            .and_then(Value::as_str)
            .and_then(RpcErrorCode::parse);
        return Err(RpcErrorCode::into_runtime_error(code, err));
    }
    Ok(resp.get("result").cloned().unwrap_or(Value::Null))
}

/// Pending replies of one multiplexed connection, keyed by request id.
type PendingReplies = Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>;

/// One live multiplexed connection: a writer task, a reader task and the replies they route.
struct MuxSession {
    out: mpsc::Sender<Value>,
    pending: PendingReplies,
    /// Cancelled when the connection ends for any reason.
    dead: CancellationToken,
    tasks: Vec<tokio::task::AbortHandle>,
}

impl Drop for MuxSession {
    fn drop(&mut self) {
        self.dead.cancel();
        for task in &self.tasks {
            task.abort();
        }
    }
}

struct PendingReplyGuard {
    pending: PendingReplies,
    id: u64,
}

impl Drop for PendingReplyGuard {
    fn drop(&mut self) {
        lock(&self.pending).remove(&self.id);
    }
}

/// How a client checks that a quiet connection is still alive. TCP keepalive covers the OS level;
/// this covers a peer that holds the socket open but no longer answers.
#[derive(Clone, Copy)]
struct Heartbeat {
    /// How long the connection may be silent before the client pings.
    idle: Duration,
    /// How long the ping may go unanswered before the connection counts as dead.
    timeout: Duration,
}

impl Heartbeat {
    const DEFAULT: Self = Self {
        idle: Duration::from_secs(20),
        timeout: Duration::from_secs(20),
    };
}

/// Request ids from here up are the client's own pings, apart from the ids callers use.
const HEARTBEAT_ID_BASE: u64 = 1 << 62;

impl MuxSession {
    fn start(stream: BoxedStream, events_tx: EventSinks) -> Self {
        Self::start_with_heartbeat(stream, events_tx, Heartbeat::DEFAULT)
    }

    fn start_with_heartbeat(
        stream: BoxedStream,
        events_tx: EventSinks,
        heartbeat: Heartbeat,
    ) -> Self {
        let (read_half, mut write_half) = tokio::io::split(stream);
        let (out, mut out_rx) = mpsc::channel::<Value>(64);
        let pending: PendingReplies = Arc::new(Mutex::new(HashMap::new()));
        let dead = CancellationToken::new();

        let writer_dead = dead.clone();
        let writer = tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = writer_dead.cancelled() => break,
                    next = out_rx.recv() => {
                        let Some(value) = next else { break };
                        if write_line(&mut write_half, &value).await.is_err() {
                            break;
                        }
                    }
                }
            }
            writer_dead.cancel();
        });

        let born = tokio::time::Instant::now();
        let last_rx = Arc::new(AtomicU64::new(0));

        let reader_dead = dead.clone();
        let reader_pending = pending.clone();
        let reader_last_rx = last_rx.clone();
        let reader = tokio::spawn(async move {
            let mut lines = BoundedLines::new(read_half, MAX_IPC_RESPONSE_LINE_BYTES);
            loop {
                let line = tokio::select! {
                    () = reader_dead.cancelled() => break,
                    line = lines.next_line() => line,
                };
                let Ok(Some(raw)) = line else { break };
                reader_last_rx.store(
                    u64::try_from(born.elapsed().as_millis()).unwrap_or(u64::MAX),
                    Ordering::Relaxed,
                );
                let Ok(value) = serde_json::from_str::<Value>(&raw) else {
                    continue;
                };
                if let Some(ev) = value.get("event") {
                    if let Ok(env) = serde_json::from_value::<EventEnvelope>(ev.clone()) {
                        events_tx.send(env);
                    }
                } else if value.get("id").is_some_and(Value::is_null)
                    && value.get("error").is_some()
                {
                    // The daemon could not read a request, so it cannot say which one. The
                    // caller would wait for a reply that never comes: end the connection so
                    // every waiter fails fast and the next call reconnects.
                    tracing::warn!("daemon sent an error without a request id: {value}");
                    break;
                } else if let Some(id) = value.get("id").and_then(Value::as_u64) {
                    let waiter = lock(&reader_pending).remove(&id);
                    if let Some(waiter) = waiter {
                        let _ = waiter.send(value);
                    }
                }
            }
            reader_dead.cancel();
            // Wake every caller still waiting: their replies are never coming.
            lock(&reader_pending).clear();
        });

        let beat_out = out.clone();
        let beat_pending = pending.clone();
        let beat_dead = dead.clone();
        let beat = tokio::spawn(async move {
            let mut next_ping = HEARTBEAT_ID_BASE;
            loop {
                tokio::select! {
                    () = beat_dead.cancelled() => break,
                    () = tokio::time::sleep(heartbeat.idle) => {}
                }
                let silent_for = born
                    .elapsed()
                    .saturating_sub(Duration::from_millis(last_rx.load(Ordering::Relaxed)));
                if silent_for < heartbeat.idle {
                    continue;
                }
                next_ping += 1;
                let id = next_ping;
                let (tx, rx) = oneshot::channel();
                lock(&beat_pending).insert(id, tx);
                let _guard = PendingReplyGuard {
                    pending: beat_pending.clone(),
                    id,
                };
                let ping = async {
                    beat_out
                        .send(json!({ "id": id, "method": "daemon/ping", "params": {} }))
                        .await
                        .ok()?;
                    rx.await.ok()
                };
                // An error reply (a daemon that predates the ping) still proves it is alive.
                if !matches!(
                    tokio::time::timeout(heartbeat.timeout, ping).await,
                    Ok(Some(_))
                ) {
                    tracing::warn!("daemon did not answer a ping; treating the connection as dead");
                    break;
                }
            }
            beat_dead.cancel();
        });

        Self {
            out,
            pending,
            dead,
            tasks: vec![
                writer.abort_handle(),
                reader.abort_handle(),
                beat.abort_handle(),
            ],
        }
    }

    async fn request(
        &self,
        id: u64,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, RuntimeError> {
        let (tx, rx) = oneshot::channel();
        lock(&self.pending).insert(id, tx);
        let _guard = PendingReplyGuard {
            pending: self.pending.clone(),
            id,
        };
        self.out
            .send(json!({ "id": id, "method": method, "params": params }))
            .await
            .map_err(|_| lost_connection(method))?;
        let wait = async {
            tokio::select! {
                reply = rx => reply.map_err(|_| lost_connection(method)),
                () = self.dead.cancelled() => Err(lost_connection(method)),
            }
        };
        let reply = match timeout {
            Some(limit) => tokio::time::timeout(limit, wait).await.map_err(|_| {
                RuntimeError::Transport(format!(
                    "daemon did not answer `{method}` within {}s",
                    limit.as_secs()
                ))
            })??,
            None => wait.await?,
        };
        parse_rpc_response(&reply)
    }
}

/// One persistent connection (for example a single `ssh ... epicradle daemon --stdio` child) that
/// carries every request, event subscription, cancel and approval for a remote kernel.
///
/// When the connection dies, pending calls fail with a transport error and the next call, or the
/// background supervisor, opens a new one.
struct MuxClient {
    connector: StreamConnector,
    session: tokio::sync::Mutex<Option<Arc<MuxSession>>>,
    next_id: AtomicU64,
    events_tx: EventSinks,
    /// Counts the connections opened so far. A change tells watchers that events may have been
    /// missed while the connection was down.
    connected: tokio::sync::watch::Sender<u64>,
}

impl MuxClient {
    fn new(connector: StreamConnector, events_tx: EventSinks) -> Arc<Self> {
        Arc::new(Self {
            connector,
            session: tokio::sync::Mutex::new(None),
            next_id: AtomicU64::new(1),
            events_tx,
            connected: tokio::sync::watch::channel(0).0,
        })
    }

    fn next_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Returns the live session, connecting and subscribing to events first when there is none.
    async fn session(&self) -> Result<Arc<MuxSession>, RuntimeError> {
        let mut slot = self.session.lock().await;
        if let Some(session) = slot.as_ref()
            && !session.dead.is_cancelled()
        {
            return Ok(session.clone());
        }
        *slot = None;
        let stream = tokio::time::timeout(TCP_HANDSHAKE_TIMEOUT, (self.connector)())
            .await
            .map_err(|_| {
                RuntimeError::Transport(format!(
                    "no connection to the daemon within {}s",
                    TCP_HANDSHAKE_TIMEOUT.as_secs()
                ))
            })??;
        let session = Arc::new(MuxSession::start(stream, self.events_tx.clone()));
        let ack = session
            .request(
                self.next_id(),
                "events/subscribe",
                json!({}),
                // A daemon that accepts the connection but does not answer must not hold up
                // every other call (they queue behind this one) for the full short-call limit.
                Some(TCP_HANDSHAKE_TIMEOUT),
            )
            .await?;
        if ack.get("subscribed").and_then(Value::as_bool) != Some(true) {
            return Err(RuntimeError::Transport(format!(
                "unexpected events/subscribe acknowledgment: {ack}"
            )));
        }
        *slot = Some(session.clone());
        self.connected.send_modify(|opened| *opened += 1);
        Ok(session)
    }

    /// Queues a `daemon/cancel_request` for request `id` on the live connection without waiting,
    /// for use where nothing can be awaited (a drop). It is queued ahead of anything the caller
    /// sends afterwards. The reply is not wanted. Ids are never reused, so an id the daemon
    /// does not know (the call finished, or this is a newer connection) cancels nothing.
    ///
    /// When it cannot be queued at once (another call holds the connection slot for a moment,
    /// or the outgoing queue is full), it is sent from a task instead. It may then arrive after
    /// a later request, which only matters to that request if it is a prompt for the same
    /// session: the prompt waits out the old turn as it would without the cancel.
    fn queue_cancel_request(self: &Arc<Self>, id: u64) {
        let message = json!({
            "id": self.next_id(),
            "method": "daemon/cancel_request",
            "params": { "id": id },
        });
        let message = match self.session.try_lock() {
            Ok(slot) => match slot.as_ref().filter(|s| !s.dead.is_cancelled()) {
                // A dead or missing connection took the request with it.
                None => return,
                Some(session) => match session.out.try_send(message) {
                    Ok(()) | Err(mpsc::error::TrySendError::Closed(_)) => return,
                    Err(mpsc::error::TrySendError::Full(message)) => message,
                },
            },
            Err(_) => message,
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let client = Arc::clone(self);
        runtime.spawn(async move {
            let out = {
                let slot = client.session.lock().await;
                slot.as_ref()
                    .filter(|s| !s.dead.is_cancelled())
                    .map(|s| s.out.clone())
            };
            if let Some(out) = out {
                let _ = tokio::time::timeout(Duration::from_secs(5), out.send(message)).await;
            }
        });
    }

    async fn call(&self, method: &str, params: Value) -> Result<Value, RuntimeError> {
        self.call_with_id(self.next_id(), method, params).await
    }

    /// Like [`Self::call`], with the request id chosen by the caller, so that it can cancel that
    /// one request later.
    async fn call_with_id(
        &self,
        id: u64,
        method: &str,
        params: Value,
    ) -> Result<Value, RuntimeError> {
        let session = self.session().await?;
        session
            .request(id, method, params, response_timeout(method))
            .await
    }

    /// Runs one call on a connection of its own, for a caller whose runtime cannot drive the
    /// shared connection (a blocking call from a current-thread runtime). The connection
    /// belongs to the runtime that polls this future and ends with the call.
    async fn call_on_own_connection(
        &self,
        method: &str,
        params: Value,
    ) -> Result<Value, RuntimeError> {
        let stream = tokio::time::timeout(TCP_HANDSHAKE_TIMEOUT, (self.connector)())
            .await
            .map_err(|_| RuntimeError::Transport("no connection to the daemon in time".into()))??;
        let session = MuxSession::start(stream, EventSinks::new());
        session
            .request(self.next_id(), method, params, response_timeout(method))
            .await
    }

    /// Keeps a connection (and with it the event subscription) alive until `shutdown`.
    fn supervise(self: &Arc<Self>, shutdown: CancellationToken) {
        let client = Arc::clone(self);
        tokio::spawn(async move {
            let mut backoff = Duration::from_millis(250);
            loop {
                let session = tokio::select! {
                    () = shutdown.cancelled() => break,
                    session = client.session() => session,
                };
                match session {
                    Ok(session) => {
                        backoff = Duration::from_millis(250);
                        tokio::select! {
                            () = shutdown.cancelled() => break,
                            () = session.dead.cancelled() => {
                                tracing::warn!("daemon connection lost; reconnecting");
                            }
                        }
                    }
                    Err(err @ RuntimeError::IncompatibleDaemon(_)) => {
                        // Waiting does not change the daemon's version, so do not keep asking.
                        tracing::error!("not reconnecting: {err}");
                        break;
                    }
                    Err(err) => {
                        tracing::warn!("daemon reconnect failed: {err}");
                        tokio::select! {
                            () = shutdown.cancelled() => break,
                            () = tokio::time::sleep(backoff) => {}
                        }
                        backoff = (backoff * 2).min(MAX_RECONNECT_BACKOFF);
                    }
                }
            }
            // Dropping the session closes the stream, which ends a spawned ssh child.
            *client.session.lock().await = None;
        });
    }
}

/// The persistent multiplexed connection every call, event, cancel and approval shares.
type IpcTransport = Arc<MuxClient>;

/// Client proxy implementing [`KernelService`] over Unix sockets, authenticated TCP/Tailscale
/// sockets, SSH stdio tunnels, or in-memory duplex channels. All of them carry one persistent
/// multiplexed connection that reconnects with backoff when it drops.
pub struct RemoteKernel {
    transport: IpcTransport,
    events_tx: Arc<Mutex<Option<EventSinks>>>,
    sub_cancel: CancellationToken,
    trust_updates: tokio::sync::Mutex<()>,
    model_name: String,
    context_bundle: ContextBundle,
    harness_tree: HarnessTree,
    approval_mode: Arc<Mutex<ApprovalMode>>,
    policy_snapshot: Arc<Mutex<PolicySnapshot>>,
    repo_map: Arc<Mutex<RepoMap>>,
    mcp_snapshot: Arc<Mutex<McpSnapshot>>,
    swarm_snapshot: Arc<Mutex<Option<SpecDag>>>,
    local_capabilities: NodeCapabilities,
}

impl Drop for RemoteKernel {
    fn drop(&mut self) {
        self.sub_cancel.cancel();
    }
}

impl RemoteKernel {
    /// Connects to a running epiCradle daemon at `socket_path` and starts live event streaming.
    pub async fn connect(socket_path: &Path) -> Result<Self, RuntimeError> {
        Self::connect_with_connector(unix_connector(socket_path.to_path_buf())).await
    }

    /// Connects to an authenticated TCP or Tailscale epiCradle mesh daemon (`host:port`). The token
    /// is sent once per connection, and the connection stays open.
    pub async fn connect_tcp(addr: &str, auth_token: Option<String>) -> Result<Self, RuntimeError> {
        Self::connect_with_connector(tcp_connector(addr.to_owned(), auth_token)).await
    }

    /// Connects to a remote epiCradle daemon over a zero-port SSH stdio multiplex tunnel.
    ///
    /// One `ssh ... epicradle daemon --stdio` child serves the whole connection: requests, events,
    /// cancels and approvals all share it. If the child dies, calls fail with a transport error
    /// and a new child is started on the next call.
    pub async fn connect_ssh(
        target: &str,
        port: Option<u16>,
        remote_bin: &str,
        workspace: Option<&str>,
    ) -> Result<Self, RuntimeError> {
        let target = target.to_owned();
        let remote_bin = remote_bin.to_owned();
        let workspace = workspace.map(ToOwned::to_owned);
        Self::connect_with_stream_factory(move || {
            let spawned = spawn_ssh_stdio_stream(&target, port, &remote_bin, workspace.as_deref());
            async move { spawned }
        })
        .await
    }

    /// Connects over a persistent multiplexed stream that `factory` opens, and opens again after
    /// the stream ends. The peer must run [`handle_ipc_mux_stream`] (as `epicradle daemon --stdio`
    /// does). Every new stream starts with a `daemon/hello` check, so an older peer fails with
    /// [`RuntimeError::IncompatibleDaemon`] at once and is not retried.
    pub async fn connect_with_stream_factory<F, Fut, S>(factory: F) -> Result<Self, RuntimeError>
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<S, RuntimeError>> + Send + 'static,
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let connector: StreamConnector = Arc::new(move || {
            let opened = factory();
            Box::pin(async move {
                let mut stream = opened.await?;
                check_stream_hello(&mut stream).await?;
                Ok(Box::new(stream) as BoxedStream)
            })
        });
        Self::connect_with_connector(connector).await
    }

    /// Connects to any [`MeshEndpoint`] URI (`unix://`, path, `tcp://`, `ts://`, `ssh://`).
    pub async fn connect_uri(uri: &str, auth_token: Option<String>) -> Result<Self, RuntimeError> {
        match MeshEndpoint::parse(uri)? {
            MeshEndpoint::Unix(path) => Self::connect(&path).await,
            MeshEndpoint::Tcp { addr, .. } => Self::connect_tcp(&addr, auth_token).await,
            MeshEndpoint::SshStdio {
                target,
                port,
                remote_bin,
                workspace,
            } => Self::connect_ssh(&target, port, &remote_bin, workspace.as_deref()).await,
        }
    }

    /// Connects a [`RemoteKernel`] to `kernel` over in-memory [`DuplexStream`] channels using
    /// the exact same NDJSON JSON-RPC 2.0 + `events/subscribe` wire protocol as Unix sockets.
    pub async fn connect_in_memory(
        kernel: Arc<dyn KernelService>,
        cancel: CancellationToken,
    ) -> Result<Self, RuntimeError> {
        Self::connect_with_connector(in_memory_connector(
            kernel,
            cancel,
            Arc::new(Mutex::new(HashMap::new())),
            ApprovalRegistry::new(),
        ))
        .await
    }

    async fn connect_with_connector(connector: StreamConnector) -> Result<Self, RuntimeError> {
        let events_tx = EventSinks::new();
        let transport = MuxClient::new(connector, events_tx.clone());
        let raw = rpc_call(&transport, "daemon/bootstrap", json!({})).await?;
        let boot: BootstrapPayload = serde_json::from_value(raw)
            .map_err(|e| RuntimeError::Transport(format!("invalid bootstrap payload: {e}")))?;

        let events_slot = Arc::new(Mutex::new(Some(events_tx.clone())));
        let policy_snapshot = Arc::new(Mutex::new(boot.policy_snapshot));
        let sub_cancel = CancellationToken::new();

        // The bootstrap call already opened the connection and subscribed. The supervisor keeps
        // it open and reopens it when it drops; the watcher keeps the policy cache fresh.
        transport.supervise(sub_cancel.clone());
        spawn_policy_watcher(
            events_tx.all.subscribe(),
            transport.clone(),
            policy_snapshot.clone(),
            sub_cancel.clone(),
        );

        Ok(Self {
            transport,
            events_tx: events_slot,
            sub_cancel,
            trust_updates: tokio::sync::Mutex::new(()),
            model_name: boot.model_name,
            context_bundle: boot.context_bundle,
            harness_tree: boot.harness_tree,
            approval_mode: Arc::new(Mutex::new(boot.approval_mode)),
            policy_snapshot,
            repo_map: Arc::new(Mutex::new(boot.repo_map)),
            mcp_snapshot: Arc::new(Mutex::new(boot.mcp_snapshot)),
            swarm_snapshot: Arc::new(Mutex::new(boot.swarm_snapshot)),
            local_capabilities: boot.local_capabilities,
        })
    }

    async fn refresh_policy_cache(&self) {
        refresh_policy_snapshot(&self.transport, &self.policy_snapshot).await;
    }

    /// Synchronously sets the daemon's [`ApprovalMode`] and awaits RPC acknowledgment.
    pub async fn set_approval_mode_sync(&self, mode: ApprovalMode) -> Result<(), RuntimeError> {
        *lock(&self.approval_mode) = mode;
        rpc_call(
            &self.transport,
            "policy/set_approval",
            json!({ "mode": mode }),
        )
        .await?;
        Ok(())
    }

    /// Calls one daemon JSON-RPC method (`session/list`, `mcp/list`, ...) and returns its result.
    ///
    /// This is the same call every other client makes, so the daemon's own checks apply. It is
    /// for adapters (the MCP server) that map an external method table onto the daemon's.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, RuntimeError> {
        rpc_call(&self.transport, method, params).await
    }
}

async fn refresh_policy_snapshot(transport: &IpcTransport, cache: &Arc<Mutex<PolicySnapshot>>) {
    if let Ok(val) = rpc_call(transport, "policy/snapshot", json!({})).await
        && let Ok(snap) = serde_json::from_value::<PolicySnapshot>(val)
    {
        *lock(cache) = snap;
    }
}

fn spawn_policy_watcher(
    mut events: broadcast::Receiver<EventEnvelope>,
    transport: IpcTransport,
    cache: Arc<Mutex<PolicySnapshot>>,
    cancel: CancellationToken,
) {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                () = cancel.cancelled() => break,
                ev = events.recv() => match ev {
                    Ok(env) if matches!(env.kind, EventKind::PolicyEvaluated { .. }) => {
                        refresh_policy_snapshot(&transport, &cache).await;
                    }
                    Ok(_) => {}
                    // Missed events may have included a policy change.
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        refresh_policy_snapshot(&transport, &cache).await;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                },
            }
        }
    });
}

/// Approval requests of the session's latest turn that nothing has answered yet.
fn open_approval_requests(events: Vec<EventEnvelope>) -> Vec<EventEnvelope> {
    let turn_start = events
        .iter()
        .rposition(|env| matches!(env.kind, EventKind::TurnStarted { refused: None, .. }))
        .unwrap_or(0);
    let settled: std::collections::HashSet<ToolCallId> = events[turn_start..]
        .iter()
        .filter_map(|env| match &env.kind {
            EventKind::ApprovalResolved { call_id, .. }
            | EventKind::QuestionResolved { call_id, .. }
            | EventKind::ToolCallCompleted { call_id, .. } => Some(*call_id),
            _ => None,
        })
        .collect();
    events
        .into_iter()
        .skip(turn_start)
        .filter(|env| {
            matches!(
                &env.kind,
                EventKind::ApprovalRequested { call_id, .. }
                    | EventKind::QuestionAsked { call_id, .. }
                    if !settled.contains(call_id)
            )
        })
        .collect()
}

/// Reads a session's events from the daemon and returns its open approval requests.
async fn resync_open_approvals(
    transport: &IpcTransport,
    session_id: SessionId,
) -> Vec<EventEnvelope> {
    let Ok(val) = rpc_call(
        transport,
        "session/events",
        json!({ "session_id": session_id.to_string() }),
    )
    .await
    else {
        return Vec::new();
    };
    serde_json::from_value::<Vec<EventEnvelope>>(val).map_or_default(open_approval_requests)
}

async fn rpc_call(
    transport: &IpcTransport,
    method: &str,
    params: Value,
) -> Result<Value, RuntimeError> {
    transport.call(method, params).await
}

/// Aborts a spawned task when dropped, so helper tasks never outlive the call they serve.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// How long a cancel keeps asking for a turn the daemon may not have registered yet.
const CANCEL_WINDOW_ON_REQUEST: Duration = Duration::from_secs(30);
const CANCEL_RETRY_PAUSE: Duration = Duration::from_millis(25);

/// Asks the daemon to cancel the session's turn. The daemon may not have registered the turn when
/// the first request arrives, so it asks again until the daemon says it cancelled something, the
/// connection fails, or `window` passes.
async fn cancel_remote_turn(transport: &IpcTransport, session_id: SessionId, window: Duration) {
    let attempts = async {
        loop {
            match rpc_call(
                transport,
                "session/cancel",
                json!({ "session_id": session_id.to_string() }),
            )
            .await
            {
                Ok(v) if v.get("cancelled").and_then(Value::as_bool) == Some(true) => break,
                Ok(_) => tokio::time::sleep(CANCEL_RETRY_PAUSE).await,
                Err(_) => break,
            }
        }
    };
    let _ = tokio::time::timeout(window, attempts).await;
}

/// Ends a long call that its caller abandoned. The connection is shared, so dropping the call's
/// future does not close anything; without this the daemon would keep running the turn.
///
/// It cancels that one request, not the session's turn. A session-level cancel could hit a newer
/// turn of the same session.
struct AbandonedCall {
    transport: IpcTransport,
    request_id: u64,
    /// True until the call has an answer (a result or an error).
    in_flight: bool,
}

impl Drop for AbandonedCall {
    fn drop(&mut self) {
        if self.in_flight {
            self.transport.queue_cancel_request(self.request_id);
        }
    }
}

async fn rpc_call_cancellable(
    transport: &IpcTransport,
    session_id: SessionId,
    method: &str,
    params: Value,
    cancel: CancellationToken,
) -> Result<Value, RuntimeError> {
    let cancel_transport = transport.clone();
    // The forwarder ends after one bounded round of cancel requests, and with the call.
    let _forwarder = AbortOnDrop(tokio::spawn(async move {
        cancel.cancelled().await;
        cancel_remote_turn(&cancel_transport, session_id, CANCEL_WINDOW_ON_REQUEST).await;
    }));
    let request_id = transport.next_id();
    let mut abandoned = AbandonedCall {
        transport: transport.clone(),
        request_id,
        in_flight: true,
    };
    let res = transport.call_with_id(request_id, method, params).await;
    abandoned.in_flight = false;
    res
}

impl KernelService for RemoteKernel {
    fn voice_text(
        &self,
        id: SessionId,
        task: crate::VoiceTask,
        text: String,
    ) -> Pin<Box<dyn Future<Output = Option<String>> + Send + '_>> {
        Box::pin(async move {
            let value = rpc_call(
                &self.transport,
                "session/voice",
                json!({"session_id":id.to_string(),"task":task,"text":text}),
            )
            .await
            .ok()?;
            value.as_str().map(str::to_owned)
        })
    }

    fn model_name(&self) -> String {
        self.model_name.clone()
    }

    fn create_session(
        &self,
        title: String,
    ) -> Pin<Box<dyn Future<Output = Result<SessionSummary, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val =
                rpc_call(&self.transport, "session/create", json!({ "title": title })).await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn session_board(
        &self,
    ) -> Pin<
        Box<
            dyn Future<Output = Result<Vec<crate::kernel::SessionBoardItem>, RuntimeError>>
                + Send
                + '_,
        >,
    > {
        Box::pin(async move {
            let val = rpc_call(&self.transport, "session/board", json!({})).await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn chat_history(
        &self,
    ) -> Pin<
        Box<dyn Future<Output = Result<epicradle_storage::ChatHistory, RuntimeError>> + Send + '_>,
    > {
        Box::pin(async move {
            let val = rpc_call(&self.transport, "session/history", json!({})).await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn list_sessions(
        &self,
        limit: usize,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SessionSummary>, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(&self.transport, "session/list", json!({ "limit": limit })).await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn search_sessions(
        &self,
        query: String,
        limit: usize,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SessionSearchHit>, RuntimeError>> + Send + '_>>
    {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "session/search",
                json!({ "query": query, "limit": limit }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn load_events(
        &self,
        session_id: SessionId,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<EventEnvelope>, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "session/events",
                json!({ "session_id": session_id.to_string() }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn fork_session(
        &self,
        session_id: SessionId,
        at_seq: u64,
    ) -> Pin<Box<dyn Future<Output = Result<SessionSummary, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "session/fork",
                json!({ "session_id": session_id.to_string(), "at_seq": at_seq }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn subscribe(&self) -> broadcast::Receiver<EventEnvelope> {
        let guard = lock(&self.events_tx);
        if let Some(tx) = guard.as_ref() {
            tx.all.subscribe()
        } else {
            let (_, rx) = broadcast::channel(1);
            rx
        }
    }

    fn subscribe_durable(&self) -> broadcast::Receiver<EventEnvelope> {
        let guard = lock(&self.events_tx);
        if let Some(tx) = guard.as_ref() {
            tx.durable.subscribe()
        } else {
            let (_, rx) = broadcast::channel(1);
            rx
        }
    }

    fn load_events_after(
        &self,
        session_id: SessionId,
        after_seq: u64,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<EventEnvelope>, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "session/events",
                json!({ "session_id": session_id.to_string(), "after_seq": after_seq }),
            )
            .await?;
            let mut events: Vec<EventEnvelope> =
                serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))?;
            // A daemon that predates `after_seq` sends everything; trim it here.
            events.retain(|env| env.seq > after_seq);
            Ok(events)
        })
    }

    fn context_bundle(&self) -> ContextBundle {
        self.context_bundle.clone()
    }

    fn harness_tree(&self) -> HarnessTree {
        self.harness_tree.clone()
    }

    fn approval_mode(&self) -> ApprovalMode {
        *lock(&self.approval_mode)
    }

    fn set_approval_mode(&self, mode: ApprovalMode) {
        *lock(&self.approval_mode) = mode;
        let sock = self.transport.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = rpc_call(&sock, "policy/set_approval", json!({ "mode": mode })).await;
            });
        }
    }

    fn approval_grants(
        &self,
        session_id: SessionId,
    ) -> Pin<
        Box<
            dyn Future<Output = Result<Vec<crate::kernel::ApprovalGrant>, RuntimeError>>
                + Send
                + '_,
        >,
    > {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "policy/grants",
                json!({ "session_id": session_id.to_string() }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn revoke_approval_grant(
        &self,
        session_id: SessionId,
        grant: crate::kernel::ApprovalGrant,
    ) -> Pin<Box<dyn Future<Output = Result<bool, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "policy/revoke_grant",
                json!({ "session_id": session_id.to_string(), "grant": grant }),
            )
            .await?;
            Ok(val.get("removed").and_then(Value::as_bool).unwrap_or(false))
        })
    }

    fn grant_approval(
        &self,
        session_id: SessionId,
        grant: crate::kernel::ApprovalGrant,
    ) -> Pin<Box<dyn Future<Output = Result<crate::kernel::ApprovalGrant, RuntimeError>> + Send + '_>>
    {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "policy/grant",
                json!({ "session_id": session_id.to_string(), "grant": grant }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| {
                RuntimeError::Transport(format!("the daemon sent an unreadable grant: {e}"))
            })
        })
    }

    fn taint_session(
        &self,
        session_id: SessionId,
        origin: String,
    ) -> Pin<Box<dyn Future<Output = Result<(), RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            rpc_call(
                &self.transport,
                "session/taint",
                json!({ "session_id": session_id.to_string(), "origin": origin }),
            )
            .await?;
            Ok(())
        })
    }

    fn queue_user_message(
        &self,
        session_id: SessionId,
        text: String,
    ) -> Pin<Box<dyn Future<Output = Result<u64, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "session/queue_message",
                json!({ "session_id": session_id.to_string(), "text": text }),
            )
            .await?;
            val.get("id")
                .and_then(Value::as_u64)
                .ok_or_else(|| RuntimeError::Transport("the daemon sent no message id".into()))
        })
    }

    fn unqueue_user_message(
        &self,
        session_id: SessionId,
        id: u64,
    ) -> Pin<Box<dyn Future<Output = Result<bool, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "session/unqueue_message",
                json!({ "session_id": session_id.to_string(), "id": id }),
            )
            .await?;
            Ok(val.get("removed").and_then(Value::as_bool).unwrap_or(false))
        })
    }

    fn team_snapshot(
        &self,
        session_id: SessionId,
    ) -> Pin<Box<dyn Future<Output = epicradle_types::TeamSnapshot> + Send + '_>> {
        Box::pin(async move {
            rpc_call(
                &self.transport,
                "session/team",
                json!({ "session_id": session_id.to_string() }),
            )
            .await
            .ok()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
        })
    }

    fn cancel_session_workers(
        &self,
        session_id: SessionId,
    ) -> Pin<Box<dyn Future<Output = usize> + Send + '_>> {
        Box::pin(async move {
            let reply = rpc_call(
                &self.transport,
                "session/cancel_workers",
                json!({ "session_id": session_id.to_string() }),
            )
            .await;
            reply
                .ok()
                .and_then(|v| v.get("stopped").and_then(Value::as_u64))
                .map_or(0, |n| usize::try_from(n).unwrap_or(usize::MAX))
        })
    }

    fn write_handoff(
        &self,
        session_id: SessionId,
    ) -> Pin<Box<dyn Future<Output = Result<String, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "session/write_handoff",
                json!({ "session_id": session_id.to_string() }),
            )
            .await?;
            val.get("path")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| RuntimeError::Transport("the daemon sent no handoff path".into()))
        })
    }

    fn restore_handoff(
        &self,
        session_id: SessionId,
        pick: Option<usize>,
    ) -> Pin<Box<dyn Future<Output = Result<String, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "session/restore_handoff",
                json!({ "session_id": session_id.to_string(), "pick": pick }),
            )
            .await?;
            val.get("prompt")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| RuntimeError::Transport("the daemon sent no handoff".into()))
        })
    }

    fn list_handoffs(
        &self,
        session_id: SessionId,
    ) -> Pin<Box<dyn Future<Output = Result<String, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "session/list_handoffs",
                json!({ "session_id": session_id.to_string() }),
            )
            .await?;
            val.get("text")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| RuntimeError::Transport("the daemon sent no handoff list".into()))
        })
    }

    fn set_workspace_trusted(&self, trusted: bool) -> Result<(), RuntimeError> {
        let handle = tokio::runtime::Handle::try_current()
            .map_err(|err| RuntimeError::Transport(err.to_string()))?;
        if handle.runtime_flavor() != tokio::runtime::RuntimeFlavor::MultiThread {
            return Err(RuntimeError::Transport(
                "Await update_workspace_trust on a single-thread runtime".into(),
            ));
        }
        tokio::task::block_in_place(|| handle.block_on(self.update_workspace_trust(trusted)))
    }

    fn update_workspace_trust(
        &self,
        trusted: bool,
    ) -> Pin<Box<dyn Future<Output = Result<(), RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let _guard = self.trust_updates.lock().await;
            let mut reply = rpc_call(
                &self.transport,
                "policy/set_trust",
                json!({ "trusted": trusted }),
            )
            .await?;
            // Older daemons acknowledge the write without returning the snapshots.
            let policy = if reply.get("policy").is_some() {
                reply["policy"].take()
            } else {
                rpc_call(&self.transport, "policy/snapshot", json!({})).await?
            };
            let policy: PolicySnapshot = serde_json::from_value(policy)
                .map_err(|e| RuntimeError::Transport(e.to_string()))?;
            let applied = policy.repo_trusted;
            *lock(&self.policy_snapshot) = policy;
            let mcp = if reply.get("mcp").is_some() {
                reply["mcp"].take()
            } else {
                rpc_call(&self.transport, "mcp/snapshot", json!({})).await?
            };
            let mcp =
                serde_json::from_value(mcp).map_err(|e| RuntimeError::Transport(e.to_string()))?;
            *lock(&self.mcp_snapshot) = mcp;
            if applied != trusted {
                return Err(RuntimeError::Transport(
                    "Workspace trust changed during the update. Review the policy inspector."
                        .into(),
                ));
            }
            Ok(())
        })
    }

    fn policy_snapshot(&self) -> PolicySnapshot {
        lock(&self.policy_snapshot).clone()
    }

    fn repo_map(&self) -> RepoMap {
        lock(&self.repo_map).clone()
    }

    fn refresh_repo_map(&self) -> RepoMap {
        let sock = self.transport.clone();
        let cache = self.repo_map.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                if let Ok(val) = rpc_call(&sock, "codeintel/refresh_map", json!({})).await
                    && let Ok(map) = serde_json::from_value::<RepoMap>(val)
                {
                    *lock(&cache) = map;
                }
            });
        }
        lock(&self.repo_map).clone()
    }

    fn mcp_snapshot(&self) -> McpSnapshot {
        lock(&self.mcp_snapshot).clone()
    }

    fn run_diagnostics(&self) -> Pin<Box<dyn Future<Output = Vec<Diagnostic>> + Send + '_>> {
        Box::pin(async move {
            rpc_call(&self.transport, "codeintel/diagnostics", json!({}))
                .await
                .ok()
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default()
        })
    }

    fn swarm_snapshot(&self) -> Option<SpecDag> {
        lock(&self.swarm_snapshot).clone()
    }

    fn run_swarm_dag(
        &self,
        session_id: SessionId,
        dag: SpecDag,
        max_concurrency: usize,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<SpecDag, RuntimeError>> + Send + '_>> {
        self.run_swarm_dag_isolated(session_id, dag, max_concurrency, false, cancel)
    }

    fn plan_swarm(
        &self,
        session_id: SessionId,
        goal: String,
    ) -> Pin<Box<dyn Future<Output = Result<SpecDag, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "swarm/plan",
                json!({ "session_id": session_id.to_string(), "goal": goal }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn run_swarm_dag_isolated(
        &self,
        session_id: SessionId,
        dag: SpecDag,
        max_concurrency: usize,
        isolated: bool,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<SpecDag, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call_cancellable(
                &self.transport,
                session_id,
                "swarm/run",
                json!({
                    "session_id": session_id.to_string(),
                    "dag": dag,
                    "max_concurrency": max_concurrency,
                    "isolated": isolated,
                }),
                cancel,
            )
            .await?;
            let done: SpecDag =
                serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))?;
            *lock(&self.swarm_snapshot) = Some(done.clone());
            Ok(done)
        })
    }

    fn run_console_shell(
        &self,
        command: String,
    ) -> Pin<Box<dyn Future<Output = Result<String, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "console/shell",
                json!({ "command": command }),
            )
            .await?;
            self.refresh_policy_cache().await;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn reflect_session(
        &self,
        session_id: SessionId,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<ExperienceLesson>, RuntimeError>> + Send + '_>>
    {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "session/reflect",
                json!({ "session_id": session_id.to_string() }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn evolve_harness(
        &self,
        objective: Option<String>,
        apply: bool,
    ) -> Pin<Box<dyn Future<Output = Result<EvolutionReport, RuntimeError>> + Send + '_>> {
        self.evolve_harness_with_mode(objective, EvolutionMode::Static, apply)
    }

    fn evolve_harness_with_mode(
        &self,
        objective: Option<String>,
        mode: EvolutionMode,
        apply: bool,
    ) -> Pin<Box<dyn Future<Output = Result<EvolutionReport, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "harness/evolve",
                json!({ "objective": objective, "mode": mode, "apply": apply }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn export_telemetry(
        &self,
        session_id: SessionId,
    ) -> Pin<Box<dyn Future<Output = Result<Value, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            rpc_call(
                &self.transport,
                "session/telemetry",
                json!({ "session_id": session_id.to_string() }),
            )
            .await
        })
    }

    fn rewind_last_snapshot(
        &self,
        session_id: SessionId,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "session/rewind",
                json!({ "session_id": session_id.to_string() }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn rewind_file(
        &self,
        session_id: SessionId,
        path: String,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "session/rewind",
                json!({ "session_id": session_id.to_string(), "path": path }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn compact_session(
        &self,
        session_id: SessionId,
    ) -> Pin<Box<dyn Future<Output = Result<CompactionReport, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "session/compact",
                json!({ "session_id": session_id.to_string() }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn list_checkpoints(
        &self,
        session_id: SessionId,
    ) -> Pin<
        Box<
            dyn Future<
                    Output = Result<Vec<epicradle_types::WorkspaceCheckpointSummary>, RuntimeError>,
                > + Send
                + '_,
        >,
    > {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "checkpoints/list",
                json!({ "session_id": session_id.to_string() }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn capture_session_checkpoint(
        &self,
        session_id: SessionId,
        label: String,
    ) -> Pin<
        Box<
            dyn Future<Output = Result<epicradle_types::WorkspaceCheckpointSummary, RuntimeError>>
                + Send
                + '_,
        >,
    > {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "checkpoints/capture",
                json!({ "session_id": session_id.to_string(), "label": label }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn preview_rewind_to_seq(
        &self,
        session_id: SessionId,
        at_seq: u64,
    ) -> Pin<
        Box<
            dyn Future<Output = Result<epicradle_types::CheckpointDiffPreview, RuntimeError>>
                + Send
                + '_,
        >,
    > {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "checkpoints/preview",
                json!({ "session_id": session_id.to_string(), "at_seq": at_seq }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn rewind_to_seq(
        &self,
        session_id: SessionId,
        at_seq: u64,
        restore_code: bool,
    ) -> Pin<
        Box<dyn Future<Output = Result<epicradle_types::RewindReport, RuntimeError>> + Send + '_>,
    > {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "checkpoints/rewind",
                json!({
                    "session_id": session_id.to_string(),
                    "at_seq": at_seq,
                    "restore_code": restore_code,
                }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn restore_checkpoint(
        &self,
        session_id: SessionId,
        checkpoint_id: String,
    ) -> Pin<
        Box<dyn Future<Output = Result<epicradle_types::RewindReport, RuntimeError>> + Send + '_>,
    > {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "checkpoints/restore",
                json!({
                    "session_id": session_id.to_string(),
                    "checkpoint_id": checkpoint_id,
                }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn session_meter(
        &self,
        session_id: SessionId,
    ) -> Pin<
        Box<dyn Future<Output = Result<epicradle_types::SessionMeter, RuntimeError>> + Send + '_>,
    > {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "session/meter",
                json!({ "session_id": session_id.to_string() }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn set_session_budget(
        &self,
        session_id: SessionId,
        limits: epicradle_types::BudgetLimits,
    ) -> Pin<
        Box<dyn Future<Output = Result<epicradle_types::BudgetLimits, RuntimeError>> + Send + '_>,
    > {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "session/budget",
                json!({ "session_id": session_id.to_string(), "limits": limits }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn grant_declassification(
        &self,
        session_id: SessionId,
        scope: String,
        justification: String,
        granted_by: String,
    ) -> Pin<Box<dyn Future<Output = Result<(), RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let _ = rpc_call(
                &self.transport,
                "session/declassify",
                json!({
                    "session_id": session_id.to_string(),
                    "scope": scope,
                    "justification": justification,
                    "granted_by": granted_by,
                }),
            )
            .await?;
            Ok(())
        })
    }

    fn delegate_subagent(
        &self,
        parent_session: SessionId,
        agent_name: String,
        task: String,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<SubagentResult, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call_cancellable(
                &self.transport,
                parent_session,
                "session/delegate",
                json!({
                    "session_id": parent_session.to_string(),
                    "agent_name": agent_name,
                    "task": task,
                }),
                cancel,
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn run_eval(&self) -> EvalReport {
        let empty = || EvalReport {
            workspace: PathBuf::from("."),
            passed: 0,
            total: 0,
            all_passed: false,
            checks: Vec::new(),
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return empty();
        };
        let transport = self.transport.clone();
        let val = if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread {
            tokio::task::block_in_place(|| {
                handle.block_on(rpc_call(&transport, "harness/eval", json!({})))
            })
        } else {
            // `block_in_place` panics on a current-thread runtime, and blocking its only thread
            // would stall the shared connection. Run the call on its own thread, runtime and
            // connection.
            let outcome = std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| RuntimeError::Transport(e.to_string()))
                    .and_then(|rt| {
                        rt.block_on(transport.call_on_own_connection("harness/eval", json!({})))
                    })
            })
            .join();
            outcome.unwrap_or_else(|_| Err(RuntimeError::Transport("eval thread panicked".into())))
        };
        val.ok()
            .and_then(|v| serde_json::from_value::<EvalReport>(v).ok())
            .unwrap_or_else(empty)
    }

    fn submit_turn(
        &self,
        session_id: SessionId,
        prompt: String,
        cancel: CancellationToken,
        approval_tx: Option<mpsc::Sender<ApprovalRequest>>,
    ) -> Pin<Box<dyn Future<Output = Result<FinishReason, RuntimeError>> + Send + '_>> {
        self.submit_turn_with_options(
            session_id,
            prompt,
            crate::kernel::TurnOptions::default(),
            cancel,
            approval_tx,
        )
    }
    fn submit_turn_with_options(
        &self,
        session_id: SessionId,
        prompt: String,
        options: crate::kernel::TurnOptions,
        cancel: CancellationToken,
        approval_tx: Option<mpsc::Sender<ApprovalRequest>>,
    ) -> Pin<Box<dyn Future<Output = Result<FinishReason, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let interactive_approvals = approval_tx.is_some();
            let bridge_cancel = cancel.clone();
            let approval_bridge = approval_tx.map(|tx| {
                let mut rx = self.subscribe();
                let mut reconnected = self.transport.connected.subscribe();
                let transport = self.transport.clone();
                AbortOnDrop(tokio::spawn(async move {
                    let mut handled: std::collections::HashSet<ToolCallId> =
                        std::collections::HashSet::new();
                    loop {
                        let requests = tokio::select! {
                            received = rx.recv() => match received {
                                Ok(env) if env.session_id == session_id => vec![env],
                                Ok(_) => continue,
                                // Events were dropped, and one of them may have been an approval
                                // request. Re-read the session's events to find any still open.
                                Err(broadcast::error::RecvError::Lagged(missed)) => {
                                    tracing::warn!(
                                        "approval bridge lagged by {missed} events; resyncing"
                                    );
                                    resync_open_approvals(&transport, session_id).await
                                }
                                Err(broadcast::error::RecvError::Closed) => break,
                            },
                            // Events sent while the connection was down are not replayed, so an
                            // approval request may have been missed. Read the open ones again.
                            changed = reconnected.changed() => {
                                if changed.is_err() {
                                    break;
                                }
                                tracing::info!("daemon connection restored; resyncing approvals");
                                resync_open_approvals(&transport, session_id).await
                            }
                        };
                        for env in requests {
                            if let EventKind::QuestionAsked {
                                turn_id,
                                call_id,
                                question,
                                options,
                                multi_select,
                                asker,
                            } = env.kind
                            {
                                if !handled.insert(call_id) {
                                    continue;
                                }
                                let (reply_tx, reply_rx) = oneshot::channel();
                                let (approval_reply, _approval_rx) = ApprovalReplyTx::channel();
                                let req = ApprovalRequest {
                                    session_id,
                                    turn_id,
                                    call_id,
                                    tool_name: "ask_user".into(),
                                    reason: question.clone(),
                                    risk: epicradle_types::RiskLevel::Low,
                                    intent: None,
                                    detail: None,
                                    suggested_prefix: None,
                                    access: None,
                                    reply: approval_reply,
                                    question: Some(QuestionRequest {
                                        question,
                                        options,
                                        multi_select,
                                        asker,
                                        reply: reply_tx,
                                    }),
                                };
                                let reply = if tx.send(req).await.is_ok() {
                                    tokio::select! {
                                        () = bridge_cancel.cancelled() => QuestionReply::Declined,
                                        res = reply_rx => res.unwrap_or(QuestionReply::Unavailable),
                                    }
                                } else {
                                    QuestionReply::Unavailable
                                };
                                if bridge_cancel.is_cancelled() {
                                    continue;
                                }
                                for attempt in 0..3u64 {
                                    let sent = rpc_call(
                                        &transport,
                                        "session/answer",
                                        json!({
                                            "session_id": session_id.to_string(),
                                            "call_id": call_id.to_string(),
                                            "reply": reply,
                                        }),
                                    )
                                    .await;
                                    if sent.is_ok() {
                                        break;
                                    }
                                    tokio::time::sleep(Duration::from_millis(100 * (attempt + 1)))
                                        .await;
                                }
                                continue;
                            }
                            let EventKind::ApprovalRequested {
                                turn_id,
                                call_id,
                                tool_name,
                                reason,
                                risk,
                                intent,
                                detail,
                                suggested_prefix,
                                access,
                            } = env.kind
                            else {
                                continue;
                            };
                            if !handled.insert(call_id) {
                                continue;
                            }
                            let (reply_tx, reply_rx) = ApprovalReplyTx::channel();
                            let req = ApprovalRequest {
                                session_id,
                                turn_id,
                                call_id,
                                tool_name,
                                reason,
                                risk,
                                intent,
                                detail,
                                suggested_prefix,
                                access,
                                reply: reply_tx,
                                question: None,
                            };
                            let answer = if tx.send(req).await.is_ok() {
                                tokio::select! {
                                    () = bridge_cancel.cancelled() => {
                                        ApprovalAnswer::from(ApprovalDecision::Deny)
                                    }
                                    res = reply_rx => res.unwrap_or_else(|_| {
                                        ApprovalAnswer::from(ApprovalDecision::Deny)
                                    }),
                                }
                            } else {
                                ApprovalAnswer::from(ApprovalDecision::Deny)
                            };
                            if bridge_cancel.is_cancelled() {
                                continue;
                            }
                            // The daemon waits for the turn to register the approval, so one
                            // call is enough. Retry only when the call itself failed.
                            for attempt in 0..3u64 {
                                let sent = rpc_call(
                                    &transport,
                                    "session/approve",
                                    json!({
                                        "session_id": session_id.to_string(),
                                        "call_id": call_id.to_string(),
                                        "decision": answer.decision,
                                        "reason": answer.reason,
                                    }),
                                )
                                .await;
                                if sent.is_ok() {
                                    break;
                                }
                                tokio::time::sleep(Duration::from_millis(100 * (attempt + 1)))
                                    .await;
                            }
                        }
                    }
                }))
            });

            let val = rpc_call_cancellable(
                &self.transport,
                session_id,
                "session/prompt",
                json!({
                    "session_id": session_id.to_string(),
                    "prompt": prompt,
                    "interactive_approvals": interactive_approvals,"options":options,
                }),
                cancel,
            )
            .await;

            drop(approval_bridge);

            let val = val?;
            self.refresh_policy_cache().await;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn register_crewmate(
        &self,
        spec: CrewmateSpec,
    ) -> Pin<Box<dyn Future<Output = Result<CrewmateRecord, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "crewmate/register",
                json!({ "spec": spec }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn list_crewmates(
        &self,
        status: Option<CrewmateStatus>,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<CrewmateRecord>, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "crewmate/list",
                json!({ "status": status }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn get_crewmate(
        &self,
        slug_or_id: String,
    ) -> Pin<Box<dyn Future<Output = Result<Option<CrewmateRecord>, RuntimeError>> + Send + '_>>
    {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "crewmate/get",
                json!({ "slug_or_id": slug_or_id }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn set_crewmate_status(
        &self,
        id: CrewmateId,
        status: CrewmateStatus,
    ) -> Pin<Box<dyn Future<Output = Result<CrewmateRecord, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "crewmate/status",
                json!({ "id": id.to_string(), "status": status }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn record_memory_fact(
        &self,
        session_id: SessionId,
        crewmate_id: Option<CrewmateId>,
        key: String,
        content: String,
        tier: MemoryTier,
        linked_paths: Vec<String>,
        human_approved: bool,
    ) -> Pin<Box<dyn Future<Output = Result<MemoryFact, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "memory/record",
                json!({
                    "session_id": session_id.to_string(),
                    "crewmate_id": crewmate_id.map(|c| c.to_string()),
                    "key": key,
                    "content": content,
                    "tier": tier,
                    "linked_paths": linked_paths,
                    "human_approved": human_approved,
                }),
            )
            .await?;
            self.refresh_policy_cache().await;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn list_memory_facts(
        &self,
        crewmate_id: Option<CrewmateId>,
        status: Option<MemoryFactStatus>,
        check_staleness: bool,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<MemoryFact>, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "memory/list",
                json!({
                    "crewmate_id": crewmate_id.map(|c| c.to_string()),
                    "status": status,
                    "check_staleness": check_staleness,
                }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn promote_memory_fact(
        &self,
        fact_id: MemoryFactId,
        target_tier: MemoryTier,
        approved_by: String,
    ) -> Pin<Box<dyn Future<Output = Result<MemoryFact, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "memory/promote",
                json!({
                    "fact_id": fact_id.to_string(),
                    "target_tier": target_tier,
                    "approved_by": approved_by,
                }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn publish_artifact(
        &self,
        session_id: SessionId,
        slug: String,
        title: String,
        kind: ArtifactKind,
        media_type: String,
        content: Vec<u8>,
        crewmate_id: Option<CrewmateId>,
    ) -> Pin<Box<dyn Future<Output = Result<ArtifactRecord, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "artifact/publish",
                json!({
                    "session_id": session_id.to_string(),
                    "slug": slug,
                    "title": title,
                    "kind": kind,
                    "media_type": media_type,
                    "content_hex": encode_hex(&content),
                    "crewmate_id": crewmate_id.map(|c| c.to_string()),
                }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn list_artifacts(
        &self,
        slug: Option<String>,
        limit: usize,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<ArtifactRecord>, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "artifact/list",
                json!({ "slug": slug, "limit": limit }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn read_artifact(
        &self,
        id_or_slug: String,
    ) -> Pin<Box<dyn Future<Output = Result<(ArtifactRecord, Vec<u8>), RuntimeError>> + Send + '_>>
    {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "artifact/read",
                json!({ "id_or_slug": id_or_slug }),
            )
            .await?;
            let record: ArtifactRecord = serde_json::from_value(
                val.get("record")
                    .cloned()
                    .ok_or_else(|| RuntimeError::Transport("missing `record`".into()))?,
            )
            .map_err(|e| RuntimeError::Transport(e.to_string()))?;
            let hex_str = val
                .get("content_hex")
                .and_then(Value::as_str)
                .ok_or_else(|| RuntimeError::Transport("missing `content_hex`".into()))?;
            let bytes = decode_hex(hex_str).map_err(RuntimeError::Transport)?;
            Ok((record, bytes))
        })
    }

    fn create_action_card(
        &self,
        session_id: SessionId,
        crewmate_id: Option<CrewmateId>,
        kind: ActionCardKind,
        attention: AttentionLevel,
        title: String,
        summary: String,
        payload_json: Value,
        options: Vec<CardActionOption>,
    ) -> Pin<Box<dyn Future<Output = Result<ActionCard, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "card/create",
                json!({
                    "session_id": session_id.to_string(),
                    "crewmate_id": crewmate_id.map(|c| c.to_string()),
                    "kind": kind,
                    "attention": attention,
                    "title": title,
                    "summary": summary,
                    "payload_json": payload_json,
                    "options": options,
                }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn list_action_cards(
        &self,
        status: Option<ActionCardStatus>,
        limit: usize,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<ActionCard>, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "card/list",
                json!({ "status": status, "limit": limit }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn resolve_action_card(
        &self,
        card_id: CardId,
        choice: String,
        resolved_by: String,
        note: Option<String>,
    ) -> Pin<Box<dyn Future<Output = Result<ActionCard, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "card/resolve",
                json!({
                    "card_id": card_id.to_string(),
                    "choice": choice,
                    "resolved_by": resolved_by,
                    "note": note,
                }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn create_mission(
        &self,
        slug: String,
        title: String,
        goal: String,
        dag: SpecDag,
        crewmate_id: Option<CrewmateId>,
        config: MissionConfig,
    ) -> Pin<Box<dyn Future<Output = Result<MissionRecord, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "mission/create",
                json!({
                    "slug": slug,
                    "title": title,
                    "goal": goal,
                    "dag": dag,
                    "crewmate_id": crewmate_id.map(|c| c.to_string()),
                    "config": config,
                }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn get_mission(
        &self,
        slug_or_id: String,
    ) -> Pin<Box<dyn Future<Output = Result<Option<MissionRecord>, RuntimeError>> + Send + '_>>
    {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "mission/get",
                json!({ "slug_or_id": slug_or_id }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn list_missions(
        &self,
        status: Option<MissionStatus>,
        limit: usize,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<MissionRecord>, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "mission/list",
                json!({ "status": status, "limit": limit }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn edit_mission(
        &self,
        id: epicradle_types::MissionId,
        expected: Timestamp,
        change: epicradle_types::MissionChange,
    ) -> Pin<Box<dyn Future<Output = Result<(), RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            rpc_call(
                &self.transport,
                "mission/edit",
                json!([id, expected, change]),
            )
            .await?;
            Ok(())
        })
    }

    fn stop_worker(
        &self,
        parent: SessionId,
        worker: SessionId,
    ) -> Pin<Box<dyn Future<Output = Result<bool, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let result = rpc_call(
                &self.transport,
                "session/stop_worker",
                json!([parent, worker]),
            )
            .await?;
            serde_json::from_value(result).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn run_mission(
        &self,
        slug_or_id: String,
        _cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<MissionRecord, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "mission/run",
                json!({ "slug_or_id": slug_or_id }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn register_schedule(
        &self,
        spec: ScheduleSpec,
        webhook_secret: Option<String>,
    ) -> Pin<Box<dyn Future<Output = Result<ScheduleRecord, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "schedule/register",
                json!({ "spec": spec, "webhook_secret": webhook_secret }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn list_schedules(
        &self,
        status: Option<ScheduleStatus>,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<ScheduleRecord>, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "schedule/list",
                json!({ "status": status }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn set_schedule_status(
        &self,
        slug_or_id: String,
        status: ScheduleStatus,
    ) -> Pin<Box<dyn Future<Output = Result<ScheduleRecord, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "schedule/status",
                json!({ "slug_or_id": slug_or_id, "status": status }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn evaluate_schedule_tick(
        &self,
        slug_or_id: String,
        force: bool,
        _cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<TriggerRunRecord, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "schedule/tick",
                json!({ "slug_or_id": slug_or_id, "force": force }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn dispatch_webhook(
        &self,
        slug_or_id: String,
        payload: Vec<u8>,
        signature_header: Option<String>,
        idempotency_key: String,
        _cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<TriggerRunRecord, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "schedule/webhook",
                json!({
                    "slug_or_id": slug_or_id,
                    "payload_hex": encode_hex(&payload),
                    "signature_header": signature_header,
                    "idempotency_key": idempotency_key,
                }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn list_trigger_runs(
        &self,
        slug_or_id: String,
        limit: usize,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<TriggerRunRecord>, RuntimeError>> + Send + '_>>
    {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "schedule/runs",
                json!({ "slug_or_id": slug_or_id, "limit": limit }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn local_capabilities(&self) -> NodeCapabilities {
        self.local_capabilities.clone()
    }

    fn register_mesh_node(
        &self,
        spec: MeshNodeSpec,
        auth_token: Option<String>,
    ) -> Pin<Box<dyn Future<Output = Result<MeshNodeRecord, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "mesh/node/register",
                json!({ "spec": spec, "auth_token": auth_token }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn list_mesh_nodes(
        &self,
        status: Option<NodeStatus>,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<MeshNodeRecord>, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "mesh/node/list",
                json!({ "status": status }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn set_mesh_node_status(
        &self,
        slug_or_id: String,
        status: NodeStatus,
    ) -> Pin<Box<dyn Future<Output = Result<MeshNodeRecord, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "mesh/node/status",
                json!({ "slug_or_id": slug_or_id, "status": status }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn register_shared_principal(
        &self,
        principal: SharedCrewPrincipal,
    ) -> Pin<Box<dyn Future<Output = Result<SharedCrewPrincipal, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "mesh/principal/register",
                json!({ "principal": principal }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn list_shared_principals(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SharedCrewPrincipal>, RuntimeError>> + Send + '_>>
    {
        Box::pin(async move {
            let val = rpc_call(&self.transport, "mesh/principal/list", json!({})).await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn cas_missing_hashes(
        &self,
        hashes: Vec<BlobHash>,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<BlobHash>, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(&self.transport, "cas/missing", json!({ "hashes": hashes })).await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn cas_get_blob(
        &self,
        hash: BlobHash,
    ) -> Pin<Box<dyn Future<Output = Result<Option<Vec<u8>>, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "cas/get",
                json!({ "hash": hash.to_string() }),
            )
            .await?;
            match val.get("bytes_hex").and_then(Value::as_str) {
                Some(hex) => Ok(Some(decode_hex(hex).map_err(RuntimeError::Transport)?)),
                None => Ok(None),
            }
        })
    }

    fn cas_put_blob(
        &self,
        bytes: Vec<u8>,
    ) -> Pin<Box<dyn Future<Output = Result<BlobHash, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "cas/put",
                json!({ "bytes_hex": encode_hex(&bytes) }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn register_channel_bridge(
        &self,
        spec: ChannelBridgeSpec,
        signing_secret: Option<String>,
    ) -> Pin<Box<dyn Future<Output = Result<ChannelBridgeRecord, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "channel/bridge/register",
                json!({ "spec": spec, "signing_secret": signing_secret }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn list_channel_bridges(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<ChannelBridgeRecord>, RuntimeError>> + Send + '_>>
    {
        Box::pin(async move {
            let val = rpc_call(&self.transport, "channel/bridge/list", json!({})).await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn bind_channel_principal(
        &self,
        binding: ChannelBinding,
    ) -> Pin<Box<dyn Future<Output = Result<ChannelBinding, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "channel/binding/add",
                json!({ "binding": binding }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn list_channel_bindings(
        &self,
        kind: Option<ChannelKind>,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<ChannelBinding>, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "channel/binding/list",
                json!({ "kind": kind }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn process_channel_callback(
        &self,
        bridge_slug: String,
        external_user_id: String,
        card_id: CardId,
        choice: String,
        raw_payload: Vec<u8>,
        signature_header: String,
        timestamp_header: Option<String>,
        note: Option<String>,
    ) -> Pin<Box<dyn Future<Output = Result<ActionCard, RuntimeError>> + Send + '_>> {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "channel/callback",
                json!({
                    "bridge_slug": bridge_slug,
                    "external_user_id": external_user_id,
                    "card_id": card_id.to_string(),
                    "choice": choice,
                    "payload_hex": encode_hex(&raw_payload),
                    "signature_header": signature_header,
                    "timestamp_header": timestamp_header,
                    "note": note,
                }),
            )
            .await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn propose_deployment(
        &self,
        artifact_id: ArtifactId,
        target: DeployTargetKind,
        ttl_seconds: u64,
        estimated_monthly_cents: Option<u64>,
        max_deploy_cents: u64,
    ) -> Pin<
        Box<dyn Future<Output = Result<(DeploymentRecord, ActionCard), RuntimeError>> + Send + '_>,
    > {
        Box::pin(async move {
            let val = rpc_call(
                &self.transport,
                "deploy/propose",
                json!({
                    "artifact_id": artifact_id.to_string(),
                    "target": target,
                    "ttl_seconds": ttl_seconds,
                    "estimated_monthly_cents": estimated_monthly_cents,
                    "max_deploy_cents": max_deploy_cents,
                }),
            )
            .await?;
            let dep: DeploymentRecord = serde_json::from_value(
                val.get("deployment")
                    .cloned()
                    .ok_or_else(|| RuntimeError::Transport("missing `deployment`".into()))?,
            )
            .map_err(|e| RuntimeError::Transport(e.to_string()))?;
            let card: ActionCard = serde_json::from_value(
                val.get("card")
                    .cloned()
                    .ok_or_else(|| RuntimeError::Transport("missing `card`".into()))?,
            )
            .map_err(|e| RuntimeError::Transport(e.to_string()))?;
            Ok((dep, card))
        })
    }

    fn list_deployments(
        &self,
        status: Option<DeploymentStatus>,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<DeploymentRecord>, RuntimeError>> + Send + '_>>
    {
        Box::pin(async move {
            let val = rpc_call(&self.transport, "deploy/list", json!({ "status": status })).await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }

    fn reap_expired_deployments(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<DeploymentRecord>, RuntimeError>> + Send + '_>>
    {
        Box::pin(async move {
            let val = rpc_call(&self.transport, "deploy/reap", json!({})).await?;
            serde_json::from_value(val).map_err(|e| RuntimeError::Transport(e.to_string()))
        })
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn decode_hex(hex: &str) -> Result<Vec<u8>, String> {
    if !hex.len().is_multiple_of(2) {
        return Err("hex string length must be even".into());
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    let (chunks, _) = hex.as_bytes().as_chunks::<2>();
    for pair in chunks {
        let s = std::str::from_utf8(pair).map_err(|e| e.to_string())?;
        let byte = u8::from_str_radix(s, 16).map_err(|e| format!("invalid hex byte `{s}`: {e}"))?;
        out.push(byte);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bounded_lines_split_crlf_and_keep_a_final_unterminated_line() {
        let input: &[u8] = b"{\"a\":1}\r\n\n{\"b\":2}\nlast";
        let mut lines = BoundedLines::new(input, 64);
        assert_eq!(
            lines.next_line().await.unwrap().as_deref(),
            Some("{\"a\":1}")
        );
        assert_eq!(lines.next_line().await.unwrap().as_deref(), Some(""));
        assert_eq!(
            lines.next_line().await.unwrap().as_deref(),
            Some("{\"b\":2}")
        );
        assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("last"));
        assert_eq!(lines.next_line().await.unwrap(), None);
    }

    #[tokio::test]
    async fn bounded_lines_refuse_a_line_past_the_limit_even_without_a_newline() {
        let input = vec![b'x'; 1024];
        let mut lines = BoundedLines::new(&input[..], 100);
        let err = lines.next_line().await.unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }

    #[tokio::test]
    async fn bounded_lines_survive_cancellation_mid_line() {
        let (mut tx, rx) = tokio::io::duplex(64);
        let mut lines = BoundedLines::new(rx, 1024);
        tx.write_all(b"{\"half\":").await.unwrap();
        // The read is dropped while the line is incomplete; the partial bytes must remain.
        let pending = tokio::time::timeout(Duration::from_millis(20), lines.next_line()).await;
        assert!(pending.is_err());
        tx.write_all(b"true}\n").await.unwrap();
        assert_eq!(
            lines.next_line().await.unwrap().as_deref(),
            Some("{\"half\":true}")
        );
    }

    fn test_kernel(
        dir: &std::path::Path,
        scripted: Vec<Vec<crate::ProviderDelta>>,
    ) -> Arc<crate::LocalKernel> {
        Arc::new(crate::LocalKernel::new(
            crate::KernelConfig {
                workspace: dir.to_path_buf(),
                budget_limits: epicradle_types::BudgetLimits::default(),
                approval_mode: ApprovalMode::AskAllMutating,
                max_tokens: 2048,
            },
            epicradle_storage::EventStore::open_in_memory().unwrap(),
            epicradle_storage::CasStore::open(dir.join(".cas")).unwrap(),
            Arc::new(crate::MockProvider::scripted(scripted)),
            crate::ToolRegistry::with_builtins(),
            epicradle_harness::load_workspace_harness(dir).unwrap(),
        ))
    }

    #[tokio::test]
    async fn approve_waits_for_a_turn_that_has_not_registered_yet() {
        let registry = ApprovalRegistry::new();
        let active: ActiveTurns = Arc::new(Mutex::new(HashMap::new()));
        let sid = SessionId::new();
        let call_id = ToolCallId::new();
        let _turn = ActiveTurnGuard::register(&active, sid, CancellationToken::new()).unwrap();

        let waiter = {
            let (registry, active) = (registry.clone(), active.clone());
            tokio::spawn(async move { registry.take_waiting(call_id, Some(sid), &active).await })
        };
        // The approval arrives before the turn has registered its reply channel.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!waiter.is_finished());
        let (reply_tx, reply_rx) = ApprovalReplyTx::channel();
        registry.insert(call_id, (1, sid, PendingReply::Approval(reply_tx)));
        let PendingReply::Approval(sender) = waiter
            .await
            .unwrap()
            .expect("approval must be found once registered")
        else {
            panic!("an approval was registered");
        };
        sender.send(ApprovalDecision::Deny).unwrap();
        assert_eq!(
            reply_rx.await.unwrap(),
            ApprovalAnswer::from(ApprovalDecision::Deny)
        );
    }

    #[tokio::test]
    async fn approve_gives_up_at_once_when_no_turn_is_running() {
        let registry = ApprovalRegistry::new();
        let active: ActiveTurns = Arc::new(Mutex::new(HashMap::new()));
        let started = std::time::Instant::now();
        let found = registry
            .take_waiting(ToolCallId::new(), Some(SessionId::new()), &active)
            .await;
        assert!(found.is_none());
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn errors_get_stable_machine_readable_codes() {
        for (message, code) in [
            ("unknown daemon method `x`", RpcErrorCode::MethodNotFound),
            ("missing `session_id`", RpcErrorCode::InvalidParams),
            ("invalid `call_id`: bad", RpcErrorCode::InvalidParams),
            ("policy denied: no", RpcErrorCode::PolicyDenied),
            ("cancelled", RpcErrorCode::Cancelled),
            ("session already has an active turn", RpcErrorCode::Conflict),
            ("Planning failed: no model", RpcErrorCode::Planning),
            ("disk exploded", RpcErrorCode::Internal),
        ] {
            assert_eq!(RpcErrorCode::classify(message), code, "{message}");
            assert_eq!(RpcErrorCode::parse(code.as_str()), Some(code));
        }
        // A planning failure reaches the client as itself, with its text and no added prefix.
        let planning = RpcErrorCode::into_runtime_error(
            Some(RpcErrorCode::Planning),
            "Planning failed: no model",
        );
        assert!(matches!(planning, RuntimeError::Planning(_)));
        assert_eq!(planning.to_string(), "Planning failed: no model");
        let wire = rpc_response(&json!(7), Err("policy denied: nope".into()));
        // Old clients read `error`; new ones read `error_code`.
        assert_eq!(wire["error"], "policy denied: nope");
        assert_eq!(wire["error_code"], "policy_denied");
        assert!(matches!(
            parse_rpc_response(&wire),
            Err(RuntimeError::PolicyDenied(m)) if m == "nope"
        ));
        let bare = json!({ "id": 1, "error": "old daemon said no" });
        assert!(matches!(
            parse_rpc_response(&bare),
            Err(RuntimeError::Transport(m)) if m == "old daemon said no"
        ));
    }

    #[tokio::test]
    async fn the_mux_switch_needs_a_matching_ack_that_says_mux() {
        for (reply, ok) in [
            (r#"{"id":1,"result":{"mux":true}}"#, true),
            (r#"{"id":2,"result":{"mux":true}}"#, false),
            (r#"{"id":1,"result":{"mux":false}}"#, false),
            (r#"{"id":1,"error":"unknown method `daemon/mux`"}"#, false),
            ("not json", false),
        ] {
            let (mut client, mut server) = tokio::io::duplex(4096);
            let line = format!("{reply}\n");
            tokio::spawn(async move {
                let mut buf = [0u8; 256];
                let _ = server.read(&mut buf).await;
                server.write_all(line.as_bytes()).await.unwrap();
            });
            assert_eq!(switch_to_mux(&mut client).await.is_ok(), ok, "{reply}");
        }
    }

    #[test]
    fn open_approvals_are_those_of_the_last_turn_without_an_answer() {
        use epicradle_types::{EventId, TurnId};
        let sid = SessionId::new();
        let env = |seq: u64, kind: EventKind| EventEnvelope {
            seq,
            id: EventId::new(),
            session_id: sid,
            parent_seq: None,
            timestamp: Timestamp::now(),
            kind,
        };
        let turn = TurnId::new();
        let (old, answered, open) = (ToolCallId::new(), ToolCallId::new(), ToolCallId::new());
        let ask = |call_id| EventKind::ApprovalRequested {
            turn_id: turn,
            call_id,
            tool_name: "write_file".into(),
            reason: "r".into(),
            risk: epicradle_types::RiskLevel::Medium,
            intent: None,
            detail: None,
            suggested_prefix: None,
            access: None,
        };
        let events = vec![
            env(1, ask(old)),
            env(
                2,
                EventKind::TurnStarted {
                    turn_id: turn,
                    user_prompt: "go".into(),
                    images: Vec::new(),
                    refused: None,
                },
            ),
            env(3, ask(answered)),
            env(
                4,
                EventKind::ApprovalResolved {
                    turn_id: turn,
                    call_id: answered,
                    decision: ApprovalDecision::AllowOnce,
                    reason: None,
                },
            ),
            env(5, ask(open)),
        ];
        let found = open_approval_requests(events);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].seq, 5);
    }

    #[tokio::test]
    async fn a_lagging_subscriber_gets_the_events_it_missed_from_the_store() {
        let dir = tempfile::tempdir().unwrap();
        // One turn with far more live deltas than the broadcast channel holds.
        let mut script: Vec<crate::ProviderDelta> = (0..1500)
            .map(|i| crate::ProviderDelta::TextDelta(format!("t{i} ")))
            .collect();
        script.push(crate::ProviderDelta::Done(FinishReason::Stop));
        let kernel = test_kernel(dir.path(), vec![script]);
        let dyn_kernel: Arc<dyn KernelService> = kernel.clone();

        // A one-slot channel nobody reads from stalls the subscriber almost at once.
        let (tx, mut rx) = mpsc::channel::<Value>(1);
        let cancel = CancellationToken::new();
        let sub = tokio::spawn(run_event_subscription(
            dyn_kernel.clone(),
            dyn_kernel.subscribe(),
            Arc::new(Mutex::new(HashMap::new())),
            None,
            tx,
            cancel.clone(),
        ));
        // The subscription sees the session event, so the session counts as seen.
        let session = dyn_kernel.create_session("lag".into()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        dyn_kernel
            .submit_turn(session.id, "go".into(), CancellationToken::new(), None)
            .await
            .unwrap();

        let mut kinds = Vec::new();
        while let Ok(Some(line)) = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await {
            if let Some(kind) = line["event"]["kind"]["type"].as_str() {
                kinds.push(kind.to_owned());
            }
        }
        cancel.cancel();
        let _ = sub.await;
        assert!(
            kinds.iter().any(|k| k == "turn_started"),
            "the turn start fell out of the channel and must be replayed: {kinds:?}"
        );
        assert!(kinds.iter().any(|k| k == "assistant_message"), "{kinds:?}");
    }

    const FAST_BEAT: Heartbeat = Heartbeat {
        idle: Duration::from_millis(40),
        timeout: Duration::from_millis(80),
    };

    /// Reads requests from `peer` and answers each one with `reply(id)`, or stays silent on `None`.
    fn spawn_peer(
        peer: DuplexStream,
        reply: impl Fn(&Value) -> Option<Value> + Send + 'static,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let (read, mut write) = tokio::io::split(peer);
            let mut lines = BoundedLines::new(read, 1 << 16);
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(req) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if let Some(out) = reply(&req) {
                    let _ = write_line(&mut write, &out).await;
                }
            }
        })
    }

    #[tokio::test]
    async fn a_silent_peer_is_declared_dead_by_the_heartbeat() {
        let (client, peer) = tokio::io::duplex(4096);
        let _peer = spawn_peer(peer, |_| None);
        let session =
            MuxSession::start_with_heartbeat(Box::new(client), EventSinks::new(), FAST_BEAT);
        tokio::time::timeout(Duration::from_secs(3), session.dead.cancelled())
            .await
            .expect("a peer that never answers the ping must be declared dead");
        let err = session
            .request(1, "session/list", json!({}), None)
            .await
            .unwrap_err();
        assert!(matches!(err, RuntimeError::Transport(_)), "{err}");
    }

    #[tokio::test]
    async fn a_peer_that_answers_pings_stays_alive_even_with_an_error_reply() {
        for answer in [
            json!({ "result": { "pong": true } }),
            // A daemon that predates `daemon/ping` answers with an error. That is still alive.
            json!({ "error": "unknown method `daemon/ping`" }),
        ] {
            let (client, peer) = tokio::io::duplex(4096);
            let _peer = spawn_peer(peer, move |req| {
                let mut out = answer.clone();
                out["id"] = req["id"].clone();
                Some(out)
            });
            let session =
                MuxSession::start_with_heartbeat(Box::new(client), EventSinks::new(), FAST_BEAT);
            tokio::time::sleep(Duration::from_millis(600)).await;
            assert!(!session.dead.is_cancelled(), "a live peer was cut off");
        }
    }

    #[tokio::test]
    async fn an_error_reply_without_an_id_ends_the_connection_and_wakes_waiters() {
        let (client, peer) = tokio::io::duplex(4096);
        let _peer = spawn_peer(peer, |_| {
            Some(json!({ "id": null, "error": "parse error: bad", "error_code": "parse_error" }))
        });
        let session = MuxSession::start_with_heartbeat(
            Box::new(client),
            EventSinks::new(),
            Heartbeat {
                idle: Duration::from_secs(600),
                timeout: Duration::from_secs(600),
            },
        );
        let err = tokio::time::timeout(
            Duration::from_secs(3),
            session.request(1, "session/prompt", json!({}), None),
        )
        .await
        .expect("the waiter must fail fast, not wait for a reply that is never coming")
        .unwrap_err();
        assert!(matches!(err, RuntimeError::Transport(_)), "{err}");
        assert!(session.dead.is_cancelled());
    }

    #[tokio::test]
    async fn a_drop_time_cancel_still_reaches_the_daemon_when_the_connection_slot_is_busy() {
        let (seen_tx, mut seen_rx) = mpsc::unbounded_channel::<Value>();
        let peer_slot = Arc::new(Mutex::new(None::<DuplexStream>));
        let connector_slot = peer_slot.clone();
        let connector: StreamConnector = Arc::new(move || {
            let (client, peer) = tokio::io::duplex(1 << 16);
            *lock(&connector_slot) = Some(peer);
            Box::pin(async move { Ok(Box::new(client) as BoxedStream) })
        });
        let client = MuxClient::new(connector, EventSinks::new());
        let connecting = {
            let client = client.clone();
            tokio::spawn(async move { client.session().await.map(|_| ()) })
        };
        // Answer the subscription, then record every request the client sends.
        let peer = loop {
            if let Some(peer) = lock(&peer_slot).take() {
                break peer;
            }
            tokio::task::yield_now().await;
        };
        let _peer = spawn_peer(peer, move |req| {
            let _ = seen_tx.send(req.clone());
            (req["method"] == "events/subscribe")
                .then(|| json!({ "id": req["id"].clone(), "result": { "subscribed": true } }))
        });
        connecting.await.unwrap().unwrap();

        // Another call holds the connection slot at the moment the call is dropped.
        let busy = client.session.lock().await;
        client.queue_cancel_request(42);
        drop(busy);

        let cancel = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let req = seen_rx.recv().await.expect("peer stopped");
                if req["method"] == "daemon/cancel_request" {
                    break req;
                }
            }
        })
        .await
        .expect("the cancel must be sent once the slot is free, not dropped");
        assert_eq!(cancel["params"]["id"], 42);
    }

    #[tokio::test]
    async fn control_methods_have_their_own_pool_and_ping_is_one_of_them() {
        assert!(is_control_method("session/cancel"));
        assert!(is_control_method("session/approve"));
        assert!(is_control_method("daemon/ping"));
        assert!(!is_control_method("session/prompt"));
    }

    #[tokio::test]
    async fn tcp_clients_switch_keepalive_on_and_the_helper_works_for_servers() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client = connect_tcp_authenticated(&addr.to_string(), None)
            .await
            .unwrap();
        assert!(socket2::SockRef::from(&client).keepalive().unwrap());
        let (server, _) = listener.accept().await.unwrap();
        assert!(!socket2::SockRef::from(&server).keepalive().unwrap());
        enable_tcp_keepalive(&server);
        assert!(socket2::SockRef::from(&server).keepalive().unwrap());
    }
}
