//! The `just` adapter: a `justfile`.
//!
//! Recipes are listed with `just --dump --dump-format json`, run in the folder of the file. A
//! recipe takes positional parameters, so a run binds the named arguments to them in order.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Map, Value};

use crate::runner::read_source;
use crate::{Invocation, Param, ParamKind, Runner, Safety, Source, TaskArgs, TaskError, TaskInfo};

const PROGRAM: &str = "just";
/// The line `definition` starts with when the recipe has attributes, before its body.
const ATTRIBUTES_HEADER: &str = "# attributes: ";

/// The `just` adapter.
pub struct Just;

impl Runner for Just {
    fn id(&self) -> &'static str {
        "just"
    }

    fn detect(&self, dir: &Path) -> Result<Option<Source>, TaskError> {
        Ok(
            read_source(dir, &["justfile", "Justfile", ".justfile"])?.map(|(file, text)| Source {
                runner: "just",
                dir: dir.to_path_buf(),
                file,
                text,
                detail: BTreeMap::new(),
            }),
        )
    }

    fn list_command(&self, _source: &Source) -> Option<Invocation> {
        // The host runs it in `source.dir`, where `just` finds the file itself.
        Some(Invocation {
            program: PROGRAM.into(),
            args: vec!["--dump".into(), "--dump-format".into(), "json".into()],
            ..Invocation::default()
        })
    }

    fn parse_list(&self, _source: &Source, stdout: &str) -> Result<Vec<TaskInfo>, TaskError> {
        let parse = |reason: String| TaskError::Parse {
            runner: "just",
            reason,
        };
        let root: Value =
            serde_json::from_str(stdout).map_err(|e| parse(format!("not JSON: {e}")))?;
        let Some(root) = root.as_object() else {
            return Err(parse("expected a JSON object".into()));
        };
        if !root.contains_key("recipes") {
            return Err(parse("missing `recipes`".into()));
        }
        let mut out = Vec::new();
        collect(root, &mut out, 0).map_err(parse)?;
        Ok(out)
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
                "`{}` is not a recipe name",
                task.name
            )));
        }
        if let Some(note) = task.unsupported.as_ref().filter(|_| !args.named.is_empty()) {
            return Err(TaskError::Unsupported(note.clone()));
        }
        let positional = bind_positional(task, args)?;
        let mut words = Vec::new();
        if allow_destructive {
            words.push("--yes".to_owned());
        }
        words.push(task.name.clone());
        words.extend(positional);
        Ok(Invocation {
            program: PROGRAM.into(),
            args: words,
            ..Invocation::default()
        })
    }
}

