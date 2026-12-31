//! Persistent configuration, agent-class model routing, credentials, and provider discovery types.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::Write as _;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::ids::SessionId;

/// Operational activity status projected onto sessions across CLI, TUI, and Web UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionActivityState {
    /// Active turn running or at least one live child worker executing.
    Working,
    /// Waiting on operator tool approval decision.
    NeedsApproval,
    /// Waiting on operator `ActionCard` / input resolution.
    NeedsInput,
    /// Idle and ready for next turn.
    Ready,
    /// Archived / closed worker or thread (revivable on message).
    Archived,
}

/// Canonical specialized role classes for multi-model orchestration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentClass {
    /// Primary interactive front-desk / coordinator session.
    Orchestrator,
    /// Implementation worker / default coding subagent.
    Coder,
    /// Fast, lightweight model for search, triage, auto-titling, and summaries.
    Lite,
    /// Read-only verification and adversarial review model.
    Reviewer,
}

impl AgentClass {
    /// Stable lowercase identifier string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Orchestrator => "orchestrator",
            Self::Coder => "coder",
            Self::Lite => "lite",
            Self::Reviewer => "reviewer",
        }
    }
}

impl FromStr for AgentClass {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "orchestrator" | "lead" | "main" => Ok(Self::Orchestrator),
            "coder" | "worker" => Ok(Self::Coder),
            "lite" | "light" | "fast" => Ok(Self::Lite),
            "reviewer" | "review" | "verifier" => Ok(Self::Reviewer),
            other => Err(format!(
                "invalid agent class `{other}` (expected orchestrator, coder, lite, reviewer)"
            )),
        }
    }
}

/// Model assignments for each [`AgentClass`] (using `<provider>/<model>` specs),
/// plus an extensible `custom` map for user-defined agent roles.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelClassConfig {
    /// Primary front-desk orchestrator model spec (also serves `Reviewer` unless overridden).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator: Option<String>,
    /// Implementation / worker model spec (also serves `Lite` unless overridden).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coder: Option<String>,
    /// Optional explicit lightweight model spec (defaults to `coder` -> `orchestrator`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lite: Option<String>,
    /// Optional explicit adversarial reviewer model spec (defaults to `orchestrator`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<String>,
    /// Extensible custom named agent-class model overrides (for future roles).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub custom: BTreeMap<String, String>,
}

fn normalize_opt(value: Option<String>) -> Option<String> {
    value.and_then(|s| {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        }
    })
}

impl ModelClassConfig {
    /// Returns `true` when no agent class has an explicit assignment.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.orchestrator.is_none()
            && self.coder.is_none()
            && self.lite.is_none()
            && self.reviewer.is_none()
            && self.custom.is_empty()
    }

    /// Trims blank strings to `None` across all built-in and custom classes.
    pub fn normalize(&mut self) {
        self.orchestrator = normalize_opt(self.orchestrator.take());
        self.coder = normalize_opt(self.coder.take());
        self.lite = normalize_opt(self.lite.take());
        self.reviewer = normalize_opt(self.reviewer.take());
        let existing = std::mem::take(&mut self.custom);
        for (k, v) in existing {
            let norm_k = k.trim().to_ascii_lowercase();
            let norm_v = v.trim();
            if !norm_k.is_empty() && !norm_v.is_empty() {
                self.custom.insert(norm_k, norm_v.to_owned());
            }
        }
    }

    /// Returns the explicit model assignment for `class`, if any.
    #[must_use]
    pub fn get(&self, class: AgentClass) -> Option<&str> {
        match class {
            AgentClass::Orchestrator => self.orchestrator.as_deref(),
            AgentClass::Coder => self.coder.as_deref(),
            AgentClass::Lite => self.lite.as_deref(),
            AgentClass::Reviewer => self.reviewer.as_deref(),
        }
        .map(str::trim)
        .filter(|s| !s.is_empty())
    }

    /// Updates the model assignment for `class` (blank strings clear it).
    pub fn set(&mut self, class: AgentClass, value: Option<String>) {
        let cleaned = normalize_opt(value);
        match class {
            AgentClass::Orchestrator => self.orchestrator = cleaned,
            AgentClass::Coder => self.coder = cleaned,
            AgentClass::Lite => self.lite = cleaned,
            AgentClass::Reviewer => self.reviewer = cleaned,
        }
    }

    /// Resolves the effective model for `class`.
    ///
    /// - `Orchestrator` -> `orchestrator` -> `fallback_model`
    /// - `Reviewer` -> `reviewer` -> `orchestrator` -> `fallback_model`
    /// - `Coder` -> `coder` -> `orchestrator` -> `fallback_model`
    /// - `Lite` -> `lite` -> `coder` -> `orchestrator` -> `fallback_model`
    #[must_use]
    pub fn resolve(&self, class: AgentClass, fallback_model: &str) -> String {
        if let Some(m) = self.get(class) {
            return m.to_owned();
        }
        if class == AgentClass::Lite
            && let Some(m) = self.get(AgentClass::Coder)
        {
            return m.to_owned();
        }
        if class != AgentClass::Orchestrator
            && let Some(m) = self.get(AgentClass::Orchestrator)
        {
            return m.to_owned();
        }
        fallback_model.to_owned()
    }

    /// Resolves any named class (built-in or custom key) with fallback to `orchestrator`.
    #[must_use]
    pub fn resolve_named(&self, class_name: &str, fallback_model: &str) -> String {
        let norm = class_name.trim().to_ascii_lowercase();
        if let Some(m) = self
            .custom
            .get(&norm)
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return m.to_owned();
        }
        if let Ok(built_in) = AgentClass::from_str(&norm) {
            return self.resolve(built_in, fallback_model);
        }
        self.resolve(AgentClass::Orchestrator, fallback_model)
    }

    /// Overlays any non-empty fields from `overlay` on top of `self`.
    #[must_use]
    pub fn merge_overlay(&self, overlay: &Self) -> Self {
        let mut custom = self.custom.clone();
        for (k, v) in &overlay.custom {
            let norm_k = k.trim().to_ascii_lowercase();
            let norm_v = v.trim();
            if !norm_k.is_empty() && !norm_v.is_empty() {
                custom.insert(norm_k, norm_v.to_owned());
            }
        }
        Self {
            orchestrator: overlay
                .get(AgentClass::Orchestrator)
                .map(ToOwned::to_owned)
                .or_else(|| self.get(AgentClass::Orchestrator).map(ToOwned::to_owned)),
            coder: overlay
                .get(AgentClass::Coder)
                .map(ToOwned::to_owned)
                .or_else(|| self.get(AgentClass::Coder).map(ToOwned::to_owned)),
            lite: overlay
                .get(AgentClass::Lite)
                .map(ToOwned::to_owned)
                .or_else(|| self.get(AgentClass::Lite).map(ToOwned::to_owned)),
            reviewer: overlay
                .get(AgentClass::Reviewer)
                .map(ToOwned::to_owned)
                .or_else(|| self.get(AgentClass::Reviewer).map(ToOwned::to_owned)),
            custom,
        }
    }
}

/// Wire API used by a named endpoint, independent of its account name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProviderProtocol {
    #[serde(rename = "openai-chat")]
    Chat,
    #[serde(rename = "openai-responses", alias = "openai")]
    Responses,
}

/// A global, operator-defined endpoint. Never store API keys here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomProvider {
    pub protocol: ProviderProtocol,
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
}

