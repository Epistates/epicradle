//! Capability-manifested `epiCradle Pack` definitions, static pre-flight inspection,
//! and idempotent workspace installation.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use epicradle_harness::{ContextCompiler, autotrigger, load_workspace_harness, validate_tree};
use epicradle_types::{
    AttentionLevel, ContextChunk, CrewmateSpec, EpiCradlePackManifest, MemoryTier,
    PackInspectionReport, PackInstallResult, PackPermissionManifest, ScheduleSpec, TriggerKind,
    TrustLevel, validate_slug, write_file_atomic,
};

use crate::error::RuntimeError;
use crate::kernel::{KernelService, LocalKernel};

/// Returns epiCradle's built-in starter packs (`pr-surgeon`, `ci-healer`, `repo-steward`).
#[must_use]
pub fn builtin_packs() -> Vec<EpiCradlePackManifest> {
    vec![pr_surgeon_pack(), ci_healer_pack(), repo_steward_pack()]
}

/// Looks up a built-in pack by slug.
#[must_use]
pub fn find_builtin_pack(slug: &str) -> Option<EpiCradlePackManifest> {
    builtin_packs().into_iter().find(|p| p.slug == slug)
}

fn pr_surgeon_pack() -> EpiCradlePackManifest {
    let mut skills = BTreeMap::new();
    skills.insert(
        "pr-diff-triage".into(),
        "---\ndescription: Triage pull request diffs for regression risks, missing tests, and Cedar security posture.\n---\n\n# PR Diff Triage\n\n1. Run `git_inspect` (`status` and `diff`) and `repo_map` to gauge blast radius.\n2. Verify no secrets or protected config edits exist.\n3. Publish a concise `DiffBundle` or `Report` artifact and propose an `ActionCard` before any merge.\n".into(),
    );
    EpiCradlePackManifest {
        slug: "pr-surgeon".into(),
        version: "0.1.0".into(),
        name: "PR Surgeon".into(),
        description: "Continuous pull-request diff reviewer, blast-radius mapper, and regression verifier.".into(),
        crewmate: CrewmateSpec {
            slug: "pr-surgeon".into(),
            display_name: "PR Surgeon".into(),
            role: "Reviews diffs, blast radius, and regression tests".into(),
            model_override: None,
            daily_budget_usd: Some(5.0),
            harness_overlay: Some(
                "Prioritize minimal diff blast radius, deterministic test verification, and Cedar security invariants.".into(),
            ),
        },
        skills,
        schedules: vec![ScheduleSpec {
            slug: "pr-surgeon-watch".into(),
            title: "PR Surgeon Git Diff Watch".into(),
            trigger: TriggerKind::IntervalWatch { interval_secs: 300 },
            crewmate_id: None,
            predicate_command: Some("git status --porcelain".into()),
            prompt_template: "Inspect workspace diff delta:\n{{delta}}".into(),
            attention: AttentionLevel::Digest,
            max_budget_usd: Some(1.0),
            taint_on_fire: false,
        }],
        permissions: PackPermissionManifest {
            read_paths: vec!["**/*".into()],
            write_paths: vec![".epicradle/skills/pr-diff-triage/**".into()],
            // The watch schedule runs `git status --porcelain`.
            allow_shell: true,
            allow_network: false,
            max_daily_budget_usd: Some(5.0),
            requested_memory_tiers: vec![MemoryTier::ObservedHypothesis, MemoryTier::VerifiedFact],
        },
    }
}

