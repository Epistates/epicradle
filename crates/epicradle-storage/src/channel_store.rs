//! SQLite persistence methods for bidirectional channel bridges, signed principal bindings,
//! and pluggable `DeploymentRecord`s with TTL tracking.

use std::str::FromStr;

use epicradle_types::{
    ArtifactId, AttentionLevel, BlobHash, CardId, ChannelBinding, ChannelBridgeRecord, ChannelId,
    ChannelKind, DeployTargetKind, DeploymentId, DeploymentRecord, DeploymentStatus,
    SharedCrewRole,
};
use jiff::Timestamp;
use rusqlite::{OptionalExtension, Row, params};

use crate::event_store::{EventStore, StorageError};
use crate::secrets::SecretKind;

impl EventStore {
    /// Registers or updates a [`ChannelBridgeRecord`] keyed by `slug`.
    ///
    /// Preserves any existing signing secret when `signing_secret` is `None`.
    pub fn upsert_channel_bridge(
        &mut self,
        rec: &ChannelBridgeRecord,
        signing_secret: Option<&str>,
    ) -> Result<(), StorageError> {
        // On a slug conflict the stored row keeps its own id, and the secret is filed under it.
        self.write_with_secret(
            SecretKind::Channel,
            signing_secret,
            || {
                Ok(self
                    .slug_row_id("channel_bridges", &rec.slug)?
                    .unwrap_or_else(|| rec.id.to_string()))
            },
            |conn, _id, column| {
                conn.execute(
                    "INSERT INTO channel_bridges (
                id, slug, kind, display_name, outbound_url, min_attention,
                active, signing_secret, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(slug) DO UPDATE SET
                kind = excluded.kind,
                display_name = excluded.display_name,
                outbound_url = excluded.outbound_url,
                min_attention = excluded.min_attention,
                active = excluded.active,
                signing_secret = COALESCE(excluded.signing_secret, channel_bridges.signing_secret),
                updated_at = excluded.updated_at",
                    params![
                        rec.id.to_string(),
                        rec.slug,
                        rec.kind.as_str(),
                        rec.display_name,
                        rec.outbound_url,
                        attention_str(rec.min_attention),
                        i64::from(rec.active),
                        column,
                        rec.created_at.to_string(),
                        rec.updated_at.to_string(),
                    ],
                )
                .map(|_| ())
            },
        )
    }

