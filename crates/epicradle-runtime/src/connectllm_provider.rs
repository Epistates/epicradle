//! Embedded zero-hop `connectllm` SDK multi-provider hub implementing [`LlmProvider`].

use epicradle_types::sync::{lock, read, write};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use connectllm::core::{
    CacheControl, CallContext, ChatRequest, ClearAt, ContentBlock as ConnectBlock,
    FinishReason as ConnectFinishReason, MediaKind, MediaSource, Message as ConnectMessage,
    OpaqueToken, ReasoningBlock, ReasoningEffort, ResponseFormat, Role as ConnectRole,
    RoutingPolicy, SecretString, SmartStrategy, StreamEvent, ToolDefinition as ConnectToolDef,
    ToolResultContent, TrustedHostPolicy, Usage as ConnectUsage,
};
use connectllm::engine::{
    Client, Provider,
    interceptor::{CancellationInterceptor, RetryInterceptor, RetryPolicy},
};
use epicradle_types::{
    ContentBlock, DiscoveredModel, EpiCradleCredentials, FinishReason, Message,
    ProviderDiscoveryResult, ProviderEndpointsConfig, ProviderInfo, Role, ToolCall, ToolCallId,
    UsageMetrics,
};
use futures::StreamExt;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::sync::CancellationToken;

use crate::accounting::{AttemptRouter, drain};
use crate::error::RuntimeError;
use crate::provider::{
    LlmProvider, ProviderCallContext, ProviderDelta, ProviderFuture, ProviderRequest,
};

const MAX_TOOL_CALLS_PER_TURN: usize = 64;
const MAX_TOOL_ARGS_BYTES: usize = 1024 * 1024;
const LOCAL_DISCOVERY_TIMEOUT: Duration = Duration::from_millis(1500);
const CLOUD_DISCOVERY_TIMEOUT: Duration = Duration::from_millis(6000);
pub(crate) const MALFORMED_TOOL_JSON_ERROR_KEY: &str = "__epicradle_malformed_json_error__";
pub(crate) const MALFORMED_TOOL_JSON_LEN_KEY: &str = "__epicradle_malformed_json_len__";

/// Canonical provider endpoint prefixes accepted in `<provider>/<model>` model specs.
pub const KNOWN_PROVIDER_IDS: &[&str] = &[
    "lmstudio",
    "ollama",
    "llamacpp",
    "bedrock",
    "anthropic",
    "openai",
    "openai-chat",
    "gemini",
    "vertex",
    "groq",
    "deepseek",
    "together",
    "fireworks",
    "xai",
];

#[derive(Debug)]
struct PendingToolCall {
    wire_id: String,
    name: String,
    thought_signature: Option<String>,
    args_buf: String,
    extra: serde_json::Map<String, Value>,
}

type KeyReader = Arc<std::sync::Mutex<Box<dyn Fn(&str) -> Option<String> + Send>>>;

#[derive(Clone)]
struct DeferredKeys {
    reader: KeyReader,
    pending: HashSet<String>,
}

/// Both built-in `OpenAI` protocols share one credential account.
pub fn key_account(endpoint: &str) -> &str {
    if matches!(endpoint, "openai-chat" | "openai-responses") {
        "openai"
    } else {
        endpoint
    }
}

#[derive(Clone)]
struct HubState {
    deferred: Option<DeferredKeys>,
    accounting: Option<AttemptRouter>,
    client: Client,
    providers: Vec<ProviderInfo>,
    endpoints: ProviderEndpointsConfig,
    credentials: EpiCradleCredentials,
    default_endpoint: String,
    smart_strategy: Option<SmartStrategy>,
}

/// Parses a `<provider>/<model>` spec into `(endpoint_id, wire_model_id)`.
///
/// Only splits on `/` for a known provider or a named LM Studio server,
/// preserving HuggingFace/LM Studio model ids such as
/// `qwen/qwen4-35b-a3b`.
#[must_use]
pub fn parse_model_spec(spec: &str, default_endpoint: &str) -> (String, String) {
    parse_spec(spec, default_endpoint, None)
}

/// Resolve configured names without treating a bare namespace/model as a provider.
pub fn parse_configured_spec(
    spec: &str,
    default_endpoint: &str,
    cfg: &ProviderEndpointsConfig,
) -> (String, String) {
    parse_spec(spec, default_endpoint, Some(cfg))
}

/// Support the original Responses spelling without listing a duplicate endpoint.
pub fn canonical_provider(id: &str) -> &str {
    if id == "openai-responses" {
        "openai"
    } else {
        id
    }
}

fn parse_spec(
    spec: &str,
    default_endpoint: &str,
    cfg: Option<&ProviderEndpointsConfig>,
) -> (String, String) {
    let trimmed = spec.trim();
    if let Some((prefix, rest)) = trimmed.split_once('/') {
        let norm = canonical_provider(&prefix.trim().to_ascii_lowercase()).to_owned();
        let rest_trimmed = rest.trim();
        // Reserve the entire namespace, even after a server is removed. A stale
        // assignment must fail closed instead of sending the prompt to the default.
        if cfg.is_some_and(|c| c.custom.contains_key(&norm))
            || norm.starts_with("lmstudio@")
            || (KNOWN_PROVIDER_IDS.contains(&norm.as_str()) && !rest_trimmed.is_empty())
        {
            return (norm, rest_trimmed.to_owned());
        }
    } else if trimmed.to_ascii_lowercase().starts_with("lmstudio@") {
        return (trimmed.to_ascii_lowercase(), String::new());
    }
    (default_endpoint.to_owned(), trimmed.to_owned())
}

fn non_empty_opt(cfg: Option<&str>, env_name: &str) -> Option<String> {
    cfg.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            env::var(env_name)
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        })
}

fn env_non_empty(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn resolve_api_key(
    env_name: &str,
    creds: &EpiCradleCredentials,
    provider_id: &str,
) -> (Option<String>, Option<&'static str>) {
    if let Some(env_val) = env_non_empty(env_name) {
        return (Some(env_val), Some("env"));
    }
    if let Some(stored) = creds.get(provider_id) {
        return (Some(stored.to_owned()), Some("stored"));
    }
    (None, None)
}

fn has_aws_profile_or_iam_configured(cfg: &ProviderEndpointsConfig) -> bool {
    if cfg
        .bedrock_region
        .as_deref()
        .is_some_and(|r| !r.trim().is_empty())
        || env_non_empty("AWS_ACCESS_KEY_ID").is_some()
        || env_non_empty("AWS_PROFILE").is_some()
        || env_non_empty("AWS_REGION").is_some()
        || env_non_empty("AWS_DEFAULT_REGION").is_some()
    {
        return true;
    }
    if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
        return home.join(".aws").join("credentials").is_file()
            || home.join(".aws").join("config").is_file();
    }
    false
}

fn is_local_endpoint_name(endpoint: &str) -> bool {
    endpoint.starts_with("lmstudio@")
        || matches!(endpoint, "lmstudio" | "ollama" | "llamacpp" | "vllm")
}

/// Refuses hosts that no model server should live on: cloud metadata services, link-local and
/// unspecified addresses. A settings value or environment variable that points here is almost
/// certainly an attempt to make the daemon fetch credentials, not a model endpoint.
fn reject_metadata_host(url: &reqwest::Url) -> Result<(), String> {
    let Some(host) = url.host_str() else {
        return Ok(());
    };
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let lowered = bare.to_ascii_lowercase();
    if lowered == "metadata.google.internal" || lowered.ends_with(".metadata.google.internal") {
        return Err(format!("`{host}` is a cloud metadata host"));
    }
    if let Ok(ip) = bare.parse::<std::net::IpAddr>() {
        let blocked = match ip {
            std::net::IpAddr::V4(v4) => {
                v4.is_link_local()
                    || v4.is_unspecified()
                    || v4.is_broadcast()
                    || v4.is_multicast()
                    || v4.octets() == [100, 100, 100, 200]
            }
            std::net::IpAddr::V6(v6) => {
                v6.is_unspecified()
                    || v6.is_multicast()
                    || (v6.segments()[0] & 0xffc0) == 0xfe80
                    || v6.segments()[..2] == [0xfd00, 0x0ec2]
                    || v6.to_ipv4_mapped().is_some_and(|v4| {
                        v4.is_link_local() || v4.is_unspecified() || v4.is_multicast()
                    })
            }
        };
        if blocked {
            return Err(format!(
                "`{host}` is a link-local, metadata or unspecified address"
            ));
        }
    }
    Ok(())
}

/// Checks a local-runtime base URL where it is used, whichever way it got configured (settings
/// file, settings API or environment variable).
fn validate_local_runtime_url(name: &str, raw: &str) -> Result<(), RuntimeError> {
    let invalid = |why: &str| RuntimeError::InvalidInput(format!("{name} URL {why}: `{raw}`"));
    let url = reqwest::Url::parse(raw.trim()).map_err(|_| invalid("is not a valid URL"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(invalid("must use http or https"));
    }
    if !url.has_host() || !url.username().is_empty() || url.password().is_some() {
        return Err(invalid(
            "must name a host and carry no user name or password",
        ));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(invalid("must not carry a query string or fragment"));
    }
    reject_metadata_host(&url).map_err(|why| invalid(&why))
}

/// The configured URL for a local runtime, or the environment variable's, or `default`.
///
/// A bad value in the environment is ignored with a warning, so one mistyped variable cannot
/// take every provider down. A bad configured value is an error: the user set it on purpose.
fn resolve_local_runtime_url(
    configured: Option<&str>,
    env_name: &str,
    default: &str,
    env: &dyn Fn(&str) -> Option<String>,
    check: impl Fn(&str) -> Result<(), RuntimeError>,
) -> String {
    if let Some(raw) = configured.map(str::trim).filter(|s| !s.is_empty()) {
        return raw.to_owned();
    }
    if let Some(raw) = env(env_name) {
        match check(&raw) {
            Ok(()) => return raw,
            Err(err) => tracing::warn!("ignoring {env_name}: {err}; using {default}"),
        }
    }
    default.to_owned()
}

fn studio_endpoint(raw: &str) -> Result<(String, TrustedHostPolicy), RuntimeError> {
    let raw = raw.trim();
    let invalid = || {
        RuntimeError::InvalidInput(
            "LM Studio requires an HTTP(S) base URL without credentials, query or fragment".into(),
        )
    };
    if raw.contains(['@', '?', '#', '*', '\\']) || raw.chars().any(char::is_whitespace) {
        return Err(invalid());
    }
    let url = reqwest::Url::parse(raw).map_err(|_| invalid())?;
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() || url.port() == Some(0) {
        return Err(invalid());
    }
    reject_metadata_host(&url)
        .map_err(|why| RuntimeError::InvalidInput(format!("LM Studio URL refused: {why}")))?;
    let trimmed = url.as_str().trim_end_matches('/');
    let base = trimmed.strip_suffix("/v1").unwrap_or(trimmed);
    let policy = TrustedHostPolicy::for_local_runtime(base).map_err(|e| {
        RuntimeError::InvalidInput(format!("LM Studio: {e}. Use HTTPS or a private LAN IP."))
    })?;
    Ok((base.to_owned(), policy))
}

/// Validate LM Studio names and addresses before saving or rebuilding the hub.
pub fn validate_studio_servers(cfg: &ProviderEndpointsConfig) -> Result<(), RuntimeError> {
    if let Some(raw) = &cfg.lmstudio_url
        && !raw.trim().is_empty()
    {
        studio_endpoint(raw)?;
    }
    for (name, raw) in &cfg.lmstudio_servers {
        if name.is_empty()
            || name.len() > 64
            || !name
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'_'))
        {
            return Err(RuntimeError::InvalidInput("LM Studio server names must contain 1–64 lowercase letters, digits, hyphens or underscores".into()));
        }
        studio_endpoint(raw)?;
    }
    Ok(())
}

/// Validates every configured provider endpoint before it is saved, so a typo or a
/// credential-bearing URL is refused up front instead of breaking the next hub rebuild.
pub fn validate_provider_endpoints(cfg: &ProviderEndpointsConfig) -> Result<(), RuntimeError> {
    validate_studio_servers(cfg)?;
    validate_custom(cfg)?;
    for (key, value) in [
        ("anthropic_base_url", &cfg.anthropic_base_url),
        ("openai_base_url", &cfg.openai_base_url),
        ("gemini_base_url", &cfg.gemini_base_url),
        ("ollama_url", &cfg.ollama_url),
        ("llamacpp_url", &cfg.llamacpp_url),
    ] {
        let Some(raw) = value.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        validate_url(key, raw)?;
    }
    Ok(())
}

fn validate_custom(cfg: &ProviderEndpointsConfig) -> Result<(), RuntimeError> {
    for (name, endpoint) in &cfg.custom {
        if name.is_empty()
            || name.len() > 64
            || !name.starts_with(|c: char| c.is_ascii_lowercase())
            || !name
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'_'))
            || KNOWN_PROVIDER_IDS.contains(&canonical_provider(name))
            || name == "auto"
        {
            return Err(RuntimeError::InvalidInput(format!(
                "Invalid or reserved provider name `{name}`"
            )));
        }
        if let Some(var) = &endpoint.api_key_env
            && (var.is_empty()
                || var.starts_with(|c: char| c.is_ascii_digit())
                || !var.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'))
        {
            return Err(RuntimeError::InvalidInput(format!(
                "Invalid api_key_env for `{name}`"
            )));
        }
        validate_url(name, &endpoint.base_url)?;
    }
    Ok(())
}

fn validate_url(key: &str, raw: &str) -> Result<(), RuntimeError> {
    let invalid = |why: &str| RuntimeError::InvalidInput(format!("`{key}` {why}"));
    let url = reqwest::Url::parse(raw).map_err(|_| invalid("is not a valid URL"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(invalid("must use http or https"));
    }
    if url.host_str().is_none_or(str::is_empty)
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(invalid(
            "must name a host and carry no user name or password",
        ));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(invalid("must not carry a query string or fragment"));
    }
    reject_metadata_host(&url).map_err(|why| invalid(&why))?;
    TrustedHostPolicy::for_base_url(raw).map_err(|e| invalid(&e.to_string()))?;
    Ok(())
}

fn local_host_policy(base_url: &str) -> TrustedHostPolicy {
    let trimmed = base_url.trim();
    if let Some(rest) = trimmed.strip_prefix("https://") {
        let authority = rest.split('/').next().unwrap_or("").trim();
        let host = if let Some(bracketed) = authority.strip_prefix('[') {
            bracketed
                .split(']')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase()
        } else {
            authority
                .split(':')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase()
        };
        if !authority.is_empty() && !matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1") {
            return TrustedHostPolicy::https_hosts([authority]);
        }
    }
    TrustedHostPolicy::localhost_only()
}

fn sort_discovered_models(discovered: &mut [DiscoveredModel]) {
    discovered.sort_by(|a, b| {
        let bucket = |m: &DiscoveredModel| -> u8 {
            if m.local {
                u8::from(!m.loaded)
            } else if m.is_inference_profile {
                2
            } else {
                3
            }
        };
        bucket(a)
            .cmp(&bucket(b))
            .then_with(|| a.provider.cmp(&b.provider))
            // Keep the creation order established before converting OpenAI metadata.
            .then_with(|| {
                if matches!(a.provider.as_str(), "openai" | "openai-chat") {
                    std::cmp::Ordering::Equal
                } else {
                    a.model.cmp(&b.model)
                }
            })
    });
}

fn convert_discovered_models(
    ep_id: &str,
    is_local: bool,
    mut items: Vec<connectllm::core::DiscoveredModel>,
    seen: &mut HashSet<String>,
    out: &mut Vec<DiscoveredModel>,
) {
    if matches!(ep_id, "openai" | "openai-chat") {
        items.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.id.cmp(&a.id))
        });
    }
    for item in items {
        if !item.supports_chat || item.id.trim().is_empty() {
            continue;
        }
        let spec = format!("{ep_id}/{}", item.id);
        if seen.insert(spec.clone()) {
            out.push(DiscoveredModel {
                spec,
                provider: ep_id.to_owned(),
                model: item.id,
                local: is_local,
                loaded: item
                    .loaded
                    .unwrap_or_else(|| !is_local && !is_local_endpoint_name(ep_id)),
                display_name: item.display_name,
                context_window: item.context_window,
                max_output_tokens: item.max_output_tokens,
                quantization: item.quantization,
                is_inference_profile: item.is_inference_profile,
                supports_tools: item.supports_tools,
            });
        }
    }
}

// Hosted Chat Completions uses max_completion_tokens. Compatible servers
// generally expect max_tokens. Anonymous endpoints must omit Authorization.
fn register_openai_endpoint(
    builder: connectllm::engine::ClientBuilder,
    id: &str,
    protocol: epicradle_types::ProviderProtocol,
    target: &str,
    key: Option<SecretString>,
) -> Result<connectllm::engine::ClientBuilder, RuntimeError> {
    use connectllm::engine::{
        EndpointEntry,
        auth::{BearerAuthSigner, NoAuthSigner},
        protocols::{MaxTokensField, OpenAiChatAdapter},
        transport::{HttpTransport, TransportConfig},
    };
    use epicradle_types::ProviderProtocol;
    let policy = TrustedHostPolicy::for_base_url(target)
        .map_err(|e| RuntimeError::Provider(e.to_string()))?;
    let signer: Arc<dyn connectllm::core::AuthSigner> = match key {
        Some(key) => Arc::new(BearerAuthSigner::new(key, policy)),
        None => Arc::new(NoAuthSigner::with_policy(policy)),
    };
    match protocol {
        ProviderProtocol::Responses => builder.with_openai_responses(id, target, signer),
        ProviderProtocol::Chat if crate::provider::is_openai_api_url(target) => {
            builder.with_openai_chat(id, target, signer)
        }
        ProviderProtocol::Chat => {
            let transport = HttpTransport::new(TransportConfig::default())
                .map_err(|e| RuntimeError::Provider(e.to_string()))?;
            let adapter = OpenAiChatAdapter::new(id, target, transport, signer)
                .with_max_tokens_field(MaxTokensField::MaxTokens);
            return Ok(builder
                .register_endpoint(EndpointEntry::openai_chat(id.to_owned(), Arc::new(adapter))));
        }
    }
    .map_err(|e| RuntimeError::Provider(e.to_string()))
}