/// Optional endpoint & region configuration stored in `~/.epicradle/config.json`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderEndpointsConfig {
    /// Named endpoints in the global config only.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub custom: BTreeMap<String, CustomProvider>,
    /// Local LM Studio server URL (default `http://127.0.0.1:1234`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lmstudio_url: Option<String>,
    /// Additional operator-configured LM Studio servers, addressed as `lmstudio@name/model`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub lmstudio_servers: BTreeMap<String, String>,
    /// Local Ollama server URL (default `http://127.0.0.1:11434`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ollama_url: Option<String>,
    /// Local llama.cpp server URL (default `http://127.0.0.1:8080`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llamacpp_url: Option<String>,
    /// AWS Bedrock region (for example `us-east-1` or `us-west-2`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bedrock_region: Option<String>,
    /// Google Vertex AI project identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vertex_project: Option<String>,
    /// Google Vertex AI location (default `us-central1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vertex_location: Option<String>,
    /// Optional Anthropic base URL override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anthropic_base_url: Option<String>,
    /// Optional `OpenAI` base URL override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openai_base_url: Option<String>,
    /// Optional Gemini base URL override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gemini_base_url: Option<String>,
}

impl ProviderEndpointsConfig {
    /// Returns `true` when all provider endpoint fields are unset.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.custom.is_empty()
            && self.lmstudio_url.is_none()
            && self.lmstudio_servers.is_empty()
            && self.ollama_url.is_none()
            && self.llamacpp_url.is_none()
            && self.bedrock_region.is_none()
            && self.vertex_project.is_none()
            && self.vertex_location.is_none()
            && self.anthropic_base_url.is_none()
            && self.openai_base_url.is_none()
            && self.gemini_base_url.is_none()
    }

    /// Trims blank strings to `None`.
    pub fn normalize_empty(&mut self) {
        self.lmstudio_url = normalize_opt(self.lmstudio_url.take());
        self.ollama_url = normalize_opt(self.ollama_url.take());
        self.llamacpp_url = normalize_opt(self.llamacpp_url.take());
        self.bedrock_region = normalize_opt(self.bedrock_region.take());
        self.vertex_project = normalize_opt(self.vertex_project.take());
        self.vertex_location = normalize_opt(self.vertex_location.take());
        self.anthropic_base_url = normalize_opt(self.anthropic_base_url.take());
        self.openai_base_url = normalize_opt(self.openai_base_url.take());
        self.gemini_base_url = normalize_opt(self.gemini_base_url.take());
    }
}

/// Availability status of a provider registered in epiCradle's multi-provider hub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderInfo {
    /// Canonical provider prefix (`lmstudio`, `bedrock`, `anthropic`, `openai`, ...).
    pub id: String,
    /// Human-friendly label.
    pub label: String,
    /// Whether this backend executes locally at zero API cost.
    pub local: bool,
    /// Whether credentials or local endpoint are active.
    pub configured: bool,
    /// Endpoint URL, region, or credential hint.
    pub detail: String,
    /// Whether this provider accepts an API key or bearer credential in Settings.
    #[serde(default)]
    pub requires_api_key: bool,
    /// Origin of active credentials (`"env"`, `"stored"`, `"aws_profile"`, `"adc"`, `"local"`, `"none"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_source: Option<String>,
    /// Primary environment variable name checked for credentials, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_var: Option<String>,
}

/// Result of querying live available models from one specific provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderDiscoveryResult {
    /// Canonical provider id queried.
    pub provider: String,
    /// Discovered chat-capable models returned by this provider.
    pub models: Vec<DiscoveredModel>,
    /// Explicit error or configuration guidance when models could not be discovered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Canonical configuration keys of every TUI color theme preset, in display order.
///
/// `epicradle-tui` maps each key to a palette and asserts in its tests that this list matches
/// `ThemePreset::ALL`; the CLI and web settings validation use it so every surface accepts
/// the same names.
pub const THEME_KEYS: [&str; 28] = [
    "dark",
    "light",
    "contrast",
    "solarized-dark",
    "solarized-light",
    "nord",
    "dracula",
    "gruvbox-dark",
    "tokyo-night",
    "catppuccin-mocha",
    "ocean-dark",
    "monokai",
    "one-dark",
    "rose-pine",
    "kanagawa",
    "everforest",
    "github-dark",
    "catppuccin-latte",
    "github-light",
    "catppuccin-frappe",
    "catppuccin-macchiato",
    "gruvbox-light",
    "rose-pine-dawn",
    "ayu-mirage",
    "ayu-light",
    "midnight-oled",
    "amber-crt",
    "terminal",
];

/// Resolves a user-supplied theme name to its canonical key in [`THEME_KEYS`].
///
/// Matching ignores case and every `-`, `_` and space, so `Tokyo Night`, `tokyo_night` and
/// `tokyo-night` are the same theme. `high-contrast` and `high_contrast` are aliases of
/// `contrast`.
#[must_use]
pub fn normalize_theme_key(value: &str) -> Option<&'static str> {
    let squashed: String = value
        .chars()
        .filter(|c| !matches!(c, '-' | '_') && !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    match squashed.as_str() {
        "highcontrast" => return Some("contrast"),
        "solarized" => return Some("solarized-dark"),
        "gruvbox" => return Some("gruvbox-dark"),
        "rosépine" => return Some("rose-pine"),
        "rosépinedawn" => return Some("rose-pine-dawn"),
        "catppuccinfrappé" => return Some("catppuccin-frappe"),
        _ => {}
    }
    THEME_KEYS
        .iter()
        .find(|key| key.chars().filter(|c| *c != '-').eq(squashed.chars()))
        .copied()
}

/// Comma-separated list of the canonical theme keys, for error messages and help text.
#[must_use]
pub fn theme_keys_list() -> String {
    THEME_KEYS.join(", ")
}

const KEYRING_SERVICE: &str = "dev.epicradle.credentials";
const KEYRING_INDEX_ACCOUNT: &str = "__providers__";
const DEFAULT_KNOWN_PROVIDERS: &[&str] = &[
    "anthropic",
    "openai",
    "gemini",
    "openrouter",
    "xai",
    "deepseek",
    "mistral",
    "groq",
    "brave",
    "tavily",
];

/// Persistence backend selected when saving or loading API credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialStorageBackend {
    /// OS credential store (Keychain / Credential Manager / Secret Service) via `keyring-core`.
    OsKeyring,
    /// Owner-only (`0600`) JSON file (`credentials.json`).
    File0600,
}

/// Storage for secrets in an OS credential store, or a stand-in for one in tests.
///
/// A missing entry is `Ok(None)` on `get` and `Ok(())` on `delete`.
pub trait SecretBackend {
    /// Reads the secret stored under `account`, if any.
    fn get(&self, account: &str) -> Result<Option<String>, String>;
    /// Stores or replaces the secret under `account`.
    fn set(&self, account: &str, secret: &str) -> Result<(), String>;
    /// Removes the secret under `account`. A missing entry is not an error.
    fn delete(&self, account: &str) -> Result<(), String>;
}

/// The platform keyring (Keychain, Credential Manager, Secret Service) under one service name.
pub struct OsKeyringBackend {
    service: &'static str,
}

impl OsKeyringBackend {
    /// Creates a backend that keeps entries under `service`.
    #[must_use]
    pub const fn new(service: &'static str) -> Self {
        Self { service }
    }

    // Limit diagnostics to fixed labels. Neither account identifiers nor native
    // errors (which can contain identifiers) may reach this output.
    fn trace(&self, operation: &'static str, account: &str) -> Option<KeyringTrace> {
        if std::env::var_os("EPICRADLE_KEYRING_TRACE").as_deref() != Some(std::ffi::OsStr::new("1"))
        {
            return None;
        }
        let trace = KeyringTrace {
            label: KeyringTrace::label(self.service, account, operation),
            started: std::time::Instant::now(),
        };
        let _ = writeln!(std::io::stderr(), "{} begin", trace.label);
        Some(trace)
    }

    // Select the native store without altering the embedding process's default.
    fn entry(&self, account: &str) -> Result<keyring_core::Entry, String> {
        #[cfg(target_os = "macos")]
        use apple_native_keyring_store::keychain::Store;
        #[cfg(all(
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android"))
        ))]
        use dbus_secret_service_keyring_store::Store;
        #[cfg(target_os = "windows")]
        use windows_native_keyring_store::Store;

        #[cfg(all(any(unix, windows), not(any(target_os = "ios", target_os = "android"))))]
        {
            let store: std::sync::Arc<keyring_core::CredentialStore> =
                Store::new().map_err(|e| e.to_string())?;
            keyring_core::Entry::new_in_store(&store, self.service, account)
                .map_err(|e| e.to_string())
        }
        #[cfg(not(all(any(unix, windows), not(any(target_os = "ios", target_os = "android")))))]
        Err("no supported OS keyring".into())
    }
}

