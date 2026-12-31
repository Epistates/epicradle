//! Developer-mode tools: read-only access to epiCradle's own database.
//!
//! `epicradle --dev` (or `EPICRADLE_DEV=1`) registers four tools through [`register_dev_tools`] so a
//! developer, and the model, can look at conversation history and raw logs:
//!
//! - `dev_sql`: one read-only SQL statement against `<data_dir>/events.db`.
//! - `dev_schema`: the tables, columns and indexes, to write queries from.
//! - `dev_events`: the events of one session, filtered by sequence range and kind.
//! - `dev_blob`: one content-addressed blob under `<data_dir>/blobs`.
//!
//! None of them can write. Several independent layers enforce that:
//!
//! 1. Every call opens its own connection with `SQLITE_OPEN_READ_ONLY` and `PRAGMA query_only=ON`.
//!    The writer connection of the event store is never used.
//! 2. `dev_sql` accepts a single statement that starts with `SELECT`, `WITH`, `EXPLAIN` (of a
//!    `SELECT`/`WITH`) or an allow-listed read `PRAGMA` (such as `table_info`). Anything else, a
//!    second statement, or a PRAGMA assignment is rejected before SQLite sees it.
//! 3. A `SELECT`/`WITH` statement must also be reported read-only by SQLite itself, so
//!    `WITH ... DELETE` is refused.
//! 4. `dev_blob` reads the blob file directly. It does not open the blob store, which would
//!    create folders and remove temporary files.
//!
//! Everything text-like that is returned goes through [`SecretRedactor`] first. Values of
//! columns whose name says they hold a credential are masked as well. Output is bounded in rows,
//! per-cell size and total size, and says so when it was cut.
//!
//! The results are marked [`TrustLevel::UntrustedExternal`]: history holds web pages, file
//! contents and earlier prompts, and none of that may be treated as instructions.

use std::fmt::Write as _;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use epicradle_policy::SecretRedactor;
use epicradle_types::{BlobHash, ToolDefinition, ToolOutput, TrustLevel};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value, json};

use crate::tools::{Tool, ToolContext, ToolExecution, ToolFuture, ToolRegistry};

/// Name of the event database inside the data directory.
const DB_FILE: &str = "events.db";
/// Rows `dev_sql` returns when `limit` is not given.
const DEFAULT_ROWS: usize = 100;
/// The most rows `dev_sql` ever returns.
const MAX_ROWS: usize = 1000;
/// Longest text cell, in characters, before it is cut.
const MAX_CELL_CHARS: usize = 2000;
/// Largest result, in bytes of JSON, before rows are dropped.
const MAX_OUTPUT_BYTES: usize = 200 * 1024;
/// A text value longer than this is cut before redaction, so a huge cell is cheap to scan.
const PRE_REDACT_BYTES: usize = 64 * 1024;
/// Most payload bytes of one event that are scanned and shown.
const MAX_EVENT_SCAN_BYTES: usize = 256 * 1024;
/// Events `dev_events` returns when `limit` is not given.
const DEFAULT_EVENTS: usize = 50;
/// The most events `dev_events` ever returns.
const MAX_EVENTS: usize = 500;
/// Payload characters per event when `payload_chars` is not given.
const DEFAULT_PAYLOAD_CHARS: usize = 8_000;
/// The most payload characters per event.
const MAX_PAYLOAD_CHARS: usize = 50_000;
/// Bytes of a blob returned when `max_bytes` is not given.
const DEFAULT_BLOB_BYTES: usize = 64 * 1024;
/// The most bytes of a blob ever returned.
const MAX_BLOB_BYTES: usize = 256 * 1024;
/// Extra blob bytes read past the cap so a secret that ends at the cut is still recognized.
const BLOB_REDACTION_SLACK: usize = 1024;
/// How long to wait for a lock held by the writer.
const BUSY_TIMEOUT: Duration = Duration::from_secs(2);
/// A query running longer than this is interrupted.
const QUERY_TIMEOUT: Duration = Duration::from_secs(15);

/// Read-only `PRAGMA`s `dev_sql` accepts, without assignment.
const ALLOWED_PRAGMAS: &[&str] = &[
    "table_info",
    "table_xinfo",
    "table_list",
    "index_list",
    "index_info",
    "index_xinfo",
    "foreign_key_list",
    "database_list",
    "collation_list",
    "compile_options",
    "function_list",
    "module_list",
    "page_count",
    "page_size",
    "freelist_count",
    "schema_version",
    "user_version",
    "data_version",
    "encoding",
];

/// Column-name fragments whose text values are masked whatever they contain.
const SECRET_COLUMN_HINTS: &[&str] = &[
    "secret",
    "token",
    "password",
    "passwd",
    "credential",
    "api_key",
    "apikey",
    "private_key",
    "signing",
];

