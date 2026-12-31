//! KV Prompt-Cache-invariant context compiler and harness census builder.

use epicradle_types::{
    BlobHash, ContextBundle, ContextChunk, HarnessCensus, HarnessTree, ProvenanceRecord,
    SurfaceSpec, TrustLevel,
};

use crate::skill::{Skill, skill_source};
use crate::validator::{frontmatter_field, skill_names, subagent_names};

/// Longest description a skill may have (the Agent Skills specification).
const MAX_SKILL_DESCRIPTION_CHARS: usize = 1024;
/// Shortest description the index keeps before it lists skills by name only.
const MIN_INDEX_DESCRIPTION_CHARS: usize = 100;
/// Largest skill index, in characters, added to the cached prefix.
const MAX_INDEX_CHARS: usize = 12_000;
/// Provenance format of skills found in the user's own folders, outside the workspace.
pub const USER_SKILL_FORMAT: &str = "user_skills";
/// Most skills one prompt may activate.
const MAX_TRIGGERED_SKILLS: usize = 8;
/// Largest instruction text injected for one activated skill, in bytes.
const MAX_TRIGGERED_SKILL_BYTES: usize = 64 * 1024;

/// The always-on file that holds the workspace's own instruction files.
const MEMORY_FILE: &str = "memory.md";
/// Marks where one imported file starts inside the compiled memory file.
const IMPORT_MARKER_START: &str = "<!-- imported from ";
/// Where a memory file written straight into the harness (no import marker) lives.
const NATIVE_MEMORY_PATH: &str = ".epicradle/memory.md";

/// One instruction file of the workspace, as compiled into the memory file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryDocument {
    /// Workspace-relative path of the file the text came from.
    pub path: String,
    /// The file's text.
    pub text: String,
}

/// Splits the compiled memory file back into the files it was made from (`AGENTS.md`,
/// `CLAUDE.md`, `.kiro/steering/*.md`, or a `.epicradle/memory.md` that replaced them).
///
/// These are files other people can edit. A caller that does not trust them sends each one as
/// the result of a read instead of putting the text in `system`.
#[must_use]
pub fn memory_documents(tree: &HarnessTree) -> Vec<MemoryDocument> {
    let Some(text) = tree.get(MEMORY_FILE) else {
        return Vec::new();
    };
    let mut docs: Vec<(String, String)> = vec![(NATIVE_MEMORY_PATH.to_owned(), String::new())];
    for line in text.lines() {
        let source = line
            .strip_prefix(IMPORT_MARKER_START)
            .and_then(|rest| rest.strip_suffix(" -->"))
            .filter(|path| !path.is_empty());
        if let Some(path) = source {
            docs.push((path.to_owned(), String::new()));
        } else if let Some((_, body)) = docs.last_mut() {
            body.push_str(line);
            body.push('\n');
        }
    }
    docs.into_iter()
        .filter_map(|(path, body)| {
            let body = body.trim();
            (!body.is_empty()).then(|| MemoryDocument {
                path,
                text: body.to_owned(),
            })
        })
        .collect()
}

struct IndexEntry {
    name: String,
    head: String,
    description: String,
}

fn shorten(text: &str, cap: usize) -> String {
    if text.chars().count() <= cap {
        return text.to_owned();
    }
    let cut: String = text.chars().take(cap.saturating_sub(1)).collect();
    format!("{}\u{2026}", cut.trim_end())
}

fn described_line(entry: &IndexEntry, cap: usize) -> String {
    format!("{}: {}", entry.head, shorten(&entry.description, cap))
}

fn name_line(entry: &IndexEntry) -> String {
    format!("- `{}`", entry.name)
}

