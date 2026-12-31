//! Streaming LLM provider abstraction (`MockProvider`, `AnthropicProvider`, `OpenAiCompatProvider`, `GeminiProvider`).

use epicradle_types::sync::lock;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;

const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
const MAX_TOOL_CALLS_PER_TURN: usize = 64;
const MAX_TOOL_ARGS_BYTES: usize = 1024 * 1024;

fn build_provider_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .read_timeout(Duration::from_secs(120))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

async fn read_bounded_error_body(mut resp: reqwest::Response, max_bytes: usize) -> String {
    let mut buf = Vec::new();
    while let Ok(Some(chunk)) = resp.chunk().await {
        let remaining = max_bytes.saturating_sub(buf.len());
        if remaining == 0 {
            break;
        }
        let take = chunk.len().min(remaining);
        buf.extend_from_slice(&chunk[..take]);
        if chunk.len() > remaining {
            break;
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

use epicradle_types::{
    BlobHash, ContentBlock, DiscoveredModel, EpiCradleCredentials, FinishReason, Message,
    ProviderDiscoveryResult, ProviderEndpointsConfig, ProviderInfo, Role, ToolCall, ToolCallId,
    ToolDefinition, UsageMetrics,
};
use eventsource_stream2::Eventsource;
use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use crate::error::RuntimeError;

/// Normalize explicit provider selections, keeping the first occurrence of each endpoint.
pub fn provider_ids(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    names
        .into_iter()
        .map(|name| {
            crate::connectllm_provider::canonical_provider(&name.trim().to_ascii_lowercase())
                .to_owned()
        })
        .filter(|id| !id.is_empty() && seen.insert(id.clone()))
        .collect()
}

/// Discover selected endpoints concurrently, preserving request order and partial results.
pub async fn discover_selected<'a, F, Fut>(
    providers: &'a [String],
    discover: F,
) -> (Vec<DiscoveredModel>, Option<String>)
where
    F: Fn(&'a str) -> Fut,
    Fut: Future<Output = ProviderDiscoveryResult>,
{
    let mut models = Vec::new();
    let mut errors = Vec::new();
    // The two built-in routes use the same account and /models catalog.
    let shared =
        providers.iter().any(|p| p == "openai") && providers.iter().any(|p| p == "openai-chat");
    let requests = providers
        .iter()
        .filter(|id| !shared || *id != "openai-chat")
        .map(String::as_str)
        .map(discover);
    let mut results = futures::future::join_all(requests).await;
    if shared
        && let Some(source) = results.iter().find(|r| r.provider == "openai")
        && let Some(index) = providers.iter().position(|p| p == "openai-chat")
    {
        let mut chat = source.clone();
        chat.provider = "openai-chat".into();
        for model in &mut chat.models {
            model.provider.clone_from(&chat.provider);
            model.spec = format!("openai-chat/{}", model.model);
        }
        results.insert(index, chat);
    }
    for result in results {
        models.extend(result.models);
        if let Some(error) = result.error {
            errors.push(if providers.len() == 1 {
                error
            } else {
                format!("{}: {error}", result.provider)
            });
        }
    }
    (models, (!errors.is_empty()).then(|| errors.join("\n")))
}

// eventsource-stream2 recognizes a BOM only in the first nonempty chunk.
// Reassemble a split prefix and let the parser consume exactly one BOM.
fn provider_events<E>(
    chunks: impl futures::Stream<Item = Result<bytes::Bytes, E>>,
) -> impl futures::Stream<
    Item = Result<eventsource_stream2::Event, eventsource_stream2::EventStreamError<E>>,
> {
    const BOM: &[u8] = b"\xef\xbb\xbf";
    let mut prefix_len = 0;
    let mut started = false;
    chunks
        .map(move |chunk| {
            let chunk = chunk?;
            if started {
                return Ok(chunk);
            }
            let remaining = &BOM[prefix_len..];
            if chunk.len() < remaining.len() && remaining.starts_with(&chunk) {
                prefix_len += chunk.len();
                return Ok(bytes::Bytes::new());
            }
            started = true;
            if prefix_len == 0 {
                return Ok(chunk);
            }
            let mut first = bytes::BytesMut::with_capacity(prefix_len + chunk.len());
            first.extend_from_slice(&BOM[..prefix_len]);
            first.extend_from_slice(&chunk);
            Ok(first.freeze())
        })
        .eventsource()
}

/// Future returning an opened provider delta stream.
pub type ProviderFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ProviderStream, RuntimeError>> + Send + 'a>>;

/// Stream of incremental model deltas for one completion request.
pub type ProviderStream = BoxStream<'static, Result<ProviderDelta, RuntimeError>>;

/// Incremental event emitted while streaming an assistant turn.
#[derive(Debug, Clone, PartialEq)]
pub enum ProviderDelta {
    /// Incremental visible assistant text.
    TextDelta(String),
    /// A new text block opens. Text deltas that follow belong to it, so two text blocks the
    /// provider streamed one after the other stay two blocks. A provider that never sends this
    /// has its adjacent text deltas joined into one block.
    TextBlockStart {
        /// Provider fields of the block that epiCradle does not model, unchanged.
        extra: serde_json::Map<String, Value>,
        /// Fields of the provider item holding the text, as far as they are known when it opens.
        provider_item: serde_json::Map<String, Value>,
    },
    /// Later fields of the provider item holding the text block streamed last (its final
    /// `status`, say). They replace earlier values of the same name.
    TextItem(serde_json::Map<String, Value>),
    /// A source the text block streamed last cites, as the issuing protocol's own JSON object.
    TextCitation(Value),
    /// Incremental internal reasoning / thinking trace.
    ThinkingDelta(String),
    /// Incremental text of one part of the provider's reasoning summary (`OpenAI` Responses).
    /// An empty delta opens the part. Parts stay apart and go back part for part.
    ReasoningSummaryDelta {
        /// The summary part this text extends, counted from zero.
        part: usize,
        /// The text.
        text: String,
    },
    /// Provider signature closing the reasoning block streamed just before it.
    ///
    /// Keep it with that block's text and send it back on the next request.
    ReasoningSignature {
        /// The signed token, exactly as received.
        token: epicradle_types::ProviderToken,
        /// `true` for redacted reasoning, where the token is the whole block.
        redacted: bool,
        /// `true` when the token signs the thinking streamed just before it. `false` when it
        /// stands alone (Gemini signs a text part or a call in its own slot), so it keeps its
        /// own position and the thinking stays unsigned.
        attaches_to_thinking: bool,
    },
    /// Server-side context compaction item to replay verbatim.
    Compaction(epicradle_types::ProviderToken),
    /// Provider-native block (server tool call or result) to replay verbatim.
    OpaqueBlock {
        /// Protocol that produced the block.
        provider: String,
        /// The block exactly as received.
        item: Value,
    },
    /// Something the person should know that is not part of the answer: a refusal and why, a
    /// setting the provider ignored, a provider-run tool at work.
    Notice {
        message: String,
        /// Say it once per session. For a message that would repeat on every request.
        once: bool,
    },
    /// The provider paused a long turn it was running tools for (`pause_turn`). The reply so
    /// far is kept and the request is sent again to let it go on.
    PauseTurn,
    /// Completed tool invocation request emitted by the model.
    ToolUse(ToolCall),
    /// Provider-reported token & cache accounting.
    Usage(UsageMetrics),
    /// Stream finished with reason.
    Done(FinishReason),
}

/// Request handed to an [`LlmProvider`].
#[derive(Debug, Clone)]
pub struct ProviderRequest {
    /// Model identifier override.
    pub model: String,
    /// Immutable KV-cache-friendly system prefix (`c1..c4` + compact index).
    pub cached_system_prefix: String,
    /// Conversation messages (including dynamic context chunks and tool observations).
    pub messages: Vec<Message>,
    /// Deterministic sorted tool definitions.
    pub tools: Vec<ToolDefinition>,
    /// Maximum output tokens to request.
    pub max_tokens: u32,
    /// Optional prompt/prefix cache affinity hash for KV-cache-sticky routing (`prompt_cache_key`).
    pub cache_affinity_key: Option<String>,
    /// Hydrated raw bytes for [`ContentBlock::ImageRef`] / [`epicradle_types::ToolOutput::images`].
    pub image_blobs: BTreeMap<BlobHash, Vec<u8>>,
    /// Optional structured JSON Schema enforced via `connectllm` (`ResponseFormat::JsonSchema`).
    pub response_schema: Option<Value>,
}

/// Kernel admission context. SDK adapters may retain richer usage than the
/// portable delta stream provides, even when the receiver is interrupted.
#[derive(Clone)]
pub struct ProviderCallContext {
    pub request_id: epicradle_types::EventId,
    pub budget_cap_microdollars: Option<u64>,
    /// Ask the provider to drop thinking blocks that fail its prefix check instead of failing
    /// the request. Set for the rest of a session after the provider rejected one.
    pub drop_mismatched_thinking: bool,
    /// Ask the model not to call a tool in this reply (the last reply of a turn that reached its
    /// step limit). The tools stay in the request, so the cached prefix is unchanged.
    pub forbid_tool_calls: bool,
    /// How the model is called for this request: effort, speed, tier, geography, verbosity and
    /// provider-run tools.
    pub settings: epicradle_types::ModelSettings,
    pub(crate) billing: Option<crate::accounting::Billing>,
    pub(crate) observed: Arc<Mutex<Option<(UsageMetrics, epicradle_types::events::ProviderUsage)>>>,
}
impl ProviderCallContext {
    pub fn new(budget_cap_microdollars: Option<u64>) -> Self {
        Self {
            request_id: epicradle_types::EventId::new(),
            budget_cap_microdollars,
            drop_mismatched_thinking: false,
            forbid_tool_calls: false,
            settings: epicradle_types::ModelSettings::default(),
            billing: None,
            observed: Arc::default(),
        }
    }
}

/// Unified streaming provider interface.
pub trait LlmProvider: Send + Sync {
    /// Human-readable provider backend name.
    fn name(&self) -> &'static str;

    /// Default model identifier configured on this provider.
    fn model(&self) -> &str;

    /// Qualifies a model with its routing endpoint when known.
    fn model_spec(&self, model: &str) -> String {
        model.to_owned()
    }

    /// Whether `model` checks each thinking block against everything sent before it (`system`,
    /// `tools` and earlier messages). On such a model a change to already-sent content makes
    /// the thinking after it invalid. Unknown models answer `false`.
    fn preserved_thinking(&self, _model: &str) -> bool {
        false
    }

    /// Estimates USD cost for `usage` using provider-specific pricing.
    fn estimate_cost_usd(&self, usage: UsageMetrics) -> f64;

    /// Estimates USD cost for `usage` billed against an explicit `model` spec (`<provider>/<model>`).
    fn estimate_cost_for_model(&self, _model: &str, usage: UsageMetrics) -> f64 {
        self.estimate_cost_usd(usage)
    }

    /// Returns availability metadata for all providers supported by this backend.
    fn available_providers(&self) -> Vec<ProviderInfo> {
        Vec::new()
    }

    /// Discovers live available chat models across local and cloud `connectllm` endpoints.
    fn discover_models(&self) -> Pin<Box<dyn Future<Output = Vec<DiscoveredModel>> + Send + '_>> {
        Box::pin(async { Vec::new() })
    }

    /// Discovers live chat models for one specific provider endpoint, returning an explicit
    /// error message when unconfigured or unreachable.
    fn discover_models_for_provider(
        &self,
        provider_id: &str,
    ) -> Pin<Box<dyn Future<Output = ProviderDiscoveryResult> + Send + '_>> {
        let target = provider_id.trim().to_ascii_lowercase();
        let fut = self.discover_models();
        Box::pin(async move {
            let models: Vec<DiscoveredModel> = fut
                .await
                .into_iter()
                .filter(|m| m.provider.eq_ignore_ascii_case(&target))
                .collect();
            let error = models
                .is_empty()
                .then(|| format!("Unable to find models for provider `{target}`"));
            ProviderDiscoveryResult {
                provider: target,
                models,
                error,
            }
        })
    }

    /// Hot-reloads provider endpoints / regions without restarting running kernels.
    fn reconfigure_providers(
        &self,
        _endpoints: ProviderEndpointsConfig,
    ) -> Result<(), RuntimeError> {
        Ok(())
    }

    /// Hot-reloads stored API keys without restarting running kernels.
    fn reconfigure_credentials(
        &self,
        _credentials: EpiCradleCredentials,
    ) -> Result<(), RuntimeError> {
        Ok(())
    }

    /// Optional provider-side admission in addition to the kernel circuit breaker.
    fn stream_with_context(
        &self,
        req: ProviderRequest,
        _context: ProviderCallContext,
    ) -> ProviderFuture<'_> {
        self.stream_turn(req)
    }

    /// Initiates a streaming completion request.
    fn stream_turn(&self, req: ProviderRequest) -> ProviderFuture<'_>;
}

