//! An entity-level view of the workspace: every function, method, class and type as one node,
//! and who calls, uses or implements whom as edges. It answers "where is this defined", "who
//! calls it", "what does it use" and "what could break if I change it" without a language server
//! and without running any code. The parsing and call resolution are `sem-core`'s; this module
//! only walks the workspace, keeps one graph per root fresh, and hands back plain data.
//!
//! The graph is rebuilt only for files whose size or modification time changed since the last
//! query, so a query right after an edit sees the edit.

use std::collections::{HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Instant, SystemTime};

use sem_core::parser::graph::{EntityGraph, EntityInfo};
use sem_core::parser::registry::ParserRegistry;
use sem_core::parser::session::GraphSession;
use serde::Serialize;

use crate::certainty::Certainty;
use crate::symbols::language_for_path;

/// Whether the graph reads this file: the languages epiCradle parses, plus Markdown, whose
/// headings are entities too, so docs are found by the same queries.
fn indexed(rel: &str) -> bool {
    language_for_path(rel).is_some()
        || Path::new(rel)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
}

/// Most source files one graph covers. A larger workspace is cut here and says so.
const MAX_FILES: usize = 30_000;
/// A source file larger than this is skipped (generated bundles, vendored blobs).
const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// Graphs kept at once, one per workspace root, least recently used dropped first.
const MAX_GRAPHS: usize = 4;
/// When more than this share of the files changed, a rebuild from scratch is cheaper.
const REBUILD_ALL_ABOVE: usize = 2;

/// One node of the graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CodeEntity {
    /// Stable id: `path::scope::name`. Pass it back to pick one of several same-named entities.
    pub id: String,
    pub name: String,
    /// `function`, `method`, `struct`, `class`, `trait`, `impl`, ...
    pub kind: String,
    /// Workspace-relative POSIX path.
    pub path: String,
    pub start_line: usize,
    pub end_line: usize,
}

/// A neighbour of an entity and how it is related to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Link {
    pub entity: CodeEntity,
    /// `calls`, `typeref`, `imports`, `refs` or `dispatch`.
    pub relation: String,
    /// The source text backs this edge: the name is unique, or the call site names its target.
    /// When false the graph chose one of several same-named candidates (see `shared`).
    pub firm: bool,
    /// How many other functions or methods have the callee's name.
    pub shared: usize,
}

/// What a name or id resolved to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    One(CodeEntity),
    /// Several entities have this name. Narrow with a path or pick one by id.
    Many(Vec<CodeEntity>),
    None,
}

/// An entity that depends on another, and how.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Reach {
    pub entity: CodeEntity,
    /// Distance in calls (1 is a direct caller).
    pub hops: usize,
    /// Some chain of firm edges (see [`Link::firm`]) leads from the target to it.
    pub firm: bool,
}

/// A very widely used entity that the search for tests did not go through.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Hub {
    pub entity: CodeEntity,
    /// How many entities depend on it directly.
    pub fan_in: usize,
}

/// What changing an entity could reach.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Impact {
    /// Entities that depend on the target, directly or through others, nearest first, each
    /// with its distance (1 is a direct caller). Tests are left out: they are in `tests`.
    pub dependents: Vec<Reach>,
    /// How many dependents there are in all (`dependents` may be cut).
    pub total: usize,
    /// How many of the dependents are reached only through edges the text does not back.
    pub tentative: usize,
    /// Tests that reach the target in at most [`TEST_MAX_HOPS`] calls without going through a
    /// [`Hub`], the ones the text backs first and then the nearest. Only these say something
    /// about the target: a test that merely goes through an entry point used by everything,
    /// or through a very long chain, would be listed for every change.
    pub tests: Vec<Reach>,
    /// How many more tests reach the target, only through a hub or by a longer chain.
    pub tests_further: usize,
    /// The biggest hubs the search stopped at, which explain why `tests_further` tests are not listed.
    pub hubs: Vec<Hub>,
}