/// Where the tools look, fixed when they are registered.
#[derive(Clone)]
struct DevPaths {
    db: PathBuf,
    blobs: PathBuf,
}

impl DevPaths {
    fn new(data_dir: &Path) -> Self {
        Self {
            db: data_dir.join(DB_FILE),
            blobs: data_dir.join("blobs"),
        }
    }
}

/// Registers `dev_sql`, `dev_schema`, `dev_events` and `dev_blob`, reading `data_dir`.
///
/// Call it only in developer mode; without it the tools do not exist.
pub fn register_dev_tools(registry: &mut ToolRegistry, data_dir: &Path) {
    let paths = DevPaths::new(data_dir);
    registry.register(Arc::new(DevSqlTool(paths.clone())));
    registry.register(Arc::new(DevSchemaTool(paths.clone())));
    registry.register(Arc::new(DevEventsTool(paths.clone())));
    registry.register(Arc::new(DevBlobTool(paths)));
}

// ---------------------------------------------------------------------------------------------
// Tool wrappers
// ---------------------------------------------------------------------------------------------

struct DevSqlTool(DevPaths);
struct DevSchemaTool(DevPaths);
struct DevEventsTool(DevPaths);
struct DevBlobTool(DevPaths);

impl Tool for DevSqlTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "dev_sql".into(),
            description: "DEVELOPER MODE, read-only. Run ONE read-only SQL statement (SELECT, WITH, EXPLAIN SELECT, or a read PRAGMA such as `PRAGMA table_info(events)`) against epiCradle's own SQLite database `<data_dir>/events.db`, which holds every conversation and log. Entry points: `sessions` (id, created_at, updated_at, workspace, title, model, parent_session_id, root_session_id, crewmate_id, agent_class, archived_at); `events` (session_id, seq, id, timestamp, kind, payload_json; one row per conversation event, the event itself is under `$.kind` in payload_json, e.g. `json_extract(payload_json,'$.kind.type')`); `events_fts` (full-text index of event text: `SELECT session_id, seq FROM events_fts WHERE events_fts MATCH 'word'`); `provider_attempts` and the view `current_attempts` (model call cost ledger); and crewmates, memory_facts, artifacts, action_cards, missions, schedules, trigger_runs, mesh_nodes, deployments. Call `dev_schema` first for the exact columns. Inserts, updates, deletes, DDL, ATTACH, writable PRAGMAs and several statements are rejected. Rows are capped (default 100, max 1000), text cells are cut at 2000 characters, the whole result at about 200 KB, and secrets are redacted; the result says `truncated` when something was cut, so narrow the query or page with LIMIT/OFFSET or `WHERE seq > N`.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "sql": { "type": "string", "description": "One SELECT, WITH, EXPLAIN SELECT or read-only PRAGMA statement" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_ROWS, "description": "Most rows to return (default 100, max 1000)" }
                },
                "required": ["sql"]
            }),
            read_only: true,
        }
    }

    fn execute<'a>(&'a self, _ctx: &'a ToolContext, args: Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let Some(sql) = args.get("sql").and_then(Value::as_str) else {
                return Ok(failure("`sql` is required and must be a string"));
            };
            let limit = clamp_arg(&args, "limit", DEFAULT_ROWS, 1, MAX_ROWS);
            let sql = sql.to_owned();
            let result = with_db(&self.0.db, move |conn| run_sql(conn, &sql, limit)).await;
            Ok(finish(result, TrustLevel::UntrustedExternal))
        })
    }
}

impl Tool for DevSchemaTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "dev_schema".into(),
            description: "DEVELOPER MODE, read-only. List every table and view of epiCradle's own database (`<data_dir>/events.db`) with its columns (name, type, not-null, primary-key position) and indexes. Use it before writing a `dev_sql` query. The main tables are `sessions` and `events` (`events.payload_json` holds the serialized event; `events.kind` is its snake_case type such as `turn_started`, `assistant_message`, `tool_call_requested`); `events_fts` is the full-text index, and `provider_attempts` is the model-call ledger.".into(),
            input_schema: json!({ "type": "object", "properties": {} }),
            read_only: true,
        }
    }

    fn execute<'a>(&'a self, _ctx: &'a ToolContext, _args: Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let result = with_db(&self.0.db, schema_report).await;
            Ok(finish(result, TrustLevel::WorkspaceData))
        })
    }
}