/// Deterministic mock provider supporting scripted test turns and interactive `--demo` mode.
#[derive(Debug, Clone)]
pub struct MockProvider {
    model: String,
    scripted: Arc<Mutex<Option<VecDeque<Vec<ProviderDelta>>>>>,
}

impl MockProvider {
    /// Creates an intelligent demo provider that explores the workspace via real tools.
    pub fn demo() -> Self {
        Self {
            model: "epicradle-mock-demo".into(),
            scripted: Arc::new(Mutex::new(None)),
        }
    }

    /// Creates a deterministic scripted provider for unit/integration tests.
    pub fn scripted(turns: Vec<Vec<ProviderDelta>>) -> Self {
        Self {
            model: "epicradle-mock-test".into(),
            scripted: Arc::new(Mutex::new(Some(VecDeque::from(turns)))),
        }
    }
}

impl LlmProvider for MockProvider {
    fn name(&self) -> &'static str {
        "mock"
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn estimate_cost_usd(&self, usage: UsageMetrics) -> f64 {
        usage.estimate_usd(3.0, 15.0, 0.30)
    }

    fn stream_turn(&self, req: ProviderRequest) -> ProviderFuture<'_> {
        let scripted = self.scripted.clone();
        Box::pin(async move {
            if let Some(deltas) = lock(&scripted).as_mut().and_then(VecDeque::pop_front) {
                let (tx, rx) = mpsc::channel(32);
                tokio::spawn(async move {
                    for delta in deltas {
                        if tx.send(Ok(delta)).await.is_err() {
                            break;
                        }
                    }
                });
                return Ok(ReceiverStream::new(rx).boxed());
            }

            // The offline demo answers a planning request with a small fixed plan, so the
            // planner can be tried without a model.
            if req.response_schema.is_some()
                && req
                    .cached_system_prefix
                    .starts_with("You plan engineering work")
            {
                let plan = json!({
                    "title": "Demo plan",
                    "tasks": [
                        { "id": "investigate", "title": "Investigate the goal", "role": "researcher",
                          "prompt": "Read the code that the goal touches and report what must change.", "depends_on": [] },
                        { "id": "implement", "title": "Make the change", "role": "coder",
                          "prompt": "Make the change the investigation found.", "depends_on": ["investigate"] },
                        { "id": "review", "title": "Review the change", "role": "reviewer",
                          "prompt": "Review the change for mistakes without editing it.", "depends_on": ["implement"] },
                        { "id": "verify", "title": "Check the result", "role": "verifier",
                          "prompt": "Run the tests and report whether the change works.", "depends_on": ["implement"] }
                    ]
                });
                let deltas = vec![
                    ProviderDelta::TextDelta(plan.to_string()),
                    ProviderDelta::Done(FinishReason::Stop),
                ];
                let (tx, rx) = mpsc::channel(4);
                tokio::spawn(async move {
                    for delta in deltas {
                        if tx.send(Ok(delta)).await.is_err() {
                            break;
                        }
                    }
                });
                return Ok(ReceiverStream::new(rx).boxed());
            }

            // Interactive demo state machine:
            // Step 1: If no tool result yet in current user turn, inspect workspace with `list_dir` + `read_file`.
            // Step 2: Summarize observed workspace files & respond to user prompt.
            let last_user_idx = req
                .messages
                .iter()
                .rposition(|m| {
                    m.role == Role::User && m.trust == epicradle_types::TrustLevel::TrustedUser
                })
                .unwrap_or(0);
            let turn_msgs = &req.messages[last_user_idx..];
            let has_tool_result = turn_msgs.iter().any(|m| {
                m.content
                    .iter()
                    .any(|b| matches!(b, ContentBlock::ToolResult { .. }))
            });
            let last_prompt = req
                .messages
                .get(last_user_idx)
                .map_or_default(Message::joined_text);
            let mut observed_summary = String::new();
            for msg in turn_msgs {
                for block in &msg.content {
                    if let ContentBlock::ToolResult { output, .. } = block {
                        let preview: String = output
                            .content
                            .lines()
                            .take(6)
                            .collect::<Vec<_>>()
                            .join("\n");
                        observed_summary.push_str(&preview);
                        observed_summary.push('\n');
                    }
                }
            }

            let (tx, rx) = mpsc::channel(64);
            tokio::spawn(async move {
                if !has_tool_result {
                    let _ = tx
                        .send(Ok(ProviderDelta::ThinkingDelta(
                            "Planning workspace inspection while preserving KV prefix cache...\n"
                                .into(),
                        )))
                        .await;
                    tokio::time::sleep(std::time::Duration::from_millis(25)).await;

                    let lower_prompt = last_prompt.to_lowercase();
                    if lower_prompt.contains("repo map")
                        || lower_prompt.contains("repomap")
                        || lower_prompt.contains("symbols")
                    {
                        let _ = tx
                            .send(Ok(ProviderDelta::ToolUse(ToolCall::new(
                                ToolCallId::new(),
                                "repo_map",
                                json!({ "max_tokens": 900 }),
                            ))))
                            .await;
                    } else if lower_prompt.contains("mcp") {
                        let _ = tx
                            .send(Ok(ProviderDelta::ToolUse(ToolCall::new(
                                ToolCallId::new(),
                                "mcp_search",
                                json!({ "query": "" }),
                            ))))
                            .await;
                    } else if lower_prompt.contains(".env")
                        || lower_prompt.contains("secret")
                        || lower_prompt.contains("cedar")
                    {
                        let _ = tx
                            .send(Ok(ProviderDelta::ToolUse(ToolCall::new(
                                ToolCallId::new(),
                                "read_file",
                                json!({ "path": ".env" }),
                            ))))
                            .await;
                    } else if lower_prompt.contains("write")
                        || lower_prompt.contains("create")
                        || lower_prompt.contains("demo note")
                    {
                        let _ = tx
                            .send(Ok(ProviderDelta::ToolUse(ToolCall::new(
                                ToolCallId::new(),
                                "write_file",
                                json!({
                                    "path": "EPICRADLE_DEMO_NOTE.md",
                                    "content": "# epiCradle Demo Note\n\nGenerated via capability-gated tool call.\n"
                                }),
                            ))))
                            .await;
                    } else {
                        let _ = tx
                            .send(Ok(ProviderDelta::ToolUse(ToolCall::new(
                                ToolCallId::new(),
                                "list_dir",
                                json!({ "path": "." }),
                            ))))
                            .await;
                        let _ = tx
                            .send(Ok(ProviderDelta::ToolUse(ToolCall::new(
                                ToolCallId::new(),
                                "read_file",
                                json!({ "path": "Cargo.toml", "start_line": 1, "end_line": 40 }),
                            ))))
                            .await;
                    }
                    let _ = tx
                        .send(Ok(ProviderDelta::Usage(UsageMetrics {
                            input_tokens: 420,
                            output_tokens: 68,
                            cache_read_tokens: 1800,
                            cache_write_tokens: 0,
                        })))
                        .await;
                    let _ = tx
                        .send(Ok(ProviderDelta::Done(FinishReason::ToolUse)))
                        .await;
                    return;
                }

                let response = format!(
                    "### epiCradle Demo Summary\n\n\
                     Prompt: `{}`\n\n\
                     Observed tool output:\n```\n{}\n```\n\
                     Try clicking **Diffs** / **Policy** / **Events** in the Inspector, or press `Ctrl+G` to toggle Raw mode.",
                    last_prompt.trim(),
                    observed_summary.trim()
                );

                for chunk in response.as_bytes().chunks(28) {
                    let s = String::from_utf8_lossy(chunk).into_owned();
                    if tx.send(Ok(ProviderDelta::TextDelta(s))).await.is_err() {
                        return;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(8)).await;
                }
                let _ = tx
                    .send(Ok(ProviderDelta::Usage(UsageMetrics {
                        input_tokens: 240,
                        output_tokens: 112,
                        cache_read_tokens: 2220,
                        cache_write_tokens: 0,
                    })))
                    .await;
                let _ = tx.send(Ok(ProviderDelta::Done(FinishReason::Stop))).await;
            });

            Ok(ReceiverStream::new(rx).boxed())
        })
    }
}

