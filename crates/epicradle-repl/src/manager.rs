//! The session manager: one REPL per agent (and language), each on its own thread, with
//! permissions, audit and host-call serving.
//!
//! The manager is the only place that decides what a host call may do. An engine asks by name and
//! by value; the manager checks the REPL's current [`PermissionSet`], translates the call to a
//! tool request, and hands it to a [`ToolHost`]. In epiCradle the `ToolHost` is the kernel's tool
//! path, so the request meets the same Cedar policy, approval and taint handling as a call the
//! model made itself. The manager adds a level on top; it never takes one away from the kernel.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use epicradle_plugin::{BoxFuture, PluginRegistry, Registrar};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{mpsc as tokio_mpsc, oneshot};

use crate::engine::{
    BackendInfo, CancelToken, ErrorKind, EvalControl, EvalError, EvalOutcome, EvalRequest,
    GlobalInfo, HostBridge, HostCallError, HostErrorKind, ReplError, ReplFactory, ReplSession,
    SessionConfig, SharedHost,
};
use crate::limits::ReplLimits;
use crate::permission::{
    HostFunctionSpec, PermissionKind, PermissionSet, ReplPermission, Resolved, ResultShape,
};

/// Language used when a call names none.
pub const DEFAULT_LANGUAGE: &str = "javascript";

const AUDIT_CAP: usize = 200;

/// What a [`ToolHost`] returns for a tool call.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct ToolHostReply {
    /// Output text, already redacted by the kernel.
    pub content: String,
    /// Whether the tool failed or was denied.
    pub is_error: bool,
    /// Whether the content came from outside the workspace (taints the session).
    pub untrusted: bool,
}

impl ToolHostReply {
    /// A reply.
    pub fn new(content: impl Into<String>, is_error: bool, untrusted: bool) -> Self {
        Self {
            content: content.into(),
            is_error,
            untrusted,
        }
    }
}

/// Runs a tool call for the REPL. The implementation decides whether the call is allowed.
pub trait ToolHost: Send + Sync {
    /// Runs `tool` with `arguments`. A denial or a failure is a reply with `is_error` set.
    fn call_tool<'a>(&'a self, tool: &'a str, arguments: Value) -> BoxFuture<'a, ToolHostReply>;
}

/// Identifies a REPL: the agent (a chat or worker session id) and the language.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ReplKey {
    /// Agent id: the session id of the main chat or of a worker.
    pub agent: String,
    /// Language id.
    pub language: String,
}

impl ReplKey {
    /// A key.
    pub fn new(agent: impl Into<String>, language: impl Into<String>) -> Self {
        Self {
            agent: agent.into(),
            language: language.into(),
        }
    }
}

/// One audit line of a REPL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AuditRecord {
    /// Unix milliseconds.
    pub at_ms: u64,
    /// `created`, `grant`, `revoke`, `reset`, `host_call`, `host_denied`, `stopped`, `tainted`.
    pub event: String,
    /// Details.
    pub detail: String,
}

/// A snapshot of one REPL.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ReplStatus {
    /// Agent id.
    pub agent: String,
    /// Language id.
    pub language: String,
    /// The backend.
    pub backend: BackendInfo,
    /// Held permissions (always starts with `compute`).
    pub permissions: Vec<ReplPermission>,
    /// Host functions injected right now.
    pub injected: Vec<HostFunctionSpec>,
    /// Globals the engine last reported.
    pub globals: Vec<GlobalInfo>,
    /// Limits.
    pub limits: ReplLimits,
    /// Evaluations run.
    pub evals: u64,
    /// Host calls served.
    pub host_calls: u64,
    /// Times the context was reset.
    pub resets: u64,
    /// Whether an eval is running.
    pub running: bool,
    /// Whether the REPL's state may hold content from outside the workspace. Set by the first
    /// untrusted host reply and kept until the state is reset: a later eval can read what an
    /// earlier one stored.
    #[serde(default)]
    pub tainted: bool,
    /// Unix milliseconds when it was created.
    pub created_ms: u64,
    /// Message of the last failed eval, if any.
    pub last_error: Option<String>,
    /// Audit trail, oldest first (bounded).
    pub audit: Vec<AuditRecord>,
}

/// The result of an `eval` through the manager.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct EvalReport {
    /// The engine's outcome, after the manager enforced the output caps again.
    pub outcome: EvalOutcome,
    /// Whether this eval, or any earlier eval since the last reset, got content from outside the
    /// workspace through a host call. The caller must treat the whole result as untrusted then:
    /// the REPL's variables outlive an eval, so a clean-looking eval can still print old data.
    pub saw_untrusted: bool,
}

