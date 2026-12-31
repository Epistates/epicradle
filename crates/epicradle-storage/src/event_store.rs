//! Append-only SQLite event store with WAL mode, FTS5 full-text search, and session forking.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use epicradle_types::{
    AgentClass, BlobHash, CrewmateId, EventEnvelope, EventId, EventKind, ModelClassConfig,
    SessionId,
};
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Event store schema this build reads and writes.
const SCHEMA_VERSION: u32 = 8;
const SCHEMA_VERSION_STR: &str = "8";

/// Distinct local blobs used for session replay, workspace rollback and retained outputs.
#[derive(Default)]
pub struct RecoveryBlobs {
    pub manifests: BTreeSet<BlobHash>,
    pub direct: BTreeSet<BlobHash>,
}

const SCHEMA_SQL: &str = r"
CREATE TABLE IF NOT EXISTS schema_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS sessions (
    id TEXT PRIMARY KEY,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    workspace TEXT NOT NULL,
    title TEXT NOT NULL,
    model TEXT NOT NULL,
    harness_fingerprint TEXT NOT NULL,
    parent_session_id TEXT,
    fork_seq INTEGER,
    class_overrides_json TEXT,
    root_session_id TEXT,
    crewmate_id TEXT,
    agent_class TEXT,
    intent_summary TEXT,
    archived_at TEXT
);

CREATE TABLE IF NOT EXISTS events (
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    id TEXT NOT NULL,
    timestamp TEXT NOT NULL,
    kind TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    event_hash TEXT,
    PRIMARY KEY (session_id, seq)
);

CREATE INDEX IF NOT EXISTS idx_sessions_updated ON sessions(updated_at DESC);

CREATE VIRTUAL TABLE IF NOT EXISTS events_fts USING fts5(
    session_id UNINDEXED,
    seq UNINDEXED,
    content
);

