//! SQLite persistence methods for federated Crew Mesh peer nodes and
//! multi-principal Shared Crew identities.

use std::str::FromStr;

use epicradle_types::{
    MeshNodeRecord, MeshTransportKind, NodeCapabilities, NodeId, NodeStatus, SharedCrewPrincipal,
    SharedCrewRole, TrustLevel,
};
use jiff::Timestamp;
use rusqlite::{OptionalExtension, Row, params};

use crate::event_store::{EventStore, StorageError};
use crate::secrets::SecretKind;

impl EventStore {
    /// Registers a new [`MeshNodeRecord`] or updates an existing peer entry matched by `slug`.
    ///
    /// Optional `auth_token` is stored in SQLite for client connections and is never serialized
    /// onto public [`MeshNodeRecord`] structs. When updating an existing slug with `auth_token = None`,
    /// the previously stored token is preserved.
    pub fn insert_or_update_mesh_node(
        &mut self,
        node: &MeshNodeRecord,
        auth_token: Option<&str>,
    ) -> Result<(), StorageError> {
        let caps_json = serde_json::to_string(&node.capabilities)?;
        // On a slug conflict the stored row keeps its own id, and the secret is filed under it.
        self.write_with_secret(
            SecretKind::Mesh,
            auth_token,
            || {
                Ok(self
                    .slug_row_id("mesh_nodes", &node.slug)?
                    .unwrap_or_else(|| node.id.to_string()))
            },
            |conn, _id, column| {
                conn.execute(
                    "INSERT INTO mesh_nodes (
                id, slug, display_name, endpoint, transport, principal,
                capabilities_json, trust, status, active_slots, auth_token,
                last_seen_at, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
             ON CONFLICT(slug) DO UPDATE SET
                display_name = excluded.display_name,
                endpoint = excluded.endpoint,
                transport = excluded.transport,
                principal = excluded.principal,
                capabilities_json = excluded.capabilities_json,
                trust = excluded.trust,
                status = excluded.status,
                active_slots = excluded.active_slots,
                auth_token = COALESCE(excluded.auth_token, mesh_nodes.auth_token),
                last_seen_at = excluded.last_seen_at",
                    params![
                        node.id.to_string(),
                        node.slug,
                        node.display_name,
                        node.endpoint,
                        transport_str(node.transport),
                        node.principal,
                        caps_json,
                        trust_str(node.trust),
                        node_status_str(node.status),
                        i64::from(node.active_slots),
                        column,
                        node.last_seen_at.to_string(),
                        node.created_at.to_string(),
                    ],
                )
                .map(|_| ())
            },
        )
    }

