//! Persistent Global Bot workspace stores: Living Canvases (`~/.epicradle/canvases.json`),
//! cross-project Global Bot Schedules & Event Automations (`~/.epicradle/schedules.json` +
//! `0600` `schedule_secrets.json`), and per-Bot Personal Agendas & Playbooks
//! (`~/.epicradle/bot_workspace.json`).

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::Write as _;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Maximum historical HTML revisions retained per Living Canvas.
pub const MAX_CANVAS_REVISIONS: usize = 20;

/// Maximum recent run entries retained per Global Bot schedule.
pub const MAX_SCHEDULE_RUN_HISTORY: usize = 20;

fn default_true() -> bool {
    true
}

fn default_canvas_version() -> u32 {
    1
}

fn default_canvas_data() -> Value {
    Value::Object(serde_json::Map::new())
}

fn default_schedule_attention() -> String {
    "digest".to_owned()
}

/// One historical immutable revision of a [`CanvasRecord`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanvasRevision {
    /// Monotonic 1-based revision number.
    pub version: u32,
    /// Full HTML body stored for this revision.
    pub html: String,
    /// Concise note describing what changed in this revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Bot slug or `"operator"` that authored this revision.
    pub updated_by: String,
    /// Timestamp when this revision was committed.
    pub created_at: Timestamp,
}

/// Interactive, CSP-sandboxed Living Canvas authored and updated by Global Bots.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanvasRecord {
    /// Stable lowercase slug identifier (e.g., `"exec-command-center"`).
    pub slug: String,
    /// Human-readable canvas title.
    pub title: String,
    /// Optional short description of what this canvas visualizes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Primary owning Global Bot slug (or `"lead"`).
    pub owner_bot: String,
    /// Peer Bot slugs allowed to co-edit this canvas and push structured data.
    #[serde(default)]
    pub collaborators: Vec<String>,
    /// Whether this canvas is pinned to the top-level Living Canvases launcher.
    #[serde(default)]
    pub pinned: bool,
    /// Current sanitized/sandboxed HTML + inline `<script>` / `<style>` source.
    #[serde(default)]
    pub html: String,
    /// Bot-owned structured JSON payload exposed to the canvas via `window.epicradle.data`.
    #[serde(default = "default_canvas_data")]
    pub data: Value,
    /// Current 1-based revision number.
    #[serde(default = "default_canvas_version")]
    pub version: u32,
    /// Bounded revision history (up to [`MAX_CANVAS_REVISIONS`]) enabling instant rollback.
    #[serde(default)]
    pub revisions: Vec<CanvasRevision>,
    /// Creation timestamp.
    pub created_at: Timestamp,
    /// Last modification timestamp.
    pub updated_at: Timestamp,
}

impl CanvasRecord {
    /// Records the current `html` as a new revision (keeping at most [`MAX_CANVAS_REVISIONS`]).
    pub fn push_revision(&mut self, summary: Option<String>, updated_by: impl Into<String>) {
        let rev = CanvasRevision {
            version: self.version,
            html: self.html.clone(),
            summary,
            updated_by: updated_by.into(),
            created_at: self.updated_at,
        };
        self.revisions.push(rev);
        if self.revisions.len() > MAX_CANVAS_REVISIONS {
            let excess = self.revisions.len() - MAX_CANVAS_REVISIONS;
            self.revisions.drain(0..excess);
        }
    }

    /// Restores HTML from `target_version`, bumps `version`, and appends a rollback revision.
    pub fn rollback(&mut self, target_version: u32, by: &str) -> Result<u32, String> {
        let Some(found) = self
            .revisions
            .iter()
            .find(|r| r.version == target_version)
            .cloned()
        else {
            return Err(format!(
                "canvas `{}` does not have revision v{target_version} in retained history",
                self.slug
            ));
        };
        self.html = found.html;
        self.version = self.version.saturating_add(1);
        self.updated_at = Timestamp::now();
        self.push_revision(Some(format!("Rollback to v{target_version}")), by);
        Ok(self.version)
    }
}

/// Persistent cross-project Living Canvases store (`~/.epicradle/canvases.json`).
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanvasStore {
    /// Saved Living Canvases across all Global Bots.
    #[serde(default)]
    pub canvases: Vec<CanvasRecord>,
}

