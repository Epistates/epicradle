//! Reading secrets from the environment or a file instead of the command line.
//!
//! A value on the command line is visible to every other process on the machine (`ps`).
//! Each secret flag therefore also takes an environment variable and a `--<flag>-file`
//! form. The command-line form keeps working and prints a warning.

use std::path::Path;

use color_eyre::eyre::WrapErr;

use crate::exit::{self, ExitFailure};

/// True if the process arguments contain `--flag` or `--flag=value`.
fn argv_has_flag(args: &[String], flag: &str) -> bool {
    let with_eq = format!("{flag}=");
    args.iter()
        .take_while(|a| a.as_str() != "--")
        .any(|a| a == flag || a.starts_with(&with_eq))
}

/// Resolves one secret.
///
/// `value` comes from clap (command line or environment). `file` is the `--<flag>-file`
/// path. A file and a command-line value together are a usage error. The file wins over
/// the environment.
pub fn resolve(
    flag: &str,
    value: Option<&str>,
    file: Option<&Path>,
) -> color_eyre::Result<Option<String>> {
    resolve_with_args(flag, value, file, &std::env::args().collect::<Vec<_>>())
}

fn resolve_with_args(
    flag: &str,
    value: Option<&str>,
    file: Option<&Path>,
    args: &[String],
) -> color_eyre::Result<Option<String>> {
    let on_argv = argv_has_flag(args, flag);
    if let Some(path) = file {
        if on_argv {
            return Err(ExitFailure::report(
                exit::USAGE,
                format!("{flag} and {flag}-file cannot be used together"),
            ));
        }
        return read_secret_file(flag, path).map(Some);
    }
    if on_argv && value.is_some() {
        eprintln!(
            "epicradle: warning: {flag} on the command line is visible to other processes on this \
             machine. Use {flag}-file or the environment instead."
        );
    }
    Ok(value.map(ToOwned::to_owned))
}

/// Like [`resolve`], but the secret must be present.
pub fn resolve_required(
    flag: &str,
    env_name: &str,
    value: Option<&str>,
    file: Option<&Path>,
) -> color_eyre::Result<String> {
    resolve(flag, value, file)?.ok_or_else(|| {
        ExitFailure::report(
            exit::USAGE,
            format!("{flag} is required (or pass {flag}-file, or set {env_name})"),
        )
    })
}

fn read_secret_file(flag: &str, path: &Path) -> color_eyre::Result<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if let Ok(meta) = std::fs::metadata(path)
            && meta.permissions().mode() & 0o077 != 0
        {
            eprintln!(
                "epicradle: warning: {} is readable by other users; restrict it with chmod 600.",
                path.display()
            );
        }
    }
    let raw = std::fs::read_to_string(path)
        .wrap_err_with(|| format!("read {flag}-file {}", path.display()))?;
    let secret = raw.trim_end_matches(['\n', '\r']);
    if secret.is_empty() {
        return Err(ExitFailure::report(
            exit::GENERAL,
            format!("{flag}-file {} is empty", path.display()),
        ));
    }
    Ok(secret.to_owned())
}

/// Keep the key out of argv, the process environment and persistent settings.
pub(super) fn prompt_api_key(var: &str, base: Option<&str>) -> color_eyre::Result<String> {
    use std::io::IsTerminal;
    let missing = || {
        color_eyre::eyre::eyre!(
            "Set {var} through your secret manager or save the key in Settings. A hidden prompt requires a terminal."
        )
    };
    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        return Err(missing());
    }
    let destination = match base {
        Some(base) => {
            let url = reqwest::Url::parse(base).map_err(|_| missing())?;
            format!(" for {}", url.origin().ascii_serialization())
        }
        None => String::new(),
    };
    read_api_key(
        &format!("Enter {var}{destination} (hidden, this run only): "),
        var,
    )
}