    /// Loads a [`ChannelBridgeRecord`] by lowercase `slug` or ULID.
    pub fn get_channel_bridge(
        &self,
        slug_or_id: &str,
    ) -> Result<Option<ChannelBridgeRecord>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, slug, kind, display_name, outbound_url, min_attention,
                    active, created_at, updated_at
             FROM channel_bridges
             WHERE slug = ?1 OR id = ?1",
        )?;
        let row = stmt
            .query_row(params![slug_or_id], row_to_channel_bridge)
            .optional()?;
        row.transpose()
    }

    /// Loads the isolated HMAC signing secret for a bridge by `slug` or ULID.
    pub fn get_channel_signing_secret(
        &self,
        slug_or_id: &str,
    ) -> Result<Option<String>, StorageError> {
        self.read_secret(SecretKind::Channel, slug_or_id, true)
    }

    /// Lists all registered [`ChannelBridgeRecord`]s ordered by `slug`.
    pub fn list_channel_bridges(&self) -> Result<Vec<ChannelBridgeRecord>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, slug, kind, display_name, outbound_url, min_attention,
                    active, created_at, updated_at
             FROM channel_bridges
             ORDER BY slug ASC",
        )?;
        let rows = stmt.query_map([], row_to_channel_bridge)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// Inserts or updates a signed [`ChannelBinding`] keyed by `(channel_kind, external_user_id)`.
    pub fn upsert_channel_binding(&mut self, binding: &ChannelBinding) -> Result<(), StorageError> {
        self.conn.execute(
            "INSERT INTO channel_bindings (
                channel_kind, external_user_id, human_id, role, verified, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(channel_kind, external_user_id) DO UPDATE SET
                human_id = excluded.human_id,
                role = excluded.role,
                verified = excluded.verified",
            params![
                binding.channel_kind.as_str(),
                binding.external_user_id,
                binding.human_id,
                binding.role.as_cedar_str(),
                i64::from(binding.verified),
                binding.created_at.to_string(),
            ],
        )?;
        Ok(())
    }

    /// Looks up a [`ChannelBinding`] by `(ChannelKind, external_user_id)`.
    pub fn get_channel_binding(
        &self,
        kind: ChannelKind,
        external_user_id: &str,
    ) -> Result<Option<ChannelBinding>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT channel_kind, external_user_id, human_id, role, verified, created_at
             FROM channel_bindings
             WHERE channel_kind = ?1 AND external_user_id = ?2",
        )?;
        let row = stmt
            .query_row(
                params![kind.as_str(), external_user_id],
                row_to_channel_binding,
            )
            .optional()?;
        row.transpose()
    }

    /// Lists all [`ChannelBinding`] entries filtered optionally by [`ChannelKind`].
    pub fn list_channel_bindings(
        &self,
        kind: Option<ChannelKind>,
    ) -> Result<Vec<ChannelBinding>, StorageError> {
        let mut out = Vec::new();
        if let Some(k) = kind {
            let mut stmt = self.conn.prepare(
                "SELECT channel_kind, external_user_id, human_id, role, verified, created_at
                 FROM channel_bindings
                 WHERE channel_kind = ?1
                 ORDER BY human_id ASC, external_user_id ASC",
            )?;
            let rows = stmt.query_map(params![k.as_str()], row_to_channel_binding)?;
            for row in rows {
                out.push(row??);
            }
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT channel_kind, external_user_id, human_id, role, verified, created_at
                 FROM channel_bindings
                 ORDER BY channel_kind ASC, human_id ASC",
            )?;
            let rows = stmt.query_map([], row_to_channel_binding)?;
            for row in rows {
                out.push(row??);
            }
        }
        Ok(out)
    }

    /// Persists a new [`DeploymentRecord`].
    pub fn insert_deployment(&mut self, rec: &DeploymentRecord) -> Result<(), StorageError> {
        self.conn.execute(
            "INSERT INTO deployments (
                id, artifact_id, artifact_slug, artifact_version, blob_hash, target,
                status, estimated_monthly_cents, max_deploy_cents, ttl_seconds,
                preview_url, bundle_path, card_id, created_at, expires_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            params![
                rec.id.to_string(),
                rec.artifact_id.to_string(),
                rec.artifact_slug,
                i64::from(rec.artifact_version),
                rec.blob_hash.as_str(),
                rec.target.as_str(),
                deployment_status_str(rec.status),
                rec.estimated_monthly_cents as i64,
                rec.max_deploy_cents as i64,
                rec.ttl_seconds as i64,
                rec.preview_url,
                rec.bundle_path,
                rec.card_id.map(|c| c.to_string()),
                rec.created_at.to_string(),
                rec.expires_at.map(|t| t.to_string()),
                rec.updated_at.to_string(),
            ],
        )?;
        Ok(())
    }

    /// Loads a [`DeploymentRecord`] by [`DeploymentId`].
    pub fn get_deployment(
        &self,
        id: &DeploymentId,
    ) -> Result<Option<DeploymentRecord>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, artifact_id, artifact_slug, artifact_version, blob_hash, target,
                    status, estimated_monthly_cents, max_deploy_cents, ttl_seconds,
                    preview_url, bundle_path, card_id, created_at, expires_at, updated_at
             FROM deployments
             WHERE id = ?1",
        )?;
        let row = stmt
            .query_row(params![id.to_string()], row_to_deployment)
            .optional()?;
        row.transpose()
    }

    /// Updates status, URL, bundle path, expiry, and `updated_at` on an existing [`DeploymentRecord`].
    pub fn update_deployment(&mut self, rec: &DeploymentRecord) -> Result<(), StorageError> {
        let changed = self.conn.execute(
            "UPDATE deployments
             SET status = ?1, preview_url = ?2, bundle_path = ?3, card_id = ?4,
                 expires_at = ?5, updated_at = ?6
             WHERE id = ?7",
            params![
                deployment_status_str(rec.status),
                rec.preview_url,
                rec.bundle_path,
                rec.card_id.map(|c| c.to_string()),
                rec.expires_at.map(|t| t.to_string()),
                rec.updated_at.to_string(),
                rec.id.to_string(),
            ],
        )?;
        if changed == 0 {
            return Err(StorageError::NotFound(format!(
                "deployment `{}` not found",
                rec.id
            )));
        }
        Ok(())
    }

    /// Lists [`DeploymentRecord`]s filtered optionally by [`DeploymentStatus`], newest first.
    pub fn list_deployments(
        &self,
        status: Option<DeploymentStatus>,
    ) -> Result<Vec<DeploymentRecord>, StorageError> {
        let mut out = Vec::new();
        if let Some(st) = status {
            let mut stmt = self.conn.prepare(
                "SELECT id, artifact_id, artifact_slug, artifact_version, blob_hash, target,
                        status, estimated_monthly_cents, max_deploy_cents, ttl_seconds,
                        preview_url, bundle_path, card_id, created_at, expires_at, updated_at
                 FROM deployments
                 WHERE status = ?1
                 ORDER BY updated_at DESC, id DESC",
            )?;
            let rows = stmt.query_map(params![deployment_status_str(st)], row_to_deployment)?;
            for row in rows {
                out.push(row??);
            }
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT id, artifact_id, artifact_slug, artifact_version, blob_hash, target,
                        status, estimated_monthly_cents, max_deploy_cents, ttl_seconds,
                        preview_url, bundle_path, card_id, created_at, expires_at, updated_at
                 FROM deployments
                 ORDER BY updated_at DESC, id DESC",
            )?;
            let rows = stmt.query_map([], row_to_deployment)?;
            for row in rows {
                out.push(row??);
            }
        }
        Ok(out)
    }

    /// Returns all active [`DeploymentRecord`]s whose TTL `expires_at` timestamp is `<= now`.
    pub fn list_expired_active_deployments(
        &self,
        now: Timestamp,
    ) -> Result<Vec<DeploymentRecord>, StorageError> {
        let active = self.list_deployments(Some(DeploymentStatus::Active))?;
        Ok(active
            .into_iter()
            .filter(|rec| rec.expires_at.is_some_and(|exp| exp <= now))
            .collect())
    }
}

