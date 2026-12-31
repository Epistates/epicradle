//! Native `Propose–Probe–Compose` self-evolution engine (`epicradle evolve`)
//! and passive `/reflect` experience lesson library over the `c1..c8` Harness IR.

pub mod engine;
pub mod experience;

pub use engine::{
    EvolutionMode, EvolutionReport, HarnessCandidate, HarnessEvolver, ProbeScore,
    apply_composed_tree, render_evolution_diff,
};
pub use experience::{ExperienceLesson, ExperienceLibrary, LessonCategory, sanitize_untrusted};

use thiserror::Error;

/// Errors raised while mining session experience or mutating/applying harness trees.
#[derive(Debug, Error)]
pub enum EvolveError {
    /// Filesystem I/O failure.
    #[error("evolve I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// Serialization failure reading or persisting experience logs.
    #[error("evolve JSON error: {0}")]
    Json(#[from] serde_json::Error),
    /// Path safety or harness surface validation error.
    #[error("harness constraint violation: {0}")]
    Harness(#[from] epicradle_harness::HarnessError),
}
