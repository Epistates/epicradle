//! Static command tables used by the shell analyzer.

/// Commands longer than this are never parsed; they always need approval.
pub(crate) const MAX_COMMAND_BYTES: usize = 64 * 1024;

/// Bracket nesting deeper than this is never parsed; it always needs approval.
pub(crate) const MAX_NESTING_DEPTH: usize = 48;

/// Binaries that move data over a network or talk to a remote service.
pub(crate) const NETWORK_TOOLS: &[&str] = &[
    "curl",
    "wget",
    "aria2c",
    "http",
    "https",
    "xh",
    "lftp",
    "nc",
    "ncat",
    "netcat",
    "nmap",
    "socat",
    "telnet",
    "ftp",
    "tftp",
    "ssh",
    "scp",
    "sftp",
    "ssh-copy-id",
    "sshpass",
    "mosh",
    "rsync",
    "dig",
    "nslookup",
    "host",
    "whois",
    "ping",
    "ping6",
    "traceroute",
    "mtr",
    "gh",
    "glab",
    "aws",
    "gcloud",
    "gsutil",
    "az",
    "kubectl",
    "oc",
    "doctl",
    "flyctl",
    "fly",
    "heroku",
    "vercel",
    "netlify",
    "wrangler",
    "firebase",
    "stripe",
    "npx",
    "bunx",
    "pnpx",
    "uvx",
    "pipx",
    "apt",
    "apt-get",
    "dnf",
    "yum",
    "pacman",
    "apk",
    "zypper",
];

/// `(binary, subcommands)` pairs that reach the network even though the binary alone does not.
pub(crate) const NETWORK_SUBCOMMANDS: &[(&str, &[&str])] = &[
    (
        "git",
        &[
            "push",
            "fetch",
            "clone",
            "pull",
            "ls-remote",
            "submodule",
            "send-email",
        ],
    ),
    (
        "npm",
        &[
            "install",
            "i",
            "add",
            "ci",
            "update",
            "upgrade",
            "publish",
            "view",
            "info",
            "search",
            "login",
            "logout",
            "audit",
            "outdated",
            "exec",
            "create",
            "init",
            "unpublish",
        ],
    ),
    (
        "pnpm",
        &[
            "install", "i", "add", "update", "upgrade", "publish", "view", "info", "search",
            "login", "audit", "outdated", "dlx", "exec", "create",
        ],
    ),
    (
        "yarn",
        &[
            "install", "add", "up", "upgrade", "publish", "npm", "info", "dlx", "create",
        ],
    ),
    (
        "bun",
        &[
            "install", "i", "add", "update", "upgrade", "publish", "x", "create", "pm",
        ],
    ),
    ("pip", &["install", "download", "search", "index"]),
    ("pip3", &["install", "download", "search", "index"]),
    (
        "uv",
        &[
            "add", "sync", "lock", "pip", "tool", "install", "run", "publish",
        ],
    ),
    (
        "cargo",
        &[
            "publish",
            "install",
            "fetch",
            "update",
            "search",
            "login",
            "yank",
            "owner",
            "add",
            "vendor",
            "generate-lockfile",
        ],
    ),
    ("go", &["get", "install", "mod"]),
    ("docker", &["pull", "push", "login", "search", "build"]),
    ("podman", &["pull", "push", "login", "search", "build"]),
    (
        "brew",
        &["install", "update", "upgrade", "fetch", "tap", "reinstall"],
    ),
    ("gem", &["install", "update", "push", "fetch"]),
    ("bundle", &["install", "update", "add"]),
    (
        "rustup",
        &[
            "update",
            "install",
            "toolchain",
            "component",
            "target",
            "self",
        ],
    ),
    (
        "terraform",
        &["init", "apply", "plan", "destroy", "refresh"],
    ),
    ("tofu", &["init", "apply", "plan", "destroy", "refresh"]),
    (
        "helm",
        &["install", "upgrade", "repo", "pull", "push", "uninstall"],
    ),
];

