//! The interface one task runner implements, and the helpers adapters share.

use std::fs;
use std::io::Read as _;
use std::path::Path;

use crate::error::TaskError;
use crate::model::{Invocation, MAX_SOURCE_BYTES, Source, TaskArgs, TaskInfo};

/// One task runner: how to find its file, list its tasks and plan a run.
///
/// An adapter only *describes* commands. The host runs them, and it hands the output of the list
/// command back to [`Runner::parse_list`]. An adapter that can read its tasks from the file alone
/// (`package.json`) returns `None` from [`Runner::list_command`] and parses `source.text`.
pub trait Runner: Send + Sync {
    /// Short stable name: `must`, `just`, `task`, `make`, `npm`.
    fn id(&self) -> &'static str;

    /// Looks for this runner's task file directly in `dir` (not in parents). `Ok(None)` when
    /// there is none.
    fn detect(&self, dir: &Path) -> Result<Option<Source>, TaskError>;

    /// The command that lists the tasks as data, or `None` when the file alone is enough.
    fn list_command(&self, source: &Source) -> Option<Invocation>;

    /// Explain a known list-command failure using only the host's existing diagnostic.
    fn list_error(&self, error: String) -> String {
        error
    }

    /// Reads the tasks. `stdout` is the output of [`Runner::list_command`] (empty when there is
    /// none). Private helpers are returned with `private` set, not dropped.
    fn parse_list(&self, source: &Source, stdout: &str) -> Result<Vec<TaskInfo>, TaskError>;

    /// A command that prints one task's definition, when the list does not carry it
    /// (`TaskInfo::definition` is `None`). Its output becomes the definition.
    fn definition_command(&self, _source: &Source, _task: &TaskInfo) -> Option<Invocation> {
        None
    }

    /// The command that runs `task` with `args`. `allow_destructive` is set only after a person
    /// approved this exact run; a runner with its own destructive gate passes its flag then.
    fn run_command(
        &self,
        source: &Source,
        task: &TaskInfo,
        args: &TaskArgs,
        allow_destructive: bool,
    ) -> Result<Invocation, TaskError>;
}

/// Every runner this crate knows, in the order their tasks are listed.
#[must_use]
pub fn all_runners() -> Vec<Box<dyn Runner>> {
    vec![
        Box::new(crate::runners::must::Must),
        Box::new(crate::runners::just::Just),
        Box::new(crate::runners::taskfile::Taskfile),
        Box::new(crate::runners::npm::Npm),
        Box::new(crate::runners::make::Make),
    ]
}

/// The first of `names` that is a regular file directly in `dir`, read whole. Names match
/// exactly, so `justfile` and `Justfile` are different on every file system.
pub fn read_source(dir: &Path, names: &[&str]) -> Result<Option<(String, String)>, TaskError> {
    // Preserve exact spelling on case-insensitive volumes, retaining only candidate names.
    let io = |e: std::io::Error| TaskError::Io {
        file: dir.display().to_string(),
        reason: e.to_string(),
    };
    let mut present = vec![false; names.len()];
    for entry in fs::read_dir(dir).map_err(io)? {
        let name = entry.map_err(io)?.file_name();
        if let Some(i) = names.iter().position(|candidate| name == *candidate) {
            present[i] = true;
            if i == 0 {
                break;
            }
        }
    }
    for (name, exists) in names.iter().zip(present) {
        if !exists {
            continue;
        }
        let path = dir.join(name);
        let io = |e: std::io::Error| TaskError::Io {
            file: (*name).to_owned(),
            reason: e.to_string(),
        };
        let meta = fs::symlink_metadata(&path).map_err(io)?;
        if meta.is_dir() {
            continue;
        }
        if !meta.is_file() {
            return Err(TaskError::Io {
                file: (*name).to_owned(),
                reason: "expected a regular task file without symlinks".into(),
            });
        }
        if meta.len() > MAX_SOURCE_BYTES {
            return Err(TaskError::Io {
                file: (*name).to_owned(),
                reason: format!("larger than {MAX_SOURCE_BYTES} bytes"),
            });
        }
        let mut text = String::new();
        fs::File::open(&path)
            .map_err(io)?
            .take(MAX_SOURCE_BYTES + 1)
            .read_to_string(&mut text)
            .map_err(io)?;
        if text.len() as u64 != meta.len() {
            return Err(TaskError::Io {
                file: (*name).to_owned(),
                reason: "changed while reading the task file".into(),
            });
        }
        return Ok(Some(((*name).to_owned(), text)));
    }
    Ok(None)
}

/// Whether `program` can be found: as a path when it has a separator, else on `PATH`.
#[must_use]
pub fn binary_on_path(program: &str) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    let runnable = |p: &Path| {
        fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if program.contains('/') {
        return runnable(Path::new(program));
    }
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| runnable(&dir.join(program))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_is_read_by_exact_name_and_bounded() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("justfile"), "a:\n  echo\n").unwrap();
        let (name, text) = read_source(dir.path(), &["Justfile", "justfile"])
            .unwrap()
            .unwrap();
        assert_eq!(name, "justfile");
        assert!(text.starts_with("a:"));
        assert!(read_source(dir.path(), &["Makefile"]).unwrap().is_none());
        fs::create_dir(dir.path().join("Makefile")).unwrap();
        assert!(
            read_source(dir.path(), &["Makefile"]).unwrap().is_none(),
            "a folder is not a task file"
        );
        fs::write(
            dir.path().join("big"),
            vec![b'x'; MAX_SOURCE_BYTES as usize + 1],
        )
        .unwrap();
        assert!(read_source(dir.path(), &["big"]).is_err());
    }

    #[test]
    fn programs_are_found_on_the_path() {
        assert!(binary_on_path("sh"));
        assert!(binary_on_path("/bin/sh"));
        assert!(!binary_on_path("definitely-not-a-program-xyz"));
    }
}
