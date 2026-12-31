//! SSRF-hardened native `web_fetch` and `web_search` tools returning [`TrustLevel::UntrustedExternal`].

use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::OnceLock;
use std::time::Duration;

use epicradle_policy::SecretRedactor;
use epicradle_types::{ToolDefinition, ToolOutput, TrustLevel};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::RuntimeError;
use crate::tools::{Tool, ToolContext, ToolExecution, ToolFuture, truncate_output};

const MAX_RESPONSE_BYTES: usize = 512 * 1024;
const MAX_REDIRECTS: usize = 3;

/// Structured web search result produced by [`WebSearchTool`] or [`parse_ddg_html_results`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResult {
    /// Result title.
    pub title: String,
    /// Target destination URL.
    pub url: String,
    /// Plaintext snippet.
    pub snippet: String,
}

/// Returns `true` when `ip` belongs to loopback, private, link-local, CGNAT, multicast,
/// reserved, benchmark, or IPv4-mapped non-public address ranges.
#[must_use]
pub fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_ipv4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_blocked_ipv4(mapped);
            }
            let segs = v6.segments();
            let embedded = |hi: u16, lo: u16| {
                let [a, b] = hi.to_be_bytes();
                let [c, d] = lo.to_be_bytes();
                Ipv4Addr::new(a, b, c, d)
            };
            // NAT64 (64:ff9b::/96 and the local-use 64:ff9b:1::/48) and 6to4 (2002::/16) carry
            // an IPv4 address that a translator or relay will connect to on our behalf.
            let is_nat64 = segs[0] == 0x0064
                && segs[1] == 0xff9b
                && (segs[2..6] == [0; 4] || segs[2] == 0x0001);
            if is_nat64 && is_blocked_ipv4(embedded(segs[6], segs[7])) {
                return true;
            }
            if segs[0] == 0x2002 && is_blocked_ipv4(embedded(segs[1], segs[2])) {
                return true;
            }
            // 2001:db8::/32 documentation prefix
            let is_doc = segs[0] == 0x2001 && segs[1] == 0x0db8;
            // fc00::/7 unique local addresses
            let is_ula = (segs[0] & 0xfe00) == 0xfc00;
            // fe80::/10 unicast link-local
            let is_link_local = (segs[0] & 0xffc0) == 0xfe80;
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || is_ula
                || is_link_local
                || is_doc
        }
    }
}

const fn is_blocked_ipv4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    let is_cgnat = o[0] == 100 && (o[1] & 0b1100_0000) == 64;
    let is_benchmark = o[0] == 198 && (o[1] & 0b1111_1110) == 18;
    let is_ietf_proto = o[0] == 192 && o[1] == 0 && o[2] == 0;
    let is_reserved = o[0] >= 240;
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        || v4.is_documentation()
        || o[0] == 0
        || is_cgnat
        || is_benchmark
        || is_ietf_proto
        || is_reserved
}

/// Returns `true` when `host` refers to `localhost`, mDNS `.local`, or cloud/internal metadata domains.
#[must_use]
pub fn is_blocked_hostname(host: &str) -> bool {
    let trimmed = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if trimmed.is_empty() {
        return true;
    }
    #[allow(clippy::case_sensitive_file_extension_comparisons)]
    let blocked_suffix = trimmed.ends_with(".localhost")
        || trimmed.ends_with(".local")
        || trimmed.ends_with(".internal");
    trimmed == "localhost"
        || blocked_suffix
        || trimmed == "metadata"
        || trimmed == "metadata.google.internal"
        || trimmed == "metadata.aws.internal"
}

