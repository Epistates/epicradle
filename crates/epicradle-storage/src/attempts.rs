//! Durable per-attempt holds, revisioned receipts and session spending.
use crate::{EventStore, StorageError};
use connectllm_core::{AttemptOutcome, AttemptQuote, AttemptReceipt, Measurement};
use epicradle_types::{EventId, SessionId};
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension as _, TransactionBehavior, params};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS provider_attempts (
    attempt_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK(revision >= 0),
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    request_id TEXT NOT NULL,
    started_at INTEGER NOT NULL,
    recorded_at INTEGER NOT NULL,
    amount INTEGER CHECK(amount >= 0),
    unresolved INTEGER NOT NULL,
    snapshot TEXT NOT NULL,
    PRIMARY KEY(attempt_id,revision)
);
CREATE INDEX IF NOT EXISTS crew_budget ON crewmates(front_desk_session_id,daily_budget_usd);
CREATE INDEX IF NOT EXISTS attempt_request ON provider_attempts(session_id, request_id, started_at);
CREATE VIEW IF NOT EXISTS current_attempts AS
    SELECT a.* FROM provider_attempts a WHERE NOT EXISTS
        (SELECT 1 FROM provider_attempts b WHERE b.attempt_id=a.attempt_id AND b.revision>a.revision);
CREATE INDEX IF NOT EXISTS budget_by_request ON events(session_id,json_extract(payload_json,'$.kind.request_id'))
    WHERE kind='budget_recorded';
";

// Each request contributes either its current attempt rows or its legacy charge.
// A surviving revision-zero row remains chargeable even without a terminal event.
fn totals(
    db: &Connection,
    session: &SessionId,
    since: Option<i64>,
) -> Result<(u64, bool), StorageError> {
    let mut stmt = db.prepare_cached("
        SELECT COALESCE(SUM(amount),0), COALESCE(MAX(unknown),0) FROM (
          SELECT amount, amount IS NULL AS unknown FROM current_attempts
           WHERE session_id=?1 AND (?2 IS NULL OR started_at>=?2)
          UNION ALL
          SELECT CAST(ROUND(json_extract(e.payload_json,'$.kind.cost_usd') * 1000000) AS INTEGER),0
            FROM events e WHERE e.session_id=?1 AND e.kind='budget_recorded'
            AND (?2 IS NULL OR unixepoch(e.timestamp)>=?2)
            AND NOT EXISTS (SELECT 1 FROM current_attempts a WHERE a.session_id=e.session_id AND a.amount IS NOT NULL
                AND a.request_id=json_extract(e.payload_json,'$.kind.request_id'))
        )")?;
    let (sum, unknown) = stmt.query_row(params![session.to_string(), since], |r| {
        Ok((r.get::<_, i64>(0)?, r.get(1)?))
    })?;
    Ok((unsigned(sum)?, unknown))
}

// Sessions that spend on a crewmate's budget: its front-desk session and every child, subagent
// or worker session started under it (they carry the front desk as `root_session_id`, or the
// crewmate's id).
const CREW_SESSIONS: &str =
    "SELECT s.id FROM sessions s WHERE s.id=?1 OR s.root_session_id=?1 OR s.crewmate_id=?3";

// Like `totals`, but over every session of one crewmate (`?1` front desk, `?3` crewmate id).
fn crew_totals(
    db: &Connection,
    front_desk: &str,
    crewmate: &str,
    since: Option<i64>,
) -> Result<(u64, bool), StorageError> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT COALESCE(SUM(amount),0), COALESCE(MAX(unknown),0) FROM (
          SELECT amount, amount IS NULL AS unknown FROM current_attempts
           WHERE session_id IN ({CREW_SESSIONS}) AND (?2 IS NULL OR started_at>=?2)
          UNION ALL
          SELECT CAST(ROUND(json_extract(e.payload_json,'$.kind.cost_usd') * 1000000) AS INTEGER),0
            FROM events e WHERE e.session_id IN ({CREW_SESSIONS}) AND e.kind='budget_recorded'
            AND (?2 IS NULL OR unixepoch(e.timestamp)>=?2)
            AND NOT EXISTS (SELECT 1 FROM current_attempts a WHERE a.session_id=e.session_id AND a.amount IS NOT NULL
                AND a.request_id=json_extract(e.payload_json,'$.kind.request_id'))
        )"
    ))?;
    let (sum, unknown) = stmt.query_row(params![front_desk, since, crewmate], |r| {
        Ok((r.get::<_, i64>(0)?, r.get(1)?))
    })?;
    Ok((unsigned(sum)?, unknown))
}

