//! Per-session settings for how a model is called: how hard it thinks, how fast and where it
//! runs, how long its answers are, and which provider-run tools it may use.
//!
//! A setting left unset keeps the model's own default. Providers that do not know a setting
//! ignore it and say so in the call's warnings.

use crate::AgentClass;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

macro_rules! word_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident => $word:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum $name {
            $($(#[$vmeta])* #[serde(rename = $word)] $variant),+
        }

        impl $name {
            /// Every value, in the order to show them.
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            /// The word that names this value on the command line and in the settings file.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $word),+ }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl FromStr for $name {
            type Err = String;
            fn from_str(s: &str) -> Result<Self, String> {
                let word = s.trim().to_ascii_lowercase();
                Self::ALL
                    .iter()
                    .copied()
                    .find(|v| v.as_str() == word)
                    .ok_or_else(|| {
                        format!(
                            "`{}` is not one of: {}",
                            s.trim(),
                            Self::ALL.iter().map(|v| v.as_str()).collect::<Vec<_>>().join(", ")
                        )
                    })
            }
        }
    };
}

word_enum! {
    /// How hard the model thinks before it answers. Higher costs more and takes longer.
    Effort {
        /// No thinking, on models that allow turning it off.
        None => "none",
        /// The least thinking short of none.
        Minimal => "minimal",
        /// Quick answers for simple work.
        Low => "low",
        /// A balance of speed and care.
        Medium => "medium",
        /// Careful work; the usual best choice for code.
        High => "high",
        /// Extra care for hard problems, on models that offer it.
        XHigh => "xhigh",
        /// The most the model offers.
        Max => "max",
    }
}

/// Operator permission for automatic effort adjustments.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum EffortPolicy {
    /// Never change the configured effort automatically.
    #[default]
    Manual,
    /// Only use effort at or below the configured baseline.
    Lower,
    /// Allow automatic changes up to and including this level.
    Bounded(Effort),
}

impl fmt::Display for EffortPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Manual => f.write_str("manual"),
            Self::Lower => f.write_str("lower"),
            Self::Bounded(cap) => write!(f, "bounded:{cap}"),
        }
    }
}

impl FromStr for EffortPolicy {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "manual" => Ok(Self::Manual),
            "lower" => Ok(Self::Lower),
            word => word
                .strip_prefix("bounded:")
                .ok_or_else(|| "expected manual, lower or bounded:<effort>".to_owned())?
                .parse()
                .map(Self::Bounded),
        }
    }
}

impl TryFrom<String> for EffortPolicy {
    type Error = String;

    fn try_from(value: String) -> Result<Self, String> {
        value.parse()
    }
}

impl From<EffortPolicy> for String {
    fn from(policy: EffortPolicy) -> Self {
        policy.to_string()
    }
}

word_enum! {
    /// Whether the provider runs the model in its faster, dearer mode.
    Speed {
        /// The normal speed.
        Standard => "standard",
        /// Faster output at a higher price, on models that offer it.
        Fast => "fast",
    }
}

word_enum! {
    /// Which capacity tier serves the call (Anthropic `service_tier`).
    ServiceTier {
        /// Priority capacity when the account has it, else standard.
        Auto => "auto",
        /// Never use priority capacity.
        Standard => "standard_only",
    }
}

word_enum! {
    /// How long the answers are.
    Verbosity {
        /// Short and to the point.
        Low => "low",
        /// The model's usual length.
        Medium => "medium",
        /// Long and thorough.
        High => "high",
    }
}