pub(super) fn prompt_openai_login() -> color_eyre::Result<String> {
    use std::io::IsTerminal;
    color_eyre::eyre::ensure!(
        std::io::stdin().is_terminal() && std::io::stderr().is_terminal(),
        "OpenAI login requires a terminal for hidden input"
    );
    read_api_key(
        "Enter OpenAI API key (hidden, replaces the OS keyring entry): ",
        "OPENAI_API_KEY",
    )
}

fn read_api_key(prompt: &str, var: &str) -> color_eyre::Result<String> {
    let value = read_hidden(prompt).wrap_err("Could not read hidden input")?;
    let key = value.trim();
    color_eyre::eyre::ensure!(
        !key.is_empty() && key.bytes().all(|b| b.is_ascii_graphic()),
        "Missing or invalid {var}"
    );
    Ok(key.to_owned())
}

// Disable echo before inviting input. Read directly from the checked descriptor
// so a failed /dev/tty open cannot leave a visible prompt in an echoing shell.
fn read_hidden(prompt: &str) -> std::io::Result<String> {
    use rustix::termios::{OptionalActions, Termios, tcgetattr, tcsetattr};
    use std::io::{Error, ErrorKind, Write};

    struct Restore(Termios);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = tcsetattr(std::io::stdin(), OptionalActions::Flush, &self.0);
            let _ = writeln!(std::io::stderr());
        }
    }

    let input = std::io::stdin();
    let original = tcgetattr(&input)?;
    let mut hidden = original.clone();
    hidden.make_raw();
    tcsetattr(&input, OptionalActions::Flush, &hidden)?;
    let _restore = Restore(original);
    std::io::stderr().write_all(prompt.as_bytes())?;
    let mut value = String::new();
    loop {
        let mut byte = [0];
        if rustix::io::read(&input, &mut byte)? == 0 {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        match byte[0] {
            b'\r' | b'\n' => return Ok(value),
            3 | 4 | 27 => return Err(Error::new(ErrorKind::Interrupted, "key entry cancelled")),
            8 | 127 => {
                value.pop();
            }
            21 => value.clear(),
            c if c.is_ascii_graphic() || c == b' ' => value.push(char::from(c)),
            _ => return Err(ErrorKind::InvalidInput.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn detects_flag_forms_on_argv() {
        assert!(argv_has_flag(
            &args(&["epicradle", "--auth-token", "x"]),
            "--auth-token"
        ));
        assert!(argv_has_flag(
            &args(&["epicradle", "--auth-token=x"]),
            "--auth-token"
        ));
        assert!(!argv_has_flag(
            &args(&["epicradle", "--auth-token-file", "p"]),
            "--auth-token"
        ));
        assert!(!argv_has_flag(
            &args(&["epicradle", "--", "--auth-token"]),
            "--auth-token"
        ));
    }

    #[test]
    fn file_secret_is_trimmed_and_conflicts_with_argv() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s");
        std::fs::write(&path, "hunter2\n").unwrap();
        let got = resolve_with_args(
            "--secret",
            Some("env-value"),
            Some(&path),
            &args(&["epicradle"]),
        )
        .unwrap();
        assert_eq!(got.as_deref(), Some("hunter2"));
        let err = resolve_with_args(
            "--secret",
            Some("x"),
            Some(&path),
            &args(&["epicradle", "--secret", "x"]),
        )
        .unwrap_err();
        assert_eq!(exit::code_for(&err), exit::USAGE);
        std::fs::write(&path, "\n").unwrap();
        assert!(resolve_with_args("--secret", None, Some(&path), &args(&["epicradle"])).is_err());
    }

    #[test]
    fn env_or_argv_value_passes_through() {
        let got = resolve_with_args("--secret", Some("v"), None, &args(&["epicradle"])).unwrap();
        assert_eq!(got.as_deref(), Some("v"));
        assert_eq!(
            resolve_with_args("--secret", None, None, &args(&["epicradle"])).unwrap(),
            None
        );
    }
}
