//! Credential-stripping environment scrubber so raw secrets never enter child processes.

const EXPLICIT_SECRET_KEYS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "NPM_TOKEN",
    "CARGO_REGISTRY_TOKEN",
    "PYPI_API_TOKEN",
    "SLACK_BOT_TOKEN",
    "DATABASE_URL",
    "SSH_AUTH_SOCK",
    "PGPASSWORD",
    "MYSQL_PWD",
    "REDIS_URL",
    "MONGODB_URI",
    "DOCKER_AUTH_CONFIG",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "SECRET_KEY",
    "API_KEY",
    "TOKEN",
    "PASSWORD",
    "PRIVATE_KEY",
];

/// Returns `true` if an environment variable name is likely to carry credentials.
pub fn is_sensitive_env_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    EXPLICIT_SECRET_KEYS.contains(&upper.as_str())
        || upper.ends_with("_SECRET")
        || upper.ends_with("_TOKEN")
        || upper.ends_with("_API_KEY")
        || upper.ends_with("_PASSWORD")
        || upper.ends_with("_PRIVATE_KEY")
}

/// Filters `vars`, stripping all sensitive credential environment variables.
pub fn scrub_env<I>(vars: I) -> Vec<(String, String)>
where
    I: IntoIterator<Item = (String, String)>,
{
    vars.into_iter()
        .filter(|(k, _)| !is_sensitive_env_key(k))
        .collect()
}

/// Minimum inherited environment. Servers can add explicit grants separately.
pub fn child_env() -> Vec<(String, String)> {
    [
        "PATH",
        "HOME",
        "USER",
        "LOGNAME",
        "TMPDIR",
        "TEMP",
        "TMP",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "TERM",
        "TZ",
        "SystemRoot",
    ]
    .into_iter()
    .filter_map(|name| std::env::var(name).ok().map(|value| (name.into(), value)))
    .collect()
}

/// Home-relative directories a sandboxed command may not read.
pub(crate) const SENSITIVE_HOME_SUBPATHS: &[&str] = &[
    ".ssh",
    ".aws",
    ".azure",
    ".oci",
    ".okta",
    ".config/gcloud",
    ".config/gh",
    ".config/hub",
    ".config/glab-cli",
    ".config/op",
    ".config/sops",
    ".config/doctl",
    ".config/helm",
    ".config/rclone",
    ".config/heroku",
    ".config/stripe",
    ".config/netlify",
    ".config/configstore",
    ".firebase",
    ".gnupg",
    ".kube",
    ".terraform.d",
    ".password-store",
    ".local/share/keyrings",
    ".kaggle",
    ".julia/servers",
    "Library/Keychains",
];

/// Home-relative files a sandboxed command may not read.
pub(crate) const SENSITIVE_HOME_LITERALS: &[&str] = &[
    ".netrc",
    "_netrc",
    ".npmrc",
    ".yarnrc.yml",
    ".pypirc",
    ".docker/config.json",
    ".dockercfg",
    ".codex/auth.json",
    ".claude/.credentials.json",
    ".cargo/credentials",
    ".cargo/credentials.toml",
    ".git-credentials",
    ".config/git/credentials",
    ".vault-token",
    ".terraformrc",
    ".gem/credentials",
    ".config/gem/credentials",
    ".composer/auth.json",
    ".config/composer/auth.json",
    ".config/pypoetry/auth.toml",
    "Library/Application Support/pypoetry/auth.toml",
    ".config/dart/pub-credentials.json",
    ".pub-cache/credentials.json",
    ".android/adbkey",
    ".android/debug.keystore",
    ".lein/credentials.clj.gpg",
    ".hex/hex.config",
    ".Renviron",
    ".pgpass",
    ".my.cnf",
    ".boto",
    ".s3cfg",
    ".htpasswd",
    ".sentryclirc",
    ".bash_history",
    ".zsh_history",
    ".psql_history",
    ".mysql_history",
    ".python_history",
    ".node_repl_history",
];

/// Home-relative files and directories that run code later (shell startup, login items, git
/// config). When the workspace is the home directory itself these must stay read-only.
pub(crate) const HOME_STARTUP_PATHS: &[&str] = &[
    ".zshrc",
    ".zshenv",
    ".zprofile",
    ".zlogin",
    ".zlogout",
    ".bashrc",
    ".bash_profile",
    ".bash_login",
    ".bash_logout",
    ".profile",
    ".inputrc",
    ".gitconfig",
    ".config/git",
    ".config/fish",
    ".ssh",
    ".gnupg",
    "Library/LaunchAgents",
];