/// How a model is called. Every field is optional: unset keeps the model's default.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSettings {
    /// How hard the model thinks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// Automatic adjustment permission. Absent in all layers means manual.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_policy: Option<EffortPolicy>,
    /// Orchestrator effort default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator_effort: Option<Effort>,
    /// Coder effort default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coder_effort: Option<Effort>,
    /// Lite effort default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lite_effort: Option<Effort>,
    /// Reviewer effort default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer_effort: Option<Effort>,
    /// Orchestrator policy override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator_effort_policy: Option<EffortPolicy>,
    /// Coder policy override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coder_effort_policy: Option<EffortPolicy>,
    /// Lite policy override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lite_effort_policy: Option<EffortPolicy>,
    /// Reviewer policy override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer_effort_policy: Option<EffortPolicy>,
    /// Faster, dearer output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<Speed>,
    /// Capacity tier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<ServiceTier>,
    /// Where the provider may run the call (Anthropic `inference_geo`, for example `us` or
    /// `global`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inference_geo: Option<String>,
    /// How long the answers are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verbosity: Option<Verbosity>,
    /// Let the provider search the web for the model. Costs per search, and the queries go to
    /// the provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_search: Option<bool>,
    /// Opt into paid X post and profile search on a pinned xAI route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x_search: Option<bool>,
    /// Let the provider fetch a web page for the model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_fetch: Option<bool>,
    /// Let the provider run code for the model in its own sandbox.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_execution: Option<bool>,
    /// `OpenAI` vector stores or xAI collections. An explicit empty list disables inherited search.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_search: Option<Vec<String>>,
    /// When the model refuses, let the provider try another: `default` for its recommended
    /// fallback, or a model id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal_fallback: Option<String>,
}

/// Reads an on/off word.
fn flag(key: &str, value: &str) -> Result<bool, String> {
    match value.to_ascii_lowercase().as_str() {
        "on" | "true" | "yes" | "1" => Ok(true),
        "off" | "false" | "no" | "0" => Ok(false),
        _ => Err(format!("`{key}` takes on or off, not `{value}`")),
    }
}

impl ModelSettings {
    /// Return only this role's explicit effort and policy, without generic fallbacks.
    #[must_use]
    pub fn role_defaults(&self, role: AgentClass) -> (Option<Effort>, Option<EffortPolicy>) {
        match role {
            AgentClass::Orchestrator => (self.orchestrator_effort, self.orchestrator_effort_policy),
            AgentClass::Coder => (self.coder_effort, self.coder_effort_policy),
            AgentClass::Lite => (self.lite_effort, self.lite_effort_policy),
            AgentClass::Reviewer => (self.reviewer_effort, self.reviewer_effort_policy),
        }
    }

    /// Resolve role defaults before overlaying explicit launch and session settings.
    #[must_use]
    pub fn for_role(mut self, role: AgentClass) -> Self {
        let (effort, policy) = self.role_defaults(role);
        self.effort = effort.or(self.effort);
        self.effort_policy = policy.or(self.effort_policy);
        self
    }

    /// Apply defaults only to the selected route, after session and launch overrides.
    #[must_use]
    pub fn with_model_defaults(mut self, spec: &str) -> Self {
        if matches!(spec, "openai/gpt-6.3-astra" | "openai-chat/gpt-6.3-astra") {
            self.effort.get_or_insert(Effort::Medium);
        }
        self
    }

    /// Whether no setting is set.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    /// Apply only operator-scoped effort settings, never provider options or tools.
    pub(crate) fn overlay_effort(&mut self, other: &Self) {
        self.effort = other.effort.or(self.effort);
        self.effort_policy = other.effort_policy.or(self.effort_policy);
        self.orchestrator_effort = other.orchestrator_effort.or(self.orchestrator_effort);
        self.coder_effort = other.coder_effort.or(self.coder_effort);
        self.lite_effort = other.lite_effort.or(self.lite_effort);
        self.reviewer_effort = other.reviewer_effort.or(self.reviewer_effort);
        self.orchestrator_effort_policy = other
            .orchestrator_effort_policy
            .or(self.orchestrator_effort_policy);
        self.coder_effort_policy = other.coder_effort_policy.or(self.coder_effort_policy);
        self.lite_effort_policy = other.lite_effort_policy.or(self.lite_effort_policy);
        self.reviewer_effort_policy = other.reviewer_effort_policy.or(self.reviewer_effort_policy);
    }

    /// `self` with every setting `other` sets taking the place of this one's.
    #[must_use]
    pub fn overlaid_with(&self, other: &Self) -> Self {
        let mut merged = Self {
            speed: other.speed.or(self.speed),
            service_tier: other.service_tier.or(self.service_tier),
            inference_geo: other
                .inference_geo
                .clone()
                .or_else(|| self.inference_geo.clone()),
            verbosity: other.verbosity.or(self.verbosity),
            web_search: other.web_search.or(self.web_search),
            x_search: other.x_search.or(self.x_search),
            web_fetch: other.web_fetch.or(self.web_fetch),
            code_execution: other.code_execution.or(self.code_execution),
            file_search: other
                .file_search
                .clone()
                .or_else(|| self.file_search.clone()),
            refusal_fallback: other
                .refusal_fallback
                .clone()
                .or_else(|| self.refusal_fallback.clone()),
            ..Self::default()
        };
        merged.overlay_effort(self);
        merged.overlay_effort(other);
        merged
    }

