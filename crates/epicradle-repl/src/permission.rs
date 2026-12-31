//! Permission levels as data, and the fixed catalogue of host functions they unlock.
//!
//! A REPL starts with [`ReplPermission::Compute`] only: no host function exists in the engine.
//! Each higher level is granted separately, by a human decision, and turns on a named group of
//! host functions. Every host function ends in a normal epiCradle tool call, so the kernel's Cedar
//! policy, approval and taint gates apply on top of the level.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use epicradle_plugin::pattern_covers;

/// One permission level. The set is data, so a UI can show it and manage it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ReplPermission {
    /// Pure computation. Always held. No host function.
    Compute,
    /// `fs.read`, `fs.list`, `fs.glob` and `fs.grep` on workspace-relative path patterns
    /// (`*`/`**` for everything, `dir/**` for a folder).
    ReadFs {
        /// Path patterns, see [`epicradle_plugin::pattern_covers`].
        paths: Vec<String>,
    },
    /// `tools.call` and `tools.list` for these tool names (`*` for any tool except the ones
    /// [`NEVER_VIA_WILDCARD`] lists).
    Tools {
        /// Allowed tool names.
        allow: Vec<String>,
    },
    /// `sh.run`: shell commands, each one still judged by the shell policy.
    Shell,
}

/// The kind of a permission without its scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum PermissionKind {
    /// [`ReplPermission::Compute`]
    Compute,
    /// [`ReplPermission::ReadFs`]
    ReadFs,
    /// [`ReplPermission::Tools`]
    Tools,
    /// [`ReplPermission::Shell`]
    Shell,
}

/// Tools `tools.call` never reaches through the `*` wildcard: they must be named, or (for
/// `shell`) unlocked by their own permission. `repl` itself can never be called from inside a
/// REPL.
pub const NEVER_VIA_WILDCARD: &[&str] = &["shell", "bg_process", "repl"];

impl ReplPermission {
    /// The scope-free kind.
    #[must_use]
    pub const fn kind(&self) -> PermissionKind {
        match self {
            Self::Compute => PermissionKind::Compute,
            Self::ReadFs { .. } => PermissionKind::ReadFs,
            Self::Tools { .. } => PermissionKind::Tools,
            Self::Shell => PermissionKind::Shell,
        }
    }

    /// One-line text for prompts and lists.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Compute => "compute only".into(),
            Self::ReadFs { paths } => format!("read files: {}", paths.join(", ")),
            Self::Tools { allow } => format!("call tools: {}", allow.join(", ")),
            Self::Shell => "run shell commands".into(),
        }
    }

    /// Whether this permission is well formed: scoped permissions need a non-empty scope.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        match self {
            Self::Compute | Self::Shell => true,
            Self::ReadFs { paths } => {
                !paths.is_empty() && paths.iter().all(|p| !p.trim().is_empty())
            }
            Self::Tools { allow } => {
                !allow.is_empty() && allow.iter().all(|p| !p.trim().is_empty())
            }
        }
    }
}

/// What a host function is, as shown to the engine and to UIs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct HostFunctionSpec {
    /// Dotted name: the engine exposes `fs.read` as `fs.read(...)`.
    pub name: String,
    /// One-line signature, for the model and for UIs.
    pub signature: String,
    /// Which permission unlocks it.
    pub requires: PermissionKind,
}

/// Every host function epiCradle can inject, with what unlocks it.
#[must_use]
pub fn catalogue() -> Vec<HostFunctionSpec> {
    let spec = |name: &str, signature: &str, requires| HostFunctionSpec {
        name: name.into(),
        signature: signature.into(),
        requires,
    };
    vec![
        spec("fs.read", "fs.read(path) -> string", PermissionKind::ReadFs),
        spec("fs.list", "fs.list(path) -> string", PermissionKind::ReadFs),
        spec(
            "fs.glob",
            "fs.glob(pattern) -> string",
            PermissionKind::ReadFs,
        ),
        spec(
            "fs.grep",
            "fs.grep(pattern, path?) -> string",
            PermissionKind::ReadFs,
        ),
        spec(
            "tools.list",
            "tools.list() -> string[]",
            PermissionKind::Tools,
        ),
        spec(
            "tools.call",
            "tools.call(name, args) -> {ok, output}",
            PermissionKind::Tools,
        ),
        spec(
            "sh.run",
            "sh.run(command, {timeout_secs?}) -> {ok, output}",
            PermissionKind::Shell,
        ),
    ]
}

/// The permissions a REPL holds. `Compute` is always present.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionSet {
    granted: Vec<ReplPermission>,
}

impl Default for PermissionSet {
    fn default() -> Self {
        Self {
            granted: vec![ReplPermission::Compute],
        }
    }
}

/// A host call the permissions did not allow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Denied(pub String);

/// A host call translated to a epiCradle tool call, ready for the kernel to authorize.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolRequest {
    /// Tool name.
    pub tool: String,
    /// Tool arguments.
    pub arguments: Value,
    /// How to shape the tool output for the engine.
    pub shape: ResultShape,
}

