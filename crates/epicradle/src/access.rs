//! `epicradle sandbox`: see and change which folders sandboxed commands may write to.
//!
//! A build writes outside the project (cargo's download cache, npm's cache). The sandbox stops
//! that until the user allows it, and this is where they do so: by toolchain preset
//! (`epicradle sandbox allow rust`) or by folder, for every project (the global config) or for one
//! project (its `.epicradle/config.json`, which counts only while the workspace is trusted).

use std::path::Path;

use clap::Subcommand;
use color_eyre::eyre::{Result, bail, eyre};
use epicradle_policy::{PolicyEngine, TrustStore};
use epicradle_runtime::folder_access::{FolderGrants, resolve_grant_folder};
use epicradle_runtime::sandbox_access::{SandboxAccess, SandboxPolicy};
use epicradle_sandbox::access::{
    Origin, PRESETS, detect, expand, preset, resolve_for_user, valid_custom_name,
};
use epicradle_types::{EpiCradleSettings, SandboxSettings, SessionId};
use serde_json::json;

use super::Cli;

#[derive(Debug, Subcommand)]
pub enum SandboxAction {
    /// List local provider types and the separate `OpenShell` worker integration.
    Providers,
    /// Inspect the active launcher's declared capabilities without launching a test command.
    Capabilities,
    /// Test launch, workspace writes and read-only enforcement with disposable input.
    Doctor,
    /// Preview or run a disposable `OpenShell` worker with no project mount.
    #[command(name = "openshell")]
    OpenShell {
        /// Registered gateway name. Required with --image.
        #[arg(long, requires = "image")]
        gateway: Option<String>,
        /// Linux image pinned by its SHA-256 hash. Required with --gateway.
        #[arg(long, requires = "gateway")]
        image: Option<String>,
        /// Absolute path to the trusted `OpenShell` CLI for --check or --run.
        #[arg(long)]
        executable: Option<std::path::PathBuf>,
        /// Lint the policy offline, without a gateway.
        #[arg(long, requires = "executable", conflicts_with_all = ["run", "gateway", "image"])]
        check: bool,
        /// Command inside the pinned image, after --. Omit for the fixed smoke test.
        #[arg(last = true, requires_all = ["gateway","image"])]
        command: Vec<String>,
        /// Create a disposable worker and verify its removal.
        #[arg(long, requires_all = ["gateway", "image", "executable"])]
        run: bool,
    },
    /// Show configured file reads and command writes after trust and policy checks.
    List {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Preview project cache access using manifest filenames, including nested projects.
    Suggest {
        /// Include evidence, trust, cache paths and policy decisions in JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show cache paths, reference config locations and tradeoffs.
    Presets {
        /// Show just this preset.
        name: Option<String>,
        /// Include custom definitions from the project instead of the global file.
        #[arg(long)]
        project: bool,
        /// Print preset names, paths and cautions as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Allow writes to a preset or folder. Use --read-only for file-tool reads.
    Allow {
        /// Preset names or folders (`~` and relative paths work; a relative path starts at the workspace).
        #[arg(required_unless_present = "detected", num_args = 1..)]
        targets: Vec<String>,
        /// Save the built-in presets found by sandbox suggest. Requires --project.
        #[arg(long, requires = "project", conflicts_with_all = ["targets", "read_only"])]
        detected: bool,
        /// Only for this project: written to its `.epicradle/config.json`. Without it, for every project.
        #[arg(long)]
        project: bool,
        /// File-tool reads only. Independent of command writes. Takes folders, not presets.
        #[arg(long)]
        read_only: bool,
    },
    /// Remove a setting. Other presets, folders and chat grants are independent.
    Remove {
        /// Preset names or folders, as written to the file.
        #[arg(required = true, num_args = 1..)]
        targets: Vec<String>,
        /// Take it from this project's file instead of the global one.
        #[arg(long)]
        project: bool,
        /// File-tool reads only. Independent of command writes. Takes folders, not presets.
        #[arg(long)]
        read_only: bool,
    },
}

pub async fn select_provider(cli: &Cli, workspace: &Path) -> Result<()> {
    use epicradle_sandbox::runner::provider::{self, External, Srt};
    if cli.sandbox.is_none() && cli.sandbox_executable.is_none() && cli.sandbox_domain.is_empty() {
        return Ok(());
    }
    if cli.attach.is_some() {
        bail!("Select the sandbox on the daemon host, not on an attached client.");
    }
    let name = cli.sandbox.as_deref().unwrap_or("native");
    if name != "srt" && !cli.sandbox_domain.is_empty() {
        bail!("--sandbox-domain requires --sandbox srt");
    }
    if name == "native" {
        if cli.sandbox_executable.is_some() {
            bail!("--sandbox-executable requires --sandbox srt or --sandbox external");
        }
        return Ok(());
    }
    let path = cli
        .sandbox_executable
        .as_deref()
        .ok_or_else(|| eyre!("--sandbox {name} requires --sandbox-executable"))?;
    if !path.is_absolute() || path.canonicalize()?.starts_with(workspace) {
        bail!("Use a trusted absolute provider path outside the workspace");
    }
    match name {
        "external" => provider::install(External::connect(path).await?)?,
        "srt" => provider::install(Srt::new(path, cli.sandbox_domain.clone())?)?,
        _ => bail!("Unknown sandbox provider"),
    }
    if !matches!(
        cli.command,
        Some(super::Commands::Doctor { .. } | super::Commands::Sandbox { .. })
    ) {
        epicradle_sandbox::probe_sandbox().await?;
    }
    Ok(())
}

pub async fn command(
    cli: &Cli,
    workspace: &Path,
    data_dir: &Path,
    action: &SandboxAction,
) -> Result<()> {
    if cli.attach.is_some() {
        bail!(
            "`epicradle sandbox` edits config files of this machine. Run it on the machine that runs the daemon."
        );
    }
    match action {
        SandboxAction::Providers => {
            println!(
                "native    Local Seatbelt or bubblewrap (default)
srt       Anthropic Sandbox Runtime
external  Operator executable, protocol v1
openshell Separate disposable worker, via sandbox openshell"
            );
            Ok(())
        }
        SandboxAction::Capabilities => {
            let provider = epicradle_sandbox::runner::provider::active_provider();
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "backend":provider.backend(),
                    "capabilities":provider.capabilities(),
                    "network_limit":provider.network_limit(),
                }))?
            );
            Ok(())
        }
        SandboxAction::Doctor => {
            epicradle_sandbox::probe_sandbox().await?;
            println!("Sandbox launch, workspace writes and read-only checks passed.");
            Ok(())
        }
        SandboxAction::OpenShell {
            gateway,
            image,
            executable,
            check,
            command,
            run,
        } => {
            use epicradle_sandbox::runner::openshell::{self, Pilot};
            if *check {
                openshell::check_policy(
                    executable
                        .as_deref()
                        .ok_or_else(|| eyre!("missing --executable"))?,
                )
                .await?;
                println!("OpenShell policy passed offline validation. No worker started.");
                return Ok(());
            }
            let pilot = gateway
                .as_deref()
                .zip(image.as_deref())
                .map(|(gateway, image)| Pilot::new(gateway, image)?.with_command(command))
                .transpose()?;
            if *run {
                let pilot = pilot.ok_or_else(|| eyre!("missing --gateway and --image"))?;
                eprintln!("Requesting OpenShell worker {}", pilot.name());
                let output = pilot
                    .run(
                        executable
                            .as_deref()
                            .ok_or_else(|| eyre!("missing --executable"))?,
                    )
                    .await?;
                if command.is_empty() {
                    println!(
                        "OpenShell fixture passed. No worker with the pilot label remains listed."
                    );
                } else {
                    println!(
                        "{}",
                        serde_json::to_string(
                            &json!({"worker":pilot.name(),"stdout":output,"removed":true})
                        )?
                    );
                }
            } else {
                let policy: serde_json::Value = serde_json::from_str(openshell::POLICY)?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "policy": policy, "argv": pilot.as_ref().map(Pilot::arguments), "preview": true
                    }))?
                );
            }
            Ok(())
        }
        SandboxAction::List { json } => list(cli, workspace, data_dir, *json),
        SandboxAction::Suggest { json } => suggest(cli, workspace, data_dir, *json),
        SandboxAction::Presets {
            name,
            project,
            json,
        } => presets(workspace, data_dir, name.as_deref(), *project, *json),
        SandboxAction::Allow {
            targets,
            detected,
            project,
            read_only,
        } => {
            let names;
            let targets = if *detected {
                let scan = detect(workspace, true);
                if scan.incomplete {
                    bail!(
                        "Incomplete workspace scan. Review `epicradle sandbox suggest` and allow specific presets by name."
                    );
                }
                if scan.matches.is_empty() {
                    bail!(
                        "No recognized manifests found. Choose a preset with `epicradle sandbox presets`."
                    );
                }
                names = scan
                    .matches
                    .keys()
                    .map(|name| (*name).to_owned())
                    .collect::<Vec<_>>();
                &names
            } else {
                targets
            };
            change(
                workspace,
                data_dir,
                targets,
                *project,
                *read_only,
                Change::Allow,
            )
        }
        SandboxAction::Remove {
            targets,
            project,
            read_only,
        } => change(
            workspace,
            data_dir,
            targets,
            *project,
            *read_only,
            Change::Remove,
        ),
    }
}