struct HandleState {
    permissions: PermissionSet,
    injected: Vec<HostFunctionSpec>,
    globals: Vec<GlobalInfo>,
    evals: u64,
    host_calls: u64,
    resets: u64,
    running: bool,
    tainted: bool,
    /// Permissions changed while an eval held the session: the engine's injected host functions
    /// are re-synced when the next eval starts. Enforcement does not wait for this, because every
    /// host call is checked against `permissions` on the host side.
    functions_stale: bool,
    last_error: Option<String>,
    audit: VecDeque<AuditRecord>,
}

impl HandleState {
    fn note(&mut self, event: &str, detail: impl Into<String>) {
        if self.audit.len() >= AUDIT_CAP {
            self.audit.pop_front();
        }
        self.audit.push_back(AuditRecord {
            at_ms: now_ms(),
            event: event.into(),
            detail: detail.into(),
        });
    }
}

struct PendingCall {
    function: String,
    arguments: Value,
    reply: std_mpsc::Sender<Result<Value, HostCallError>>,
}

struct ChannelBridge {
    tx: tokio_mpsc::UnboundedSender<PendingCall>,
    control: Arc<EvalControl>,
    calls: AtomicU32,
}

impl HostBridge for ChannelBridge {
    fn call(&self, function: &str, arguments: Value) -> Result<Value, HostCallError> {
        let used = self.calls.fetch_add(1, Ordering::SeqCst);
        if used >= self.control.limits().host_calls {
            return Err(HostCallError::new(
                HostErrorKind::Budget,
                format!(
                    "host call budget of {} per eval is used up",
                    self.control.limits().host_calls
                ),
            ));
        }
        let (reply, answer) = std_mpsc::channel();
        let call = PendingCall {
            function: function.to_owned(),
            arguments,
            reply,
        };
        if self.tx.send(call).is_err() {
            return Err(HostCallError::new(HostErrorKind::Cancelled, "host is gone"));
        }
        loop {
            match answer.recv_timeout(Duration::from_millis(25)) {
                Ok(result) => return result,
                Err(std_mpsc::RecvTimeoutError::Timeout) => {
                    if self.control.cancel_token().is_cancelled() {
                        return Err(HostCallError::new(
                            HostErrorKind::Cancelled,
                            "evaluation cancelled",
                        ));
                    }
                }
                Err(std_mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(HostCallError::new(
                        HostErrorKind::Cancelled,
                        "host stopped answering",
                    ));
                }
            }
        }
    }
}

enum Command {
    Eval {
        request: EvalRequest,
        control: Arc<EvalControl>,
        bridge: SharedHost,
        done: oneshot::Sender<(EvalOutcome, Vec<GlobalInfo>)>,
    },
    Reset {
        done: oneshot::Sender<Result<Vec<GlobalInfo>, ReplError>>,
    },
    SetHostFunctions {
        functions: Vec<HostFunctionSpec>,
        done: oneshot::Sender<Result<Vec<GlobalInfo>, ReplError>>,
    },
}

struct Handle {
    info: BackendInfo,
    limits: ReplLimits,
    created_ms: u64,
    commands: std_mpsc::Sender<Command>,
    state: Arc<Mutex<HandleState>>,
    gate: tokio::sync::Mutex<()>,
    current_cancel: Mutex<Option<CancelToken>>,
}

/// Stops an evaluation whose `eval` future was dropped before it finished.
struct EvalDropGuard<'a> {
    handle: &'a Handle,
    cancel: CancelToken,
    armed: bool,
}

impl Drop for EvalDropGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // The engine thread notices the token at its next tick or host call.
        self.cancel.cancel();
        *lock(&self.handle.current_cancel) = None;
        let mut state = lock(&self.handle.state);
        state.running = false;
        state.note("stopped", "the caller gave up on the evaluation");
    }
}

