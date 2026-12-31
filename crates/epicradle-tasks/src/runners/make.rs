//! `make`: targets found by reading the Makefile by hand.
//!
//! `make` has no machine-readable target list, and a target may be a file rather than a task, so
//! this reads conservatively: a target is listed when it is declared `.PHONY` or documented with a
//! `##` comment, or (in a Makefile with no `.PHONY` line at all) when it is a plain target.

use std::collections::BTreeMap;
use std::path::Path;

use crate::{Invocation, Runner, Safety, Source, TaskArgs, TaskError, TaskInfo, read_source};

/// File names tried, in make's own order.
const FILES: [&str; 3] = ["GNUmakefile", "makefile", "Makefile"];
/// Most lines of a target's definition.
const MAX_DEFINITION_LINES: usize = 80;

/// The `make` adapter.
pub struct Make;

impl Runner for Make {
    fn id(&self) -> &'static str {
        "make"
    }

    fn detect(&self, dir: &Path) -> Result<Option<Source>, TaskError> {
        Ok(read_source(dir, &FILES)?.map(|(file, text)| Source {
            runner: "make",
            dir: dir.to_path_buf(),
            file,
            text,
            detail: BTreeMap::new(),
        }))
    }

    fn list_command(&self, _source: &Source) -> Option<Invocation> {
        None
    }

    fn parse_list(&self, source: &Source, _stdout: &str) -> Result<Vec<TaskInfo>, TaskError> {
        let parsed = scan(&source.text);
        Ok(parsed
            .targets
            .into_iter()
            .filter(|t| {
                !parsed.has_phony_line || parsed.phony.contains(&t.name) || !t.doc.is_empty()
            })
            .map(|t| TaskInfo {
                runner: "make".into(),
                private: t.name.starts_with('_'),
                name: t.name,
                summary: t.doc,
                params: Vec::new(),
                safety: Safety::Unknown,
                definition: Some(t.lines.join("\n")),
                unsupported: None,
            })
            .collect())
    }

    fn run_command(
        &self,
        _source: &Source,
        task: &TaskInfo,
        args: &TaskArgs,
        _allow_destructive: bool,
    ) -> Result<Invocation, TaskError> {
        let mut words = vec![checked_name(&task.name)?.to_owned()];
        for (name, values) in &args.named {
            if !valid_variable(name) {
                return Err(TaskError::BadValue(format!(
                    "`{name}` is not a valid make variable name (letters, digits, `_`; not starting with a digit)"
                )));
            }
            let [value] = values.as_slice() else {
                return Err(TaskError::BadValue(format!(
                    "`{name}` takes one value; make variables cannot be lists"
                )));
            };
            words.push(format!("{name}={value}"));
        }
        // Extra words are more targets or `NAME=value` settings. A word with a dash would be an
        // option of make itself (`-f other.mk`, `-C dir`) and could swap the file that runs.
        if let Some(option) = args.extra.iter().find(|w| w.starts_with('-')) {
            return Err(TaskError::BadValue(format!(
                "`{option}` would be read as an option of make, not a word for the task; pass variables in `args`"
            )));
        }
        words.extend(args.extra.iter().cloned());
        Ok(Invocation {
            program: "make".into(),
            args: words,
            env: Vec::new(),
            state_dirs: Vec::new(),
        })
    }
}

/// A target name that cannot be read as a `make` flag.
fn checked_name(name: &str) -> Result<&str, TaskError> {
    if name.is_empty() || name.starts_with('-') {
        return Err(TaskError::BadValue(format!(
            "target name `{name}` must not be empty or start with `-`"
        )));
    }
    Ok(name)
}

/// `[A-Za-z_][A-Za-z0-9_]*`.
fn valid_variable(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `[A-Za-z0-9_][A-Za-z0-9_./-]*`.
fn valid_target(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || "_./-".contains(c))
}

#[derive(Debug)]
struct Target {
    name: String,
    doc: String,
    lines: Vec<String>,
}

#[derive(Debug, Default)]
struct Scan {
    targets: Vec<Target>,
    phony: Vec<String>,
    has_phony_line: bool,
}

/// What one line at column 0 declares.
enum Rule {
    /// `a b: deps ## doc`
    Targets { names: Vec<String>, doc: String },
    /// `.PHONY: a b`
    Phony(Vec<String>),
}