fn ci_healer_pack() -> EpiCradlePackManifest {
    let mut skills = BTreeMap::new();
    skills.insert(
        "ci-failure-bisect".into(),
        "---\ndescription: Isolate failing compiler or test targets and verify minimal fixes inside isolated worktrees.\n---\n\n# CI Failure Bisect\n\n1. Inspect failing diagnostics or test logs.\n2. Plan a bounded `Mission` via `mission_plan` with a deterministic verification command.\n3. Record verified root-cause lessons via `memory_record` linked to affected paths.\n".into(),
    );
    EpiCradlePackManifest {
        slug: "ci-healer".into(),
        version: "0.1.0".into(),
        name: "CI Healer".into(),
        description: "Zero-token watcher + autonomous isolated worktree healer for build and test regressions.".into(),
        crewmate: CrewmateSpec {
            slug: "ci-healer".into(),
            display_name: "CI Healer".into(),
            role: "Diagnoses build/test failures and stages verified fixes".into(),
            model_override: None,
            daily_budget_usd: Some(8.0),
            harness_overlay: Some(
                "Never weaken assertions or skip tests to silence CI; link root-cause memory facts to changed files.".into(),
            ),
        },
        skills,
        schedules: vec![ScheduleSpec {
            slug: "ci-healer-watch".into(),
            title: "CI Healer Cargo Check Watch".into(),
            trigger: TriggerKind::IntervalWatch { interval_secs: 600 },
            crewmate_id: None,
            predicate_command: Some("git rev-parse HEAD".into()),
            prompt_template: "HEAD changed ({{delta}}); verify build and test health.".into(),
            attention: AttentionLevel::ActionRequired,
            max_budget_usd: Some(2.0),
            taint_on_fire: false,
        }],
        permissions: PackPermissionManifest {
            read_paths: vec!["**/*".into()],
            write_paths: vec![
                "src/**".into(),
                "tests/**".into(),
                ".epicradle/skills/ci-failure-bisect/**".into(),
            ],
            allow_shell: true,
            allow_network: false,
            max_daily_budget_usd: Some(8.0),
            requested_memory_tiers: vec![MemoryTier::ObservedHypothesis, MemoryTier::VerifiedFact],
        },
    }
}

fn repo_steward_pack() -> EpiCradlePackManifest {
    let mut skills = BTreeMap::new();
    skills.insert(
        "repo-health-audit".into(),
        "---\ndescription: Audit repository structural health, stale memory facts, and harness eval gates.\n---\n\n# Repo Health Audit\n\n1. Query `memory_query` to prune stale assumptions.\n2. Run `repo_map` and verify architectural invariants.\n3. Publish a periodic `Report` artifact summarizing codebase health.\n".into(),
    );
    EpiCradlePackManifest {
        slug: "repo-steward".into(),
        version: "0.1.0".into(),
        name: "Repo Steward".into(),
        description: "Scheduled repository hygiene, dependency/architecture auditing, and morning briefings.".into(),
        crewmate: CrewmateSpec {
            slug: "repo-steward".into(),
            display_name: "Repo Steward".into(),
            role: "Maintains repo hygiene, stale memory cleanup, and briefings".into(),
            model_override: None,
            daily_budget_usd: Some(3.0),
            harness_overlay: Some(
                "Keep memory facts concise and linked to real repository paths so staleness checks catch drift.".into(),
            ),
        },
        skills,
        schedules: vec![ScheduleSpec {
            slug: "repo-steward-daily".into(),
            title: "Repo Steward Daily Briefing".into(),
            trigger: TriggerKind::Cron {
                expr: "0 9 * * 1-5".into(),
                timezone: "UTC".into(),
            },
            crewmate_id: None,
            predicate_command: Some("git log -n 1 --oneline".into()),
            prompt_template: "Generate daily repo briefing for latest commit:\n{{delta}}".into(),
            attention: AttentionLevel::Digest,
            max_budget_usd: Some(1.0),
            taint_on_fire: false,
        }],
        permissions: PackPermissionManifest {
            read_paths: vec!["**/*".into()],
            write_paths: vec![".epicradle/skills/repo-health-audit/**".into()],
            // The briefing schedule runs `git log`.
            allow_shell: true,
            allow_network: false,
            max_daily_budget_usd: Some(3.0),
            requested_memory_tiers: vec![MemoryTier::ObservedHypothesis, MemoryTier::VerifiedFact],
        },
    }
}