/// Validates that `raw_url` uses `http`/`https`, contains no embedded credentials, does not name a
/// blocked internal host, and resolves exclusively to public unicast IP addresses.
pub async fn validate_public_url(
    raw_url: &str,
) -> Result<(reqwest::Url, Vec<SocketAddr>), RuntimeError> {
    let url = reqwest::Url::parse(raw_url.trim())
        .map_err(|e| RuntimeError::InvalidInput(format!("invalid URL `{raw_url}`: {e}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(RuntimeError::Tool(format!(
            "SSRF blocked: unsupported URL scheme `{}` (only http/https allowed)",
            url.scheme()
        )));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(RuntimeError::Tool(
            "SSRF blocked: embedded URL credentials are forbidden".into(),
        ));
    }
    let Some(raw_host) = url.host_str() else {
        return Err(RuntimeError::InvalidInput("URL missing host".into()));
    };
    if is_blocked_hostname(raw_host) {
        return Err(RuntimeError::Tool(format!(
            "SSRF blocked: private or internal host `{raw_host}` is forbidden"
        )));
    }
    let port = url.port_or_known_default().unwrap_or(80);
    let clean_host = raw_host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']');
    if let Ok(ip) = clean_host.parse::<IpAddr>() {
        if is_blocked_ip(ip) {
            return Err(RuntimeError::Tool(format!(
                "SSRF blocked: non-public IP address `{ip}` is forbidden"
            )));
        }
        return Ok((url, vec![SocketAddr::new(ip, port)]));
    }

    let resolved: Vec<SocketAddr> = tokio::net::lookup_host((clean_host, port))
        .await
        .map_err(|e| RuntimeError::Tool(format!("DNS lookup failed for `{raw_host}`: {e}")))?
        .collect();
    if resolved.is_empty() {
        return Err(RuntimeError::Tool(format!(
            "DNS lookup returned no addresses for `{raw_host}`"
        )));
    }
    for addr in &resolved {
        if is_blocked_ip(addr.ip()) {
            return Err(RuntimeError::Tool(format!(
                "SSRF blocked: host `{raw_host}` resolved to non-public IP `{}`",
                addr.ip()
            )));
        }
    }
    Ok((url, resolved))
}

fn compile_regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static web_tools regex")
}

/// Converts raw HTML into clean readable plaintext, stripping `<script>`/`<style>`/`<svg>` blocks.
#[must_use]
pub fn html_to_readable_text(html: &str) -> String {
    static RE_NOISE: OnceLock<Regex> = OnceLock::new();
    static RE_BLOCKS: OnceLock<Regex> = OnceLock::new();
    static RE_TAGS: OnceLock<Regex> = OnceLock::new();
    static RE_MULTI_NL: OnceLock<Regex> = OnceLock::new();

    let re_noise = RE_NOISE.get_or_init(|| {
        compile_regex(r"(?is)<(script|style|noscript|svg|template)\b[^>]*>.*?</(script|style|noscript|svg|template)>")
    });
    let re_blocks = RE_BLOCKS.get_or_init(|| {
        compile_regex(
            r"(?is)</?(p|br|div|li|tr|h[1-6]|section|article|header|footer|blockquote)\b[^>]*>",
        )
    });
    let re_tags = RE_TAGS.get_or_init(|| compile_regex(r"(?s)<[^>]+>"));
    let re_multi_nl = RE_MULTI_NL.get_or_init(|| compile_regex(r"\n{3,}"));

    let without_noise = re_noise.replace_all(html, " ");
    let with_breaks = re_blocks.replace_all(&without_noise, "\n");
    let stripped = re_tags.replace_all(&with_breaks, "");
    let decoded = decode_html_entities(&stripped);
    let cleaned_lines: Vec<String> = decoded
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    let joined = cleaned_lines.join("\n");
    re_multi_nl.replace_all(joined.trim(), "\n\n").into_owned()
}

fn decode_html_entities(input: &str) -> String {
    input
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&nbsp;", " ")
}

