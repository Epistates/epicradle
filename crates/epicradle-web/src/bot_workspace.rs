//! Living Canvases, Global Bot Schedules & Event Automations, and per-Bot Personal Agendas
//! & Playbooks managed by [`BotManager`].

use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use epicradle_policy::analyze_shell_command;
use epicradle_runtime::{CronExpr, CrossProjectCoordinator as _, backoff_seconds};
use epicradle_sandbox::{EgressPolicy, SandboxMode, run_sandboxed_shell};
use epicradle_types::{
    BotScheduleRecord, BotScheduleRun, BotScheduleTrigger, BotTodoItem, BotTodoPriority,
    BotTodoRecurrence, CanvasRecord, MAX_CANVAS_REVISIONS, SwarmKnowledgeEntry,
    SwarmKnowledgeStore, SwarmKnowledgeTier, validate_slug,
};
use jiff::Timestamp;
use serde_json::{Value, json};

use crate::bots::BotManager;
use crate::projects::WebBroadcastEvent;
use crate::webhook::verify_signed_webhook;
use epicradle_types::sync::lock;

const MAX_CANVAS_HTML_BYTES: usize = 512 * 1024;
const MAX_CANVAS_DATA_BYTES: usize = 256 * 1024;
const MAX_PLAYBOOK_BYTES: usize = 16 * 1024;
const MAX_PREDICATE_BYTES: usize = 512;
const SCHEDULE_POLL_SECS: u64 = 15;
const SWARM_EVENT_COOLDOWN_SECS: i64 = 30;
const MAX_PREDICATE_DELTA_CHARS: usize = 3000;

/// Validates a Tier-1 zero-token `predicate_command` so scheduled checks remain read-only probes.
pub(crate) fn validate_predicate_command(cmd: &str) -> Result<(), String> {
    if cmd.len() > MAX_PREDICATE_BYTES {
        return Err(format!(
            "Tier-1 predicate_command exceeds {MAX_PREDICATE_BYTES} bytes"
        ));
    }
    if cmd.contains('\0') {
        return Err("Tier-1 predicate_command cannot contain NUL bytes".to_owned());
    }
    let report = analyze_shell_command(cmd);
    let mut blocked = Vec::new();
    if report.has_network_tool {
        blocked.push("network tool");
    }
    if report.has_destructive_tool {
        blocked.push("destructive/privileged binary");
    }
    if report.has_dynamic_eval {
        blocked.push("dynamic inline code evaluation");
    }
    if report.has_subshell {
        blocked.push("subshell/command substitution");
    }
    if report.has_redirection {
        blocked.push("output redirection");
    }
    if blocked.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "unsafe Tier-1 predicate_command blocked ({}); keep predicates to read-only local status probes",
            blocked.join(", ")
        ))
    }
}

fn resolve_schedule_index(
    schedules: &[BotScheduleRecord],
    caller: &str,
    id_or_slug: &str,
) -> Option<usize> {
    if let Some(pos) = schedules.iter().position(|s| s.id == id_or_slug) {
        return Some(pos);
    }
    if let Some(pos) = schedules
        .iter()
        .position(|s| s.bot_slug == caller && s.slug == id_or_slug)
    {
        return Some(pos);
    }
    if caller == "operator" || caller == "lead" {
        return schedules.iter().position(|s| s.slug == id_or_slug);
    }
    None
}

fn map_tool_err((status, msg): (u16, String)) -> epicradle_runtime::RuntimeError {
    if status == 403 {
        epicradle_runtime::RuntimeError::PolicyDenied(msg)
    } else if status == 400 || status == 404 || status == 409 {
        epicradle_runtime::RuntimeError::InvalidInput(msg)
    } else {
        epicradle_runtime::RuntimeError::Tool(msg)
    }
}

fn parse_knowledge_tier(raw: Option<&str>) -> SwarmKnowledgeTier {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("verified" | "verified_fact") => SwarmKnowledgeTier::Verified,
        Some("directive" | "policy_directive") => SwarmKnowledgeTier::Directive,
        _ => SwarmKnowledgeTier::Hypothesis,
    }
}

/// Computes the next fire [`Timestamp`] after `after` for `Cron` / `Interval` triggers.
pub(crate) fn compute_schedule_next_run_at(
    trigger: &BotScheduleTrigger,
    after: Timestamp,
) -> Result<Option<Timestamp>, String> {
    match trigger {
        BotScheduleTrigger::Cron { expr, timezone } => {
            let parsed = CronExpr::parse(expr)?;
            parsed.next_after(after, timezone).map(Some)
        }
        BotScheduleTrigger::Interval { interval_secs } => {
            let secs = i64::try_from((*interval_secs).max(30)).unwrap_or(30);
            let next_sec = after.as_second().saturating_add(secs);
            Timestamp::from_second(next_sec)
                .map(Some)
                .map_err(|e| format!("interval timestamp overflow: {e}"))
        }
        BotScheduleTrigger::SwarmEvent { .. } | BotScheduleTrigger::Webhook { .. } => Ok(None),
    }
}

fn validate_trigger(
    trigger: &BotScheduleTrigger,
    now: Timestamp,
) -> Result<Option<Timestamp>, String> {
    match trigger {
        BotScheduleTrigger::Interval { interval_secs } if *interval_secs < 30 => {
            return Err("interval_secs must be at least 30 seconds".to_owned());
        }
        BotScheduleTrigger::SwarmEvent { event } => {
            if !matches!(
                event.as_str(),
                "epic_completed" | "task_failed" | "review_waiting" | "project_opened"
            ) {
                return Err(format!(
                    "unsupported swarm_event `{event}` (expected epic_completed, task_failed, review_waiting, project_opened)"
                ));
            }
        }
        BotScheduleTrigger::Webhook { source, .. } if source.trim().is_empty() => {
            return Err("webhook trigger requires non-empty `webhook_source`".to_owned());
        }
        _ => {}
    }
    compute_schedule_next_run_at(trigger, now)
}

fn render_schedule_prompt(
    template: &str,
    bot_slug: &str,
    attention: &str,
    delta: &str,
    payload: &str,
    triggered_by: &str,
) -> String {
    let ts = Timestamp::now().to_string();
    let rendered = template
        .replace("{{delta}}", delta)
        .replace("{{payload}}", payload)
        .replace("{{timestamp}}", &ts)
        .replace("{{bot}}", bot_slug);
    let routing_hint = match attention {
        "silent" => {
            "Attention mode is `silent`: update canvases, todos, or board notes quietly; do not emit noisy user alerts unless an urgent safety failure occurred."
        }
        "notify" => {
            "Attention mode is `notify`: deliver a crisp high-signal executive summary of material findings or actions taken."
        }
        _ => {
            "Attention mode is `digest`: keep updates concise and focus on material changes or action items."
        }
    };
    format!("[Scheduled Automation ({triggered_by})]\n{rendered}\n\n{routing_hint}")
}

fn parse_priority(raw: Option<&str>) -> BotTodoPriority {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("low") => BotTodoPriority::Low,
        Some("high") => BotTodoPriority::High,
        Some("urgent") => BotTodoPriority::Urgent,
        _ => BotTodoPriority::Normal,
    }
}

fn parse_recurrence(raw: Option<&str>) -> BotTodoRecurrence {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("daily") => BotTodoRecurrence::Daily,
        Some("weekly") => BotTodoRecurrence::Weekly,
        _ => BotTodoRecurrence::None,
    }
}

impl BotManager {
    pub(crate) fn save_canvases_locked(
        &self,
        store: &epicradle_types::CanvasStore,
    ) -> Result<(), String> {
        if let Some(ref path) = self.canvases_path {
            store.save(path)?;
        }
        Ok(())
    }

    pub(crate) fn save_schedules_locked(
        &self,
        store: &epicradle_types::BotScheduleStore,
    ) -> Result<(), String> {
        if let Some(ref path) = self.schedules_path {
            store.save(path)?;
        }
        Ok(())
    }

    pub(crate) fn save_schedule_secrets_locked(
        &self,
        secrets: &epicradle_types::BotScheduleSecrets,
    ) -> Result<(), String> {
        if let Some(ref path) = self.schedule_secrets_path {
            secrets.save(path)?;
        }
        Ok(())
    }

    pub(crate) fn save_workspace_locked(
        &self,
        ws: &epicradle_types::BotWorkspaceStore,
    ) -> Result<(), String> {
        if let Some(ref path) = self.workspace_path {
            ws.save(path)?;
        }
        Ok(())
    }

    pub(crate) fn save_knowledge_locked(&self, store: &SwarmKnowledgeStore) -> Result<(), String> {
        if let Some(ref path) = self.knowledge_path {
            store.save(path)?;
        }
        Ok(())
    }

