//! Async MCP client built on `TurboMCP`.
//!
//! [`McpConnection`] wraps a [`turbomcp_client::Client`] and adds what epiCradle needs on top:
//! stdio servers run through the OS sandbox, the whole process group is killed on shutdown,
//! a dead server is reconnected on the next call with backoff, `tools/call` has its own
//! configurable timeout, and HTTP URLs are checked against SSRF targets before connecting.

use epicradle_types::sync::lock;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufRead, AsyncWrite};
use tokio::process::Command;
use tokio::sync::Mutex;
use tokio::time::Instant;
use turbomcp_client::{Client, ClientBuilder, ClientError, ConnectMode, ServerProcess};
use turbomcp_core::codec::DefaultCodec;
use turbomcp_core::{JsonRpcMessage, RequestId, budget::schema_within_budget};
use turbomcp_protocol::neutral::{
    CallToolResult, Content, ListResourcesResult, ListToolsResult, ReadResourceResult,
    ResourceContents, WireType,
};
use turbomcp_service::io::LineTransport;

use crate::McpError;
use crate::config::McpServerConfig;
use crate::protocol::{McpCallResult, McpResourceInfo, McpToolInfo};

/// Default timeout for `tools/call`. Tool runs are far slower than catalog calls.
pub const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(120);
/// Timeout for every request other than `tools/call`.
const RPC_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_MCP_MESSAGE_BYTES: usize = 4 * 1024 * 1024;
const MAX_PAGES: usize = 64;
/// First delay before retrying a failed reconnect; doubles up to [`RECONNECT_MAX_DELAY`].
const RECONNECT_BASE_DELAY: Duration = Duration::from_secs(1);
const RECONNECT_MAX_DELAY: Duration = Duration::from_secs(30);
/// Grace period for a stdio server to exit on its own before it is signalled.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);

type BoxedReader = Box<dyn AsyncBufRead + Unpin + Send>;
type BoxedWriter = Box<dyn AsyncWrite + Unpin + Send>;
type StreamTransport = LineTransport<BoxedReader, BoxedWriter, DefaultCodec>;

/// How a connection is (re)established.
enum Source {
    /// In-memory streams handed in once (tests). Not reconnectable.
    Streams(std::sync::Mutex<Option<StreamTransport>>),
    /// A stdio server epiCradle spawns, optionally inside the OS sandbox.
    Stdio {
        cfg: McpServerConfig,
        workspace: PathBuf,
    },
    /// A Streamable HTTP endpoint.
    Http(McpServerConfig),
}

struct Live {
    client: Client,
    process: Option<ServerProcess>,
}

#[derive(Default)]
struct State {
    live: Option<Live>,
    /// Failed connection attempts since the last success.
    failures: u32,
    /// No new attempt before this instant.
    retry_after: Option<Instant>,
    ever_connected: bool,
}

/// Live asynchronous MCP connection.
pub struct McpConnection {
    server_name: String,
    source: Source,
    call_timeout: Duration,
    state: Mutex<State>,
}

