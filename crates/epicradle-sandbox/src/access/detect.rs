//! Detect built-in presets by filename. Never open a manifest or run a toolchain.
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::PRESETS;

const MAX_ENTRIES: usize = 50_000;
const MAX_DEPTH: usize = 12;
const MAX_EXAMPLES: usize = 4;
const SKIP_DIRS: &[&str] = &[
    "node_modules",
    "vendor",
    "target",
    "dist",
    "build",
    "out",
    "coverage",
    "__pycache__",
    "venv",
    "site-packages",
    "Pods",
    "DerivedData",
    "zig-out",
    "zig-cache",
    "_build",
    "deps",
    "obj",
];

#[derive(Debug, Default, Serialize)]
pub struct Detection {
    /// Each detected preset with a few matching paths relative to the workspace.
    pub matches: BTreeMap<&'static str, Vec<PathBuf>>,
    /// A limit or filesystem error cut the scan short.
    pub incomplete: bool,
}

fn matches(path: &Path, name: &str, is_dir: bool, marker: &str) -> bool {
    let directory_marker = matches!(marker, "*.xcodeproj" | "*.xcworkspace");
    if directory_marker != is_dir {
        return false;
    }
    if let Some(suffix) = marker.strip_prefix('*') {
        return name.len() > suffix.len() && name.ends_with(suffix);
    }
    name == marker || (marker.contains('/') && path.ends_with(marker))
}

/// Scan the workspace root or include nested projects. Skip symlinks, hidden directories,
/// dependencies and build outputs. Keep only a few sorted examples for each preset.
#[must_use]
pub fn detect(workspace: &Path, recursive: bool) -> Detection {
    let mut result = Detection::default();
    let mut queue = VecDeque::from([(PathBuf::new(), 0)]);
    let mut remaining = MAX_ENTRIES;
    while let Some((dir, depth)) = queue.pop_front() {
        let Ok(entries) = std::fs::read_dir(workspace.join(&dir)) else {
            result.incomplete = true;
            continue;
        };
        for entry in entries {
            if remaining == 0 {
                result.incomplete = true;
                return result;
            }
            remaining -= 1;
            let Ok(entry) = entry else {
                result.incomplete = true;
                continue;
            };
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.starts_with('.') || name.chars().any(char::is_control) {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                result.incomplete = true;
                continue;
            };
            if !kind.is_file() && !kind.is_dir() {
                continue;
            }
            let path = dir.join(name);
            if kind.is_dir() && !name.ends_with(".xcodeproj") && !name.ends_with(".xcworkspace") {
                if recursive && !SKIP_DIRS.contains(&name) {
                    if depth < MAX_DEPTH {
                        queue.push_back((path, depth + 1));
                    } else {
                        result.incomplete = true;
                    }
                }
                continue;
            }
            for preset in PRESETS {
                if preset
                    .manifests
                    .iter()
                    .any(|m| matches(&path, name, kind.is_dir(), m))
                {
                    let examples = result.matches.entry(preset.name).or_default();
                    examples.push(path.clone());
                    examples.sort_by(|a, b| {
                        a.components()
                            .count()
                            .cmp(&b.components().count())
                            .then_with(|| a.cmp(b))
                    });
                    // Preserve top-level manifests for workspace_info.
                    examples.truncate(if recursive { MAX_EXAMPLES } else { 32 });
                }
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn every_preset_recognizes_its_manifests_in_nested_projects() {
        let ws = tempfile::tempdir().unwrap();
        for p in PRESETS {
            let folder = ws.path().join(p.name);
            for marker in p.manifests {
                let path = folder.join(marker.replace('*', "demo"));
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                if marker.ends_with(".xcodeproj") || marker.ends_with(".xcworkspace") {
                    fs::create_dir(&path).unwrap();
                } else {
                    fs::write(&path, "").unwrap();
                }
                let result = detect(&folder, true);
                assert!(result.matches.contains_key(p.name), "{marker}");
                if path.is_dir() {
                    fs::remove_dir(path).unwrap();
                } else {
                    fs::remove_file(path).unwrap();
                }
            }
        }
    }

    #[test]
    fn scan_is_bounded_and_ignores_generated_trees_and_symlinks() {
        let ws = tempfile::tempdir().unwrap();
        for ignored in [
            "node_modules/demo",
            "target/deps",
            "vendor",
            ".git",
            ".hidden",
        ] {
            let dir = ws.path().join(ignored);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("package.json"), "").unwrap();
        }
        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            fs::write(outside.path().join("Cargo.toml"), "").unwrap();
            std::os::unix::fs::symlink(outside.path(), ws.path().join("foreign")).unwrap();
            std::os::unix::fs::symlink(
                outside.path().join("Cargo.toml"),
                ws.path().join("Cargo.toml"),
            )
            .unwrap();
            assert!(detect(ws.path(), true).matches.is_empty());
        }
        fs::create_dir_all(ws.path().join("nested/demo.xcodeproj")).unwrap();
        assert!(detect(ws.path(), false).matches.is_empty());
        let scan = detect(ws.path(), true);
        assert!(!scan.incomplete);
        assert_eq!(scan.matches.len(), 1);
        assert_eq!(
            scan.matches["swift"],
            [PathBuf::from("nested/demo.xcodeproj")]
        );
        fs::create_dir_all(ws.path().join("a/".repeat(MAX_DEPTH + 1))).unwrap();
        assert!(detect(ws.path(), true).incomplete);
    }
}
