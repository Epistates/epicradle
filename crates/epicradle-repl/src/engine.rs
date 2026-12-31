//! The traits a language backend implements, and the plain-data types that cross them.
//!
//! The split is deliberate:
//!
//! * [`ReplFactory`] is `Send + Sync`, registered by language id in the plugin registry.
//! * [`ReplSession`] is **not** `Send`. The manager creates it on a dedicated OS thread and only
//!   ever uses it there, so a backend may hold `!Send` state (`QuickJS` contexts, `Rc`, a child
//!   process pipe) without `unsafe`. One session lives as long as its agent's session: state
//!   persists across `eval` calls until `reset`.
//! * `eval` is synchronous. Host functions are reached through [`HostBridge`], which blocks until
//!   the host answers; the manager serves those calls on the async side, outside any engine lock.
//! * Everything crossing the boundary is a [`serde_json::Value`]: values go **by value**. No live
//!   host handle ever exists inside an engine.

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::limits::ReplLimits;
use crate::permission::HostFunctionSpec;

/// Failures of the REPL machinery itself (not of the code being evaluated; those are in
/// [`EvalOutcome::error`]).
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ReplError {
    /// No backend is registered for the language.
    #[error("no REPL backend for language `{requested}` (available: {})", available.join(", "))]
    UnknownLanguage {
        /// What was asked for.
        requested: String,
        /// What is registered.
        available: Vec<String>,
    },
    /// The backend could not start a session.
    #[error("could not start a `{language}` session: {reason}")]
    Start {
        /// Language id.
        language: String,
        /// Backend's reason.
        reason: String,
    },
    /// The session's thread is gone (a backend panic or a shutdown).
    #[error("the REPL session is no longer running")]
    SessionGone,
    /// Another `eval` is running in this REPL.
    #[error("the REPL is busy with another eval")]
    Busy,
    /// A permission request was malformed.
    #[error("invalid permission: {0}")]
    InvalidPermission(String),
    /// A backend operation failed.
    #[error("{0}")]
    Backend(String),
}

/// Cooperative cancellation shared between the manager and an engine's interrupt handler.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    /// A token that is not cancelled.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Cancels. Idempotent.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// Whether [`Self::cancel`] was called.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Why an evaluation was stopped by the host rather than finishing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum StopReason {
    /// The caller cancelled (the turn was stopped).
    Cancelled,
    /// The wall-clock budget ran out.
    WallClock,
    /// The tick (instruction) budget ran out.
    Instructions,
}

/// Per-`eval` budgets and cancellation, handed to the engine so its interrupt handler can enforce
/// them. Time the host spends answering a host call is not charged to the wall-clock budget.
#[derive(Debug)]
pub struct EvalControl {
    cancel: CancelToken,
    limits: ReplLimits,
    started: Instant,
    paused: Mutex<(Option<Instant>, Duration)>,
    ticks: AtomicU64,
}

impl EvalControl {
    /// A fresh control for one `eval`.
    #[must_use]
    pub fn new(cancel: CancelToken, limits: ReplLimits) -> Self {
        Self {
            cancel,
            limits,
            started: Instant::now(),
            paused: Mutex::new((None, Duration::ZERO)),
            ticks: AtomicU64::new(0),
        }
    }

    /// The limits of this session.
    #[must_use]
    pub const fn limits(&self) -> &ReplLimits {
        &self.limits
    }

    /// Call from the engine's interrupt handler. Returns the reason to abort, if any. Each call
    /// counts as one tick.
    pub fn tick(&self) -> Option<StopReason> {
        let ticks = self.ticks.fetch_add(1, Ordering::Relaxed) + 1;
        self.should_stop()
            .or_else(|| (ticks > self.limits.instruction_ticks).then_some(StopReason::Instructions))
    }

    /// Cancellation and wall-clock check without counting a tick.
    pub fn should_stop(&self) -> Option<StopReason> {
        if self.cancel.is_cancelled() {
            return Some(StopReason::Cancelled);
        }
        (self.computed() > self.limits.wall_clock()).then_some(StopReason::WallClock)
    }

    /// Time spent computing: elapsed minus time waiting for the host.
    #[must_use]
    pub fn computed(&self) -> Duration {
        let (since, total) = *self
            .paused
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let waiting = total + since.map_or(Duration::ZERO, |s| s.elapsed());
        self.started.elapsed().saturating_sub(waiting)
    }

    /// Ticks used so far.
    #[must_use]
    pub fn ticks(&self) -> u64 {
        self.ticks.load(Ordering::Relaxed)
    }

    /// Stops charging wall-clock time (the host is working). Used by the manager.
    pub fn pause_clock(&self) {
        let mut guard = self
            .paused
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.0.is_none() {
            guard.0 = Some(Instant::now());
        }
    }

