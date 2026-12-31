//! `Taskfile.yml` through the `task` program (go-task), which lists its own tasks as JSON.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;

use crate::{Invocation, Runner, Safety, Source, TaskArgs, TaskError, TaskInfo, read_source};

/// File names go-task looks for, in its order.
const FILES: [&str; 6] = [
    "Taskfile.yml",
    "Taskfile.yaml",
    "taskfile.yml",
    "taskfile.yaml",
    "Taskfile.dist.yml",
    "Taskfile.dist.yaml",
];

/// The go-task adapter. Its runner id is `task`.
pub struct Taskfile;

impl Runner for Taskfile {
    fn id(&self) -> &'static str {
        "task"
    }

    fn detect(&self, dir: &Path) -> Result<Option<Source>, TaskError> {
        Ok(read_source(dir, &FILES)?.map(|(file, text)| Source {
            runner: "task",
            dir: dir.to_path_buf(),
            file,
            text,
            detail: BTreeMap::new(),
        }))
    }

    fn list_command(&self, _source: &Source) -> Option<Invocation> {
        Some(Invocation {
            program: "task".into(),
            args: vec!["--list-all".into(), "--json".into()],
            env: Vec::new(),
            state_dirs: Vec::new(),
        })
    }

    fn parse_list(&self, source: &Source, stdout: &str) -> Result<Vec<TaskInfo>, TaskError> {
        let parse = |reason: String| TaskError::Parse {
            runner: "task",
            reason,
        };
        let json: Value = serde_json::from_str(stdout)
            .map_err(|e| parse(format!("`task --list-all --json` did not print JSON: {e}")))?;
        let list = match json.get("tasks") {
            Some(Value::Array(list)) => list.as_slice(),
            Some(Value::Null) | None => &[],
            Some(_) => return Err(parse("`tasks` is not a list".into())),
        };
        let text = |entry: &Value, key: &str| {
            entry
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let mut tasks = Vec::with_capacity(list.len());
        for entry in list {
            let mut name = text(entry, "name");
            if name.is_empty() {
                name = text(entry, "task");
            }
            if name.is_empty() {
                continue;
            }
            let summary = [text(entry, "desc"), text(entry, "summary")]
                .iter()
                .find_map(|t| t.lines().map(str::trim).find(|l| !l.is_empty()))
                .unwrap_or_default()
                .to_owned();
            tasks.push(TaskInfo {
                runner: "task".into(),
                private: name.starts_with('_'),
                definition: block_of(&source.text, &name),
                unsupported: None,
                name,
                summary,
                params: Vec::new(),
                safety: Safety::Unknown,
            });
        }
        Ok(tasks)
    }

    fn run_command(
        &self,
        _source: &Source,
        task: &TaskInfo,
        args: &TaskArgs,
        _allow_destructive: bool,
    ) -> Result<Invocation, TaskError> {
        if task.name.is_empty() || task.name.starts_with('-') {
            return Err(TaskError::BadValue(format!(
                "task name `{}` must not be empty or start with `-`",
                task.name
            )));
        }
        let mut words = vec![task.name.clone()];
        for (name, values) in &args.named {
            if !valid_variable(name) {
                return Err(TaskError::BadValue(format!(
                    "`{name}` is not a valid Taskfile variable name (letters, digits, `_`; not starting with a digit)"
                )));
            }
            let [value] = values.as_slice() else {
                return Err(TaskError::BadValue(format!(
                    "`{name}` takes one value; Taskfile variables cannot be lists here"
                )));
            };
            words.push(format!("{name}={value}"));
        }
        if !args.extra.is_empty() {
            words.push("--".into());
            words.extend(args.extra.iter().cloned());
        }
        Ok(Invocation {
            program: "task".into(),
            args: words,
            env: Vec::new(),
            state_dirs: Vec::new(),
        })
    }
}