/// Binds named arguments to the positional words `just` takes, in parameter order, and appends
/// `args.extra` (which only a final variadic parameter can take).
///
/// - A required parameter must be given.
/// - An optional one may be left out only when no later parameter is given; otherwise its plain
///   default fills the gap.
/// - A variadic takes all its values; `extra` words count as more of them.
/// - A name that is no parameter is [`TaskError::UnknownArg`], and several values for a single
///   parameter are [`TaskError::BadValue`].
pub(crate) fn bind_positional(task: &TaskInfo, args: &TaskArgs) -> Result<Vec<String>, TaskError> {
    let known = || task.params.iter().map(|p| p.name.clone()).collect();
    if let Some((name, _)) = args
        .named
        .iter()
        .find(|(n, _)| !task.params.iter().any(|p| &p.name == n))
    {
        return Err(TaskError::UnknownArg {
            task: task.name.clone(),
            arg: name.clone(),
            known: known(),
        });
    }
    let last_variadic = matches!(
        task.params.last().map(|p| p.kind),
        Some(ParamKind::Variadic { .. })
    );
    if !args.extra.is_empty() && !last_variadic {
        return Err(TaskError::Unsupported(format!(
            "recipe `{}` has no variadic parameter, so extra words would be read as other \
             recipes or arguments; name its parameters in `args` instead",
            task.name
        )));
    }
    let missing = |p: &Param| TaskError::MissingArg {
        task: task.name.clone(),
        arg: p.name.clone(),
    };
    // What each parameter is given; the extra words belong to the final variadic.
    let given: Vec<Option<Vec<String>>> = task
        .params
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let mut values = args.get(&p.name).cloned().unwrap_or_default();
            if i + 1 == task.params.len() && last_variadic {
                values.extend(args.extra.iter().cloned());
            }
            (!values.is_empty()).then_some(values)
        })
        .collect();
    let last_given = given.iter().rposition(Option::is_some);
    let mut out = Vec::new();
    for (i, (param, values)) in task.params.iter().zip(given).enumerate() {
        let filling_gap = last_given.is_some_and(|last| i < last);
        match (&param.kind, values) {
            (ParamKind::Variadic { .. }, Some(values)) => out.extend(values),
            (ParamKind::Variadic { at_least_one }, None) => {
                if *at_least_one {
                    return Err(missing(param));
                }
            }
            (_, Some(values)) => match <[String; 1]>::try_from(values) {
                Ok([one]) => out.push(one),
                Err(many) => {
                    return Err(TaskError::BadValue(format!(
                        "`{}` takes one value, got {}",
                        param.name,
                        many.len()
                    )));
                }
            },
            (ParamKind::Required, None) => return Err(missing(param)),
            (ParamKind::Optional, None) if filling_gap => match &param.default {
                Some(default) => out.push(default.clone()),
                None => {
                    return Err(TaskError::BadValue(format!(
                        "`{}` has a default that is not plain text, so it cannot be skipped \
                         while a later parameter is given; give `{}` too",
                        param.name, param.name
                    )));
                }
            },
            (ParamKind::Optional, None) => {}
        }
    }
    Ok(out)
}

/// Adds the recipes of `node` and, below it, of its modules.
fn collect(node: &Map<String, Value>, out: &mut Vec<TaskInfo>, depth: usize) -> Result<(), String> {
    if depth > 16 {
        return Err("modules nested too deeply".into());
    }
    if let Some(recipes) = node.get("recipes").and_then(Value::as_object) {
        for (key, recipe) in recipes {
            out.push(task_of(key, recipe)?);
        }
    }
    if let Some(modules) = node.get("modules").and_then(Value::as_object) {
        for module in modules.values().filter_map(Value::as_object) {
            collect(module, out, depth + 1)?;
        }
    }
    Ok(())
}

fn task_of(key: &str, recipe: &Value) -> Result<TaskInfo, String> {
    let Some(recipe) = recipe.as_object() else {
        return Err(format!("recipe `{key}` is not an object"));
    };
    let name = recipe
        .get("namepath")
        .and_then(Value::as_str)
        .or_else(|| recipe.get("name").and_then(Value::as_str))
        .unwrap_or(key)
        .to_owned();
    let attributes = attributes_of(recipe);
    let raw_params: &[Value] = recipe
        .get("parameters")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice);
    let params = raw_params.iter().map(param_of).collect::<Vec<_>>();
    let options: Vec<String> = raw_params.iter().flat_map(options_of).collect();
    let summary = recipe
        .get("doc")
        .and_then(Value::as_str)
        .and_then(|d| d.lines().next())
        .unwrap_or_default()
        .trim()
        .to_owned();
    let private = recipe
        .get("private")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || name.rsplit("::").next().is_some_and(|n| n.starts_with('_'));
    let safety = if attributes.iter().any(|a| a == "confirm") {
        Safety::Destructive
    } else {
        Safety::Unknown
    };
    let mut definition = String::new();
    if !attributes.is_empty() {
        definition.push_str(ATTRIBUTES_HEADER);
        definition.push_str(&attributes.join(", "));
        definition.push('\n');
    }
    definition.push_str(&body_text(recipe.get("body")));
    let unsupported = (!options.is_empty()).then(|| {
        format!(
            "recipe `{name}` takes options ({}) that cannot be bound to named arguments; \
             pass them in `extra`, in the order `just` expects",
            options.join(", ")
        )
    });
    Ok(TaskInfo {
        runner: "just".into(),
        name,
        summary,
        params,
        safety,
        private,
        definition: Some(definition),
        unsupported,
    })
}