impl McpConnection {
    /// Wraps arbitrary async buffered reader & writer streams (also used for in-memory duplex tests).
    pub fn from_streams<R, W>(server_name: impl Into<String>, reader: R, writer: W) -> Self
    where
        R: AsyncBufRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let transport = LineTransport::new(
            Box::new(reader) as BoxedReader,
            Box::new(writer) as BoxedWriter,
            DefaultCodec,
        )
        .with_max_line_bytes(MAX_MCP_MESSAGE_BYTES);
        Self {
            server_name: server_name.into(),
            source: Source::Streams(std::sync::Mutex::new(Some(transport))),
            call_timeout: DEFAULT_CALL_TIMEOUT,
            state: Mutex::default(),
        }
    }

    /// Prepares a stdio MCP server described by `cfg`, run in the current directory.
    ///
    /// The process starts in [`McpConnection::initialize`].
    pub fn spawn_stdio(cfg: &McpServerConfig) -> Result<Self, McpError> {
        Self::spawn_stdio_in(cfg, &std::env::current_dir()?)
    }

    /// Prepares a stdio MCP server whose sandbox is rooted at `workspace`.
    pub fn spawn_stdio_in(cfg: &McpServerConfig, workspace: &Path) -> Result<Self, McpError> {
        if cfg.command.trim().is_empty() {
            return Err(McpError::Transport(format!(
                "MCP server `{}` has no `command`",
                cfg.name
            )));
        }
        Ok(Self {
            server_name: cfg.name.clone(),
            source: Source::Stdio {
                cfg: cfg.clone(),
                workspace: workspace.to_path_buf(),
            },
            call_timeout: cfg.call_timeout(),
            state: Mutex::default(),
        })
    }

    /// Prepares a Streamable HTTP MCP connection targeting `cfg.url`.
    pub fn connect_http(cfg: &McpServerConfig) -> Result<Self, McpError> {
        let Some(url) = cfg.url.as_deref().map(str::trim).filter(|u| !u.is_empty()) else {
            return Err(McpError::Transport(format!(
                "MCP server `{}` requires `url` for Streamable HTTP transport",
                cfg.name
            )));
        };
        validate_mcp_http_url(url)?;
        Ok(Self {
            server_name: cfg.name.clone(),
            source: Source::Http(cfg.clone()),
            call_timeout: cfg.call_timeout(),
            state: Mutex::default(),
        })
    }

    /// Overrides the `tools/call` timeout.
    #[must_use]
    pub const fn with_call_timeout(mut self, timeout: Duration) -> Self {
        self.call_timeout = timeout;
        self
    }

    /// Connects (spawning the server for stdio) and runs the MCP handshake.
    pub async fn initialize(&self) -> Result<(), McpError> {
        let mut state = self.state.lock().await;
        if state.live.as_ref().is_some_and(|l| !l.client.is_closed()) {
            return Ok(());
        }
        self.connect_locked(&mut state).await.map(|_| ())
    }

    /// Usage notes the server sent in its `initialize` reply, if any. Untrusted text.
    pub async fn instructions(&self) -> Option<String> {
        let state = self.state.lock().await;
        state
            .live
            .as_ref()
            .and_then(|l| l.client.instructions())
            .map(str::to_owned)
    }

    /// Closes the connection and stops a stdio server and everything it started.
    pub async fn shutdown(&self) {
        let live = self.state.lock().await.live.take();
        if let Some(live) = live {
            live.client.close().await;
            if let Some(process) = live.process {
                // Ends the server, then anything it left running in its process group.
                process.with_grace(SHUTDOWN_GRACE).shutdown().await;
            }
        }
    }

    fn client_builder() -> ClientBuilder {
        ClientBuilder::new("epicradle", env!("CARGO_PKG_VERSION"))
            .with_connect_mode(ConnectMode::Stateful)
            .with_timeout(RPC_TIMEOUT)
            .with_response_cache(false)
    }

    /// Returns the live client, reconnecting (with backoff) when the server has gone away.
    async fn client(&self) -> Result<Client, McpError> {
        let mut state = self.state.lock().await;
        if let Some(live) = &state.live {
            if !live.client.is_closed() {
                return Ok(live.client.clone());
            }
            // The server died. Dropping `Live` kills whatever is left of its process group.
            state.live = None;
        }
        if !state.ever_connected && matches!(self.source, Source::Streams(_)) {
            return Err(McpError::Transport(format!(
                "MCP server `{}` is not initialized",
                self.server_name
            )));
        }
        if matches!(self.source, Source::Streams(_)) {
            return Err(McpError::Transport(format!(
                "server `{}` closed the connection",
                self.server_name
            )));
        }
        if let Some(at) = state.retry_after {
            let now = Instant::now();
            if now < at {
                return Err(McpError::Transport(format!(
                    "server `{}` is down; reconnecting in {}s",
                    self.server_name,
                    (at - now).as_secs() + 1
                )));
            }
        }
        self.connect_locked(&mut state).await
    }

    async fn connect_locked(&self, state: &mut State) -> Result<Client, McpError> {
        let result = self.connect_once().await;
        match result {
            Ok(live) => {
                let client = live.client.clone();
                state.live = Some(live);
                state.failures = 0;
                state.retry_after = None;
                state.ever_connected = true;
                Ok(client)
            }
            Err(err) => {
                state.failures = state.failures.saturating_add(1);
                let shift = (state.failures - 1).min(5);
                let delay = (RECONNECT_BASE_DELAY * (1u32 << shift)).min(RECONNECT_MAX_DELAY);
                state.retry_after = Some(Instant::now() + delay);
                Err(err)
            }
        }
    }

    async fn connect_once(&self) -> Result<Live, McpError> {
        match &self.source {
            Source::Streams(slot) => {
                let transport = lock(slot).take().ok_or_else(|| {
                    McpError::Transport(format!(
                        "server `{}` closed the connection",
                        self.server_name
                    ))
                })?;
                let client = Self::client_builder()
                    .connect(transport)
                    .await
                    .map_err(map_client_error)?;
                Ok(Live {
                    client,
                    process: None,
                })
            }
            Source::Stdio { cfg, workspace } => {
                let command = stdio_command(cfg, workspace)?;
                let (client, process) =
                    turbomcp_client::connect_child(Self::client_builder(), command)
                        .await
                        .map_err(map_client_error)?;
                Ok(Live {
                    client,
                    process: Some(process.with_grace(SHUTDOWN_GRACE)),
                })
            }
            Source::Http(cfg) => {
                let transport = http_transport(cfg)?;
                let client = Self::client_builder()
                    .connect(transport)
                    .await
                    .map_err(map_client_error)?;
                Ok(Live {
                    client,
                    process: None,
                })
            }
        }
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, McpError> {
        let client = self.client().await?;
        let params = match params {
            Value::Object(map) => map,
            Value::Null => Map::new(),
            other => {
                return Err(McpError::Transport(format!(
                    "MCP `{method}` params must be an object, got {other}"
                )));
            }
        };
        client
            .raw_request(method, params)
            .with_timeout(timeout)
            .send()
            .await
            .map_err(map_client_error)
    }

    fn decode<T: WireType>(value: Value) -> Result<T, McpError> {
        // Servers that negotiate older revisions use the same tool/resource subset as June 2025.
        T::from_wire_value(&turbomcp_core::ProtocolVersion::V2025_06_18, value)
            .map_err(|err| McpError::Transport(err.to_string()))
    }

    async fn list_pages<T>(
        &self,
        method: &str,
        mut append: impl FnMut(Value, &mut Vec<T>) -> Result<Option<String>, McpError>,
    ) -> Result<Vec<T>, McpError> {
        let mut entries = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut params = json!({});
        let mut bytes = 0;
        for _ in 0..MAX_PAGES {
            let page = match self.request(method, params, RPC_TIMEOUT).await {
                Ok(page) => page,
                Err(McpError::Rpc { code: -32601, .. }) if seen.is_empty() => return Ok(entries),
                Err(err) => return Err(err),
            };
            if page.is_null() && seen.is_empty() {
                return Ok(entries);
            }
            bytes += serde_json::to_vec(&page)?.len();
            if bytes > MAX_MCP_MESSAGE_BYTES {
                return Err(McpError::Transport(format!(
                    "{method} exceeds catalog byte limit"
                )));
            }
            let Some(cursor) = append(page, &mut entries)? else {
                return Ok(entries);
            };
            if !seen.insert(cursor.clone()) {
                return Err(McpError::Transport(format!("repeated {method} cursor")));
            }
            params = json!({"cursor": cursor});
        }
        Err(McpError::Transport(format!("too many {method} pages")))
    }

    /// Discover all pages of the tool catalog, enforcing `TurboMCP`'s schema budget.
    pub async fn list_tools(&self) -> Result<Vec<McpToolInfo>, McpError> {
        self.list_pages("tools/list", |mut value, out| {
            // Accept legacy servers that omit inputSchema or use snake case.
            if let Some(items) = value.get_mut("tools").and_then(Value::as_array_mut) {
                for item in items {
                    if let Some(obj) = item.as_object_mut()
                        && !obj.contains_key("inputSchema")
                    {
                        let schema = obj
                            .remove("input_schema")
                            .unwrap_or_else(|| json!({"type":"object"}));
                        obj.insert("inputSchema".into(), schema);
                    }
                }
            }
            let page: ListToolsResult = Self::decode(value)?;
            for tool in page.tools {
                if !schema_within_budget(&tool.input_schema) {
                    return Err(McpError::Transport(format!(
                        "schema budget exceeded for {}",
                        tool.name
                    )));
                }
                out.push(McpToolInfo {
                    server: self.server_name.clone(),
                    name: tool.name,
                    description: tool.description.unwrap_or_default(),
                    input_schema: tool.input_schema,
                });
            }
            Ok(page.next_cursor)
        })
        .await
    }

    /// Keep structured output and embedded resources alongside textual results.
    pub async fn call_tool(&self, name: &str, arguments: Value) -> Result<McpCallResult, McpError> {
        let value = self
            .request(
                "tools/call",
                json!({ "name": name, "arguments": arguments }),
                self.call_timeout,
            )
            .await?;
        let result: CallToolResult = Self::decode(value)?;
        let mut parts: Vec<_> = result
            .content
            .into_iter()
            .map(|block| match block {
                Content::Text { text, .. } => text,
                Content::Resource { contents, .. } => resource_text(contents),
                Content::ResourceLink(r) => r.uri,
                Content::Image {
                    mime_type, data, ..
                }
                | Content::Audio {
                    mime_type, data, ..
                } => format!("[{mime_type}, {} base64 chars]", data.len()),
                _ => "[unsupported content]".into(),
            })
            .collect();
        if let Some(data) = result.structured_content
            && !parts
                .iter()
                .any(|p| serde_json::from_str::<Value>(p).is_ok_and(|v| v == data))
        {
            parts.push(data.to_string());
        }
        Ok(McpCallResult {
            content: parts.join("\n"),
            is_error: result.is_error,
        })
    }

    /// Discover all pages of resources and `skill://` manifests.
    pub async fn list_resources(&self) -> Result<Vec<McpResourceInfo>, McpError> {
        self.list_pages("resources/list", |mut value, out| {
            if let Some(items) = value.get_mut("resources").and_then(Value::as_array_mut) {
                for item in items {
                    if let Some(obj) = item.as_object_mut() {
                        if obj
                            .get("name")
                            .and_then(Value::as_str)
                            .is_none_or(str::is_empty)
                            && let Some(uri) = obj.get("uri").cloned()
                        {
                            obj.insert("name".into(), uri);
                        }
                        if let Some(mime) = obj.remove("mime_type") {
                            obj.entry("mimeType").or_insert(mime);
                        }
                    }
                }
            }
            let page: ListResourcesResult = Self::decode(value)?;
            out.extend(page.resources.into_iter().map(|r| McpResourceInfo {
                server: self.server_name.clone(),
                uri: r.uri,
                name: r.name,
                description: r.description.unwrap_or_default(),
                mime_type: r.mime_type,
            }));
            Ok(page.next_cursor)
        })
        .await
    }

    /// Read one MCP resource by URI.
    pub async fn read_resource(&self, uri: &str) -> Result<String, McpError> {
        let val = self
            .request("resources/read", json!({"uri": uri}), RPC_TIMEOUT)
            .await?;
        let result: ReadResourceResult = Self::decode(val)?;
        Ok(result
            .contents
            .into_iter()
            .map(resource_text)
            .collect::<Vec<_>>()
            .join("\n"))
    }
}

