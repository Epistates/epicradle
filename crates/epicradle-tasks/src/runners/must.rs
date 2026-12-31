//! The `must` adapter: a `Mustfile`, a typed task runner.
//!
//! Tasks are listed with `must context --format=json` (public tasks only, which is `must`'s own
//! default), shown with `must show <task>` and run with `must run`. Named arguments are
//! `name=value` words; compound values are JSON.

use std::path::Path;

use serde_json::Value;

use crate::runner::read_source;
use crate::{Invocation, Param, ParamKind, Runner, Safety, Source, TaskArgs, TaskError, TaskInfo};

const PROGRAM: &str = "must";

/// The `must` adapter.
pub struct Must;

impl Runner for Must {
    fn id(&self) -> &'static str {
        "must"
    }

    fn detect(&self, dir: &Path) -> Result<Option<Source>, TaskError> {
        Ok(read_source(dir, &["Mustfile"])?.map(|(file, text)| Source {
            runner: "must",
            dir: dir.to_path_buf(),
            file,
            text,
            detail: std::collections::BTreeMap::new(),
        }))
    }

    fn list_command(&self, _source: &Source) -> Option<Invocation> {
        Some(Invocation {
            program: PROGRAM.into(),
            args: vec!["context".into(), "--format=json".into()],
            ..Invocation::default()
        })
    }

    fn list_error(&self, error: String) -> String {
        // Older builds interpret `context` as a recipe. Runtime event formatting cannot list tasks.
        const REJECTION: &str = "`must run` does not accept `--format`";
        if let Some((prefix, _)) = error.split_once(REJECTION) {
            return format!(
                "{prefix}{REJECTION}. Installed `must` appears to lack JSON task discovery. \
                 Upgrade or select a `must` on PATH that supports `must context --format=json`."
            );
        }
        error
    }

    fn parse_list(&self, _source: &Source, stdout: &str) -> Result<Vec<TaskInfo>, TaskError> {
        let parse = |reason: &str| TaskError::Parse {
            runner: "must",
            reason: reason.to_owned(),
        };
        let root: Value =
            serde_json::from_str(stdout).map_err(|e| parse(&format!("not JSON: {e}")))?;
        let Some(root) = root.as_object() else {
            return Err(parse("expected a JSON object"));
        };
        if let Some(kind) = root.get("kind").and_then(Value::as_str)
            && kind != "context"
        {
            return Err(parse(&format!("expected kind `context`, got `{kind}`")));
        }
        let tasks = root
            .get("data")
            .and_then(|d| d.get("tasks"))
            .and_then(Value::as_array)
            .ok_or_else(|| parse("missing `data.tasks` list"))?;
        let mut out = Vec::with_capacity(tasks.len());
        for task in tasks {
            let text = |key: &str| task.get(key).and_then(Value::as_str);
            let Some(id) = text("id").filter(|id| !id.is_empty()) else {
                return Err(parse("a task has no `id`"));
            };
            out.push(TaskInfo {
                runner: "must".into(),
                name: id.to_owned(),
                summary: text("summary").unwrap_or_default().to_owned(),
                params: text("signature").map_or_default(parse_signature),
                safety: Safety::from_label(text("safety").unwrap_or_default()),
                private: false,
                definition: None,
                unsupported: None,
            });
        }
        Ok(out)
    }

    fn definition_command(&self, _source: &Source, task: &TaskInfo) -> Option<Invocation> {
        Some(Invocation {
            program: PROGRAM.into(),
            args: vec!["show".into(), task.name.clone()],
            ..Invocation::default()
        })
    }

    fn run_command(
        &self,
        _source: &Source,
        task: &TaskInfo,
        args: &TaskArgs,
        allow_destructive: bool,
    ) -> Result<Invocation, TaskError> {
        if task.name.is_empty() || task.name.starts_with('-') {
            return Err(TaskError::BadValue(format!(
                "`{}` is not a task name",
                task.name
            )));
        }
        let mut words = vec!["run".to_owned()];
        if allow_destructive {
            words.push(format!("--allow-destructive={}", task.name));
        }
        words.push(task.name.clone());
        for (name, values) in &args.named {
            if !is_word(name) {
                return Err(TaskError::BadValue(format!(
                    "argument name `{name}` must be letters, digits, `_` or `-`"
                )));
            }
            let value = encode_value(task, name, values)?;
            words.push(format!("{name}={value}"));
        }
        if !args.extra.is_empty() {
            words.push("--".into());
            words.extend(args.extra.iter().cloned());
        }
        Ok(Invocation {
            program: PROGRAM.into(),
            args: words,
            // Agent mode: never prompts, and prints only failures.
            env: vec![("MUST_AGENT".into(), "1".into())],
            state_dirs: vec![".must".into()],
        })
    }
}

