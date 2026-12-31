//! SQLite persistence methods for crash-resumable `MissionRecord`s, 2-tier `ScheduleRecord`s,
//! and deduplicated `TriggerRunRecord`s.

use std::str::FromStr;

use epicradle_types::{
    ArtifactId, AttentionLevel, BlobHash, CrewmateId, MissionConfig, MissionId, MissionRecord,
    MissionStatus, ScheduleId, ScheduleRecord, ScheduleStatus, SessionId, TriggerKind,
    TriggerRunId, TriggerRunOutcome, TriggerRunRecord, VerificationReceipt,
};
use jiff::Timestamp;
use rusqlite::{OptionalExtension, Row, params};
use serde_json::Value;

use crate::event_store::{EventStore, StorageError};
use crate::secrets::SecretKind;

impl EventStore {
    /// Persists a new [`MissionRecord`].
    pub fn insert_mission(&mut self, record: &MissionRecord) -> Result<(), StorageError> {
        let config_json = serde_json::to_string(&record.config)?;
        let dag_json = serde_json::to_string(&record.dag_json)?;
        let receipts_json = serde_json::to_string(&record.verification_receipts)?;
        self.conn.execute(
            "INSERT INTO missions (
                id, slug, title, goal, session_id, crewmate_id, status,
                config_json, dag_json, receipts_json, artifact_id, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                record.id.to_string(),
                record.slug,
                record.title,
                record.goal,
                record.session_id.to_string(),
                record.crewmate_id.map(|c| c.to_string()),
                mission_status_str(record.status),
                config_json,
                dag_json,
                receipts_json,
                record.artifact_id.map(|a| a.to_string()),
                record.created_at.to_string(),
                record.updated_at.to_string(),
            ],
        )?;
        Ok(())
    }

    /// Save an operator edit only if the checkpoint displayed to them is still current.
    pub fn edit_mission(&mut self, record: &MissionRecord) -> Result<bool, StorageError> {
        Ok(self.conn.execute(
            "UPDATE missions SET title=?1, goal=?2, config_json=?3, dag_json=?4, status=?5, updated_at=?6
             WHERE id=?7 AND updated_at=?8 AND status!='running'",
            params![record.title, record.goal, serde_json::to_string(&record.config)?,
                serde_json::to_string(&record.dag_json)?, mission_status_str(record.status),
                Timestamp::now().to_string(), record.id.to_string(), record.updated_at.to_string()],
        )? == 1)
    }

    /// Loads a [`MissionRecord`] by [`MissionId`].
    pub fn get_mission(&self, id: &MissionId) -> Result<Option<MissionRecord>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, slug, title, goal, session_id, crewmate_id, status,
                    config_json, dag_json, receipts_json, artifact_id, created_at, updated_at
             FROM missions WHERE id = ?1",
        )?;
        let row = stmt
            .query_row(params![id.to_string()], row_to_mission)
            .optional()?;
        row.transpose()
    }

    /// Loads a [`MissionRecord`] by its unique lowercase `slug`.
    pub fn get_mission_by_slug(&self, slug: &str) -> Result<Option<MissionRecord>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, slug, title, goal, session_id, crewmate_id, status,
                    config_json, dag_json, receipts_json, artifact_id, created_at, updated_at
             FROM missions WHERE slug = ?1",
        )?;
        let row = stmt.query_row(params![slug], row_to_mission).optional()?;
        row.transpose()
    }

    /// Lists [`MissionRecord`]s filtered optionally by [`MissionStatus`], newest first.
    pub fn list_missions(
        &self,
        status: Option<MissionStatus>,
        limit: usize,
    ) -> Result<Vec<MissionRecord>, StorageError> {
        let mut out = Vec::new();
        if let Some(st) = status {
            let mut stmt = self.conn.prepare(
                "SELECT id, slug, title, goal, session_id, crewmate_id, status,
                        config_json, dag_json, receipts_json, artifact_id, created_at, updated_at
                 FROM missions WHERE status = ?1
                 ORDER BY updated_at DESC, id DESC LIMIT ?2",
            )?;
            let rows = stmt.query_map(
                params![mission_status_str(st), limit as i64],
                row_to_mission,
            )?;
            for row in rows {
                out.push(row??);
            }
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT id, slug, title, goal, session_id, crewmate_id, status,
                        config_json, dag_json, receipts_json, artifact_id, created_at, updated_at
                 FROM missions
                 ORDER BY updated_at DESC, id DESC LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit as i64], row_to_mission)?;
            for row in rows {
                out.push(row??);
            }
        }
        Ok(out)
    }

    /// Atomically checkpoints mission status, DAG state, verification receipts, and optional
    /// published artifact ID to SQLite WAL.
    pub fn update_mission_checkpoint(
        &mut self,
        id: &MissionId,
        status: MissionStatus,
        dag_json: &Value,
        receipts: &[VerificationReceipt],
        artifact_id: Option<ArtifactId>,
    ) -> Result<MissionRecord, StorageError> {
        let now = Timestamp::now().to_string();
        let dag_str = serde_json::to_string(dag_json)?;
        let receipts_str = serde_json::to_string(receipts)?;
        let updated = self.conn.execute(
            "UPDATE missions
             SET status = ?1, dag_json = ?2, receipts_json = ?3, artifact_id = ?4, updated_at = ?5
             WHERE id = ?6 AND status != 'archived'",
            params![
                mission_status_str(status),
                dag_str,
                receipts_str,
                artifact_id.map(|a| a.to_string()),
                now,
                id.to_string(),
            ],
        )?;
        if updated == 0 {
            return Err(StorageError::NotFound(id.to_string()));
        }
        self.get_mission(id)?
            .ok_or_else(|| StorageError::NotFound(id.to_string()))
    }

    /// Persists a newly registered [`ScheduleRecord`] alongside an optional isolated `webhook_secret`
    /// that is never serialized into [`ScheduleRecord`] or event logs.
    pub fn insert_schedule(
        &mut self,
        record: &ScheduleRecord,
        webhook_secret: Option<&str>,
    ) -> Result<(), StorageError> {
        let trigger_json = serde_json::to_string(&record.trigger)?;
        let id = record.id.to_string();
        self.write_with_secret(
            SecretKind::Webhook,
            webhook_secret,
            || Ok(id.clone()),
            |conn, _id, column| {
                conn.execute(
            "INSERT INTO schedules (
                id, slug, title, trigger_json, crewmate_id, session_id, predicate_command,
                prompt_template, attention, max_budget_usd, taint_on_fire, status,
                last_state_hash, consecutive_failures, last_fired_at, next_run_at,
                webhook_secret, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
            params![
                record.id.to_string(),
                record.slug,
                record.title,
                trigger_json,
                record.crewmate_id.map(|c| c.to_string()),
                record.session_id.to_string(),
                record.predicate_command,
                record.prompt_template,
                attention_str(record.attention),
                record.max_budget_usd,
                i64::from(record.taint_on_fire),
                schedule_status_str(record.status),
                record.last_state_hash.as_ref().map(BlobHash::as_str),
                i64::from(record.consecutive_failures),
                record.last_fired_at.map(|t| t.to_string()),
                record.next_run_at.map(|t| t.to_string()),
                column,
                record.created_at.to_string(),
                record.updated_at.to_string(),
            ],
        ).map(|_| ())
            },
        )
    }

    /// Loads a [`ScheduleRecord`] by [`ScheduleId`].
    pub fn get_schedule(&self, id: &ScheduleId) -> Result<Option<ScheduleRecord>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, slug, title, trigger_json, crewmate_id, session_id, predicate_command,
                    prompt_template, attention, max_budget_usd, taint_on_fire, status,
                    last_state_hash, consecutive_failures, last_fired_at, next_run_at,
                    created_at, updated_at
             FROM schedules WHERE id = ?1",
        )?;
        let row = stmt
            .query_row(params![id.to_string()], row_to_schedule)
            .optional()?;
        row.transpose()
    }

    /// Loads a [`ScheduleRecord`] by its unique lowercase `slug`.
    pub fn get_schedule_by_slug(&self, slug: &str) -> Result<Option<ScheduleRecord>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, slug, title, trigger_json, crewmate_id, session_id, predicate_command,
                    prompt_template, attention, max_budget_usd, taint_on_fire, status,
                    last_state_hash, consecutive_failures, last_fired_at, next_run_at,
                    created_at, updated_at
             FROM schedules WHERE slug = ?1",
        )?;
        let row = stmt.query_row(params![slug], row_to_schedule).optional()?;
        row.transpose()
    }

    /// Retrieves the isolated HMAC webhook secret stored for `id`, if configured.
    ///
    /// Fails when the secret is in the OS keyring and the entry is missing.
    pub fn get_schedule_webhook_secret(
        &self,
        id: &ScheduleId,
    ) -> Result<Option<String>, StorageError> {
        self.read_secret(SecretKind::Webhook, &id.to_string(), false)
    }

    /// Lists registered [`ScheduleRecord`]s filtered optionally by [`ScheduleStatus`].
    pub fn list_schedules(
        &self,
        status: Option<ScheduleStatus>,
    ) -> Result<Vec<ScheduleRecord>, StorageError> {
        let mut out = Vec::new();
        if let Some(st) = status {
            let mut stmt = self.conn.prepare(
                "SELECT id, slug, title, trigger_json, crewmate_id, session_id, predicate_command,
                        prompt_template, attention, max_budget_usd, taint_on_fire, status,
                        last_state_hash, consecutive_failures, last_fired_at, next_run_at,
                        created_at, updated_at
                 FROM schedules WHERE status = ?1
                 ORDER BY updated_at DESC, id DESC",
            )?;
            let rows = stmt.query_map(params![schedule_status_str(st)], row_to_schedule)?;
            for row in rows {
                out.push(row??);
            }
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT id, slug, title, trigger_json, crewmate_id, session_id, predicate_command,
                        prompt_template, attention, max_budget_usd, taint_on_fire, status,
                        last_state_hash, consecutive_failures, last_fired_at, next_run_at,
                        created_at, updated_at
                 FROM schedules
                 ORDER BY updated_at DESC, id DESC",
            )?;
            let rows = stmt.query_map([], row_to_schedule)?;
            for row in rows {
                out.push(row??);
            }
        }
        Ok(out)
    }

    /// Returns all active schedules whose `next_run_at <= now`.
    pub fn list_due_schedules(&self, now: Timestamp) -> Result<Vec<ScheduleRecord>, StorageError> {
        let active = self.list_schedules(Some(ScheduleStatus::Active))?;
        Ok(active
            .into_iter()
            .filter(|s| s.next_run_at.is_some_and(|next| next <= now))
            .collect())
    }

    /// Updates a schedule's operational [`ScheduleStatus`].
    pub fn set_schedule_status(
        &mut self,
        id: &ScheduleId,
        status: ScheduleStatus,
    ) -> Result<ScheduleRecord, StorageError> {
        let now = Timestamp::now().to_string();
        let updated = self.conn.execute(
            "UPDATE schedules SET status = ?1, updated_at = ?2 WHERE id = ?3",
            params![schedule_status_str(status), now, id.to_string()],
        )?;
        if updated == 0 {
            return Err(StorageError::NotFound(id.to_string()));
        }
        self.get_schedule(id)?
            .ok_or_else(|| StorageError::NotFound(id.to_string()))
    }

    /// Updates schedule state hash, failure backoff counter, `last_fired_at`, and `next_run_at`
    /// after one Tier-1/Tier-2 evaluation.
    pub fn update_schedule_after_eval(
        &mut self,
        id: &ScheduleId,
        last_state_hash: Option<&BlobHash>,
        consecutive_failures: u32,
        last_fired_at: Option<Timestamp>,
        next_run_at: Option<Timestamp>,
    ) -> Result<ScheduleRecord, StorageError> {
        let now = Timestamp::now().to_string();
        let updated = self.conn.execute(
            "UPDATE schedules
             SET last_state_hash = ?1, consecutive_failures = ?2,
                 last_fired_at = COALESCE(?3, last_fired_at),
                 next_run_at = ?4, updated_at = ?5
             WHERE id = ?6",
            params![
                last_state_hash.map(BlobHash::as_str),
                i64::from(consecutive_failures),
                last_fired_at.map(|t| t.to_string()),
                next_run_at.map(|t| t.to_string()),
                now,
                id.to_string(),
            ],
        )?;
        if updated == 0 {
            return Err(StorageError::NotFound(id.to_string()));
        }
        self.get_schedule(id)?
            .ok_or_else(|| StorageError::NotFound(id.to_string()))
    }

    /// Inserts a [`TriggerRunRecord`]. Returns a SQLite unique constraint error if an identical
    /// `(schedule_id, idempotency_key)` already exists.
    pub fn insert_trigger_run(&mut self, run: &TriggerRunRecord) -> Result<(), StorageError> {
        self.conn.execute(
            "INSERT INTO trigger_runs (
                id, schedule_id, idempotency_key, outcome, llm_invoked, tainted,
                state_hash, summary, duration_ms, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                run.id.to_string(),
                run.schedule_id.to_string(),
                run.idempotency_key,
                trigger_outcome_str(run.outcome),
                i64::from(run.llm_invoked),
                i64::from(run.tainted),
                run.state_hash.as_ref().map(BlobHash::as_str),
                run.summary,
                run.duration_ms as i64,
                run.created_at.to_string(),
            ],
        )?;
        Ok(())
    }

    /// Returns `true` when `schedule_id` already recorded a trigger run with `idempotency_key`.
    pub fn has_trigger_idempotency_key(
        &self,
        schedule_id: &ScheduleId,
        key: &str,
    ) -> Result<bool, StorageError> {
        let exists: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM trigger_runs WHERE schedule_id = ?1 AND idempotency_key = ?2",
                params![schedule_id.to_string(), key],
                |row| row.get(0),
            )
            .optional()?;
        Ok(exists.is_some())
    }

    /// Lists trigger evaluation / webhook runs for `schedule_id`, newest first.
    pub fn list_trigger_runs(
        &self,
        schedule_id: &ScheduleId,
        limit: usize,
    ) -> Result<Vec<TriggerRunRecord>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, schedule_id, idempotency_key, outcome, llm_invoked, tainted,
                    state_hash, summary, duration_ms, created_at
             FROM trigger_runs
             WHERE schedule_id = ?1
             ORDER BY created_at DESC, id DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(
            params![schedule_id.to_string(), limit as i64],
            row_to_trigger_run,
        )?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }
}

