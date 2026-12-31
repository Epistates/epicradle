//! Cargo compiler diagnostic parsing (`--message-format=json`) and async workspace runner.

use std::path::Path;
use std::time::Duration;

use epicradle_sandbox::{EgressPolicy, SandboxError, SandboxMode, run_sandboxed_shell_with_strict};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Compiler diagnostic severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticSeverity {
    Error,
    Warning,
    Note,
}

/// One structured compiler diagnostic mapped to workspace file coordinates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    /// Source file path reported by the compiler.
    pub file: String,
    /// 1-based start line.
    pub line: usize,
    /// 1-based start column.
    pub column: usize,
    /// Diagnostic severity (`error`, `warning`, `note`).
    pub severity: DiagnosticSeverity,
    /// Optional compiler error code (e.g. `"E0308"`).
    pub code: Option<String>,
    /// Concise diagnostic message.
    pub message: String,
}

/// Parses `cargo check --message-format=json` NDJSON lines into [`Diagnostic`] records.
pub fn parse_cargo_diagnostics(ndjson: &str) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for line in ndjson.lines() {
        let Ok(val) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if val.get("reason").and_then(Value::as_str) != Some("compiler-message") {
            continue;
        }
        let Some(msg) = val.get("message") else {
            continue;
        };
        let level = msg.get("level").and_then(Value::as_str).unwrap_or("note");
        let severity = match level {
            "error" | "error: internal compiler error" => DiagnosticSeverity::Error,
            "warning" => DiagnosticSeverity::Warning,
            _ => continue,
        };
        let text = msg
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if text.is_empty() {
            continue;
        }
        let code = msg
            .get("code")
            .and_then(|c| c.get("code"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);

        let primary_span = msg
            .get("spans")
            .and_then(Value::as_array)
            .and_then(|spans| {
                spans
                    .iter()
                    .find(|s| s.get("is_primary").and_then(Value::as_bool) == Some(true))
                    .or_else(|| spans.first())
            });

        let (file, span_line, span_col) = if let Some(sp) = primary_span {
            (
                sp.get("file_name")
                    .and_then(Value::as_str)
                    .unwrap_or("<workspace>")
                    .to_owned(),
                sp.get("line_start").and_then(Value::as_u64).unwrap_or(1) as usize,
                sp.get("column_start").and_then(Value::as_u64).unwrap_or(1) as usize,
            )
        } else {
            ("<workspace>".into(), 1, 1)
        };

        out.push(Diagnostic {
            file,
            line: span_line,
            column: span_col,
            severity,
            code,
            message: text,
        });
    }
    out
}

/// Why a workspace diagnostics run produced no result.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DiagnosticsError {
    /// `cargo check` did not finish in time. This is not the same as "no errors".
    #[error("cargo check timed out after {0}s; diagnostics are unavailable")]
    TimedOut(u64),
    /// The OS sandbox could not be applied, so nothing was run.
    #[error("cargo check was not run: {0}")]
    Sandbox(String),
    /// Cargo failed before producing compiler diagnostics (missing deps, bad manifest, ...).
    #[error("cargo check failed to run: {0}")]
    Failed(String),
}

const DIAGNOSTICS_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_DIAGNOSTICS: usize = 64;

/// Runs `cargo check --offline --message-format=json` in `workspace` inside the OS sandbox
/// (workspace write, no network, scrubbed environment) and returns the diagnostics.
///
/// A timeout or a failed run is an error, never an empty list.
pub async fn try_run_workspace_diagnostics(
    workspace: &Path,
) -> Result<Vec<Diagnostic>, DiagnosticsError> {
    if !workspace.join("Cargo.toml").is_file() {
        return Ok(Vec::new());
    }
    let output = run_sandboxed_shell_with_strict(
        workspace,
        "cargo check --offline --message-format=json",
        SandboxMode::WorkspaceWrite,
        &EgressPolicy::deny_all(),
        DIAGNOSTICS_TIMEOUT,
        true,
    )
    .await
    .map_err(|err| match err {
        SandboxError::Timeout(secs) => DiagnosticsError::TimedOut(secs),
        SandboxError::EnforcementFailed(msg) => DiagnosticsError::Sandbox(msg),
        SandboxError::Io(err) => DiagnosticsError::Failed(err.to_string()),
    })?;
    let mut diags = parse_cargo_diagnostics(&output.stdout);
    if output.exit_code != 0 && diags.is_empty() {
        let tail: String = output
            .stderr
            .lines()
            .rev()
            .take(6)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n");
        return Err(DiagnosticsError::Failed(format!(
            "exit {}: {}",
            output.exit_code,
            tail.trim()
        )));
    }
    diags.truncate(MAX_DIAGNOSTICS);
    Ok(diags)
}

/// Like [`try_run_workspace_diagnostics`], but a failure is reported as a single error-level
/// diagnostic so callers that only handle a list never read a failure as "no errors".
pub async fn run_workspace_diagnostics(workspace: &Path) -> Vec<Diagnostic> {
    match try_run_workspace_diagnostics(workspace).await {
        Ok(diags) => diags,
        Err(err) => vec![Diagnostic {
            file: "<diagnostics>".into(),
            line: 1,
            column: 1,
            severity: DiagnosticSeverity::Error,
            code: None,
            message: err.to_string(),
        }],
    }
}
