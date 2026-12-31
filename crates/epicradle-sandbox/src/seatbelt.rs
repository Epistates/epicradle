//! macOS Seatbelt SBPL profile generator.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::runner::SandboxMode;

use crate::env::{
    PROTECTED_WORKSPACE_PATHS, SENSITIVE_HOME_LITERALS, SENSITIVE_HOME_SUBPATHS,
    root_write_protected,
};

/// Generates a macOS Seatbelt `(version 1)` profile scoped to `workspace`, `mode`, and `allow_network`,
/// denying reads under sensitive credential directories in `$HOME`.
#[must_use]
pub fn generate_seatbelt_profile(
    workspace: &Path,
    mode: SandboxMode,
    allow_network: bool,
) -> String {
    let home = crate::env::home_dir();
    generate_seatbelt_profile_with_home(workspace, home.as_deref(), mode, allow_network)
}

/// Generates a macOS Seatbelt `(version 1)` profile using an explicit optional `home` directory
/// for sensitive credential read denials.
#[must_use]
pub fn generate_seatbelt_profile_with_home(
    workspace: &Path,
    home: Option<&Path>,
    mode: SandboxMode,
    allow_network: bool,
) -> String {
    generate_seatbelt_profile_with_roots(workspace, home, mode, allow_network, &[])
}

/// Like [`generate_seatbelt_profile_with_home`], with more folders a command may write to.
/// Each is protected the way the workspace is: git hooks, epiCradle config and, when it is the
/// home directory or holds it, shell startup files and credential folders stay read-only.
/// Roots apply in every mode; in [`SandboxMode::ReadOnly`] they are the only writable places.
#[must_use]
pub fn generate_seatbelt_profile_with_roots(
    workspace: &Path,
    home: Option<&Path>,
    mode: SandboxMode,
    allow_network: bool,
    extra_write_roots: &[PathBuf],
) -> String {
    let ws = escape_sbpl_path(workspace);
    let mut sbpl = String::from(
        "(version 1)\n\
         (deny default)\n\
         (allow process-exec)\n\
         (allow process-fork)\n\
         (allow sysctl-read)\n\
         (allow mach-lookup)\n\
         (allow file-read*)\n\
         (allow file-write* (literal \"/dev/null\"))\n",
    );

    if let Some(home_dir) = home {
        for rel in SENSITIVE_HOME_SUBPATHS {
            let candidate = home_dir.join(rel);
            if !workspace.starts_with(&candidate) {
                let escaped = escape_sbpl_path(&candidate);
                let _ = writeln!(sbpl, "(deny file-read* (subpath \"{escaped}\"))");
            }
        }
        for candidate in SENSITIVE_HOME_LITERALS
            .iter()
            .map(|rel| home_dir.join(rel))
            .chain(crate::env::cargo_credentials(home))
        {
            if !workspace.starts_with(&candidate) {
                let escaped = escape_sbpl_path(&candidate);
                let _ = writeln!(sbpl, "(deny file-read* (literal \"{escaped}\"))");
            }
        }
    }

    // Extra roots stay writable in every mode: in read-only mode they are the only writable
    // places (a runner's own state folder).
    for root in extra_write_roots {
        let escaped = escape_sbpl_path(root);
        let _ = writeln!(sbpl, "(allow file-write* (subpath \"{escaped}\"))");
    }
    if matches!(
        mode,
        SandboxMode::WorkspaceWrite | SandboxMode::DangerFullAccess
    ) {
        let _ = writeln!(sbpl, "(allow file-write* (subpath \"{ws}\"))");
        sbpl.push_str("(allow file-write* (subpath \"/tmp\"))\n");
        sbpl.push_str("(allow file-write* (subpath \"/private/tmp\"))\n");
        // Limit the per-user temp exception to the actual Darwin scratch directory.
        // An arbitrary TMPDIR value must not create an implicit write grant.
        #[cfg(target_os = "macos")]
        if let Some(temp) = darwin_scratch() {
            let escaped = escape_sbpl_path(temp);
            let _ = writeln!(sbpl, "(allow file-write* (subpath \"{escaped}\"))");
        }
    }
    if mode == SandboxMode::WorkspaceWrite {
        // Seatbelt matches resolved paths, so deny both the given and the canonical form
        // (on macOS `/tmp` resolves to `/private/tmp`).
        let mut roots = vec![workspace.to_path_buf()];
        if let Ok(canonical) = workspace.canonicalize()
            && canonical != workspace
        {
            roots.push(canonical);
        }
        for root in &roots {
            for rel in PROTECTED_WORKSPACE_PATHS {
                let escaped = escape_sbpl_path(&root.join(rel));
                let _ = writeln!(sbpl, "(deny file-write* (subpath \"{escaped}\"))");
            }
        }
        // A workspace that is the home directory must not let commands rewrite shell startup
        // files, git config or credential stores that later run outside the sandbox.
        for path in root_write_protected(workspace, home) {
            let escaped = escape_sbpl_path(&path);
            let _ = writeln!(sbpl, "(deny file-write* (subpath \"{escaped}\"))");
        }
    }

    // The same protections for each extra folder (a granted folder, or a runner's state folder).
    for extra in extra_write_roots {
        for rel in PROTECTED_WORKSPACE_PATHS {
            let escaped = escape_sbpl_path(&extra.join(rel));
            let _ = writeln!(sbpl, "(deny file-write* (subpath \"{escaped}\"))");
        }
        for path in root_write_protected(extra, home) {
            let escaped = escape_sbpl_path(&path);
            let _ = writeln!(sbpl, "(deny file-write* (subpath \"{escaped}\"))");
        }
    }

    if allow_network {
        sbpl.push_str("(allow network*)\n");
    } else {
        sbpl.push_str("(deny network*)\n");
    }

    sbpl
}

fn escape_sbpl_path(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
}

// macOS mktemp can use Darwin's per-user directory even with TMPDIR=/private/tmp.
// Ask the OS once, independently of the invoking shell's environment.
#[cfg(target_os = "macos")]
fn darwin_scratch() -> Option<&'static Path> {
    static TEMP: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    TEMP.get_or_init(|| {
        let output = epicradle_types::process::std_command("/usr/bin/getconf")
            .env_clear()
            .arg("DARWIN_USER_TEMP_DIR")
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let path = Path::new(std::str::from_utf8(&output.stdout).ok()?.trim())
            .canonicalize()
            .ok()?;
        is_darwin_scratch(&path).then_some(path)
    })
    .as_deref()
}

#[cfg(any(target_os = "macos", test))]
fn is_darwin_scratch(path: &Path) -> bool {
    path.strip_prefix("/private/var/folders")
        .is_ok_and(|rel| rel.components().count() == 3 && rel.ends_with("T"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_specific_darwin_temporary_folder_qualifies() {
        assert!(is_darwin_scratch(Path::new(
            "/private/var/folders/ab/1234/T"
        )));
        for path in [
            "/private/var/folders",
            "/private/var/folders/ab/1234",
            "/private/var/folders/ab/1234/C",
            "/Users/example/T",
        ] {
            assert!(!is_darwin_scratch(Path::new(path)));
        }
    }
}
