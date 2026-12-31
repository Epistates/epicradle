//! Federated zero-trust Crew Mesh endpoint parsing, capability-aware DAG placement,
//! BLAKE3 Content-Addressed Store (CAS) delta synchronization, and peer dispatch.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Instant;

use epicradle_policy::{MeshPolicyInput, SecretRedactor};
use epicradle_swarm::SpecDag;
use epicradle_types::{
    ArtifactKind, BlobHash, CasSyncReport, EventKind, FinishReason, MeshDispatchReceipt,
    MeshNodeRecord, MissionId, NodeCapabilities, NodePlacement, NodeStatus, PolicyEffect,
    SessionId, SharedCrewRole, TrustLevel,
};
use tokio_util::sync::CancellationToken;

use crate::error::RuntimeError;
use crate::kernel::{KernelService, LocalKernel};

/// Parsed multi-transport endpoint for a Crew Mesh daemon peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MeshEndpoint {
    /// Local Unix domain socket (`unix:///path` or `/path/to/daemon.sock`).
    Unix(PathBuf),
    /// Authenticated TCP/Tailscale socket (`tcp://host:port` or `ts://host:port`).
    Tcp {
        /// Host:port target address.
        addr: String,
        /// `true` when specified via `ts://` Tailscale scheme.
        is_tailscale: bool,
    },
    /// Authenticated SSH stdio multiplex tunnel (`ssh://user@host[:port][?bin=epicradle&workspace=/path]`).
    SshStdio {
        /// Destination `user@host` or SSH host alias.
        target: String,
        /// Optional SSH port override.
        port: Option<u16>,
        /// Remote epiCradle binary name or path (defaults to `"epicradle"`).
        remote_bin: String,
        /// Optional remote workspace path passed via `--workspace`.
        workspace: Option<String>,
    },
}

/// Accepts only characters that are safe in an SSH target, remote binary name or workspace path.
/// Anything outside the allowlist is refused, so no shell metacharacter can reach the remote shell.
fn validate_ssh_token(label: &str, value: &str) -> Result<(), RuntimeError> {
    if value.trim().is_empty() {
        return Err(RuntimeError::InvalidInput(format!(
            "empty SSH endpoint `{label}`"
        )));
    }
    if !value.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(
                c,
                '.' | '_' | '-' | '/' | '@' | ':' | '+' | '~' | '%' | '=' | ',' | '[' | ']'
            )
    }) {
        return Err(RuntimeError::InvalidInput(format!(
            "rejected unsafe characters in SSH endpoint `{label}` (allowed: letters, digits and . _ - / @ : + ~ % = , [ ])"
        )));
    }
    if value.starts_with('-') {
        return Err(RuntimeError::InvalidInput(format!(
            "SSH `{label}` must not start with `-`"
        )));
    }
    Ok(())
}

/// Decodes an SSH `bin` or `workspace` value. Any path is accepted, including spaces, quotes and
/// shell characters, because the value is single-quoted before it reaches the remote shell (see
/// `ssh_remote_command` in `ipc.rs`). `%XX` escapes are decoded so `&`, `#` and other
/// URI-reserved characters can be written. Empty values and control characters are refused.
fn decode_ssh_path(label: &str, value: &str) -> Result<String, RuntimeError> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(b) = u8::from_str_radix(hex, 16)
        {
            out.push(b);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(out).map_err(|_| {
        RuntimeError::InvalidInput(format!("SSH endpoint `{label}` is not valid UTF-8"))
    })?;
    if decoded.trim().is_empty() {
        return Err(RuntimeError::InvalidInput(format!(
            "empty SSH endpoint `{label}`"
        )));
    }
    if decoded.chars().any(char::is_control) {
        return Err(RuntimeError::InvalidInput(format!(
            "SSH endpoint `{label}` must not contain control characters"
        )));
    }
    Ok(decoded)
}

