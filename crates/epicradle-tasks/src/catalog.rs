//! The tasks of one directory, from every runner that has a file there.

use crate::error::TaskError;
use crate::model::{Source, TaskInfo};

/// One runner's file and what could be learned from it.
#[derive(Debug, Clone, PartialEq)]
pub struct CatalogEntry {
    /// The task file.
    pub source: Source,
    /// Its tasks. Empty when `error` is set.
    pub tasks: Vec<TaskInfo>,
    /// Why the tasks could not be listed (the runner is not installed, the file does not parse).
    pub error: Option<String>,
}

/// The entries of a directory, in the order [`crate::all_runners`] lists the runners.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Catalog {
    /// One per task file found.
    pub entries: Vec<CatalogEntry>,
}

impl Catalog {
    /// The task called `name` (optionally `runner:name`), and the entry it belongs to.
    ///
    /// `runner` narrows the search to one runner. A private task is not an entry point and is
    /// not found.
    pub fn find(
        &self,
        runner: Option<&str>,
        name: &str,
    ) -> Result<(&CatalogEntry, &TaskInfo), TaskError> {
        let (runner, name) = match runner {
            Some(r) => (Some(r), name),
            None => self.split_qualified(name),
        };
        let wanted = |e: &&CatalogEntry| runner.is_none_or(|r| e.source.runner == r);
        let matches: Vec<(&CatalogEntry, &TaskInfo)> = self
            .entries
            .iter()
            .filter(wanted)
            .flat_map(|e| {
                e.tasks
                    .iter()
                    .filter(|t| t.name == name && !t.private)
                    .map(move |t| (e, t))
            })
            .collect();
        match matches.as_slice() {
            [one] => Ok(*one),
            [] => Err(self.not_found(runner, name)),
            many => Err(TaskError::Ambiguous {
                name: name.to_owned(),
                runners: many
                    .iter()
                    .map(|(e, _)| e.source.runner)
                    .collect::<Vec<_>>()
                    .join(", "),
            }),
        }
    }

    /// `runner:name` when the part before the first colon is a runner this directory has.
    fn split_qualified<'a>(&self, name: &'a str) -> (Option<&'a str>, &'a str) {
        if let Some((head, tail)) = name.split_once(':')
            && self.entries.iter().any(|e| e.source.runner == head)
            && !tail.is_empty()
        {
            return (Some(head), tail);
        }
        (None, name)
    }

    fn not_found(&self, runner: Option<&str>, name: &str) -> TaskError {
        if let Some(entry) = self.entries.iter().find(|entry| {
            entry.error.is_some()
                && (runner == Some(entry.source.runner) || self.entries.len() == 1)
        }) {
            return TaskError::NotFound(format!(
                "{} cannot list its tasks: {}",
                entry.source.runner,
                entry.error.as_deref().unwrap_or_default()
            ));
        }
        let names: Vec<&str> = self
            .entries
            .iter()
            .filter(|e| runner.is_none_or(|r| e.source.runner == r))
            .flat_map(|e| {
                e.tasks
                    .iter()
                    .filter(|t| !t.private)
                    .map(|t| t.name.as_str())
            })
            .collect();
        if self.entries.is_empty() {
            return TaskError::NotFound(
                "no task file here (justfile, Taskfile.yml, Makefile or package.json scripts). Use `task_list` to see what exists.".into(),
            );
        }
        let mut near: Vec<&str> = names
            .iter()
            .copied()
            .filter(|n| close(n, name))
            .take(3)
            .collect();
        near.dedup();
        let hint = if near.is_empty() {
            let shown: Vec<&str> = names.iter().copied().take(12).collect();
            let more = names.len().saturating_sub(shown.len());
            let tail = if more > 0 {
                format!(", +{more} more")
            } else {
                String::new()
            };
            format!("tasks: {}{tail}", shown.join(", "))
        } else {
            format!("did you mean {}?", near.join(" or "))
        };
        TaskError::NotFound(format!("no task `{name}`; {hint}"))
    }
}