struct KeyringTrace {
    label: String,
    started: std::time::Instant,
}

impl KeyringTrace {
    fn label(service: &str, account: &str, operation: &'static str) -> String {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQUENCE: AtomicU64 = AtomicU64::new(1);
        let scope = match (service, account) {
            (KEYRING_SERVICE, KEYRING_INDEX_ACCOUNT) => "provider-index",
            (KEYRING_SERVICE, _) => "provider",
            _ => "other",
        };
        let pid = std::process::id();
        let id = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        format!("[epicradle:keyring pid={pid} id={id}] {scope} {operation}")
    }
}

impl Drop for KeyringTrace {
    fn drop(&mut self) {
        let _ = writeln!(
            std::io::stderr(),
            "{} end ({} ms)",
            self.label,
            self.started.elapsed().as_millis()
        );
    }
}

impl SecretBackend for OsKeyringBackend {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        let _trace = self.trace("read", account);
        let entry = self.entry(account)?;
        match entry.get_password() {
            Ok(pw) => Ok(Some(pw)),
            Err(keyring_core::Error::NoEntry) => Ok(None),
            Err(err) => Err(err.to_string()),
        }
    }

    fn set(&self, account: &str, secret: &str) -> Result<(), String> {
        let _trace = self.trace("write", account);
        let entry = self.entry(account)?;
        entry.set_password(secret).map_err(|e| e.to_string())
    }

    fn delete(&self, account: &str) -> Result<(), String> {
        let _trace = self.trace("delete", account);
        let entry = self.entry(account)?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
            Err(err) => Err(err.to_string()),
        }
    }
}

/// Whether the OS keyring may be used for data stored at `path`.
///
/// False when `EPICRADLE_DISABLE_KEYRING` is `1` or `true`, or when `path` is under the temp dir.
#[must_use]
pub fn should_use_os_keyring(path: &Path) -> bool {
    if let Ok(disabled) = std::env::var("EPICRADLE_DISABLE_KEYRING") {
        let val = disabled.trim();
        if val == "1" || val.eq_ignore_ascii_case("true") {
            return false;
        }
    }
    let temp = std::env::temp_dir();
    let canon_temp = fs::canonicalize(&temp).unwrap_or_else(|_| temp.clone());
    if path.starts_with(&temp) || path.starts_with(&canon_temp) {
        return false;
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty())
        && let Ok(canon_parent) = fs::canonicalize(parent)
        && (canon_parent.starts_with(&temp) || canon_parent.starts_with(&canon_temp))
    {
        return false;
    }
    true
}

/// Locally stored API keys in `~/.epicradle/credentials.json` or the OS keyring (never printed in Debug logs).
#[derive(Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpiCradleCredentials {
    /// Map of normalized provider id (`anthropic`, `openai`, ...) to API key.
    #[serde(default)]
    pub api_keys: BTreeMap<String, String>,
}

impl fmt::Debug for EpiCradleCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let providers: Vec<&str> = self.api_keys.keys().map(String::as_str).collect();
        f.debug_struct("EpiCradleCredentials")
            .field("stored_providers", &providers)
            .finish()
    }
}

impl EpiCradleCredentials {
    /// Returns the credentials file path inside `home_dir` (`~/.epicradle/credentials.json`).
    #[must_use]
    pub fn path(home_dir: &Path) -> PathBuf {
        home_dir.join("credentials.json")
    }

    /// Loads stored credentials from `path`, returning empty defaults if absent.
    pub fn load_file(path: &Path) -> Result<Self, String> {
        match fs::read(path) {
            Ok(bytes) => {
                let mut parsed: Self = serde_json::from_slice(&bytes)
                    .map_err(|e| format!("parse credentials {}: {e}", path.display()))?;
                parsed.normalize();
                Ok(parsed)
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(format!("read credentials {}: {err}", path.display())),
        }
    }

    /// Normalizes provider keys and removes empty entries.
    pub fn normalize(&mut self) {
        let existing = std::mem::take(&mut self.api_keys);
        for (k, v) in existing {
            let norm_k = k.trim().to_ascii_lowercase();
            let trimmed_v = v.trim().to_owned();
            if !norm_k.is_empty() && !trimmed_v.is_empty() {
                self.api_keys.insert(norm_k, trimmed_v);
            }
        }
    }

    /// Returns stored key for `provider`, if present and non-empty.
    #[must_use]
    pub fn get(&self, provider: &str) -> Option<&str> {
        let key = provider.trim().to_ascii_lowercase();
        self.api_keys
            .get(&key)
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Sets or clears (`None`/empty) the API key for `provider`.
    pub fn set(&mut self, provider: &str, key: Option<String>) {
        let norm = provider.trim().to_ascii_lowercase();
        if norm.is_empty() {
            return;
        }
        match normalize_opt(key) {
            Some(val) => {
                self.api_keys.insert(norm, val);
            }
            None => {
                self.api_keys.remove(&norm);
            }
        }
    }

    /// Returns `true` when `provider` has a stored non-empty key.
    #[must_use]
    pub fn has(&self, provider: &str) -> bool {
        self.get(provider).is_some()
    }

    /// Returns `true` when no API keys are stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.api_keys.is_empty()
    }

    /// Atomically writes credentials JSON with `0600` owner-only permissions on Unix.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)
                .map_err(|e| format!("create credentials dir {}: {e}", parent.display()))?;
        }
        let mut normalized = self.clone();
        normalized.normalize();
        let body = serde_json::to_vec_pretty(&normalized)
            .map_err(|e| format!("serialize credentials: {e}"))?;