/// Returns `true` when `status` is a transient rate-limit or upstream availability error (`429`, `5xx`, `529`).
#[must_use]
pub fn is_retryable_status(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 408 | 429 | 500 | 502 | 503 | 504 | 529)
}

/// Longest `Retry-After` the standalone providers wait out before retrying; a longer one fails
/// the call with the server's hint instead of blocking the turn.
const MAX_RETRY_AFTER_SECS: u64 = 60;

/// Seconds a `Retry-After` header asks us to wait: a number of seconds or an HTTP date.
/// A date in the past means no wait (`0`).
#[must_use]
pub fn retry_after_secs(raw: &str) -> Option<u64> {
    let raw = raw.trim();
    if let Ok(secs) = raw.parse::<u64>() {
        return Some(secs);
    }
    // HTTP-date (IMF-fixdate) is the RFC 2822 form with a `GMT` zone.
    let when = jiff::fmt::rfc2822::parse(raw).ok()?.timestamp();
    let wait = when.as_second() - jiff::Timestamp::now().as_second();
    Some(u64::try_from(wait).unwrap_or(0))
}

/// Computes bounded exponential backoff (`250ms * 2^attempt`, max `5s`), honoring `Retry-After`
/// (seconds or an HTTP date) up to 60s.
#[must_use]
pub fn retry_delay_for(attempt: u32, retry_after_header: Option<&str>) -> Duration {
    if let Some(secs) = retry_after_header.and_then(retry_after_secs) {
        return Duration::from_secs(secs.clamp(1, MAX_RETRY_AFTER_SECS));
    }
    let exp = attempt.min(5);
    let ms = 250u64.saturating_mul(1u64 << exp).min(5_000);
    Duration::from_millis(ms)
}

async fn send_json_with_retry(
    build_req: impl Fn() -> reqwest::RequestBuilder,
) -> Result<reqwest::Response, RuntimeError> {
    const MAX_ATTEMPTS: u32 = 3;
    let mut attempt = 0u32;
    loop {
        match build_req().send().await {
            Ok(resp) if resp.status().is_success() => return Ok(resp),
            Ok(resp) => {
                let status = resp.status();
                let retry_after = resp
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .map(ToOwned::to_owned);
                let text = read_bounded_error_body(resp, MAX_ERROR_BODY_BYTES).await;
                let wait_too_long = retry_after
                    .as_deref()
                    .and_then(retry_after_secs)
                    .is_some_and(|secs| secs > MAX_RETRY_AFTER_SECS);
                if attempt + 1 < MAX_ATTEMPTS && is_retryable_status(status) && !wait_too_long {
                    tokio::time::sleep(retry_delay_for(attempt, retry_after.as_deref())).await;
                    attempt += 1;
                    continue;
                }
                return Err(RuntimeError::Provider(format!("HTTP {status}: {text}")));
            }
            Err(err) => {
                // Only retry when the request never reached the server. A timeout after
                // sending may mean the provider is still generating (and billing) the first one.
                if attempt + 1 < MAX_ATTEMPTS && err.is_connect() {
                    tokio::time::sleep(retry_delay_for(attempt, None)).await;
                    attempt += 1;
                    continue;
                }
                return Err(RuntimeError::Transport(err.to_string()));
            }
        }
    }
}

/// Suffix for an end-of-stream error that says how many events were unreadable.
fn malformed_note(count: usize) -> String {
    if count == 0 {
        String::new()
    } else {
        format!(" ({count} malformed event(s) were skipped)")
    }
}

/// Sends a stream failure, first reporting any usage already seen so the spend is still charged.
async fn send_failure(
    tx: &mpsc::Sender<Result<ProviderDelta, RuntimeError>>,
    usage: UsageMetrics,
    err: RuntimeError,
) {
    if usage != UsageMetrics::default() {
        let _ = tx.send(Ok(ProviderDelta::Usage(usage))).await;
    }
    let _ = tx.send(Err(err)).await;
}

/// Prints a provider without its API key.
macro_rules! redacted_provider_debug {
    ($($ty:ident),+) => {$(
        impl std::fmt::Debug for $ty {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.debug_struct(stringify!($ty))
                    .field("base_url", &self.base_url)
                    .field("model", &self.model)
                    .field("api_key", &"[redacted]")
                    .finish_non_exhaustive()
            }
        }
    )+};
}
redacted_provider_debug!(AnthropicProvider, OpenAiCompatProvider, GeminiProvider);

/// Anthropic Messages API streaming provider with ephemeral prompt caching on `cached_system_prefix`.
#[derive(Clone)]
pub struct AnthropicProvider {
    client: reqwest::Client,
    api_key: String,
    base_url: String,
    model: String,
}

