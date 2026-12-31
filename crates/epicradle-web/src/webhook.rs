//! HMAC verification for inbound external webhooks, with a timestamp window and replay
//! protection.
//!
//! A sender signs `"{timestamp}.{body}"` with HMAC-SHA256 and sends the hex digest in
//! `X-epiCradle-Signature-256` (or `X-Hub-Signature-256`, optionally prefixed `sha256=`) next to the
//! Unix-seconds timestamp in `X-epiCradle-Timestamp`. A signed request needs no bearer token.

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

use crate::security::ct_eq;
use epicradle_types::sync::lock;

/// Header carrying the Unix-seconds timestamp covered by the signature.
pub const TIMESTAMP_HEADER: &str = "x-epicradle-timestamp";

/// Accepted clock skew between sender and server, in seconds.
pub const TIMESTAMP_WINDOW_SECS: i64 = 300;

/// Most signatures remembered for replay detection.
const MAX_REMEMBERED: usize = 10_000;

/// Why a signed webhook was rejected. Maps to an HTTP status through [`WebhookReject::status`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebhookReject {
    /// The signature header is absent.
    MissingSignature,
    /// The timestamp header is absent or not a number.
    MissingTimestamp,
    /// The timestamp is outside the accepted window.
    StaleTimestamp,
    /// The signature does not match.
    BadSignature,
    /// The same signature was already accepted inside the window.
    Replayed,
}

impl WebhookReject {
    /// HTTP status for this rejection.
    #[must_use]
    pub const fn status(self) -> u16 {
        match self {
            Self::Replayed => 409,
            _ => 401,
        }
    }

    /// Short message safe to return to the sender.
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::MissingSignature => "missing required webhook HMAC signature",
            Self::MissingTimestamp => "missing or invalid X-epiCradle-Timestamp header",
            Self::StaleTimestamp => "webhook timestamp is outside the accepted window",
            Self::BadSignature => "invalid webhook HMAC-SHA256 signature",
            Self::Replayed => "webhook replay rejected",
        }
    }
}

/// Remembers recently accepted signatures so a captured request cannot be replayed.
#[derive(Debug, Default)]
pub struct ReplayGuard {
    seen: Mutex<HashMap<String, i64>>,
}

impl ReplayGuard {
    /// Creates an empty guard.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records `signature` at `now`. Returns `false` when it was already seen in the window.
    fn remember(&self, signature: &str, now: i64) -> bool {
        let mut seen = lock(&self.seen);
        let horizon = now.saturating_sub(2 * TIMESTAMP_WINDOW_SECS);
        if seen.len() >= MAX_REMEMBERED {
            seen.retain(|_, at| *at >= horizon);
        }
        if seen.len() >= MAX_REMEMBERED {
            // Fail closed rather than grow without bound under a flood of valid signatures.
            return false;
        }
        if seen.get(signature).is_some_and(|at| *at >= horizon) {
            return false;
        }
        seen.insert(signature.to_owned(), now);
        true
    }
}

/// Verifies a signed webhook request.
///
/// Checks, in order: signature and timestamp headers present, timestamp inside
/// [`TIMESTAMP_WINDOW_SECS`], constant-time HMAC match, then replay. Only a valid signature is
/// recorded, so an attacker cannot pre-poison the replay cache.
///
/// # Errors
/// Returns the [`WebhookReject`] reason when the request must not be accepted.
pub fn verify_signed_webhook(
    secret: &[u8],
    headers: &BTreeMap<String, String>,
    body: &[u8],
    now_secs: i64,
    guard: &ReplayGuard,
) -> Result<(), WebhookReject> {
    let signature = headers
        .get("x-epicradle-signature-256")
        .or_else(|| headers.get("x-hub-signature-256"))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or(WebhookReject::MissingSignature)?;
    let timestamp: i64 = headers
        .get(TIMESTAMP_HEADER)
        .and_then(|t| t.trim().parse().ok())
        .ok_or(WebhookReject::MissingTimestamp)?;
    if now_secs.abs_diff(timestamp) > TIMESTAMP_WINDOW_SECS.unsigned_abs() {
        return Err(WebhookReject::StaleTimestamp);
    }
    let hex = signature
        .strip_prefix("sha256=")
        .or_else(|| signature.strip_prefix("SHA256="))
        .unwrap_or(signature)
        .to_ascii_lowercase();
    let mut base = format!("{timestamp}.").into_bytes();
    base.extend_from_slice(body);
    let expected = epicradle_runtime::hmac_sha256_hex(secret, &base);
    if !ct_eq(hex.as_bytes(), expected.as_bytes()) {
        return Err(WebhookReject::BadSignature);
    }
    if guard.remember(&expected, now_secs) {
        Ok(())
    } else {
        Err(WebhookReject::Replayed)
    }
}