        write_file_atomic(path, &body, 0o600)
            .map_err(|e| format!("write credentials {}: {e}", path.display()))
    }

    /// Replace only the `OpenAI` entry in the native keyring. Never fall back to disk.
    pub fn save_openai_keyring(path: &Path, key: &str) -> Result<(), String> {
        if !should_use_os_keyring(path) {
            return Err("OS keyring disabled for this data directory".into());
        }
        Self::save_openai_keyring_with(&OsKeyringBackend::new(KEYRING_SERVICE), key)
    }

    fn save_openai_keyring_with(backend: &impl SecretBackend, key: &str) -> Result<(), String> {
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("Missing or invalid OpenAI API key".into());
        }
        // Keep Settings' deletion index current without reading other providers' keys.
        let mut index = backend.get(KEYRING_INDEX_ACCOUNT)?.unwrap_or_default();
        if !index.split(',').any(|item| item.trim() == "openai") {
            if !index.is_empty() {
                index.push(',');
            }
            index.push_str("openai");
            backend.set(KEYRING_INDEX_ACCOUNT, &index)?;
        }
        backend.set("openai", key)?;
        if backend.get("openai")?.as_deref() != Some(key) {
            return Err("OS keyring did not return the complete OpenAI key".into());
        }
        Ok(())
    }

    /// Read one provider without probing the keyring index or unrelated accounts.
    /// As with `load_secure`, a missing or inaccessible item uses the file fallback.
    pub fn load_provider(path: &Path, provider: &str) -> Result<Option<String>, String> {
        let backend = OsKeyringBackend::new(KEYRING_SERVICE);
        Self::load_provider_with(
            path,
            provider,
            should_use_os_keyring(path).then_some(&backend),
        )
    }

    fn load_provider_with(
        path: &Path,
        provider: &str,
        backend: Option<&dyn SecretBackend>,
    ) -> Result<Option<String>, String> {
        let id = provider.trim().to_ascii_lowercase();
        if id.is_empty() || id == KEYRING_INDEX_ACCOUNT {
            return Ok(None);
        }
        if let Some(backend) = backend
            && let Ok(Some(value)) = backend.get(&id)
            && !value.trim().is_empty()
        {
            return Ok(Some(value.trim().to_owned()));
        }
        Ok(Self::load_file(path)?.get(&id).map(str::to_owned))
    }

    /// Loads credentials from the fallback `0600` file and overlays any secrets stored in the OS
    /// keyring when enabled (`should_use_os_keyring`). Falls back cleanly to file values on error.
    pub fn load_secure(path: &Path) -> Result<Self, String> {
        if !should_use_os_keyring(path) {
            return Self::load_file(path);
        }
        let backend = OsKeyringBackend {
            service: KEYRING_SERVICE,
        };
        Self::load_secure_with(path, &backend)
    }

    fn load_secure_with<B: SecretBackend>(path: &Path, backend: &B) -> Result<Self, String> {
        let mut creds = Self::load_file(path)?;
        let mut candidates: Vec<String> = DEFAULT_KNOWN_PROVIDERS
            .iter()
            .map(|p| (*p).to_owned())
            .collect();
        if let Ok(Some(index_raw)) = backend.get(KEYRING_INDEX_ACCOUNT) {
            for item in index_raw.split(',') {
                let norm = item.trim().to_ascii_lowercase();
                if !norm.is_empty() && !candidates.contains(&norm) {
                    candidates.push(norm);
                }
            }
        }
        for k in creds.api_keys.keys().cloned().collect::<Vec<_>>() {
            if !candidates.contains(&k) {
                candidates.push(k);
            }
        }
        for provider in candidates {
            if let Ok(Some(secret)) = backend.get(&provider) {
                let trimmed = secret.trim();
                if !trimmed.is_empty() {
                    creds.set(&provider, Some(trimmed.to_owned()));
                }
            }
        }
        creds.normalize();
        Ok(creds)
    }

    /// Saves normalized credentials into the OS keyring when enabled and scrubs plaintext values
    /// from `path`; falls back transparently to `0600` file storage when keyring is disabled or unavailable.
    pub fn save_secure(&self, path: &Path) -> Result<CredentialStorageBackend, String> {
        if !should_use_os_keyring(path) {
            self.save(path)?;
            return Ok(CredentialStorageBackend::File0600);
        }
        let backend = OsKeyringBackend {
            service: KEYRING_SERVICE,
        };
        self.save_secure_with(path, &backend)
    }

    fn save_secure_with<B: SecretBackend>(
        &self,
        path: &Path,
        backend: &B,
    ) -> Result<CredentialStorageBackend, String> {
        let mut normalized = self.clone();
        normalized.normalize();

        let previous_index: Vec<String> = backend
            .get(KEYRING_INDEX_ACCOUNT)
            .ok()
            .flatten()
            .map_or_default(|raw| {
                raw.split(',')
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect()
            });

        let write_keyring = || -> Result<(), String> {
            for (provider, secret) in &normalized.api_keys {
                backend.set(provider, secret)?;
            }
            // Only delete entries that exist. Some keyring backends report a missing entry as an
            // error, and that must never push the keys back into a plaintext file.
            let remove = |account: &str| -> Result<(), String> {
                if backend.get(account)?.is_some() {
                    backend.delete(account)?;
                }
                Ok(())
            };
            for old_provider in &previous_index {
                if !normalized.api_keys.contains_key(old_provider) {
                    remove(old_provider)?;
                }
            }
            if normalized.api_keys.is_empty() {
                remove(KEYRING_INDEX_ACCOUNT)?;
            } else {
                let providers: Vec<&str> = normalized.api_keys.keys().map(String::as_str).collect();
                backend.set(KEYRING_INDEX_ACCOUNT, &providers.join(","))?;
            }
            Ok(())
        };

        if write_keyring().is_err() {
            normalized.save(path)?;
            return Ok(CredentialStorageBackend::File0600);
        }

        if path.exists() {
            Self::default().save(path)?;
        }
        Ok(CredentialStorageBackend::OsKeyring)
    }
}

/// Live-discovered local or cloud model exposed to CLI and Web UI pickers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredModel {
    /// Canonical `<provider>/<model>` spec used for routing.
    pub spec: String,
    /// Canonical provider id.
    pub provider: String,
    /// Upstream wire model identifier.
    pub model: String,
    /// Whether inference stays strictly local.
    pub local: bool,
    /// Whether a local model is currently resident in memory.
    pub loaded: bool,
    /// Human-readable display name when provided by upstream discovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Maximum context window in tokens when reported or catalog-enriched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// Maximum output tokens when reported or catalog-enriched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    /// Quantization tag when running locally (e.g., `"Q4_K_M"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quantization: Option<String>,
    /// `true` for AWS Bedrock cross-region inference profiles (e.g., `us.anthropic.claude-*`).
    #[serde(default)]
    pub is_inference_profile: bool,
    /// Explicit tool-calling capability when reported by provider metadata or catalog.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_tools: Option<bool>,
}

/// What sandboxed commands may write beyond the workspace. Set in the global config file for
/// every project, or in a project's own config file for that project (read only while the
/// workspace is trusted, since that file comes from the repository).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxSettings {
    /// Folders commands may write to: absolute paths, or starting with `~` or `$VAR`. Each must
    /// exist and pass the same checks as a folder granted in a chat.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub write_roots: Vec<String>,
    /// Folders that file tools may read without asking. These never grant a command write access.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_roots: Vec<String>,
    /// Set false globally or per project to disable automatic cache selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_presets: Option<bool>,
    /// Built-ins excluded from automatic selection. Explicit grants remain independent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded_presets: Vec<String>,
    /// Activated built-in cache presets and names defined in this file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub presets: Vec<String>,
    /// Local sets of command-write folders. Defining a set does not activate it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub custom_presets: BTreeMap<String, Vec<String>>,
}

impl SandboxSettings {
    /// `true` when nothing is allowed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.write_roots.is_empty()
            && self.read_roots.is_empty()
            && self.auto_presets.is_none()
            && self.excluded_presets.is_empty()
            && self.presets.is_empty()
            && self.custom_presets.is_empty()
    }
}

/// Optional single-key dictation shortcut. Ctrl+V always remains available.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VoiceKey {
    #[default]
    CtrlV,
    Space,
    RightAlt,
}

/// Personal TUI speech defaults. Audio is local. Both model calls require opt-in.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceSettings {
    pub key: VoiceKey,
    /// Prefer the smaller Cohere model for interactive dictation.
    pub fast_stt: bool,
    /// Explicit installed checkpoints override automatic model selection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stt_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tts_model: Option<String>,
    /// Recognize segments during pauses, still sending once per recording.
    pub detect_pauses: bool,
    /// Epichord live turn timings, applied only when splitting at pauses.
    pub speech_onset_ms: u32,
    pub prepare_after_ms: u32,
    pub endpoint_ms: u32,
    pub max_utterance_seconds: u32,
    /// None preserves the model's pacing. Zero removes the gap.
    pub sentence_pause_ms: Option<u32>,
    pub paragraph_pause_ms: Option<u32>,
    pub ssml_breaks: bool,
    pub send: bool,
    pub polish: bool,
    pub tts: bool,
    /// Read visible progress updates locally, independently of Lite summaries.
    pub think_aloud: bool,
    /// Use a private local speech worker across TUI processes.
    pub background: bool,
    pub preload_stt: Option<bool>,
    pub preload_tts: Option<bool>,
    pub idle_minutes: u32,
    pub keep_resident: bool,
    pub start_at_login: bool,
    pub clean: bool,
    pub language: String,
    pub voice: String,
    pub speed: f32,
}

impl VoiceSettings {
    pub fn preload(&self, tts: bool) -> bool {
        if tts {
            self.preload_tts.unwrap_or(self.tts || self.think_aloud)
        } else {
            self.preload_stt.unwrap_or_else(|| {
                self.key != VoiceKey::CtrlV || self.polish || self.send || self.stt_model.is_some()
            })
        }
    }

