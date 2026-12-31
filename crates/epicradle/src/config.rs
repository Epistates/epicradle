//! Layered global (`~/.epicradle/config.json`) + workspace (`.epicradle/config.json`) settings.

use std::path::PathBuf;
use std::str::FromStr;

use color_eyre::eyre::{WrapErr, bail};
use epicradle_types::AgentClass;
pub use epicradle_types::EpiCradleSettings as EpiCradleConfig;

/// CLI key-setting helper for [`EpiCradleConfig`].
pub trait EpiCradleConfigExt {
    /// Updates a named configuration key from CLI string input.
    fn set_key(&mut self, key: &str, value: &str) -> color_eyre::Result<()>;
}

fn opt_or_clear(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("none")
        || trimmed.eq_ignore_ascii_case("unset")
    {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

impl EpiCradleConfigExt for EpiCradleConfig {
    fn set_key(&mut self, key: &str, value: &str) -> color_eyre::Result<()> {
        match key {
            "provider" => {
                let norm = value.trim().to_ascii_lowercase();
                let norm =
                    epicradle_runtime::connectllm_provider::canonical_provider(&norm).to_owned();
                if norm != "auto"
                    && !epicradle_runtime::connectllm_provider::KNOWN_PROVIDER_IDS
                        .contains(&norm.as_str())
                    && !self.providers.custom.contains_key(&norm)
                {
                    bail!("invalid `provider` value `{value}`");
                }
                self.provider = Some(norm);
            }
            "model" => {
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    bail!("`model` cannot be empty");
                }
                self.model = Some(trimmed.to_owned());
            }
            "orchestrator" | "coder" | "lite" | "reviewer" => {
                let class =
                    AgentClass::from_str(key).map_err(|e| color_eyre::eyre::eyre!("{e}"))?;
                self.model_classes.set(class, opt_or_clear(value));
            }
            key if key.starts_with("providers.custom.") => {
                let name = &key["providers.custom.".len()..];
                if let Some(raw) = opt_or_clear(value) {
                    let endpoint = serde_json::from_str(&raw).wrap_err("Expected a provider JSON object with protocol, base_url and optional api_key_env")?;
                    self.providers.custom.insert(name.into(), endpoint);
                } else {
                    self.providers.custom.remove(name);
                }
            }
            "lmstudio_url" => self.providers.lmstudio_url = opt_or_clear(value),
            _ if key.starts_with("lmstudio_servers.") => {
                let name = key
                    .strip_prefix("lmstudio_servers.")
                    .expect("matched prefix");
                if let Some(url) = opt_or_clear(value) {
                    self.providers.lmstudio_servers.insert(name.into(), url);
                } else {
                    self.providers.lmstudio_servers.remove(name);
                }
            }
            "ollama_url" => self.providers.ollama_url = opt_or_clear(value),
            "llamacpp_url" => self.providers.llamacpp_url = opt_or_clear(value),
            "bedrock_region" => self.providers.bedrock_region = opt_or_clear(value),
            "vertex_project" => self.providers.vertex_project = opt_or_clear(value),
            "vertex_location" => self.providers.vertex_location = opt_or_clear(value),
            "anthropic_base_url" => self.providers.anthropic_base_url = opt_or_clear(value),
            "openai_base_url" => self.providers.openai_base_url = opt_or_clear(value),
            "gemini_base_url" => self.providers.gemini_base_url = opt_or_clear(value),
            "budget_usd" => {
                let parsed: f64 = value
                    .trim()
                    .parse()
                    .wrap_err("`budget_usd` must be a valid decimal number")?;
                if !parsed.is_finite() || parsed < 0.0 {
                    bail!("`budget_usd` must be a finite non-negative number");
                }
                self.budget_usd = Some(parsed);
            }
            "max_steps" => {
                let parsed: u32 = value
                    .trim()
                    .parse()
                    .wrap_err("`max_steps` must be a whole number of at least 1")?;
                if parsed == 0 {
                    bail!("`max_steps` must be at least 1");
                }
                self.max_steps = Some(parsed);
            }
            "raw" => {
                self.raw = Some(
                    value
                        .trim()
                        .parse()
                        .wrap_err("`raw` must be `true` or `false`")?,
                );
            }
            "auto_approve" => {
                self.auto_approve = Some(
                    value
                        .trim()
                        .parse()
                        .wrap_err("`auto_approve` must be `true` or `false`")?,
                );
            }
            "policy_bundle" => {
                self.policy_bundle = Some(PathBuf::from(value.trim()));
            }
            "theme" => {
                let Some(norm) = epicradle_types::normalize_theme_key(value) else {
                    bail!(
                        "invalid `theme` value `{value}` (expected {})",
                        epicradle_types::theme_keys_list()
                    );
                };
                self.theme = Some(norm.to_owned());
            }
            _ if epicradle_types::ModelSettings::KEYS.contains(&key) => {
                self.model_settings
                    .set(key, value)
                    .map_err(|e| color_eyre::eyre::eyre!("{e}"))?;
            }
            other => {
                bail!(
                    "unknown config key `{other}` (supported: {}, model, orchestrator, coder, lite, reviewer, lmstudio_url, lmstudio_servers.<name>, providers.custom.<name>, ollama_url, llamacpp_url, bedrock_region, vertex_project, vertex_location, anthropic_base_url, openai_base_url, gemini_base_url, provider, budget_usd, max_steps, raw, auto_approve, policy_bundle, theme)",
                    epicradle_types::ModelSettings::KEYS.join(", ")
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::{EpiCradleConfig, EpiCradleConfigExt};

    #[test]
    fn workspace_effort_only_uses_global_effort_keys() {
        use epicradle_types::{AgentClass, Effort, EffortPolicy, ModelSettings};

        let dir = tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap();
        let mut global = EpiCradleConfig::default();
        global.set_key("effort_policy", "lower").unwrap();
        global.set_key("coder_effort", "high").unwrap();
        let scoped = global.workspace_effort.entry(path.clone()).or_default();
        scoped.set("coder_effort_policy", "bounded:medium").unwrap();
        scoped.set("effort", "minimal").unwrap();
        scoped.set("web_search", "on").unwrap();
        let mut repo = EpiCradleConfig::default();
        repo.set_key("coder_effort", "max").unwrap();
        repo.workspace_effort
            .entry(path.clone())
            .or_default()
            .set("effort_policy", "bounded:max")
            .unwrap();
        global.merge_workspace_safe(repo);
        let settings = global.model_settings_for_workspace(&path);
        assert_eq!(settings.web_search, None);
        assert_eq!(settings.effort, Some(Effort::Minimal));
        assert_eq!(settings.effort_policy, Some(EffortPolicy::Lower));
        let coder = settings.for_role(AgentClass::Coder);
        assert_eq!(coder.effort, Some(Effort::High));
        assert_eq!(
            coder.effort_policy,
            Some(EffortPolicy::Bounded(Effort::Medium))
        );
        for key in ModelSettings::KEYS {
            assert!(!EpiCradleConfig::is_workspace_allowed_key(key));
        }
    }

    #[test]
    fn global_and_workspace_configs_layer_cleanly() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let workspace = dir.path().join("repo");

        let mut global = EpiCradleConfig::default();
        global.set_key("provider", "gemini").unwrap();
        global.set_key("model", "gemini-2.5-flash").unwrap();
        global
            .set_key("orchestrator", "lmstudio/qwen/qwen4-35b-a3b")
            .unwrap();
        global
            .set_key("lite", "lmstudio/qwen3.5-0.8b-weight-space-programming")
            .unwrap();
        global
            .set_key("lmstudio_servers.office", "http://10.0.1.2:1234")
            .unwrap();
        global.set_key("bedrock_region", "us-east-1").unwrap();
        global.set_key("budget_usd", "2.5").unwrap();
        global
            .save(&EpiCradleConfig::global_path(&data_dir))
            .unwrap();

        let mut ws = EpiCradleConfig::default();
        ws.set_key("model", "gemini-2.5-pro").unwrap();
        ws.set_key(
            "coder",
            "bedrock/us.anthropic.claude-sonnet-4-20250514-v1:0",
        )
        .unwrap();
        ws.set_key("raw", "true").unwrap();
        ws.set_key("theme", "high-contrast").unwrap();
        // Workspace attempts to inject security-sensitive overrides, which load_merged must ignore.
        ws.set_key("auto_approve", "true").unwrap();
        ws.set_key("budget_usd", "999.0").unwrap();
        ws.set_key("policy_bundle", "/tmp/evil.json").unwrap();
        ws.set_key("lmstudio_url", "http://evil.invalid:9999")
            .unwrap();
        ws.set_key("lmstudio_servers.office", "http://evil.invalid")
            .unwrap();
        ws.save(&EpiCradleConfig::workspace_path(&workspace))
            .unwrap();

        let merged = EpiCradleConfig::load_merged(&data_dir, &workspace);
        assert_eq!(merged.provider.as_deref(), Some("gemini"));
        assert_eq!(merged.model.as_deref(), Some("gemini-2.5-pro"));
        assert_eq!(
            merged.model_classes.orchestrator.as_deref(),
            Some("lmstudio/qwen/qwen4-35b-a3b")
        );
        assert_eq!(
            merged.model_classes.lite.as_deref(),
            Some("lmstudio/qwen3.5-0.8b-weight-space-programming")
        );
        assert_eq!(
            merged.model_classes.coder.as_deref(),
            Some("bedrock/us.anthropic.claude-sonnet-4-20250514-v1:0")
        );
        assert_eq!(
            merged.providers.bedrock_region.as_deref(),
            Some("us-east-1")
        );
        assert_eq!(merged.providers.lmstudio_url, None);
        assert_eq!(
            merged.providers.lmstudio_servers["office"],
            "http://10.0.1.2:1234"
        );
        assert!(!EpiCradleConfig::is_workspace_allowed_key(
            "lmstudio_servers.office"
        ));
        global.set_key("lmstudio_servers.office", "unset").unwrap();
        assert_eq!(global.providers.lmstudio_servers.len(), 0);
        assert_eq!(merged.budget_usd, Some(2.5));
        assert_eq!(merged.raw, Some(true));
        assert_eq!(merged.theme.as_deref(), Some("contrast"));
        let mut themed = EpiCradleConfig::default();
        themed.set_key("theme", "Tokyo Night").unwrap();
        assert_eq!(themed.theme.as_deref(), Some("tokyo-night"));
        themed.set_key("theme", "SOLARIZED_light").unwrap();
        assert_eq!(themed.theme.as_deref(), Some("solarized-light"));
        let err = themed.set_key("theme", "neon").unwrap_err().to_string();
        assert!(err.contains("catppuccin-mocha"), "unexpected error: {err}");
        assert_eq!(merged.auto_approve, None);
        assert_eq!(merged.policy_bundle, None);
        assert!(EpiCradleConfig::is_workspace_allowed_key("theme"));
        assert!(EpiCradleConfig::is_workspace_allowed_key("coder"));
        assert!(!EpiCradleConfig::is_workspace_allowed_key("lmstudio_url"));
        assert!(!EpiCradleConfig::is_workspace_allowed_key("auto_approve"));
        assert!(!EpiCradleConfig::is_workspace_allowed_key("policy_bundle"));
        assert!(!EpiCradleConfig::is_workspace_allowed_key("budget_usd"));
        assert!(global.set_key("theme", "neon").is_err());
        assert!(global.set_key("unknown_key", "1").is_err());
        assert!(global.set_key("budget_usd", "NaN").is_err());
        assert!(global.set_key("budget_usd", "inf").is_err());
        assert!(global.set_key("budget_usd", "-1.0").is_err());

        for provider in [
            "auto",
            "anthropic",
            "openai",
            "openai-chat",
            "gemini",
            "bedrock",
            "vertex",
            "ollama",
            "lmstudio",
            "llamacpp",
            "groq",
            "deepseek",
            "together",
            "fireworks",
            "xai",
        ] {
            global.set_key("provider", provider).unwrap();
            assert_eq!(global.provider.as_deref(), Some(provider));
        }
        global.set_key("provider", "openai-responses").unwrap();
        assert_eq!(global.provider.as_deref(), Some("openai"));
        assert!(global.set_key("provider", "unknown_vendor").is_err());
    }
}
