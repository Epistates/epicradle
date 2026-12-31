//! A pluggable REPL for agents.
//!
//! The crate defines *what a REPL backend is* and *how a session is run*, and contains no
//! language runtime. Backends live in their own crates (`epicradle-repl-quickjs`, ...) and are
//! registered by language id through the plugin registry:
//!
//! ```
//! use std::sync::Arc;
//! use epicradle_plugin::{Plugin, PluginError, PluginInfo, PluginRegistry, Registrar};
//! use epicradle_repl::*;
//!
//! // A one-command "language": `echo <text>` returns the text.
//! struct EchoFactory;
//! struct EchoSession;
//!
//! impl ReplFactory for EchoFactory {
//!     fn language(&self) -> &str { "echo" }
//!     fn info(&self) -> BackendInfo { BackendInfo::new("echo", "echo 1", Isolation::InProcess) }
//!     fn create(&self, _: &SessionConfig) -> Result<Box<dyn ReplSession>, ReplError> {
//!         Ok(Box::new(EchoSession))
//!     }
//! }
//! impl ReplSession for EchoSession {
//!     fn eval(&mut self, req: &EvalRequest, _: Arc<EvalControl>, _: SharedHost) -> EvalOutcome {
//!         EvalOutcome::ok(Some(serde_json::json!(req.code)))
//!     }
//!     fn reset(&mut self) -> Result<(), ReplError> { Ok(()) }
//!     fn set_host_functions(&mut self, _: &[HostFunctionSpec]) -> Result<(), ReplError> { Ok(()) }
//!     fn globals(&mut self) -> Vec<GlobalInfo> { Vec::new() }
//! }
//!
//! struct EchoPlugin;
//! impl Plugin for EchoPlugin {
//!     fn info(&self) -> PluginInfo { PluginInfo::new("echo-repl", "Echo REPL", "0.1.0") }
//!     fn register(&self, r: &mut Registrar<'_>) -> Result<(), PluginError> {
//!         r.repl_backend(Arc::new(EchoFactory));
//!         Ok(())
//!     }
//! }
//!
//! let registry = PluginRegistry::builder().builtin(EchoPlugin)?.build();
//! let manager = ReplManager::from_registry(&registry);
//! assert_eq!(manager.backends()[0].language, "echo");
//! # Ok::<(), PluginError>(())
//! ```
//!
//! Design points (see `dogfood/design/plugins.md`):
//!
//! * A REPL starts at [`ReplPermission::Compute`]: no host function exists. A higher level is
//!   granted by a human decision and injects a fixed group of host functions.
//! * Host calls become tool requests served by a [`ToolHost`]. The kernel implements it with its
//!   normal authorize / approve / taint path, so a REPL cannot do anything a model tool call
//!   could not.
//! * One REPL per agent and language, on its own thread, alive for the agent's session.

mod engine;
mod limits;
mod manager;
mod permission;

pub mod conformance;

pub use engine::{
    BackendInfo, CancelToken, ErrorKind, EvalControl, EvalError, EvalOutcome, EvalRequest,
    GlobalInfo, GlobalOrigin, HostBridge, HostCallError, HostErrorKind, Isolation, NoHost,
    OutputBuffer, ReplError, ReplFactory, ReplSession, SessionConfig, SharedHost, StopReason,
};
pub use limits::ReplLimits;
pub use manager::{
    AuditRecord, DEFAULT_LANGUAGE, EvalReport, ReplKey, ReplManager, ReplRegistrarExt, ReplStatus,
    ToolHost, ToolHostReply,
};
pub use permission::{
    Denied, HostFunctionSpec, NEVER_VIA_WILDCARD, PermissionKind, PermissionSet, ReplPermission,
    Resolved, ResultShape, ToolRequest, catalogue,
};