/// Binaries that remove data, change ownership or permissions, or escalate privileges.
pub(crate) const DESTRUCTIVE_TOOLS: &[&str] = &[
    "rm",
    "rmdir",
    "unlink",
    "shred",
    "srm",
    "truncate",
    "sudo",
    "su",
    "doas",
    "pkexec",
    "chmod",
    "chown",
    "chgrp",
    "chflags",
    "setfacl",
    "xattr",
    "mkfs",
    "newfs",
    "fdisk",
    "diskutil",
    "dd",
    "mount",
    "umount",
    "kill",
    "pkill",
    "killall",
    "launchctl",
    "systemctl",
    "crontab",
    "tmutil",
    "shutdown",
    "reboot",
    "halt",
    "poweroff",
];

/// `(binary, subcommands)` pairs that destroy data or history.
pub(crate) const DESTRUCTIVE_SUBCOMMANDS: &[(&str, &[&str])] = &[
    (
        "git",
        &[
            "reset",
            "clean",
            "restore",
            "filter-branch",
            "filter-repo",
            "prune",
            "gc",
            "reflog",
            "rm",
            "update-ref",
        ],
    ),
    (
        "docker",
        &["rm", "rmi", "system", "volume", "network", "kill", "stop"],
    ),
    ("podman", &["rm", "rmi", "system", "volume", "kill", "stop"]),
    ("kubectl", &["delete", "drain", "replace"]),
    ("oc", &["delete", "drain", "replace"]),
    ("terraform", &["destroy"]),
    ("tofu", &["destroy"]),
    ("helm", &["uninstall", "delete"]),
    ("npm", &["unpublish", "deprecate"]),
    ("cargo", &["yank", "clean"]),
];

/// CLIs where any `delete`-like word anywhere in the arguments is destructive.
pub(crate) const DELETE_WORD_CLIS: &[&str] = &[
    "aws", "gcloud", "gsutil", "az", "gh", "glab", "doctl", "flyctl", "fly", "heroku", "vercel",
    "netlify", "wrangler", "firebase",
];

pub(crate) const EVAL_TOOLS: &[&str] = &[
    "eval", "exec", "source", ".", "trap", "alias", "fc", "enable",
];

/// Wrappers that run another command we cannot see through; they always need approval.
pub(crate) const OPAQUE_WRAPPER_TOOLS: &[&str] = &[
    "busybox",
    "chroot",
    "unshare",
    "nsenter",
    "script",
    "watch",
    "strace",
    "ltrace",
    "parallel",
    "flock",
    "ionice",
    "taskset",
    "numactl",
    "sandbox-exec",
    "osascript",
    "at",
    "batch",
    "expect",
    "gdb",
    "lldb",
    "proxychains",
    "torsocks",
    "runuser",
];

pub(crate) const TRANSPARENT_PREFIXES: &[&str] = &[
    "env",
    "command",
    "builtin",
    "nohup",
    "nice",
    "time",
    "timeout",
    "stdbuf",
    "setsid",
    "arch",
    "caffeinate",
];

pub(crate) const SHELL_KEYWORDS: &[&str] =
    &["if", "then", "elif", "else", "do", "while", "until", "!"];

pub(crate) const INTERPRETER_TOOLS: &[&str] = &[
    "sh", "bash", "zsh", "dash", "ksh", "fish", "csh", "tcsh", "python", "python2", "python3",
    "node", "nodejs", "deno", "perl", "ruby", "php", "lua", "pwsh",
];

pub(crate) const POSIX_SHELL_TOOLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh"];

/// Strips a trailing version suffix so `python3.12` and `ruby3.2` classify as their interpreter.
pub(crate) fn canonical_binary(bin_lower: &str) -> &str {
    if INTERPRETER_TOOLS.contains(&bin_lower) {
        return bin_lower;
    }
    let stripped = bin_lower.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.' || c == '-');
    if !stripped.is_empty()
        && stripped.len() < bin_lower.len()
        && INTERPRETER_TOOLS.contains(&stripped)
    {
        return stripped;
    }
    bin_lower
}