fn build_hub_state(
    endpoints_cfg: &ProviderEndpointsConfig,
    credentials: &EpiCradleCredentials,
    default_endpoint: &str,
) -> Result<HubState, RuntimeError> {
    let mut builder = ConnectLlmProvider::base_builder();
    let mut providers = Vec::new();

    // Local LM Studio (`connectllm` routes tools & JSON schema to `/v1/chat/completions` internally).
    let lmstudio_raw = resolve_local_runtime_url(
        endpoints_cfg.lmstudio_url.as_deref(),
        "LMSTUDIO_URL",
        "http://127.0.0.1:1234",
        &env_non_empty,
        |raw| studio_endpoint(raw).map(|_| ()),
    );
    validate_studio_servers(endpoints_cfg)?;
    validate_custom(endpoints_cfg)?;
    for (id, endpoint) in &endpoints_cfg.custom {
        let key = endpoint.api_key_env.as_deref().and_then(env_non_empty);
        let configured = endpoint.api_key_env.is_none() || key.is_some();
        let source = if key.is_some() { "env" } else { "none" };
        if configured {
            builder = register_openai_endpoint(
                builder,
                id,
                endpoint.protocol,
                &endpoint.base_url,
                key.map(Into::into),
            )?;
        }
        providers.push(ProviderInfo {
            id: id.clone(),
            label: id.clone(),
            local: false,
            configured,
            detail: if configured {
                endpoint.base_url.clone()
            } else {
                format!(
                    "Set {}",
                    endpoint.api_key_env.as_deref().unwrap_or_default()
                )
            },
            // This flag enables saved-key controls. Custom keys are environment-only.
            requires_api_key: false,
            credential_source: Some(source.into()),
            env_var: endpoint.api_key_env.clone(),
        });
    }
    let studios = std::iter::once(("lmstudio".to_owned(), &lmstudio_raw)).chain(
        endpoints_cfg
            .lmstudio_servers
            .iter()
            .map(|(name, url)| (format!("lmstudio@{name}"), url)),
    );
    for (id, raw) in studios {
        let (base, policy) = studio_endpoint(raw)?;
        let local = TrustedHostPolicy::localhost_only()
            .validate_url(&base)
            .is_ok();
        builder = builder
            .with_lmstudio_trusted(&id, &base, policy)
            // A user-hosted server is unmetered even when it is off-machine.
            .and_then(|builder| builder.set_endpoint_billing(&id, Some(false)))
            .map_err(|e| RuntimeError::Provider(e.to_string()))?;
        providers.push(ProviderInfo {
            label: match id.strip_prefix("lmstudio@") {
                Some(name) => format!("LM Studio · {name}"),
                None if local => "LM Studio (Local)".into(),
                None => "LM Studio (Default)".into(),
            },
            id,
            local,
            configured: true,
            detail: base,
            requires_api_key: false,
            credential_source: local.then(|| "local".into()),
            env_var: None,
        });
    }

    // Local Ollama
    let ollama_raw = resolve_local_runtime_url(
        endpoints_cfg.ollama_url.as_deref(),
        "OLLAMA_URL",
        "http://127.0.0.1:11434",
        &env_non_empty,
        |raw| validate_local_runtime_url("Ollama", raw),
    );
    validate_local_runtime_url("Ollama", &ollama_raw)?;
    let ollama_trimmed = ollama_raw.trim_end_matches('/');
    let ollama_base = ollama_trimmed.strip_suffix("/v1").unwrap_or(ollama_trimmed);
    builder = builder
        .with_ollama_trusted("ollama", ollama_base, local_host_policy(ollama_base))
        .map_err(|e| RuntimeError::Provider(e.to_string()))?;
    providers.push(ProviderInfo {
        id: "ollama".into(),
        label: "Ollama (Local)".into(),
        local: true,
        configured: true,
        detail: ollama_base.to_owned(),
        requires_api_key: false,
        credential_source: Some("local".into()),
        env_var: None,
    });

    // Local llama.cpp
    let llamacpp_raw = resolve_local_runtime_url(
        endpoints_cfg.llamacpp_url.as_deref(),
        "LLAMACPP_URL",
        "http://127.0.0.1:8080",
        &env_non_empty,
        |raw| validate_local_runtime_url("llama.cpp", raw),
    );
    validate_local_runtime_url("llama.cpp", &llamacpp_raw)?;
    let llamacpp_trimmed = llamacpp_raw.trim_end_matches('/');
    let llamacpp_base = llamacpp_trimmed
        .strip_suffix("/v1")
        .unwrap_or(llamacpp_trimmed);
    builder = builder
        .with_llamacpp_trusted("llamacpp", llamacpp_base, local_host_policy(llamacpp_base))
        .map_err(|e| RuntimeError::Provider(e.to_string()))?;
    providers.push(ProviderInfo {
        id: "llamacpp".into(),
        label: "llama.cpp (Local)".into(),
        local: true,
        configured: true,
        detail: llamacpp_base.to_owned(),
        requires_api_key: false,
        credential_source: Some("local".into()),
        env_var: None,
    });

    // AWS Bedrock (Bearer API key in env/stored credentials OR AWS SigV4 profile/IAM)
    let bedrock_region = non_empty_opt(endpoints_cfg.bedrock_region.as_deref(), "AWS_REGION")
        .or_else(|| env_non_empty("AWS_DEFAULT_REGION"))
        .unwrap_or_else(|| "us-east-1".to_owned());
    let (bedrock_bearer, bedrock_bearer_src) =
        resolve_api_key("AWS_BEARER_TOKEN_BEDROCK", credentials, "bedrock");
    let bedrock_profile_ok = has_aws_profile_or_iam_configured(endpoints_cfg);
    let (bedrock_configured, bedrock_src) = if let Some(bearer) = bedrock_bearer {
        builder = builder
            .with_bedrock_api_key("bedrock", bedrock_region.clone(), bearer)
            .map_err(|e| RuntimeError::Provider(e.to_string()))?;
        (true, bedrock_bearer_src.unwrap_or("env"))
    } else if bedrock_profile_ok {
        builder = builder
            .with_bedrock_default("bedrock", bedrock_region.clone())
            .map_err(|e| RuntimeError::Provider(e.to_string()))?;
        (true, "aws_profile")
    } else {
        (false, "none")
    };
    providers.push(ProviderInfo {
        id: "bedrock".into(),
        label: "AWS Bedrock".into(),
        local: false,
        configured: bedrock_configured,
        detail: if bedrock_configured {
            format!("region: {bedrock_region}")
        } else {
            "Set bedrock_region, AWS credentials, or Bearer key".into()
        },
        requires_api_key: true,
        credential_source: Some(bedrock_src.to_owned()),
        env_var: Some("AWS_BEARER_TOKEN_BEDROCK".into()),
    });

    // Anthropic
    let (anthropic_key, anthropic_src) =
        resolve_api_key("ANTHROPIC_API_KEY", credentials, "anthropic");
    let anthropic_base = non_empty_opt(
        endpoints_cfg.anthropic_base_url.as_deref(),
        "ANTHROPIC_BASE_URL",
    );
    let anthropic_configured = anthropic_key.is_some();
    if let Some(key) = anthropic_key {
        builder = match anthropic_base.as_deref() {
            Some(url) => builder.with_provider("anthropic", Provider::ANTHROPIC.at(url), key),
            None => builder.with_provider("anthropic", Provider::ANTHROPIC, key),
        }
        .map_err(|e| RuntimeError::Provider(e.to_string()))?;
    }
    providers.push(ProviderInfo {
        id: "anthropic".into(),
        label: "Anthropic".into(),
        local: false,
        configured: anthropic_configured,
        detail: if anthropic_configured {
            anthropic_base.unwrap_or_else(|| "api.anthropic.com".into())
        } else {
            "Set ANTHROPIC_API_KEY or save key in Settings".into()
        },
        requires_api_key: true,
        credential_source: Some(anthropic_src.unwrap_or("none").to_owned()),
        env_var: Some("ANTHROPIC_API_KEY".into()),
    });

    // OpenAI & OpenAI Responses
    let (openai_key, openai_src) = resolve_api_key("OPENAI_API_KEY", credentials, "openai");
    let openai_base = non_empty_opt(endpoints_cfg.openai_base_url.as_deref(), "OPENAI_BASE_URL");
    // Compatible servers may allow anonymous access. OpenAI itself always needs a key.
    let openai_configured = openai_key.is_some()
        || openai_base.as_deref().is_some_and(|base| {
            !reqwest::Url::parse(base).is_ok_and(|url| url.host_str() == Some("api.openai.com"))
        });
    if openai_configured {
        let key = openai_key.map(SecretString::from);
        let target = openai_base
            .as_deref()
            .unwrap_or("https://api.openai.com/v1");
        builder = register_openai_endpoint(
            builder,
            "openai",
            epicradle_types::ProviderProtocol::Responses,
            target,
            key.clone(),
        )?;
        builder = register_openai_endpoint(
            builder,
            "openai-chat",
            epicradle_types::ProviderProtocol::Chat,
            target,
            key,
        )?;
    }
    let openai = ProviderInfo {
        id: "openai".into(),
        label: "OpenAI Responses".into(),
        local: false,
        configured: openai_configured,
        detail: if openai_configured {
            openai_base.unwrap_or_else(|| "api.openai.com".into())
        } else {
            "Set OPENAI_API_KEY or save key in Settings".into()
        },
        requires_api_key: true,
        credential_source: Some(openai_src.unwrap_or("none").to_owned()),
        env_var: Some("OPENAI_API_KEY".into()),
    };
    providers.push(openai.clone());
    providers.push(ProviderInfo {
        id: "openai-chat".into(),
        label: "OpenAI Chat Completions".into(),
        ..openai
    });

    // Google Gemini
    let (gemini_key, gemini_src) = resolve_api_key("GEMINI_API_KEY", credentials, "gemini");
    let gemini_base = non_empty_opt(endpoints_cfg.gemini_base_url.as_deref(), "GEMINI_BASE_URL");
    let gemini_configured = gemini_key.is_some();
    if let Some(key) = gemini_key {
        builder = match gemini_base.as_deref() {
            Some(url) => builder.with_provider("gemini", Provider::GEMINI.at(url), key),
            None => builder.with_provider("gemini", Provider::GEMINI, key),
        }
        .map_err(|e| RuntimeError::Provider(e.to_string()))?;
    }
    providers.push(ProviderInfo {
        id: "gemini".into(),
        label: "Google Gemini".into(),
        local: false,
        configured: gemini_configured,
        detail: if gemini_configured {
            gemini_base.unwrap_or_else(|| "generativelanguage.googleapis.com".into())
        } else {
            "Set GEMINI_API_KEY or save key in Settings".into()
        },
        requires_api_key: true,
        credential_source: Some(gemini_src.unwrap_or("none").to_owned()),
        env_var: Some("GEMINI_API_KEY".into()),
    });

    // Google Vertex AI (ADC)
    let vertex_project = non_empty_opt(
        endpoints_cfg.vertex_project.as_deref(),
        "GOOGLE_CLOUD_PROJECT",
    );
    let vertex_location = non_empty_opt(
        endpoints_cfg.vertex_location.as_deref(),
        "GOOGLE_CLOUD_LOCATION",
    )
    .unwrap_or_else(|| "us-central1".to_owned());
    let vertex_configured = vertex_project.is_some();
    if let Some(ref project) = vertex_project {
        builder = builder
            .with_vertex_adc("vertex", project.clone(), vertex_location.clone())
            .map_err(|e| RuntimeError::Provider(e.to_string()))?;
    }
    providers.push(ProviderInfo {
        id: "vertex".into(),
        label: "Google Vertex AI".into(),
        local: false,
        configured: vertex_configured,
        detail: vertex_project.map_or_else(
            || "Set vertex_project or GOOGLE_CLOUD_PROJECT".into(),
            |p| format!("{p} ({vertex_location})"),
        ),
        requires_api_key: false,
        credential_source: Some(if vertex_configured { "adc" } else { "none" }.to_owned()),
        env_var: Some("GOOGLE_CLOUD_PROJECT".into()),
    });

    // Cloud OpenAI-compatible presets
    for (id, label, env_var) in [
        ("groq", "Groq", "GROQ_API_KEY"),
        ("deepseek", "DeepSeek", "DEEPSEEK_API_KEY"),
        ("together", "Together AI", "TOGETHER_API_KEY"),
        ("fireworks", "Fireworks AI", "FIREWORKS_API_KEY"),
        ("xai", "xAI", "XAI_API_KEY"),
    ] {
        let (key, src) = resolve_api_key(env_var, credentials, id);
        let configured = key.is_some();
        if let Some(secret) = key {
            builder = match id {
                "groq" => builder.with_provider(id, Provider::GROQ, secret),
                "deepseek" => builder.with_provider(id, Provider::DEEPSEEK, secret),
                "together" => builder.with_provider(id, Provider::TOGETHER, secret),
                "fireworks" => builder.with_provider(id, Provider::FIREWORKS, secret),
                "xai" => builder.with_provider(id, Provider::XAI, secret),
                _ => Ok(builder),
            }
            .map_err(|e| RuntimeError::Provider(e.to_string()))?;
        }
        providers.push(ProviderInfo {
            id: id.into(),
            label: label.into(),
            local: false,
            configured,
            detail: if configured {
                format!("Key via {}", src.unwrap_or("env"))
            } else {
                format!("Set {env_var} or save key in Settings")
            },
            requires_api_key: true,
            credential_source: Some(src.unwrap_or("none").to_owned()),
            env_var: Some(env_var.into()),
        });
    }

    let (client, accounting) = AttemptRouter::build(builder)?;

    Ok(HubState {
        deferred: None,
        accounting: Some(accounting),
        client,
        providers,
        endpoints: endpoints_cfg.clone(),
        credentials: credentials.clone(),
        default_endpoint: default_endpoint.to_owned(),
        smart_strategy: None,
    })
}

/// [`LlmProvider`] implementation backed by the embedded zero-hop [`connectllm`] SDK.
#[derive(Clone)]
pub struct ConnectLlmProvider {
    provider_name: &'static str,
    model: String,
    state: Arc<RwLock<HubState>>,
}

impl std::fmt::Debug for ConnectLlmProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let endpoint = read(&self.state).default_endpoint.clone();
        f.debug_struct("ConnectLlmProvider")
            .field("provider_name", &self.provider_name)
            .field("model", &self.model)
            .field("default_endpoint", &endpoint)
            .finish_non_exhaustive()
    }
}

impl ConnectLlmProvider {
    /// Whether `model` keeps a `role: "system"` message where it sits in the conversation.
    /// Unknown models answer `false`.
    fn mid_conversation_system(&self, model: &str) -> bool {
        let guard = read(&self.state);
        let (endpoint, wire_model) =
            parse_configured_spec(model, &guard.default_endpoint, &guard.endpoints);
        guard
            .client
            .capabilities(&endpoint, &wire_model)
            .is_some_and(|caps| caps.mid_conversation_system)
    }

    /// Constructs a unified multi-provider hub registering all local runtimes and any configured cloud providers.
    pub fn hub(
        endpoints_cfg: &ProviderEndpointsConfig,
        default_model_spec: impl Into<String>,
    ) -> Result<Self, RuntimeError> {
        Self::hub_with_credentials(
            endpoints_cfg,
            &EpiCradleCredentials::default(),
            default_model_spec,
        )
    }

    /// Constructs a unified multi-provider hub with both endpoint config and locally stored API credentials.
    pub fn hub_with_credentials(
        endpoints_cfg: &ProviderEndpointsConfig,
        credentials: &EpiCradleCredentials,
        default_model_spec: impl Into<String>,
    ) -> Result<Self, RuntimeError> {
        let model_str = default_model_spec.into();
        let (parsed_ep, _) = parse_configured_spec(&model_str, "", endpoints_cfg);
        let default_ep = if parsed_ep.is_empty() {
            "lmstudio".to_owned()
        } else {
            parsed_ep
        };
        let hub_state = build_hub_state(endpoints_cfg, credentials, &default_ep)?;
        Ok(Self {
            provider_name: "connectllm-hub",
            model: model_str,
            state: Arc::new(RwLock::new(hub_state)),
        })
    }

    /// Load only selected accounts now. Other cloud accounts are resolved on explicit
    /// discovery or first use, never by background catalog enumeration.
    pub fn hub_with_stored_credentials(
        endpoints: &ProviderEndpointsConfig,
        model: String,
        path: PathBuf,
        selected: &[String],
    ) -> Result<Self, RuntimeError> {
        let hub = Self::hub(endpoints, model)?;
        hub.defer_keys(move |id| {
            EpiCradleCredentials::load_provider(&path, id).unwrap_or_default()
        });
        hub.load_selected(selected)?;
        Ok(hub)
    }

    fn defer_keys(&self, reader: impl Fn(&str) -> Option<String> + Send + 'static) {
        let mut state = write(&self.state);
        let pending = state
            .providers
            .iter()
            .filter(|p| p.requires_api_key && p.credential_source.as_deref() != Some("env"))
            .map(|p| key_account(&p.id).to_owned())
            .collect();
        state.deferred = Some(DeferredKeys {
            reader: Arc::new(std::sync::Mutex::new(Box::new(reader))),
            pending,
        });
    }

    fn load_selected(&self, selected: &[String]) -> Result<(), RuntimeError> {
        let Some(reader) = read(&self.state)
            .deferred
            .as_ref()
            .map(|d| d.reader.clone())
        else {
            return Ok(());
        };
        // Serialize prompts across clones, but never hold the hub lock during OS I/O.
        let lookup = lock(&reader);
        let Some(mut deferred) = read(&self.state).deferred.clone() else {
            return Ok(());
        };
        let mut found = Vec::new();
        for endpoint in selected {
            let id = key_account(endpoint);
            if deferred.pending.remove(id)
                && let Some(key) = lookup(id)
            {
                found.push((id, key));
            }
        }
        let mut state = write(&self.state);
        // A full replacement or an interactive key supplied while a dialog was
        // open wins over its result. Never put a resolved account back in pending.
        let Some(current) = &state.deferred else {
            return Ok(());
        };
        found.retain(|(id, _)| current.pending.contains(*id));
        deferred.pending.retain(|id| current.pending.contains(id));
        if !found.is_empty() {
            let mut creds = state.credentials.clone();
            for (id, key) in found {
                creds.set(id, Some(key));
            }
            *state = build_hub_state(&state.endpoints, &creds, &state.default_endpoint)?;
        }
        state.deferred = Some(deferred);
        Ok(())
    }

    /// Supply an interactive startup key without discarding other deferred providers.
    pub fn set_session_key(&self, id: &str, key: String) -> Result<(), RuntimeError> {
        let mut state = write(&self.state);
        let mut creds = state.credentials.clone();
        creds.set(key_account(id), Some(key));
        let mut next = build_hub_state(&state.endpoints, &creds, &state.default_endpoint)?;
        next.deferred = state.deferred.take();
        if let Some(d) = &mut next.deferred {
            d.pending.remove(key_account(id));
        }
        *state = next;
        Ok(())
    }

    async fn ensure_provider(&self, endpoint: String) -> Result<(), RuntimeError> {
        if read(&self.state)
            .deferred
            .as_ref()
            .is_some_and(|d| d.pending.contains(key_account(&endpoint)))
        {
            let hub = self.clone();
            tokio::task::spawn_blocking(move || hub.load_selected(&[endpoint]))
                .await
                .map_err(|_| RuntimeError::Provider("Provider lookup interrupted".into()))??;
        }
        Ok(())
    }

    /// Wraps an arbitrary configured [`Client`] with pinned endpoint routing.
    /// Prebuilt clients keep their own accounting. Use [`Self::from_builder`] for session receipts.
    pub fn from_client(
        provider_name: &'static str,
        endpoint_id: impl Into<String>,
        model: impl Into<String>,
        client: Client,
    ) -> Self {
        let model_str = model.into();
        let endpoint = endpoint_id.into();
        let is_local = client.endpoints().get(&endpoint).is_some_and(|e| e.local);
        let providers = client
            .endpoints()
            .values()
            .map(|e| ProviderInfo {
                id: e.id.clone(),
                label: e.id.clone(),
                local: e.local,
                configured: true,
                detail: if is_local || e.local {
                    "local endpoint".into()
                } else {
                    "remote endpoint".into()
                },
                requires_api_key: false,
                credential_source: Some(
                    if is_local || e.local {
                        "local"
                    } else {
                        "remote"
                    }
                    .into(),
                ),
                env_var: None,
            })
            .collect();
        let state = HubState {
            deferred: None,
            accounting: None,
            client,
            providers,
            endpoints: ProviderEndpointsConfig::default(),
            credentials: EpiCradleCredentials::default(),
            default_endpoint: endpoint,
            smart_strategy: None,
        };
        Self {
            provider_name,
            model: model_str,
            state: Arc::new(RwLock::new(state)),
        }
    }

    /// Wraps an arbitrary configured [`Client`] with explicit smart routing (e.g. `route:local-first`).
    /// For durable session receipts, use the smart builder constructor.
    pub fn from_client_smart(
        provider_name: &'static str,
        model_or_route: impl Into<String>,
        strategy: SmartStrategy,
        client: Client,
    ) -> Self {
        let state = HubState {
            deferred: None,
            accounting: None,
            client,
            providers: Vec::new(),
            endpoints: ProviderEndpointsConfig::default(),
            credentials: EpiCradleCredentials::default(),
            default_endpoint: String::new(),
            smart_strategy: Some(strategy),
        };
        Self {
            provider_name,
            model: model_or_route.into(),
            state: Arc::new(RwLock::new(state)),
        }
    }

    /// Configure smart routing with the same session accounting used by the hub.
    pub fn from_builder_smart(
        provider_name: &'static str,
        model_or_route: impl Into<String>,
        strategy: SmartStrategy,
        builder: connectllm::engine::ClientBuilder,
    ) -> Result<Self, RuntimeError> {
        let (client, router) = AttemptRouter::build(builder)?;
        let provider = Self::from_client_smart(provider_name, model_or_route, strategy, client);
        write(&provider.state).accounting = Some(router);
        Ok(provider)
    }

    /// Returns a cloned handle to the underlying [`Client`] (catalog, EWMA router, registered endpoints).
    #[must_use]
    pub fn client(&self) -> Client {
        read(&self.state).client.clone()
    }

    /// Installs epiCradle's durable admission and receipt handler on a custom SDK builder.
    pub fn from_builder(
        provider_name: &'static str,
        endpoint: impl Into<String>,
        model: impl Into<String>,
        builder: connectllm::engine::ClientBuilder,
    ) -> Result<Self, RuntimeError> {
        let (client, router) = AttemptRouter::build(builder)?;
        let provider = Self::from_client(provider_name, endpoint, model, client);
        write(&provider.state).accounting = Some(router);
        Ok(provider)
    }