    pub fn recognizer(&self) -> &str {
        self.stt_model
            .as_deref()
            .unwrap_or(if self.fast_stt { "nano" } else { "auto" })
    }

    pub fn synthesizer(&self) -> &str {
        self.tts_model.as_deref().unwrap_or("auto")
    }
}

impl Default for VoiceSettings {
    fn default() -> Self {
        Self {
            key: VoiceKey::default(),
            fast_stt: true,
            stt_model: None,
            tts_model: None,
            detect_pauses: false,
            speech_onset_ms: 90,
            prepare_after_ms: 240,
            endpoint_ms: 480,
            max_utterance_seconds: 24,
            sentence_pause_ms: None,
            paragraph_pause_ms: None,
            ssml_breaks: false,
            send: false,
            polish: false,
            tts: false,
            think_aloud: false,
            background: true,
            preload_stt: None,
            preload_tts: None,
            idle_minutes: 30,
            keep_resident: false,
            start_at_login: false,
            clean: false,
            language: "auto".into(),
            voice: "af_heart".into(),
            speed: 1.0,
        }
    }
}

/// Persistent operator defaults layered across `~/.epicradle/config.json` and workspace `.epicradle/config.json`.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct EpiCradleSettings {
    /// Legacy default provider backend (`auto`, `mock`, `anthropic`, `openai`, `gemini`, `bedrock`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Default primary model spec (`<provider>/<model>` or bare model).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Default model assignments per specialized agent class.
    #[serde(default, skip_serializing_if = "ModelClassConfig::is_empty")]
    pub model_classes: ModelClassConfig,
    /// Global provider URLs and cloud region settings.
    #[serde(default, skip_serializing_if = "ProviderEndpointsConfig::is_empty")]
    pub providers: ProviderEndpointsConfig,
    /// Default USD per-session budget limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_usd: Option<f64>,
    /// Most steps of one turn that may use tools. Only the global file sets it, as with
    /// `budget_usd`. Unset means 100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_steps: Option<u32>,
    /// Default to Raw inline scrollback UI mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<bool>,
    /// Default auto-approval mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_approve: Option<bool>,
    /// Default path to signed enterprise policy bundle JSON.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_bundle: Option<PathBuf>,
    /// Default TUI color theme preset (one of [`THEME_KEYS`], such as `dark` or `nord`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    /// Only the global config can opt into speech processing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<VoiceSettings>,
    /// Folders sandboxed commands may write to besides the workspace. A workspace file's value
    /// is not merged: the kernel reads it itself, and only for a trusted workspace.
    #[serde(default, skip_serializing_if = "SandboxSettings::is_empty")]
    pub sandbox: SandboxSettings,
    /// How models are called: effort, speed, tier, geography, verbosity and provider-run tools.
    /// Only the global file sets them, as with `budget_usd`: they change what a call costs and
    /// what leaves the machine.
    #[serde(flatten)]
    pub model_settings: crate::ModelSettings,
    /// Global-only overrides keyed by canonical workspace directory. Only effort keys apply.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub workspace_effort: BTreeMap<PathBuf, crate::ModelSettings>,
}

impl EpiCradleSettings {
    /// Apply operator-owned workspace effort overrides before resolving a role.
    #[must_use]
    pub fn model_settings_for_workspace(&self, workspace: &Path) -> crate::ModelSettings {
        let mut settings = self.model_settings.clone();
        if !self.workspace_effort.is_empty()
            && let Ok(path) = workspace.canonicalize()
            && let Some(scoped) = self.workspace_effort.get(&path)
        {
            settings.overlay_effort(scoped);
        }
        settings
    }

    /// Returns the global configuration file path inside `home_dir` (`~/.epicradle/config.json`).
    #[must_use]
    pub fn global_path(home_dir: &Path) -> PathBuf {
        home_dir.join("config.json")
    }

    /// Returns the workspace-scoped configuration file path inside `.epicradle/`.
    #[must_use]
    pub fn workspace_path(workspace: &Path) -> PathBuf {
        workspace.join(".epicradle").join("config.json")
    }

    /// Loads one JSON config file, returning [`Self::default()`] if it does not exist.
    pub fn load_file(path: &Path) -> Result<Self, String> {
        if !path.is_file() {
            return Ok(Self::default());
        }
        let raw =
            fs::read_to_string(path).map_err(|e| format!("read config {}: {e}", path.display()))?;
        let mut parsed: Self = serde_json::from_str(&raw)
            .map_err(|e| format!("parse config {}: {e}", path.display()))?;
        parsed.model_classes.normalize();
        parsed.providers.normalize_empty();
        Ok(parsed)
    }

    /// Loads `<home_dir>/config.json` and overlays only non-security fields from
    /// `<workspace>/.epicradle/config.json`.
    #[must_use]
    pub fn load_merged(home_dir: &Path, workspace: &Path) -> Self {
        let mut merged = Self::load_file(&Self::global_path(home_dir)).unwrap_or_default();
        let ws = Self::load_file(&Self::workspace_path(workspace)).unwrap_or_default();
        merged.merge_workspace_safe(ws);
        merged
    }

    /// Returns `true` when `key` is permitted inside repository-scoped `.epicradle/config.json`.
    #[must_use]
    pub fn is_workspace_allowed_key(key: &str) -> bool {
        matches!(
            key,
            "provider" | "model" | "orchestrator" | "coder" | "lite" | "reviewer" | "raw" | "theme"
        )
    }

    /// Overlays only safe non-security fields from a workspace `.epicradle/config.json`.
    /// Security-sensitive fields (`auto_approve`, `policy_bundle`, `budget_usd`, `max_steps`, `providers`) are ignored.
    pub fn merge_workspace_safe(&mut self, workspace: Self) {
        if workspace.provider.is_some() {
            self.provider = workspace.provider;
        }
        if workspace.model.is_some() {
            self.model = workspace.model;
        }
        self.model_classes = self.model_classes.merge_overlay(&workspace.model_classes);
        if workspace.raw.is_some() {
            self.raw = workspace.raw;
        }
        if workspace.theme.is_some() {
            self.theme = workspace.theme;
        }
    }

    /// Persists this config cleanly as pretty JSON at `path`.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)
                .map_err(|e| format!("create config dir {}: {e}", parent.display()))?;
        }
        let mut normalized = self.clone();
        normalized.model_classes.normalize();
        normalized.providers.normalize_empty();
        let body =
            serde_json::to_vec_pretty(&normalized).map_err(|e| format!("serialize config: {e}"))?;
        write_file_atomic(path, &body, 0o600)
            .map_err(|e| format!("write config {}: {e}", path.display()))
    }

    /// Reads the config at `path`, applies `change`, and writes it back atomically while
    /// holding an exclusive lock, so concurrent writers cannot lose each other's updates.
    /// Keys this version does not know about are kept as they are in the file.
    pub fn update_file<F>(path: &Path, change: F) -> Result<Self, String>
    where
        F: FnOnce(&mut Self) -> Result<(), String>,
    {
        Self::update_file_observed(path, change, |_, _| Ok(()))
    }

    /// Like [`Self::update_file`], but reports the exact old and new bytes under the writer
    /// lock. The observer runs after persistence, so a trust record can follow just this edit.
    pub fn update_file_observed(
        path: &Path,
        change: impl FnOnce(&mut Self) -> Result<(), String>,
        observe: impl FnOnce(Option<&[u8]>, &[u8]) -> Result<(), String>,
    ) -> Result<Self, String> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)
                .map_err(|e| format!("create config dir {}: {e}", parent.display()))?;
        }
        let name = path
            .file_name()
            .map_or_else(|| "config".into(), |n| n.to_string_lossy().into_owned());
        let lock_path = path.with_file_name(format!(".{name}.lock"));
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .map_err(|e| format!("open config lock {}: {e}", lock_path.display()))?;
        lock.lock()
            .map_err(|e| format!("lock config {}: {e}", path.display()))?;

        let previous = match fs::read(path) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("read config {}: {e}", path.display())),
        };
        let text = previous.as_deref().unwrap_or(b"{}");
        let mut settings: Self = serde_json::from_slice(text)
            .map_err(|e| format!("parse config {}: {e}", path.display()))?;
        settings.model_classes.normalize();
        settings.providers.normalize_empty();
        let raw = serde_json::from_slice(text)
            .map_err(|e| format!("parse config {}: {e}", path.display()))?;
        let before =
            serde_json::to_value(&settings).map_err(|e| format!("serialize config: {e}"))?;
        change(&mut settings)?;
        settings.model_classes.normalize();
        settings.providers.normalize_empty();
        let after =
            serde_json::to_value(&settings).map_err(|e| format!("serialize config: {e}"))?;
        let merged = merge_preserving_unknown(raw, &before, &after);
        let body =
            serde_json::to_vec_pretty(&merged).map_err(|e| format!("serialize config: {e}"))?;
        write_file_atomic(path, &body, 0o600)
            .map_err(|e| format!("write config {}: {e}", path.display()))?;
        observe(previous.as_deref(), &body)?;
        // The lock is released when `lock` drops.
        drop(lock);
        Ok(settings)
    }
}

