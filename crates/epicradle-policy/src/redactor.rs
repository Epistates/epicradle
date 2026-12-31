//! Streaming-friendly deterministic secret redactor powered by compiled `regex` rules
//! and Shannon entropy validation for high-entropy assignments.

use std::sync::OnceLock;

use regex::Regex;

/// Result returned by [`SecretRedactor::redact`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedactionResult {
    /// Sanitized text with secrets replaced by `[REDACTED:<kind>]`.
    pub text: String,
    /// Number of secret occurrences redacted.
    pub count: usize,
}

/// Pure safe Rust secret scrubber covering cloud/API keys, JWTs, DB URLs, bearer tokens,
/// PEM private keys, and high-entropy credential assignments.
pub struct SecretRedactor;

struct RedactionRule {
    regex: Regex,
    replacement: &'static str,
}

static RULES: OnceLock<Vec<RedactionRule>> = OnceLock::new();
static ASSIGNMENT_RE: OnceLock<Regex> = OnceLock::new();
static JSON_SECRET_RE: OnceLock<Regex> = OnceLock::new();
static PASSWORD_ASSIGNMENT_RE: OnceLock<Regex> = OnceLock::new();

fn compiled_rules() -> &'static [RedactionRule] {
    RULES
        .get_or_init(|| {
            let specs: &[(&str, &str)] = &[
                (
                    r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
                    "[REDACTED:pem_private_key]",
                ),
                (
                    r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----.*\z",
                    "[REDACTED:pem_private_key_truncated]",
                ),
                (r"\bsk-ant-[A-Za-z0-9_-]{9,}", "[REDACTED:anthropic_key]"),
                (r"\bglpat-[A-Za-z0-9_-]{16,}", "[REDACTED:gitlab_token]"),
                (r"\bnpm_[A-Za-z0-9]{30,}", "[REDACTED:npm_token]"),
                (r"\bhf_[A-Za-z0-9]{30,}", "[REDACTED:huggingface_token]"),
                (
                    r"\bSG\.[A-Za-z0-9_-]{16,}\.[A-Za-z0-9_-]{16,}",
                    "[REDACTED:sendgrid_key]",
                ),
                (
                    r#"(?i)\bauthorization\s*:\s*(?:bearer|basic|token)?\s*[^\s"']{8,}"#,
                    "Authorization: [REDACTED:auth_header]",
                ),
                (r"\bgithub_pat_[A-Za-z0-9_]{5,}", "[REDACTED:github_pat]"),
                (r"\bghp_[A-Za-z0-9_]{12,}", "[REDACTED:github_token]"),
                (r"\bgho_[A-Za-z0-9_]{12,}", "[REDACTED:github_oauth]"),
                (r"\bgh[usr]_[A-Za-z0-9_]{12,}", "[REDACTED:github_token]"),
                (
                    r"\b(?:sk|rk)_(?:live|test)_[0-9A-Za-z]{16,}",
                    "[REDACTED:stripe_key]",
                ),
                (r"\bxox[baprs]-[0-9A-Za-z-]{10,}", "[REDACTED:slack_token]"),
                (r"\bAIza[0-9A-Za-z_-]{35,}\b", "[REDACTED:google_api_key]"),
                (
                    r"\bsk-(?:proj-|live-|test-)?[A-Za-z0-9_-]{21,}",
                    "[REDACTED:api_key]",
                ),
                (r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b", "[REDACTED:aws_access_key]"),
                (
                    r"\beyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b",
                    "[REDACTED:jwt]",
                ),
                (
                    r"\bBearer ([A-Za-z0-9._+/=-]{16,})",
                    "Bearer [REDACTED:bearer_token]",
                ),
                (
                    r"\b((?:postgres|postgresql|mysql|mongodb(?:\+srv)?|redis|amqps?)://[^:\s/@]+):[^@\s/]+@",
                    "$1:[REDACTED:db_url_credentials]@",
                ),
            ];
            specs
                .iter()
                .map(|(pat, rep)| RedactionRule {
                    regex: Regex::new(pat).expect("valid redactor regex"),
                    replacement: rep,
                })
                .collect()
        })
        .as_slice()
}

fn assignment_regex() -> &'static Regex {
    ASSIGNMENT_RE.get_or_init(|| {
        Regex::new(
            r#"(?i)\b([A-Z0-9_]*(?:API_KEY|SECRET|TOKEN|PASSWORD|PASSWD|PRIVATE_KEY)[A-Z0-9_]*)\s*([:=])\s*(["']?)([A-Za-z0-9+/=_-]{24,})(["']?)"#,
        )
        .expect("valid assignment regex")
    })
}

/// Matches `"password": "value"` style pairs in JSON, YAML flow maps and similar text.
fn json_secret_regex() -> &'static Regex {
    JSON_SECRET_RE.get_or_init(|| {
        Regex::new(
            r#"(?i)("[A-Za-z0-9_.-]*(?:api[_-]?key|apikey|secret|token|password|passwd|passphrase|private[_-]?key|access[_-]?key|credentials?|auth)")(\s*:\s*)"([^"\\\r\n]{4,})""#,
        )
        .expect("valid json secret regex")
    })
}

/// Matches short `password=hunter2` assignments that the entropy rule would skip.
fn password_assignment_regex() -> &'static Regex {
    PASSWORD_ASSIGNMENT_RE.get_or_init(|| {
        Regex::new(
            r#"(?i)\b([A-Z0-9_.-]*(?:PASSWORD|PASSWD|PASSPHRASE|SECRET)[A-Z0-9_.-]*)(\s*[:=]\s*)(["']?)([^\s"'`;&|<>$(){}\[\]]{4,})(["']?)"#,
        )
        .expect("valid password assignment regex")
    })
}

