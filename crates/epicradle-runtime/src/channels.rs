//! Bidirectional channel bridges (Slack Block Kit, Discord components, Telegram inline
//! keyboards, GitHub PR/Issue comments, Linear comments) with `SecretRedactor` output scrubbing
//! and constant-time HMAC signature verification.

use epicradle_types::sync::lock;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Mutex;
use std::time::Duration;

use epicradle_policy::SecretRedactor;
use epicradle_types::{ActionCard, ChannelBridgeRecord, ChannelKind};
use serde_json::{Value, json};

use crate::error::RuntimeError;
use crate::scheduler::{hmac_sha256_hex, verify_webhook_signature};

/// Oldest Slack request timestamp accepted, in seconds. Slack documents five minutes.
pub const MAX_SIGNATURE_AGE_SECS: i64 = 300;

/// Remembers recently accepted webhook signatures so a captured request cannot be replayed.
///
/// The memory is bounded: entries expire after `ttl_secs`, and when `max_entries` is reached the
/// oldest ones are dropped first. It lives in process memory, so a restart forgets it.
#[derive(Debug)]
pub struct ReplayGuard {
    seen: Mutex<HashMap<String, i64>>,
    ttl_secs: i64,
    max_entries: usize,
}

impl ReplayGuard {
    /// Creates a guard that remembers keys for `ttl_secs` and holds at most `max_entries`.
    #[must_use]
    pub fn new(ttl_secs: i64, max_entries: usize) -> Self {
        Self {
            seen: Mutex::new(HashMap::new()),
            ttl_secs,
            max_entries: max_entries.max(1),
        }
    }

    /// Returns `true` when `key` was already recorded and has not expired.
    #[must_use]
    pub fn is_replay(&self, key: &str, now_secs: i64) -> bool {
        let seen = lock(&self.seen);
        seen.get(key)
            .is_some_and(|at| now_secs - at < self.ttl_secs)
    }

    /// Records `key`. Returns `false` when it was already recorded (a replay).
    pub fn record(&self, key: &str, now_secs: i64) -> bool {
        let mut seen = lock(&self.seen);
        seen.retain(|_, at| now_secs - *at < self.ttl_secs);
        if seen.contains_key(key) {
            return false;
        }
        if seen.len() >= self.max_entries
            && let Some(oldest) = seen
                .iter()
                .min_by_key(|(_, at)| **at)
                .map(|(k, _)| k.clone())
        {
            seen.remove(&oldest);
        }
        seen.insert(key.to_owned(), now_secs);
        true
    }
}

fn constant_time_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Projects an interactive [`ActionCard`] into the target channel's native interactive payload,
/// scrubbing secrets via [`SecretRedactor`] prior to emission.
#[must_use]
pub fn project_card_to_channel(kind: ChannelKind, card: &ActionCard) -> Value {
    let title = SecretRedactor::redact(&card.title).text;
    let summary = SecretRedactor::redact(&card.summary).text;

    match kind {
        ChannelKind::Slack => {
            let buttons: Vec<Value> = card
                .options
                .iter()
                .map(|opt| {
                    let mut btn = json!({
                        "type": "button",
                        "text": { "type": "plain_text", "text": opt.label },
                        "action_id": format!("epicradle:{}:{}", card.id, opt.id),
                        "value": opt.id,
                    });
                    if opt.style == "primary" {
                        btn["style"] = Value::String("primary".into());
                    } else if opt.style == "danger" {
                        btn["style"] = Value::String("danger".into());
                    }
                    btn
                })
                .collect();

            let mut blocks = vec![
                json!({
                    "type": "header",
                    "text": { "type": "plain_text", "text": title }
                }),
                json!({
                    "type": "section",
                    "text": {
                        "type": "mrkdwn",
                        "text": format!("*{:?} / {:?}* (`{}`)\n{}", card.attention, card.kind, card.id, summary)
                    }
                }),
            ];
            if !buttons.is_empty() {
                blocks.push(json!({
                    "type": "actions",
                    "block_id": format!("epicradle_card_{}", card.id),
                    "elements": buttons,
                }));
            }
            json!({
                "text": format!("[{:?}] {title}", card.attention),
                "blocks": blocks,
            })
        }
        ChannelKind::Discord => {
            let components: Vec<Value> = card
                .options
                .iter()
                .map(|opt| {
                    let style_code = match opt.style.as_str() {
                        "primary" => 1,
                        "danger" => 4,
                        _ => 2,
                    };
                    json!({
                        "type": 2,
                        "style": style_code,
                        "label": opt.label,
                        "custom_id": format!("epicradle:{}:{}", card.id, opt.id),
                    })
                })
                .collect();

            let mut payload = json!({
                "embeds": [{
                    "title": title,
                    "description": summary,
                    "footer": { "text": format!("Card {} | {:?} | {:?}", card.id, card.kind, card.attention) }
                }]
            });
            if !components.is_empty() {
                payload["components"] = json!([{
                    "type": 1,
                    "components": components,
                }]);
            }
            payload
        }
        ChannelKind::Telegram => {
            let row: Vec<Value> = card
                .options
                .iter()
                .map(|opt| {
                    json!({
                        "text": opt.label,
                        "callback_data": format!("epicradle:{}:{}", card.id, opt.id),
                    })
                })
                .collect();
            json!({
                "text": format!("*{title}*\n`{}` ({:?}/{:?})\n\n{summary}", card.id, card.kind, card.attention),
                "parse_mode": "Markdown",
                "reply_markup": {
                    "inline_keyboard": if row.is_empty() { vec![] } else { vec![row] }
                }
            })
        }
        ChannelKind::GitHub | ChannelKind::Linear => {
            let mut body = String::new();
            let _ = writeln!(body, "### {title}");
            let _ = writeln!(
                body,
                "- **Card:** `{}` | **Kind:** `{:?}` | **Attention:** `{:?}`",
                card.id, card.kind, card.attention
            );
            let _ = writeln!(body, "\n{summary}\n");
            if !card.options.is_empty() {
                body.push_str("**Actions:**\n");
                for opt in &card.options {
                    let _ = writeln!(
                        body,
                        "- `/epicradle {} {}` — {}",
                        opt.id, card.id, opt.label
                    );
                }
            }
            json!({ "body": body })
        }
    }
}