    /// Loads a [`MeshNodeRecord`] by slug or ULID string.
    pub fn get_mesh_node(&self, slug_or_id: &str) -> Result<Option<MeshNodeRecord>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, slug, display_name, endpoint, transport, principal,
                    capabilities_json, trust, status, active_slots, last_seen_at, created_at
             FROM mesh_nodes
             WHERE slug = ?1 OR id = ?1",
        )?;
        let row = stmt
            .query_row(params![slug_or_id], row_to_mesh_node)
            .optional()?;
        row.transpose()
    }

    /// Looks up the stored authentication token (if any) for a peer node matched by slug or ULID.
    pub fn get_mesh_node_auth_token(
        &self,
        slug_or_id: &str,
    ) -> Result<Option<String>, StorageError> {
        self.read_secret(SecretKind::Mesh, slug_or_id, true)
    }

    /// Lists all registered [`MeshNodeRecord`]s filtered optionally by [`NodeStatus`].
    pub fn list_mesh_nodes(
        &self,
        status: Option<NodeStatus>,
    ) -> Result<Vec<MeshNodeRecord>, StorageError> {
        let mut out = Vec::new();
        if let Some(st) = status {
            let mut stmt = self.conn.prepare(
                "SELECT id, slug, display_name, endpoint, transport, principal,
                        capabilities_json, trust, status, active_slots, last_seen_at, created_at
                 FROM mesh_nodes
                 WHERE status = ?1
                 ORDER BY slug ASC",
            )?;
            let rows = stmt.query_map(params![node_status_str(st)], row_to_mesh_node)?;
            for row in rows {
                out.push(row??);
            }
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT id, slug, display_name, endpoint, transport, principal,
                        capabilities_json, trust, status, active_slots, last_seen_at, created_at
                 FROM mesh_nodes
                 ORDER BY slug ASC",
            )?;
            let rows = stmt.query_map([], row_to_mesh_node)?;
            for row in rows {
                out.push(row??);
            }
        }
        Ok(out)
    }

    /// Updates a peer node's [`NodeStatus`] and refreshes `last_seen_at`.
    pub fn update_mesh_node_status(
        &mut self,
        slug_or_id: &str,
        status: NodeStatus,
    ) -> Result<MeshNodeRecord, StorageError> {
        let now = Timestamp::now().to_string();
        let changed = self.conn.execute(
            "UPDATE mesh_nodes SET status = ?1, last_seen_at = ?2 WHERE slug = ?3 OR id = ?3",
            params![node_status_str(status), now, slug_or_id],
        )?;
        if changed == 0 {
            return Err(StorageError::NotFound(format!(
                "mesh node `{slug_or_id}` not found"
            )));
        }
        self.get_mesh_node(slug_or_id)?
            .ok_or_else(|| StorageError::NotFound(format!("mesh node `{slug_or_id}` missing")))
    }

    /// Registers or updates a [`SharedCrewPrincipal`] keyed by `human_id`.
    pub fn upsert_shared_principal(
        &mut self,
        principal: &SharedCrewPrincipal,
    ) -> Result<(), StorageError> {
        let allowed_json = serde_json::to_string(&principal.allowed_crewmates)?;
        self.conn.execute(
            "INSERT INTO shared_principals (human_id, role, allowed_crewmates_json, created_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(human_id) DO UPDATE SET
                role = excluded.role,
                allowed_crewmates_json = excluded.allowed_crewmates_json",
            params![
                principal.human_id,
                shared_role_str(principal.role),
                allowed_json,
                principal.created_at.to_string(),
            ],
        )?;
        Ok(())
    }

    /// Fetches a [`SharedCrewPrincipal`] by `human_id`.
    pub fn get_shared_principal(
        &self,
        human_id: &str,
    ) -> Result<Option<SharedCrewPrincipal>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT human_id, role, allowed_crewmates_json, created_at
             FROM shared_principals
             WHERE human_id = ?1",
        )?;
        let row = stmt
            .query_row(params![human_id], row_to_shared_principal)
            .optional()?;
        row.transpose()
    }

    /// Lists all registered [`SharedCrewPrincipal`]s ordered by `human_id`.
    pub fn list_shared_principals(&self) -> Result<Vec<SharedCrewPrincipal>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT human_id, role, allowed_crewmates_json, created_at
             FROM shared_principals
             ORDER BY human_id ASC",
        )?;
        let rows = stmt.query_map([], row_to_shared_principal)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// Removes a [`SharedCrewPrincipal`] by `human_id`, returning `true` if a row existed.
    pub fn delete_shared_principal(&mut self, human_id: &str) -> Result<bool, StorageError> {
        let deleted = self.conn.execute(
            "DELETE FROM shared_principals WHERE human_id = ?1",
            params![human_id],
        )?;
        Ok(deleted > 0)
    }
}

fn row_to_mesh_node(row: &Row<'_>) -> rusqlite::Result<Result<MeshNodeRecord, StorageError>> {
    let id_raw: String = row.get(0)?;
    let slug: String = row.get(1)?;
    let display_name: String = row.get(2)?;
    let endpoint: String = row.get(3)?;
    let transport_raw: String = row.get(4)?;
    let principal: String = row.get(5)?;
    let caps_json: String = row.get(6)?;
    let trust_raw: String = row.get(7)?;
    let status_raw: String = row.get(8)?;
    let active_slots_raw: i64 = row.get(9)?;
    let last_seen_raw: String = row.get(10)?;
    let created_raw: String = row.get(11)?;

    Ok((|| {
        let id = NodeId::from_str(&id_raw)
            .map_err(|e| StorageError::CorruptData(format!("mesh node id: {e}")))?;
        let transport = parse_transport(&transport_raw)?;
        let capabilities: NodeCapabilities = serde_json::from_str(&caps_json)?;
        let trust = parse_trust(&trust_raw)?;
        let status = parse_node_status(&status_raw)?;
        let last_seen_at: Timestamp = last_seen_raw
            .parse()
            .map_err(|e| StorageError::CorruptData(format!("mesh last_seen_at: {e}")))?;
        let created_at: Timestamp = created_raw
            .parse()
            .map_err(|e| StorageError::CorruptData(format!("mesh created_at: {e}")))?;
        Ok(MeshNodeRecord {
            id,
            slug,
            display_name,
            endpoint,
            transport,
            principal,
            capabilities,
            trust,
            status,
            active_slots: active_slots_raw.max(0) as u32,
            last_seen_at,
            created_at,
        })
    })())
}