fn map_client_error(err: ClientError) -> McpError {
    match err {
        ClientError::Rpc(rpc) => McpError::Rpc {
            code: rpc.code.into(),
            message: rpc.message,
        },
        ClientError::Closed => McpError::Transport("server closed the connection".into()),
        ClientError::Timeout => McpError::Transport("timed out waiting for the server".into()),
        other => McpError::Transport(other.to_string()),
    }
}

/// Single-quotes `arg` for `/bin/sh`.
fn shell_quote(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', "'\\''"))
}

/// A sandboxed server requires an enforcing provider. Only an explicit
/// opt-out can launch a plain child with a scrubbed environment.
fn stdio_command(cfg: &McpServerConfig, workspace: &Path) -> Result<Command, McpError> {
    use epicradle_sandbox::{EgressPolicy, SandboxBackend, SandboxMode, runner::shell_command};

    if cfg.sandbox
        && !cfg.env.is_empty()
        && matches!(
            SandboxBackend::detect(),
            SandboxBackend::Srt | SandboxBackend::External
        )
    {
        return Err(McpError::Transport(
            "MCP environment overrides cannot be passed to a sandbox provider".into(),
        ));
    }
    let mut cmd = if cfg.sandbox {
        let mut line = String::from("exec ");
        line.push_str(&shell_quote(&cfg.command));
        for arg in &cfg.args {
            line.push(' ');
            line.push_str(&shell_quote(arg));
        }
        let egress = EgressPolicy {
            allow_network: true,
            allowed_domains: Vec::new(),
        };
        let (cmd, _backend) =
            shell_command(workspace, &line, SandboxMode::WorkspaceWrite, &egress, true)
                .map_err(|e| McpError::Transport(format!("sandbox setup failed: {e}")))?;
        cmd
    } else {
        let mut cmd = epicradle_types::process::command(&cfg.command);
        cmd.args(&cfg.args)
            .env_clear()
            .envs(epicradle_sandbox::env::child_env())
            .current_dir(workspace);
        cmd
    };
    for (k, v) in &cfg.env {
        cmd.env(k, v);
    }
    cmd.stderr(std::process::Stdio::null()).kill_on_drop(true);
    Ok(cmd)
}

