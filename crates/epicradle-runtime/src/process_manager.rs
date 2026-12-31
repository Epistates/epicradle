//! Managed background process runner with scrubbed env, ring-buffer output, process-group
//! signaling, and `Drop` cleanup (`#![forbid(unsafe_code)]`).

use epicradle_types::sync::lock;
use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use epicradle_policy::SecretRedactor;

use epicradle_sandbox::runner::ShellProcessGroup;
use epicradle_types::{SessionId, ToolDefinition, ToolOutput, TrustLevel};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin};
use tokio::sync::{Mutex as AsyncMutex, oneshot, watch};

use crate::error::RuntimeError;
use crate::tools::{
    Tool, ToolContext, ToolExecution, ToolFuture, resolve_workspace_path, truncate_output,
};

const MAX_CONCURRENT_PROCESSES: usize = 8;
const MAX_EXITED_PROCESSES: usize = 64;
const MAX_OUTPUT_RING_BYTES: usize = 64 * 1024;
const DEFAULT_TAIL_BYTES: usize = 8 * 1024;
const OUTPUT_POLL_INTERVAL: Duration = Duration::from_millis(20);
/// The longest a `read` waits for output or an exit.
const MAX_READ_WAIT_MS: u64 = 120_000;
/// After new output arrives, a read waits this long for more before it returns, so a burst of
/// lines comes back as one result.
const OUTPUT_SETTLE: Duration = Duration::from_millis(250);
/// A read never delays its answer more than this after the first new output.
const OUTPUT_SETTLE_MAX: Duration = Duration::from_secs(2);

/// Lifecycle state of a managed background process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ProcessStatus {
    /// Process is still alive.
    Running,
    /// Process terminated with an OS exit code.
    Exited { code: i32 },
}

/// Snapshot metadata returned for a tracked background process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessSummary {
    /// Stable short identifier (e.g. `proc-...`).
    pub process_id: String,
    /// Operator/agent label.
    pub label: String,
    /// Command string passed to the shell.
    pub command: String,
    /// Working directory inside the workspace.
    pub cwd: PathBuf,
    /// OS process identifier (also Unix PGID when spawned with `process_group(0)`).
    pub pid: Option<u32>,
    /// Current lifecycle state.
    pub state: ProcessStatus,
    /// Bytes currently retained in the output ring buffer.
    pub buffered_bytes: usize,
}

struct ManagedProcess {
    id: String,
    /// Session that started the process. Only that session can see, read, write to or stop it.
    owner: Option<SessionId>,
    label: String,
    command: String,
    cwd: PathBuf,
    pid: Option<u32>,
    stop: Mutex<Option<oneshot::Sender<()>>>,
    stdin: Arc<AsyncMutex<Option<ChildStdin>>>,
    output: Arc<Mutex<VecDeque<u8>>>,
    /// Bytes the process has ever written.
    written: Arc<AtomicU64>,
    /// Bytes written as of the last read, so a read can tell what is new.
    seen: AtomicU64,
    status: watch::Receiver<ProcessStatus>,
}

/// Kernel-scoped registry of managed background processes with guaranteed process-group reaping.
#[derive(Default)]
pub struct BackgroundProcessManager {
    procs: AsyncMutex<BTreeMap<String, Arc<ManagedProcess>>>,
}

impl BackgroundProcessManager {
    /// Creates an empty background process manager.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts a background process that no session owns (host use, not the `bg_process` tool).
    /// See [`Self::start_as`].
    pub async fn start(
        &self,
        workspace_root: &Path,
        command: &str,
        label: Option<&str>,
        cwd_rel: Option<&str>,
    ) -> Result<ProcessSummary, RuntimeError> {
        self.start_as(None, workspace_root, command, label, cwd_rel)
            .await
    }

    /// Reads from an unowned process. See [`Self::read_as`].
    pub async fn read(
        &self,
        process_id: &str,
        tail_bytes: usize,
        wait_ms: u64,
    ) -> Result<(ProcessSummary, String), RuntimeError> {
        self.read_as(None, process_id, tail_bytes, wait_ms).await
    }

    /// Writes to an unowned process. See [`Self::write_as`].
    pub async fn write(
        &self,
        process_id: &str,
        input: &str,
    ) -> Result<ProcessSummary, RuntimeError> {
        self.write_as(None, process_id, input).await
    }

