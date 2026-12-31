//! How far to trust one edge of the entity graph.
//!
//! `sem-core` resolves a call through scopes, imports and receiver types, and falls back to the
//! callee's name when it cannot. An edge carries no mark of which it was. This module asks the
//! question again from the source text: an edge is **firm** when the target's name is held by no
//! other function or method, or when the call site itself says which one is meant (`Type::name(`,
//! `module::name(`, `self.name(` inside the same type, a bare call to a function of the same file
//! or one imported by a `use` line). Otherwise it is **tentative**: the graph picked one of
//! several same-named candidates and the text does not show why.
//!
//! The check is conservative in one direction only: a firm edge is backed by the text, a tentative
//! edge may still be right.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use sem_core::parser::graph::{EntityGraph, EntityInfo, RefType};

/// Whether an entity can be the target of a call.
fn is_callable(info: &EntityInfo) -> bool {
    matches!(info.entity_type.as_str(), "function" | "method")
}

/// The type an entity belongs to: `Foo` for `impl Foo`, `impl Trait for Foo` and `trait Foo`,
/// with generics and any `@L12` disambiguator removed.
fn owner_name(graph: &EntityGraph, info: &EntityInfo) -> Option<String> {
    let parent = graph.entities.get(info.parent_id.as_ref()?.as_str())?;
    let name = parent.name.as_str();
    let name = name.rsplit_once(" for ").map_or(name, |(_, ty)| ty);
    let name = name.split(['<', '@']).next().unwrap_or(name).trim();
    let name = name.rsplit("::").next().unwrap_or(name);
    (!name.is_empty()).then(|| name.to_owned())
}

/// The folder-or-file name a module path would use for this file: `sync` for `src/sync.rs`, `util`
/// for `util/mod.rs`, `codeintel` for `codeintel/src/lib.rs`.
fn module_stem(path: &str) -> String {
    let p = Path::new(path);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
    if matches!(stem, "mod" | "lib" | "main" | "index" | "__init__") {
        let mut parents = p.components().rev().skip(1);
        let mut dir = parents.next().and_then(|c| c.as_os_str().to_str());
        if dir == Some("src") {
            dir = parents.next().and_then(|c| c.as_os_str().to_str());
        }
        return dir.unwrap_or(stem).to_owned();
    }
    stem.to_owned()
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// How one call of `name` reads in the text.
enum Site<'a> {
    /// `Qualifier::name(` or `qualifier.name(`; the qualifier is empty when it is not a plain word.
    Qualified(&'a str),
    /// `self.name(` or `this.name(`.
    OnSelf,
    /// `name(`.
    Bare,
}

/// The identifier that ends `s`, or an empty string.
fn trailing_word(s: &str) -> &str {
    let cut = s
        .char_indices()
        .rev()
        .take_while(|(_, c)| is_ident(*c))
        .last()
        .map_or(s.len(), |(i, _)| i);
    &s[cut..]
}

/// Whether `before` ends in a keyword that makes the next word a definition, not a call.
fn ends_in_definition_keyword(before: &str) -> bool {
    let trimmed = before.trim_end();
    if trimmed.len() == before.len() {
        return false;
    }
    ["fn", "def", "function", "func"].iter().any(|kw| {
        trimmed
            .strip_suffix(kw)
            .is_some_and(|rest| !rest.chars().next_back().is_some_and(is_ident))
    })
}

/// Every place `name` is called in `text`, as the text spells it.
fn call_sites<'a>(text: &'a str, name: &str) -> Vec<Site<'a>> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(at) = text[from..].find(name) {
        let start = from + at;
        let end = start + name.len();
        from = end;
        let before = &text[..start];
        if before.chars().next_back().is_some_and(is_ident) {
            continue;
        }
        let after = text[end..].trim_start();
        // `name::<T>(` is a call too.
        if !(after.starts_with('(') || after.starts_with("::<")) {
            continue;
        }
        if ends_in_definition_keyword(before) {
            continue;
        }
        if let Some(prefix) = before.strip_suffix("::") {
            out.push(Site::Qualified(trailing_word(prefix)));
        } else if let Some(prefix) = before.strip_suffix('.') {
            match trailing_word(prefix) {
                "self" | "this" => out.push(Site::OnSelf),
                other => out.push(Site::Qualified(other)),
            }
        } else {
            out.push(Site::Bare);
        }
    }
    out
}

/// Edge checks for one graph, with the source files it had to read kept for the next check.
pub(crate) struct Certainty<'a> {
    graph: &'a EntityGraph,
    root: &'a Path,
    /// How many functions and methods hold each name.
    held: HashMap<&'a str, usize>,
    /// For a trait method and its implementations: the others of the family. They are one
    /// function as far as a caller goes, so they are not rivals of each other.
    family: HashMap<&'a str, HashSet<&'a str>>,
    files: HashMap<String, Option<Vec<String>>>,
    memo: HashMap<(String, String), bool>,
}