fn presets(
    workspace: &Path,
    data_dir: &Path,
    name: Option<&str>,
    project: bool,
    json: bool,
) -> Result<()> {
    let name = name.map(str::trim);
    let file = if project {
        EpiCradleSettings::workspace_path(workspace)
    } else {
        EpiCradleSettings::global_path(data_dir)
    };
    let settings = EpiCradleSettings::load_file(&file)
        .map_err(|e| eyre!(e))?
        .sandbox;
    let mut items = Vec::new();
    if !json {
        println!(
            "Allow a built-in preset for one project with `epicradle sandbox allow <name> --project`. Config locations are for reference only.\n"
        );
    }
    for p in PRESETS.iter().filter(|p| name.is_none_or(|n| p.name == n)) {
        if json {
            items.push(serde_json::to_value(p)?);
        } else {
            println!("  {:<8} {}", p.name, p.summary);
            for cache in p.caches {
                let (variables, defaults) =
                    cache.split_at(cache.partition_point(|path| path.starts_with('$')));
                if !variables.is_empty() {
                    println!("    Override  {}", variables.join(" or "));
                }
                if !defaults.is_empty() {
                    println!("    Cache     {}", defaults.join(", "));
                }
            }
            println!("    Config    {}", p.config.join(", "));
            println!("    Match     {}", p.manifests.join(", "));
            println!("    {}\n", p.caution);
        }
    }
    for (key, folders) in &settings.custom_presets {
        if !valid_custom_name(key) || name.is_some_and(|n| n != key) {
            continue;
        }
        if json {
            items.push(json!({
                "name": key, "paths": folders, "custom": true, "file": file,
                "summary": "Custom command-write directories",
                "caution": "Review every directory before allowing shared writes.",
                "manifests": [], "config": [], "caches": folders.iter().map(std::slice::from_ref).collect::<Vec<_>>(),
            }));
        } else {
            let flag = if project { " --project" } else { "" };
            println!("  {key}    Custom preset from {}", file.display());
            println!("    Enable    epicradle sandbox allow {key}{flag}");
            for folder in folders {
                println!("    Folder  {folder:?}");
            }
        }
    }
    if let Some(name) = name
        && preset(name).is_none()
        && !(valid_custom_name(name) && settings.custom_presets.contains_key(name))
    {
        bail!("Unknown preset {name:?}. Check `epicradle sandbox presets` and the selected scope.");
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&items)?);
    }
    Ok(())
}