    pub(crate) fn ensure_bot_exists(&self, slug: &str) -> Result<(), (u16, String)> {
        let exists = lock(&self.state).bots.iter().any(|b| b.slug == slug);
        if exists {
            Ok(())
        } else {
            Err((404, format!("bot `{slug}` not found")))
        }
    }

    // -------------------------------------------------------------------------
    // Living Canvases
    // -------------------------------------------------------------------------

    /// Lists Living Canvases for HTTP and tool queries.
    #[must_use]
    pub fn canvas_list_payload(&self, bot_filter: Option<&str>, pinned_only: bool) -> Value {
        let bot_norm = bot_filter
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty() && s != "all");
        let store = lock(&self.canvases);
        let mut items: Vec<&CanvasRecord> = store
            .canvases
            .iter()
            .filter(|c| !pinned_only || c.pinned)
            .filter(|c| {
                bot_norm
                    .as_deref()
                    .is_none_or(|b| c.owner_bot == b || c.collaborators.iter().any(|col| col == b))
            })
            .collect();
        items.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then(b.updated_at.cmp(&a.updated_at))
        });
        let list: Vec<Value> = items
            .into_iter()
            .map(|c| {
                json!({
                    "slug": c.slug,
                    "title": c.title,
                    "description": c.description,
                    "owner_bot": c.owner_bot,
                    "collaborators": c.collaborators,
                    "pinned": c.pinned,
                    "version": c.version,
                    "data_keys": c.data.as_object().map_or(0, serde_json::Map::len),
                    "html_bytes": c.html.len(),
                    "updated_at": c.updated_at,
                })
            })
            .collect();
        json!({ "canvases": list, "total": list.len() })
    }

    /// Reads one Living Canvas (`html`, `data`, revision list, or historical revision).
    pub fn canvas_read_payload(
        &self,
        slug: &str,
        version: Option<u32>,
    ) -> Result<Value, (u16, String)> {
        let store = lock(&self.canvases);
        let Some(rec) = store.canvases.iter().find(|c| c.slug == slug) else {
            return Err((404, format!("canvas `{slug}` not found")));
        };
        let selected_html = if let Some(v) = version {
            let Some(rev) = rec.revisions.iter().find(|r| r.version == v) else {
                return Err((404, format!("canvas `{slug}` revision v{v} not found")));
            };
            rev.html.clone()
        } else {
            rec.html.clone()
        };
        let rev_summaries: Vec<Value> = rec
            .revisions
            .iter()
            .rev()
            .map(|r| {
                json!({
                    "version": r.version,
                    "summary": r.summary,
                    "updated_by": r.updated_by,
                    "created_at": r.created_at,
                })
            })
            .collect();
        Ok(json!({
            "canvas": {
                "slug": rec.slug,
                "title": rec.title,
                "description": rec.description,
                "owner_bot": rec.owner_bot,
                "collaborators": rec.collaborators,
                "pinned": rec.pinned,
                "html": selected_html,
                "data": rec.data,
                "version": version.unwrap_or(rec.version),
                "latest_version": rec.version,
                "revisions": rev_summaries,
                "created_at": rec.created_at,
                "updated_at": rec.updated_at,
            }
        }))
    }

    /// Creates a new Living Canvas authored by `caller`.
    pub fn canvas_create_op(&self, caller: &str, args: &Value) -> Result<Value, (u16, String)> {
        let raw_slug = args
            .get("slug")
            .and_then(Value::as_str)
            .map_or_default(|s| s.trim().to_ascii_lowercase());
        validate_slug(&raw_slug).map_err(|e| (400, e))?;
        let title = args
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .ok_or_else(|| (400, "canvas requires non-empty `title`".to_owned()))?;
        let html = args
            .get("html")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if html.len() > MAX_CANVAS_HTML_BYTES {
            return Err((
                400,
                format!("canvas html exceeds maximum size ({MAX_CANVAS_HTML_BYTES} bytes)"),
            ));
        }
        let description = args
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let owner_bot = args
            .get("owner_bot")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if caller == "operator" {
                    "lead".to_owned()
                } else {
                    caller.to_owned()
                }
            });
        if caller != "operator" && caller != "lead" && owner_bot != caller {
            return Err((
                403,
                format!("bot `@{caller}` cannot create a canvas owned by `@{owner_bot}`"),
            ));
        }
        if owner_bot != "operator" {
            self.ensure_bot_exists(&owner_bot)?;
        }
        let collaborators: Vec<String> = args
            .get("collaborators")
            .and_then(Value::as_array)
            .map_or_default(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty() && s != &owner_bot)
                    .collect()
            });
        let pinned = args.get("pinned").and_then(Value::as_bool).unwrap_or(false);
        let data = args
            .get("data")
            .cloned()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        if serde_json::to_vec(&data).is_ok_and(|b| b.len() > MAX_CANVAS_DATA_BYTES) {
            return Err((
                400,
                format!("canvas data exceeds maximum size ({MAX_CANVAS_DATA_BYTES} bytes)"),
            ));
        }
        let summary = args
            .get("summary")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| Some("Initial canvas".to_owned()));

        let now = Timestamp::now();
        let mut rec = CanvasRecord {
            slug: raw_slug.clone(),
            title,
            description,
            owner_bot: owner_bot.clone(),
            collaborators,
            pinned,
            html,
            data,
            version: 1,
            revisions: Vec::new(),
            created_at: now,
            updated_at: now,
        };
        rec.push_revision(summary, caller);

        {
            let mut store = lock(&self.canvases);
            if store.canvases.iter().any(|c| c.slug == raw_slug) {
                return Err((409, format!("canvas `{raw_slug}` already exists")));
            }
            store.canvases.push(rec.clone());
            self.save_canvases_locked(&store).map_err(|e| (500, e))?;
        }

        self.projects.broadcast(WebBroadcastEvent::CanvasUpdated {
            slug: raw_slug,
            owner_bot,
            version: 1,
            reason: "created".to_owned(),
        });
        Ok(json!({ "canvas": rec }))
    }

    /// Updates a Living Canvas (full `html` or surgical `find`/`replace`, metadata, or `data`).
    pub fn canvas_update_op(
        &self,
        caller: &str,
        slug: &str,
        args: &Value,
    ) -> Result<Value, (u16, String)> {
        let (updated_owner, updated_version, snapshot) = {
            let mut store = lock(&self.canvases);
            let Some(rec) = store.canvases.iter_mut().find(|c| c.slug == slug) else {
                return Err((404, format!("canvas `{slug}` not found")));
            };
            let allowed = caller == "operator"
                || caller == "lead"
                || rec.owner_bot == caller
                || rec.collaborators.iter().any(|c| c == caller);
            if !allowed {
                return Err((
                    403,
                    format!(
                        "bot `@{caller}` is not owner (`@{}`) or listed collaborator on canvas `{slug}`",
                        rec.owner_bot
                    ),
                ));
            }

            let mut html_changed = false;
            if let Some(full_html) = args.get("html").and_then(Value::as_str) {
                if full_html.len() > MAX_CANVAS_HTML_BYTES {
                    return Err((
                        400,
                        format!("canvas html exceeds maximum size ({MAX_CANVAS_HTML_BYTES} bytes)"),
                    ));
                }
                if full_html != rec.html {
                    full_html.clone_into(&mut rec.html);
                    html_changed = true;
                }
            } else if let Some(find_str) = args.get("find").and_then(Value::as_str) {
                let replace_str = args
                    .get("replace")
                    .and_then(Value::as_str)
                    .ok_or_else(|| (400, "`find` requires `replace`".to_owned()))?;
                if find_str.is_empty() || !rec.html.contains(find_str) {
                    return Err((
                        400,
                        "surgical `find` target not found in current canvas HTML".to_owned(),
                    ));
                }
                let next_html = rec.html.replacen(find_str, replace_str, 1);
                if next_html.len() > MAX_CANVAS_HTML_BYTES {
                    return Err((
                        400,
                        format!("patched canvas html exceeds {MAX_CANVAS_HTML_BYTES} bytes"),
                    ));
                }
                if next_html != rec.html {
                    rec.html = next_html;
                    html_changed = true;
                }
            }

            if let Some(title) = args
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                title.clone_into(&mut rec.title);
            }
            if let Some(desc) = args.get("description").and_then(Value::as_str) {
                let trimmed = desc.trim();
                rec.description = (!trimmed.is_empty()).then(|| trimmed.to_owned());
            }
            if let Some(pinned) = args.get("pinned").and_then(Value::as_bool) {
                rec.pinned = pinned;
            }
            if let Some(cols) = args.get("collaborators").and_then(Value::as_array) {
                rec.collaborators = cols
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty() && s != &rec.owner_bot)
                    .collect();
            }
            if let Some(data) = args.get("data").filter(|v| v.is_object()) {
                if serde_json::to_vec(data).is_ok_and(|b| b.len() > MAX_CANVAS_DATA_BYTES) {
                    return Err((
                        400,
                        format!("canvas data exceeds maximum size ({MAX_CANVAS_DATA_BYTES} bytes)"),
                    ));
                }
                rec.data = data.clone();
            }

            rec.updated_at = Timestamp::now();
            if html_changed {
                rec.version = rec.version.saturating_add(1);
                let summary = args
                    .get("summary")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
                rec.push_revision(summary, caller);
                if rec.revisions.len() > MAX_CANVAS_REVISIONS {
                    let excess = rec.revisions.len() - MAX_CANVAS_REVISIONS;
                    rec.revisions.drain(0..excess);
                }
            }

            let owner = rec.owner_bot.clone();
            let ver = rec.version;
            let cloned = rec.clone();
            self.save_canvases_locked(&store).map_err(|e| (500, e))?;
            (owner, ver, cloned)
        };

        self.projects.broadcast(WebBroadcastEvent::CanvasUpdated {
            slug: slug.to_owned(),
            owner_bot: updated_owner,
            version: updated_version,
            reason: "updated".to_owned(),
        });
        Ok(json!({ "canvas": snapshot }))
    }

    /// Merges or replaces structured JSON `data` on a Living Canvas without modifying HTML.
    pub fn canvas_set_data_op(
        &self,
        caller: &str,
        slug: &str,
        data: &Value,
        replace: bool,
    ) -> Result<Value, (u16, String)> {
        if !data.is_object() {
            return Err((400, "`data` must be a JSON object".to_owned()));
        }
        let (owner_bot, version, merged_data) = {
            let mut store = lock(&self.canvases);
            let Some(rec) = store.canvases.iter_mut().find(|c| c.slug == slug) else {
                return Err((404, format!("canvas `{slug}` not found")));
            };
            let allowed = caller == "operator"
                || caller == "lead"
                || rec.owner_bot == caller
                || rec.collaborators.iter().any(|c| c == caller);
            if !allowed {
                return Err((
                    403,
                    format!("bot `@{caller}` cannot push data to canvas `{slug}`"),
                ));
            }
            let next_data = if replace {
                data.clone()
            } else {
                let mut base = rec.data.as_object().cloned().unwrap_or_default();
                if let Some(patch) = data.as_object() {
                    for (k, v) in patch {
                        base.insert(k.clone(), v.clone());
                    }
                }
                Value::Object(base)
            };
            if serde_json::to_vec(&next_data).is_ok_and(|b| b.len() > MAX_CANVAS_DATA_BYTES) {
                return Err((
                    400,
                    format!("canvas data exceeds maximum size ({MAX_CANVAS_DATA_BYTES} bytes)"),
                ));
            }
            rec.data = next_data.clone();
            rec.updated_at = Timestamp::now();
            let ob = rec.owner_bot.clone();
            let ver = rec.version;
            self.save_canvases_locked(&store).map_err(|e| (500, e))?;
            (ob, ver, next_data)
        };

        self.projects.broadcast(WebBroadcastEvent::CanvasUpdated {
            slug: slug.to_owned(),
            owner_bot,
            version,
            reason: "data_updated".to_owned(),
        });
        Ok(json!({ "slug": slug, "version": version, "data": merged_data }))
    }

    /// Rolls back a Living Canvas to an earlier retained revision.
    pub fn canvas_rollback_op(
        &self,
        slug: &str,
        target_version: u32,
        by: &str,
    ) -> Result<Value, (u16, String)> {
        let (owner_bot, new_version, cloned) = {
            let mut store = lock(&self.canvases);
            let Some(rec) = store.canvases.iter_mut().find(|c| c.slug == slug) else {
                return Err((404, format!("canvas `{slug}` not found")));
            };
            let next_v = rec.rollback(target_version, by).map_err(|e| (404, e))?;
            let ob = rec.owner_bot.clone();
            let cloned = rec.clone();
            self.save_canvases_locked(&store).map_err(|e| (500, e))?;
            (ob, next_v, cloned)
        };
        self.projects.broadcast(WebBroadcastEvent::CanvasUpdated {
            slug: slug.to_owned(),
            owner_bot,
            version: new_version,
            reason: "rollback".to_owned(),
        });
        Ok(json!({ "canvas": cloned }))
    }

    /// Deletes a Living Canvas by slug.
    pub fn canvas_delete_op(&self, slug: &str) -> Result<Value, (u16, String)> {
        let removed_owner = {
            let mut store = lock(&self.canvases);
            let Some(pos) = store.canvases.iter().position(|c| c.slug == slug) else {
                return Err((404, format!("canvas `{slug}` not found")));
            };
            let owner = store.canvases.remove(pos).owner_bot;
            self.save_canvases_locked(&store).map_err(|e| (500, e))?;
            owner
        };
        self.projects.broadcast(WebBroadcastEvent::CanvasUpdated {
            slug: slug.to_owned(),
            owner_bot: removed_owner,
            version: 0,
            reason: "deleted".to_owned(),
        });
        Ok(json!({ "deleted": slug }))
    }

    // -------------------------------------------------------------------------
    // Global Bot Schedules & Event Automations
    // -------------------------------------------------------------------------

    pub(crate) fn spawn_schedule_runner(self: &Arc<Self>) {
        let mgr = Arc::clone(self);
        let cancel = self.cancel.clone();
        tokio::spawn(async move {
            mgr.reconcile_recurring_todos();
            let mut interval = tokio::time::interval(Duration::from_secs(SCHEDULE_POLL_SECS));
            interval.tick().await;
            loop {
                tokio::select! {
                    () = cancel.cancelled() => break,
                    _ = interval.tick() => {
                        mgr.reconcile_recurring_todos();
                        let due_ids: Vec<String> = {
                            let now = Timestamp::now();
                            let store = lock(&mgr.schedules);
                            store
                                .schedules
                                .iter()
                                .filter(|s| s.enabled)
                                .filter(|s| s.next_run_at.is_some_and(|next| next <= now))
                                .map(|s| s.id.clone())
                                .collect()
                        };
                        for id in due_ids {
                            let _ = mgr.tick_schedule(&id, "timer", false, None).await;
                        }
                    }
                }
            }
        });
    }

    /// Lists Global Bot schedules and recent run logs.
    #[must_use]
    pub fn schedule_list_payload(&self, bot_filter: Option<&str>) -> Value {
        let norm = bot_filter
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty() && s != "all");
        let store = lock(&self.schedules);
        let list: Vec<&BotScheduleRecord> = store
            .schedules
            .iter()
            .filter(|s| norm.as_deref().is_none_or(|b| s.bot_slug == b))
            .collect();
        json!({ "schedules": list, "total": list.len() })
    }

    /// Creates a cross-project Global Bot schedule or automation trigger.
    pub fn schedule_create_op(
        &self,
        caller_bot: &str,
        args: &Value,
    ) -> Result<Value, (u16, String)> {
        let bot_slug = args
            .get("bot_slug")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if caller_bot == "operator" {
                    "lead".to_owned()
                } else {
                    caller_bot.to_owned()
                }
            });
        if caller_bot != "operator" && caller_bot != "lead" && bot_slug != caller_bot {
            return Err((
                403,
                format!("bot `@{caller_bot}` cannot create a schedule on `@{bot_slug}`"),
            ));
        }
        self.ensure_bot_exists(&bot_slug)?;

        let slug = args
            .get("slug")
            .and_then(Value::as_str)
            .map_or_default(|s| s.trim().to_ascii_lowercase());
        validate_slug(&slug).map_err(|e| (400, e))?;

        let title = args
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .ok_or_else(|| (400, "schedule requires non-empty `title`".to_owned()))?;
        let prompt_template = args
            .get("prompt_template")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .ok_or_else(|| {
                (
                    400,
                    "schedule requires non-empty `prompt_template`".to_owned(),
                )
            })?;

        let trigger_type = args
            .get("trigger_type")
            .and_then(Value::as_str)
            .map_or_else(|| "cron".to_owned(), |s| s.trim().to_ascii_lowercase());
        let webhook_secret = args
            .get("webhook_secret")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let trigger = match trigger_type.as_str() {
            "cron" => {
                let expr = args
                    .get("cron_expr")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("0 9 * * 1-5")
                    .to_owned();
                let timezone = args
                    .get("timezone")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("UTC")
                    .to_owned();
                BotScheduleTrigger::Cron { expr, timezone }
            }
            "interval" => {
                let interval_secs = args
                    .get("interval_secs")
                    .and_then(Value::as_u64)
                    .unwrap_or(300);
                BotScheduleTrigger::Interval { interval_secs }
            }
            "swarm_event" => {
                let event = args
                    .get("event")
                    .and_then(Value::as_str)
                    .map_or_default(|s| s.trim().to_ascii_lowercase());
                BotScheduleTrigger::SwarmEvent { event }
            }
            "webhook" => {
                let source = args
                    .get("webhook_source")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("custom")
                    .to_owned();
                BotScheduleTrigger::Webhook {
                    source,
                    has_secret: webhook_secret.is_some(),
                    allow_unsigned: args
                        .get("webhook_allow_unsigned")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                }
            }
            other => {
                return Err((
                    400,
                    format!(
                        "invalid trigger_type `{other}` (expected cron, interval, swarm_event, webhook)"
                    ),
                ));
            }
        };

        let now = Timestamp::now();
        let enabled = args.get("enabled").and_then(Value::as_bool).unwrap_or(true);
        let next_run_at = if enabled {
            validate_trigger(&trigger, now).map_err(|e| (400, e))?
        } else {
            let _ = validate_trigger(&trigger, now).map_err(|e| (400, e))?;
            None
        };
        let predicate_command = args
            .get("predicate_command")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        if let Some(ref pred) = predicate_command {
            validate_predicate_command(pred).map_err(|e| (400, e))?;
        }
        let project_hint = args
            .get("project_hint")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let attention = match args
            .get("attention")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("silent") => "silent".to_owned(),
            Some("notify") => "notify".to_owned(),
            _ => "digest".to_owned(),
        };

        let id = ulid::Ulid::generate().to_string();
        let rec = BotScheduleRecord {
            id: id.clone(),
            slug: slug.clone(),
            bot_slug: bot_slug.clone(),
            title,
            trigger,
            prompt_template,
            project_hint,
            predicate_command,
            attention,
            enabled,
            last_state_hash: None,
            last_run_at: None,
            next_run_at,
            consecutive_failures: 0,
            run_history: Vec::new(),
            created_at: now,
            updated_at: now,
        };

        {
            let mut store = lock(&self.schedules);
            if store
                .schedules
                .iter()
                .any(|s| s.bot_slug == bot_slug && s.slug == slug)
            {
                return Err((
                    409,
                    format!("schedule `{slug}` already exists on `@{bot_slug}`"),
                ));
            }
            store.schedules.push(rec.clone());
            self.save_schedules_locked(&store).map_err(|e| (500, e))?;
        }
        if let Some(secret) = webhook_secret {
            let mut sec = lock(&self.schedule_secrets);
            sec.set(&id, Some(secret));
            self.save_schedule_secrets_locked(&sec)
                .map_err(|e| (500, e))?;
        }

        self.projects.broadcast(WebBroadcastEvent::ScheduleUpdated {
            schedule_id: id,
            bot_slug,
            reason: "created".to_owned(),
        });
        Ok(json!({ "schedule": rec }))
    }

    /// Updates or toggles an existing Global Bot schedule (owner, `@lead`, or operator).
    pub fn schedule_update_op(
        &self,
        caller: &str,
        id_or_slug: &str,
        args: &Value,
    ) -> Result<Value, (u16, String)> {
        let now = Timestamp::now();
        let next_secret: Option<Option<String>> =
            args.get("webhook_secret").and_then(Value::as_str).map(|s| {
                let t = s.trim();
                (!t.is_empty()).then(|| t.to_owned())
            });
        let (rec, bot_slug, sid, apply_secret) = {
            let mut store = lock(&self.schedules);
            let Some(pos) = resolve_schedule_index(&store.schedules, caller, id_or_slug) else {
                return Err((404, format!("schedule `{id_or_slug}` not found")));
            };
            let sched = &mut store.schedules[pos];
            if caller != "operator" && caller != "lead" && sched.bot_slug != caller {
                return Err((
                    403,
                    format!(
                        "bot `@{caller}` cannot modify schedule `{}` owned by `@{}`",
                        sched.slug, sched.bot_slug
                    ),
                ));
            }
            if let Some(en) = args.get("enabled").and_then(Value::as_bool) {
                sched.enabled = en;
                sched.next_run_at = if en {
                    compute_schedule_next_run_at(&sched.trigger, now).map_err(|e| (400, e))?
                } else {
                    None
                };
            }
            if let Some(t) = args
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                t.clone_into(&mut sched.title);
            }
            if let Some(pt) = args
                .get("prompt_template")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                pt.clone_into(&mut sched.prompt_template);
            }
            if let Some(pred) = args.get("predicate_command").and_then(Value::as_str) {
                let trimmed = pred.trim();
                if trimmed.is_empty() {
                    sched.predicate_command = None;
                } else {
                    validate_predicate_command(trimmed).map_err(|e| (400, e))?;
                    sched.predicate_command = Some(trimmed.to_owned());
                }
            }
            if let Some(ph) = args.get("project_hint").and_then(Value::as_str) {
                let trimmed = ph.trim();
                sched.project_hint = (!trimmed.is_empty()).then(|| trimmed.to_owned());
            }
            if let Some(att) = args.get("attention").and_then(Value::as_str) {
                let norm = att.trim().to_ascii_lowercase();
                if matches!(norm.as_str(), "silent" | "digest" | "notify") {
                    sched.attention = norm;
                }
            }
            let mut apply_sec = None;
            if let Some(ref maybe_secret) = next_secret {
                if let BotScheduleTrigger::Webhook {
                    ref mut has_secret, ..
                } = sched.trigger
                {
                    *has_secret = maybe_secret.is_some();
                    apply_sec = Some(maybe_secret.clone());
                } else {
                    return Err((
                        400,
                        "webhook_secret can only be updated on a webhook schedule".to_owned(),
                    ));
                }
            }
            if let Some(allow) = args.get("webhook_allow_unsigned").and_then(Value::as_bool) {
                if let BotScheduleTrigger::Webhook {
                    ref mut allow_unsigned,
                    ..
                } = sched.trigger
                {
                    *allow_unsigned = allow;
                } else {
                    return Err((
                        400,
                        "webhook_allow_unsigned can only be set on a webhook schedule".to_owned(),
                    ));
                }
            }
            sched.updated_at = now;
            let cloned = sched.clone();
            let bs = sched.bot_slug.clone();
            let id = sched.id.clone();
            self.save_schedules_locked(&store).map_err(|e| (500, e))?;
            (cloned, bs, id, apply_sec)
        };
        if let Some(maybe_secret) = apply_secret {
            let mut sec = lock(&self.schedule_secrets);
            sec.set(&sid, maybe_secret);
            self.save_schedule_secrets_locked(&sec)
                .map_err(|e| (500, e))?;
        }
        self.projects.broadcast(WebBroadcastEvent::ScheduleUpdated {
            schedule_id: sid,
            bot_slug,
            reason: "updated".to_owned(),
        });
        Ok(json!({ "schedule": rec }))
    }

    /// Deletes a Global Bot schedule and any stored HMAC secret (owner, `@lead`, or operator).
    pub fn schedule_delete_op(
        &self,
        caller: &str,
        id_or_slug: &str,
    ) -> Result<Value, (u16, String)> {
        let (removed_id, bot_slug) = {
            let mut store = lock(&self.schedules);
            let Some(pos) = resolve_schedule_index(&store.schedules, caller, id_or_slug) else {
                return Err((404, format!("schedule `{id_or_slug}` not found")));
            };
            let owner = &store.schedules[pos].bot_slug;
            let slug = &store.schedules[pos].slug;
            if caller != "operator" && caller != "lead" && owner != caller {
                return Err((
                    403,
                    format!("bot `@{caller}` cannot delete schedule `{slug}` owned by `@{owner}`"),
                ));
            }
            let removed = store.schedules.remove(pos);
            self.save_schedules_locked(&store).map_err(|e| (500, e))?;
            (removed.id, removed.bot_slug)
        };
        {
            let mut sec = lock(&self.schedule_secrets);
            if sec.has(&removed_id) {
                sec.set(&removed_id, None);
                let _ = self.save_schedule_secrets_locked(&sec);
            }
        }
        {
            let prefix = format!("{removed_id}:");
            lock(&self.swarm_event_cooldowns).retain(|k, _| !k.starts_with(&prefix));
        }
        self.projects.broadcast(WebBroadcastEvent::ScheduleUpdated {
            schedule_id: removed_id.clone(),
            bot_slug,
            reason: "deleted".to_owned(),
        });
        Ok(json!({ "deleted": removed_id }))
    }

    /// Evaluates one Global Bot schedule (running any Tier-1 zero-token predicate first unless `force`).
    pub async fn tick_schedule(
        self: &Arc<Self>,
        id_or_slug: &str,
        triggered_by: &str,
        force: bool,
        payload: Option<String>,
    ) -> Result<Value, (u16, String)> {
        let sched = {
            let store = lock(&self.schedules);
            store
                .schedules
                .iter()
                .find(|s| s.id == id_or_slug || s.slug == id_or_slug)
                .cloned()
                .ok_or_else(|| (404, format!("schedule `{id_or_slug}` not found")))?
        };

        let now = Timestamp::now();
        let mut delta = String::new();
        let mut new_hash: Option<String> = None;

        if let Some(ref pred) = sched.predicate_command
            && !force
        {
            if let Err(reason) = validate_predicate_command(pred) {
                let run = BotScheduleRun {
                    id: ulid::Ulid::generate().to_string(),
                    triggered_by: triggered_by.to_owned(),
                    outcome: "error".to_owned(),
                    summary: format!("Tier-1 predicate blocked by policy: {reason}"),
                    skipped_zero_token: false,
                    timestamp: now,
                };
                let updated = self.finish_schedule_run(&sched.id, run.clone(), None, false);
                return Ok(json!({ "run": run, "schedule": updated }));
            }
            let cwd: PathBuf = sched
                .project_hint
                .as_deref()
                .and_then(|h| self.projects.resolve(Some(h)))
                .or_else(|| self.projects.resolve(None))
                .and_then(|p| p.path.as_ref().filter(|path| path.is_dir()).cloned())
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

            let pred_res = run_sandboxed_shell(
                &cwd,
                pred,
                SandboxMode::ReadOnly,
                &EgressPolicy::deny_all(),
                Duration::from_secs(15),
            )
            .await;
            match pred_res {
                Ok(out) if matches!(out.exit_code, 0 | 10) => {
                    let code = out.exit_code;
                    let hash = blake3::hash(out.stdout.as_bytes()).to_hex().to_string();
                    let unchanged = sched.last_state_hash.as_deref() == Some(hash.as_str());
                    if code == 10 || unchanged {
                        let skip_reason = if code == 10 {
                            "Tier-1 predicate exited 10 (no change)"
                        } else {
                            "Tier-1 stdout BLAKE3 digest unchanged"
                        };
                        let run = BotScheduleRun {
                            id: ulid::Ulid::generate().to_string(),
                            triggered_by: triggered_by.to_owned(),
                            outcome: "skipped_zero_token".to_owned(),
                            summary: skip_reason.to_owned(),
                            skipped_zero_token: true,
                            timestamp: Timestamp::now(),
                        };
                        let updated =
                            self.finish_schedule_run(&sched.id, run.clone(), Some(hash), true);
                        return Ok(json!({ "run": run, "schedule": updated }));
                    }
                    new_hash = Some(hash);
                    delta = out
                        .stdout
                        .trim()
                        .chars()
                        .take(MAX_PREDICATE_DELTA_CHARS)
                        .collect();
                }
                result => {
                    let summary = match result {
                        Ok(out) => format!("predicate exited with status {}", out.exit_code),
                        Err(err) => format!("predicate execution failed: {err}"),
                    };
                    let run = BotScheduleRun {
                        id: ulid::Ulid::generate().to_string(),
                        triggered_by: triggered_by.to_owned(),
                        outcome: "error".to_owned(),
                        summary,
                        skipped_zero_token: false,
                        timestamp: now,
                    };
                    let updated = self.finish_schedule_run(&sched.id, run.clone(), None, false);
                    return Ok(json!({ "run": run, "schedule": updated }));
                }
            }
        }

        let payload_str = payload.unwrap_or_default();
        let prompt = render_schedule_prompt(
            &sched.prompt_template,
            &sched.bot_slug,
            &sched.attention,
            &delta,
            &payload_str,
            triggered_by,
        );

        let reset_hops = triggered_by != "event";
        let woken = self.wake_bot(&sched.bot_slug, prompt, reset_hops);
        let run = if woken {
            BotScheduleRun {
                id: ulid::Ulid::generate().to_string(),
                triggered_by: triggered_by.to_owned(),
                outcome: "fired".to_owned(),
                summary: format!("Woke @{} ({})", sched.bot_slug, sched.title),
                skipped_zero_token: false,
                timestamp: Timestamp::now(),
            }
        } else {
            BotScheduleRun {
                id: ulid::Ulid::generate().to_string(),
                triggered_by: triggered_by.to_owned(),
                outcome: "error".to_owned(),
                summary: format!("Failed to wake @{}", sched.bot_slug),
                skipped_zero_token: false,
                timestamp: Timestamp::now(),
            }
        };

        let updated = self.finish_schedule_run(&sched.id, run.clone(), new_hash, woken);
        Ok(json!({ "run": run, "schedule": updated }))
    }

    fn finish_schedule_run(
        &self,
        schedule_id: &str,
        run: BotScheduleRun,
        new_hash: Option<String>,
        succeeded: bool,
    ) -> Option<BotScheduleRecord> {
        let reason = run.outcome.clone();
        let (updated, bot_slug) = {
            let mut store = lock(&self.schedules);
            let sched = store.schedules.iter_mut().find(|s| s.id == schedule_id)?;
            if let Some(h) = new_hash {
                sched.last_state_hash = Some(h);
            }
            if succeeded {
                sched.consecutive_failures = 0;
                if sched.enabled {
                    sched.next_run_at = compute_schedule_next_run_at(&sched.trigger, run.timestamp)
                        .ok()
                        .flatten();
                }
            } else {
                sched.consecutive_failures = sched.consecutive_failures.saturating_add(1);
                let delay = backoff_seconds(sched.consecutive_failures);
                if sched.enabled {
                    let base = compute_schedule_next_run_at(&sched.trigger, run.timestamp)
                        .ok()
                        .flatten();
                    let backoff_ts =
                        Timestamp::from_second(run.timestamp.as_second().saturating_add(delay))
                            .ok();
                    sched.next_run_at = match (base, backoff_ts) {
                        (Some(a), Some(b)) => Some(a.max(b)),
                        (a, b) => a.or(b),
                    };
                }
            }
            sched.record_run(run);
            let bs = sched.bot_slug.clone();
            let cloned = sched.clone();
            let _ = self.save_schedules_locked(&store);
            (cloned, bs)
        };
        self.projects.broadcast(WebBroadcastEvent::ScheduleUpdated {
            schedule_id: schedule_id.to_owned(),
            bot_slug,
            reason,
        });
        Some(updated)
    }

    /// Verifies the request and fires a matching webhook schedule.
    ///
    /// A schedule with a secret requires a valid, fresh, non-replayed HMAC signature (see
    /// [`crate::webhook`]), whether or not the caller holds the bearer token. A schedule without a
    /// secret accepts bearer-authenticated requests only when it was explicitly created with
    /// `webhook_allow_unsigned`; otherwise it rejects everything.
    pub async fn trigger_webhook(
        self: &Arc<Self>,
        bot_slug: &str,
        sched_slug: &str,
        headers: &std::collections::BTreeMap<String, String>,
        bearer_authed: bool,
        payload_bytes: &[u8],
    ) -> Result<Value, (u16, String)> {
        let not_found = || {
            (
                404,
                format!("webhook schedule `{sched_slug}` not found on `@{bot_slug}`"),
            )
        };
        let sched = {
            let store = lock(&self.schedules);
            store
                .schedules
                .iter()
                .find(|s| s.bot_slug == bot_slug && (s.slug == sched_slug || s.id == sched_slug))
                .cloned()
                .ok_or_else(not_found)?
        };
        let BotScheduleTrigger::Webhook { allow_unsigned, .. } = sched.trigger else {
            return Err((
                400,
                format!("schedule `{sched_slug}` is not a webhook trigger"),
            ));
        };

        let stored_secret = lock(&self.schedule_secrets)
            .get(&sched.id)
            .map(ToOwned::to_owned);
        if let Some(secret) = stored_secret {
            let now = Timestamp::now().as_second();
            verify_signed_webhook(
                secret.as_bytes(),
                headers,
                payload_bytes,
                now,
                &self.webhook_replay,
            )
            .map_err(|rej| (rej.status(), rej.message().to_owned()))?;
        } else if !bearer_authed {
            // No secret to verify a signature against: an anonymous caller is never accepted.
            return Err((401, "unauthorized: valid bearer token required".to_owned()));
        } else if !allow_unsigned {
            return Err((
                401,
                "this webhook has no signing secret; set `webhook_secret` or explicitly allow unsigned requests"
                    .to_owned(),
            ));
        }
        if !sched.enabled {
            return Err((409, format!("schedule `{sched_slug}` is disabled")));
        }

        let payload_text = String::from_utf8_lossy(payload_bytes)
            .chars()
            .take(MAX_PREDICATE_DELTA_CHARS)
            .collect();
        self.tick_schedule(&sched.id, "webhook", true, Some(payload_text))
            .await
    }

    /// Fires enabled `SwarmEvent` schedules listening for `event_name` (cooldown-protected).
    pub(crate) async fn fire_swarm_event_schedules(
        self: &Arc<Self>,
        event_name: &str,
        detail: String,
    ) {
        let now = Timestamp::now();
        let matching_ids: Vec<String> = {
            let store = lock(&self.schedules);
            let mut cooldowns = lock(&self.swarm_event_cooldowns);
            let mut out = Vec::new();
            for s in &store.schedules {
                if !s.enabled {
                    continue;
                }
                if let BotScheduleTrigger::SwarmEvent { ref event } = s.trigger
                    && event == event_name
                {
                    let key = format!("{}:{event_name}", s.id);
                    if let Some(last) = cooldowns.get(&key)
                        && now.as_second().saturating_sub(last.as_second())
                            < SWARM_EVENT_COOLDOWN_SECS
                    {
                        continue;
                    }
                    cooldowns.insert(key, now);
                    out.push(s.id.clone());
                }
            }
            out
        };
        for id in matching_ids {
            let _ = self
                .tick_schedule(&id, "event", true, Some(detail.clone()))
                .await;
        }
    }

    // -------------------------------------------------------------------------
    // Personal Agenda & Playbooks
    // -------------------------------------------------------------------------

    /// Resets any completed recurring todos whose daily or weekly period has elapsed.
    pub(crate) fn reconcile_recurring_todos(&self) {
        let now = Timestamp::now();
        let affected_bots: HashSet<String> = {
            let mut ws = lock(&self.workspace);
            let prev_done: Vec<bool> = ws.todos.iter().map(|t| t.done).collect();
            if ws.reset_due_recurring_todos(now) == 0 {
                return;
            }
            let bots = ws
                .todos
                .iter()
                .enumerate()
                .filter(|&(i, t)| prev_done[i] && !t.done)
                .map(|(_, t)| t.bot_slug.clone())
                .collect();
            let _ = self.save_workspace_locked(&ws);
            bots
        };
        for bot_slug in affected_bots {
            self.projects
                .broadcast(WebBroadcastEvent::BotWorkspaceUpdated {
                    bot_slug,
                    reason: "recurring_reset".to_owned(),
                });
        }
    }

    /// Lists personal todo/agenda items for `bot_slug`.
    #[must_use]
    pub fn bot_todos_payload(&self, bot_slug: &str, include_done: bool) -> Value {
        self.reconcile_recurring_todos();
        let ws = lock(&self.workspace);
        let mut items: Vec<BotTodoItem> = ws
            .todos
            .iter()
            .filter(|t| t.bot_slug == bot_slug && (include_done || !t.done))
            .cloned()
            .collect();
        items.sort_by(|a, b| a.done.cmp(&b.done).then(b.created_at.cmp(&a.created_at)));
        json!({ "bot_slug": bot_slug, "todos": items })
    }

    /// Adds a personal agenda/checklist item to `bot_slug`.
    pub fn bot_todo_add_op(&self, bot_slug: &str, args: &Value) -> Result<Value, (u16, String)> {
        self.ensure_bot_exists(bot_slug)?;
        let title = args
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .ok_or_else(|| (400, "todo requires non-empty `title`".to_owned()))?;
        let notes = args
            .get("notes")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let priority = parse_priority(args.get("priority").and_then(Value::as_str));
        let recurrence = parse_recurrence(args.get("recurrence").and_then(Value::as_str));
        let due_at = args
            .get("due_at")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let now = Timestamp::now();
        let item = BotTodoItem {
            id: ulid::Ulid::generate().to_string(),
            bot_slug: bot_slug.to_owned(),
            title,
            notes,
            done: false,
            priority,
            due_at,
            recurrence,
            linked_board_task_id: None,
            created_at: now,
            updated_at: now,
        };
        {
            let mut ws = lock(&self.workspace);
            ws.todos.push(item.clone());
            self.save_workspace_locked(&ws).map_err(|e| (500, e))?;
        }
        self.projects
            .broadcast(WebBroadcastEvent::BotWorkspaceUpdated {
                bot_slug: bot_slug.to_owned(),
                reason: "todo_added".to_owned(),
            });
        Ok(json!({ "todo": item }))
    }

    /// Updates/toggles a personal agenda item, optionally promoting it to a Swarm DAG Board task.
    pub async fn bot_todo_update_op(
        &self,
        bot_slug: &str,
        todo_id: &str,
        args: &Value,
    ) -> Result<Value, (u16, String)> {
        let promote = args
            .get("promote_to_board")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let existing_snapshot = {
            let mut ws = lock(&self.workspace);
            let Some(item) = ws
                .todos
                .iter_mut()
                .find(|t| t.id == todo_id && t.bot_slug == bot_slug)
            else {
                return Err((404, format!("todo `{todo_id}` not found on `@{bot_slug}`")));
            };
            if let Some(title) = args
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                title.clone_into(&mut item.title);
            }
            if let Some(notes) = args.get("notes").and_then(Value::as_str) {
                let trimmed = notes.trim();
                item.notes = (!trimmed.is_empty()).then(|| trimmed.to_owned());
            }
            if let Some(done) = args.get("done").and_then(Value::as_bool) {
                item.done = done;
            }
            if let Some(p) = args.get("priority").and_then(Value::as_str) {
                item.priority = parse_priority(Some(p));
            }
            if let Some(r) = args.get("recurrence").and_then(Value::as_str) {
                item.recurrence = parse_recurrence(Some(r));
            }
            if let Some(due) = args.get("due_at").and_then(Value::as_str) {
                let trimmed = due.trim();
                item.due_at = (!trimmed.is_empty()).then(|| trimmed.to_owned());
            }
            item.updated_at = Timestamp::now();
            let cloned = item.clone();
            self.save_workspace_locked(&ws).map_err(|e| (500, e))?;
            cloned
        };

        let mut promoted_board_task: Option<Value> = None;
        let final_todo = if promote && existing_snapshot.linked_board_task_id.is_none() {
            let desc = existing_snapshot.notes.clone().unwrap_or_else(|| {
                format!(
                    "Promoted from @{} personal agenda item: {}",
                    bot_slug, existing_snapshot.title
                )
            });
            let mut task_obj = serde_json::Map::new();
            task_obj.insert(
                "title".into(),
                Value::String(existing_snapshot.title.clone()),
            );
            task_obj.insert("description".into(), Value::String(desc));
            task_obj.insert("owner_bot".into(), Value::String(bot_slug.to_owned()));
            if let Some(proj) = args
                .get("project")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                task_obj.insert("project".into(), Value::String(proj.to_owned()));
            }
            if let Some(cls) = args
                .get("agent_class")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                task_obj.insert("agent_class".into(), Value::String(cls.to_owned()));
            }
            let auto_run = args
                .get("auto_run")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let created = self
                .board_create_tasks(
                    bot_slug.to_owned(),
                    json!({
                        "auto_run": auto_run,
                        "tasks": [Value::Object(task_obj)],
                    }),
                )
                .await
                .map_err(|e| (400, e.to_string()))?;
            let task_id = created
                .get("tasks")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(|t| t.get("id"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            promoted_board_task = created
                .get("tasks")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .cloned();

            let mut ws = lock(&self.workspace);
            let updated_clone = ws
                .todos
                .iter_mut()
                .find(|t| t.id == todo_id && t.bot_slug == bot_slug)
                .map(|item| {
                    item.linked_board_task_id = task_id;
                    item.updated_at = Timestamp::now();
                    item.clone()
                });
            if let Some(cloned) = updated_clone {
                let _ = self.save_workspace_locked(&ws);
                cloned
            } else {
                existing_snapshot
            }
        } else {
            existing_snapshot
        };

        self.projects
            .broadcast(WebBroadcastEvent::BotWorkspaceUpdated {
                bot_slug: bot_slug.to_owned(),
                reason: "todo_updated".to_owned(),
            });
        Ok(json!({ "todo": final_todo, "board_task": promoted_board_task }))
    }

    /// Deletes a personal agenda item scoped to `bot_slug`.
    pub fn bot_todo_delete_op(
        &self,
        bot_slug: &str,
        todo_id: &str,
    ) -> Result<Value, (u16, String)> {
        {
            let mut ws = lock(&self.workspace);
            let before = ws.todos.len();
            ws.todos
                .retain(|t| !(t.id == todo_id && t.bot_slug == bot_slug));
            if ws.todos.len() == before {
                return Err((404, format!("todo `{todo_id}` not found on `@{bot_slug}`")));
            }
            self.save_workspace_locked(&ws).map_err(|e| (500, e))?;
        }
        self.projects
            .broadcast(WebBroadcastEvent::BotWorkspaceUpdated {
                bot_slug: bot_slug.to_owned(),
                reason: "todo_deleted".to_owned(),
            });
        Ok(json!({ "deleted": todo_id }))
    }

    /// Reads one Bot's standing operating playbook / SOP notes.
    pub fn bot_playbook_get(&self, bot_slug: &str) -> Result<Value, (u16, String)> {
        self.ensure_bot_exists(bot_slug)?;
        let ws = lock(&self.workspace);
        let playbook = ws.playbooks.get(bot_slug).cloned().unwrap_or_default();
        Ok(json!({ "bot_slug": bot_slug, "playbook": playbook }))
    }

    /// Updates one Bot's standing operating playbook / SOP notes (capped at 16 KiB).
    pub fn bot_playbook_update_op(
        &self,
        bot_slug: &str,
        playbook: &str,
    ) -> Result<Value, (u16, String)> {
        self.ensure_bot_exists(bot_slug)?;
        if playbook.len() > MAX_PLAYBOOK_BYTES {
            return Err((
                400,
                format!("playbook exceeds maximum size ({MAX_PLAYBOOK_BYTES} bytes)"),
            ));
        }
        let trimmed = playbook.trim().to_owned();
        {
            let mut ws = lock(&self.workspace);
            if trimmed.is_empty() {
                ws.playbooks.remove(bot_slug);
            } else {
                ws.playbooks.insert(bot_slug.to_owned(), trimmed.clone());
            }
            self.save_workspace_locked(&ws).map_err(|e| (500, e))?;
        }
        self.projects
            .broadcast(WebBroadcastEvent::BotWorkspaceUpdated {
                bot_slug: bot_slug.to_owned(),
                reason: "playbook_updated".to_owned(),
            });
        Ok(json!({ "bot_slug": bot_slug, "playbook": trimmed }))
    }

    pub(crate) fn epic_is_now_done(board: &epicradle_types::TaskBoardStore, epic_id: &str) -> bool {
        let mut saw = false;
        for t in &board.tasks {
            if t.epic_id.as_deref() == Some(epic_id) {
                saw = true;
                if t.column != epicradle_types::BoardColumn::Done {
                    return false;
                }
            }
        }
        saw
    }

    // -------------------------------------------------------------------------
    // Coordinator Runtime Adapters
    // -------------------------------------------------------------------------

    pub(crate) fn coord_canvas_list(&self, bot_slug: Option<String>, args: &Value) -> Value {
        let bot_filter = args
            .get("bot")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .or(bot_slug);
        let pinned_only = args
            .get("pinned_only")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        self.canvas_list_payload(bot_filter.as_deref(), pinned_only)
    }

    pub(crate) fn coord_canvas_read(
        &self,
        args: &Value,
    ) -> Result<Value, epicradle_runtime::RuntimeError> {
        let slug = args
            .get("slug")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                epicradle_runtime::RuntimeError::InvalidInput("missing `slug`".into())
            })?;
        let version = args
            .get("version")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok());
        self.canvas_read_payload(&slug, version)
            .map_err(map_tool_err)
    }

    pub(crate) fn coord_canvas_create(
        &self,
        bot_slug: &str,
        args: &Value,
    ) -> Result<Value, epicradle_runtime::RuntimeError> {
        self.canvas_create_op(bot_slug, args).map_err(map_tool_err)
    }

    pub(crate) fn coord_canvas_update(
        &self,
        bot_slug: &str,
        args: &Value,
    ) -> Result<Value, epicradle_runtime::RuntimeError> {
        let slug = args
            .get("slug")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                epicradle_runtime::RuntimeError::InvalidInput("missing `slug`".into())
            })?;
        self.canvas_update_op(bot_slug, &slug, args)
            .map_err(map_tool_err)
    }

    pub(crate) fn coord_canvas_set_data(
        &self,
        bot_slug: &str,
        args: &Value,
    ) -> Result<Value, epicradle_runtime::RuntimeError> {
        let slug = args
            .get("slug")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                epicradle_runtime::RuntimeError::InvalidInput("missing `slug`".into())
            })?;
        let data = args.get("data").ok_or_else(|| {
            epicradle_runtime::RuntimeError::InvalidInput("missing `data`".into())
        })?;
        let replace = args
            .get("replace")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        self.canvas_set_data_op(bot_slug, &slug, data, replace)
            .map_err(map_tool_err)
    }

    pub(crate) fn coord_schedule_list(&self, bot_slug: Option<String>, args: &Value) -> Value {
        let filter = args
            .get("bot")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .or(bot_slug);
        self.schedule_list_payload(filter.as_deref())
    }

    pub(crate) fn coord_schedule_create(
        &self,
        bot_slug: &str,
        args: &Value,
    ) -> Result<Value, epicradle_runtime::RuntimeError> {
        self.schedule_create_op(bot_slug, args)
            .map_err(map_tool_err)
    }

    pub(crate) fn coord_schedule_update(
        &self,
        bot_slug: &str,
        args: &Value,
    ) -> Result<Value, epicradle_runtime::RuntimeError> {
        let id = args
            .get("schedule_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                epicradle_runtime::RuntimeError::InvalidInput("missing `schedule_id`".into())
            })?;
        self.schedule_update_op(bot_slug, id, args)
            .map_err(map_tool_err)
    }

    pub(crate) fn coord_schedule_delete(
        &self,
        bot_slug: &str,
        args: &Value,
    ) -> Result<Value, epicradle_runtime::RuntimeError> {
        let id = args
            .get("schedule_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                epicradle_runtime::RuntimeError::InvalidInput("missing `schedule_id`".into())
            })?;
        self.schedule_delete_op(bot_slug, id).map_err(map_tool_err)
    }

    pub(crate) fn coord_bot_todo_list(&self, bot_slug: &str, args: &Value) -> Value {
        let include_done = args
            .get("include_done")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        self.bot_todos_payload(bot_slug, include_done)
    }

    pub(crate) fn coord_bot_todo_add(
        &self,
        bot_slug: &str,
        args: &Value,
    ) -> Result<Value, epicradle_runtime::RuntimeError> {
        self.bot_todo_add_op(bot_slug, args).map_err(map_tool_err)
    }

    pub(crate) async fn coord_bot_todo_update(
        &self,
        bot_slug: &str,
        args: &Value,
    ) -> Result<Value, epicradle_runtime::RuntimeError> {
        let id = args
            .get("todo_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                epicradle_runtime::RuntimeError::InvalidInput("missing `todo_id`".into())
            })?;
        self.bot_todo_update_op(bot_slug, id, args)
            .await
            .map_err(map_tool_err)
    }

    pub(crate) fn coord_bot_todo_delete(
        &self,
        bot_slug: &str,
        args: &Value,
    ) -> Result<Value, epicradle_runtime::RuntimeError> {
        let id = args
            .get("todo_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                epicradle_runtime::RuntimeError::InvalidInput("missing `todo_id`".into())
            })?;
        self.bot_todo_delete_op(bot_slug, id).map_err(map_tool_err)
    }

    pub(crate) fn coord_bot_playbook_update(
        &self,
        bot_slug: &str,
        args: &Value,
    ) -> Result<Value, epicradle_runtime::RuntimeError> {
        let pb = args
            .get("playbook")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                epicradle_runtime::RuntimeError::InvalidInput("missing `playbook`".into())
            })?;
        self.bot_playbook_update_op(bot_slug, pb)
            .map_err(map_tool_err)
    }

    /// Formats a brief digest of playbook, open todos, active schedules, and canvases for system prompts.
    pub(crate) fn workspace_prompt_digests(
        &self,
        bot_slug: &str,
    ) -> (Option<String>, Vec<String>, Vec<String>, Vec<String>) {
        let (playbook, open_todos) = {
            let ws = lock(&self.workspace);
            let pb = ws.playbooks.get(bot_slug).cloned();
            let todos: Vec<String> = ws
                .todos
                .iter()
                .filter(|t| t.bot_slug == bot_slug && !t.done)
                .take(10)
                .map(|t| {
                    let due = t
                        .due_at
                        .as_deref()
                        .map_or(String::new(), |d| format!(" (due {d})"));
                    let link = t
                        .linked_board_task_id
                        .as_deref()
                        .map_or(String::new(), |id| format!(" -> board `{id}`"));
                    format!("[{}] {}{}{}", t.priority.as_str(), t.title, due, link)
                })
                .collect();
            (pb, todos)
        };
        let schedules_digest: Vec<String> = {
            let scheds = lock(&self.schedules);
            scheds
                .schedules
                .iter()
                .filter(|s| s.bot_slug == bot_slug && s.enabled)
                .take(8)
                .map(|s| {
                    let mut line = format!("`{}` ({}) — {}", s.slug, s.trigger.label(), s.title);
                    if s.predicate_command.is_some() {
                        let _ = write!(line, " [Tier-1 zero-token]");
                    }
                    line
                })
                .collect()
        };
        let canvases_digest: Vec<String> = {
            let canvases = lock(&self.canvases);
            canvases
                .canvases
                .iter()
                .filter(|c| {
                    c.owner_bot == bot_slug || c.collaborators.iter().any(|col| col == bot_slug)
                })
                .take(8)
                .map(|c| format!("`{}` v{} — {}", c.slug, c.version, c.title))
                .collect()
        };
        (playbook, open_todos, schedules_digest, canvases_digest)
    }

    // -------------------------------------------------------------------------
    // Shared Cross-Project Swarm Knowledge
    // -------------------------------------------------------------------------

    /// Lists or searches cross-project Swarm Knowledge entries.
    #[must_use]
    pub fn knowledge_list_payload(
        &self,
        query: Option<&str>,
        tier: Option<&str>,
        project: Option<&str>,
    ) -> Value {
        let q = query
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let tier_filter = tier
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
            .map(|s| parse_knowledge_tier(Some(s)));
        let proj_filter = project
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty() && s != "all");

        let store = lock(&self.knowledge);
        let mut entries: Vec<SwarmKnowledgeEntry> = store
            .entries
            .iter()
            .filter(|e| tier_filter.is_none_or(|t| e.tier == t))
            .filter(|e| {
                proj_filter.as_deref().is_none_or(|pf| {
                    e.project_scope
                        .as_deref()
                        .is_none_or(|ps| ps.to_ascii_lowercase() == pf)
                })
            })
            .filter(|e| {
                q.as_deref().is_none_or(|needle| {
                    e.key.to_ascii_lowercase().contains(needle)
                        || e.content.to_ascii_lowercase().contains(needle)
                        || e.tags
                            .iter()
                            .any(|t| t.to_ascii_lowercase().contains(needle))
                })
            })
            .cloned()
            .collect();
        entries.sort_by_key(|a| std::cmp::Reverse(a.updated_at));
        json!({ "entries": entries, "total": entries.len() })
    }

    /// Records or updates a cross-project Swarm Knowledge entry under taint provenance rules.
    pub fn knowledge_record_op(
        &self,
        caller: &str,
        tainted: bool,
        args: &Value,
    ) -> Result<Value, (u16, String)> {
        let key = args
            .get("key")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .ok_or_else(|| (400, "knowledge_record requires non-empty `key`".to_owned()))?;
        let content = args
            .get("content")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .ok_or_else(|| {
                (
                    400,
                    "knowledge_record requires non-empty `content`".to_owned(),
                )
            })?;

        let tier = if args.get("tier").is_some() {
            parse_knowledge_tier(args.get("tier").and_then(Value::as_str))
        } else if tainted {
            SwarmKnowledgeTier::Hypothesis
        } else {
            SwarmKnowledgeTier::Verified
        };
        if tainted && tier != SwarmKnowledgeTier::Hypothesis {
            return Err((
                403,
                "tainted sessions may only record `hypothesis` knowledge entries; human or untainted verification is required before promoting to `verified` or `directive`".to_owned(),
            ));
        }

        let project_scope = args
            .get("project_scope")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let tags: Vec<String> = args
            .get("tags")
            .and_then(Value::as_array)
            .map_or_default(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect()
            });

        let now = Timestamp::now();
        let (saved_entry, entry_id) = {
            let mut store = lock(&self.knowledge);
            if let Some(existing) = store
                .entries
                .iter_mut()
                .find(|e| e.key.eq_ignore_ascii_case(&key) && e.project_scope == project_scope)
            {
                existing.content = content;
                existing.tier = tier;
                caller.clone_into(&mut existing.author_bot);
                existing.tags = tags;
                existing.tainted = existing.tainted || tainted;
                existing.updated_at = now;
                let cloned = existing.clone();
                let id = existing.id.clone();
                self.save_knowledge_locked(&store).map_err(|e| (500, e))?;
                (cloned, id)
            } else {
                let id = ulid::Ulid::generate().to_string();
                let entry = SwarmKnowledgeEntry {
                    id: id.clone(),
                    key,
                    content,
                    tier,
                    author_bot: caller.to_owned(),
                    project_scope,
                    tags,
                    tainted,
                    created_at: now,
                    updated_at: now,
                };
                store.entries.push(entry.clone());
                self.save_knowledge_locked(&store).map_err(|e| (500, e))?;
                (entry, id)
            }
        };
        self.projects
            .broadcast(WebBroadcastEvent::KnowledgeUpdated {
                entry_id,
                reason: "recorded".to_owned(),
            });
        Ok(json!({ "entry": saved_entry }))
    }

    /// Promotes a Swarm Knowledge entry to `verified` or `directive` (clears taint when operator-promoted).
    pub fn knowledge_promote_op(
        &self,
        id: &str,
        target_tier: SwarmKnowledgeTier,
    ) -> Result<Value, (u16, String)> {
        let (cloned, entry_id) = {
            let mut store = lock(&self.knowledge);
            let Some(entry) = store.entries.iter_mut().find(|e| e.id == id) else {
                return Err((404, format!("knowledge entry `{id}` not found")));
            };
            entry.tier = target_tier;
            entry.tainted = false;
            entry.updated_at = Timestamp::now();
            let cloned = entry.clone();
            let eid = entry.id.clone();
            self.save_knowledge_locked(&store).map_err(|e| (500, e))?;
            (cloned, eid)
        };
        self.projects
            .broadcast(WebBroadcastEvent::KnowledgeUpdated {
                entry_id,
                reason: "promoted".to_owned(),
            });
        Ok(json!({ "entry": cloned }))
    }

    /// Deletes a Swarm Knowledge entry by ULID.
    pub fn knowledge_delete_op(&self, id: &str) -> Result<Value, (u16, String)> {
        {
            let mut store = lock(&self.knowledge);
            let before = store.entries.len();
            store.entries.retain(|e| e.id != id);
            if store.entries.len() == before {
                return Err((404, format!("knowledge entry `{id}` not found")));
            }
            self.save_knowledge_locked(&store).map_err(|e| (500, e))?;
        }
        self.projects
            .broadcast(WebBroadcastEvent::KnowledgeUpdated {
                entry_id: id.to_owned(),
                reason: "deleted".to_owned(),
            });
        Ok(json!({ "deleted": id }))
    }

    /// Formats concise top `directive` / `verified` cross-project knowledge items for Bot & Worker prompts.
    #[must_use]
    pub(crate) fn knowledge_prompt_digest(&self, project_hint: Option<&str>) -> Vec<String> {
        let store = lock(&self.knowledge);
        let mut candidates: Vec<&SwarmKnowledgeEntry> = store
            .entries
            .iter()
            .filter(|e| {
                matches!(
                    e.tier,
                    SwarmKnowledgeTier::Directive | SwarmKnowledgeTier::Verified
                )
            })
            .filter(|e| {
                project_hint.is_none_or(|ph| {
                    e.project_scope
                        .as_deref()
                        .is_none_or(|ps| ps.eq_ignore_ascii_case(ph))
                })
            })
            .collect();
        candidates.sort_by(|a, b| {
            let rank = |t: SwarmKnowledgeTier| match t {
                SwarmKnowledgeTier::Directive => 0_u8,
                SwarmKnowledgeTier::Verified => 1,
                SwarmKnowledgeTier::Hypothesis => 2,
            };
            rank(a.tier)
                .cmp(&rank(b.tier))
                .then(b.updated_at.cmp(&a.updated_at))
        });
        candidates
            .into_iter()
            .take(8)
            .map(|e| {
                let scope = e
                    .project_scope
                    .as_deref()
                    .map_or_else(String::new, |p| format!(" [{p}]"));
                format!("[{}]{} `{}`: {}", e.tier.as_str(), scope, e.key, e.content)
            })
            .collect()
    }

    pub(crate) fn coord_knowledge_query(&self, args: &Value) -> Value {
        let query = args.get("query").and_then(Value::as_str);
        let tier = args.get("tier").and_then(Value::as_str);
        let project = args.get("project").and_then(Value::as_str);
        self.knowledge_list_payload(query, tier, project)
    }

    pub(crate) fn coord_knowledge_record(
        &self,
        bot_slug: &str,
        tainted: bool,
        args: &Value,
    ) -> Result<Value, epicradle_runtime::RuntimeError> {
        self.knowledge_record_op(bot_slug, tainted, args)
            .map_err(map_tool_err)
    }
}
