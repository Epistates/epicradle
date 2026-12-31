//! SQLite persistence methods for Crewmates, provenance-tiered `MemoryFact` records,
//! proof-carrying CAS Artifacts, and cross-surface `ActionCard` records.

use std::path::{Component, Path, PathBuf};
use std::str::FromStr;

use epicradle_types::{
    ActionCard, ActionCardKind, ActionCardStatus, ArtifactId, ArtifactKind, ArtifactProvenance,
    ArtifactRecord, AttentionLevel, BlobHash, CardActionOption, CardId, CrewmateId, CrewmateRecord,
    CrewmateStatus, MemoryFact, MemoryFactId, MemoryFactStatus, MemoryTier, SessionId, TrustLevel,
};
use jiff::Timestamp;
use rusqlite::{OptionalExtension, Row, TransactionBehavior, params};

use crate::event_store::{EventStore, StorageError};

impl EventStore {
    /// Persists a newly registered [`CrewmateRecord`].
    pub fn insert_crewmate(&mut self, record: &CrewmateRecord) -> Result<(), StorageError> {
        self.conn.execute(
            "INSERT INTO crewmates (
                id, slug, display_name, role, workspace, front_desk_session_id,
                model, daily_budget_usd, harness_overlay, status, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                record.id.to_string(),
                record.slug,
                record.display_name,
                record.role,
                record.workspace.to_string_lossy().into_owned(),
                record.front_desk_session_id.to_string(),
                record.model,
                record.daily_budget_usd,
                record.harness_overlay,
                crewmate_status_str(record.status),
                record.created_at.to_string(),
                record.updated_at.to_string(),
            ],
        )?;
        Ok(())
    }

    /// Loads a [`CrewmateRecord`] by its [`CrewmateId`].
    pub fn get_crewmate(&self, id: &CrewmateId) -> Result<Option<CrewmateRecord>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, slug, display_name, role, workspace, front_desk_session_id,
                    model, daily_budget_usd, harness_overlay, status, created_at, updated_at
             FROM crewmates WHERE id = ?1",
        )?;
        let row = stmt
            .query_row(params![id.to_string()], row_to_crewmate)
            .optional()?;
        row.transpose()
    }

    /// Loads a [`CrewmateRecord`] by its unique lowercase `slug`.
    pub fn get_crewmate_by_slug(&self, slug: &str) -> Result<Option<CrewmateRecord>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, slug, display_name, role, workspace, front_desk_session_id,
                    model, daily_budget_usd, harness_overlay, status, created_at, updated_at
             FROM crewmates WHERE slug = ?1",
        )?;
        let row = stmt.query_row(params![slug], row_to_crewmate).optional()?;
        row.transpose()
    }

    /// Loads the [`CrewmateRecord`] whose `front_desk_session_id` matches `session_id`, if any.
    pub fn get_crewmate_by_session(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<CrewmateRecord>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, slug, display_name, role, workspace, front_desk_session_id,
                    model, daily_budget_usd, harness_overlay, status, created_at, updated_at
             FROM crewmates WHERE front_desk_session_id = ?1",
        )?;
        let row = stmt
            .query_row(params![session_id.to_string()], row_to_crewmate)
            .optional()?;
        row.transpose()
    }

    /// Returns the crewmate whose team `session_id` belongs to: the crewmate it is the front desk
    /// of, or the one whose front-desk session is its root, or the one named by its
    /// `crewmate_id`. Child, subagent and worker sessions resolve to their crewmate here, which
    /// [`Self::get_crewmate_by_session`] does not do.
    pub fn crewmate_owning_session(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<CrewmateRecord>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT c.id, c.slug, c.display_name, c.role, c.workspace, c.front_desk_session_id,
                    c.model, c.daily_budget_usd, c.harness_overlay, c.status, c.created_at, c.updated_at
             FROM crewmates c
             WHERE c.front_desk_session_id = ?1
                OR c.front_desk_session_id = (SELECT root_session_id FROM sessions WHERE id = ?1)
                OR c.id = (SELECT crewmate_id FROM sessions WHERE id = ?1)
             ORDER BY (c.front_desk_session_id = ?1) DESC
             LIMIT 1",
        )?;
        let row = stmt
            .query_row(params![session_id.to_string()], row_to_crewmate)
            .optional()?;
        row.transpose()
    }

    /// Lists registered [`CrewmateRecord`]s ordered by most recently updated.
    pub fn list_crewmates(
        &self,
        status: Option<CrewmateStatus>,
    ) -> Result<Vec<CrewmateRecord>, StorageError> {
        let mut out = Vec::new();
        if let Some(st) = status {
            let mut stmt = self.conn.prepare(
                "SELECT id, slug, display_name, role, workspace, front_desk_session_id,
                        model, daily_budget_usd, harness_overlay, status, created_at, updated_at
                 FROM crewmates WHERE status = ?1
                 ORDER BY updated_at DESC, id DESC",
            )?;
            let rows = stmt.query_map(params![crewmate_status_str(st)], row_to_crewmate)?;
            for row in rows {
                out.push(row??);
            }
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT id, slug, display_name, role, workspace, front_desk_session_id,
                        model, daily_budget_usd, harness_overlay, status, created_at, updated_at
                 FROM crewmates
                 ORDER BY updated_at DESC, id DESC",
            )?;
            let rows = stmt.query_map([], row_to_crewmate)?;
            for row in rows {
                out.push(row??);
            }
        }
        Ok(out)
    }

    /// Updates a Crewmate's operational [`CrewmateStatus`] and returns the updated record.
    pub fn set_crewmate_status(
        &mut self,
        id: &CrewmateId,
        status: CrewmateStatus,
    ) -> Result<CrewmateRecord, StorageError> {
        let now = Timestamp::now().to_string();
        let updated = self.conn.execute(
            "UPDATE crewmates SET status = ?1, updated_at = ?2 WHERE id = ?3",
            params![crewmate_status_str(status), now, id.to_string()],
        )?;
        if updated == 0 {
            return Err(StorageError::NotFound(id.to_string()));
        }
        self.get_crewmate(id)?
            .ok_or_else(|| StorageError::NotFound(id.to_string()))
    }

    /// Inserts a new [`MemoryFact`].
    pub fn insert_memory_fact(&mut self, fact: &MemoryFact) -> Result<(), StorageError> {
        let paths_json = serde_json::to_string(&fact.linked_paths)?;
        self.conn.execute(
            "INSERT INTO memory_facts (
                id, crewmate_id, fact_key, content, tier, trust, status,
                source_session_id, source_seq, linked_paths_json, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                fact.id.to_string(),
                fact.crewmate_id.map(|c| c.to_string()),
                fact.key,
                fact.content,
                memory_tier_str(fact.tier),
                trust_level_str(fact.trust),
                memory_status_str(fact.status),
                fact.source_session_id.map(|s| s.to_string()),
                fact.source_seq.map(|s| s as i64),
                paths_json,
                fact.created_at.to_string(),
                fact.updated_at.to_string(),
            ],
        )?;
        Ok(())
    }

    /// Loads a [`MemoryFact`] by its [`MemoryFactId`].
    pub fn get_memory_fact(&self, id: &MemoryFactId) -> Result<Option<MemoryFact>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, crewmate_id, fact_key, content, tier, trust, status,
                    source_session_id, source_seq, linked_paths_json, created_at, updated_at
             FROM memory_facts WHERE id = ?1",
        )?;
        let row = stmt
            .query_row(params![id.to_string()], row_to_memory_fact)
            .optional()?;
        row.transpose()
    }

    /// Lists [`MemoryFact`]s filtered by optional `crewmate_id` and `status`.
    pub fn list_memory_facts(
        &self,
        crewmate_id: Option<CrewmateId>,
        status: Option<MemoryFactStatus>,
    ) -> Result<Vec<MemoryFact>, StorageError> {
        let mut out = Vec::new();
        match (crewmate_id, status) {
            (Some(cid), Some(st)) => {
                let mut stmt = self.conn.prepare(
                    "SELECT id, crewmate_id, fact_key, content, tier, trust, status,
                            source_session_id, source_seq, linked_paths_json, created_at, updated_at
                     FROM memory_facts
                     WHERE crewmate_id = ?1 AND status = ?2
                     ORDER BY updated_at DESC, id DESC",
                )?;
                let rows = stmt.query_map(
                    params![cid.to_string(), memory_status_str(st)],
                    row_to_memory_fact,
                )?;
                for row in rows {
                    out.push(row??);
                }
            }
            (Some(cid), None) => {
                let mut stmt = self.conn.prepare(
                    "SELECT id, crewmate_id, fact_key, content, tier, trust, status,
                            source_session_id, source_seq, linked_paths_json, created_at, updated_at
                     FROM memory_facts
                     WHERE crewmate_id = ?1
                     ORDER BY updated_at DESC, id DESC",
                )?;
                let rows = stmt.query_map(params![cid.to_string()], row_to_memory_fact)?;
                for row in rows {
                    out.push(row??);
                }
            }
            (None, Some(st)) => {
                let mut stmt = self.conn.prepare(
                    "SELECT id, crewmate_id, fact_key, content, tier, trust, status,
                            source_session_id, source_seq, linked_paths_json, created_at, updated_at
                     FROM memory_facts
                     WHERE status = ?1
                     ORDER BY updated_at DESC, id DESC",
                )?;
                let rows = stmt.query_map(params![memory_status_str(st)], row_to_memory_fact)?;
                for row in rows {
                    out.push(row??);
                }
            }
            (None, None) => {
                let mut stmt = self.conn.prepare(
                    "SELECT id, crewmate_id, fact_key, content, tier, trust, status,
                            source_session_id, source_seq, linked_paths_json, created_at, updated_at
                     FROM memory_facts
                     ORDER BY updated_at DESC, id DESC",
                )?;
                let rows = stmt.query_map([], row_to_memory_fact)?;
                for row in rows {
                    out.push(row??);
                }
            }
        }
        Ok(out)
    }

    /// Promotes a [`MemoryFact`] to `to_tier` with updated `trust`, returning the updated fact
    /// alongside its previous [`MemoryTier`].
    pub fn promote_memory_fact(
        &mut self,
        id: &MemoryFactId,
        to_tier: MemoryTier,
        trust: TrustLevel,
    ) -> Result<(MemoryFact, MemoryTier), StorageError> {
        let existing = self
            .get_memory_fact(id)?
            .ok_or_else(|| StorageError::NotFound(id.to_string()))?;
        let previous_tier = existing.tier;
        let now = Timestamp::now().to_string();
        self.conn.execute(
            "UPDATE memory_facts SET tier = ?1, trust = ?2, updated_at = ?3 WHERE id = ?4",
            params![
                memory_tier_str(to_tier),
                trust_level_str(trust),
                now,
                id.to_string()
            ],
        )?;
        let updated = self
            .get_memory_fact(id)?
            .ok_or_else(|| StorageError::NotFound(id.to_string()))?;
        Ok((updated, previous_tier))
    }

    /// Updates a [`MemoryFact`]'s [`MemoryFactStatus`].
    pub fn set_memory_fact_status(
        &mut self,
        id: &MemoryFactId,
        status: MemoryFactStatus,
    ) -> Result<MemoryFact, StorageError> {
        let now = Timestamp::now().to_string();
        let updated = self.conn.execute(
            "UPDATE memory_facts SET status = ?1, updated_at = ?2 WHERE id = ?3",
            params![memory_status_str(status), now, id.to_string()],
        )?;
        if updated == 0 {
            return Err(StorageError::NotFound(id.to_string()));
        }
        self.get_memory_fact(id)?
            .ok_or_else(|| StorageError::NotFound(id.to_string()))
    }

    /// Scans all `Active` [`MemoryFact`]s that declare `linked_paths` and transitions any fact
    /// whose linked file is missing or escapes `workspace` to [`MemoryFactStatus::Stale`].
    pub fn invalidate_stale_memory_facts(
        &mut self,
        workspace: &Path,
    ) -> Result<Vec<MemoryFactId>, StorageError> {
        let active = self.list_memory_facts(None, Some(MemoryFactStatus::Active))?;
        let mut stale_ids = Vec::new();
        for fact in active {
            if fact.linked_paths.is_empty() {
                continue;
            }
            let missing = fact
                .linked_paths
                .iter()
                .any(|rel| !safe_linked_path_exists(workspace, rel));
            if missing {
                stale_ids.push(fact.id);
            }
        }
        if stale_ids.is_empty() {
            return Ok(stale_ids);
        }
        let now = Timestamp::now().to_string();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for id in &stale_ids {
            tx.execute(
                "UPDATE memory_facts SET status = 'stale', updated_at = ?1 WHERE id = ?2",
                params![now, id.to_string()],
            )?;
        }
        tx.commit()?;
        Ok(stale_ids)
    }

    /// Atomically assigns the next monotonic version for `artifact.slug`, stores the
    /// [`ArtifactRecord`], and returns the persisted record with its assigned `version`.
    pub fn insert_artifact(
        &mut self,
        artifact: &ArtifactRecord,
    ) -> Result<ArtifactRecord, StorageError> {
        let provenance_json = serde_json::to_string(&artifact.provenance)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let max_version: i64 = tx.query_row(
            "SELECT COALESCE(MAX(version), 0) FROM artifacts WHERE slug = ?1",
            params![artifact.slug],
            |row| row.get(0),
        )?;
        let next_version = (max_version as u32) + 1;
        tx.execute(
            "INSERT INTO artifacts (
                id, slug, version, title, kind, media_type, blob_hash, size_bytes,
                crewmate_id, provenance_json, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                artifact.id.to_string(),
                artifact.slug,
                i64::from(next_version),
                artifact.title,
                artifact_kind_str(artifact.kind),
                artifact.media_type,
                artifact.blob_hash.as_str(),
                artifact.size_bytes as i64,
                artifact.crewmate_id.map(|c| c.to_string()),
                provenance_json,
                artifact.created_at.to_string(),
            ],
        )?;
        tx.commit()?;

        let mut persisted = artifact.clone();
        persisted.version = next_version;
        Ok(persisted)
    }

    /// Loads an [`ArtifactRecord`] by its [`ArtifactId`].
    pub fn get_artifact(&self, id: &ArtifactId) -> Result<Option<ArtifactRecord>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, slug, version, title, kind, media_type, blob_hash, size_bytes,
                    crewmate_id, provenance_json, created_at
             FROM artifacts WHERE id = ?1",
        )?;
        let row = stmt
            .query_row(params![id.to_string()], row_to_artifact)
            .optional()?;
        row.transpose()
    }

    /// Loads the latest version of an [`ArtifactRecord`] matching `slug`.
    pub fn get_latest_artifact_by_slug(
        &self,
        slug: &str,
    ) -> Result<Option<ArtifactRecord>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, slug, version, title, kind, media_type, blob_hash, size_bytes,
                    crewmate_id, provenance_json, created_at
             FROM artifacts WHERE slug = ?1
             ORDER BY version DESC LIMIT 1",
        )?;
        let row = stmt.query_row(params![slug], row_to_artifact).optional()?;
        row.transpose()
    }

    /// Lists [`ArtifactRecord`]s filtered optionally by `slug`, newest first.
    pub fn list_artifacts(
        &self,
        slug: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ArtifactRecord>, StorageError> {
        let mut out = Vec::new();
        if let Some(s) = slug {
            let mut stmt = self.conn.prepare(
                "SELECT id, slug, version, title, kind, media_type, blob_hash, size_bytes,
                        crewmate_id, provenance_json, created_at
                 FROM artifacts WHERE slug = ?1
                 ORDER BY version DESC LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![s, limit as i64], row_to_artifact)?;
            for row in rows {
                out.push(row??);
            }
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT id, slug, version, title, kind, media_type, blob_hash, size_bytes,
                        crewmate_id, provenance_json, created_at
                 FROM artifacts
                 ORDER BY created_at DESC, version DESC LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit as i64], row_to_artifact)?;
            for row in rows {
                out.push(row??);
            }
        }
        Ok(out)
    }

    /// Persists a newly created [`ActionCard`].
    pub fn insert_action_card(&mut self, card: &ActionCard) -> Result<(), StorageError> {
        let payload_json = serde_json::to_string(&card.payload_json)?;
        let options_json = serde_json::to_string(&card.options)?;
        self.conn.execute(
            "INSERT INTO action_cards (
                id, session_id, crewmate_id, kind, attention, status, title, summary,
                payload_json, options_json, resolved_choice, resolved_by, resolved_note,
                created_at, resolved_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
                card.id.to_string(),
                card.session_id.to_string(),
                card.crewmate_id.map(|c| c.to_string()),
                action_card_kind_str(card.kind),
                attention_level_str(card.attention),
                action_card_status_str(card.status),
                card.title,
                card.summary,
                payload_json,
                options_json,
                card.resolved_choice,
                card.resolved_by,
                card.resolved_note,
                card.created_at.to_string(),
                card.resolved_at.map(|t| t.to_string()),
            ],
        )?;
        Ok(())
    }

    /// Loads an [`ActionCard`] by its [`CardId`].
    pub fn get_action_card(&self, id: &CardId) -> Result<Option<ActionCard>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, session_id, crewmate_id, kind, attention, status, title, summary,
                    payload_json, options_json, resolved_choice, resolved_by, resolved_note,
                    created_at, resolved_at
             FROM action_cards WHERE id = ?1",
        )?;
        let row = stmt
            .query_row(params![id.to_string()], row_to_action_card)
            .optional()?;
        row.transpose()
    }

    /// Lists [`ActionCard`]s filtered optionally by [`ActionCardStatus`], newest first.
    pub fn list_action_cards(
        &self,
        status: Option<ActionCardStatus>,
        limit: usize,
    ) -> Result<Vec<ActionCard>, StorageError> {
        let mut out = Vec::new();
        if let Some(st) = status {
            let mut stmt = self.conn.prepare(
                "SELECT id, session_id, crewmate_id, kind, attention, status, title, summary,
                        payload_json, options_json, resolved_choice, resolved_by, resolved_note,
                        created_at, resolved_at
                 FROM action_cards WHERE status = ?1
                 ORDER BY created_at DESC, id DESC LIMIT ?2",
            )?;
            let rows = stmt.query_map(
                params![action_card_status_str(st), limit as i64],
                row_to_action_card,
            )?;
            for row in rows {
                out.push(row??);
            }
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT id, session_id, crewmate_id, kind, attention, status, title, summary,
                        payload_json, options_json, resolved_choice, resolved_by, resolved_note,
                        created_at, resolved_at
                 FROM action_cards
                 ORDER BY created_at DESC, id DESC LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit as i64], row_to_action_card)?;
            for row in rows {
                out.push(row??);
            }
        }
        Ok(out)
    }

    /// Resolves or dismisses an [`ActionCard`] and returns the updated record.
    pub fn resolve_action_card(
        &mut self,
        id: &CardId,
        choice: &str,
        resolved_by: &str,
        note: Option<&str>,
        status: ActionCardStatus,
    ) -> Result<ActionCard, StorageError> {
        let now = Timestamp::now().to_string();
        let updated = self.conn.execute(
            "UPDATE action_cards
             SET status = ?1, resolved_choice = ?2, resolved_by = ?3, resolved_note = ?4, resolved_at = ?5
             WHERE id = ?6",
            params![
                action_card_status_str(status),
                choice,
                resolved_by,
                note,
                now,
                id.to_string(),
            ],
        )?;
        if updated == 0 {
            return Err(StorageError::NotFound(id.to_string()));
        }
        self.get_action_card(id)?
            .ok_or_else(|| StorageError::NotFound(id.to_string()))
    }
}

