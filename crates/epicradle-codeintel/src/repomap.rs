//! Deterministic `PageRank` repository mapper fitting key files & symbols into a token budget.

use connectllm::engine::estimate_text_tokens;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use ignore::WalkBuilder;
use serde::{Deserialize, Serialize};

use crate::CodeIntelError;
use crate::symbols::{FileSymbols, SymbolInfo, extract_file_symbols, language_for_path};

const MAX_SOURCE_BYTES: u64 = 256 * 1024;
const PAGERANK_DAMPING: f64 = 0.85;
const PAGERANK_ITERS: usize = 20;
/// Most source files the map will read. Larger trees are cut off and the map says so.
const MAX_FILES: usize = 5_000;
/// Most source bytes the map will read in total.
const MAX_TOTAL_BYTES: u64 = 64 * 1024 * 1024;

/// One workspace source file scored by reference centrality.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RankedFile {
    /// Workspace-relative POSIX path.
    pub path: String,
    /// Detected language label.
    pub language: String,
    /// Normalized `PageRank` score in `[0.0, 1.0]`.
    pub rank: f64,
    /// Extracted symbols in source order.
    pub symbols: Vec<SymbolInfo>,
}

/// Complete structural repository map synthesized for prompt context or UI browsing.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RepoMap {
    /// Total indexed source files.
    pub files_indexed: usize,
    /// Total extracted symbols across all indexed files.
    pub total_symbols: usize,
    /// Files sorted descending by `PageRank` centrality.
    pub ranked_files: Vec<RankedFile>,
    /// Compact token-budgeted outline text.
    pub summary: String,
    /// Estimated token cost of `summary`.
    pub estimated_tokens: usize,
}

