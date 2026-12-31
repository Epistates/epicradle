//! The tool extension point: a plugin offers tools, the host exposes them to the model next to
//! the built-in ones.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::PluginError;
use crate::host::{BoxFuture, Host};

/// What the model is told about one plugin tool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ToolSpec {
    /// Tool name, lowercase `snake_case`. Must not clash with another tool.
    pub name: String,
    /// One-paragraph description shown to the model.
    pub description: String,
    /// JSON Schema of the arguments.
    pub input_schema: Value,
    /// Whether the tool never changes anything. Policy treats read-only tools as allowed without
    /// a prompt, so declare it only when it is true. A plugin from a workspace is never trusted
    /// with this flag: the host forces it to `false`.
    pub read_only: bool,
}

impl ToolSpec {
    /// A tool taking an object with no declared properties.
    pub fn new(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            input_schema: json!({"type": "object", "properties": {}}),
            read_only: false,
        }
    }

    /// Sets the argument schema.
    #[must_use]
    pub fn with_schema(mut self, schema: Value) -> Self {
        self.input_schema = schema;
        self
    }

    /// Declares the tool read-only.
    #[must_use]
    pub const fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }
}

/// How much the host should trust the text of a [`ToolReply`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ReplyTrust {
    /// Content the plugin produced from the operator's own data. Honoured only for built-in
    /// plugins.
    Trusted,
    /// Content that may carry instructions from outside (a web page, a third-party API). The
    /// session becomes tainted, which limits what the model may do next. This is the default.
    #[default]
    Untrusted,
}

/// The result of one tool call.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct ToolReply {
    /// Text handed to the model.
    pub content: String,
    /// Whether the call failed. The model sees the content as an error.
    pub is_error: bool,
    /// Trust of the content.
    pub trust: ReplyTrust,
}

impl ToolReply {
    /// A successful, untrusted text reply.
    pub fn text(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            trust: ReplyTrust::Untrusted,
        }
    }

    /// A failed reply.
    pub fn error(content: impl Into<String>) -> Self {
        Self {
            is_error: true,
            ..Self::text(content)
        }
    }

    /// Marks the content as produced from the operator's own data.
    #[must_use]
    pub const fn trusted(mut self) -> Self {
        self.trust = ReplyTrust::Trusted;
        self
    }
}

/// One call of a plugin tool.
#[non_exhaustive]
pub struct ToolInvocation<'a> {
    /// Which of the provider's tools is called.
    pub tool: &'a str,
    /// The model's arguments, by value.
    pub arguments: Value,
    /// The plugin's door back into the host, already limited to what the plugin was granted.
    pub host: &'a dyn Host,
}

impl<'a> ToolInvocation<'a> {
    /// An invocation of `tool`.
    #[must_use]
    pub fn new(tool: &'a str, arguments: Value, host: &'a dyn Host) -> Self {
        Self {
            tool,
            arguments,
            host,
        }
    }
}

impl fmt::Debug for ToolInvocation<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolInvocation")
            .field("tool", &self.tool)
            .field("arguments", &self.arguments)
            .finish_non_exhaustive()
    }
}

/// A set of tools offered by a plugin.
///
/// The trait is dyn-compatible: the registry holds `Arc<dyn ToolProvider>`.
pub trait ToolProvider: Send + Sync {
    /// The tools this provider offers. Called when the plugin is registered and whenever the
    /// host builds a tool list, so it should be cheap and stable.
    fn tools(&self) -> Vec<ToolSpec>;

    /// Runs one call.
    fn call<'a>(
        &'a self,
        invocation: ToolInvocation<'a>,
    ) -> BoxFuture<'a, Result<ToolReply, PluginError>>;
}
