//! Structural code intelligence: multi-language symbol extraction, `PageRank` repo-map,
//! and workspace Cargo JSON diagnostics.

mod certainty;
pub mod diagnostics;
pub mod graph;
pub mod lsp;
pub mod repomap;
pub mod symbols;

pub use diagnostics::{
    Diagnostic, DiagnosticSeverity, DiagnosticsError, parse_cargo_diagnostics,
    run_workspace_diagnostics, try_run_workspace_diagnostics,
};
pub use graph::{
    CodeEntity, CodeGraph, GraphStats, Hub, Impact, Link, Lookup, Reach, TEST_MAX_HOPS,
    changed_entities, with_graph,
};
pub use lsp::{
    LspClient, LspLocation, detect_language_server, encode_lsp_frame, file_uri, read_lsp_frame,
    uri_to_rel_path,
};
pub use repomap::{RankedFile, RepoMap, build_repo_map};
pub use symbols::{
    FileSymbols, SymbolInfo, SymbolKind, SyntaxCheck, check_syntax, extract_file_symbols,
    language_for_path,
};

use thiserror::Error;

/// Errors returned by [`crate`] code intelligence routines.
#[derive(Debug, Error)]
pub enum CodeIntelError {
    /// Failed to walk or read workspace files.
    #[error("codeintel I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// Language server protocol spawn, framing, or RPC failure.
    #[error("LSP client error: {0}")]
    Lsp(String),
}
