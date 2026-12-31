//! Offline inspection of workspace extensions. Never construct a launcher here.

use std::path::Path;

use color_eyre::eyre::{Result, bail};
use epicradle_plugin::{PluginListEntry, PluginStatus, discover_workspace};
use epicradle_policy::TrustStore;

pub fn inventory(workspace: &Path, trusted: bool) -> Vec<PluginListEntry> {
    discover_workspace(workspace, trusted)
        .iter()
        .map(epicradle_plugin::DiscoveredPlugin::to_entry)
        .collect()
}

pub fn invalid_count(entries: &[PluginListEntry]) -> usize {
    entries
        .iter()
        .filter(|e| matches!(e.status, PluginStatus::Invalid { .. }))
        .count()
}

pub fn command(workspace: &Path, data_dir: &Path, json: bool, check: bool) -> Result<()> {
    let trust = TrustStore::open(data_dir)?.status(workspace);
    let entries = inventory(workspace, trust.is_trusted());
    let invalid = invalid_count(&entries);
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "workspace_trusted": trust.is_trusted(), "trust_note": trust.note(),
                "inspection_only": true, "invalid": invalid, "plugins": entries,
            }))?
        );
    } else {
        println!("Workspace plugins · inspection only · no code started");
        if let Some(note) = trust.note() {
            println!("{}", note.escape_debug());
        }
        if entries.is_empty() {
            println!("No manifests found. Put plugin.toml in .epicradle/plugins/<name>/.");
        }
        for entry in entries {
            let state = match &entry.status {
                PluginStatus::Active => "valid · workspace trusted".to_owned(),
                PluginStatus::AwaitingTrust => "valid · awaiting workspace trust".to_owned(),
                PluginStatus::Invalid { reason } => format!("invalid · {reason}"),
                _ => "unknown".to_owned(),
            };
            println!(
                "{}  {}  {}",
                entry.id.escape_debug(),
                entry.version.escape_debug(),
                state.escape_debug()
            );
            println!("  {}", entry.path.escape_debug());
            if let Some(runtime) = entry.runtime {
                println!(
                    "  {} · provides {}",
                    runtime.as_str(),
                    entry.provides.join(", ").escape_debug()
                );
                let requested = if entry.capabilities.is_empty() {
                    "none".into()
                } else {
                    entry.capabilities.join(", ")
                };
                println!("  Requested permissions · {}", requested.escape_debug());
            }
        }
    }
    if check && invalid > 0 {
        bail!("{invalid} invalid workspace plugin entries");
    }
    Ok(())
}