/// `[A-Za-z_][A-Za-z0-9_]*`.
fn valid_variable(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Number of leading spaces; `None` for a blank line.
fn indent_of(line: &str) -> Option<usize> {
    let trimmed = line.trim_end();
    (!trimmed.is_empty()).then(|| trimmed.len() - trimmed.trim_start().len())
}

/// The lines of `name`'s entry under the top-level `tasks:` key: the `name:` line and everything
/// indented deeper after it. `None` when it cannot be found cheaply (an included task, a name
/// built from variables, flow-style YAML).
fn block_of(text: &str, name: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines
        .iter()
        .position(|l| l.trim_end() == "tasks:" || l.starts_with("tasks: #"))?;
    // Entries of `tasks:` are the lines at the indent of the first non-blank, non-comment line.
    let mut entry_indent = None;
    let mut found: Option<usize> = None;
    for (i, line) in lines.iter().enumerate().skip(start + 1) {
        let Some(indent) = indent_of(line) else {
            continue;
        };
        if line.trim_start().starts_with('#') {
            continue;
        }
        if indent == 0 {
            break;
        }
        let entry = *entry_indent.get_or_insert(indent);
        if indent == entry && key_of(line.trim_start()) == Some(name) {
            found = Some(i);
            break;
        }
    }
    let first = found?;
    let indent = indent_of(lines[first])?;
    let mut block = vec![lines[first].trim_end()];
    for line in &lines[first + 1..] {
        if indent_of(line).is_some_and(|n| n <= indent) {
            break;
        }
        block.push(line.trim_end());
    }
    while block.last().is_some_and(|l| l.trim().is_empty()) {
        block.pop();
    }
    Some(block.join("\n"))
}

/// The mapping key a YAML line starts with: `build` for `build:` or `"build": ...`.
fn key_of(line: &str) -> Option<&str> {
    let (key, rest) = line.split_once(':')?;
    if !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        // `a:b` is not a key of `a`; a quoted key may still hold a `:`.
        return quoted_key(line);
    }
    let key = key.trim();
    Some(
        key.strip_prefix('"')
            .and_then(|k| k.strip_suffix('"'))
            .or_else(|| key.strip_prefix('\'').and_then(|k| k.strip_suffix('\'')))
            .unwrap_or(key),
    )
}