    fn base_builder() -> connectllm::engine::ClientBuilder {
        Client::builder()
            .with_interceptor(Arc::new(CancellationInterceptor))
            .with_interceptor(Arc::new(RetryInterceptor::new(RetryPolicy::default())))
    }

    /// Connects to Anthropic Messages (`/v1/messages`, with optional custom `base_url`).
    pub fn anthropic(
        api_key: impl Into<SecretString>,
        base_url: Option<&str>,
        model: impl Into<String>,
    ) -> Result<Self, RuntimeError> {
        let builder = Self::base_builder();
        let builder = match base_url.map(str::trim).filter(|s| !s.is_empty()) {
            Some(url) => builder.with_provider("anthropic", Provider::ANTHROPIC.at(url), api_key),
            None => builder.with_provider("anthropic", Provider::ANTHROPIC, api_key),
        }
        .map_err(|e| RuntimeError::Provider(e.to_string()))?;
        Self::from_builder("anthropic", "anthropic", model, builder)
    }

    /// Connects to `OpenAI` Chat Completions (or any compatible endpoint via `base_url`).
    pub fn openai_chat(
        api_key: impl Into<SecretString>,
        base_url: Option<&str>,
        model: impl Into<String>,
    ) -> Result<Self, RuntimeError> {
        let target = base_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("https://api.openai.com/v1");
        let builder = register_openai_endpoint(
            Self::base_builder(),
            "openai-chat",
            epicradle_types::ProviderProtocol::Chat,
            target,
            Some(api_key.into()),
        )?;
        Self::from_builder("openai-chat", "openai-chat", model, builder)
    }

    /// Connects to `OpenAI` Responses (`/v1/responses`, with optional custom `base_url`).
    pub fn openai_responses(
        api_key: impl Into<SecretString>,
        base_url: Option<&str>,
        model: impl Into<String>,
    ) -> Result<Self, RuntimeError> {
        let target = base_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("https://api.openai.com/v1");
        let builder = register_openai_endpoint(
            Self::base_builder(),
            "openai",
            epicradle_types::ProviderProtocol::Responses,
            target,
            Some(api_key.into()),
        )?;
        Self::from_builder("openai", "openai", model, builder)
    }

    /// Connects to Google Gemini (`/v1beta/models/...`, with optional custom `base_url`).
    pub fn gemini(
        api_key: impl Into<SecretString>,
        base_url: Option<&str>,
        model: impl Into<String>,
    ) -> Result<Self, RuntimeError> {
        let builder = Self::base_builder();
        let builder = match base_url.map(str::trim).filter(|s| !s.is_empty()) {
            Some(url) => builder.with_provider("gemini", Provider::GEMINI.at(url), api_key),
            None => builder.with_provider("gemini", Provider::GEMINI, api_key),
        }
        .map_err(|e| RuntimeError::Provider(e.to_string()))?;
        Self::from_builder("gemini", "gemini", model, builder)
    }

    /// Connects to a local Ollama runtime (defaults to `http://127.0.0.1:11434`).
    pub fn ollama(base_url: Option<&str>, model: impl Into<String>) -> Result<Self, RuntimeError> {
        let url = base_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("http://127.0.0.1:11434");
        let builder = Self::base_builder()
            .with_ollama_trusted("ollama", url, local_host_policy(url))
            .map_err(|e| RuntimeError::Provider(e.to_string()))?;
        Self::from_builder("ollama", "ollama", model, builder)
    }

    /// Connects to a local LM Studio runtime (defaults to `http://127.0.0.1:1234`).
    pub fn lmstudio(
        base_url: Option<&str>,
        model: impl Into<String>,
    ) -> Result<Self, RuntimeError> {
        let raw = base_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("http://127.0.0.1:1234")
            .trim_end_matches('/');
        let (native_base, policy) = studio_endpoint(raw)?;
        let builder = Self::base_builder()
            .with_lmstudio_trusted("lmstudio", native_base, policy)
            .and_then(|builder| builder.set_endpoint_billing("lmstudio", Some(false)))
            .map_err(|e| RuntimeError::Provider(e.to_string()))?;
        Self::from_builder("lmstudio", "lmstudio", model, builder)
    }

    /// Connects to a local `llama.cpp` server (defaults to `http://127.0.0.1:8080`).
    pub fn llamacpp(
        base_url: Option<&str>,
        model: impl Into<String>,
    ) -> Result<Self, RuntimeError> {
        let url = base_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("http://127.0.0.1:8080");
        let builder = Self::base_builder()
            .with_llamacpp_trusted("llamacpp", url, local_host_policy(url))
            .map_err(|e| RuntimeError::Provider(e.to_string()))?;
        Self::from_builder("llamacpp", "llamacpp", model, builder)
    }

    /// Connects to Groq via `connectllm`'s preset.
    pub fn groq(
        api_key: impl Into<SecretString>,
        model: impl Into<String>,
    ) -> Result<Self, RuntimeError> {
        let builder = Self::base_builder()
            .with_provider("groq", Provider::GROQ, api_key)
            .map_err(|e| RuntimeError::Provider(e.to_string()))?;
        Self::from_builder("groq", "groq", model, builder)
    }

    /// Connects to `DeepSeek` via `connectllm`'s preset.
    pub fn deepseek(
        api_key: impl Into<SecretString>,
        model: impl Into<String>,
    ) -> Result<Self, RuntimeError> {
        let builder = Self::base_builder()
            .with_provider("deepseek", Provider::DEEPSEEK, api_key)
            .map_err(|e| RuntimeError::Provider(e.to_string()))?;
        Self::from_builder("deepseek", "deepseek", model, builder)
    }

    /// Connects to Together AI via `connectllm`'s preset.
    pub fn together(
        api_key: impl Into<SecretString>,
        model: impl Into<String>,
    ) -> Result<Self, RuntimeError> {
        let builder = Self::base_builder()
            .with_provider("together", Provider::TOGETHER, api_key)
            .map_err(|e| RuntimeError::Provider(e.to_string()))?;
        Self::from_builder("together", "together", model, builder)
    }

    /// Connects to Fireworks AI via `connectllm`'s preset.
    pub fn fireworks(
        api_key: impl Into<SecretString>,
        model: impl Into<String>,
    ) -> Result<Self, RuntimeError> {
        let builder = Self::base_builder()
            .with_provider("fireworks", Provider::FIREWORKS, api_key)
            .map_err(|e| RuntimeError::Provider(e.to_string()))?;
        Self::from_builder("fireworks", "fireworks", model, builder)
    }

    /// Connects to `xAI` via `connectllm`'s preset.
    pub fn xai(
        api_key: impl Into<SecretString>,
        model: impl Into<String>,
    ) -> Result<Self, RuntimeError> {
        let builder = Self::base_builder()
            .with_provider("xai", Provider::XAI, api_key)
            .map_err(|e| RuntimeError::Provider(e.to_string()))?;
        Self::from_builder("xai", "xai", model, builder)
    }

    fn resolve_routing(
        &self,
        chat_req: &mut ChatRequest,
    ) -> Result<(Client, RoutingPolicy, Option<AttemptRouter>), RuntimeError> {
        let guard = read(&self.state);
        let client = guard.client.clone();

        let file_search = chat_req
            .builtin_tools
            .iter()
            .any(|tool| matches!(tool, connectllm::core::BuiltinTool::FileSearch { .. }));
        let x_search = chat_req.builtin_tools.iter().any(|tool| {
            matches!(tool,
            connectllm::core::BuiltinTool::Provider { spec, .. } if spec["type"] == "x_search")
        });
        if let Some(strategy) = guard.smart_strategy {
            if x_search {
                return Err(RuntimeError::InvalidInput(
                    "x_search requires a pinned xai model".into(),
                ));
            }
            if file_search {
                return Err(RuntimeError::InvalidInput(
                    "file_search requires a pinned openai or xai model".into(),
                ));
            }
            return Ok((
                client,
                RoutingPolicy::Smart {
                    strategy,
                    require_zdr: false,
                    require_local: false,
                    fallback_chain: Vec::new(),
                },
                guard.accounting.clone(),
            ));
        }

        let requested = if chat_req.model.trim().is_empty() {
            self.model.as_str()
        } else {
            chat_req.model.as_str()
        };
        if requested.trim().is_empty() {
            return Err(RuntimeError::Provider(
                "no model selected — choose a provider and model in Settings or the chat toolbar (or pass --model <provider>/<model>)".into(),
            ));
        }
        let (endpoint, wire_model) =
            parse_configured_spec(requested, &guard.default_endpoint, &guard.endpoints);
        if wire_model.trim().is_empty() {
            return Err(RuntimeError::Provider(format!(
                "missing model id for provider `{endpoint}`"
            )));
        }

        if !client.endpoints().contains_key(&endpoint) {
            return Err(RuntimeError::Provider(format!(
                "provider `{endpoint}` is not configured for model `{wire_model}` (check credentials or ~/.epicradle/config.json)"
            )));
        }

        if x_search && endpoint != "xai" {
            return Err(RuntimeError::InvalidInput(
                "x_search requires a pinned xai model".into(),
            ));
        }
        let route = match guard.endpoints.custom.get(&endpoint).map(|p| p.protocol) {
            Some(epicradle_types::ProviderProtocol::Responses) => "openai",
            Some(epicradle_types::ProviderProtocol::Chat) => "openai-chat",
            None => endpoint.as_str(),
        };
        if file_search && !matches!(route, "openai" | "xai") {
            return Err(RuntimeError::InvalidInput(
                "file_search requires openai or xai".into(),
            ));
        }
        if matches!(route, "openai" | "openai-chat") {
            apply_openai_settings(chat_req, route)?;
        } else if endpoint == "xai" {
            apply_xai_settings(chat_req, &wire_model)?;
        }
        chat_req.model.clone_from(&wire_model);
        Ok((
            client,
            RoutingPolicy::Pinned {
                endpoint,
                model: wire_model,
            },
            guard.accounting.clone(),
        ))
    }
}

/// Copies a `ConnectLLM` opaque token into epiCradle's message model without touching its value.
fn provider_token(token: &OpaqueToken) -> epicradle_types::ProviderToken {
    epicradle_types::ProviderToken {
        protocol: token.protocol.clone(),
        value: token.value.clone(),
        item_id: token.item_id.clone(),
    }
}

/// Provider-run tool calls (`server_tool_use`, `mcp_tool_use`) and their results, as Anthropic
/// stores them in an assistant turn. A turn that was cancelled or failed between the two keeps
/// one without the other, and the API rejects the whole request for it.
fn provider_tool_link(item: &Value) -> Option<(bool, &str)> {
    let kind = item.get("type").and_then(Value::as_str)?;
    match kind {
        "server_tool_use" | "mcp_tool_use" => Some((true, item.get("id")?.as_str()?)),
        _ if kind.ends_with("_tool_result") => Some((false, item.get("tool_use_id")?.as_str()?)),
        _ => None,
    }
}

/// The `(message, block)` positions of provider-run tool calls without a result in the same
/// assistant turn, and of results without a call. The last message is left alone when it is an
/// assistant turn: a `pause_turn` continuation is sent back as it came.
fn unpaired_provider_tool_blocks(messages: &[Message]) -> HashSet<(usize, usize)> {
    fn link(block: &ContentBlock) -> Option<(bool, &str)> {
        match block {
            ContentBlock::ProviderBlock { provider, item } if provider == "anthropic" => {
                provider_tool_link(item)
            }
            _ => None,
        }
    }
    let mut skip = HashSet::new();
    let mut start = 0;
    while start < messages.len() {
        if messages[start].role != Role::Assistant {
            start += 1;
            continue;
        }
        // Consecutive assistant messages reach the API as one turn.
        let end = messages[start..]
            .iter()
            .position(|m| m.role != Role::Assistant)
            .map_or(messages.len(), |n| start + n);
        if end < messages.len() {
            let blocks = || {
                messages[start..end].iter().enumerate().flat_map(|(mi, m)| {
                    m.content
                        .iter()
                        .enumerate()
                        .map(move |(bi, b)| (start + mi, bi, b))
                })
            };
            let calls: HashSet<&str> = blocks()
                .filter_map(|(_, _, b)| link(b).filter(|(c, _)| *c).map(|(_, id)| id))
                .collect();
            let results: HashSet<&str> = blocks()
                .filter_map(|(_, _, b)| link(b).filter(|(c, _)| !*c).map(|(_, id)| id))
                .collect();
            for (mi, bi, b) in blocks() {
                if let Some((is_call, id)) = link(b)
                    && !(if is_call { &results } else { &calls }).contains(id)
                {
                    skip.insert((mi, bi));
                }
            }
        }
        start = end;
    }
    skip
}

/// Converts a epiCradle [`ProviderRequest`] into a lossless `connectllm` [`ChatRequest`].
#[must_use]
pub fn build_connectllm_chat_request(req: &ProviderRequest) -> ChatRequest {
    let skipped_provider_blocks = unpaired_provider_tool_blocks(&req.messages);
    let mut paired_calls: HashSet<ToolCallId> = HashSet::new();
    let mut wire_meta: HashMap<ToolCallId, (String, String)> = HashMap::new();

    for msg in &req.messages {
        for block in &msg.content {
            match block {
                ContentBlock::ToolUse { call } => {
                    wire_meta.insert(call.id, (call.wire_id(), call.name.clone()));
                }
                ContentBlock::ToolResult { call_id, .. } => {
                    paired_calls.insert(*call_id);
                }
                _ => {}
            }
        }
    }

    let mut out_msgs: Vec<ConnectMessage> = Vec::with_capacity(req.messages.len() + 1);
    if !req.cached_system_prefix.trim().is_empty() {
        out_msgs.push(ConnectMessage::new(
            ConnectRole::System,
            vec![ConnectBlock::text_cached(
                req.cached_system_prefix.clone(),
                CacheControl::ephemeral_1h(),
            )],
        ));
    }

    for (message_index, msg) in req.messages.iter().enumerate() {
        let mut blocks: Vec<ConnectBlock> = Vec::new();
        let mut single_tool_name: Option<String> = None;

        for (block_index, block) in msg.content.iter().enumerate() {
            if skipped_provider_blocks.contains(&(message_index, block_index)) {
                continue;
            }
            match block {
                ContentBlock::Text {
                    text,
                    citations,
                    extra,
                    provider_item,
                } => {
                    if !text.is_empty() {
                        blocks.push(ConnectBlock::Text {
                            text: text.clone(),
                            cache_control: None,
                            citations: citations
                                .iter()
                                .filter_map(|c| serde_json::from_value(c.clone()).ok())
                                .collect(),
                            extra: extra.clone(),
                            provider_item: provider_item.clone(),
                        });
                    }
                }
                ContentBlock::Thinking { text } => {
                    if !text.is_empty() {
                        blocks.push(ConnectBlock::Reasoning(ReasoningBlock::text(text.clone())));
                    }
                }
                ContentBlock::SignedThinking {
                    text,
                    signature,
                    redacted,
                    summary,
                } => {
                    let mut reasoning = ReasoningBlock::default();
                    if !text.is_empty() {
                        reasoning.text = Some(text.clone());
                    }
                    reasoning.summary.clone_from(summary);
                    let mut token = OpaqueToken::new(&signature.protocol, &signature.value);
                    if let Some(item_id) = &signature.item_id {
                        token = token.with_item_id(item_id);
                    }
                    reasoning.signature = Some(token);
                    reasoning.redacted = *redacted;
                    blocks.push(ConnectBlock::Reasoning(reasoning));
                }
                ContentBlock::Compaction { token } => {
                    let mut wire = OpaqueToken::new(&token.protocol, &token.value);
                    if let Some(item_id) = &token.item_id {
                        wire = wire.with_item_id(item_id);
                    }
                    blocks.push(ConnectBlock::Compaction { token: wire });
                }
                ContentBlock::ProviderBlock { provider, item } => {
                    blocks.push(ConnectBlock::opaque(provider, item.clone()));
                }
                ContentBlock::ToolUse { call } => {
                    if paired_calls.contains(&call.id) {
                        blocks.push(ConnectBlock::ToolUse {
                            id: call.wire_id(),
                            name: call.name.clone(),
                            input: call.arguments.clone(),
                            provider_item_id: call.thought_signature.clone(),
                            extra: call.extra.clone(),
                        });
                    }
                }
                ContentBlock::ToolResult { call_id, output } => {
                    let (wire_id, tool_name) = wire_meta
                        .get(call_id)
                        .cloned()
                        .unwrap_or_else(|| (call_id.to_string(), "tool".to_owned()));
                    if msg.content.len() == 1 {
                        single_tool_name = Some(tool_name);
                    }
                    let mut result_items = vec![ToolResultContent::Text {
                        text: output.content.clone(),
                    }];
                    for img in &output.images {
                        if let Some(bytes) = req.image_blobs.get(&img.blob_hash) {
                            result_items.push(ToolResultContent::Media {
                                kind: MediaKind::Image,
                                source: MediaSource::Bytes {
                                    mime_type: img.mime_type.clone(),
                                    data: bytes.clone().into(),
                                },
                                extra: serde_json::Map::default(),
                            });
                        }
                    }
                    blocks.push(ConnectBlock::ToolResult {
                        tool_use_id: wire_id,
                        is_error: output.is_error,
                        content: result_items,
                        cache_control: None,
                        extra: serde_json::Map::default(),
                    });
                }
                ContentBlock::ImageRef {
                    blob_hash,
                    mime_type,
                    alt,
                } => {
                    if let Some(bytes) = req.image_blobs.get(blob_hash) {
                        blocks.push(ConnectBlock::Media {
                            kind: MediaKind::Image,
                            source: MediaSource::Bytes {
                                mime_type: mime_type.clone(),
                                data: bytes.clone().into(),
                            },
                            detail: None,
                            cache_control: None,
                            extra: serde_json::Map::default(),
                        });
                    } else {
                        blocks.push(ConnectBlock::text(format!(
                            "[Missing image blob {blob_hash}: {alt}]"
                        )));
                    }
                }
            }
        }

        if blocks.is_empty() {
            continue;
        }
        // A stream that died after some thinking and before its signature leaves unsigned
        // thinking and nothing else. Providers that need a signature drop it, and the rest would
        // get an assistant message with no answer in it, so the message is not sent.
        if msg.role == Role::Assistant
            && blocks
                .iter()
                .all(|b| matches!(b, ConnectBlock::Reasoning(r) if r.signature.is_none()))
        {
            continue;
        }
        let role = match msg.role {
            Role::System => ConnectRole::System,
            Role::User => ConnectRole::User,
            Role::Assistant => ConnectRole::Assistant,
            Role::Tool => ConnectRole::Tool,
        };
        let mut out_msg = ConnectMessage::new(role, blocks);
        if msg.role == Role::System {
            // A system message in the history is an instruction from the operator that stays
            // where it was sent. It is not part of `system`.
            out_msg = out_msg.with_clear_at(ClearAt::Never);
        }
        if let Some(name) = single_tool_name {
            out_msg = out_msg.with_name(name);
        }
        out_msgs.push(out_msg);
    }

    mark_conversation_breakpoints(&mut out_msgs);

    let total_tools = req.tools.len();
    let tools: Vec<ConnectToolDef> = req
        .tools
        .iter()
        .enumerate()
        .map(|(idx, t)| {
            let mut tool = ConnectToolDef::new(t.name.clone(), t.input_schema.clone())
                .with_description(t.description.clone());
            tool.cache_control = (idx + 1 == total_tools).then(CacheControl::ephemeral_1h);
            tool
        })
        .collect();

    let mut chat_req =
        ChatRequest::new(req.model.clone(), out_msgs).with_max_output_tokens(req.max_tokens);
    if !tools.is_empty() {
        chat_req = chat_req.with_tools(tools);
    }
    if let Some(key) = &req.cache_affinity_key {
        chat_req = chat_req.with_cache_affinity(key.clone());
    }
    if let Some(schema) = &req.response_schema {
        chat_req.response_format = Some(ResponseFormat::JsonSchema {
            name: "epicradle_output".to_owned(),
            description: None,
            schema: schema.clone(),
            strict: true,
        });
    }
    chat_req
}

