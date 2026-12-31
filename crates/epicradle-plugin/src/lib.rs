//! epiCradle's plugin API: small, dependency-light and dyn-compatible.
//!
//! # Shape
//!
//! * A [`Plugin`] says who it is ([`PluginInfo`]) and what authority it asks for
//!   ([`CapabilitySet`]). The host grants a set; a plugin that asks for more is refused as a whole.
//! * A plugin contributes through a [`Registrar`]: [`ToolProvider`]s (model-facing tools) and
//!   *typed extensions* ([`Registrar::extension`]). An extension point is any trait object type,
//!   so the crate that owns the point defines the trait (the REPL backends live in
//!   `epicradle-repl`, as `dyn ReplFactory`) and this crate stays free of it.
//! * The host builds a [`PluginRegistry`] with an explicit [`PluginRegistryBuilder`]. There are
//!   no global statics and no link-time registration.
//! * A plugin never holds ambient authority. It gets a [`Host`] in each call and asks it for
//!   things by value. In epiCradle that host sends the request through the same Cedar authorization,
//!   approval and taint path as a model tool call, so a plugin cannot get around policy.
//! * Out-of-process, WASM and script plugins are described by `plugin.toml`
//!   ([`PluginManifest`]), found by [`discover_workspace`] and only started when their
//!   [`PluginStatus`] is [`PluginStatus::Active`]: a workspace plugin is inert until the
//!   workspace is trusted.
//! * Built-in plugins are plain Rust types gated by cargo features of the host crate.
//!
//! # Writing a plugin
//!
//! ```
//! use std::sync::Arc;
//! use epicradle_plugin::{
//!     BoxFuture, Plugin, PluginError, PluginInfo, PluginRegistry, Registrar, ToolInvocation,
//!     ToolProvider, ToolReply, ToolSpec,
//! };
//! use serde_json::json;
//!
//! /// A tool that upper-cases text. It needs no authority at all.
//! struct Shout;
//!
//! impl ToolProvider for Shout {
//!     fn tools(&self) -> Vec<ToolSpec> {
//!         vec![ToolSpec::new("shout", "Upper-cases `text`")
//!             .with_schema(json!({
//!                 "type": "object",
//!                 "properties": {"text": {"type": "string"}},
//!                 "required": ["text"]
//!             }))
//!             .read_only(true)]
//!     }
//!
//!     fn call<'a>(
//!         &'a self,
//!         invocation: ToolInvocation<'a>,
//!     ) -> BoxFuture<'a, Result<ToolReply, PluginError>> {
//!         Box::pin(async move {
//!             let text = invocation.arguments["text"]
//!                 .as_str()
//!                 .ok_or_else(|| PluginError::plugin("`text` must be a string"))?;
//!             Ok(ToolReply::text(text.to_uppercase()))
//!         })
//!     }
//! }
//!
//! struct ShoutPlugin;
//!
//! impl Plugin for ShoutPlugin {
//!     fn info(&self) -> PluginInfo {
//!         PluginInfo::new("shout", "Shout", "0.1.0").with_description("Upper-cases text")
//!     }
//!
//!     fn register(&self, registrar: &mut Registrar<'_>) -> Result<(), PluginError> {
//!         registrar.tool_provider(Arc::new(Shout));
//!         Ok(())
//!     }
//! }
//!
//! # fn block_on<T>(fut: impl std::future::Future<Output = T>) -> T {
//! #     use std::task::{Context, Poll, Waker};
//! #     let mut fut = std::pin::pin!(fut);
//! #     let mut cx = Context::from_waker(Waker::noop());
//! #     loop { if let Poll::Ready(v) = fut.as_mut().poll(&mut cx) { return v; } }
//! # }
//! // The host assembles the registry explicitly.
//! let registry = PluginRegistry::builder().builtin(ShoutPlugin)?.build();
//! let provider = &registry.tool_providers()[0].provider;
//! assert_eq!(provider.tools()[0].name, "shout");
//!
//! // Calling it: the plugin sees only a `Host`, here one that refuses everything.
//! let reply = block_on(provider.call(ToolInvocation::new(
//!     "shout",
//!     json!({"text": "hi"}),
//!     &epicradle_plugin::DenyHost,
//! )))?;
//! assert_eq!(reply.content, "HI");
//! # Ok::<(), PluginError>(())
//! ```
//!
//! # Extension points owned by other crates
//!
//! ```
//! use std::sync::Arc;
//! use epicradle_plugin::{Plugin, PluginError, PluginInfo, PluginRegistry, Registrar};
//!
//! /// Defined by whichever crate owns the extension point.
//! trait Formatter: Send + Sync { fn format(&self, s: &str) -> String; }
//! struct Trim;
//! impl Formatter for Trim { fn format(&self, s: &str) -> String { s.trim().to_owned() } }
//!
//! struct P;
//! impl Plugin for P {
//!     fn info(&self) -> PluginInfo { PluginInfo::new("trim", "Trim", "1") }
//!     fn register(&self, r: &mut Registrar<'_>) -> Result<(), PluginError> {
//!         r.extension::<dyn Formatter>("trim", Arc::new(Trim));
//!         Ok(())
//!     }
//! }
//!
//! let registry = PluginRegistry::builder().builtin(P)?.build();
//! let f = registry.extension::<dyn Formatter>("trim").unwrap();
//! assert_eq!(f.format("  x "), "x");
//! # Ok::<(), PluginError>(())
//! ```

mod capability;
mod discovery;
mod error;
mod host;
mod manifest;
mod registry;
mod tool;

pub use capability::{Capability, CapabilityKind, CapabilitySet, pattern_covers};
pub use discovery::{
    DiscoveredPlugin, MAX_PLUGIN_DIRS, PLUGINS_DIR, PluginListEntry, PluginStatus, discover_in,
    discover_workspace,
};
pub use error::PluginError;
pub use host::{BoxFuture, DenyHost, GuardedHost, Host, HostRequest};
pub use manifest::{
    MANIFEST_FILE, MAX_MANIFEST_BYTES, ManifestCapabilities, ManifestPlugin, ManifestRuntime,
    PluginManifest, Provides, RuntimeKind,
};
pub use registry::{
    ExtensionRef, PLUGIN_API_VERSION, Plugin, PluginInfo, PluginOrigin, PluginRecord,
    PluginRegistry, PluginRegistryBuilder, RegisteredToolProvider, Registrar, RuntimeLauncher,
};
pub use tool::{ReplyTrust, ToolInvocation, ToolProvider, ToolReply, ToolSpec};