impl<'a> Certainty<'a> {
    pub(crate) fn new(graph: &'a EntityGraph, root: &'a Path) -> Self {
        let mut held: HashMap<&str, usize> = HashMap::new();
        for info in graph.entities.values().filter(|i| is_callable(i)) {
            *held.entry(info.name.as_str()).or_default() += 1;
        }
        let mut family: HashMap<&str, HashSet<&str>> = HashMap::new();
        for edge in graph
            .edges
            .iter()
            .filter(|e| matches!(e.ref_type, RefType::Dispatch))
        {
            let (a, b) = (edge.from_entity.as_str(), edge.to_entity.as_str());
            family.entry(a).or_default().insert(b);
            family.entry(b).or_default().insert(a);
        }
        Self {
            graph,
            root,
            held,
            family,
            files: HashMap::new(),
            memo: HashMap::new(),
        }
    }

    /// How many other functions or methods have the name of `id`, not counting the trait method
    /// it implements or the implementations of it.
    pub(crate) fn shared(&self, id: &str) -> usize {
        let Some(info) = self.graph.entities.get(id).filter(|i| is_callable(i)) else {
            return 0;
        };
        let held = self.held.get(info.name.as_str()).copied().unwrap_or(1);
        let kin = self.family.get(id).map_or(0, |f| {
            f.iter()
                .filter(|k| {
                    self.graph
                        .entities
                        .get(**k)
                        .is_some_and(|e| is_callable(e) && e.name == info.name)
                })
                .count()
        });
        held.saturating_sub(1 + kin)
    }

    fn lines(&mut self, path: &str) -> Option<&Vec<String>> {
        let root = self.root;
        self.files
            .entry(path.to_owned())
            .or_insert_with(|| {
                std::fs::read_to_string(root.join(path))
                    .ok()
                    .map(|t| t.lines().map(str::to_owned).collect())
            })
            .as_ref()
    }

    /// Whether the edge `from -> to` is backed by the text (see the module notes).
    pub(crate) fn firm(&mut self, from: &str, to: &str, relation: &RefType) -> bool {
        if !matches!(relation, RefType::Calls | RefType::Refs) || self.shared(to) == 0 {
            return true;
        }
        let key = (from.to_owned(), to.to_owned());
        if let Some(known) = self.memo.get(&key) {
            return *known;
        }
        let answer = self.backed(from, to, matches!(relation, RefType::Calls));
        self.memo.insert(key, answer);
        answer
    }

    fn backed(&mut self, from: &str, to: &str, is_call: bool) -> bool {
        let graph = self.graph;
        let (Some(caller), Some(target)) = (graph.entities.get(from), graph.entities.get(to))
        else {
            return false;
        };
        if !is_call {
            return false;
        }
        let Some(lines) = self.lines(&caller.file_path) else {
            return false;
        };
        let body = lines
            .iter()
            .skip(caller.start_line.saturating_sub(1))
            .take(caller.end_line.saturating_sub(caller.start_line) + 1)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n");
        let target_owner = owner_name(graph, target);
        let caller_owner = owner_name(graph, caller);
        let target_stem = module_stem(&target.file_path);
        let same_file = caller.file_path == target.file_path;
        let mut imported = None;
        for site in call_sites(&body, &target.name) {
            let backed = match site {
                Site::Qualified(q) => {
                    target_owner.as_deref() == Some(q)
                        || (q == "Self" && target_owner.is_some() && target_owner == caller_owner)
                        || (target_owner.is_none() && q == target_stem)
                }
                Site::OnSelf => target_owner.is_some() && target_owner == caller_owner,
                Site::Bare => {
                    target_owner.is_none()
                        && (same_file
                            || *imported.get_or_insert_with(|| {
                                self.imports(&caller.file_path, &target.name, &target_stem)
                            }))
                }
            };
            if backed {
                return true;
            }
        }
        false
    }

    /// Whether `file` has an import line that names `name` and the module `stem` it lives in.
    fn imports(&mut self, file: &str, name: &str, stem: &str) -> bool {
        self.lines(file)
            .is_some_and(|lines| lines.iter().any(|l| import_names(l, name, stem)))
    }
}

/// Whether `word` appears in `text` as a whole identifier, not inside a longer one
/// (`run` is in `use a::run;` and not in `use a::run_all;` or `use a::rerun;`).
fn has_word(text: &str, word: &str) -> bool {
    if word.is_empty() {
        return false;
    }
    text.match_indices(word).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + word.len()..].chars().next();
        !before.is_some_and(is_ident) && !after.is_some_and(is_ident)
    })
}

/// Whether `line` is an import of `name` from the module `stem`, as whole words.
fn import_names(line: &str, name: &str, stem: &str) -> bool {
    let l = line.trim_start();
    (l.starts_with("use ")
        || l.starts_with("pub use ")
        || l.starts_with("pub(crate) use ")
        || l.starts_with("import ")
        || l.starts_with("from "))
        && has_word(l, name)
        && has_word(l, stem)
}

#[cfg(test)]
mod import_tests {
    use super::*;

    #[test]
    fn an_import_must_name_the_function_and_the_module_as_whole_words() {
        assert!(import_names("use crate::sync::run;", "run", "sync"));
        assert!(import_names("use crate::sync::{run, stop};", "run", "sync"));
        assert!(import_names("from sync import run", "run", "sync"));
        // A longer name that merely contains it does not count.
        assert!(!import_names("use crate::sync::run_all;", "run", "sync"));
        assert!(!import_names("use crate::sync::rerun;", "run", "sync"));
        assert!(!import_names("use crate::resync::run;", "run", "sync"));
        // Neither does a line that is not an import.
        assert!(!import_names("let x = sync::run();", "run", "sync"));
    }
}
