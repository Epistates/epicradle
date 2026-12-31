//! What a sandboxed command may write beyond the workspace, from the user's own settings.
//!
//! A build writes to places outside the project: cargo's download cache, npm's cache, Go's build
//! cache. The sandbox stops that by default, and a person should not have to find out why from an
//! error. This module is the other half: **presets** (named sets of the cache folders a toolchain
//! needs), **roots** the user lists, the checks every one of them passes, and the **hint** that
//! tells the model and the user which setting would fix a blocked write.
//!
//! Nothing here widens the sandbox by itself. The caller passes the settings of the user's global
//! file, and of the project's file only when the workspace is trusted.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use epicradle_types::SandboxSettings;
use serde::Serialize;

use crate::env::home_dir;

mod catalog;
mod detect;

pub(crate) use catalog::cache_environment;
use catalog::preset_paths;
pub use catalog::{PRESETS, Preset, preset};
pub use detect::{Detection, detect};

/// A custom name is a single CLI argument, distinct from every built-in preset.
#[must_use]
pub fn valid_custom_name(name: &str) -> bool {
    name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
        && preset(name).is_none()
}

/// Whose settings an entry came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// The user's global file: every project.
    Global,
    /// The project's own file.
    Project,
}

/// One file-read or command-write root, and where it came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Root {
    /// The canonical folder.
    pub path: PathBuf,
    /// Which file asked for it.
    pub origin: Origin,
    /// True for a command write root, false for a file-tool read root.
    pub write: bool,
    /// The entry as written (`~/.cargo/registry`) or `preset rust`.
    pub source: String,
}

/// The folders the settings allow, and what was wrong with the rest.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Resolved {
    /// Folders that exist and may be allowed, without repeats.
    pub roots: Vec<Root>,
    /// One sentence for each entry that was left out and why.
    pub problems: Vec<String>,
}

impl Resolved {
    /// Only the folders eligible for command writes.
    #[must_use]
    pub fn paths(&self) -> Vec<PathBuf> {
        self.roots
            .iter()
            .filter(|r| r.write)
            .map(|r| r.path.clone())
            .collect()
    }
}

/// `raw` as an absolute path: `~`, `~/x`, `$VAR/x` and `${VAR}/x` are expanded (`$HOME` is
/// `home`); anything else must already be absolute. `None` when it is relative or names a
/// variable that is not set.
#[must_use]
pub fn expand(raw: &str, home: Option<&Path>) -> Option<PathBuf> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if raw == "~" {
        return home.map(Path::to_path_buf);
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return home.map(|h| h.join(rest.trim_start_matches('/')));
    }
    if let Some(after) = raw.strip_prefix('$') {
        let (name, rest) = match after.strip_prefix('{') {
            Some(braced) => {
                let (name, rest) = braced.split_once('}')?;
                if !rest.is_empty() && !rest.starts_with('/') {
                    return None;
                }
                (name, rest)
            }
            None => after.split_once('/').map_or((after, ""), |(n, r)| (n, r)),
        };
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return None;
        }
        let rest = rest.trim_start_matches('/');
        let base = if name == "HOME" {
            home.map(Path::to_path_buf)
        } else {
            std::env::var_os(name)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        }?;
        if !base.is_absolute() {
            return None;
        }
        return Some(if rest.is_empty() {
            base
        } else {
            base.join(rest)
        });
    }
    let path = PathBuf::from(raw);
    path.is_absolute().then_some(path)
}

/// A variable can redirect a built-in cache. Require explicit selection for a parent of
/// protected files or a cache directory shared by unrelated toolchains.
fn broad_cache(path: &Path, home: Option<&Path>) -> bool {
    if let Some(home) = home {
        let base = home.canonicalize().unwrap_or_else(|_| home.to_owned());
        if [".cache", "Library/Caches", ".local/share", ".local/state"]
            .iter()
            .any(|rel| base.join(rel) == path)
        {
            return true;
        }
    }
    !crate::env::root_write_protected(path, home).is_empty()
}

fn custom_paths(
    entries: &[String],
    name: &str,
    home: Option<&Path>,
    problems: &mut Vec<String>,
) -> Vec<PathBuf> {
    entries.iter().filter_map(|raw| {
        if let Some(path) = expand(raw, home) && path.is_dir() {
            return Some(path);
        }
        problems.push(format!(
            "preset {name} skipped {raw:?}. Choose an existing absolute folder, ~ or a defined path variable."
        ));
        None
    }).collect()
}

