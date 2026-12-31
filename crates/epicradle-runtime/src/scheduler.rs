//! POSIX 5-field cron parser (`croner`, `jiff` IANA timezone aware), exponential backoff,
//! and RFC 6234 / RFC 2104 HMAC-SHA256 webhook verification (`#![forbid(unsafe_code)]`).

use std::fmt::Write as _;

use croner::Cron;
use croner::parser::{CronParser, Seconds, Year};
use epicradle_types::TriggerKind;
use hmac::{Hmac, KeyInit as _, Mac};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq as _;

type HmacSha256 = Hmac<Sha256>;

/// Parsed 5-field POSIX cron schedule (`minute hour day-of-month month day-of-week`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronExpr {
    inner: Cron,
}

impl CronExpr {
    /// Parses standard 5-field cron expressions (including named months/weekdays) and common
    /// `@hourly`/`@daily`/`@midnight`/`@weekly`/`@every_5m` aliases.
    pub fn parse(expr: &str) -> Result<Self, String> {
        let expanded = match expr.trim() {
            "@hourly" => "0 * * * *",
            "@daily" | "@midnight" => "0 0 * * *",
            "@weekly" => "0 0 * * 0",
            "@every_5m" => "*/5 * * * *",
            other => other,
        };
        let parser = CronParser::builder()
            .seconds(Seconds::Disallowed)
            .year(Year::Disallowed)
            .dom_and_dow(false)
            .build();
        let inner = parser
            .parse(expanded)
            .map_err(|e| format!("invalid cron expression `{expr}`: {e}"))?;
        Ok(Self { inner })
    }

    /// Computes the next UTC [`Timestamp`] strictly after `after` matching this cron expression
    /// inside `timezone` (e.g., `"UTC"`, `"America/New_York"`).
    pub fn next_after(&self, after: Timestamp, timezone: &str) -> Result<Timestamp, String> {
        let tz = if timezone.trim().eq_ignore_ascii_case("UTC") {
            TimeZone::UTC
        } else {
            TimeZone::get(timezone.trim())
                .map_err(|e| format!("invalid IANA timezone `{timezone}`: {e}"))?
        };

        let start = after.to_zoned_datetime(tz);
        let next = self
            .inner
            .find_next_occurrence(&start, false)
            .map_err(|e| format!("failed to compute next cron occurrence: {e}"))?;
        Ok(next.timestamp())
    }
}

/// Computes bounded exponential backoff in seconds for repeated trigger failures:
/// `60s -> 120s -> 240s -> 480s -> 900s`.
#[must_use]
pub fn backoff_seconds(consecutive_failures: u32) -> i64 {
    if consecutive_failures == 0 {
        return 0;
    }
    let shift = (consecutive_failures - 1).min(4);
    (60_i64.saturating_mul(1_i64 << shift)).min(900)
}

/// Computes the next UTC evaluation timestamp for `trigger` after `after`, honoring failure backoff.
pub fn compute_next_run_at(
    trigger: &TriggerKind,
    after: Timestamp,
    consecutive_failures: u32,
) -> Result<Option<Timestamp>, String> {
    let backoff = backoff_seconds(consecutive_failures);
    match trigger {
        TriggerKind::Cron { expr, timezone } => {
            let parsed = CronExpr::parse(expr)?;
            let next = parsed.next_after(after, timezone)?;
            if backoff > 0 {
                let backed_off = Timestamp::from_second(after.as_second() + backoff)
                    .map_err(|e| e.to_string())?;
                Ok(Some(next.max(backed_off)))
            } else {
                Ok(Some(next))
            }
        }
        TriggerKind::IntervalWatch { interval_secs } => {
            let step = i64::try_from((*interval_secs).max(1))
                .unwrap_or(60)
                .max(backoff);
            let next =
                Timestamp::from_second(after.as_second() + step).map_err(|e| e.to_string())?;
            Ok(Some(next))
        }
        TriggerKind::Webhook { .. } => Ok(None),
    }
}

/// Computes the RFC 6234 SHA-256 digest of `data`.
#[must_use]
pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

/// Computes RFC 2104 HMAC-SHA256 over `data` using `key`.
#[must_use]
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let Ok(mut mac) = HmacSha256::new_from_slice(key) else {
        return [0u8; 32];
    };
    mac.update(data);
    mac.finalize().into_bytes().into()
}

/// Computes lowercase hex-encoded HMAC-SHA256 over `data` using `key`.
#[must_use]
pub fn hmac_sha256_hex(key: &[u8], data: &[u8]) -> String {
    let mac = hmac_sha256(key, data);
    let mut out = String::with_capacity(64);
    for b in mac {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Constant-time verification of a `sha256=<hex>` or bare `<hex>` webhook HMAC-SHA256 signature.
#[must_use]
pub fn verify_webhook_signature(secret: &[u8], payload: &[u8], signature_header: &str) -> bool {
    let trimmed = signature_header.trim();
    let hex_part = trimmed
        .strip_prefix("sha256=")
        .or_else(|| trimmed.strip_prefix("SHA256="))
        .unwrap_or(trimmed);
    if hex_part.len() != 64 {
        return false;
    }
    let mut provided = [0u8; 32];
    let (chunks, _) = hex_part.as_bytes().as_chunks::<2>();
    for (idx, pair) in chunks.iter().enumerate() {
        let Ok(s) = std::str::from_utf8(pair) else {
            return false;
        };
        let Ok(b) = u8::from_str_radix(s, 16) else {
            return false;
        };
        provided[idx] = b;
    }

    let expected = hmac_sha256(secret, payload);
    bool::from(expected.ct_eq(&provided))
}
