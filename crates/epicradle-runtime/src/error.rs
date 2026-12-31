//! Runtime error types for providers, tools, and kernel orchestration.

use epicradle_evolve::EvolveError;
use epicradle_harness::HarnessError;
use epicradle_policy::PolicyError;
use epicradle_storage::{CasError, StorageError};
use epicradle_types::BudgetError;
use thiserror::Error;

/// Unified runtime error enum.
#[derive(Debug, Error)]
pub enum RuntimeError {
    /// Storage layer failure.
    #[error(transparent)]
    Storage(#[from] StorageError),
    /// CAS layer failure.
    #[error(transparent)]
    Cas(#[from] CasError),
    /// Harness evolution / experience library failure.
    #[error(transparent)]
    Evolve(#[from] EvolveError),
    /// Harness loading or validation failure.
    #[error(transparent)]
    Harness(#[from] HarnessError),
    /// Policy or trust store failure.
    #[error(transparent)]
    Policy(#[from] PolicyError),
    /// Budget circuit breaker tripped.
    #[error(transparent)]
    Budget(#[from] BudgetError),
    /// HTTP client or SSE transport failure.
    #[error("provider transport error: {0}")]
    Transport(String),
    /// The daemon on the other end is older than this client. Restarting it from the same
    /// version as the client fixes it; retrying does not.
    #[error("incompatible daemon: {0}")]
    IncompatibleDaemon(String),
    /// Provider API returned an error response or malformed payload.
    #[error("provider error: {0}")]
    Provider(String),
    /// A model call failed in a way the provider classified. The text is the whole message a
    /// person reads: what happened, what to try next, then what the provider said.
    #[error("{0}")]
    ProviderCall(String),
    /// The provider rejected the request because its input does not fit the model's context
    /// window. `requested` and `limit` are token counts when the provider reported them.
    #[error(
        "The request is larger than the model's context window{}. epiCradle compacts the session when it can. To go on, shorten the prompt, remove large attachments or tool output, start a new session, or choose a model with a larger window. Provider said: {message}",
        overflow_sizes(*.requested, *.limit)
    )]
    ContextOverflow {
        /// Tokens the request needed, when known.
        requested: Option<u64>,
        /// The model's window in tokens, when known.
        limit: Option<u64>,
        /// What the provider said.
        message: String,
    },
    /// The provider rejected a thinking block as bound to a different conversation: something
    /// before it (`system`, `tools` or an earlier message) changed after the model produced it.
    /// The kernel retries once with the provider told to drop such blocks.
    #[error("thinking block bound to a different conversation{}: {message}", path.as_deref().map_or_else(String::new, |p| format!(" at {p}")))]
    ThinkingBindingMismatch {
        /// Where the first invalid block is, when the provider named it.
        path: Option<String>,
        /// What the provider said.
        message: String,
    },
    /// File transaction or local filesystem failure.
    #[error("tool filesystem error: {0}")]
    File(#[from] std::io::Error),
    /// Tool execution error.
    #[error("tool error: {0}")]
    Tool(String),
    /// The model could not turn a goal into a plan. The text is the whole message a person
    /// reads: what failed and what to try next. It starts with `Planning failed:`.
    #[error("{0}")]
    Planning(String),
    /// Requested path escaped workspace root.
    #[error("path escapes workspace root: {0}")]
    PathEscape(String),
    /// Cedar policy explicitly forbade the requested action.
    #[error("policy denied: {0}")]
    PolicyDenied(String),
    /// Caller supplied malformed or invalid arguments.
    #[error("invalid input: {0}")]
    InvalidInput(String),
    /// Operation was cancelled.
    #[error("cancelled")]
    Cancelled,
}

fn overflow_sizes(requested: Option<u64>, limit: Option<u64>) -> String {
    match (requested, limit) {
        (Some(r), Some(l)) => format!(" ({r} tokens needed, {l} allowed)"),
        (Some(r), None) => format!(" ({r} tokens needed)"),
        (None, Some(l)) => format!(" ({l} tokens allowed)"),
        (None, None) => String::new(),
    }
}