impl Tool for DevEventsTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "dev_events".into(),
            description: "DEVELOPER MODE, read-only. Read the raw events of one session from epiCradle's own database, oldest first: seq, timestamp, kind and the payload (parsed JSON, pretty printed). Filter with `from_seq` / `to_seq` (inclusive) and `kind` (exact `events.kind` value such as `turn_started`, `assistant_message`, `tool_call_requested`; list the kinds with `dev_sql`: `SELECT kind, count(*) FROM events WHERE session_id = '...' GROUP BY kind`). Find session ids with `dev_sql`: `SELECT id, title, updated_at FROM sessions ORDER BY updated_at DESC`. Output is bounded: when it is cut, `truncated` is true and `next_from_seq` says where to continue. Secrets are redacted.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "description": "Session id (`sessions.id`)" },
                    "from_seq": { "type": "integer", "minimum": 0, "description": "First sequence number, inclusive" },
                    "to_seq": { "type": "integer", "minimum": 0, "description": "Last sequence number, inclusive" },
                    "kind": { "type": "string", "description": "Only events of this `events.kind`" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_EVENTS, "description": "Most events to return (default 50, max 500)" },
                    "order": { "type": "string", "enum": ["asc", "desc"], "description": "`asc` (default) is oldest first; `desc` returns the newest events first" },
                    "payload_chars": { "type": "integer", "minimum": 100, "maximum": MAX_PAYLOAD_CHARS, "description": "Most payload characters per event (default 8000, max 50000)" }
                },
                "required": ["session_id"]
            }),
            read_only: true,
        }
    }

    fn execute<'a>(&'a self, _ctx: &'a ToolContext, args: Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let query = match EventsQuery::from_args(&args) {
                Ok(query) => query,
                Err(message) => return Ok(failure(&message)),
            };
            let result = with_db(&self.0.db, move |conn| events_report(conn, &query)).await;
            Ok(finish(result, TrustLevel::UntrustedExternal))
        })
    }
}

impl Tool for DevBlobTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "dev_blob".into(),
            description: "DEVELOPER MODE, read-only. Read one content-addressed blob from epiCradle's blob store (`<data_dir>/blobs`) by its 64-character lowercase hex BLAKE3 hash, such as a hash found in an event's `payload_json` (`dev_events` / `dev_sql`). Returns the text (invalid UTF-8 replaced) with secrets redacted, or a note that the blob is binary. At most `max_bytes` (default 64 KiB, max 256 KiB) are returned; `truncated` says when the blob is larger.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "hash": { "type": "string", "description": "64 lowercase hex characters" },
                    "max_bytes": { "type": "integer", "minimum": 1, "maximum": MAX_BLOB_BYTES, "description": "Most bytes to return (default 65536, max 262144)" }
                },
                "required": ["hash"]
            }),
            read_only: true,
        }
    }

    fn execute<'a>(&'a self, _ctx: &'a ToolContext, args: Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let Some(hash) = args.get("hash").and_then(Value::as_str) else {
                return Ok(failure("`hash` is required and must be a string"));
            };
            let cap = clamp_arg(&args, "max_bytes", DEFAULT_BLOB_BYTES, 1, MAX_BLOB_BYTES);
            let blobs = self.0.blobs.clone();
            let hash = hash.to_owned();
            let result = tokio::task::spawn_blocking(move || read_blob(&blobs, &hash, cap))
                .await
                .unwrap_or_else(|e| Err(format!("blob read failed: {e}")));
            Ok(finish(result, TrustLevel::UntrustedExternal))
        })
    }
}

fn failure(message: &str) -> ToolExecution {
    ToolExecution {
        output: ToolOutput::err(message),
        snapshots: Vec::new(),
    }
}

fn finish(result: Result<String, String>, trust: TrustLevel) -> ToolExecution {
    let output = match result {
        Ok(content) => {
            let mut output = ToolOutput::ok(content);
            output.trust = trust;
            output
        }
        Err(message) => ToolOutput::err(message),
    };
    ToolExecution {
        output,
        snapshots: Vec::new(),
    }
}

/// An optional unsigned integer argument, clamped to `min..=max`.
fn clamp_arg(args: &Value, name: &str, default: usize, min: usize, max: usize) -> usize {
    args.get(name)
        .and_then(Value::as_u64)
        .map_or(default, |v| usize::try_from(v).unwrap_or(max))
        .clamp(min, max)
}

// ---------------------------------------------------------------------------------------------
// Database access
// ---------------------------------------------------------------------------------------------

/// Opens a fresh connection that cannot write.
fn open_read_only(path: &Path) -> Result<Connection, String> {
    if !path.is_file() {
        return Err(format!(
            "no database at {}: nothing has been recorded in this data directory yet",
            path.display()
        ));
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("open database read-only: {e}"))?;
    conn.busy_timeout(BUSY_TIMEOUT)
        .map_err(|e| format!("set busy timeout: {e}"))?;
    // Belt and braces: the connection is already read-only.
    conn.pragma_update(None, "query_only", "ON")
        .map_err(|e| format!("enable query_only: {e}"))?;
    Ok(conn)
}

