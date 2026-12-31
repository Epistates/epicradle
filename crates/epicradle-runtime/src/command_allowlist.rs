//! Shell command prefixes the user allowed for good on a workspace (`ls`, `cargo test`).
//!
//! A command is approved when every command in it (each link of a pipeline or chain) starts with
//! an approved prefix. The list lives in `<data_dir>/command_allowlist.json`, kept per workspace.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::folder_access::{FileStamp, file_stamp};

/// File in the data directory that keeps the list.
pub const ALLOWLIST_FILE: &str = "command_allowlist.json";

#[derive(Debug, Default, Serialize, Deserialize)]
struct AllowlistFile {
    #[serde(default)]
    workspaces: BTreeMap<PathBuf, BTreeSet<String>>,
}

/// The prefixes allowed for good on the workspace this kernel serves.
#[derive(Debug, Default)]
pub struct CommandAllowlist {
    prefixes: BTreeSet<String>,
    /// Where the list of `workspace` is kept, when it is kept at all.
    store: Option<(PathBuf, PathBuf)>,
    /// The file as this process last read or wrote it.
    stamp: FileStamp,
}

/// The prefix `raw` stands for: what the approval prompt itself would have remembered for
/// that command (`cargo test --release` is `cargo test`). Only a plain command qualifies, so
/// nothing can be allowed for good here that a prompt could not offer.
///
/// # Errors
/// Returns a sentence saying why `raw` cannot be allowed for good.
pub fn normalize_prefix(raw: &str) -> Result<String, String> {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return Err("Name the command to allow, for example `cargo test`.".into());
    }
    epicradle_policy::extract_safe_command_prefix(&collapsed).ok_or_else(|| {
        format!(
            "`{collapsed}` cannot be allowed for good. Only a plain command can: no redirects, substitutions, variables, wrappers, interpreters, network or destructive tools. A tool such as git or cargo needs its subcommand (`cargo test`). Any other command still asks each time."
        )
    })
}

impl CommandAllowlist {
    /// Loads the prefixes of `workspace` from `<data_dir>/command_allowlist.json`. A missing or
    /// unreadable file means an empty list.
    pub fn load(&mut self, data_dir: &Path, workspace: &Path) {
        let file = data_dir.join(ALLOWLIST_FILE);
        let key = fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
        self.prefixes = read_file(&file).workspaces.remove(&key).unwrap_or_default();
        self.stamp = file_stamp(&file);
        self.store = Some((file, key));
    }

    /// Reads the list again when another process changed the file since this one last looked,
    /// so `epicradle grants add command` takes effect in a running chat.
    pub fn refresh(&mut self) {
        let Some((file, key)) = self.store.clone() else {
            return;
        };
        let stamp = file_stamp(&file);
        if stamp == self.stamp {
            return;
        }
        self.prefixes = read_file(&file).workspaces.remove(&key).unwrap_or_default();
        self.stamp = stamp;
    }

    /// True when `prefix` was allowed for good.
    #[must_use]
    pub fn contains(&mut self, prefix: &str) -> bool {
        self.refresh();
        self.prefixes.contains(prefix)
    }

    /// Allows `prefix` for good and saves the list.
    ///
    /// # Errors
    /// Returns the I/O error when the list could not be saved. The prefix holds until the process
    /// ends.
    pub fn add(&mut self, prefix: &str) -> io::Result<()> {
        self.refresh();
        if self.prefixes.insert(prefix.to_owned()) {
            self.save()?;
        }
        Ok(())
    }

    /// Takes `prefix` off the list. Returns whether it was on it.
    ///
    /// # Errors
    /// Returns the I/O error when the change could not be saved.
    pub fn remove(&mut self, prefix: &str) -> io::Result<bool> {
        self.refresh();
        let removed = self.prefixes.remove(prefix);
        if removed {
            self.save()?;
        }
        Ok(removed)
    }

    /// The allowed prefixes, in order.
    #[must_use]
    pub fn list(&mut self) -> Vec<String> {
        self.refresh();
        self.prefixes.iter().cloned().collect()
    }

    fn save(&mut self) -> io::Result<()> {
        let Some((file, key)) = self.store.clone() else {
            return Ok(());
        };
        let mut doc = read_file(&file);
        if self.prefixes.is_empty() {
            doc.workspaces.remove(&key);
        } else {
            doc.workspaces.insert(key, self.prefixes.clone());
        }
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(&doc).map_err(io::Error::other)?;
        let tmp = file.with_extension("json.tmp");
        fs::write(&tmp, json)?;
        fs::rename(&tmp, &file)?;
        self.stamp = file_stamp(&file);
        Ok(())
    }
}

fn read_file(file: &Path) -> AllowlistFile {
    fs::read_to_string(file)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes_are_kept_per_workspace_and_reloaded() {
        let data = tempfile::tempdir().unwrap();
        let ws_a = tempfile::tempdir().unwrap();
        let ws_b = tempfile::tempdir().unwrap();

        let mut a = CommandAllowlist::default();
        a.load(data.path(), ws_a.path());
        a.add("ls").unwrap();
        a.add("cargo test").unwrap();
        // Another workspace writing its own list must not erase the first's.
        let mut b = CommandAllowlist::default();
        b.load(data.path(), ws_b.path());
        b.add("echo").unwrap();

        let mut again = CommandAllowlist::default();
        again.load(data.path(), ws_a.path());
        assert_eq!(again.list(), ["cargo test", "ls"]);
        assert!(again.contains("ls") && !again.contains("echo"));
        assert!(again.remove("ls").unwrap());
        assert!(!again.remove("ls").unwrap());

        let mut reloaded = CommandAllowlist::default();
        reloaded.load(data.path(), ws_a.path());
        assert_eq!(reloaded.list(), ["cargo test"]);
        let mut other = CommandAllowlist::default();
        other.load(data.path(), ws_b.path());
        assert_eq!(other.list(), ["echo"]);
    }

    #[test]
    fn an_unsaved_list_still_holds_in_memory() {
        let mut list = CommandAllowlist::default();
        list.add("ls").unwrap();
        assert!(list.contains("ls"));
    }
}

#[cfg(test)]
mod live_tests {
    use super::*;

    #[test]
    fn a_change_made_by_another_process_is_picked_up_and_not_overwritten() {
        let data = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        let mut running = CommandAllowlist::default();
        running.load(data.path(), ws.path());
        running.add("ls").unwrap();

        // `epicradle grants add command` in another terminal.
        let mut cli = CommandAllowlist::default();
        cli.load(data.path(), ws.path());
        cli.add("cargo test").unwrap();

        assert!(
            running.contains("cargo test"),
            "the running chat sees the new prefix without a restart"
        );
        // Writing from the running side keeps the other process's prefix.
        running.add("git status").unwrap();
        let mut check = CommandAllowlist::default();
        check.load(data.path(), ws.path());
        assert_eq!(check.list(), ["cargo test", "git status", "ls"]);
    }

    #[test]
    fn only_what_a_prompt_could_offer_can_be_allowed() {
        assert_eq!(
            normalize_prefix("  cargo   test --release ").unwrap(),
            "cargo test"
        );
        assert_eq!(normalize_prefix("pytest -k foo").unwrap(), "pytest");
        for refused in [
            "",
            "   ",
            "cargo",
            "rm -rf target",
            "curl https://example.com",
            "git push --force",
            "cargo build && rm -rf /",
            "cargo build > out.txt",
            "bash -c ls",
            "FOO=1 cargo test",
        ] {
            assert!(
                normalize_prefix(refused).is_err(),
                "`{refused}` must be refused"
            );
        }
    }
}