impl AnthropicProvider {
    /// Creates an Anthropic provider from an explicit API key and model.
    pub fn new(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            client: build_provider_http_client(),
            api_key: api_key.into(),
            base_url: "https://api.anthropic.com".into(),
            model: model.into(),
        }
    }

    /// Overrides the Anthropic base URL (useful for gateways or mock HTTP tests).
    #[must_use]
    pub fn with_base_url(mut self, url: impl Into<String>) -> Self {
        url.into()
            .trim_end_matches('/')
            .clone_into(&mut self.base_url);
        self
    }
}

/// Builds an Anthropic Messages API JSON request body preserving `cached_system_prefix`
/// and adding ephemeral cache breakpoints on both the system block and final tool definition.
#[must_use]
pub fn build_anthropic_request_body(req: &ProviderRequest) -> Value {
    let messages = to_anthropic_messages(&req.messages, &req.image_blobs);
    let mut tools: Vec<Value> = req
        .tools
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "input_schema": t.input_schema,
            })
        })
        .collect();
    if let Some(last_tool) = tools.last_mut() {
        last_tool["cache_control"] = json!({ "type": "ephemeral" });
    }

    let mut body = json!({
        "model": req.model,
        "max_tokens": req.max_tokens,
        "stream": true,
        "messages": messages,
    });
    if !req.cached_system_prefix.trim().is_empty() {
        body["system"] = json!([{
            "type": "text",
            "text": req.cached_system_prefix,
            "cache_control": { "type": "ephemeral" }
        }]);
    }
    if !tools.is_empty() {
        body["tools"] = Value::Array(tools);
    }
    body
}

impl LlmProvider for AnthropicProvider {
    fn name(&self) -> &'static str {
        "anthropic"
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn estimate_cost_usd(&self, usage: UsageMetrics) -> f64 {
        usage.estimate_usd(3.0, 15.0, 0.30)
    }

    fn stream_turn(&self, req: ProviderRequest) -> ProviderFuture<'_> {
        let client = self.client.clone();
        let api_key = self.api_key.clone();
        let url = format!("{}/v1/messages", self.base_url);

        Box::pin(async move {
            let body = build_anthropic_request_body(&req);

            let resp = send_json_with_retry(|| {
                client
                    .post(&url)
                    .header("x-api-key", &api_key)
                    .header("anthropic-version", "2023-06-01")
                    .header("content-type", "application/json")
                    .json(&body)
            })
            .await?;

            let (tx, rx) = mpsc::channel(64);
            let mut byte_stream = provider_events(resp.bytes_stream());

            tokio::spawn(async move {
                let mut usage = UsageMetrics::default();
                let mut malformed = 0usize;
                let mut finish = FinishReason::Stop;
                let mut current_tool: Option<(String, String, String)> = None;
                let mut saw_message_stop = false;

                loop {
                    // Stop reading as soon as the consumer goes away (turn cancelled), so the
                    // response and its connection drop and the provider stops generating.
                    let item = tokio::select! {
                        () = tx.closed() => return,
                        next = byte_stream.next() => match next {
                            Some(item) => item,
                            None => break,
                        },
                    };
                    let event = match item {
                        Ok(ev) => ev,
                        Err(err) => {
                            send_failure(&tx, usage, RuntimeError::Transport(err.to_string()))
                                .await;
                            return;
                        }
                    };
                    if event.data.trim().is_empty() {
                        continue;
                    }
                    let Ok(val) = serde_json::from_str::<Value>(&event.data) else {
                        malformed += 1;
                        tracing::warn!("skipping a malformed provider SSE event");
                        continue;
                    };
                    let event_type = if event.event.is_empty() || event.event == "message" {
                        val.get("type").and_then(Value::as_str).unwrap_or("")
                    } else {
                        event.event.as_str()
                    };
                    match event_type {
                        "message_start" => {
                            if let Some(u) = val.pointer("/message/usage") {
                                usage.input_tokens =
                                    u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                                usage.cache_read_tokens = u
                                    .get("cache_read_input_tokens")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(0);
                                usage.cache_write_tokens = u
                                    .get("cache_creation_input_tokens")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(0);
                            }
                        }
                        "content_block_start" => {
                            if val.pointer("/content_block/type").and_then(Value::as_str)
                                == Some("tool_use")
                            {
                                let id = val
                                    .pointer("/content_block/id")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_owned();
                                let name = val
                                    .pointer("/content_block/name")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_owned();
                                current_tool = Some((id, name, String::new()));
                            }
                        }
                        "content_block_delta" => {
                            let dtype = val.pointer("/delta/type").and_then(Value::as_str);
                            match dtype {
                                Some("text_delta") => {
                                    if let Some(t) =
                                        val.pointer("/delta/text").and_then(Value::as_str)
                                    {
                                        let _ = tx
                                            .send(Ok(ProviderDelta::TextDelta(t.to_owned())))
                                            .await;
                                    }
                                }
                                Some("thinking_delta") => {
                                    if let Some(t) =
                                        val.pointer("/delta/thinking").and_then(Value::as_str)
                                    {
                                        let _ = tx
                                            .send(Ok(ProviderDelta::ThinkingDelta(t.to_owned())))
                                            .await;
                                    }
                                }
                                Some("input_json_delta") => {
                                    if let (Some((_, name, buf)), Some(part)) = (
                                        current_tool.as_mut(),
                                        val.pointer("/delta/partial_json").and_then(Value::as_str),
                                    ) {
                                        if buf.len() + part.len() > MAX_TOOL_ARGS_BYTES {
                                            let _ = tx
                                                .send(Err(RuntimeError::Provider(format!(
                                                    "Anthropic tool `{name}` arguments exceeded {MAX_TOOL_ARGS_BYTES} bytes"
                                                ))))
                                                .await;
                                            return;
                                        }
                                        buf.push_str(part);
                                    }
                                }
                                _ => {}
                            }
                        }
                        "content_block_stop" => {
                            if let Some((raw_id, name, raw_json)) = current_tool.take() {
                                let args = if raw_json.trim().is_empty() {
                                    json!({})
                                } else {
                                    match serde_json::from_str::<Value>(&raw_json) {
                                        Ok(parsed) => parsed,
                                        Err(err) => {
                                            let _ = tx
                                                .send(Err(RuntimeError::Provider(format!(
                                                    "truncated or invalid JSON arguments for Anthropic tool `{name}`: {err}"
                                                ))))
                                                .await;
                                            return;
                                        }
                                    }
                                };
                                let mut call = ToolCall::new(ToolCallId::new(), name, args);
                                if !raw_id.is_empty() {
                                    call.provider_call_id = Some(raw_id);
                                }
                                let _ = tx.send(Ok(ProviderDelta::ToolUse(call))).await;
                            }
                        }
                        "message_delta" => {
                            if let Some(out) =
                                val.pointer("/usage/output_tokens").and_then(Value::as_u64)
                            {
                                usage.output_tokens = out;
                            }
                            finish = match val.pointer("/delta/stop_reason").and_then(Value::as_str)
                            {
                                Some("tool_use") => FinishReason::ToolUse,
                                Some("max_tokens") => FinishReason::MaxTokens,
                                _ => FinishReason::Stop,
                            };
                        }
                        "message_stop" => {
                            saw_message_stop = true;
                            break;
                        }
                        "error" => {
                            let msg = val.to_string();
                            send_failure(&tx, usage, RuntimeError::Provider(msg)).await;
                            return;
                        }
                        _ => {}
                    }
                }

                if !saw_message_stop {
                    send_failure(
                        &tx,
                        usage,
                        RuntimeError::Provider(format!(
                            "Anthropic stream ended unexpectedly before message_stop{}",
                            malformed_note(malformed)
                        )),
                    )
                    .await;
                    return;
                }

                let _ = tx.send(Ok(ProviderDelta::Usage(usage))).await;
                let _ = tx.send(Ok(ProviderDelta::Done(finish))).await;
            });

            Ok(ReceiverStream::new(rx).boxed())
        })
    }
}

/// OpenAI-compatible streaming Chat Completions provider (`OpenAI`, `OpenRouter`, `vLLM`, `Ollama`).
#[derive(Clone)]
pub struct OpenAiCompatProvider {
    client: reqwest::Client,
    api_key: String,
    base_url: String,
    model: String,
}

impl OpenAiCompatProvider {
    /// Creates an OpenAI-compatible provider targeting `base_url` (e.g. `https://api.openai.com/v1`).
    pub fn new(
        api_key: impl Into<String>,
        base_url: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            client: build_provider_http_client(),
            api_key: api_key.into(),
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            model: model.into(),
        }
    }
}

