//! Minimal lazy JSON-RPC 2.0 stdio Language Server Protocol (LSP) bridge.
//!
//! Operates on demand for semantic `definition`, `references`, and `hover` queries using
//! user-installed language servers (`rust-analyzer`, `typescript-language-server`,
//! `pyright-langserver`, `gopls`), with zero background indexing overhead.

use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use epicradle_sandbox::runner::shell_command;
use epicradle_sandbox::{EgressPolicy, SandboxMode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::process::Child;
use tokio::sync::Mutex;
use tokio::time::timeout;

use crate::CodeIntelError;

/// Default per-request timeout. Language servers index on first use, so this is generous.
pub const DEFAULT_LSP_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Resolved source code location returned by LSP `definition` and `references` queries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspLocation {
    /// Workspace-relative POSIX path (or raw path/URI if outside workspace).
    pub path: String,
    /// 1-based line number.
    pub line: u32,
    /// 0-based column offset.
    pub character: u32,
}

/// Maps a normalized epiCradle language identifier to `(program, args)` when the language server
/// binary exists on `PATH`.
#[must_use]
pub fn detect_language_server(language: &str) -> Option<(&'static str, &'static [&'static str])> {
    let (prog, args): (&'static str, &'static [&'static str]) = match language {
        "rust" => ("rust-analyzer", &[]),
        "typescript" | "javascript" => ("typescript-language-server", &["--stdio"]),
        "python" => ("pyright-langserver", &["--stdio"]),
        "go" => ("gopls", &[]),
        _ => return None,
    };
    binary_on_path(prog).then_some((prog, args))
}

fn shell_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "'\\''"))
}

fn binary_on_path(bin: &str) -> bool {
    let Some(path_env) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_env).any(|dir| {
        let candidate = dir.join(bin);
        candidate.is_file()
    })
}

/// Encodes a JSON-RPC 2.0 message with `Content-Length` framing per the LSP specification.
#[must_use]
pub fn encode_lsp_frame(payload: &Value) -> Vec<u8> {
    let body = serde_json::to_vec(payload).unwrap_or_else(|_| b"{}".to_vec());
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    let mut framed = Vec::with_capacity(header.len() + body.len());
    framed.extend_from_slice(header.as_bytes());
    framed.extend_from_slice(&body);
    framed
}

/// Reads a single `Content-Length`-framed JSON-RPC payload from `reader`.
pub async fn read_lsp_frame<R>(reader: &mut R) -> Result<Option<Value>, CodeIntelError>
where
    R: AsyncBufRead + Unpin,
{
    let mut content_len: Option<usize> = None;
    let mut line = String::new();
    let mut saw_header = false;

    loop {
        line.clear();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            if !saw_header {
                return Ok(None);
            }
            return Err(CodeIntelError::Lsp(
                "unexpected EOF while reading LSP headers".into(),
            ));
        }
        saw_header = true;
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, val)) = trimmed.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
            && let Ok(parsed) = val.trim().parse::<usize>()
        {
            content_len = Some(parsed);
        }
    }

    let len = content_len
        .ok_or_else(|| CodeIntelError::Lsp("missing Content-Length header in LSP frame".into()))?;
    if len > MAX_FRAME_BYTES {
        return Err(CodeIntelError::Lsp(format!(
            "LSP frame size {len} exceeds maximum {MAX_FRAME_BYTES} bytes"
        )));
    }

    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    let val: Value = serde_json::from_slice(&buf)
        .map_err(|e| CodeIntelError::Lsp(format!("invalid LSP JSON body: {e}")))?;
    Ok(Some(val))
}