/// Statically validates a [`EpiCradlePackManifest`] against `workspace` without mutating disk:
/// verifies slugs, `validate_tree()`, always-on budget caps, and KV-cache prefix invariance.
#[must_use]
pub fn inspect_pack(workspace: &Path, pack: &EpiCradlePackManifest) -> PackInspectionReport {
    let mut issues = Vec::new();
    if let Err(e) = validate_slug(&pack.slug) {
        issues.push(format!("invalid pack slug: {e}"));
    }
    if let Err(e) = validate_slug(&pack.crewmate.slug) {
        issues.push(format!("invalid crewmate slug: {e}"));
    }
    for skill_slug in pack.skills.keys() {
        if let Err(e) = validate_slug(skill_slug) {
            issues.push(format!("invalid skill slug `{skill_slug}`: {e}"));
        }
    }
    for sched in &pack.schedules {
        if let Err(e) = validate_slug(&sched.slug) {
            issues.push(format!("invalid schedule slug `{}`: {e}", sched.slug));
        }
    }

    let loaded = match load_workspace_harness(workspace) {
        Ok(h) => h,
        Err(err) => {
            issues.push(format!("failed to load workspace harness: {err}"));
            return PackInspectionReport {
                slug: pack.slug.clone(),
                valid: false,
                always_on_delta_chars: 0,
                always_on_budget_pct: 100.0,
                kv_cache_invariant: false,
                issues,
                permissions: pack.permissions.clone(),
            };
        }
    };

    issues.extend(permission_violations(pack, &loaded.surface.skill_dir));

    let base_bundle = ContextCompiler::compile(
        &loaded.surface,
        &loaded.tree,
        loaded.provenance.clone(),
        Vec::new(),
    );
    let mut candidate = loaded.tree.clone();
    for (skill_slug, skill_md) in &pack.skills {
        let rel = format!("{}/{skill_slug}/SKILL.md", loaded.surface.skill_dir);
        candidate.insert(rel, skill_md.clone());
    }
    let _ = autotrigger(&loaded.surface, &mut candidate);

    let report = validate_tree(&loaded.surface, &candidate);
    if !report.is_valid() {
        issues.push(report.format_errors());
    }

    let static_bundle = ContextCompiler::compile(
        &loaded.surface,
        &candidate,
        loaded.provenance.clone(),
        Vec::new(),
    );
    let dynamic_bundle = ContextCompiler::compile(
        &loaded.surface,
        &candidate,
        loaded.provenance,
        vec![ContextChunk {
            label: "pack:probe".into(),
            trust: TrustLevel::WorkspaceData,
            content: "dynamic chunk must not mutate cached_prefix_hash".into(),
        }],
    );
    let kv_cache_invariant = static_bundle.cached_prefix_hash == dynamic_bundle.cached_prefix_hash;
    if !kv_cache_invariant {
        issues.push("KV-cache prefix hash mutated across dynamic turn chunks".into());
    }

    let always_on_delta_chars = static_bundle
        .census
        .always_on_chars
        .saturating_sub(base_bundle.census.always_on_chars);
    let always_on_budget_pct = static_bundle.census.always_on_budget_pct();
    if always_on_budget_pct > 100.0 {
        issues.push(format!(
            "always-on budget exceeded ({always_on_budget_pct:.1}%)"
        ));
    }

    PackInspectionReport {
        slug: pack.slug.clone(),
        valid: issues.is_empty(),
        always_on_delta_chars,
        always_on_budget_pct,
        kv_cache_invariant,
        issues,
        permissions: pack.permissions.clone(),
    }
}