/// Parses `DuckDuckGo` HTML search result cards into structured [`SearchResult`] records.
#[must_use]
pub fn parse_ddg_html_results(html: &str, max_results: usize) -> Vec<SearchResult> {
    static RE_LINK: OnceLock<Regex> = OnceLock::new();
    static RE_SNIPPET: OnceLock<Regex> = OnceLock::new();
    static RE_TAGS: OnceLock<Regex> = OnceLock::new();

    let re_link = RE_LINK.get_or_init(|| {
        compile_regex(
            r#"(?is)<a\b[^>]*class="[^"]*\bresult__a\b[^"]*"[^>]*href="([^"]+)"[^>]*>(.*?)</a>"#,
        )
    });
    let re_snippet = RE_SNIPPET.get_or_init(|| {
        compile_regex(r#"(?is)<(?:a|div|span)\b[^>]*class="[^"]*\bresult__snippet\b[^"]*"[^>]*>(.*?)</(?:a|div|span)>"#)
    });
    let re_tags = RE_TAGS.get_or_init(|| compile_regex(r"(?s)<[^>]+>"));

    let mut snippets: Vec<(usize, String)> = Vec::new();
    for cap in re_snippet.captures_iter(html) {
        if let (Some(m), Some(body)) = (cap.get(0), cap.get(1)) {
            let clean = decode_html_entities(&re_tags.replace_all(body.as_str(), ""))
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            snippets.push((m.start(), clean));
        }
    }

    let mut out = Vec::new();
    for (idx, cap) in re_link.captures_iter(html).enumerate() {
        if out.len() >= max_results {
            break;
        }
        let Some(full) = cap.get(0) else { continue };
        let raw_href = cap.get(1).map_or("", |m| m.as_str());
        let raw_title = cap.get(2).map_or("", |m| m.as_str());
        let title = decode_html_entities(&re_tags.replace_all(raw_title, ""))
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let resolved_url = unwrap_ddg_redirect_url(&decode_html_entities(raw_href));
        if title.is_empty() || resolved_url.is_empty() {
            continue;
        }
        let next_link_start = re_link
            .captures_iter(html)
            .nth(idx + 1)
            .and_then(|c| c.get(0).map(|m| m.start()))
            .unwrap_or(usize::MAX);
        let snippet = snippets
            .iter()
            .find(|(pos, _)| *pos > full.end() && *pos < next_link_start)
            .map_or_default(|(_, s)| s.clone());
        out.push(SearchResult {
            title,
            url: resolved_url,
            snippet,
        });
    }
    out
}

fn unwrap_ddg_redirect_url(href: &str) -> String {
    let trimmed = href.trim();
    if let Some((_, query)) = trimmed.split_once("uddg=") {
        let encoded = query.split('&').next().unwrap_or("");
        return percent_decode_simple(encoded);
    }
    if trimmed.starts_with("//") {
        return format!("https:{trimmed}");
    }
    trimmed.to_owned()
}

fn percent_decode_simple(input: &str) -> String {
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

fn build_pinned_client(
    host: &str,
    addrs: &[SocketAddr],
    timeout: Duration,
) -> Result<reqwest::Client, RuntimeError> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(timeout.min(Duration::from_secs(10)))
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        // A system proxy would resolve and connect to the target itself, bypassing the pinned,
        // already-validated addresses below.
        .no_proxy()
        .user_agent("epiCradle/0.1 (+https://github.com/epicradle-agent)");
    if !addrs.is_empty() && host.parse::<IpAddr>().is_err() {
        builder = builder.resolve_to_addrs(host, addrs);
    }
    builder
        .build()
        .map_err(|e| RuntimeError::Tool(format!("HTTP client init failed: {e}")))
}

/// Bytes read from a response body, and whether more were left unread.
struct BoundedBody {
    bytes: Vec<u8>,
    truncated: bool,
}

async fn read_bounded_bytes(
    resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, RuntimeError> {
    Ok(read_bounded_body(resp, max_bytes).await?.bytes)
}

async fn read_bounded_body(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<BoundedBody, RuntimeError> {
    let mut buf = Vec::new();
    let mut truncated = false;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| RuntimeError::Tool(format!("HTTP read error: {e}")))?
    {
        let remaining = max_bytes.saturating_sub(buf.len());
        if remaining == 0 {
            truncated = true;
            break;
        }
        let take = chunk.len().min(remaining);
        buf.extend_from_slice(&chunk[..take]);
        if chunk.len() > remaining {
            truncated = true;
            break;
        }
    }
    Ok(BoundedBody {
        bytes: buf,
        truncated,
    })
}

struct FetchedPage {
    url: reqwest::Url,
    status: reqwest::StatusCode,
    content_type: String,
    body: Vec<u8>,
    /// The body was cut at the download cap.
    truncated: bool,
    /// Value of the `Content-Length` header, when the server sent one.
    declared_len: Option<u64>,
}

async fn fetch_public_url(raw_url: &str, timeout: Duration) -> Result<FetchedPage, RuntimeError> {
    let mut current = raw_url.trim().to_owned();
    for _hop in 0..=MAX_REDIRECTS {
        let (url, addrs) = validate_public_url(&current).await?;
        let host = url.host_str().unwrap_or("");
        let client = build_pinned_client(host, &addrs, timeout)?;
        let resp = client
            .get(url.clone())
            .send()
            .await
            .map_err(|e| RuntimeError::Tool(format!("HTTP request failed: {e}")))?;

        if resp.status().is_redirection() {
            let Some(loc) = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
            else {
                return Err(RuntimeError::Tool(format!(
                    "HTTP redirect ({}) missing Location header",
                    resp.status()
                )));
            };
            let next = url
                .join(loc.trim())
                .map_err(|e| RuntimeError::Tool(format!("invalid redirect target `{loc}`: {e}")))?;
            current = next.to_string();
            continue;
        }

        let status = resp.status();
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let declared_len = resp.content_length();
        let body = read_bounded_body(resp, MAX_RESPONSE_BYTES).await?;
        return Ok(FetchedPage {
            url,
            status,
            content_type,
            body: body.bytes,
            truncated: body.truncated,
            declared_len,
        });
    }

    Err(RuntimeError::Tool(format!(
        "exceeded maximum {MAX_REDIRECTS} HTTP redirects"
    )))
}

/// Native SSRF-protected HTTP GET web fetcher returning [`TrustLevel::UntrustedExternal`].
pub struct WebFetchTool;

impl Tool for WebFetchTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "web_fetch".into(),
            description: "Fetch a public HTTP/HTTPS web page or JSON endpoint with SSRF protection, HTML readability extraction, and secret redaction. Returns untrusted external observations.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "Public http:// or https:// URL to fetch" },
                    "max_chars": { "type": "integer", "minimum": 200, "maximum": 32000, "description": "Maximum characters to return (default 16000)" },
                    "timeout_secs": { "type": "integer", "minimum": 1, "maximum": 30, "description": "Request timeout in seconds (default 15)" }
                },
                "required": ["url"]
            }),
            read_only: true,
        }
    }

    fn execute<'a>(&'a self, _ctx: &'a ToolContext, args: Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let raw_url = args
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| RuntimeError::Tool("missing `url`".into()))?;
            let max_chars = args
                .get("max_chars")
                .and_then(Value::as_u64)
                .unwrap_or(16_000)
                .clamp(200, 32_000) as usize;
            let timeout_secs = args
                .get("timeout_secs")
                .and_then(Value::as_u64)
                .unwrap_or(15)
                .clamp(1, 30);

            let page = fetch_public_url(raw_url, Duration::from_secs(timeout_secs)).await?;
            let FetchedPage {
                url: final_url,
                status,
                content_type,
                body,
                truncated,
                declared_len,
            } = page;

            let out = if is_binary_body(&content_type, &body) {
                let size = declared_len.map_or_else(
                    || format!("at least {} bytes", body.len()),
                    |len| format!("{len} bytes"),
                );
                format!(
                    "URL: {final_url}\nStatus: {status}\nContent-Type: {content_type}\n\n[binary content not shown: {size}]"
                )
            } else {
                let raw_text = String::from_utf8_lossy(&body).into_owned();
                let extracted =
                    if content_type.contains("html") || raw_text.trim_start().starts_with('<') {
                        html_to_readable_text(&raw_text)
                    } else {
                        raw_text
                    };
                let redacted = SecretRedactor::redact(&extracted).text;
                let clipped = clip_chars(&redacted, max_chars);
                let mut out = format!(
                    "URL: {final_url}\nStatus: {status}\nContent-Type: {content_type}\n\n{clipped}"
                );
                if truncated {
                    let _ = write!(
                        out,
                        "\n[download stopped at {} bytes{}]",
                        body.len(),
                        declared_len.map_or_else(String::new, |len| format!(
                            "; the page is {len} bytes, {} not shown",
                            len.saturating_sub(body.len() as u64)
                        ))
                    );
                }
                out
            };

            Ok(ToolExecution {
                output: ToolOutput {
                    content: truncate_output(out),
                    is_error: !status.is_success(),
                    trust: TrustLevel::UntrustedExternal,
                    diff: None,
                    images: Vec::new(),
                },
                snapshots: Vec::new(),
            })
        })
    }
}