fn is_word(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// One value as is; several as a JSON list (compound values are JSON in `must`). One value for a
/// parameter whose type is a list is still a list.
fn encode_value(task: &TaskInfo, name: &str, values: &[String]) -> Result<String, TaskError> {
    let list_typed = task
        .params
        .iter()
        .find(|p| p.name == name)
        .and_then(|p| p.ty.as_deref())
        .is_some_and(|ty| {
            let ty = ty.to_ascii_lowercase();
            ty.starts_with("list") || ty.starts_with('[') || ty.ends_with("[]")
        });
    match values {
        [one] if !list_typed => Ok(one.clone()),
        _ => serde_json::to_string(values)
            .map_err(|e| TaskError::BadValue(format!("cannot encode `{name}`: {e}"))),
    }
}

/// Reads `name(a: str, b: int = 3)`. A signature that does not parse gives no parameters.
fn parse_signature(signature: &str) -> Vec<Param> {
    let signature = signature.trim();
    let Some(open) = signature.find('(') else {
        return Vec::new();
    };
    let Some(inner) = signature[open + 1..].strip_suffix(')') else {
        return Vec::new();
    };
    let mut params = Vec::new();
    for piece in split_top_level(inner, ',') {
        let piece = piece.trim();
        if piece.is_empty() {
            continue;
        }
        match parse_param(piece) {
            Some(p) => params.push(p),
            None => return Vec::new(),
        }
    }
    params
}

fn parse_param(piece: &str) -> Option<Param> {
    let head = split_top_level(piece, '=').first().copied()?;
    // Everything after the first top-level `=` is the default, `=` signs included.
    let default = piece.get(head.len() + 1..);
    let (name, ty) = match head.split_once(':') {
        Some((name, ty)) => (name.trim(), Some(ty.trim())),
        None => (head.trim(), None),
    };
    if !is_word(name) {
        return None;
    }
    let default = default.map(unquote);
    Some(Param {
        name: name.to_owned(),
        kind: if default.is_some() {
            ParamKind::Optional
        } else {
            ParamKind::Required
        },
        default,
        ty: ty.filter(|t| !t.is_empty()).map(str::to_owned),
    })
}

/// A default written as a string literal, without its quotes; anything else as written.
fn unquote(text: &str) -> String {
    let text = text.trim();
    if text.len() >= 2 {
        for q in ['"', '\''] {
            if let Some(inner) = text.strip_prefix(q).and_then(|t| t.strip_suffix(q)) {
                return inner.replace(&format!("\\{q}"), &q.to_string());
            }
        }
    }
    text.to_owned()
}

/// Splits at `sep` outside quotes and brackets.
fn split_top_level(text: &str, sep: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut depth, mut quote, mut escaped, mut start) = (0_i32, None::<char>, false, 0);
    for (i, c) in text.char_indices() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            c if c == sep && depth == 0 => {
                parts.push(&text[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&text[start..]);
    parts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binary_on_path;

    const LIST: &str = r#"{"schema_version":1,"kind":"context","data":{"project":"x","must_version":"0.1.0","tasks":[{"id":"format-check","signature":"format-check","summary":"Formatting, as CI checks it.","safety":"read_only"},{"id":"format","signature":"format","summary":"Rewrite the sources.","safety":"idempotent"},{"id":"compile","signature":"compile","summary":"Compile everything.","effects":["@env"]},{"id":"release","signature":"release(target: str, version: str = \"1\")","summary":"Ship it.","safety":"destructive","effects":["@needs(build)"]},{"id":"deploy","signature":"deploy(regions: list[str])","summary":"Deploy."}],"exit_codes":[{"code":"0","meaning":"ok"}]}}"#;

    fn source() -> Source {
        Source {
            runner: "must",
            dir: "/p".into(),
            file: "Mustfile".into(),
            text: String::new(),
            detail: std::collections::BTreeMap::default(),
        }
    }

    fn tasks() -> Vec<TaskInfo> {
        Must.parse_list(&source(), LIST).unwrap()
    }

    fn task(name: &str) -> TaskInfo {
        tasks().into_iter().find(|t| t.name == name).unwrap()
    }

    fn args(named: &[(&str, &[&str])], extra: &[&str]) -> TaskArgs {
        TaskArgs {
            named: named
                .iter()
                .map(|(n, v)| ((*n).to_owned(), v.iter().map(|s| (*s).to_owned()).collect()))
                .collect(),
            extra: extra.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    #[test]
    fn detects_a_mustfile() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Must.detect(dir.path()).unwrap().is_none());
        std::fs::write(dir.path().join("Mustfile"), "task a() {}\n").unwrap();
        let s = Must.detect(dir.path()).unwrap().unwrap();
        assert_eq!((s.runner, s.file.as_str()), ("must", "Mustfile"));
        assert_eq!(s.dir, dir.path());
    }

    #[test]
    fn lists_with_the_context_command() {
        let c = Must.list_command(&source()).unwrap();
        assert_eq!(c.program, "must");
        assert_eq!(c.args, ["context", "--format=json"]);
    }

    #[test]
    fn must_context_diagnosis_only_replaces_the_run_flag_rejection() {
        let failure = "`must context --format=json` exited 2: `must run` does not accept `--format`; use `--event-format` for runtime metadata";
        let diagnosis = Must.list_error(failure.into());
        assert!(diagnosis.contains("must context --format=json"));
        assert!(diagnosis.contains("PATH"));
        assert!(!diagnosis.contains("--event-format"));
        for other in [
            "`must` is not installed (not found on PATH)",
            "`must context --format=json` exited 2: syntax error in Mustfile",
            "`must context --format=json` took longer than 30s",
        ] {
            assert_eq!(Must.list_error(other.into()), other);
        }
    }

    #[test]
    fn a_list_becomes_tasks_with_safety_and_params() {
        let all = tasks();
        assert_eq!(all.len(), 5);
        assert_eq!(task("format-check").safety, Safety::ReadOnly);
        assert_eq!(task("format").safety, Safety::Idempotent);
        assert_eq!(task("compile").safety, Safety::Unknown);
        let release = task("release");
        assert_eq!(release.safety, Safety::Destructive);
        assert_eq!(release.runner, "must");
        assert_eq!(release.summary, "Ship it.");
        assert!(!release.private && release.definition.is_none());
        assert_eq!(release.params.len(), 2);
        assert_eq!(release.params[0], {
            let mut p = Param::required("target");
            p.ty = Some("str".into());
            p
        });
        assert_eq!(release.params[1].name, "version");
        assert_eq!(release.params[1].kind, ParamKind::Optional);
        assert_eq!(release.params[1].default.as_deref(), Some("1"));
        assert_eq!(release.params[1].ty.as_deref(), Some("str"));
        assert_eq!(release.signature(), "release(target: str, version: str=1)");
    }

    #[test]
    fn signatures_are_read_with_care_and_never_fail() {
        assert_eq!(parse_signature("lint"), []);
        assert_eq!(parse_signature("lint()"), []);
        let p = parse_signature(r#"f(a, b: list[str] = ["x", "y"], c = 'q,r')"#);
        assert_eq!(p.len(), 3);
        assert_eq!(p[0], Param::required("a"));
        assert_eq!(p[1].default.as_deref(), Some(r#"["x", "y"]"#));
        assert_eq!(p[1].ty.as_deref(), Some("list[str]"));
        assert_eq!(p[2].default.as_deref(), Some("q,r"));
        for junk in ["f(", "f(a b)", "f(: x)", "f(1a!)", "(", ")"] {
            assert!(parse_signature(junk).is_empty(), "{junk}");
        }
    }

    #[test]
    fn bad_json_is_a_parse_error() {
        for bad in [
            "",
            "not json",
            "[]",
            "{}",
            r#"{"data":{}}"#,
            r#"{"data":{"tasks":{}}}"#,
            r#"{"kind":"other","data":{"tasks":[]}}"#,
            r#"{"data":{"tasks":[{"summary":"no id"}]}}"#,
        ] {
            assert!(
                matches!(
                    Must.parse_list(&source(), bad),
                    Err(TaskError::Parse { runner: "must", .. })
                ),
                "{bad}"
            );
        }
        // A missing kind is accepted, and so is an empty list.
        assert_eq!(
            Must.parse_list(&source(), r#"{"data":{"tasks":[]}}"#)
                .unwrap(),
            []
        );
    }

    #[test]
    fn show_prints_the_definition() {
        let c = Must
            .definition_command(&source(), &task("release"))
            .unwrap();
        assert_eq!(
            (c.program.as_str(), c.args.as_slice()),
            ("must", &["show".to_owned(), "release".to_owned()][..])
        );
    }

    #[test]
    fn a_run_is_agent_mode_and_the_flag_only_when_allowed() {
        let a = args(&[("target", &["prod"]), ("version", &["2"])], &[]);
        let plain = Must
            .run_command(&source(), &task("release"), &a, false)
            .unwrap();
        assert_eq!(plain.program, "must");
        assert_eq!(plain.args, ["run", "release", "target=prod", "version=2"]);
        assert_eq!(plain.env, [("MUST_AGENT".to_owned(), "1".to_owned())]);
        assert_eq!(plain.state_dirs, [".must"]);
        let destructive = Must
            .run_command(&source(), &task("release"), &a, true)
            .unwrap();
        assert_eq!(
            destructive.args,
            [
                "run",
                "--allow-destructive=release",
                "release",
                "target=prod",
                "version=2"
            ]
        );
    }

    #[test]
    fn lists_are_json_and_spaces_stay_in_one_word() {
        let a = args(
            &[
                ("regions", &["us east", "eu\"west"]),
                ("target", &["a b=c"]),
            ],
            &["--release", "x y"],
        );
        let inv = Must
            .run_command(&source(), &task("deploy"), &a, false)
            .unwrap();
        assert_eq!(
            inv.args,
            [
                "run",
                "deploy",
                r#"regions=["us east","eu\"west"]"#,
                "target=a b=c",
                "--",
                "--release",
                "x y"
            ]
        );
        // A single value for a list-typed parameter is still a list.
        let one = args(&[("regions", &["a"])], &[]);
        let inv = Must
            .run_command(&source(), &task("deploy"), &one, false)
            .unwrap();
        assert_eq!(inv.args, ["run", "deploy", r#"regions=["a"]"#]);
    }

    #[test]
    fn dash_words_are_values_or_follow_the_separator() {
        // Verified with must 0.1.0: `name=--version` is a value and words after `--` go to the
        // task, so neither can become an option of `must` itself.
        let a = args(&[("target", &["--version", "-C x"])], &["--help"]);
        let inv = Must
            .run_command(&source(), &task("release"), &a, false)
            .unwrap();
        assert_eq!(
            inv.args,
            [
                "run",
                "release",
                r#"target=["--version","-C x"]"#,
                "--",
                "--help"
            ]
        );
        let t = TaskInfo {
            name: "-C".into(),
            ..task("release")
        };
        assert!(
            Must.run_command(&source(), &t, &args(&[], &[]), false)
                .is_err()
        );
    }

    #[test]
    fn names_that_are_not_words_are_refused() {
        for bad in ["a b", "x=1", "", "--flag y", "a;b"] {
            let a = args(&[(bad, &["1"])], &[]);
            assert!(
                matches!(
                    Must.run_command(&source(), &task("format"), &a, false),
                    Err(TaskError::BadValue(_))
                ),
                "{bad}"
            );
        }
        // Unknown but well-formed names are must's to report.
        let a = args(&[("nope", &["1"])], &[]);
        assert!(
            Must.run_command(&source(), &task("format"), &a, false)
                .is_ok()
        );
    }

    #[test]
    #[ignore = "needs a must with `must context` on PATH (built from ../must)"]
    #[allow(clippy::disallowed_methods)] // runs the real binary
    fn the_real_must_list_parses() {
        assert!(binary_on_path("must"), "`must` is not on PATH");
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("Mustfile"),
            "project \"demo\" {\n    description = \"demo\"\n}\n\n\
             ## Check it.\n@safety(\"read_only\")\ncheck-it:\n    true\n\n\
             ## Say hello.\nhello name=\"world\" times=1:\n    echo {{name}}\n",
        )
        .unwrap();
        let source = Must.detect(dir.path()).unwrap().unwrap();
        let cmd = Must.list_command(&source).unwrap();
        let out = std::process::Command::new(&cmd.program)
            .args(&cmd.args)
            .current_dir(&source.dir)
            .output()
            .expect("run must");
        assert!(
            out.status.success(),
            "must failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let tasks = Must
            .parse_list(&source, &String::from_utf8_lossy(&out.stdout))
            .unwrap();
        let by = |n: &str| tasks.iter().find(|t| t.name == n).unwrap();
        assert_eq!(by("check-it").safety, Safety::ReadOnly);
        assert_eq!(by("check-it").summary, "Check it.");
        let hello = by("hello");
        assert_eq!(hello.params.len(), 2);
        assert_eq!(hello.params[0].name, "name");
        assert_eq!(hello.params[0].kind, ParamKind::Optional);
        assert_eq!(hello.params[0].default.as_deref(), Some("world"));
        assert_eq!(hello.params[1].default.as_deref(), Some("1"));
    }
}