/// Compiles the manifest's glob list. An invalid glob is reported, never silently dropped.
fn compile_globs(patterns: &[String], what: &str) -> Result<globset::GlobSet, String> {
    let mut builder = globset::GlobSetBuilder::new();
    for pattern in patterns {
        let glob = globset::GlobBuilder::new(pattern.trim_start_matches("./"))
            .literal_separator(true)
            .build()
            .map_err(|e| format!("invalid {what} glob `{pattern}`: {e}"))?;
        builder.add(glob);
    }
    builder
        .build()
        .map_err(|e| format!("invalid {what} globs: {e}"))
}

/// Programs that reach the network. A pack that does not declare `allow_network` may not run
/// them from a schedule predicate.
const NETWORK_PROGRAMS: &[&str] = &[
    "curl", "wget", "nc", "ncat", "ssh", "scp", "sftp", "rsync", "ftp", "telnet", "http", "https",
];

fn predicate_uses_network(command: &str) -> bool {
    let words: Vec<&str> = command
        .split(|c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | ')'))
        .filter(|w| !w.is_empty())
        .collect();
    words.iter().enumerate().any(|(i, word)| {
        let program = word.rsplit('/').next().unwrap_or(word);
        NETWORK_PROGRAMS.contains(&program)
            || (program == "git"
                && words[i + 1..].iter().any(|w| {
                    matches!(
                        *w,
                        "fetch" | "pull" | "push" | "clone" | "ls-remote" | "remote"
                    )
                }))
    })
}

/// Checks what the pack installs and schedules against what its manifest declares. Anything
/// the manifest does not declare is a violation.
fn permission_violations(pack: &EpiCradlePackManifest, skill_dir: &str) -> Vec<String> {
    let perms = &pack.permissions;
    let mut out = Vec::new();

    match compile_globs(&perms.write_paths, "write_paths") {
        Ok(writes) => {
            for skill_slug in pack.skills.keys() {
                let rel = format!(".epicradle/{skill_dir}/{skill_slug}/SKILL.md");
                if !writes.is_match(&rel) {
                    out.push(format!(
                        "permission denied: the pack installs `{rel}`, which `write_paths` does not declare"
                    ));
                }
            }
        }
        Err(e) => out.push(e),
    }
    if let Err(e) = compile_globs(&perms.read_paths, "read_paths") {
        out.push(e);
    }

    for sched in &pack.schedules {
        let Some(command) = sched.predicate_command.as_deref() else {
            continue;
        };
        if !perms.allow_shell {
            out.push(format!(
                "permission denied: schedule `{}` runs a shell command (`{command}`) but the pack does not declare `allow_shell`",
                sched.slug
            ));
        }
        if !perms.allow_network && predicate_uses_network(command) {
            out.push(format!(
                "permission denied: schedule `{}` runs a network command (`{command}`) but the pack does not declare `allow_network`",
                sched.slug
            ));
        }
    }

    if let Some(cap) = perms.max_daily_budget_usd {
        if let Some(budget) = pack.crewmate.daily_budget_usd
            && budget > cap
        {
            out.push(format!(
                "permission denied: the crewmate's daily budget ${budget:.2} exceeds the declared cap ${cap:.2}"
            ));
        }
        for sched in &pack.schedules {
            if let Some(budget) = sched.max_budget_usd
                && budget > cap
            {
                out.push(format!(
                    "permission denied: schedule `{}` budget ${budget:.2} exceeds the declared cap ${cap:.2}",
                    sched.slug
                ));
            }
        }
    }
    out
}

/// Directory (under `.epicradle/`) that holds the permission manifest of each installed pack's
/// crewmate. The kernel reads it to check that crewmate's tool calls.
const PACK_PERMISSIONS_DIR: &str = ".epicradle/packs";

fn pack_permissions_path(workspace: &Path, crewmate_slug: &str) -> std::path::PathBuf {
    workspace
        .join(PACK_PERMISSIONS_DIR)
        .join(format!("{crewmate_slug}.json"))
}