/// Whether two names are near enough for a suggestion: one holds the other, or they are within
/// one edit (two for longer names), where swapping two neighbours counts as one.
fn close(candidate: &str, name: &str) -> bool {
    if name.len() >= 3 && (candidate.contains(name) || name.contains(candidate)) {
        return true;
    }
    // A typo suggestion is optional. Do not allocate a distance matrix for
    // arbitrary script names, and consider only the band within two edits.
    if candidate.len().max(name.len()) > 256 {
        return false;
    }
    let (a, b): (Vec<char>, Vec<char>) = (candidate.chars().collect(), name.chars().collect());
    let limit = if a.len().min(b.len()) >= 6 { 2 } else { 1 };
    if a.len().abs_diff(b.len()) > limit {
        return false;
    }
    let mut prev: Vec<_> = (0..=b.len()).collect();
    let mut older = prev.clone();
    let mut row = prev.clone();
    for i in 1..=a.len() {
        let lo = i.saturating_sub(limit).max(1);
        let hi = (i + limit).min(b.len());
        row[lo - 1] = if lo == 1 { i } else { limit + 1 };
        if hi < b.len() {
            row[hi + 1] = limit + 1;
        }
        for j in lo..=hi {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            row[j] = (prev[j] + 1).min(row[j - 1] + 1).min(prev[j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                row[j] = row[j].min(older[j - 2] + 1);
            }
        }
        std::mem::swap(&mut older, &mut prev);
        std::mem::swap(&mut prev, &mut row);
    }
    prev[b.len()] <= limit
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use super::*;
    use crate::model::Safety;

    fn entry(runner: &'static str, names: &[(&str, bool)]) -> CatalogEntry {
        CatalogEntry {
            source: Source {
                runner,
                dir: PathBuf::from("/w"),
                file: "f".into(),
                text: String::new(),
                detail: BTreeMap::new(),
            },
            tasks: names
                .iter()
                .map(|(n, private)| TaskInfo {
                    runner: runner.into(),
                    name: (*n).into(),
                    summary: String::new(),
                    params: Vec::new(),
                    safety: Safety::Unknown,
                    private: *private,
                    definition: None,
                    unsupported: None,
                })
                .collect(),
            error: None,
        }
    }

    #[test]
    fn a_name_is_found_qualified_or_not_and_ambiguity_is_reported() {
        let catalog = Catalog {
            entries: vec![
                entry(
                    "must",
                    &[("test", false), ("lint", false), ("helper", true)],
                ),
                entry("just", &[("test", false), ("build", false)]),
            ],
        };
        assert_eq!(catalog.find(None, "lint").unwrap().0.source.runner, "must");
        assert_eq!(catalog.find(None, "build").unwrap().0.source.runner, "just");
        assert_eq!(
            catalog.find(None, "just:test").unwrap().0.source.runner,
            "just"
        );
        assert_eq!(catalog.find(Some("must"), "test").unwrap().1.name, "test");
        assert!(matches!(
            catalog.find(None, "test"),
            Err(TaskError::Ambiguous { .. })
        ));
        assert!(
            catalog.find(None, "helper").is_err(),
            "a private task is not an entry point"
        );
    }

    #[test]
    fn a_missing_name_suggests_a_near_one_or_lists_what_exists() {
        let catalog = Catalog {
            entries: vec![entry("must", &[("test", false), ("lint", false)])],
        };
        let near = catalog.find(None, "tset").unwrap_err().to_string();
        assert!(near.contains("did you mean test"), "{near}");
        let far = catalog.find(None, "deploy").unwrap_err().to_string();
        assert!(far.contains("tasks: test, lint"), "{far}");
        let none = Catalog::default().find(None, "x").unwrap_err().to_string();
        assert!(none.contains("no task file"), "{none}");
    }
}
