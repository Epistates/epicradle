//! `plugin.toml`: the stable on-disk description of an out-of-process, WASM or script plugin.
//!
//! ```toml
//! [plugin]
//! id = "lua-repl"
//! name = "Lua REPL"
//! version = "0.1.0"
//! api_version = 1
//! description = "A Lua backend for the repl tool"
//!
//! [runtime]
//! kind = "process"            # process | wasm | script
//! command = ["lua-repl-host"] # process: argv, run inside the OS sandbox
//! protocol = "jsonl-v1"
//!
//! [capabilities]              # everything defaults to "none"
//! fs_read = ["src/**"]
//! shell = false
//!
//! [[provides]]
//! kind = "repl"
//! language = "lua"
//!
//! [[provides]]
//! kind = "tool"
//! name = "format_sql"
//! description = "Formats SQL"
//! read_only = true
//! ```
//!
//! Unknown keys are rejected: a typo in a capability must not silently drop (or keep) authority.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Read as _;

use crate::capability::{Capability, CapabilitySet};
use crate::error::PluginError;
use crate::registry::PLUGIN_API_VERSION;

/// Largest manifest the host reads.
pub const MAX_MANIFEST_BYTES: u64 = 64 * 1024;

/// File name looked for inside each plugin folder.
pub const MANIFEST_FILE: &str = "plugin.toml";

/// A parsed `plugin.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct PluginManifest {
    /// Identity and version.
    pub plugin: ManifestPlugin,
    /// How to run it.
    pub runtime: ManifestRuntime,
    /// What it needs. Absent means nothing.
    #[serde(default)]
    pub capabilities: ManifestCapabilities,
    /// What it contributes.
    #[serde(default)]
    pub provides: Vec<Provides>,
}

/// The `[plugin]` table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct ManifestPlugin {
    /// Unique id: lowercase letters, digits, `-` and `_`.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Plugin version (free-form, shown in lists).
    pub version: String,
    /// Plugin API generation, [`PLUGIN_API_VERSION`].
    pub api_version: u32,
    /// What it does.
    #[serde(default)]
    pub description: String,
}

/// Which kind of runtime a plugin uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum RuntimeKind {
    /// A subprocess speaking JSON lines on stdin/stdout.
    Process,
    /// A WebAssembly module run by the host.
    Wasm,
    /// A script file run through the harness-script path.
    Script,
}

impl RuntimeKind {
    /// Stable lowercase name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Process => "process",
            Self::Wasm => "wasm",
            Self::Script => "script",
        }
    }
}

/// The `[runtime]` table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct ManifestRuntime {
    /// Runtime kind.
    pub kind: RuntimeKind,
    /// `process`: argv of the subprocess.
    #[serde(default)]
    pub command: Vec<String>,
    /// `wasm`: module path relative to the plugin folder.
    #[serde(default)]
    pub module: Option<String>,
    /// `script`: entry file relative to the plugin folder.
    #[serde(default)]
    pub entry: Option<String>,
    /// Wire protocol name, for example `jsonl-v1`.
    #[serde(default)]
    pub protocol: Option<String>,
}

/// The `[capabilities]` table. Every field defaults to nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct ManifestCapabilities {
    /// Path patterns the plugin reads.
    #[serde(default)]
    pub fs_read: Vec<String>,
    /// Path patterns the plugin writes.
    #[serde(default)]
    pub fs_write: Vec<String>,
    /// Whether it runs shell commands.
    #[serde(default)]
    pub shell: bool,
    /// Remote hosts it reaches.
    #[serde(default)]
    pub net: Vec<String>,
    /// epiCradle tools it calls.
    #[serde(default)]
    pub tools: Vec<String>,
}

impl ManifestCapabilities {
    /// The declared capabilities as a [`CapabilitySet`].
    #[must_use]
    pub fn to_set(&self) -> CapabilitySet {
        let mut set = CapabilitySet::none();
        if !self.fs_read.is_empty() {
            set.insert(Capability::FsRead {
                paths: self.fs_read.clone(),
            });
        }
        if !self.fs_write.is_empty() {
            set.insert(Capability::FsWrite {
                paths: self.fs_write.clone(),
            });
        }
        if self.shell {
            set.insert(Capability::Shell);
        }
        if !self.net.is_empty() {
            set.insert(Capability::Net {
                hosts: self.net.clone(),
            });
        }
        if !self.tools.is_empty() {
            set.insert(Capability::Tools {
                names: self.tools.clone(),
            });
        }
        set
    }
}