/// Builds the Streamable HTTP transport for `cfg`, re-validating the URL.
fn http_transport(
    cfg: &McpServerConfig,
) -> Result<turbomcp_transport_http::HttpClientTransport, McpError> {
    use turbomcp_transport_http::HttpClientTransport;

    let url = cfg
        .url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .ok_or_else(|| McpError::Transport("missing MCP URL".into()))?;
    validate_mcp_http_url(url)?;
    let bad = |e: &dyn std::fmt::Display| McpError::Transport(e.to_string());
    let mut transport = HttpClientTransport::new(url).map_err(|e| bad(&e))?;
    let mut headers = http::HeaderMap::new();
    for (k, v) in &cfg.headers {
        let lower = k.to_ascii_lowercase();
        if lower.starts_with("mcp-") || matches!(lower.as_str(), "accept" | "content-type") {
            continue;
        }
        let name = http::HeaderName::from_bytes(k.as_bytes()).map_err(|e| bad(&e))?;
        let value = http::HeaderValue::from_str(v).map_err(|e| bad(&e))?;
        headers.insert(name, value);
    }
    // Any `Authorization` scheme (`Bearer`, `Basic`, an API-key scheme) passes through; the
    // transport keeps it out of logs.
    let has_credential = headers.contains_key(http::header::AUTHORIZATION);
    if !headers.is_empty() {
        transport = transport.with_headers(headers).map_err(|e| bad(&e))?;
    }
    if has_credential && url.starts_with("http://") {
        transport = transport.with_cleartext_bearer_allowed();
    }
    Ok(transport)
}