    /// Resumes charging wall-clock time. Used by the manager.
    pub fn resume_clock(&self) {
        let mut guard = self
            .paused
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(since) = guard.0.take() {
            guard.1 += since.elapsed();
        }
    }

    /// The cancel token.
    #[must_use]
    pub const fn cancel_token(&self) -> &CancelToken {
        &self.cancel
    }
}

/// A bounded console buffer for engines to write `console.log` output into.
#[derive(Debug)]
pub struct OutputBuffer {
    text: String,
    cap: usize,
    truncated: bool,
}

impl OutputBuffer {
    /// A buffer keeping at most `cap` bytes.
    #[must_use]
    pub const fn new(cap: usize) -> Self {
        Self {
            text: String::new(),
            cap,
            truncated: false,
        }
    }

    /// Appends one line (a newline is added). Past the cap the text is dropped, never grown.
    pub fn push_line(&mut self, line: &str) {
        if self.truncated {
            return;
        }
        let needed = line.len() + 1;
        if self.text.len() + needed > self.cap {
            let room = self.cap.saturating_sub(self.text.len());
            let mut cut = room.min(line.len());
            while cut > 0 && !line.is_char_boundary(cut) {
                cut -= 1;
            }
            self.text.push_str(&line[..cut]);
            self.truncated = true;
        } else {
            self.text.push_str(line);
            self.text.push('\n');
        }
    }

    /// Whether something was dropped.
    #[must_use]
    pub const fn truncated(&self) -> bool {
        self.truncated
    }

    /// Takes the text and resets the buffer (including the truncation flag).
    pub fn take(&mut self) -> (String, bool) {
        let truncated = std::mem::take(&mut self.truncated);
        (std::mem::take(&mut self.text), truncated)
    }
}

/// How a host call failed, from the engine's point of view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct HostCallError {
    /// What happened.
    pub kind: HostErrorKind,
    /// A message the code being evaluated can show.
    pub message: String,
}

/// Category of a [`HostCallError`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum HostErrorKind {
    /// The REPL's permissions do not allow the call.
    Denied,
    /// The host call ran and failed (a tool error, a policy denial).
    Failed,
    /// The evaluation was cancelled while waiting.
    Cancelled,
    /// The per-eval host call budget is used up.
    Budget,
}

impl HostCallError {
    /// A new error.
    pub fn new(kind: HostErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

/// Synchronous door from an engine to the host, valid for one `eval`.
///
/// `call` blocks the engine thread until the host answers. Arguments and results are plain JSON.
/// An engine should turn an `Err` into an exception of its language.
pub trait HostBridge: Send + Sync {
    /// Calls the host function `function` (for example `"fs.read"`) with positional `arguments`
    /// (a JSON array).
    fn call(&self, function: &str, arguments: Value) -> Result<Value, HostCallError>;
}

/// A host bridge shared with the engine for the length of one `eval`. It is `'static` so an engine
/// can keep it in the state of its own host-function closures without `unsafe`.
pub type SharedHost = Arc<dyn HostBridge>;

/// A bridge that refuses everything: for engines used without a host.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoHost;

impl HostBridge for NoHost {
    fn call(&self, function: &str, _arguments: Value) -> Result<Value, HostCallError> {
        Err(HostCallError::new(
            HostErrorKind::Denied,
            format!("`{function}` is not available: no host functions are injected"),
        ))
    }
}

/// One `eval` request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct EvalRequest {
    /// Source text.
    pub code: String,
}

impl EvalRequest {
    /// A request evaluating `code`.
    pub fn new(code: impl Into<String>) -> Self {
        Self { code: code.into() }
    }
}

/// Category of an evaluation error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ErrorKind {
    /// The source did not parse.
    Syntax,
    /// The code threw.
    Runtime,
    /// The wall-clock budget ran out.
    WallClock,
    /// The instruction (tick) budget ran out.
    Instructions,
    /// The memory cap was hit.
    Memory,
    /// The stack cap was hit.
    Stack,
    /// The evaluation was cancelled.
    Cancelled,
    /// A host call budget or permission stopped it.
    Host,
    /// The backend failed (a bug, a panic). The session is restarted.
    Internal,
}

/// An error of the code being evaluated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct EvalError {
    /// Category.
    pub kind: ErrorKind,
    /// Message.
    pub message: String,
    /// Stack trace text when the engine has one.
    pub stack: Option<String>,
}

impl EvalError {
    /// An error without a stack.
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            stack: None,
        }
    }

    /// Adds a stack.
    #[must_use]
    pub fn with_stack(mut self, stack: impl Into<String>) -> Self {
        self.stack = Some(stack.into());
        self
    }
}