fn policy_engine(
    cli: &Cli,
    workspace: &Path,
    data_dir: &Path,
    trusted: bool,
) -> Result<PolicyEngine> {
    let mut engine = PolicyEngine::default();
    super::load_cli_bundle(cli, data_dir, &mut engine)?;
    engine.load_user_policy(&data_dir.join("policy.cedar"))?;
    engine.reload_workspace_policy(workspace, trusted)?;
    Ok(engine)
}

fn suggest(cli: &Cli, workspace: &Path, data_dir: &Path, json: bool) -> Result<()> {
    let scan = detect(workspace, true);
    let trusted = TrustStore::open(data_dir)?.status(workspace).is_trusted();
    let engine = policy_engine(cli, workspace, data_dir, trusted)?;
    let project = SandboxSettings {
        presets: scan.matches.keys().map(|s| (*s).to_owned()).collect(),
        ..SandboxSettings::default()
    };
    let mut preview = resolve_for_user(&[(Origin::Project, &project)]);
    let candidates = preview.roots.clone();
    if !trusted {
        preview.roots.clear();
    }
    let denied = SandboxPolicy {
        engine: &engine,
        trusted,
        tainted: false,
        plan_mode: cli.plan,
    }
    .filter(&mut preview, &mut Vec::new());
    if json {
        let doc = json!({
            "workspace": workspace,
            "workspace_trusted": trusted,
            "plan_mode": cli.plan,
            "enterprise_locked": engine.is_locked(),
            "matches": scan.matches,
            "incomplete": scan.incomplete,
            "candidates": candidates,
            "roots": preview.roots,
            "problems": preview.problems,
            "denied": denied,
        });
        println!("{}", serde_json::to_string_pretty(&doc)?);
        return Ok(());
    }
    println!("Suggested project presets (preview only)");
    for (name, paths) in &scan.matches {
        let evidence = paths
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>();
        println!("  {name:<8} {}", evidence.join(", "));
        if let Some(found) = preset(name) {
            println!("           {}", found.caution);
        }
    }
    if !trusted {
        println!("Project settings are inactive until you review and trust this workspace.");
    }
    for root in &candidates {
        let status = if !trusted {
            "needs trust"
        } else if preview.roots.contains(root) {
            "write"
        } else {
            "denied"
        };
        println!("  {status:<12} {}  ({})", root.path.display(), root.source);
    }
    for problem in &preview.problems {
        println!("  {problem}");
    }
    if scan.incomplete {
        println!(
            "The scan reached a limit or could not read some entries. Allow specific presets by name."
        );
    } else if scan.matches.is_empty() {
        println!("No recognized manifests found. Run `epicradle sandbox presets` for the catalog.");
    } else {
        println!(
            "Save these names with `epicradle sandbox allow {} --project`.",
            project.presets.join(" ")
        );
    }
    Ok(())
}

