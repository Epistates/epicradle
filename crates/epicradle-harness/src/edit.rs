//! Operator edits are tied to an existing provenance record. Never accept an arbitrary destination.
use crate::{
    HarnessError, LoadedHarness, load_workspace_harness, validate_tree,
    workspace::{FileBatch, WorkspaceFiles, confined},
};
use epicradle_types::ProvenanceRecord;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceEdit {
    pub source: ProvenanceRecord,
    pub path: String,
    pub original: Option<String>,
    pub text: String,
}

fn invalid(message: &str) -> HarnessError {
    HarnessError::ValidationFailed(message.into())
}

fn read(root: &Path, path: &str) -> Result<String, HarnessError> {
    let file = confined(root, Path::new(path))?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > 2 * 1024 * 1024 {
        return Err(invalid("Expected a workspace text file up to 2 MiB"));
    }
    let (bytes, _) = WorkspaceFiles::open(root)?.read_exact(path, meta.len() as usize)?;
    String::from_utf8(bytes).map_err(|_| invalid("Expected UTF-8 text"))
}

impl SourceEdit {
    /// A new skill can only create a standard workspace SKILL.md.
    pub fn new_skill(name: &str) -> Result<Self, HarnessError> {
        if !crate::surface::is_valid_slug(name) || name.len() > 64 {
            return Err(invalid(
                "Use a short lowercase skill name, e.g. review-code",
            ));
        }
        let target = format!("skills/{name}/SKILL.md");
        let path = format!(".epicradle/{target}");
        let source = ProvenanceRecord {
            source_path: name.into(),
            target_path: target,
            component: epicradle_types::ComponentKind::Skill,
            format: "new_skill".into(),
        };
        Ok(Self {
            source,
            path,
            original: None,
            text: format!(
                "---\nname: {name}\ndescription: Describe when to use this skill.\n---\n"
            ),
        })
    }

    pub fn open(root: &Path, source: &ProvenanceRecord) -> Result<Self, HarnessError> {
        let loaded = load_workspace_harness(root)?;
        if !loaded.provenance.contains(source) {
            return Err(invalid("Source changed. Reload X-Ray before editing."));
        }
        let target = &source.target_path;
        let (path, original, text) = if matches!(
            source.format.as_str(),
            "builtin" | crate::compiler::USER_SKILL_FORMAT
        ) {
            let path = format!(".epicradle/{target}");
            if confined(root, Path::new(&path))?.try_exists()? {
                return Err(invalid(
                    "Already overridden. Edit the .epicradle row instead.",
                ));
            }
            (
                path,
                None,
                loaded.tree.get(target).unwrap_or_default().to_owned(),
            )
        } else {
            let text = read(root, &source.source_path)?;
            (source.source_path.clone(), Some(text.clone()), text)
        };
        Ok(Self {
            source: source.clone(),
            path,
            original,
            text,
        })
    }