/// The structured result of one `eval`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct EvalOutcome {
    /// The value of the last expression, as JSON. `None` when it was `undefined`, not
    /// representable as JSON, or when the code threw.
    pub value: Option<Value>,
    /// Console output (`console.log` and friends), bounded by the output cap.
    pub stdout: String,
    /// The error, if the evaluation failed.
    pub error: Option<EvalError>,
    /// Whether the output or the value was cut to fit a cap.
    pub truncated: bool,
    /// Wall-clock milliseconds spent computing (host waiting excluded).
    pub duration_ms: u64,
    /// Host calls made.
    pub host_calls: u32,
}

impl EvalOutcome {
    /// A successful outcome with `value`.
    #[must_use]
    pub fn ok(value: Option<Value>) -> Self {
        Self {
            value,
            ..Self::default()
        }
    }

    /// Sets the console output and whether it was cut.
    #[must_use]
    pub fn with_stdout(mut self, stdout: impl Into<String>, truncated: bool) -> Self {
        self.stdout = stdout.into();
        self.truncated |= truncated;
        self
    }

    /// Marks the value as cut to fit a cap.
    #[must_use]
    pub const fn with_truncated(mut self, truncated: bool) -> Self {
        self.truncated = truncated;
        self
    }

    /// Attaches an error.
    #[must_use]
    pub fn with_error(mut self, error: EvalError) -> Self {
        self.error = Some(error);
        self
    }

    /// A failed outcome with no output.
    #[must_use]
    pub fn failed(error: EvalError) -> Self {
        Self {
            error: Some(error),
            ..Self::default()
        }
    }

    /// Whether the evaluation finished without error.
    #[must_use]
    pub const fn is_ok(&self) -> bool {
        self.error.is_none()
    }
}

/// What the engine reports about one global.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct GlobalInfo {
    /// Name.
    pub name: String,
    /// Where it came from.
    pub origin: GlobalOrigin,
}

/// Where a global came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum GlobalOrigin {
    /// Part of the language (`Array`, `Math`, ...).
    Language,
    /// epiCradle injected it (a host function, `console`).
    Injected,
    /// Defined by evaluated code.
    User,
}

/// Facts about a backend, for listings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct BackendInfo {
    /// Language id the `repl` tool selects it by.
    pub language: String,
    /// Engine name and version, for example `quickjs 2024-01-13 (rquickjs 0.14)`.
    pub engine: String,
    /// Isolation of the engine.
    pub isolation: Isolation,
    /// What the backend is.
    pub description: String,
}

impl BackendInfo {
    /// Backend facts.
    pub fn new(
        language: impl Into<String>,
        engine: impl Into<String>,
        isolation: Isolation,
    ) -> Self {
        Self {
            language: language.into(),
            engine: engine.into(),
            isolation,
            description: String::new(),
        }
    }

    /// Adds a description.
    #[must_use]
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }
}

/// How strongly an engine is isolated from the host process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Isolation {
    /// Runs inside the host process (memory safety of the engine is the only barrier).
    InProcess,
    /// Runs in a WebAssembly linear memory with fuel metering.
    Wasm,
    /// Runs in a separate OS process.
    Process,
}

/// What a session is created with.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SessionConfig {
    /// Resource limits.
    pub limits: ReplLimits,
}

impl SessionConfig {
    /// A config with `limits`.
    #[must_use]
    pub const fn new(limits: ReplLimits) -> Self {
        Self { limits }
    }
}

/// Creates REPL sessions for one language. Register one per language in the plugin registry with
/// [`crate::ReplRegistrarExt::repl_backend`].
pub trait ReplFactory: Send + Sync {
    /// The language id, lowercase (for example `javascript`).
    fn language(&self) -> &str;

    /// Facts about the backend.
    fn info(&self) -> BackendInfo;

    /// Starts a session. Called on the thread that will own the session. The session must start
    /// with **no** host objects: only the language's own globals and a bounded `console`.
    fn create(&self, config: &SessionConfig) -> Result<Box<dyn ReplSession>, ReplError>;
}

/// One live interpreter whose state persists across calls. Not `Send`: see the module docs.
pub trait ReplSession {
    /// Evaluates `request.code` in the persistent context and returns a structured outcome. Must
    /// honour every limit in `control.limits()` and poll `control` from its interrupt handler.
    fn eval(
        &mut self,
        request: &EvalRequest,
        control: Arc<EvalControl>,
        host: SharedHost,
    ) -> EvalOutcome;

    /// Throws away all state and starts a fresh context (also removing injected host functions).
    fn reset(&mut self) -> Result<(), ReplError>;

    /// Makes exactly these host functions available, replacing earlier ones. An empty slice
    /// removes them all. Each is installed as a dotted global path (`fs.read` becomes `fs` with a
    /// `read` function) that forwards to [`HostBridge::call`].
    fn set_host_functions(&mut self, functions: &[HostFunctionSpec]) -> Result<(), ReplError>;

    /// The names of globals now defined, with their origin.
    fn globals(&mut self) -> Vec<GlobalInfo>;
}
