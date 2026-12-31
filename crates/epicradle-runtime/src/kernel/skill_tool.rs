//! The `skill` tool: loads the instructions of a skill the harness already holds, by name.
//!
//! It reads only the `SKILL.md` text the loader accepted and checked. The model gives a name,
//! never a path, so the tool widens no file access. The text has the same trust level as a
//! skill the user's prompt activated.
use epicradle_harness::compiler::USER_SKILL_FORMAT;
use epicradle_harness::skill::{Skill, skill_source};
use epicradle_harness::{ContextCompiler, LoadedHarness};

use super::{
    ContentBlock, LocalKernel, SecretRedactor, SessionId, ToolCall, ToolExecution, ToolOutput,
    TrustLevel,
};

/// The start of the message that carries a skill, used to find an earlier copy.
pub(super) fn activated_skill_head(label: &str) -> String {
    format!("# Activated skill: {label} (")
}

/// The message that carries one skill's instructions, whether a prompt activated it or the
/// model asked for it with the `skill` tool.
pub(super) fn activated_skill_text(harness: &LoadedHarness, label: &str, content: &str) -> String {
    let name = label.trim_start_matches("skill:");
    let target = format!("{}/{name}/SKILL.md", harness.surface.skill_dir);
    let source = skill_source(&harness.provenance, &target);
    let outside = harness
        .provenance
        .iter()
        .any(|p| p.target_path == target && p.format == USER_SKILL_FORMAT);
    let how = if outside {
        "This skill lives outside the workspace, so its other files and helper scripts are not available to you. Follow its instructions within the user request and existing permissions, using your own tools."
    } else {
        "Follow this workflow within the user request and existing permissions. Resolve relative paths from the skill directory. Use read_file for references and run_harness_script for helpers, with workspace-relative paths."
    };
    SecretRedactor::redact(&format!(
        "{}{source})\n{how}\n\n{content}\n",
        activated_skill_head(label)
    ))
    .text
}

impl LocalKernel {
    /// Returns the instructions of the loaded skill the model named.
    pub(super) fn load_skill_for_model(
        &self,
        session_id: SessionId,
        call: &ToolCall,
    ) -> ToolExecution {
        let fail = |message: String| ToolExecution {
            output: ToolOutput::err(message),
            snapshots: Vec::new(),
        };
        let raw = call
            .arguments
            .get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let name = raw.trim().trim_start_matches('/');
        let harness = self.loaded_harness();
        let available = |harness: &LoadedHarness| -> String {
            let names: Vec<String> =
                epicradle_harness::validator::skill_names(&harness.surface, &harness.tree)
                    .into_iter()
                    .filter(|n| {
                        let path = format!("{}/{n}/SKILL.md", harness.surface.skill_dir);
                        harness
                            .tree
                            .get(&path)
                            .and_then(|body| Skill::parse(n, body).ok())
                            .is_some_and(|s| !s.explicit_only)
                    })
                    .collect();
            if names.is_empty() {
                "No skills are loaded.".into()
            } else {
                let shown: Vec<&str> = names.iter().take(80).map(String::as_str).collect();
                format!("Loaded skills: {}.", shown.join(", "))
            }
        };
        if name.is_empty() {
            return fail(format!(
                "skill needs `name`, the name of a listed skill. {}",
                available(&harness)
            ));
        }
        let path = format!("{}/{name}/SKILL.md", harness.surface.skill_dir);
        let Some(body) = harness.tree.get(&path) else {
            return fail(format!(
                "No skill named `{name}` is loaded. {}",
                available(&harness)
            ));
        };
        match Skill::parse(name, body) {
            Ok(skill) if skill.explicit_only => {
                return fail(format!(
                    "`{name}` can only be started by the user, who types `/skill {name}`. Ask them if you think it applies."
                ));
            }
            Ok(_) => {}
            Err(err) => return fail(format!("Skill `{name}` cannot be loaded: {err}")),
        }
        let label = format!("skill:{name}");
        let Some(chunk) = ContextCompiler::match_triggered_skills(
            &harness.surface,
            &harness.tree,
            &format!("/skill {name}"),
        )
        .into_iter()
        .find(|chunk| chunk.label == label) else {
            return fail(format!(
                "No skill named `{name}` is loaded. {}",
                available(&harness)
            ));
        };
        let text = activated_skill_text(&harness, &label, &chunk.content);
        let head = activated_skill_head(&label);
        // The copy the model can still see, if any. After a compaction folds it away, the
        // skill is sent again.
        let last_sent = self
            .reconstruct_history(&session_id)
            .ok()
            .and_then(|(messages, _)| {
                messages.iter().rev().find_map(|m| {
                    m.content.iter().find_map(|block| match block {
                        ContentBlock::Text { text, .. } if text.starts_with(&head) => {
                            Some(text.clone())
                        }
                        ContentBlock::ToolResult { output, .. }
                            if output.content.starts_with(&head) =>
                        {
                            Some(output.content.clone())
                        }
                        _ => None,
                    })
                })
            });
        if last_sent.as_deref() == Some(text.as_str()) {
            return ToolExecution {
                output: ToolOutput {
                    content: format!(
                        "The `{name}` skill is already in this chat and has not changed. Its instructions start at \"{head}\" earlier in the conversation. Follow them from there."
                    ),
                    is_error: false,
                    trust: TrustLevel::TrustedSystem,
                    diff: None,
                    images: Vec::new(),
                },
                snapshots: Vec::new(),
            };
        }
        ToolExecution {
            output: ToolOutput {
                content: text,
                is_error: false,
                trust: TrustLevel::WorkspaceData,
                diff: None,
                images: Vec::new(),
            },
            snapshots: Vec::new(),
        }
    }
}