/// Native web search tool (`BRAVE_API_KEY` -> `TAVILY_API_KEY` -> `DuckDuckGo` HTML fallback).
pub struct WebSearchTool;

impl Tool for WebSearchTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "web_search".into(),
            description: "Search public documentation and web pages using Brave, Tavily, or DuckDuckGo. Returns untrusted external observations.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search query string" },
                    "max_results": { "type": "integer", "minimum": 1, "maximum": 10, "description": "Maximum results to return (default 5)" }
                },
                "required": ["query"]
            }),
            read_only: true,
        }
    }

    fn execute<'a>(&'a self, _ctx: &'a ToolContext, args: Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| RuntimeError::Tool("missing `query`".into()))?;
            let max_results = args
                .get("max_results")
                .and_then(Value::as_u64)
                .unwrap_or(5)
                .clamp(1, 10) as usize;

            let (provider_label, results) = run_web_search(query, max_results).await?;
            let mut text = format!("Search query: `{query}` (backend: {provider_label})\n");
            if results.is_empty() {
                text.push_str("\nNo results returned.");
            } else {
                for (idx, r) in results.iter().enumerate() {
                    let _ = write!(
                        text,
                        "\n{}. {}\n   URL: {}\n   {}\n",
                        idx + 1,
                        SecretRedactor::redact(&r.title).text,
                        SecretRedactor::redact(&r.url).text,
                        SecretRedactor::redact(&r.snippet).text,
                    );
                }
            }

            Ok(ToolExecution {
                output: ToolOutput {
                    content: truncate_output(text),
                    is_error: false,
                    trust: TrustLevel::UntrustedExternal,
                    diff: None,
                    images: Vec::new(),
                },
                snapshots: Vec::new(),
            })
        })
    }
}