impl MeshEndpoint {
    /// Parses a multi-transport peer URI (`unix:///...`, bare path, `tcp://host:port`,
    /// `ts://host:port`, or `ssh://user@host[:port][?bin=epicradle&workspace=/path]`).
    pub fn parse(raw: &str) -> Result<Self, RuntimeError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(RuntimeError::InvalidInput(
                "mesh endpoint URI cannot be empty".into(),
            ));
        }

        if let Some(rest) = trimmed.strip_prefix("unix://") {
            if rest.is_empty() {
                return Err(RuntimeError::InvalidInput("empty unix:// path".into()));
            }
            return Ok(Self::Unix(PathBuf::from(rest)));
        }

        if let Some(rest) = trimmed.strip_prefix("tcp://") {
            let addr = rest.trim_end_matches('/');
            if !addr.contains(':') || addr.is_empty() {
                return Err(RuntimeError::InvalidInput(format!(
                    "tcp:// endpoint must include host:port (got `{trimmed}`)"
                )));
            }
            return Ok(Self::Tcp {
                addr: addr.to_owned(),
                is_tailscale: false,
            });
        }

        if let Some(rest) = trimmed.strip_prefix("ts://") {
            let addr = rest.trim_end_matches('/');
            if !addr.contains(':') || addr.is_empty() {
                return Err(RuntimeError::InvalidInput(format!(
                    "ts:// endpoint must include host:port (got `{trimmed}`)"
                )));
            }
            return Ok(Self::Tcp {
                addr: addr.to_owned(),
                is_tailscale: true,
            });
        }

        if let Some(rest) = trimmed.strip_prefix("ssh://") {
            let (authority, query) = match rest.split_once('?') {
                Some((a, q)) => (a, Some(q)),
                None => (rest, None),
            };
            let authority = authority.trim_end_matches('/');
            let (target, port) = if let Some((host_part, port_part)) = authority.rsplit_once(':')
                && port_part.chars().all(|c| c.is_ascii_digit())
                && !port_part.is_empty()
            {
                let parsed_port = port_part.parse::<u16>().map_err(|_| {
                    RuntimeError::InvalidInput(format!("invalid SSH port `{port_part}`"))
                })?;
                (host_part, Some(parsed_port))
            } else {
                (authority, None)
            };
            validate_ssh_token("target", target)?;

            let mut remote_bin = "epicradle".to_owned();
            let mut workspace = None;
            if let Some(q) = query {
                for pair in q.split('&') {
                    if pair.is_empty() {
                        continue;
                    }
                    let Some((k, v)) = pair.split_once('=') else {
                        return Err(RuntimeError::InvalidInput(format!(
                            "malformed SSH query parameter `{pair}`"
                        )));
                    };
                    match k {
                        "bin" => {
                            let v = decode_ssh_path("bin", v)?;
                            if v.starts_with('-') {
                                return Err(RuntimeError::InvalidInput(
                                    "SSH `bin` must not start with `-`".into(),
                                ));
                            }
                            remote_bin = v;
                        }
                        "workspace" => {
                            workspace = Some(decode_ssh_path("workspace", v)?);
                        }
                        other => {
                            return Err(RuntimeError::InvalidInput(format!(
                                "unknown SSH query parameter `{other}`"
                            )));
                        }
                    }
                }
            }
            return Ok(Self::SshStdio {
                target: target.to_owned(),
                port,
                remote_bin,
                workspace,
            });
        }

        Ok(Self::Unix(PathBuf::from(trimmed)))
    }
}

/// Detects runtime capabilities advertised by the local epiCradle node.
#[must_use]
pub fn detect_local_capabilities(sandbox_label: &str, model: &str) -> NodeCapabilities {
    let os = std::env::consts::OS.to_owned();
    let arch = std::env::consts::ARCH.to_owned();
    let mut tags = vec![
        format!("os:{os}"),
        format!("arch:{arch}"),
        format!("os:{os}-{arch}"),
        format!("sandbox:{sandbox_label}"),
    ];
    if os == "macos" && arch == "aarch64" {
        tags.push("gpu:metal".into());
    }
    NodeCapabilities {
        os,
        arch,
        tags,
        max_concurrent_slots: 4,
        models: if model.trim().is_empty() {
            Vec::new()
        } else {
            vec![model.to_owned()]
        },
        sandbox_backend: sandbox_label.to_owned(),
    }
}