/// What a refresh did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct GraphStats {
    pub files: usize,
    pub entities: usize,
    pub edges: usize,
    /// The workspace has more source files than one graph takes.
    pub truncated: bool,
    /// How many files were parsed again by this refresh (all of them on the first).
    pub reparsed: usize,
    pub took_ms: u64,
}

type Stamp = (SystemTime, u64);

/// The graph of one workspace root.
pub struct CodeGraph {
    root: PathBuf,
    registry: ParserRegistry,
    session: Option<GraphSession>,
    files: Vec<String>,
    stamps: HashMap<String, Stamp>,
    stats: GraphStats,
}

impl CodeGraph {
    /// An empty graph for `root`. Nothing is parsed until [`CodeGraph::refresh`].
    #[must_use]
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            registry: sem_core::parser::plugins::create_default_registry(),
            session: None,
            files: Vec::new(),
            stamps: HashMap::new(),
            stats: GraphStats::default(),
        }
    }

    /// The source files under the root, with their stamps, and whether the walk was cut.
    fn walk(&self) -> (Vec<String>, HashMap<String, Stamp>, bool) {
        let mut files = Vec::new();
        let mut stamps = HashMap::new();
        let mut truncated = false;
        let walker = ignore::WalkBuilder::new(&self.root)
            .follow_links(false)
            // `sem` reads the same file, gitignore syntax: keep a folder out of the graph
            // without ignoring it for git.
            .add_custom_ignore_filename(".semignore")
            .filter_entry(|e| {
                !matches!(
                    e.file_name().to_str(),
                    Some("node_modules" | "target" | ".git")
                )
            })
            .build();
        for entry in walker.flatten() {
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            let Ok(rel) = entry.path().strip_prefix(&self.root) else {
                continue;
            };
            let rel = rel.to_string_lossy().replace('\\', "/");
            if !indexed(&rel) {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            if meta.len() > MAX_FILE_BYTES {
                continue;
            }
            if files.len() >= MAX_FILES {
                truncated = true;
                break;
            }
            stamps.insert(
                rel.clone(),
                (
                    meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                    meta.len(),
                ),
            );
            files.push(rel);
        }
        files.sort();
        (files, stamps, truncated)
    }

    /// Brings the graph up to date with the files on disk and says what it did. A parser that
    /// panics on some file leaves the graph empty rather than taking the process down.
    pub fn refresh(&mut self) -> GraphStats {
        let started = Instant::now();
        let (files, stamps, truncated) = self.walk();
        let changed: Vec<String> = files
            .iter()
            .filter(|f| self.stamps.get(*f) != stamps.get(*f))
            .cloned()
            .chain(
                self.files
                    .iter()
                    .filter(|f| !stamps.contains_key(*f))
                    .cloned(),
            )
            .collect();
        if self.session.is_some() && changed.is_empty() {
            return self.stats.clone();
        }
        let root = self.root.clone();
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            let whole = self.session.is_none()
                || changed.len().saturating_mul(REBUILD_ALL_ABOVE) > files.len();
            if whole {
                (
                    GraphSession::build(&root, &files, &self.registry),
                    files.len(),
                )
            } else {
                let mut session = self.session.take().expect("checked above");
                session.rebuild(&files, &changed, &self.registry);
                (session, changed.len())
            }
        }));
        if let Ok((session, reparsed)) = outcome {
            let graph = session.graph();
            self.stats = GraphStats {
                files: files.len(),
                entities: graph.entities.len(),
                edges: graph.edges.len(),
                truncated,
                reparsed,
                took_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            };
            self.session = Some(session);
            self.files = files;
            self.stamps = stamps;
        } else {
            self.session = None;
            self.files.clear();
            self.stamps.clear();
            self.stats = GraphStats::default();
        }
        self.stats.clone()
    }

    fn graph(&self) -> Option<&EntityGraph> {
        self.session.as_ref().map(GraphSession::graph)
    }

    fn entity(info: &EntityInfo) -> CodeEntity {
        CodeEntity {
            id: info.id.to_string(),
            name: info.name.clone(),
            kind: info.entity_type.clone(),
            path: info.file_path.clone(),
            start_line: info.start_line,
            end_line: info.end_line,
        }
    }

    /// Orders entities: non-test code first, then by path and line, so a cut list keeps the
    /// likeliest matches.
    fn ordered(mut found: Vec<CodeEntity>) -> Vec<CodeEntity> {
        let is_test = |e: &CodeEntity| {
            e.path.contains("/tests/") || e.path.contains("test_") || e.path.contains(".test.")
        };
        found.sort_by(|a, b| {
            (is_test(a), &a.path, a.start_line).cmp(&(is_test(b), &b.path, b.start_line))
        });
        found
    }

    /// The entity with this exact id, or whose name is `name`. `name` may be qualified with
    /// its scope (`LocalKernel::dispatch_team_tool`). `path` keeps only entities whose file
    /// path starts with it, and `kind` only entities of that kind.
    #[must_use]
    pub fn lookup(&self, name: &str, path: Option<&str>, kind: Option<&str>) -> Lookup {
        let Some(graph) = self.graph() else {
            return Lookup::None;
        };
        if let Some(info) = graph.entities.get(name) {
            return Lookup::One(Self::entity(info));
        }
        let name = name.trim();
        let (scope, last) = name.rsplit_once("::").map_or(("", name), |(s, l)| (s, l));
        let found: Vec<CodeEntity> = graph
            .entities
            .values()
            .filter(|e| e.name == last)
            .filter(|e| scope.is_empty() || e.id.contains(&format!("{scope}::{last}")))
            .filter(|e| path.is_none_or(|p| e.file_path.starts_with(p)))
            .filter(|e| kind.is_none_or(|k| e.entity_type.eq_ignore_ascii_case(k)))
            .map(Self::entity)
            .collect();
        match Self::ordered(found).as_slice() {
            [] => Lookup::None,
            [one] => Lookup::One(one.clone()),
            many => Lookup::Many(many.to_vec()),
        }
    }

    /// Entities whose name contains `fragment` (any case), for when the exact name is not known.
    #[must_use]
    pub fn search(&self, fragment: &str, path: Option<&str>, limit: usize) -> Vec<CodeEntity> {
        let Some(graph) = self.graph() else {
            return Vec::new();
        };
        let needle = fragment.to_ascii_lowercase();
        let found = graph
            .entities
            .values()
            .filter(|e| e.name.to_ascii_lowercase().contains(&needle))
            .filter(|e| path.is_none_or(|p| e.file_path.starts_with(p)))
            .map(Self::entity)
            .collect();
        Self::ordered(found).into_iter().take(limit).collect()
    }

    /// Every entity in a file, or under a folder, in source order.
    #[must_use]
    pub fn outline(&self, path: &str) -> Vec<CodeEntity> {
        let Some(graph) = self.graph() else {
            return Vec::new();
        };
        let mut found: Vec<CodeEntity> = graph
            .entities
            .values()
            .filter(|e| e.file_path == path || e.file_path.starts_with(&format!("{path}/")))
            .map(Self::entity)
            .collect();
        found.sort_by(|a, b| (&a.path, a.start_line).cmp(&(&b.path, b.start_line)));
        found
    }

    fn links(&self, id: &str, incoming: bool) -> Vec<Link> {
        let Some(session) = self.session.as_ref() else {
            return Vec::new();
        };
        let graph = session.graph();
        let mut certainty = Certainty::new(graph, &self.root);
        let mut seen = HashSet::new();
        let mut found = Vec::new();
        for edge in &graph.edges {
            let (from, to) = (edge.from_entity.as_str(), edge.to_entity.as_str());
            let (own, other) = if incoming { (to, from) } else { (from, to) };
            if own != id || other == id {
                continue;
            }
            let relation = edge.ref_type.as_str();
            if !seen.insert((other.to_owned(), relation)) {
                continue;
            }
            if let Some(info) = graph.entities.get(other) {
                let firm = certainty.firm(from, to, &edge.ref_type);
                found.push(Link {
                    entity: Self::entity(info),
                    relation: relation.to_owned(),
                    firm,
                    shared: certainty.shared(to),
                });
            }
        }
        let ordered = Self::ordered(found.iter().map(|l| l.entity.clone()).collect());
        let rank: HashMap<&str, usize> = ordered
            .iter()
            .enumerate()
            .map(|(i, e)| (e.id.as_str(), i))
            .collect();
        // Edges the text backs first, then non-test code before tests, then by place.
        found.sort_by_key(|l| {
            (
                !l.firm,
                rank.get(l.entity.id.as_str())
                    .copied()
                    .unwrap_or(usize::MAX),
            )
        });
        found
    }

    /// Who calls, uses, implements or imports the entity `id`.
    #[must_use]
    pub fn callers(&self, id: &str) -> Vec<Link> {
        self.links(id, true)
    }

    /// What the entity `id` calls, uses or implements.
    #[must_use]
    pub fn callees(&self, id: &str) -> Vec<Link> {
        self.links(id, false)
    }

    /// What changing `id` could reach, up to `limit` dependents (`depth` 0 is unlimited).
    #[must_use]
    pub fn impact(&self, id: &str, depth: usize, limit: usize) -> Impact {
        let Some(session) = self.session.as_ref() else {
            return Impact {
                dependents: Vec::new(),
                total: 0,
                tentative: 0,
                tests: Vec::new(),
                tests_further: 0,
                hubs: Vec::new(),
            };
        };
        let graph = session.graph();
        let mut certainty = Certainty::new(graph, &self.root);
        // Who depends on whom, once per pair, with whether the text backs the edge. An edge
        // is firm when any of its parallel edges is.
        let mut incoming: HashMap<&str, HashMap<&str, bool>> = HashMap::new();
        for edge in &graph.edges {
            let (from, to) = (edge.from_entity.as_str(), edge.to_entity.as_str());
            if from == to {
                continue;
            }
            let slot = incoming.entry(to).or_default().entry(from).or_insert(false);
            if !*slot {
                *slot = certainty.firm(from, to, &edge.ref_type);
            }
        }
        let fan_in = |e: &str| incoming.get(e).map_or(0, HashMap::len);

        // `sem-core` knows tests by path and attribute; a Rust `mod tests` inside a source file
        // is a test too.
        let mut test_ids = graph.filter_test_entities(session.entities());
        test_ids.extend(
            graph
                .entities
                .keys()
                .map(sem_core::model::entity_id::EntityId::as_str)
                .filter(|k| k.contains("::module::tests::")),
        );
        // Tests have their own list below; a dependents list that mixes them in is mostly tests.
        let mut reached = Walk::from(&incoming, id, depth, None);
        reached.order.retain(|(e, _)| !test_ids.contains(e));
        let firm_only = Walk::from(&incoming, id, depth, Some(true));
        let tentative = reached
            .order
            .iter()
            .filter(|(e, _)| !firm_only.hops.contains_key(*e))
            .count();
        reached.order.sort_by(|(a, da), (b, db)| {
            let key = |e: &str| {
                graph
                    .entities
                    .get(e)
                    .map(|i| (i.file_path.clone(), i.start_line))
            };
            (da, key(a)).cmp(&(db, key(b)))
        });
        let reach = |e: &str, hops: usize, firm_hops: &Walk| {
            graph.entities.get(e).map(|info| Reach {
                entity: Self::entity(info),
                hops,
                firm: firm_hops.hops.contains_key(e),
            })
        };
        let total = reached.order.len();
        let dependents = reached
            .order
            .iter()
            .take(limit)
            .filter_map(|(e, d)| reach(e, *d, &firm_only))
            .collect();

        // Tests: the whole chain of callers, but not through an entity that everything uses.
        let all_tests = Walk::from(&incoming, id, 0, None);
        let near = Walk::with_hubs(&incoming, id, TEST_HUB_FAN_IN);
        let firm_all = Walk::from(&incoming, id, 0, Some(true));
        let mut tests: Vec<Reach> = near
            .order
            .iter()
            .filter(|(e, d)| test_ids.contains(e) && *d <= TEST_MAX_HOPS)
            .filter_map(|(e, d)| reach(e, *d, &firm_all))
            .collect();
        // Tests the text backs first, then the nearest.
        tests.sort_by(|a, b| {
            (!a.firm, a.hops, &a.entity.path, a.entity.start_line).cmp(&(
                !b.firm,
                b.hops,
                &b.entity.path,
                b.entity.start_line,
            ))
        });
        let tests_further = all_tests
            .order
            .iter()
            .filter(|(e, _)| test_ids.contains(e))
            .count()
            .saturating_sub(tests.len());
        let mut hubs: Vec<Hub> = near
            .stopped
            .iter()
            .filter_map(|(e, _)| {
                graph.entities.get(*e).map(|info| Hub {
                    entity: Self::entity(info),
                    fan_in: fan_in(e),
                })
            })
            .collect();
        hubs.sort_by(|a, b| b.fan_in.cmp(&a.fan_in).then(a.entity.id.cmp(&b.entity.id)));
        hubs.truncate(3);
        Impact {
            dependents,
            total,
            tentative,
            tests,
            tests_further,
            hubs: if tests_further == 0 { Vec::new() } else { hubs },
        }
    }
}

