//! The shapes every runner adapter produces and consumes. Nothing here knows one runner.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::TaskError;

/// Largest task file that is read.
pub const MAX_SOURCE_BYTES: u64 = 1024 * 1024;
/// Most words passed as `extra`, and most values of one parameter.
const MAX_WORDS: usize = 64;
/// Longest single argument value, in bytes.
const MAX_VALUE_BYTES: usize = 4096;

/// What a task file says a task may change. A claim by the file's author, not a fact: the host
/// that runs the task must enforce [`Safety::ReadOnly`] rather than believe it.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Safety {
    /// Changes nothing. Only a runner that says so in the file reports this.
    ReadOnly,
    /// Safe to run again; may change files.
    Idempotent,
    /// Deletes, publishes or deploys: a person decides each time.
    Destructive,
    /// The file says nothing. Most tasks.
    #[default]
    Unknown,
}

impl Safety {
    /// Stable lowercase name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::Idempotent => "idempotent",
            Self::Destructive => "destructive",
            Self::Unknown => "unknown",
        }
    }

    /// The class a runner's label stands for (`read_only`, `idempotent`, `destructive`);
    /// anything else is [`Safety::Unknown`].
    #[must_use]
    pub fn from_label(label: &str) -> Self {
        match label.trim() {
            "read_only" | "readonly" | "read-only" => Self::ReadOnly,
            "idempotent" => Self::Idempotent,
            "destructive" => Self::Destructive,
            _ => Self::Unknown,
        }
    }
}

/// How a parameter is filled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParamKind {
    /// Must be given.
    Required,
    /// Has a default.
    Optional,
    /// Takes any number of values; `at_least_one` when none is an error.
    Variadic {
        /// Whether at least one value is required.
        at_least_one: bool,
    },
}

/// One parameter of a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Param {
    /// Name as the task file spells it.
    pub name: String,
    /// How it is filled.
    pub kind: ParamKind,
    /// The default, as text, when the file gives a plain one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// A type name when the runner has types (`str`, `int`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ty: Option<String>,
}

impl Param {
    /// A parameter that must be given.
    #[must_use]
    pub fn required(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            kind: ParamKind::Required,
            default: None,
            ty: None,
        }
    }

    /// `name`, `name=default`, `name...` or `name?` as a one-line signature piece.
    #[must_use]
    pub fn signature(&self) -> String {
        let ty = self.ty.as_deref().map_or_default(|t| format!(": {t}"));
        match (&self.kind, &self.default) {
            (ParamKind::Required, _) => format!("{}{ty}", self.name),
            (ParamKind::Optional, Some(d)) => format!("{}{ty}={d}", self.name),
            (ParamKind::Optional, None) => format!("{}{ty}?", self.name),
            (ParamKind::Variadic { at_least_one: true }, _) => format!("{}...", self.name),
            (
                ParamKind::Variadic {
                    at_least_one: false,
                },
                _,
            ) => format!("[{}...]", self.name),
        }
    }
}

/// One task, as any runner's file describes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskInfo {
    /// Runner id (`must`, `just`, `npm`...).
    pub runner: String,
    /// The name to pass to the runner.
    pub name: String,
    /// First line of its documentation, or empty.
    #[serde(default)]
    pub summary: String,
    /// Its parameters, in order.
    #[serde(default)]
    pub params: Vec<Param>,
    /// What the file claims.
    #[serde(default)]
    pub safety: Safety,
    /// Hidden from lists: a helper, not an entry point.
    #[serde(default)]
    pub private: bool,
    /// The task's own source, when the listing carries it. Shown at approval and part of its
    /// digest. `None` when it takes another command to read ([`crate::Runner::definition_command`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition: Option<String>,
    /// Why the adapter cannot bind named arguments for this task (it has options the adapter
    /// does not model); the host refuses `args` and says to use `extra`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsupported: Option<String>,
}

impl TaskInfo {
    /// `name(param, param=default)` on one line.
    #[must_use]
    pub fn signature(&self) -> String {
        if self.params.is_empty() {
            self.name.clone()
        } else {
            let params: Vec<String> = self.params.iter().map(Param::signature).collect();
            format!("{}({})", self.name, params.join(", "))
        }
    }
}

/// A task file found in a directory, with its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// Runner id.
    pub runner: &'static str,
    /// Absolute directory the file is in. Tasks run here.
    pub dir: PathBuf,
    /// File name inside `dir`.
    pub file: String,
    /// The file's text, at most [`MAX_SOURCE_BYTES`].
    pub text: String,
    /// Facts the adapter found while detecting and needs again later (the package manager of a
    /// `package.json`, say).
    pub detail: BTreeMap<String, String>,
}

/// A program and its arguments: what to run, never a shell string.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Invocation {
    /// Program name or path, looked up on `PATH` by the host.
    pub program: String,
    /// Arguments, one element each. A value with spaces or quotes is still one element.
    pub args: Vec<String>,
    /// Environment to add to the host's minimal one.
    pub env: Vec<(String, String)>,
    /// Folders (relative to the task directory) the runner itself writes to: its own state and
    /// run logs. A host that runs a read-only task read-only still lets these through.
    pub state_dirs: Vec<String>,
}

impl Invocation {
    /// The command as one line for people to read: quoted where needed. Display only; it is
    /// never executed.
    #[must_use]
    pub fn display(&self) -> String {
        let mut parts = vec![quote_for_display(&self.program)];
        parts.extend(self.args.iter().map(|a| quote_for_display(a)));
        parts.join(" ")
    }
}

