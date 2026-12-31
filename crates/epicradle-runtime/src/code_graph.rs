//! The `code_graph` tool's answers: where a function is defined, who calls it, what it uses,
//! what changing it could reach and which tests reach it. The graph is `epicradle-codeintel`'s; this
//! module turns a query into the short text a model reads.
use std::fmt::Write as _;
use std::path::Path;

use epicradle_codeintel::{
    CodeEntity, CodeGraph, GraphStats, Link, Lookup, TEST_MAX_HOPS, with_graph,
};
use serde_json::Value;

const DEFAULT_LIMIT: usize = 30;
const MAX_LIMIT: usize = 100;
/// Entities an `outline` lists when `limit` is not given.
const OUTLINE_LIMIT: usize = 60;
/// How far `impact` follows callers when `depth` is not given.
const DEFAULT_DEPTH: usize = 3;
/// What to remember when reading the answer: the graph is static analysis.
const CAVEAT: &str = "Static analysis: calls through function pointers, macros or reflection may be missing. Before you change a signature, also grep for the name.";

fn line(e: &CodeEntity) -> String {
    format!(
        "{} {}  {}:{}-{}",
        e.kind, e.name, e.path, e.start_line, e.end_line
    )
}

/// What a named entity resolved to, as the entity to query or the message to return instead.
fn resolve(
    g: &CodeGraph,
    args: &Value,
    allowed: &dyn Fn(&str) -> bool,
) -> Result<CodeEntity, String> {
    let text = |k: &str| {
        args.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let name = text("name").ok_or("this action needs `name` (a function, method or type name)")?;
    let (path, kind) = (text("path"), text("kind"));
    let found = match g.lookup(name, path, kind) {
        Lookup::One(e) => vec![e],
        Lookup::Many(all) => all,
        Lookup::None => Vec::new(),
    };
    let found: Vec<_> = found.into_iter().filter(|e| allowed(&e.path)).collect();
    match found.as_slice() {
        [one] => Ok(one.clone()),
        [] => {
            let near: Vec<_> = g
                .search(name.rsplit("::").next().unwrap_or(name), path, 10)
                .into_iter()
                .filter(|e| allowed(&e.path))
                .collect();
            let mut out = format!("No entity named `{name}`.");
            if near.is_empty() {
                out.push_str(" The graph covers Rust, Go, Java, Python, TypeScript, JavaScript and Markdown files; use `grep_search` for anything else.");
            } else {
                out.push_str(" Names that contain it:\n");
                for e in &near {
                    let _ = writeln!(out, "- {}", line(e));
                }
            }
            Err(out)
        }
        all => {
            let mut out = format!(
                "`{name}` matches {} entities. Narrow with `path` or `kind`, or pass one id as `name`:\n",
                all.len()
            );
            for e in all.iter().take(15) {
                let _ = writeln!(out, "- {}\n    id: {}", line(e), e.id);
            }
            if all.len() > 15 {
                let _ = writeln!(out, "({} more)", all.len() - 15);
            }
            Err(out)
        }
    }
}

/// What a line says when the graph picked one of several same-named functions and the call
/// site does not show which.
fn unconfirmed(shared: usize) -> String {
    format!("  [unconfirmed: {shared} other functions have this name]")
}

const UNCONFIRMED_NOTE: &str = "[unconfirmed] links are the graph's pick among same-named functions; the source text does not show which one is called. Confirm with grep before relying on them.";

/// Lists the links, the ones the text backs first. Says whether any listed link is unconfirmed.
fn links(out: &mut String, found: Vec<Link>, limit: usize, allowed: &dyn Fn(&str) -> bool) -> bool {
    let found: Vec<_> = found
        .into_iter()
        .filter(|l| allowed(&l.entity.path))
        .collect();
    if found.is_empty() {
        out.push_str("  none found\n");
    }
    let mut any = false;
    for l in found.iter().take(limit) {
        let note = if l.firm {
            String::new()
        } else {
            any = true;
            unconfirmed(l.shared)
        };
        let _ = writeln!(out, "  {:<8} {}{note}", l.relation, line(&l.entity));
    }
    if found.len() > limit {
        let unlisted = found.iter().skip(limit).filter(|l| !l.firm).count();
        let _ = writeln!(
            out,
            "  ({} more{}; raise `limit`)",
            found.len() - limit,
            if unlisted == 0 {
                String::new()
            } else {
                format!(", {unlisted} unconfirmed")
            }
        );
    }
    any
}

fn footer(out: &mut String, stats: &GraphStats) {
    if stats.truncated {
        let _ = writeln!(
            out,
            "\nThe workspace has more source files than the graph takes, so it covers {} of them.",
            stats.files
        );
    }
}

/// Answers one `code_graph` call for the workspace at `root`. Blocks: the first call for a
/// workspace parses every source file. `allowed` says which paths the caller may read.
pub(crate) fn run(
    root: &Path,
    args: &Value,
    allowed: &dyn Fn(&str) -> bool,
) -> Result<String, String> {
    let action = args.get("action").and_then(Value::as_str).unwrap_or("find");
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map_or(DEFAULT_LIMIT, |n| usize::try_from(n).unwrap_or(MAX_LIMIT))
        .clamp(1, MAX_LIMIT);
    with_graph(root, |g, stats| {
        if stats.entities == 0 {
            return Err("No code entities found in this workspace (nothing parsed from Rust, Go, Java, Python, TypeScript, JavaScript or Markdown files).".to_owned());
        }
        let mut out = String::new();
        match action {
            "outline" => {
                let path = args
                    .get("path")
                    .and_then(Value::as_str)
                    .map(|p| p.trim().trim_start_matches("./").trim_end_matches('/'))
                    .filter(|p| !p.is_empty())
                    .ok_or("`outline` needs `path`: a file or a folder")?;
                let all: Vec<_> = g
                    .outline(path)
                    .into_iter()
                    .filter(|e| allowed(&e.path))
                    .collect();
                if all.is_empty() {
                    return Err(format!("No entities under `{path}`."));
                }
                let _ = writeln!(out, "{} entities under {path}:", all.len());
                // An outline is a map, so it shows more than a list of callers unless asked.
                let shown = if args.get("limit").and_then(Value::as_u64).is_some() {
                    limit
                } else {
                    OUTLINE_LIMIT
                };
                for e in all.iter().take(shown) {
                    let _ = writeln!(out, "  {}", line(e));
                }
                if all.len() > shown {
                    let _ = writeln!(
                        out,
                        "  ({} more; raise `limit` or outline a narrower path)",
                        all.len() - shown
                    );
                }
            }
            "find" => {
                let target = resolve(g, args, allowed)?;
                let _ = writeln!(out, "{}\n  id: {}", line(&target), target.id);
            }
            "callers" | "callees" => {
                let target = resolve(g, args, allowed)?;
                let (what, found) = if action == "callers" {
                    ("used by", g.callers(&target.id))
                } else {
                    ("uses", g.callees(&target.id))
                };
                let _ = writeln!(out, "{} {what}:", line(&target));
                if links(&mut out, found, limit, allowed) {
                    let _ = writeln!(out, "\n{UNCONFIRMED_NOTE}");
                }
                let _ = writeln!(out, "\n{CAVEAT}");
            }
            "impact" => {
                let target = resolve(g, args, allowed)?;
                let depth = args
                    .get("depth")
                    .and_then(Value::as_u64)
                    .map_or(DEFAULT_DEPTH, |d| {
                        usize::try_from(d).unwrap_or(DEFAULT_DEPTH)
                    });
                let impact = g.impact(&target.id, depth, MAX_LIMIT * 4);
                let reach: Vec<_> = impact
                    .dependents
                    .iter()
                    .filter(|r| allowed(&r.entity.path))
                    .collect();
                let _ = writeln!(
                    out,
                    "Changing {} could reach {} entities{}{}:",
                    line(&target),
                    impact.total,
                    if depth == 0 {
                        String::new()
                    } else {
                        format!(" within {depth} hops")
                    },
                    if impact.tentative == 0 {
                        String::new()
                    } else {
                        format!(
                            " ({} of them only through unconfirmed links)",
                            impact.tentative
                        )
                    }
                );
                let mut any_unconfirmed = false;
                for r in reach.iter().take(limit) {
                    let note = if r.firm {
                        String::new()
                    } else {
                        any_unconfirmed = true;
                        "  [unconfirmed]".to_owned()
                    };
                    let _ = writeln!(
                        out,
                        "  {} hop{} {}{note}",
                        r.hops,
                        if r.hops == 1 { " " } else { "s" },
                        line(&r.entity)
                    );
                }
                if reach.len() > limit {
                    let _ = writeln!(out, "  ({} more; raise `limit`)", reach.len() - limit);
                }
                let tests: Vec<_> = impact
                    .tests
                    .iter()
                    .filter(|r| allowed(&r.entity.path))
                    .collect();
                let beyond = impact.tests_further;
                if tests.is_empty() && beyond == 0 {
                    if impact.tests.is_empty() {
                        out.push_str("\nNo test reaches it in the graph.\n");
                    } else {
                        out.push_str("\nNo test in the paths you can read reaches it.\n");
                    }
                } else {
                    if tests.is_empty() {
                        let _ = writeln!(
                            out,
                            "\nNo test is within {TEST_MAX_HOPS} calls of it that avoids the entry points everything uses."
                        );
                    } else {
                        let _ = writeln!(out, "\nTests that reach it ({}):", tests.len());
                        for r in tests.iter().take(limit) {
                            let note = if r.firm {
                                String::new()
                            } else {
                                any_unconfirmed = true;
                                "  [unconfirmed]".to_owned()
                            };
                            let _ = writeln!(
                                out,
                                "  {} hop{} {}{note}",
                                r.hops,
                                if r.hops == 1 { " " } else { "s" },
                                line(&r.entity)
                            );
                        }
                        if tests.len() > limit {
                            let _ =
                                writeln!(out, "  ({} more; raise `limit`)", tests.len() - limit);
                        }
                    }
                    if beyond > 0 {
                        let hubs: Vec<String> = impact
                            .hubs
                            .iter()
                            .filter(|h| allowed(&h.entity.path))
                            .map(|h| format!("{} (used by {})", h.entity.name, h.fan_in))
                            .collect();
                        let via = if hubs.is_empty() {
                            String::new()
                        } else {
                            format!("through {} or ", hubs.join(", "))
                        };
                        let _ = writeln!(
                            out,
                            "{beyond} more tests reach it only {via}by chains longer than {TEST_MAX_HOPS} calls. They are not listed: run the full suite if the change is not local."
                        );
                    }
                }
                if any_unconfirmed {
                    let _ = writeln!(out, "\n{UNCONFIRMED_NOTE}");
                }
                let _ = writeln!(out, "\n{CAVEAT}");
            }
            other => {
                return Err(format!(
                    "unknown action `{other}`: use find, callers, callees, impact or outline"
                ));
            }
        }
        footer(&mut out, stats);
        Ok(out)
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn ws() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/lib.rs"),
            "pub fn parse(s: &str) -> u32 { s.len() as u32 }\n\
             pub fn load(s: &str) -> u32 { parse(s) + 1 }\n\
",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/lib.py"),
            "def parse(s):\n    return len(s)\n\n\ndef load(s):\n    return parse(s) + 1\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("tests")).unwrap();
        std::fs::write(
            dir.path().join("tests/test_lib.py"),
            "from src.lib import load\n\n\ndef test_loads_it():\n    assert load('ab') == 3\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/other.rs"),
            "fn parse_header() {}\nfn parse() {}\n",
        )
        .unwrap();
        dir
    }

    fn ask(root: &Path, args: &Value) -> Result<String, String> {
        run(&root.canonicalize().unwrap(), args, &|_| true)
    }

    #[test]
    fn it_answers_callers_impact_and_tests_in_words() {
        let dir = ws();
        let callers = ask(
            dir.path(),
            &json!({"action":"callers","name":"parse","path":"src/lib.rs"}),
        )
        .unwrap();
        assert!(
            callers.contains("used by") && callers.contains("function load"),
            "{callers}"
        );
        let impact = ask(
            dir.path(),
            &json!({"action":"impact","name":"parse","path":"src/lib.py"}),
        )
        .unwrap();
        assert!(
            impact.contains("1 hop") && impact.contains("load"),
            "{impact}"
        );
        assert!(
            impact.contains("Tests that reach it") && impact.contains("loads_it"),
            "{impact}"
        );
        let outline = ask(dir.path(), &json!({"action":"outline","path":"src"})).unwrap();
        assert!(
            outline.contains("src/other.rs") && outline.contains("parse_header"),
            "{outline}"
        );
    }

    #[test]
    fn an_ambiguous_or_unknown_name_gets_help_not_a_guess() {
        let dir = ws();
        let many = ask(dir.path(), &json!({"action":"callers","name":"parse"})).unwrap_err();
        assert!(
            many.contains("matches 3") && many.contains("id: "),
            "{many}"
        );
        let none = ask(dir.path(), &json!({"action":"find","name":"parse_hed"})).unwrap_err();
        assert!(none.starts_with("No entity named `parse_hed`"), "{none}");
        let near = ask(dir.path(), &json!({"action":"find","name":"parse_head"})).unwrap_err();
        assert!(near.contains("parse_header"), "{near}");
        assert!(
            ask(dir.path(), &json!({"action":"fly","name":"parse"}))
                .unwrap_err()
                .contains("unknown action")
        );
        assert!(
            ask(dir.path(), &json!({"action":"find"}))
                .unwrap_err()
                .contains("needs `name`")
        );
    }

    #[test]
    fn a_link_the_text_does_not_confirm_is_marked_and_widely_used_entry_points_are_named() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::create_dir_all(dir.path().join("tests")).unwrap();
        std::fs::write(
            dir.path().join("src/lib.rs"),
            "pub struct A;\npub struct B;\n\
             impl A { pub fn run(&self) -> u32 { 1 } }\n\
             impl B { pub fn run(&self) -> u32 { 2 } }\n\
             pub fn exact() -> u32 { A::run(&A) }\n\
             pub fn vague(x: &A) -> u32 { x.run() }\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/lib.py"),
            "def core():\n    return 1\n\n\ndef entry():\n    return core()\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("tests/test_direct.py"),
            "from src.lib import core\n\n\ndef test_direct():\n    assert core() == 1\n",
        )
        .unwrap();
        let mut many = String::new();
        for i in 0..30 {
            let _ = write!(many, "\n\ndef test_via_entry_{i}():\n    entry()\n");
        }
        std::fs::write(
            dir.path().join("tests/test_many.py"),
            format!("from src.lib import entry{many}"),
        )
        .unwrap();

        let callers = ask(
            dir.path(),
            &json!({"action":"callers","name":"src/lib.rs::impl::A::run"}),
        )
        .unwrap();
        let exact = callers.lines().find(|l| l.contains("exact")).unwrap();
        let vague = callers.lines().find(|l| l.contains("vague")).unwrap();
        assert!(!exact.contains("unconfirmed"), "{callers}");
        assert!(vague.contains("[unconfirmed: 1 other"), "{callers}");
        assert!(callers.contains("Confirm with grep"), "{callers}");
        assert!(callers.find("exact") < callers.find("vague"), "{callers}");

        let impact = ask(dir.path(), &json!({"action":"impact","name":"core"})).unwrap();
        assert!(impact.contains("Tests that reach it (1)"), "{impact}");
        assert!(impact.contains("test_direct"), "{impact}");
        assert!(
            impact.contains(
                "30 more tests reach it only through entry (used by 30) or by chains longer than"
            ),
            "{impact}"
        );
        assert!(!impact.contains("test_via_entry_1"), "{impact}");
    }

    #[test]
    fn a_cut_outline_says_how_much_is_missing() {
        let dir = ws();
        let cut = ask(
            dir.path(),
            &json!({"action":"outline","path":"src","limit":2}),
        )
        .unwrap();
        assert!(cut.contains("more; raise `limit`"), "{cut}");
        let all = ask(dir.path(), &json!({"action":"outline","path":"src"})).unwrap();
        assert!(!all.contains("more;"), "{all}");
    }

    #[test]
    fn paths_the_caller_may_not_read_are_left_out() {
        let dir = ws();
        let root = dir.path().canonicalize().unwrap();
        let only_other = |p: &str| p == "src/other.rs";
        let err = run(&root, &json!({"action":"find","name":"load"}), &only_other).unwrap_err();
        assert!(err.starts_with("No entity named `load`"), "{err}");
        let ok = run(
            &root,
            &json!({"action":"find","name":"parse_header"}),
            &only_other,
        )
        .unwrap();
        assert!(ok.contains("src/other.rs"), "{ok}");
    }
}