impl CanvasStore {
    /// Returns the canvases store file path inside `data_dir` (`<data_dir>/canvases.json`).
    #[must_use]
    pub fn path(data_dir: &Path) -> PathBuf {
        data_dir.join("canvases.json")
    }

    /// Loads [`CanvasStore`] from `path`, returning empty defaults if absent.
    pub fn load_file(path: &Path) -> Result<Self, String> {
        load_json_or_default(path, "canvases")
    }

    /// Atomically persists [`CanvasStore`] to `path` via temp file + rename.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        save_json_atomic(path, self, "canvases")
    }
}

/// Trigger configuration for a cross-project [`BotScheduleRecord`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BotScheduleTrigger {
    /// 5-field POSIX cron expression evaluated in an IANA timezone.
    Cron {
        /// Cron expression (or `@hourly`, `@daily`, `@weekly`, `@every_5m`).
        expr: String,
        /// IANA timezone (e.g., `"UTC"`, `"America/New_York"`).
        timezone: String,
    },
    /// Fixed interval in seconds (`>= 30`).
    Interval {
        /// Polling interval in seconds.
        interval_secs: u64,
    },
    /// Reactive swarm lifecycle trigger (`epic_completed`, `task_failed`, `review_waiting`, `project_opened`).
    SwarmEvent {
        /// Canonical event kind.
        event: String,
    },
    /// Inbound authenticated HTTP webhook (`has_secret` mirrors whether an HMAC secret is stored).
    Webhook {
        /// Human-readable webhook source label (e.g., `"github"`, `"ci"`, `"custom"`).
        source: String,
        /// Whether an HMAC-SHA256 verification secret is configured in `schedule_secrets.json`.
        #[serde(default)]
        has_secret: bool,
        /// Whether unsigned requests are explicitly allowed. Without a secret and without
        /// this flag, every inbound request is rejected.
        #[serde(default)]
        allow_unsigned: bool,
    },
}

impl BotScheduleTrigger {
    /// Concise single-line label summarizing this trigger.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Cron { expr, timezone } => format!("cron({expr} @ {timezone})"),
            Self::Interval { interval_secs } => format!("every({interval_secs}s)"),
            Self::SwarmEvent { event } => format!("event({event})"),
            Self::Webhook {
                source,
                has_secret,
                allow_unsigned,
            } => {
                if *has_secret {
                    format!("webhook({source}, hmac)")
                } else if *allow_unsigned {
                    format!("webhook({source}, unsigned)")
                } else {
                    format!("webhook({source})")
                }
            }
        }
    }
}

/// Single execution or zero-token skip entry in a [`BotScheduleRecord`]'s run history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotScheduleRun {
    /// Unique run ULID.
    pub id: String,
    /// Source that initiated this tick (`"timer"`, `"manual"`, `"event"`, `"webhook"`).
    pub triggered_by: String,
    /// Outcome (`"fired"`, `"skipped_zero_token"`, `"error"`).
    pub outcome: String,
    /// Concise summary of output or skip reason.
    pub summary: String,
    /// `true` when Tier-1 deterministic predicate skipped waking the LLM.
    #[serde(default)]
    pub skipped_zero_token: bool,
    /// UTC timestamp when the run completed.
    pub timestamp: Timestamp,
}