    /// Stops an unowned process. See [`Self::stop_as`].
    pub async fn stop(&self, process_id: &str) -> Result<(ProcessSummary, String), RuntimeError> {
        self.stop_as(None, process_id).await
    }

    /// Lists unowned processes. See [`Self::list_as`].
    pub async fn list(&self) -> Vec<ProcessSummary> {
        self.list_as(None).await
    }

    /// Starts a scrubbed background shell process isolated in its own process group, owned by
    /// `owner`. The process is invisible to every other owner.
    pub async fn start_as(
        &self,
        owner: Option<SessionId>,
        workspace_root: &Path,
        command: &str,
        label: Option<&str>,
        cwd_rel: Option<&str>,
    ) -> Result<ProcessSummary, RuntimeError> {
        self.start_with_roots(owner, workspace_root, command, label, cwd_rel, &[])
            .await
    }

    /// Like [`Self::start_as`], with more folders the process may write to (folders the user
    /// allowed for writing). The sandbox is rooted at the workspace, as for `shell`; `cwd_rel`
    /// only says where the command starts.
    pub async fn start_with_roots(
        &self,
        owner: Option<SessionId>,
        workspace_root: &Path,
        command: &str,
        label: Option<&str>,
        cwd_rel: Option<&str>,
        extra_write_roots: &[PathBuf],
    ) -> Result<ProcessSummary, RuntimeError> {
        let trimmed = command.trim();
        if trimmed.is_empty() {
            return Err(RuntimeError::Tool("`command` cannot be empty".into()));
        }

        let cwd = if let Some(rel) = cwd_rel.map(str::trim).filter(|s| !s.is_empty()) {
            let (dir, clean) = resolve_workspace_path(workspace_root, rel, true)?;
            if !dir.is_dir() {
                return Err(RuntimeError::Tool(format!(
                    "working directory `{clean}` does not exist"
                )));
            }
            dir
        } else {
            workspace_root.to_path_buf()
        };

        // Keep admission and registration atomic. No await while the registry is held.
        let mut processes = self.procs.lock().await;
        let exited: Vec<_> = processes
            .iter()
            .filter(|(_, p)| matches!(*p.status.borrow(), ProcessStatus::Exited { .. }))
            .map(|(id, _)| id.clone())
            .collect();
        if processes.len() - exited.len() >= MAX_CONCURRENT_PROCESSES {
            return Err(RuntimeError::Tool(format!(
                "background process limit reached ({MAX_CONCURRENT_PROCESSES} running), stop one before starting another"
            )));
        }
        let excess = exited.len().saturating_sub(MAX_EXITED_PROCESSES);
        for id in exited.into_iter().take(excess) {
            processes.remove(&id);
        }

        let starts_elsewhere = std::fs::canonicalize(workspace_root).is_ok_and(|root| root != cwd);
        let line = if starts_elsewhere {
            format!(
                "cd -- {} && {trimmed}",
                crate::tools::posix_single_quote(&cwd.to_string_lossy())
            )
        } else {
            trimmed.to_owned()
        };
        let (mut cmd, _) = epicradle_sandbox::runner::shell_command_with_roots(
            workspace_root,
            &line,
            epicradle_sandbox::SandboxMode::WorkspaceWrite,
            &epicradle_sandbox::EgressPolicy::deny_all(),
            true,
            extra_write_roots,
        )
        .map_err(|e| RuntimeError::Tool(e.to_string()))?;
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .map_err(|e| RuntimeError::Tool(format!("failed to spawn background process: {e}")))?;
        let pid = child.id();
        let stdin = Arc::new(AsyncMutex::new(child.stdin.take()));
        let output = Arc::new(Mutex::new(VecDeque::with_capacity(4096)));
        let written = Arc::new(AtomicU64::new(0));
        let (stop, rx) = oneshot::channel();
        let (status_tx, status) = watch::channel(ProcessStatus::Running);
        let group = ShellProcessGroup::for_child(&child);
        tokio::spawn(supervise(
            child,
            group,
            rx,
            status_tx,
            stdin.clone(),
            output.clone(),
            written.clone(),
        ));

        let id = format!(
            "proc-{}",
            epicradle_types::EventId::new()
                .to_string()
                .to_ascii_lowercase()
        );
        let proc_entry = Arc::new(ManagedProcess {
            id: id.clone(),
            owner,
            label: label
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("bg")
                .to_owned(),
            command: trimmed.to_owned(),
            cwd,
            pid,
            stop: Mutex::new(Some(stop)),
            stdin,
            output,
            written,
            seen: AtomicU64::new(0),
            status,
        });

        processes.insert(id, Arc::clone(&proc_entry));

        Ok(summarize_entry(&proc_entry))
    }