/// How a tool's text output becomes the host function's return value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultShape {
    /// The text itself; an error becomes an exception.
    Text,
    /// An object `{ok, output}`; an error is data, not an exception.
    Object,
}

/// The outcome of resolving a host call against the permissions.
#[derive(Debug, Clone, PartialEq)]
pub enum Resolved {
    /// Run this tool call.
    Tool(ToolRequest),
    /// Answered locally, without a tool call.
    Local(Value),
}

impl PermissionSet {
    /// A set holding only `Compute`.
    #[must_use]
    pub fn compute_only() -> Self {
        Self::default()
    }

    /// The held permissions, in grant order.
    #[must_use]
    pub fn granted(&self) -> &[ReplPermission] {
        &self.granted
    }

    /// Whether anything above `Compute` is held.
    #[must_use]
    pub fn is_escalated(&self) -> bool {
        self.granted.len() > 1
    }

    /// Adds a permission. Granting the same kind again replaces its scope, so `ReadFs` has one
    /// entry whose paths are the latest grant.
    pub fn grant(&mut self, permission: ReplPermission) {
        self.granted.retain(|p| p.kind() != permission.kind());
        self.granted.push(permission);
    }

    /// Removes every permission of `kind` (`Compute` stays).
    pub fn revoke(&mut self, kind: PermissionKind) {
        if kind != PermissionKind::Compute {
            self.granted.retain(|p| p.kind() != kind);
        }
    }