/// Resolves once `cancel` is set. The token is a flag, so this polls it.
async fn wait_cancelled(cancel: &CancelToken) {
    while !cancel.is_cancelled() {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

impl Drop for Handle {
    fn drop(&mut self) {
        // Stop a running evaluation; the thread exits when the command channel closes.
        if let Some(token) = lock(&self.current_cancel).as_ref() {
            token.cancel();
        }
    }
}

#[allow(clippy::needless_pass_by_value)] // moved into the thread that runs it
fn session_thread(
    factory: Arc<dyn ReplFactory>,
    config: SessionConfig,
    commands: std_mpsc::Receiver<Command>,
    started: oneshot::Sender<Result<(), ReplError>>,
) {
    let mut session = match factory.create(&config) {
        Ok(session) => {
            let _ = started.send(Ok(()));
            session
        }
        Err(err) => {
            let _ = started.send(Err(err));
            return;
        }
    };
    let mut host_functions: Vec<HostFunctionSpec> = Vec::new();
    while let Ok(command) = commands.recv() {
        match command {
            Command::Eval {
                request,
                control,
                bridge,
                done,
            } => {
                let ran = catch_unwind(AssertUnwindSafe(|| {
                    let outcome = session.eval(&request, control, bridge);
                    (outcome, session.globals())
                }));
                #[allow(clippy::single_match_else)] // the error arm restarts the session
                let result = match ran {
                    Ok(result) => result,
                    Err(_) => {
                        // A backend panic: say so, and start from a clean session.
                        let fresh = factory.create(&config);
                        let globals = match fresh {
                            Ok(mut fresh_session) => {
                                let _ = fresh_session.set_host_functions(&host_functions);
                                session = fresh_session;
                                session.globals()
                            }
                            Err(_) => return,
                        };
                        (
                            EvalOutcome::failed(EvalError::new(
                                ErrorKind::Internal,
                                "the REPL backend failed; the session was restarted and its state is lost",
                            )),
                            globals,
                        )
                    }
                };
                let _ = done.send(result);
            }
            Command::Reset { done } => {
                let result = session
                    .reset()
                    .and_then(|()| session.set_host_functions(&host_functions))
                    .map(|()| session.globals());
                let _ = done.send(result);
            }
            Command::SetHostFunctions { functions, done } => {
                let result = session
                    .set_host_functions(&functions)
                    .map(|()| session.globals());
                if result.is_ok() {
                    host_functions = functions;
                }
                let _ = done.send(result);
            }
        }
    }
}

/// Owns every REPL of a process.
pub struct ReplManager {
    factories: BTreeMap<String, Arc<dyn ReplFactory>>,
    limits: ReplLimits,
    handles: Mutex<HashMap<ReplKey, Arc<Handle>>>,
}

impl ReplManager {
    /// A manager over `factories` with default limits. A later factory for the same language
    /// replaces an earlier one.
    #[must_use]
    pub fn new(factories: impl IntoIterator<Item = Arc<dyn ReplFactory>>) -> Self {
        Self {
            factories: factories
                .into_iter()
                .map(|f| (f.language().to_owned(), f))
                .collect(),
            limits: ReplLimits::default(),
            handles: Mutex::new(HashMap::new()),
        }
    }

    /// A manager over every REPL backend registered in `registry`.
    #[must_use]
    pub fn from_registry(registry: &PluginRegistry) -> Self {
        Self::new(
            registry
                .extensions::<dyn ReplFactory>()
                .into_iter()
                .map(|e| Arc::clone(e.value)),
        )
    }

    /// Sets the limits new sessions get.
    #[must_use]
    pub fn with_limits(mut self, limits: ReplLimits) -> Self {
        self.limits = limits;
        self
    }

    /// The backends available.
    #[must_use]
    pub fn backends(&self) -> Vec<BackendInfo> {
        self.factories.values().map(|f| f.info()).collect()
    }

    /// Whether any backend is registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.factories.is_empty()
    }

    /// The language to use when a call names none: `javascript` if present, else the only or
    /// first registered one.
    #[must_use]
    pub fn default_language(&self) -> Option<String> {
        if self.factories.contains_key(DEFAULT_LANGUAGE) {
            return Some(DEFAULT_LANGUAGE.into());
        }
        self.factories.keys().next().cloned()
    }

    async fn handle(&self, key: &ReplKey) -> Result<Arc<Handle>, ReplError> {
        if let Some(found) = lock(&self.handles).get(key) {
            return Ok(Arc::clone(found));
        }
        let factory = self.factories.get(&key.language).cloned().ok_or_else(|| {
            ReplError::UnknownLanguage {
                requested: key.language.clone(),
                available: self.factories.keys().cloned().collect(),
            }
        })?;
        let config = SessionConfig::new(self.limits.clone());
        let (commands, receiver) = std_mpsc::channel();
        let (started_tx, started_rx) = oneshot::channel();
        let thread_factory = Arc::clone(&factory);
        let thread_config = config.clone();
        std::thread::Builder::new()
            .name(format!("repl-{}-{}", key.language, key.agent))
            .spawn(move || session_thread(thread_factory, thread_config, receiver, started_tx))
            .map_err(|e| ReplError::Start {
                language: key.language.clone(),
                reason: e.to_string(),
            })?;
        // Awaited, not blocked on: starting an engine can take a while and this runs on the
        // caller's async task.
        started_rx
            .await
            .map_err(|_| ReplError::SessionGone)?
            .map_err(|e| match e {
                ReplError::Start { .. } => e,
                other => ReplError::Start {
                    language: key.language.clone(),
                    reason: other.to_string(),
                },
            })?;
        let mut state = HandleState {
            permissions: PermissionSet::compute_only(),
            injected: Vec::new(),
            globals: Vec::new(),
            evals: 0,
            host_calls: 0,
            resets: 0,
            running: false,
            tainted: false,
            functions_stale: false,
            last_error: None,
            audit: VecDeque::new(),
        };
        state.note(
            "created",
            format!("{} (compute only)", factory.info().engine),
        );
        let handle = Arc::new(Handle {
            info: factory.info(),
            limits: self.limits.clone(),
            created_ms: now_ms(),
            commands,
            state: Arc::new(Mutex::new(state)),
            gate: tokio::sync::Mutex::new(()),
            current_cancel: Mutex::new(None),
        });
        let mut handles = lock(&self.handles);
        Ok(Arc::clone(
            handles.entry(key.clone()).or_insert_with(|| handle),
        ))
    }

    /// Evaluates `request` in the REPL of `key`, creating it (at `Compute`, no host functions)
    /// on first use. `cancel` stops the evaluation from outside.
    pub async fn eval(
        &self,
        key: &ReplKey,
        request: EvalRequest,
        tools: &dyn ToolHost,
        cancel: CancelToken,
    ) -> Result<EvalReport, ReplError> {
        let handle = self.handle(key).await?;
        let _gate = handle.gate.try_lock().map_err(|_| ReplError::Busy)?;
        let resync = {
            let mut state = lock(&handle.state);
            state.running = true;
            std::mem::take(&mut state.functions_stale).then(|| state.permissions.host_functions())
        };
        if let Some(functions) = resync {
            // A revoke landed while the last eval ran: take the functions away before this one.
            if let Err(err) = self.apply_host_functions(&handle, functions).await {
                lock(&handle.state).running = false;
                return Err(err);
            }
        }
        *lock(&handle.current_cancel) = Some(cancel.clone());

        let cancel_wait = cancel.clone();
        // If the caller drops this future (a turn cancelled or timed out), stop the evaluation
        // and clear the running state instead of leaving both behind.
        let mut dropped_guard = EvalDropGuard {
            handle: &handle,
            cancel: cancel.clone(),
            armed: true,
        };
        let control = Arc::new(EvalControl::new(cancel, handle.limits.clone()));
        let (calls_tx, mut calls_rx) = tokio_mpsc::unbounded_channel();
        let (done_tx, mut done_rx) = oneshot::channel();
        let bridge: SharedHost = Arc::new(ChannelBridge {
            tx: calls_tx,
            control: Arc::clone(&control),
            calls: AtomicU32::new(0),
        });
        let sent = handle.commands.send(Command::Eval {
            request,
            control: Arc::clone(&control),
            bridge,
            done: done_tx,
        });
        if sent.is_err() {
            lock(&handle.state).running = false;
            lock(&self.handles).remove(key);
            return Err(ReplError::SessionGone);
        }

        let mut served: u32 = 0;
        let mut saw_untrusted = false;
        let finished = loop {
            tokio::select! {
                biased;
                result = &mut done_rx => break result,
                Some(call) = calls_rx.recv() => {
                    control.pause_clock();
                    served += 1;
                    // Cancelling must not wait for a slow tool: drop the call and tell the guest.
                    let answer = tokio::select! {
                        answer = self.serve_call(&handle, tools, &call, &mut saw_untrusted) => answer,
                        () = wait_cancelled(&cancel_wait) => Err(HostCallError::new(
                            HostErrorKind::Cancelled,
                            "evaluation cancelled",
                        )),
                    };
                    control.resume_clock();
                    let _ = call.reply.send(answer);
                }
            }
        };
        dropped_guard.armed = false;
        *lock(&handle.current_cancel) = None;
        let Ok((mut outcome, globals)) = finished else {
            lock(&handle.state).running = false;
            lock(&self.handles).remove(key);
            return Err(ReplError::SessionGone);
        };
        outcome.host_calls = served;
        outcome.duration_ms = control.computed().as_millis() as u64;
        enforce_caps(&mut outcome, &handle.limits);

        let internal = outcome
            .error
            .as_ref()
            .is_some_and(|e| e.kind == ErrorKind::Internal);
        let (functions, holds_outside) = {
            let mut state = lock(&handle.state);
            state.running = false;
            if saw_untrusted && !state.tainted {
                state.note(
                    "tainted",
                    "content from outside the workspace entered the REPL",
                );
            }
            state.tainted |= saw_untrusted;
            let holds_outside = state.tainted;
            state.evals += 1;
            state.globals = globals;
            state.last_error = outcome.error.as_ref().map(|e| e.message.clone());
            if let Some(err) = &outcome.error
                && matches!(
                    err.kind,
                    ErrorKind::WallClock
                        | ErrorKind::Instructions
                        | ErrorKind::Memory
                        | ErrorKind::Stack
                        | ErrorKind::Cancelled
                        | ErrorKind::Internal
                )
            {
                state.note("stopped", format!("{:?}: {}", err.kind, err.message));
            }
            (
                internal.then(|| state.permissions.host_functions()),
                holds_outside,
            )
        };
        if let Some(functions) = functions {
            // The backend restarted: put the host functions the permissions call for back.
            let _ = self.apply_host_functions(&handle, functions).await;
        }
        Ok(EvalReport {
            outcome,
            saw_untrusted: holds_outside,
        })
    }

    async fn serve_call(
        &self,
        handle: &Handle,
        tools: &dyn ToolHost,
        call: &PendingCall,
        saw_untrusted: &mut bool,
    ) -> Result<Value, HostCallError> {
        let permissions = lock(&handle.state).permissions.clone();
        lock(&handle.state).host_calls += 1;
        match permissions.resolve(&call.function, &call.arguments) {
            Err(denied) => {
                lock(&handle.state).note("host_denied", format!("{}: {}", call.function, denied.0));
                Err(HostCallError::new(HostErrorKind::Denied, denied.0))
            }
            Ok(Resolved::Local(value)) => Ok(value),
            Ok(Resolved::Tool(request)) => {
                lock(&handle.state).note(
                    "host_call",
                    format!("{} -> {}", call.function, request.tool),
                );
                let reply = tools.call_tool(&request.tool, request.arguments).await;
                *saw_untrusted |= reply.untrusted;
                match request.shape {
                    ResultShape::Text if reply.is_error => {
                        Err(HostCallError::new(HostErrorKind::Failed, reply.content))
                    }
                    ResultShape::Text => Ok(Value::String(reply.content)),
                    ResultShape::Object => {
                        Ok(json!({"ok": !reply.is_error, "output": reply.content}))
                    }
                }
            }
        }
    }

    async fn apply_host_functions(
        &self,
        handle: &Handle,
        functions: Vec<HostFunctionSpec>,
    ) -> Result<(), ReplError> {
        let (done, answer) = oneshot::channel();
        handle
            .commands
            .send(Command::SetHostFunctions {
                functions: functions.clone(),
                done,
            })
            .map_err(|_| ReplError::SessionGone)?;
        let globals = answer.await.map_err(|_| ReplError::SessionGone)??;
        let mut state = lock(&handle.state);
        state.injected = functions;
        state.globals = globals;
        Ok(())
    }

    /// Grants `permission` to the REPL of `key` (creating the REPL if needed), injects the host
    /// functions it unlocks and records who decided. The caller must already hold a human
    /// decision: the manager does not ask.
    pub async fn grant(
        &self,
        key: &ReplKey,
        permission: ReplPermission,
        decided_by: &str,
    ) -> Result<ReplStatus, ReplError> {
        if !permission.is_valid() {
            return Err(ReplError::InvalidPermission(permission.describe()));
        }
        let handle = self.handle(key).await?;
        let _gate = handle.gate.lock().await;
        let functions = {
            let mut state = lock(&handle.state);
            state.permissions.grant(permission.clone());
            state.note(
                "grant",
                format!("{} (decided by {decided_by})", permission.describe()),
            );
            state.permissions.host_functions()
        };
        self.apply_host_functions(&handle, functions).await?;
        Ok(self.snapshot(key, &handle))
    }

    /// Removes every permission of `kind` from the REPL and withdraws its host functions.
    ///
    /// Takes effect at once, even while an eval runs: the host checks every call against the
    /// permission set, so the eval's next host call is denied. Only the engine's injected
    /// functions are re-synced later, when the next eval starts.
    pub async fn revoke(
        &self,
        key: &ReplKey,
        kind: PermissionKind,
        decided_by: &str,
    ) -> Result<ReplStatus, ReplError> {
        let handle = self.handle(key).await?;
        let functions = {
            let mut state = lock(&handle.state);
            state.permissions.revoke(kind);
            state.note("revoke", format!("{kind:?} (decided by {decided_by})"));
            state.functions_stale = true;
            state.permissions.host_functions()
        };
        if let Ok(_gate) = handle.gate.try_lock() {
            lock(&handle.state).functions_stale = false;
            self.apply_host_functions(&handle, functions).await?;
        }
        Ok(self.snapshot(key, &handle))
    }

    /// Throws away the REPL's JavaScript (or other) state. Permissions stay unless
    /// `revoke_permissions` is set; host functions are re-injected to match.
    pub async fn reset(
        &self,
        key: &ReplKey,
        revoke_permissions: bool,
    ) -> Result<ReplStatus, ReplError> {
        let handle = self.handle(key).await?;
        let _gate = handle.gate.lock().await;
        let functions = {
            let mut state = lock(&handle.state);
            if revoke_permissions {
                state.permissions.reset();
            }
            state.resets += 1;
            state.tainted = false;
            state.note(
                "reset",
                if revoke_permissions {
                    "state and permissions cleared"
                } else {
                    "state cleared"
                },
            );
            state.permissions.host_functions()
        };
        let (done, answer) = oneshot::channel();
        handle
            .commands
            .send(Command::Reset { done })
            .map_err(|_| ReplError::SessionGone)?;
        answer.await.map_err(|_| ReplError::SessionGone)??;
        self.apply_host_functions(&handle, functions).await?;
        Ok(self.snapshot(key, &handle))
    }

    #[allow(clippy::unused_self)] // kept a method so callers read `self.snapshot`
    fn snapshot(&self, key: &ReplKey, handle: &Handle) -> ReplStatus {
        let state = lock(&handle.state);
        ReplStatus {
            agent: key.agent.clone(),
            language: key.language.clone(),
            backend: handle.info.clone(),
            permissions: state.permissions.granted().to_vec(),
            injected: state.injected.clone(),
            globals: state.globals.clone(),
            limits: handle.limits.clone(),
            evals: state.evals,
            host_calls: state.host_calls,
            resets: state.resets,
            running: state.running,
            tainted: state.tainted,
            created_ms: handle.created_ms,
            last_error: state.last_error.clone(),
            audit: state.audit.iter().cloned().collect(),
        }
    }

    /// The status of one REPL, if it exists. Never creates one.
    #[must_use]
    pub fn status(&self, key: &ReplKey) -> Option<ReplStatus> {
        let handle = lock(&self.handles).get(key).cloned()?;
        Some(self.snapshot(key, &handle))
    }

    /// Every REPL of one agent.
    #[must_use]
    pub fn status_for_agent(&self, agent: &str) -> Vec<ReplStatus> {
        let mut found: Vec<ReplStatus> = lock(&self.handles)
            .iter()
            .filter(|(key, _)| key.agent == agent)
            .map(|(key, handle)| self.snapshot(key, handle))
            .collect();
        found.sort_by(|a, b| a.language.cmp(&b.language));
        found
    }

    /// Every REPL of every agent.
    #[must_use]
    pub fn status_all(&self) -> Vec<ReplStatus> {
        let mut found: Vec<ReplStatus> = lock(&self.handles)
            .iter()
            .map(|(key, handle)| self.snapshot(key, handle))
            .collect();
        found.sort_by(|a, b| (&a.agent, &a.language).cmp(&(&b.agent, &b.language)));
        found
    }

    /// Ends every REPL of `agent`: stops a running evaluation and lets the threads exit. Called
    /// when the agent's session ends.
    pub fn close_agent(&self, agent: &str) -> usize {
        let mut handles = lock(&self.handles);
        let keys: Vec<ReplKey> = handles
            .keys()
            .filter(|k| k.agent == agent)
            .cloned()
            .collect();
        for key in &keys {
            handles.remove(key);
        }
        keys.len()
    }

    /// Stops the evaluation running in the REPL of `key`, if any.
    pub fn cancel(&self, key: &ReplKey) {
        let handle = lock(&self.handles).get(key).cloned();
        if let Some(handle) = handle
            && let Some(token) = lock(&handle.current_cancel).as_ref()
        {
            token.cancel();
        }
    }
}

impl std::fmt::Debug for ReplManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReplManager")
            .field("languages", &self.factories.keys().collect::<Vec<_>>())
            .field("sessions", &lock(&self.handles).len())
            .finish_non_exhaustive()
    }
}