/// Persistent cross-project Global Bot schedule or reactive automation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotScheduleRecord {
    /// Unique schedule ULID.
    pub id: String,
    /// Stable lowercase slug unique per Bot (or globally).
    pub slug: String,
    /// Owning Global Bot slug (`"lead"`, `"cto"`, `"cmo"`, etc.).
    pub bot_slug: String,
    /// Human-readable automation title.
    pub title: String,
    /// Trigger definition (`Cron`, `Interval`, `SwarmEvent`, or `Webhook`).
    pub trigger: BotScheduleTrigger,
    /// Prompt handed to the Bot when fired (`{{delta}}`, `{{payload}}`, `{{timestamp}}`, `{{bot}}`).
    pub prompt_template: String,
    /// Optional project hint (ID, name, or path) used as CWD for `predicate_command`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_hint: Option<String>,
    /// Optional Tier-1 zero-token shell check (`exit 10` or unchanged stdout BLAKE3 hash skips LLM).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub predicate_command: Option<String>,
    /// Signal routing level (`"silent"`, `"digest"`, `"notify"`).
    #[serde(default = "default_schedule_attention")]
    pub attention: String,
    /// Whether this schedule is enabled.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Last stdout BLAKE3 hex digest captured from `predicate_command`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_state_hash: Option<String>,
    /// Timestamp of the last run or predicate check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<Timestamp>,
    /// Next scheduled fire timestamp (for `Cron` / `Interval`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run_at: Option<Timestamp>,
    /// Count of consecutive failed ticks (used for bounded backoff).
    #[serde(default)]
    pub consecutive_failures: u32,
    /// Bounded recent execution log (up to [`MAX_SCHEDULE_RUN_HISTORY`]).
    #[serde(default)]
    pub run_history: Vec<BotScheduleRun>,
    /// Creation timestamp.
    pub created_at: Timestamp,
    /// Last modification timestamp.
    pub updated_at: Timestamp,
}

impl BotScheduleRecord {
    /// Appends a run entry while capping history at [`MAX_SCHEDULE_RUN_HISTORY`].
    pub fn record_run(&mut self, run: BotScheduleRun) {
        self.last_run_at = Some(run.timestamp);
        self.updated_at = run.timestamp;
        self.run_history.push(run);
        if self.run_history.len() > MAX_SCHEDULE_RUN_HISTORY {
            let excess = self.run_history.len() - MAX_SCHEDULE_RUN_HISTORY;
            self.run_history.drain(0..excess);
        }
    }
}

/// Persistent Global Bot schedules store (`~/.epicradle/schedules.json`).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotScheduleStore {
    /// Registered Global Bot schedules across all domains.
    #[serde(default)]
    pub schedules: Vec<BotScheduleRecord>,
}

impl BotScheduleStore {
    /// Returns the schedules store file path inside `data_dir` (`<data_dir>/schedules.json`).
    #[must_use]
    pub fn path(data_dir: &Path) -> PathBuf {
        data_dir.join("schedules.json")
    }

    /// Loads [`BotScheduleStore`] from `path`, returning empty defaults if absent.
    pub fn load_file(path: &Path) -> Result<Self, String> {
        load_json_or_default(path, "bot schedules")
    }

    /// Atomically persists [`BotScheduleStore`] to `path` via temp file + rename.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        save_json_atomic(path, self, "bot schedules")
    }
}

/// Locally stored webhook HMAC-SHA256 secrets in `~/.epicradle/schedule_secrets.json`
/// (`0600` on Unix; redacted in `Debug` output).
#[derive(Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotScheduleSecrets {
    /// Map from `schedule_id` to raw HMAC verification secret.
    #[serde(default)]
    pub secrets: BTreeMap<String, String>,
}

impl fmt::Debug for BotScheduleSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ids: Vec<&str> = self.secrets.keys().map(String::as_str).collect();
        f.debug_struct("BotScheduleSecrets")
            .field("configured_schedule_ids", &ids)
            .finish()
    }
}

impl BotScheduleSecrets {
    /// Returns the restricted secrets file path inside `data_dir` (`<data_dir>/schedule_secrets.json`).
    #[must_use]
    pub fn path(data_dir: &Path) -> PathBuf {
        data_dir.join("schedule_secrets.json")
    }

    /// Loads stored schedule HMAC secrets from `path`, returning empty defaults if absent.
    pub fn load_file(path: &Path) -> Result<Self, String> {
        let mut loaded: Self = load_json_or_default(path, "schedule secrets")?;
        loaded.normalize();
        Ok(loaded)
    }

    /// Trims whitespace and drops empty secrets.
    pub fn normalize(&mut self) {
        let existing = std::mem::take(&mut self.secrets);
        for (k, v) in existing {
            let trimmed_k = k.trim().to_owned();
            let trimmed_v = v.trim().to_owned();
            if !trimmed_k.is_empty() && !trimmed_v.is_empty() {
                self.secrets.insert(trimmed_k, trimmed_v);
            }
        }
    }