/// The folders `layers` allow. Every entry must exist, be a folder and pass
/// [`crate::folder_grant_problem`] for writing, the same checks a folder granted in a chat passes. A
/// preset's folders that this machine does not have are skipped without comment.
#[must_use]
pub fn resolve(layers: &[(Origin, &SandboxSettings)], home: Option<&Path>) -> Resolved {
    let mut out = Resolved::default();
    let add = |out: &mut Resolved, origin, source: String, path: PathBuf, write: bool| {
        if !out.roots.iter().any(|r| r.path == path && r.write == write) {
            out.roots.push(Root {
                path,
                origin,
                write,
                source,
            });
        }
    };
    for (origin, settings) in layers {
        for (write, raw) in settings
            .write_roots
            .iter()
            .map(|r| (true, r))
            .chain(settings.read_roots.iter().map(|r| (false, r)))
        {
            let Some(path) = expand(raw, home) else {
                out.problems.push(format!(
                    "`{raw}`: write a full path, or start it with `~` or `$VAR` (a variable that is not set counts as missing)"
                ));
                continue;
            };
            let Ok(canonical) = std::fs::canonicalize(&path) else {
                out.problems
                    .push(format!("`{raw}`: {} does not exist", path.display()));
                continue;
            };
            if !canonical.is_dir() {
                out.problems.push(format!("`{raw}`: not a folder"));
                continue;
            }
            if let Some(why) = crate::env::folder_grant_problem_with_home(&canonical, write, home) {
                out.problems.push(format!("`{raw}`: {why}"));
                continue;
            }
            add(&mut out, *origin, raw.clone(), canonical, write);
        }
        for name in settings.custom_presets.keys() {
            if !valid_custom_name(name) {
                out.problems.push(format!("Ignoring invalid or reserved custom preset name {name:?}. Use a lowercase letter followed by lowercase letters, digits, underscores or hyphens (64 characters maximum)."));
            }
        }
        for name in settings.presets.iter().map(|s| s.trim()) {
            let builtin = preset(name);
            let paths = if let Some(found) = builtin {
                preset_paths(found, home, &mut out.problems).collect::<Vec<_>>()
            } else if valid_custom_name(name)
                && let Some(entries) = settings.custom_presets.get(name)
            {
                custom_paths(entries, name, home, &mut out.problems)
            } else {
                out.problems.push(format!(
                    "preset `{name}` does not exist (presets: {})",
                    PRESETS
                        .iter()
                        .map(|p| p.name)
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
                continue;
            };
            let mut available = false;
            for path in paths {
                let Ok(canonical) = std::fs::canonicalize(&path) else {
                    continue;
                };
                if !canonical.is_dir() {
                    continue;
                }
                if path.is_symlink()
                    || home.is_some_and(|base| {
                        path.strip_prefix(base).is_ok_and(|suffix| {
                            base.canonicalize()
                                .is_ok_and(|h| h.join(suffix) != canonical)
                        })
                    })
                {
                    out.problems.push(format!(
                        "preset {name} skipped symlink {}. Review and allow its target explicitly.",
                        path.display()
                    ));
                    continue;
                }
                if let Some(why) =
                    crate::env::folder_grant_problem_with_home(&canonical, true, home)
                {
                    out.problems.push(format!("preset `{name}`: {why}"));
                    continue;
                }
                if builtin.is_some() && broad_cache(&canonical, home) {
                    out.problems.push(format!(
                        "preset {name} skipped {} because it is too broad for a cache. Select a dedicated subdirectory.",
                        canonical.display()
                    ));
                    continue;
                }
                available = true;
                add(&mut out, *origin, format!("preset {name}"), canonical, true);
            }
            if !available {
                out.problems.push(format!("preset {name} has no usable cache folders. Check the configured paths or create the cache directory first."));
            }
        }
    }
    out
}

/// [`resolve`] with the current user's home directory.
#[must_use]
pub fn resolve_for_user(layers: &[(Origin, &SandboxSettings)]) -> Resolved {
    resolve(layers, home_dir().as_deref())
}

/// [`denial_hint`] with the current user's home directory.
#[must_use]
pub fn denial_hint_for_user(output: &str, workspace: &Path) -> Option<String> {
    denial_hint(output, workspace, home_dir().as_deref())
}

const DENIAL_PHRASES: &[&str] = &[
    "operation not permitted",
    "read-only file system",
    "permission denied",
];

/// Match a failed write to one existing built-in cache. Command output is untrusted.
/// It can identify a cache but cannot supply the directory offered for approval.
pub fn denied_cache(stderr: &str, workspace: &Path) -> Option<Root> {
    denied_cache_with_home(stderr, workspace, home_dir().as_deref())
}

fn denied_cache_with_home(stderr: &str, workspace: &Path, home: Option<&Path>) -> Option<Root> {
    let mut paths = Vec::new();
    let mut lines = stderr
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .peekable();
    while let Some(line) = lines.next() {
        let lower = line.to_ascii_lowercase();
        if !lower.split(|c: char| !c.is_ascii_alphabetic()).any(|word| {
            matches!(
                word,
                "write"
                    | "writing"
                    | "create"
                    | "creating"
                    | "mkdir"
                    | "rename"
                    | "touch"
                    | "unlink"
                    | "lock"
                    | "open"
            )
        }) {
            continue;
        }
        // Cargo often puts the OS error below "Caused by:".
        let denied = |s: &str| DENIAL_PHRASES.iter().any(|p| s.contains(p));
        if !(denied(&lower)
            || lower.contains("failed to")
                && lines
                    .next_if(|next| next.eq_ignore_ascii_case("caused by:"))
                    .is_some()
                && lines
                    .peek()
                    .is_some_and(|next| denied(&next.to_ascii_lowercase())))
        {
            continue;
        }
        let quoted = line.split(['`', '\'', '"']).skip(1).step_by(2);
        let words = line.split_whitespace();
        for token in quoted.chain(words) {
            let path = Path::new(token.trim_end_matches([':', ',', ';', '.']));
            if path.is_absolute()
                && !path.starts_with(workspace)
                && !path
                    .components()
                    .any(|c| c == std::path::Component::ParentDir)
            {
                paths.push(path);
            }
        }
    }
    if paths.is_empty() {
        return None;
    }
    let settings = SandboxSettings {
        presets: PRESETS.iter().map(|p| p.name.to_owned()).collect(),
        ..SandboxSettings::default()
    };
    let mut matches = resolve(&[(Origin::Project, &settings)], home)
        .roots
        .into_iter()
        .filter(|root| {
            !root.path.starts_with(workspace)
                && !workspace.starts_with(&root.path)
                && !root.path.to_string_lossy().chars().any(char::is_control)
                && paths.iter().any(|path| path.starts_with(&root.path))
        });
    let candidate = matches.next()?;
    matches.next().is_none().then_some(candidate)
}

/// Only interpolate plain absolute paths into a command copied from a diagnostic.
fn command_path(path: &Path) -> Option<&str> {
    path.to_str().filter(|value| {
        value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
    })
}

/// When `output` shows the sandbox refusing a write outside the workspace, the sentence that says
/// which setting fixes it, for the model to pass to the user. `None` when the output shows no such
/// refusal or names no path outside the workspace.
#[must_use]
pub fn denial_hint(output: &str, workspace: &Path, home: Option<&Path>) -> Option<String> {
    let lower = output.to_ascii_lowercase();
    if !DENIAL_PHRASES.iter().any(|p| lower.contains(p)) {
        return None;
    }
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let ws = canon(workspace);
    let mut ignored = Vec::new();
    let mut caches = Vec::new();
    for preset in PRESETS {
        caches.extend(preset_paths(preset, home, &mut ignored).map(|path| (preset, path)));
    }
    // Check quoted paths first, preserving spaces in paths like Library/Application Support.
    let quoted = output.split(['`', '\'', '"']).skip(1).step_by(2);
    let words = output.split(|c: char| {
        c.is_whitespace() || matches!(c, '`' | '\'' | '"' | '(' | ')' | '[' | ']')
    });
    let blocked = quoted
        .chain(words)
        .filter_map(|word| {
            let word = word.trim_end_matches([':', ',', ';', '.']);
            if word.starts_with("~/") || (word.starts_with('/') && word.len() > 1) {
                expand(word, home).or_else(|| Some(PathBuf::from(word)))
            } else {
                None
            }
        })
        .find(|path| {
            !path.starts_with(workspace)
                && !path.starts_with(&ws)
                && !path.starts_with("/dev")
                && (home.is_some_and(|h| path.starts_with(h) || path.starts_with(canon(h)))
                    || caches.iter().any(|(_, folder)| path.starts_with(folder)))
        })?;
    if crate::env::folder_grant_problem_with_home(&canon(&blocked), true, home).is_some() {
        return Some("This location is protected. Choose a separate build or cache folder.".into());
    }
    let named = caches
        .into_iter()
        .find(|(_, folder)| blocked.starts_with(folder) || blocked.starts_with(canon(folder)));
    let mut text = format!(
        "The sandbox blocked a write to `{}`, which is outside the workspace.\n",
        blocked.display()
    );
    if let Some((found, folder)) = named {
        if broad_cache(&folder, home) || folder.is_symlink() {
            return Some("Review the cache location with `epicradle sandbox list`. Choose a dedicated cache directory.".into());
        }
        if let Some(folder) = command_path(&folder) {
            let _ = writeln!(
                text,
                "For this cache in this project, run\n  epicradle sandbox allow {folder} --project"
            );
        }
        let _ = writeln!(
            text,
            "For the full {} preset, run\n  epicradle sandbox allow {} --project\nOmit --project to apply it to every project.",
            found.name, found.name
        );
    } else {
        let folder = blocked.parent()?;
        if Some(folder) == home
            || broad_cache(folder, home)
            || home.is_some_and(|h| h.join(".cargo") == folder)
            || crate::env::custom_cargo_home(home).as_deref() == Some(folder)
            || crate::env::folder_grant_problem_with_home(&canon(folder), true, home).is_some()
        {
            return Some("Review the blocked path with `epicradle sandbox list`. Choose a specific cache folder or configure a separate build directory.".into());
        }
        let Some(folder) = command_path(folder) else {
            return Some("Review the blocked folder with `epicradle sandbox list`. Ask for the specific cache directory using `request_folder_access`.".into());
        };
        let _ = writeln!(
            text,
            "For this folder in this project, run\n  epicradle sandbox allow {folder} --project\nOmit --project to apply it to every project."
        );
    }
    text.push_str("The user can also approve `request_folder_access` in chat. Check `epicradle sandbox list` if a setting already exists.");
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(roots: &[&str], presets: &[&str]) -> SandboxSettings {
        SandboxSettings {
            read_roots: Vec::new(),
            write_roots: roots.iter().map(|s| (*s).to_owned()).collect(),
            presets: presets.iter().map(|s| (*s).to_owned()).collect(),
            ..SandboxSettings::default()
        }
    }

    #[test]
    fn paths_expand_from_home_and_variables_and_relative_ones_do_not() {
        let home = Path::new("/Users/me");
        assert_eq!(expand("~", Some(home)), Some(home.to_path_buf()));
        assert_eq!(
            expand("~/.cache/x", Some(home)),
            Some(PathBuf::from("/Users/me/.cache/x"))
        );
        assert_eq!(
            expand("$HOME/a", Some(home)),
            Some(PathBuf::from("/Users/me/a"))
        );
        assert_eq!(
            expand("${HOME}/a", Some(home)),
            Some(PathBuf::from("/Users/me/a"))
        );
        assert_eq!(expand("/opt/x", Some(home)), Some(PathBuf::from("/opt/x")));
        for bad in [
            "",
            "rel/path",
            "../x",
            "$EPICRADLE_SURELY_NOT_SET_9F2/x",
            "~x",
        ] {
            assert_eq!(expand(bad, Some(home)), None, "{bad}");
        }
        assert_eq!(expand("~/x", None), None);
    }

    #[test]
    fn the_listed_folders_must_exist_and_pass_the_grant_checks() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        std::fs::create_dir(&cache).unwrap();
        let file = dir.path().join("a-file");
        std::fs::write(&file, "x").unwrap();
        let global = settings(
            &[
                cache.to_str().unwrap(),
                cache.to_str().unwrap(),
                file.to_str().unwrap(),
                dir.path().join("missing").to_str().unwrap(),
                "relative/dir",
                "/",
            ],
            &["nonsense"],
        );
        let resolved = resolve(&[(Origin::Global, &global)], None);
        assert_eq!(resolved.paths(), [std::fs::canonicalize(&cache).unwrap()]);
        assert_eq!(resolved.roots[0].origin, Origin::Global);
        let problems = resolved.problems.join("\n");
        for needle in [
            "not a folder",
            "does not exist",
            "write a full path",
            "too broad",
            "preset `nonsense`",
        ] {
            assert!(problems.contains(needle), "{needle}\n{problems}");
        }
    }

    #[test]
    fn recovery_only_offers_one_verified_external_cache() {
        let home = tempfile::tempdir().unwrap();
        let base = home.path().canonicalize().unwrap();
        let ws = base.join("project");
        let npm = base.join(".npm");
        let cargo = base.join(".cargo/registry");
        for dir in [&ws, &npm, &cargo] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let find = |text: &str| denied_cache_with_home(text, &ws, Some(&base));
        let error = format!("mkdir '{}/tmp': Permission denied", npm.display());
        assert_eq!(find(&error).unwrap().path, npm);
        let other = format!(
            "failed to write `{}/index`: Operation not permitted",
            cargo.display()
        );
        assert_eq!(find(&other).unwrap().source, "preset rust");
        let multiline = format!(
            "failed to open: `{}/index`\n\nCaused by:\n  Operation not permitted (os error 1)",
            cargo.display()
        );
        assert_eq!(find(&multiline).unwrap().path, cargo);
        assert!(find(&format!("{error}\n{other}")).is_none());
        assert!(find(&format!("reading {}: permission denied", npm.display())).is_none());
        assert!(
            find(&format!(
                "mkdir {}/../other: permission denied",
                npm.display()
            ))
            .is_none()
        );
        assert!(
            find(&format!(
                "mkdir {}/unknown: permission denied",
                base.display()
            ))
            .is_none()
        );
        assert!(find(&format!("mkdir {}\nPermission denied", npm.display())).is_none());
        assert!(denied_cache_with_home(&error, &base, Some(&base)).is_none());
    }

    #[test]
    fn a_preset_brings_only_the_folders_this_machine_has() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".npm")).unwrap();
        std::fs::create_dir_all(home.path().join(".cache/uv")).unwrap();
        let global = settings(&[], &["node"]);
        let resolved = resolve(&[(Origin::Global, &global)], Some(home.path()));
        let canonical = std::fs::canonicalize(home.path().join(".npm")).unwrap();
        assert_eq!(resolved.paths(), [canonical]);
        assert_eq!(resolved.roots[0].source, "preset node");
        assert!(resolved.problems.is_empty(), "{:?}", resolved.problems);
        // Two layers asking for the same folder give one root, from the first.
        let project = settings(&[home.path().join(".npm").to_str().unwrap()], &[]);
        let both = resolve(
            &[(Origin::Global, &global), (Origin::Project, &project)],
            Some(home.path()),
        );
        assert_eq!(both.roots.len(), 1);
        assert_eq!(both.roots[0].origin, Origin::Global);
    }

    #[test]
    fn every_preset_has_a_name_a_cost_and_folders_inside_the_home() {
        for p in PRESETS {
            assert!(!p.summary.is_empty() && !p.caution.is_empty() && !p.paths.is_empty());
            assert!(
                p.paths
                    .iter()
                    .all(|path| path.starts_with('~') || path.starts_with('$')),
                "{}",
                p.name
            );
        }
        assert!(preset("rust").is_some() && preset("nope").is_none());
    }

    #[test]
    fn every_default_cache_resolves_without_granting_configuration_or_other_toolchains() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let defaults = |p: &Preset| {
            p.paths
                .iter()
                .filter_map(|path| path.strip_prefix("~/").map(|rel| home.join(rel)))
                .collect::<Vec<_>>()
        };
        for folder in PRESETS.iter().flat_map(defaults) {
            std::fs::create_dir_all(folder).unwrap();
        }
        assert_eq!(PRESETS.len(), 21);
        for p in PRESETS {
            let expected = defaults(p);
            assert!(!expected.is_empty() && !p.config.is_empty() && !p.manifests.is_empty());
            let selected = settings(&[], &[p.name]);
            let result = resolve(&[(Origin::Project, &selected)], Some(&home));
            assert_eq!(result.paths(), expected, "{} {:?}", p.name, result.problems);
            for root in result.paths() {
                for config in PRESETS
                    .iter()
                    .flat_map(|p| p.config)
                    .filter_map(|path| path.strip_prefix("~/"))
                {
                    assert!(
                        !home.join(config).starts_with(&root),
                        "{} contains {config}",
                        root.display()
                    );
                }
                assert!(
                    crate::env::root_write_protected(&root, Some(&home)).is_empty(),
                    "{}",
                    root.display()
                );
            }
        }
    }

    #[test]
    fn custom_presets_cannot_shadow_builtins_or_cross_config_files() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        std::fs::create_dir_all(home.join("custom")).unwrap();
        std::fs::create_dir_all(home.join(".cargo/bin")).unwrap();
        let mut global = settings(&[], &[]);
        global.custom_presets.insert(
            "acme-2".into(),
            vec!["~/custom".into(), "~/.cargo/bin".into(), "missing".into()],
        );
        let mut project = settings(&[], &["acme-2", "rust"]);
        project
            .custom_presets
            .insert("rust".into(), vec!["~/custom".into()]);
        let result = resolve(
            &[(Origin::Global, &global), (Origin::Project, &project)],
            Some(&home),
        );
        assert_eq!(result.roots, Vec::<Root>::new());
        assert!(result.problems.join(" ").contains("reserved"));
        global.presets.push("acme-2".into());
        let result = resolve(&[(Origin::Global, &global)], Some(&home));
        assert_eq!(result.paths(), [home.join("custom")]);
        assert_eq!(result.roots[0].source, "preset acme-2");
        assert_eq!(result.problems.len(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn presets_skip_redirected_cache_ancestors() {
        let home = tempfile::tempdir().unwrap();
        let redirected = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(redirected.path().join("hosted")).unwrap();
        std::os::unix::fs::symlink(redirected.path(), home.path().join(".pub-cache")).unwrap();
        let project = settings(&[], &["dart"]);
        let result = resolve(&[(Origin::Project, &project)], Some(home.path()));
        assert_eq!(result.paths(), Vec::<PathBuf>::new());
        assert!(result.problems.join(" ").contains("symlink"));
    }

    #[test]
    fn a_blocked_write_names_the_setting_that_fixes_it() {
        let home = Path::new("/Users/me");
        let ws = Path::new("/Users/me/work/app");
        let cargo = "error: failed to create directory `/Users/me/.cargo/registry/cache/index`\n\nCaused by: Operation not permitted (os error 1)";
        let hint = denial_hint(cargo, ws, Some(home)).unwrap();
        assert!(hint.contains("epicradle sandbox allow rust"), "{hint}");
        assert!(
            hint.contains("epicradle sandbox allow /Users/me/.cargo/registry --project"),
            "{hint}"
        );
        for protected in ["config.toml", "bin/cargo", ".package-cache"] {
            let error = format!("Permission denied: /Users/me/.cargo/{protected}");
            let hint = denial_hint(&error, ws, Some(home)).unwrap();
            assert!(!hint.contains("sandbox allow"), "{hint}");
        }
        assert!(
            hint.contains("--project") && hint.contains("request_folder_access"),
            "{hint}"
        );

        let nuget =
            "Permission denied: '/Users/me/Library/Application Support/NuGet/http-cache/index'";
        let hint = denial_hint(nuget, ws, Some(home)).unwrap();
        assert!(
            hint.contains("epicradle sandbox allow dotnet --project"),
            "{hint}"
        );
        assert!(!hint.contains("allow /Users/me/Library"), "{hint}");

        let other = "touch: /Users/me/Documents/notes/a.txt: Operation not permitted";
        let hint = denial_hint(other, ws, Some(home)).unwrap();
        assert!(
            hint.contains("epicradle sandbox allow /Users/me/Documents/notes"),
            "{hint}"
        );

        // Not a refusal, or no path outside the workspace, or only scratch space: nothing to say.
        assert_eq!(denial_hint("all good", ws, Some(home)), None);
        assert_eq!(
            denial_hint("permission denied: /Users/me/work/app/x", ws, Some(home)),
            None
        );
        assert_eq!(
            denial_hint(
                "Operation not permitted /tmp/x /var/folders/a/b",
                ws,
                Some(home)
            ),
            None
        );
        assert_eq!(denial_hint("Operation not permitted", ws, Some(home)), None);
    }
}
