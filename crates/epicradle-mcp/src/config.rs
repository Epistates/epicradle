//! Workspace MCP server configuration loader (`.epicradle/mcp.json` or `.mcp.json`).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::McpError;

/// Configuration for one configured stdio or Streamable HTTP MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerConfig {
    /// Logical server name key from `mcpServers`.
    pub name: String,
    /// Executable path or command binary (stdio transport).
    #[serde(default)]
    pub command: String,
    /// CLI arguments passed to the stdio server process.
    #[serde(default)]
    pub args: Vec<String>,
    /// Additional environment variables supplied to the stdio server process.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Optional Streamable HTTP endpoint URL (`https://...` / `http://...`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Optional HTTP headers attached to Streamable HTTP requests.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Whether this server entry is enabled.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Run a stdio server inside the OS sandbox (workspace-write, network allowed). On by
    /// default. Set `"sandbox": false` for servers that must write outside the workspace.
    #[serde(default = "default_enabled")]
    pub sandbox: bool,
    /// Timeout in seconds for `tools/call` on this server. Defaults to 120.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_timeout_secs: Option<u64>,
}

impl McpServerConfig {
    /// The `tools/call` timeout for this server.
    #[must_use]
    pub fn call_timeout(&self) -> std::time::Duration {
        self.call_timeout_secs.filter(|s| *s > 0).map_or(
            crate::client::DEFAULT_CALL_TIMEOUT,
            std::time::Duration::from_secs,
        )
    }
}

const fn default_enabled() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct McpFileRoot {
    #[serde(default, rename = "mcpServers")]
    mcp_servers: BTreeMap<String, RawServerEntry>,
}

#[derive(Debug, Deserialize)]
struct RawServerEntry {
    #[serde(default)]
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default = "default_enabled")]
    enabled: bool,
    #[serde(default = "default_enabled")]
    sandbox: bool,
    #[serde(default, alias = "callTimeoutSecs")]
    call_timeout_secs: Option<u64>,
}

/// Loads MCP server definitions from `.epicradle/mcp.json` or `.mcp.json` if present.
pub fn load_workspace_mcp_config(workspace: &Path) -> Result<Vec<McpServerConfig>, McpError> {
    let candidates = [
        workspace.join(".epicradle/mcp.json"),
        workspace.join(".mcp.json"),
    ];
    for path in candidates {
        if path.is_file() {
            let raw = fs::read_to_string(path)?;
            let parsed: McpFileRoot = serde_json::from_str(&raw)?;
            let servers = parsed
                .mcp_servers
                .into_iter()
                .map(|(name, entry)| McpServerConfig {
                    name,
                    command: entry.command,
                    args: entry.args,
                    env: entry.env,
                    url: entry.url,
                    headers: entry.headers,
                    enabled: entry.enabled,
                    sandbox: entry.sandbox,
                    call_timeout_secs: entry.call_timeout_secs,
                })
                .collect();
            return Ok(servers);
        }
    }
    Ok(Vec::new())
}
