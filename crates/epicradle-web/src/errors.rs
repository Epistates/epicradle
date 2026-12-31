//! Client-safe error responses.
//!
//! Server errors and absolute filesystem paths stay in the log. A client gets a short message and,
//! for server errors, an error id it can quote when reporting the problem.

use std::fmt::Display;

use ulid::Ulid;

use crate::http::HttpResponse;

/// First path component of absolute paths that are redacted from client messages.
const FS_ROOTS: &[&str] = &[
    "Users",
    "home",
    "var",
    "tmp",
    "private",
    "etc",
    "opt",
    "usr",
    "root",
    "Volumes",
    "Library",
    "Applications",
    "mnt",
    "srv",
    "nix",
    "proc",
    "System",
];

/// Returns a new random error id for correlating a client report with the log line.
#[must_use]
pub fn new_error_id() -> String {
    Ulid::generate().to_string()
}

/// Logs `err` with a fresh id and returns the matching short client response.
pub fn internal_error(context: &str, err: &dyn Display) -> HttpResponse {
    let id = new_error_id();
    tracing::error!(error_id = %id, context, error = %err, "web internal error");
    HttpResponse::error_json(500, &internal_message(&id))
}

/// Short message for a server error identified by `id`.
#[must_use]
pub fn internal_message(id: &str) -> String {
    format!("internal error (id {id}); see the epiCradle log for details")
}

/// Replaces absolute filesystem paths in `msg` with their last component.
///
/// `"cannot open `/Users/me/work/app`: denied"` becomes `"cannot open `…/app`: denied"`.
#[must_use]
pub fn redact_paths(msg: &str) -> String {
    let mut out = String::with_capacity(msg.len());
    let mut rest = msg;
    while let Some(pos) = rest.find('/') {
        let boundary = rest[..pos].chars().next_back().is_none_or(|c| {
            c.is_whitespace() || matches!(c, '`' | '\'' | '"' | '(' | ':' | '=' | '[')
        });
        let tail = &rest[pos..];
        let end = tail
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '`' | '\'' | '"' | ')' | ',' | ';' | ']')
            })
            .unwrap_or(tail.len());
        let token = &tail[..end];
        let first = token[1..].split('/').next().unwrap_or("");
        let is_fs_path = boundary && FS_ROOTS.contains(&first) && token[1..].contains('/');
        out.push_str(&rest[..pos]);
        if is_fs_path {
            let trimmed = token.trim_end_matches(['.', ':']);
            let tail_punct = &token[trimmed.len()..];
            let base = trimmed.rsplit('/').next().unwrap_or("");
            if base.is_empty() {
                out.push_str("<path>");
            } else {
                out.push('…');
                out.push('/');
                out.push_str(base);
            }
            out.push_str(tail_punct);
        } else {
            out.push_str(token);
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

/// Rewrites an error response so it is safe to send: server errors lose their detail (it is
/// logged with an id) and client errors lose absolute paths. Non-error responses pass through.
#[must_use]
pub fn sanitize_error_response(resp: HttpResponse) -> HttpResponse {
    if resp.status < 400 || !resp.content_type.starts_with("application/json") {
        return resp;
    }
    let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(&resp.body) else {
        return resp;
    };
    let Some(msg) = value
        .get("error")
        .and_then(|m| m.as_str())
        .map(str::to_owned)
    else {
        return resp;
    };
    let clean = if resp.status >= 500 {
        let id = new_error_id();
        tracing::error!(error_id = %id, status = resp.status, error = %msg, "web api error");
        internal_message(&id)
    } else {
        redact_paths(&msg)
    };
    if clean == msg {
        return resp;
    }
    value["error"] = serde_json::Value::String(clean);
    HttpResponse {
        body: serde_json::to_vec(&value).unwrap_or(resp.body),
        ..resp
    }
}

/// Client-safe text for a failed turn, logged with an id (used in broadcast events).
#[must_use]
pub fn turn_error_message(err: &dyn Display) -> String {
    let id = new_error_id();
    tracing::error!(error_id = %id, error = %err, "web turn error");
    format!("the turn failed (id {id}); see the epiCradle log for details")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_absolute_paths_but_keeps_routes_and_relative_paths() {
        assert_eq!(
            redact_paths("directory `/Users/me/work/app` does not exist"),
            "directory `…/app` does not exist"
        );
        assert_eq!(
            redact_paths("cannot read /var/folders/ab/tmp.X/file.txt: denied"),
            "cannot read …/file.txt: denied"
        );
        assert_eq!(
            redact_paths("GET required for /ws/events"),
            "GET required for /ws/events"
        );
        assert_eq!(
            redact_paths("path `../x/y` escapes"),
            "path `../x/y` escapes"
        );
        assert_eq!(
            redact_paths("failed: No such file (os error 2) at /home/u/a."),
            "failed: No such file (os error 2) at …/a."
        );
        assert_eq!(redact_paths("/Users/x/y and /tmp/z/w"), "…/y and …/w");
    }

    #[test]
    fn server_errors_become_short_messages_with_an_id() {
        let raw = HttpResponse::error_json(500, "git init failed in /Users/me/secret/proj: boom");
        let clean = sanitize_error_response(raw);
        let body: serde_json::Value = serde_json::from_slice(&clean.body).unwrap();
        let msg = body["error"].as_str().unwrap();
        assert!(msg.starts_with("internal error (id "), "{msg}");
        assert!(!msg.contains("secret") && !msg.contains("boom"));
        assert_eq!(clean.status, 500);
    }

    #[test]
    fn client_errors_keep_their_message_minus_paths_and_success_is_untouched() {
        let c = sanitize_error_response(HttpResponse::error_json(404, "no `/Users/me/p/q` here"));
        let body: serde_json::Value = serde_json::from_slice(&c.body).unwrap();
        assert_eq!(body["error"], "no `…/q` here");
        let ok = HttpResponse::json(200, &serde_json::json!({ "error": "/Users/me/a/b" }));
        assert_eq!(sanitize_error_response(ok.clone()).body, ok.body);
    }
}