    /// The names of the settings, as used by `epicradle config set` and `/set`.
    pub const KEYS: &'static [&'static str] = &[
        "effort",
        "speed",
        "service_tier",
        "inference_geo",
        "verbosity",
        "web_search",
        "x_search",
        "web_fetch",
        "code_execution",
        "file_search",
        "refusal_fallback",
        "effort_policy",
        "orchestrator_effort",
        "coder_effort",
        "lite_effort",
        "reviewer_effort",
        "orchestrator_effort_policy",
        "coder_effort_policy",
        "lite_effort_policy",
        "reviewer_effort_policy",
    ];

    /// Whether this setting can be scoped by workspace in the operator's global file.
    #[must_use]
    pub fn is_effort_key(key: &str) -> bool {
        Self::KEYS.contains(&key) && (key.ends_with("effort") || key.ends_with("effort_policy"))
    }

    /// Sets one setting from its word. `unset`, `default` and an empty value clear it. The
    /// refusal fallback is cleared by `unset`, `off`, `none` or an empty value, since `default`
    /// names its own default.
    pub fn set(&mut self, key: &str, value: &str) -> Result<(), String> {
        fn word<T: FromStr<Err = String>>(value: &str, clear: bool) -> Result<Option<T>, String> {
            (!clear).then(|| value.parse()).transpose()
        }

        let value = value.trim();
        // `default` clears a setting, except for the refusal fallback, where it names the
        // provider's own recommended fallback.
        let clear = value.is_empty()
            || value.eq_ignore_ascii_case("unset")
            || (key == "refusal_fallback"
                && ["off", "none"]
                    .iter()
                    .any(|w| value.eq_ignore_ascii_case(w)))
            || (key != "refusal_fallback" && value.eq_ignore_ascii_case("default"));
        match key {
            "effort" => self.effort = word(value, clear)?,
            "effort_policy" => self.effort_policy = word(value, clear)?,
            "orchestrator_effort" => self.orchestrator_effort = word(value, clear)?,
            "coder_effort" => self.coder_effort = word(value, clear)?,
            "lite_effort" => self.lite_effort = word(value, clear)?,
            "reviewer_effort" => self.reviewer_effort = word(value, clear)?,
            "orchestrator_effort_policy" => self.orchestrator_effort_policy = word(value, clear)?,
            "coder_effort_policy" => self.coder_effort_policy = word(value, clear)?,
            "lite_effort_policy" => self.lite_effort_policy = word(value, clear)?,
            "reviewer_effort_policy" => self.reviewer_effort_policy = word(value, clear)?,
            "speed" => self.speed = word(value, clear)?,
            "service_tier" => self.service_tier = word(value, clear)?,
            "verbosity" => self.verbosity = word(value, clear)?,
            "inference_geo" => {
                self.inference_geo = (!clear).then(|| value.to_ascii_lowercase());
            }
            "refusal_fallback" => self.refusal_fallback = (!clear).then(|| value.to_owned()),
            "x_search" => self.x_search = if clear { None } else { Some(flag(key, value)?) },
            "web_search" => self.web_search = if clear { None } else { Some(flag(key, value)?) },
            "web_fetch" => self.web_fetch = if clear { None } else { Some(flag(key, value)?) },
            "file_search" => {
                self.file_search = if clear {
                    None
                } else if value.eq_ignore_ascii_case("off") {
                    Some(Vec::new())
                } else {
                    let ids = value
                        .split(',')
                        .map(str::trim)
                        .map(str::to_owned)
                        .collect::<Vec<_>>();
                    if ids.first().is_some_and(|id| id.starts_with("collection_")) {
                        Self::validate_collections(&ids)?;
                    } else {
                        Self::validate_vector_stores(&ids)?;
                    }
                    Some(ids)
                };
            }
            "code_execution" => {
                self.code_execution = if clear { None } else { Some(flag(key, value)?) };
            }
            other => {
                return Err(format!(
                    "`{other}` is not a model setting. The settings are: {}",
                    Self::KEYS.join(", ")
                ));
            }
        }
        Ok(())
    }

    /// Validate settings loaded from JSON as well as interactive input.
    pub fn validate_vector_stores(ids: &[String]) -> Result<(), String> {
        if ids.is_empty()
            || ids.iter().any(|id| {
                !id.starts_with("vs_")
                    || id.len() <= 3
                    || id.len() > 128
                    || !id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            })
        {
            return Err("file_search takes comma-separated vs_ IDs or off".into());
        }
        Ok(())
    }

    /// Validate xAI collection IDs separately so a model switch cannot forward them to `OpenAI`.
    pub fn validate_collections(ids: &[String]) -> Result<(), String> {
        if !(1..=10).contains(&ids.len())
            || ids.iter().any(|id| {
                !id.strip_prefix("collection_").is_some_and(|suffix| {
                    !suffix.is_empty()
                        && suffix
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                })
            })
        {
            return Err("xAI file_search takes one to ten collection_ IDs".into());
        }
        Ok(())
    }

    /// One line naming every setting that is set, for a status bar or a notice.
    #[must_use]
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if let Some(v) = self.effort {
            parts.push(format!("effort {v}"));
        }
        if let Some(v) = self.effort_policy {
            parts.push(format!("effort_policy {v}"));
        }
        for role in [
            AgentClass::Orchestrator,
            AgentClass::Coder,
            AgentClass::Lite,
            AgentClass::Reviewer,
        ] {
            let (effort, policy) = self.role_defaults(role);
            let name = role.as_str();
            if let Some(v) = effort {
                parts.push(format!("{name}_effort {v}"));
            }
            if let Some(v) = policy {
                parts.push(format!("{name}_effort_policy {v}"));
            }
        }
        if let Some(v) = self.speed {
            parts.push(format!("speed {v}"));
        }
        if let Some(v) = self.service_tier {
            parts.push(format!("tier {v}"));
        }
        if let Some(v) = &self.inference_geo {
            parts.push(format!("geo {v}"));
        }
        if let Some(v) = self.verbosity {
            parts.push(format!("verbosity {v}"));
        }
        for (name, on) in [
            ("web search", self.web_search),
            ("X search", self.x_search),
            ("web fetch", self.web_fetch),
            ("code execution", self.code_execution),
        ] {
            if on == Some(true) {
                parts.push(name.to_owned());
            }
        }
        if let Some(ids) = &self.file_search {
            parts.push(format!("file search {} stores", ids.len()));
        }
        if let Some(v) = &self.refusal_fallback {
            parts.push(format!("refusal fallback {v}"));
        }
        if parts.is_empty() {
            "model defaults".into()
        } else {
            parts.join(", ")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policies_are_validated_strings_and_missing_means_manual() {
        let legacy: ModelSettings = serde_json::from_str(r#"{"effort":"low"}"#).unwrap();
        assert_eq!(
            legacy.effort_policy.unwrap_or_default(),
            EffortPolicy::Manual
        );
        assert_eq!(
            serde_json::to_string(&legacy).unwrap(),
            r#"{"effort":"low"}"#
        );
        for word in [
            "manual",
            "lower",
            "bounded:none",
            "bounded:high",
            "bounded:max",
        ] {
            let policy = word.parse::<EffortPolicy>().unwrap();
            let json = serde_json::to_value(policy).unwrap();
            assert_eq!(json, word);
            assert_eq!(
                serde_json::from_value::<EffortPolicy>(json).unwrap(),
                policy
            );
        }
        for invalid in [
            "auto",
            "bounded",
            "bounded:",
            "bounded:high:low",
            "bounded:huge",
        ] {
            assert!(
                serde_json::from_value::<ModelSettings>(serde_json::json!({
                    "coder_effort_policy": invalid
                }))
                .is_err()
            );
        }
    }

    #[test]
    fn role_defaults_override_generic_settings_before_explicit_overrides() {
        let mut base = ModelSettings::default();
        base.set("speed", "fast").unwrap();
        base.set("effort", "low").unwrap();
        base.set("effort_policy", "lower").unwrap();
        for role in [
            AgentClass::Orchestrator,
            AgentClass::Coder,
            AgentClass::Lite,
            AgentClass::Reviewer,
        ] {
            let key = format!("{}_effort", role.as_str());
            let policy = format!("{key}_policy");
            let mut top = ModelSettings::default();
            top.set(&key, "medium").unwrap();
            top.set(&policy, "bounded:high").unwrap();
            assert!(top.set(&policy, "bounded:unknown").is_err());
            let resolved = base.overlaid_with(&top).for_role(role);
            assert_eq!(resolved.effort, Some(Effort::Medium));
            assert_eq!(
                resolved.effort_policy,
                Some(EffortPolicy::Bounded(Effort::High))
            );
            assert_eq!(resolved.speed, Some(Speed::Fast));
            assert_eq!(resolved.overlaid_with(&base).effort, Some(Effort::Low));
            top.set(&key, "default").unwrap();
            top.set(&policy, "manual").unwrap();
            let resolved = base.overlaid_with(&top).for_role(role);
            assert_eq!(resolved.effort, Some(Effort::Low));
            assert_eq!(resolved.effort_policy, Some(EffortPolicy::Manual));
            top.set(&policy, "unset").unwrap();
            assert!(top.is_empty());
        }
    }

    #[test]
    fn file_search_can_be_disabled_without_losing_inherited_ids() {
        let mut base = ModelSettings::default();
        base.set("file_search", "vs_abc, vs_def").unwrap();
        let mut session = ModelSettings::default();
        session.set("file_search", "off").unwrap();
        assert_eq!(base.overlaid_with(&session).file_search, Some(Vec::new()));
        session.set("file_search", "default").unwrap();
        assert_eq!(
            base.overlaid_with(&session).file_search.unwrap(),
            ["vs_abc", "vs_def"]
        );
        for invalid in ["on", "vs_", "vs_a,", "vs_a/../b"] {
            assert!(session.set("file_search", invalid).is_err());
        }
    }

    #[test]
    fn astra_effort_respects_overrides_and_does_not_affect_other_models() {
        for spec in ["openai/gpt-6.3-astra", "openai-chat/gpt-6.3-astra"] {
            let mut settings = ModelSettings::default();
            assert_eq!(
                settings.clone().with_model_defaults(spec).effort,
                Some(Effort::Medium)
            );
            settings.set("effort", "high").unwrap();
            assert_eq!(
                settings.with_model_defaults(spec).effort,
                Some(Effort::High)
            );
        }
        for spec in ["openai/gpt-5", "lmstudio/gpt-6.3-astra"] {
            assert_eq!(
                ModelSettings::default().with_model_defaults(spec).effort,
                None
            );
        }
    }

    #[test]
    fn words_parse_and_print_the_same() {
        for effort in Effort::ALL {
            assert_eq!(effort.as_str().parse::<Effort>().unwrap(), *effort);
        }
        assert_eq!("XHigh".parse::<Effort>().unwrap(), Effort::XHigh);
        let err = "turbo".parse::<Effort>().unwrap_err();
        assert!(
            err.contains("none, minimal, low, medium, high, xhigh, max"),
            "{err}"
        );
    }

    #[test]
    fn set_changes_one_setting_and_default_clears_it() {
        let mut s = ModelSettings::default();
        assert!(s.is_empty());
        s.set("effort", "high").unwrap();
        s.set("web_search", "on").unwrap();
        s.set("inference_geo", "US").unwrap();
        assert_eq!(s.effort, Some(Effort::High));
        assert_eq!(s.web_search, Some(true));
        assert_eq!(s.inference_geo.as_deref(), Some("us"));
        assert_eq!(s.summary(), "effort high, geo us, web search");
        s.set("effort", "default").unwrap();
        assert_eq!(s.effort, None);
        assert!(s.set("web_search", "maybe").is_err());
        assert!(
            s.set("colour", "red")
                .unwrap_err()
                .contains("effort, speed")
        );
    }

    #[test]
    fn overlay_prefers_the_newer_setting() {
        let base = ModelSettings {
            effort: Some(Effort::Low),
            speed: Some(Speed::Fast),
            ..ModelSettings::default()
        };
        let top = ModelSettings {
            effort: Some(Effort::Max),
            ..ModelSettings::default()
        };
        let both = base.overlaid_with(&top);
        assert_eq!(both.effort, Some(Effort::Max));
        assert_eq!(both.speed, Some(Speed::Fast));
    }
}