/// Environment variables that make an otherwise ordinary command load or run other code.
pub(crate) fn is_code_exec_env(name: &str) -> bool {
    const EXACT: &[&str] = &[
        "BASH_ENV",
        "ENV",
        "PYTHONSTARTUP",
        "PYTHONPATH",
        "PYTHONHOME",
        "NODE_OPTIONS",
        "NODE_PATH",
        "PERL5OPT",
        "PERL5LIB",
        "PERLLIB",
        "RUBYOPT",
        "RUBYLIB",
        "GIT_SSH",
        "GIT_SSH_COMMAND",
        "GIT_EXTERNAL_DIFF",
        "GIT_ASKPASS",
        "SSH_ASKPASS",
        "GIT_PAGER",
        "GIT_EDITOR",
        "GIT_SEQUENCE_EDITOR",
        "GIT_PROXY_COMMAND",
        "GIT_EXEC_PATH",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_GLOBAL",
        "GIT_CONFIG_SYSTEM",
        "PAGER",
        "EDITOR",
        "VISUAL",
        "MANPAGER",
        "LESSOPEN",
        "PROMPT_COMMAND",
        "PS4",
        "SHELLOPTS",
        "BASHOPTS",
        "BASH_XTRACEFD",
        "IFS",
        "PATH",
        "SHELL",
        "JAVA_TOOL_OPTIONS",
        "_JAVA_OPTIONS",
        "JDK_JAVA_OPTIONS",
        "RUSTC",
        "RUSTC_WRAPPER",
        "RUSTC_WORKSPACE_WRAPPER",
        "RUSTFLAGS",
        "CC",
        "CXX",
        "LD",
        "MAKEFLAGS",
        "GCONV_PATH",
        "LOCPATH",
        "NLSPATH",
        "HOSTALIASES",
        "OPENSSL_CONF",
        "NPM_CONFIG_SCRIPT_SHELL",
    ];
    let upper = name.to_ascii_uppercase();
    EXACT.contains(&upper.as_str())
        || upper.starts_with("LD_")
        || upper.starts_with("DYLD_")
        || upper.starts_with("BASH_FUNC_")
        || (upper.starts_with("CARGO_")
            && ["LINKER", "RUNNER", "WRAPPER", "RUSTC"]
                .iter()
                .any(|k| upper.contains(k)))
}

/// Environment variables that only tune how a program behaves (where it keeps temporary files,
/// whether it prints colour, how much it logs). Setting one cannot make a command load or run
/// other code, so a command that sets only these is judged by the command itself.
///
/// This is an allowlist on top of [`is_code_exec_env`]: a name must be listed here and must not
/// be a code-execution variable. Anything unlisted keeps the command from being approved by
/// prefix, and the prompt asks as before.
pub(crate) fn is_benign_env(name: &str) -> bool {
    const EXACT: &[&str] = &[
        "TMPDIR",
        "TMP",
        "TEMP",
        "TZ",
        "TERM",
        "COLORTERM",
        "LANG",
        "LANGUAGE",
        "LC_ALL",
        "LC_CTYPE",
        "LC_MESSAGES",
        "NO_COLOR",
        "CLICOLOR",
        "CLICOLOR_FORCE",
        "FORCE_COLOR",
        "CI",
        "DEBIAN_FRONTEND",
        "CARGO_INCREMENTAL",
        "CARGO_TERM_COLOR",
        "CARGO_TERM_VERBOSE",
        "CARGO_TERM_PROGRESS_WHEN",
        "CARGO_BUILD_JOBS",
        "CARGO_TARGET_DIR",
        "RUST_BACKTRACE",
        "RUST_LIB_BACKTRACE",
        "RUST_LOG",
        "RUST_TEST_THREADS",
        "RUST_MIN_STACK",
        "PYTHONDONTWRITEBYTECODE",
        "PYTHONUNBUFFERED",
        "PYTHONHASHSEED",
        "NODE_ENV",
        "GOMAXPROCS",
    ];
    // Names are case-sensitive: `tmpdir` is another variable, and stays unlisted.
    !is_code_exec_env(name) && EXACT.contains(&name)
}