/// Runs `work` on a blocking thread with a fresh read-only connection, interrupting it when it
/// takes longer than [`QUERY_TIMEOUT`].
async fn with_db<T, F>(path: &Path, work: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&Connection) -> Result<T, String> + Send + 'static,
{
    let conn = open_read_only(path)?;
    let interrupt = conn.get_interrupt_handle();
    let mut task = tokio::task::spawn_blocking(move || work(&conn));
    match tokio::time::timeout(QUERY_TIMEOUT, &mut task).await {
        Ok(Ok(result)) => result,
        Ok(Err(e)) => Err(format!("database task failed: {e}")),
        Err(_) => {
            interrupt.interrupt();
            let _ = task.await;
            Err(format!(
                "the query ran longer than {} seconds and was interrupted; narrow it",
                QUERY_TIMEOUT.as_secs()
            ))
        }
    }
}

// ---------------------------------------------------------------------------------------------
// dev_sql
// ---------------------------------------------------------------------------------------------

/// What a validated statement starts with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lead {
    /// `SELECT` or `WITH`: SQLite must also report it read-only.
    Query,
    /// `EXPLAIN` of a query.
    Explain,
    /// An allow-listed `PRAGMA` without assignment.
    Pragma,
}

const MULTIPLE_STATEMENTS: &str = "only one SQL statement is allowed per call";

/// Strips comments and one trailing `;`, and refuses a second statement.
///
/// Quoted text (`'..'`, `".."`, `` `..` ``, `[..]`) is copied unchanged, so a `;` inside it is
/// not a separator.
fn single_statement(sql: &str) -> Result<String, String> {
    let mut out = String::with_capacity(sql.len());
    let mut chars = sql.chars().peekable();
    let mut ended = false;
    while let Some(c) = chars.next() {
        match c {
            '\'' | '"' | '`' | '[' => {
                if ended {
                    return Err(MULTIPLE_STATEMENTS.into());
                }
                let close = if c == '[' { ']' } else { c };
                out.push(c);
                for d in chars.by_ref() {
                    out.push(d);
                    if d == close {
                        break;
                    }
                }
            }
            '-' if chars.peek() == Some(&'-') => {
                for d in chars.by_ref() {
                    if d == '\n' {
                        break;
                    }
                }
                out.push(' ');
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = ' ';
                for d in chars.by_ref() {
                    if prev == '*' && d == '/' {
                        break;
                    }
                    prev = d;
                }
                out.push(' ');
            }
            ';' => ended = true,
            c if c.is_whitespace() => out.push(c),
            c => {
                if ended {
                    return Err(MULTIPLE_STATEMENTS.into());
                }
                out.push(c);
            }
        }
    }
    let statement = out.trim().to_owned();
    if statement.is_empty() {
        return Err("the SQL statement is empty".into());
    }
    Ok(statement)
}

fn words(statement: &str) -> impl Iterator<Item = String> + '_ {
    statement
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase)
}

/// Accepts only read-only statements and says what kind it is.
fn validate_sql(sql: &str) -> Result<Lead, String> {
    let statement = single_statement(sql)?;
    let mut tokens = words(&statement);
    match tokens.next().as_deref() {
        Some("select" | "with") => Ok(Lead::Query),
        Some("explain") => {
            let mut next = tokens.next();
            if next.as_deref() == Some("query") {
                tokens.next(); // "plan"
                next = tokens.next();
            }
            if matches!(next.as_deref(), Some("select" | "with")) {
                Ok(Lead::Explain)
            } else {
                Err("EXPLAIN is only allowed in front of SELECT or WITH".into())
            }
        }
        Some("pragma") => {
            validate_pragma(&statement)?;
            Ok(Lead::Pragma)
        }
        other => Err(format!(
            "only SELECT, WITH, EXPLAIN SELECT and read-only PRAGMA statements are allowed (got `{}`)",
            other.unwrap_or("")
        )),
    }
}

fn validate_pragma(statement: &str) -> Result<(), String> {
    let start = statement
        .to_ascii_lowercase()
        .find("pragma")
        .map_or(0, |i| i + "pragma".len());
    let rest = statement[start..].trim();
    if rest.contains('=') {
        return Err("PRAGMA assignments are not allowed".into());
    }
    let name = rest
        .split(|c: char| c == '(' || c.is_whitespace())
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if !ALLOWED_PRAGMAS.contains(&name.as_str()) {
        return Err(format!(
            "PRAGMA `{name}` is not allowed; allowed: {}",
            ALLOWED_PRAGMAS.join(", ")
        ));
    }
    let after = rest[name.len()..].trim();
    if !(after.is_empty() || (after.starts_with('(') && after.ends_with(')'))) {
        return Err("PRAGMA takes at most one argument in parentheses".into());
    }
    Ok(())
}