fn row_to_channel_bridge(
    row: &Row<'_>,
) -> rusqlite::Result<Result<ChannelBridgeRecord, StorageError>> {
    let id_raw: String = row.get(0)?;
    let slug: String = row.get(1)?;
    let kind_raw: String = row.get(2)?;
    let display_name: String = row.get(3)?;
    let outbound_url: Option<String> = row.get(4)?;
    let attention_raw: String = row.get(5)?;
    let active_raw: i64 = row.get(6)?;
    let created_raw: String = row.get(7)?;
    let updated_raw: String = row.get(8)?;

    Ok((|| {
        let id = ChannelId::from_str(&id_raw)
            .map_err(|e| StorageError::CorruptData(format!("channel id: {e}")))?;
        let kind = parse_channel_kind(&kind_raw)?;
        let min_attention = parse_attention(&attention_raw)?;
        let created_at: Timestamp = created_raw
            .parse()
            .map_err(|e| StorageError::CorruptData(format!("channel created_at: {e}")))?;
        let updated_at: Timestamp = updated_raw
            .parse()
            .map_err(|e| StorageError::CorruptData(format!("channel updated_at: {e}")))?;
        Ok(ChannelBridgeRecord {
            id,
            slug,
            kind,
            display_name,
            outbound_url,
            min_attention,
            active: active_raw != 0,
            created_at,
            updated_at,
        })
    })())
}

fn row_to_channel_binding(row: &Row<'_>) -> rusqlite::Result<Result<ChannelBinding, StorageError>> {
    let kind_raw: String = row.get(0)?;
    let external_user_id: String = row.get(1)?;
    let human_id: String = row.get(2)?;
    let role_raw: String = row.get(3)?;
    let verified_raw: i64 = row.get(4)?;
    let created_raw: String = row.get(5)?;

    Ok((|| {
        let channel_kind = parse_channel_kind(&kind_raw)?;
        let role = parse_role(&role_raw)?;
        let created_at: Timestamp = created_raw
            .parse()
            .map_err(|e| StorageError::CorruptData(format!("binding created_at: {e}")))?;
        Ok(ChannelBinding {
            channel_kind,
            external_user_id,
            human_id,
            role,
            verified: verified_raw != 0,
            created_at,
        })
    })())
}