/// Returns why a pack's crewmate may not make this tool call, or `None` when it may (or when
/// the crewmate does not belong to a pack). Undeclared network, shell and file writes are
/// denied. A permission file that cannot be read denies everything, since the limits are unknown.
#[must_use]
pub fn pack_tool_denial(
    workspace: &Path,
    crewmate_slug: &str,
    tool: &str,
    args: &serde_json::Value,
) -> Option<String> {
    let path = pack_permissions_path(workspace, crewmate_slug);
    let raw = match fs::read(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            return Some(format!(
                "pack permissions for `{crewmate_slug}` cannot be read ({e}); denying `{tool}`"
            ));
        }
    };
    match serde_json::from_slice::<PackPermissionManifest>(&raw) {
        Ok(perms) => denial_for_permissions(&perms, workspace, tool, args)
            .map(|why| format!("pack `{crewmate_slug}` is not permitted to {why}")),
        Err(e) => Some(format!(
            "pack permissions for `{crewmate_slug}` are corrupt ({e}); denying `{tool}`"
        )),
    }
}

/// The paths a pack's crewmate may read, as a glob set, or `None` when the crewmate does not
/// belong to a pack. A permission file that cannot be read or parsed gives an empty set, which
/// allows no file, since the limits are unknown.
#[must_use]
pub fn pack_read_paths(
    workspace: &Path,
    crewmate_slug: &str,
) -> Option<std::sync::Arc<globset::GlobSet>> {
    let raw = match fs::read(pack_permissions_path(workspace, crewmate_slug)) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => return Some(std::sync::Arc::new(globset::GlobSet::empty())),
    };
    let globs = serde_json::from_slice::<PackPermissionManifest>(&raw)
        .ok()
        .and_then(|perms| compile_globs(&perms.read_paths, "read_paths").ok())
        .unwrap_or_else(globset::GlobSet::empty);
    Some(std::sync::Arc::new(globs))
}

fn arg_str<'a>(args: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(serde_json::Value::as_str)
}

/// The checks behind [`pack_tool_denial`]. Returns what is not permitted, phrased to follow
/// "is not permitted to".
fn denial_for_permissions(
    perms: &PackPermissionManifest,
    workspace: &Path,
    tool: &str,
    args: &serde_json::Value,
) -> Option<String> {
    let rel = |raw: &str| -> String {
        crate::tools::canonicalize_tool_target(workspace, raw).unwrap_or_else(|_| raw.to_owned())
    };
    let check_writes = |paths: Vec<String>| -> Option<String> {
        let globs = match compile_globs(&perms.write_paths, "write_paths") {
            Ok(g) => g,
            Err(e) => return Some(format!("write files ({e})")),
        };
        paths
            .into_iter()
            .find(|p| !globs.is_match(p))
            .map(|p| format!("write `{p}`: it is not covered by the pack's declared `write_paths`"))
    };
    match tool {
        "shell" | "run_harness_script" if !perms.allow_shell => {
            Some("run shell commands: the pack does not declare `allow_shell`".into())
        }
        "bg_process" if !perms.allow_shell && arg_str(args, "action") == Some("start") => {
            Some("start background processes: the pack does not declare `allow_shell`".into())
        }
        "web_fetch" | "web_search" | "mcp_call" if !perms.allow_network => Some(format!(
            "use `{tool}`: the pack does not declare `allow_network`"
        )),
        "write_file" | "edit_file" => {
            check_writes(arg_str(args, "path").map(rel).into_iter().collect())
        }
        "file_manage" if arg_str(args, "op") != Some("mkdir") => check_writes(
            ["path", "destination"]
                .into_iter()
                .filter_map(|k| arg_str(args, k).map(rel))
                .collect(),
        ),
        "file_manage" => check_writes(arg_str(args, "path").map(rel).into_iter().collect()),
        "apply_patch" => {
            let targets = arg_str(args, "patch")
                .and_then(|p| crate::tools::extract_patch_targets(p).ok())
                .unwrap_or_default()
                .iter()
                .map(|t| rel(t))
                .collect();
            check_writes(targets)
        }
        "read_file" => {
            let globs = match compile_globs(&perms.read_paths, "read_paths") {
                Ok(g) => g,
                Err(e) => return Some(format!("read files ({e})")),
            };
            let path = arg_str(args, "path").map(rel)?;
            (!globs.is_match(&path)).then(|| {
                format!("read `{path}`: it is not covered by the pack's declared `read_paths`")
            })
        }
        "list_dir" | "glob_files" | "grep_search" if perms.read_paths.is_empty() => {
            Some(format!("use `{tool}`: the pack declares no `read_paths`"))
        }
        _ => None,
    }
}

