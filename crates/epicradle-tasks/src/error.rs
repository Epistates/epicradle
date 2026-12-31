//! Errors of the task layer. The text of each is written for the model that will read it.

use thiserror::Error;

/// Why a task could not be found, listed, bound to arguments or planned.
#[derive(Debug, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum TaskError {
    /// A task file could not be read.
    #[error("cannot read `{file}`: {reason}")]
    Io {
        /// The file.
        file: String,
        /// What went wrong.
        reason: String,
    },
    /// A runner's own output (or the task file) was not in the expected shape.
    #[error("{runner}: cannot read the task list: {reason}")]
    Parse {
        /// Runner id.
        runner: &'static str,
        /// What was wrong.
        reason: String,
    },
    /// No task of that name.
    #[error("{0}")]
    NotFound(String),
    /// A name matches tasks of more than one runner.
    #[error(
        "`{name}` is a task of more than one runner ({runners}): say which with `runner` or `runner:{name}`"
    )]
    Ambiguous {
        /// The task name.
        name: String,
        /// The runners that have it, comma separated.
        runners: String,
    },
    /// An argument the task does not take.
    #[error("task `{task}` has no parameter `{arg}`{}", known_hint(.known))]
    UnknownArg {
        /// Task name.
        task: String,
        /// The argument given.
        arg: String,
        /// The parameters it does take.
        known: Vec<String>,
    },
    /// A required parameter was not given.
    #[error("task `{task}` needs `{arg}`")]
    MissingArg {
        /// Task name.
        task: String,
        /// The parameter.
        arg: String,
    },
    /// A value that cannot be passed (wrong shape, too long, contains NUL).
    #[error("{0}")]
    BadValue(String),
    /// This runner cannot do what was asked of it.
    #[error("{0}")]
    Unsupported(String),
}

fn known_hint(known: &[String]) -> String {
    if known.is_empty() {
        " (it takes none; use `extra` for words after `--`)".to_owned()
    } else {
        format!(" (it takes: {})", known.join(", "))
    }
}
