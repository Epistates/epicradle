//! The audit list: one record for every call an MCP client makes, allowed or not.
//!
//! Records hold the client, the tool, its risk class, the outcome and a **summary** of the
//! arguments (key names, lengths, redacted and shortened values). They never hold a token or a
//! whole prompt. The list is a JSON-lines file (`~/.epicradle/mcp-audit.jsonl`, rotated at 5 MiB)
//! plus a bounded in-memory ring that `mcp_audit` and `epicradle mcp audit` read.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Mutex;

use epicradle_policy::SecretRedactor;
use epicradle_types::sync::lock;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// Most records kept in memory.
const RING_CAPACITY: usize = 500;
/// File size at which the log is rotated to `<name>.1`.
const ROTATE_BYTES: u64 = 5 * 1024 * 1024;
/// Most characters of any argument value kept in a summary.
const MAX_VALUE_CHARS: usize = 80;

/// How a call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// The tool ran and succeeded.
    Ok,
    /// The tool ran and failed, or its arguments were refused downstream.
    Error,
    /// The client lacked the capability, was unknown or revoked.
    Denied,
}

/// One audited call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditEntry {
    /// RFC 3339 time.
    pub ts: String,
    /// Client id (or `unknown` when the call carried no valid identity).
    pub client: String,
    /// `stdio` or `http`.
    pub transport: String,
    /// Tool name.
    pub tool: String,
    /// Risk class name, or `unknown` for a tool that does not exist.
    pub risk: String,
    /// How it ended.
    pub outcome: Outcome,
    /// Wall time in milliseconds.
    pub duration_ms: u64,
    /// Session the call named, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Size of the result text in bytes.
    pub result_bytes: usize,
    /// Argument summary (never raw prompts or secrets).
    pub args: Value,
    /// Why a call was denied or what failed. Short.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// For an `approve`-class call: what was decided, with its arguments in full (secrets
    /// redacted, long text cut, long lists cut), so a grant or an approval can be reviewed later
    /// without the summary's "{N keys}".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<Value>,
}

/// `text` with secrets redacted, for an error message or any other free text that goes in a record.
#[must_use]
pub fn redact_text(text: &str) -> String {
    SecretRedactor::redact(text).text
}

/// Most characters of a string kept in a decision record.
const MAX_DECISION_CHARS: usize = 400;
/// Most items of a list kept in a decision record.
const MAX_DECISION_ITEMS: usize = 20;
/// Deepest nesting kept in a decision record.
const MAX_DECISION_DEPTH: usize = 6;

