//! OS-level sandboxing (macOS Seatbelt SBPL / Linux bubblewrap), secret environment scrubbing,
//! and shell network policy.

pub mod access;
pub mod checkpoint;
pub mod egress;
pub mod env;
pub mod runner;
pub mod seatbelt;
pub mod worktree;

pub use checkpoint::{
    GitTreeCheckpoint, apply_tree_to_dir, capture_git_checkpoint, diff_git_checkpoint,
    restore_git_checkpoint,
};
pub use egress::EgressPolicy;
pub use env::{folder_grant_problem, is_sensitive_env_key, scrub_env};
pub use runner::{
    ArgvRun, Launch, SandboxBackend, SandboxChecks, SandboxError, SandboxMode, SandboxedOutput,
    build_bwrap_args, build_bwrap_args_with_home, build_bwrap_args_with_roots, probe_sandbox,
    run_sandboxed_argv, run_sandboxed_shell, run_sandboxed_shell_keeping_partial,
    run_sandboxed_shell_keeping_partial_with_roots, run_sandboxed_shell_with_input,
    run_sandboxed_shell_with_strict, sandboxed_command, shell_command_with_roots,
};
pub use seatbelt::{
    generate_seatbelt_profile, generate_seatbelt_profile_with_home,
    generate_seatbelt_profile_with_roots,
};
pub use worktree::{CloneCheck, ManagedWorktree, WarmCacheReport, WorktreeGuard};
