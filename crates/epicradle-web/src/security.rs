//! Security primitives for Web Mission Control: constant-time bearer auth,
//! CSRF verification, Origin/Host DNS-rebinding guards, and CSP headers.

use std::collections::BTreeMap;
use std::io;
use std::net::{IpAddr, SocketAddr};

use thiserror::Error;

use crate::http::{percent_decode, query_param};

/// Name of the `HttpOnly` session cookie that the `/?token=` exchange sets.
pub const SESSION_COOKIE: &str = "epicradle_session";

/// Minimum length of a user-supplied token on a non-loopback bind (128 bits as hex).
pub const MIN_REMOTE_TOKEN_LEN: usize = 32;

/// Minimum count of distinct characters in a user-supplied remote token.
const MIN_REMOTE_TOKEN_DISTINCT: usize = 8;

/// Strict Content Security Policy applied to the embedded Mission Control SPA.
pub const SPA_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; base-uri 'none'; object-src 'none'; form-action 'self'; connect-src 'self' ws: wss:; frame-ancestors 'none'";

/// Sandbox Content Security Policy applied to untrusted raw CAS artifact previews.
pub const SANDBOX_CSP: &str = "default-src 'none'; sandbox";

/// Strict Content Security Policy applied to Living Canvas sandboxed iframes (`allow-scripts`, zero network, no same-origin cookies/DOM access).
pub const CANVAS_SANDBOX_CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; connect-src 'none'; form-action 'none'; frame-ancestors 'self'";

/// Errors returned while configuring or running the embedded Web Mission Control server.
#[derive(Debug, Error)]
pub enum WebError {
    /// Refused to bind a non-loopback address without an explicit non-empty bearer token.
    #[error(
        "refusing insecure non-loopback bind `{0}` without a non-empty auth token (set `auth_token`)"
    )]
    InsecureRemoteBind(SocketAddr),
    /// Refused to bind a non-loopback address with a short or low-variety token.
    #[error(
        "refusing non-loopback bind `{0}`: the auth token must be at least 32 characters (128 bits) with varied characters; omit it to generate a 256-bit token"
    )]
    WeakRemoteToken(SocketAddr),
    /// TCP listener bind failure.
    #[error("failed to bind web mission control listener: {0}")]
    Bind(#[source] io::Error),
    /// Runtime socket accept or stream I/O failure.
    #[error("web server I/O error: {0}")]
    Io(#[from] io::Error),
}

/// Generates a fresh 256-bit session bearer token as 64 lowercase hex characters.
#[must_use]
pub fn generate_session_token() -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("OS randomness unavailable");
    let mut out = String::with_capacity(64);
    for b in bytes {
        out.push(char::from_digit(u32::from(b >> 4), 16).unwrap_or('0'));
        out.push(char::from_digit(u32::from(b & 0x0f), 16).unwrap_or('0'));
    }
    out
}

/// Returns whether `token` is strong enough to protect a non-loopback listener.
#[must_use]
pub fn is_strong_remote_token(token: &str) -> bool {
    let token = token.trim();
    if token.len() < MIN_REMOTE_TOKEN_LEN {
        return false;
    }
    let mut seen = std::collections::BTreeSet::new();
    seen.extend(token.chars());
    seen.len() >= MIN_REMOTE_TOKEN_DISTINCT
}

/// Enforces the mandatory remote-bind security invariant: non-loopback listeners must set
/// a strong bearer token (at least 128 bits). Loopback binds accept any non-empty token.
pub fn validate_bind_policy(bind: SocketAddr, auth_token: Option<&str>) -> Result<(), WebError> {
    if bind.ip().is_loopback() {
        return Ok(());
    }
    match auth_token.map(str::trim) {
        None | Some("") => Err(WebError::InsecureRemoteBind(bind)),
        Some(t) if !is_strong_remote_token(t) => Err(WebError::WeakRemoteToken(bind)),
        Some(_) => Ok(()),
    }
}

/// Constant-time byte-slice equality comparison (does not short-circuit on content bytes).
#[must_use]
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    use subtle::ConstantTimeEq as _;
    bool::from(a.ct_eq(b))
}

fn is_loopback_hostname(host: &str) -> bool {
    let lower = host.to_ascii_lowercase();
    lower == "localhost"
        || lower == "127.0.0.1"
        || lower == "::1"
        || lower.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn split_host_port(raw: &str) -> (&str, Option<u16>) {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('[')
        && let Some(end) = rest.find(']')
    {
        let host = &rest[..end];
        let after = &rest[end + 1..];
        let port = after.strip_prefix(':').and_then(|p| p.parse::<u16>().ok());
        return (host, port);
    }
    if let Some((host, port_str)) = trimmed.rsplit_once(':')
        && !host.contains(':')
        && let Ok(port) = port_str.parse::<u16>()
    {
        return (host, Some(port));
    }
    (trimmed, None)
}

/// Validates HTTP `Host` header against loopback / bound address / `extra_hosts` to block DNS rebinding.
#[must_use]
pub fn validate_host_header(
    host: Option<&str>,
    local_addr: SocketAddr,
    extra_hosts: &[String],
) -> bool {
    let Some(raw_host) = host else {
        return false;
    };
    let (host_only, port_opt) = split_host_port(raw_host);
    if host_only.is_empty() {
        return false;
    }
    if let Some(port) = port_opt
        && local_addr.port() != 0
        && port != local_addr.port()
        && !extra_hosts
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(raw_host.trim()))
    {
        return false;
    }

    let bound_ip = local_addr.ip().to_string();
    is_loopback_hostname(host_only)
        || host_only.eq_ignore_ascii_case(&bound_ip)
        || extra_hosts.iter().any(|allowed| {
            let (ah, _) = split_host_port(allowed);
            allowed.eq_ignore_ascii_case(raw_host.trim()) || ah.eq_ignore_ascii_case(host_only)
        })
}