/// Options for [`install_pack_with`].
#[derive(Debug, Clone, Copy, Default)]
pub struct InstallOptions {
    /// Replace a skill file that already exists with different content. Off by default so a
    /// user's own skill is never overwritten by accident.
    pub overwrite_existing_skills: bool,
}

/// Refuses to follow a symlink anywhere between `workspace` and `target`.
fn ensure_no_symlinks(workspace: &Path, target: &Path) -> Result<(), RuntimeError> {
    let rel = target.strip_prefix(workspace).unwrap_or(target);
    let mut cur = workspace.to_path_buf();
    for comp in rel.components() {
        cur.push(comp);
        match fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(RuntimeError::InvalidInput(format!(
                    "refusing to install through the symlink `{}`",
                    cur.display()
                )));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => return Err(RuntimeError::Tool(e.to_string())),
        }
    }
    Ok(())
}

/// Creates `dir` and its parents one level at a time, never through a symlink.
fn create_dirs_without_symlinks(workspace: &Path, dir: &Path) -> Result<(), RuntimeError> {
    ensure_no_symlinks(workspace, dir)?;
    fs::create_dir_all(dir).map_err(|e| RuntimeError::Tool(e.to_string()))
}

fn write_installed_file(workspace: &Path, target: &Path, body: &str) -> Result<(), RuntimeError> {
    if let Some(parent) = target.parent() {
        create_dirs_without_symlinks(workspace, parent)?;
    }
    write_file_atomic(target, body.as_bytes(), 0o644)
        .map_err(|e| RuntimeError::Tool(format!("cannot write `{}`: {e}", target.display())))
}

/// Validates and idempotently installs `pack` into `kernel`:
/// writes `c6` skills into `.epicradle/skills/`, updates `.epicradle/guardrails.md`, reloads the
/// harness, and provisions the pack's Crewmate + 2-tier Schedules.
pub async fn install_pack(
    kernel: &LocalKernel,
    pack: &EpiCradlePackManifest,
) -> Result<PackInstallResult, RuntimeError> {
    install_pack_with(kernel, pack, InstallOptions::default()).await
}