/// Home-relative files and folders a toolchain runs or reads configuration from outside any
/// sandbox: its binaries, and the settings that choose its compiler wrapper, linker or registry.
/// A sandboxed command that could rewrite them would run code later with the user's full access,
/// so they stay read-only even inside a folder the user allowed for writing (`~/.cargo`).
pub(crate) const TOOLCHAIN_CONTROL_PATHS: &[&str] = &[
    ".cargo/bin",
    ".cargo/config",
    ".cargo/config.toml",
    ".cargo/env",
    ".rustup/toolchains",
    ".rustup/settings.toml",
    ".local/bin",
    ".bun/bin",
    ".deno/bin",
    "go/bin",
    ".gradle/init.d",
    ".gradle/gradle.properties",
    ".m2/settings.xml",
    ".m2/settings-security.xml",
    ".yarnrc",
    ".config/pip",
    "Library/Application Support/pip",
    ".pip",
    ".config/uv",
    ".config/pypoetry",
    "Library/Application Support/pypoetry",
    ".config/pnpm",
    ".local/share/pnpm/bin",
    "Library/pnpm/bin",
    ".bunfig.toml",
    ".config/go",
    "Library/Application Support/go",
    ".swiftpm/configuration",
    "Library/org.swift.swiftpm/configuration",
    ".dotnet/tools",
    ".nuget/NuGet",
    ".config/NuGet",
    ".config/ccache",
    "Library/Preferences/ccache",
    ".conan2/profiles",
    ".conan2/global.conf",
    ".gemrc",
    ".bundle/config",
    ".config/composer/config.json",
    ".composer/config.json",
    ".pub-cache/bin",
    ".pub-cache/global_packages",
    ".config/dart",
    ".flutter_settings",
    ".android/avd",
    ".android/adb_usb.ini",
    ".mix/config.exs",
    ".config/rebar3",
    ".cabal/config",
    ".cabal/bin",
    ".config/cabal",
    ".stack/config.yaml",
    ".Rprofile",
    ".julia/config",
    ".julia/environments",
    ".sbt/1.0",
    ".sbt/repositories",
    ".ivy2/ivysettings.xml",
    ".clojure/deps.edn",
    ".lein/profiles.clj",
    ".config/luarocks",
    ".luarocks/config.lua",
];

/// The current user's home directory. Falls back to the passwd database when `HOME` is unset or
/// empty, so credential denies are never silently dropped.
pub(crate) fn home_dir() -> Option<std::path::PathBuf> {
    std::env::home_dir().filter(|p| !p.as_os_str().is_empty())
}

/// A relocated Cargo home is relevant only to profiles for the running user.
pub(crate) fn custom_cargo_home(home: Option<&std::path::Path>) -> Option<std::path::PathBuf> {
    let home = home?;
    if Some(home) != home_dir().as_deref() {
        return None;
    }
    let path = std::path::PathBuf::from(std::env::var_os("CARGO_HOME")?);
    if !path.is_absolute() {
        return None;
    }
    let path = path.canonicalize().unwrap_or(path);
    (path != home.join(".cargo")).then_some(path)
}

pub(crate) const CARGO_CREDENTIALS: &[&str] = &["credentials", "credentials.toml"];
const CARGO_CONTROLS: &[&str] = &["bin", "config", "config.toml", "env"];

pub(crate) fn cargo_credentials(
    home: Option<&std::path::Path>,
) -> impl Iterator<Item = std::path::PathBuf> {
    custom_cargo_home(home)
        .into_iter()
        .flat_map(|dir| CARGO_CREDENTIALS.iter().map(move |rel| dir.join(rel)))
}

/// Paths that stay read-only inside `root` when a command may write there: the home-relative
/// startup, credential and toolchain-control paths that lie under `root`, and (when `root` is
/// the home directory or holds it) all of them. Allowing `~/.cargo` for writing is therefore
/// safe to offer: its binaries, its config and its credentials are still pinned.
pub(crate) fn root_write_protected(
    root: &std::path::Path,
    home: Option<&std::path::Path>,
) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    if let Some(cargo) = custom_cargo_home(home) {
        for rel in CARGO_CREDENTIALS.iter().chain(CARGO_CONTROLS) {
            let path = cargo.join(rel);
            if path.starts_with(root) {
                out.push(path);
            }
        }
    }
    let Some(home) = home else {
        return out;
    };
    let canon = |p: &std::path::Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let root_c = canon(root);
    let home_c = canon(home);
    for rel in HOME_STARTUP_PATHS
        .iter()
        .chain(SENSITIVE_HOME_SUBPATHS)
        .chain(SENSITIVE_HOME_LITERALS)
        .chain(TOOLCHAIN_CONTROL_PATHS)
    {
        for base in [home, home_c.as_path()] {
            let path = base.join(rel);
            if (path.starts_with(root) || path.starts_with(&root_c)) && !out.contains(&path) {
                out.push(path);
            }
        }
    }
    out
}

