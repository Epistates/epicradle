//! Parsing and resolving workspace Agent Skills.

use epicradle_types::ProvenanceRecord;
use serde::{Deserialize, Serialize};

use crate::surface::is_valid_slug;

/// Workspace discovery roots in descending precedence.
pub const SKILL_ROOTS: [&str; 4] = [
    ".epicradle/skills",
    ".agents/skills",
    ".claude/skills",
    ".codex/skills",
];

/// Most trigger keywords kept per skill.
pub const MAX_TRIGGERS: usize = 32;
/// Longest trigger keyword kept, in characters.
pub const MAX_TRIGGER_CHARS: usize = 64;

/// Resolve the winning source, keeping references relative to the original skill.
pub fn skill_source(provenance: &[ProvenanceRecord], target: &str) -> String {
    provenance
        .iter()
        .rev()
        .find(|p| p.target_path == target)
        .map_or_else(|| format!(".epicradle/{target}"), |p| p.source_path.clone())
}

/// Returns `true` when YAML text defines an anchor (`&name`) or uses an alias (`*name`) at
/// the start of a node: after line indentation, `:`, `-`, `[`, `{` or `,` plus spaces.
fn has_yaml_anchor(yaml: &str) -> bool {
    yaml.lines().any(|line| {
        line.char_indices().any(|(i, c)| {
            if c != '&' && c != '*' {
                return false;
            }
            let names_something = line[i + 1..]
                .chars()
                .next()
                .is_some_and(|n| !n.is_whitespace() && n != '*' && n != '&');
            let before = &line[..i];
            let trimmed = before.trim_end();
            let separated = before.is_empty()
                || before.ends_with(char::is_whitespace)
                || before.ends_with(['[', '{', ',']);
            let at_node_start =
                trimmed.is_empty() || trimmed.ends_with([':', '-', '[', '{', ',', '?']);
            names_something && separated && at_node_start
        })
    })
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Triggers {
    Csv(String),
    List(Vec<String>),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ToolList {
    Spaced(String),
    List(Vec<String>),
}

#[derive(Deserialize)]
struct Header {
    #[serde(default)]
    name: Option<String>,
    description: String,
    compatibility: Option<String>,
    #[serde(default)]
    triggers: Option<Triggers>,
    #[serde(default, rename = "disable-model-invocation")]
    explicit_only: bool,
    #[serde(default)]
    license: Option<String>,
    #[serde(default)]
    metadata: Option<serde_json::Map<String, serde_json::Value>>,
    #[serde(default, rename = "allowed-tools")]
    allowed_tools: Option<ToolList>,
}

/// Normalized routing data and Markdown instructions from one SKILL.md.
#[derive(Debug, Serialize)]
pub struct Skill<'a> {
    pub name: &'a str,
    pub description: String,
    pub compatibility: Option<String>,
    pub triggers: Vec<String>,
    pub explicit_only: bool,
    /// License text or name from the frontmatter.
    pub license: Option<String>,
    /// `metadata.version` from the frontmatter.
    pub version: Option<String>,
    /// Tools the skill author lists. This grants nothing: approvals and policy still decide.
    pub allowed_tools: Vec<String>,
    pub instructions: &'a str,
    pub declared_name: bool,
}

impl<'a> Skill<'a> {
    /// Parse bounded YAML frontmatter. Legacy epiCradle skills can omit their name.
    pub fn parse(name: &'a str, document: &'a str) -> Result<Self, String> {
        if !is_valid_slug(name) || name.len() > 64 {
            return Err(format!("invalid skill directory name `{name}`"));
        }
        let document = document.trim_start_matches('\u{feff}');
        let (_, rest) = document
            .split_once('\n')
            .filter(|(first, _)| first.trim_end() == "---")
            .ok_or("expected opening YAML frontmatter delimiter `---`")?;
        let mut end = 0;
        let mut lines = rest.split_inclusive('\n');
        let instructions = loop {
            let line = lines
                .next()
                .ok_or("missing closing YAML frontmatter delimiter `---`")?;
            if line.trim_end() == "---" {
                break &rest[end + line.len()..];
            }
            end += line.len();
            if end > 64 * 1024 {
                return Err("skill YAML frontmatter exceeds 64 KiB".into());
            }
        };
        if has_yaml_anchor(&rest[..end]) {
            // Anchors and aliases let a few kilobytes expand to gigabytes, and SKILL.md comes
            // from untrusted repositories. Skill frontmatter never needs them.
            return Err(
                "skill YAML frontmatter must not use anchors or aliases (`&name`, `*name`)".into(),
            );
        }
        let header: Header = yaml_serde::from_str(&rest[..end])
            .map_err(|e| format!("invalid skill YAML frontmatter: {e}"))?;
        if let Some(declared) = &header.name
            && declared != name
        {
            return Err(format!(
                "frontmatter `name: {declared}` must match directory `{name}`"
            ));
        }
        let description = header
            .description
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if description.is_empty() || description.chars().count() > 1024 {
            return Err("skill `description` must contain 1–1024 characters".into());
        }
        if let Some(value) = &header.compatibility
            && (value.trim().is_empty() || value.chars().count() > 500)
        {
            return Err("skill `compatibility` must contain 1–500 characters".into());
        }
        if instructions.trim().is_empty() {
            return Err("skill requires Markdown instructions after frontmatter".into());
        }
        let triggers = match header.triggers {
            None => vec![],
            Some(Triggers::Csv(s)) => s.split(',').map(str::to_owned).collect(),
            Some(Triggers::List(items)) => items,
        };
        let version = header
            .metadata
            .as_ref()
            .and_then(|m| m.get("version"))
            .map(|v| match v {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            });
        let allowed_tools = match header.allowed_tools {
            None => vec![],
            Some(ToolList::Spaced(s)) => s.split_whitespace().map(str::to_owned).collect(),
            Some(ToolList::List(items)) => items,
        };
        Ok(Self {
            name,
            description,
            license: header.license,
            version,
            allowed_tools,
            compatibility: header.compatibility,
            triggers: triggers
                .iter()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty() && s.chars().count() <= MAX_TRIGGER_CHARS)
                .take(MAX_TRIGGERS)
                .collect(),
            explicit_only: header.explicit_only,
            instructions,
            declared_name: header.name.is_some(),
        })
    }
}