fn parse_ts(raw: &str) -> Result<Timestamp, StorageError> {
    raw.parse()
        .map_err(|e: jiff::Error| StorageError::CorruptData(e.to_string()))
}

fn row_to_mission(row: &Row<'_>) -> rusqlite::Result<Result<MissionRecord, StorageError>> {
    let id_str: String = row.get(0)?;
    let slug: String = row.get(1)?;
    let title: String = row.get(2)?;
    let goal: String = row.get(3)?;
    let session_str: String = row.get(4)?;
    let crewmate_str: Option<String> = row.get(5)?;
    let status_str: String = row.get(6)?;
    let config_json_str: String = row.get(7)?;
    let dag_json_str: String = row.get(8)?;
    let receipts_json_str: String = row.get(9)?;
    let artifact_str: Option<String> = row.get(10)?;
    let created_str: String = row.get(11)?;
    let updated_str: String = row.get(12)?;

    let parsed = (|| -> Result<MissionRecord, StorageError> {
        let config: MissionConfig = serde_json::from_str(&config_json_str)?;
        let dag_json: Value = serde_json::from_str(&dag_json_str)?;
        let verification_receipts: Vec<VerificationReceipt> =
            serde_json::from_str(&receipts_json_str)?;
        Ok(MissionRecord {
            id: MissionId::from_str(&id_str)
                .map_err(|e| StorageError::CorruptData(e.to_string()))?,
            slug,
            title,
            goal,
            session_id: SessionId::from_str(&session_str)
                .map_err(|e| StorageError::CorruptData(e.to_string()))?,
            crewmate_id: crewmate_str
                .map(|s| CrewmateId::from_str(&s))
                .transpose()
                .map_err(|e| StorageError::CorruptData(e.to_string()))?,
            status: parse_mission_status(&status_str)?,
            config,
            dag_json,
            verification_receipts,
            artifact_id: artifact_str
                .map(|s| ArtifactId::from_str(&s))
                .transpose()
                .map_err(|e| StorageError::CorruptData(e.to_string()))?,
            created_at: parse_ts(&created_str)?,
            updated_at: parse_ts(&updated_str)?,
        })
    })();
    Ok(parsed)
}

