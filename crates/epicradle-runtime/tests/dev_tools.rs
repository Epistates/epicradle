//! Developer-mode tools (`dev_sql`, `dev_schema`, `dev_events`, `dev_blob`): they read epiCradle's own
//! database, redact secrets, stay within their caps, and never write.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use epicradle_runtime::dev_tools::register_dev_tools;
use epicradle_runtime::{ToolContext, ToolRegistry};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::{
    BlobHash, EventKind, Message, Role, SessionId, TrustLevel, TurnId, UsageMetrics,
};
use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};

const SECRET: &str = "ghp_abcdefghijklmnop1234";

struct Fixture {
    dir: TempDir,
    /// Kept open when the test wants the write-ahead log to stay un-checkpointed.
    _store: Option<EventStore>,
    session_a: SessionId,
    session_b: SessionId,
    text_blob: BlobHash,
    long_blob: BlobHash,
    binary_blob: BlobHash,
}

impl Fixture {
    fn data_dir(&self) -> PathBuf {
        self.dir.path().join("data")
    }

    fn db_path(&self) -> PathBuf {
        self.data_dir().join("events.db")
    }
}

fn turn(store: &mut EventStore, session: &SessionId, parent: u64, prompt: &str) -> TurnId {
    let turn_id = TurnId::new();
    store
        .append_event(
            session,
            Some(parent),
            EventKind::TurnStarted {
                turn_id,
                user_prompt: prompt.into(),
                images: Vec::new(),
                refused: None,
            },
        )
        .unwrap();
    turn_id
}

fn fixture(keep_store: bool) -> Fixture {
    let dir = tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let mut store = EventStore::open_with_secret_backend(&data.join("events.db"), None).unwrap();
    let fp = BlobHash::digest(b"harness-v1");

    let a = store
        .create_session(Path::new("/repo"), "Alpha task", "mock-1", fp.clone())
        .unwrap();
    let turn_id = turn(
        &mut store,
        &a.id,
        1,
        "Refactor the authentication middleware",
    );
    store
        .append_event(
            &a.id,
            Some(2),
            EventKind::AssistantMessage {
                turn_id,
                message: Message::text(
                    Role::Assistant,
                    TrustLevel::TrustedSystem,
                    "Found the JWT verification bottleneck.",
                ),
                usage: UsageMetrics::default(),
            },
        )
        .unwrap();
    turn(
        &mut store,
        &a.id,
        3,
        &format!("my token is {SECRET} please keep it"),
    );

    let b = store
        .create_session(Path::new("/other"), "Beta task", "mock-2", fp)
        .unwrap();
    turn(&mut store, &b.id, 1, "Write the release notes");

    let cas = CasStore::open(data.join("blobs")).unwrap();
    let text_blob = cas
        .put(format!("config file, token {SECRET} inside").as_bytes())
        .unwrap();
    let long_blob = cas.put(b"0123456789abcdef").unwrap();
    let binary_blob = cas.put(&[0x89, b'P', b'N', b'G', 0, 1, 2, 3]).unwrap();

    // A table with a credential-looking column, written by a separate connection.
    let side = rusqlite::Connection::open(data.join("events.db")).unwrap();
    side.execute_batch(
        "CREATE TABLE dev_probe(id INTEGER PRIMARY KEY, api_token TEXT, note TEXT);
         INSERT INTO dev_probe(api_token, note) VALUES ('plain-token-value', 'visible note');",
    )
    .unwrap();
    drop(side);

    let (session_a, session_b) = (a.id, b.id);
    Fixture {
        dir,
        _store: keep_store.then_some(store),
        session_a,
        session_b,
        text_blob,
        long_blob,
        binary_blob,
    }
}

fn ctx(dir: &Path) -> ToolContext {
    ToolContext {
        workspace_root: std::fs::canonicalize(dir).unwrap(),
        cas: Arc::new(CasStore::open(dir.join(".cas")).unwrap()),
        mcp_router: None,
        processes: None,
        repo_trusted: true,
        strict_sandbox: false,
        session_id: None,
        read_paths: None,
        extra_write_roots: Vec::new(),
    }
}

/// Runs a dev tool and returns `(is_error, content)`.
async fn call(f: &Fixture, tool: &str, args: Value) -> (bool, String) {
    let mut registry = ToolRegistry::new();
    register_dev_tools(&mut registry, &f.data_dir());
    let tool = registry.get(tool).expect("dev tool registered");
    let done = tool.execute(&ctx(f.dir.path()), args).await.unwrap();
    (done.output.is_error, done.output.content)
}