CREATE TABLE IF NOT EXISTS crewmates (
    id TEXT PRIMARY KEY,
    slug TEXT NOT NULL UNIQUE,
    display_name TEXT NOT NULL,
    role TEXT NOT NULL,
    workspace TEXT NOT NULL,
    front_desk_session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    model TEXT NOT NULL,
    daily_budget_usd REAL,
    harness_overlay TEXT,
    status TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_crewmates_status ON crewmates(status, updated_at DESC);

CREATE TABLE IF NOT EXISTS memory_facts (
    id TEXT PRIMARY KEY,
    crewmate_id TEXT REFERENCES crewmates(id) ON DELETE SET NULL,
    fact_key TEXT NOT NULL,
    content TEXT NOT NULL,
    tier TEXT NOT NULL,
    trust TEXT NOT NULL,
    status TEXT NOT NULL,
    source_session_id TEXT,
    source_seq INTEGER,
    linked_paths_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_memory_facts_crewmate ON memory_facts(crewmate_id, status, updated_at DESC);

CREATE TABLE IF NOT EXISTS artifacts (
    id TEXT PRIMARY KEY,
    slug TEXT NOT NULL,
    version INTEGER NOT NULL,
    title TEXT NOT NULL,
    kind TEXT NOT NULL,
    media_type TEXT NOT NULL,
    blob_hash TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    crewmate_id TEXT REFERENCES crewmates(id) ON DELETE SET NULL,
    provenance_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE(slug, version)
);

CREATE INDEX IF NOT EXISTS idx_artifacts_slug ON artifacts(slug, version DESC);
CREATE INDEX IF NOT EXISTS idx_artifacts_created ON artifacts(created_at DESC);

CREATE TABLE IF NOT EXISTS action_cards (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    crewmate_id TEXT REFERENCES crewmates(id) ON DELETE SET NULL,
    kind TEXT NOT NULL,
    attention TEXT NOT NULL,
    status TEXT NOT NULL,
    title TEXT NOT NULL,
    summary TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    options_json TEXT NOT NULL,
    resolved_choice TEXT,
    resolved_by TEXT,
    resolved_note TEXT,
    created_at TEXT NOT NULL,
    resolved_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_action_cards_status ON action_cards(status, created_at DESC);

CREATE TABLE IF NOT EXISTS missions (
    id TEXT PRIMARY KEY,
    slug TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL,
    goal TEXT NOT NULL,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    crewmate_id TEXT REFERENCES crewmates(id) ON DELETE SET NULL,
    status TEXT NOT NULL,
    config_json TEXT NOT NULL,
    dag_json TEXT NOT NULL,
    receipts_json TEXT NOT NULL,
    artifact_id TEXT REFERENCES artifacts(id) ON DELETE SET NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_missions_status ON missions(status, updated_at DESC);

CREATE TABLE IF NOT EXISTS schedules (
    id TEXT PRIMARY KEY,
    slug TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL,
    trigger_json TEXT NOT NULL,
    crewmate_id TEXT REFERENCES crewmates(id) ON DELETE SET NULL,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    predicate_command TEXT,
    prompt_template TEXT NOT NULL,
    attention TEXT NOT NULL,
    max_budget_usd REAL,
    taint_on_fire INTEGER NOT NULL,
    status TEXT NOT NULL,
    last_state_hash TEXT,
    consecutive_failures INTEGER NOT NULL DEFAULT 0,
    last_fired_at TEXT,
    next_run_at TEXT,
    webhook_secret TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_schedules_due ON schedules(status, next_run_at);

CREATE TABLE IF NOT EXISTS trigger_runs (
    id TEXT PRIMARY KEY,
    schedule_id TEXT NOT NULL REFERENCES schedules(id) ON DELETE CASCADE,
    idempotency_key TEXT,
    outcome TEXT NOT NULL,
    llm_invoked INTEGER NOT NULL,
    tainted INTEGER NOT NULL,
    state_hash TEXT,
    summary TEXT NOT NULL,
    duration_ms INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE(schedule_id, idempotency_key)
);

CREATE INDEX IF NOT EXISTS idx_trigger_runs_schedule ON trigger_runs(schedule_id, created_at DESC);

CREATE TABLE IF NOT EXISTS mesh_nodes (
    id TEXT PRIMARY KEY,
    slug TEXT NOT NULL UNIQUE,
    display_name TEXT NOT NULL,
    endpoint TEXT NOT NULL,
    transport TEXT NOT NULL,
    principal TEXT NOT NULL,
    capabilities_json TEXT NOT NULL,
    trust TEXT NOT NULL,
    status TEXT NOT NULL,
    active_slots INTEGER NOT NULL DEFAULT 0,
    auth_token TEXT,
    last_seen_at TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS shared_principals (
    human_id TEXT PRIMARY KEY,
    role TEXT NOT NULL,
    allowed_crewmates_json TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS channel_bridges (
    id TEXT PRIMARY KEY,
    slug TEXT NOT NULL UNIQUE,
    kind TEXT NOT NULL,
    display_name TEXT NOT NULL,
    outbound_url TEXT,
    min_attention TEXT NOT NULL,
    active INTEGER NOT NULL DEFAULT 1,
    signing_secret TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS channel_bindings (
    channel_kind TEXT NOT NULL,
    external_user_id TEXT NOT NULL,
    human_id TEXT NOT NULL,
    role TEXT NOT NULL,
    verified INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    PRIMARY KEY (channel_kind, external_user_id)
);

CREATE TABLE IF NOT EXISTS deployments (
    id TEXT PRIMARY KEY,
    artifact_id TEXT NOT NULL,
    artifact_slug TEXT NOT NULL,
    artifact_version INTEGER NOT NULL,
    blob_hash TEXT NOT NULL,
    target TEXT NOT NULL,
    status TEXT NOT NULL,
    estimated_monthly_cents INTEGER NOT NULL,
    max_deploy_cents INTEGER NOT NULL,
    ttl_seconds INTEGER NOT NULL,
    preview_url TEXT,
    bundle_path TEXT,
    card_id TEXT,
    created_at TEXT NOT NULL,
    expires_at TEXT,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_deployments_status ON deployments(status, updated_at DESC);
";

/// Errors raised by [`EventStore`].
#[derive(Debug, Error)]
pub enum StorageError {
    /// Underlying SQLite failure.
    #[error("sqlite error: {0}")]
    Sql(#[from] rusqlite::Error),
    /// JSON serialization or deserialization failure.
    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
    /// Typed identifier or timestamp parsing failure.
    #[error("invalid stored metadata: {0}")]
    CorruptData(String),
    /// Requested session or sequence number does not exist.
    #[error("session or sequence not found: {0}")]
    NotFound(String),
    /// A stored secret cannot be read, for example because its keyring entry is gone.
    #[error("{0}")]
    SecretUnavailable(String),
}

/// Workspace chat picker and composer recall, independent of model context.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct ChatHistory {
    /// Nonempty chats, newest first.
    pub chats: Vec<SessionSummary>,
    /// Recent user prompts in recall order, oldest first.
    pub prompts: Vec<String>,
}

/// Summary projection of a stored session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    /// Session identifier.
    pub id: SessionId,
    /// UTC creation timestamp.
    pub created_at: Timestamp,
    /// UTC last-activity timestamp.
    pub updated_at: Timestamp,
    /// Workspace path associated with the session.
    pub workspace: PathBuf,
    /// Display title (derived from initial prompt or explicit rename).
    pub title: String,
    /// Configured primary model identifier.
    pub model: String,
    /// Harness fingerprint at session creation.
    pub harness_fingerprint: BlobHash,
    /// Parent session if forked.
    pub parent_session_id: Option<SessionId>,
    /// Parent sequence number at fork point.
    pub fork_seq: Option<u64>,
    /// Optional per-session agent-class model overrides (`orchestrator`, `coder`, `lite`, `reviewer`).
    #[serde(default, skip_serializing_if = "ModelClassConfig::is_empty")]
    pub model_classes: ModelClassConfig,
    /// Root orchestrator/front-desk session identifier for nested worker trees.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_session_id: Option<SessionId>,
    /// Owning Crewmate actor identifier when this session is a Crewmate Front Desk or worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crewmate_id: Option<CrewmateId>,
    /// Specialized agent class running in this session (`orchestrator`, `coder`, `lite`, `reviewer`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_class: Option<AgentClass>,
    /// Latest concise 1-line status/intent summary recorded at turn end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent_summary: Option<String>,
    /// Timestamp when this session/worker was archived (`None` when active).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<Timestamp>,
    /// Total persisted events.
    pub event_count: u64,
}

/// Match returned by [`EventStore::search_sessions`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSearchHit {
    /// Matching session id.
    pub session_id: SessionId,
    /// Session title.
    pub title: String,
    /// Sequence number of the matching event.
    pub seq: u64,
    /// Highlighted snippet around the matched terms.
    pub snippet: String,
}

const SESSION_SELECT_COLS: &str = "s.id, s.created_at, s.updated_at, s.workspace, s.title, s.model,
    s.harness_fingerprint, s.parent_session_id, s.fork_seq, s.class_overrides_json,
    s.root_session_id, s.crewmate_id, s.agent_class, s.intent_summary, s.archived_at,
    (SELECT COUNT(*) FROM events e WHERE e.session_id = s.id)";

/// SQLite-backed append-only event log.
#[derive(Debug)]
pub struct EventStore {
    pub(crate) conn: Connection,
    /// Highest `(seq, hash)` of each session whose chain this process has verified from the
    /// start. Later loads trust that prefix instead of hashing it again.
    verified: RefCell<HashMap<SessionId, (u64, String)>>,
    /// Where webhook, channel and mesh secrets are kept. See [`crate::secrets`].
    pub(crate) secrets: crate::secrets::SecretVault,
}

impl EventStore {
    /// Opens or creates an on-disk SQLite event store with WAL mode enabled.
    ///
    /// Secrets go to the OS keyring when it is usable for `path`, and stay in the database
    /// otherwise. See [`crate::secrets`].
    pub fn open(path: &Path) -> Result<Self, StorageError> {
        Self::open_with_vault(path, crate::secrets::default_backend(path))
    }

    /// Like [`EventStore::open`], but keeps secrets in `backend` (`None` keeps them in the
    /// database). Used by tests so they never touch the real keyring.
    pub fn open_with_secret_backend(
        path: &Path,
        backend: Option<crate::secrets::BoxedSecretBackend>,
    ) -> Result<Self, StorageError> {
        Self::open_with_vault(path, backend)
    }

    fn open_with_vault(
        path: &Path,
        backend: Option<crate::secrets::BoxedSecretBackend>,
    ) -> Result<Self, StorageError> {
        // The database holds webhook, bridge and mesh secrets, so only the owner may reach it.
        let private = |e: std::io::Error| StorageError::CorruptData(e.to_string());
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            crate::private::private_dir(parent).map_err(private)?;
        }
        crate::private::private_file(path).map_err(private)?;
        let secrets = crate::secrets::SecretVault::with_backend(backend);
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        // Overwrite deleted pages, so a secret moved to the keyring leaves no copy behind.
        conn.pragma_update(None, "secure_delete", "ON")?;
        for suffix in ["-wal", "-shm"] {
            let mut side = path.as_os_str().to_owned();
            side.push(suffix);
            crate::private::tighten_if_present(Path::new(&side));
        }
        let mut store = Self::init_connection(conn, secrets)?;
        if store.secrets.uses_keyring() {
            let id = crate::secrets::load_or_create_store_id(&store.conn)?;
            store.secrets.set_store_id(id);
        }
        store.migrate_secrets_to_keyring()?;
        // Also needed when the keyring is not in use: the old bytes may sit in the log.
        store.scrub_wal_if_pending()?;
        Ok(store)
    }

    /// Opens an ephemeral in-memory SQLite event store for tests.
    pub fn open_in_memory() -> Result<Self, StorageError> {
        let conn = Connection::open_in_memory()?;
        Self::init_connection(conn, crate::secrets::SecretVault::database_only())
    }

    fn init_connection(
        mut conn: Connection,
        secrets: crate::secrets::SecretVault,
    ) -> Result<Self, StorageError> {
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute_batch(SCHEMA_SQL)?;
        for (table, column) in [
            ("crewmates", "harness_overlay"),
            ("sessions", "class_overrides_json"),
            ("sessions", "root_session_id"),
            ("sessions", "crewmate_id"),
            ("sessions", "agent_class"),
            ("sessions", "intent_summary"),
            ("sessions", "archived_at"),
        ] {
            if !tx.column_exists(None, table, column)? {
                tx.execute(&format!("ALTER TABLE {table} ADD COLUMN {column} TEXT"), [])?;
            }
        }
        let version: Option<String> = tx
            .query_row(
                "SELECT value FROM schema_meta WHERE key='schema_version'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(found) = version.as_deref().and_then(|v| v.parse::<u32>().ok())
            && found > SCHEMA_VERSION
        {
            // Stamping a newer database back to our version would hide data this build
            // cannot read. Refuse instead.
            return Err(StorageError::CorruptData(format!(
                "event store schema {found} was written by a newer epiCradle; this build reads up to \
                 schema {SCHEMA_VERSION}. Upgrade epiCradle to open it."
            )));
        }
        let initialized: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_meta WHERE key='heads_initialized')",
            [],
            |row| row.get(0),
        )?;
        let has_hash = tx.column_exists(None, "events", "event_hash")?;
        let has_heads = tx.table_exists(None, "event_heads")?;
        if initialized != has_heads
            || (initialized && !has_hash)
            || (!initialized && matches!(version.as_deref(), Some("7" | "8")))
        {
            return Err(StorageError::CorruptData(
                "inconsistent event head metadata".into(),
            ));
        }
        if !initialized {
            if !has_hash {
                tx.execute("ALTER TABLE events ADD COLUMN event_hash TEXT", [])?;
            }
            // Schema 6 could add the column without filling historical rows.
            // Never infer a missing hash is legacy after heads have been established.
            let legacy =
                !has_hash || matches!(version.as_deref(), Some("1" | "2" | "3" | "4" | "5" | "6"));
            initialize_legacy_hashes(&tx, legacy)?;
        }
        tx.execute_batch("CREATE TABLE IF NOT EXISTS event_heads(session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,seq INTEGER NOT NULL, hash TEXT NOT NULL);
        CREATE TRIGGER IF NOT EXISTS event_head_insert AFTER INSERT ON events BEGIN
          INSERT INTO event_heads VALUES(NEW.session_id,NEW.seq,NEW.event_hash)
          ON CONFLICT(session_id) DO UPDATE SET seq=excluded.seq,hash=excluded.hash;
        END;
        CREATE INDEX IF NOT EXISTS tool_requests_by_id
          ON events(session_id, json_extract(payload_json, '$.kind.call.id'))
          WHERE kind='tool_call_requested';
        CREATE INDEX IF NOT EXISTS event_kind_seq ON events(session_id,kind,seq);")?;
        if !initialized {
            tx.execute("INSERT INTO event_heads SELECT session_id,seq,event_hash FROM events e WHERE seq=(SELECT MAX(seq) FROM events WHERE session_id=e.session_id)",[])?;
            tx.execute(
                "INSERT INTO schema_meta VALUES ('heads_initialized','1')",
                [],
            )?;
        }
        tx.execute_batch(crate::attempts::SCHEMA)?;
        crate::legacy_scrub::scrub_tool_secrets(&tx)?;
        let upgrading = version.as_deref() != Some(SCHEMA_VERSION_STR);
        if upgrading {
            tx.execute(
                "INSERT OR REPLACE INTO schema_meta (key, value) VALUES ('schema_version', ?1)",
                [SCHEMA_VERSION_STR],
            )?;
            Self::verify_all_chains(&tx)?;
        }
        tx.commit()?;
        // A normal start does not hash every event of every session. A session is verified
        // when it is loaded (see `load_events`), and `verify_all_sessions` checks everything.
        Ok(Self {
            conn,
            verified: RefCell::new(HashMap::new()),
            secrets,
        })
    }

    /// Verifies the hash chain of every session and returns the sessions that fail.
    ///
    /// This reads every event, so it is meant for `epicradle doctor`, not for startup.
    pub fn verify_all_sessions(&self) -> Result<Vec<SessionId>, StorageError> {
        let mut stmt = self.conn.prepare("SELECT id FROM sessions")?;
        let ids = stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut bad = Vec::new();
        for id in ids {
            let sid =
                SessionId::from_str(&id).map_err(|e| StorageError::CorruptData(e.to_string()))?;
            if !Self::verify_chain(&self.conn, &sid)? {
                bad.push(sid);
            }
        }
        Ok(bad)
    }

    /// Inventory recovery references one event at a time after verifying the
    /// session chains. This is for offline diagnostics on a stopped copy.
    pub fn recovery_blobs(&self) -> Result<RecoveryBlobs, StorageError> {
        use epicradle_types::{CheckpointKind, ContentBlock};
        let mut blobs = RecoveryBlobs::default();
        let mut stmt = self.conn.prepare("SELECT payload_json FROM events")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let event: EventEnvelope = serde_json::from_str(
                row.get_ref(0)?
                    .as_str()
                    .map_err(|err| StorageError::CorruptData(err.to_string()))?,
            )?;
            match event.kind {
                EventKind::WorkspaceCheckpoint {
                    kind: CheckpointKind::CasManifest { manifest_hash, .. },
                    ..
                } => {
                    blobs.manifests.insert(manifest_hash);
                }
                EventKind::RequestPinned { system, tools, .. } => {
                    blobs.direct.extend([system, tools]);
                }
                EventKind::TurnStarted { images, .. } => {
                    blobs
                        .direct
                        .extend(images.into_iter().map(|image| image.blob_hash));
                }
                EventKind::AssistantMessage { message, .. }
                | EventKind::ModelInput { message, .. }
                | EventKind::HarnessUpdated { message, .. } => {
                    for block in message.content {
                        match block {
                            ContentBlock::ImageRef { blob_hash, .. } => {
                                blobs.direct.insert(blob_hash);
                            }
                            ContentBlock::ToolResult { output, .. } => {
                                blobs
                                    .direct
                                    .extend(output.images.into_iter().map(|image| image.blob_hash));
                            }
                            _ => {}
                        }
                    }
                }
                EventKind::ToolCallCompleted {
                    full_output,
                    output,
                    ..
                } => {
                    blobs.direct.extend(full_output);
                    blobs
                        .direct
                        .extend(output.images.into_iter().map(|image| image.blob_hash));
                }
                EventKind::FileSnapshot { before, after, .. } => {
                    blobs.direct.extend(before.into_iter().chain(after));
                }
                EventKind::FileRewound {
                    restored_hash: hash,
                    ..
                }
                | EventKind::ContextCompacted {
                    projection: hash, ..
                } => blobs.direct.extend(hash),
                EventKind::ArtifactPublished {
                    blob_hash: hash, ..
                }
                | EventKind::SwarmPatchCaptured {
                    patch_hash: hash, ..
                } => {
                    blobs.direct.insert(hash);
                }
                _ => {}
            }
        }
        Ok(blobs)
    }

    /// Verifies events `1..=through` of a session once per process and remembers the result.
    fn ensure_prefix_verified(
        &self,
        session_id: &SessionId,
        through: u64,
    ) -> Result<(), StorageError> {
        let id = session_id.to_string();
        let cached = self.verified.borrow().get(session_id).cloned();
        if let Some((seq, hash)) = cached
            && seq >= through
        {
            let still: Option<String> = self
                .conn
                .query_row(
                    "SELECT event_hash FROM events WHERE session_id=?1 AND seq=?2",
                    params![id, seq as i64],
                    |r| r.get(0),
                )
                .optional()?;
            if still.as_deref() == Some(hash.as_str()) {
                return Ok(());
            }
        }
        let mut stmt = self.conn.prepare(
            "SELECT seq,payload_json,event_hash FROM events
             WHERE session_id=?1 AND seq<=?2 ORDER BY seq",
        )?;
        let mut rows = stmt.query(params![id, through as i64])?;
        let mut prev = "genesis".to_owned();
        let mut expected = 1u64;
        while let Some(row) = rows.next()? {
            let json: String = row.get(1)?;
            let hash = compute_event_hash(&id, expected, &prev, &json);
            if row.get::<_, i64>(0)? as u64 != expected
                || row.get::<_, Option<String>>(2)?.as_ref() != Some(&hash)
            {
                return Err(StorageError::CorruptData(format!(
                    "event integrity failure {id}@{expected}"
                )));
            }
            prev = hash;
            expected += 1;
        }
        if expected != through + 1 {
            return Err(StorageError::CorruptData(format!(
                "event integrity failure {id}: missing events before {through}"
            )));
        }
        self.verified
            .borrow_mut()
            .insert(*session_id, (through, prev));
        Ok(())
    }

    fn verify_all_chains(conn: &Connection) -> Result<(), StorageError> {
        let mut stmt = conn.prepare("SELECT id FROM sessions")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let sid =
                SessionId::from_str(&id).map_err(|e| StorageError::CorruptData(e.to_string()))?;
            if !Self::verify_chain(conn, &sid)? {
                return Err(StorageError::CorruptData(format!(
                    "invalid event chain for {id}"
                )));
            }
        }
        Ok(())
    }

    /// Creates a new session and appends its initial [`EventKind::SessionCreated`] event.
    pub fn create_session(
        &mut self,
        workspace: &Path,
        title: impl Into<String>,
        model: impl Into<String>,
        harness_fingerprint: BlobHash,
    ) -> Result<SessionSummary, StorageError> {
        let id = SessionId::new();
        let now = Timestamp::now();
        let now_str = now.to_string();
        let title = title.into();
        let model = model.into();
        let ws_str = workspace.to_string_lossy().into_owned();

        {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT INTO sessions (id, created_at, updated_at, workspace, title, model, harness_fingerprint, parent_session_id, fork_seq, class_overrides_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, NULL, NULL)",
                params![
                    id.to_string(),
                    now_str,
                    now_str,
                    ws_str,
                    title,
                    model,
                    harness_fingerprint.as_str(),
                ],
            )?;
            Self::append_in_transaction(
                &tx,
                &id,
                None,
                EventKind::SessionCreated {
                    workspace: workspace.to_path_buf(),
                    harness_fingerprint: harness_fingerprint.clone(),
                    model: model.clone(),
                },
            )?;
            tx.commit()?;
        }

        Ok(SessionSummary {
            id,
            created_at: now,
            updated_at: now,
            workspace: workspace.to_path_buf(),
            title,
            model,
            harness_fingerprint,
            parent_session_id: None,
            fork_seq: None,
            model_classes: ModelClassConfig::default(),
            root_session_id: None,
            crewmate_id: None,
            agent_class: None,
            intent_summary: None,
            archived_at: None,
            event_count: 1,
        })
    }

    /// Creates a child/worker session attached to `parent_session_id` and `root_session_id`.
    #[allow(clippy::too_many_arguments)]
    pub fn create_child_session(
        &mut self,
        workspace: &Path,
        title: impl Into<String>,
        model: impl Into<String>,
        mut model_classes: ModelClassConfig,
        harness_fingerprint: BlobHash,
        parent_session_id: SessionId,
        root_session_id: SessionId,
        crewmate_id: Option<CrewmateId>,
        agent_class: Option<AgentClass>,
    ) -> Result<SessionSummary, StorageError> {
        let id = SessionId::new();
        let now = Timestamp::now();
        let now_str = now.to_string();
        let title = title.into();
        let model = model.into();
        let ws_str = workspace.to_string_lossy().into_owned();
        model_classes.normalize();
        let classes_json = if model_classes.is_empty() {
            None
        } else {
            Some(serde_json::to_string(&model_classes)?)
        };
        let class_str = agent_class.map(|c| c.as_str().to_owned());

        {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT INTO sessions (id, created_at, updated_at, workspace, title, model, harness_fingerprint, parent_session_id, fork_seq, class_overrides_json, root_session_id, crewmate_id, agent_class, intent_summary, archived_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, ?9, ?10, ?11, ?12, NULL, NULL)",
                params![
                    id.to_string(),
                    now_str,
                    now_str,
                    ws_str,
                    title,
                    model,
                    harness_fingerprint.as_str(),
                    parent_session_id.to_string(),
                    classes_json,
                    root_session_id.to_string(),
                    crewmate_id.map(|c| c.to_string()),
                    class_str,
                ],
            )?;
            Self::append_in_transaction(
                &tx,
                &id,
                None,
                EventKind::SessionCreated {
                    workspace: workspace.to_path_buf(),
                    harness_fingerprint: harness_fingerprint.clone(),
                    model: model.clone(),
                },
            )?;
            tx.commit()?;
        }

        Ok(SessionSummary {
            id,
            created_at: now,
            updated_at: now,
            workspace: workspace.to_path_buf(),
            title,
            model,
            harness_fingerprint,
            parent_session_id: Some(parent_session_id),
            fork_seq: None,
            model_classes,
            root_session_id: Some(root_session_id),
            crewmate_id,
            agent_class,
            intent_summary: None,
            archived_at: None,
            event_count: 1,
        })
    }

    /// Creates a top-level worker session with explicit [`AgentClass`] metadata
    /// (for example a Bot-dispatched worker) so UI boards distinguish workers from user sessions.
    pub fn create_worker_session(
        &mut self,
        workspace: &Path,
        title: impl Into<String>,
        model: impl Into<String>,
        mut model_classes: ModelClassConfig,
        harness_fingerprint: BlobHash,
        agent_class: AgentClass,
    ) -> Result<SessionSummary, StorageError> {
        let id = SessionId::new();
        let now = Timestamp::now();
        let now_str = now.to_string();
        let title = title.into();
        let model = model.into();
        let ws_str = workspace.to_string_lossy().into_owned();
        model_classes.normalize();
        let classes_json = if model_classes.is_empty() {
            None
        } else {
            Some(serde_json::to_string(&model_classes)?)
        };
        let class_str = agent_class.as_str().to_owned();

        {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT INTO sessions (id, created_at, updated_at, workspace, title, model, harness_fingerprint, parent_session_id, fork_seq, class_overrides_json, root_session_id, crewmate_id, agent_class, intent_summary, archived_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, NULL, ?8, NULL, NULL, ?9, NULL, NULL)",
                params![
                    id.to_string(),
                    now_str,
                    now_str,
                    ws_str,
                    title,
                    model,
                    harness_fingerprint.as_str(),
                    classes_json,
                    class_str,
                ],
            )?;
            Self::append_in_transaction(
                &tx,
                &id,
                None,
                EventKind::SessionCreated {
                    workspace: workspace.to_path_buf(),
                    harness_fingerprint: harness_fingerprint.clone(),
                    model: model.clone(),
                },
            )?;
            tx.commit()?;
        }

        Ok(SessionSummary {
            id,
            created_at: now,
            updated_at: now,
            workspace: workspace.to_path_buf(),
            title,
            model,
            harness_fingerprint,
            parent_session_id: None,
            fork_seq: None,
            model_classes,
            root_session_id: None,
            crewmate_id: None,
            agent_class: Some(agent_class),
            intent_summary: None,
            archived_at: None,
            event_count: 1,
        })
    }

    /// Associates `session_id` with an owning [`CrewmateId`] and optional [`AgentClass`].
    pub fn set_session_crewmate(
        &mut self,
        session_id: &SessionId,
        crewmate_id: CrewmateId,
        agent_class: Option<AgentClass>,
    ) -> Result<(), StorageError> {
        let updated = self.conn.execute(
            "UPDATE sessions SET crewmate_id = ?1, agent_class = ?2 WHERE id = ?3",
            params![
                crewmate_id.to_string(),
                agent_class.map(|c| c.as_str().to_owned()),
                session_id.to_string(),
            ],
        )?;
        if updated == 0 {
            return Err(StorageError::NotFound(session_id.to_string()));
        }
        Ok(())
    }

    /// Updates a session's concise 1-line turn-end intent summary.
    pub fn set_session_intent_summary(
        &mut self,
        session_id: &SessionId,
        summary: &str,
    ) -> Result<(), StorageError> {
        Self::write_summary(&self.conn, session_id, summary)
    }

    fn write_summary(
        conn: &Connection,
        session_id: &SessionId,
        summary: &str,
    ) -> Result<(), StorageError> {
        let trimmed = summary.trim();
        let val = (!trimmed.is_empty()).then_some(trimmed);
        let updated = conn.execute(
            "UPDATE sessions SET intent_summary = ?1 WHERE id = ?2",
            params![val, session_id.to_string()],
        )?;
        if updated == 0 {
            return Err(StorageError::NotFound(session_id.to_string()));
        }
        Ok(())
    }

    /// Archives or revives (`archived = false`) a session, returning its updated summary.
    pub fn set_session_archived(
        &mut self,
        session_id: &SessionId,
        archived: bool,
    ) -> Result<SessionSummary, StorageError> {
        let now_str = Timestamp::now().to_string();
        let archived_val = archived.then_some(now_str.as_str());
        let updated = self.conn.execute(
            "UPDATE sessions SET archived_at = ?1, updated_at = ?2 WHERE id = ?3",
            params![archived_val, now_str, session_id.to_string()],
        )?;
        if updated == 0 {
            return Err(StorageError::NotFound(session_id.to_string()));
        }
        self.get_session(session_id)?
            .ok_or_else(|| StorageError::NotFound(session_id.to_string()))
    }

    /// Lists direct children and descendants sharing `parent_or_root` as parent or root.
    pub fn list_child_sessions(
        &self,
        parent_or_root: &SessionId,
    ) -> Result<Vec<SessionSummary>, StorageError> {
        let sql = format!(
            "SELECT {SESSION_SELECT_COLS} FROM sessions s
             WHERE s.parent_session_id = ?1 OR s.root_session_id = ?1
             ORDER BY s.created_at ASC, s.id ASC"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![parent_or_root.to_string()], row_to_summary)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// Updates a session's display title (for example after the first user prompt arrives).
    pub fn set_title(&mut self, session_id: &SessionId, title: &str) -> Result<(), StorageError> {
        let updated = self.conn.execute(
            "UPDATE sessions SET title = ?1 WHERE id = ?2",
            params![title, session_id.to_string()],
        )?;
        if updated == 0 {
            return Err(StorageError::NotFound(session_id.to_string()));
        }
        Ok(())
    }

    /// Updates a session's primary model and optional per-session [`ModelClassConfig`] overrides.
    pub fn set_session_model(
        &mut self,
        session_id: &SessionId,
        model: &str,
        mut model_classes: ModelClassConfig,
    ) -> Result<SessionSummary, StorageError> {
        model_classes.normalize();
        let classes_json = if model_classes.is_empty() {
            None
        } else {
            Some(serde_json::to_string(&model_classes)?)
        };
        let now_str = Timestamp::now().to_string();
        let updated = self.conn.execute(
            "UPDATE sessions SET model = ?1, class_overrides_json = ?2, updated_at = ?3 WHERE id = ?4",
            params![model.trim(), classes_json, now_str, session_id.to_string()],
        )?;
        if updated == 0 {
            return Err(StorageError::NotFound(session_id.to_string()));
        }
        self.get_session(session_id)?
            .ok_or_else(|| StorageError::NotFound(session_id.to_string()))
    }

    /// Commit completion and the session-list summary together, so a subscriber
    /// refreshing the session after this event always sees the new summary.
    pub fn complete_turn(
        &mut self,
        session_id: &SessionId,
        parent_seq: u64,
        turn_id: epicradle_types::TurnId,
        finish_reason: epicradle_types::FinishReason,
        summary: &str,
    ) -> Result<EventEnvelope, StorageError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let event = Self::append_in_transaction(
            &tx,
            session_id,
            Some(parent_seq),
            EventKind::TurnCompleted {
                turn_id,
                finish_reason,
            },
        )?;
        Self::write_summary(&tx, session_id, summary)?;
        tx.commit()?;
        Ok(event)
    }

    /// Appends a single domain event to `session_id`, returning the committed [`EventEnvelope`].
    pub fn append_event(
        &mut self,
        session_id: &SessionId,
        parent_seq: Option<u64>,
        kind: EventKind,
    ) -> Result<EventEnvelope, StorageError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let envelope = Self::append_in_transaction(&tx, session_id, parent_seq, kind)?;
        tx.commit()?;
        Ok(envelope)
    }

    fn append_in_transaction(
        tx: &rusqlite::Transaction<'_>,
        session_id: &SessionId,
        parent_seq: Option<u64>,
        kind: EventKind,
    ) -> Result<EventEnvelope, StorageError> {
        let session_str = session_id.to_string();
        let exists: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM sessions WHERE id = ?1",
                params![session_str],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(StorageError::NotFound(session_str));
        }

        let max_seq: i64 = tx.query_row(
            "SELECT COALESCE(MAX(seq), 0) FROM events WHERE session_id = ?1",
            params![session_str],
            |row| row.get(0),
        )?;
        let prev_hash: String = if max_seq > 0 {
            tx.query_row(
                "SELECT event_hash FROM events WHERE session_id = ?1 AND seq = ?2",
                params![session_str, max_seq],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten()
            .ok_or_else(|| StorageError::CorruptData("missing predecessor hash".into()))?
        } else {
            "genesis".to_owned()
        };
        if let EventKind::ToolCallRequested { call, .. } = &kind
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM events WHERE session_id=?1
                 AND kind='tool_call_requested' AND json_extract(payload_json, '$.kind.call.id')=?2)",
                params![session_str, call.id.to_string()],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Err(StorageError::CorruptData("duplicate tool request ID".into()));
        }
        if max_seq > 0 && !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM event_heads WHERE session_id=?1 AND seq=?2 AND hash=?3)",
            params![session_str,max_seq,prev_hash], |r| r.get::<_,bool>(0),
        )? {
            return Err(StorageError::CorruptData("event tail mismatch".into()));
        }
        let seq = (max_seq as u64) + 1;
        let event_id = EventId::new();
        let timestamp = Timestamp::now();
        let envelope = EventEnvelope {
            seq,
            id: event_id,
            session_id: *session_id,
            parent_seq,
            timestamp,
            kind,
        };
        let payload_json = serde_json::to_string(&envelope)?;
        let ts_str = timestamp.to_string();
        let event_hash = compute_event_hash(&session_str, seq, &prev_hash, &payload_json);

        tx.execute(
            "INSERT INTO events (session_id, seq, id, timestamp, kind, payload_json, event_hash)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                session_str,
                seq as i64,
                event_id.to_string(),
                ts_str,
                envelope.kind.kind_name(),
                payload_json,
                event_hash,
            ],
        )?;

        tx.execute(
            "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
            params![ts_str, session_str],
        )?;

        if let Some(text) = envelope.kind.searchable_text() {
            tx.execute(
                "INSERT INTO events_fts (session_id, seq, content) VALUES (?1, ?2, ?3)",
                params![session_str, seq as i64, text],
            )?;
        }

        Ok(envelope)
    }

    /// Verifies the tamper-evident `BLAKE3` audit hash-chain across all events in `session_id`.
    /// Returns `Ok(false)` if any persisted `event_hash` fails verification against its payload or predecessor.
    pub fn verify_session_chain(&self, session_id: &SessionId) -> Result<bool, StorageError> {
        Self::verify_chain(&self.conn, session_id)
    }

    pub(crate) fn verify_chain(
        conn: &Connection,
        session_id: &SessionId,
    ) -> Result<bool, StorageError> {
        let session_str = session_id.to_string();
        let mut stmt = conn.prepare(
            "SELECT seq, payload_json, event_hash FROM events
             WHERE session_id = ?1
             ORDER BY seq ASC",
        )?;
        let rows = stmt.query_map(params![session_str], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })?;
        let mut prev_hash = "genesis".to_owned();
        let mut expected_seq = 1u64;
        for row in rows {
            let (raw_seq, payload_json, stored_hash) = row?;
            let Ok(seq) = u64::try_from(raw_seq) else {
                return Ok(false);
            };
            if seq != expected_seq {
                return Ok(false);
            }
            if let Some(stored) = stored_hash {
                let expected = compute_event_hash(&session_str, seq, &prev_hash, &payload_json);
                if stored != expected {
                    return Ok(false);
                }
                prev_hash = expected;
            } else {
                return Ok(false);
            }
            expected_seq = expected_seq.saturating_add(1);
        }
        let head = conn
            .query_row(
                "SELECT seq,hash FROM event_heads WHERE session_id=?1",
                [&session_str],
                |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, String>(1)?)),
            )
            .optional()?;
        Ok(head == Some((expected_seq - 1, prev_hash)))
    }

    /// Distinguish a fork explicitly launched as a worker from an ordinary
    /// user branch. Ignore launch records inherited from a copied prefix.
    pub fn launched_worker(
        &self,
        caller: SessionId,
        worker: SessionId,
    ) -> Result<bool, StorageError> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM events e JOIN sessions s ON s.id=e.session_id
             WHERE e.session_id=?1 AND e.kind='subagent_started'
               AND e.seq > COALESCE(s.fork_seq, 0)
               AND json_extract(e.payload_json,'$.kind.child_session_id')=?2)",
            params![caller.to_string(), worker.to_string()],
            |row| row.get(0),
        )?)
    }

    /// The sequence number of the first event the legacy secret scrub rewrote in `session_id`,
    /// if it rewrote any. Thinking the model produced after that event was signed against the
    /// text before the rewrite, so a caller that replays the session drops it.
    pub fn legacy_scrub_cutoff(&self, session_id: &SessionId) -> Result<Option<u64>, StorageError> {
        let value: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM schema_meta WHERE key = ?1",
                params![crate::legacy_scrub::scrub_cutoff_key(
                    &session_id.to_string()
                )],
                |r| r.get(0),
            )
            .optional()?;
        Ok(value.and_then(|v| v.parse().ok()))
    }

    /// Returns only the newest event of the requested kind.
    pub fn latest_event(
        &self,
        session_id: &SessionId,
        kind: &str,
    ) -> Result<Option<EventEnvelope>, StorageError> {
        let id = session_id.to_string();
        let row = self
            .conn
            .query_row(
                "SELECT e.seq, e.payload_json, e.event_hash, p.event_hash
               FROM events e LEFT JOIN events p ON p.session_id=e.session_id AND p.seq=e.seq-1
              WHERE e.session_id=?1 AND e.kind=?2 ORDER BY e.seq DESC LIMIT 1",
                params![id, kind],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)? as u64,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<String>>(3)?,
                    ))
                },
            )
            .optional()?;
        let Some((seq, json, hash, previous)) = row else {
            return Ok(None);
        };
        let prev = if seq == 1 {
            "genesis"
        } else {
            previous
                .as_deref()
                .ok_or_else(|| StorageError::CorruptData("missing predecessor".into()))?
        };
        let event: EventEnvelope = serde_json::from_str(&json)?;
        if event.seq != seq
            || event.session_id != *session_id
            || event.kind.kind_name() != kind
            || hash != compute_event_hash(&id, seq, prev, &json)
        {
            return Err(StorageError::CorruptData(format!(
                "invalid {kind} event {id}@{seq}"
            )));
        }
        Ok(Some(event))
    }

    /// Loads events for `session_id` starting at `from_seq` (inclusive), ordered by `seq`.
    pub fn load_events(
        &self,
        session_id: &SessionId,
        from_seq: u64,
    ) -> Result<Vec<EventEnvelope>, StorageError> {
        let id = session_id.to_string();
        let mut seq = from_seq.max(1);
        if seq > 1 {
            self.ensure_prefix_verified(session_id, seq - 1)?;
        }
        let mut prev = if seq == 1 {
            "genesis".to_owned()
        } else {
            self.conn
                .query_row(
                    "SELECT event_hash FROM events WHERE session_id=?1 AND seq=?2",
                    params![id, (seq - 1) as i64],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
                .unwrap_or_default()
        };
        let mut stmt = self.conn.prepare(
            "SELECT seq,payload_json,event_hash FROM events WHERE session_id=?1 AND seq>=?2 ORDER BY seq"
        )?;
        let mut rows = stmt.query(params![id, seq as i64])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let json: String = row.get(1)?;
            let hash = compute_event_hash(&id, seq, &prev, &json);
            if row.get::<_, i64>(0)? as u64 != seq
                || row.get::<_, Option<String>>(2)?.as_ref() != Some(&hash)
            {
                return Err(StorageError::CorruptData(format!(
                    "event integrity failure {id}@{seq}"
                )));
            }
            let env: EventEnvelope = serde_json::from_str(&json)?;
            if env.session_id != *session_id || env.seq != seq {
                return Err(StorageError::CorruptData(
                    "envelope identity mismatch".into(),
                ));
            }
            if env.kind.is_unknown() {
                // Written by a newer build. Keep it, but let callers skip it.
                tracing::warn!(
                    session = %id,
                    seq,
                    "event has a kind this build does not know; keeping it as raw data"
                );
            }
            out.push(env);
            prev = hash;
            seq += 1;
        }
        if let Some((tail, hash)) = self
            .conn
            .query_row(
                "SELECT seq,hash FROM event_heads WHERE session_id=?1",
                [&id],
                |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, String>(1)?)),
            )
            .optional()?
            && tail >= from_seq.saturating_sub(1)
            && (tail + 1 != seq || hash != prev)
        {
            return Err(StorageError::CorruptData("event tail mismatch".into()));
        }
        if from_seq <= 1 && seq > 1 {
            self.verified
                .borrow_mut()
                .insert(*session_id, (seq - 1, prev));
        }
        Ok(out)
    }

    /// Returns a summary for `session_id`, or `None` if it does not exist.
    pub fn get_session(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<SessionSummary>, StorageError> {
        let sql = format!("SELECT {SESSION_SELECT_COLS} FROM sessions s WHERE s.id = ?1");
        let mut stmt = self.conn.prepare(&sql)?;
        let row = stmt
            .query_row(params![session_id.to_string()], row_to_summary)
            .optional()?;
        match row {
            Some(Ok(summary)) => Ok(Some(summary)),
            Some(Err(err)) => Err(err),
            None => Ok(None),
        }
    }

    /// Recent user chats in a single workspace. Ignore worker launches, empty
    /// sessions and duplicated prompts inherited from a rewind/fork prefix.
    pub fn chat_history(&self, workspace: &Path) -> Result<ChatHistory, StorageError> {
        let path = workspace.to_string_lossy();
        let filter = "s.workspace = ?1 AND s.agent_class IS NULL
            AND (s.parent_session_id IS NULL OR s.fork_seq IS NOT NULL)
            AND s.title NOT LIKE '[@%' AND s.title NOT LIKE '[Swarm:%'
            AND (s.parent_session_id IS NULL OR s.id NOT IN (
              SELECT COALESCE(json_extract(launch.payload_json,'$.kind.child_session_id'),'')
              FROM events launch WHERE launch.kind='subagent_started'))";
        let sql = format!(
            "SELECT {SESSION_SELECT_COLS} FROM sessions s WHERE {filter}
            AND EXISTS (SELECT 1 FROM events e WHERE e.session_id=s.id AND e.kind='turn_started'
              AND json_extract(e.payload_json,'$.kind.refused') IS NULL)
            ORDER BY s.updated_at DESC, s.id DESC LIMIT 100"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let mut chats = Vec::new();
        for row in stmt.query_map(params![path], row_to_summary)? {
            chats.push(row??);
        }
        let sql = format!(
            "SELECT json_extract(e.payload_json,'$.kind.user_prompt')
            FROM sessions s JOIN events e ON e.session_id=s.id
            WHERE {filter} AND e.kind='turn_started' AND e.seq > COALESCE(s.fork_seq,0)
            ORDER BY e.timestamp DESC, e.rowid DESC LIMIT 100"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let mut prompts = stmt
            .query_map(params![path], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        prompts.reverse();
        prompts.retain(|text| !text.trim().is_empty());
        prompts.dedup();
        Ok(ChatHistory { chats, prompts })
    }

    /// Lists the most recently updated sessions.
    pub fn list_sessions(&self, limit: usize) -> Result<Vec<SessionSummary>, StorageError> {
        let sql = format!(
            "SELECT {SESSION_SELECT_COLS} FROM sessions s ORDER BY s.updated_at DESC, s.id DESC LIMIT ?1"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![limit as i64], row_to_summary)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// Atomically forks `source_session` at `at_seq` into a brand-new session.
    ///
    /// Clones events `1..=at_seq` into the new session (or 0 events when `at_seq == 0`)
    /// and appends a [`EventKind::SessionForked`] marker at sequence `at_seq + 1`.
    pub fn fork_session(
        &mut self,
        source_session: &SessionId,
        at_seq: u64,
    ) -> Result<SessionSummary, StorageError> {
        let source = self
            .get_session(source_session)?
            .ok_or_else(|| StorageError::NotFound(source_session.to_string()))?;

        let new_id = SessionId::new();
        let now = Timestamp::now();
        let now_str = now.to_string();
        let new_title = format!("{} (fork @{at_seq})", source.title);

        let classes_json = if source.model_classes.is_empty() {
            None
        } else {
            Some(serde_json::to_string(&source.model_classes)?)
        };
        let root_str = source
            .root_session_id
            .unwrap_or(*source_session)
            .to_string();

        {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT INTO sessions (id, created_at, updated_at, workspace, title, model, harness_fingerprint, parent_session_id, fork_seq, class_overrides_json, root_session_id, crewmate_id, agent_class, intent_summary, archived_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, NULL, NULL)",
                params![
                    new_id.to_string(),
                    now_str,
                    now_str,
                    source.workspace.to_string_lossy().into_owned(),
                    new_title,
                    source.model,
                    source.harness_fingerprint.as_str(),
                    source_session.to_string(),
                    at_seq as i64,
                    classes_json,
                    root_str,
                    source.crewmate_id.map(|c| c.to_string()),
                    source.agent_class.map(|c| c.as_str().to_owned()),
                ],
            )?;

            // Stream the prefix from the source instead of loading the whole history. Each
            // source event is checked against its hash chain on the way through.
            let new_id_str = new_id.to_string();
            let source_str = source_session.to_string();
            let mut prev_hash = "genesis".to_owned();
            let mut source_prev = "genesis".to_owned();
            let mut copied = 0u64;
            if at_seq > 0 {
                let mut stmt = tx.prepare(
                    "SELECT seq,payload_json,event_hash,kind FROM events
                     WHERE session_id=?1 AND seq<=?2 ORDER BY seq",
                )?;
                let mut rows = stmt.query(params![source_str, at_seq as i64])?;
                while let Some(row) = rows.next()? {
                    let seq = copied + 1;
                    let source_json: String = row.get(1)?;
                    let expected = compute_event_hash(&source_str, seq, &source_prev, &source_json);
                    if row.get::<_, i64>(0)? as u64 != seq
                        || row.get::<_, Option<String>>(2)?.as_ref() != Some(&expected)
                    {
                        return Err(StorageError::CorruptData(format!(
                            "event integrity failure {source_str}@{seq}"
                        )));
                    }
                    source_prev = expected;
                    let mut env: EventEnvelope = serde_json::from_str(&source_json)?;
                    if env.session_id != *source_session || env.seq != seq {
                        return Err(StorageError::CorruptData(
                            "envelope identity mismatch".into(),
                        ));
                    }
                    env.session_id = new_id;
                    let json = serde_json::to_string(&env)?;
                    let event_hash = compute_event_hash(&new_id_str, seq, &prev_hash, &json);
                    // An event of an unknown kind keeps the kind name it was stored with.
                    let kind: String = row.get(3)?;
                    tx.execute(
                        "INSERT INTO events (session_id, seq, id, timestamp, kind, payload_json, event_hash)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        params![
                            new_id_str,
                            seq as i64,
                            env.id.to_string(),
                            env.timestamp.to_string(),
                            kind,
                            json,
                            event_hash,
                        ],
                    )?;
                    prev_hash = event_hash;
                    copied = seq;
                }
                if copied < at_seq {
                    return Err(StorageError::NotFound(format!("{source_session}@{at_seq}")));
                }
                let head: Option<(i64, String)> = tx
                    .query_row(
                        "SELECT seq,hash FROM event_heads WHERE session_id=?1",
                        [&source_str],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                if let Some((tail, hash)) = head
                    && tail as u64 == copied
                    && hash != source_prev
                {
                    return Err(StorageError::CorruptData("event tail mismatch".into()));
                }
            }
            // The copied events are not indexed again: search already finds them in the source
            // session, and a second copy would only duplicate every hit.
            Self::append_in_transaction(
                &tx,
                &new_id,
                (at_seq > 0).then_some(at_seq),
                EventKind::SessionForked {
                    from_session: *source_session,
                    from_seq: at_seq,
                },
            )?;
            tx.commit()?;
        }

        self.get_session(&new_id)?
            .ok_or_else(|| StorageError::NotFound(new_id.to_string()))
    }

    /// Searches persisted events across sessions via SQLite FTS5.
    pub fn search_sessions(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<SessionSearchHit>, StorageError> {
        let sanitized = sanitize_fts5_query(query);
        if sanitized.is_empty() {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare(
            "SELECT f.session_id, s.title, f.seq, snippet(events_fts, 2, '[', ']', '…', 12)
             FROM events_fts f
             JOIN sessions s ON s.id = f.session_id
             WHERE events_fts MATCH ?1
             ORDER BY rank
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![sanitized, limit as i64], |row| {
            let sid_str: String = row.get(0)?;
            let title: String = row.get(1)?;
            let seq: i64 = row.get(2)?;
            let snippet: String = row.get(3)?;
            Ok((sid_str, title, seq, snippet))
        })?;

        let mut hits = Vec::new();
        for row in rows {
            let (sid_str, title, seq, snippet) = row?;
            let session_id = SessionId::from_str(&sid_str)
                .map_err(|e| StorageError::CorruptData(e.to_string()))?;
            hits.push(SessionSearchHit {
                session_id,
                title,
                seq: seq as u64,
                snippet,
            });
        }
        Ok(hits)
    }
}

fn row_to_summary(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<SessionSummary, StorageError>> {
    let id_str: String = row.get(0)?;
    let created_str: String = row.get(1)?;
    let updated_str: String = row.get(2)?;
    let workspace_str: String = row.get(3)?;
    let title: String = row.get(4)?;
    let model: String = row.get(5)?;
    let fp_str: String = row.get(6)?;
    let parent_str: Option<String> = row.get(7)?;
    let fork_seq: Option<i64> = row.get(8)?;
    let classes_json: Option<String> = row.get(9)?;
    let root_str: Option<String> = row.get(10)?;
    let crewmate_str: Option<String> = row.get(11)?;
    let agent_class_str: Option<String> = row.get(12)?;
    let intent_summary: Option<String> = row.get(13)?;
    let archived_str: Option<String> = row.get(14)?;
    let event_count: i64 = row.get(15)?;

    let parsed = (|| -> Result<SessionSummary, StorageError> {
        let id =
            SessionId::from_str(&id_str).map_err(|e| StorageError::CorruptData(e.to_string()))?;
        let created_at: Timestamp = created_str
            .parse()
            .map_err(|e: jiff::Error| StorageError::CorruptData(e.to_string()))?;
        let updated_at: Timestamp = updated_str
            .parse()
            .map_err(|e: jiff::Error| StorageError::CorruptData(e.to_string()))?;
        let harness_fingerprint =
            BlobHash::from_str(&fp_str).map_err(|e| StorageError::CorruptData(e.to_string()))?;
        let parent_session_id = parent_str
            .map(|s| SessionId::from_str(&s))
            .transpose()
            .map_err(|e| StorageError::CorruptData(e.to_string()))?;
        let model_classes: ModelClassConfig = classes_json
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(serde_json::from_str)
            .transpose()?
            .unwrap_or_default();
        let root_session_id = root_str
            .map(|s| SessionId::from_str(&s))
            .transpose()
            .map_err(|e| StorageError::CorruptData(e.to_string()))?;
        let crewmate_id = crewmate_str
            .map(|s| CrewmateId::from_str(&s))
            .transpose()
            .map_err(|e| StorageError::CorruptData(e.to_string()))?;
        let agent_class = agent_class_str
            .as_deref()
            .map(AgentClass::from_str)
            .transpose()
            .map_err(StorageError::CorruptData)?;
        let archived_at = archived_str
            .map(|s| s.parse::<Timestamp>())
            .transpose()
            .map_err(|e: jiff::Error| StorageError::CorruptData(e.to_string()))?;

        Ok(SessionSummary {
            id,
            created_at,
            updated_at,
            workspace: PathBuf::from(workspace_str),
            title,
            model,
            harness_fingerprint,
            parent_session_id,
            fork_seq: fork_seq.map(|v| v as u64),
            model_classes,
            root_session_id,
            crewmate_id,
            agent_class,
            intent_summary,
            archived_at,
            event_count: event_count as u64,
        })
    })();

    Ok(parsed)
}

/// Only fully unhashed legacy sessions can be baselined. A partly hashed
/// session may have lost integrity data, so stop without changing the store.
fn initialize_legacy_hashes(
    tx: &rusqlite::Transaction<'_>,
    legacy: bool,
) -> Result<(), StorageError> {
    let mut sessions = tx.prepare(
        "SELECT session_id,COUNT(*),COUNT(event_hash) FROM events
         GROUP BY session_id HAVING COUNT(*) != COUNT(event_hash)",
    )?;
    let mut rows = sessions.query([])?;
    let mut event =
        tx.prepare("SELECT payload_json,id,kind FROM events WHERE session_id=?1 AND seq=?2")?;
    let mut update = tx.prepare(
        "UPDATE events SET event_hash=?3 WHERE session_id=?1 AND seq=?2 AND event_hash IS NULL",
    )?;
    let mut migrated = false;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        if !legacy || row.get::<_, i64>(2)? != 0 {
            return Err(StorageError::CorruptData(format!(
                "missing integrity information for session {id}"
            )));
        }
        let count: i64 = row.get(1)?;
        let mut prev = String::from("genesis");
        for seq in 1..=count {
            let invalid = || StorageError::CorruptData(format!("invalid legacy event {id}@{seq}"));
            let (payload, event_id, kind): (String, String, String) = event
                .query_row(params![id, seq], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .optional()?
                .ok_or_else(invalid)?;
            let envelope: EventEnvelope = serde_json::from_str(&payload).map_err(|_| invalid())?;
            if envelope.session_id.to_string() != id
                || envelope.seq != seq as u64
                || envelope.id.to_string() != event_id
                || envelope.kind.kind_name() != kind
            {
                return Err(invalid());
            }
            prev = compute_event_hash(&id, seq as u64, &prev, &payload);
            if update.execute(params![id, seq, prev])? != 1 {
                return Err(invalid());
            }
        }
        migrated = true;
    }
    if migrated {
        tx.execute("INSERT OR REPLACE INTO schema_meta VALUES ('legacy_chain','rehashed_without_prior_attestation')",[])?;
    }
    Ok(())
}

pub(crate) fn compute_event_hash(
    session_id: &str,
    seq: u64,
    prev_hash: &str,
    payload_json: &str,
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"epicradle-event-chain-v1\0");
    hasher.update(session_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(&seq.to_le_bytes());
    hasher.update(prev_hash.as_bytes());
    hasher.update(b"\0");
    hasher.update(payload_json.as_bytes());
    hasher.finalize().to_hex().to_string()
}

fn sanitize_fts5_query(raw: &str) -> String {
    raw.split_whitespace()
        .filter(|t| !t.is_empty())
        .map(|tok| format!("\"{}\"", tok.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blake3_hash_chain_verifies_appends_forks_and_catches_tampering() {
        let mut store = EventStore::open_in_memory().unwrap();
        let fp = BlobHash::digest(b"chain-test");
        let sess = store
            .create_session(Path::new("/repo"), "Audit Chain", "mock", fp)
            .unwrap();
        let tid = epicradle_types::TurnId::new();
        store
            .append_event(
                &sess.id,
                Some(1),
                EventKind::TurnStarted {
                    turn_id: tid,
                    user_prompt: "check chain".into(),
                    images: Vec::new(),
                    refused: None,
                },
            )
            .unwrap();
        store
            .append_event(
                &sess.id,
                Some(2),
                EventKind::TurnCompleted {
                    turn_id: tid,
                    finish_reason: epicradle_types::FinishReason::Stop,
                },
            )
            .unwrap();

        assert!(store.verify_session_chain(&sess.id).unwrap());

        let forked = store.fork_session(&sess.id, 2).unwrap();
        assert!(store.verify_session_chain(&forked.id).unwrap());

        // Direct SQL tamper mutating payload_json must invalidate the hash chain.
        store
            .conn
            .execute(
                "UPDATE events SET payload_json = replace(payload_json, 'check chain', 'tampered') WHERE session_id = ?1 AND seq = 2",
                params![sess.id.to_string()],
            )
            .unwrap();
        assert!(!store.verify_session_chain(&sess.id).unwrap());
    }

    #[test]
    fn failed_initial_event_rolls_back_session() {
        let mut store = EventStore::open_in_memory().unwrap();
        store
            .conn
            .execute_batch(
                "CREATE TRIGGER fail_insert BEFORE INSERT ON events
            BEGIN SELECT RAISE(ABORT, 'test'); END;",
            )
            .unwrap();
        assert!(
            store
                .create_session(Path::new("/test"), "test", "mock", BlobHash::digest(b"x"))
                .is_err()
        );
        assert_eq!(
            store.list_sessions(1).unwrap(),
            Vec::<SessionSummary>::new()
        );
    }

    #[test]
    fn tool_requests_remain_unique_after_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("events.db");
        let mut store = EventStore::open(&db).unwrap();
        let session = store
            .create_session(dir.path(), "test", "mock", BlobHash::digest(b"x"))
            .unwrap();
        let request = EventKind::ToolCallRequested {
            turn_id: epicradle_types::TurnId::new(),
            call: epicradle_types::ToolCall::new(
                epicradle_types::ToolCallId::new(),
                "test",
                serde_json::json!({}),
            ),
        };
        store
            .append_event(&session.id, None, request.clone())
            .unwrap();
        drop(store);
        let mut store = EventStore::open(&db).unwrap();
        assert!(store.append_event(&session.id, None, request).is_err());
        assert!(store.verify_session_chain(&session.id).unwrap());
    }

    fn schema_six_fixture(path: &Path) -> (SessionId, SessionId) {
        let mut store = EventStore::open(path).unwrap();
        let mut create = || {
            store
                .create_session(
                    Path::new("/repo"),
                    "test",
                    "mock",
                    BlobHash::digest(b"fixture"),
                )
                .unwrap()
                .id
        };
        let legacy = create();
        let hashed = create();
        store
            .append_event(
                &legacy,
                Some(1),
                EventKind::ErrorOccurred {
                    message: "earlier event".into(),
                },
            )
            .unwrap();
        store
            .conn
            .execute_batch(
                "
            DROP TRIGGER event_head_insert;
            DROP TABLE event_heads;
            DELETE FROM schema_meta WHERE key='heads_initialized';
            UPDATE schema_meta SET value='6' WHERE key='schema_version';
        ",
            )
            .unwrap();
        store
            .conn
            .execute(
                "UPDATE events SET event_hash=NULL WHERE session_id=?1",
                [legacy.to_string()],
            )
            .unwrap();
        (legacy, hashed)
    }

    #[test]
    fn schema_six_backfills_only_unhashed_sessions_then_reopens_and_appends() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("legacy.db");
        let (legacy, hashed) = schema_six_fixture(&path);
        let hash = |conn: &Connection| {
            conn.query_row(
                "SELECT event_hash FROM events WHERE session_id=?1",
                [hashed.to_string()],
                |row| row.get::<_, String>(0),
            )
            .unwrap()
        };
        let original = hash(&Connection::open(&path).unwrap());
        {
            let store = EventStore::open(&path).unwrap();
            assert_eq!(hash(&store.conn), original);
            assert_eq!(store.load_events(&legacy, 1).unwrap().len(), 2);
            assert!(store.verify_session_chain(&hashed).unwrap());
            assert_eq!(
                store
                    .conn
                    .query_row(
                        "SELECT value FROM schema_meta WHERE key='legacy_chain'",
                        [],
                        |r| r.get::<_, String>(0)
                    )
                    .unwrap(),
                "rehashed_without_prior_attestation"
            );
        }
        let mut store = EventStore::open(&path).unwrap();
        store
            .append_event(
                &legacy,
                Some(2),
                EventKind::ErrorOccurred {
                    message: "new event".into(),
                },
            )
            .unwrap();
        assert!(store.verify_session_chain(&legacy).unwrap());
        assert_eq!(store.load_events(&legacy, 1).unwrap().len(), 3);
    }

    #[test]
    fn legacy_integrity_failures_roll_back_the_whole_upgrade() {
        for sql in [
            "UPDATE events SET event_hash='invalid' WHERE event_hash IS NOT NULL",
            "UPDATE events SET event_hash='partial' WHERE seq=2",
            "UPDATE events SET id='wrong' WHERE seq=2",
            "DELETE FROM events WHERE seq=1 AND event_hash IS NULL",
            "UPDATE schema_meta SET value='8' WHERE key='schema_version'",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("legacy.db");
            schema_six_fixture(&path);
            let conn = Connection::open(&path).unwrap();
            conn.execute(sql, []).unwrap();
            let missing = || {
                conn.query_row(
                    "SELECT COUNT(*) FROM events WHERE event_hash IS NULL",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap()
            };
            let before = missing();
            assert!(
                matches!(EventStore::open(&path), Err(StorageError::CorruptData(_))),
                "{sql}"
            );
            assert_eq!(missing(), before);
            assert!(!conn.table_exists(None, "event_heads").unwrap());
            assert_eq!(conn.query_row("SELECT COUNT(*) FROM schema_meta WHERE key IN ('legacy_chain','heads_initialized')",[],|row|row.get::<_,i64>(0)).unwrap(),0);
        }
    }

    #[test]
    fn recovery_rejects_a_missing_hash_or_tail() {
        for sql in [
            "UPDATE events SET event_hash=NULL WHERE seq=2",
            "DELETE FROM events WHERE seq=2",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let db = dir.path().join("audit.db");
            let mut store = EventStore::open(&db).unwrap();
            let sid = store
                .create_session(dir.path(), "test", "mock", BlobHash::digest(b"x"))
                .unwrap()
                .id;
            store
                .append_event(
                    &sid,
                    Some(1),
                    EventKind::ErrorOccurred {
                        message: "test".into(),
                    },
                )
                .unwrap();
            store.conn.execute(sql, []).unwrap();
            assert!(!store.verify_session_chain(&sid).unwrap());
            assert!(store.load_events(&sid, 1).is_err());
            drop(store);
            // Opening no longer hashes every session. The damage is still found when the
            // session is loaded or appended to, and by the full check.
            let mut store = EventStore::open(&db).unwrap();
            assert_eq!(store.verify_all_sessions().unwrap(), vec![sid]);
            assert!(store.load_events(&sid, 1).is_err());
            assert!(
                store
                    .append_event(
                        &sid,
                        None,
                        EventKind::ErrorOccurred {
                            message: "after damage".into()
                        }
                    )
                    .is_err()
            );
        }
    }

    fn error_event(message: &str) -> EventKind {
        EventKind::ErrorOccurred {
            message: message.into(),
        }
    }

    /// Rewrites one stored event as `payload` and repairs the chain so it still verifies.
    fn rewrite_event(store: &EventStore, sid: &SessionId, seq: u64, payload: &str, kind: &str) {
        let id = sid.to_string();
        let prev: String = if seq == 1 {
            "genesis".into()
        } else {
            store
                .conn
                .query_row(
                    "SELECT event_hash FROM events WHERE session_id=?1 AND seq=?2",
                    params![id, seq as i64 - 1],
                    |r| r.get(0),
                )
                .unwrap()
        };
        let hash = compute_event_hash(&id, seq, &prev, payload);
        store
            .conn
            .execute(
                "UPDATE events SET payload_json=?3, kind=?4, event_hash=?5 WHERE session_id=?1 AND seq=?2",
                params![id, seq as i64, payload, kind, hash],
            )
            .unwrap();
        store
            .conn
            .execute(
                "UPDATE event_heads SET hash=?2 WHERE session_id=?1 AND seq=?3",
                params![id, hash, seq as i64],
            )
            .unwrap();
    }

    #[test]
    fn unknown_event_kind_keeps_the_session_readable_and_survives_a_fork() {
        let mut store = EventStore::open_in_memory().unwrap();
        let sid = store
            .create_session(Path::new("/repo"), "t", "mock", BlobHash::digest(b"u"))
            .unwrap()
            .id;
        store
            .append_event(&sid, None, error_event("known"))
            .unwrap();
        store
            .append_event(&sid, None, error_event("placeholder"))
            .unwrap();
        let original: serde_json::Value = serde_json::from_str(
            &store
                .conn
                .query_row(
                    "SELECT payload_json FROM events WHERE session_id=?1 AND seq=3",
                    [sid.to_string()],
                    |r| r.get::<_, String>(0),
                )
                .unwrap(),
        )
        .unwrap();
        let mut future = original;
        future["kind"] = serde_json::json!({"type": "from_the_future", "detail": {"a": [1, 2]}});
        rewrite_event(&store, &sid, 3, &future.to_string(), "from_the_future");
        // A newer build also appended after it, so the unknown event is not the tail.
        store
            .append_event(&sid, None, error_event("after"))
            .unwrap();

        let events = store.load_events(&sid, 1).unwrap();
        assert_eq!(events.len(), 4);
        assert!(events[2].kind.is_unknown());
        assert!(!events[3].kind.is_unknown());
        assert!(store.verify_session_chain(&sid).unwrap());
        assert_eq!(
            store.verify_all_sessions().unwrap(),
            Vec::<SessionId>::new()
        );

        let fork = store.fork_session(&sid, 4).unwrap();
        let copied = store.load_events(&fork.id, 1).unwrap();
        let EventKind::Unknown(raw) = &copied[2].kind else {
            panic!("unknown event lost in fork");
        };
        assert_eq!(raw["type"], "from_the_future");
        assert_eq!(raw["detail"]["a"], serde_json::json!([1, 2]));
        let stored_kind: String = store
            .conn
            .query_row(
                "SELECT kind FROM events WHERE session_id=?1 AND seq=3",
                [fork.id.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stored_kind, "from_the_future");
        assert!(store.verify_session_chain(&fork.id).unwrap());
    }

    #[test]
    fn malformed_known_events_are_still_kept_not_dropped() {
        let mut store = EventStore::open_in_memory().unwrap();
        let sid = store
            .create_session(Path::new("/repo"), "t", "mock", BlobHash::digest(b"m"))
            .unwrap()
            .id;
        store.append_event(&sid, None, error_event("x")).unwrap();
        let mut value: serde_json::Value = serde_json::from_str(
            &store
                .conn
                .query_row(
                    "SELECT payload_json FROM events WHERE session_id=?1 AND seq=2",
                    [sid.to_string()],
                    |r| r.get::<_, String>(0),
                )
                .unwrap(),
        )
        .unwrap();
        value["kind"] = serde_json::json!({"type": "error_occurred", "unexpected": 1});
        rewrite_event(&store, &sid, 2, &value.to_string(), "error_occurred");
        let events = store.load_events(&sid, 1).unwrap();
        assert_eq!(events.len(), 2);
        assert!(events[1].kind.is_unknown());
    }

    #[test]
    fn open_skips_chain_verification_but_loads_and_the_full_check_find_damage() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("events.db");
        let mut store = EventStore::open(&db).unwrap();
        let sid = store
            .create_session(dir.path(), "t", "mock", BlobHash::digest(b"v"))
            .unwrap()
            .id;
        for n in 0..3 {
            store
                .append_event(&sid, None, error_event(&format!("e{n}")))
                .unwrap();
        }
        store
            .conn
            .execute(
                "UPDATE events SET payload_json=replace(payload_json,'e0','zz') WHERE session_id=?1 AND seq=2",
                [sid.to_string()],
            )
            .unwrap();
        drop(store);

        let store = EventStore::open(&db).unwrap();
        assert_eq!(store.verify_all_sessions().unwrap(), vec![sid]);
        assert!(store.load_events(&sid, 1).is_err());
        // Loading only the tail still refuses, because the prefix is verified first.
        assert!(store.load_events(&sid, 4).is_err());
    }

    #[test]
    fn tail_loads_verify_the_prefix_once_per_process() {
        let mut store = EventStore::open_in_memory().unwrap();
        let sid = store
            .create_session(Path::new("/r"), "t", "mock", BlobHash::digest(b"w"))
            .unwrap()
            .id;
        for n in 0..4 {
            store
                .append_event(&sid, None, error_event(&format!("e{n}")))
                .unwrap();
        }
        assert_eq!(store.load_events(&sid, 4).unwrap().len(), 2);
        assert_eq!(store.verified.borrow().get(&sid).map(|v| v.0), Some(3));
        assert_eq!(store.load_events(&sid, 1).unwrap().len(), 5);
        assert_eq!(store.verified.borrow().get(&sid).map(|v| v.0), Some(5));
    }

    #[test]
    fn forks_do_not_duplicate_search_hits() {
        let mut store = EventStore::open_in_memory().unwrap();
        let sid = store
            .create_session(Path::new("/r"), "t", "mock", BlobHash::digest(b"f"))
            .unwrap()
            .id;
        store
            .append_event(&sid, None, error_event("needlephrase"))
            .unwrap();
        assert_eq!(store.search_sessions("needlephrase", 10).unwrap().len(), 1);
        let fork = store.fork_session(&sid, 2).unwrap();
        assert_eq!(store.search_sessions("needlephrase", 10).unwrap().len(), 1);
        assert_eq!(store.load_events(&fork.id, 1).unwrap().len(), 3);
        assert!(store.fork_session(&sid, 99).is_err());
        assert_eq!(
            store.list_sessions(10).unwrap().len(),
            2,
            "a failed fork must roll back"
        );
    }
}