/// Validates HTTP `Origin` header when supplied by browsers to block cross-site CSRF and CSWSH.
#[must_use]
pub fn validate_origin_header(
    origin: Option<&str>,
    local_addr: SocketAddr,
    allowed_origins: &[String],
) -> bool {
    let Some(raw_origin) = origin.map(str::trim) else {
        return true;
    };
    if raw_origin.is_empty() || raw_origin.eq_ignore_ascii_case("null") {
        return false;
    }
    if allowed_origins
        .iter()
        .any(|allowed| allowed.trim().eq_ignore_ascii_case(raw_origin))
    {
        return true;
    }

    let (scheme_port, authority) = if let Some(rest) = raw_origin.strip_prefix("http://") {
        (80u16, rest)
    } else if let Some(rest) = raw_origin.strip_prefix("https://") {
        (443u16, rest)
    } else {
        return false;
    };
    if authority.contains('/') || authority.contains('@') {
        return false;
    }
    let (host_only, port_opt) = split_host_port(authority);
    let port = port_opt.unwrap_or(scheme_port);
    let bound_ip = local_addr.ip().to_string();
    let host_ok = is_loopback_hostname(host_only) || host_only.eq_ignore_ascii_case(&bound_ip);
    let port_ok = local_addr.port() == 0 || port == local_addr.port();
    host_ok && port_ok
}

/// Extracts bearer credentials from `Authorization`, `X-epiCradle-Token`, `Sec-WebSocket-Protocol`,
/// or the `HttpOnly` session cookie. A `?token=` query parameter is never read here; see
/// [`page_load_token`].
#[must_use]
pub fn extract_auth_token(headers: &BTreeMap<String, String>) -> Option<String> {
    if let Some(auth) = headers.get("authorization") {
        let trimmed = auth.trim();
        if let Some((scheme, token)) = trimmed.split_once(' ')
            && scheme.eq_ignore_ascii_case("bearer")
        {
            let tok = token.trim();
            if !tok.is_empty() {
                return Some(tok.to_owned());
            }
        }
    }
    if let Some(tok) = headers.get("x-epicradle-token") {
        let trimmed = tok.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    if let Some(proto) = headers.get("sec-websocket-protocol") {
        for item in proto.split(',') {
            let trimmed = item.trim();
            if let Some(encoded) = trimmed.strip_prefix("bearer-url.")
                && !encoded.is_empty()
            {
                return percent_encoding::percent_decode_str(encoded)
                    .decode_utf8()
                    .ok()
                    .map(std::borrow::Cow::into_owned);
            }
            if let Some(tok) = trimmed.strip_prefix("bearer.")
                && !tok.is_empty()
            {
                return Some(tok.to_owned());
            }
        }
    }
    cookie_value(headers, SESSION_COOKIE)
}

/// Returns the value of cookie `name` from the `Cookie` request header.
#[must_use]
pub fn cookie_value(headers: &BTreeMap<String, String>, name: &str) -> Option<String> {
    headers.get("cookie")?.split(';').find_map(|pair| {
        let (k, v) = pair.trim().split_once('=')?;
        (k == name && !v.is_empty()).then(|| percent_decode(v))
    })
}

/// Reads the `?token=` query parameter. Only the initial page load may use it, because a
/// browser navigation cannot set a header. The caller exchanges it for a cookie.
#[must_use]
pub fn page_load_token(query: &str) -> Option<String> {
    query_param(query, "token").filter(|t| !t.is_empty())
}

/// Builds the `Set-Cookie` value that carries the session token after the page-load exchange.
#[must_use]
pub fn session_cookie_header(token: &str, secure: bool) -> String {
    let encoded = percent_encoding::utf8_percent_encode(token, percent_encoding::NON_ALPHANUMERIC);
    let secure = if secure { "; Secure" } else { "" };
    format!("{SESSION_COOKIE}={encoded}; Path=/; HttpOnly; SameSite=Strict{secure}")
}

/// Verifies the custom anti-CSRF header required on all state-mutating API calls.
#[must_use]
pub fn require_csrf_header(headers: &BTreeMap<String, String>) -> bool {
    headers
        .get("x-epicradle-csrf")
        .is_some_and(|v| v.trim() == "1")
}