fn trust_rank(trust: TrustLevel) -> u8 {
    match trust {
        TrustLevel::TrustedSystem => 4,
        TrustLevel::TrustedUser => 3,
        TrustLevel::WorkspaceData => 2,
        TrustLevel::UntrustedExternal => 1,
    }
}

/// Deterministically selects the best online peer node with available execution slots whose
/// advertised [`NodeCapabilities`] satisfy every constraint in `required_caps`.
#[must_use]
pub fn select_best_node<'a>(
    nodes: &'a [MeshNodeRecord],
    required_caps: &[String],
) -> Option<&'a MeshNodeRecord> {
    let mut candidates: Vec<&MeshNodeRecord> = nodes
        .iter()
        .filter(|n| {
            n.status == NodeStatus::Online
                && n.capabilities.max_concurrent_slots > 0
                && n.active_slots < n.capabilities.max_concurrent_slots
                && n.capabilities.matches_all(required_caps)
        })
        .collect();

    candidates.sort_by(|a, b| {
        let load_a =
            u64::from(a.active_slots) * 1000 / u64::from(a.capabilities.max_concurrent_slots);
        let load_b =
            u64::from(b.active_slots) * 1000 / u64::from(b.capabilities.max_concurrent_slots);
        load_a
            .cmp(&load_b)
            .then_with(|| trust_rank(b.trust).cmp(&trust_rank(a.trust)))
            .then_with(|| a.slug.cmp(&b.slug))
    });

    candidates.into_iter().next()
}

/// Plans node placement (`"local"` or a matching peer node slug) for every [`epicradle_swarm::SpecNode`] in `dag`.
pub fn plan_dag_placement(
    dag: &SpecDag,
    local_caps: &NodeCapabilities,
    peers: &[MeshNodeRecord],
) -> Result<Vec<NodePlacement>, RuntimeError> {
    let mut placements = Vec::with_capacity(dag.nodes.len());
    for node in &dag.nodes {
        let target_slug = if node.required_capabilities.is_empty()
            || local_caps.matches_all(&node.required_capabilities)
        {
            "local".to_owned()
        } else if let Some(peer) = select_best_node(peers, &node.required_capabilities) {
            peer.slug.clone()
        } else {
            return Err(RuntimeError::InvalidInput(format!(
                "no online Crew Mesh peer satisfies capabilities {:?} for DAG node `{}`",
                node.required_capabilities, node.id
            )));
        };
        placements.push(NodePlacement {
            dag_node_id: node.id.clone(),
            target_node_slug: target_slug,
            required_capabilities: node.required_capabilities.clone(),
        });
    }
    Ok(placements)
}