    /// Reads recent redacted output from `process_id`. With `wait_ms` (at most two minutes) it
    /// waits until the process exits or writes something it has not written to an earlier read,
    /// then returns, so one call waits out a build. Without new output it waits the full time.
    pub async fn read_as(
        &self,
        owner: Option<SessionId>,
        process_id: &str,
        tail_bytes: usize,
        wait_ms: u64,
    ) -> Result<(ProcessSummary, String), RuntimeError> {
        let entry = self.get_entry(owner, process_id).await?;
        let started = tokio::time::Instant::now();
        let deadline = started + Duration::from_millis(wait_ms.min(MAX_READ_WAIT_MS));
        let running = || matches!(*entry.status.borrow(), ProcessStatus::Running);
        let fresh = || entry.written.load(Ordering::Acquire) > entry.seen.load(Ordering::Acquire);
        let mut first_new: Option<tokio::time::Instant> = None;
        let mut last_size = entry.written.load(Ordering::Acquire);
        let mut quiet_since = started;
        while wait_ms > 0 && running() {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break;
            }
            if fresh() {
                let first = *first_new.get_or_insert(now);
                let size = entry.written.load(Ordering::Acquire);
                if size != last_size {
                    last_size = size;
                    quiet_since = now;
                }
                if now.duration_since(quiet_since) >= OUTPUT_SETTLE
                    || now.duration_since(first) >= OUTPUT_SETTLE_MAX
                {
                    break;
                }
            }
            tokio::time::sleep(OUTPUT_POLL_INTERVAL.min(deadline - now)).await;
        }
        entry
            .seen
            .store(entry.written.load(Ordering::Acquire), Ordering::Release);
        let tail = read_ring_tail(&entry.output, tail_bytes.clamp(256, MAX_OUTPUT_RING_BYTES));
        let redacted = SecretRedactor::redact(&tail).text;
        Ok((summarize_entry(&entry), redacted))
    }

    /// Writes `input` to `process_id`'s piped stdin and flushes immediately.
    pub async fn write_as(
        &self,
        owner: Option<SessionId>,
        process_id: &str,
        input: &str,
    ) -> Result<ProcessSummary, RuntimeError> {
        let entry = self.get_entry(owner, process_id).await?;
        if !matches!(*entry.status.borrow(), ProcessStatus::Running) {
            return Err(RuntimeError::Tool(format!(
                "background process `{process_id}` has already exited"
            )));
        }
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut guard = entry.stdin.lock().await;
            let stdin = guard.as_mut().ok_or_else(|| {
                RuntimeError::Tool(format!(
                    "stdin closed for background process '{process_id}'"
                ))
            })?;
            stdin
                .write_all(input.as_bytes())
                .await
                .map_err(|e| RuntimeError::Tool(format!("stdin write failed: {e}")))?;
            stdin
                .flush()
                .await
                .map_err(|e| RuntimeError::Tool(format!("stdin flush failed: {e}")))
        })
        .await
        .map_err(|_| RuntimeError::Tool("stdin timed out, partial delivery possible".into()))??;
        Ok(summarize_entry(&entry))
    }

    /// Gracefully terminates (`SIGTERM` -> `SIGKILL`) `process_id`'s process group and returns final output.
    pub async fn stop_as(
        &self,
        owner: Option<SessionId>,
        process_id: &str,
    ) -> Result<(ProcessSummary, String), RuntimeError> {
        let entry = self.get_entry(owner, process_id).await?;
        let mut status = entry.status.clone();
        if let Some(stop) = lock(&entry.stop).take() {
            let _ = stop.send(());
        }
        tokio::time::timeout(
            Duration::from_secs(5),
            status.wait_for(|s| matches!(s, ProcessStatus::Exited { .. })),
        )
        .await
        .map_err(|_| RuntimeError::Tool("background process termination timed out".into()))?
        .map_err(|_| RuntimeError::Tool("background process supervisor stopped".into()))?;
        let tail = read_ring_tail(&entry.output, DEFAULT_TAIL_BYTES);
        let redacted = SecretRedactor::redact(&tail).text;
        Ok((summarize_entry(&entry), redacted))
    }

    /// Returns status summaries for the background processes `owner` started.
    pub async fn list_as(&self, owner: Option<SessionId>) -> Vec<ProcessSummary> {
        let entries: Vec<Arc<ManagedProcess>> = self
            .procs
            .lock()
            .await
            .values()
            .filter(|p| p.owner == owner)
            .cloned()
            .collect();
        entries.iter().map(|e| summarize_entry(e)).collect()
    }

    async fn get_entry(
        &self,
        owner: Option<SessionId>,
        process_id: &str,
    ) -> Result<Arc<ManagedProcess>, RuntimeError> {
        let clean = process_id.trim();
        // Another owner's process is reported as unknown, so its id is not confirmed to exist.
        self.procs
            .lock()
            .await
            .get(clean)
            .filter(|p| p.owner == owner)
            .cloned()
            .ok_or_else(|| RuntimeError::Tool(format!("unknown background process `{clean}`")))
    }
}