/// Puts cache breakpoints on the conversation so each step of an agent loop reads the history
/// before it from the cache instead of paying for it again.
///
/// The request is append-only (see `kernel::append_only`), so everything up to the end of the
/// last request is still a prefix of this one. Two breakpoints are placed: the end of the last
/// message, which the next request will read back, and the end of the last message before the
/// latest assistant turn, which is where the previous request ended. The second keeps the hit
/// when a step adds more content blocks than the provider's lookback window covers (parallel
/// tool results). With the system prompt and the tool list that makes four, the most Anthropic
/// accepts. The conversation uses the 5-minute lifetime; each hit renews it. The system prompt
/// and tools use the 1-hour one, which must come first, and that also keeps them across a
/// pause or into the next session.
fn mark_conversation_breakpoints(messages: &mut [ConnectMessage]) {
    // Any message but the model's own can end a cached prefix: an operator instruction that
    // stays where it was sent (a system message in the middle) is part of the conversation too.
    // The system prompt already has its own, longer-lived breakpoint; do not replace it.
    let marked = |m: &ConnectMessage| {
        matches!(
            m.content.last(),
            Some(ConnectBlock::Text {
                cache_control: Some(_),
                ..
            })
        )
    };
    let carries = |m: &ConnectMessage| m.role != ConnectRole::Assistant && !marked(m);
    let Some(tail) = messages.iter().rposition(carries) else {
        return;
    };
    let last_assistant = messages
        .iter()
        .rposition(|m| m.role == ConnectRole::Assistant);
    let previous = last_assistant
        .and_then(|a| messages[..a].iter().rposition(carries))
        .filter(|prev| *prev != tail);
    for index in previous.into_iter().chain([tail]) {
        let message = messages[index].clone();
        messages[index] = message.with_cache_control(CacheControl::ephemeral_5m());
    }
}

/// Converts `connectllm` Total-Input-Semantics [`ConnectUsage`] into epiCradle's uncached-input [`UsageMetrics`].
#[must_use]
pub fn connectllm_usage_to_epicradle(u: &ConnectUsage) -> UsageMetrics {
    let cache_read_tokens = u.cached_input_tokens.unwrap_or(0);
    let cache_write_tokens = u.cache_write_tokens.unwrap_or_else(|| {
        u.cache_write_5m_tokens
            .unwrap_or(0)
            .saturating_add(u.cache_write_1h_tokens.unwrap_or(0))
    });
    let input_tokens = u
        .input_tokens
        .saturating_sub(cache_read_tokens)
        .saturating_sub(cache_write_tokens);
    let output_tokens = u.output_tokens;
    UsageMetrics {
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
    }
}

fn sdk_error(context: &ProviderCallContext, err: &connectllm::core::LlmError) -> RuntimeError {
    if let Some(usage) = err.provenance().and_then(|p| p.usage.as_ref()) {
        observe_usage(context, usage, None);
    }
    if let connectllm::core::LlmError::ThinkingBindingMismatch { message, path, .. } = err {
        return RuntimeError::ThinkingBindingMismatch {
            path: path.clone(),
            message: message.clone(),
        };
    }
    if let connectllm::core::LlmError::ContextOverflow {
        requested,
        limit,
        message,
        ..
    } = err
    {
        return RuntimeError::ContextOverflow {
            requested: *requested,
            limit: *limit,
            message: message.clone(),
        };
    }
    plain_provider_error(err).map_or_else(
        || RuntimeError::Provider(err.to_string()),
        RuntimeError::ProviderCall,
    )
}

/// What a failed model call means for the person and what to try next, followed by the
/// provider's own words. `None` for an error with no better wording than its own.
///
/// Every client shows this text as it is, so the wording lives here and nowhere else.
fn plain_provider_error(err: &connectllm::core::LlmError) -> Option<String> {
    use connectllm::core::{LlmError as E, LocalResourceKind as Kind};
    let provenance = err.provenance();
    let at = provenance
        .and_then(|p| p.endpoint.as_deref())
        .map_or_else(String::new, |endpoint| format!(" `{endpoint}`"));
    let status = provenance.and_then(|p| p.http_status);
    let (advice, said) = match err {
        E::RateLimited {
            message,
            retry_after,
            ..
        } => {
            let wait = retry_after.map_or_else(
                || "Wait a moment".to_owned(),
                |d| format!("Wait about {} seconds", d.as_secs().max(1)),
            );
            (
                format!(
                    "The provider{at} is limiting how often requests are sent. {wait}, then try again, or choose another model."
                ),
                message,
            )
        }
        E::QuotaExceeded { message, .. } if err.is_budget_refusal() => (
            "This call was stopped before it was sent: it would go over the spending limit set for this run (`--budget-usd`, or the budget in the settings). The provider's account was not asked. Raise the limit, or choose a cheaper model.".to_owned(),
            message,
        ),
        E::QuotaExceeded { message, .. } => (
            format!(
                "The account at the provider{at} is out of quota, or a spending cap was reached. Check the plan and billing there, or choose another model."
            ),
            message,
        ),
        E::ContentFiltered { message, .. } => (
            format!(
                "The safety filter of the provider{at} refused this request. Rephrase it, or choose another model."
            ),
            message,
        ),
        E::AuthExpired { message, .. } => (
            format!(
                "The provider{at} did not accept the credentials. Check the API key for this provider, or sign in to it again, then try again."
            ),
            message,
        ),
        E::Transient { message, .. } => (
            match status {
                Some(code) => format!(
                    "The provider{at} had a problem on its side (HTTP {code}). This usually passes: try again in a moment, or choose another model."
                ),
                None => format!(
                    "epiCradle could not reach the model server{at}, or the connection was cut off. Check that it is running and that its address in the settings is right, then try again."
                ),
            },
            message,
        ),
        // A local server that could not load the model is not refusing the request: the same
        // request works once the model loads there.
        E::InvalidRequest { message, .. }
            if message.to_ascii_lowercase().contains("failed to load model") =>
        {
            (
                format!(
                    "The local model server{at} could not load the model. Try loading it in the server's own app, free memory if other models are loaded, or choose another model, then try again."
                ),
                message,
            )
        }
        E::InvalidRequest { message, .. } => match status {
            Some(code) => (
                format!(
                    "The provider{at} rejected the request (HTTP {code}). Sending it again unchanged will fail the same way: change the request, or choose another model."
                ),
                message,
            ),
            None => {
                return Some(full_stop(format!(
                    "The model call could not be made: {}",
                    message.trim()
                )));
            }
        },
        E::UnsupportedCapability {
            capability,
            endpoint,
            model,
        } => {
            return Some(format!(
                "The model `{model}` at `{endpoint}` does not support `{capability}`. Choose another model."
            ));
        }
        E::LocalResourceExhausted { kind, message, .. } => (
            match kind {
                Kind::VramOom => format!(
                    "The local model server{at} ran out of memory for this model. Load a smaller model, shorten the chat or free memory, then try again."
                ),
                Kind::QueueFull => format!(
                    "The local model server{at} is busy and its queue is full. Wait for its other requests to finish, then try again."
                ),
                Kind::ModelNotLoaded => format!(
                    "The model is not loaded on the local model server{at}. Load it there, then try again."
                ),
                _ => format!(
                    "The local model server{at} ran out of a resource it needs. Free some, or choose a smaller model, then try again."
                ),
            },
            message,
        ),
        _ => return None,
    };
    let said = said.trim();
    Some(if said.is_empty() {
        advice
    } else {
        full_stop(format!("{advice} Provider said: {said}"))
    })
}

/// Ends `text` with a full stop unless it already ends a sentence, so a caller can add one.
fn full_stop(mut text: String) -> String {
    if !text.ends_with(['.', '!', '?']) {
        text.push('.');
    }
    text
}

/// Says so, loudly, when the provider dropped or let through a thinking block that failed its
/// prefix check. Each one means an earlier part of the request changed after it was sent.
fn log_input_transformations(entries: &[connectllm::core::InputTransformation]) {
    if entries.is_empty() {
        return;
    }
    let paths: Vec<&str> = entries
        .iter()
        .map(|e| e.path().unwrap_or("(no path)"))
        .collect();
    let prefix_mismatches = entries.iter().filter(|e| e.is_prefix_mismatch()).count();
    tracing::warn!(
        count = entries.len(),
        prefix_mismatches,
        ?paths,
        "the provider changed thinking blocks of the request"
    );
}

fn observe_usage(
    context: &ProviderCallContext,
    usage: &ConnectUsage,
    meta: Option<&connectllm::core::ResponseMeta>,
) -> Option<UsageMetrics> {
    if usage.missing() && !usage.estimated {
        return None;
    }
    let metrics = connectllm_usage_to_epicradle(usage);
    let details = epicradle_types::events::ProviderUsage {
        input_reported: usage.reported && !usage.missing_input,
        output_reported: usage.reported && !usage.missing_output,
        estimated: usage.estimated,
        reasoning_tokens: usage.reasoning_tokens,
        cache_write_5m_tokens: usage.cache_write_5m_tokens,
        cache_write_1h_tokens: usage.cache_write_1h_tokens,
        cost_microdollars: usage.cost_microdollars,
        resolved_model: meta.map(|m| m.resolved_model.clone()),
        resolved_endpoint: meta.map(|m| m.resolved_endpoint.clone()),
        attempt_count: meta.map(|m| m.attempt_count),
        request_id: meta.and_then(|m| m.provider_request_id.clone()),
        served_by_fallback: meta.is_some_and(|m| m.served_by_fallback),
        stop_details: meta.and_then(|m| m.stop_details.clone()),
        warnings: meta.map_or_default(|m| m.warnings.clone()),
        server_tool_calls: usage.server_tool_calls.clone(),
        service_tier: usage.service_tier.clone(),
        rate_limit: meta.and_then(tightest_rate_limit),
    };
    *lock(&context.observed) = Some((metrics, details));
    Some(metrics)
}

/// The rate limit closest to running out in a response, when the provider reported any.
fn tightest_rate_limit(
    meta: &connectllm::core::ResponseMeta,
) -> Option<epicradle_types::events::ProviderRateLimit> {
    let (bucket, window) = meta.rate_limits.as_ref()?.tightest()?;
    Some(epicradle_types::events::ProviderRateLimit {
        bucket: bucket.to_owned(),
        limit: window.limit,
        remaining: window.remaining,
        resets_in_ms: window.resets_in_ms,
    })
}

/// Applies the session's model settings to a request.
fn apply_model_settings(chat_req: &mut ChatRequest, settings: &epicradle_types::ModelSettings) {
    use epicradle_types::{Effort, ServiceTier, Speed, Verbosity};
    if let Some(effort) = settings.effort {
        let wire = match effort {
            Effort::None => ReasoningEffort::None,
            Effort::Minimal => ReasoningEffort::Minimal,
            Effort::Low => ReasoningEffort::Low,
            Effort::Medium => ReasoningEffort::Medium,
            Effort::High => ReasoningEffort::High,
            Effort::XHigh => ReasoningEffort::XHigh,
            Effort::Max => ReasoningEffort::Max,
        };
        let mut reasoning = connectllm::core::ReasoningConfig::default().with_effort(wire);
        if effort != Effort::None {
            // Thinking you pay for is thinking you can read.
            reasoning = reasoning.with_include_thoughts(true);
        }
        chat_req.reasoning = Some(reasoning);
    }
    if settings.speed == Some(Speed::Fast) {
        chat_req.speed = Some("fast".into());
    }
    if let Some(tier) = settings.service_tier {
        chat_req.service_tier = Some(
            match tier {
                ServiceTier::Auto => "auto",
                ServiceTier::Standard => "standard_only",
            }
            .into(),
        );
    }
    if let Some(geo) = &settings.inference_geo {
        chat_req.inference_geo = Some(geo.clone());
    }
    if let Some(verbosity) = settings.verbosity {
        chat_req.verbosity = Some(match verbosity {
            Verbosity::Low => connectllm::core::Verbosity::Low,
            Verbosity::Medium => connectllm::core::Verbosity::Medium,
            Verbosity::High => connectllm::core::Verbosity::High,
        });
    }
    // Provider-run tools: each use is billed by the provider and bounded here.
    if settings.web_search == Some(true) {
        chat_req
            .builtin_tools
            .push(connectllm::core::BuiltinTool::WebSearch {
                max_uses: Some(SERVER_TOOL_USES_PER_CALL),
                allowed_domains: Vec::new(),
                blocked_domains: Vec::new(),
                user_location: None,
            });
    }
    if settings.web_fetch == Some(true) {
        chat_req
            .builtin_tools
            .push(connectllm::core::BuiltinTool::WebFetch {
                max_uses: Some(SERVER_TOOL_USES_PER_CALL),
                allowed_domains: Vec::new(),
                blocked_domains: Vec::new(),
            });
    }
    if settings.code_execution == Some(true) {
        chat_req
            .builtin_tools
            .push(connectllm::core::BuiltinTool::CodeExecution {});
    }
    if let Some(ids) = &settings.file_search
        && !ids.is_empty()
    {
        chat_req
            .builtin_tools
            .push(connectllm::core::BuiltinTool::FileSearch {
                vector_store_ids: ids.clone(),
                max_num_results: None,
            });
    }
    // A provider-run tool and a function tool of the same name make the provider refuse the
    // request ("Tool names must be unique"). epiCradle has its own `web_search` and `web_fetch`;
    // when the person turns the provider's on, the provider's replaces ours for that request.
    let provider_run: Vec<&str> = chat_req
        .builtin_tools
        .iter()
        .map(connectllm::core::BuiltinTool::name)
        .collect();
    if !provider_run.is_empty() {
        chat_req
            .tools
            .retain(|tool| !provider_run.contains(&tool.name.as_str()));
    }
    if settings.x_search == Some(true) {
        chat_req.tools.retain(|tool| tool.name != "x_search");
        chat_req
            .builtin_tools
            .push(connectllm::core::BuiltinTool::Provider {
                provider: "open_responses".into(),
                spec: serde_json::json!({"type":"x_search"}),
            });
    }
    if let Some(fallback) = &settings.refusal_fallback {
        chat_req.refusal_fallbacks = Some(if fallback == "default" {
            connectllm::core::RefusalFallbacks::Default
        } else {
            connectllm::core::RefusalFallbacks::Models(vec![connectllm::core::FallbackModel::new(
                fallback.clone(),
            )])
        });
    }
}

// epiCradle owns the conversation and replays the encrypted items returned by Grok.
fn apply_xai_settings(req: &mut ChatRequest, model: &str) -> Result<(), RuntimeError> {
    use connectllm::core::BuiltinTool;
    req.store = Some(false);
    if req.reasoning.as_ref().and_then(|r| r.effort) == Some(ReasoningEffort::None)
        && !matches!(model, "grok-4.3" | "grok-4.3-latest")
    {
        return Err(RuntimeError::InvalidInput(
            "Only grok-4.3 supports effort=none. Use low or reset effort to default.".into(),
        ));
    }
    if req.inference_geo.is_some() || req.verbosity.is_some() || req.refusal_fallbacks.is_some() {
        return Err(RuntimeError::InvalidInput(
            "xAI does not support inference_geo, verbosity or refusal_fallback. Reset these settings to default.".into(),
        ));
    }
    if req.service_tier.as_deref() == Some("standard_only") {
        return Err(RuntimeError::InvalidInput(
            "xAI has no standard_only tier. Reset service_tier to default.".into(),
        ));
    }
    if req.speed.take().as_deref() == Some("fast") {
        req.service_tier = Some("fast".into());
    }
    for tool in &mut req.builtin_tools {
        match tool {
            BuiltinTool::WebSearch { max_uses, .. } => *max_uses = None,
            BuiltinTool::CodeExecution {} => {}
            BuiltinTool::Provider { provider, spec }
                if provider == "open_responses" && spec["type"] == "x_search" => {}
            BuiltinTool::FileSearch {
                vector_store_ids, ..
            } => {
                epicradle_types::ModelSettings::validate_collections(vector_store_ids)
                    .map_err(RuntimeError::InvalidInput)?;
            }
            _ => {
                return Err(RuntimeError::InvalidInput(format!(
                    "xAI does not support provider-run {}",
                    tool.name()
                )));
            }
        }
    }
    if !req.builtin_tools.is_empty() {
        // xAI limits agentic turns. Each turn can include multiple tool calls.
        req.extra_params
            .insert("max_turns".into(), SERVER_TOOL_USES_PER_CALL.into());
    }
    Ok(())
}

// Apply wire-specific settings only once the model prefix or default endpoint is resolved.
fn apply_openai_settings(req: &mut ChatRequest, endpoint: &str) -> Result<(), RuntimeError> {
    if endpoint == "openai-chat" {
        // Some Chat Completions deployments reject prompt_cache_breakpoint.ttl.
        // Keep explicit boundaries but let the server choose their lifetime.
        for block in req.messages.iter_mut().flat_map(|m| &mut m.content) {
            match block {
                ConnectBlock::Text {
                    cache_control: Some(cache),
                    ..
                }
                | ConnectBlock::Media {
                    cache_control: Some(cache),
                    ..
                }
                | ConnectBlock::ToolResult {
                    cache_control: Some(cache),
                    ..
                } => {
                    cache.ttl = connectllm::core::CacheTtl::Default;
                }
                _ => {}
            }
        }
    }
    let fast = req.speed.take().as_deref() == Some("fast");
    if req.service_tier.as_deref() == Some("standard_only") {
        if fast {
            return Err(RuntimeError::InvalidInput(
                "OpenAI speed=fast conflicts with service_tier=standard_only".into(),
            ));
        }
        req.service_tier = Some("default".into());
    } else if fast {
        req.service_tier = Some("priority".into());
    }
    if req.inference_geo.is_some() {
        return Err(RuntimeError::InvalidInput(
            "OpenAI does not support inference_geo on a request. Configure a regional base URL instead.".into(),
        ));
    }
    if endpoint == "openai" {
        // epiCradle replays its own conversation, including encrypted reasoning.
        req.store = Some(false);
    }
    for tool in &mut req.builtin_tools {
        if endpoint == "openai-chat" {
            return Err(RuntimeError::InvalidInput(
                "Provider-run tools require openai with web_search or code_execution. Disable web_fetch.".into(),
            ));
        }
        match tool {
            connectllm::core::BuiltinTool::WebSearch { max_uses, .. } => *max_uses = None,
            connectllm::core::BuiltinTool::CodeExecution {} => {}
            connectllm::core::BuiltinTool::FileSearch {
                vector_store_ids, ..
            } => {
                epicradle_types::ModelSettings::validate_vector_stores(vector_store_ids)
                    .map_err(RuntimeError::InvalidInput)?;
            }
            _ => {
                return Err(RuntimeError::InvalidInput(format!(
                    "OpenAI Responses does not support provider-run {}",
                    tool.name()
                )));
            }
        }
    }
    if !req.builtin_tools.is_empty() {
        // Responses limits all built-in tool calls together.
        req.extra_params
            .insert("max_tool_calls".into(), SERVER_TOOL_USES_PER_CALL.into());
    }
    Ok(())
}

/// Most searches or fetches the provider may run for one request.
const SERVER_TOOL_USES_PER_CALL: u32 = 5;

/// What to tell the person about how a call ended: a refusal and why, an answer from a
/// fallback model, and anything the provider changed or ignored in the request.
fn end_notices(
    finish_reason: ConnectFinishReason,
    meta: &connectllm::core::ResponseMeta,
) -> Vec<(String, bool)> {
    let mut notices = Vec::new();
    if matches!(
        finish_reason,
        ConnectFinishReason::Refusal | ConnectFinishReason::ContentFilter
    ) {
        let why = meta
            .stop_details
            .as_ref()
            .map(refusal_reason)
            .filter(|why| !why.is_empty());
        let mut message = format!(
            "`{}` declined to answer this request{}.",
            meta.resolved_model,
            why.map_or_else(String::new, |why| format!(": {why}"))
        );
        message.push_str(
            " Rephrase it, choose another model, or let the provider try a fallback with `epicradle config set refusal_fallback default`.",
        );
        notices.push((message, false));
    }
    if meta.served_by_fallback {
        notices.push((
            format!(
                "A fallback model, `{}`, answered because the one you chose declined.",
                meta.resolved_model
            ),
            false,
        ));
    }
    for warning in &meta.warnings {
        notices.push((warning.clone(), true));
    }
    if let Some((bucket, window)) = meta
        .rate_limits
        .as_ref()
        .and_then(connectllm::core::RateLimits::tightest)
        && window.used_fraction().is_some_and(|used| used >= 0.9)
    {
        let left = match (window.remaining, window.limit) {
            (Some(remaining), Some(limit)) => format!("{remaining} of {limit} left"),
            _ => "almost none left".to_owned(),
        };
        let refill = window.resets_in_ms.map_or_else(String::new, |ms| {
            format!(", full again in about {} seconds", ms.div_ceil(1000).max(1))
        });
        notices.push((
            format!(
                "The provider's `{}` rate limit is nearly used up ({left}{refill}). Slow down, or choose another model.",
                bucket.replace('_', " ")
            ),
            true,
        ));
    }
    notices
}