fn safe_linked_path_exists(workspace: &Path, rel: &str) -> bool {
    if rel.is_empty() {
        return false;
    }
    let path = Path::new(rel);
    if path.is_absolute() {
        return false;
    }
    if path.components().any(|c| {
        matches!(
            c,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        return false;
    }
    workspace.join(path).exists()
}

fn parse_ts(raw: &str) -> Result<Timestamp, StorageError> {
    raw.parse()
        .map_err(|e: jiff::Error| StorageError::CorruptData(e.to_string()))
}

fn row_to_crewmate(row: &Row<'_>) -> rusqlite::Result<Result<CrewmateRecord, StorageError>> {
    let id_str: String = row.get(0)?;
    let slug: String = row.get(1)?;
    let display_name: String = row.get(2)?;
    let role: String = row.get(3)?;
    let workspace_str: String = row.get(4)?;
    let session_str: String = row.get(5)?;
    let model: String = row.get(6)?;
    let daily_budget_usd: Option<f64> = row.get(7)?;
    let harness_overlay: Option<String> = row.get(8)?;
    let status_str: String = row.get(9)?;
    let created_str: String = row.get(10)?;
    let updated_str: String = row.get(11)?;

    let parsed = (|| -> Result<CrewmateRecord, StorageError> {
        Ok(CrewmateRecord {
            id: CrewmateId::from_str(&id_str)
                .map_err(|e| StorageError::CorruptData(e.to_string()))?,
            slug,
            display_name,
            role,
            workspace: PathBuf::from(workspace_str),
            front_desk_session_id: SessionId::from_str(&session_str)
                .map_err(|e| StorageError::CorruptData(e.to_string()))?,
            model,
            daily_budget_usd,
            harness_overlay,
            status: parse_crewmate_status(&status_str)?,
            created_at: parse_ts(&created_str)?,
            updated_at: parse_ts(&updated_str)?,
        })
    })();
    Ok(parsed)
}

fn row_to_memory_fact(row: &Row<'_>) -> rusqlite::Result<Result<MemoryFact, StorageError>> {
    let id_str: String = row.get(0)?;
    let crewmate_str: Option<String> = row.get(1)?;
    let key: String = row.get(2)?;
    let content: String = row.get(3)?;
    let tier_str: String = row.get(4)?;
    let trust_str: String = row.get(5)?;
    let status_str: String = row.get(6)?;
    let session_str: Option<String> = row.get(7)?;
    let source_seq: Option<i64> = row.get(8)?;
    let paths_json: String = row.get(9)?;
    let created_str: String = row.get(10)?;
    let updated_str: String = row.get(11)?;

    let parsed = (|| -> Result<MemoryFact, StorageError> {
        Ok(MemoryFact {
            id: MemoryFactId::from_str(&id_str)
                .map_err(|e| StorageError::CorruptData(e.to_string()))?,
            crewmate_id: crewmate_str
                .map(|s| CrewmateId::from_str(&s))
                .transpose()
                .map_err(|e| StorageError::CorruptData(e.to_string()))?,
            key,
            content,
            tier: parse_memory_tier(&tier_str)?,
            trust: parse_trust_level(&trust_str)?,
            status: parse_memory_status(&status_str)?,
            source_session_id: session_str
                .map(|s| SessionId::from_str(&s))
                .transpose()
                .map_err(|e| StorageError::CorruptData(e.to_string()))?,
            source_seq: source_seq.map(|v| v as u64),
            linked_paths: serde_json::from_str(&paths_json)?,
            created_at: parse_ts(&created_str)?,
            updated_at: parse_ts(&updated_str)?,
        })
    })();
    Ok(parsed)
}

fn row_to_artifact(row: &Row<'_>) -> rusqlite::Result<Result<ArtifactRecord, StorageError>> {
    let id_str: String = row.get(0)?;
    let slug: String = row.get(1)?;
    let version: i64 = row.get(2)?;
    let title: String = row.get(3)?;
    let kind_str: String = row.get(4)?;
    let media_type: String = row.get(5)?;
    let blob_str: String = row.get(6)?;
    let size_bytes: i64 = row.get(7)?;
    let crewmate_str: Option<String> = row.get(8)?;
    let provenance_json: String = row.get(9)?;
    let created_str: String = row.get(10)?;

    let parsed = (|| -> Result<ArtifactRecord, StorageError> {
        let provenance: ArtifactProvenance = serde_json::from_str(&provenance_json)?;
        Ok(ArtifactRecord {
            id: ArtifactId::from_str(&id_str)
                .map_err(|e| StorageError::CorruptData(e.to_string()))?,
            slug,
            version: version as u32,
            title,
            kind: parse_artifact_kind(&kind_str)?,
            media_type,
            blob_hash: BlobHash::from_str(&blob_str)
                .map_err(|e| StorageError::CorruptData(e.to_string()))?,
            size_bytes: size_bytes as u64,
            crewmate_id: crewmate_str
                .map(|s| CrewmateId::from_str(&s))
                .transpose()
                .map_err(|e| StorageError::CorruptData(e.to_string()))?,
            provenance,
            created_at: parse_ts(&created_str)?,
        })
    })();
    Ok(parsed)
}

fn row_to_action_card(row: &Row<'_>) -> rusqlite::Result<Result<ActionCard, StorageError>> {
    let id_str: String = row.get(0)?;
    let session_str: String = row.get(1)?;
    let crewmate_str: Option<String> = row.get(2)?;
    let kind_str: String = row.get(3)?;
    let attention_str: String = row.get(4)?;
    let status_str: String = row.get(5)?;
    let title: String = row.get(6)?;
    let summary: String = row.get(7)?;
    let payload_json_str: String = row.get(8)?;
    let options_json_str: String = row.get(9)?;
    let resolved_choice: Option<String> = row.get(10)?;
    let resolved_by: Option<String> = row.get(11)?;
    let resolved_note: Option<String> = row.get(12)?;
    let created_str: String = row.get(13)?;
    let resolved_str: Option<String> = row.get(14)?;

    let parsed = (|| -> Result<ActionCard, StorageError> {
        let payload_json: serde_json::Value = serde_json::from_str(&payload_json_str)?;
        let options: Vec<CardActionOption> = serde_json::from_str(&options_json_str)?;
        Ok(ActionCard {
            id: CardId::from_str(&id_str).map_err(|e| StorageError::CorruptData(e.to_string()))?,
            session_id: SessionId::from_str(&session_str)
                .map_err(|e| StorageError::CorruptData(e.to_string()))?,
            crewmate_id: crewmate_str
                .map(|s| CrewmateId::from_str(&s))
                .transpose()
                .map_err(|e| StorageError::CorruptData(e.to_string()))?,
            kind: parse_action_card_kind(&kind_str)?,
            attention: parse_attention_level(&attention_str)?,
            status: parse_action_card_status(&status_str)?,
            title,
            summary,
            payload_json,
            options,
            resolved_choice,
            resolved_by,
            resolved_note,
            created_at: parse_ts(&created_str)?,
            resolved_at: resolved_str.as_deref().map(parse_ts).transpose()?,
        })
    })();
    Ok(parsed)
}

const fn crewmate_status_str(status: CrewmateStatus) -> &'static str {
    match status {
        CrewmateStatus::Active => "active",
        CrewmateStatus::Paused => "paused",
        CrewmateStatus::Archived => "archived",
    }
}

fn parse_crewmate_status(raw: &str) -> Result<CrewmateStatus, StorageError> {
    match raw {
        "active" => Ok(CrewmateStatus::Active),
        "paused" => Ok(CrewmateStatus::Paused),
        "archived" => Ok(CrewmateStatus::Archived),
        other => Err(StorageError::CorruptData(format!(
            "invalid crewmate status `{other}`"
        ))),
    }
}

const fn memory_tier_str(tier: MemoryTier) -> &'static str {
    tier.as_cedar_str()
}

