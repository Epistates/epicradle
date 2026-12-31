//! `package.json` scripts, run with whichever package manager the project uses.
//!
//! The runner id is always `npm`; the program is `npm`, `pnpm`, `yarn` or `bun`. Scripts have no
//! parameters and no summaries: the file is all there is, so listing is a pure parse of its text.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;

use crate::{Invocation, Runner, Safety, Source, TaskArgs, TaskError, TaskInfo, read_source};

/// Key in [`Source::detail`] holding the package manager.
const MANAGER_KEY: &str = "manager";
/// Package managers this adapter can drive.
const MANAGERS: [&str; 4] = ["npm", "pnpm", "yarn", "bun"];
/// Lockfile name and the manager it says is in use, in order of preference.
const LOCKFILES: [(&str, &str); 5] = [
    ("pnpm-lock.yaml", "pnpm"),
    ("yarn.lock", "yarn"),
    ("bun.lock", "bun"),
    ("bun.lockb", "bun"),
    ("package-lock.json", "npm"),
];

/// The `package.json` scripts adapter.
pub struct Npm;

impl Runner for Npm {
    fn id(&self) -> &'static str {
        "npm"
    }

    fn detect(&self, dir: &Path) -> Result<Option<Source>, TaskError> {
        let Some((file, text)) = read_source(dir, &["package.json"])? else {
            return Ok(None);
        };
        let json = parse_json(&text)?;
        if scripts_of(&json).is_none_or(|s| s.is_empty()) {
            return Ok(None);
        }
        let manager = manager_of(&json, dir);
        Ok(Some(Source {
            runner: "npm",
            dir: dir.to_path_buf(),
            file,
            text,
            detail: BTreeMap::from([(MANAGER_KEY.to_owned(), manager.to_owned())]),
        }))
    }

    fn list_command(&self, _source: &Source) -> Option<Invocation> {
        None
    }

    fn parse_list(&self, source: &Source, _stdout: &str) -> Result<Vec<TaskInfo>, TaskError> {
        let json = parse_json(&source.text)?;
        let scripts = scripts_of(&json).unwrap_or_default();
        let mut tasks = Vec::with_capacity(scripts.len());
        for (name, command) in &scripts {
            let hook_of = |prefix: &str| {
                name.strip_prefix(prefix)
                    .is_some_and(|base| !base.is_empty() && scripts.contains_key(base))
            };
            let private = hook_of("pre") || hook_of("post");
            let mut lines = Vec::new();
            if let Some(pre) = scripts.get(&format!("pre{name}")) {
                lines.push(format!("pre{name}: {pre}"));
            }
            let has_hooks = !lines.is_empty() || scripts.contains_key(&format!("post{name}"));
            if has_hooks {
                lines.push(format!("{name}: {command}"));
                if let Some(post) = scripts.get(&format!("post{name}")) {
                    lines.push(format!("post{name}: {post}"));
                }
            } else {
                lines.push(command.clone());
            }
            tasks.push(TaskInfo {
                runner: "npm".into(),
                name: name.clone(),
                summary: String::new(),
                params: Vec::new(),
                safety: Safety::Unknown,
                private,
                definition: Some(lines.join("\n")),
                unsupported: None,
            });
        }
        Ok(tasks)
    }

    fn run_command(
        &self,
        source: &Source,
        task: &TaskInfo,
        args: &TaskArgs,
        _allow_destructive: bool,
    ) -> Result<Invocation, TaskError> {
        if let Some((arg, _)) = args.named.first() {
            return Err(TaskError::UnknownArg {
                task: task.name.clone(),
                arg: arg.clone(),
                known: Vec::new(),
            });
        }
        if task.name.starts_with('-') {
            return Err(TaskError::BadValue(format!(
                "task name `{}` must not start with `-`",
                task.name
            )));
        }
        let manager = source
            .detail
            .get(MANAGER_KEY)
            .map(String::as_str)
            .filter(|m| MANAGERS.contains(m))
            .unwrap_or("npm");
        let mut words = vec!["run".to_owned(), task.name.clone()];
        // Only npm needs `--` to stop its own option parsing; the others forward what follows.
        if manager == "npm" && !args.extra.is_empty() {
            words.push("--".into());
        }
        words.extend(args.extra.iter().cloned());
        Ok(Invocation {
            program: manager.to_owned(),
            args: words,
            env: Vec::new(),
            state_dirs: Vec::new(),
        })
    }
}

