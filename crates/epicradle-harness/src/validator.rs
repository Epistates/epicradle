//! Deterministic pre-flight validation gate and autotrigger repair for `HarnessTree`.

use std::collections::BTreeSet;

use epicradle_types::{HarnessTree, SurfaceSpec};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::skill::Skill;
use crate::surface::is_allowed;

/// Severity level of a static harness validation diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValidationSeverity {
    /// Fatal invariant violation; the harness must not be executed as-is.
    Error,
    /// Advisory warning (e.g., template brace hygiene).
    Warning,
}

/// Single diagnostic produced by [`validate_tree`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationIssue {
    /// Error or warning severity.
    pub severity: ValidationSeverity,
    /// Relative harness path associated with the issue, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Actionable diagnostic message.
    pub message: String,
}

/// Summary report returned by [`validate_tree`].
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationReport {
    /// Ordered list of issues discovered.
    pub issues: Vec<ValidationIssue>,
}

impl ValidationReport {
    /// Returns `true` when zero [`ValidationSeverity::Error`] issues were found.
    pub fn is_valid(&self) -> bool {
        !self
            .issues
            .iter()
            .any(|i| i.severity == ValidationSeverity::Error)
    }

    /// Formats all error diagnostics as a single actionable string.
    pub fn format_errors(&self) -> String {
        self.issues
            .iter()
            .filter(|i| i.severity == ValidationSeverity::Error)
            .map(|i| match &i.path {
                Some(p) => format!("[{p}] {}", i.message),
                None => i.message.clone(),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Joins all always-on files in deterministic `surface.always_on` order.
pub(crate) fn always_on_text(surface: &SurfaceSpec, tree: &HarnessTree) -> String {
    surface
        .always_on
        .iter()
        .filter_map(|p| tree.get(p))
        .filter(|s| !s.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Extracts sorted skill directory names present in `tree`.
pub fn skill_names(surface: &SurfaceSpec, tree: &HarnessTree) -> Vec<String> {
    let prefix = format!("{}/", surface.skill_dir);
    let mut out = BTreeSet::new();
    for rel in tree.files.keys() {
        if let Some(rest) = rel.strip_prefix(&prefix)
            && let Some((name, file)) = rest.split_once('/')
            && file == "SKILL.md"
        {
            out.insert(name.to_owned());
        }
    }
    out.into_iter().collect()
}

/// Extracts sorted subagent directory names present in `tree`.
pub(crate) fn subagent_names(surface: &SurfaceSpec, tree: &HarnessTree) -> Vec<String> {
    let prefix = format!("{}/", surface.subagent_dir);
    let mut out = BTreeSet::new();
    for rel in tree.files.keys() {
        if let Some(rest) = rel.strip_prefix(&prefix)
            && let Some((name, file)) = rest.split_once('/')
            && file == "AGENT.md"
        {
            out.insert(name.to_owned());
        }
    }
    out.into_iter().collect()
}

/// Extracts a single `key: value` line from YAML frontmatter (first 600 bytes).
pub(crate) fn frontmatter_field(body: &str, key: &str) -> Option<String> {
    let head = &body[..body.floor_char_boundary(600)];
    let mut lines = head.lines();
    let first = lines.next()?.trim();
    if first != "---" {
        return None;
    }
    let needle = format!("{key}:");
    for line in lines {
        let trimmed = line.trim();
        if trimmed == "---" {
            break;
        }
        if let Some(val) = trimmed.strip_prefix(&needle) {
            let v = val.trim().trim_matches('"').trim_matches('\'').trim();
            if !v.is_empty() {
                return Some(v.to_owned());
            }
        }
    }
    None
}

/// Repairs untriggered skills by appending concise trigger lines to `surface.autotrigger_file`
/// when doing so stays within `surface.always_on_max_chars`. Returns repaired skill names.
pub fn autotrigger(surface: &SurfaceSpec, tree: &mut HarnessTree) -> Vec<String> {
    let mut repaired = Vec::new();
    for name in skill_names(surface, tree) {
        let body = always_on_text(surface, tree);
        if body.contains(&name) {
            continue;
        }
        let skill_path = format!("{}/{name}/SKILL.md", surface.skill_dir);
        let Some(skill) = tree
            .get(&skill_path)
            .and_then(|s| Skill::parse(&name, s).ok())
        else {
            continue;
        };
        if skill.explicit_only {
            continue;
        }
        let desc = skill.description.trim_end_matches('.');
        let line = format!("- When {desc}, load the `{name}` skill.");
        let current = tree.get(&surface.autotrigger_file).unwrap_or("");
        if body.chars().count() + line.chars().count() + 2 > surface.always_on_max_chars {
            continue;
        }
        let updated = if current.trim().is_empty() {
            line
        } else {
            format!("{}\n{line}", current.trim_end())
        };
        tree.insert(surface.autotrigger_file.clone(), updated);
        repaired.push(name);
    }
    repaired
}

/// Runs deterministic pre-flight invariants over `tree` against `surface`.
pub fn validate_tree(surface: &SurfaceSpec, tree: &HarnessTree) -> ValidationReport {
    let mut issues = Vec::new();

    for rel in tree.files.keys() {
        if !is_allowed(surface, rel) {
            issues.push(ValidationIssue {
                severity: ValidationSeverity::Error,
                path: Some(rel.clone()),
                message: "path is outside the editable c1..c8 surface or has invalid naming".into(),
            });
        }
    }

    let always_body = always_on_text(surface, tree);
    if always_body.trim().is_empty() {
        issues.push(ValidationIssue {
            severity: ValidationSeverity::Error,
            path: surface.always_on.first().cloned(),
            message: "always-on harness text is empty".into(),
        });
    }
    if always_body.chars().count() > surface.always_on_max_chars {
        issues.push(ValidationIssue {
            severity: ValidationSeverity::Error,
            path: None,
            message: format!(
                "always-on content is {} chars, exceeding the {} char cap; move situational prose to skills/",
                always_body.chars().count(),
                surface.always_on_max_chars
            ),
        });
    }

    if always_body.contains("{{") || always_body.contains("{%") {
        issues.push(ValidationIssue {
            severity: ValidationSeverity::Warning,
            path: None,
            message: "always-on text contains template braces (`{{` or `{%`)".into(),
        });
    }

    // Check skills (`c6`).
    for name in skill_names(surface, tree) {
        let rel = format!("{}/{name}/SKILL.md", surface.skill_dir);
        let content = tree.get(&rel).unwrap_or("");
        let skill = match Skill::parse(&name, content) {
            Ok(skill) => skill,
            Err(message) => {
                issues.push(ValidationIssue {
                    severity: ValidationSeverity::Error,
                    path: Some(rel),
                    message,
                });
                continue;
            }
        };
        // Named Agent Skills are already routable through the compiled index.
        if !skill.declared_name && !skill.explicit_only && !always_body.contains(&name) {
            issues.push(ValidationIssue {
                severity: ValidationSeverity::Error,
                path: Some(rel),
                message: format!(
                    "skill `{name}` is never named in always-on text; add a trigger line in `{}`",
                    surface.autotrigger_file
                ),
            });
        }
    }

    // Check subagents (`c5`).
    let subs = subagent_names(surface, tree);
    if !subs.is_empty() && !surface.allow_subagents {
        issues.push(ValidationIssue {
            severity: ValidationSeverity::Error,
            path: None,
            message: format!("subagents are disabled on this surface: {subs:?}"),
        });
    }
    for name in subs {
        let rel = format!("{}/{name}/AGENT.md", surface.subagent_dir);
        let content = tree.get(&rel).unwrap_or("");
        if frontmatter_field(content, "description").is_none() {
            issues.push(ValidationIssue {
                severity: ValidationSeverity::Error,
                path: Some(rel),
                message: "subagent frontmatter requires `description:`".into(),
            });
        }
    }

    // Check script references (`c7`).
    check_script_refs(surface, tree, &mut issues);

    // Check hooks schema (`c8`).
    if let Some(hooks_rel) = &surface.hooks_file
        && let Some(raw_hooks) = tree.get(hooks_rel)
    {
        check_hooks(surface, hooks_rel, raw_hooks, &mut issues);
    }

    ValidationReport { issues }
}

fn check_script_refs(surface: &SurfaceSpec, tree: &HarnessTree, issues: &mut Vec<ValidationIssue>) {
    let available: BTreeSet<&str> = tree
        .files
        .keys()
        .map(String::as_str)
        .filter(|rel| {
            rel.starts_with(&format!("{}/", surface.script_dir)) || rel.contains("/scripts/")
        })
        .collect();

    for (rel, content) in &tree.files {
        let skill = rel
            .strip_prefix(&format!("{}/", surface.skill_dir))
            .and_then(|s| s.strip_suffix("/SKILL.md"))
            .and_then(|name| Skill::parse(name, content).ok());
        if skill.is_none() && !surface.always_on.contains(rel) {
            continue;
        }
        let text = skill.as_ref().map_or(content.as_str(), |s| s.instructions);
        let standard = skill.as_ref().is_some_and(|s| s.declared_name);
        let mut reported = BTreeSet::new();
        for token in text.split(|c: char| {
            c.is_whitespace() || matches!(c, '`' | '"' | '\'' | '(' | ')' | ',' | ';')
        }) {
            let candidate = token
                .trim_start_matches("./")
                .trim_end_matches(['.', ':', '!', '?', ']']);
            if !(candidate.starts_with("scripts/")
                || (candidate.starts_with(&format!("{}/", surface.skill_dir))
                    && candidate.contains("/scripts/")))
            {
                continue;
            }
            if candidate.ends_with('/') || candidate.contains(['<', '*', '{', '[']) {
                continue;
            }
            let basename = candidate.rsplit('/').next().unwrap_or(candidate);
            if surface.reserved_scripts.contains(basename) {
                continue;
            }
            let local = rel
                .strip_suffix("SKILL.md")
                .filter(|_| candidate.starts_with("scripts/"))
                .map(|dir| format!("{dir}{candidate}"));
            let allow_global = local.is_none() || !standard;
            if !(allow_global && available.contains(candidate)
                || local
                    .as_ref()
                    .is_some_and(|p| available.contains(p.as_str())))
            {
                // SKILL.md prose can include hypothetical helpers. Execution always
                // requires an existing, permitted script from the selected bundle.
                if !reported.insert(candidate) {
                    continue;
                }
                issues.push(ValidationIssue {
                    severity: if standard {
                        ValidationSeverity::Warning
                    } else {
                        ValidationSeverity::Error
                    },
                    path: Some(rel.clone()),
                    message: format!(
                        "references `{candidate}`, which does not exist in the harness"
                    ),
                });
            }
        }
    }
}

fn check_hooks(
    surface: &SurfaceSpec,
    hooks_rel: &str,
    raw: &str,
    issues: &mut Vec<ValidationIssue>,
) {
    let doc: Value = match serde_json::from_str(raw) {
        Ok(v) => v,
        Err(err) => {
            issues.push(ValidationIssue {
                severity: ValidationSeverity::Error,
                path: Some(hooks_rel.to_owned()),
                message: format!("invalid JSON: {err}"),
            });
            return;
        }
    };

    let Some(hooks_obj) = doc.get("hooks").and_then(Value::as_object) else {
        issues.push(ValidationIssue {
            severity: ValidationSeverity::Error,
            path: Some(hooks_rel.to_owned()),
            message: "expected top-level `{\"hooks\": {\"<Event>\": [...]}}` object".into(),
        });
        return;
    };

    for (event, entries) in hooks_obj {
        if !surface.hook_events.contains(event) {
            issues.push(ValidationIssue {
                severity: ValidationSeverity::Error,
                path: Some(hooks_rel.to_owned()),
                message: format!(
                    "unknown hook event `{event}` (expected PascalCase lifecycle event)"
                ),
            });
            continue;
        }
        let Some(arr) = entries.as_array() else {
            issues.push(ValidationIssue {
                severity: ValidationSeverity::Error,
                path: Some(hooks_rel.to_owned()),
                message: format!("hook event `{event}` must map to an array"),
            });
            continue;
        };
        for (idx, entry) in arr.iter().enumerate() {
            let Some(list) = entry.get("hooks").and_then(Value::as_array) else {
                issues.push(ValidationIssue {
                    severity: ValidationSeverity::Error,
                    path: Some(hooks_rel.to_owned()),
                    message: format!("{event}[{idx}] requires a `hooks` array"),
                });
                continue;
            };
            for handler in list {
                let kind = handler.get("type").and_then(Value::as_str).unwrap_or("");
                match kind {
                    "command" => {
                        let cmd = handler
                            .get("command")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim();
                        if cmd.is_empty() {
                            issues.push(ValidationIssue {
                                severity: ValidationSeverity::Error,
                                path: Some(hooks_rel.to_owned()),
                                message: format!("{event}[{idx}] command hook has empty `command`"),
                            });
                        }
                    }
                    other => {
                        issues.push(ValidationIssue {
                            severity: ValidationSeverity::Error,
                            path: Some(hooks_rel.to_owned()),
                            message: format!(
                                "{event}[{idx}] unsupported hook type `{other}`; expected command"
                            ),
                        });
                    }
                }
            }
        }
    }
}
