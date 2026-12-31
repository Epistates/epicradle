//! JSON-RPC 2.0 and MCP message schemas (`initialize`, `tools/list`, `tools/call`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Outbound JSON-RPC 2.0 request envelope.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcRequest {
    /// Protocol marker (`"2.0"`).
    pub jsonrpc: String,
    /// Monotonic request identifier.
    pub id: u64,
    /// Target RPC method (`"initialize"`, `"tools/list"`, `"tools/call"`).
    pub method: String,
    /// Optional structured parameters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

/// Inbound JSON-RPC 2.0 response envelope.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcResponse {
    /// Protocol marker (`"2.0"`).
    pub jsonrpc: String,
    /// Matching request identifier.
    pub id: Option<u64>,
    /// Successful result payload.
    #[serde(default)]
    pub result: Option<Value>,
    /// Optional error payload.
    #[serde(default)]
    pub error: Option<JsonRpcError>,
}

/// JSON-RPC 2.0 error object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonRpcError {
    /// Numeric error code.
    pub code: i64,
    /// Human-readable error message.
    pub message: String,
}

/// Descriptor returned by `tools/list` and surfaced lazily via `mcp_search`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpToolInfo {
    /// Owning MCP server name.
    pub server: String,
    /// Tool name declared by the server.
    pub name: String,
    /// Concise tool description.
    pub description: String,
    /// JSON Schema for tool arguments.
    #[serde(default)]
    pub input_schema: Value,
}

/// Flattened result returned by `tools/call`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpCallResult {
    /// Joined text content returned by the MCP server.
    pub content: String,
    /// Whether the server flagged the tool invocation as an error.
    pub is_error: bool,
}

/// Resource or skill entry advertised by `resources/list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpResourceInfo {
    /// Owning MCP server name.
    pub server: String,
    /// Resource URI (`skill://...`, `docs://...`, etc.).
    pub uri: String,
    /// Display name advertised by the server.
    pub name: String,
    /// Concise resource description.
    pub description: String,
    /// Optional MIME media type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
}

/// Virtual catalog entry unifying MCP tools, resources, and skills (`tools/...`, `resources/...`, `skills/...`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpCatalogEntry {
    /// Virtual namespace path (e.g., `tools/search`, `tools/docs:search`, `resources/docs/guide`, `skills/deploy`).
    pub path: String,
    /// Entry category (`"tool"`, `"resource"`, or `"skill"`).
    pub kind: String,
    /// Owning MCP server name.
    pub server: String,
    /// Native tool or resource name on the owning server.
    pub name: String,
    /// Short description.
    pub description: String,
    /// Resource URI when `kind` is `"resource"` or `"skill"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
    /// Optional JSON Schema included only when requested (`detail = "schema"` or inspected by path).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Value>,
}
