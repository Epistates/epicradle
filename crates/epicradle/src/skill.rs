//! Inspect workspace skills offline or submit an explicit skill turn.

use std::path::Path;

use clap::Subcommand;
use color_eyre::eyre::{Result, bail, eyre};
use epicradle_harness::{
    LoadedHarness, load_workspace_harness,
    skill::{Skill, skill_source},
};
use serde_json::json;

use super::{
    Cli, ToolRegistry, approval_mode_for_cli, build_kernel_with_provider_and_trust,
    build_provider_hub, resolve_service, run_exec,
};

#[derive(Debug, Subcommand)]
pub enum SkillAction {
    /// List the skills epiCradle can use here, with where each one was found.
    List {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Print a skill's SKILL.md without running it.
    Show {
        /// Skill name, or the path of a skill folder or its SKILL.md (it may lie outside the workspace).
        skill: String,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Run a skill as one task without the interactive screen. Approvals and budget limits apply as usual.
    Run {
        /// Skill name, or the path of a skill folder or its SKILL.md (it may lie outside the workspace).
        skill: String,
        /// Task or arguments to pass to the skill.
        prompt: Option<String>,
        /// Print each event as one line of JSON.
        #[arg(long)]
        json: bool,
    },
}

/// Where epiCradle looks for skills, in order. Shown when none are found.
fn skill_places_hint() -> &'static str {
    "epiCradle looks in .epicradle/skills, .agents/skills, .claude/skills and .codex/skills in this workspace (also one folder deeper), then in the skills folder of its data directory, ~/.agents/skills and ~/.claude/skills."
}

/// True when the skill's folder is outside the workspace (one of your own skill folders, or a
/// path you typed). epiCradle reads only its `SKILL.md`.
fn is_outside_workspace(provenance: &[epicradle_types::ProvenanceRecord], target: &str) -> bool {
    provenance
        .iter()
        .rev()
        .find(|p| p.target_path == target)
        .is_some_and(|p| {
            p.format == epicradle_harness::compiler::USER_SKILL_FORMAT
                || p.format == "skill_external"
        })
}

const OUTSIDE_NOTE: &str = "This skill is outside the workspace, so epiCradle uses only its SKILL.md. Its other files and helper scripts are not available to the model.";

/// The frontmatter fields people rely on, on one line.
fn fact_line(skill: &Skill<'_>) -> String {
    let mut parts = Vec::new();
    if let Some(v) = &skill.version {
        parts.push(format!("version {v}"));
    }
    if let Some(v) = &skill.license {
        parts.push(format!("license {v}"));
    }
    if let Some(v) = &skill.compatibility {
        parts.push(format!("compatibility: {v}"));
    }
    if !skill.allowed_tools.is_empty() {
        parts.push(format!(
            "allowed-tools: {} (this grants nothing by itself; approvals and policy still decide)",
            skill.allowed_tools.join(" ")
        ));
    }
    parts.join(" | ")
}

pub async fn command(
    cli: &Cli,
    workspace: &Path,
    data_dir: &Path,
    action: &SkillAction,
) -> Result<()> {
    let remote = if cli.attach.is_some() {
        let run = matches!(action, SkillAction::Run { .. });
        Some(resolve_service(cli, workspace, data_dir, run && cli.auto_approve).await?)
    } else {
        None
    };
    let mut harness = if let Some(remote) = &remote {
        LoadedHarness {
            surface: epicradle_harness::epicradle_default_surface(),
            tree: remote.harness_tree(),
            provenance: remote.context_bundle().census.provenance,
        }
    } else {
        load_workspace_harness(workspace)?
    };
    let selector = match action {
        SkillAction::List { json } => {
            let mut rows = Vec::new();
            for name in epicradle_harness::validator::skill_names(&harness.surface, &harness.tree) {
                let target = format!("{}/{name}/SKILL.md", harness.surface.skill_dir);
                let source = skill_source(&harness.provenance, &target);
                let parsed = Skill::parse(&name, harness.tree.get(&target).unwrap_or_default());
                let description = parsed
                    .as_ref()
                    .map_or_else(|err| format!("[invalid] {err}"), |s| s.description.clone());
                let facts = parsed.as_ref().ok().map_or_default(fact_line);
                if *json {
                    rows.push(json!({
                        "name":name, "path":source, "description":description, "valid":parsed.is_ok(),
                        "version": parsed.as_ref().ok().and_then(|s| s.version.clone()),
                        "license": parsed.as_ref().ok().and_then(|s| s.license.clone()),
                        "compatibility": parsed.as_ref().ok().and_then(|s| s.compatibility.clone()),
                        "allowed_tools": parsed.as_ref().ok().map_or_default(|s| s.allowed_tools.clone()),
                        "outside_workspace": is_outside_workspace(&harness.provenance, &target),
                    }));
                } else {
                    println!("{name}  {source}\n  {description}");
                    if !facts.is_empty() {
                        println!("  {facts}");
                    }
                    if is_outside_workspace(&harness.provenance, &target) {
                        println!(
                            "  outside the workspace: only its SKILL.md is used, not its scripts"
                        );
                    }
                }
            }
            if *json {
                println!("{}", serde_json::to_string_pretty(&rows)?);
            } else if rows.is_empty()
                && harness.tree.files.keys().all(|p| !p.starts_with("skills/"))
            {
                println!("No skills found. {}", skill_places_hint());
            }
            return Ok(());
        }
        SkillAction::Show { skill, .. } | SkillAction::Run { skill, .. } => skill,
    };
    let name = if selector.contains('/') {
        if cli.attach.is_some() {
            bail!("use the skill name when attached to a daemon");
        }
        match harness.include_skill(workspace, selector) {
            Ok(name) => name,
            // A path typed on the command line is the user's choice, even outside the workspace.
            Err(err) if Path::new(selector).exists() => harness
                .include_skill_at(Path::new(selector))
                .map_err(|_| err)?,
            Err(err) => return Err(err.into()),
        }
    } else {
        selector.clone()
    };
    let target = format!("{}/{name}/SKILL.md", harness.surface.skill_dir);
    let source = skill_source(&harness.provenance, &target);
    let raw = harness
        .tree
        .get(&target)
        .ok_or_else(|| eyre!("unknown skill `{selector}`. Try `epicradle skill list`."))?;
    let skill = Skill::parse(&name, raw).map_err(|e| eyre!("{source}: {e}"))?;
    match action {
        SkillAction::Show { json: true, .. } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "path": source,
                    "skill": skill,
                    "document": raw,
                    "outside_workspace": is_outside_workspace(&harness.provenance, &target),
                }))?
            );
        }
        SkillAction::Show { .. } => {
            print!("{raw}");
            let facts = fact_line(&skill);
            if !facts.is_empty() {
                eprintln!("\n{source}: {facts}");
            }
            if is_outside_workspace(&harness.provenance, &target) {
                eprintln!("\n{OUTSIDE_NOTE}");
            }
        }
        SkillAction::Run { prompt, json, .. } => {
            let kernel = if let Some(remote) = remote {
                remote
            } else {
                let (provider, classes) = build_provider_hub(cli, workspace, data_dir)?;
                build_kernel_with_provider_and_trust(
                    workspace,
                    data_dir,
                    data_dir,
                    provider,
                    classes,
                    approval_mode_for_cli(cli, cli.auto_approve),
                    cli.budget_usd,
                    cli.policy_bundle.as_deref(),
                    cli.policy_secret.as_deref(),
                    ToolRegistry::with_builtins().with_skill_scripts(&harness),
                    None,
                    harness,
                )?
            };
            let mut request = format!("/skill {name}");
            if let Some(task) = prompt {
                request.push('\n');
                request.push_str(task);
            }
            run_exec(kernel, workspace, request, None, false, *json, None).await?;
        }
        SkillAction::List { .. } => unreachable!(),
    }
    Ok(())
}