fn list(cli: &Cli, workspace: &Path, data_dir: &Path, json: bool) -> Result<()> {
    EpiCradleSettings::load_file(&EpiCradleSettings::global_path(data_dir))
        .map_err(|e| eyre!(e))?;
    let project = EpiCradleSettings::load_file(&EpiCradleSettings::workspace_path(workspace))
        .map_err(|e| eyre!(e))?
        .sandbox;
    let (status, approved) = TrustStore::open(data_dir)?.status_with_sandbox(workspace);
    let trusted = status.is_trusted();
    let engine = policy_engine(cli, workspace, data_dir, trusted)?;
    let mut access = SandboxAccess::default();
    access.load(data_dir, workspace);
    let (mut resolved, auto_presets) = access.resolve(&approved);
    let mut folders = FolderGrants::default();
    folders.load(data_dir, workspace);
    let mut grants: Vec<_> = folders
        .standing(SessionId::new())
        .into_iter()
        .map(|(grant, _)| grant)
        .collect();
    let denied = SandboxPolicy {
        engine: &engine,
        trusted,
        tainted: false,
        plan_mode: cli.plan,
    }
    .filter(&mut resolved, &mut grants);
    let granted: Vec<_> = grants.iter().filter(|g| g.write).map(|g| &g.path).collect();
    if json {
        let doc = json!({
            "workspace": workspace,
            "workspace_trusted": trusted,
            "trust_note": status.note(),
            "auto_presets": auto_presets,
            "enterprise_locked": engine.is_locked(),
            "plan_mode": cli.plan,
            "denied": denied,
            "grants": grants,
            "roots": resolved.roots,
            "problems": resolved.problems,
            "project_settings_ignored": !trusted && !project.is_empty(),
            "granted_folders": granted,
        });
        println!("{}", serde_json::to_string_pretty(&doc)?);
        return Ok(());
    }
    println!("Extra folders for a new chat");
    if !auto_presets.is_empty() {
        println!(
            "  Auto-selected sandbox presets: {}",
            auto_presets.join(", ")
        );
    }
    if cli.plan {
        println!("  Plan mode disables command writes.");
    }
    if engine.is_locked() {
        println!("  A locked policy bundle controls access.");
    }
    if resolved.roots.is_empty() && grants.is_empty() {
        println!("  No extra folders.");
    }
    for root in &resolved.roots {
        let scope = match root.origin {
            Origin::Global => "every project",
            Origin::Project => "this project",
        };
        let mode = if root.write {
            "command write"
        } else {
            "file read"
        };
        println!(
            "  {mode:<15} {}  {} ({scope})",
            root.path.display(),
            root.source
        );
    }
    for grant in grants {
        let mode = if grant.write {
            "read + write"
        } else {
            "file read"
        };
        println!("  {mode:<15} {}  (persistent grant)", grant.path.display());
    }
    if let Some(note) = status.note() {
        println!("{note}");
    }
    if !trusted && !project.is_empty() {
        println!(
            "\nThis project's .epicradle/config.json lists allowances, but the workspace is not trusted, so they do not apply. Review the file before trusting this project."
        );
    }
    for problem in &resolved.problems {
        println!("\nLeft out: {problem}");
    }
    println!(
        "\nUse `epicradle sandbox presets` for toolchain caches or `epicradle sandbox allow --help` for individual folders."
    );
    Ok(())
}