/// An entity with at least this many direct dependents is an entry point used by everything,
/// and the search for tests does not go through it.
const TEST_HUB_FAN_IN: usize = 25;

/// A test further than this many calls from the change says little about it.
pub const TEST_MAX_HOPS: usize = 6;

/// A breadth-first walk from an entity to whatever depends on it.
struct Walk<'a> {
    /// Entities reached with their distance, in the order found (nearest first).
    order: Vec<(&'a str, usize)>,
    hops: HashMap<&'a str, usize>,
    /// Hubs the walk reached but did not go through.
    stopped: Vec<(&'a str, usize)>,
}

type Incoming<'a> = HashMap<&'a str, HashMap<&'a str, bool>>;

impl<'a> Walk<'a> {
    /// Follows every edge (`only` is `None`), or only firm (`Some(true)`) ones, to `depth`
    /// hops (0 is unlimited).
    fn from(incoming: &Incoming<'a>, start: &'a str, depth: usize, only: Option<bool>) -> Self {
        Self::run(incoming, start, depth, only, usize::MAX)
    }

    /// Follows every edge, but does not go on from an entity with `hub_fan_in` or more
    /// direct dependents.
    fn with_hubs(incoming: &Incoming<'a>, start: &'a str, hub_fan_in: usize) -> Self {
        Self::run(incoming, start, 0, None, hub_fan_in)
    }

    fn run(
        incoming: &Incoming<'a>,
        start: &'a str,
        depth: usize,
        only: Option<bool>,
        hub_fan_in: usize,
    ) -> Self {
        let mut walk = Walk {
            order: Vec::new(),
            hops: HashMap::new(),
            stopped: Vec::new(),
        };
        let mut queue = std::collections::VecDeque::from([(start, 0usize)]);
        let mut visited: HashSet<&str> = HashSet::from([start]);
        while let Some((current, d)) = queue.pop_front() {
            if depth > 0 && d >= depth {
                continue;
            }
            let Some(deps) = incoming.get(current) else {
                continue;
            };
            if current != start && deps.len() >= hub_fan_in {
                walk.stopped.push((current, d));
                continue;
            }
            let mut next: Vec<&str> = deps
                .iter()
                .filter(|(_, firm)| only.is_none_or(|want| **firm == want))
                .map(|(e, _)| *e)
                .collect();
            next.sort_unstable();
            for dep in next {
                if visited.insert(dep) {
                    walk.order.push((dep, d + 1));
                    walk.hops.insert(dep, d + 1);
                    queue.push_back((dep, d + 1));
                }
            }
        }
        walk
    }
}

/// One parser registry for the process: building it registers every grammar.
fn shared_registry() -> &'static ParserRegistry {
    static REGISTRY: OnceLock<ParserRegistry> = OnceLock::new();
    REGISTRY.get_or_init(sem_core::parser::plugins::create_default_registry)
}