/// Synchronizes only missing BLAKE3 blobs from `source` to `target`, verifying every transferred digest.
pub async fn sync_cas_delta(
    source: &dyn KernelService,
    target: &dyn KernelService,
    hashes: &[BlobHash],
) -> Result<CasSyncReport, RuntimeError> {
    let mut seen = HashSet::with_capacity(hashes.len());
    let mut unique = Vec::with_capacity(hashes.len());
    for h in hashes {
        if seen.insert(h.clone()) {
            unique.push(h.clone());
        }
    }

    if unique.is_empty() {
        return Ok(CasSyncReport {
            requested: 0,
            already_present: 0,
            transferred: 0,
            bytes_transferred: 0,
            verified_hashes: Vec::new(),
        });
    }

    let missing = target.cas_missing_hashes(unique.clone()).await?;
    let missing_set: HashSet<BlobHash> = missing.iter().cloned().collect();
    let already_present = unique.len().saturating_sub(missing.len());
    let mut bytes_transferred = 0u64;
    let mut transferred = 0usize;

    for hash in &missing {
        let bytes = source.cas_get_blob(hash.clone()).await?.ok_or_else(|| {
            RuntimeError::Storage(epicradle_storage::StorageError::NotFound(format!(
                "source CAS missing requested blob `{hash}`"
            )))
        })?;
        let actual = BlobHash::digest(&bytes);
        if &actual != hash {
            return Err(RuntimeError::Transport(format!(
                "source CAS integrity error for `{hash}` (computed `{actual}`)"
            )));
        }
        bytes_transferred += bytes.len() as u64;
        let stored_hash = target.cas_put_blob(bytes).await?;
        if &stored_hash != hash {
            return Err(RuntimeError::Transport(format!(
                "target CAS digest mismatch after push: expected `{hash}`, got `{stored_hash}`"
            )));
        }
        transferred += 1;
    }

    let verified_hashes: Vec<BlobHash> = unique
        .into_iter()
        .filter(|h| !missing_set.contains(h) || missing.contains(h))
        .collect();

    Ok(CasSyncReport {
        requested: verified_hashes.len(),
        already_present,
        transferred,
        bytes_transferred,
        verified_hashes,
    })
}

/// Like [`dispatch_node_to_peer_in_session`], for callers that have no session to name. The taint
/// check and the `MeshDispatchCompleted` event then use the most recently updated local session,
/// which is only right when a single session is active. Prefer the `_in_session` form.
#[allow(clippy::too_many_arguments)]
pub async fn dispatch_node_to_peer(
    local_kernel: &LocalKernel,
    peer: &dyn KernelService,
    peer_node: &MeshNodeRecord,
    dag_node_id: String,
    prompt: String,
    input_blobs: &[BlobHash],
    human_principal: &str,
    human_role: SharedCrewRole,
    crewmate_slug: &str,
    mission_id: Option<MissionId>,
    cancel: CancellationToken,
) -> Result<MeshDispatchReceipt, RuntimeError> {
    let session = local_kernel.list_sessions(1).await?.into_iter().next();
    dispatch_inner(
        local_kernel,
        session.map(|s| s.id),
        peer,
        peer_node,
        dag_node_id,
        prompt,
        input_blobs,
        human_principal,
        human_role,
        crewmate_slug,
        mission_id,
        cancel,
    )
    .await
}