#[derive(Clone, Copy)]
enum Change {
    Allow,
    Remove,
}

impl Change {
    fn apply(
        self,
        list: &mut Vec<String>,
        target: &str,
        file: &Path,
        matches: impl Fn(&str) -> bool,
    ) -> Result<(), String> {
        let exists = list.iter().any(|entry| matches(entry));
        match self {
            Self::Allow if !exists => list.push(target.to_owned()),
            Self::Allow => {}
            Self::Remove if exists => list.retain(|entry| !matches(entry)),
            Self::Remove => {
                return Err(format!(
                    "No matching setting for {target} in {}. Check scope, --read-only and presets with `epicradle sandbox list`.",
                    file.display()
                ));
            }
        }
        Ok(())
    }
}

fn change(
    workspace: &Path,
    data_dir: &Path,
    targets: &[String],
    project: bool,
    read_only: bool,
    kind: Change,
) -> Result<()> {
    let file = if project {
        EpiCradleSettings::workspace_path(workspace)
    } else {
        EpiCradleSettings::global_path(data_dir)
    };
    let home = std::env::home_dir();
    let mut presets: Vec<String> = Vec::new();
    let mut roots: Vec<String> = Vec::new();
    // A project file is part of what the trust record covers. If the person had trusted this
    // workspace, writing the file must not make them trust it again for their own change.
    if project {
        if let (Ok(config_dir), Ok(global_dir)) = (
            workspace.join(".epicradle").canonicalize(),
            data_dir.canonicalize(),
        ) && config_dir == global_dir
        {
            bail!(
                "This project's config is also the global config. Select a separate project directory for --project."
            );
        }
        for path in [workspace.join(".epicradle"), file.clone()] {
            if path.is_symlink() {
                bail!("Project config must be inside this workspace without symlinks.");
            }
        }
    }
    let mut trust = project.then(|| TrustStore::open(data_dir)).transpose()?;
    let approval = trust.as_ref().map(|t| t.status_with_sandbox(workspace));
    let was_trusted = approval
        .as_ref()
        .is_some_and(|(status, _)| status.is_trusted());
    let key = |raw: &str| {
        let path = expand(raw, home.as_deref()).unwrap_or_else(|| workspace.join(raw));
        let canonical = path.canonicalize().unwrap_or(path);
        portable(&canonical, home.as_deref())
    };
    let edit = |settings: &mut EpiCradleSettings| {
        // Resolve custom names in the same locked settings snapshot we edit.
        for target in targets {
            let name = target.trim();
            if preset(name).is_some()
                || (valid_custom_name(name) && settings.sandbox.custom_presets.contains_key(name))
                || (matches!(kind, Change::Remove)
                    && settings.sandbox.presets.iter().any(|p| p.trim() == name))
            {
                if read_only {
                    return Err("Cache presets are for command writes. Use --read-only with an explicit folder.".into());
                }
                presets.push(name.to_owned());
                continue;
            }
            match kind {
                Change::Allow => {
                    let expanded = expand(target, home.as_deref());
                    if target.starts_with('$') && expanded.is_none() {
                        return Err(format!("Cannot expand {target} to an absolute folder."));
                    }
                    let path = expanded.as_deref().and_then(Path::to_str).unwrap_or(target);
                    let folder = resolve_grant_folder(workspace, path, !read_only)
                        .map_err(|why| format!("{target}: {why}"))?;
                    roots.push(portable(&folder, home.as_deref()));
                }
                Change::Remove => roots.push(target.clone()),
            }
        }
        for name in &presets {
            let sandbox = &mut settings.sandbox;
            if matches!(kind, Change::Allow) {
                sandbox.excluded_presets.retain(|p| p.trim() != name);
            } else if approval
                .as_ref()
                .is_some_and(|(_, a)| a.auto_presets.contains(name))
                && !sandbox.excluded_presets.iter().any(|p| p.trim() == name)
            {
                sandbox.excluded_presets.push(name.clone());
                sandbox.presets.retain(|p| p.trim() != name);
                continue;
            }
            kind.apply(&mut sandbox.presets, name, &file, |p| p.trim() == name)?;
        }
        let list = if read_only {
            &mut settings.sandbox.read_roots
        } else {
            &mut settings.sandbox.write_roots
        };
        for root in &roots {
            let wanted = key(root);
            kind.apply(list, root, &file, |entry| {
                entry == root || key(entry) == wanted
            })?;
        }
        Ok(())
    };
    EpiCradleSettings::update_file_observed(&file, edit, |before, after| {
        if was_trusted && let Some(trust) = &mut trust {
            trust
                .record_config_edit(workspace, before, after)
                .map_err(|e| format!("Config saved, but trust could not be preserved. {e}"))?;
        }
        Ok(())
    })
    .map_err(|e| eyre!(e))?;
    let scope = if project {
        "this project"
    } else {
        "every project"
    };
    let verb = match kind {
        Change::Allow => "Allowed",
        Change::Remove => "Removed",
    };
    for name in &presets {
        if let Some(found) = preset(name) {
            println!("{verb} preset `{name}` for {scope}: {}.", found.summary);
            if matches!(kind, Change::Allow) {
                println!("  Note: {}", found.caution);
            }
        } else {
            println!("{verb} custom preset {name:?} for {scope}.");
        }
    }
    for root in &roots {
        let access = if read_only {
            "file reads in"
        } else {
            "command writes in"
        };
        println!("{verb} {access} {root} for {scope}.");
    }
    println!(
        "Saved in {}. A chat that is already running uses it on its next command.",
        file.display()
    );
    if matches!(kind, Change::Allow) && project && !was_trusted {
        println!(
            "This project's allowances apply only while the workspace is trusted (the file comes from the repository)."
        );
    }
    println!(
        "Check effective access with `epicradle sandbox list`. Other settings and grants can still apply."
    );
    Ok(())
}

/// `path` as `~/…` when it is under `home`, so the setting works on another machine.
fn portable(path: &Path, home: Option<&Path>) -> String {
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    if let Some(home) = home {
        for base in [home.to_path_buf(), canon(home)] {
            if let Ok(rest) = path.strip_prefix(&base) {
                return format!("~/{}", rest.display());
            }
        }
    }
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_under_home_is_written_with_a_tilde() {
        let home = Path::new("/Users/me");
        assert_eq!(
            portable(Path::new("/Users/me/.cache/x"), Some(home)),
            "~/.cache/x"
        );
        assert_eq!(
            portable(Path::new("/opt/shared"), Some(home)),
            "/opt/shared"
        );
        assert_eq!(portable(Path::new("/Users/me/a"), None), "/Users/me/a");
    }
}
