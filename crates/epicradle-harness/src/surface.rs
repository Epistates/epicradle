//! `SurfaceSpec` definitions and path-safety predicates for the `c1..c8` editable surface.

use std::collections::BTreeSet;

use epicradle_types::SurfaceSpec;
use thiserror::Error;

/// Default always-on character budget across `c1..c4` (~6,000 tokens).
pub const DEFAULT_ALWAYS_ON_MAX_CHARS: usize = 24_000;

/// Errors raised during harness loading, path normalization, or strict validation.
#[derive(Debug, Error)]
pub enum HarnessError {
    /// Relative path attempted to escape the harness surface.
    #[error("path escapes the harness surface: {0}")]
    PathEscape(String),
    /// Filesystem error reading workspace harness files.
    #[error("harness I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// Pre-flight validation reported one or more errors.
    #[error("harness validation failed:\n{0}")]
    ValidationFailed(String),
}

/// Returns epiCradle's canonical [`SurfaceSpec`] covering components `c1..c8`.
pub fn epicradle_default_surface() -> SurfaceSpec {
    SurfaceSpec {
        name: "epicradle".into(),
        always_on: vec![
            "systemprompt.md".into(),
            "guardrails.md".into(),
            "memory.md".into(),
            "tool_guidance.md".into(),
        ],
        always_on_max_chars: DEFAULT_ALWAYS_ON_MAX_CHARS,
        autotrigger_file: "guardrails.md".into(),
        skill_dir: "skills".into(),
        subagent_dir: "sub_agents".into(),
        script_dir: "scripts".into(),
        hooks_file: Some("hooks.json".into()),
        hook_events: ["PreToolUse", "PostToolUse", "UserPromptSubmit", "Stop"]
            .into_iter()
            .map(str::to_owned)
            .collect::<BTreeSet<_>>(),
        allow_subagents: true,
        reserved_scripts: BTreeSet::new(),
    }
}

/// Normalizes a relative harness path, rejecting leading `/` and `..` traversal segments.
pub fn normalize_rel(rel: &str) -> Result<String, HarnessError> {
    let cleaned = rel.trim().replace('\\', "/");
    if cleaned.is_empty() {
        return Err(HarnessError::PathEscape(rel.to_owned()));
    }
    if cleaned.starts_with('/') {
        return Err(HarnessError::PathEscape(rel.to_owned()));
    }
    for seg in cleaned.split('/') {
        if seg == ".." {
            return Err(HarnessError::PathEscape(rel.to_owned()));
        }
    }
    let mut trimmed = cleaned.as_str();
    while let Some(rest) = trimmed.strip_prefix("./") {
        trimmed = rest;
    }
    let trimmed = trimmed.trim_matches('/');
    if trimmed.is_empty() {
        return Err(HarnessError::PathEscape(rel.to_owned()));
    }
    Ok(trimmed.to_owned())
}

/// Returns `true` if `name` is a valid lowercase component slug (`[a-z0-9][a-z0-9_-]*`).
pub(crate) fn is_valid_slug(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// Returns `true` if `rel` sits on the editable surface defined by `surface`.
pub fn is_allowed(surface: &SurfaceSpec, rel: &str) -> bool {
    let Ok(rel) = normalize_rel(rel) else {
        return false;
    };
    if surface.always_on.iter().any(|a| a == &rel) {
        return true;
    }
    if surface.hooks_file.as_deref() == Some(rel.as_str()) {
        return true;
    }

    let parts: Vec<&str> = rel.split('/').collect();
    match parts.as_slice() {
        [dir, slug, "SKILL.md"] if *dir == surface.skill_dir && is_valid_slug(slug) => true,
        [dir, slug, "scripts", files @ ..]
            if *dir == surface.skill_dir
                && is_valid_slug(slug)
                && !files.is_empty()
                && files
                    .iter()
                    .all(|file| is_safe_filename(file) && *file != "__pycache__") =>
        {
            true
        }
        [dir, slug, "AGENT.md"] if *dir == surface.subagent_dir && is_valid_slug(slug) => true,
        [dir, file] if *dir == surface.script_dir && is_safe_filename(file) => true,
        _ => false,
    }
}

fn is_safe_filename(file: &str) -> bool {
    !file.is_empty()
        && file != "."
        && file != ".."
        && file
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}