    /// Returns stored secret for `schedule_id`, if non-empty.
    #[must_use]
    pub fn get(&self, schedule_id: &str) -> Option<&str> {
        self.secrets
            .get(schedule_id.trim())
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Sets or clears (`None`/empty) the HMAC secret for `schedule_id`.
    pub fn set(&mut self, schedule_id: &str, secret: Option<String>) {
        let id = schedule_id.trim().to_owned();
        if id.is_empty() {
            return;
        }
        match secret
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
        {
            Some(val) => {
                self.secrets.insert(id, val);
            }
            None => {
                self.secrets.remove(&id);
            }
        }
    }

    /// Returns `true` when `schedule_id` has a stored non-empty HMAC secret.
    #[must_use]
    pub fn has(&self, schedule_id: &str) -> bool {
        self.get(schedule_id).is_some()
    }

    /// Atomically writes schedule secrets JSON with `0600` owner-only permissions on Unix.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)
                .map_err(|e| format!("create schedule secrets dir {}: {e}", parent.display()))?;
        }
        let mut normalized = self.clone();
        normalized.normalize();
        let body = serde_json::to_vec_pretty(&normalized)
            .map_err(|e| format!("serialize schedule secrets: {e}"))?;

        let tmp = path.with_file_name(format!(".schedule_secrets.{}.tmp", ulid::Ulid::generate()));
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        opts.mode(0o600);

        let mut file = opts
            .open(&tmp)
            .map_err(|e| format!("open temp schedule secrets {}: {e}", tmp.display()))?;
        if let Err(err) = file.write_all(&body).and_then(|()| file.sync_all()) {
            let _ = fs::remove_file(&tmp);
            return Err(format!("write schedule secrets {}: {err}", tmp.display()));
        }
        drop(file);

        #[cfg(unix)]
        if let Err(err) = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600)) {
            let _ = fs::remove_file(&tmp);
            return Err(format!("chmod schedule secrets {}: {err}", tmp.display()));
        }

        if let Err(err) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(format!("rename schedule secrets {}: {err}", path.display()));
        }
        Ok(())
    }
}

/// Priority level of a personal [`BotTodoItem`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotTodoPriority {
    /// Low-urgency backlog item.
    Low,
    /// Standard priority.
    #[default]
    Normal,
    /// Elevated priority surfaced near top of agenda.
    High,
    /// Immediate attention item.
    Urgent,
}

impl BotTodoPriority {
    /// Canonical lowercase label matching serialization.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Normal => "normal",
            Self::High => "high",
            Self::Urgent => "urgent",
        }
    }
}

/// Recurrence cadence for a [`BotTodoItem`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotTodoRecurrence {
    /// One-off checklist item.
    #[default]
    None,
    /// Recurring daily checklist item.
    Daily,
    /// Recurring weekly checklist item.
    Weekly,
}

impl BotTodoRecurrence {
    /// Canonical lowercase label matching serialization.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Daily => "daily",
            Self::Weekly => "weekly",
        }
    }
}

/// Lightweight personal checklist / agenda item scoped to one Global Bot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotTodoItem {
    /// Unique todo ULID.
    pub id: String,
    /// Owning Global Bot slug.
    pub bot_slug: String,
    /// Short actionable headline.
    pub title: String,
    /// Optional detailed notes or context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// Completion toggle.
    #[serde(default)]
    pub done: bool,
    /// Priority tier (`low`, `normal`, `high`, `urgent`).
    #[serde(default)]
    pub priority: BotTodoPriority,
    /// Optional human-readable target due timestamp/date (e.g., `"2026-12-10"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_at: Option<String>,
    /// Optional recurrence cadence (`none`, `daily`, `weekly`).
    #[serde(default)]
    pub recurrence: BotTodoRecurrence,
    /// Linked [`crate::BoardTask::id`] if promoted onto the Swarm Kanban DAG Board.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_board_task_id: Option<String>,
    /// Creation timestamp.
    pub created_at: Timestamp,
    /// Last modification timestamp.
    pub updated_at: Timestamp,
}

/// Persistent per-Bot personal agendas & standing playbooks (`~/.epicradle/bot_workspace.json`).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotWorkspaceStore {
    /// Personal checklist items owned by Global Bots.
    #[serde(default)]
    pub todos: Vec<BotTodoItem>,
    /// Per-Bot standing playbook / operating SOP markdown keyed by Bot slug.
    #[serde(default)]
    pub playbooks: BTreeMap<String, String>,
}