/// Signs `body` the way [`verify_signed_webhook`] expects. Senders and tests use this.
#[must_use]
pub fn sign_webhook(secret: &[u8], timestamp: i64, body: &[u8]) -> String {
    let mut base = format!("{timestamp}.").into_bytes();
    base.extend_from_slice(body);
    format!(
        "sha256={}",
        epicradle_runtime::hmac_sha256_hex(secret, &base)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(sig: &str, ts: &str) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("x-epicradle-signature-256".to_owned(), sig.to_owned()),
            (TIMESTAMP_HEADER.to_owned(), ts.to_owned()),
        ])
    }

    #[test]
    fn accepts_valid_then_rejects_replay() {
        let guard = ReplayGuard::new();
        let sig = sign_webhook(b"k", 1000, b"{}");
        let h = headers(&sig, "1000");
        assert_eq!(verify_signed_webhook(b"k", &h, b"{}", 1010, &guard), Ok(()));
        assert_eq!(
            verify_signed_webhook(b"k", &h, b"{}", 1011, &guard),
            Err(WebhookReject::Replayed)
        );
    }

    #[test]
    fn rejects_stale_future_missing_and_bad() {
        let guard = ReplayGuard::new();
        let sig = sign_webhook(b"k", 1000, b"{}");
        let h = headers(&sig, "1000");
        assert_eq!(
            verify_signed_webhook(b"k", &h, b"{}", 1000 + 301, &guard),
            Err(WebhookReject::StaleTimestamp)
        );
        assert_eq!(
            verify_signed_webhook(b"k", &h, b"{}", 1000 - 301, &guard),
            Err(WebhookReject::StaleTimestamp)
        );
        assert_eq!(
            verify_signed_webhook(b"k", &BTreeMap::new(), b"{}", 1000, &guard),
            Err(WebhookReject::MissingSignature)
        );
        let mut no_ts = h.clone();
        no_ts.remove(TIMESTAMP_HEADER);
        assert_eq!(
            verify_signed_webhook(b"k", &no_ts, b"{}", 1000, &guard),
            Err(WebhookReject::MissingTimestamp)
        );
        assert_eq!(
            verify_signed_webhook(b"other", &h, b"{}", 1000, &guard),
            Err(WebhookReject::BadSignature)
        );
        assert_eq!(
            verify_signed_webhook(b"k", &h, b"{ }", 1000, &guard),
            Err(WebhookReject::BadSignature)
        );
        // Failed attempts must not poison the cache: the genuine request still passes.
        assert_eq!(verify_signed_webhook(b"k", &h, b"{}", 1000, &guard), Ok(()));
    }

    #[test]
    fn body_only_signature_is_not_accepted() {
        let guard = ReplayGuard::new();
        let legacy = format!("sha256={}", epicradle_runtime::hmac_sha256_hex(b"k", b"{}"));
        assert_eq!(
            verify_signed_webhook(b"k", &headers(&legacy, "1000"), b"{}", 1000, &guard),
            Err(WebhookReject::BadSignature)
        );
    }
}
