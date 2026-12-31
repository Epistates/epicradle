//! Zero-lock-in exporters converting canonical `c1..c8` [`HarnessTree`]s into `CLAUDE.md`,
//! `AGENTS.md`, or portable JSON bundles.

use std::fmt::Write as _;

use epicradle_types::{HarnessTree, SurfaceSpec};
use serde_json::{Value, json};

use crate::validator::{always_on_text, frontmatter_field, skill_names, subagent_names};

/// Exports a canonical `c1..c8` [`HarnessTree`] to a single-file `CLAUDE.md`.
#[must_use]
pub fn export_claude_md(surface: &SurfaceSpec, tree: &HarnessTree) -> String {
    render_markdown_export("CLAUDE.md", surface, tree)
}

/// Exports a canonical `c1..c8` [`HarnessTree`] to an `OpenAI` Codex / cross-agent `AGENTS.md`.
#[must_use]
pub fn export_agents_md(surface: &SurfaceSpec, tree: &HarnessTree) -> String {
    render_markdown_export("AGENTS.md", surface, tree)
}

/// Exports the complete content-addressed `c1..c8` [`HarnessTree`] as a portable JSON bundle.
#[must_use]
pub fn export_portable_bundle_json(surface: &SurfaceSpec, tree: &HarnessTree) -> Value {
    json!({
        "format": "epicradle-harness-v1",
        "fingerprint": tree.fingerprint().as_str(),
        "always_on_max_chars": surface.always_on_max_chars,
        "always_on": surface.always_on,
        "skill_dir": surface.skill_dir,
        "subagent_dir": surface.subagent_dir,
        "files": tree.files,
    })
}

fn render_markdown_export(target_name: &str, surface: &SurfaceSpec, tree: &HarnessTree) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "<!-- Exported to {target_name} from epiCradle HarnessTree (fingerprint: {}) -->\n",
        tree.fingerprint()
    );

    let always_on = always_on_text(surface, tree);
    if !always_on.is_empty() {
        out.push_str(&always_on);
        out.push('\n');
    }

    let skills = skill_names(surface, tree);
    if !skills.is_empty() {
        out.push_str("\n## On-Demand Skills (`c6`)\n\n");
        for name in skills {
            let path = format!("{}/{name}/SKILL.md", surface.skill_dir);
            let desc = tree
                .get(&path)
                .and_then(|body| crate::skill::Skill::parse(&name, body).ok())
                .map_or_else(|| "(no description)".into(), |s| s.description);
            let _ = writeln!(out, "- `{name}` (`{path}`): {desc}");
        }
    }

    let subagents = subagent_names(surface, tree);
    if !subagents.is_empty() {
        out.push_str("\n## Isolated Subagents (`c5`)\n\n");
        for name in subagents {
            let path = format!("{}/{name}/AGENT.md", surface.subagent_dir);
            let desc = tree
                .get(&path)
                .and_then(|body| frontmatter_field(body, "description"))
                .unwrap_or_else(|| "(no description)".into());
            let _ = writeln!(out, "- `{name}` (`{path}`): {desc}");
        }
    }

    out
}

/// First line of the block an export owns inside a user's `CLAUDE.md` or `AGENTS.md`.
pub const EXPORT_BLOCK_BEGIN: &str =
    "<!-- BEGIN EPICRADLE EXPORT (generated; re-export replaces only this block) -->";
/// Last line of the block an export owns.
pub const EXPORT_BLOCK_END: &str = "<!-- END EPICRADLE EXPORT -->";

/// What [`merge_export_block`] did with the existing file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportMerge {
    /// There was no file: the result holds only the block.
    NewFile,
    /// The file had a block: only that block was replaced.
    ReplacedBlock,
    /// The file had no block: the block was added at the end and the user's text is kept.
    AppendedBlock,
}

/// Puts `exported` between the begin and end lines in `existing`, leaving all other text alone.
#[must_use]
pub fn merge_export_block(existing: Option<&str>, exported: &str) -> (String, ExportMerge) {
    let block = format!(
        "{EXPORT_BLOCK_BEGIN}\n{}\n{EXPORT_BLOCK_END}\n",
        exported.trim_end()
    );
    let Some(existing) = existing else {
        return (block, ExportMerge::NewFile);
    };
    if let Some(start) = existing.find(EXPORT_BLOCK_BEGIN)
        && let Some(len) = existing[start..].find(EXPORT_BLOCK_END)
    {
        let end = start + len + EXPORT_BLOCK_END.len();
        let tail = existing[end..]
            .strip_prefix('\n')
            .unwrap_or_else(|| &existing[end..]);
        return (
            format!("{}{block}{tail}", &existing[..start]),
            ExportMerge::ReplacedBlock,
        );
    }
    let mut out = existing.to_owned();
    if !out.is_empty() {
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push('\n');
    }
    out.push_str(&block);
    (out, ExportMerge::AppendedBlock)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_is_created_replaced_or_appended_without_touching_user_text() {
        let (new, kind) = merge_export_block(None, "one");
        assert_eq!(kind, ExportMerge::NewFile);
        assert!(new.starts_with(EXPORT_BLOCK_BEGIN) && new.contains("\none\n"));

        let user = format!("My rules\n\n{new}\nMore of my text\n");
        let (again, kind) = merge_export_block(Some(&user), "two");
        assert_eq!(kind, ExportMerge::ReplacedBlock);
        assert!(again.starts_with("My rules\n\n"), "{again}");
        assert!(again.ends_with("\nMore of my text\n"), "{again}");
        assert!(
            again.contains("\ntwo\n") && !again.contains("one"),
            "{again}"
        );
        assert_eq!(again.matches(EXPORT_BLOCK_BEGIN).count(), 1);

        let (appended, kind) = merge_export_block(Some("Just mine"), "three");
        assert_eq!(kind, ExportMerge::AppendedBlock);
        assert!(appended.starts_with("Just mine\n\n"), "{appended}");
        assert!(appended.contains("\nthree\n"));
        // Exporting twice is stable.
        let (twice, _) = merge_export_block(Some(&appended), "three");
        assert_eq!(twice, appended);
    }
}
