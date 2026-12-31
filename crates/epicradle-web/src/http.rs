//! HTTP request/response adapters and query helpers backed by `axum`.

use std::collections::BTreeMap;

use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde::Serialize;

/// Default HTTP request body payload size (`2 MiB`).
pub const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

/// Parsed HTTP request passed to the router.
#[derive(Debug, Clone)]
pub struct HttpRequest {
    /// Uppercase HTTP method (e.g., `"GET"`, `"POST"`).
    pub method: String,
    /// Normalized URL path without query string (e.g., `"/api/snapshot"`).
    pub path: String,
    /// Raw query string without leading `?`.
    pub query: String,
    /// Lowercased request header map.
    pub headers: BTreeMap<String, String>,
    /// Bounded request body bytes.
    pub body: Vec<u8>,
}

impl HttpRequest {
    /// Converts `axum` request parts and buffered body bytes into an [`HttpRequest`].
    #[must_use]
    pub fn from_parts(method: &Method, uri: &Uri, headers_map: &HeaderMap, body: Vec<u8>) -> Self {
        let raw_path = uri.path();
        let path = if raw_path.is_empty() {
            "/".to_owned()
        } else {
            raw_path.to_owned()
        };
        let query = uri.query().unwrap_or("").to_owned();
        Self {
            method: method.as_str().to_ascii_uppercase(),
            path,
            query,
            headers: headers_to_btree(headers_map),
            body,
        }
    }
}

/// Converts an `axum` [`HeaderMap`] into a lowercased, trimmed [`BTreeMap`].
#[must_use]
pub fn headers_to_btree(headers_map: &HeaderMap) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    for (name, value) in headers_map {
        let key = name.as_str().to_ascii_lowercase();
        let val = String::from_utf8_lossy(value.as_bytes()).trim().to_owned();
        headers.insert(key, val);
    }
    headers
}

/// Structured HTTP response converted into an `axum` [`Response`].
#[derive(Debug, Clone)]
pub struct HttpResponse {
    /// HTTP status code.
    pub status: u16,
    /// `Content-Type` header value.
    pub content_type: String,
    /// Extra security or protocol headers.
    pub extra_headers: Vec<(String, String)>,
    /// Response body bytes.
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// Builds a JSON response (`application/json; charset=utf-8`).
    pub fn json<T: Serialize>(status: u16, payload: &T) -> Self {
        let body = serde_json::to_vec(payload).unwrap_or_else(|_| b"{}".to_vec());
        Self {
            status,
            content_type: "application/json; charset=utf-8".to_owned(),
            extra_headers: vec![("Cache-Control".to_owned(), "no-store".to_owned())],
            body,
        }
    }

    /// Builds a structured JSON error payload `{ "error": message }`.
    #[must_use]
    pub fn error_json(status: u16, message: &str) -> Self {
        Self::json(status, &serde_json::json!({ "error": message }))
    }

    /// Builds a plain, HTML, CSS, JS, or raw binary response with the given `content_type`.
    #[must_use]
    pub fn bytes(status: u16, content_type: impl Into<String>, body: Vec<u8>) -> Self {
        Self {
            status,
            content_type: content_type.into(),
            extra_headers: Vec::new(),
            body,
        }
    }

    /// Appends an additional response header.
    #[must_use]
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.extra_headers.push((name.into(), value.into()));
        self
    }

    /// Converts this response into an [`axum::response::Response`] with mandatory security headers.
    #[must_use]
    pub fn into_axum_response(self) -> Response {
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::OK);
        let mut headers = HeaderMap::new();
        if let Ok(ct) = HeaderValue::from_str(&self.content_type) {
            headers.insert(axum::http::header::CONTENT_TYPE, ct);
        }
        headers.insert(
            axum::http::header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        headers.insert(
            HeaderName::from_static("referrer-policy"),
            HeaderValue::from_static("no-referrer"),
        );
        let has_frame_options = self
            .extra_headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("x-frame-options"));
        if !has_frame_options {
            headers.insert(
                axum::http::header::X_FRAME_OPTIONS,
                HeaderValue::from_static("DENY"),
            );
        }
        for (name, value) in &self.extra_headers {
            if let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(value),
            ) {
                headers.insert(hn, hv);
            }
        }
        (status, headers, self.body).into_response()
    }
}

/// Extracts and percent-decodes a query parameter `key` from `query`.
#[must_use]
pub fn query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if percent_decode(k) == key {
            return Some(percent_decode(v));
        }
    }
    None
}

/// Percent-decodes URL query segments and path parameters (`%XX` and `+`).
#[must_use]
pub fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let h = (bytes[i + 1] as char).to_digit(16);
                let l = (bytes[i + 2] as char).to_digit(16);
                if let (Some(hi), Some(lo)) = (h, l) {
                    #[allow(clippy::cast_possible_truncation)]
                    out.push(((hi << 4) | lo) as u8);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}
