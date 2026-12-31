//! Canonical `c1..c8` Harness IR, surface specification, provenance, and prompt-cache bundle.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::ids::BlobHash;
use crate::message::TrustLevel;

/// The eight canonical editable harness components (`c1..c8`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentKind {
    /// `c1`: System prompt (always-on).
    SystemPrompt,
    /// `c2`: Standing guardrails (always-on).
    Guardrails,
    /// `c3`: Durable domain memory (always-on).
    Memory,
    /// `c4`: Tool usage guidance (always-on).
    ToolGuidance,
    /// `c5`: Isolated subagent definition.
    Subagent,
    /// `c6`: On-demand procedural skill / pack.
    Skill,
    /// `c7`: Deterministic helper script.
    Script,
    /// `c8`: In-loop lifecycle hook or middleware.
    Hook,
}

/// Content-addressed tree of relative harness paths (`rel -> content`).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessTree {
    /// Sorted map of normalized relative path -> UTF-8 content.
    pub files: BTreeMap<String, String>,
}

impl HarnessTree {
    /// Creates an empty harness tree.
    pub const fn new() -> Self {
        Self {
            files: BTreeMap::new(),
        }
    }

    /// Inserts or replaces a file in the harness tree.
    pub fn insert(&mut self, rel: impl Into<String>, content: impl Into<String>) {
        self.files.insert(rel.into(), content.into());
    }

    /// Gets file content by relative path.
    pub fn get(&self, rel: &str) -> Option<&str> {
        self.files.get(rel).map(String::as_str)
    }

    /// Computes a deterministic BLAKE3 fingerprint over all sorted `(path, content)` pairs.
    pub fn fingerprint(&self) -> BlobHash {
        let mut hasher = blake3::Hasher::new();
        for (rel, content) in &self.files {
            hasher.update(&(rel.len() as u64).to_le_bytes());
            hasher.update(rel.as_bytes());
            hasher.update(&(content.len() as u64).to_le_bytes());
            hasher.update(content.as_bytes());
        }
        let digest = hasher.finalize();
        // Hex representation of blake3::Hash is always 64 lowercase hex chars.
        digest
            .to_hex()
            .as_str()
            .parse()
            .expect("blake3 hex digest is valid")
    }
}

/// Data-driven schema describing the editable surface and invariants of a harness substrate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SurfaceSpec {
    /// Substrate identifier (e.g., `"epicradle"`).
    pub name: String,
    /// Relative paths injected whole into every turn (always-on).
    pub always_on: Vec<String>,
    /// Hard character limit across all `always_on` files combined.
    pub always_on_max_chars: usize,
    /// File receiving auto-repaired skill triggers when needed.
    pub autotrigger_file: String,
    /// Directory containing `<name>/SKILL.md` skills (`c6`).
    pub skill_dir: String,
    /// Directory containing `<name>/AGENT.md` subagents (`c5`).
    pub subagent_dir: String,
    /// Directory containing deterministic scripts (`c7`).
    pub script_dir: String,
    /// Optional lifecycle hooks config path (`c8`).
    pub hooks_file: Option<String>,
    /// Allowed `PascalCase` lifecycle hook events.
    pub hook_events: BTreeSet<String>,
    /// Whether subagent definitions are permitted.
    pub allow_subagents: bool,
    /// Script basenames supplied by the runtime environment itself.
    pub reserved_scripts: BTreeSet<String>,
}

/// Records where a file in the compiled [`HarnessTree`] originated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvenanceRecord {
    /// Target relative path in the canonical [`HarnessTree`].
    pub target_path: String,
    /// Original filesystem path or `"builtin"` if synthesized from defaults.
    pub source_path: String,
    /// Source format label (`"epicradle"`, `"claude_md"`, `"agents_md"`, `"kiro_steering"`, `"codex_hooks"`, `"builtin"`).
    pub format: String,
    /// Component classification.
    pub component: ComponentKind,
}

/// Quantitative census of a compiled [`HarnessTree`].
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessCensus {
    /// Total characters across all `always_on` files.
    pub always_on_chars: usize,
    /// Configured always-on character cap.
    pub always_on_max_chars: usize,
    /// Estimated always-on tokens from the provider SDK.
    pub always_on_est_tokens: usize,
    /// Total file count in the harness tree.
    pub total_files: usize,
    /// Discovered skill names.
    pub skills: Vec<String>,
    /// Discovered subagent names.
    pub subagents: Vec<String>,
    /// Discovered script relative paths.
    pub scripts: Vec<String>,
    /// Count of configured lifecycle hook files.
    pub hooks: usize,
    /// Per-file provenance records.
    pub provenance: Vec<ProvenanceRecord>,
}

impl HarnessCensus {
    /// Percentage of the always-on character budget currently consumed (`0.0..=100.0+`).
    pub fn always_on_budget_pct(&self) -> f64 {
        if self.always_on_max_chars == 0 {
            return 0.0;
        }
        (self.always_on_chars as f64 / self.always_on_max_chars as f64) * 100.0
    }
}

/// Append-only dynamic context chunk delivered on the turn stream rather than the cached prefix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextChunk {
    /// Human-readable label (e.g., `"skill:rust-workspace"`, `"steering:src/*.rs"`).
    pub label: String,
    /// Provenance trust tag.
    pub trust: TrustLevel,
    /// Content injected into the dynamic turn context.
    pub content: String,
}

/// Compiled prompt bundle enforcing the KV Prompt-Cache Invariant:
/// `cached_prefix` (and `cached_prefix_hash`) depend *only* on `always_on` (`c1..c4`) plus
/// the sorted compact skill/subagent index, never on dynamic turn-level context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextBundle {
    /// Static system prefix eligible for provider KV caching.
    pub cached_prefix: String,
    /// BLAKE3 hash of `cached_prefix` to detect accidental cache busting.
    pub cached_prefix_hash: BlobHash,
    /// Dynamic chunks appended on the turn stream without mutating `cached_prefix`.
    pub dynamic_context: Vec<ContextChunk>,
    /// Quantitative census and provenance of the compiled harness.
    pub census: HarnessCensus,
}
