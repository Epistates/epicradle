//! Typed errors of the plugin API.

use std::path::PathBuf;

use thiserror::Error;

use crate::capability::Capability;

/// Everything that can go wrong while registering, discovering or calling a plugin.
///
/// The enum is `#[non_exhaustive]`: new failure modes are added without a breaking change, so
/// callers always keep a wildcard arm.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum PluginError {
    /// Two plugins use the same id.
    #[error("plugin id `{0}` is already registered")]
    DuplicatePlugin(String),
    /// Two plugins (or two providers of one plugin) offer a tool with the same name.
    #[error("tool `{tool}` is offered by both `{first}` and `{second}`")]
    DuplicateTool {
        /// The clashing tool name.
        tool: String,
        /// Plugin registered first.
        first: String,
        /// Plugin that tried to register it second.
        second: String,
    },
    /// Two plugins registered the same key for one extension point.
    #[error("extension `{key}` of kind `{kind}` is offered by both `{first}` and `{second}`")]
    DuplicateExtension {
        /// Extension point type name.
        kind: &'static str,
        /// The clashing key (for a REPL backend, the language id).
        key: String,
        /// Plugin registered first.
        first: String,
        /// Plugin that tried to register it second.
        second: String,
    },
    /// A plugin declared a capability the host did not grant. Nothing of the plugin is registered.
    #[error("plugin `{plugin}` needs {capability} which was not granted")]
    CapabilityDenied {
        /// Plugin id.
        plugin: String,
        /// The ungranted capability.
        capability: Capability,
    },
    /// A plugin was built against a different plugin API generation.
    #[error("plugin `{plugin}` targets plugin API {found}, this host speaks {expected}")]
    UnsupportedApiVersion {
        /// Plugin id.
        plugin: String,
        /// Version the plugin declared.
        found: u32,
        /// Version of this host.
        expected: u32,
    },
    /// A `plugin.toml` could not be read or is not valid.
    #[error("invalid plugin manifest {}: {reason}", path.display())]
    InvalidManifest {
        /// The manifest file.
        path: PathBuf,
        /// What is wrong with it.
        reason: String,
    },
    /// A discovered plugin was not activated because the workspace is not trusted.
    #[error("plugin `{0}` comes from a workspace that is not trusted")]
    Untrusted(String),
    /// No launcher is registered for the runtime a manifest asks for.
    #[error("plugin `{plugin}` needs a `{runtime}` launcher and the host has none")]
    NoLauncher {
        /// Plugin id.
        plugin: String,
        /// The runtime kind from the manifest.
        runtime: &'static str,
    },
    /// What a manifest tells the host to start is outside the plugin folder, or is not a file.
    #[error("plugin `{plugin}` cannot be started: {reason}")]
    LaunchRefused {
        /// Plugin id.
        plugin: String,
        /// Why the path was refused.
        reason: String,
    },
    /// A host request was refused because the plugin does not hold the capability.
    #[error("host call refused: {0}")]
    HostDenied(String),
    /// A host call failed after it was allowed.
    #[error("host call failed: {0}")]
    Host(String),
    /// A plugin's own code reported a failure.
    #[error("{0}")]
    Plugin(String),
    /// A plugin tool was called with a name it does not provide.
    #[error("unknown tool `{0}`")]
    UnknownTool(String),
}

impl PluginError {
    /// A failure reported by plugin code.
    pub fn plugin(message: impl Into<String>) -> Self {
        Self::Plugin(message.into())
    }
}