fn row_to_schedule(row: &Row<'_>) -> rusqlite::Result<Result<ScheduleRecord, StorageError>> {
    let id_str: String = row.get(0)?;
    let slug: String = row.get(1)?;
    let title: String = row.get(2)?;
    let trigger_json_str: String = row.get(3)?;
    let crewmate_str: Option<String> = row.get(4)?;
    let session_str: String = row.get(5)?;
    let predicate_command: Option<String> = row.get(6)?;
    let prompt_template: String = row.get(7)?;
    let attention_str: String = row.get(8)?;
    let max_budget_usd: Option<f64> = row.get(9)?;
    let taint_on_fire: i64 = row.get(10)?;
    let status_str: String = row.get(11)?;
    let last_state_hash_str: Option<String> = row.get(12)?;
    let consecutive_failures: i64 = row.get(13)?;
    let last_fired_str: Option<String> = row.get(14)?;
    let next_run_str: Option<String> = row.get(15)?;
    let created_str: String = row.get(16)?;
    let updated_str: String = row.get(17)?;

    let parsed = (|| -> Result<ScheduleRecord, StorageError> {
        let trigger: TriggerKind = serde_json::from_str(&trigger_json_str)?;
        Ok(ScheduleRecord {
            id: ScheduleId::from_str(&id_str)
                .map_err(|e| StorageError::CorruptData(e.to_string()))?,
            slug,
            title,
            trigger,
            crewmate_id: crewmate_str
                .map(|s| CrewmateId::from_str(&s))
                .transpose()
                .map_err(|e| StorageError::CorruptData(e.to_string()))?,
            session_id: SessionId::from_str(&session_str)
                .map_err(|e| StorageError::CorruptData(e.to_string()))?,
            predicate_command,
            prompt_template,
            attention: parse_attention(&attention_str)?,
            max_budget_usd,
            taint_on_fire: taint_on_fire != 0,
            status: parse_schedule_status(&status_str)?,
            last_state_hash: last_state_hash_str
                .map(|s| BlobHash::from_str(&s))
                .transpose()
                .map_err(|e| StorageError::CorruptData(e.to_string()))?,
            consecutive_failures: consecutive_failures.max(0) as u32,
            last_fired_at: last_fired_str.as_deref().map(parse_ts).transpose()?,
            next_run_at: next_run_str.as_deref().map(parse_ts).transpose()?,
            created_at: parse_ts(&created_str)?,
            updated_at: parse_ts(&updated_str)?,
        })
    })();
    Ok(parsed)
}

