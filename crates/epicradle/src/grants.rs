//! See and change what epiCradle may do on a workspace without asking, without opening a chat.
//!
//! The folders outside the workspace and the commands the person allowed for good are kept in
//! the data directory. A chat that is already running notices a change on its next tool call.

use std::path::Path;

use clap::Subcommand;
use color_eyre::eyre::{Result, bail, eyre};
use epicradle_runtime::command_allowlist::{CommandAllowlist, normalize_prefix};
use epicradle_runtime::folder_access::{
    FolderGrant, FolderGrants, GrantScope, grant_path_to_remove, resolve_grant_folder,
};
use epicradle_types::{SessionId, TurnId};
use serde_json::json;

use super::Cli;

#[derive(Debug, Subcommand)]
pub enum GrantsAction {
    /// List the folders and commands allowed for good on this workspace.
    List {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Allow a folder outside the workspace, or a command, without waiting for a prompt.
    Add {
        #[command(subcommand)]
        what: GrantTarget,
    },
    /// Take an allowed folder or command away. epiCradle asks again the next time it needs it.
    Remove {
        #[command(subcommand)]
        what: GrantTarget,
    },
}

#[derive(Debug, Subcommand)]
pub enum GrantTarget {
    /// A folder outside the workspace. epiCradle's file tools may read it and nothing else: keys, credentials and system folders stay off limits.
    Folder {
        /// The folder (`~` and relative paths work; a relative path starts at the workspace).
        path: String,
        /// Also let shell commands create, change and delete files in it.
        #[arg(long)]
        write: bool,
    },
    /// A plain command such as `cargo check` or `git status`, whatever arguments follow it. Only commands the approval prompt could offer qualify. A command that is risky on its own always asks.
    Command {
        /// The command, for example `cargo test`. Extra arguments are ignored: `cargo test --release` allows `cargo test`.
        #[arg(required = true, num_args = 1.., allow_hyphen_values = true, trailing_var_arg = true)]
        command: Vec<String>,
    },
}

fn describe(path: &Path, write: bool) -> String {
    format!(
        "{} {}",
        if write { "read+write" } else { "read      " },
        path.display()
    )
}

pub fn command(cli: &Cli, workspace: &Path, data_dir: &Path, action: &GrantsAction) -> Result<()> {
    if cli.attach.is_some() {
        bail!(
            "`epicradle grants` edits the files of this machine's data directory. Run it on the machine that runs the daemon, or use /allow in a chat."
        );
    }
    let mut folders = FolderGrants::default();
    folders.load(data_dir, workspace);
    let mut commands = CommandAllowlist::default();
    commands.load(data_dir, workspace);
    // Only the "always" grants are kept on disk. Any chat id lists exactly those.
    let held = SessionId::new();

    match action {
        GrantsAction::List { json } => {
            let folder_list = folders.standing(held);
            let command_list = commands.list();
            if *json {
                let doc = json!({
                    "workspace": workspace,
                    "folders": folder_list
                        .iter()
                        .map(|(g, _)| json!({ "path": g.path, "write": g.write }))
                        .collect::<Vec<_>>(),
                    "commands": command_list,
                });
                println!("{}", serde_json::to_string_pretty(&doc)?);
                return Ok(());
            }
            println!("Allowed for good on {}", workspace.display());
            println!("\nFolders outside the workspace:");
            if folder_list.is_empty() {
                println!("  none. Add one with `epicradle grants add folder <path>`.");
            }
            for (grant, _) in &folder_list {
                println!("  {}", describe(&grant.path, grant.write));
            }
            println!("\nCommands:");
            if command_list.is_empty() {
                println!("  none. Add one with `epicradle grants add command cargo check`.");
            }
            for prefix in &command_list {
                println!("  {prefix}");
            }
        }
        GrantsAction::Add {
            what: GrantTarget::Folder { path, write },
        } => {
            let folder = resolve_grant_folder(workspace, path, *write).map_err(|why| eyre!(why))?;
            folders.add(
                GrantScope::Always,
                held,
                TurnId::new(),
                FolderGrant {
                    path: folder.clone(),
                    write: *write,
                },
            )?;
            println!(
                "Allowed {} {} on this workspace.",
                if *write {
                    "reading and writing in"
                } else {
                    "reading"
                },
                folder.display()
            );
        }
        GrantsAction::Add {
            what: GrantTarget::Command { command },
        } => {
            let typed = command.join(" ");
            let prefix = normalize_prefix(&typed).map_err(|why| eyre!(why))?;
            commands.add(&prefix)?;
            let same = prefix == typed.split_whitespace().collect::<Vec<_>>().join(" ");
            if same {
                println!("Allowed `{prefix}` on this workspace.");
            } else {
                println!("Allowed `{prefix}` (from `{typed}`) on this workspace.");
            }
            println!(
                "Commands that are risky on their own, such as network or destructive ones, still ask."
            );
        }
        GrantsAction::Remove {
            what: GrantTarget::Folder { path, .. },
        } => {
            let folder = grant_path_to_remove(workspace, path);
            // A folder may be held for reading or for writing: take away whichever is there.
            let mut removed = false;
            for write in [false, true] {
                removed |= folders.remove(held, &folder, write, true)?;
            }
            if !removed {
                bail!(
                    "{} is not allowed for good. See `epicradle grants list`.",
                    folder.display()
                );
            }
            println!(
                "{} is no longer allowed. epiCradle will ask again.",
                folder.display()
            );
        }
        GrantsAction::Remove {
            what: GrantTarget::Command { command },
        } => {
            let typed = command.join(" ");
            let collapsed = typed.split_whitespace().collect::<Vec<_>>().join(" ");
            // `cargo test --release` names `cargo test`. A stale entry is matched as typed.
            let prefix = normalize_prefix(&typed).unwrap_or_else(|_| collapsed.clone());
            let removed = commands.remove(&prefix)?
                || (collapsed != prefix && commands.remove(&collapsed)?);
            if !removed {
                bail!("`{prefix}` is not on the list. See `epicradle grants list`.");
            }
            println!("`{prefix}` is no longer allowed. epiCradle will ask again.");
        }
    }
    Ok(())
}