/// Applies the caps again, whatever the engine did: output text and the encoded value.
fn enforce_caps(outcome: &mut EvalOutcome, limits: &ReplLimits) {
    if outcome.stdout.len() > limits.output_bytes {
        let mut cut = limits.output_bytes;
        while cut > 0 && !outcome.stdout.is_char_boundary(cut) {
            cut -= 1;
        }
        outcome.stdout.truncate(cut);
        outcome.truncated = true;
    }
    if let Some(value) = &outcome.value {
        let text = value.to_string();
        if text.len() > limits.result_bytes {
            let mut cut = limits.result_bytes;
            while cut > 0 && !text.is_char_boundary(cut) {
                cut -= 1;
            }
            outcome.value = Some(Value::String(format!("{}…", &text[..cut])));
            outcome.truncated = true;
        }
    }
}

/// Registers REPL backends through the plugin registrar. Implemented for [`Registrar`].
pub trait ReplRegistrarExt {
    /// Offers `factory` as the backend for its language.
    fn repl_backend(&mut self, factory: Arc<dyn ReplFactory>);
}

impl ReplRegistrarExt for Registrar<'_> {
    fn repl_backend(&mut self, factory: Arc<dyn ReplFactory>) {
        let language = factory.language().to_owned();
        self.extension::<dyn ReplFactory>(language, factory);
    }
}