fn is_secret_column(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    SECRET_COLUMN_HINTS.iter().any(|hint| lower.contains(hint))
}

/// The longest prefix of `s` that is at most `max` bytes and ends on a character boundary.
fn prefix_bytes(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Redacts secrets in `raw`, then cuts it to `max_chars` characters. Returns the text and
/// whether it was cut. Redaction comes first so a cut never leaves half a secret.
fn clean_text(raw: &str, max_chars: usize) -> (String, bool) {
    let redacted = SecretRedactor::redact(prefix_bytes(raw, PRE_REDACT_BYTES)).text;
    match redacted.char_indices().nth(max_chars) {
        None => (redacted, raw.len() > PRE_REDACT_BYTES),
        Some((cut, _)) => {
            let total = raw.chars().count();
            (
                format!(
                    "{}…[truncated: {total} chars in the stored value]",
                    &redacted[..cut]
                ),
                true,
            )
        }
    }
}

/// A cell as JSON. `cut` is set when a long text value was shortened.
fn cell_value(column: &str, value: ValueRef<'_>, cut: &mut bool) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::from(i),
        ValueRef::Real(f) => serde_json::Number::from_f64(f)
            .map_or_else(|| Value::String(f.to_string()), Value::Number),
        ValueRef::Text(bytes) => {
            let text = String::from_utf8_lossy(bytes);
            if !text.is_empty()
                && is_secret_column(column)
                && !text.starts_with("epicradle-secret-ref:")
            {
                Value::String("[REDACTED:column]".into())
            } else {
                let (clean, was_cut) = clean_text(&text, MAX_CELL_CHARS);
                *cut |= was_cut;
                Value::String(clean)
            }
        }
        ValueRef::Blob(bytes) => Value::String(format!("<blob, {} bytes>", bytes.len())),
    }
}

/// Column names made unique, so every one survives as a key of the row object.
fn unique_names(names: &[&str]) -> Vec<String> {
    let mut seen: Vec<String> = Vec::with_capacity(names.len());
    for name in names {
        let mut candidate = (*name).to_owned();
        let mut n = 2;
        while seen.contains(&candidate) {
            candidate = format!("{name}_{n}");
            n += 1;
        }
        seen.push(candidate);
    }
    seen
}

fn run_sql(conn: &Connection, sql: &str, limit: usize) -> Result<String, String> {
    let lead = validate_sql(sql)?;
    let mut stmt = conn.prepare(sql).map_err(|e| format!("SQL error: {e}"))?;
    if matches!(lead, Lead::Query | Lead::Explain) && !stmt.readonly() {
        return Err("SQLite reports this statement as not read-only; it was not run".into());
    }
    let raw_names: Vec<&str> = stmt.column_names().collect();
    let columns = unique_names(&raw_names);
    let raw_columns: Vec<String> = raw_names.iter().map(|s| (*s).to_owned()).collect();

    let mut rows_out: Vec<Value> = Vec::new();
    let mut used = 0usize;
    let mut truncated = false;
    let mut cells_cut = false;
    let mut note: Option<String> = None;
    let mut rows = stmt.query([]).map_err(|e| format!("SQL error: {e}"))?;
    while let Some(row) = rows.next().map_err(|e| format!("SQL error: {e}"))? {
        if rows_out.len() >= limit {
            truncated = true;
            note = Some(format!(
                "stopped after {limit} rows; add a WHERE or LIMIT/OFFSET, or raise `limit` (max {MAX_ROWS})"
            ));
            break;
        }
        let mut object = Map::with_capacity(columns.len());
        for (i, name) in columns.iter().enumerate() {
            let value = row.get_ref(i).map_err(|e| format!("SQL error: {e}"))?;
            object.insert(
                name.clone(),
                cell_value(&raw_columns[i], value, &mut cells_cut),
            );
        }
        let object = Value::Object(object);
        let size = object.to_string().len() + 1;
        if used + size > MAX_OUTPUT_BYTES {
            truncated = true;
            note = Some(format!(
                "stopped at {} rows because the result reached {} KB; select fewer columns or rows",
                rows_out.len(),
                MAX_OUTPUT_BYTES / 1024
            ));
            break;
        }
        used += size;
        rows_out.push(object);
    }

    if cells_cut {
        truncated = true;
        let cells = format!(
            "text cells longer than {MAX_CELL_CHARS} characters were cut; use substr() or json_extract() to read the part you need"
        );
        note = Some(match note {
            Some(existing) => format!("{existing}; {cells}"),
            None => cells,
        });
    }

    let mut result = json!({
        "columns": columns,
        "row_count": rows_out.len(),
        "rows": rows_out,
        "truncated": truncated,
    });
    if let Some(note) = note {
        result["note"] = Value::String(note);
    }
    Ok(result.to_string())
}