// The registry owns the only stop sender. Dropping it requests immediate cleanup.
// This task owns the child until reaped, including natural exits with no later read.
async fn supervise(
    mut child: Child,
    group: ShellProcessGroup,
    stop: oneshot::Receiver<()>,
    status: watch::Sender<ProcessStatus>,
    stdin: Arc<AsyncMutex<Option<ChildStdin>>>,
    output: Arc<Mutex<VecDeque<u8>>>,
    written: Arc<AtomicU64>,
) {
    let mut readers = tokio::task::JoinSet::new();
    if let Some(out) = child.stdout.take() {
        readers.spawn(ring_reader(out, output.clone(), written.clone()));
    }
    if let Some(err) = child.stderr.take() {
        readers.spawn(ring_reader(err, output, written));
    }
    // Wait for the leader to exit WITHOUT reaping it. While it is a zombie, its pid (and so
    // the process group id) cannot be reused, so killing the group below can only reach our own
    // descendants. Reaping first would leave a window where `kill(-pgid)` hits a stranger.
    let mut zombie = child
        .id()
        .map(|pid| tokio::task::spawn_blocking(move || wait_for_exit_without_reaping(pid)));
    let result = if let Some(zombie) = zombie.as_mut() {
        let observed = tokio::select! {
            seen = &mut *zombie => seen.unwrap_or(false),
            request = stop => {
                if request.is_ok() {
                    group.terminate();
                    if let Ok(seen) = tokio::time::timeout(Duration::from_millis(300), &mut *zombie).await {
                        seen.unwrap_or(false)
                    } else {
                        let _ = child.start_kill();
                        (&mut *zombie).await.unwrap_or(false)
                    }
                } else {
                    let _ = child.start_kill();
                    (&mut *zombie).await.unwrap_or(false)
                }
            }
        };
        if observed {
            // Kill whatever the leader left behind, then reap it.
            drop(group);
            child.wait().await
        } else {
            // Could not observe the exit without reaping; fall back to a plain wait.
            let result = child.wait().await;
            drop(group);
            result
        }
    } else {
        let result = child.wait().await;
        drop(group);
        result
    };
    // Drop the child before waiting on any writer blocked by a full pipe.
    drop(child);
    *stdin.lock().await = None;
    let _ = tokio::time::timeout(Duration::from_millis(500), async {
        while readers.join_next().await.is_some() {}
    })
    .await;
    let code = result.ok().and_then(|s| s.code()).unwrap_or(-1);
    let _ = status.send(ProcessStatus::Exited { code });
}

/// Blocks until `pid` has exited, leaving it unreaped. Returns `false` when that cannot be
/// observed (the caller then waits the ordinary way).
fn wait_for_exit_without_reaping(pid: u32) -> bool {
    use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};
    let Some(pid) = i32::try_from(pid).ok().and_then(Pid::from_raw) else {
        return false;
    };
    loop {
        match waitid(
            WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
        ) {
            Ok(Some(_)) => return true,
            Err(rustix::io::Errno::INTR) => {}
            Ok(None) | Err(_) => return false,
        }
    }
}