type Cached = Vec<(PathBuf, Arc<Mutex<CodeGraph>>)>;

fn cache() -> &'static Mutex<Cached> {
    static CACHE: OnceLock<Mutex<Cached>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Runs `f` on the up-to-date graph of `root`. Graphs are kept between calls, so only the first
/// call for a workspace pays for a full parse. This blocks; call it from `spawn_blocking`.
pub fn with_graph<R>(root: &Path, f: impl FnOnce(&CodeGraph, &GraphStats) -> R) -> R {
    let graph = {
        let mut all = locked(cache());
        if let Some(at) = all.iter().position(|(r, _)| r == root) {
            let entry = all.remove(at);
            all.push(entry);
        } else {
            all.push((
                root.to_path_buf(),
                Arc::new(Mutex::new(CodeGraph::new(root))),
            ));
            if all.len() > MAX_GRAPHS {
                all.remove(0);
            }
        }
        all.last().expect("just pushed").1.clone()
    };
    let mut graph = locked(&graph);
    let stats = graph.refresh();
    f(&graph, &stats)
}

/// The entities whose text differs between `before` and `after` for the file at `path`: the
/// names of those added, removed or changed, by entity id. Formatting and comment changes do
/// not count. Empty for a language that is not parsed.
#[must_use]
pub fn changed_entities(path: &str, before: &str, after: &str) -> Vec<String> {
    if language_for_path(path).is_none() {
        return Vec::new();
    }
    if before.len().max(after.len()) > MAX_FILE_BYTES as usize {
        return Vec::new();
    }
    let registry = shared_registry();
    let parse = |text: &str| -> HashMap<String, String> {
        catch_unwind(AssertUnwindSafe(|| {
            registry
                .extract_entities(path, text)
                .into_iter()
                .map(|e| {
                    let id = e.id.clone();
                    (id, e.structural_hash.unwrap_or(e.content_hash))
                })
                .collect()
        }))
        .unwrap_or_default()
    };
    let (old, new) = (parse(before), parse(after));
    let mut changed: Vec<String> = new
        .iter()
        .filter(|(id, hash)| old.get(*id) != Some(*hash))
        .map(|(id, _)| id.clone())
        .chain(old.keys().filter(|id| !new.contains_key(*id)).cloned())
        .collect();
    changed.sort();
    changed.dedup();
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::create_dir_all(dir.path().join("tests")).unwrap();
        std::fs::write(
            dir.path().join("src/lib.rs"),
            "pub fn parse(s: &str) -> u32 { s.len() as u32 }\n\
             pub fn load(s: &str) -> u32 { parse(s) + 1 }\n\
             pub fn main_entry() -> u32 { load(\"x\") }\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("tests/lib_test.rs"),
            "#[test]\nfn loads_it() { assert_eq!(demo::load(\"ab\"), 3); }\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join(".git")).unwrap(); // .gitignore only counts inside a repository
        std::fs::write(dir.path().join(".gitignore"), "ignored.rs\n").unwrap();
        std::fs::write(dir.path().join("ignored.rs"), "fn parse() {}\n").unwrap();
        dir
    }

    #[test]
    fn it_finds_callers_callees_and_what_a_change_reaches() {
        let dir = workspace();
        let root = dir.path().canonicalize().unwrap();
        with_graph(&root, |g, stats| {
            assert!(stats.entities >= 3 && stats.files == 2, "{stats:?}");
            let Lookup::One(parse) = g.lookup("parse", None, None) else {
                panic!("one `parse`, the ignored file is not read");
            };
            assert_eq!(parse.path, "src/lib.rs");
            let used_by: Vec<_> = g
                .callers(&parse.id)
                .into_iter()
                .map(|l| l.entity.name)
                .collect();
            assert!(used_by.contains(&"load".to_owned()), "{used_by:?}");
            let Lookup::One(load) = g.lookup("load", None, Some("function")) else {
                panic!("one `load`");
            };
            let uses: Vec<_> = g
                .callees(&load.id)
                .into_iter()
                .map(|l| l.entity.name)
                .collect();
            assert!(uses.contains(&"parse".to_owned()), "{uses:?}");
            let impact = g.impact(&parse.id, 0, 10);
            let names: Vec<_> = impact
                .dependents
                .iter()
                .map(|r| r.entity.name.as_str())
                .collect();
            assert!(
                names.contains(&"load") && names.contains(&"main_entry"),
                "{names:?}"
            );
            assert_eq!(impact.dependents[0].hops, 1, "nearest first");
            assert!(matches!(g.lookup("nothing_here", None, None), Lookup::None));
            assert_ne!(g.outline("src/lib.rs").len(), 0);
        });
    }

    #[test]
    fn a_query_after_an_edit_sees_the_edit() {
        let dir = workspace();
        let root = dir.path().canonicalize().unwrap();
        with_graph(&root, |g, _| {
            assert!(matches!(g.lookup("brand_new", None, None), Lookup::None));
        });
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(
            dir.path().join("src/extra.rs"),
            "pub fn brand_new() -> u32 { 7 }\n",
        )
        .unwrap();
        with_graph(&root, |g, stats| {
            assert!(matches!(g.lookup("brand_new", None, None), Lookup::One(_)));
            assert!(stats.reparsed >= 1);
        });
        std::fs::remove_file(dir.path().join("src/extra.rs")).unwrap();
        with_graph(&root, |g, _| {
            assert!(matches!(g.lookup("brand_new", None, None), Lookup::None));
        });
    }

    #[test]
    fn same_named_entities_are_listed_not_guessed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "fn run() {}\n").unwrap();
        std::fs::write(dir.path().join("b.rs"), "fn run() {}\n").unwrap();
        let root = dir.path().canonicalize().unwrap();
        with_graph(&root, |g, _| {
            let Lookup::Many(all) = g.lookup("run", None, None) else {
                panic!("two matches");
            };
            assert_eq!(all.len(), 2);
            assert!(matches!(
                g.lookup("run", Some("b.rs"), None),
                Lookup::One(_)
            ));
        });
    }

    #[test]
    fn only_a_real_change_to_an_entity_counts_as_changed() {
        let before = "fn a() { 1 }\n\nfn b() { 2 }\n";
        // `a` is only reformatted and gains a comment; `b` changes; `c` is new.
        let after = "// note\nfn a() {\n    1\n}\n\nfn b() { 3 }\n\nfn c() {}\n";
        let changed = changed_entities("x.rs", before, after);
        let names: Vec<&str> = changed
            .iter()
            .map(|id| id.rsplit("::").next().unwrap())
            .collect();
        assert_eq!(names, ["b", "c"], "{changed:?}");
        assert_eq!(changed_entities("notes.txt", "a", "b").len(), 0);
    }

    #[test]
    fn a_call_site_that_names_its_target_is_firm_and_a_guess_among_namesakes_is_not() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("lib.rs"),
            "pub struct A;\npub struct B;\n\
             impl A { pub fn run(&self) -> u32 { 1 } }\n\
             impl B { pub fn run(&self) -> u32 { 2 } }\n\
             pub fn solo() -> u32 { 3 }\n\
             pub fn exact() -> u32 { A::run(&A) + solo() }\n\
             pub fn vague(x: &A) -> u32 { x.run() }\n",
        )
        .unwrap();
        let root = dir.path().canonicalize().unwrap();
        with_graph(&root, |g, _| {
            let Lookup::One(a_run) = g.lookup("lib.rs::impl::A::run", None, None) else {
                panic!("A::run");
            };
            let callers: Vec<_> = g
                .callers(&a_run.id)
                .into_iter()
                .map(|l| (l.entity.name, l.firm, l.shared))
                .collect();
            assert!(
                callers.contains(&("exact".to_owned(), true, 1)),
                "A::run(..) names its type: {callers:?}"
            );
            assert!(
                callers.contains(&("vague".to_owned(), false, 1)),
                "x.run() does not say which run: {callers:?}"
            );
            let firm_first = g.callers(&a_run.id).first().map(|l| l.firm);
            assert_eq!(firm_first, Some(true), "firm links come first");
            let Lookup::One(solo) = g.lookup("solo", None, None) else {
                panic!("solo");
            };
            assert!(g.callers(&solo.id).iter().all(|l| l.firm && l.shared == 0));
            // `vague` depends on A::run only through the guess.
            let impact = g.impact(&a_run.id, 0, 10);
            let vague = impact.dependents.iter().find(|r| r.entity.name == "vague");
            assert_eq!(vague.map(|r| r.firm), Some(false), "{impact:?}");
            assert_eq!(impact.tentative, 1);
        });
    }

    #[test]
    fn tests_that_only_go_through_a_widely_used_entry_point_are_counted_not_listed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("tests")).unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/lib.py"),
            "def core():\n    return 1\n\n\ndef entry():\n    return core()\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("tests/test_direct.py"),
            "from src.lib import core\n\n\ndef test_checks_core():\n    assert core() == 1\n",
        )
        .unwrap();
        let mut many = String::new();
        for i in 0..30 {
            use std::fmt::Write as _;
            let _ = write!(many, "\n\ndef test_through_entry_{i}():\n    entry()\n");
        }
        std::fs::write(
            dir.path().join("tests/test_many.py"),
            format!("from src.lib import entry{many}"),
        )
        .unwrap();
        let root = dir.path().canonicalize().unwrap();
        with_graph(&root, |g, _| {
            let Lookup::One(core) = g.lookup("core", None, None) else {
                panic!("core");
            };
            let impact = g.impact(&core.id, 0, 100);
            let names: Vec<&str> = impact
                .tests
                .iter()
                .map(|r| r.entity.name.as_str())
                .collect();
            assert_eq!(names, ["test_checks_core"], "{impact:?}");
            assert_eq!(impact.tests_further, 30);
            assert_eq!(impact.hubs.len(), 1);
            assert_eq!(impact.hubs[0].entity.name, "entry");
            assert_eq!(impact.hubs[0].fan_in, 30);
            // A change to the entry point itself has all of them close by.
            let Lookup::One(entry) = g.lookup("entry", None, None) else {
                panic!("entry");
            };
            let own = g.impact(&entry.id, 0, 100);
            assert_eq!(own.tests.len(), 30);
            assert_eq!(own.tests_further, 0);
        });
    }

    #[test]
    fn a_trait_method_and_its_implementations_are_not_rivals_and_inline_tests_are_tests() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("lib.rs"),
            "pub trait Go { fn go(&self) -> u32; }\n\
             pub struct A;\n\
             impl Go for A { fn go(&self) -> u32 { 1 } }\n\
             pub fn use_it(t: &dyn Go) -> u32 { t.go() }\n\
             #[cfg(test)]\n\
             mod tests {\n    use super::*;\n    #[test]\n    fn uses_it() { assert_eq!(use_it(&A), 1); }\n}\n",
        )
        .unwrap();
        let root = dir.path().canonicalize().unwrap();
        with_graph(&root, |g, _| {
            let Lookup::One(decl) = g.lookup("lib.rs::trait::Go::go", None, None) else {
                panic!("the trait method");
            };
            let callers = g.callers(&decl.id);
            let use_it = callers.iter().find(|l| l.entity.name == "use_it");
            assert!(
                use_it.is_some_and(|l| l.firm && l.shared == 0),
                "{callers:?}"
            );
            let Lookup::One(use_it) = g.lookup("use_it", None, None) else {
                panic!("use_it");
            };
            let impact = g.impact(&use_it.id, 0, 10);
            assert!(impact.dependents.is_empty(), "{impact:?}");
            let names: Vec<_> = impact
                .tests
                .iter()
                .map(|r| r.entity.name.as_str())
                .collect();
            assert_eq!(names, ["uses_it"], "{impact:?}");
        });
    }
}