// ---------------------------------------------------------------------------------------------
// dev_schema
// ---------------------------------------------------------------------------------------------

fn schema_report(conn: &Connection) -> Result<String, String> {
    let db = |e: rusqlite::Error| format!("read schema: {e}");
    let mut stmt = conn
        .prepare(
            "SELECT type, name, tbl_name, sql FROM sqlite_master \
             WHERE name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY type DESC, name",
        )
        .map_err(db)?;
    let entries: Vec<(String, String, String, Option<String>)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .map_err(db)?
        .collect::<Result<_, _>>()
        .map_err(db)?;

    let virtual_tables: Vec<&str> = entries
        .iter()
        .filter(|(kind, _, _, sql)| {
            kind == "table"
                && sql
                    .as_deref()
                    .is_some_and(|s| s.to_ascii_uppercase().starts_with("CREATE VIRTUAL TABLE"))
        })
        .map(|(_, name, _, _)| name.as_str())
        .collect();
    let is_shadow = |name: &str| {
        virtual_tables.iter().any(|v| {
            name.strip_prefix(*v)
                .and_then(|rest| rest.strip_prefix('_'))
                .is_some_and(|suffix| {
                    matches!(suffix, "data" | "idx" | "content" | "docsize" | "config")
                })
        })
    };

    let mut tables = Vec::new();
    for (kind, name, _, sql) in &entries {
        if kind != "table" && kind != "view" {
            continue;
        }
        if is_shadow(name) {
            continue;
        }
        let mut col_stmt = conn
            .prepare("SELECT name, type, \"notnull\", pk FROM pragma_table_info(?1) ORDER BY cid")
            .map_err(db)?;
        let columns: Vec<Value> = col_stmt
            .query_map([name], |r| {
                Ok(json!({
                    "name": r.get::<_, String>(0)?,
                    "type": r.get::<_, String>(1)?,
                    "notnull": r.get::<_, i64>(2)? != 0,
                    "pk": r.get::<_, i64>(3)?,
                }))
            })
            .map_err(db)?
            .collect::<Result<_, _>>()
            .map_err(db)?;

        let mut idx_stmt = conn
            .prepare("SELECT name, \"unique\", partial FROM pragma_index_list(?1) ORDER BY seq")
            .map_err(db)?;
        let index_rows: Vec<(String, bool, bool)> = idx_stmt
            .query_map([name], |r| {
                Ok((
                    r.get(0)?,
                    r.get::<_, i64>(1)? != 0,
                    r.get::<_, i64>(2)? != 0,
                ))
            })
            .map_err(db)?
            .collect::<Result<_, _>>()
            .map_err(db)?;
        let mut indexes = Vec::new();
        for (index_name, unique, partial) in index_rows {
            let mut info = conn
                .prepare("SELECT name FROM pragma_index_info(?1) ORDER BY seqno")
                .map_err(db)?;
            let index_columns: Vec<String> = info
                .query_map([&index_name], |r| {
                    Ok(r.get::<_, Option<String>>(0)?
                        .unwrap_or_else(|| "<expression>".into()))
                })
                .map_err(db)?
                .collect::<Result<_, _>>()
                .map_err(db)?;
            indexes.push(json!({
                "name": index_name,
                "unique": unique,
                "partial": partial,
                "columns": index_columns,
            }));
        }

        let virtual_kind = sql
            .as_deref()
            .is_some_and(|s| s.to_ascii_uppercase().starts_with("CREATE VIRTUAL TABLE"));
        tables.push(json!({
            "name": name,
            "kind": if kind == "view" { "view" } else if virtual_kind { "virtual table" } else { "table" },
            "columns": columns,
            "indexes": indexes,
        }));
    }

    Ok(serde_json::to_string_pretty(&json!({
        "database": DB_FILE,
        "tables": tables,
        "hints": [
            "events.payload_json is the serialized event envelope; the event is under $.kind (use json_extract).",
            "events.kind is the snake_case event type, for example turn_started or assistant_message.",
            "Full-text search: SELECT session_id, seq FROM events_fts WHERE events_fts MATCH 'word'.",
            "FTS5 shadow tables (events_fts_data, ...) are left out of this list.",
        ],
    }))
    .unwrap_or_default())
}

// ---------------------------------------------------------------------------------------------
// dev_events
// ---------------------------------------------------------------------------------------------

struct EventsQuery {
    session_id: String,
    from_seq: Option<i64>,
    to_seq: Option<i64>,
    kind: Option<String>,
    limit: usize,
    descending: bool,
    payload_chars: usize,
}