#[derive(serde::Serialize)]
pub struct StoredAttempt {
    pub attempt_id: String,
    pub request_id: String,
    pub started_at_unix: i64,
    pub recorded_at_unix: i64,
    pub revision: u64,
    pub unresolved: bool,
    pub retained_microdollars: Option<u64>,
    pub snapshot: serde_json::Value,
}

fn invalid(message: &str) -> StorageError {
    StorageError::CorruptData(message.into())
}

fn signed(n: u64) -> Result<i64, StorageError> {
    i64::try_from(n).map_err(|_| invalid("attempt value exceeds SQLite range"))
}
fn unsigned(n: i64) -> Result<u64, StorageError> {
    u64::try_from(n).map_err(|_| invalid("negative accounting value"))
}

fn insert_receipt(
    db: &Connection,
    session: &SessionId,
    receipt: &AttemptReceipt,
) -> Result<bool, StorageError> {
    let q = &receipt.quote;
    if receipt.revision == 0 {
        return Err(invalid("receipt needs a positive revision"));
    }
    let previous:Option<(String,i64,i64,String)>=db.query_row(
        "SELECT session_id,revision,started_at,snapshot FROM provider_attempts WHERE attempt_id=?1 ORDER BY revision DESC LIMIT 1",
        [&q.attempt_id], |row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?))).optional()?;
    let now = Timestamp::now().as_second();
    let started = if let Some((owner, revision, started, raw)) = previous {
        let quote = if revision == 0 {
            serde_json::from_str(&raw)?
        } else {
            serde_json::from_str::<AttemptReceipt>(&raw)?.quote
        };
        if owner != session.to_string() || *q != quote {
            return Err(invalid("attempt ownership or quote mismatch"));
        }
        if receipt.revision <= unsigned(revision)? {
            return Ok(false);
        }
        started
    } else if receipt.measurement == Measurement::NeverDispatched {
        now
    } else {
        return Err(invalid("missing attempt reservation"));
    };
    let unresolved = !matches!(
        receipt.measurement,
        Measurement::Confirmed | Measurement::NeverDispatched
    );
    db.execute(
        "INSERT INTO provider_attempts VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        params![
            q.attempt_id,
            signed(receipt.revision)?,
            session.to_string(),
            q.request_id,
            started,
            now,
            receipt.retained_microdollars.map(signed).transpose()?,
            unresolved,
            serde_json::to_string(receipt)?
        ],
    )?;
    Ok(true)
}

