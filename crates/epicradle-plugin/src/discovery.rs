//! Finding `plugin.toml` files on disk, and listing them.
//!
//! Discovery reads manifests (small, size-bounded TOML) and nothing else. It never starts a
//! plugin. Whether a plugin may run is decided by [`PluginStatus`]: a plugin from the workspace
//! is [`PluginStatus::AwaitingTrust`] until the host says the workspace is trusted. The host
//! computes that with its trust store. epiCradle includes workspace manifests in its trust record.
//! Discovery alone does not install a runtime launcher or grant capabilities.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::manifest::{MANIFEST_FILE, PluginManifest, Provides, RuntimeKind};
use crate::registry::PluginOrigin;

/// Folder under `.epicradle/` (and under the user data folder) that holds plugin folders.
pub const PLUGINS_DIR: &str = "plugins";

/// Most plugin folders examined in one folder.
pub const MAX_PLUGIN_DIRS: usize = 128;

/// Whether a discovered plugin may be started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[non_exhaustive]
pub enum PluginStatus {
    /// Valid, and its origin is allowed to run.
    Active,
    /// Valid, but it lives in a workspace that is not trusted. Nothing of it runs.
    AwaitingTrust,
    /// The manifest could not be read or is not valid.
    Invalid {
        /// What is wrong.
        reason: String,
    },
}

/// One plugin folder found on disk.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct DiscoveredPlugin {
    /// The plugin folder.
    pub dir: PathBuf,
    /// Its `plugin.toml`.
    pub manifest_path: PathBuf,
    /// Where it was found.
    pub origin: PluginOrigin,
    /// The parsed manifest, when it is valid.
    pub manifest: Option<PluginManifest>,
    /// Whether it may run.
    pub status: PluginStatus,
}

impl DiscoveredPlugin {
    /// The id, or the folder name for an invalid manifest.
    #[must_use]
    pub fn label(&self) -> String {
        self.manifest.as_ref().map_or_else(
            || {
                self.dir
                    .file_name()
                    .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
            },
            |m| m.id().to_owned(),
        )
    }

    /// A serializable summary for lists and UIs.
    #[must_use]
    pub fn to_entry(&self) -> PluginListEntry {
        let m = self.manifest.as_ref();
        PluginListEntry {
            id: self.label(),
            name: m.map_or_else(String::new, |m| m.plugin.name.clone()),
            version: m.map_or_else(String::new, |m| m.plugin.version.clone()),
            description: m.map_or_else(String::new, |m| m.plugin.description.clone()),
            origin: self.origin,
            status: self.status.clone(),
            runtime: m.map(|m| m.runtime.kind),
            capabilities: m.map_or_else(Vec::new, |m| {
                m.capabilities
                    .to_set()
                    .iter()
                    .map(ToString::to_string)
                    .collect()
            }),
            provides: m.map_or_else(Vec::new, |m| {
                m.provides
                    .iter()
                    .map(|p| match p {
                        Provides::Tool { name, .. } => format!("tool:{name}"),
                        Provides::Repl { language, .. } => format!("repl:{language}"),
                    })
                    .collect()
            }),
            path: self.dir.display().to_string(),
        }
    }
}

/// A plugin as a list or UI shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PluginListEntry {
    /// Plugin id (or folder name when the manifest is invalid).
    pub id: String,
    /// Display name.
    pub name: String,
    /// Version text.
    pub version: String,
    /// Description.
    pub description: String,
    /// Where it was found.
    pub origin: PluginOrigin,
    /// Whether it may run, and why not.
    pub status: PluginStatus,
    /// Runtime kind, when the manifest is valid.
    pub runtime: Option<RuntimeKind>,
    /// Declared capabilities, as text.
    pub capabilities: Vec<String>,
    /// What it contributes, as `kind:name`.
    pub provides: Vec<String>,
    /// Plugin folder.
    pub path: String,
}

fn invalid(dir: &Path, origin: PluginOrigin, reason: String) -> DiscoveredPlugin {
    DiscoveredPlugin {
        dir: dir.to_owned(),
        manifest_path: dir.join(MANIFEST_FILE),
        origin,
        manifest: None,
        status: PluginStatus::Invalid { reason },
    }
}

