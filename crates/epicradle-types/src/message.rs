//! Canonical message, content block, trust provenance, and tool contracts.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ids::{BlobHash, ToolCallId};

/// Reference to a content-addressed image attachment carried by a turn or tool output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageAttachment {
    /// Content-addressed BLAKE3 digest inside the workspace CAS store.
    pub blob_hash: BlobHash,
    /// Validated MIME type (`image/png`, `image/jpeg`, `image/webp`, or `image/gif`).
    pub mime_type: String,
    /// Optional alt text or source filename.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub alt: String,
}

/// Provider-signed state that must be sent back unchanged on the next request.
///
/// Reasoning signatures, encrypted reasoning and compaction items belong here. Never parse or
/// edit `value`: Gemini thought signatures and Anthropic thinking signatures stop working if
/// they change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderToken {
    /// Protocol that issued the token (`anthropic`, `open_responses`, `gemini`, `bedrock`).
    pub protocol: String,
    /// The token exactly as the provider sent it.
    pub value: String,
    /// Provider item id the token belongs to, when the provider requires it on replay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
}

/// Conversational role in an LLM interaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// System / harness instruction layer.
    System,
    /// Human user prompt.
    User,
    /// Model assistant output (text, thinking, or tool calls).
    Assistant,
    /// Tool execution observation returned to the model.
    Tool,
}

/// Provenance trust classification used for taint-aware authorization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustLevel {
    /// Enterprise-locked or built-in harness system instructions.
    TrustedSystem,
    /// Interactive human operator input.
    TrustedUser,
    /// Local repository files and build outputs.
    WorkspaceData,
    /// External web pages, untrusted MCP responses, or remote artifacts.
    UntrustedExternal,
}

/// Structured content block inside a [`Message`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    /// Plain or markdown text.
    ///
    /// A model's own text block can carry citations and provider fields epiCradle does not model.
    /// They are kept so the block goes back exactly as it came.
    Text {
        text: String,
        /// Sources the text cites, each as the issuing protocol's own JSON object.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        citations: Vec<Value>,
        /// Provider fields of the block that epiCradle does not model, unchanged.
        #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
        extra: serde_json::Map<String, Value>,
        /// Fields of the provider item that held the text, beside its content (`OpenAI`
        /// Responses message `id`, `status` and `phase`). Text with different fields went out
        /// as different items and goes back that way.
        #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
        provider_item: serde_json::Map<String, Value>,
    },
    /// Extended reasoning / thinking trace.
    Thinking { text: String },
    /// Reasoning trace together with the provider signature needed to replay it.
    ///
    /// Anthropic rejects a thinking and tool-use turn whose thinking block lost its signature,
    /// and Gemini needs its thought signatures back. `redacted` marks Anthropic
    /// `redacted_thinking`, where `signature` holds the opaque payload and `text` is empty.
    SignedThinking {
        text: String,
        signature: ProviderToken,
        #[serde(default)]
        redacted: bool,
        /// The provider's summary of the reasoning, one string per part as it came (`OpenAI`
        /// Responses reasoning summaries). Sent back part for part.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        summary: Vec<String>,
    },
    /// Server-side context compaction item, replayed verbatim to the protocol that issued it.
    Compaction { token: ProviderToken },
    /// Provider-native block epiCradle does not model (a server tool call or result, for example),
    /// kept verbatim and replayed only to the protocol named in `provider`.
    ProviderBlock { provider: String, item: Value },
    /// Model request to invoke a tool.
    ToolUse { call: ToolCall },
    /// Result produced by a tool invocation.
    ToolResult {
        call_id: ToolCallId,
        output: ToolOutput,
    },
    /// Content-addressed visual artifact reference (renderable via `ratatui-image`).
    ImageRef {
        blob_hash: BlobHash,
        mime_type: String,
        alt: String,
    },
}

/// One message in a conversation turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    /// Message sender role.
    pub role: Role,
    /// Provenance trust level.
    pub trust: TrustLevel,
    /// Ordered content blocks.
    pub content: Vec<ContentBlock>,
}

impl ContentBlock {
    /// A plain text block with no citations and no provider fields.
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text {
            text: text.into(),
            citations: Vec::new(),
            extra: serde_json::Map::new(),
            provider_item: serde_json::Map::new(),
        }
    }
}

impl Message {
    /// Constructs a plain text message with the specified role and trust level.
    pub fn text(role: Role, trust: TrustLevel, text: impl Into<String>) -> Self {
        Self {
            role,
            trust,
            content: vec![ContentBlock::text(text)],
        }
    }

    /// Concatenates all [`ContentBlock::Text`] blocks in order.
    pub fn joined_text(&self) -> String {
        let mut out = String::new();
        for block in &self.content {
            if let ContentBlock::Text { text, .. } = block {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(text);
            }
        }
        out
    }
}

/// Tool schema advertised to LLM providers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolDefinition {
    /// Stable tool identifier (`snake_case`).
    pub name: String,
    /// Concise guidance explaining when and how to invoke the tool.
    pub description: String,
    /// JSON Schema for tool arguments.
    pub input_schema: Value,
    /// Whether the tool is guaranteed side-effect-free on workspace/system state.
    pub read_only: bool,
}

/// Model-emitted tool invocation request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    /// Unique call identifier used to correlate [`ContentBlock::ToolResult`].
    pub id: ToolCallId,
    /// Name matching a registered [`ToolDefinition`].
    pub name: String,
    /// Raw JSON arguments object.
    pub arguments: Value,
    /// Provider-assigned wire call identifier (e.g., Anthropic `toolu_...` or `OpenAI` `call_...`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_call_id: Option<String>,
    /// Provider-supplied reasoning signature attached to this tool call (e.g., Gemini `thoughtSignature`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thought_signature: Option<String>,
    /// Provider fields of the call's block that epiCradle does not model (Anthropic `caller`),
    /// kept unchanged so the turn goes back exactly as it came.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, Value>,
}

impl ToolCall {
    /// Constructs a new [`ToolCall`] with no provider wire metadata attached.
    #[must_use]
    pub fn new(id: ToolCallId, name: impl Into<String>, arguments: Value) -> Self {
        Self {
            id,
            name: name.into(),
            arguments,
            provider_call_id: None,
            thought_signature: None,
            extra: serde_json::Map::new(),
        }
    }

    /// Returns the provider-assigned wire ID if present and non-empty, otherwise `self.id`.
    #[must_use]
    pub fn wire_id(&self) -> String {
        match self.provider_call_id.as_deref() {
            Some(id) if !id.is_empty() => id.to_owned(),
            _ => self.id.to_string(),
        }
    }
}

/// Structured output returned by executing a tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOutput {
    /// Tool output body (possibly bounded/truncated).
    pub content: String,
    /// Whether execution failed or returned an error status.
    pub is_error: bool,
    /// Provenance trust tag of the produced observation.
    pub trust: TrustLevel,
    /// Optional unified diff or structured metadata summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
    /// Optional content-addressed image attachments produced by this tool.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageAttachment>,
}

impl ToolOutput {
    /// Creates a successful workspace-trusted tool output.
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            trust: TrustLevel::WorkspaceData,
            diff: None,
            images: Vec::new(),
        }
    }

    /// Creates a failed tool output.
    pub fn err(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
            trust: TrustLevel::WorkspaceData,
            diff: None,
            images: Vec::new(),
        }
    }

    /// Attaches content-addressed images to this tool output.
    #[must_use]
    pub fn with_images(mut self, images: Vec<ImageAttachment>) -> Self {
        self.images = images;
        self
    }
}