/// One `[[provides]]` entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub enum Provides {
    /// A model-facing tool.
    Tool {
        /// Tool name.
        name: String,
        /// Description for the model.
        #[serde(default)]
        description: String,
        /// Whether the tool is read-only (ignored for workspace plugins).
        #[serde(default)]
        read_only: bool,
        /// JSON Schema of the arguments.
        #[serde(default)]
        input_schema: Option<Value>,
    },
    /// A REPL language backend.
    Repl {
        /// Language id the `repl` tool selects it by.
        language: String,
        /// What the backend is.
        #[serde(default)]
        description: String,
    },
}

impl PluginManifest {
    /// Parses and validates manifest text. `path` is only used in error messages.
    pub fn parse(text: &str, path: &Path) -> Result<Self, PluginError> {
        let bad = |reason: String| PluginError::InvalidManifest {
            path: path.to_path_buf(),
            reason,
        };
        let manifest: Self = toml::from_str(text).map_err(|e| bad(e.message().to_owned()))?;
        manifest.validate().map_err(bad)?;
        Ok(manifest)
    }

    /// Reads, bounds-checks and parses a manifest file.
    pub fn read(path: &Path) -> Result<Self, PluginError> {
        let bad = |reason: String| PluginError::InvalidManifest {
            path: path.to_path_buf(),
            reason,
        };
        let meta = std::fs::symlink_metadata(path).map_err(|e| bad(e.to_string()))?;
        if !meta.is_file() {
            return Err(bad("expected a regular manifest without symlinks".into()));
        }
        if meta.len() > MAX_MANIFEST_BYTES {
            return Err(bad(format!("larger than {MAX_MANIFEST_BYTES} bytes")));
        }
        let mut text = String::new();
        std::fs::File::open(path)
            .and_then(|f| f.take(MAX_MANIFEST_BYTES + 1).read_to_string(&mut text))
            .map_err(|e| bad(e.to_string()))?;
        if text.len() as u64 != meta.len() {
            return Err(bad("manifest changed while reading".into()));
        }
        Self::parse(&text, path)
    }