fn parse_memory_tier(raw: &str) -> Result<MemoryTier, StorageError> {
    match raw {
        "observed_hypothesis" => Ok(MemoryTier::ObservedHypothesis),
        "verified_fact" => Ok(MemoryTier::VerifiedFact),
        "policy_directive" => Ok(MemoryTier::PolicyDirective),
        other => Err(StorageError::CorruptData(format!(
            "invalid memory tier `{other}`"
        ))),
    }
}

const fn trust_level_str(trust: TrustLevel) -> &'static str {
    match trust {
        TrustLevel::TrustedSystem => "trusted_system",
        TrustLevel::TrustedUser => "trusted_user",
        TrustLevel::WorkspaceData => "workspace_data",
        TrustLevel::UntrustedExternal => "untrusted_external",
    }
}

fn parse_trust_level(raw: &str) -> Result<TrustLevel, StorageError> {
    match raw {
        "trusted_system" => Ok(TrustLevel::TrustedSystem),
        "trusted_user" => Ok(TrustLevel::TrustedUser),
        "workspace_data" => Ok(TrustLevel::WorkspaceData),
        "untrusted_external" => Ok(TrustLevel::UntrustedExternal),
        other => Err(StorageError::CorruptData(format!(
            "invalid trust level `{other}`"
        ))),
    }
}