async fn run_web_search(
    query: &str,
    max_results: usize,
) -> Result<(&'static str, Vec<SearchResult>), RuntimeError> {
    let timeout = Duration::from_secs(15);

    if let Ok(brave_key) = std::env::var("BRAVE_API_KEY")
        && !brave_key.trim().is_empty()
    {
        let mut endpoint = reqwest::Url::parse("https://api.search.brave.com/res/v1/web/search")
            .map_err(|e| RuntimeError::Tool(e.to_string()))?;
        endpoint
            .query_pairs_mut()
            .append_pair("q", query)
            .append_pair("count", &max_results.to_string());
        let (url, addrs) = validate_public_url(endpoint.as_str()).await?;
        let client = build_pinned_client(url.host_str().unwrap_or(""), &addrs, timeout)?;
        let resp = client
            .get(url)
            .header("Accept", "application/json")
            .header("X-Subscription-Token", brave_key.trim())
            .send()
            .await
            .map_err(|e| RuntimeError::Tool(format!("Brave search failed: {e}")))?;
        if resp.status().is_success() {
            let bytes = read_bounded_bytes(resp, MAX_RESPONSE_BYTES).await?;
            if let Ok(json_val) = serde_json::from_slice::<Value>(&bytes) {
                let results = json_val["web"]["results"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .take(max_results)
                    .filter_map(|item| {
                        let title = item.get("title")?.as_str()?.to_owned();
                        let url = item.get("url")?.as_str()?.to_owned();
                        let snippet = item
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        Some(SearchResult {
                            title,
                            url,
                            snippet,
                        })
                    })
                    .collect();
                return Ok(("brave", results));
            }
        }
    }

    if let Ok(tavily_key) = std::env::var("TAVILY_API_KEY")
        && !tavily_key.trim().is_empty()
    {
        let (url, addrs) = validate_public_url("https://api.tavily.com/search").await?;
        let client = build_pinned_client(url.host_str().unwrap_or(""), &addrs, timeout)?;
        let resp = client
            .post(url)
            .json(&json!({
                "api_key": tavily_key.trim(),
                "query": query,
                "max_results": max_results,
            }))
            .send()
            .await
            .map_err(|e| RuntimeError::Tool(format!("Tavily search failed: {e}")))?;
        if resp.status().is_success() {
            let bytes = read_bounded_bytes(resp, MAX_RESPONSE_BYTES).await?;
            if let Ok(json_val) = serde_json::from_slice::<Value>(&bytes) {
                let results = json_val["results"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .take(max_results)
                    .filter_map(|item| {
                        let title = item.get("title")?.as_str()?.to_owned();
                        let url = item.get("url")?.as_str()?.to_owned();
                        let snippet = item
                            .get("content")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        Some(SearchResult {
                            title,
                            url,
                            snippet,
                        })
                    })
                    .collect();
                return Ok(("tavily", results));
            }
        }
    }

    let mut ddg_url = reqwest::Url::parse("https://html.duckduckgo.com/html/")
        .map_err(|e| RuntimeError::Tool(e.to_string()))?;
    ddg_url.query_pairs_mut().append_pair("q", query);
    let page = fetch_public_url(ddg_url.as_str(), timeout).await?;
    let html = String::from_utf8_lossy(&page.body);
    Ok(("duckduckgo", parse_ddg_html_results(&html, max_results)))
}

/// True for responses that are not text: a binary content type or NUL bytes near the start.
fn is_binary_body(content_type: &str, body: &[u8]) -> bool {
    let ct = content_type.split(';').next().unwrap_or("").trim();
    let textual = ct.is_empty()
        || ct.starts_with("text/")
        || ct.ends_with("json")
        || ct.ends_with("xml")
        || ct.ends_with("javascript")
        || ct.ends_with("yaml")
        || ct.ends_with("toml")
        || ct.contains("x-www-form-urlencoded");
    if !textual && !ct.is_empty() {
        return true;
    }
    body.iter().take(8192).any(|&b| b == 0)
}

fn clip_chars(input: &str, max_chars: usize) -> String {
    let mut chars = input.chars();
    let clipped: String = chars.by_ref().take(max_chars).collect();
    let rest = chars.count();
    if rest > 0 {
        format!("{clipped}\n... [truncated: {rest} more characters not shown]")
    } else {
        clipped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_bodies_are_detected() {
        assert!(is_binary_body("image/png", b"\x89PNG"));
        assert!(is_binary_body("application/octet-stream", b"abc"));
        assert!(is_binary_body("", b"ab\0cd"));
        assert!(!is_binary_body("text/html; charset=utf-8", b"<p>hi</p>"));
        assert!(!is_binary_body("application/json", b"{}"));
        assert!(!is_binary_body("", b"plain"));
    }

    #[test]
    fn clipping_says_how_much_was_dropped() {
        let out = clip_chars(&"x".repeat(250), 200);
        assert!(out.contains("50 more characters"), "{out}");
        assert_eq!(clip_chars("short", 200), "short");
    }

    /// Re-runs this test binary with `HTTP_PROXY` pointing at a local listener and checks that
    /// the pinned client never talks to it.
    #[test]
    fn pinned_client_ignores_system_proxy() {
        if std::env::var_os("EPICRADLE_PROXY_CHILD").is_some() {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                let addr: SocketAddr = "203.0.113.9:80".parse().unwrap();
                let client =
                    build_pinned_client("example.test", &[addr], Duration::from_secs(1)).unwrap();
                let _ = client.get("http://example.test/").send().await;
            });
            return;
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let status = epicradle_types::process::std_command(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "web_tools::tests::pinned_client_ignores_system_proxy",
                "--nocapture",
            ])
            .env("EPICRADLE_PROXY_CHILD", "1")
            .env("HTTP_PROXY", format!("http://127.0.0.1:{port}"))
            .env("http_proxy", format!("http://127.0.0.1:{port}"))
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .status()
            .unwrap();
        assert!(status.success());
        assert!(
            listener.accept().is_err(),
            "the client connected to the system proxy"
        );
    }
}
