//! Enterprise MCP (Model Context Protocol) stdio JSON-RPC 2.0 client and lazy Pack Router.
//!
//! All external MCP tool outputs are tagged [`epicradle_types::TrustLevel::UntrustedExternal`] and
//! workspace-configured servers require explicit repository trust before spawning.

pub mod client;
pub mod config;
pub mod protocol;
pub mod router;
mod search;

pub use client::{DEFAULT_CALL_TIMEOUT, McpConnection, parse_mcp_http_response_body};
pub use config::{McpServerConfig, load_workspace_mcp_config};
pub use protocol::{
    JsonRpcError, JsonRpcRequest, JsonRpcResponse, McpCallResult, McpCatalogEntry, McpResourceInfo,
    McpToolInfo,
};
pub use router::{McpPackRouter, McpServerStatus, McpSnapshot, McpUnavailable};

use thiserror::Error;

/// Errors raised by MCP configuration, transport, protocol, or trust gating.
#[derive(Debug, Error)]
pub enum McpError {
    /// Failed to read `.mcp.json` / `.epicradle/mcp.json` or communicate over stdio.
    #[error("MCP I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// Invalid JSON or JSON-RPC schema payload.
    #[error("MCP JSON error: {0}")]
    Json(#[from] serde_json::Error),
    /// Remote server returned a JSON-RPC error object.
    #[error("MCP RPC error ({code}): {message}")]
    Rpc {
        /// Numeric JSON-RPC error code.
        code: i64,
        /// Human-readable server message.
        message: String,
    },
    /// Workspace-configured MCP server refused because repository is untrusted.
    #[error("MCP server `{0}` blocked: workspace is untrusted (mark trusted to enable)")]
    UntrustedWorkspace(String),
    /// Requested server was not found or disabled.
    #[error("MCP server `{0}` not found or disabled")]
    UnknownServer(String),
    /// No catalog entry has this path, or a bare name matches several servers.
    #[error("{0}")]
    UnknownPath(String),
    /// Subprocess closed stdout before replying or timed out.
    #[error("MCP transport closed or timed out: {0}")]
    Transport(String),
}