/// Verifies inbound webhook HMAC signatures for a channel callback in constant time.
///
/// For Slack requests supplying `X-Slack-Request-Timestamp` (`timestamp_header`), verifies Slack's
/// `v0=<hex>` signing base (`v0:{timestamp}:{payload}`) and rejects timestamps more than
/// [`MAX_SIGNATURE_AGE_SECS`] away from now; otherwise checks `sha256=<hex>` / `<hex>`.
#[must_use]
pub fn verify_channel_signature(
    kind: ChannelKind,
    secret: &[u8],
    payload: &[u8],
    signature_header: &str,
    timestamp_header: Option<&str>,
) -> bool {
    verify_channel_signature_at(
        kind,
        secret,
        payload,
        signature_header,
        timestamp_header,
        jiff::Timestamp::now().as_second(),
    )
}

/// Like [`verify_channel_signature`], with the current time in Unix seconds given by the caller.
#[must_use]
pub fn verify_channel_signature_at(
    kind: ChannelKind,
    secret: &[u8],
    payload: &[u8],
    signature_header: &str,
    timestamp_header: Option<&str>,
    now_secs: i64,
) -> bool {
    if secret.is_empty() {
        return false;
    }
    if kind == ChannelKind::Slack
        && let Some(ts) = timestamp_header.map(str::trim).filter(|s| !s.is_empty())
        && let Some(hex_part) = signature_header
            .trim()
            .strip_prefix("v0=")
            .or_else(|| signature_header.trim().strip_prefix("V0="))
    {
        if hex_part.len() != 64 {
            return false;
        }
        let Ok(sent_at) = ts.parse::<i64>() else {
            return false;
        };
        if now_secs.saturating_sub(sent_at).abs() > MAX_SIGNATURE_AGE_SECS {
            return false;
        }
        let mut signing_base = format!("v0:{ts}:").into_bytes();
        signing_base.extend_from_slice(payload);
        let expected_hex = hmac_sha256_hex(secret, &signing_base);
        return constant_time_eq_bytes(
            hex_part.to_ascii_lowercase().as_bytes(),
            expected_hex.as_bytes(),
        );
    }
    verify_webhook_signature(secret, payload, signature_header)
}

/// Returns `true` when `bridge` is enabled and `card.attention >= bridge.min_attention`.
#[must_use]
pub fn should_deliver(bridge: &ChannelBridgeRecord, card: &ActionCard) -> bool {
    bridge.active && card.attention >= bridge.min_attention
}

/// Compiles `Digest`, `ActionRequired`, and `Urgent` cards into a signal-only Markdown briefing,
/// excluding `Silent` items and scrubbing secrets.
#[must_use]
pub fn build_briefing_markdown(cards: &[ActionCard]) -> String {
    let signal: Vec<&ActionCard> = cards
        .iter()
        .filter(|c| c.attention > epicradle_types::AttentionLevel::Silent)
        .collect();
    if signal.is_empty() {
        return "# epiCradle Daily Briefing\n\nNo actionable items or digests pending.\n".into();
    }

    let mut out = String::from("# epiCradle Daily Briefing\n\n");
    for card in signal {
        let title = SecretRedactor::redact(&card.title).text;
        let summary = SecretRedactor::redact(&card.summary).text;
        let _ = writeln!(
            out,
            "- **[{:?} / {:?}]** `{}` — {}: {}",
            card.attention, card.kind, card.id, title, summary
        );
    }
    out
}

/// Delivers an interactive [`ActionCard`] JSON projection to `bridge.outbound_url` if enabled
/// and meeting `min_attention`. Returns `Ok(true)` when delivered or `Ok(false)` when skipped.
pub async fn deliver_card_webhook(
    bridge: &ChannelBridgeRecord,
    card: &ActionCard,
) -> Result<bool, RuntimeError> {
    let Some(ref url) = bridge.outbound_url else {
        return Ok(false);
    };
    if !should_deliver(bridge, card) {
        return Ok(false);
    }

    // Same public-address check as web_fetch. The validated addresses are pinned so a second DNS
    // answer cannot point the connection at a private host.
    let (parsed, addrs) = crate::web_tools::validate_public_url(url).await?;
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none());
    if let Some(host) = parsed.host_str()
        && host.parse::<std::net::IpAddr>().is_err()
    {
        builder = builder.resolve_to_addrs(host, &addrs);
    }
    let payload = project_card_to_channel(bridge.kind, card);
    let client = builder
        .build()
        .map_err(|e| RuntimeError::Transport(e.to_string()))?;

    let resp = client
        .post(parsed)
        .json(&payload)
        .send()
        .await
        .map_err(|e| RuntimeError::Transport(format!("channel deliver `{}`: {e}", bridge.slug)))?;
    if !resp.status().is_success() {
        return Err(RuntimeError::Transport(format!(
            "channel bridge `{}` returned HTTP {}",
            bridge.slug,
            resp.status()
        )));
    }
    Ok(true)
}