/// Authorizes via Cedar, delta-syncs input blobs by `BlobHash`, dispatches a remote turn onto
/// `peer`, pulls back its proof-carrying output artifact blob, and records `MeshDispatchCompleted`
/// on `local_session`. Taint is read from `local_session`. A remote turn that does not end with
/// `Stop` is an error, not a verified result.
#[allow(clippy::too_many_arguments)]
pub async fn dispatch_node_to_peer_in_session(
    local_kernel: &LocalKernel,
    local_session: SessionId,
    peer: &dyn KernelService,
    peer_node: &MeshNodeRecord,
    dag_node_id: String,
    prompt: String,
    input_blobs: &[BlobHash],
    human_principal: &str,
    human_role: SharedCrewRole,
    crewmate_slug: &str,
    mission_id: Option<MissionId>,
    cancel: CancellationToken,
) -> Result<MeshDispatchReceipt, RuntimeError> {
    dispatch_inner(
        local_kernel,
        Some(local_session),
        peer,
        peer_node,
        dag_node_id,
        prompt,
        input_blobs,
        human_principal,
        human_role,
        crewmate_slug,
        mission_id,
        cancel,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_inner(
    local_kernel: &LocalKernel,
    local_session: Option<SessionId>,
    peer: &dyn KernelService,
    peer_node: &MeshNodeRecord,
    dag_node_id: String,
    prompt: String,
    input_blobs: &[BlobHash],
    human_principal: &str,
    human_role: SharedCrewRole,
    crewmate_slug: &str,
    mission_id: Option<MissionId>,
    cancel: CancellationToken,
) -> Result<MeshDispatchReceipt, RuntimeError> {
    let started = Instant::now();
    let tainted = match local_session {
        Some(id) => local_kernel.is_session_tainted(id)?,
        None => local_kernel.policy_snapshot().tainted,
    };
    let node_trusted = peer_node.trust != TrustLevel::UntrustedExternal;
    let audit = local_kernel.evaluate_mesh_policy(&MeshPolicyInput {
        human_principal: human_principal.to_owned(),
        human_role,
        crewmate_principal: format!("crewmate:{crewmate_slug}"),
        node_principal: peer_node.principal.clone(),
        node_trusted,
        tainted,
    });
    if audit.effect != PolicyEffect::Allow {
        return Err(RuntimeError::PolicyDenied(audit.reason));
    }

    let input_sync = sync_cas_delta(local_kernel, peer, input_blobs).await?;
    let remote_session = peer
        .create_session(format!("Mesh {}/{}", peer_node.slug, dag_node_id))
        .await?;

    let digest_list = if input_blobs.is_empty() {
        "none".to_owned()
    } else {
        input_blobs
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let remote_prompt =
        format!("[Federated Mesh Node `{dag_node_id}` | CAS Inputs: {digest_list}]\n\n{prompt}");

    let finish = peer
        .submit_turn(remote_session.id, remote_prompt, cancel, None)
        .await?;
    if finish != FinishReason::Stop {
        return Err(RuntimeError::Tool(format!(
            "remote node `{}` did not finish `{dag_node_id}` ({finish:?}); its output is not trusted",
            peer_node.slug
        )));
    }

    let remote_events = peer.load_events(remote_session.id).await?;
    let mut reply_chunks = Vec::new();
    for env in &remote_events {
        if let EventKind::AssistantMessage { message, .. } = &env.kind {
            let txt = SecretRedactor::redact(&message.joined_text()).text;
            if !txt.trim().is_empty() {
                reply_chunks.push(txt);
            }
        }
    }
    let summary_body = if reply_chunks.is_empty() {
        format!(
            "Remote node `{dag_node_id}` finished on `{}` with empty output.",
            peer_node.slug
        )
    } else {
        reply_chunks.join("\n\n")
    };

    let safe_node: String = dag_node_id
        .chars()
        .map(|c| {
            let lower = c.to_ascii_lowercase();
            if lower.is_ascii_lowercase() || lower.is_ascii_digit() || lower == '-' {
                lower
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_owned();
    let safe_node = if safe_node.is_empty() {
        "node".to_owned()
    } else {
        safe_node
    };
    let artifact_slug = format!("mesh-{}-{safe_node}", peer_node.slug);
    let remote_artifact = peer
        .publish_artifact(
            remote_session.id,
            artifact_slug,
            format!("Mesh Output: {} ({dag_node_id})", peer_node.slug),
            ArtifactKind::Report,
            "text/markdown".into(),
            summary_body.into_bytes(),
            None,
        )
        .await?;

    let output_sync = sync_cas_delta(
        peer,
        local_kernel,
        std::slice::from_ref(&remote_artifact.blob_hash),
    )
    .await?;

    let duration_ms = started.elapsed().as_millis() as u64;
    if let Some(session_id) = local_session {
        let _ = local_kernel.persist_and_emit_public(
            &session_id,
            EventKind::MeshDispatchCompleted {
                node_id: peer_node.id,
                slug: peer_node.slug.clone(),
                dag_node_id: dag_node_id.clone(),
                output_blob_hash: Some(remote_artifact.blob_hash.clone()),
                duration_ms,
            },
        );
    }

    Ok(MeshDispatchReceipt {
        node_id: peer_node.id,
        node_slug: peer_node.slug.clone(),
        mission_id,
        dag_node_id,
        remote_session_id: remote_session.id,
        input_blobs_synced: input_sync.transferred,
        output_blobs_synced: output_sync.transferred,
        output_artifact_hash: Some(remote_artifact.blob_hash),
        duration_ms,
        verified: true,
    })
}