/// Picks the accumulator slot a streamed OpenAI-style tool-call fragment belongs to.
///
/// Fragments normally carry an `index`, and only the first one of a call carries its `id`. Some
/// compatible servers repeat an index for a second call, or leave the index out. A fragment whose
/// `id` differs from the slot's own `id` starts a new call instead of merging into the old one.
/// A fragment with no index and no new `id` continues the latest call.
fn resolve_tool_slot(
    acc: &[(String, String, String)],
    index: Option<u64>,
    id: Option<&str>,
) -> usize {
    let id = id.filter(|id| !id.is_empty());
    let next_free = acc.len();
    match index {
        Some(raw) => {
            let idx = usize::try_from(raw).unwrap_or(usize::MAX);
            match (acc.get(idx), id) {
                (Some((slot_id, ..)), Some(id)) if !slot_id.is_empty() && slot_id != id => {
                    // Same index, different call: find that call's slot or open a new one.
                    acc.iter()
                        .position(|(slot_id, ..)| slot_id == id)
                        .unwrap_or(next_free)
                }
                _ => idx,
            }
        }
        None => match (acc.last(), id) {
            (None, _) => 0,
            (Some(_), Some(id)) => acc
                .iter()
                .position(|(slot_id, ..)| slot_id == id)
                .unwrap_or_else(|| {
                    let last = acc.len() - 1;
                    // An id-less first fragment may have opened the slot before its id arrived.
                    if acc[last].0.is_empty() {
                        last
                    } else {
                        next_free
                    }
                }),
            (Some(_), None) => acc.len() - 1,
        },
    }
}

pub(crate) fn is_openai_api_url(target: &str) -> bool {
    reqwest::Url::parse(target).is_ok_and(|url| {
        url.host_str()
            .is_some_and(|host| host == "api.openai.com" || host.ends_with(".api.openai.com"))
    })
}

fn uses_max_completion_tokens(model: &str) -> bool {
    let bare = model
        .rsplit('/')
        .next()
        .unwrap_or(model)
        .trim()
        .to_ascii_lowercase();
    bare.strip_prefix("gpt-")
        .and_then(|version| version.split(['.', '-']).next())
        .and_then(|major| major.parse::<u32>().ok())
        .is_some_and(|major| major >= 5)
        || bare == "o1"
        || bare.starts_with("o1-")
        || bare == "o3"
        || bare.starts_with("o3-")
        || bare == "o4"
        || bare.starts_with("o4-")
}

/// Builds an OpenAI-compatible Chat Completions JSON request body preserving wire tool IDs
/// and emitting `max_completion_tokens` for GPT-5 and later or o-series reasoning models.
#[must_use]
pub fn build_openai_request_body(req: &ProviderRequest) -> Value {
    openai_chat_body(req, false)
}

fn openai_chat_body(req: &ProviderRequest, hosted: bool) -> Value {
    let mut messages = vec![json!({
        "role": "system",
        "content": req.cached_system_prefix,
    })];
    messages.extend(to_openai_messages(&req.messages, &req.image_blobs));

    let tools: Vec<Value> = req
        .tools
        .iter()
        .map(|t| {
            json!({
                "type": "function",
                "function": {
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.input_schema,
                }
            })
        })
        .collect();

    let mut body = json!({
        "model": req.model,
        "messages": messages,
        "stream": true,
        "stream_options": { "include_usage": true },
    });
    if hosted || uses_max_completion_tokens(&req.model) {
        body["max_completion_tokens"] = json!(req.max_tokens);
    } else {
        body["max_tokens"] = json!(req.max_tokens);
    }
    if let Some(schema) = &req.response_schema {
        body["response_format"] = json!({
            "type": "json_schema",
            "json_schema": {"name": "epicradle_output", "schema": schema, "strict": true}
        });
    }
    if !tools.is_empty() {
        body["tools"] = Value::Array(tools);
    }
    body
}

impl LlmProvider for OpenAiCompatProvider {
    fn name(&self) -> &'static str {
        "openai_compat"
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn estimate_cost_usd(&self, usage: UsageMetrics) -> f64 {
        usage.estimate_usd(2.5, 10.0, 0.25)
    }

    fn stream_turn(&self, req: ProviderRequest) -> ProviderFuture<'_> {
        let client = self.client.clone();
        let api_key = self.api_key.clone();
        let url = format!("{}/chat/completions", self.base_url);

        Box::pin(async move {
            let body = openai_chat_body(&req, is_openai_api_url(&url));

            let resp = send_json_with_retry(|| {
                let mut builder = client
                    .post(&url)
                    .header("content-type", "application/json")
                    .json(&body);
                if !api_key.is_empty() {
                    builder = builder.bearer_auth(&api_key);
                }
                builder
            })
            .await?;

            let (tx, rx) = mpsc::channel(64);
            let mut byte_stream = provider_events(resp.bytes_stream());

            tokio::spawn(async move {
                let mut usage = UsageMetrics::default();
                let mut malformed = 0usize;
                let mut finish = FinishReason::Stop;
                let mut tool_acc: Vec<(String, String, String)> = Vec::new();
                let mut tool_emitted: Vec<bool> = Vec::new();
                let mut saw_terminal = false;

                loop {
                    // Stop reading as soon as the consumer goes away (turn cancelled), so the
                    // response and its connection drop and the provider stops generating.
                    let item = tokio::select! {
                        () = tx.closed() => return,
                        next = byte_stream.next() => match next {
                            Some(item) => item,
                            None => break,
                        },
                    };
                    let event = match item {
                        Ok(ev) => ev,
                        Err(err) => {
                            send_failure(&tx, usage, RuntimeError::Transport(err.to_string()))
                                .await;
                            return;
                        }
                    };
                    if event.data.trim() == "[DONE]" {
                        saw_terminal = true;
                        break;
                    }
                    let Ok(val) = serde_json::from_str::<Value>(&event.data) else {
                        malformed += 1;
                        tracing::warn!("skipping a malformed provider SSE event");
                        continue;
                    };
                    if let Some(err) = val.get("error")
                        && !err.is_null()
                    {
                        send_failure(&tx, usage, RuntimeError::Provider(val.to_string())).await;
                        return;
                    }

                    if let Some(u) = val.get("usage")
                        && !u.is_null()
                    {
                        // OpenAI's prompt_tokens includes the cached part; epiCradle counts
                        // uncached input and cache reads separately, as Anthropic reports them.
                        let prompt = u.get("prompt_tokens").and_then(Value::as_u64).unwrap_or(0);
                        usage.cache_read_tokens = u
                            .pointer("/prompt_tokens_details/cached_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        usage.input_tokens = prompt.saturating_sub(usage.cache_read_tokens);
                        usage.output_tokens = u
                            .get("completion_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                    }

                    if let Some(choice) = val.pointer("/choices/0") {
                        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
                            saw_terminal = true;
                            finish = match reason {
                                "tool_calls" => FinishReason::ToolUse,
                                "length" => FinishReason::MaxTokens,
                                _ => FinishReason::Stop,
                            };
                        }
                        if let Some(delta) = choice.get("delta") {
                            if let Some(reasoning) = delta
                                .get("reasoning_content")
                                .or_else(|| delta.get("reasoning"))
                                .and_then(Value::as_str)
                                && !reasoning.is_empty()
                            {
                                let _ = tx
                                    .send(Ok(ProviderDelta::ThinkingDelta(reasoning.to_owned())))
                                    .await;
                            }
                            if let Some(content) = delta.get("content").and_then(Value::as_str)
                                && !content.is_empty()
                            {
                                let _ = tx
                                    .send(Ok(ProviderDelta::TextDelta(content.to_owned())))
                                    .await;
                            }
                            if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
                                for tc in calls {
                                    let idx = resolve_tool_slot(
                                        &tool_acc,
                                        tc.get("index").and_then(Value::as_u64),
                                        tc.get("id").and_then(Value::as_str),
                                    );
                                    if idx >= MAX_TOOL_CALLS_PER_TURN {
                                        let _ = tx
                                            .send(Err(RuntimeError::Provider(format!(
                                                "OpenAI tool_calls index {idx} exceeded limit ({MAX_TOOL_CALLS_PER_TURN})"
                                            ))))
                                            .await;
                                        return;
                                    }
                                    while tool_acc.len() <= idx {
                                        tool_acc.push((
                                            String::new(),
                                            String::new(),
                                            String::new(),
                                        ));
                                        tool_emitted.push(false);
                                    }
                                    // Emit completed prior tool calls eagerly as soon as the model advances to `idx`.
                                    for prev in 0..idx {
                                        if !tool_emitted[prev] && !tool_acc[prev].1.is_empty() {
                                            let args_opt = if tool_acc[prev].2.trim().is_empty() {
                                                Some(json!({}))
                                            } else {
                                                serde_json::from_str::<Value>(&tool_acc[prev].2)
                                                    .ok()
                                            };
                                            if let Some(arguments) = args_opt {
                                                let mut call = ToolCall::new(
                                                    ToolCallId::new(),
                                                    tool_acc[prev].1.clone(),
                                                    arguments,
                                                );
                                                if !tool_acc[prev].0.is_empty() {
                                                    call.provider_call_id =
                                                        Some(tool_acc[prev].0.clone());
                                                }
                                                tool_emitted[prev] = true;
                                                let _ =
                                                    tx.send(Ok(ProviderDelta::ToolUse(call))).await;
                                            }
                                        }
                                    }
                                    if let Some(call_id) = tc.get("id").and_then(Value::as_str)
                                        && !call_id.is_empty()
                                    {
                                        call_id.clone_into(&mut tool_acc[idx].0);
                                    }
                                    if let Some(name) =
                                        tc.pointer("/function/name").and_then(Value::as_str)
                                    {
                                        // Some servers repeat the full name on every fragment.
                                        if tool_acc[idx].1 != name {
                                            tool_acc[idx].1.push_str(name);
                                        }
                                    }
                                    if let Some(args) =
                                        tc.pointer("/function/arguments").and_then(Value::as_str)
                                    {
                                        if tool_acc[idx].2.len() + args.len() > MAX_TOOL_ARGS_BYTES
                                        {
                                            let _ = tx
                                                .send(Err(RuntimeError::Provider(format!(
                                                    "OpenAI tool arguments exceeded {MAX_TOOL_ARGS_BYTES} bytes"
                                                ))))
                                                .await;
                                            return;
                                        }
                                        tool_acc[idx].2.push_str(args);
                                    }
                                }
                            }
                        }
                    }
                }

                if !saw_terminal {
                    send_failure(
                        &tx,
                        usage,
                        RuntimeError::Provider(format!(
                            "OpenAI stream ended unexpectedly before finish_reason or [DONE]{}",
                            malformed_note(malformed)
                        )),
                    )
                    .await;
                    return;
                }

                for (idx, (wire_id, name, raw_args)) in tool_acc.into_iter().enumerate() {
                    if tool_emitted.get(idx).copied().unwrap_or(false) || name.is_empty() {
                        continue;
                    }
                    let arguments = if raw_args.trim().is_empty() {
                        json!({})
                    } else {
                        match serde_json::from_str::<Value>(&raw_args) {
                            Ok(parsed) => parsed,
                            Err(err) => {
                                let _ = tx
                                    .send(Err(RuntimeError::Provider(format!(
                                        "truncated or invalid JSON arguments for OpenAI tool `{name}`: {err}"
                                    ))))
                                    .await;
                                return;
                            }
                        }
                    };
                    let mut call = ToolCall::new(ToolCallId::new(), name, arguments);
                    if !wire_id.is_empty() {
                        call.provider_call_id = Some(wire_id);
                    }
                    let _ = tx.send(Ok(ProviderDelta::ToolUse(call))).await;
                }

                let _ = tx.send(Ok(ProviderDelta::Usage(usage))).await;
                let _ = tx.send(Ok(ProviderDelta::Done(finish))).await;
            });

            Ok(ReceiverStream::new(rx).boxed())
        })
    }
}