/// Converts an absolute path to a `file://` URI string with basic RFC 8089 percent-encoding.
#[must_use]
pub fn file_uri(path: &Path) -> String {
    let norm = path.to_string_lossy().replace('\\', "/");
    let mut encoded = String::with_capacity(norm.len());
    for ch in norm.chars() {
        match ch {
            '%' => encoded.push_str("%25"),
            ' ' => encoded.push_str("%20"),
            '#' => encoded.push_str("%23"),
            '?' => encoded.push_str("%3F"),
            c => encoded.push(c),
        }
    }
    if encoded.starts_with('/') {
        format!("file://{encoded}")
    } else {
        format!("file:///{encoded}")
    }
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push(((hi << 4) | lo) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Converts a `file://` URI into a workspace-relative path when it resides under `workspace_root`.
#[must_use]
pub fn uri_to_rel_path(uri: &str, workspace_root: &Path) -> String {
    let stripped = percent_decode(uri.strip_prefix("file://").unwrap_or(uri));
    let root = workspace_root.to_string_lossy().replace('\\', "/");
    let root_trim = root.trim_end_matches('/');
    if let Some(rel) = stripped.strip_prefix(root_trim)
        && (rel.is_empty() || rel.starts_with('/'))
    {
        rel.trim_start_matches('/').to_owned()
    } else {
        stripped
    }
}

struct IoInner {
    reader: Box<dyn AsyncBufRead + Unpin + Send>,
    writer: Box<dyn AsyncWrite + Unpin + Send>,
    _child: Option<Child>,
}

/// Async JSON-RPC 2.0 LSP stdio client.
pub struct LspClient {
    next_id: AtomicU64,
    timeout: Duration,
    /// Set once a request times out or fails mid-frame. The stream may then be half-read, so
    /// every later request fails fast instead of reading garbage.
    desynced: AtomicBool,
    io: Mutex<IoInner>,
}

impl LspClient {
    /// Wraps arbitrary async streams (enables deterministic in-memory LSP tests).
    pub fn from_streams<R, W>(reader: R, writer: W) -> Self
    where
        R: AsyncBufRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self {
            next_id: AtomicU64::new(1),
            timeout: DEFAULT_LSP_TIMEOUT,
            desynced: AtomicBool::new(false),
            io: Mutex::new(IoInner {
                reader: Box::new(reader),
                writer: Box::new(writer),
                _child: None,
            }),
        }
    }

    /// Spawns `program` with `args` inside `workspace_root` using stdio pipes (`kill_on_drop`).
    pub fn spawn(
        program: &str,
        args: &[&str],
        workspace_root: &Path,
    ) -> Result<Self, CodeIntelError> {
        let env: Vec<(String, String)> = std::env::vars().collect();
        Self::spawn_with_env(program, args, workspace_root, &env)
    }

    /// Spawns `program` with `args`, `workspace_root`, and an explicit cleared environment vector.
    pub fn spawn_with_env(
        program: &str,
        args: &[&str],
        workspace_root: &Path,
        env_vars: &[(String, String)],
    ) -> Result<Self, CodeIntelError> {
        let mut cmd = epicradle_types::process::command(program);
        cmd.args(args)
            .current_dir(workspace_root)
            .env_clear()
            .envs(env_vars.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = cmd.spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| CodeIntelError::Lsp("missing child stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| CodeIntelError::Lsp("missing child stdout".into()))?;

        Ok(Self {
            next_id: AtomicU64::new(1),
            timeout: DEFAULT_LSP_TIMEOUT,
            desynced: AtomicBool::new(false),
            io: Mutex::new(IoInner {
                reader: Box::new(BufReader::new(stdout)),
                writer: Box::new(stdin),
                _child: Some(child),
            }),
        })
    }

    /// Spawns `program` inside the OS sandbox: workspace read-only, no network, scrubbed
    /// environment. Fails closed when the sandbox cannot be applied.
    pub fn spawn_sandboxed(
        program: &str,
        args: &[&str],
        workspace_root: &Path,
    ) -> Result<Self, CodeIntelError> {
        let mut command = format!("exec {}", shell_quote(program));
        for arg in args {
            command.push(' ');
            command.push_str(&shell_quote(arg));
        }
        let (mut cmd, _backend) = shell_command(
            workspace_root,
            &command,
            SandboxMode::ReadOnly,
            &EgressPolicy::deny_all(),
            true,
        )
        .map_err(|err| CodeIntelError::Lsp(format!("sandbox unavailable: {err}")))?;
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = cmd.spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| CodeIntelError::Lsp("missing child stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| CodeIntelError::Lsp("missing child stdout".into()))?;
        Ok(Self {
            next_id: AtomicU64::new(1),
            timeout: DEFAULT_LSP_TIMEOUT,
            desynced: AtomicBool::new(false),
            io: Mutex::new(IoInner {
                reader: Box::new(BufReader::new(stdout)),
                writer: Box::new(stdin),
                _child: Some(child),
            }),
        })
    }

    /// Overrides the per-request timeout.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Performs the `initialize` + `initialized` LSP handshake for `workspace_root`.
    pub async fn initialize(&self, workspace_root: &Path) -> Result<(), CodeIntelError> {
        let root_uri = file_uri(workspace_root);
        let params = json!({
            "processId": std::process::id(),
            "rootUri": root_uri,
            "capabilities": {
                "textDocument": {
                    "definition": { "linkSupport": true },
                    "references": {},
                    "hover": { "contentFormat": ["markdown", "plaintext"] }
                }
            }
        });
        let _ = self.request("initialize", Some(params)).await?;
        self.notify("initialized", Some(json!({}))).await
    }

    /// Sends `textDocument/didOpen` for `path`.
    pub async fn did_open(
        &self,
        path: &Path,
        language_id: &str,
        text: &str,
    ) -> Result<(), CodeIntelError> {
        self.notify(
            "textDocument/didOpen",
            Some(json!({
                "textDocument": {
                    "uri": file_uri(path),
                    "languageId": language_id,
                    "version": 1,
                    "text": text,
                }
            })),
        )
        .await
    }

    /// Queries `textDocument/definition` at 1-based `line` and 0-based `character`.
    pub async fn definition(
        &self,
        workspace_root: &Path,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Vec<LspLocation>, CodeIntelError> {
        let res = self
            .request(
                "textDocument/definition",
                Some(json!({
                    "textDocument": { "uri": file_uri(path) },
                    "position": { "line": line.saturating_sub(1), "character": character },
                })),
            )
            .await?;
        Ok(parse_locations(&res, workspace_root))
    }

    /// Queries `textDocument/references` at 1-based `line` and 0-based `character`.
    pub async fn references(
        &self,
        workspace_root: &Path,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Vec<LspLocation>, CodeIntelError> {
        let res = self
            .request(
                "textDocument/references",
                Some(json!({
                    "textDocument": { "uri": file_uri(path) },
                    "position": { "line": line.saturating_sub(1), "character": character },
                    "context": { "includeDeclaration": true },
                })),
            )
            .await?;
        Ok(parse_locations(&res, workspace_root))
    }

    /// Queries `textDocument/hover` at 1-based `line` and 0-based `character`.
    pub async fn hover(
        &self,
        path: &Path,
        line: u32,
        character: u32,
    ) -> Result<Option<String>, CodeIntelError> {
        let res = self
            .request(
                "textDocument/hover",
                Some(json!({
                    "textDocument": { "uri": file_uri(path) },
                    "position": { "line": line.saturating_sub(1), "character": character },
                })),
            )
            .await?;
        Ok(extract_hover_text(&res))
    }

    async fn notify(&self, method: &str, params: Option<Value>) -> Result<(), CodeIntelError> {
        let frame = encode_lsp_frame(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params.unwrap_or_else(|| json!({})),
        }));
        let mut guard = self.io.lock().await;
        guard.writer.write_all(&frame).await?;
        guard.writer.flush().await?;
        Ok(())
    }

    async fn request(&self, method: &str, params: Option<Value>) -> Result<Value, CodeIntelError> {
        if self.desynced.load(Ordering::Acquire) {
            return Err(CodeIntelError::Lsp(
                "LSP stream is out of sync after an earlier timeout; start a new server".into(),
            ));
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let frame = encode_lsp_frame(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params.unwrap_or_else(|| json!({})),
        }));
        let mut guard = self.io.lock().await;
        guard.writer.write_all(&frame).await?;
        guard.writer.flush().await?;

        let read_fut = async {
            loop {
                let Some(msg) = read_lsp_frame(&mut guard.reader).await? else {
                    return Err(CodeIntelError::Lsp(format!(
                        "LSP server closed stdout during `{method}`"
                    )));
                };
                if msg.get("method").is_some() {
                    if let Some(srv_id) = msg.get("id").filter(|v| !v.is_null()) {
                        let result = if msg.get("method").and_then(Value::as_str)
                            == Some("workspace/configuration")
                        {
                            // One null per requested item, as the protocol requires.
                            let items = msg
                                .pointer("/params/items")
                                .and_then(Value::as_array)
                                .map_or(0, Vec::len);
                            Value::Array(vec![Value::Null; items])
                        } else {
                            Value::Null
                        };
                        let ack = encode_lsp_frame(&json!({
                            "jsonrpc": "2.0",
                            "id": srv_id,
                            "result": result,
                        }));
                        guard.writer.write_all(&ack).await?;
                        guard.writer.flush().await?;
                    }
                    continue;
                }
                if msg.get("id").and_then(Value::as_u64) != Some(id) {
                    continue;
                }
                if let Some(err) = msg.get("error") {
                    let message = err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown LSP error");
                    return Ok(Err(message.to_owned()));
                }
                return Ok(Ok(msg.get("result").cloned().unwrap_or(Value::Null)));
            }
        };

        match timeout(self.timeout, read_fut).await {
            Ok(Ok(Ok(value))) => Ok(value),
            Ok(Ok(Err(message))) => Err(CodeIntelError::Lsp(message)),
            Ok(Err(err)) => {
                // A framing or I/O error leaves the stream in an unknown position.
                self.desynced.store(true, Ordering::Release);
                Err(err)
            }
            Err(_) => {
                // The read future was dropped, possibly in the middle of a frame.
                self.desynced.store(true, Ordering::Release);
                Err(CodeIntelError::Lsp(format!(
                    "LSP `{method}` timed out after {}s",
                    self.timeout.as_secs()
                )))
            }
        }
    }
}

fn parse_locations(val: &Value, workspace_root: &Path) -> Vec<LspLocation> {
    let mut out = Vec::new();
    match val {
        Value::Object(_) => {
            if let Some(loc) = parse_single_location(val, workspace_root) {
                out.push(loc);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                if let Some(loc) = parse_single_location(item, workspace_root) {
                    out.push(loc);
                }
            }
        }
        _ => {}
    }
    out
}

fn parse_single_location(val: &Value, workspace_root: &Path) -> Option<LspLocation> {
    if let Some(uri) = val.get("uri").and_then(Value::as_str) {
        let start = val.pointer("/range/start")?;
        let line = start.get("line").and_then(Value::as_u64)? as u32 + 1;
        let character = start.get("character").and_then(Value::as_u64)? as u32;
        return Some(LspLocation {
            path: uri_to_rel_path(uri, workspace_root),
            line,
            character,
        });
    }
    if let Some(uri) = val.get("targetUri").and_then(Value::as_str) {
        let start = val
            .pointer("/targetSelectionRange/start")
            .or_else(|| val.pointer("/targetRange/start"))?;
        let line = start.get("line").and_then(Value::as_u64)? as u32 + 1;
        let character = start.get("character").and_then(Value::as_u64)? as u32;
        return Some(LspLocation {
            path: uri_to_rel_path(uri, workspace_root),
            line,
            character,
        });
    }
    None
}

fn extract_hover_text(val: &Value) -> Option<String> {
    let contents = val.get("contents")?;
    match contents {
        Value::String(s) => (!s.trim().is_empty()).then(|| s.clone()),
        Value::Object(map) => map
            .get("value")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(ToOwned::to_owned),
        Value::Array(arr) => {
            let parts: Vec<&str> = arr
                .iter()
                .filter_map(|item| {
                    item.as_str()
                        .or_else(|| item.get("value").and_then(Value::as_str))
                })
                .filter(|s| !s.trim().is_empty())
                .collect();
            (!parts.is_empty()).then(|| parts.join("\n"))
        }
        _ => None,
    }
}