fn row_to_deployment(row: &Row<'_>) -> rusqlite::Result<Result<DeploymentRecord, StorageError>> {
    let id_raw: String = row.get(0)?;
    let artifact_id_raw: String = row.get(1)?;
    let artifact_slug: String = row.get(2)?;
    let artifact_version_raw: i64 = row.get(3)?;
    let blob_hash_raw: String = row.get(4)?;
    let target_raw: String = row.get(5)?;
    let status_raw: String = row.get(6)?;
    let est_cents_raw: i64 = row.get(7)?;
    let max_cents_raw: i64 = row.get(8)?;
    let ttl_raw: i64 = row.get(9)?;
    let preview_url: Option<String> = row.get(10)?;
    let bundle_path: Option<String> = row.get(11)?;
    let card_id_raw: Option<String> = row.get(12)?;
    let created_raw: String = row.get(13)?;
    let expires_raw: Option<String> = row.get(14)?;
    let updated_raw: String = row.get(15)?;

    Ok((|| {
        let id = DeploymentId::from_str(&id_raw)
            .map_err(|e| StorageError::CorruptData(format!("deployment id: {e}")))?;
        let artifact_id = ArtifactId::from_str(&artifact_id_raw)
            .map_err(|e| StorageError::CorruptData(format!("artifact id: {e}")))?;
        let blob_hash = BlobHash::from_str(&blob_hash_raw)
            .map_err(|e| StorageError::CorruptData(format!("deployment hash: {e}")))?;
        let target = parse_deploy_target(&target_raw)?;
        let status = parse_deployment_status(&status_raw)?;
        let card_id = card_id_raw
            .map(|s| CardId::from_str(&s))
            .transpose()
            .map_err(|e| StorageError::CorruptData(format!("deploy card id: {e}")))?;
        let created_at: Timestamp = created_raw
            .parse()
            .map_err(|e| StorageError::CorruptData(format!("deploy created_at: {e}")))?;
        let expires_at = expires_raw
            .map(|s| s.parse::<Timestamp>())
            .transpose()
            .map_err(|e| StorageError::CorruptData(format!("deploy expires_at: {e}")))?;
        let updated_at: Timestamp = updated_raw
            .parse()
            .map_err(|e| StorageError::CorruptData(format!("deploy updated_at: {e}")))?;

        Ok(DeploymentRecord {
            id,
            artifact_id,
            artifact_slug,
            artifact_version: artifact_version_raw.max(0) as u32,
            blob_hash,
            target,
            status,
            estimated_monthly_cents: est_cents_raw.max(0) as u64,
            max_deploy_cents: max_cents_raw.max(0) as u64,
            ttl_seconds: ttl_raw.max(0) as u64,
            preview_url,
            bundle_path,
            card_id,
            created_at,
            expires_at,
            updated_at,
        })
    })())
}

fn parse_channel_kind(raw: &str) -> Result<ChannelKind, StorageError> {
    match raw {
        "slack" => Ok(ChannelKind::Slack),
        "discord" => Ok(ChannelKind::Discord),
        "telegram" => Ok(ChannelKind::Telegram),
        "github" => Ok(ChannelKind::GitHub),
        "linear" => Ok(ChannelKind::Linear),
        other => Err(StorageError::CorruptData(format!(
            "unknown channel kind `{other}`"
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
            "unknown attention level `{other}`"
        ))),
    }
}

fn parse_role(raw: &str) -> Result<SharedCrewRole, StorageError> {
    match raw {
        "owner" => Ok(SharedCrewRole::Owner),
        "maintainer" => Ok(SharedCrewRole::Maintainer),
        "reviewer" => Ok(SharedCrewRole::Reviewer),
        "observer" => Ok(SharedCrewRole::Observer),
        other => Err(StorageError::CorruptData(format!(
            "unknown shared crew role `{other}`"
        ))),
    }
}

fn parse_deploy_target(raw: &str) -> Result<DeployTargetKind, StorageError> {
    match raw {
        "local_sandbox" => Ok(DeployTargetKind::LocalSandbox),
        "cloudflare_pages" => Ok(DeployTargetKind::CloudflarePages),
        "fly_io" => Ok(DeployTargetKind::FlyIo),
        "vercel" => Ok(DeployTargetKind::Vercel),
        "aws_static" => Ok(DeployTargetKind::AwsStatic),
        other => Err(StorageError::CorruptData(format!(
            "unknown deploy target `{other}`"
        ))),
    }
}

const fn deployment_status_str(st: DeploymentStatus) -> &'static str {
    match st {
        DeploymentStatus::Planned => "planned",
        DeploymentStatus::Active => "active",
        DeploymentStatus::Expired => "expired",
        DeploymentStatus::Failed => "failed",
        DeploymentStatus::Destroyed => "destroyed",
    }
}

fn parse_deployment_status(raw: &str) -> Result<DeploymentStatus, StorageError> {
    match raw {
        "planned" => Ok(DeploymentStatus::Planned),
        "active" => Ok(DeploymentStatus::Active),
        "expired" => Ok(DeploymentStatus::Expired),
        "failed" => Ok(DeploymentStatus::Failed),
        "destroyed" => Ok(DeploymentStatus::Destroyed),
        other => Err(StorageError::CorruptData(format!(
            "unknown deployment status `{other}`"
        ))),
    }
}