/// Native Google Gemini (`streamGenerateContent?alt=sse`) provider supporting `thought` traces,
/// function calling, and cached input token accounting.
#[derive(Clone)]
pub struct GeminiProvider {
    client: reqwest::Client,
    api_key: String,
    base_url: String,
    model: String,
}

impl GeminiProvider {
    /// Creates a Google Gemini provider from an explicit API key and model (e.g. `gemini-2.5-pro`).
    pub fn new(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            client: build_provider_http_client(),
            api_key: api_key.into(),
            base_url: "https://generativelanguage.googleapis.com".into(),
            model: model.into(),
        }
    }

    /// Overrides the Gemini API base URL (useful for enterprise gateways or mock HTTP tests).
    #[must_use]
    pub fn with_base_url(mut self, url: impl Into<String>) -> Self {
        url.into()
            .trim_end_matches('/')
            .clone_into(&mut self.base_url);
        self
    }
}

fn sanitize_gemini_schema(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                if k == "$schema" || k == "additionalProperties" {
                    continue;
                }
                out.insert(k.clone(), sanitize_gemini_schema(v));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(sanitize_gemini_schema).collect()),
        other => other.clone(),
    }
}

/// Builds a Gemini `generateContent` JSON request body preserving `cached_system_prefix`.
#[must_use]
pub fn build_gemini_request_body(req: &ProviderRequest) -> Value {
    let contents = to_gemini_contents(&req.messages, &req.image_blobs);
    let mut body = json!({
        "contents": contents,
        "generationConfig": {
            "maxOutputTokens": req.max_tokens,
        },
    });
    if !req.cached_system_prefix.trim().is_empty() {
        body["systemInstruction"] = json!({
            "parts": [{ "text": req.cached_system_prefix }]
        });
    }
    if !req.tools.is_empty() {
        let declarations: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "parameters": sanitize_gemini_schema(&t.input_schema),
                })
            })
            .collect();
        body["tools"] = json!([{ "functionDeclarations": declarations }]);
    }
    body
}