    pub fn save(&self, root: &Path) -> Result<LoadedHarness, HarnessError> {
        let current = if self.source.format == "new_skill" {
            Self::new_skill(&self.source.source_path)?
        } else {
            Self::open(root, &self.source)?
        };
        if current.source != self.source
            || current.path != self.path
            || current.original != self.original
        {
            return Err(invalid(
                "Source changed on disk. Copy your draft and reopen the file.",
            ));
        }
        if self.text.len() > 2 * 1024 * 1024 || self.text.contains('\0') {
            return Err(invalid("Expected text up to 2 MiB"));
        }
        let growth = self
            .text
            .len()
            .saturating_sub(self.original.as_ref().map_or(0, String::len));
        let entries = if self.original.is_none() {
            Path::new(&self.path).components().count()
        } else {
            0
        };
        let mut loaded = crate::loader::load_for_edit(root, growth, entries)?;
        if self.source.format == "new_skill" && loaded.tree.get(&self.source.target_path).is_some()
        {
            return Err(invalid("A skill with that name already exists"));
        }
        confined(root, Path::new(&self.path))?;
        let target = &self.source.target_path;
        let mut body = self.text.clone();
        if target == "memory.md" {
            // Validate the whole instruction budget, including the other imported documents.
            let mut parts = Vec::new();
            for rec in loaded
                .provenance
                .iter()
                .filter(|r| r.target_path == *target)
            {
                let text = if rec == &self.source {
                    body.clone()
                } else {
                    read(root, &rec.source_path)?
                };
                if text.trim().is_empty() {
                    continue;
                }
                if rec.format == "epicradle" {
                    parts.insert(0, text.trim().to_owned());
                } else {
                    parts.push(format!(
                        "<!-- imported from {} -->\n{}",
                        rec.source_path,
                        text.trim()
                    ));
                }
            }
            body = parts.join("\n\n");
        }
        loaded.tree.insert(target, body);
        let report = validate_tree(&loaded.surface, &loaded.tree);
        if !report.is_valid() {
            return Err(invalid(&report.format_errors()));
        }
        let mut batch = FileBatch::new(root)?;
        batch.stage_checked(&self.path, self.original.as_deref(), &self.text)?;
        batch.commit()?;
        load_workspace_harness(root)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn edit(root: &Path, source: &str) -> SourceEdit {
        let loaded = load_workspace_harness(root).unwrap();
        SourceEdit::open(
            root,
            loaded
                .provenance
                .iter()
                .find(|r| r.source_path == source)
                .unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn defaults_become_local_overrides_and_invalid_edits_do_not_land() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut draft = edit(root, "builtin");
        let original = draft.clone();
        draft.text = "new instructions".into();
        let loaded = draft.save(root).unwrap();
        assert_eq!(loaded.tree.get("systemprompt.md"), Some("new instructions"));
        assert!(original.save(root).is_err());
        let mut next = edit(root, ".epicradle/systemprompt.md");
        next.text = "x".repeat(25000);
        assert!(next.save(root).is_err());
        assert_eq!(
            fs::read_to_string(root.join(&draft.path)).unwrap(),
            draft.text
        );
    }

    #[test]
    fn edits_are_bound_to_the_source_not_the_merged_target() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("AGENTS.md"), "one").unwrap();
        fs::write(root.join("CLAUDE.md"), "two").unwrap();
        let mut draft = edit(root, "AGENTS.md");
        assert_eq!(draft.text, "one");
        draft.text = "three".into();
        let mut wrong = draft.clone();
        wrong.path = "CLAUDE.md".into();
        assert!(wrong.save(root).is_err());
        let result = draft.save(root).unwrap();
        assert!(result.tree.get("memory.md").unwrap().contains("two"));
        assert_eq!(fs::read_to_string(root.join("AGENTS.md")).unwrap(), "three");
        assert!(draft.save(root).is_err());
    }

    #[test]
    fn new_skills_are_scoped_and_never_replace_existing_skills() {
        let dir = tempfile::tempdir().unwrap();
        assert!(SourceEdit::new_skill("../escape").is_err());
        let mut draft = SourceEdit::new_skill("review-code").unwrap();
        draft.text.push_str("Review the change.");
        let loaded = draft.save(dir.path()).unwrap();
        assert_eq!(
            loaded.tree.get("skills/review-code/SKILL.md"),
            Some(draft.text.as_str())
        );
        assert!(draft.save(dir.path()).is_err());
    }

    #[test]
    fn skill_validation_precedes_writes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let rel = ".agents/skills/test-skill/SKILL.md";
        fs::create_dir_all(root.join(rel).parent().unwrap()).unwrap();
        let doc = "---\nname: test-skill\ndescription: A test skill\n---\nHello";
        fs::write(root.join(rel), doc).unwrap();
        let mut draft = edit(root, rel);
        draft.text = "---\nname: wrong\n---".into();
        assert!(draft.save(root).is_err());
        draft.text = format!("{doc} world");
        draft.save(root).unwrap();
        assert_eq!(fs::read_to_string(root.join(rel)).unwrap(), draft.text);
    }
}
