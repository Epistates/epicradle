//! The one way epiCradle starts child processes.
//!
//! macOS has no atomic close-on-exec for sockets, accepted connections or pipes: std and mio
//! create the descriptor first and set `FD_CLOEXEC` in a second step. A child spawned by another
//! thread in that gap inherits the descriptor. In the daemon that could hand a tool command a
//! live, authenticated client connection, or keep a pipe's write end open so a reader never sees
//! EOF.
//!
//! `unsafe_code` is forbidden in this workspace, so a `pre_exec` hook is not an option. Instead
//! [`command`] and [`std_command`] start the program through a tiny shell prologue that closes
//! every descriptor above 2 and then `exec`s the real program. The shell is the same process
//! afterwards, so process ids, signals and process groups behave as before. Descriptors a caller
//! passes on purpose (stdin, stdout and stderr) are untouched.
//!
//! Do not call `Command::new` elsewhere: clippy rejects it (see `clippy.toml`).

use std::ffi::OsStr;

/// Closes every descriptor above 2, then runs `"$@"`. Lists open descriptors through `/dev/fd`
/// (macOS, Linux and the BSDs) and falls back to a fixed range where it does not exist.
const PROLOGUE: &str = r#"
if [ -d /dev/fd ]; then
  for f in /dev/fd/*; do
    n=${f##*/}
    case $n in ''|*[!0-9]*|0|1|2) ;; *) eval "exec $n>&-" ;; esac
  done
else
  n=3
  while [ $n -lt 256 ]; do eval "exec $n>&-"; n=$((n + 1)); done
fi
exec "$@"
"#;

/// A shell that can close descriptors above 9, with the flags that keep the environment from
/// running code in it. Debian's `dash` cannot close descriptors above 9, so prefer bash.
///
/// Bash runs with `-p` so it neither sources `$BASH_ENV` nor imports exported functions: either
/// would run code before the descriptors are closed, and a function named `exec` would replace
/// the final step. A non-interactive POSIX `sh` reads no startup file.
fn shell() -> (&'static str, &'static [&'static str]) {
    if std::path::Path::new("/bin/bash").exists() {
        ("/bin/bash", &["-p"])
    } else {
        ("/bin/sh", &[])
    }
}

/// A [`std::process::Command`] for `program` that starts with no descriptors above 2 open.
///
/// Add arguments, environment, working directory and stdio as usual.
#[must_use]
#[allow(clippy::disallowed_methods)]
pub fn std_command(program: impl AsRef<OsStr>) -> std::process::Command {
    #[cfg(unix)]
    {
        let (shell, flags) = shell();
        let mut cmd = std::process::Command::new(shell);
        cmd.args(flags)
            .arg("-c")
            .arg(PROLOGUE)
            .arg("epicradle-exec")
            .arg(program);
        cmd
    }
    #[cfg(not(unix))]
    {
        std::process::Command::new(program)
    }
}

/// A [`tokio::process::Command`] for `program` that starts with no descriptors above 2 open.
#[must_use]
pub fn command(program: impl AsRef<OsStr>) -> tokio::process::Command {
    tokio::process::Command::from(std_command(program))
}