/// Parses one JSON object emitted from Gemini `streamGenerateContent?alt=sse` into [`ProviderDelta`]s.
#[must_use]
pub fn parse_gemini_sse_chunk(val: &Value) -> Vec<ProviderDelta> {
    let mut out = Vec::new();
    let mut saw_tool_call = false;

    if let Some(parts) = val
        .pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
    {
        for part in parts {
            if let Some(fc) = part.get("functionCall")
                && let Some(name) = fc.get("name").and_then(Value::as_str)
            {
                saw_tool_call = true;
                let arguments = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                let mut call = ToolCall::new(ToolCallId::new(), name, arguments);
                call.provider_call_id = fc
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
                call.thought_signature = part
                    .get("thoughtSignature")
                    .or_else(|| part.get("thought_signature"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
                out.push(ProviderDelta::ToolUse(call));
            } else if let Some(text) = part.get("text").and_then(Value::as_str)
                && !text.is_empty()
            {
                let is_thought = part
                    .get("thought")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if is_thought {
                    out.push(ProviderDelta::ThinkingDelta(text.to_owned()));
                } else {
                    out.push(ProviderDelta::TextDelta(text.to_owned()));
                }
            }
        }
    }

    if let Some(u) = val.get("usageMetadata") {
        let candidates_tokens = u
            .get("candidatesTokenCount")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let thoughts_tokens = u
            .get("thoughtsTokenCount")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        // promptTokenCount includes cachedContentTokenCount; count each part once.
        let prompt_tokens = u
            .get("promptTokenCount")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cached_tokens = u
            .get("cachedContentTokenCount")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let usage = UsageMetrics {
            input_tokens: prompt_tokens.saturating_sub(cached_tokens),
            output_tokens: candidates_tokens.saturating_add(thoughts_tokens),
            cache_read_tokens: cached_tokens,
            cache_write_tokens: 0,
        };
        out.push(ProviderDelta::Usage(usage));
    }

    if let Some(reason) = val
        .pointer("/candidates/0/finishReason")
        .and_then(Value::as_str)
    {
        let mapped = if saw_tool_call {
            FinishReason::ToolUse
        } else {
            match reason {
                "MAX_TOKENS" => FinishReason::MaxTokens,
                _ => FinishReason::Stop,
            }
        };
        out.push(ProviderDelta::Done(mapped));
    } else if saw_tool_call {
        out.push(ProviderDelta::Done(FinishReason::ToolUse));
    }

    out
}

impl LlmProvider for GeminiProvider {
    fn name(&self) -> &'static str {
        "gemini"
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn estimate_cost_usd(&self, usage: UsageMetrics) -> f64 {
        usage.estimate_usd(1.25, 10.0, 0.3125)
    }

    fn stream_turn(&self, req: ProviderRequest) -> ProviderFuture<'_> {
        let client = self.client.clone();
        let api_key = self.api_key.clone();
        let raw_model = if req.model.trim().is_empty() {
            self.model.as_str()
        } else {
            req.model.as_str()
        };
        let model_path = raw_model.trim().trim_start_matches("models/");
        let url = format!(
            "{}/v1beta/models/{model_path}:streamGenerateContent?alt=sse",
            self.base_url
        );

        Box::pin(async move {
            let body = build_gemini_request_body(&req);
            let resp = send_json_with_retry(|| {
                client
                    .post(&url)
                    .header("x-goog-api-key", &api_key)
                    .header("content-type", "application/json")
                    .json(&body)
            })
            .await?;

            let (tx, rx) = mpsc::channel(64);
            let mut byte_stream = provider_events(resp.bytes_stream());

            tokio::spawn(async move {
                let mut usage = UsageMetrics::default();
                let mut malformed = 0usize;
                let mut finish = FinishReason::Stop;
                let mut sent_done = false;
                let mut saw_tool_call = false;

                loop {
                    // Stop reading as soon as the consumer goes away (turn cancelled), so the
                    // response and its connection drop and the provider stops generating.
                    let item = tokio::select! {
                        () = tx.closed() => return,
                        next = byte_stream.next() => match next {
                            Some(item) => item,
                            None => break,
                        },
                    };
                    let event = match item {
                        Ok(ev) => ev,
                        Err(err) => {
                            send_failure(&tx, usage, RuntimeError::Transport(err.to_string()))
                                .await;
                            return;
                        }
                    };
                    if event.data.trim().is_empty() {
                        continue;
                    }
                    let Ok(val) = serde_json::from_str::<Value>(&event.data) else {
                        malformed += 1;
                        tracing::warn!("skipping a malformed provider SSE event");
                        continue;
                    };
                    if let Some(err) = val.get("error")
                        && !err.is_null()
                    {
                        send_failure(&tx, usage, RuntimeError::Provider(val.to_string())).await;
                        return;
                    }
                    for delta in parse_gemini_sse_chunk(&val) {
                        match delta {
                            ProviderDelta::Usage(u) => usage = u,
                            ProviderDelta::Done(r) => {
                                finish = r;
                                sent_done = true;
                            }
                            ProviderDelta::ToolUse(call) => {
                                saw_tool_call = true;
                                let _ = tx.send(Ok(ProviderDelta::ToolUse(call))).await;
                            }
                            other => {
                                let _ = tx.send(Ok(other)).await;
                            }
                        }
                    }
                }

                if !sent_done && !saw_tool_call {
                    send_failure(
                        &tx,
                        usage,
                        RuntimeError::Provider(format!(
                            "Gemini stream ended unexpectedly before finishReason{}",
                            malformed_note(malformed)
                        )),
                    )
                    .await;
                    return;
                }

                let final_finish = if saw_tool_call {
                    FinishReason::ToolUse
                } else {
                    finish
                };
                let _ = tx.send(Ok(ProviderDelta::Usage(usage))).await;
                let _ = tx.send(Ok(ProviderDelta::Done(final_finish))).await;
            });

            Ok(ReceiverStream::new(rx).boxed())
        })
    }
}

/// Text that stands in for an image whose bytes are not available to the provider.
fn missing_image_note(blob_hash: &BlobHash, alt: &str) -> String {
    format!("[Missing image blob {blob_hash}: {alt}]")
}

/// Logs reasoning state and provider-native blocks that a standalone provider cannot replay.
///
/// Only the `ConnectLLM` provider carries signed reasoning, compaction items and server tool
/// blocks back to a model. The standalone providers do not enable extended thinking, so there is
/// nothing for them to replay; the warning keeps that from being silent.
fn warn_unreplayed_blocks(provider: &str, messages: &[Message]) {
    let dropped = messages
        .iter()
        .flat_map(|m| &m.content)
        .filter(|b| {
            matches!(
                b,
                ContentBlock::SignedThinking { .. }
                    | ContentBlock::Compaction { .. }
                    | ContentBlock::ProviderBlock { .. }
            )
        })
        .count();
    if dropped > 0 {
        tracing::warn!(
            "standalone `{provider}` provider omitted {dropped} signed reasoning, compaction or \
             provider-native block(s) from the request; use the ConnectLLM provider to replay them"
        );
    }
}

fn paired_tool_call_ids(messages: &[Message]) -> HashSet<ToolCallId> {
    let mut uses = HashSet::new();
    let mut results = HashSet::new();
    for msg in messages {
        for b in &msg.content {
            match b {
                ContentBlock::ToolUse { call } => {
                    uses.insert(call.id);
                }
                ContentBlock::ToolResult { call_id, .. } => {
                    results.insert(*call_id);
                }
                _ => {}
            }
        }
    }
    uses.intersection(&results).copied().collect()
}

fn to_anthropic_messages(
    messages: &[Message],
    image_blobs: &BTreeMap<BlobHash, Vec<u8>>,
) -> Vec<Value> {
    warn_unreplayed_blocks("anthropic", messages);
    let paired = paired_tool_call_ids(messages);
    let mut call_wire_ids: HashMap<ToolCallId, String> = HashMap::new();
    for msg in messages {
        for b in &msg.content {
            if let ContentBlock::ToolUse { call } = b
                && paired.contains(&call.id)
            {
                call_wire_ids.insert(call.id, call.wire_id());
            }
        }
    }

    let mut out: Vec<Value> = Vec::new();
    for msg in messages {
        let role = match msg.role {
            Role::Assistant => "assistant",
            Role::User | Role::Tool | Role::System => "user",
        };
        let mut blocks = Vec::new();
        for b in &msg.content {
            match b {
                ContentBlock::Text { text, .. } if !text.is_empty() => {
                    blocks.push(json!({ "type": "text", "text": text }));
                }
                ContentBlock::ToolUse { call } if paired.contains(&call.id) => {
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": call.wire_id(),
                        "name": call.name,
                        "input": call.arguments,
                    }));
                }
                ContentBlock::ToolResult { call_id, output } if paired.contains(call_id) => {
                    let wire_id = call_wire_ids
                        .get(call_id)
                        .cloned()
                        .unwrap_or_else(|| call_id.to_string());
                    let content = if output.images.is_empty() {
                        json!(output.content)
                    } else {
                        let mut parts = vec![json!({ "type": "text", "text": output.content })];
                        for img in &output.images {
                            parts.push(match image_blobs.get(&img.blob_hash) {
                                Some(bytes) => json!({
                                    "type": "image",
                                    "source": {
                                        "type": "base64",
                                        "media_type": img.mime_type,
                                        "data": BASE64.encode(bytes),
                                    },
                                }),
                                None => json!({
                                    "type": "text",
                                    "text": missing_image_note(&img.blob_hash, &img.alt),
                                }),
                            });
                        }
                        Value::Array(parts)
                    };
                    blocks.push(json!({
                        "type": "tool_result",
                        "tool_use_id": wire_id,
                        "content": content,
                        "is_error": output.is_error,
                    }));
                }
                ContentBlock::ImageRef {
                    blob_hash,
                    mime_type,
                    alt,
                } => match image_blobs.get(blob_hash) {
                    Some(bytes) => blocks.push(json!({
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": mime_type,
                            "data": BASE64.encode(bytes),
                        },
                    })),
                    None => blocks.push(json!({
                        "type": "text",
                        "text": missing_image_note(blob_hash, alt),
                    })),
                },
                ContentBlock::Text { .. }
                | ContentBlock::ToolUse { .. }
                | ContentBlock::ToolResult { .. }
                | ContentBlock::Thinking { .. }
                | ContentBlock::SignedThinking { .. }
                | ContentBlock::Compaction { .. }
                | ContentBlock::ProviderBlock { .. } => {}
            }
        }
        if blocks.is_empty() {
            continue;
        }
        if let Some(prev) = out.last_mut()
            && prev.get("role").and_then(Value::as_str) == Some(role)
            && let Some(prev_arr) = prev.get_mut("content").and_then(Value::as_array_mut)
        {
            prev_arr.extend(blocks);
        } else {
            out.push(json!({ "role": role, "content": blocks }));
        }
    }
    out
}