fn is_placeholder(val: &str) -> bool {
    let lower = val.to_ascii_lowercase();
    lower.contains("redacted")
        || lower.contains("example")
        || lower.contains("placeholder")
        || lower.contains("changeme")
        || lower.contains("your_")
        || lower.starts_with("${")
        || lower.starts_with("{{")
        || lower.starts_with('<')
        || val
            .chars()
            .all(|c| c == 'x' || c == 'X' || c == '*' || c == '.')
}

fn shannon_entropy(s: &str) -> f64 {
    if s.is_empty() {
        return 0.0;
    }
    let mut counts = [0usize; 256];
    for &b in s.as_bytes() {
        counts[usize::from(b)] += 1;
    }
    let len = s.len() as f64;
    let mut ent = 0.0;
    for c in counts {
        if c > 0 {
            let p = (c as f64) / len;
            ent -= p * p.log2();
        }
    }
    ent
}

impl SecretRedactor {
    /// Redacts known credential patterns and high-entropy secret assignments from `input`.
    pub fn redact(input: &str) -> RedactionResult {
        let mut out = input.to_owned();
        let mut count = 0usize;

        for rule in compiled_rules() {
            let matches = rule.regex.find_iter(&out).count();
            if matches > 0 {
                count += matches;
                out = rule.regex.replace_all(&out, rule.replacement).into_owned();
            }
        }

        let assign_re = assignment_regex();
        let mut extra_hits = 0usize;
        let replaced = assign_re.replace_all(&out, |caps: &regex::Captures<'_>| {
            let val = &caps[4];
            let lower = val.to_ascii_lowercase();
            let looks_placeholder = lower.contains("redacted")
                || lower.contains("example")
                || lower.contains("placeholder")
                || lower.contains("changeme")
                || val.chars().all(|c| c == 'x' || c == 'X' || c == '*');
            if !looks_placeholder && shannon_entropy(val) >= 3.8 {
                extra_hits += 1;
                format!(
                    "{}{}{}[REDACTED:secret]{}",
                    &caps[1], &caps[2], &caps[3], &caps[5]
                )
            } else {
                caps[0].to_owned()
            }
        });
        if extra_hits > 0 {
            count += extra_hits;
            out = replaced.into_owned();
        }

        let json_re = json_secret_regex();
        let mut json_hits = 0usize;
        let replaced = json_re.replace_all(&out, |caps: &regex::Captures<'_>| {
            if is_placeholder(&caps[3]) {
                caps[0].to_owned()
            } else {
                json_hits += 1;
                format!("{}{}\"[REDACTED:secret]\"", &caps[1], &caps[2])
            }
        });
        if json_hits > 0 {
            count += json_hits;
            out = replaced.into_owned();
        }

        let pw_re = password_assignment_regex();
        let mut pw_hits = 0usize;
        let replaced = pw_re.replace_all(&out, |caps: &regex::Captures<'_>| {
            let val = &caps[4];
            if is_placeholder(val) {
                caps[0].to_owned()
            } else {
                pw_hits += 1;
                format!(
                    "{}{}{}[REDACTED:secret]{}",
                    &caps[1], &caps[2], &caps[3], &caps[5]
                )
            }
        });
        if pw_hits > 0 {
            count += pw_hits;
            out = replaced.into_owned();
        }

        RedactionResult { text: out, count }
    }
}

/// Longest unterminated line a [`StreamRedactor`] holds back before flushing it.
const STREAM_MAX_HOLD: usize = 4096;

/// Longest unterminated PEM block a [`StreamRedactor`] holds back.
const STREAM_MAX_PEM_HOLD: usize = 64 * 1024;

/// Redacts a stream of text chunks, keeping state across chunk boundaries so a secret split
/// between two chunks is still caught.
///
/// Text is held back until its line is complete (or an open PEM block ends), then redacted and
/// released. Call [`StreamRedactor::finish`] at the end of the stream to flush the remainder.
#[derive(Debug, Default)]
pub struct StreamRedactor {
    pending: String,
}

impl StreamRedactor {
    /// Creates an empty stream redactor.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds `chunk` and returns the redacted text that is now safe to emit.
    pub fn push(&mut self, chunk: &str) -> RedactionResult {
        self.pending.push_str(chunk);
        let cut = self.release_boundary();
        let ready: String = self.pending.drain(..cut).collect();
        SecretRedactor::redact(&ready)
    }

    /// Flushes everything still held back.
    pub fn finish(&mut self) -> RedactionResult {
        let rest = std::mem::take(&mut self.pending);
        SecretRedactor::redact(&rest)
    }

    fn release_boundary(&self) -> usize {
        let text = &self.pending;
        if let Some(begin) = text.rfind("-----BEGIN ") {
            let tail = &text[begin..];
            let is_key = tail
                .lines()
                .next()
                .is_some_and(|l| l.contains("PRIVATE KEY"));
            if is_key && !tail.contains("-----END ") && tail.len() <= STREAM_MAX_PEM_HOLD {
                return begin;
            }
        }
        let line_start = text.rfind('\n').map_or(0, |i| i + 1);
        if text.len() - line_start <= STREAM_MAX_HOLD {
            return line_start;
        }
        // An enormous unterminated line: release up to the last whitespace in it.
        let line = &text[line_start..];
        match line.rfind(char::is_whitespace) {
            Some(i) if line.len() - i <= STREAM_MAX_HOLD => line_start + i + 1,
            _ => text.len(),
        }
    }
}