fn scan(text: &str) -> Scan {
    let mut out = Scan::default();
    let mut define_depth = 0usize;
    let mut doc_above = String::new();
    // Entries of `out.targets` that the recipe lines being read belong to.
    let mut current: Vec<usize> = Vec::new();
    let mut continued = false;
    let mut lines = text.lines();
    while let Some(raw) = lines.next() {
        let line = raw.trim_end();
        if continued {
            // The previous recipe line ended in a backslash: this one is part of it.
            continued = line.ends_with('\\');
            push_recipe(&mut out, &current, line);
            continue;
        }
        if define_depth > 0 {
            let word = directive_word(line);
            if word == "define" {
                define_depth += 1;
            } else if word == "endef" {
                define_depth -= 1;
            }
            continue;
        }
        if line.starts_with('\t') {
            if !current.is_empty() {
                continued = line.ends_with('\\');
                push_recipe(&mut out, &current, line);
            }
            continue;
        }
        if line.trim().is_empty() {
            // Blank lines may sit between recipe lines; they end nothing and are not kept.
            doc_above.clear();
            continue;
        }
        current.clear();
        if directive_word(line) == "define" {
            define_depth = 1;
            doc_above.clear();
            continue;
        }
        if let Some(doc) = line.strip_prefix("##") {
            doc.trim().clone_into(&mut doc_above);
            continue;
        }
        match parse_rule(line) {
            Some(Rule::Phony(names)) => {
                out.has_phony_line = true;
                out.phony.extend(names);
                // `.PHONY: a \` continues on the next lines.
                let mut more = line.ends_with('\\');
                while more {
                    let Some(next) = lines.next() else { break };
                    let next = next.trim_end();
                    more = next.ends_with('\\');
                    out.phony.extend(
                        next.trim_end_matches('\\')
                            .split_whitespace()
                            .filter(|w| valid_target(w))
                            .map(str::to_owned),
                    );
                }
            }
            Some(Rule::Targets { names, doc }) => {
                let doc = if doc.is_empty() {
                    std::mem::take(&mut doc_above)
                } else {
                    doc
                };
                for name in names {
                    current.push(add_target(&mut out, name, &doc, line));
                }
            }
            None => {}
        }
        doc_above.clear();
    }
    out
}

/// Adds the declaration to the target of that name, creating it first if need be.
fn add_target(out: &mut Scan, name: String, doc: &str, line: &str) -> usize {
    if let Some(i) = out.targets.iter().position(|t| t.name == name) {
        let t = &mut out.targets[i];
        if t.doc.is_empty() {
            doc.clone_into(&mut t.doc);
        }
        if t.lines.len() < MAX_DEFINITION_LINES {
            t.lines.push(line.to_owned());
        }
        return i;
    }
    out.targets.push(Target {
        name,
        doc: doc.to_owned(),
        lines: vec![line.to_owned()],
    });
    out.targets.len() - 1
}

fn push_recipe(out: &mut Scan, current: &[usize], line: &str) {
    for &i in current {
        let t = &mut out.targets[i];
        if t.lines.len() < MAX_DEFINITION_LINES {
            t.lines.push(line.to_owned());
        }
    }
}

/// The first word of a directive line, past `override`/`export` prefixes: `define`, `endef`...
fn directive_word(line: &str) -> &str {
    let mut words = line.split_whitespace();
    let mut word = words.next().unwrap_or("");
    while matches!(word, "override" | "export" | "private") {
        word = words.next().unwrap_or("");
    }
    word
}

/// Reads one line at column 0 as a rule, or `None` when it is a variable, a directive, a pattern
/// rule or anything else.
fn parse_rule(line: &str) -> Option<Rule> {
    let colon = line.find(':')?;
    let (before, rest) = (&line[..colon], &line[colon + 1..]);
    if before.contains('=') {
        return None;
    }
    // `:=`, `::=` and `:::=` assign; `::` alone is a double-colon rule.
    if rest.trim_start_matches(':').starts_with('=') {
        return None;
    }
    let rest = rest.strip_prefix(':').unwrap_or(rest);
    if is_target_variable(rest) {
        return None;
    }
    let names: Vec<&str> = before.split_whitespace().collect();
    if names.is_empty() {
        return None;
    }
    if names == [".PHONY"] {
        let list = rest.split('#').next().unwrap_or("").trim_end_matches('\\');
        return Some(Rule::Phony(
            list.split_whitespace()
                .filter(|w| valid_target(w))
                .map(str::to_owned)
                .collect(),
        ));
    }
    if !names.iter().all(|n| valid_target(n)) {
        return None;
    }
    let doc = rest
        .split_once("##")
        .map_or_default(|(_, d)| d.trim().to_owned());
    Some(Rule::Targets {
        names: names.into_iter().map(str::to_owned).collect(),
        doc,
    })
}