fn to_openai_messages(
    messages: &[Message],
    image_blobs: &BTreeMap<BlobHash, Vec<u8>>,
) -> Vec<Value> {
    warn_unreplayed_blocks("openai_compat", messages);
    let paired = paired_tool_call_ids(messages);
    let mut call_wire_ids: HashMap<ToolCallId, String> = HashMap::new();
    for msg in messages {
        for b in &msg.content {
            if let ContentBlock::ToolUse { call } = b
                && paired.contains(&call.id)
            {
                call_wire_ids.insert(call.id, call.wire_id());
            }
        }
    }

    let mut out = Vec::new();
    for msg in messages {
        match msg.role {
            Role::User | Role::System => {
                let text = msg.joined_text();
                let images: Vec<Value> = msg
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::ImageRef {
                            blob_hash,
                            mime_type,
                            alt,
                        } => Some(match image_blobs.get(blob_hash) {
                            Some(bytes) => json!({
                                "type": "image_url",
                                "image_url": {
                                    "url": format!("data:{mime_type};base64,{}", BASE64.encode(bytes)),
                                },
                            }),
                            None => json!({
                                "type": "text",
                                "text": missing_image_note(blob_hash, alt),
                            }),
                        }),
                        _ => None,
                    })
                    .collect();
                if images.is_empty() {
                    if !text.is_empty() {
                        out.push(json!({ "role": "user", "content": text }));
                    }
                } else {
                    let mut parts = Vec::new();
                    if !text.is_empty() {
                        parts.push(json!({ "type": "text", "text": text }));
                    }
                    parts.extend(images);
                    out.push(json!({ "role": "user", "content": parts }));
                }
            }
            Role::Assistant => {
                let text = msg.joined_text();
                let tool_calls: Vec<Value> = msg
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::ToolUse { call } if paired.contains(&call.id) => {
                            Some(json!({
                                "id": call.wire_id(),
                                "type": "function",
                                "function": {
                                    "name": call.name,
                                    "arguments": call.arguments.to_string(),
                                }
                            }))
                        }
                        _ => None,
                    })
                    .collect();
                if text.is_empty() && tool_calls.is_empty() {
                    continue;
                }
                let mut val = if text.is_empty() {
                    json!({ "role": "assistant", "content": Value::Null })
                } else {
                    json!({ "role": "assistant", "content": text })
                };
                if !tool_calls.is_empty() {
                    val["tool_calls"] = Value::Array(tool_calls);
                }
                out.push(val);
            }
            Role::Tool => {
                for b in &msg.content {
                    if let ContentBlock::ToolResult { call_id, output } = b
                        && paired.contains(call_id)
                    {
                        let wire_id = call_wire_ids
                            .get(call_id)
                            .cloned()
                            .unwrap_or_else(|| call_id.to_string());
                        // Chat Completions tool messages carry text only; say so instead of
                        // silently dropping the images.
                        let content = if output.images.is_empty() {
                            output.content.clone()
                        } else {
                            format!(
                                "{}\n[{} image(s) from this tool result were not sent: this provider takes text-only tool results]",
                                output.content,
                                output.images.len()
                            )
                        };
                        out.push(json!({
                            "role": "tool",
                            "tool_call_id": wire_id,
                            "content": content,
                        }));
                    }
                }
            }
        }
    }
    out
}

fn to_gemini_contents(
    messages: &[Message],
    image_blobs: &BTreeMap<BlobHash, Vec<u8>>,
) -> Vec<Value> {
    warn_unreplayed_blocks("gemini", messages);
    let paired = paired_tool_call_ids(messages);
    let mut call_names: HashMap<ToolCallId, String> = HashMap::new();
    let mut call_wire_ids: HashMap<ToolCallId, String> = HashMap::new();
    let mut out: Vec<Value> = Vec::new();
    for msg in messages {
        let role = match msg.role {
            Role::Assistant => "model",
            Role::User | Role::Tool | Role::System => "user",
        };
        let mut parts = Vec::new();
        for b in &msg.content {
            match b {
                ContentBlock::Text { text, .. } if !text.is_empty() => {
                    parts.push(json!({ "text": text }));
                }
                ContentBlock::ToolUse { call } if paired.contains(&call.id) => {
                    call_names.insert(call.id, call.name.clone());
                    let mut fc_obj = json!({
                        "name": call.name,
                        "args": call.arguments,
                    });
                    if let Some(wire) = call.provider_call_id.as_deref() {
                        call_wire_ids.insert(call.id, wire.to_owned());
                        fc_obj["id"] = Value::String(wire.to_owned());
                    }
                    let mut fc = json!({ "functionCall": fc_obj });
                    if let Some(sig) = call.thought_signature.as_deref() {
                        fc["thoughtSignature"] = Value::String(sig.to_owned());
                    }
                    parts.push(fc);
                }
                ContentBlock::ToolResult { call_id, output } if paired.contains(call_id) => {
                    let name = call_names
                        .get(call_id)
                        .cloned()
                        .unwrap_or_else(|| "tool".into());
                    let mut fr_obj = json!({
                        "name": name,
                        "response": {
                            "content": output.content,
                            "is_error": output.is_error,
                        }
                    });
                    if let Some(wire) = call_wire_ids.get(call_id) {
                        fr_obj["id"] = Value::String(wire.clone());
                    }
                    parts.push(json!({ "functionResponse": fr_obj }));
                    for img in &output.images {
                        parts.push(match image_blobs.get(&img.blob_hash) {
                            Some(bytes) => json!({
                                "inlineData": {
                                    "mimeType": img.mime_type,
                                    "data": BASE64.encode(bytes),
                                },
                            }),
                            None => json!({ "text": missing_image_note(&img.blob_hash, &img.alt) }),
                        });
                    }
                }
                ContentBlock::ImageRef {
                    blob_hash,
                    mime_type,
                    alt,
                } => match image_blobs.get(blob_hash) {
                    Some(bytes) => parts.push(json!({
                        "inlineData": { "mimeType": mime_type, "data": BASE64.encode(bytes) },
                    })),
                    None => parts.push(json!({ "text": missing_image_note(blob_hash, alt) })),
                },
                ContentBlock::Text { .. }
                | ContentBlock::ToolUse { .. }
                | ContentBlock::ToolResult { .. }
                | ContentBlock::Thinking { .. }
                | ContentBlock::SignedThinking { .. }
                | ContentBlock::Compaction { .. }
                | ContentBlock::ProviderBlock { .. } => {}
            }
        }
        if parts.is_empty() {
            continue;
        }
        if let Some(prev) = out.last_mut()
            && prev.get("role").and_then(Value::as_str) == Some(role)
            && let Some(prev_parts) = prev.get_mut("parts").and_then(Value::as_array_mut)
        {
            prev_parts.extend(parts);
        } else {
            out.push(json!({ "role": role, "parts": parts }));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn provider_sse_handles_a_leading_bom_at_every_chunk_boundary() {
        for input in [
            "data: hello\n\n",
            "\u{feff}data: hello\n\n",
            "\u{feff}\u{feff}data: ignored\ndata: hello\n\n",
        ] {
            for split in 0..=input.len() {
                let (first, rest) = input.as_bytes().split_at(split);
                let chunks = [first, &[], rest]
                    .map(|b| Ok::<_, std::io::Error>(bytes::Bytes::from_static(b)));
                let mut events = provider_events(futures::stream::iter(chunks));
                assert_eq!(events.next().await.unwrap().unwrap().data, "hello");
                assert!(events.next().await.is_none());
            }
        }
    }

    fn acc(ids: &[&str]) -> Vec<(String, String, String)> {
        ids.iter()
            .map(|id| ((*id).to_owned(), "tool".to_owned(), String::new()))
            .collect()
    }

    #[test]
    fn tool_fragments_join_their_own_call() {
        // Index-keyed continuation.
        assert_eq!(resolve_tool_slot(&acc(&["a", "b"]), Some(1), None), 1);
        // The same id again is the same call.
        assert_eq!(resolve_tool_slot(&acc(&["a"]), Some(0), Some("a")), 0);
        // A new index opens a new slot.
        assert_eq!(resolve_tool_slot(&acc(&["a"]), Some(1), Some("b")), 1);
    }

    #[test]
    fn a_reused_index_with_a_new_id_starts_a_new_call() {
        assert_eq!(resolve_tool_slot(&acc(&["a"]), Some(0), Some("b")), 1);
        // The id of an earlier call goes back to that call.
        assert_eq!(resolve_tool_slot(&acc(&["a", "b"]), Some(1), Some("a")), 0);
    }

    #[test]
    fn fragments_without_an_index_follow_ids_or_the_latest_call() {
        assert_eq!(resolve_tool_slot(&[], None, Some("a")), 0);
        assert_eq!(resolve_tool_slot(&acc(&["a"]), None, Some("b")), 1);
        assert_eq!(resolve_tool_slot(&acc(&["a", "b"]), None, Some("a")), 0);
        assert_eq!(resolve_tool_slot(&acc(&["a", "b"]), None, None), 1);
        // A slot that has no id yet takes the first id that shows up.
        assert_eq!(resolve_tool_slot(&acc(&[""]), None, Some("a")), 0);
    }
}