fn parse_json(text: &str) -> Result<Value, TaskError> {
    serde_json::from_str(text).map_err(|e| TaskError::Parse {
        runner: "npm",
        reason: format!("package.json is not valid JSON: {e}"),
    })
}

/// The string-valued entries of `scripts`, by name. `None` when there is no `scripts` object.
fn scripts_of(json: &Value) -> Option<BTreeMap<String, String>> {
    let map = json.get("scripts")?.as_object()?;
    Some(
        map.iter()
            .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
            .collect(),
    )
}

/// `packageManager` field first, then a lockfile, then `npm`.
fn manager_of(json: &Value, dir: &Path) -> &'static str {
    if let Some(field) = json.get("packageManager").and_then(Value::as_str) {
        let name = field.split('@').next().unwrap_or("").trim();
        if let Some(found) = MANAGERS.iter().find(|m| **m == name) {
            return found;
        }
    }
    LOCKFILES
        .iter()
        .find(|(file, _)| dir.join(file).is_file())
        .map_or("npm", |(_, manager)| manager)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const PKG: &str = r#"{
      "name": "demo",
      "packageManager": "pnpm@9.1.0",
      "scripts": {
        "test": "vitest run",
        "prebuild": "rm -rf dist",
        "build": "tsc",
        "postbuild": "echo done",
        "predeploy": "echo orphan",
        "lint": "eslint ."
      }
    }"#;

    fn source(text: &str, manager: Option<&str>) -> Source {
        Source {
            runner: "npm",
            dir: "/p".into(),
            file: "package.json".into(),
            text: text.into(),
            detail: manager
                .map_or_default(|m| BTreeMap::from([("manager".to_owned(), m.to_owned())])),
        }
    }

    fn task(name: &str) -> TaskInfo {
        TaskInfo {
            runner: "npm".into(),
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
    fn detect_reads_package_manager_field() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("package.json"), PKG).unwrap();
        fs::write(dir.path().join("yarn.lock"), "").unwrap();
        let s = Npm.detect(dir.path()).unwrap().unwrap();
        assert_eq!(s.detail["manager"], "pnpm", "the field beats the lockfile");
        assert_eq!(s.file, "package.json");
    }

    #[test]
    fn detect_falls_back_to_lockfile_then_npm() {
        let pkg = r#"{"scripts":{"a":"echo"}}"#;
        for (lock, want) in [
            ("pnpm-lock.yaml", "pnpm"),
            ("yarn.lock", "yarn"),
            ("bun.lock", "bun"),
            ("bun.lockb", "bun"),
            ("package-lock.json", "npm"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join("package.json"), pkg).unwrap();
            fs::write(dir.path().join(lock), "").unwrap();
            let s = Npm.detect(dir.path()).unwrap().unwrap();
            assert_eq!(s.detail["manager"], want, "{lock}");
        }
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("package.json"), pkg).unwrap();
        let s = Npm.detect(dir.path()).unwrap().unwrap();
        assert_eq!(s.detail["manager"], "npm");
    }

    #[test]
    fn an_unknown_package_manager_field_uses_the_lockfile() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("package.json"),
            r#"{"packageManager":"deno@1","scripts":{"a":"x"}}"#,
        )
        .unwrap();
        fs::write(dir.path().join("bun.lock"), "").unwrap();
        let s = Npm.detect(dir.path()).unwrap().unwrap();
        assert_eq!(s.detail["manager"], "bun");
    }

    #[test]
    fn no_scripts_is_not_a_task_runner_and_bad_json_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Npm.detect(dir.path()).unwrap().is_none());
        for body in [r#"{"name":"x"}"#, r#"{"scripts":{}}"#, r#"{"scripts":[]}"#] {
            fs::write(dir.path().join("package.json"), body).unwrap();
            assert!(Npm.detect(dir.path()).unwrap().is_none(), "{body}");
        }
        fs::write(dir.path().join("package.json"), "{nope").unwrap();
        assert!(matches!(
            Npm.detect(dir.path()),
            Err(TaskError::Parse { runner: "npm", .. })
        ));
    }

    #[test]
    fn scripts_are_listed_sorted_with_hooks_private() {
        let tasks = Npm.parse_list(&source(PKG, None), "ignored").unwrap();
        let names: Vec<&str> = tasks.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "build",
                "lint",
                "postbuild",
                "prebuild",
                "predeploy",
                "test"
            ]
        );
        let by = |n: &str| tasks.iter().find(|t| t.name == n).unwrap();
        assert!(by("prebuild").private);
        assert!(by("postbuild").private);
        assert!(!by("predeploy").private, "`deploy` is not a script");
        assert!(!by("build").private);
        assert!(!by("lint").private);
        assert!(by("lint").summary.is_empty() && by("lint").params.is_empty());
        assert_eq!(by("lint").definition.as_deref(), Some("eslint ."));
        assert_eq!(
            by("build").definition.as_deref(),
            Some("prebuild: rm -rf dist\nbuild: tsc\npostbuild: echo done")
        );
        assert_eq!(by("prebuild").definition.as_deref(), Some("rm -rf dist"));
        assert!(tasks.iter().all(|t| t.safety == Safety::Unknown));
    }

    #[test]
    fn a_hook_change_changes_the_definition() {
        let a = Npm
            .parse_list(&source(r#"{"scripts":{"b":"x","preb":"1"}}"#, None), "")
            .unwrap();
        let b = Npm
            .parse_list(&source(r#"{"scripts":{"b":"x","preb":"2"}}"#, None), "")
            .unwrap();
        assert_ne!(a[0].definition, b[0].definition);
    }

    #[test]
    fn invalid_json_in_the_list_is_a_parse_error() {
        assert!(matches!(
            Npm.parse_list(&source("[", None), ""),
            Err(TaskError::Parse { .. })
        ));
    }

    #[test]
    fn run_commands_follow_each_manager() {
        let extra = TaskArgs {
            named: Vec::new(),
            extra: vec!["--watch".into(), "two words".into()],
        };
        let none = TaskArgs::default();
        let t = task("test");
        let run = |m: Option<&str>, a: &TaskArgs| {
            Npm.run_command(&source("{}", m), &t, a, false).unwrap()
        };
        let inv = run(None, &extra);
        assert_eq!(inv.program, "npm");
        assert_eq!(inv.args, ["run", "test", "--", "--watch", "two words"]);
        assert_eq!(run(Some("npm"), &none).args, ["run", "test"]);
        for m in ["pnpm", "yarn", "bun"] {
            let inv = run(Some(m), &extra);
            assert_eq!(inv.program, m);
            assert_eq!(inv.args, ["run", "test", "--watch", "two words"]);
            assert!(inv.env.is_empty() && inv.state_dirs.is_empty());
        }
    }

    #[test]
    fn named_args_and_flag_like_names_are_refused() {
        let named = TaskArgs {
            named: vec![("x".into(), vec!["1".into()])],
            extra: Vec::new(),
        };
        let err = Npm
            .run_command(&source("{}", None), &task("test"), &named, false)
            .unwrap_err();
        assert!(matches!(err, TaskError::UnknownArg { ref known, .. } if known.is_empty()));
        assert!(matches!(
            Npm.run_command(
                &source("{}", None),
                &task("--x"),
                &TaskArgs::default(),
                false
            ),
            Err(TaskError::BadValue(_))
        ));
    }
}