    /// Back to `Compute` only.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    fn has(&self, kind: PermissionKind) -> bool {
        self.granted.iter().any(|p| p.kind() == kind)
    }

    /// The host functions this set currently unlocks.
    #[must_use]
    pub fn host_functions(&self) -> Vec<HostFunctionSpec> {
        catalogue()
            .into_iter()
            .filter(|f| self.has(f.requires))
            .collect()
    }

    /// Whether a workspace-relative `path` (`.` is the workspace root) is inside a granted
    /// pattern. Absolute paths are never inside one.
    fn fs_allows(&self, path: &str) -> bool {
        let norm = path.trim().trim_start_matches("./");
        let norm = if norm.is_empty() { "." } else { norm };
        if norm.starts_with('/') {
            return false;
        }
        self.granted.iter().any(|p| match p {
            ReplPermission::ReadFs { paths } => paths.iter().any(|pat| {
                if norm == "." {
                    pat == "*" || pat == "**"
                } else {
                    pattern_covers(pat, norm)
                }
            }),
            _ => false,
        })
    }

    fn tool_allowed(&self, name: &str) -> bool {
        if name == "repl" {
            return false;
        }
        let by_tools = self.granted.iter().any(|p| match p {
            ReplPermission::Tools { allow } => allow
                .iter()
                .any(|a| a == name || (a == "*" && !NEVER_VIA_WILDCARD.contains(&name))),
            _ => false,
        });
        by_tools || (name == "shell" && self.has(PermissionKind::Shell))
    }

    /// Checks a host call from the engine against the permissions and translates it. This runs on
    /// the host side, so an engine that lies about what it was given still cannot exceed them.
    pub fn resolve(&self, function: &str, args: &Value) -> Result<Resolved, Denied> {
        let denied = |why: String| Err(Denied(why));
        let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Null);
        let text = |i: usize| arg(i).as_str().map(ToOwned::to_owned);
        match function {
            "fs.read" | "fs.list" | "fs.glob" | "fs.grep" => {
                if !self.has(PermissionKind::ReadFs) {
                    return denied(format!(
                        "`{function}` needs the read_fs permission (call request_permission)"
                    ));
                }
                let (tool, key) = match function {
                    "fs.read" => ("read_file", "path"),
                    "fs.list" => ("list_dir", "path"),
                    "fs.glob" => ("glob_files", "pattern"),
                    _ => ("grep_search", "pattern"),
                };
                let Some(first) = text(0) else {
                    return denied(format!("`{function}` needs a string argument"));
                };
                // Path-like arguments must be inside the granted patterns. A glob or grep pattern
                // is checked through its optional `path` argument; with none it searches the
                // workspace root and so needs `**`.
                let scope = match function {
                    "fs.read" | "fs.list" => first.clone(),
                    "fs.grep" => text(1).unwrap_or_else(|| ".".into()),
                    _ => ".".into(),
                };
                let covered = self.fs_allows(&scope);
                if !covered {
                    return denied(format!(
                        "`{function}` is outside the folders this REPL may read ({})",
                        self.describe_fs()
                    ));
                }
                let mut arguments = json!({ key: first });
                if function == "fs.grep"
                    && let Some(path) = text(1)
                {
                    arguments["path"] = Value::String(path);
                }
                Ok(Resolved::Tool(ToolRequest {
                    tool: tool.into(),
                    arguments,
                    shape: ResultShape::Text,
                }))
            }
            "tools.list" => {
                if !self.has(PermissionKind::Tools) {
                    return denied("`tools.list` needs the tools permission".into());
                }
                let names: Vec<String> = self
                    .granted
                    .iter()
                    .filter_map(|p| match p {
                        ReplPermission::Tools { allow } => Some(allow.clone()),
                        _ => None,
                    })
                    .flatten()
                    .collect();
                Ok(Resolved::Local(json!(names)))
            }
            "tools.call" => {
                let Some(name) = text(0) else {
                    return denied("`tools.call` needs a tool name".into());
                };
                if !self.tool_allowed(&name) {
                    return denied(format!(
                        "tool `{name}` is not on this REPL's tools allowlist"
                    ));
                }
                let arguments = match arg(1) {
                    Value::Null => json!({}),
                    object @ Value::Object(_) => object,
                    _ => return denied("`tools.call` arguments must be an object".into()),
                };
                Ok(Resolved::Tool(ToolRequest {
                    tool: name,
                    arguments,
                    shape: ResultShape::Object,
                }))
            }
            "sh.run" => {
                if !self.has(PermissionKind::Shell) {
                    return denied("`sh.run` needs the shell permission".into());
                }
                let Some(command) = text(0) else {
                    return denied("`sh.run` needs a command string".into());
                };
                let mut arguments = json!({ "command": command });
                if let Some(timeout) = arg(1).get("timeout_secs").and_then(Value::as_u64) {
                    arguments["timeout_secs"] = json!(timeout);
                }
                Ok(Resolved::Tool(ToolRequest {
                    tool: "shell".into(),
                    arguments,
                    shape: ResultShape::Object,
                }))
            }
            other => denied(format!("`{other}` is not a host function")),
        }
    }

    fn describe_fs(&self) -> String {
        self.granted
            .iter()
            .filter_map(|p| match p {
                ReplPermission::ReadFs { paths } => Some(paths.join(", ")),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("; ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(paths: &[&str]) -> ReplPermission {
        ReplPermission::ReadFs {
            paths: paths.iter().map(ToString::to_string).collect(),
        }
    }

    #[test]
    fn compute_unlocks_nothing() {
        let set = PermissionSet::compute_only();
        assert_eq!(set.host_functions().len(), 0);
        assert!(!set.is_escalated());
        assert!(set.resolve("fs.read", &json!(["a"])).is_err());
        assert!(set.resolve("sh.run", &json!(["ls"])).is_err());
        assert!(
            set.resolve("tools.call", &json!(["read_file", {}]))
                .is_err()
        );
    }

    #[test]
    fn read_fs_is_scoped_to_its_paths() {
        let mut set = PermissionSet::compute_only();
        set.grant(read(&["src/**"]));
        assert!(matches!(
            set.resolve("fs.read", &json!(["src/lib.rs"])),
            Ok(Resolved::Tool(t)) if t.tool == "read_file"
        ));
        assert!(set.resolve("fs.read", &json!(["Cargo.toml"])).is_err());
        assert!(
            set.resolve("fs.read", &json!(["src/../Cargo.toml"]))
                .is_err()
        );
        assert!(set.resolve("fs.read", &json!(["/etc/passwd"])).is_err());
        // A glob over the whole workspace needs `**`.
        assert!(set.resolve("fs.glob", &json!(["*.rs"])).is_err());
        set.grant(read(&["**"]));
        assert!(set.resolve("fs.glob", &json!(["*.rs"])).is_ok());
        assert_eq!(
            set.granted().len(),
            2,
            "regrant replaces, never accumulates"
        );
    }

    #[test]
    fn tools_wildcard_never_reaches_shell_or_repl() {
        let mut set = PermissionSet::compute_only();
        set.grant(ReplPermission::Tools {
            allow: vec!["*".into()],
        });
        assert!(
            set.resolve("tools.call", &json!(["read_file", {"path": "a"}]))
                .is_ok()
        );
        assert!(
            set.resolve("tools.call", &json!(["shell", {"command": "ls"}]))
                .is_err()
        );
        assert!(set.resolve("tools.call", &json!(["repl", {}])).is_err());
        set.grant(ReplPermission::Tools {
            allow: vec!["shell".into()],
        });
        assert!(
            set.resolve("tools.call", &json!(["shell", {"command": "ls"}]))
                .is_ok()
        );
        assert!(set.resolve("tools.call", &json!(["repl", {}])).is_err());
    }

    #[test]
    fn host_functions_follow_permissions() {
        let mut set = PermissionSet::compute_only();
        set.grant(ReplPermission::Shell);
        let names: Vec<_> = set.host_functions().into_iter().map(|f| f.name).collect();
        assert_eq!(names, vec!["sh.run"]);
        set.revoke(PermissionKind::Shell);
        set.revoke(PermissionKind::Compute);
        assert_eq!(set.host_functions().len(), 0);
        assert_eq!(set.granted(), &[ReplPermission::Compute]);
    }

    #[test]
    fn scoped_permissions_need_a_scope() {
        assert!(!ReplPermission::ReadFs { paths: vec![] }.is_valid());
        assert!(
            !ReplPermission::Tools {
                allow: vec![" ".into()]
            }
            .is_valid()
        );
        assert!(ReplPermission::Shell.is_valid());
    }
}