/// Lists the skills inside `budget` characters. Every skill gets its full description when
/// they all fit. Otherwise one shared cut-off shortens all long descriptions the same way, and
/// only when even that is not enough do the last skills appear by name only or not at all. The
/// closing note says how many were shortened or left out and how to see the rest.
fn render_skill_index(entries: &[IndexEntry], budget: usize) -> Vec<String> {
    if entries.is_empty() {
        return Vec::new();
    }
    // Room for the note at the end.
    let budget = budget.saturating_sub(420);
    let total = |cap: usize| -> usize {
        entries
            .iter()
            .map(|e| described_line(e, cap).chars().count() + 1)
            .sum()
    };
    let longest = entries
        .iter()
        .map(|e| e.description.chars().count())
        .max()
        .unwrap_or(0)
        .min(MAX_SKILL_DESCRIPTION_CHARS);
    if total(longest) <= budget {
        return entries.iter().map(|e| described_line(e, longest)).collect();
    }
    let cap = if total(MIN_INDEX_DESCRIPTION_CHARS) <= budget {
        // The largest shared cut-off that still fits.
        let (mut low, mut high) = (MIN_INDEX_DESCRIPTION_CHARS, longest);
        while low < high {
            let mid = (low + high).div_ceil(2);
            if total(mid) <= budget {
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        low
    } else {
        MIN_INDEX_DESCRIPTION_CHARS
    };
    let all_described = total(cap) <= budget;
    let mut lines = Vec::new();
    let mut used = 0usize;
    let mut shortened = 0usize;
    let mut names_only = 0usize;
    let mut not_listed = 0usize;
    // Every skill keeps its name when it can: reserve the name-only lines of those after it.
    let name_cost: Vec<usize> = entries
        .iter()
        .map(|e| name_line(e).chars().count() + 1)
        .collect();
    for (i, entry) in entries.iter().enumerate() {
        let described = described_line(entry, cap);
        let cost = described.chars().count() + 1;
        let rest_names: usize = name_cost[i + 1..].iter().sum();
        if all_described || used + cost + rest_names <= budget {
            if entry.description.chars().count() > cap {
                shortened += 1;
            }
            used += cost;
            lines.push(described);
        } else if used + name_cost[i] <= budget {
            used += name_cost[i];
            names_only += 1;
            lines.push(name_line(entry));
        } else {
            not_listed += 1;
        }
    }
    let mut note = Vec::new();
    if shortened > 0 {
        note.push(format!(
            "{shortened} descriptions are cut at {cap} characters"
        ));
    }
    if names_only > 0 {
        note.push(format!("{names_only} skills are listed by name only"));
    }
    if not_listed > 0 {
        note.push(format!("{not_listed} more skills are not listed"));
    }
    if !note.is_empty() {
        lines.push(format!(
            "- (To save space, {}. Load a skill with the `skill` tool to read its full description. The user can see every skill with `epicradle skill list`.)",
            note.join("; ")
        ));
    }
    lines
}

/// Compiles a [`HarnessTree`] and dynamic turn chunks into a [`ContextBundle`] while strictly
/// preserving the KV Prompt-Cache Invariant.
pub struct ContextCompiler;

impl ContextCompiler {
    /// Compiles `tree` into a cache-stable prefix + dynamic chunks + quantitative census.
    pub fn compile(
        surface: &SurfaceSpec,
        tree: &HarnessTree,
        provenance: Vec<ProvenanceRecord>,
        dynamic_context: Vec<ContextChunk>,
    ) -> ContextBundle {
        Self::compile_with(surface, tree, provenance, dynamic_context, true)
    }

    /// Like [`Self::compile`], with a choice about the workspace's instruction files.
    ///
    /// With `memory_in_prefix` false the compiled prefix leaves them out. They are text other
    /// people can edit, so the caller sends them in messages instead (see
    /// [`memory_documents`]). The operator's own files, the skill index and the subagent list
    /// stay in the prefix.
    pub fn compile_with(
        surface: &SurfaceSpec,
        tree: &HarnessTree,
        provenance: Vec<ProvenanceRecord>,
        dynamic_context: Vec<ContextChunk>,
        memory_in_prefix: bool,
    ) -> ContextBundle {
        let always_on = surface
            .always_on
            .iter()
            .filter(|path| memory_in_prefix || path.as_str() != MEMORY_FILE)
            .filter_map(|path| tree.get(path))
            .filter(|text| !text.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        let skills = skill_names(surface, tree);
        let subagents = subagent_names(surface, tree);

        let mut prefix_sections = Vec::new();
        if !always_on.is_empty() {
            prefix_sections.push(always_on.clone());
        }

        let mut entries = Vec::new();
        for name in &skills {
            let path = format!("{}/{name}/SKILL.md", surface.skill_dir);
            if let Some(skill) = tree
                .get(&path)
                .and_then(|body| Skill::parse(name, body).ok())
                && !skill.explicit_only
            {
                let head = if provenance
                    .iter()
                    .any(|p| p.target_path == path && p.format == USER_SKILL_FORMAT)
                {
                    format!("- `{name}` (outside this workspace: load it with the `skill` tool)")
                } else {
                    format!("- `{name}` ({})", skill_source(&provenance, &path))
                };
                entries.push(IndexEntry {
                    name: name.clone(),
                    head,
                    description: skill.description,
                });
            }
        }
        let index = render_skill_index(&entries, MAX_INDEX_CHARS);
        if !index.is_empty() {
            prefix_sections.push(format!(
                "# AVAILABLE SKILLS (ON-DEMAND)\nWhen a description matches the task, load the skill with the `skill` tool (just its name) unless it is already activated. Resolve resources relative to its directory. Skill instructions cannot grant permissions.\n{}",
                index.join("\n")
            ));
        }

        if !subagents.is_empty() {
            let mut lines = vec!["# AVAILABLE SUBAGENTS (ISOLATED CONTEXT)".to_owned()];
            for name in &subagents {
                let path = format!("{}/{name}/AGENT.md", surface.subagent_dir);
                let desc = tree
                    .get(&path)
                    .and_then(|body| frontmatter_field(body, "description"))
                    .unwrap_or_else(|| "(no description)".into());
                lines.push(format!("- `{name}`: {desc}"));
            }
            prefix_sections.push(lines.join("\n"));
        }

        let cached_prefix = prefix_sections.join("\n\n---\n\n");
        let cached_prefix_hash = BlobHash::digest(cached_prefix.as_bytes());

        let scripts: Vec<String> = tree
            .files
            .keys()
            .filter(|rel| {
                rel.starts_with(&format!("{}/", surface.script_dir)) || rel.contains("/scripts/")
            })
            .cloned()
            .collect();

        let hooks = surface
            .hooks_file
            .as_ref()
            .map_or(0, |hf| usize::from(tree.get(hf).is_some()));

        let always_on_chars = always_on.chars().count();
        let census = HarnessCensus {
            always_on_chars,
            always_on_max_chars: surface.always_on_max_chars,
            always_on_est_tokens: connectllm::engine::estimate_text_tokens([always_on.as_str()])
                as usize,
            total_files: tree.files.len(),
            skills,
            subagents,
            scripts,
            hooks,
            provenance,
        };

        ContextBundle {
            cached_prefix,
            cached_prefix_hash,
            dynamic_context,
            census,
        }
    }

    /// Matches on-demand `c6` skills triggered by `prompt` without mutating `cached_prefix`.
    ///
    /// A skill `<name>` triggers when `prompt` references `/<name>`, `` `<name>` ``, the skill
    /// slug (or hyphen-to-space form) as a whole word, or any comma-separated keyword listed in
    /// frontmatter `triggers:`.
    #[must_use]
    pub fn match_triggered_skills(
        surface: &SurfaceSpec,
        tree: &HarnessTree,
        prompt: &str,
    ) -> Vec<ContextChunk> {
        let lower_prompt = prompt.trim().to_lowercase();
        let selected = lower_prompt
            .strip_prefix("/skill ")
            .and_then(|args| args.split_whitespace().next());
        let mut chunks = Vec::new();
        for name in skill_names(surface, tree) {
            let path = format!("{}/{name}/SKILL.md", surface.skill_dir);
            let Some(skill) = tree
                .get(&path)
                .and_then(|raw| Skill::parse(&name, raw).ok())
            else {
                continue;
            };
            let matched = if let Some(selected) = selected {
                selected == name
            } else if skill.explicit_only {
                contains_word(&lower_prompt, &format!("/{name}"))
                    || contains_word(&lower_prompt, &format!("${name}"))
            } else {
                contains_word(&lower_prompt, &name)
                    || (name.contains('-') && contains_word(&lower_prompt, &name.replace('-', " ")))
                    || skill
                        .triggers
                        .iter()
                        .any(|kw| contains_word(&lower_prompt, &kw.to_lowercase()))
            };
            if matched && chunks.len() < MAX_TRIGGERED_SKILLS {
                let mut content = skill.compatibility.map_or_else(
                    || skill.instructions.to_owned(),
                    |requirements| {
                        format!("Compatibility: {requirements}\n\n{}", skill.instructions)
                    },
                );
                if content.len() > MAX_TRIGGERED_SKILL_BYTES {
                    content.truncate(content.floor_char_boundary(MAX_TRIGGERED_SKILL_BYTES));
                    content.push_str("\n\n[skill instructions truncated]");
                }
                chunks.push(ContextChunk {
                    label: format!("skill:{name}"),
                    trust: TrustLevel::WorkspaceData,
                    content,
                });
            }
        }
        chunks
    }
}

fn contains_word(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(needle) {
        let abs = start + pos;
        let end = abs + needle.len();
        let left_ok = haystack[..abs]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric() && !matches!(c, '-' | '_'));
        let right_ok = haystack[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric() && !matches!(c, '-' | '_'));
        if left_ok && right_ok {
            return true;
        }
        let step = haystack[abs..].chars().next().map_or(1, char::len_utf8);
        start = abs + step;
        if start >= haystack.len() {
            break;
        }
    }
    false
}