fn row_to_shared_principal(
    row: &Row<'_>,
) -> rusqlite::Result<Result<SharedCrewPrincipal, StorageError>> {
    let human_id: String = row.get(0)?;
    let role_raw: String = row.get(1)?;
    let allowed_json: String = row.get(2)?;
    let created_raw: String = row.get(3)?;

    Ok((|| {
        let role = parse_shared_role(&role_raw)?;
        let allowed_crewmates: Vec<String> = serde_json::from_str(&allowed_json)?;
        let created_at: Timestamp = created_raw
            .parse()
            .map_err(|e| StorageError::CorruptData(format!("principal created_at: {e}")))?;
        Ok(SharedCrewPrincipal {
            human_id,
            role,
            allowed_crewmates,
            created_at,
        })
    })())
}

const fn transport_str(t: MeshTransportKind) -> &'static str {
    match t {
        MeshTransportKind::UnixSocket => "unix_socket",
        MeshTransportKind::SshStdio => "ssh_stdio",
        MeshTransportKind::TcpMesh => "tcp_mesh",
        MeshTransportKind::Tailscale => "tailscale",
        MeshTransportKind::InMemory => "in_memory",
    }
}

fn parse_transport(raw: &str) -> Result<MeshTransportKind, StorageError> {
    match raw {
        "unix_socket" => Ok(MeshTransportKind::UnixSocket),
        "ssh_stdio" => Ok(MeshTransportKind::SshStdio),
        "tcp_mesh" => Ok(MeshTransportKind::TcpMesh),
        "tailscale" => Ok(MeshTransportKind::Tailscale),
        "in_memory" => Ok(MeshTransportKind::InMemory),
        other => Err(StorageError::CorruptData(format!(
            "unknown mesh transport `{other}`"
        ))),
    }
}

const fn node_status_str(s: NodeStatus) -> &'static str {
    match s {
        NodeStatus::Online => "online",
        NodeStatus::Degraded => "degraded",
        NodeStatus::Offline => "offline",
        NodeStatus::Draining => "draining",
    }
}

fn parse_node_status(raw: &str) -> Result<NodeStatus, StorageError> {
    match raw {
        "online" => Ok(NodeStatus::Online),
        "degraded" => Ok(NodeStatus::Degraded),
        "offline" => Ok(NodeStatus::Offline),
        "draining" => Ok(NodeStatus::Draining),
        other => Err(StorageError::CorruptData(format!(
            "unknown mesh node status `{other}`"
        ))),
    }
}

const fn trust_str(t: TrustLevel) -> &'static str {
    match t {
        TrustLevel::TrustedSystem => "trusted_system",
        TrustLevel::TrustedUser => "trusted_user",
        TrustLevel::WorkspaceData => "workspace_data",
        TrustLevel::UntrustedExternal => "untrusted_external",
    }
}

fn parse_trust(raw: &str) -> Result<TrustLevel, StorageError> {
    match raw {
        "trusted_system" => Ok(TrustLevel::TrustedSystem),
        "trusted_user" => Ok(TrustLevel::TrustedUser),
        "workspace_data" => Ok(TrustLevel::WorkspaceData),
        "untrusted_external" => Ok(TrustLevel::UntrustedExternal),
        other => Err(StorageError::CorruptData(format!(
            "unknown trust level `{other}`"
        ))),
    }
}

const fn shared_role_str(r: SharedCrewRole) -> &'static str {
    r.as_cedar_str()
}

fn parse_shared_role(raw: &str) -> Result<SharedCrewRole, StorageError> {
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