fn resource_text(item: ResourceContents) -> String {
    match item {
        ResourceContents::Text { text, .. } => text,
        ResourceContents::Blob {
            mime_type, blob, ..
        } => format!(
            "[blob {}, {} base64 chars]",
            mime_type.as_deref().unwrap_or("application/octet-stream"),
            blob.len()
        ),
        _ => "[unsupported resource]".into(),
    }
}

// Ignore unrelated requests, notifications and replies, even if a peer's request
// uses the same numeric id. TurboMCP validates the envelope and result/error split.
fn reply(body: &str, expected_id: u64) -> Result<Option<Value>, McpError> {
    let JsonRpcMessage::Response(resp) = serde_json::from_str(body)? else {
        return Ok(None);
    };
    if resp.id != Some(RequestId::Number(expected_id.cast_signed())) {
        return Ok(None);
    }
    if let Some(err) = resp.error {
        return Err(McpError::Rpc {
            code: err.code.into(),
            message: err.message,
        });
    }
    Ok(resp.result)
}

fn validate_mcp_http_url(url: &str) -> Result<(), McpError> {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    let blocked = || {
        McpError::Transport(format!(
            "blocked disallowed or invalid MCP HTTP host in `{url}`"
        ))
    };
    // Parse the way the HTTP client will, so tricks like `http://169.254.169.254\@good.com/`
    // are judged by the host that is actually contacted.
    let parsed = turbomcp_transport_http::reqwest::Url::parse(url.trim()).map_err(|_| blocked())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(McpError::Transport(format!(
            "unsupported MCP URL scheme for `{url}` (expected http:// or https://)"
        )));
    }
    let link_local_v4 = |ip: Ipv4Addr| ip.is_link_local() || ip.is_unspecified();
    let blocked_v6 = |ip: Ipv6Addr| {
        ip.is_unspecified()
            || (ip.segments()[0] & 0xffc0) == 0xfe80
            || ip.segments()[..2] == [0xfd00, 0x0ec2]
            || ip.to_ipv4_mapped().is_some_and(link_local_v4)
    };
    // `host_str` is already normalized: decimal and hex IPv4 forms become dotted quads and
    // IPv6 literals keep their brackets.
    let host = parsed.host_str().unwrap_or("");
    let is_blocked = match host.trim_matches(['[', ']']).parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => link_local_v4(ip),
        Ok(IpAddr::V6(ip)) => blocked_v6(ip),
        Err(_) => {
            let name = host.trim_end_matches('.').to_ascii_lowercase();
            name.is_empty()
                || name == "metadata.google.internal"
                || name == "metadata"
                || name == "instance-data"
        }
    };
    if is_blocked {
        return Err(blocked());
    }
    Ok(())
}