/// `build: CFLAGS = -O2`: a variable set for one target, not a rule.
fn is_target_variable(rest: &str) -> bool {
    let rest = rest.trim_start();
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(rest.len());
    if end == 0 {
        return false;
    }
    let after = rest[end..].trim_start();
    after.starts_with('=')
        || ["?=", "+=", ":=", "!="]
            .iter()
            .any(|op| after.starts_with(op))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const MAKEFILE: &str = "\
CC := gcc
CFLAGS ::= -O2
NAME = demo
OPT ?= 1

.PHONY: all test _hidden \\
\tclean
.DEFAULT_GOAL := all

## Build everything
all: $(OBJS)
\t$(CC) -o $(NAME) $^
\t@echo built

test: all ## Run the tests
\t./run-tests

clean:
\trm -rf build

_hidden:
\t@echo hidden

%.o: %.c
\t$(CC) -c $<

define helper
undocumented:
\t@echo not a target
endef

a b: dep
\t@echo multi

build: CFLAGS = -g

out/app.bin: main.c
\tcc main.c
";

    fn source(text: &str) -> Source {
        Source {
            runner: "make",
            dir: "/p".into(),
            file: "Makefile".into(),
            text: text.into(),
            detail: BTreeMap::new(),
        }
    }

    fn task(name: &str) -> TaskInfo {
        TaskInfo {
            runner: "make".into(),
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
    fn detect_prefers_gnumakefile_and_ignores_missing() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Make.detect(dir.path()).unwrap().is_none());
        fs::write(dir.path().join("Makefile"), "a:\n").unwrap();
        fs::write(dir.path().join("GNUmakefile"), "b:\n").unwrap();
        let s = Make.detect(dir.path()).unwrap().unwrap();
        assert_eq!(s.file, "GNUmakefile");
        assert!(Make.list_command(&s).is_none());
    }

    #[test]
    fn phony_and_documented_targets_are_listed() {
        let tasks = Make.parse_list(&source(MAKEFILE), "").unwrap();
        let names: Vec<&str> = tasks.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["all", "test", "clean", "_hidden"]);
        let by = |n: &str| tasks.iter().find(|t| t.name == n).unwrap();
        assert_eq!(by("all").summary, "Build everything");
        assert_eq!(by("test").summary, "Run the tests");
        assert_eq!(by("clean").summary, "");
        assert!(by("_hidden").private);
        assert!(!by("all").private);
        assert!(tasks.iter().all(|t| t.params.is_empty()));
    }

    #[test]
    fn definitions_carry_the_target_line_and_its_recipe() {
        let tasks = Make.parse_list(&source(MAKEFILE), "").unwrap();
        let by = |n: &str| tasks.iter().find(|t| t.name == n).unwrap();
        assert_eq!(
            by("all").definition.as_deref(),
            Some("all: $(OBJS)\n\t$(CC) -o $(NAME) $^\n\t@echo built")
        );
        assert_eq!(
            by("clean").definition.as_deref(),
            Some("clean:\n\trm -rf build")
        );
    }

    #[test]
    fn without_a_phony_line_every_plain_target_is_listed() {
        let text = "\
CC = cc
all: main.o
\tcc main.o
main.o: main.c
\tcc -c main.c
%.o: %.c
\tcc -c $<
.SUFFIXES:
a b: c
\t@true
## Docs
all: x
";
        let tasks = Make.parse_list(&source(text), "").unwrap();
        let names: Vec<&str> = tasks.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            names,
            ["all", "main.o", "a", "b"],
            "deduped, no special or pattern"
        );
        let all = &tasks[0];
        assert_eq!(all.summary, "Docs");
        assert!(all.definition.as_deref().unwrap().contains("all: x"));
    }

    #[test]
    fn multi_target_lines_share_docs_and_recipe() {
        let text = ".PHONY: a b\n## Both\na b: dep\n\t@echo hi\n";
        let tasks = Make.parse_list(&source(text), "").unwrap();
        assert_eq!(tasks.len(), 2);
        for t in &tasks {
            assert_eq!(t.summary, "Both");
            assert_eq!(t.definition.as_deref(), Some("a b: dep\n\t@echo hi"));
        }
    }

    #[test]
    fn non_target_lines_are_skipped() {
        let text = "\
.PHONY: ok
A := b:c
B ::= x
C = d:e
ok: CFLAGS := -g
ifeq ($(X),a:b)
endif
ok:
\t@echo ok
";
        let tasks = Make.parse_list(&source(text), "").unwrap();
        let names: Vec<&str> = tasks.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["ok"]);
    }

    #[test]
    fn an_extra_word_cannot_become_an_option_of_make() {
        let args = TaskArgs {
            named: Vec::new(),
            extra: vec!["-f".into(), "other.mk".into()],
        };
        assert!(
            Make.run_command(&source(""), &task("build"), &args, false)
                .is_err()
        );
    }

    #[test]
    fn run_command_makes_one_argv_element_per_word() {
        let args = TaskArgs {
            named: vec![
                ("PROFILE".into(), vec!["release candidate".into()]),
                ("jobs".into(), vec!["4".into()]),
            ],
            extra: vec!["clean".into(), "x y".into()],
        };
        let inv = Make
            .run_command(&source(""), &task("build"), &args, false)
            .unwrap();
        assert_eq!(inv.program, "make");
        assert_eq!(
            inv.args,
            [
                "build",
                "PROFILE=release candidate",
                "jobs=4",
                "clean",
                "x y"
            ]
        );
        assert!(inv.env.is_empty() && inv.state_dirs.is_empty());
    }

    #[test]
    fn run_command_refuses_bad_names_and_lists() {
        let run = |t: &str, args: &TaskArgs| Make.run_command(&source(""), &task(t), args, false);
        assert!(matches!(
            run("-f", &TaskArgs::default()),
            Err(TaskError::BadValue(_))
        ));
        for bad in ["1A", "A B", "A=B", "", "a-b"] {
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