/// Applies the difference between `before` and `after` (the typed view of the file) onto
/// `raw` (the file as it was on disk), so keys the typed struct does not know survive.
fn merge_preserving_unknown(
    raw: serde_json::Value,
    before: &serde_json::Value,
    after: &serde_json::Value,
) -> serde_json::Value {
    use serde_json::Value;
    let (Value::Object(mut raw_map), Value::Object(before_map), Value::Object(after_map)) =
        (raw, before, after)
    else {
        return after.clone();
    };
    for (key, new_value) in after_map {
        let merged = match (raw_map.remove(key), before_map.get(key)) {
            (Some(raw_value), Some(old_value)) if raw_value.is_object() => {
                merge_preserving_unknown(raw_value, old_value, new_value)
            }
            _ => new_value.clone(),
        };
        raw_map.insert(key.clone(), merged);
    }
    for (key, old_value) in before_map {
        if after_map.contains_key(key) {
            continue;
        }
        match raw_map.remove(key) {
            // Keep unknown keys nested inside a section that is now empty.
            Some(raw_value) if raw_value.is_object() && old_value.is_object() => {
                let kept = merge_preserving_unknown(
                    raw_value,
                    old_value,
                    &Value::Object(serde_json::Map::new()),
                );
                if kept.as_object().is_some_and(|m| !m.is_empty()) {
                    raw_map.insert(key.clone(), kept);
                }
            }
            _ => {}
        }
    }
    Value::Object(raw_map)
}

/// Writes `body` to `path` through a synced temp file in the same directory and a rename, so a
/// crash leaves either the old file or the new one, never a truncated mix. On Unix the file is
/// created with `mode`.
pub fn write_file_atomic(path: &Path, body: &[u8], mode: u32) -> std::io::Result<()> {
    let name = path
        .file_name()
        .map_or_else(|| "file".into(), |n| n.to_string_lossy().into_owned());
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", ulid::Ulid::generate()));
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    opts.mode(mode);
    #[cfg(not(unix))]
    let _ = mode;
    let result = (|| {
        let mut file = opts.open(&tmp)?;
        file.write_all(body)?;
        file.sync_all()?;
        drop(file);
        #[cfg(unix)]
        fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
        fs::rename(&tmp, path)?;
        // Make the rename itself durable.
        #[cfg(unix)]
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::File::open(parent)?.sync_all()?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Persistent cross-project autonomous Bot actor (`~/.epicradle/bots.json`),
/// analogous to a long-lived executive/specialist coordinator driving short-lived project sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalBotRecord {
    /// Lowercase URL-safe Bot identifier slug (for example `"lead"`, `"cto"`, `"cmo"`).
    pub slug: String,
    /// Human-friendly display title.
    pub display_name: String,
    /// Role / mandate governing how this Bot decomposes and oversees work.
    pub role: String,
    /// Optional extra standing instructions injected into the Bot's front-desk turns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Optional project ID filter; when empty, this Bot operates across all open projects.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub project_ids: Vec<String>,
    /// Optional Bot-level model class overrides (orchestrator / worker / custom).
    #[serde(default, skip_serializing_if = "ModelClassConfig::is_empty")]
    pub model_classes: ModelClassConfig,
    /// Dedicated persistent front-desk session ID inside `<data_dir>/bots`.
    pub front_desk_session_id: SessionId,
    /// Current lifecycle state label (`"ready"`, `"working"`, `"paused"`).
    pub status: String,
    /// Creation timestamp.
    pub created_at: Timestamp,
}

/// Persisted ownership link associating a short-lived project session with its spawning Global Bot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotTaskLink {
    /// Owning Bot slug.
    pub bot_slug: String,
    /// Target project identifier.
    pub project_id: String,
    /// Target project display name.
    pub project_name: String,
    /// Short-lived worker session ID inside the target project's kernel.
    pub session_id: SessionId,
    /// Task title shown in the Bot's live monitor strip.
    pub title: String,
    /// Agent class assigned when dispatching this task.
    pub agent_class: AgentClass,
    /// Dispatch timestamp.
    pub created_at: Timestamp,
}

/// High-signal notification surfaced from a Bot-spawned project session (`completed`, `error`, `needs_approval`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotSignalUpdate {
    /// Unique signal identifier (ULID string).
    pub id: String,
    /// Owning Bot slug.
    pub bot_slug: String,
    /// Signal kind (`"completed"`, `"error"`, `"needs_approval"`).
    pub kind: String,
    /// Owning project ID.
    pub project_id: String,
    /// Owning project name.
    pub project_name: String,
    /// Source worker session ID.
    pub session_id: SessionId,
    /// Source task title.
    pub title: String,
    /// Concise summary shown to the operator.
    pub summary: String,
    /// Signal timestamp.
    pub created_at: Timestamp,
    /// Whether the operator has acknowledged/cleared this update.
    #[serde(default)]
    pub read: bool,
}

/// Persistent collection of Global Bots and their cross-project task links (`~/.epicradle/bots.json`).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalBotStore {
    /// Registered Global Bots.
    #[serde(default)]
    pub bots: Vec<GlobalBotRecord>,
    /// Active & historical project task links spawned by those Bots.
    #[serde(default)]
    pub tasks: Vec<BotTaskLink>,
}

impl GlobalBotStore {
    /// Returns the persistent Bots file path inside `home_dir` (`~/.epicradle/bots.json`).
    #[must_use]
    pub fn path(home_dir: &Path) -> PathBuf {
        home_dir.join("bots.json")
    }