/// Attribute names, in order: `"private"` and `{"confirm": "sure?"}` are `private`, `confirm`.
fn attributes_of(recipe: &Map<String, Value>) -> Vec<String> {
    let mut names = Vec::new();
    for attribute in recipe
        .get("attributes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        match attribute {
            Value::String(s) => names.push(s.clone()),
            Value::Object(o) => names.extend(o.keys().cloned()),
            _ => {}
        }
    }
    names
}

fn param_of(p: &Value) -> Param {
    let name = p
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let default = p.get("default").and_then(Value::as_str).map(str::to_owned);
    let has_default = p.get("default").is_some_and(|d| !d.is_null());
    let kind = match p.get("kind").and_then(Value::as_str) {
        Some("plus") => ParamKind::Variadic { at_least_one: true },
        Some("star") => ParamKind::Variadic {
            at_least_one: false,
        },
        _ if has_default => ParamKind::Optional,
        _ => ParamKind::Required,
    };
    Param {
        name,
        kind,
        default,
        ty: None,
    }
}

/// `--long` and `-s` spellings of a parameter that is an option (`[arg(long=...)]`).
fn options_of(p: &Value) -> Vec<String> {
    let name = p.get("name").and_then(Value::as_str).unwrap_or_default();
    let mut out = Vec::new();
    if let Some(long) = p.get("long").and_then(Value::as_str) {
        out.push(format!("--{long} ({name})"));
    }
    if let Some(short) = p.get("short").and_then(Value::as_str) {
        out.push(format!("-{short} ({name})"));
    }
    out
}

/// The recipe body as text: each line's fragments joined, interpolations as `{{name}}`.
fn body_text(body: Option<&Value>) -> String {
    let lines = body
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let line_text = |line: &Value| -> String {
        match line {
            Value::String(s) => s.clone(),
            Value::Array(fragments) => fragments.iter().map(fragment_text).collect(),
            _ => String::new(),
        }
    };
    lines.iter().map(line_text).collect::<Vec<_>>().join("\n")
}