fn summarize_entry(entry: &ManagedProcess) -> ProcessSummary {
    ProcessSummary {
        process_id: entry.id.clone(),
        label: entry.label.clone(),
        command: entry.command.clone(),
        cwd: entry.cwd.clone(),
        pid: entry.pid,
        state: *entry.status.borrow(),
        buffered_bytes: lock(&entry.output).len(),
    }
}

async fn ring_reader<R: AsyncRead + Unpin>(
    mut reader: R,
    ring: Arc<Mutex<VecDeque<u8>>>,
    written: Arc<AtomicU64>,
) {
    let mut buf = [0u8; 4096];
    while let Ok(n) = reader.read(&mut buf).await {
        if n == 0 {
            break;
        }
        let mut guard = lock(&ring);
        let discard = (guard.len() + n).saturating_sub(MAX_OUTPUT_RING_BYTES);
        guard.drain(..discard);
        guard.extend(&buf[..n]);
        written.fetch_add(n as u64, Ordering::Release);
    }
}

fn read_ring_tail(ring: &Mutex<VecDeque<u8>>, tail_bytes: usize) -> String {
    let guard = lock(ring);
    let skip = guard.len().saturating_sub(tail_bytes);
    let collected: Vec<u8> = guard.iter().skip(skip).copied().collect();
    String::from_utf8_lossy(&collected).into_owned()
}

/// Built-in kernel tool for starting, inspecting, writing stdin to, and stopping background processes.
pub struct BgProcessTool;