impl BotWorkspaceStore {
    /// Returns the Bot workspace file path inside `data_dir` (`<data_dir>/bot_workspace.json`).
    #[must_use]
    pub fn path(data_dir: &Path) -> PathBuf {
        data_dir.join("bot_workspace.json")
    }

    /// Loads [`BotWorkspaceStore`] from `path`, returning empty defaults if absent.
    pub fn load_file(path: &Path) -> Result<Self, String> {
        load_json_or_default(path, "bot workspace")
    }

    /// Atomically persists [`BotWorkspaceStore`] to `path` via temp file + rename.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        save_json_atomic(path, self, "bot workspace")
    }

    /// Resets completed `Daily` / `Weekly` recurring agenda items once their next period begins.
    /// Returns the number of items reset to `done = false`.
    pub fn reset_due_recurring_todos(&mut self, now: Timestamp) -> usize {
        const DAY_SECS: i64 = 86_400;
        let mut count = 0_usize;
        let now_sec = now.as_second();
        for t in &mut self.todos {
            if !t.done {
                continue;
            }
            let due = match t.recurrence {
                BotTodoRecurrence::Daily => {
                    now_sec.div_euclid(DAY_SECS) > t.updated_at.as_second().div_euclid(DAY_SECS)
                }
                BotTodoRecurrence::Weekly => {
                    now_sec.saturating_sub(t.updated_at.as_second()) >= 7 * DAY_SECS
                }
                BotTodoRecurrence::None => false,
            };
            if due {
                t.done = false;
                t.linked_board_task_id = None;
                t.updated_at = now;
                count += 1;
            }
        }
        count
    }
}

/// Epistemic provenance tier for cross-project [`SwarmKnowledgeEntry`] records.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwarmKnowledgeTier {
    /// Unverified working hypothesis (only tier permitted for tainted sessions).
    #[default]
    Hypothesis,
    /// Verified architectural or domain fact confirmed across projects.
    Verified,
    /// Standing architectural or operational directive injected across Bots and Workers.
    Directive,
}

impl SwarmKnowledgeTier {
    /// Canonical lowercase label matching serialization.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hypothesis => "hypothesis",
            Self::Verified => "verified",
            Self::Directive => "directive",
        }
    }
}

/// Cross-project shared knowledge item stored in `~/.epicradle/knowledge.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmKnowledgeEntry {
    /// Unique knowledge entry ULID.
    pub id: String,
    /// Short lookup key (e.g., `"auth-jwt-issuer"`, `"release-gate"`).
    pub key: String,
    /// Concise architectural fact, convention, or directive.
    pub content: String,
    /// Provenance confidence tier (`hypothesis`, `verified`, `directive`).
    #[serde(default)]
    pub tier: SwarmKnowledgeTier,
    /// Author Global Bot slug or `"operator"`.
    pub author_bot: String,
    /// Optional project ID/name scope (`None` = applies globally across all open projects).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_scope: Option<String>,
    /// Optional search tags.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Whether this entry originated from a tainted session/tool flow.
    #[serde(default)]
    pub tainted: bool,
    /// Creation timestamp.
    pub created_at: Timestamp,
    /// Last modification timestamp.
    pub updated_at: Timestamp,
}

/// Persistent cross-project Swarm Knowledge store (`~/.epicradle/knowledge.json`).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmKnowledgeStore {
    /// Registered shared knowledge items ordered by insertion/update.
    #[serde(default)]
    pub entries: Vec<SwarmKnowledgeEntry>,
}

impl SwarmKnowledgeStore {
    /// Returns the Swarm Knowledge store file path inside `data_dir` (`<data_dir>/knowledge.json`).
    #[must_use]
    pub fn path(data_dir: &Path) -> PathBuf {
        data_dir.join("knowledge.json")
    }

    /// Loads [`SwarmKnowledgeStore`] from `path`, returning empty defaults if absent.
    pub fn load_file(path: &Path) -> Result<Self, String> {
        load_json_or_default(path, "swarm knowledge")
    }

    /// Atomically persists [`SwarmKnowledgeStore`] to `path` via temp file + rename.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        save_json_atomic(path, self, "swarm knowledge")
    }
}

