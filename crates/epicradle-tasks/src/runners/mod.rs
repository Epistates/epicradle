//! The runner adapters. Each is one file: how to find the task file, list its tasks and plan a
//! run. See [`crate::Runner`].

pub mod just;
pub mod make;
pub mod must;
pub mod npm;
pub mod taskfile;