const fn memory_status_str(status: MemoryFactStatus) -> &'static str {
    match status {
        MemoryFactStatus::Active => "active",
        MemoryFactStatus::Stale => "stale",
        MemoryFactStatus::Superseded => "superseded",
        MemoryFactStatus::Archived => "archived",
    }
}

fn parse_memory_status(raw: &str) -> Result<MemoryFactStatus, StorageError> {
    match raw {
        "active" => Ok(MemoryFactStatus::Active),
        "stale" => Ok(MemoryFactStatus::Stale),
        "superseded" => Ok(MemoryFactStatus::Superseded),
        "archived" => Ok(MemoryFactStatus::Archived),
        other => Err(StorageError::CorruptData(format!(
            "invalid memory status `{other}`"
        ))),
    }
}

const fn artifact_kind_str(kind: ArtifactKind) -> &'static str {
    match kind {
        ArtifactKind::DiffBundle => "diff_bundle",
        ArtifactKind::WebApp => "web_app",
        ArtifactKind::Report => "report",
        ArtifactKind::Diagram => "diagram",
        ArtifactKind::Benchmark => "benchmark",
        ArtifactKind::EvalReceipt => "eval_receipt",
        ArtifactKind::ReplayBundle => "replay_bundle",
        ArtifactKind::Raw => "raw",
    }
}