/// Looks for plugin folders directly inside `root` (`<root>/<name>/plugin.toml`).
///
/// `origin` says where `root` is. `workspace_trusted` only matters for
/// [`PluginOrigin::Workspace`]: other origins are active when valid. A missing `root` is an empty
/// result. Results are sorted by folder name.
#[must_use]
pub fn discover_in(
    root: &Path,
    origin: PluginOrigin,
    workspace_trusted: bool,
) -> Vec<DiscoveredPlugin> {
    let failure = |err: std::io::Error| vec![invalid(root, origin, err.to_string())];
    match std::fs::symlink_metadata(root) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(err) => return failure(err),
        Ok(meta) if !meta.is_dir() => {
            return vec![invalid(
                root,
                origin,
                "expected a directory without symlinks".into(),
            )];
        }
        Ok(_) => {}
    }
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(err) => return failure(err),
    };
    // Keep only the first folders in lexical order even for very large trees.
    let mut dirs = std::collections::BTreeSet::new();
    let mut skipped = 0;
    for entry in entries {
        let entry = match entry.and_then(|e| Ok((e.file_type()?, e.path()))) {
            Ok((kind, path)) if kind.is_dir() => path,
            Ok(_) => continue,
            Err(err) => return failure(err),
        };
        dirs.insert(entry);
        if dirs.len() > MAX_PLUGIN_DIRS {
            dirs.pop_last();
            skipped += 1;
        }
    }
    let mut found = Vec::new();
    for dir in dirs {
        let manifest_path = dir.join(MANIFEST_FILE);
        if std::fs::symlink_metadata(&manifest_path)
            .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
        {
            continue;
        }
        let (manifest, status) = match PluginManifest::read(&manifest_path) {
            Ok(manifest) => {
                let status = if origin == PluginOrigin::Workspace && !workspace_trusted {
                    PluginStatus::AwaitingTrust
                } else {
                    PluginStatus::Active
                };
                (Some(manifest), status)
            }
            Err(err) => (
                None,
                PluginStatus::Invalid {
                    reason: err.to_string(),
                },
            ),
        };
        found.push(DiscoveredPlugin {
            dir,
            manifest_path,
            origin,
            manifest,
            status,
        });
    }
    let mut counts = std::collections::BTreeMap::new();
    for manifest in found.iter().filter_map(|plugin| plugin.manifest.as_ref()) {
        *counts.entry(manifest.id().to_owned()).or_insert(0) += 1;
    }
    for plugin in &mut found {
        if plugin.manifest.as_ref().is_some_and(|m| counts[m.id()] > 1) {
            plugin.status = PluginStatus::Invalid {
                reason: "duplicate plugin id".into(),
            };
        }
    }
    if skipped > 0 {
        found.push(DiscoveredPlugin {
            dir: root.to_path_buf(),
            manifest_path: root.join("."),
            origin,
            manifest: None,
            status: PluginStatus::Invalid {
                reason: format!(
                    "{skipped} more plugin folders were not examined (limit {MAX_PLUGIN_DIRS})"
                ),
            },
        });
    }
    found
}

/// Plugins of a workspace: `<workspace>/.epicradle/plugins/*/plugin.toml`.
#[must_use]
pub fn discover_workspace(workspace: &Path, workspace_trusted: bool) -> Vec<DiscoveredPlugin> {
    let parent = workspace.join(".epicradle");
    if parent.is_symlink() {
        return vec![invalid(
            &parent,
            PluginOrigin::Workspace,
            "workspace .epicradle directory is a symlink".into(),
        )];
    }
    discover_in(
        &parent.join(PLUGINS_DIR),
        PluginOrigin::Workspace,
        workspace_trusted,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_plugin(root: &Path, name: &str, id: &str) {
        let dir = root.join(".epicradle/plugins").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("plugin.toml"),
            format!(
                "[plugin]\nid = \"{id}\"\nname = \"N\"\nversion = \"1\"\napi_version = 1\n\
                 [runtime]\nkind = \"process\"\ncommand = [\"x\"]\n\
                 [[provides]]\nkind = \"repl\"\nlanguage = \"lua\"\n"
            ),
        )
        .unwrap();
    }

    #[test]
    fn workspace_plugins_wait_for_trust() {
        let ws = tempfile::tempdir().unwrap();
        write_plugin(ws.path(), "lua", "lua");
        let untrusted = discover_workspace(ws.path(), false);
        assert_eq!(untrusted.len(), 1);
        assert_eq!(untrusted[0].status, PluginStatus::AwaitingTrust);
        assert_eq!(untrusted[0].to_entry().provides, vec!["repl:lua"]);
        let trusted = discover_workspace(ws.path(), true);
        assert_eq!(trusted[0].status, PluginStatus::Active);
    }

    #[test]
    fn user_plugins_do_not_depend_on_workspace_trust() {
        let ws = tempfile::tempdir().unwrap();
        write_plugin(ws.path(), "lua", "lua");
        let user = discover_in(
            &ws.path().join(".epicradle/plugins"),
            PluginOrigin::User,
            false,
        );
        assert_eq!(user[0].status, PluginStatus::Active);
    }

    #[test]
    fn invalid_manifests_are_listed_not_started() {
        let ws = tempfile::tempdir().unwrap();
        let dir = ws.path().join(".epicradle/plugins/bad");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("plugin.toml"), "not toml [[[").unwrap();
        let found = discover_workspace(ws.path(), true);
        assert!(matches!(found[0].status, PluginStatus::Invalid { .. }));
        assert_eq!(found[0].label(), "bad");
    }

    #[test]
    fn folders_past_the_limit_are_reported_not_dropped() {
        let ws = tempfile::tempdir().unwrap();
        let root = ws.path().join(".epicradle/plugins");
        for n in 0..MAX_PLUGIN_DIRS + 3 {
            std::fs::create_dir_all(root.join(format!("p{n:04}"))).unwrap();
        }
        let found = discover_workspace(ws.path(), true);
        // None has a manifest, so only the note remains.
        assert_eq!(found.len(), 1);
        let PluginStatus::Invalid { reason } = &found[0].status else {
            panic!("{:?}", found[0].status);
        };
        assert!(reason.starts_with("3 more plugin folders"), "{reason}");
    }

    #[test]
    fn a_missing_folder_is_empty() {
        assert_eq!(
            discover_workspace(Path::new("/definitely/not/here"), true).len(),
            0
        );
    }
}