fn quote_for_display(word: &str) -> String {
    let plain = !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=@+,%".contains(c));
    if plain {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

/// The values of one named argument: one for a scalar, several for a list.
pub type ArgValues = Vec<String>;

/// Arguments for a run: named values for parameters, and extra words for the tool itself.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TaskArgs {
    /// `(parameter, values)`, in the order given.
    pub named: Vec<(String, ArgValues)>,
    /// Words passed through after the task (after `--` where the runner has one).
    pub extra: Vec<String>,
}

impl TaskArgs {
    /// Reads the model's `args` (an object of name to string, number, bool or list of those) and
    /// `extra` (a list of those).
    pub fn from_json(args: Option<&Value>, extra: Option<&Value>) -> Result<Self, TaskError> {
        let mut out = Self::default();
        match args {
            None | Some(Value::Null) => {}
            Some(Value::Object(map)) => {
                for (name, value) in map {
                    if name.is_empty()
                        || !name
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                    {
                        return Err(TaskError::BadValue(format!(
                            "argument name `{name}` must be letters, digits, `_` or `-`"
                        )));
                    }
                    let values = values_of(name, value)?;
                    if !values.is_empty() {
                        out.named.push((name.clone(), values));
                    }
                }
            }
            Some(_) => {
                return Err(TaskError::BadValue(
                    "`args` must be an object of parameter name to value".into(),
                ));
            }
        }
        match extra {
            None | Some(Value::Null) => {}
            Some(Value::Array(items)) => {
                for item in items {
                    out.extra.extend(values_of("extra", item)?);
                }
                check_count("extra", out.extra.len())?;
            }
            Some(_) => {
                return Err(TaskError::BadValue(
                    "`extra` must be a list of words".into(),
                ));
            }
        }
        Ok(out)
    }

    /// The values given for `name`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&ArgValues> {
        self.named.iter().find(|(n, _)| n == name).map(|(_, v)| v)
    }
}

fn check_count(what: &str, count: usize) -> Result<(), TaskError> {
    if count > MAX_WORDS {
        return Err(TaskError::BadValue(format!(
            "`{what}` has {count} values; at most {MAX_WORDS}"
        )));
    }
    Ok(())
}

fn values_of(name: &str, value: &Value) -> Result<ArgValues, TaskError> {
    let one = |v: &Value| -> Result<String, TaskError> {
        let text = match v {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            _ => {
                return Err(TaskError::BadValue(format!(
                    "`{name}` must be text, a number, true/false, or a list of those"
                )));
            }
        };
        if text.len() > MAX_VALUE_BYTES || text.contains('\0') {
            return Err(TaskError::BadValue(format!(
                "a value of `{name}` is longer than {MAX_VALUE_BYTES} bytes or contains NUL"
            )));
        }
        Ok(text)
    };
    match value {
        Value::Null => Ok(Vec::new()),
        Value::Array(items) => {
            check_count(name, items.len())?;
            items.iter().map(one).collect()
        }
        other => Ok(vec![one(other)?]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn args_take_scalars_and_lists_and_refuse_the_rest() {
        let a = TaskArgs::from_json(
            Some(&json!({"target": "release", "jobs": 4, "all": true, "files": ["a", "b"]})),
            Some(&json!(["--nocapture", 1])),
        )
        .unwrap();
        assert_eq!(a.get("jobs").unwrap(), &["4"]);
        assert_eq!(a.get("all").unwrap(), &["true"]);
        assert_eq!(a.get("files").unwrap(), &["a", "b"]);
        assert_eq!(a.extra, ["--nocapture", "1"]);
        for bad in [
            json!({"a": {"x": 1}}),
            json!({"a b": 1}),
            json!({"a": "x\u{0}"}),
            json!([1]),
        ] {
            assert!(TaskArgs::from_json(Some(&bad), None).is_err(), "{bad}");
        }
        assert!(TaskArgs::from_json(None, Some(&json!("nope"))).is_err());
        assert_eq!(
            TaskArgs::from_json(None, None).unwrap(),
            TaskArgs::default()
        );
    }

    #[test]
    fn a_command_displays_quoted_but_is_never_a_shell_string() {
        let inv = Invocation {
            program: "must".into(),
            args: vec![
                "run".into(),
                "ship".into(),
                "msg=it's a test".into(),
                "v=1".into(),
            ],
            ..Invocation::default()
        };
        assert_eq!(inv.display(), "must run ship 'msg=it'\\''s a test' v=1");
    }

    #[test]
    fn a_signature_shows_defaults_and_variadics() {
        let t = TaskInfo {
            runner: "just".into(),
            name: "build".into(),
            summary: String::new(),
            params: vec![
                Param::required("env"),
                Param {
                    name: "mode".into(),
                    kind: ParamKind::Optional,
                    default: Some("debug".into()),
                    ty: None,
                },
                Param {
                    name: "rest".into(),
                    kind: ParamKind::Variadic {
                        at_least_one: false,
                    },
                    default: None,
                    ty: None,
                },
            ],
            safety: Safety::Unknown,
            private: false,
            definition: None,
            unsupported: None,
        };
        assert_eq!(t.signature(), "build(env, mode=debug, [rest...])");
    }
}
