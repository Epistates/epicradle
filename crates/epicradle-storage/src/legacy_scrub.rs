//! One-time removal of secret tool arguments from events stored by older builds.
//!
//! Builds before `Tool::sensitive_arguments` stored every tool argument as given, so an old
//! `schedule_create` call may still carry its `webhook_secret` in the log. The event rows are
//! rewritten with the same `[redacted]` marker the kernel uses now. The hash chain of an
//! affected session is rebuilt from the first changed event, because a changed payload changes
//! every hash after it. A session whose chain does not verify first is left alone: rebuilding it
//! would hide the damage.
//!
//! The work runs in the open transaction of the store and is recorded in `schema_meta`, so it
//! runs once. It also asks for the write-ahead log to be truncated (see
//! `EventStore::scrub_wal_if_pending`), so the old bytes do not stay in the log.

use std::str::FromStr;

use epicradle_types::SessionId;
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::Value;

use crate::event_store::{EventStore, StorageError, compute_event_hash};

/// `schema_meta` key set when the scrub has covered every session.
const DONE_KEY: &str = "event_secret_scrub";

/// Prefix of the `schema_meta` key that marks a session this scrub rewrote. The value is the
/// sequence number of the first rewritten event. See [`scrub_cutoff_key`].
const CUTOFF_PREFIX: &str = "legacy_scrub_first_seq:";

/// The `schema_meta` key that holds the first rewritten sequence number of `session`.
///
/// The rewrite changed what an old request would have held, so a thinking block the model made
/// after that event no longer matches the history. Replay drops those blocks.
pub(crate) fn scrub_cutoff_key(session: &str) -> String {
    format!("{CUTOFF_PREFIX}{session}")
}

/// What stored events replace a secret argument with (the kernel uses the same text).
const REDACTED: &str = "[redacted]";

/// Tools whose arguments held secrets before they were redacted at write time.
const SECRET_ARGUMENTS: &[(&str, &[&str])] = &[("schedule_create", &["webhook_secret"])];

/// Redacts the secret arguments in every stored event, once. Returns the events changed.
pub(crate) fn scrub_tool_secrets(tx: &Transaction<'_>) -> Result<usize, StorageError> {
    let done: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM schema_meta WHERE key = ?1)",
        params![DONE_KEY],
        |r| r.get(0),
    )?;
    if done {
        return Ok(0);
    }
    let mut changed = 0;
    let mut skipped = 0;
    for session in sessions_to_scrub(tx)? {
        match scrub_session(tx, &session)? {
            Some(n) => changed += n,
            None => skipped += 1,
        }
    }
    if changed > 0 {
        tracing::info!(
            changed,
            "redacted old secret tool arguments in stored events"
        );
        tx.execute(
            "INSERT OR REPLACE INTO schema_meta (key, value) VALUES (?1, ?2)",
            params![
                crate::secrets::SCRUB_PENDING_KEY,
                ulid::Ulid::generate().to_string()
            ],
        )?;
    }
    if skipped == 0 {
        tx.execute(
            "INSERT INTO schema_meta (key, value) VALUES (?1, '1')",
            params![DONE_KEY],
        )?;
    }
    Ok(changed)
}

/// Sessions with an event that may name one of the secret arguments.
fn sessions_to_scrub(tx: &Transaction<'_>) -> Result<Vec<String>, StorageError> {
    let mut found = std::collections::BTreeSet::new();
    let mut stmt = tx.prepare(
        "SELECT DISTINCT session_id FROM events
         WHERE payload_json LIKE ?1 ESCAPE '\\' AND payload_json LIKE ?2 ESCAPE '\\'",
    )?;
    for (tool, arguments) in SECRET_ARGUMENTS {
        for argument in *arguments {
            let rows = stmt.query_map(
                params![format!("%\"{tool}\"%"), format!("%\"{argument}\"%")],
                |r| r.get::<_, String>(0),
            )?;
            for row in rows {
                found.insert(row?);
            }
        }
    }
    Ok(found.into_iter().collect())
}

/// Returns the events changed, or `None` when the session was left alone.
fn scrub_session(tx: &Transaction<'_>, session: &str) -> Result<Option<usize>, StorageError> {
    let sid = SessionId::from_str(session).map_err(|e| StorageError::CorruptData(e.to_string()))?;
    if !EventStore::verify_chain(tx, &sid)? {
        tracing::warn!(
            session,
            "old secret arguments were not redacted: the event chain of this session does not verify"
        );
        return Ok(None);
    }
    let mut rows =
        tx.prepare("SELECT seq, payload_json FROM events WHERE session_id = ?1 ORDER BY seq")?;
    let events: Vec<(i64, String)> = rows
        .query_map(params![session], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut prev = String::from("genesis");
    let mut changed = 0;
    let mut rewriting = false;
    for (seq, payload) in events {
        let mut payload = payload;
        let mut value: Value = serde_json::from_str(&payload)?;
        if redact(&mut value) {
            payload = serde_json::to_string(&value)?;
            changed += 1;
            if !rewriting {
                tx.execute(
                    "INSERT OR REPLACE INTO schema_meta (key, value) VALUES (?1, ?2)",
                    params![scrub_cutoff_key(session), seq.to_string()],
                )?;
            }
            rewriting = true;
        }
        if rewriting {
            let hash =
                compute_event_hash(session, u64::try_from(seq).unwrap_or(0), &prev, &payload);
            tx.execute(
                "UPDATE events SET payload_json = ?3, event_hash = ?4
                 WHERE session_id = ?1 AND seq = ?2",
                params![session, seq, payload, hash],
            )?;
            prev = hash;
        } else {
            prev = tx
                .query_row(
                    "SELECT event_hash FROM events WHERE session_id = ?1 AND seq = ?2",
                    params![session, seq],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten()
                .ok_or_else(|| StorageError::CorruptData("missing event hash".into()))?;
        }
    }
    if rewriting {
        tx.execute(
            "UPDATE event_heads SET hash = ?2 WHERE session_id = ?1",
            params![session, prev],
        )?;
    }
    Ok(Some(changed))
}

/// Replaces the secret arguments of every tool call found in `value`. Returns whether any
/// changed.
fn redact(value: &mut Value) -> bool {
    let mut changed = false;
    match value {
        Value::Object(map) => {
            let secrets = map
                .get("name")
                .and_then(Value::as_str)
                .and_then(|name| SECRET_ARGUMENTS.iter().find(|(tool, _)| *tool == name))
                .map(|(_, arguments)| *arguments);
            if let (Some(secrets), Some(Value::Object(arguments))) =
                (secrets, map.get_mut("arguments"))
            {
                for name in secrets {
                    if let Some(secret) = arguments.get_mut(*name)
                        && !secret.is_null()
                        && secret.as_str() != Some(REDACTED)
                    {
                        *secret = Value::String(REDACTED.to_owned());
                        changed = true;
                    }
                }
            }
            for child in map.values_mut() {
                changed |= redact(child);
            }
        }
        Value::Array(items) => {
            for child in items {
                changed |= redact(child);
            }
        }
        _ => {}
    }
    changed
}