impl Tool for BgProcessTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "bg_process".into(),
            description: "Run long jobs and servers in the background, inside the same OS sandbox as `shell` (no network). Actions: `start` (returns a `process_id`), `read` (the latest output and whether the process is still running), `write` (send text to its stdin), `stop`, `list`. To wait for a build or a test run, call `read` with a large `wait_ms` (up to 120000): it returns as soon as the process exits or prints new output, so one call replaces many short waits; call it again to keep waiting. Processes belong to this session and are stopped when it ends.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["start", "read", "write", "stop", "list"] },
                    "command": { "type": "string", "description": "Shell command to launch (required for action=start)" },
                    "label": { "type": "string", "description": "Optional short label (action=start)" },
                    "cwd": { "type": "string", "description": "Optional workspace-relative working directory (action=start)" },
                    "process_id": { "type": "string", "description": "Background process ID returned by start (required for read/write/stop)" },
                    "input": { "type": "string", "description": "Text written to stdin (required for action=write)" },
                    "tail_bytes": { "type": "integer", "minimum": 256, "maximum": 65536, "description": "Maximum tail output bytes (action=read)" },
                    "wait_ms": { "type": "integer", "minimum": 0, "maximum": 120_000, "description": "Wait up to this many milliseconds for the process to exit or print new output, and return as soon as either happens (action=read)" }
                },
                "required": ["action"]
            }),
            read_only: false,
        }
    }

    fn execute<'a>(&'a self, ctx: &'a ToolContext, args: Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let Some(ref mgr) = ctx.processes else {
                return Err(RuntimeError::Tool(
                    "background process manager unavailable in this context".into(),
                ));
            };
            let action = args
                .get("action")
                .and_then(Value::as_str)
                .map(str::trim)
                .ok_or_else(|| RuntimeError::Tool("missing `action`".into()))?;

            let text = match action {
                "start" => {
                    let cmd = args
                        .get("command")
                        .and_then(Value::as_str)
                        .ok_or_else(|| RuntimeError::Tool("missing `command` for start".into()))?;
                    let label = args.get("label").and_then(Value::as_str);
                    let cwd = args.get("cwd").and_then(Value::as_str);
                    let summary = mgr
                        .start_with_roots(
                            ctx.session_id,
                            &ctx.workspace_root,
                            cmd,
                            label,
                            cwd,
                            &ctx.extra_write_roots,
                        )
                        .await?;
                    serde_json::to_string_pretty(&summary).unwrap_or_else(|_| "{}".into())
                }
                "read" => {
                    let pid = args
                        .get("process_id")
                        .and_then(Value::as_str)
                        .ok_or_else(|| RuntimeError::Tool("missing `process_id`".into()))?;
                    let tail =
                        args.get("tail_bytes")
                            .and_then(Value::as_u64)
                            .unwrap_or(DEFAULT_TAIL_BYTES as u64) as usize;
                    let wait_ms = args.get("wait_ms").and_then(Value::as_u64).unwrap_or(0);
                    let (summary, output) = mgr.read_as(ctx.session_id, pid, tail, wait_ms).await?;
                    let mut s =
                        serde_json::to_string_pretty(&summary).unwrap_or_else(|_| "{}".into());
                    let _ = write!(s, "\n\n[output]\n{output}");
                    s
                }
                "write" => {
                    let pid = args
                        .get("process_id")
                        .and_then(Value::as_str)
                        .ok_or_else(|| RuntimeError::Tool("missing `process_id`".into()))?;
                    let input = args
                        .get("input")
                        .and_then(Value::as_str)
                        .ok_or_else(|| RuntimeError::Tool("missing `input`".into()))?;
                    let summary = mgr.write_as(ctx.session_id, pid, input).await?;
                    serde_json::to_string_pretty(&summary).unwrap_or_else(|_| "{}".into())
                }
                "stop" => {
                    let pid = args
                        .get("process_id")
                        .and_then(Value::as_str)
                        .ok_or_else(|| RuntimeError::Tool("missing `process_id`".into()))?;
                    let (summary, output) = mgr.stop_as(ctx.session_id, pid).await?;
                    let mut s =
                        serde_json::to_string_pretty(&summary).unwrap_or_else(|_| "{}".into());
                    let _ = write!(s, "\n\n[final output]\n{output}");
                    s
                }
                "list" => {
                    let list = mgr.list_as(ctx.session_id).await;
                    serde_json::to_string_pretty(&json!({ "processes": list }))
                        .unwrap_or_else(|_| "{}".into())
                }
                other => {
                    return Err(RuntimeError::Tool(format!(
                        "unsupported bg_process action `{other}`"
                    )));
                }
            };

            Ok(ToolExecution {
                output: ToolOutput {
                    content: truncate_output(text),
                    is_error: false,
                    trust: TrustLevel::WorkspaceData,
                    diff: None,
                    images: Vec::new(),
                },
                snapshots: Vec::new(),
            })
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn output_ring_keeps_only_the_newest_bytes() {
        let ring = Arc::new(Mutex::new(VecDeque::new()));
        let mut data = vec![b'a'; MAX_OUTPUT_RING_BYTES * 4 + 100];
        data.extend_from_slice(b"last");
        ring_reader(&data[..], ring.clone(), Arc::default()).await;
        assert_eq!(lock(&ring).len(), MAX_OUTPUT_RING_BYTES);
        assert_eq!(read_ring_tail(&ring, 4), "last");
    }

    #[tokio::test]
    async fn supervisor_reaps_natural_exit_stop_and_lost_owner() {
        for action in ["natural", "stop", "drop"] {
            // Fixed test children exercise the supervisor independently of OS sandbox availability.
            let mut cmd = if action == "natural" {
                let mut c = epicradle_types::process::command("/bin/echo");
                c.arg("complete");
                c
            } else {
                let mut c = epicradle_types::process::command("/bin/sleep");
                c.arg("30");
                c
            };
            let mut child = cmd
                .env_clear()
                .process_group(0)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let stdin = Arc::new(AsyncMutex::new(child.stdin.take()));
            let output = Arc::new(Mutex::new(VecDeque::new()));
            let (stop, rx) = oneshot::channel();
            let (tx, status) = watch::channel(ProcessStatus::Running);
            let group = ShellProcessGroup::for_child(&child);
            let task = tokio::spawn(supervise(
                child,
                group,
                rx,
                tx,
                stdin.clone(),
                output.clone(),
                Arc::default(),
            ));
            let mut writer = None;
            if action == "stop" {
                let mut pipe = stdin.lock().await.take().unwrap();
                writer = Some(tokio::spawn(async move {
                    pipe.write_all(&vec![0; 2 * 1024 * 1024]).await
                }));
                tokio::task::yield_now().await;
                stop.send(()).unwrap();
            } else if action == "drop" {
                drop(stop);
            }
            tokio::time::timeout(Duration::from_secs(3), task)
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(*status.borrow(), ProcessStatus::Exited { .. }));
            assert!(stdin.lock().await.is_none());
            if action == "natural" {
                assert_eq!(read_ring_tail(&output, 128), "complete\n");
            }
            if let Some(writer) = writer {
                assert!(writer.await.unwrap().is_err());
            }
        }
    }
}