/// Like [`install_pack`], with [`InstallOptions`].
///
/// Every file is checked before any is written, writes are atomic, and nothing is written
/// through a symlink. A skill that already exists with different content is an error unless
/// `overwrite_existing_skills` is set.
pub async fn install_pack_with(
    kernel: &LocalKernel,
    pack: &EpiCradlePackManifest,
    options: InstallOptions,
) -> Result<PackInstallResult, RuntimeError> {
    let ws = kernel.workspace_path();
    let inspection = inspect_pack(ws, pack);
    if !inspection.valid {
        return Err(RuntimeError::InvalidInput(format!(
            "pack `{}` failed pre-flight validation: {}",
            pack.slug,
            inspection.issues.join("; ")
        )));
    }

    let loaded = load_workspace_harness(ws)?;
    let mut candidate = loaded.tree.clone();

    // Plan every write first so a refusal leaves the workspace untouched.
    let mut planned: Vec<(std::path::PathBuf, String)> = Vec::new();
    let mut installed_skills = Vec::new();
    for (skill_slug, skill_md) in &pack.skills {
        let rel = format!("{}/{skill_slug}/SKILL.md", loaded.surface.skill_dir);
        candidate.insert(rel.clone(), skill_md.clone());
        let target = ws.join(".epicradle").join(&rel);
        ensure_no_symlinks(ws, &target)?;
        match fs::read(&target) {
            Ok(existing) if existing == skill_md.as_bytes() => {}
            Ok(_) if !options.overwrite_existing_skills => {
                return Err(RuntimeError::InvalidInput(format!(
                    "skill `{skill_slug}` already exists at `.epicradle/{rel}` with different content; remove it or install with overwrite enabled"
                )));
            }
            Ok(_) => planned.push((target, skill_md.clone())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                planned.push((target, skill_md.clone()));
            }
            Err(e) => return Err(RuntimeError::Tool(e.to_string())),
        }
        installed_skills.push(skill_slug.clone());
    }
    let added_triggers = autotrigger(&loaded.surface, &mut candidate);
    if !added_triggers.is_empty()
        && let Some(guardrails) = candidate.get(&loaded.surface.autotrigger_file)
    {
        let g_path = ws.join(".epicradle").join(&loaded.surface.autotrigger_file);
        ensure_no_symlinks(ws, &g_path)?;
        planned.push((g_path, guardrails.to_string()));
    }
    let permissions_path = pack_permissions_path(ws, &pack.crewmate.slug);
    ensure_no_symlinks(ws, &permissions_path)?;
    let permissions_json = serde_json::to_string_pretty(&pack.permissions)
        .map_err(|e| RuntimeError::Tool(e.to_string()))?;
    planned.push((permissions_path, permissions_json));

    for (target, body) in &planned {
        write_installed_file(ws, target, body)?;
    }

    kernel.reload_workspace_harness()?;

    let crewmate = match kernel.get_crewmate(pack.crewmate.slug.clone()).await? {
        Some(existing) => existing,
        None => kernel.register_crewmate(pack.crewmate.clone()).await?,
    };

    let existing_schedules = kernel.list_schedules(None).await?;
    let mut registered_schedules = Vec::new();
    for sched in &pack.schedules {
        if existing_schedules.iter().any(|s| s.slug == sched.slug) {
            registered_schedules.push(sched.slug.clone());
            continue;
        }
        let mut bound = sched.clone();
        if bound.crewmate_id.is_none() {
            bound.crewmate_id = Some(crewmate.id);
        }
        let rec = kernel.register_schedule(bound, None).await?;
        registered_schedules.push(rec.slug);
    }

    Ok(PackInstallResult {
        slug: pack.slug.clone(),
        crewmate,
        installed_skills,
        registered_schedules,
        inspection,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symlinks_on_the_install_path_are_refused() {
        let ws = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(ws.path().join(".epicradle")).unwrap();
        std::os::unix::fs::symlink(outside.path(), ws.path().join(".epicradle/skills")).unwrap();
        let target = ws.path().join(".epicradle/skills/x/SKILL.md");
        assert!(ensure_no_symlinks(ws.path(), &target).is_err());
        assert!(write_installed_file(ws.path(), &target, "body").is_err());
        assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);

        let clean = ws.path().join(".epicradle/other/x/SKILL.md");
        write_installed_file(ws.path(), &clean, "body").unwrap();
        assert_eq!(std::fs::read_to_string(clean).unwrap(), "body");
    }

    #[test]
    fn network_predicates_are_recognized() {
        assert!(predicate_uses_network("curl -s https://x"));
        assert!(predicate_uses_network("git fetch origin && git status"));
        assert!(predicate_uses_network("/usr/bin/wget x"));
        assert!(!predicate_uses_network("git status --porcelain"));
        assert!(!predicate_uses_network("git log -n 1 --oneline"));
    }
}