/// Builds a PageRank-sorted [`RepoMap`] for `workspace` bounded by `max_tokens`.
pub fn build_repo_map(
    workspace: &Path,
    max_tokens: usize,
    focus_path: Option<&str>,
) -> Result<RepoMap, CodeIntelError> {
    let mut file_records: Vec<(FileSymbols, String)> = Vec::new();
    let mut total_bytes = 0u64;
    let mut files_omitted = 0usize;
    let walker = WalkBuilder::new(workspace)
        .hidden(false)
        .git_ignore(true)
        .git_exclude(true)
        .sort_by_file_path(Ord::cmp)
        .filter_entry(|entry| {
            let name = entry.file_name().to_string_lossy();
            !matches!(
                name.as_ref(),
                ".git" | "target" | "node_modules" | ".next" | "dist"
            )
        })
        .build();

    for entry in walker.flatten() {
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.len() > MAX_SOURCE_BYTES {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(workspace) else {
            continue;
        };
        let rel_posix = rel.to_string_lossy().replace('\\', "/");
        if language_for_path(&rel_posix).is_none() {
            continue;
        }
        if file_records.len() >= MAX_FILES
            || total_bytes.saturating_add(meta.len()) > MAX_TOTAL_BYTES
        {
            files_omitted += 1;
            continue;
        }
        let Ok(content) = fs::read_to_string(entry.path()) else {
            continue;
        };
        total_bytes += meta.len();
        let extracted = extract_file_symbols(&rel_posix, &content);
        file_records.push((extracted, content));
    }

    // Deterministic input ordering before PageRank iteration.
    file_records.sort_by(|a, b| a.0.path.cmp(&b.0.path));

    let n = file_records.len();
    if n == 0 {
        return Ok(RepoMap::default());
    }

    // Index stems and symbol names -> owning file indices.
    let mut token_owners: HashMap<String, Vec<usize>> = HashMap::new();
    for (idx, (fsym, _)) in file_records.iter().enumerate() {
        if let Some(stem) = Path::new(&fsym.path).file_stem().and_then(|s| s.to_str())
            && stem.len() >= 3
            && !matches!(stem, "lib" | "mod" | "main" | "index" | "tests")
        {
            token_owners.entry(stem.to_owned()).or_default().push(idx);
        }
        for sym in &fsym.symbols {
            if sym.name.len() >= 3 {
                token_owners.entry(sym.name.clone()).or_default().push(idx);
            }
        }
    }

    // Directed weighted adjacency list: `edges[src]` -> `[(dst, weight)]`.
    let mut edges: Vec<Vec<(usize, f64)>> = vec![Vec::new(); n];
    for (src, (fsym, content)) in file_records.iter().enumerate() {
        // Ordered so the float sums below do not depend on hash iteration order.
        let mut weights: BTreeMap<usize, f64> = BTreeMap::new();
        let mut seen_tokens: HashSet<&str> = HashSet::new();

        for imp in &fsym.imports {
            for part in imp
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .filter(|p| p.len() >= 3)
            {
                if let Some(owners) = token_owners.get(part) {
                    for &dst in owners {
                        if dst != src {
                            *weights.entry(dst).or_insert(0.0) += 2.0;
                        }
                    }
                }
            }
        }

        for word in content
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .filter(|w| w.len() >= 3)
        {
            if !seen_tokens.insert(word) {
                continue;
            }
            if let Some(owners) = token_owners.get(word)
                && owners.len() <= 4
            {
                for &dst in owners {
                    if dst != src {
                        *weights.entry(dst).or_insert(0.0) += 1.0;
                    }
                }
            }
        }

        if let Some(focus) = focus_path
            && (fsym.path == focus || fsym.path.ends_with(focus))
        {
            for w in weights.values_mut() {
                *w *= 3.0;
            }
        }

        let total: f64 = weights.values().sum();
        if total > 0.0 {
            edges[src] = weights
                .into_iter()
                .map(|(dst, w)| (dst, w / total))
                .collect();
        }
    }

    let nf = n as f64;
    let mut ranks = vec![1.0 / nf; n];
    let personalization: Vec<f64> = file_records
        .iter()
        .map(|(fsym, _)| {
            if let Some(focus) = focus_path
                && (fsym.path == focus || fsym.path.ends_with(focus))
            {
                4.0
            } else {
                1.0
            }
        })
        .collect();
    let pers_sum: f64 = personalization.iter().sum();

    for _ in 0..PAGERANK_ITERS {
        let mut next: Vec<f64> = personalization
            .iter()
            .map(|p| (1.0 - PAGERANK_DAMPING) * (p / pers_sum))
            .collect();
        let mut dangling_mass = 0.0;

        for (src, outs) in edges.iter().enumerate() {
            if outs.is_empty() {
                dangling_mass += ranks[src];
            } else {
                for &(dst, frac) in outs {
                    next[dst] += PAGERANK_DAMPING * ranks[src] * frac;
                }
            }
        }
        if dangling_mass > 0.0 {
            for (idx, p) in personalization.iter().enumerate() {
                next[idx] += PAGERANK_DAMPING * dangling_mass * (p / pers_sum);
            }
        }
        ranks = next;
    }

    let total_symbols: usize = file_records.iter().map(|(f, _)| f.symbols.len()).sum();
    let mut ranked_files: Vec<RankedFile> = file_records
        .into_iter()
        .enumerate()
        .map(|(i, (fsym, _))| RankedFile {
            path: fsym.path,
            language: fsym.language,
            rank: ranks[i],
            symbols: fsym.symbols,
        })
        .collect();

    ranked_files.sort_by(|a, b| {
        b.rank
            .partial_cmp(&a.rank)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.path.cmp(&b.path))
    });

    let mut summary = format_budgeted_summary(&ranked_files, max_tokens);
    if files_omitted > 0 {
        let _ = writeln!(
            summary,
            "# note: {files_omitted} more source files were not indexed (size cap reached)"
        );
    }
    let estimated_tokens = estimate_text_tokens([summary.as_str()]) as usize;

    Ok(RepoMap {
        files_indexed: ranked_files.len(),
        total_symbols,
        ranked_files,
        summary,
        estimated_tokens,
    })
}

fn format_budgeted_summary(files: &[RankedFile], max_tokens: usize) -> String {
    let mut out = String::new();
    for file in files {
        let header = format!(
            "# {} ({}, rank {:.3})\n",
            file.path, file.language, file.rank
        );
        if max_tokens > 0
            && estimate_text_tokens([out.as_str(), header.as_str()]) > max_tokens as u64
        {
            break;
        }
        out.push_str(&header);
        for sym in file.symbols.iter().take(12) {
            let entry = format!("  L{:<4} {}\n", sym.line, sym.signature);
            if max_tokens > 0
                && estimate_text_tokens([out.as_str(), entry.as_str()]) > max_tokens as u64
            {
                return out;
            }
            out.push_str(&entry);
        }
    }
    if out.is_empty() && !files.is_empty() {
        let _ = writeln!(out, "# {} ({} files indexed)", files[0].path, files.len());
    }
    out
}