/// Crewmates with a daily cap whose budget `session` spends from: the one it is the front desk
/// of, the one it belongs to, or the one whose front-desk session is its root. Returns
/// `(crewmate id, front-desk session id, daily USD cap)`.
fn crewmates_billing_to(
    db: &Connection,
    session: &SessionId,
) -> Result<Vec<(String, String, f64)>, StorageError> {
    let mut stmt = db.prepare_cached(
        "SELECT c.id, c.front_desk_session_id, c.daily_budget_usd FROM crewmates c
         WHERE c.daily_budget_usd IS NOT NULL AND (
            c.front_desk_session_id=?1
            OR c.front_desk_session_id=(SELECT root_session_id FROM sessions WHERE id=?1)
            OR c.id=(SELECT crewmate_id FROM sessions WHERE id=?1))",
    )?;
    let rows = stmt.query_map([session.to_string()], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

impl EventStore {
    /// Atomically check the session ceiling and persist admission before dispatch.
    pub fn reserve_attempt(
        &mut self,
        session: &SessionId,
        quote: &AttemptQuote,
        ceiling: Option<u64>,
    ) -> Result<bool, StorageError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM provider_attempts WHERE attempt_id=?1)",
            [&quote.attempt_id],
            |r| r.get::<_, bool>(0),
        )? {
            return Err(invalid("attempt ID already used"));
        }
        let now = Timestamp::now().as_second();
        // Recheck the rolling crewmate limit here too. A single turn can make
        // several calls and each can cause several billable upstream attempts.
        let fits = |spent: u64, unknown: bool, cap: u64| {
            !unknown
                && quote
                    .upper_microdollars
                    .is_some_and(|v| spent.checked_add(v).is_some_and(|total| total <= cap))
        };
        if let Some(cap) = ceiling {
            let (spent, unknown) = totals(&tx, session, None)?;
            if !fits(spent, unknown, cap) {
                return Ok(false);
            }
        }
        // A crewmate's daily cap covers its front-desk session and every child, subagent and
        // worker session started under it, so the check runs over the whole team.
        for (crewmate, front_desk, usd) in crewmates_billing_to(&tx, session)? {
            let cap = (usd * 1_000_000.0).floor() as u64;
            let (spent, unknown) = crew_totals(&tx, &front_desk, &crewmate, Some(now - 86_400))?;
            if !fits(spent, unknown, cap) {
                return Ok(false);
            }
        }
        tx.execute(
            "INSERT INTO provider_attempts VALUES (?1,0,?2,?3,?4,?4,?5,1,?6)",
            params![
                quote.attempt_id,
                session.to_string(),
                quote.request_id,
                now,
                quote.upper_microdollars.map(signed).transpose()?,
                serde_json::to_string(quote)?
            ],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Late or duplicate delivery never replaces a newer receipt.
    pub fn record_receipt(
        &mut self,
        session: &SessionId,
        receipt: &AttemptReceipt,
    ) -> Result<bool, StorageError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let applied = insert_receipt(&tx, session, receipt)?;
        tx.commit()?;
        Ok(applied)
    }

    /// Apply an externally verified final amount with optimistic concurrency control.
    pub fn confirm_attempt(
        &mut self,
        session: &SessionId,
        attempt: &str,
        revision: u64,
        cost: u64,
    ) -> Result<(), StorageError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let raw:String=tx.query_row("SELECT snapshot FROM current_attempts WHERE session_id=?1 AND attempt_id=?2 AND revision=?3",
            params![session.to_string(),attempt,signed(revision)?], |r|r.get(0)).optional()?.ok_or_else(||StorageError::NotFound(format!("{attempt} revision {revision}")))?;
        let confirmed = if revision == 0 {
            AttemptReceipt {
                quote: serde_json::from_str(&raw)?,
                revision: 1,
                outcome: AttemptOutcome::Dropped,
                measurement: Measurement::Confirmed,
                provider_request_id: None,
                usage: connectllm_core::Usage::default(),
                provider_microdollars: Some(cost),
                estimated_microdollars: None,
                retained_microdollars: Some(cost),
            }
        } else {
            serde_json::from_str::<AttemptReceipt>(&raw)?
                .confirmed(cost)
                .ok_or_else(|| invalid("cannot confirm an undispatched attempt"))?
        };
        insert_receipt(&tx, session, &confirmed)?;
        tx.commit()?;
        Ok(())
    }

    /// Return the latest snapshot per attempt, including open holds.
    pub fn provider_attempts(
        &self,
        session: &SessionId,
        unresolved_only: bool,
    ) -> Result<Vec<StoredAttempt>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT revision,unresolved,amount,snapshot,attempt_id,request_id,started_at,recorded_at FROM current_attempts
            WHERE session_id=?1 AND (NOT ?2 OR unresolved) ORDER BY started_at,attempt_id",
        )?;
        let mut rows = stmt.query(params![session.to_string(), unresolved_only])?;
        let mut records = vec![];
        while let Some(r) = rows.next()? {
            records.push(StoredAttempt {
                attempt_id: r.get(4)?,
                request_id: r.get(5)?,
                started_at_unix: r.get(6)?,
                recorded_at_unix: r.get(7)?,
                revision: unsigned(r.get(0)?)?,
                unresolved: r.get(1)?,
                retained_microdollars: r.get::<_, Option<i64>>(2)?.map(unsigned).transpose()?,
                snapshot: serde_json::from_str(&r.get::<_, String>(3)?)?,
            });
        }
        Ok(records)
    }

    /// All holds and settled charges for one logical request, in microdollars.
    pub fn request_charge(
        &self,
        session: &SessionId,
        request: EventId,
    ) -> Result<Option<u64>, StorageError> {
        self.conn
            .query_row(
                "SELECT SUM(amount) FROM current_attempts WHERE session_id=?1 AND request_id=?2",
                params![session.to_string(), request.to_string()],
                |r| r.get::<_, Option<i64>>(0),
            )?
            .map(unsigned)
            .transpose()
    }

    /// Replace replayed estimates only for sessions that have durable attempt data.
    pub fn effective_spend(&self, session: &SessionId) -> Result<Option<f64>, StorageError> {
        if !self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM provider_attempts WHERE session_id=?1)",
            [session.to_string()],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(None);
        }
        Ok(Some(
            totals(&self.conn, session, None)?.0 as f64 / 1_000_000.0,
        ))
    }

    /// Spend since `since` of one crewmate: its front-desk session plus every child, subagent and
    /// worker session under it. Counts each attempt once, including outstanding reservations.
    pub fn crewmate_spend_since(
        &self,
        crewmate: &epicradle_types::CrewmateId,
        since: Timestamp,
    ) -> Result<f64, StorageError> {
        let id = crewmate.to_string();
        let front_desk: Option<String> = self
            .conn
            .query_row(
                "SELECT front_desk_session_id FROM crewmates WHERE id=?1",
                [&id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(front_desk) = front_desk else {
            return Ok(0.0);
        };
        Ok(
            crew_totals(&self.conn, &front_desk, &id, Some(since.as_second()))?.0 as f64
                / 1_000_000.0,
        )
    }

    /// Count each attempt once, including outstanding reservations.
    pub fn session_spend_since(
        &self,
        session: &SessionId,
        since: Timestamp,
    ) -> Result<f64, StorageError> {
        Ok(totals(&self.conn, session, Some(since.as_second()))?.0 as f64 / 1_000_000.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use connectllm_core::PriceSource;
    use epicradle_types::{BlobHash, EventKind};

    fn quote(request: EventId, upper: Option<u64>) -> AttemptQuote {
        AttemptQuote {
            request_id: request.to_string(),
            attempt_id: EventId::new().to_string(),
            model: "model".into(),
            endpoint: "ep".into(),
            price_source: PriceSource::Catalog,
            pricing: None,
            upper_microdollars: upper,
            remaining_microdollars: Some(100),
        }
    }

    #[test]
    fn attempt_holds_survive_restart_and_receipts_replace_estimates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.db");
        let mut store = EventStore::open(&path).unwrap();
        let session = store
            .create_session(dir.path(), "test", "model", BlobHash::digest(b"test"))
            .unwrap()
            .id;
        let since = Timestamp::now();
        let request = EventId::new();
        let first = quote(request, Some(80));
        let second = quote(request, Some(30));
        assert!(store.reserve_attempt(&session, &first, Some(100)).unwrap());
        drop(store);
        let mut store = EventStore::open(&path).unwrap();
        assert!(!store.reserve_attempt(&session, &second, Some(100)).unwrap());
        assert_eq!(store.request_charge(&session, request).unwrap(), Some(80));
        let receipt = AttemptReceipt {
            quote: first.clone(),
            revision: 1,
            outcome: AttemptOutcome::Success,
            measurement: Measurement::Estimated,
            provider_request_id: None,
            usage: connectllm_core::Usage::default(),
            provider_microdollars: None,
            estimated_microdollars: Some(15),
            retained_microdollars: Some(15),
        };
        assert!(store.record_receipt(&session, &receipt).unwrap());
        assert!(!store.record_receipt(&session, &receipt).unwrap());
        for (request_id, cost_usd) in [(Some(request), 0.000_015), (None, 0.000_005)] {
            store
                .append_event(
                    &session,
                    None,
                    EventKind::BudgetRecorded {
                        request_id,
                        cost_usd,
                        usage: epicradle_types::UsageMetrics::default(),
                        provider_usage: None,
                    },
                )
                .unwrap();
        }
        assert!(store.reserve_attempt(&session, &second, Some(100)).unwrap());
        assert_eq!(store.provider_attempts(&session, true).unwrap().len(), 2);
        store
            .confirm_attempt(&session, &first.attempt_id, 1, 10)
            .unwrap();
        assert!(
            store
                .confirm_attempt(&session, &first.attempt_id, 1, 99)
                .is_err()
        );
        assert!(!store.record_receipt(&session, &receipt).unwrap());
        assert_eq!(store.request_charge(&session, request).unwrap(), Some(40));
        assert_eq!(store.effective_spend(&session).unwrap(), Some(0.000_045));
        assert_eq!(
            store.session_spend_since(&session, since).unwrap(),
            0.000_045
        );
        store
            .confirm_attempt(&session, &second.attempt_id, 0, 0)
            .unwrap();
        assert!(store.provider_attempts(&session, true).unwrap().is_empty());
        assert_eq!(store.effective_spend(&session).unwrap(), Some(0.000_015));
        assert!(store.reserve_attempt(&session, &first, None).is_err());
    }

    #[test]
    fn concurrent_attempts_share_the_rolling_crewmate_limit() {
        use epicradle_types::{CrewmateId, CrewmateRecord, CrewmateStatus};
        use std::sync::{Arc, Barrier};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.db");
        let mut first = EventStore::open(&path).unwrap();
        let session = first
            .create_session(dir.path(), "test", "model", BlobHash::digest(b"test"))
            .unwrap()
            .id;
        let now = Timestamp::now();
        first
            .insert_crewmate(&CrewmateRecord {
                id: CrewmateId::new(),
                slug: "test".into(),
                display_name: "test".into(),
                role: "tester".into(),
                workspace: dir.path().into(),
                front_desk_session_id: session,
                model: "model".into(),
                daily_budget_usd: Some(1.0),
                harness_overlay: None,
                status: CrewmateStatus::Active,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        let second = EventStore::open(&path).unwrap();
        let gate = Arc::new(Barrier::new(2));
        let workers = [first, second].map(|mut store| {
            let gate = gate.clone();
            std::thread::spawn(move || {
                let q = quote(EventId::new(), Some(600_000));
                gate.wait();
                store.reserve_attempt(&session, &q, None).unwrap()
            })
        });
        let results = workers.map(|w| w.join().unwrap());
        assert_ne!(results[0], results[1]);
        let store = EventStore::open(&path).unwrap();
        assert_eq!(store.effective_spend(&session).unwrap(), Some(0.6));
    }

    #[test]
    fn unknown_attempts_block_capped_admission_only_in_their_session() {
        let mut store = EventStore::open_in_memory().unwrap();
        let mut session = || {
            store
                .create_session(
                    std::path::Path::new("."),
                    "test",
                    "model",
                    BlobHash::digest(b"test"),
                )
                .unwrap()
                .id
        };
        let a = session();
        let b = session();
        let q = quote(EventId::new(), None);
        assert!(!store.reserve_attempt(&a, &q, Some(100)).unwrap());
        assert!(store.reserve_attempt(&a, &q, None).unwrap());
        let other = quote(EventId::new(), Some(10));
        assert!(!store.reserve_attempt(&a, &other, Some(100)).unwrap());
        assert!(store.reserve_attempt(&b, &other, Some(100)).unwrap());
        assert!(store.confirm_attempt(&b, &q.attempt_id, 0, 0).is_err());
        assert!(
            store
                .confirm_attempt(&a, &q.attempt_id, 0, u64::MAX)
                .is_err()
        );
        assert_eq!(store.provider_attempts(&a, true).unwrap().len(), 1);
    }

    #[test]
    fn crewmate_daily_cap_counts_child_and_worker_sessions() {
        use epicradle_types::{CrewmateId, CrewmateRecord, CrewmateStatus, ModelClassConfig};
        let dir = tempfile::tempdir().unwrap();
        let mut store = EventStore::open(&dir.path().join("ledger.db")).unwrap();
        let fingerprint = BlobHash::digest(b"test");
        let front = store
            .create_session(dir.path(), "front", "model", fingerprint.clone())
            .unwrap()
            .id;
        let other = store
            .create_session(dir.path(), "other", "model", fingerprint.clone())
            .unwrap()
            .id;
        let now = Timestamp::now();
        let crewmate = CrewmateId::new();
        store
            .insert_crewmate(&CrewmateRecord {
                id: crewmate,
                slug: "crew".into(),
                display_name: "crew".into(),
                role: "tester".into(),
                workspace: dir.path().into(),
                front_desk_session_id: front,
                model: "model".into(),
                daily_budget_usd: Some(1.0),
                harness_overlay: None,
                status: CrewmateStatus::Active,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
        let child = store
            .create_child_session(
                dir.path(),
                "child",
                "model",
                ModelClassConfig::default(),
                fingerprint.clone(),
                front,
                front,
                None,
                None,
            )
            .unwrap()
            .id;
        let grandchild = store
            .create_child_session(
                dir.path(),
                "grandchild",
                "model",
                ModelClassConfig::default(),
                fingerprint,
                child,
                front,
                None,
                None,
            )
            .unwrap()
            .id;
        // The worker spends 0.6 USD; the front desk then cannot reserve another 0.6.
        assert!(
            store
                .reserve_attempt(&grandchild, &quote(EventId::new(), Some(600_000)), None)
                .unwrap()
        );
        assert!(
            !store
                .reserve_attempt(&front, &quote(EventId::new(), Some(600_000)), None)
                .unwrap()
        );
        // A sibling worker is held to the same pool.
        assert!(
            !store
                .reserve_attempt(&child, &quote(EventId::new(), Some(600_000)), None)
                .unwrap()
        );
        assert!(
            store
                .reserve_attempt(&child, &quote(EventId::new(), Some(400_000)), None)
                .unwrap()
        );
        // Unrelated sessions are not capped by this crewmate.
        assert!(
            store
                .reserve_attempt(&other, &quote(EventId::new(), Some(5_000_000)), None)
                .unwrap()
        );
        let since = Timestamp::from_second(now.as_second() - 60).unwrap();
        assert_eq!(store.crewmate_spend_since(&crewmate, since).unwrap(), 1.0);
    }
}