/// The provider's own words for a refusal, from its `stop_details` object.
fn refusal_reason(details: &Value) -> String {
    let field = |name: &str| details.get(name).and_then(Value::as_str);
    match (field("category"), field("explanation")) {
        (Some(category), Some(explanation)) => format!("{explanation} (category: {category})"),
        (Some(category), None) => format!("category: {category}"),
        (None, Some(explanation)) => explanation.to_owned(),
        (None, None) => String::new(),
    }
}

/// A line for a provider-run tool the model just called, from its block as it was received.
fn server_tool_note(item: &Value) -> Option<String> {
    if item.get("type").and_then(Value::as_str) != Some("server_tool_use") {
        return None;
    }
    let name = item.get("name").and_then(Value::as_str)?;
    let input = item.get("input");
    let arg = |key: &str| input.and_then(|i| i.get(key)).and_then(Value::as_str);
    Some(match name {
        "web_search" => format!("Searching the web: {}", arg("query").unwrap_or("")),
        "web_fetch" => format!("Fetching {}", arg("url").unwrap_or("a page")),
        other => format!("Running `{other}` in the provider's sandbox"),
    })
}

const fn map_finish_reason(reason: ConnectFinishReason) -> FinishReason {
    match reason {
        ConnectFinishReason::ToolCalls => FinishReason::ToolUse,
        ConnectFinishReason::Length => FinishReason::MaxTokens,
        ConnectFinishReason::Cancelled => FinishReason::Cancelled,
        ConnectFinishReason::Stop | ConnectFinishReason::PauseTurn => FinishReason::Stop,
        _ => FinishReason::Failed,
    }
}

fn finalize_pending_call(pending: PendingToolCall) -> ToolCall {
    let arguments: Value = if pending.args_buf.trim().is_empty() {
        Value::Object(serde_json::Map::new())
    } else {
        match serde_json::from_str(&pending.args_buf) {
            Ok(val) => val,
            Err(err) => serde_json::json!({
                MALFORMED_TOOL_JSON_ERROR_KEY: err.to_string(),
                MALFORMED_TOOL_JSON_LEN_KEY: pending.args_buf.len(),
            }),
        }
    };
    ToolCall {
        id: ToolCallId::new(),
        name: pending.name,
        arguments,
        provider_call_id: Some(pending.wire_id),
        thought_signature: pending.thought_signature,
        extra: pending.extra,
    }
}

impl LlmProvider for ConnectLlmProvider {
    fn name(&self) -> &'static str {
        self.provider_name
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn estimate_cost_usd(&self, usage: UsageMetrics) -> f64 {
        self.estimate_cost_for_model(&self.model, usage)
    }

    fn preserved_thinking(&self, model: &str) -> bool {
        let guard = read(&self.state);
        let (endpoint, wire_model) =
            parse_configured_spec(model, &guard.default_endpoint, &guard.endpoints);
        guard
            .client
            .capabilities(&endpoint, &wire_model)
            .is_some_and(|caps| caps.preserved_thinking)
    }

    fn model_spec(&self, model: &str) -> String {
        let guard = read(&self.state);
        let (endpoint, wire_model) =
            parse_configured_spec(model, &guard.default_endpoint, &guard.endpoints);
        if endpoint.is_empty() || wire_model.is_empty() {
            wire_model
        } else {
            format!("{endpoint}/{wire_model}")
        }
    }

    fn estimate_cost_for_model(&self, model: &str, usage: UsageMetrics) -> f64 {
        let guard = read(&self.state);
        let (endpoint, wire_model) =
            parse_configured_spec(model, &guard.default_endpoint, &guard.endpoints);
        if is_local_endpoint_name(&endpoint) {
            return 0.0;
        }
        if let Some(entry) = guard
            .client
            .catalog()
            .resolve(&wire_model)
            .or_else(|| guard.client.catalog().resolve(model))
        {
            let mut cu = ConnectUsage::default();
            cu.input_tokens = usage.total_prompt_tokens();
            cu.output_tokens = usage.output_tokens;
            cu.cached_input_tokens = Some(usage.cache_read_tokens);
            cu.cache_write_tokens = Some(usage.cache_write_tokens);
            if let Some(pricing) = &entry.pricing {
                return cu.estimate_cost_microdollars(pricing) as f64 / 1_000_000.0;
            }
        }
        if guard
            .client
            .endpoints()
            .get(&endpoint)
            .is_some_and(|e| e.local)
        {
            return 0.0;
        }
        usage.estimate_usd(3.0, 15.0, 0.30)
    }

    fn available_providers(&self) -> Vec<ProviderInfo> {
        read(&self.state).providers.clone()
    }