fn quoted_key(line: &str) -> Option<&str> {
    let quote = line.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    let inner = &line[1..];
    let end = inner.find(quote)?;
    inner[end + 1..].starts_with(':').then_some(&inner[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const YAML: &str = "\
version: '3'

vars:
  build: not a task

tasks:
  # the main one
  build:
    desc: Build it
    cmds:
      - go build ./...

  test:
    cmds:
      - go test ./...
  \"ns:lint\":
    cmds:
      - lint
  _helper:
    internal: true
    cmds:
      - echo
env:
  X: y
";

    const LIST: &str = r#"{"tasks":[
      {"name":"build","task":"build","desc":"Build it\nmore","summary":"longer","aliases":[],
       "up_to_date":false,"location":{"line":8,"column":3,"taskfile":"/abs/Taskfile.yml"}},
      {"name":"test","task":"test","desc":"","summary":"\nRun the tests\nIn detail"},
      {"name":"ns:lint","desc":"Lint"},
      {"name":"_helper"},
      {"name":"gen:all","desc":"From an include"},
      {"desc":"nameless"}
    ],"location":"/abs/Taskfile.yml"}"#;

    fn source(text: &str) -> Source {
        Source {
            runner: "task",
            dir: "/p".into(),
            file: "Taskfile.yml".into(),
            text: text.into(),
            detail: BTreeMap::new(),
        }
    }

    fn task(name: &str) -> TaskInfo {
        TaskInfo {
            runner: "task".into(),
            name: name.into(),
            summary: String::new(),
            params: Vec::new(),
            safety: Safety::Unknown,
            private: false,
            definition: None,
            unsupported: None,
        }
    }

    #[test]
    fn detect_tries_the_file_names_in_order() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Taskfile.detect(dir.path()).unwrap().is_none());
        fs::write(dir.path().join("Taskfile.dist.yml"), "version: '3'\n").unwrap();
        assert_eq!(
            Taskfile.detect(dir.path()).unwrap().unwrap().file,
            "Taskfile.dist.yml"
        );
        fs::write(dir.path().join("taskfile.yaml"), "version: '3'\n").unwrap();
        let s = Taskfile.detect(dir.path()).unwrap().unwrap();
        assert_eq!(s.file, "taskfile.yaml");
        assert_eq!(s.runner, "task");
        assert_eq!(Taskfile.id(), "task");
    }

    #[test]
    fn the_list_command_asks_for_json() {
        let inv = Taskfile.list_command(&source("")).unwrap();
        assert_eq!(inv.program, "task");
        assert_eq!(inv.args, ["--list-all", "--json"]);
        assert!(
            Taskfile
                .definition_command(&source(""), &task("a"))
                .is_none()
        );
    }

    #[test]
    fn the_json_list_becomes_tasks() {
        let tasks = Taskfile.parse_list(&source(YAML), LIST).unwrap();
        let names: Vec<&str> = tasks.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["build", "test", "ns:lint", "_helper", "gen:all"]);
        let by = |n: &str| tasks.iter().find(|t| t.name == n).unwrap();
        assert_eq!(by("build").summary, "Build it");
        assert_eq!(by("test").summary, "Run the tests");
        assert_eq!(by("_helper").summary, "");
        assert!(by("_helper").private && !by("build").private);
        assert!(
            tasks
                .iter()
                .all(|t| t.runner == "task" && t.params.is_empty())
        );
        assert!(tasks.iter().all(|t| t.safety == Safety::Unknown));
    }

    #[test]
    fn definitions_are_the_tasks_block_when_found() {
        let tasks = Taskfile.parse_list(&source(YAML), LIST).unwrap();
        let by = |n: &str| tasks.iter().find(|t| t.name == n).unwrap();
        assert_eq!(
            by("build").definition.as_deref(),
            Some("  build:\n    desc: Build it\n    cmds:\n      - go build ./...")
        );
        assert_eq!(
            by("test").definition.as_deref(),
            Some("  test:\n    cmds:\n      - go test ./...")
        );
        assert_eq!(
            by("ns:lint").definition.as_deref(),
            Some("  \"ns:lint\":\n    cmds:\n      - lint")
        );
        assert_eq!(
            by("_helper").definition.as_deref(),
            Some("  _helper:\n    internal: true\n    cmds:\n      - echo")
        );
        assert_eq!(by("gen:all").definition, None, "not in this file");
    }

    #[test]
    fn a_var_with_a_task_name_is_not_its_definition() {
        let text = "vars:\n  deploy: x\ntasks:\n  other:\n    cmds: []\n";
        let tasks = Taskfile
            .parse_list(&source(text), r#"{"tasks":[{"name":"deploy"}]}"#)
            .unwrap();
        assert_eq!(tasks[0].definition, None);
    }

    #[test]
    fn empty_and_bad_output() {
        let parsed = Taskfile.parse_list(&source(""), r#"{"tasks":[]}"#).unwrap();
        assert_eq!(parsed.len(), 0);
        let parsed = Taskfile
            .parse_list(&source(""), r#"{"tasks":null}"#)
            .unwrap();
        assert_eq!(parsed.len(), 0);
        for bad in ["", "not json", r#"{"tasks":3}"#] {
            assert!(
                matches!(
                    Taskfile.parse_list(&source(""), bad),
                    Err(TaskError::Parse { runner: "task", .. })
                ),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn run_command_puts_variables_before_and_extra_after_the_separator() {
        let args = TaskArgs {
            named: vec![
                ("TARGET".into(), vec!["linux amd64".into()]),
                ("v".into(), vec!["1".into()]),
            ],
            extra: vec!["--race".into(), "a b".into()],
        };
        let inv = Taskfile
            .run_command(&source(""), &task("build"), &args, false)
            .unwrap();
        assert_eq!(inv.program, "task");
        assert_eq!(
            inv.args,
            ["build", "TARGET=linux amd64", "v=1", "--", "--race", "a b"]
        );
        let bare = Taskfile
            .run_command(&source(""), &task("ns:lint"), &TaskArgs::default(), false)
            .unwrap();
        assert_eq!(bare.args, ["ns:lint"]);
        assert!(bare.env.is_empty() && bare.state_dirs.is_empty());
    }

    #[test]
    fn run_command_refuses_flag_names_bad_variables_and_lists() {
        let run = |t: &str, a: &TaskArgs| Taskfile.run_command(&source(""), &task(t), a, false);
        assert!(matches!(
            run("--list", &TaskArgs::default()),
            Err(TaskError::BadValue(_))
        ));
        for bad in ["1A", "A B", "A=B", "-x", ""] {
            let args = TaskArgs {
                named: vec![(bad.into(), vec!["v".into()])],
                extra: Vec::new(),
            };
            assert!(
                matches!(run("t", &args), Err(TaskError::BadValue(_))),
                "{bad:?}"
            );
        }
        let list = TaskArgs {
            named: vec![("A".into(), vec!["1".into(), "2".into()])],
            extra: Vec::new(),
        };
        assert!(matches!(run("t", &list), Err(TaskError::BadValue(_))));
    }
}