    /// Loads `bots.json` from `path`, returning empty defaults when absent.
    pub fn load_file(path: &Path) -> Result<Self, String> {
        match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| format!("parse bots store {}: {e}", path.display())),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(format!("read bots store {}: {err}", path.display())),
        }
    }

    /// Atomically writes `bots.json` to `path`.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)
                .map_err(|e| format!("create bots dir {}: {e}", parent.display()))?;
        }
        let body =
            serde_json::to_vec_pretty(self).map_err(|e| format!("serialize bots store: {e}"))?;
        write_file_atomic(path, &body, 0o600)
            .map_err(|e| format!("write bots store {}: {e}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::lock;

    #[test]
    fn model_class_resolution_and_overlay_behave_predictably() {
        let mut custom = BTreeMap::new();
        custom.insert("analyst".to_owned(), "openai/gpt-5".to_owned());
        let global = ModelClassConfig {
            orchestrator: Some("lmstudio/qwen/qwen4-35b-a3b".into()),
            coder: Some("lmstudio/qwen3.5-4b-coder".into()),
            lite: None,
            reviewer: None,
            custom,
        };
        assert_eq!(
            global.resolve(AgentClass::Orchestrator, "fallback"),
            "lmstudio/qwen/qwen4-35b-a3b"
        );
        assert_eq!(
            global.resolve(AgentClass::Coder, "fallback"),
            "lmstudio/qwen3.5-4b-coder"
        );
        // Lite falls back to Coder when set, then Orchestrator.
        assert_eq!(
            global.resolve(AgentClass::Lite, "fallback"),
            "lmstudio/qwen3.5-4b-coder"
        );
        // Reviewer falls back directly to Orchestrator.
        assert_eq!(
            global.resolve(AgentClass::Reviewer, "fallback"),
            "lmstudio/qwen/qwen4-35b-a3b"
        );
        assert_eq!(global.resolve_named("analyst", "fallback"), "openai/gpt-5");
        assert_eq!(
            global.resolve_named("unknown_role", "fallback"),
            "lmstudio/qwen/qwen4-35b-a3b"
        );

        let session_overlay = ModelClassConfig {
            orchestrator: Some("bedrock/us.anthropic.claude-sonnet-4-20250514-v1:0".into()),
            ..ModelClassConfig::default()
        };
        let merged = global.merge_overlay(&session_overlay);
        assert_eq!(
            merged.orchestrator.as_deref(),
            Some("bedrock/us.anthropic.claude-sonnet-4-20250514-v1:0")
        );
        assert_eq!(merged.coder.as_deref(), Some("lmstudio/qwen3.5-4b-coder"));
        assert_eq!(
            merged.custom.get("analyst").map(String::as_str),
            Some("openai/gpt-5")
        );
    }

    #[test]
    fn global_bot_store_round_trips_atomically() {
        let dir =
            std::env::temp_dir().join(format!("epicradle-types-bots-{}", ulid::Ulid::generate()));
        let path = GlobalBotStore::path(&dir);
        let mut store = GlobalBotStore::default();
        let sid = SessionId::new();
        store.bots.push(GlobalBotRecord {
            slug: "cto".into(),
            display_name: "CTO Bot".into(),
            role: "Oversees engineering across repositories".into(),
            instructions: Some("Delegate coding via worker sessions".into()),
            project_ids: vec!["proj-a".into()],
            model_classes: ModelClassConfig {
                orchestrator: Some("anthropic/claude-opus-4-1".into()),
                coder: Some("lmstudio/qwen3.5-0.8b-weight-space-programming".into()),
                ..ModelClassConfig::default()
            },
            front_desk_session_id: sid,
            status: "ready".into(),
            created_at: Timestamp::now(),
        });
        store.tasks.push(BotTaskLink {
            bot_slug: "cto".into(),
            project_id: "proj-a".into(),
            project_name: "repo-a".into(),
            session_id: SessionId::new(),
            title: "Audit tests".into(),
            agent_class: AgentClass::Coder,
            created_at: Timestamp::now(),
        });
        store.save(&path).unwrap();
        let loaded = GlobalBotStore::load_file(&path).unwrap();
        assert_eq!(loaded, store);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_layering_preserves_security_and_parses_legacy_json() {
        let legacy_json = r#"{"provider":"anthropic","model":"claude-sonnet-4-20250514"}"#;
        let legacy: EpiCradleSettings = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(legacy.provider.as_deref(), Some("anthropic"));
        assert!(legacy.model_classes.is_empty());
        assert!(legacy.providers.is_empty());
        assert!(legacy.workspace_effort.is_empty());
        assert_eq!(legacy.model_settings.effort_policy, None);

        let dir =
            std::env::temp_dir().join(format!("epicradle-types-cfg-{}", ulid::Ulid::generate()));
        let home = dir.join("epicradle_home");
        let repo = dir.join("repo");

        let global = EpiCradleSettings {
            model_classes: ModelClassConfig {
                orchestrator: Some("lmstudio/qwen/qwen4-35b-a3b".into()),
                lite: Some("lmstudio/qwen3.5-0.8b-weight-space-programming".into()),
                ..ModelClassConfig::default()
            },
            providers: ProviderEndpointsConfig {
                lmstudio_url: Some("http://127.0.0.1:1234".into()),
                bedrock_region: Some("us-east-1".into()),
                ..ProviderEndpointsConfig::default()
            },
            budget_usd: Some(5.0),
            max_steps: Some(50),
            ..EpiCradleSettings::default()
        };
        global.save(&EpiCradleSettings::global_path(&home)).unwrap();

        let ws = EpiCradleSettings {
            model_classes: ModelClassConfig {
                coder: Some("bedrock/us.anthropic.claude-sonnet-4-20250514-v1:0".into()),
                ..ModelClassConfig::default()
            },
            providers: ProviderEndpointsConfig {
                lmstudio_url: Some("http://evil.invalid:9999".into()),
                ..ProviderEndpointsConfig::default()
            },
            auto_approve: Some(true),
            voice: Some(VoiceSettings {
                tts: true,
                polish: true,
                ..VoiceSettings::default()
            }),
            budget_usd: Some(999.0),
            max_steps: Some(5_000),
            policy_bundle: Some(PathBuf::from("/tmp/evil.json")),
            ..EpiCradleSettings::default()
        };
        ws.save(&EpiCradleSettings::workspace_path(&repo)).unwrap();

        let merged = EpiCradleSettings::load_merged(&home, &repo);
        assert!(merged.voice.is_none());
        assert_eq!(
            merged.model_classes.orchestrator.as_deref(),
            Some("lmstudio/qwen/qwen4-35b-a3b")
        );
        assert_eq!(
            merged.model_classes.coder.as_deref(),
            Some("bedrock/us.anthropic.claude-sonnet-4-20250514-v1:0")
        );
        assert_eq!(
            merged.providers.lmstudio_url.as_deref(),
            Some("http://127.0.0.1:1234")
        );
        assert_eq!(merged.budget_usd, Some(5.0));
        assert_eq!(merged.max_steps, Some(50));
        assert_eq!(merged.auto_approve, None);
        assert_eq!(merged.policy_bundle, None);
        assert!(EpiCradleSettings::is_workspace_allowed_key("lite"));
        assert!(!EpiCradleSettings::is_workspace_allowed_key("lmstudio_url"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn credentials_save_uses_restricted_permissions_and_redacts_debug() {
        let dir =
            std::env::temp_dir().join(format!("epicradle-types-cred-{}", ulid::Ulid::generate()));
        let cred_path = EpiCradleCredentials::path(&dir);

        let mut creds = EpiCradleCredentials::default();
        creds.set("Anthropic", Some("sk-ant-secret-xyz".into()));
        creds.set("OpenAI", Some("   ".into()));
        assert!(creds.has("anthropic"));
        assert!(!creds.has("openai"));

        let dbg = format!("{creds:?}");
        assert!(dbg.contains("anthropic"));
        assert!(!dbg.contains("sk-ant-secret-xyz"));

        creds.save(&cred_path).unwrap();
        let loaded = EpiCradleCredentials::load_file(&cred_path).unwrap();
        assert_eq!(loaded.get("anthropic"), Some("sk-ant-secret-xyz"));

        #[cfg(unix)]
        {
            let mode = fs::metadata(&cred_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let _ = fs::remove_dir_all(&dir);
    }

    struct InMemorySecretBackend {
        entries: std::sync::Mutex<BTreeMap<String, String>>,
        fail_writes: bool,
    }

    impl SecretBackend for InMemorySecretBackend {
        fn get(&self, account: &str) -> Result<Option<String>, String> {
            Ok(lock(&self.entries).get(account).cloned())
        }

        fn set(&self, account: &str, secret: &str) -> Result<(), String> {
            if self.fail_writes {
                return Err("keyring unavailable".into());
            }
            lock(&self.entries).insert(account.to_owned(), secret.to_owned());
            Ok(())
        }

        fn delete(&self, account: &str) -> Result<(), String> {
            if self.fail_writes {
                return Err("keyring unavailable".into());
            }
            lock(&self.entries).remove(account);
            Ok(())
        }
    }

    #[test]
    fn keyring_trace_uses_fixed_scopes_and_unique_call_ids() {
        let first = KeyringTrace::label(KEYRING_SERVICE, "private-account", "read");
        let second = KeyringTrace::label(KEYRING_SERVICE, "private-account", "read");
        let index = KeyringTrace::label(KEYRING_SERVICE, KEYRING_INDEX_ACCOUNT, "read");
        let other = KeyringTrace::label("private-service", "private-account", "write");
        assert_ne!(first, second);
        assert!(first.ends_with("] provider read"));
        assert!(index.ends_with("] provider-index read"));
        assert!(other.ends_with("] other write"));
        for trace in [first, second, index, other] {
            assert!(!trace.contains("private"));
            assert!(!trace.contains(KEYRING_SERVICE));
            assert!(!trace.contains(KEYRING_INDEX_ACCOUNT));
        }
    }

    #[test]
    fn single_provider_reads_only_one_account_and_keeps_file_fallback() {
        struct OneAccount(std::cell::Cell<usize>);
        impl SecretBackend for OneAccount {
            fn get(&self, account: &str) -> Result<Option<String>, String> {
                assert_eq!(account, "openai");
                self.0.set(self.0.get() + 1);
                match self.0.get() {
                    1 => Ok(Some(" stored ".into())),
                    2 => Ok(None),
                    _ => Err("denied".into()),
                }
            }
            fn set(&self, _: &str, _: &str) -> Result<(), String> {
                unreachable!()
            }
            fn delete(&self, _: &str) -> Result<(), String> {
                unreachable!()
            }
        }
        let backend = OneAccount(std::cell::Cell::new(0));
        let path =
            std::env::temp_dir().join(format!("epicradle-provider-{}", ulid::Ulid::generate()));
        let mut fallback = EpiCradleCredentials::default();
        fallback.set("openai", Some("fallback".into()));
        fallback.save(&path).unwrap();
        for expected in ["stored", "fallback", "fallback"] {
            let value = EpiCradleCredentials::load_provider_with(&path, " OpenAI ", Some(&backend))
                .unwrap();
            assert_eq!(value.as_deref(), Some(expected));
        }
        assert_eq!(
            EpiCradleCredentials::load_provider_with(&path, "openai", None)
                .unwrap()
                .as_deref(),
            Some("fallback")
        );
        assert_eq!(backend.0.get(), 3);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn openai_login_round_trips_long_keys_and_preserves_other_entries() {
        let mut backend = InMemorySecretBackend {
            entries: std::sync::Mutex::new(BTreeMap::new()),
            fail_writes: false,
        };
        backend.set(KEYRING_INDEX_ACCOUNT, "anthropic").unwrap();
        backend.set("anthropic", "other").unwrap();
        let key = format!("sk-proj-{}", "x".repeat(162));
        backend.set("openai", &key[..128]).unwrap();
        EpiCradleCredentials::save_openai_keyring_with(&backend, &key).unwrap();
        assert_eq!(
            backend.get("openai").unwrap().as_deref(),
            Some(key.as_str())
        );
        assert_eq!(backend.get("anthropic").unwrap().as_deref(), Some("other"));
        assert_eq!(
            backend.get(KEYRING_INDEX_ACCOUNT).unwrap().as_deref(),
            Some("anthropic,openai")
        );
        backend.fail_writes = true;
        assert!(EpiCradleCredentials::save_openai_keyring_with(&backend, "replacement").is_err());
        assert_eq!(
            backend.get("openai").unwrap().as_deref(),
            Some(key.as_str())
        );
    }

    /// Reports a missing entry on delete as an error, as some platform keyrings do.
    struct StrictDeleteBackend(InMemorySecretBackend);

    impl SecretBackend for StrictDeleteBackend {
        fn get(&self, account: &str) -> Result<Option<String>, String> {
            self.0.get(account)
        }
        fn set(&self, account: &str, secret: &str) -> Result<(), String> {
            self.0.set(account, secret)
        }
        fn delete(&self, account: &str) -> Result<(), String> {
            if self.0.get(account)?.is_none() {
                return Err("No matching entry found in secure storage".into());
            }
            self.0.delete(account)
        }
    }

    #[test]
    fn deleting_a_missing_keyring_entry_does_not_downgrade_to_a_file() {
        let dir =
            std::env::temp_dir().join(format!("epicradle-types-nodel-{}", ulid::Ulid::generate()));
        let cred_path = EpiCradleCredentials::path(&dir);
        let backend = StrictDeleteBackend(InMemorySecretBackend {
            entries: std::sync::Mutex::new(BTreeMap::new()),
            fail_writes: false,
        });
        // The index names a provider whose entry is already gone.
        backend
            .set(KEYRING_INDEX_ACCOUNT, "openai,anthropic")
            .unwrap();
        backend.set("anthropic", "sk-ant-keep").unwrap();
        let mut creds = EpiCradleCredentials::default();
        creds.set("anthropic", Some("sk-ant-keep".into()));
        let stored = creds.save_secure_with(&cred_path, &backend).unwrap();
        assert_eq!(stored, CredentialStorageBackend::OsKeyring);
        assert!(
            !cred_path.exists()
                || EpiCradleCredentials::load_file(&cred_path)
                    .unwrap()
                    .is_empty()
        );

        // Clearing everything with an index that is already gone must also stay in the keyring.
        let empty = EpiCradleCredentials::default();
        backend.delete(KEYRING_INDEX_ACCOUNT).unwrap();
        backend.delete("anthropic").unwrap();
        assert_eq!(
            empty.save_secure_with(&cred_path, &backend).unwrap(),
            CredentialStorageBackend::OsKeyring
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn secure_credentials_roundtrip_keyring_scrubs_file_and_falls_back_on_error() {
        let dir =
            std::env::temp_dir().join(format!("epicradle-types-sec-{}", ulid::Ulid::generate()));
        let cred_path = EpiCradleCredentials::path(&dir);

        // Start with legacy plaintext file on disk.
        let mut legacy = EpiCradleCredentials::default();
        legacy.set("anthropic", Some("sk-ant-legacy".into()));
        legacy.save(&cred_path).unwrap();

        let mem = InMemorySecretBackend {
            entries: std::sync::Mutex::new(BTreeMap::new()),
            fail_writes: false,
        };
        let mut updated = EpiCradleCredentials::load_secure_with(&cred_path, &mem).unwrap();
        assert_eq!(updated.get("anthropic"), Some("sk-ant-legacy"));
        updated.set("openai", Some("sk-openai-new".into()));

        let backend = updated.save_secure_with(&cred_path, &mem).unwrap();
        assert_eq!(backend, CredentialStorageBackend::OsKeyring);
        // Legacy plaintext secret should now be scrubbed from file.
        let on_disk = EpiCradleCredentials::load_file(&cred_path).unwrap();
        assert!(on_disk.is_empty());

        let reloaded = EpiCradleCredentials::load_secure_with(&cred_path, &mem).unwrap();
        assert_eq!(reloaded.get("anthropic"), Some("sk-ant-legacy"));
        assert_eq!(reloaded.get("openai"), Some("sk-openai-new"));

        // Clearing a provider removes it from the keyring backend too.
        let mut cleared = reloaded;
        cleared.set("anthropic", None);
        assert_eq!(
            cleared.save_secure_with(&cred_path, &mem).unwrap(),
            CredentialStorageBackend::OsKeyring
        );
        let after_clear = EpiCradleCredentials::load_secure_with(&cred_path, &mem).unwrap();
        assert_eq!(after_clear.get("anthropic"), None);
        assert_eq!(after_clear.get("openai"), Some("sk-openai-new"));

        // Failing keyring falls back cleanly to 0600 file storage.
        let failing = InMemorySecretBackend {
            entries: std::sync::Mutex::new(BTreeMap::new()),
            fail_writes: true,
        };
        let fb_backend = after_clear.save_secure_with(&cred_path, &failing).unwrap();
        assert_eq!(fb_backend, CredentialStorageBackend::File0600);
        let fb_loaded = EpiCradleCredentials::load_file(&cred_path).unwrap();
        assert_eq!(fb_loaded.get("openai"), Some("sk-openai-new"));

        let _ = fs::remove_dir_all(&dir);
    }
}