fn parse_artifact_kind(raw: &str) -> Result<ArtifactKind, StorageError> {
    match raw {
        "diff_bundle" => Ok(ArtifactKind::DiffBundle),
        "web_app" => Ok(ArtifactKind::WebApp),
        "report" => Ok(ArtifactKind::Report),
        "diagram" => Ok(ArtifactKind::Diagram),
        "benchmark" => Ok(ArtifactKind::Benchmark),
        "eval_receipt" => Ok(ArtifactKind::EvalReceipt),
        "replay_bundle" => Ok(ArtifactKind::ReplayBundle),
        "raw" => Ok(ArtifactKind::Raw),
        other => Err(StorageError::CorruptData(format!(
            "invalid artifact kind `{other}`"
        ))),
    }
}

const fn action_card_kind_str(kind: ActionCardKind) -> &'static str {
    match kind {
        ActionCardKind::Approval => "approval",
        ActionCardKind::Decision => "decision",
        ActionCardKind::PlanProposal => "plan_proposal",
        ActionCardKind::MemoryPromotion => "memory_promotion",
        ActionCardKind::SkillPromotion => "skill_promotion",
        ActionCardKind::Blocker => "blocker",
        ActionCardKind::DeployPlan => "deploy_plan",
        ActionCardKind::Briefing => "briefing",
    }
}