impl EventsQuery {
    fn from_args(args: &Value) -> Result<Self, String> {
        let session_id = args
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("`session_id` is required and must be a non-empty string")?
            .to_owned();
        let seq = |name: &str| -> Result<Option<i64>, String> {
            match args.get(name) {
                None | Some(Value::Null) => Ok(None),
                Some(v) => v
                    .as_u64()
                    .and_then(|n| i64::try_from(n).ok())
                    .map(Some)
                    .ok_or_else(|| format!("`{name}` must be a non-negative integer")),
            }
        };
        let descending = match args.get("order").and_then(Value::as_str) {
            None | Some("asc") => false,
            Some("desc") => true,
            Some(other) => return Err(format!("`order` must be `asc` or `desc`, not `{other}`")),
        };
        Ok(Self {
            session_id,
            from_seq: seq("from_seq")?,
            to_seq: seq("to_seq")?,
            kind: args
                .get("kind")
                .and_then(Value::as_str)
                .filter(|k| !k.is_empty())
                .map(str::to_owned),
            limit: clamp_arg(args, "limit", DEFAULT_EVENTS, 1, MAX_EVENTS),
            descending,
            payload_chars: clamp_arg(
                args,
                "payload_chars",
                DEFAULT_PAYLOAD_CHARS,
                100,
                MAX_PAYLOAD_CHARS,
            ),
        })
    }
}

fn events_report(conn: &Connection, q: &EventsQuery) -> Result<String, String> {
    let db = |e: rusqlite::Error| format!("SQL error: {e}");
    let order = if q.descending { "DESC" } else { "ASC" };
    let sql = format!(
        "SELECT seq, timestamp, kind, payload_json FROM events \
         WHERE session_id = ?1 AND (?2 IS NULL OR seq >= ?2) AND (?3 IS NULL OR seq <= ?3) \
         AND (?4 IS NULL OR kind = ?4) ORDER BY seq {order} LIMIT ?5"
    );
    let mut stmt = conn.prepare(&sql).map_err(db)?;
    let fetch = i64::try_from(q.limit + 1).unwrap_or(i64::MAX);
    let mut rows = stmt
        .query(rusqlite::params![
            q.session_id,
            q.from_seq,
            q.to_seq,
            q.kind,
            fetch
        ])
        .map_err(db)?;

    let mut events: Vec<Value> = Vec::new();
    let mut used = 0usize;
    let mut truncated = false;
    let mut next_seq: Option<i64> = None;
    while let Some(row) = rows.next().map_err(db)? {
        let seq: i64 = row.get(0).map_err(db)?;
        if events.len() >= q.limit {
            truncated = true;
            next_seq = Some(seq);
            break;
        }
        let timestamp: String = row.get(1).map_err(db)?;
        let kind: String = row.get(2).map_err(db)?;
        let payload: String = row.get(3).map_err(db)?;
        let event = event_value(seq, &timestamp, &kind, &payload, q.payload_chars);
        let size = serde_json::to_string_pretty(&event).map_or(0, |s| s.len()) + 2;
        if used + size > MAX_OUTPUT_BYTES {
            truncated = true;
            next_seq = Some(seq);
            break;
        }
        used += size;
        events.push(event);
    }

    let mut result = json!({
        "session_id": q.session_id,
        "count": events.len(),
        "events": events,
        "truncated": truncated,
    });
    if let Some(seq) = next_seq {
        let key = if q.descending {
            "next_to_seq"
        } else {
            "next_from_seq"
        };
        result[key] = Value::from(seq);
    }
    if events_is_empty(&result) {
        result["note"] = Value::String(
            "no events matched; check the session id with `SELECT id FROM sessions` and the kind with `SELECT DISTINCT kind FROM events`".into(),
        );
    }
    serde_json::to_string_pretty(&result).map_err(|e| format!("encode result: {e}"))
}

fn events_is_empty(result: &Value) -> bool {
    result["count"].as_u64() == Some(0)
}

fn event_value(seq: i64, timestamp: &str, kind: &str, payload: &str, max_chars: usize) -> Value {
    let scanned = prefix_bytes(payload, MAX_EVENT_SCAN_BYTES);
    let redacted = SecretRedactor::redact(scanned).text;
    let mut event = Map::new();
    event.insert("seq".into(), Value::from(seq));
    event.insert("timestamp".into(), Value::String(timestamp.to_owned()));
    event.insert("kind".into(), Value::String(kind.to_owned()));
    let cut_at = redacted.char_indices().nth(max_chars).map(|(i, _)| i);
    // A payload that fits whole is shown as JSON; one that does not is shown as text.
    let parsed = if cut_at.is_none() && scanned.len() == payload.len() {
        serde_json::from_str::<Value>(&redacted).ok()
    } else {
        None
    };
    if let Some(value) = parsed {
        event.insert("payload".into(), value);
    } else {
        let shown = cut_at.map_or(redacted.as_str(), |i| &redacted[..i]);
        event.insert("payload".into(), Value::String(shown.to_owned()));
        if cut_at.is_some() || scanned.len() < payload.len() {
            event.insert("payload_truncated".into(), Value::Bool(true));
            event.insert(
                "payload_total_chars".into(),
                Value::from(payload.chars().count()),
            );
        }
    }
    Value::Object(event)
}