fn load_json_or_default<T>(path: &Path, label: &str) -> Result<T, String>
where
    T: Default + for<'de> Deserialize<'de>,
{
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|e| format!("parse {label} {}: {e}", path.display())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(err) => Err(format!("read {label} {}: {err}", path.display())),
    }
}

fn save_json_atomic<T: Serialize>(path: &Path, value: &T, label: &str) -> Result<(), String> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|e| format!("create {label} dir {}: {e}", parent.display()))?;
    }
    let body = serde_json::to_vec_pretty(value).map_err(|e| format!("serialize {label}: {e}"))?;
    let stem = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("store.json");
    let tmp = path.with_file_name(format!(".{stem}.{}.tmp", ulid::Ulid::generate()));
    let mut file = fs::File::create(&tmp)
        .map_err(|e| format!("create temp {label} {}: {e}", tmp.display()))?;
    if let Err(err) = file.write_all(&body).and_then(|()| file.sync_all()) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("write {label} {}: {err}", tmp.display()));
    }
    drop(file);
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("rename {label} {}: {err}", path.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn canvas_revisions_cap_and_rollback_preserve_history() {
        let dir =
            std::env::temp_dir().join(format!("epicradle-canvas-test-{}", ulid::Ulid::generate()));
        let path = CanvasStore::path(&dir);

        let now = Timestamp::now();
        let mut canvas = CanvasRecord {
            slug: "exec-dashboard".into(),
            title: "Executive Dashboard".into(),
            description: Some("Live release KPIs".into()),
            owner_bot: "cto".into(),
            collaborators: vec!["cmo".into(), "lead".into()],
            pinned: true,
            html: "<div>v1</div>".into(),
            data: json!({"ok": true}),
            version: 1,
            revisions: Vec::new(),
            created_at: now,
            updated_at: now,
        };
        canvas.push_revision(Some("initial".into()), "cto");

        for v in 2..=25_u32 {
            canvas.html = format!("<div>v{v}</div>");
            canvas.version = v;
            canvas.updated_at = Timestamp::now();
            canvas.push_revision(Some(format!("update {v}")), "cto");
        }
        assert_eq!(canvas.revisions.len(), MAX_CANVAS_REVISIONS);
        assert_eq!(canvas.revisions.first().map(|r| r.version), Some(6));
        assert_eq!(canvas.revisions.last().map(|r| r.version), Some(25));

        let next_v = canvas.rollback(10, "lead").expect("rollback to v10");
        assert_eq!(next_v, 26);
        assert_eq!(canvas.html, "<div>v10</div>");
        assert_eq!(canvas.revisions.last().map(|r| r.version), Some(26));

        let store = CanvasStore {
            canvases: vec![canvas],
        };
        store.save(&path).expect("save canvases");
        let loaded = CanvasStore::load_file(&path).expect("load canvases");
        assert_eq!(loaded, store);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn schedule_store_and_restricted_secrets_round_trip() {
        let dir =
            std::env::temp_dir().join(format!("epicradle-sched-test-{}", ulid::Ulid::generate()));
        let sched_path = BotScheduleStore::path(&dir);
        let sec_path = BotScheduleSecrets::path(&dir);
        let now = Timestamp::now();

        let mut rec = BotScheduleRecord {
            id: ulid::Ulid::generate().to_string(),
            slug: "nightly-audit".into(),
            bot_slug: "cto".into(),
            title: "Nightly Repo Health".into(),
            trigger: BotScheduleTrigger::Webhook {
                source: "github".into(),
                has_secret: true,
                allow_unsigned: false,
            },
            prompt_template: "Review delta: {{delta}}".into(),
            project_hint: None,
            predicate_command: Some("git rev-parse HEAD".into()),
            attention: "digest".into(),
            enabled: true,
            last_state_hash: None,
            last_run_at: None,
            next_run_at: None,
            consecutive_failures: 0,
            run_history: Vec::new(),
            created_at: now,
            updated_at: now,
        };
        for idx in 0..25_usize {
            rec.record_run(BotScheduleRun {
                id: format!("run-{idx}"),
                triggered_by: "timer".into(),
                outcome: "skipped_zero_token".into(),
                summary: "unchanged".into(),
                skipped_zero_token: true,
                timestamp: Timestamp::now(),
            });
        }
        assert_eq!(rec.run_history.len(), MAX_SCHEDULE_RUN_HISTORY);

        let store = BotScheduleStore {
            schedules: vec![rec.clone()],
        };
        store.save(&sched_path).expect("save schedules");
        let loaded_scheds = BotScheduleStore::load_file(&sched_path).expect("load schedules");
        assert_eq!(loaded_scheds, store);

        let mut secrets = BotScheduleSecrets::default();
        secrets.set(&rec.id, Some("super-secret-hmac-key".into()));
        let dbg = format!("{secrets:?}");
        assert!(dbg.contains(&rec.id));
        assert!(!dbg.contains("super-secret-hmac-key"));
        secrets.save(&sec_path).expect("save secrets");
        let loaded_secrets = BotScheduleSecrets::load_file(&sec_path).expect("load secrets");
        assert_eq!(loaded_secrets.get(&rec.id), Some("super-secret-hmac-key"));

        #[cfg(unix)]
        {
            let mode = fs::metadata(&sec_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bot_workspace_todos_and_playbooks_persist_atomically() {
        let dir =
            std::env::temp_dir().join(format!("epicradle-ws-test-{}", ulid::Ulid::generate()));
        let path = BotWorkspaceStore::path(&dir);
        let now = Timestamp::now();

        let mut store = BotWorkspaceStore::default();
        store.todos.push(BotTodoItem {
            id: ulid::Ulid::generate().to_string(),
            bot_slug: "cmo".into(),
            title: "Audit pricing tier copy".into(),
            notes: Some("Cross-check with Q4 launch checklist".into()),
            done: false,
            priority: BotTodoPriority::High,
            due_at: Some("2026-12-10".into()),
            recurrence: BotTodoRecurrence::Weekly,
            linked_board_task_id: None,
            created_at: now,
            updated_at: now,
        });
        store.playbooks.insert(
            "cto".into(),
            "Require TDD and clean clippy before Done.".into(),
        );

        store.save(&path).expect("save workspace store");
        let loaded = BotWorkspaceStore::load_file(&path).expect("load workspace store");
        assert_eq!(loaded, store);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recurring_todos_reset_by_cadence() {
        let base = Timestamp::from_second(1_700_000_000).expect("valid ts");
        let mut store = BotWorkspaceStore::default();
        store.todos.push(BotTodoItem {
            id: "td-daily".into(),
            bot_slug: "lead".into(),
            title: "Daily triage".into(),
            notes: None,
            done: true,
            priority: BotTodoPriority::Normal,
            due_at: None,
            recurrence: BotTodoRecurrence::Daily,
            linked_board_task_id: Some("task-123".into()),
            created_at: base,
            updated_at: base,
        });
        store.todos.push(BotTodoItem {
            id: "td-weekly".into(),
            bot_slug: "cto".into(),
            title: "Weekly dependency audit".into(),
            notes: None,
            done: true,
            priority: BotTodoPriority::High,
            due_at: None,
            recurrence: BotTodoRecurrence::Weekly,
            linked_board_task_id: None,
            created_at: base,
            updated_at: base,
        });
        store.todos.push(BotTodoItem {
            id: "td-once".into(),
            bot_slug: "lead".into(),
            title: "One-off setup".into(),
            notes: None,
            done: true,
            priority: BotTodoPriority::Low,
            due_at: None,
            recurrence: BotTodoRecurrence::None,
            linked_board_task_id: None,
            created_at: base,
            updated_at: base,
        });

        let plus_two_days = Timestamp::from_second(base.as_second() + 2 * 86_400).expect("ts +2d");
        let reset_2d = store.reset_due_recurring_todos(plus_two_days);
        assert_eq!(reset_2d, 1);
        assert!(!store.todos[0].done);
        assert_eq!(store.todos[0].linked_board_task_id, None);
        assert!(store.todos[1].done);
        assert!(store.todos[2].done);

        let plus_eight_days =
            Timestamp::from_second(base.as_second() + 8 * 86_400).expect("ts +8d");
        let reset_8d = store.reset_due_recurring_todos(plus_eight_days);
        assert_eq!(reset_8d, 1);
        assert!(!store.todos[1].done);
        assert!(store.todos[2].done);
    }
}
