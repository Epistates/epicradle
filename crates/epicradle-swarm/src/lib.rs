//! Unified Spec DAG planner and bounded parallel Swarm orchestrator.
//!
//! Unifies specification plans (task dependency graphs) with multi-agent execution,
//! cycle detection, failure isolation, Mermaid graph export, and cancellation support.

pub mod orchestrator;
pub mod spec;

pub use orchestrator::{NodeWorkInput, SwarmConfig, SwarmOrchestrator, SwarmUpdate};
pub use spec::{
    MAX_PLAN_TASKS, MIN_PLAN_TASKS, NodeRole, NodeStatus, PlannedTask, SpecDag, SpecNode,
};

use thiserror::Error;

/// Errors returned while validating or orchestrating a [`SpecDag`].
#[derive(Debug, Error)]
pub enum SwarmError {
    /// Two nodes share the same identifier.
    #[error("duplicate spec node id `{0}`")]
    DuplicateNode(String),
    /// A node depends on an unknown identifier.
    #[error("node `{node}` depends on unknown node `{dependency}`")]
    UnknownDependency {
        /// Dependent node id.
        node: String,
        /// Missing dependency node id.
        dependency: String,
    },
    /// Graph contains a cyclic dependency.
    #[error("spec DAG contains a dependency cycle")]
    CycleDetected,
    /// A node starts in a state that execution can never advance.
    #[error("node `{node}` starts as {status}; only pending or completed nodes can run")]
    InvalidStatus {
        /// Offending node id.
        node: String,
        /// Its preset status label.
        status: &'static str,
    },
    /// A proposed plan broke a rule (task count, ids, text).
    #[error("invalid plan: {0}")]
    InvalidPlan(String),
    #[error("swarm has unfinished nodes without a runnable worker")]
    Incomplete,
}