    fn discover_models(&self) -> Pin<Box<dyn Future<Output = Vec<DiscoveredModel>> + Send + '_>> {
        let client = {
            let guard = read(&self.state);
            guard.client.clone()
        };
        Box::pin(async move {
            let has_openai = client.endpoints().contains_key("openai");
            let targets: Vec<(String, bool)> = client
                .endpoints()
                .iter()
                .filter(|(id, entry)| {
                    (entry.discovery.is_some() || entry.lifecycle.is_some())
                        && !(*id == "openai-chat" && has_openai)
                })
                .map(|(id, entry)| (id.clone(), entry.local))
                .collect();

            let futs = targets.into_iter().map(|(ep_id, is_local)| {
                let client = client.clone();
                async move {
                    let cancel = CancellationToken::new();
                    let ctx = CallContext::pinned(&ep_id, "").with_cancel(cancel.clone());
                    let timeout = if is_local || is_local_endpoint_name(&ep_id) {
                        LOCAL_DISCOVERY_TIMEOUT
                    } else {
                        CLOUD_DISCOVERY_TIMEOUT
                    };
                    let models = match tokio::time::timeout(timeout, client.list_models(&ctx, &ep_id)).await {
                        Ok(Ok(items)) => items,
                        Ok(Err(err)) => {
                            tracing::debug!(endpoint = %ep_id, error = %err, "model discovery skipped endpoint");
                            Vec::new()
                        }
                        Err(_) => {
                            cancel.cancel();
                            tracing::debug!(endpoint = %ep_id, "model discovery timed out");
                            Vec::new()
                        }
                    };
                    (ep_id, is_local, models)
                }
            });

            let results = futures::future::join_all(futs).await;
            let mut discovered = Vec::new();
            let mut seen = HashSet::new();

            for (ep_id, is_local, models) in results {
                // Both OpenAI routes share /models. Keep both selectable without
                // another request or silently switching Responses users to Chat.
                let start = discovered.len();
                convert_discovered_models(&ep_id, is_local, models, &mut seen, &mut discovered);
                if ep_id == "openai" && client.endpoints().contains_key("openai-chat") {
                    for index in start..discovered.len() {
                        let mut model = discovered[index].clone();
                        model.provider = "openai-chat".into();
                        model.spec = format!("openai-chat/{}", model.model);
                        discovered.push(model);
                    }
                }
            }

            sort_discovered_models(&mut discovered);
            discovered
        })
    }

    fn discover_models_for_provider(
        &self,
        provider_id: &str,
    ) -> Pin<Box<dyn Future<Output = ProviderDiscoveryResult> + Send + '_>> {
        let ep_id = canonical_provider(&provider_id.trim().to_ascii_lowercase()).to_owned();
        Box::pin(async move {
            if let Err(err) = self.ensure_provider(ep_id.clone()).await {
                return ProviderDiscoveryResult {
                    provider: ep_id,
                    models: Vec::new(),
                    error: Some(err.to_string()),
                };
            }
            let (client, info_opt) = {
                let guard = read(&self.state);
                let info = guard
                    .providers
                    .iter()
                    .find(|p| p.id.eq_ignore_ascii_case(&ep_id))
                    .cloned();
                (guard.client.clone(), info)
            };
            let Some(entry) = client.endpoints().get(&ep_id) else {
                let msg = info_opt.map_or_else(
                    || format!("Unknown or unconfigured provider `{ep_id}`"),
                    |info| format!("{} is not configured — {}", info.label, info.detail),
                );
                return ProviderDiscoveryResult {
                    provider: ep_id,
                    models: Vec::new(),
                    error: Some(msg),
                };
            };
            let is_local = entry.local;
            let detail = info_opt
                .as_ref()
                .map_or_else(|| ep_id.clone(), |p| p.detail.clone());
            let cancel = CancellationToken::new();
            let ctx = CallContext::pinned(&ep_id, "").with_cancel(cancel.clone());
            let timeout = if is_local || is_local_endpoint_name(&ep_id) {
                LOCAL_DISCOVERY_TIMEOUT
            } else {
                CLOUD_DISCOVERY_TIMEOUT
            };
            match tokio::time::timeout(timeout, client.list_models(&ctx, &ep_id)).await {
                Ok(Ok(items)) => {
                    let mut models = Vec::new();
                    let mut seen = HashSet::new();
                    convert_discovered_models(&ep_id, is_local, items, &mut seen, &mut models);
                    sort_discovered_models(&mut models);
                    let error = models
                        .is_empty()
                        .then(|| format!("Unable to find chat models on `{ep_id}` ({detail})"));
                    ProviderDiscoveryResult {
                        provider: ep_id,
                        models,
                        error,
                    }
                }
                Ok(Err(err)) => ProviderDiscoveryResult {
                    provider: ep_id.clone(),
                    models: Vec::new(),
                    error: Some(format!(
                        "Unable to find models for `{ep_id}` ({detail}). {}",
                        plain_provider_error(&err).unwrap_or_else(|| err.to_string())
                    )),
                },
                Err(_) => {
                    cancel.cancel();
                    ProviderDiscoveryResult {
                        provider: ep_id.clone(),
                        models: Vec::new(),
                        error: Some(format!(
                            "Timed out querying `{ep_id}` ({detail}) for available models"
                        )),
                    }
                }
            }
        })
    }

    fn reconfigure_providers(
        &self,
        endpoints: ProviderEndpointsConfig,
    ) -> Result<(), RuntimeError> {
        let mut state = write(&self.state);
        let mut next = build_hub_state(&endpoints, &state.credentials, &state.default_endpoint)?;
        next.deferred = state.deferred.take();
        *state = next;
        Ok(())
    }

    fn reconfigure_credentials(
        &self,
        credentials: EpiCradleCredentials,
    ) -> Result<(), RuntimeError> {
        let mut state = write(&self.state);
        *state = build_hub_state(&state.endpoints, &credentials, &state.default_endpoint)?;
        Ok(())
    }

    fn stream_turn(&self, req: ProviderRequest) -> ProviderFuture<'_> {
        self.stream_with_context(req, ProviderCallContext::new(None))
    }

    fn stream_with_context(
        &self,
        req: ProviderRequest,
        context: ProviderCallContext,
    ) -> ProviderFuture<'_> {
        let mut chat_req = build_connectllm_chat_request(&req);
        if chat_req.model.trim().is_empty() {
            chat_req.model.clone_from(&self.model);
        }
        Box::pin(async move {
            let endpoint = {
                let guard = read(&self.state);
                parse_configured_spec(&chat_req.model, &guard.default_endpoint, &guard.endpoints).0
            };
            self.ensure_provider(endpoint).await?;
            if !self.mid_conversation_system(&chat_req.model) {
                // A model that does not take a system message in the middle of the conversation
                // (or one whose capabilities are unknown) reads the same instruction as a user
                // message in the same place, so nothing already sent moves.
                for msg in &mut chat_req.messages {
                    if msg.role == ConnectRole::System && msg.clear_at.is_some() {
                        msg.role = ConnectRole::User;
                        msg.clear_at = None;
                    }
                }
            }
            let settings = context
                .settings
                .clone()
                .with_model_defaults(&self.model_spec(&chat_req.model));
            apply_model_settings(&mut chat_req, &settings);
            if context.drop_mismatched_thinking {
                chat_req.reasoning = Some(
                    chat_req
                        .reasoning
                        .take()
                        .unwrap_or_default()
                        .with_prefix_mismatch_behavior(
                            connectllm::core::PrefixMismatchBehavior::DropBlock,
                        ),
                );
            }
            if context.forbid_tool_calls
                && (!chat_req.tools.is_empty() || !chat_req.builtin_tools.is_empty())
            {
                chat_req = chat_req.with_tool_choice(connectllm::core::ToolChoice::None);
            }
            let (client, routing, router) = self.resolve_routing(&mut chat_req)?;
            let registration = router.map(|router| router.register(&context)).transpose()?;
            let mut ctx = CallContext::smart(SmartStrategy::Fastest);
            if req.response_schema.is_none() && req.image_blobs.is_empty() {
                ctx.degradation = connectllm::core::DegradationPolicy::WarnAndDrop;
            }
            ctx.routing = routing;
            ctx.request_id = context.request_id.to_string();
            if let Some(cap) = context.budget_cap_microdollars {
                if client.budget().is_none() {
                    return Err(RuntimeError::Provider(
                        "capped request requires SDK budget guard".into(),
                    ));
                }
                ctx = ctx
                    .with_budget_cap_microdollars(cap)
                    .with_retries(registration.is_some() && context.billing.is_some());
            }
            let guard = ctx.cancel.clone().drop_guard();

            let mut upstream = match client.chat_stream(&ctx, chat_req).await {
                Ok(stream) => stream,
                Err(err) => {
                    drain(registration.as_ref()).await?;
                    return Err(sdk_error(&context, &err));
                }
            };

            let (tx, rx) = mpsc::channel(64);
            tokio::spawn(async move {
                let mut pending_calls: BTreeMap<usize, PendingToolCall> = BTreeMap::new();
                let mut open_reasoning: Option<usize> = None;
                // The text block whose deltas are streaming, so a new index opens a new block.
                let mut open_text: Option<usize> = None;
                // Provider fields that arrived before their block opened, by block index.
                let mut block_extras: BTreeMap<usize, serde_json::Map<String, Value>> =
                    BTreeMap::new();
                // Fields of the provider item holding a text block, by block index, until the
                // block opens.
                let mut text_items: BTreeMap<usize, serde_json::Map<String, Value>> =
                    BTreeMap::new();
                let mut completed_calls = 0usize;
                let mut saw_done = false;

                let _cancel_on_drop = guard;
                loop {
                    let item = tokio::select! {
                        () = tx.closed() => return,
                        item = upstream.next() => match item { Some(item) => item, None => break },
                    };
                    let ev = match item {
                        Ok(ev) => ev,
                        Err(err) => {
                            drop(upstream);
                            let error = drain(registration.as_ref())
                                .await
                                .err()
                                .unwrap_or_else(|| sdk_error(&context, &err));
                            let _ = tx.send(Err(error)).await;
                            return;
                        }
                    };
                    match ev {
                        StreamEvent::TextDelta {
                            block_index, text, ..
                        } => {
                            open_reasoning = None;
                            if text.is_empty() {
                                continue;
                            }
                            if open_text != Some(block_index) {
                                open_text = Some(block_index);
                                let extra = block_extras.remove(&block_index).unwrap_or_default();
                                let provider_item =
                                    text_items.remove(&block_index).unwrap_or_default();
                                if tx
                                    .send(Ok(ProviderDelta::TextBlockStart {
                                        extra,
                                        provider_item,
                                    }))
                                    .await
                                    .is_err()
                                {
                                    return;
                                }
                            }
                            if tx.send(Ok(ProviderDelta::TextDelta(text))).await.is_err() {
                                return;
                            }
                        }
                        StreamEvent::Citation {
                            citation: Some(citation),
                            ..
                        } => {
                            if let Ok(value) = serde_json::to_value(&citation)
                                && tx
                                    .send(Ok(ProviderDelta::TextCitation(value)))
                                    .await
                                    .is_err()
                            {
                                return;
                            }
                        }
                        StreamEvent::BlockExtra { block_index, extra } => {
                            match pending_calls.get_mut(&block_index) {
                                Some(call) => call.extra.extend(extra),
                                None => block_extras.entry(block_index).or_default().extend(extra),
                            }
                        }
                        StreamEvent::TextItem { block_index, item } => {
                            if open_text == Some(block_index) {
                                if tx.send(Ok(ProviderDelta::TextItem(item))).await.is_err() {
                                    return;
                                }
                            } else {
                                text_items.entry(block_index).or_default().extend(item);
                            }
                        }
                        StreamEvent::ReasoningDelta {
                            block_index,
                            text_delta,
                            summary_delta,
                            summary_index,
                        } => {
                            open_reasoning = Some(block_index);
                            if let Some(text) = text_delta
                                && !text.is_empty()
                                && tx
                                    .send(Ok(ProviderDelta::ThinkingDelta(text)))
                                    .await
                                    .is_err()
                            {
                                return;
                            }
                            // Summary parts stay apart, empty ones included, so they go back
                            // to the provider as they came.
                            if let Some(text) = summary_delta
                                && tx
                                    .send(Ok(ProviderDelta::ReasoningSummaryDelta {
                                        part: summary_index,
                                        text,
                                    }))
                                    .await
                                    .is_err()
                            {
                                return;
                            }
                        }
                        StreamEvent::ReasoningSignature {
                            block_index,
                            signature,
                            redacted,
                        } => {
                            // Anthropic and Responses sign the thinking block they streamed.
                            // Gemini signs a text part or a call in a slot of its own.
                            let attaches_to_thinking = open_reasoning == Some(block_index);
                            open_reasoning = None;
                            if tx
                                .send(Ok(ProviderDelta::ReasoningSignature {
                                    token: provider_token(&signature),
                                    redacted,
                                    attaches_to_thinking,
                                }))
                                .await
                                .is_err()
                            {
                                return;
                            }
                        }
                        StreamEvent::Compaction { token, .. } => {
                            open_reasoning = None;
                            if tx
                                .send(Ok(ProviderDelta::Compaction(provider_token(&token))))
                                .await
                                .is_err()
                            {
                                return;
                            }
                        }
                        StreamEvent::OpaqueBlock { provider, item, .. } => {
                            open_reasoning = None;
                            if let Some(message) = server_tool_note(&item)
                                && tx
                                    .send(Ok(ProviderDelta::Notice {
                                        message,
                                        once: false,
                                    }))
                                    .await
                                    .is_err()
                            {
                                return;
                            }
                            if tx
                                .send(Ok(ProviderDelta::OpaqueBlock { provider, item }))
                                .await
                                .is_err()
                            {
                                return;
                            }
                        }
                        StreamEvent::ToolUseStart {
                            block_index,
                            id,
                            name,
                            provider_item_id,
                        } => {
                            open_reasoning = None;
                            if pending_calls.len() + completed_calls >= MAX_TOOL_CALLS_PER_TURN {
                                let _ = tx
                                    .send(Err(RuntimeError::Provider(format!(
                                        "provider exceeded max {MAX_TOOL_CALLS_PER_TURN} tool calls in one turn"
                                    ))))
                                    .await;
                                return;
                            }
                            pending_calls.insert(
                                block_index,
                                PendingToolCall {
                                    wire_id: id,
                                    name,
                                    thought_signature: provider_item_id,
                                    args_buf: String::new(),
                                    extra: block_extras.remove(&block_index).unwrap_or_default(),
                                },
                            );
                        }
                        StreamEvent::ToolUseInputDelta {
                            block_index,
                            partial_json,
                        } => {
                            if let Some(call) = pending_calls.get_mut(&block_index) {
                                if call.args_buf.len() + partial_json.len() > MAX_TOOL_ARGS_BYTES {
                                    let _ = tx
                                        .send(Err(RuntimeError::Provider(format!(
                                            "tool call `{}` arguments exceeded {MAX_TOOL_ARGS_BYTES} bytes",
                                            call.name
                                        ))))
                                        .await;
                                    return;
                                }
                                call.args_buf.push_str(&partial_json);
                            }
                        }
                        StreamEvent::ToolUseEnd { block_index } => {
                            if let Some(call) = pending_calls.remove(&block_index) {
                                let tc = finalize_pending_call(call);
                                completed_calls += 1;
                                if tx.send(Ok(ProviderDelta::ToolUse(tc))).await.is_err() {
                                    return;
                                }
                            }
                        }
                        StreamEvent::UsageUpdate { usage } => {
                            if let Some(converted) = observe_usage(&context, &usage, None)
                                && tx.send(Ok(ProviderDelta::Usage(converted))).await.is_err()
                            {
                                return;
                            }
                        }
                        StreamEvent::MessageEnd {
                            finish_reason,
                            usage,
                            meta,
                            ..
                        } => {
                            if let Err(error) = drain(registration.as_ref()).await {
                                let _ = tx.send(Err(error)).await;
                                return;
                            }
                            log_input_transformations(&meta.input_transformations);
                            let converted = observe_usage(&context, &usage, Some(&meta));
                            while let Some((_, pending)) = pending_calls.pop_first() {
                                let tc = finalize_pending_call(pending);
                                if tx.send(Ok(ProviderDelta::ToolUse(tc))).await.is_err() {
                                    return;
                                }
                            }
                            if let Some(converted) = converted
                                && tx.send(Ok(ProviderDelta::Usage(converted))).await.is_err()
                            {
                                return;
                            }
                            for (message, once) in end_notices(finish_reason, &meta) {
                                if tx
                                    .send(Ok(ProviderDelta::Notice { message, once }))
                                    .await
                                    .is_err()
                                {
                                    return;
                                }
                            }
                            if finish_reason == ConnectFinishReason::PauseTurn
                                && tx.send(Ok(ProviderDelta::PauseTurn)).await.is_err()
                            {
                                return;
                            }
                            if finish_reason == ConnectFinishReason::Error {
                                let _ = tx
                                    .send(Err(RuntimeError::Provider(
                                        "upstream provider stream ended with error status".into(),
                                    )))
                                    .await;
                                return;
                            }
                            let _ = tx
                                .send(Ok(ProviderDelta::Done(map_finish_reason(finish_reason))))
                                .await;
                            saw_done = true;
                            break;
                        }
                        _ => {}
                    }
                }

                if !saw_done {
                    drop(upstream);
                    if let Err(error) = drain(registration.as_ref()).await {
                        let _ = tx.send(Err(error)).await;
                        return;
                    }
                    let _ = tx
                        .send(Err(RuntimeError::Provider(
                            "connectllm stream terminated unexpectedly before MessageEnd".into(),
                        )))
                        .await;
                }
            });

            Ok(ReceiverStream::new(rx).boxed())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use epicradle_types::ToolDefinition;

    #[test]
    fn a_provider_tool_call_without_its_result_is_left_out_of_the_request() {
        use epicradle_types::TrustLevel;
        let block = |item: Value| ContentBlock::ProviderBlock {
            provider: "anthropic".into(),
            item,
        };
        let call = |id: &str| {
            block(
                serde_json::json!({"type": "server_tool_use", "id": id, "name": "bash_code_execution"}),
            )
        };
        let result = |id: &str| {
            block(serde_json::json!({"type": "bash_code_execution_tool_result", "tool_use_id": id}))
        };
        let assistant = |content| Message {
            role: Role::Assistant,
            trust: TrustLevel::WorkspaceData,
            content,
        };
        let user = Message::text(Role::User, TrustLevel::TrustedUser, "go on");
        let messages = vec![
            // 0: a whole pair, then a call whose result never arrived, then a stray result.
            assistant(vec![
                call("a"),
                result("a"),
                call("b"),
                result("gone"),
                ContentBlock::text("done"),
            ]),
            user.clone(),
            // 2-3: consecutive assistant messages are one turn, so this pair is whole.
            assistant(vec![call("c")]),
            assistant(vec![result("c")]),
            user.clone(),
            // 5-6: the call is answered by nothing before the user speaks again.
            assistant(vec![call("e")]),
            user,
            // 7: the last turn is a continuation and is sent back as it came.
            assistant(vec![call("d")]),
        ];
        let skipped = unpaired_provider_tool_blocks(&messages);
        let mut skipped: Vec<_> = skipped.into_iter().collect();
        skipped.sort_unstable();
        assert_eq!(skipped, vec![(0, 2), (0, 3), (5, 0)]);
    }

    #[test]
    fn provider_failures_say_what_happened_and_what_to_try() {
        use connectllm::core::{ErrorProvenance, LlmError, LocalResourceKind};
        let at = |status: Option<u16>| {
            let mut p = ErrorProvenance::for_endpoint("lmstudio@office");
            p.http_status = status;
            Box::new(p)
        };
        let unreachable = plain_provider_error(&LlmError::Transient {
            message: "HTTP transport error: error sending request".into(),
            provenance: at(None),
        })
        .unwrap();
        assert!(
            unreachable.starts_with("epiCradle could not reach the model server `lmstudio@office`"),
            "{unreachable}"
        );
        assert!(unreachable.contains("try again"), "{unreachable}");
        assert!(
            unreachable.ends_with("Provider said: HTTP transport error: error sending request."),
            "{unreachable}"
        );
        assert!(!unreachable.contains("transient upstream"), "{unreachable}");

        let overloaded = plain_provider_error(&LlmError::Transient {
            message: "overloaded".into(),
            provenance: at(Some(529)),
        })
        .unwrap();
        assert!(overloaded.contains("(HTTP 529)") && overloaded.contains("try again in a moment"));

        let limited = plain_provider_error(&LlmError::RateLimited {
            message: "slow down".into(),
            retry_after: Some(Duration::from_secs(12)),
            provenance: at(Some(429)),
        })
        .unwrap();
        assert!(limited.contains("Wait about 12 seconds"), "{limited}");

        let key = plain_provider_error(&LlmError::AuthExpired {
            message: "invalid x-api-key".into(),
            provenance: at(Some(401)),
        })
        .unwrap();
        assert!(key.contains("Check the API key"), "{key}");

        let rejected = plain_provider_error(&LlmError::InvalidRequest {
            message: "bad tool schema".into(),
            provenance: at(Some(400)),
        })
        .unwrap();
        assert!(
            rejected.contains("rejected the request (HTTP 400)"),
            "{rejected}"
        );
        let load = plain_provider_error(&LlmError::InvalidRequest {
            message: "Failed to load model \"qwen\". Error: Engine protocol startup was aborted."
                .into(),
            provenance: at(Some(400)),
        })
        .unwrap();
        assert!(load.contains("could not load the model"), "{load}");
        assert!(!load.contains("fail the same way"), "{load}");
        assert!(
            load.contains("Provider said: Failed to load model"),
            "{load}"
        );

        // A request that never left this machine is not blamed on the provider.
        let local =
            plain_provider_error(&LlmError::invalid_request("unknown endpoint `x`")).unwrap();
        assert_eq!(
            local,
            "The model call could not be made: unknown endpoint `x`."
        );

        let memory = plain_provider_error(&LlmError::LocalResourceExhausted {
            kind: LocalResourceKind::VramOom,
            message: String::new(),
            provenance: at(None),
        })
        .unwrap();
        assert!(memory.contains("ran out of memory") && !memory.contains("Provider said"));

        let unsupported =
            plain_provider_error(&LlmError::unsupported("json_schema", "ep", "tiny")).unwrap();
        assert!(unsupported.contains("`tiny`") && unsupported.contains("Choose another model"));

        // A cancelled call has no better wording than its own.
        assert!(plain_provider_error(&LlmError::Cancelled).is_none());
    }

    #[test]
    fn provider_endpoints_reject_credentials_queries_and_odd_schemes() {
        let ok = ProviderEndpointsConfig {
            openai_base_url: Some("https://gateway.example.com/v1".into()),
            ollama_url: Some("http://127.0.0.1:11434".into()),
            ..ProviderEndpointsConfig::default()
        };
        validate_provider_endpoints(&ok).unwrap();

        for (field, bad) in [
            ("openai", "ftp://gateway.example.com"),
            ("openai", "https://user:pass@gateway.example.com"),
            ("anthropic", "https://gateway.example.com/v1?key=x"),
            ("gemini", "not a url"),
        ] {
            let mut cfg = ProviderEndpointsConfig::default();
            match field {
                "openai" => cfg.openai_base_url = Some(bad.into()),
                "anthropic" => cfg.anthropic_base_url = Some(bad.into()),
                _ => cfg.gemini_base_url = Some(bad.into()),
            }
            assert!(
                validate_provider_endpoints(&cfg).is_err(),
                "expected `{bad}` to be rejected"
            );
        }
    }

    #[test]
    fn usage_reports_preserve_explicit_zero_and_partial_cache_details() {
        let context = ProviderCallContext::new(Some(100));
        let mut usage = ConnectUsage::default();
        assert!(observe_usage(&context, &usage, None).is_none());
        usage.mark_counts(true, true);
        assert_eq!(
            observe_usage(&context, &usage, None),
            Some(UsageMetrics::default())
        );
        usage.mark_counts(true, false);
        usage.input_tokens = 100;
        usage.cache_write_5m_tokens = Some(20);
        usage.cache_write_1h_tokens = Some(30);
        usage.cost_microdollars = Some(42);
        let observed = observe_usage(&context, &usage, None).unwrap();
        assert_eq!(observed.input_tokens, 50);
        assert_eq!(observed.cache_write_tokens, 50);
        assert!(observe_usage(&context, &ConnectUsage::default(), None).is_none());
        let (_, report) = lock(&context.observed).take().unwrap();
        assert!(report.input_reported && !report.output_reported);
        assert_eq!(report.cost_microdollars, Some(42));
        assert_eq!(report.cache_write_1h_tokens, Some(30));
    }

    #[test]
    fn a_poisoned_usage_slot_does_not_panic_later_callers() {
        let context = ProviderCallContext::new(Some(100));
        let slot = Arc::clone(&context.observed);
        let _ = std::thread::spawn(move || {
            let _guard = lock(&slot);
            panic!("poison the usage slot");
        })
        .join();
        assert!(context.observed.is_poisoned());
        let mut usage = ConnectUsage::default();
        usage.mark_counts(true, true);
        assert!(observe_usage(&context, &usage, None).is_some());
        assert!(lock(&context.observed).take().is_some());
    }

    #[test]
    fn metadata_and_link_local_hosts_are_refused_for_local_runtimes() {
        for bad in [
            "https://169.254.169.254",
            "https://169.254.169.254/v1",
            "https://metadata.google.internal",
            "https://[fe80::1]:1234",
            "https://[fd00:ec2::254]",
            "https://0.0.0.0:1234",
            "https://100.100.100.200",
        ] {
            assert!(studio_endpoint(bad).is_err(), "{bad}");
            assert!(validate_local_runtime_url("Ollama", bad).is_err(), "{bad}");
        }
        assert!(validate_local_runtime_url("Ollama", "http://127.0.0.1:11434").is_ok());
        assert!(validate_local_runtime_url("Ollama", "https://gpu.example.com").is_ok());
        assert!(validate_local_runtime_url("Ollama", "http://user:pw@127.0.0.1").is_err());
        assert!(validate_local_runtime_url("Ollama", "ftp://127.0.0.1").is_err());
        let cfg = ProviderEndpointsConfig {
            openai_base_url: Some("https://169.254.169.254/v1".into()),
            ..ProviderEndpointsConfig::default()
        };
        assert!(validate_provider_endpoints(&cfg).is_err());
    }

    #[test]
    fn a_bad_local_runtime_environment_value_falls_back_instead_of_failing() {
        let check = |raw: &str| studio_endpoint(raw).map(|_| ());
        let env = |value: &'static str| move |_: &str| Some(value.to_owned());
        let url = |cfg: Option<&str>, env: &dyn Fn(&str) -> Option<String>| {
            resolve_local_runtime_url(cfg, "LMSTUDIO_URL", "http://127.0.0.1:1234", env, check)
        };
        assert_eq!(url(None, &env("not a url")), "http://127.0.0.1:1234");
        assert_eq!(
            url(None, &env("https://169.254.169.254")),
            "http://127.0.0.1:1234"
        );
        assert_eq!(
            url(None, &env("http://192.168.1.5:1234")),
            "http://192.168.1.5:1234"
        );
        // A configured value wins and is validated by the caller, as before.
        assert_eq!(
            url(Some("http://10.0.0.2:1234"), &env("junk")),
            "http://10.0.0.2:1234"
        );
        assert_eq!(url(None, &|_: &str| None), "http://127.0.0.1:1234");
    }

    #[test]
    fn named_endpoints_route_independently_and_validate_before_use() {
        let mut cfg: ProviderEndpointsConfig = serde_json::from_value(serde_json::json!({"custom":{
            "local":{"protocol":"openai-chat","base_url":"http://127.0.0.1:8000/v1"},
            "company":{"protocol":"openai-responses","base_url":"https://example.org/v1"},
            "private":{"protocol":"openai-chat","base_url":"https://example.org/v1","api_key_env":"TEST_NO_KEY"}
        }})).unwrap();
        let hub = ConnectLlmProvider::hub(&cfg, "company/default").unwrap();
        for (spec, id, store) in [
            ("local/org/model", "local", None),
            ("company/org/model", "company", Some(false)),
            ("org/model", "company", Some(false)),
        ] {
            let mut req = ChatRequest::new(spec, vec![]);
            let (_, policy, _) = hub.resolve_routing(&mut req).unwrap();
            assert!(
                matches!(policy, RoutingPolicy::Pinned { endpoint, model } if endpoint == id && model == "org/model")
            );
            assert_eq!(req.store, store);
        }
        assert!(
            hub.resolve_routing(&mut ChatRequest::new("private/test", vec![]))
                .is_err()
        );
        let mut endpoint = cfg.custom.remove("company").unwrap();
        for id in ["openai", "openai-responses", "auto", "xai", "bad/name", ""] {
            cfg.custom.insert(id.to_owned(), endpoint.clone());
            assert!(validate_provider_endpoints(&cfg).is_err());
            cfg.custom.remove(id);
        }
        endpoint.base_url = "https://user:secret@example.org".into();
        cfg.custom.insert("company".into(), endpoint);
        assert!(
            !validate_provider_endpoints(&cfg)
                .unwrap_err()
                .to_string()
                .contains("secret")
        );
    }

    #[test]
    fn parse_model_spec_preserves_internal_model_slashes() {
        assert_eq!(
            parse_model_spec("lmstudio/qwen/qwen4-35b-a3b", "lmstudio"),
            ("lmstudio".into(), "qwen/qwen4-35b-a3b".into())
        );
        assert_eq!(
            parse_model_spec("qwen/qwen4-35b-a3b", "lmstudio"),
            ("lmstudio".into(), "qwen/qwen4-35b-a3b".into())
        );
        assert_eq!(
            parse_model_spec(
                "bedrock/us.anthropic.claude-sonnet-4-20250514-v1:0",
                "lmstudio"
            ),
            (
                "bedrock".into(),
                "us.anthropic.claude-sonnet-4-20250514-v1:0".into()
            )
        );
        assert_eq!(
            parse_model_spec("anthropic/claude-sonnet-4-5", "lmstudio"),
            ("anthropic".into(), "claude-sonnet-4-5".into())
        );
    }

    #[test]
    fn studio_lan_is_explicit_pinned_and_unmetered() {
        let url = "http://192.168.2.15:1234";
        assert!(
            TrustedHostPolicy::for_base_url(url)
                .unwrap()
                .validate_url(url)
                .is_err()
        );
        let (_, policy) = studio_endpoint(url).unwrap();
        policy
            .validate_url("http://192.168.2.15:1234/api/v1/models")
            .unwrap();
        for other in [
            "http://192.168.2.15:80",
            "http://192.168.2.16:1234",
            "http://127.0.0.1:1234",
        ] {
            assert!(policy.validate_url(other).is_err());
        }
        for invalid in [
            "http://example.org",
            "http://169.254.169.254",
            "http://[fd00:ec2::23]",
            "https://user:pass@example.org",
            "https://*.example.org",
            "https://example.org/?key=abc",
            "file:///tmp/",
        ] {
            assert!(studio_endpoint(invalid).is_err(), "{invalid}");
        }
        assert!(studio_endpoint("https://lab.internal:1234").is_ok());
        assert!(studio_endpoint("http://[fd12:3456::1]:1234").is_ok());
        let hub = ConnectLlmProvider::lmstudio(Some(url), "qwen").unwrap();
        let client = hub.client();
        let endpoint = &client.endpoints()["lmstudio"];
        assert!(!endpoint.local && !endpoint.billable());
    }

    #[test]
    fn hosted_chat_is_selected_by_host_only() {
        use crate::provider::is_openai_api_url;
        assert!(is_openai_api_url("https://api.openai.com/v1"));
        assert!(is_openai_api_url("https://eu.api.openai.com/v1/"));
        assert!(!is_openai_api_url("https://api.openai.com.example.org/v1"));
        assert!(!is_openai_api_url("http://localhost:8080/api.openai.com"));
    }

    #[test]
    fn openai_route_settings_reject_unsupported_options_before_sending() {
        for (endpoint, settings) in [
            ("openai-chat", &[("web_search", "on")][..]),
            ("openai", &[("web_fetch", "on")]),
            (
                "openai-chat",
                &[("speed", "fast"), ("service_tier", "standard_only")],
            ),
            ("openai", &[("inference_geo", "us")]),
        ] {
            let mut model = epicradle_types::ModelSettings::default();
            for &(key, value) in settings {
                model.set(key, value).unwrap();
            }
            let mut req = ChatRequest::new("gpt-5", vec![]);
            apply_model_settings(&mut req, &model);
            assert!(apply_openai_settings(&mut req, endpoint).is_err());
        }
    }

    async fn read_signed_request(
        listener: &tokio::net::TcpListener,
        path: &str,
    ) -> (tokio::io::BufReader<tokio::net::TcpStream>, Value) {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
        let (socket, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(socket);
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        assert!(line.starts_with(&format!("POST /v1/{path} ")));
        let mut len = 0;
        let mut signed = false;
        loop {
            line.clear();
            assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
            if line.trim().is_empty() {
                break;
            }
            let header = line.trim().to_ascii_lowercase();
            signed |= header == "authorization: bearer test-key";
            if let Some(size) = header.strip_prefix("content-length: ") {
                len = size.parse().unwrap();
            }
        }
        assert!(signed);
        let mut bytes = vec![0; len];
        stream.read_exact(&mut bytes).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        (stream, body)
    }

    #[test]
    fn grok_rejects_incompatible_settings_before_dispatch() {
        for (key, value) in [
            ("effort", "none"),
            ("web_fetch", "on"),
            ("inference_geo", "us"),
            ("service_tier", "standard_only"),
            ("verbosity", "high"),
            ("file_search", "vs_private"),
        ] {
            let mut settings = epicradle_types::ModelSettings::default();
            settings.set(key, value).unwrap();
            let mut req = ChatRequest::new("grok-4.7", vec![]);
            apply_model_settings(&mut req, &settings);
            assert!(apply_xai_settings(&mut req, "grok-4.7").is_err(), "{key}");
            if key == "effort" {
                apply_xai_settings(&mut req, "grok-4.3").unwrap();
            }
        }
        let mut settings = epicradle_types::ModelSettings::default();
        settings.set("file_search", "collection_a").unwrap();
        let mut req = ChatRequest::new("gpt-5", vec![]);
        apply_model_settings(&mut req, &settings);
        assert!(apply_openai_settings(&mut req, "openai").is_err());
        assert!(settings.set("file_search", "collection_a,vs_b").is_err());
        assert!(
            settings
                .set("file_search", &["collection_a"; 11].join(","))
                .is_err()
        );
    }

    #[test]
    fn x_search_cannot_follow_a_model_switch_to_openai() {
        let provider = ConnectLlmProvider::openai_responses("test", None, "gpt-5").unwrap();
        let mut settings = epicradle_types::ModelSettings::default();
        settings.set("x_search", "on").unwrap();
        let mut req = ChatRequest::new("openai/gpt-5", vec![]);
        apply_model_settings(&mut req, &settings);
        assert!(matches!(
            provider.resolve_routing(&mut req),
            Err(RuntimeError::InvalidInput(_))
        ));
    }

    #[tokio::test]
    async fn grok_stream_replays_encrypted_reasoning_and_tool_results_without_server_storage() {
        use epicradle_types::{ToolOutput, TrustLevel};
        use serde_json::json;
        use std::fmt::Write;
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let mut bodies = vec![];
            for round in 0..2 {
                let (mut stream, body) = read_signed_request(&listener, "responses").await;
                bodies.push(body);
                let mut frames = vec![
                    json!({"type":"response.created","response":{"id":"resp","model":"grok-4.7"}}),
                ];
                if round == 0 {
                    frames.extend([
                        json!({"type":"response.output_item.added","output_index":0,"item":{"type":"reasoning","id":"r1"}}),
                        json!({"type":"response.output_item.done","output_index":0,"item":{"type":"reasoning","id":"r1","encrypted_content":"opaque+/=","summary":[]}}),
                        json!({"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"lookup","arguments":""}}),
                        json!({"type":"response.output_item.done","output_index":1,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"lookup","arguments":"{}"}})
                    ]);
                } else {
                    frames.push(json!({"type":"response.output_text.delta","output_index":0,"delta":"done"}));
                }
                frames.push(json!({"type":"response.completed","response":{"status":"completed","usage":{
                    "input_tokens":42,"input_tokens_details":{"cached_tokens":12},"output_tokens":8,
                    "output_tokens_details":{"reasoning_tokens":4},"cost_in_nano_usd":1_234_000,
                    "server_side_tool_usage_details":{"web_search_calls":1}
                }}}));
                let mut events = String::new();
                for frame in frames {
                    write!(events, "data: {frame}\n\n").unwrap();
                }
                stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{events}",events.len()).as_bytes()).await.unwrap();
            }
            bodies
        });
        let builder = ConnectLlmProvider::base_builder()
            .with_provider("xai", Provider::XAI.at(url), "test-key")
            .unwrap();
        let provider = ConnectLlmProvider::from_builder("xai", "xai", "grok-4.7", builder).unwrap();
        let mut request = ProviderRequest {
            model: "xai/grok-4.7".into(),
            cached_system_prefix: "instructions".into(),
            messages: vec![Message::text(Role::User, TrustLevel::TrustedUser, "check")],
            tools: vec![ToolDefinition {
                name: "lookup".into(),
                description: "lookup".into(),
                input_schema: json!({"type":"object","properties":{}}),
                read_only: true,
            }],
            max_tokens: 256,
            cache_affinity_key: Some("session".into()),
            image_blobs: BTreeMap::new(),
            response_schema: Some(
                json!({"type":"object","properties":{},"additionalProperties":false,"required":[]}),
            ),
        };
        let mut context = ProviderCallContext::new(None);
        for (k, v) in [
            ("effort", "max"),
            ("speed", "fast"),
            ("web_search", "on"),
            ("code_execution", "on"),
            ("file_search", "collection_abc"),
            ("x_search", "on"),
        ] {
            context.settings.set(k, v).unwrap();
        }
        let mut stream = provider
            .stream_with_context(request.clone(), context.clone())
            .await
            .unwrap();
        let mut blocks = Vec::new();
        let mut id = None;
        while let Some(delta) = stream.next().await {
            match delta.unwrap() {
                ProviderDelta::ReasoningSignature { token, .. } => {
                    assert_eq!(token.protocol, "xai_responses");
                    blocks.push(ContentBlock::SignedThinking {
                        text: String::new(),
                        signature: token,
                        redacted: false,
                        summary: vec![],
                    });
                }
                ProviderDelta::ToolUse(call) => {
                    id = Some(call.id);
                    blocks.push(ContentBlock::ToolUse { call });
                }
                _ => {}
            }
        }
        let (metrics, usage) = lock(&context.observed).clone().unwrap();
        assert_eq!(metrics.cache_read_tokens, 12);
        assert_eq!(usage.reasoning_tokens, Some(4));
        assert_eq!(usage.cost_microdollars, Some(1234));
        assert_eq!(usage.server_tool_calls["web_search"], 1);
        request.messages.push(Message {
            role: Role::Assistant,
            trust: TrustLevel::TrustedSystem,
            content: blocks,
        });
        request.messages.push(Message {
            role: Role::Tool,
            trust: TrustLevel::WorkspaceData,
            content: vec![ContentBlock::ToolResult {
                call_id: id.unwrap(),
                output: ToolOutput::ok("found"),
            }],
        });
        let mut stream = provider.stream_turn(request).await.unwrap();
        let mut done = false;
        while let Some(delta) = stream.next().await {
            if let ProviderDelta::TextDelta(t) = delta.unwrap() {
                done = t == "done";
            }
        }
        assert!(done);
        let bodies = server.await.unwrap();
        for body in &bodies {
            assert_eq!(body["store"], false);
            assert_eq!(body["stream"], true);
            assert_eq!(body["model"], "grok-4.7");
            assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
            assert_eq!(body["max_output_tokens"], 256);
            assert_eq!(body["text"]["format"]["type"], "json_schema");
            assert!(body.get("previous_response_id").is_none());
        }
        let first = &bodies[0];
        assert_eq!(first["reasoning"]["effort"], "xhigh");
        assert_eq!(first["service_tier"], "fast");
        assert_eq!(first["max_turns"], 5);
        assert_eq!(first["prompt_cache_key"], "session");
        assert!(first.get("max_tool_calls").is_none());
        assert_eq!(first["tools"][1], json!({"type":"web_search"}));
        assert_eq!(first["tools"][2], json!({"type":"code_interpreter"}));
        assert_eq!(
            first["tools"][3],
            json!({"type":"file_search","vector_store_ids":["collection_abc"]})
        );
        assert_eq!(first["tools"][4], json!({"type":"x_search"}));
        let items = bodies[1]["input"].as_array().unwrap();
        let tail = &items[items.len() - 3..];
        assert_eq!(
            tail[0],
            json!({"type":"reasoning","id":"r1","encrypted_content":"opaque+/=","summary":[]})
        );
        assert_eq!(tail[1]["call_id"], "call_1");
        assert_eq!(
            tail[2],
            json!({"type":"function_call_output","call_id":"call_1","output":"found"})
        );
    }

    #[tokio::test]
    async fn openai_routes_stream_with_their_own_wire_formats() {
        use serde_json::json;
        use std::fmt::Write;
        use tokio::io::AsyncWriteExt;
        for route in ["openai-chat", "openai", "compatible"] {
            let responses = route == "openai";
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/v1", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                let path = if responses {
                    "responses"
                } else {
                    "chat/completions"
                };
                let (mut stream, body) = read_signed_request(&listener, path).await;
                let events = if responses {
                    let frames = [
                        json!({"type":"response.created","response":{"id":"resp_1","model":"gpt-6.2-sol"}}),
                        json!({"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"lookup","arguments":""}}),
                        json!({"type":"response.function_call_arguments.delta","output_index":0,"item_id":"fc_1","delta":"{}"}),
                        json!({"type":"response.output_item.done","output_index":0,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"lookup","arguments":"{}"}}),
                        json!({"type":"response.completed","response":{"id":"resp_1","status":"completed","usage":{"input_tokens":12,"output_tokens":3}}}),
                    ];
                    let mut events = String::new();
                    for frame in frames {
                        write!(events, "data: {frame}\n\n").unwrap();
                    }
                    events
                } else {
                    let frame = json!({"id":"chatcmpl-1","model":"gpt-6.2-sol","choices":[{"index":0,"delta":{"role":"assistant","content":"hello"},"finish_reason":"stop"}]});
                    format!("data: {frame}\n\ndata: [DONE]\n\n")
                };
                stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{events}",events.len()).as_bytes()).await.unwrap();
                body
            });
            let provider = match route {
                "openai-chat" => {
                    // Loopback normally disables hosted cache fields. Exercise the real
                    // Chat Completions serializer with those fields enabled.
                    use connectllm::engine::{
                        EndpointEntry,
                        auth::BearerAuthSigner,
                        protocols::OpenAiChatAdapter,
                        transport::{HttpTransport, TransportConfig},
                    };
                    let policy = TrustedHostPolicy::for_base_url(&url).unwrap();
                    let adapter = OpenAiChatAdapter::new(
                        "openai-chat",
                        &url,
                        HttpTransport::new(TransportConfig::default()).unwrap(),
                        Arc::new(BearerAuthSigner::new("test-key", policy)),
                    )
                    .with_prompt_cache_breakpoints(true);
                    let builder = ConnectLlmProvider::base_builder().register_endpoint(
                        EndpointEntry::openai_chat("openai-chat".into(), Arc::new(adapter)),
                    );
                    ConnectLlmProvider::from_builder(
                        "openai-chat",
                        "openai-chat",
                        "gpt-6.2-sol",
                        builder,
                    )
                }
                "openai" => {
                    ConnectLlmProvider::openai_responses("test-key", Some(&url), "gpt-6.2-sol")
                }
                _ => ConnectLlmProvider::openai_chat("test-key", Some(&url), "gpt-6.2-sol"),
            }
            .unwrap();
            let request = ProviderRequest {
                model: if responses {
                    "openai/gpt-6.2-sol"
                } else {
                    "gpt-6.2-sol"
                }
                .into(),
                cached_system_prefix: "Stable instructions".into(),
                messages: vec![Message::text(
                    Role::User,
                    epicradle_types::TrustLevel::TrustedUser,
                    "hello",
                )],
                tools: vec![ToolDefinition {
                    name: "lookup".into(),
                    description: "lookup".into(),
                    input_schema: json!({"type":"object","properties":{}}),
                    read_only: true,
                }],
                max_tokens: 128,
                cache_affinity_key: None,
                image_blobs: BTreeMap::new(),
                response_schema: Some(
                    json!({"type":"object","properties":{},"additionalProperties":false,"required":[]}),
                ),
            };
            let mut context = ProviderCallContext::new(None);
            context.settings.set("effort", "high").unwrap();
            context.settings.set("verbosity", "low").unwrap();
            if responses {
                context.settings.set("web_search", "on").unwrap();
                context.settings.set("code_execution", "on").unwrap();
                context
                    .settings
                    .set("file_search", "vs_first,vs_second")
                    .unwrap();
                context.settings.set("speed", "fast").unwrap();
            } else {
                context
                    .settings
                    .set("service_tier", "standard_only")
                    .unwrap();
            }
            let mut stream = provider
                .stream_with_context(request, context)
                .await
                .unwrap();
            let mut received = false;
            while let Some(event) = stream.next().await {
                match event.unwrap() {
                    ProviderDelta::TextDelta(t) if !responses => received = t == "hello",
                    ProviderDelta::ToolUse(call) if responses => {
                        assert_eq!(call.wire_id(), "call_1");
                        assert_eq!(call.thought_signature.as_deref(), Some("fc_1"));
                        assert_eq!(call.arguments, json!({}));
                        received = true;
                    }
                    _ => {}
                }
            }
            assert!(received);
            let body = server.await.unwrap();
            assert_eq!(body["model"], "gpt-6.2-sol");
            assert_eq!(body["stream"], true);
            if route == "openai-chat" {
                for index in [0, 1] {
                    assert_eq!(
                        body["messages"][index]["content"][0]["prompt_cache_breakpoint"],
                        json!({"mode":"explicit"})
                    );
                }
            }
            assert_eq!(
                body["service_tier"],
                if responses { "priority" } else { "default" }
            );
            let limit = match route {
                "openai-chat" => "max_completion_tokens",
                "compatible" => "max_tokens",
                _ => "max_output_tokens",
            };
            assert_eq!(body[limit], 128);
            if responses {
                assert_eq!(body["store"], false);
                assert_eq!(body["reasoning"]["effort"], "high");
                assert_eq!(body["text"]["verbosity"], "low");
                assert_eq!(body["text"]["format"]["strict"], true);
                assert_eq!(body["max_tool_calls"], 5);
                assert_eq!(body["tools"][0]["name"], "lookup");
                assert_eq!(body["tools"][1]["type"], "web_search");
                assert_eq!(body["tools"][2]["type"], "code_interpreter");
                assert_eq!(
                    body["tools"][3],
                    json!({"type":"file_search","vector_store_ids":["vs_first","vs_second"]})
                );
            } else {
                assert_eq!(body["reasoning_effort"], "high");
                assert_eq!(body["verbosity"], "low");
                assert_eq!(body["response_format"]["json_schema"]["strict"], true);
                assert_eq!(body["tools"][0]["function"]["name"], "lookup");
            }
        }
    }

    #[tokio::test]
    async fn studios_discover_and_stream_the_same_model_independently() {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        async fn studio(label: &'static str, window: u64) -> String {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move {
                for method in ["GET /api/v1/models", "POST /v1/chat/completions"] {
                    let (socket, _) = listener.accept().await.unwrap();
                    let mut stream = BufReader::new(socket);
                    let mut line = String::new();
                    stream.read_line(&mut line).await.unwrap();
                    assert!(line.starts_with(method), "{line}");
                    let mut size = 0;
                    loop {
                        line.clear();
                        stream.read_line(&mut line).await.unwrap();
                        if line.trim().is_empty() {
                            break;
                        }
                        assert!(!line.to_lowercase().starts_with("authorization:"));
                        if let Some(len) = line.to_lowercase().strip_prefix("content-length:") {
                            size = len.trim().parse().unwrap();
                        }
                    }
                    let (mime, response) = if method.starts_with("GET") {
                        ("application/json", serde_json::json!({"models":[{"key":"team/model","loaded_instances":[{"config":{"context_length":window}}]}]}).to_string())
                    } else {
                        let mut body = vec![0; size];
                        stream.read_exact(&mut body).await.unwrap();
                        let request: Value = serde_json::from_slice(&body).unwrap();
                        assert_eq!(request["model"], "team/model");
                        assert_eq!(request["tools"][0]["function"]["name"], "lookup");
                        let event = serde_json::json!({"id":"chatcmpl-1","model":"team/model","choices":[{"index":0,"delta":{"role":"assistant","content":label},"finish_reason":"stop"}]});
                        (
                            "text/event-stream",
                            format!("data: {event}\n\ndata: [DONE]\n\n"),
                        )
                    };
                    stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{response}", response.len()).as_bytes()).await.unwrap();
                }
            });
            format!("http://{addr}/v1/")
        }
        let mut cfg = ProviderEndpointsConfig {
            lmstudio_url: Some(studio("desk", 8192).await),
            lmstudio_servers: BTreeMap::from([("office".into(), studio("office", 32768).await)]),
            ..Default::default()
        };
        let hub = ConnectLlmProvider::hub(&cfg, "lmstudio/team/model").unwrap();
        let mut request = ProviderRequest {
            model: String::new(),
            cached_system_prefix: String::new(),
            messages: vec![epicradle_types::Message::text(
                Role::User,
                epicradle_types::TrustLevel::TrustedUser,
                "hello",
            )],
            tools: vec![ToolDefinition {
                name: "lookup".into(),
                description: "lookup".into(),
                input_schema: serde_json::json!({"type":"object"}),
                read_only: true,
            }],
            max_tokens: 128,
            cache_affinity_key: None,
            image_blobs: BTreeMap::new(),
            response_schema: None,
        };
        for (id, label, window) in [
            ("lmstudio", "desk", 8192),
            ("lmstudio@office", "office", 32768),
        ] {
            let discovery = hub.discover_models_for_provider(id).await;
            assert_eq!(discovery.error, None);
            assert_eq!(discovery.models[0].context_window, Some(window));
            request.model = format!("{id}/team/model");
            assert_eq!(discovery.models[0].spec, request.model);
            let mut stream = hub.stream_turn(request.clone()).await.unwrap();
            let mut text = String::new();
            while let Some(delta) = stream.next().await {
                if let ProviderDelta::TextDelta(t) = delta.unwrap() {
                    text.push_str(&t);
                }
            }
            assert_eq!(text, label);
        }
        cfg.lmstudio_servers.clear();
        hub.reconfigure_providers(cfg).unwrap();
        assert!(
            matches!(hub.stream_turn(request).await, Err(RuntimeError::Provider(e)) if e.contains("lmstudio@office"))
        );
    }

    #[test]
    fn lmstudio_registers_native_endpoint_normalizes_v1_and_routes_tools() {
        let provider =
            ConnectLlmProvider::lmstudio(Some("http://127.0.0.1:1234/v1/"), "qwen/qwen4-35b-a3b")
                .expect("lmstudio client builds");

        let client = provider.client();
        let ep = client
            .endpoints()
            .get("lmstudio")
            .expect("lmstudio endpoint registered");
        assert!(ep.discovery.is_some());
        assert!(ep.lifecycle.is_some());
        assert!(!client.endpoints().contains_key("lmstudio-tools"));
        let cost = provider.estimate_cost_usd(UsageMetrics {
            input_tokens: 1_000,
            output_tokens: 500,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        });
        assert!(cost.abs() < f64::EPSILON);

        let mut plain_req = build_connectllm_chat_request(&ProviderRequest {
            model: "qwen/qwen4-35b-a3b".into(),
            cached_system_prefix: String::new(),
            messages: vec![],
            tools: vec![],
            max_tokens: 128,
            cache_affinity_key: None,
            image_blobs: BTreeMap::new(),
            response_schema: None,
        });
        let (_, plain_routing, _) = provider.resolve_routing(&mut plain_req).unwrap();
        assert!(matches!(
            plain_routing,
            RoutingPolicy::Pinned { ref endpoint, .. } if endpoint == "lmstudio"
        ));

        let mut tool_req = build_connectllm_chat_request(&ProviderRequest {
            model: "qwen/qwen4-35b-a3b".into(),
            cached_system_prefix: String::new(),
            messages: vec![],
            tools: vec![ToolDefinition {
                name: "read_file".into(),
                description: "Read file".into(),
                input_schema: serde_json::json!({ "type": "object" }),
                read_only: true,
            }],
            max_tokens: 128,
            cache_affinity_key: None,
            image_blobs: BTreeMap::new(),
            response_schema: None,
        });
        let (_, tool_routing, _) = provider.resolve_routing(&mut tool_req).unwrap();
        assert!(matches!(
            tool_routing,
            RoutingPolicy::Pinned { ref endpoint, .. } if endpoint == "lmstudio"
        ));
    }

    #[test]
    fn hub_routes_multi_provider_models_and_hot_reloads() {
        let cfg = ProviderEndpointsConfig {
            lmstudio_url: Some("http://127.0.0.1:1234/v1".into()),
            bedrock_region: Some("us-east-1".into()),
            ..ProviderEndpointsConfig::default()
        };
        let hub = ConnectLlmProvider::hub(&cfg, "lmstudio/qwen/qwen4-35b-a3b")
            .expect("multi-provider hub builds");

        let client = hub.client();
        for id in ["lmstudio", "ollama", "llamacpp", "bedrock"] {
            let entry = client.endpoints().get(id).expect("endpoint registered");
            assert!(entry.discovery.is_some(), "missing discovery on {id}");
        }
        assert!(!client.endpoints().contains_key("lmstudio-tools"));

        let mut lms_tool_req = build_connectllm_chat_request(&ProviderRequest {
            model: "lmstudio/qwen3.5-0.8b-weight-space-programming".into(),
            cached_system_prefix: String::new(),
            messages: vec![],
            tools: vec![ToolDefinition {
                name: "read_file".into(),
                description: "Read file".into(),
                input_schema: serde_json::json!({ "type": "object" }),
                read_only: true,
            }],
            max_tokens: 128,
            cache_affinity_key: None,
            image_blobs: BTreeMap::new(),
            response_schema: None,
        });
        let (_, lms_routing, _) = hub.resolve_routing(&mut lms_tool_req).unwrap();
        assert!(matches!(
            lms_routing,
            RoutingPolicy::Pinned { ref endpoint, ref model }
                if endpoint == "lmstudio"
                    && model == "qwen3.5-0.8b-weight-space-programming"
        ));

        let mut br_req = build_connectllm_chat_request(&ProviderRequest {
            model: "bedrock/us.anthropic.claude-sonnet-4-20250514-v1:0".into(),
            cached_system_prefix: String::new(),
            messages: vec![],
            tools: vec![],
            max_tokens: 128,
            cache_affinity_key: None,
            image_blobs: BTreeMap::new(),
            response_schema: None,
        });
        let (_, br_routing, _) = hub.resolve_routing(&mut br_req).unwrap();
        assert!(matches!(
            br_routing,
            RoutingPolicy::Pinned { ref endpoint, ref model }
                if endpoint == "bedrock"
                    && model == "us.anthropic.claude-sonnet-4-20250514-v1:0"
        ));

        let usage = UsageMetrics {
            input_tokens: 1_000,
            output_tokens: 500,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        };
        assert!(
            hub.estimate_cost_for_model("lmstudio/qwen/qwen4-35b-a3b", usage)
                .abs()
                < f64::EPSILON
        );
        assert!(
            hub.estimate_cost_for_model(
                "bedrock/us.anthropic.claude-sonnet-4-20250514-v1:0",
                usage
            ) > 0.0
        );

        hub.reconfigure_providers(ProviderEndpointsConfig {
            ollama_url: Some("http://127.0.0.1:11435".into()),
            ..ProviderEndpointsConfig::default()
        })
        .expect("reconfigure succeeds");
        assert!(
            hub.available_providers()
                .iter()
                .any(|p| p.id == "ollama" && p.detail == "http://127.0.0.1:11435")
        );
    }

    async fn spawn_mock_json_server(body: String) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock server");
        let addr = listener.local_addr().expect("mock addr");
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let body = body.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let _ = socket.read(&mut buf).await;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn discover_models_queries_live_local_and_cloud_endpoints_and_filters_non_chat() {
        let lmstudio_body = serde_json::json!({
            "models": [
                {
                    "key": "qwen3.5-0.8b-weight-space-programming",
                    "loaded_instances": []
                },
                {
                    "key": "qwen/qwen4-35b-a3b",
                    "quantization": "Q4_K_M",
                    "loaded_instances": [
                        { "config": { "context_length": 32768 } }
                    ]
                }
            ]
        })
        .to_string();
        let openai_body = serde_json::json!({
            "data": [
                { "id": "text-embedding-3-small", "owned_by": "openai" },
                { "id": "gpt-5", "owned_by": "openai", "created": 10 },
                { "id": "gpt-6.3-astra", "created": 30 },
                { "id": "gpt-6.2-sol", "created": 20 },
                { "id": "zzz-undated" }
            ]
        })
        .to_string();

        let lms_url = spawn_mock_json_server(lmstudio_body).await;
        let openai_base = spawn_mock_json_server(openai_body).await;
        let openai_v1 = format!("{openai_base}/v1");

        let client = ConnectLlmProvider::base_builder()
            .with_lmstudio("lmstudio", &lms_url)
            .expect("lmstudio registers")
            .with_provider("openai", Provider::OPENAI.at(&openai_v1), "test-key")
            .unwrap()
            .with_provider(
                "openai-chat",
                Provider::openai_compatible(openai_v1),
                "test-key",
            )
            .expect("openai compat registers")
            .build();

        let provider = ConnectLlmProvider::from_client(
            "connectllm-hub",
            "lmstudio",
            "lmstudio/qwen/qwen4-35b-a3b",
            client,
        );
        let models = provider.discover_models().await;
        let specs: Vec<&str> = models.iter().map(|m| m.spec.as_str()).collect();
        assert_eq!(
            specs,
            vec![
                "lmstudio/qwen/qwen4-35b-a3b",
                "lmstudio/qwen3.5-0.8b-weight-space-programming",
                "openai/gpt-6.3-astra",
                "openai/gpt-6.2-sol",
                "openai/gpt-5",
                "openai/zzz-undated",
                "openai-chat/gpt-6.3-astra",
                "openai-chat/gpt-6.2-sol",
                "openai-chat/gpt-5",
                "openai-chat/zzz-undated",
            ]
        );
        assert!(models[0].loaded);
        assert_eq!(models[0].quantization.as_deref(), Some("Q4_K_M"));
        assert_eq!(models[0].context_window, Some(32768));
        assert!(!models[1].loaded);
        assert!(!models[2].local);
    }

    #[tokio::test]
    async fn credentials_enable_provider_and_unconfigured_provider_reports_clear_error() {
        let mut creds = EpiCradleCredentials::default();
        let hub_empty = ConnectLlmProvider::hub_with_credentials(
            &ProviderEndpointsConfig::default(),
            &creds,
            "",
        )
        .expect("empty hub builds");

        if std::env::var_os("ANTHROPIC_API_KEY").is_none() {
            let res = hub_empty.discover_models_for_provider("anthropic").await;
            assert_eq!(res.models, [] as [epicradle_types::DiscoveredModel; 0]);
            let err = res.error.expect("explicit error when unconfigured");
            assert!(err.contains("ANTHROPIC_API_KEY"));
        }

        creds.set("anthropic", Some("sk-ant-test-key".into()));
        hub_empty
            .reconfigure_credentials(creds)
            .expect("reconfigure_credentials succeeds");
        let ant_info = hub_empty
            .available_providers()
            .into_iter()
            .find(|p| p.id == "anthropic")
            .expect("anthropic entry");
        assert!(ant_info.configured);
        assert!(hub_empty.client().endpoints().contains_key("anthropic"));
    }

    #[tokio::test]
    async fn deferred_keys_coalesce_roles_aliases_and_concurrent_switches() {
        let hub = ConnectLlmProvider::hub(&ProviderEndpointsConfig::default(), "openai-chat/test")
            .unwrap();
        // Control source metadata without mutating process-wide environment variables.
        for p in &mut write(&hub.state).providers {
            p.credential_source = Some(if p.id == "gemini" { "env" } else { "none" }.into());
        }
        let reads = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = reads.clone();
        hub.defer_keys(move |id| {
            lock(&seen).push(id.to_owned());
            (id != "groq").then(|| "test-only".to_owned())
        });
        hub.load_selected(&["lmstudio".into(), "gemini".into(), "unknown".into()])
            .unwrap();
        assert!(lock(&reads).is_empty());
        hub.load_selected(&["openai-chat".into(), "openai".into(), "openai".into()])
            .unwrap();
        assert_eq!(*lock(&reads), ["openai"]);
        assert!(hub.client().endpoints().contains_key("openai-chat"));
        hub.reconfigure_providers(ProviderEndpointsConfig::default())
            .unwrap();
        let peer = hub.clone();
        let (a, b) = tokio::join!(
            hub.ensure_provider("anthropic".into()),
            peer.ensure_provider("anthropic".into())
        );
        a.unwrap();
        b.unwrap();
        assert!(hub.client().endpoints().contains_key("anthropic"));
        hub.ensure_provider("groq".into()).await.unwrap();
        hub.ensure_provider("groq".into()).await.unwrap();
        hub.reconfigure_credentials(EpiCradleCredentials::default())
            .unwrap();
        hub.ensure_provider("deepseek".into()).await.unwrap();
        assert_eq!(*lock(&reads), ["openai", "anthropic", "groq"]);
    }

    #[tokio::test]
    async fn deferred_keys_do_not_overwrite_an_interactive_replacement() {
        let hub = ConnectLlmProvider::hub(&ProviderEndpointsConfig::default(), "").unwrap();
        for p in &mut write(&hub.state).providers {
            p.credential_source = None;
        }
        let (started, waiting) = tokio::sync::oneshot::channel();
        let started = std::sync::Mutex::new(Some(started));
        let (release, resume) = std::sync::mpsc::channel();
        hub.defer_keys(move |_| {
            lock(&started).take().unwrap().send(()).unwrap();
            resume.recv_timeout(Duration::from_secs(5)).unwrap();
            Some("old".into())
        });
        let peer = hub.clone();
        let request = tokio::spawn(async move { peer.ensure_provider("openai".into()).await });
        waiting.await.unwrap();
        hub.set_session_key("openai-chat", "replacement".into())
            .unwrap();
        release.send(()).unwrap();
        request.await.unwrap().unwrap();
        hub.ensure_provider("openai".into()).await.unwrap();
        assert_eq!(
            read(&hub.state).credentials.get("openai"),
            Some("replacement")
        );
    }

    #[test]
    fn multimodal_images_and_output_schema_translate_losslessly() {
        let img_bytes = b"\x89PNG\r\n\x1a\nmock-png".to_vec();
        let hash = epicradle_types::BlobHash::digest(&img_bytes);
        let call_id = ToolCallId::new();
        let schema = serde_json::json!({
            "type": "object",
            "properties": { "ok": { "type": "boolean" } },
            "required": ["ok"]
        });

        let mut blobs = BTreeMap::new();
        blobs.insert(hash.clone(), img_bytes);

        let req = ProviderRequest {
            model: "openai/gpt-5".into(),
            cached_system_prefix: String::new(),
            messages: vec![
                epicradle_types::Message {
                    role: Role::User,
                    trust: epicradle_types::TrustLevel::TrustedUser,
                    content: vec![
                        ContentBlock::text("Inspect screenshot 👀"),
                        ContentBlock::ImageRef {
                            blob_hash: hash.clone(),
                            mime_type: "image/png".into(),
                            alt: "shot.png".into(),
                        },
                    ],
                },
                epicradle_types::Message {
                    role: Role::Assistant,
                    trust: epicradle_types::TrustLevel::TrustedSystem,
                    content: vec![ContentBlock::ToolUse {
                        call: ToolCall::new(
                            call_id,
                            "read_file",
                            serde_json::json!({ "path": "shot.png" }),
                        ),
                    }],
                },
                epicradle_types::Message {
                    role: Role::Tool,
                    trust: epicradle_types::TrustLevel::WorkspaceData,
                    content: vec![ContentBlock::ToolResult {
                        call_id,
                        output: epicradle_types::ToolOutput::ok("[Image]").with_images(vec![
                            epicradle_types::ImageAttachment {
                                blob_hash: hash,
                                mime_type: "image/png".into(),
                                alt: "shot.png".into(),
                            },
                        ]),
                    }],
                },
            ],
            tools: vec![],
            max_tokens: 256,
            cache_affinity_key: None,
            image_blobs: blobs,
            response_schema: Some(schema.clone()),
        };
        let chat_req = build_connectllm_chat_request(&req);
        assert_eq!(
            crate::compaction::estimate_request(
                &req.cached_system_prefix,
                &req.messages,
                &req.tools,
                req.response_schema.as_ref()
            ),
            connectllm::engine::estimate_chat_input_tokens(&chat_req)
        );

        assert!(matches!(
            chat_req.response_format,
            Some(ResponseFormat::JsonSchema { strict: true, .. })
        ));
        assert!(matches!(
            &chat_req.messages[0].content[1],
            ConnectBlock::Media {
                kind: MediaKind::Image,
                source: MediaSource::Bytes { mime_type, .. },
                ..
            } if mime_type == "image/png"
        ));
        assert!(matches!(
            &chat_req.messages[2].content[0],
            ConnectBlock::ToolResult { content, .. }
                if content.len() == 2 && matches!(
                    &content[1],
                    ToolResultContent::Media { kind: MediaKind::Image, .. }
                )
        ));
    }

    #[test]
    fn the_conversation_tail_and_the_previous_tail_carry_cache_breakpoints() {
        let req = |n: usize| {
            let mut messages = Vec::new();
            for i in 0..n {
                messages.push(epicradle_types::Message::text(
                    Role::User,
                    epicradle_types::TrustLevel::TrustedUser,
                    format!("question {i}"),
                ));
                if i + 1 < n {
                    messages.push(epicradle_types::Message::text(
                        Role::Assistant,
                        epicradle_types::TrustLevel::WorkspaceData,
                        format!("answer {i}"),
                    ));
                }
            }
            ProviderRequest {
                model: "anthropic/claude-sonnet-5-5".into(),
                cached_system_prefix: "system".into(),
                messages,
                tools: vec![ToolDefinition {
                    name: "t".into(),
                    description: "d".into(),
                    input_schema: serde_json::json!({"type": "object"}),
                    read_only: true,
                }],
                max_tokens: 256,
                cache_affinity_key: None,
                image_blobs: BTreeMap::new(),
                response_schema: None,
            }
        };
        let marked = |chat: &ChatRequest| {
            chat.messages
                .iter()
                .enumerate()
                .filter(|(_, m)| {
                    matches!(
                        m.content.last(),
                        Some(ConnectBlock::Text {
                            cache_control: Some(_),
                            ..
                        })
                    )
                })
                .map(|(i, _)| i)
                .collect::<Vec<_>>()
        };
        // System (0), then user/assistant pairs: the last user message is index 5 and the one
        // before the last assistant turn is index 3.
        let chat = build_connectllm_chat_request(&req(3));
        assert_eq!(chat.messages.len(), 6);
        assert_eq!(marked(&chat), vec![0, 3, 5]);
        // The stable prefix lasts an hour and the conversation five minutes.
        let ttl = |m: &ConnectMessage| match m.content.last() {
            Some(ConnectBlock::Text {
                cache_control: Some(c),
                ..
            }) => c.ttl,
            other => panic!("{other:?}"),
        };
        assert_eq!(ttl(&chat.messages[0]), CacheControl::ephemeral_1h().ttl);
        assert_eq!(ttl(&chat.messages[3]), CacheControl::ephemeral_5m().ttl);
        assert_eq!(ttl(&chat.messages[5]), CacheControl::ephemeral_5m().ttl);
        assert_eq!(
            chat.tools
                .last()
                .unwrap()
                .cache_control
                .as_ref()
                .unwrap()
                .ttl,
            CacheControl::ephemeral_1h().ttl
        );
        // The first request has one user message: only the system prompt and it are marked.
        let first = build_connectllm_chat_request(&req(1));
        assert_eq!(marked(&first), vec![0, 1]);
    }

    #[test]
    fn model_settings_reach_the_request() {
        let mut chat = ChatRequest::new("claude-sonnet-5-5", Vec::new());
        let mut settings = epicradle_types::ModelSettings::default();
        apply_model_settings(&mut chat, &settings);
        assert!(chat.reasoning.is_none() && chat.builtin_tools.is_empty());

        for (key, value) in [
            ("effort", "xhigh"),
            ("speed", "fast"),
            ("service_tier", "standard_only"),
            ("inference_geo", "us"),
            ("verbosity", "low"),
            ("web_search", "on"),
            ("web_fetch", "on"),
            ("code_execution", "on"),
            ("refusal_fallback", "default"),
        ] {
            settings.set(key, value).unwrap();
        }
        apply_model_settings(&mut chat, &settings);
        let reasoning = chat.reasoning.as_ref().unwrap();
        assert_eq!(reasoning.effort, Some(ReasoningEffort::XHigh));
        assert_eq!(reasoning.include_thoughts, Some(true));
        assert_eq!(chat.speed.as_deref(), Some("fast"));
        assert_eq!(chat.service_tier.as_deref(), Some("standard_only"));
        assert_eq!(chat.inference_geo.as_deref(), Some("us"));
        assert_eq!(chat.verbosity, Some(connectllm::core::Verbosity::Low));
        let names: Vec<_> = chat
            .builtin_tools
            .iter()
            .map(connectllm::core::BuiltinTool::name)
            .collect();
        assert_eq!(names, ["web_search", "web_fetch", "code_execution"]);
        assert_eq!(
            chat.refusal_fallbacks,
            Some(connectllm::core::RefusalFallbacks::Default)
        );

        // Effort `none` turns thinking off and does not ask for thoughts.
        let mut off = ChatRequest::new("claude-sonnet-5-5", Vec::new());
        let mut none = epicradle_types::ModelSettings::default();
        none.set("effort", "none").unwrap();
        apply_model_settings(&mut off, &none);
        let reasoning = off.reasoning.unwrap();
        assert_eq!(reasoning.effort, Some(ReasoningEffort::None));
        assert_eq!(reasoning.include_thoughts, None);
    }

    #[test]
    fn a_provider_run_tool_replaces_the_function_tool_of_the_same_name() {
        let tools = || {
            ["web_search", "web_fetch", "shell"]
                .map(|name| {
                    connectllm::core::ToolDefinition::new(
                        name,
                        serde_json::json!({"type": "object"}),
                    )
                })
                .to_vec()
        };
        let names = |chat: &ChatRequest| -> Vec<String> {
            chat.tools.iter().map(|tool| tool.name.clone()).collect()
        };
        let mut chat = ChatRequest::new("claude-sonnet-5-5", Vec::new()).with_tools(tools());
        apply_model_settings(&mut chat, &epicradle_types::ModelSettings::default());
        assert_eq!(names(&chat), ["web_search", "web_fetch", "shell"]);

        let mut settings = epicradle_types::ModelSettings::default();
        settings.set("web_search", "on").unwrap();
        let mut chat = ChatRequest::new("claude-sonnet-5-5", Vec::new()).with_tools(tools());
        apply_model_settings(&mut chat, &settings);
        assert_eq!(names(&chat), ["web_fetch", "shell"]);

        settings.set("web_fetch", "on").unwrap();
        let mut chat = ChatRequest::new("claude-sonnet-5-5", Vec::new()).with_tools(tools());
        apply_model_settings(&mut chat, &settings);
        assert_eq!(names(&chat), ["shell"]);
    }

    #[test]
    fn a_budget_refusal_is_not_called_a_provider_quota_error() {
        use connectllm::core::LlmError;
        let refused = plain_provider_error(&LlmError::budget_exceeded(
            "this call is estimated at 340610 microdollars, over its cap of 250000",
        ))
        .unwrap();
        assert!(
            refused.contains("stopped before it was sent")
                && refused.contains("--budget-usd")
                && !refused.contains("out of quota")
                && refused.contains("340610"),
            "{refused}"
        );
        let billing = plain_provider_error(&LlmError::QuotaExceeded {
            message: "credit balance too low".into(),
            provenance: Box::new(connectllm::core::ErrorProvenance::for_endpoint("anthropic")),
        })
        .unwrap();
        assert!(
            billing.contains("out of quota") && billing.contains("credit balance too low"),
            "{billing}"
        );
    }

    #[test]
    fn a_nearly_used_up_rate_limit_is_a_notice_and_a_roomy_one_is_not() {
        let window = |remaining: u64, resets_in_ms: u64| {
            let mut window = connectllm::core::RateLimitWindow::default();
            window.limit = Some(50);
            window.remaining = Some(remaining);
            window.resets_in_ms = Some(resets_in_ms);
            window
        };
        let meta_with = |remaining: u64| {
            let mut limits = connectllm::core::RateLimits::default();
            limits.requests = Some(window(remaining, 11_200));
            let mut meta = connectllm::core::ResponseMeta::default();
            meta.rate_limits = Some(limits);
            meta
        };
        let near = end_notices(ConnectFinishReason::Stop, &meta_with(4));
        assert_eq!(near.len(), 1);
        assert!(near[0].1, "shown once a session");
        assert!(
            near[0].0.contains("`requests` rate limit")
                && near[0].0.contains("4 of 50 left")
                && near[0].0.contains("12 seconds"),
            "{}",
            near[0].0
        );
        assert_eq!(
            end_notices(ConnectFinishReason::Stop, &meta_with(40)),
            Vec::new()
        );

        let usage = observe_usage_for_test(&meta_with(4));
        let limit = usage.rate_limit.expect("recorded");
        assert_eq!(
            (limit.bucket.as_str(), limit.remaining, limit.resets_in_ms),
            ("requests", Some(4), Some(11_200))
        );
    }

    fn observe_usage_for_test(
        meta: &connectllm::core::ResponseMeta,
    ) -> epicradle_types::events::ProviderUsage {
        let context = ProviderCallContext::new(None);
        let mut usage = ConnectUsage::default();
        usage.input_tokens = 10;
        usage.output_tokens = 5;
        usage.reported = true;
        observe_usage(&context, &usage, Some(meta)).expect("usage");
        lock(&context.observed).take().expect("details").1
    }

    #[test]
    fn a_refusal_a_fallback_and_warnings_become_notices() {
        let mut meta = connectllm::core::ResponseMeta::default();
        meta.resolved_model = "claude-sonnet-5-5".into();
        meta.stop_details = Some(serde_json::json!({
            "category": "cyber",
            "explanation": "This request looked like it could cause harm."
        }));
        meta.warnings = vec!["Anthropic Messages has no verbosity setting; dropped".into()];
        let notices = end_notices(ConnectFinishReason::Refusal, &meta);
        assert_eq!(notices.len(), 2);
        let (refusal, once) = &notices[0];
        assert!(!once);
        assert!(
            refusal.contains("`claude-sonnet-5-5` declined")
                && refusal.contains("could cause harm")
                && refusal.contains("category: cyber")
                && refusal.contains("refusal_fallback"),
            "{refusal}"
        );
        assert_eq!(
            notices[1],
            (
                "Anthropic Messages has no verbosity setting; dropped".to_owned(),
                true
            )
        );
        assert_eq!(
            end_notices(
                ConnectFinishReason::Stop,
                &connectllm::core::ResponseMeta::default()
            ),
            Vec::new()
        );

        meta.served_by_fallback = true;
        meta.resolved_model = "claude-opus-5-5".into();
        let notices = end_notices(ConnectFinishReason::Stop, &meta);
        assert!(
            notices[0].0.contains("`claude-opus-5-5` , answered")
                || notices[0].0.contains("`claude-opus-5-5`")
        );
    }

    #[test]
    fn provider_run_tools_are_named_for_the_person() {
        let search = serde_json::json!({
            "type": "server_tool_use", "name": "web_search",
            "input": {"query": "rust 1.100 release notes"}
        });
        assert_eq!(
            server_tool_note(&search).as_deref(),
            Some("Searching the web: rust 1.100 release notes")
        );
        let fetch = serde_json::json!({
            "type": "server_tool_use", "name": "web_fetch",
            "input": {"url": "https://example.com/a"}
        });
        assert_eq!(
            server_tool_note(&fetch).as_deref(),
            Some("Fetching https://example.com/a")
        );
        let code =
            serde_json::json!({"type": "server_tool_use", "name": "code_execution", "input": {}});
        assert!(server_tool_note(&code).unwrap().contains("sandbox"));
        // A result block, or a tool call of ours, says nothing.
        assert_eq!(
            server_tool_note(&serde_json::json!({"type": "web_search_tool_result"})),
            None
        );
    }
}