/// Top-level system locations no command may be allowed to write to.
const SYSTEM_WRITE_BLOCKED: &[&str] = &[
    "/System",
    "/usr",
    "/bin",
    "/sbin",
    "/lib",
    "/lib64",
    "/etc",
    "/dev",
    "/proc",
    "/sys",
    "/boot",
    "/Library",
    "/Applications",
    "/private/etc",
    "/private/var/db",
    "/var/db",
];

/// Why `path` may not be granted to a command, or `None` when it may. `path` should be the
/// canonical path of an existing folder.
///
/// Nothing may be granted at the top of the disk, inside the user's credential folders or over a
/// folder that holds the home directory. Writing is also refused for the home directory itself
/// and for system locations. A folder that merely *contains* credentials, shell startup files or
/// toolchain binaries (`~/.cargo`, `~/Library`) may be allowed: the sandbox keeps those paths
/// read-only inside it.
#[must_use]
pub fn folder_grant_problem(path: &std::path::Path, write: bool) -> Option<String> {
    folder_grant_problem_with_home(path, write, home_dir().as_deref())
}

pub(crate) fn folder_grant_problem_with_home(
    path: &std::path::Path,
    write: bool,
    home: Option<&std::path::Path>,
) -> Option<String> {
    let depth = path
        .components()
        .filter(|c| matches!(c, std::path::Component::Normal(_)))
        .count();
    if depth < 2 {
        return Some(format!(
            "`{}` is too broad to allow. Pick the specific folder you need.",
            path.display()
        ));
    }
    if let Some(home) = home {
        let home_c = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
        for h in [home, home_c.as_path()] {
            if h.starts_with(path) && h != path {
                return Some(format!(
                    "`{}` holds your home folder, which is too broad to allow. Pick a folder inside it.",
                    path.display()
                ));
            }
            if write && h == path {
                return Some(
                    "Your whole home folder is too broad to allow for writing. Pick a folder inside it."
                        .into(),
                );
            }
            let (startup, toolchain): (&[&str], &[&str]) = if write {
                (HOME_STARTUP_PATHS, TOOLCHAIN_CONTROL_PATHS)
            } else {
                (&[], &[])
            };
            for rel in SENSITIVE_HOME_SUBPATHS
                .iter()
                .chain(SENSITIVE_HOME_LITERALS)
                .chain(startup)
                .chain(toolchain)
            {
                let secret = h.join(rel);
                if path.starts_with(&secret) {
                    return Some(format!(
                        "`{}` holds credentials or shell startup files, so it cannot be allowed.",
                        secret.display()
                    ));
                }
            }
        }
    }
    if let Some(cargo) = custom_cargo_home(home)
        && (CARGO_CREDENTIALS
            .iter()
            .any(|rel| path.starts_with(cargo.join(rel)))
            || (write
                && CARGO_CONTROLS
                    .iter()
                    .any(|rel| path.starts_with(cargo.join(rel)))))
    {
        return Some("Cargo credentials, programs and settings cannot be granted here.".into());
    }
    if write
        && SYSTEM_WRITE_BLOCKED
            .iter()
            .any(|root| path.starts_with(std::path::Path::new(root)))
    {
        return Some(format!(
            "`{}` is a system location and cannot be allowed for writing.",
            path.display()
        ));
    }
    None
}

/// Workspace-relative paths a sandboxed command may never write, even in workspace-write mode.
/// A planted git hook or `core.hooksPath` runs later outside the sandbox, and the epiCradle and MCP
/// config files decide what the next trusted session runs.
pub(crate) const PROTECTED_WORKSPACE_PATHS: &[&str] = &[
    ".git/hooks",
    ".git/config",
    ".epicradle/policy.cedar",
    ".epicradle/hooks.json",
    ".epicradle/mcp.json",
    ".epicradle/config.json",
    ".mcp.json",
    ".codex/hooks.json",
];