fn fragment_text(fragment: &Value) -> String {
    match fragment {
        Value::String(s) => s.clone(),
        Value::Array(items) => {
            // An interpolation is a list holding one expression, `["variable", "x"]`.
            let expression = match items.as_slice() {
                [Value::Array(inner)] => inner.as_slice(),
                other => other,
            };
            match expression {
                [Value::String(kind), Value::String(name)] if kind == "variable" => {
                    format!("{{{{{name}}}}}")
                }
                _ => "{{…}}".to_owned(),
            }
        }
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binary_on_path;

    // Recipes as `just --dump --dump-format json` (1.59) prints them, trimmed of the fields the
    // adapter does not read.
    const LIST: &str = r#"{"first":"build","modules":{"mod":{"modules":{},"recipes":{"inner":{"attributes":[],"body":[["echo ",[["variable","x"]]]],"dependencies":[],"doc":"inner","name":"inner","parameters":[{"default":null,"flag":false,"kind":"singular","long":null,"name":"x","short":null}],"private":false,"namepath":"mod::inner"},"_hidden":{"attributes":[],"body":[["true"]],"doc":null,"name":"_hidden","parameters":[],"private":true,"namepath":"mod::_hidden"}}}},"recipes":{"_private":{"attributes":[],"body":[["echo hi"]],"dependencies":[],"doc":null,"name":"_private","parameters":[],"private":true,"namepath":"_private"},"all":{"attributes":[],"body":[["echo ",[["call","uppercase",["variable","rest"]]]]],"dependencies":[],"doc":null,"name":"all","parameters":[{"default":null,"flag":false,"kind":"star","long":null,"name":"rest","short":null}],"private":false,"namepath":"all"},"build":{"attributes":[],"body":[["echo build ",[["variable","target"]]]],"dependencies":[],"doc":"Build it","name":"build","parameters":[{"default":"debug","flag":false,"kind":"singular","long":null,"name":"target","short":null}],"private":false,"namepath":"build"},"deploy":{"attributes":[{"confirm":"really?"},{"doc":"Ship it"}],"body":[["./deploy ",[["variable","env"]]]],"dependencies":[],"doc":"Ship it","name":"deploy","parameters":[{"default":null,"flag":false,"kind":"singular","long":null,"name":"env","short":null}],"private":false,"namepath":"deploy"},"test":{"attributes":[],"body":[["cargo test ",[["variable","args"]]]],"dependencies":[],"doc":null,"name":"test","parameters":[{"default":null,"flag":false,"kind":"plus","long":null,"name":"args","short":null}],"private":false,"namepath":"test"},"multi":{"attributes":["private"],"body":[["echo one"],["echo two"]],"dependencies":[],"doc":"First line\nsecond","name":"multi","parameters":[],"private":false,"namepath":"multi"},"opt":{"attributes":[{"arg":{"help":null,"long":"verbose","name":"v","short":"v","value":"yes"}}],"body":[["echo ",[["variable","v"]]]],"dependencies":[],"doc":null,"name":"opt","parameters":[{"default":"no","flag":false,"kind":"singular","long":"verbose","name":"v","short":"v","value":"yes"},{"default":"x","flag":false,"kind":"singular","long":null,"name":"name","short":null}],"private":false,"namepath":"opt"},"dflt":{"attributes":[],"body":[["echo"]],"dependencies":[],"doc":null,"name":"dflt","parameters":[{"default":["call","env","A","b"],"flag":false,"kind":"singular","long":null,"name":"x","short":null},{"default":"2","flag":false,"kind":"singular","long":null,"name":"y","short":null}],"private":false,"namepath":"dflt"}}}"#;

    fn source() -> Source {
        Source {
            runner: "just",
            dir: "/p".into(),
            file: "justfile".into(),
            text: String::new(),
            detail: BTreeMap::default(),
        }
    }

    fn task(name: &str) -> TaskInfo {
        Just.parse_list(&source(), LIST)
            .unwrap()
            .into_iter()
            .find(|t| t.name == name)
            .unwrap_or_else(|| panic!("no recipe {name}"))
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

    fn run(name: &str, a: &TaskArgs, destructive: bool) -> Result<Vec<String>, TaskError> {
        Just.run_command(&source(), &task(name), a, destructive)
            .map(|i| i.args)
    }

    #[test]
    fn detects_the_first_of_the_three_names() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Just.detect(dir.path()).unwrap().is_none());
        std::fs::write(dir.path().join(".justfile"), "a:\n").unwrap();
        assert_eq!(Just.detect(dir.path()).unwrap().unwrap().file, ".justfile");
        std::fs::write(dir.path().join("justfile"), "b:\n").unwrap();
        let s = Just.detect(dir.path()).unwrap().unwrap();
        assert_eq!(
            (s.file.as_str(), s.text.as_str(), s.runner),
            ("justfile", "b:\n", "just")
        );
    }

    #[test]
    fn lists_with_the_json_dump() {
        let c = Just.list_command(&source()).unwrap();
        assert_eq!(c.program, "just");
        assert_eq!(c.args, ["--dump", "--dump-format", "json"]);
    }

    #[test]
    fn recipes_and_module_recipes_are_listed() {
        let all = Just.parse_list(&source(), LIST).unwrap();
        let mut names: Vec<&str> = all.iter().map(|t| t.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "_private",
                "all",
                "build",
                "deploy",
                "dflt",
                "mod::_hidden",
                "mod::inner",
                "multi",
                "opt",
                "test"
            ]
        );
        let build = task("build");
        assert_eq!(build.summary, "Build it");
        assert_eq!(build.safety, Safety::Unknown);
        assert!(!build.private);
        assert_eq!(build.params.len(), 1);
        assert_eq!(build.params[0].kind, ParamKind::Optional);
        assert_eq!(build.params[0].default.as_deref(), Some("debug"));
        assert_eq!(build.definition.as_deref(), Some("echo build {{target}}"));
        assert_eq!(task("mod::inner").summary, "inner");
        assert_eq!(task("mod::inner").params[0], Param::required("x"));
        assert_eq!(task("multi").summary, "First line");
        assert_eq!(
            task("multi").definition.as_deref(),
            Some("# attributes: private\necho one\necho two")
        );
    }

    #[test]
    fn private_recipes_are_marked_not_dropped() {
        assert!(task("_private").private);
        assert!(task("mod::_hidden").private);
        assert!(!task("mod::inner").private);
    }

    #[test]
    fn variadics_and_non_plain_defaults() {
        assert_eq!(
            task("test").params[0].kind,
            ParamKind::Variadic { at_least_one: true }
        );
        assert_eq!(
            task("all").params[0].kind,
            ParamKind::Variadic {
                at_least_one: false
            }
        );
        let dflt = task("dflt");
        assert_eq!(dflt.params[0].kind, ParamKind::Optional);
        assert_eq!(dflt.params[0].default, None);
        assert_eq!(dflt.params[1].default.as_deref(), Some("2"));
        assert_eq!(task("all").definition.as_deref(), Some("echo {{…}}"));
        assert_eq!(
            task("test").definition.as_deref(),
            Some("cargo test {{args}}")
        );
    }

    #[test]
    fn confirm_means_destructive_and_attributes_head_the_definition() {
        let deploy = task("deploy");
        assert_eq!(deploy.safety, Safety::Destructive);
        assert_eq!(
            deploy.definition.as_deref(),
            Some("# attributes: confirm, doc\n./deploy {{env}}")
        );
        assert!(
            Just.parse_list(&source(), LIST)
                .unwrap()
                .iter()
                .all(|t| t.safety != Safety::ReadOnly)
        );
        let bare = r#"{"recipes":{"x":{"attributes":[{"confirm":null}],"body":[],"name":"x","namepath":"x","parameters":[]}}}"#;
        let t = &Just.parse_list(&source(), bare).unwrap()[0];
        assert_eq!(t.safety, Safety::Destructive);
        let bare = r#"{"recipes":{"x":{"attributes":["confirm"],"body":[],"name":"x","namepath":"x","parameters":[]}}}"#;
        assert_eq!(
            Just.parse_list(&source(), bare).unwrap()[0].safety,
            Safety::Destructive
        );
    }

    #[test]
    fn bad_output_is_a_parse_error() {
        for bad in ["", "nope", "[]", "{}", r#"{"recipes":{"a":1}}"#] {
            assert!(
                matches!(
                    Just.parse_list(&source(), bad),
                    Err(TaskError::Parse { runner: "just", .. })
                ),
                "{bad}"
            );
        }
        assert_eq!(Just.parse_list(&source(), r#"{"recipes":{}}"#).unwrap(), []);
    }

    #[test]
    fn yes_only_when_a_person_allowed_it() {
        let a = args(&[("env", &["prod"])], &[]);
        assert_eq!(run("deploy", &a, false).unwrap(), ["deploy", "prod"]);
        assert_eq!(
            run("deploy", &a, true).unwrap(),
            ["--yes", "deploy", "prod"]
        );
        let inv = Just
            .run_command(&source(), &task("deploy"), &a, false)
            .unwrap();
        assert_eq!(inv.program, "just");
        assert!(inv.env.is_empty() && inv.state_dirs.is_empty());
    }

    #[test]
    fn values_bind_in_parameter_order_whatever_the_order_given() {
        let t = TaskInfo {
            params: vec![Param::required("a"), Param::required("b")],
            ..task("build")
        };
        let given = args(&[("b", &["2 x"]), ("a", &["1"])], &[]);
        assert_eq!(bind_positional(&t, &given).unwrap(), ["1", "2 x"]);
    }

    fn optionals() -> TaskInfo {
        let opt = |name: &str, default: Option<&str>| Param {
            name: name.into(),
            kind: ParamKind::Optional,
            default: default.map(str::to_owned),
            ty: None,
        };
        TaskInfo {
            params: vec![
                Param::required("a"),
                opt("b", Some("bee")),
                opt("c", None),
                opt("d", Some("dee")),
            ],
            ..task("build")
        }
    }

    #[test]
    fn optionals_may_be_left_out_only_at_the_end() {
        let t = optionals();
        let bind = |n: &[(&str, &[&str])]| bind_positional(&t, &args(n, &[]));
        assert_eq!(bind(&[("a", &["1"])]).unwrap(), ["1"]);
        assert_eq!(bind(&[("a", &["1"]), ("b", &["2"])]).unwrap(), ["1", "2"]);
        assert_eq!(
            bind(&[("a", &["1"]), ("b", &["2"]), ("c", &["3"]), ("d", &["4"])]).unwrap(),
            ["1", "2", "3", "4"]
        );
        // `c` has no plain default, so `d` cannot be given without it.
        assert!(matches!(
            bind(&[("a", &["1"]), ("d", &["4"])]),
            Err(TaskError::BadValue(m)) if m.contains("`c`")
        ));
        // `b` is skipped while `c` is given, so its default fills the gap.
        assert_eq!(
            bind(&[("a", &["1"]), ("c", &["3"])]).unwrap(),
            ["1", "bee", "3"]
        );
    }

    #[test]
    fn binding_errors_name_the_problem() {
        let t = task("deploy");
        assert_eq!(
            bind_positional(&t, &args(&[], &[])),
            Err(TaskError::MissingArg {
                task: "deploy".into(),
                arg: "env".into()
            })
        );
        assert_eq!(
            bind_positional(&t, &args(&[("env", &["a"]), ("zone", &["b"])], &[])),
            Err(TaskError::UnknownArg {
                task: "deploy".into(),
                arg: "zone".into(),
                known: vec!["env".into()]
            })
        );
        assert!(matches!(
            bind_positional(&t, &args(&[("env", &["a", "b"])], &[])),
            Err(TaskError::BadValue(m)) if m.contains("env")
        ));
        // No parameters at all: everything is unknown.
        assert!(matches!(
            bind_positional(&task("multi"), &args(&[("x", &["1"])], &[])),
            Err(TaskError::UnknownArg { known, .. }) if known.is_empty()
        ));
    }

    #[test]
    fn variadics_take_all_values_and_the_extra_words() {
        assert_eq!(
            run("test", &args(&[("args", &["a", "b c"])], &[]), false).unwrap(),
            ["test", "a", "b c"]
        );
        assert_eq!(
            run("test", &args(&[], &["--nocapture"]), false).unwrap(),
            ["test", "--nocapture"]
        );
        assert_eq!(
            run("test", &args(&[("args", &["a"])], &["--x"]), false).unwrap(),
            ["test", "a", "--x"]
        );
        assert_eq!(
            run("test", &args(&[], &[]), false),
            Err(TaskError::MissingArg {
                task: "test".into(),
                arg: "args".into()
            })
        );
        assert_eq!(run("all", &args(&[], &[]), false).unwrap(), ["all"]);
        assert_eq!(
            run("all", &args(&[], &["x", "y"]), true).unwrap(),
            ["--yes", "all", "x", "y"]
        );
    }

    #[test]
    fn extra_words_need_a_variadic_parameter() {
        for name in ["build", "multi", "deploy"] {
            let a = args(&[], &["--x"]);
            assert!(
                matches!(run(name, &a, false), Err(TaskError::Unsupported(m)) if m.contains("variadic")),
                "{name}"
            );
        }
    }

    #[test]
    fn recipes_with_options_are_listed_but_refuse_named_arguments() {
        let opt = task("opt");
        assert_eq!(opt.params.len(), 2);
        assert_eq!(
            opt.definition.as_deref(),
            Some("# attributes: arg\necho {{v}}")
        );
        let note = opt.unsupported.as_deref().unwrap();
        assert!(
            note.contains("extra") && note.contains("--verbose (v)"),
            "{note}"
        );
        assert!(task("build").unsupported.is_none());
        // Named arguments are refused with the note itself.
        let err = run("opt", &args(&[("name", &["n"])], &[]), false).unwrap_err();
        assert_eq!(err, TaskError::Unsupported(note.to_owned()));
        // Nothing to bind is fine, and so are extra words for a final variadic.
        assert_eq!(run("opt", &args(&[], &[]), false).unwrap(), ["opt"]);
        let variadic = TaskInfo {
            params: vec![Param {
                name: "rest".into(),
                kind: ParamKind::Variadic {
                    at_least_one: false,
                },
                default: None,
                ty: None,
            }],
            ..opt
        };
        let inv = Just
            .run_command(&source(), &variadic, &args(&[], &["--verbose", "x"]), false)
            .unwrap();
        assert_eq!(inv.args, ["opt", "--verbose", "x"]);
    }

    #[test]
    fn dash_words_after_the_recipe_name_are_recipe_arguments() {
        // Verified with just 1.59: once the recipe name is read, `just` passes every later word
        // (`--justfile=/nope`, `-f`, `--shell=x`) to the recipe instead of parsing it as an
        // option, so values and extra words can be passed through as they are.
        let a = args(&[("args", &["--justfile=/nope", "-f"])], &["--shell=x"]);
        assert_eq!(
            run("test", &a, false).unwrap(),
            ["test", "--justfile=/nope", "-f", "--shell=x"]
        );
        let a = args(&[("env", &["--yes"])], &[]);
        assert_eq!(run("deploy", &a, false).unwrap(), ["deploy", "--yes"]);
    }

    #[test]
    fn names_that_look_like_options_are_refused() {
        let t = TaskInfo {
            name: "--dry-run".into(),
            ..task("build")
        };
        assert!(matches!(
            Just.run_command(&source(), &t, &args(&[], &[]), false),
            Err(TaskError::BadValue(_))
        ));
    }

    #[test]
    #[ignore = "needs the real `just` on PATH"]
    #[allow(clippy::disallowed_methods)] // runs the real binary
    fn the_real_just_dump_parses() {
        assert!(binary_on_path("just"), "`just` is not on PATH");
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("justfile"),
            "mod sub\n\n# Build it\nbuild target=\"debug\":\n    echo {{target}}\n\n[confirm]\nship +files:\n    echo {{files}}\n\n_hidden:\n    true\n\n[arg('v', long='verbose')]\nopt v='no':\n    echo {{v}}\n",
        )
        .unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(
            dir.path().join("sub/justfile"),
            "inner x:\n    echo {{x}}\n",
        )
        .unwrap();
        let source = Just.detect(dir.path()).unwrap().unwrap();
        let cmd = Just.list_command(&source).unwrap();
        let out = std::process::Command::new(&cmd.program)
            .args(&cmd.args)
            .current_dir(&source.dir)
            .output()
            .expect("run just");
        assert!(
            out.status.success(),
            "just failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let tasks = Just
            .parse_list(&source, &String::from_utf8_lossy(&out.stdout))
            .unwrap();
        let by = |n: &str| tasks.iter().find(|t| t.name == n).unwrap();
        assert_eq!(by("build").summary, "Build it");
        assert_eq!(by("build").params[0].default.as_deref(), Some("debug"));
        assert_eq!(by("ship").safety, Safety::Destructive);
        assert!(by("_hidden").private);
        assert_eq!(by("sub::inner").params.len(), 1);
        assert!(by("opt").unsupported.is_some() && by("build").unsupported.is_none());
    }
}
