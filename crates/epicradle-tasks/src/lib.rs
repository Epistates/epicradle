//! Project task runners, as one small interface.
//!
//! Most projects name their build, test and release steps in a task file: a `Mustfile`, a
//! `justfile`, a `Taskfile.yml`, a `Makefile`, the `scripts` of a `package.json`. This crate finds
//! those files, turns each into a list of [`TaskInfo`] in one shape, and plans a run as an
//! [`Invocation`] (a program and its arguments, never a shell string, so a value cannot become
//! shell syntax).
//!
//! It never starts a process. The host runs the planned command wherever it sees fit (epiCradle runs
//! it in its OS sandbox, after its own approval) and hands the output back to the adapter to
//! read. Adding a runner is one [`Runner`] implementation and one line in [`all_runners`].
//!
//! What a task file *claims* about a task (`read_only`, `destructive`) is a [`Safety`] class. It
//! is the file author's word: the host should enforce it, not trust it.

mod catalog;
mod digest;
mod error;
mod model;
mod render;
mod runner;
pub mod runners;

pub use catalog::{Catalog, CatalogEntry};
pub use digest::{definition_digest, grant_key, short_digest};
pub use error::TaskError;
pub use model::{
    ArgValues, Invocation, MAX_SOURCE_BYTES, Param, ParamKind, Safety, Source, TaskArgs, TaskInfo,
};
pub use render::{RunReport, render_detail, render_list, render_result};
pub use runner::{Runner, all_runners, binary_on_path, read_source};