#[allow(dead_code)]
fn _assert_session_is_object_safe(_: &dyn ReplSession) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Isolation, NoHost};

    /// A "language" with one variable: `fetch` stores what the host returns, `show` returns it.
    struct Stash;
    struct StashSession {
        held: Option<Value>,
    }

    impl ReplFactory for Stash {
        #[allow(clippy::unnecessary_literal_bound)] // the trait ties it to `&self`
        fn language(&self) -> &str {
            "stash"
        }
        fn info(&self) -> BackendInfo {
            BackendInfo::new("stash", "stash 1", Isolation::InProcess)
        }
        fn create(&self, _: &SessionConfig) -> Result<Box<dyn ReplSession>, ReplError> {
            Ok(Box::new(StashSession { held: None }))
        }
    }

    impl ReplSession for StashSession {
        fn eval(
            &mut self,
            req: &EvalRequest,
            _: Arc<EvalControl>,
            host: SharedHost,
        ) -> EvalOutcome {
            match req.code.as_str() {
                "fetch" => match host.call("tools.call", json!(["web_fetch", {}])) {
                    Ok(value) => {
                        self.held = Some(value);
                        EvalOutcome::ok(None)
                    }
                    Err(e) => EvalOutcome::failed(EvalError::new(ErrorKind::Runtime, e.message)),
                },
                "show" => EvalOutcome::ok(self.held.clone()),
                "spin" => {
                    // Keep calling the host until it says no (about two seconds at most).
                    for _ in 0..400 {
                        if let Err(e) = host.call("tools.call", json!(["web_fetch", {}])) {
                            return EvalOutcome::ok(Some(json!(format!("{:?}", e.kind))));
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    EvalOutcome::ok(Some(json!("never denied")))
                }
                _ => EvalOutcome::ok(None),
            }
        }
        fn reset(&mut self) -> Result<(), ReplError> {
            self.held = None;
            Ok(())
        }
        fn set_host_functions(&mut self, _: &[HostFunctionSpec]) -> Result<(), ReplError> {
            Ok(())
        }
        fn globals(&mut self) -> Vec<GlobalInfo> {
            Vec::new()
        }
    }

    struct Web;
    impl ToolHost for Web {
        fn call_tool<'a>(&'a self, _: &'a str, _: Value) -> BoxFuture<'a, ToolHostReply> {
            Box::pin(async { ToolHostReply::new("page text", false, true) })
        }
    }

    #[tokio::test]
    async fn taint_outlives_the_eval_that_fetched_and_ends_with_a_reset() {
        let manager = ReplManager::new([Arc::new(Stash) as Arc<dyn ReplFactory>]);
        let key = ReplKey::new("agent", "stash");
        manager
            .grant(
                &key,
                ReplPermission::Tools {
                    allow: vec!["web_fetch".into()],
                },
                "test",
            )
            .await
            .unwrap();
        let run = |code: &'static str| {
            let manager = &manager;
            let key = &key;
            async move {
                manager
                    .eval(key, EvalRequest::new(code), &Web, CancelToken::new())
                    .await
                    .unwrap()
            }
        };

        assert!(!run("show").await.saw_untrusted, "nothing fetched yet");
        assert!(run("fetch").await.saw_untrusted);
        // The next eval makes no host call, but it reads what the last one stored.
        let later = run("show").await;
        assert_eq!(
            later.outcome.value,
            Some(json!({ "ok": true, "output": "page text" }))
        );
        assert!(later.saw_untrusted, "the REPL's state is still tainted");
        assert!(manager.status(&key).unwrap().tainted);

        manager.reset(&key, false).await.unwrap();
        assert!(!manager.status(&key).unwrap().tainted);
        assert!(
            !run("show").await.saw_untrusted,
            "reset threw the data away"
        );
        let _ = NoHost;
    }

    /// A host that never answers, to stand for a slow tool.
    struct Stuck;
    impl ToolHost for Stuck {
        fn call_tool<'a>(&'a self, _: &'a str, _: Value) -> BoxFuture<'a, ToolHostReply> {
            Box::pin(std::future::pending())
        }
    }

    #[tokio::test]
    async fn cancelling_does_not_wait_for_a_tool_that_never_answers() {
        let manager = ReplManager::new([Arc::new(Stash) as Arc<dyn ReplFactory>]);
        let key = ReplKey::new("a", "stash");
        manager
            .grant(
                &key,
                ReplPermission::Tools {
                    allow: vec!["web_fetch".into()],
                },
                "test",
            )
            .await
            .unwrap();
        let cancel = CancelToken::new();
        let stop = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            stop.cancel();
        });
        let done = tokio::time::timeout(
            Duration::from_secs(5),
            manager.eval(&key, EvalRequest::new("fetch"), &Stuck, cancel),
        )
        .await;
        assert!(done.is_ok(), "cancel must end an eval stuck in a host call");
    }

    #[tokio::test]
    async fn a_dropped_eval_stops_the_engine_and_clears_the_running_state() {
        let manager = ReplManager::new([Arc::new(Stash) as Arc<dyn ReplFactory>]);
        let key = ReplKey::new("a", "stash");
        manager
            .grant(
                &key,
                ReplPermission::Tools {
                    allow: vec!["web_fetch".into()],
                },
                "test",
            )
            .await
            .unwrap();
        let cancel = CancelToken::new();
        let abandoned = tokio::time::timeout(
            Duration::from_millis(150),
            manager.eval(&key, EvalRequest::new("fetch"), &Stuck, cancel.clone()),
        )
        .await;
        assert!(
            abandoned.is_err(),
            "the tool never answers, so this times out"
        );
        assert!(
            cancel.is_cancelled(),
            "dropping the future cancels the evaluation"
        );
        assert!(!manager.status(&key).unwrap().running);
    }

    #[tokio::test]
    async fn revoking_does_not_wait_for_a_running_eval_and_stops_its_next_host_call() {
        let manager = Arc::new(ReplManager::new([Arc::new(Stash) as Arc<dyn ReplFactory>]));
        let key = ReplKey::new("agent", "stash");
        manager
            .grant(
                &key,
                ReplPermission::Tools {
                    allow: vec!["web_fetch".into()],
                },
                "test",
            )
            .await
            .unwrap();
        let running = {
            let (manager, key) = (Arc::clone(&manager), key.clone());
            tokio::spawn(async move {
                manager
                    .eval(&key, EvalRequest::new("spin"), &Web, CancelToken::new())
                    .await
            })
        };
        while manager.status(&key).is_none_or(|s| s.host_calls == 0) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let revoked = tokio::time::timeout(
            Duration::from_secs(1),
            manager.revoke(&key, PermissionKind::Tools, "test"),
        )
        .await
        .expect("revoke must not wait for the eval to end")
        .unwrap();
        assert!(
            revoked
                .permissions
                .iter()
                .all(|p| p.kind() != PermissionKind::Tools)
        );
        let report = running.await.unwrap().unwrap();
        assert_eq!(report.outcome.value, Some(json!("Denied")));
        // The next eval starts with the host functions withdrawn.
        manager
            .eval(&key, EvalRequest::new("show"), &Web, CancelToken::new())
            .await
            .unwrap();
        assert_eq!(manager.status(&key).unwrap().injected, Vec::new());
    }
}