fn row_to_trigger_run(row: &Row<'_>) -> rusqlite::Result<Result<TriggerRunRecord, StorageError>> {
    let id_str: String = row.get(0)?;
    let schedule_str: String = row.get(1)?;
    let idempotency_key: Option<String> = row.get(2)?;
    let outcome_str: String = row.get(3)?;
    let llm_invoked: i64 = row.get(4)?;
    let tainted: i64 = row.get(5)?;
    let state_hash_str: Option<String> = row.get(6)?;
    let summary: String = row.get(7)?;
    let duration_ms: i64 = row.get(8)?;
    let created_str: String = row.get(9)?;

    let parsed = (|| -> Result<TriggerRunRecord, StorageError> {
        Ok(TriggerRunRecord {
            id: TriggerRunId::from_str(&id_str)
                .map_err(|e| StorageError::CorruptData(e.to_string()))?,
            schedule_id: ScheduleId::from_str(&schedule_str)
                .map_err(|e| StorageError::CorruptData(e.to_string()))?,
            idempotency_key,
            outcome: parse_trigger_outcome(&outcome_str)?,
            llm_invoked: llm_invoked != 0,
            tainted: tainted != 0,
            state_hash: state_hash_str
                .map(|s| BlobHash::from_str(&s))
                .transpose()
                .map_err(|e| StorageError::CorruptData(e.to_string()))?,
            summary,
            duration_ms: duration_ms.max(0) as u64,
            created_at: parse_ts(&created_str)?,
        })
    })();
    Ok(parsed)
}