// ---------------------------------------------------------------------------------------------
// dev_blob
// ---------------------------------------------------------------------------------------------

fn read_blob(blobs: &Path, hash: &str, cap: usize) -> Result<String, String> {
    let hash = BlobHash::from_str(hash.trim()).map_err(|_| {
        "`hash` must be exactly 64 lowercase hex characters (a BLAKE3 digest)".to_owned()
    })?;
    let path = blobs.join(hash.shard_prefix()).join(hash.as_str());
    let meta = std::fs::symlink_metadata(&path)
        .map_err(|_| format!("no blob {hash} in {}", blobs.display()))?;
    if !meta.is_file() {
        return Err(format!("{hash} is not a regular blob file"));
    }
    let size = meta.len();
    let want = cap.saturating_add(BLOB_REDACTION_SLACK);
    let mut bytes = Vec::with_capacity(want.min(usize::try_from(size).unwrap_or(want)));
    std::fs::File::open(&path)
        .and_then(|f| f.take(want as u64).read_to_end(&mut bytes))
        .map_err(|e| format!("read blob {hash}: {e}"))?;

    let mut result = json!({ "hash": hash.as_str(), "size_bytes": size });
    if bytes.contains(&0) {
        let preview = bytes.iter().take(32).fold(String::new(), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        });
        result["binary"] = Value::Bool(true);
        result["note"] = Value::String(
            "binary blob (contains NUL bytes); not shown as text. First bytes in hex are in `hex_preview`".into(),
        );
        result["hex_preview"] = Value::String(preview);
        return Ok(result.to_string());
    }
    let text = String::from_utf8_lossy(&bytes);
    let redacted = SecretRedactor::redact(&text).text;
    let shown = prefix_bytes(&redacted, cap);
    let truncated = size > cap as u64 || shown.len() < redacted.len();
    result["binary"] = Value::Bool(false);
    result["truncated"] = Value::Bool(truncated);
    result["returned_bytes"] = Value::from(shown.len());
    result["text"] = Value::String(shown.to_owned());
    if truncated {
        result["note"] = Value::String(format!(
            "showing the first {} bytes of {size}; raise `max_bytes` (max {MAX_BLOB_BYTES})",
            shown.len()
        ));
    }
    Ok(result.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_connection_itself_cannot_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.db");
        Connection::open(&path)
            .unwrap()
            .execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES (1);")
            .unwrap();
        let conn = open_read_only(&path).unwrap();
        assert!(conn.execute("INSERT INTO t VALUES (2)", []).is_err());
        assert!(conn.execute("CREATE TABLE u(x)", []).is_err());
        assert!(conn.execute("DELETE FROM t", []).is_err());
        let query_only: i64 = conn
            .query_row("PRAGMA query_only", [], |r| r.get(0))
            .unwrap();
        assert_eq!(query_only, 1);
        let rows: i64 = conn
            .query_row("SELECT count(*) FROM t", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 1);
        assert!(open_read_only(&dir.path().join("missing.db")).is_err());
        assert!(!dir.path().join("missing.db").exists());
    }

    #[test]
    fn validates_statement_shapes() {
        assert_eq!(validate_sql("select 1"), Ok(Lead::Query));
        assert_eq!(
            validate_sql("  /* c */ WITH x AS (SELECT 1) SELECT * FROM x; "),
            Ok(Lead::Query)
        );
        assert_eq!(
            validate_sql("explain query plan select 1"),
            Ok(Lead::Explain)
        );
        assert_eq!(validate_sql("PRAGMA table_info(events)"), Ok(Lead::Pragma));
        assert_eq!(validate_sql("select ';' ; -- done"), Ok(Lead::Query));
        for bad in [
            "insert into t values (1)",
            "update t set a=1",
            "delete from t",
            "drop table t",
            "attach database 'x' as y",
            "select 1; select 2",
            "select 1; drop table t",
            "pragma writable_schema",
            "pragma writable_schema=1",
            "pragma journal_mode=delete",
            "explain pragma table_info(t)",
            "",
            "-- only a comment",
            "vacuum",
        ] {
            assert!(validate_sql(bad).is_err(), "{bad} must be rejected");
        }
    }
}