async fn ok_json(f: &Fixture, tool: &str, args: Value) -> Value {
    let (is_error, content) = call(f, tool, args).await;
    assert!(!is_error, "{tool} failed: {content}");
    serde_json::from_str(&content)
        .unwrap_or_else(|e| panic!("{tool} output is not JSON ({e}): {content}"))
}

async fn sql(f: &Fixture, statement: &str) -> Value {
    ok_json(f, "dev_sql", json!({ "sql": statement })).await
}

fn seqs(result: &Value) -> Vec<u64> {
    result["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["seq"].as_u64().unwrap())
        .collect()
}

#[test]
fn registers_four_read_only_tools_and_builtins_have_none() {
    let mut registry = ToolRegistry::new();
    register_dev_tools(&mut registry, Path::new("/nonexistent"));
    let defs = registry.definitions();
    let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(names, ["dev_blob", "dev_events", "dev_schema", "dev_sql"]);
    assert!(defs.iter().all(|d| d.read_only));
    assert!(
        defs.iter()
            .all(|d| d.description.contains("DEVELOPER MODE"))
    );
    assert!(
        ToolRegistry::with_builtins()
            .definitions()
            .iter()
            .all(|d| !d.name.starts_with("dev_")),
        "dev tools must not be registered without --dev"
    );
}

#[tokio::test]
async fn dev_sql_returns_rows_and_column_names() {
    let f = fixture(false);
    let r = sql(&f, "SELECT id, title FROM sessions ORDER BY title").await;
    assert_eq!(r["columns"], json!(["id", "title"]));
    assert_eq!(r["truncated"], json!(false));
    let rows = r["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["title"], "Alpha task");
    assert_eq!(rows[0]["id"], f.session_a.to_string());
    assert_eq!(rows[1]["title"], "Beta task");

    let r = sql(
        &f,
        &format!(
            "SELECT count(*) AS n, group_concat(DISTINCT kind) AS kinds FROM events WHERE session_id = '{}'",
            f.session_a
        ),
    )
    .await;
    assert_eq!(r["rows"][0]["n"], 4);
    assert!(
        r["rows"][0]["kinds"]
            .as_str()
            .unwrap()
            .contains("turn_started")
    );

    // WITH, json_extract, FTS5, EXPLAIN and an allowed PRAGMA all work.
    let r = sql(
        &f,
        "WITH t AS (SELECT payload_json p FROM events WHERE kind='session_created') \
         SELECT json_extract(p, '$.kind.type') AS ty FROM t LIMIT 1",
    )
    .await;
    assert_eq!(r["rows"][0]["ty"], "session_created");
    let r = sql(
        &f,
        "SELECT session_id, seq FROM events_fts WHERE events_fts MATCH 'authentication'",
    )
    .await;
    assert_eq!(r["row_count"], 1);
    let r = sql(
        &f,
        "EXPLAIN QUERY PLAN SELECT * FROM events WHERE session_id = 'x'",
    )
    .await;
    assert!(r["row_count"].as_u64().unwrap() >= 1);
    let r = sql(&f, "PRAGMA table_info(events);").await;
    let names: Vec<&str> = r["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"payload_json") && names.contains(&"seq"));
    // A trailing semicolon, comments and a `;` inside a string literal are fine.
    let r = sql(&f, "/* c */ SELECT ';' AS semi; -- done").await;
    assert_eq!(r["rows"][0]["semi"], ";");
}

#[tokio::test]
async fn dev_sql_results_are_marked_untrusted() {
    let f = fixture(false);
    let mut registry = ToolRegistry::new();
    register_dev_tools(&mut registry, &f.data_dir());
    let done = registry
        .get("dev_sql")
        .unwrap()
        .execute(&ctx(f.dir.path()), json!({"sql": "SELECT 1"}))
        .await
        .unwrap();
    assert_eq!(done.output.trust, TrustLevel::UntrustedExternal);
    assert_eq!(done.snapshots.len(), 0);
}

const REJECTED: &[&str] = &[
    "INSERT INTO sessions(id) VALUES ('x')",
    "UPDATE sessions SET title = 'pwned'",
    "DELETE FROM events",
    "DROP TABLE events",
    "DROP TABLE dev_probe",
    "CREATE TABLE t(x)",
    "ALTER TABLE sessions ADD COLUMN x TEXT",
    "REPLACE INTO dev_probe(id) VALUES (1)",
    "ATTACH DATABASE '/tmp/epicradle-dev-attack.db' AS attack",
    "DETACH DATABASE main",
    "VACUUM",
    "VACUUM INTO '/tmp/epicradle-dev-attack.db'",
    "BEGIN",
    "PRAGMA writable_schema",
    "PRAGMA writable_schema = ON",
    "PRAGMA writable_schema=1",
    "PRAGMA journal_mode = DELETE",
    "PRAGMA user_version = 7",
    "SELECT 1; SELECT 2",
    "SELECT 1; DROP TABLE events",
    "SELECT 1;DELETE FROM events",
    "SELECT 1 /* x */ ; /* y */ SELECT 2",
    "WITH d AS (SELECT 1) DELETE FROM events",
    "WITH d AS (SELECT 1) INSERT INTO dev_probe(id) SELECT 1",
    "EXPLAIN DELETE FROM events",
    "EXPLAIN PRAGMA table_info(events)",
    "",
    "   ",
    "-- just a comment",
    ";",
];

#[tokio::test]
async fn dev_sql_rejects_everything_that_is_not_a_single_read() {
    let f = fixture(false);
    for statement in REJECTED {
        let (is_error, content) = call(&f, "dev_sql", json!({ "sql": statement })).await;
        assert!(is_error, "`{statement}` must be rejected, got: {content}");
    }
    let (is_error, _) = call(&f, "dev_sql", json!({})).await;
    assert!(is_error, "missing sql is an error");
    let (is_error, _) = call(&f, "dev_sql", json!({ "sql": 5 })).await;
    assert!(is_error, "non-string sql is an error");

    // Nothing was changed.
    let r = sql(&f, "SELECT (SELECT count(*) FROM events) AS e, (SELECT count(*) FROM sessions) AS s, (SELECT count(*) FROM dev_probe) AS p").await;
    assert_eq!(r["rows"][0], json!({"e": 6, "s": 2, "p": 1}));
    assert!(!Path::new("/tmp/epicradle-dev-attack.db").exists());
}

#[tokio::test]
async fn dev_sql_row_and_size_caps_hold() {
    let f = fixture(false);
    let numbers = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM c WHERE x < 5000) SELECT x FROM c";

    // Default: 100 rows.
    let r = sql(&f, numbers).await;
    assert_eq!(r["row_count"], 100);
    assert_eq!(r["truncated"], json!(true));
    assert!(r["note"].as_str().unwrap().contains("100"));

    // An explicit limit is honored but never above 1000.
    let r = ok_json(&f, "dev_sql", json!({"sql": numbers, "limit": 7})).await;
    assert_eq!(r["row_count"], 7);
    let r = ok_json(&f, "dev_sql", json!({"sql": numbers, "limit": 1_000_000})).await;
    assert_eq!(r["row_count"], 1000);
    assert_eq!(r["truncated"], json!(true));

    // A query that returns fewer rows than the limit is not truncated.
    let r = ok_json(
        &f,
        "dev_sql",
        json!({"sql": "SELECT x FROM (SELECT 1 AS x UNION ALL SELECT 2)", "limit": 50}),
    )
    .await;
    assert_eq!(
        (r["row_count"].clone(), r["truncated"].clone()),
        (json!(2), json!(false))
    );

    // Long cells are cut at about 2000 characters.
    let r = sql(&f, "SELECT hex(zeroblob(3000)) AS big, 'short' AS small").await;
    let big = r["rows"][0]["big"].as_str().unwrap();
    assert!(
        big.chars().count() < 2200,
        "cell was {} chars",
        big.chars().count()
    );
    assert!(big.contains("truncated"));
    assert_eq!(r["rows"][0]["small"], "short");
    assert_eq!(r["truncated"], json!(true), "a cut cell sets the flag");
    assert!(r["note"].as_str().unwrap().contains("2000"));

    // Many wide rows stop at about 200 KB with a note.
    let wide = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM c WHERE x < 1000) \
                SELECT x, hex(zeroblob(950)) AS pad FROM c";
    let (is_error, content) = call(&f, "dev_sql", json!({"sql": wide, "limit": 1000})).await;
    assert!(!is_error);
    assert!(
        content.len() <= 200 * 1024 + 1024,
        "output was {} bytes",
        content.len()
    );
    let r: Value = serde_json::from_str(&content).unwrap();
    assert_eq!(r["truncated"], json!(true));
    assert!(r["row_count"].as_u64().unwrap() < 1000);
    assert!(r["note"].as_str().unwrap().contains("KB"));
}

#[tokio::test]
async fn dev_sql_redacts_secrets_and_credential_columns() {
    let f = fixture(false);
    let (is_error, content) = call(
        &f,
        "dev_sql",
        json!({"sql": "SELECT payload_json FROM events WHERE kind = 'turn_started'"}),
    )
    .await;
    assert!(!is_error);
    assert!(!content.contains(SECRET), "secret leaked: {content}");
    assert!(content.contains("REDACTED"));

    let (_, content) = call(
        &f,
        "dev_sql",
        json!({"sql": "SELECT api_token, note FROM dev_probe"}),
    )
    .await;
    assert!(
        !content.contains("plain-token-value"),
        "column value leaked: {content}"
    );
    assert!(content.contains("[REDACTED:column]"));
    assert!(content.contains("visible note"));
}

#[tokio::test]
async fn dev_schema_lists_tables_columns_and_indexes() {
    let f = fixture(false);
    let r = ok_json(&f, "dev_schema", json!({})).await;
    let tables = r["tables"].as_array().unwrap();
    let find = |name: &str| tables.iter().find(|t| t["name"] == name);
    for name in [
        "sessions",
        "events",
        "events_fts",
        "provider_attempts",
        "current_attempts",
        "dev_probe",
    ] {
        assert!(find(name).is_some(), "{name} missing from schema");
    }
    assert!(
        find("events_fts_data").is_none(),
        "shadow tables are hidden"
    );
    assert!(find("sqlite_master").is_none());
    assert_eq!(find("events_fts").unwrap()["kind"], "virtual table");
    assert_eq!(find("current_attempts").unwrap()["kind"], "view");

    let events = find("events").unwrap();
    let columns: Vec<&str> = events["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        columns,
        [
            "session_id",
            "seq",
            "id",
            "timestamp",
            "kind",
            "payload_json",
            "event_hash"
        ]
    );
    let indexes = events["indexes"].as_array().unwrap();
    assert!(indexes.iter().any(|i| i["name"] == "event_kind_seq"));
    assert!(
        indexes
            .iter()
            .any(|i| i["name"].as_str().unwrap().contains("autoindex")
                && i["columns"] == json!(["session_id", "seq"]))
    );
}

#[tokio::test]
async fn dev_events_filters_by_kind_and_sequence() {
    let f = fixture(false);
    let a = f.session_a.to_string();

    let all = ok_json(&f, "dev_events", json!({"session_id": a})).await;
    assert_eq!(seqs(&all), [1, 2, 3, 4]);
    assert_eq!(all["truncated"], json!(false));
    let first = &all["events"][0];
    assert_eq!(first["kind"], "session_created");
    assert!(first["timestamp"].as_str().is_some_and(|t| !t.is_empty()));
    assert_eq!(
        first["payload"]["kind"]["type"], "session_created",
        "payload is parsed JSON"
    );

    let turns = ok_json(
        &f,
        "dev_events",
        json!({"session_id": a, "kind": "turn_started"}),
    )
    .await;
    assert_eq!(seqs(&turns), [2, 4]);

    let one = ok_json(
        &f,
        "dev_events",
        json!({"session_id": a, "from_seq": 3, "to_seq": 3}),
    )
    .await;
    assert_eq!(seqs(&one), [3]);
    assert_eq!(one["events"][0]["kind"], "assistant_message");

    let range = ok_json(
        &f,
        "dev_events",
        json!({"session_id": a, "from_seq": 2, "to_seq": 3}),
    )
    .await;
    assert_eq!(seqs(&range), [2, 3]);

    let combined = ok_json(
        &f,
        "dev_events",
        json!({"session_id": a, "from_seq": 3, "kind": "turn_started"}),
    )
    .await;
    assert_eq!(seqs(&combined), [4]);

    // Another session's events never mix in.
    let b = ok_json(
        &f,
        "dev_events",
        json!({"session_id": f.session_b.to_string()}),
    )
    .await;
    assert_eq!(seqs(&b), [1, 2]);

    // Newest first, and paging.
    let newest = ok_json(
        &f,
        "dev_events",
        json!({"session_id": a, "order": "desc", "limit": 2}),
    )
    .await;
    assert_eq!(seqs(&newest), [4, 3]);
    assert_eq!(newest["truncated"], json!(true));
    assert_eq!(newest["next_to_seq"], 2);
    let page = ok_json(&f, "dev_events", json!({"session_id": a, "limit": 2})).await;
    assert_eq!(seqs(&page), [1, 2]);
    assert_eq!(page["truncated"], json!(true));
    assert_eq!(page["next_from_seq"], 3);

    // No match is a clear empty answer, not an error.
    let none = ok_json(&f, "dev_events", json!({"session_id": "no-such-session"})).await;
    assert_eq!(none["count"], 0);
    assert!(none["note"].as_str().is_some());
    let none = ok_json(&f, "dev_events", json!({"session_id": a, "kind": "nope"})).await;
    assert_eq!(none["count"], 0);
}

#[tokio::test]
async fn dev_events_validates_arguments_redacts_and_bounds_payloads() {
    let f = fixture(false);
    let a = f.session_a.to_string();
    for bad in [
        json!({}),
        json!({"session_id": ""}),
        json!({"session_id": a, "from_seq": -1}),
        json!({"session_id": a, "to_seq": "x"}),
        json!({"session_id": a, "order": "sideways"}),
    ] {
        let (is_error, _) = call(&f, "dev_events", bad.clone()).await;
        assert!(is_error, "{bad} must be rejected");
    }

    let (is_error, content) = call(&f, "dev_events", json!({"session_id": a})).await;
    assert!(!is_error);
    assert!(!content.contains(SECRET), "secret leaked: {content}");
    assert!(content.contains("REDACTED"));

    // A small payload budget cuts the payload and says so.
    let cut = ok_json(
        &f,
        "dev_events",
        json!({"session_id": a, "kind": "turn_started", "payload_chars": 100}),
    )
    .await;
    let event = &cut["events"][0];
    assert_eq!(event["payload_truncated"], json!(true));
    assert!(event["payload"].as_str().unwrap().chars().count() <= 100);
    assert!(event["payload_total_chars"].as_u64().unwrap() > 100);
}

#[tokio::test]
async fn dev_blob_reads_text_binary_and_truncates() {
    let f = fixture(false);

    let r = ok_json(&f, "dev_blob", json!({"hash": f.text_blob.to_string()})).await;
    assert_eq!(r["binary"], json!(false));
    let text = r["text"].as_str().unwrap();
    assert!(text.starts_with("config file, token "));
    assert!(!text.contains(SECRET), "secret leaked: {text}");
    assert!(text.contains("REDACTED"));

    let r = ok_json(&f, "dev_blob", json!({"hash": f.long_blob.to_string()})).await;
    assert_eq!(r["text"], "0123456789abcdef");
    assert_eq!(r["truncated"], json!(false));
    assert_eq!(r["size_bytes"], 16);

    let r = ok_json(
        &f,
        "dev_blob",
        json!({"hash": f.long_blob.to_string(), "max_bytes": 5}),
    )
    .await;
    assert_eq!(r["text"], "01234");
    assert_eq!(r["truncated"], json!(true));
    assert_eq!(r["size_bytes"], 16);

    let r = ok_json(&f, "dev_blob", json!({"hash": f.binary_blob.to_string()})).await;
    assert_eq!(r["binary"], json!(true));
    assert!(r.get("text").is_none());
    assert_eq!(r["hex_preview"], "89504e4700010203");
}

#[tokio::test]
async fn dev_blob_rejects_malformed_and_unknown_hashes() {
    let f = fixture(false);
    let good = f.long_blob.to_string();
    let upper = good.to_uppercase();
    let non_hex = format!("{}g", &good[..63]);
    let traversal = format!("../../events.db{}", "0".repeat(49));
    let too_long = format!("{good}0");
    for bad in [
        "",
        "abc",
        "../../events.db",
        "../blobs/../events.db",
        &upper,
        &non_hex,
        &traversal,
        &too_long,
        " ",
    ] {
        let (is_error, content) = call(&f, "dev_blob", json!({"hash": bad})).await;
        assert!(is_error, "`{bad}` must be rejected, got {content}");
    }
    let (is_error, _) = call(&f, "dev_blob", json!({})).await;
    assert!(is_error);
    let (is_error, _) = call(&f, "dev_blob", json!({"hash": 12})).await;
    assert!(is_error);

    // A well-formed hash with no blob behind it is a "not found" error.
    let missing = BlobHash::digest(b"never stored").to_string();
    let (is_error, content) = call(&f, "dev_blob", json!({"hash": missing})).await;
    assert!(is_error);
    assert!(content.contains("no blob"), "{content}");
}

#[tokio::test]
async fn a_missing_database_is_an_error_and_is_not_created() {
    let dir = tempdir().unwrap();
    let data = dir.path().join("empty-data");
    std::fs::create_dir_all(&data).unwrap();
    let mut registry = ToolRegistry::new();
    register_dev_tools(&mut registry, &data);
    for (tool, args) in [
        ("dev_sql", json!({"sql": "SELECT 1"})),
        ("dev_schema", json!({})),
        ("dev_events", json!({"session_id": "x"})),
    ] {
        let done = registry
            .get(tool)
            .unwrap()
            .execute(&ctx(dir.path()), args)
            .await
            .unwrap();
        assert!(done.output.is_error, "{tool}");
        assert!(
            done.output.content.contains("no database"),
            "{}",
            done.output.content
        );
    }
    assert_eq!(
        std::fs::read_dir(&data).unwrap().count(),
        0,
        "nothing may be created"
    );
}

/// Every tool, valid and invalid calls alike.
async fn exercise_everything(f: &Fixture) {
    let a = f.session_a.to_string();
    for statement in REJECTED {
        let _ = call(f, "dev_sql", json!({ "sql": statement })).await;
    }
    for statement in [
        "SELECT * FROM sessions",
        "SELECT * FROM events",
        "SELECT * FROM events_fts WHERE events_fts MATCH 'authentication'",
        "PRAGMA table_info(sessions)",
        "PRAGMA page_count",
        "EXPLAIN SELECT * FROM events",
    ] {
        let _ = call(f, "dev_sql", json!({ "sql": statement, "limit": 1000 })).await;
    }
    let _ = call(f, "dev_schema", json!({})).await;
    let _ = call(f, "dev_events", json!({"session_id": a})).await;
    let _ = call(
        f,
        "dev_events",
        json!({"session_id": a, "kind": "turn_started", "order": "desc"}),
    )
    .await;
    for blob in [&f.text_blob, &f.long_blob, &f.binary_blob] {
        let _ = call(f, "dev_blob", json!({"hash": blob.to_string()})).await;
    }
    let _ = call(f, "dev_blob", json!({"hash": "nope"})).await;
}

struct Snapshot {
    db: Vec<u8>,
    wal: Option<Vec<u8>>,
}

fn snapshot(f: &Fixture) -> Snapshot {
    Snapshot {
        db: std::fs::read(f.data_dir().join("events.db")).unwrap(),
        wal: std::fs::read(f.data_dir().join("events.db-wal")).ok(),
    }
}

/// The database file must match byte for byte. So must a write-ahead log that existed before.
/// A log that did not exist may appear, but only empty: SQLite creates the `-wal`/`-shm` pair
/// for any reader of a WAL database whose writer has gone away, and a reader writes no frames.
fn assert_unchanged(before: &Snapshot, after: &Snapshot) {
    assert!(
        before.db == after.db,
        "events.db changed ({} -> {} bytes)",
        before.db.len(),
        after.db.len()
    );
    match &before.wal {
        Some(wal) => assert!(after.wal.as_ref() == Some(wal), "events.db-wal changed"),
        None => assert!(
            after.wal.as_ref().is_none_or(Vec::is_empty),
            "a reader must not put frames in a new events.db-wal"
        ),
    }
}

#[tokio::test]
async fn the_database_is_byte_identical_after_all_calls() {
    let f = fixture(false);
    let before = snapshot(&f);
    assert_ne!(before.db.len(), 0);
    exercise_everything(&f).await;
    assert_unchanged(&before, &snapshot(&f));
}

#[tokio::test]
async fn the_database_and_its_wal_are_byte_identical_while_the_store_is_open() {
    // The store stays open, so recent writes live only in the write-ahead log.
    let f = fixture(true);
    let before = snapshot(&f);
    assert!(
        before.wal.as_ref().is_some_and(|wal| !wal.is_empty()),
        "expected a non-empty WAL while the store is open"
    );
    // Data that only the WAL holds is visible to the tools.
    let r = sql(&f, "SELECT count(*) AS n FROM events").await;
    assert_eq!(r["rows"][0]["n"], 6);
    exercise_everything(&f).await;
    assert_unchanged(&before, &snapshot(&f));
    assert!(f.db_path().is_file());
}