const fn mission_status_str(status: MissionStatus) -> &'static str {
    match status {
        MissionStatus::Pending => "pending",
        MissionStatus::Running => "running",
        MissionStatus::Paused => "paused",
        MissionStatus::Completed => "completed",
        MissionStatus::Failed => "failed",
        MissionStatus::Cancelled => "cancelled",
        MissionStatus::Archived => "archived",
    }
}

fn parse_mission_status(raw: &str) -> Result<MissionStatus, StorageError> {
    match raw {
        "pending" => Ok(MissionStatus::Pending),
        "running" => Ok(MissionStatus::Running),
        "paused" => Ok(MissionStatus::Paused),
        "completed" => Ok(MissionStatus::Completed),
        "failed" => Ok(MissionStatus::Failed),
        "cancelled" => Ok(MissionStatus::Cancelled),
        "archived" => Ok(MissionStatus::Archived),
        other => Err(StorageError::CorruptData(format!(
            "invalid mission status `{other}`"
        ))),
    }
}

const fn attention_str(level: AttentionLevel) -> &'static str {
    match level {
        AttentionLevel::Silent => "silent",
        AttentionLevel::Digest => "digest",
        AttentionLevel::ActionRequired => "action_required",
        AttentionLevel::Urgent => "urgent",
    }
}