fn parse_action_card_kind(raw: &str) -> Result<ActionCardKind, StorageError> {
    match raw {
        "approval" => Ok(ActionCardKind::Approval),
        "decision" => Ok(ActionCardKind::Decision),
        "plan_proposal" => Ok(ActionCardKind::PlanProposal),
        "memory_promotion" => Ok(ActionCardKind::MemoryPromotion),
        "skill_promotion" => Ok(ActionCardKind::SkillPromotion),
        "blocker" => Ok(ActionCardKind::Blocker),
        "deploy_plan" => Ok(ActionCardKind::DeployPlan),
        "briefing" => Ok(ActionCardKind::Briefing),
        other => Err(StorageError::CorruptData(format!(
            "invalid action card kind `{other}`"
        ))),
    }
}

const fn attention_level_str(level: AttentionLevel) -> &'static str {
    match level {
        AttentionLevel::Silent => "silent",
        AttentionLevel::Digest => "digest",
        AttentionLevel::ActionRequired => "action_required",
        AttentionLevel::Urgent => "urgent",
    }
}

fn parse_attention_level(raw: &str) -> Result<AttentionLevel, StorageError> {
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

const fn action_card_status_str(status: ActionCardStatus) -> &'static str {
    match status {
        ActionCardStatus::Pending => "pending",
        ActionCardStatus::Resolved => "resolved",
        ActionCardStatus::Dismissed => "dismissed",
        ActionCardStatus::Expired => "expired",
    }
}

fn parse_action_card_status(raw: &str) -> Result<ActionCardStatus, StorageError> {
    match raw {
        "pending" => Ok(ActionCardStatus::Pending),
        "resolved" => Ok(ActionCardStatus::Resolved),
        "dismissed" => Ok(ActionCardStatus::Dismissed),
        "expired" => Ok(ActionCardStatus::Expired),
        other => Err(StorageError::CorruptData(format!(
            "invalid action card status `{other}`"
        ))),
    }
}
