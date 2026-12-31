//! Canonical `c1..c8` Harness IR loader, compatibility importers, pre-flight validator, and cache-invariant compiler.

pub mod compiler;
pub mod edit;
pub mod exporter;
pub mod loader;
pub mod skill;
pub mod surface;
pub mod validator;
pub mod workspace;

pub use compiler::{ContextCompiler, MemoryDocument, memory_documents};
pub use exporter::{export_agents_md, export_claude_md, export_portable_bundle_json};
pub use loader::{
    LoadedHarness, default_user_skill_roots, load_workspace_harness, load_workspace_harness_with,
    set_user_skill_roots,
};
pub use surface::{
    DEFAULT_ALWAYS_ON_MAX_CHARS, HarnessError, epicradle_default_surface, is_allowed, normalize_rel,
};
pub use validator::{
    ValidationIssue, ValidationReport, ValidationSeverity, autotrigger, validate_tree,
};