fn parse_attention(raw: &str) -> Result<AttentionLevel, StorageError> {
    match raw {
        "silent" => Ok(AttentionLevel::Silent),
        "digest" => Ok(AttentionLevel::Digest),
        "action_required" => Ok(AttentionLevel::ActionRequired),
        "urgent" => Ok(AttentionLevel::Urgent),
        other => Err(StorageError::CorruptData(format!(
            "invalid attention level `{other}`"
        ))),
    }
}

const fn schedule_status_str(status: ScheduleStatus) -> &'static str {
    match status {
        ScheduleStatus::Active => "active",
        ScheduleStatus::Paused => "paused",
        ScheduleStatus::Disabled => "disabled",
    }
}

fn parse_schedule_status(raw: &str) -> Result<ScheduleStatus, StorageError> {
    match raw {
        "active" => Ok(ScheduleStatus::Active),
        "paused" => Ok(ScheduleStatus::Paused),
        "disabled" => Ok(ScheduleStatus::Disabled),
        other => Err(StorageError::CorruptData(format!(
            "invalid schedule status `{other}`"
        ))),
    }
}

const fn trigger_outcome_str(outcome: TriggerRunOutcome) -> &'static str {
    match outcome {
        TriggerRunOutcome::SkippedNoChange => "skipped_no_change",
        TriggerRunOutcome::Fired => "fired",
        TriggerRunOutcome::Deduplicated => "deduplicated",
        TriggerRunOutcome::DeniedInvalidSignature => "denied_invalid_signature",
        TriggerRunOutcome::Failed => "failed",
    }
}

fn parse_trigger_outcome(raw: &str) -> Result<TriggerRunOutcome, StorageError> {
    match raw {
        "skipped_no_change" => Ok(TriggerRunOutcome::SkippedNoChange),
        "fired" => Ok(TriggerRunOutcome::Fired),
        "deduplicated" => Ok(TriggerRunOutcome::Deduplicated),
        "denied_invalid_signature" => Ok(TriggerRunOutcome::DeniedInvalidSignature),
        "failed" => Ok(TriggerRunOutcome::Failed),
        other => Err(StorageError::CorruptData(format!(
            "invalid trigger outcome `{other}`"
        ))),
    }
}
