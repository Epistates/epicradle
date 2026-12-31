//! Formally verifiable Cedar policy engine, shell AST risk analyzer, secret redactor,
//! session taint tracker, and repository trust store.

pub mod bundle;
pub mod engine;
pub mod redactor;
pub mod shell_ast;
mod shell_tables;
pub mod taint;
pub mod trust;

pub use bundle::{
    BundleKey, BundleSignatureAlgorithm, BundleSigner, BundleVersionStore, PolicyBundle,
    SignedPolicyBundle, generate_ed25519_keypair,
};
pub use engine::{
    DEFAULT_CEDAR_POLICIES, DeployPolicyInput, MeshPolicyInput, PolicyEngine, PolicyError,
    PolicyInput, PolicySnapshot, SharedCrewPolicyInput, is_protected_config, is_sensitive_path,
};
pub use redactor::{RedactionResult, SecretRedactor, StreamRedactor};
pub use shell_ast::{
    ShellRiskReport, analyze_shell_command, extract_approvable_command_prefixes,
    extract_safe_command_prefix, extract_safe_command_prefixes, unapprovable_command_links,
};
pub use taint::{DeclassificationGrant, TaintTracker};
pub use trust::{ApprovedSandbox, TrustStatus, TrustStore};