    /// The plugin id.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.plugin.id
    }

    /// The argv of a `process` plugin with `argv[0]` checked for containment. A launcher must
    /// start exactly this and not `runtime.command`.
    ///
    /// - A bare name (`lua-host`) is left for the operating system to find on `PATH`.
    /// - A path with a separator (`./bin/host`) is joined to `dir`, symlinks are resolved, and the
    ///   result must be a file inside `dir`: `..` or a symlink that leaves the folder is refused.
    /// - An absolute path is refused for a plugin from the workspace (a repository should not name
    ///   arbitrary programs); other origins may use one.
    ///
    /// # Errors
    /// [`PluginError::LaunchRefused`] when the manifest is not a `process` plugin or the command
    /// breaks one of the rules above.
    pub fn launch_argv(
        &self,
        dir: &Path,
        origin: crate::registry::PluginOrigin,
    ) -> Result<Vec<String>, PluginError> {
        let refuse = |reason: String| PluginError::LaunchRefused {
            plugin: self.plugin.id.clone(),
            reason,
        };
        if self.runtime.kind != RuntimeKind::Process {
            return Err(refuse(format!(
                "runtime kind `{}` has no command",
                self.runtime.kind.as_str()
            )));
        }
        let program = self
            .runtime
            .command
            .first()
            .filter(|c| !c.trim().is_empty())
            .ok_or_else(|| refuse("runtime.command is empty".into()))?;
        let mut argv = self.runtime.command.clone();
        let named = Path::new(program);
        if named.is_absolute() {
            if origin == crate::registry::PluginOrigin::Workspace {
                return Err(refuse(format!(
                    "runtime.command `{program}` is an absolute path; a workspace plugin names a bare program or a file inside its folder"
                )));
            }
        } else if named.components().count() > 1 || program.starts_with('.') {
            argv[0] = contained_file(dir, named)
                .map_err(|why| refuse(format!("runtime.command `{program}` {why}")))?
                .to_string_lossy()
                .into_owned();
        }
        Ok(argv)
    }

    /// The file a `wasm` (`module`) or `script` (`entry`) plugin runs, resolved and checked to be a
    /// file inside `dir`, so a symlink in the plugin folder cannot point somewhere else.
    ///
    /// # Errors
    /// [`PluginError::LaunchRefused`] when the manifest names no such file or it leaves `dir`.
    pub fn launch_file(&self, dir: &Path) -> Result<PathBuf, PluginError> {
        let refuse = |reason: String| PluginError::LaunchRefused {
            plugin: self.plugin.id.clone(),
            reason,
        };
        let (field, value) = match self.runtime.kind {
            RuntimeKind::Wasm => ("runtime.module", self.runtime.module.as_deref()),
            RuntimeKind::Script => ("runtime.entry", self.runtime.entry.as_deref()),
            RuntimeKind::Process => return Err(refuse("a process plugin has no module".into())),
        };
        let value = value.ok_or_else(|| refuse(format!("{field} is missing")))?;
        contained_file(dir, Path::new(value))
            .map_err(|why| refuse(format!("{field} `{value}` {why}")))
    }

    fn validate(&self) -> Result<(), String> {
        if !is_id(&self.plugin.id) {
            return Err(format!(
                "plugin.id `{}` must be 1-64 characters of a-z, 0-9, `-`, `_`, starting with a letter or digit",
                self.plugin.id
            ));
        }
        if self.plugin.name.trim().is_empty() || self.plugin.version.trim().is_empty() {
            return Err("plugin.name and plugin.version must not be empty".into());
        }
        if self.plugin.api_version != PLUGIN_API_VERSION {
            return Err(format!(
                "plugin.api_version is {}, this host speaks {PLUGIN_API_VERSION}",
                self.plugin.api_version
            ));
        }
        match self.runtime.kind {
            RuntimeKind::Process => {
                if self.runtime.command.is_empty() || self.runtime.command[0].trim().is_empty() {
                    return Err("runtime.command is required for kind = \"process\"".into());
                }
            }
            RuntimeKind::Wasm => check_relative(self.runtime.module.as_deref(), "runtime.module")?,
            RuntimeKind::Script => check_relative(self.runtime.entry.as_deref(), "runtime.entry")?,
        }
        for provided in &self.provides {
            match provided {
                Provides::Tool { name, .. } if !is_tool_name(name) => {
                    return Err(format!("tool name `{name}` must be lowercase snake_case"));
                }
                Provides::Repl { language, .. } if !is_id(language) => {
                    return Err(format!("repl language `{language}` is not a valid id"));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// `dir/relative` with symlinks resolved, when it is a regular file inside `dir`.
fn contained_file(dir: &Path, relative: &Path) -> Result<PathBuf, String> {
    let root = std::fs::canonicalize(dir).map_err(|e| format!("needs a plugin folder: {e}"))?;
    let file = std::fs::canonicalize(root.join(relative))
        .map_err(|e| format!("cannot be resolved: {e}"))?;
    if !file.starts_with(&root) {
        return Err("resolves outside the plugin folder".into());
    }
    if !file.is_file() {
        return Err("is not a file".into());
    }
    Ok(file)
}

fn check_relative(value: Option<&str>, field: &str) -> Result<(), String> {
    let value = value
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| format!("{field} is required for this runtime kind"))?;
    let path = PathBuf::from(value);
    let escapes = path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir));
    if escapes {
        return Err(format!(
            "{field} `{value}` must stay inside the plugin folder"
        ));
    }
    Ok(())
}

fn is_id(text: &str) -> bool {
    let mut chars = text.chars();
    text.len() <= 64
        && chars
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

fn is_tool_name(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 64
        && text.starts_with(|c: char| c.is_ascii_lowercase())
        && text
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"
[plugin]
id = "lua-repl"
name = "Lua REPL"
version = "0.1.0"
api_version = 1

[runtime]
kind = "process"
command = ["lua-host"]

[capabilities]
fs_read = ["src/**"]

[[provides]]
kind = "repl"
language = "lua"

[[provides]]
kind = "tool"
name = "format_sql"
read_only = true
"#;

    fn parse(text: &str) -> Result<PluginManifest, PluginError> {
        PluginManifest::parse(text, Path::new("plugin.toml"))
    }

    #[test]
    fn a_good_manifest_parses() {
        let m = parse(GOOD).unwrap();
        assert_eq!(m.id(), "lua-repl");
        assert_eq!(m.provides.len(), 2);
        assert!(m.capabilities.to_set().permits(&Capability::FsRead {
            paths: vec!["src/a.rs".into()]
        }));
        assert!(!m.capabilities.to_set().permits(&Capability::Shell));
    }

    #[test]
    fn unknown_keys_and_bad_values_are_rejected() {
        assert!(parse(&GOOD.replace("fs_read", "fs_reed")).is_err());
        assert!(parse(&GOOD.replace("api_version = 1", "api_version = 99")).is_err());
        assert!(parse(&GOOD.replace("lua-repl", "Lua Repl!")).is_err());
        assert!(parse(&GOOD.replace("command = [\"lua-host\"]", "")).is_err());
        let wasm = GOOD.replace(
            "kind = \"process\"\ncommand = [\"lua-host\"]",
            "kind = \"wasm\"\nmodule = \"../evil.wasm\"",
        );
        assert!(parse(&wasm).is_err());
    }

    fn with_command(command: &str) -> PluginManifest {
        parse(&GOOD.replace(
            "command = [\"lua-host\"]",
            &format!("command = [{command}]"),
        ))
        .unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn a_launch_command_must_stay_inside_the_plugin_folder() {
        use crate::registry::PluginOrigin::{User, Workspace};
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("bin")).unwrap();
        std::fs::write(dir.path().join("bin/host"), "").unwrap();
        std::fs::write(outside.path().join("evil"), "").unwrap();
        std::os::unix::fs::symlink(outside.path().join("evil"), dir.path().join("bin/link"))
            .unwrap();

        // A bare name is left for PATH; a path inside the folder is made absolute.
        let bare = with_command("\"lua-host\", \"--x\"");
        assert_eq!(
            bare.launch_argv(dir.path(), Workspace).unwrap(),
            ["lua-host", "--x"]
        );
        let inside = with_command("\"./bin/host\", \"--x\"");
        let argv = inside.launch_argv(dir.path(), Workspace).unwrap();
        assert!(
            Path::new(&argv[0]).is_absolute() && argv[0].ends_with("bin/host"),
            "{argv:?}"
        );
        assert_eq!(argv[1], "--x");

        // `..`, a symlink out, a missing file and a directory are refused.
        for command in ["\"../x\"", "\"bin/link\"", "\"bin/nope\"", "\"bin/..\""] {
            let err = with_command(command)
                .launch_argv(dir.path(), User)
                .unwrap_err();
            assert!(
                matches!(err, PluginError::LaunchRefused { .. }),
                "{command}: {err}"
            );
        }

        // An absolute program is for a user or system plugin, never for one from a repository.
        let absolute = with_command("\"/bin/sh\"");
        assert!(absolute.launch_argv(dir.path(), Workspace).is_err());
        assert_eq!(absolute.launch_argv(dir.path(), User).unwrap(), ["/bin/sh"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_module_symlinked_out_of_the_folder_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ok.wasm"), "").unwrap();
        std::fs::write(outside.path().join("evil.wasm"), "").unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("evil.wasm"),
            dir.path().join("evil.wasm"),
        )
        .unwrap();
        let module = |name: &str| {
            parse(&GOOD.replace(
                "kind = \"process\"\ncommand = [\"lua-host\"]",
                &format!("kind = \"wasm\"\nmodule = \"{name}\""),
            ))
            .unwrap()
        };
        assert!(
            module("ok.wasm")
                .launch_file(dir.path())
                .unwrap()
                .ends_with("ok.wasm")
        );
        assert!(module("evil.wasm").launch_file(dir.path()).is_err());
        assert!(with_command("\"x\"").launch_file(dir.path()).is_err());
    }
}