/// The arguments of an `approve`-class call as the record of the decision: the structure is
/// kept (a grant's pattern, scope and mode are visible), strings are redacted and cut, lists are
/// cut, and nothing deeper than a few levels is kept.
#[must_use]
pub fn summarize_decision(args: &Map<String, Value>) -> Value {
    fn walk(value: &Value, depth: usize) -> Value {
        match value {
            Value::String(s) => {
                let redacted = redact_text(s);
                if redacted.chars().count() > MAX_DECISION_CHARS {
                    let short: String = redacted.chars().take(MAX_DECISION_CHARS).collect();
                    json!(format!("{short}\u{2026} ({} chars)", s.chars().count()))
                } else {
                    json!(redacted)
                }
            }
            _ if depth >= MAX_DECISION_DEPTH => json!("\u{2026}"),
            Value::Array(items) => {
                let mut out: Vec<Value> = items
                    .iter()
                    .take(MAX_DECISION_ITEMS)
                    .map(|v| walk(v, depth + 1))
                    .collect();
                if items.len() > MAX_DECISION_ITEMS {
                    out.push(json!(format!(
                        "\u{2026} {} more",
                        items.len() - MAX_DECISION_ITEMS
                    )));
                }
                Value::Array(out)
            }
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(k, v)| (k.clone(), walk(v, depth + 1)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }
    walk(&Value::Object(args.clone()), 0)
}

/// Summarises tool arguments for the audit list: names, kinds and short redacted values.
#[must_use]
pub fn summarize_args(args: &Map<String, Value>) -> Value {
    let mut out = Map::new();
    for (key, value) in args {
        let summary = match value {
            Value::String(s) => {
                let redacted = SecretRedactor::redact(s).text;
                let short: String = redacted.chars().take(MAX_VALUE_CHARS).collect();
                if redacted.chars().count() > MAX_VALUE_CHARS {
                    json!(format!("{short}… ({} chars)", s.chars().count()))
                } else {
                    json!(short)
                }
            }
            Value::Array(items) => json!(format!("[{} items]", items.len())),
            Value::Object(map) => json!(format!("{{{} keys}}", map.len())),
            other => other.clone(),
        };
        out.insert(key.clone(), summary);
    }
    Value::Object(out)
}

/// The audit list.
#[derive(Debug)]
pub struct AuditLog {
    path: Option<PathBuf>,
    ring: Mutex<VecDeque<AuditEntry>>,
}

impl AuditLog {
    /// A log that appends to `path` (and keeps the recent entries in memory).
    #[must_use]
    pub fn new(path: Option<PathBuf>) -> Self {
        Self {
            path,
            ring: Mutex::new(VecDeque::new()),
        }
    }

    /// The default file under `data_dir`.
    #[must_use]
    pub fn default_path(data_dir: &std::path::Path) -> PathBuf {
        data_dir.join("mcp-audit.jsonl")
    }

    /// Records one call. A file error is logged and does not fail the call.
    pub fn record(&self, entry: AuditEntry) {
        if let Some(path) = &self.path
            && let Err(err) = append_line(path, &entry)
        {
            tracing::warn!("MCP audit file {} not written: {err}", path.display());
        }
        let mut ring = lock(&self.ring);
        if ring.len() == RING_CAPACITY {
            ring.pop_front();
        }
        ring.push_back(entry);
    }

    /// Records a refused sign-in over HTTP. `recent` is how many failed in the last minute and
    /// `unrecorded` how many since the previous record: failures are written at a bounded rate so
    /// a guesser cannot fill the log.
    pub fn record_auth_failure(&self, reason: &str, recent: usize, unrecorded: u32) {
        let mut detail = reason.to_owned();
        if unrecorded > 0 {
            let _ = write!(detail, " (+{unrecorded} more since the last record)");
        }
        self.record(AuditEntry {
            ts: jiff::Timestamp::now().to_string(),
            client: "unknown".into(),
            transport: "http".into(),
            tool: "(sign-in)".into(),
            risk: "unknown".into(),
            outcome: Outcome::Denied,
            duration_ms: 0,
            session_id: None,
            result_bytes: 0,
            args: json!({ "failed_in_last_minute": recent }),
            detail: Some(detail),
            decision: None,
        });
    }

    /// The newest `limit` entries (newest last), optionally of one client.
    #[must_use]
    pub fn recent(&self, limit: usize, client: Option<&str>) -> Vec<AuditEntry> {
        let ring = lock(&self.ring);
        let mut picked: Vec<AuditEntry> = ring
            .iter()
            .rev()
            .filter(|e| client.is_none_or(|c| e.client == c))
            .take(limit)
            .cloned()
            .collect();
        picked.reverse();
        picked
    }

    /// Reads the newest `limit` entries from the file (for `epicradle mcp audit`, a separate process).
    #[must_use]
    pub fn read_file_tail(path: &std::path::Path, limit: usize) -> Vec<AuditEntry> {
        let Ok(raw) = fs::read_to_string(path) else {
            return Vec::new();
        };
        let mut entries: Vec<AuditEntry> = raw
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        let skip = entries.len().saturating_sub(limit);
        entries.drain(..skip);
        entries
    }
}

fn append_line(path: &std::path::Path, entry: &AuditEntry) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt as _;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    if fs::metadata(path).is_ok_and(|m| m.len() >= ROTATE_BYTES) {
        let rotated = path.with_extension("jsonl.1");
        let _ = fs::rename(path, rotated);
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)?;
    let mut line = serde_json::to_vec(entry).map_err(std::io::Error::other)?;
    line.push(b'\n');
    file.write_all(&line)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(client: &str, tool: &str, outcome: Outcome) -> AuditEntry {
        AuditEntry {
            ts: "2026-01-01T00:00:00Z".into(),
            client: client.into(),
            transport: "stdio".into(),
            tool: tool.into(),
            risk: "read".into(),
            outcome,
            duration_ms: 1,
            session_id: None,
            result_bytes: 0,
            args: json!({}),
            detail: None,
            decision: None,
        }
    }

    #[test]
    fn a_decision_keeps_its_structure_and_loses_secrets_and_bulk() {
        let args = json!({
            "grant": { "kind": "command_prefix", "prefix": "cargo test", "scopes": ["a", "b"] },
            "reason": "x".repeat(1000),
            "note": "token is sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            "many": (0..50).collect::<Vec<_>>(),
        });
        let summary = summarize_decision(args.as_object().unwrap());
        assert_eq!(summary["grant"]["prefix"], "cargo test");
        assert_eq!(summary["grant"]["scopes"], json!(["a", "b"]));
        assert!(
            summary["reason"]
                .as_str()
                .unwrap()
                .ends_with("(1000 chars)")
        );
        assert!(!summary["note"].as_str().unwrap().contains("AAAAAAAAAA"));
        assert_eq!(
            summary["many"].as_array().unwrap().len(),
            MAX_DECISION_ITEMS + 1
        );
    }

    #[test]
    fn redact_text_removes_a_secret_from_an_error_message() {
        let out = redact_text(
            "upstream said: key sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA is bad",
        );
        assert!(!out.contains("AAAAAAAAAA"), "{out}");
    }

    #[test]
    fn summaries_shorten_and_redact_values() {
        let mut args = Map::new();
        args.insert("prompt".into(), json!("x".repeat(500)));
        args.insert(
            "note".into(),
            json!("use AKIAIOSFODNN7EXAMPLE for the bucket"),
        );
        args.insert("limit".into(), json!(5));
        args.insert("ids".into(), json!(["a", "b"]));
        let summary = summarize_args(&args);
        let prompt = summary["prompt"].as_str().unwrap();
        assert!(prompt.contains("500 chars") && prompt.chars().count() < 120);
        assert!(
            !summary["note"]
                .as_str()
                .unwrap()
                .contains("AKIAIOSFODNN7EXAMPLE")
        );
        assert_eq!(summary["limit"], 5);
        assert_eq!(summary["ids"], "[2 items]");
    }

    #[test]
    fn entries_reach_the_file_and_the_ring_and_filter_by_client() {
        let dir = tempfile::tempdir().unwrap();
        let path = AuditLog::default_path(dir.path());
        let log = AuditLog::new(Some(path.clone()));
        log.record(entry("a", "session_list", Outcome::Ok));
        log.record(entry("b", "session_approve", Outcome::Denied));
        assert_eq!(log.recent(10, None).len(), 2);
        assert_eq!(log.recent(10, Some("b"))[0].outcome, Outcome::Denied);
        let from_file = AuditLog::read_file_tail(&path, 10);
        assert_eq!(from_file.len(), 2);
        assert_eq!(from_file[1].tool, "session_approve");
    }

    #[test]
    fn the_ring_is_bounded() {
        let log = AuditLog::new(None);
        for _ in 0..(RING_CAPACITY + 20) {
            log.record(entry("a", "t", Outcome::Ok));
        }
        assert_eq!(log.recent(10_000, None).len(), RING_CAPACITY);
    }
}