fn feed_sse_line(
    data_buf: &mut String,
    raw_line: &str,
    expected_id: u64,
) -> Result<Option<Value>, McpError> {
    let line = raw_line.trim_end_matches(['\r', '\n']);
    if line.is_empty() {
        let candidate = data_buf.trim();
        let res = if candidate.is_empty() {
            None
        } else {
            reply(candidate, expected_id)?
        };
        data_buf.clear();
        return Ok(res);
    }
    if let Some(rest) = line.strip_prefix("data:") {
        if !data_buf.is_empty() {
            data_buf.push('\n');
        }
        data_buf.push_str(rest.strip_prefix(' ').unwrap_or(rest));
    }
    Ok(None)
}

/// Parses an MCP Streamable HTTP response body (`application/json` or `text/event-stream` SSE)
/// and extracts the JSON-RPC result matching `expected_id`.
#[must_use = "checks and extracts MCP RPC result"]
pub fn parse_mcp_http_response_body(
    content_type: &str,
    body: &str,
    expected_id: u64,
) -> Result<Value, McpError> {
    let lower_ct = content_type.to_ascii_lowercase();
    let sse = body.strip_prefix('\u{feff}').unwrap_or(body);
    if lower_ct.contains("text/event-stream") || sse.trim_start().starts_with("data:") {
        let mut data_buf = String::new();
        for raw_line in sse.lines().chain(std::iter::once("")) {
            if let Some(val) = feed_sse_line(&mut data_buf, raw_line, expected_id)? {
                return Ok(val);
            }
        }
        return Err(McpError::Transport(format!(
            "SSE response did not contain JSON-RPC reply for id {expected_id}"
        )));
    }

    reply(body.trim(), expected_id)?.ok_or_else(|| {
        McpError::Transport(format!("missing JSON-RPC response for id {expected_id}"))
    })
}

/// Shared handle wrapper used by [`crate::McpPackRouter`].
pub type SharedMcpConnection = Arc<McpConnection>;
