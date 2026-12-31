//! `/allow`: giving a standing approval before the agent asks for it.
//!
//! ```text
//! /allow ~/notes                    read a folder outside the workspace, in this chat
//! /allow ~/notes --write --always   read and write it, in every chat on this workspace
//! /allow command cargo check        always allow one command, on this workspace
//! ```

use epicradle_runtime::ApprovalGrant;

/// What `/allow` with nothing after it, or with something it cannot read, says.
pub(super) const USAGE: &str = "/allow <folder> [--write] [--always]   let the agent read (and with --write, change) a folder outside the workspace, in this chat or with --always in every chat here\n/allow command <command>               always allow one command, such as `cargo check`, on this workspace\nOnly plain commands can be allowed for good. Anything risky still asks each time. See what is allowed in the Policy tab, and remove it with /revoke <number>.";

/// The approval `/allow`'s arguments ask for.
///
/// # Errors
/// Returns the usage text when the arguments name nothing.
pub(super) fn parse_allow(args: &str) -> Result<ApprovalGrant, String> {
    let args = args.trim();
    let (head, rest) = args
        .split_once(char::is_whitespace)
        .map_or((args, ""), |(head, rest)| (head, rest.trim()));
    match head {
        "command" | "cmd" => {
            if rest.is_empty() {
                Err(USAGE.to_owned())
            } else {
                Ok(ApprovalGrant::AlwaysCommand {
                    prefix: rest.to_owned(),
                })
            }
        }
        "folder" => parse_folder(rest),
        _ => parse_folder(args),
    }
}

/// `<folder> [--write] [--always]`, with the flags before or after the folder.
fn parse_folder(args: &str) -> Result<ApprovalGrant, String> {
    let mut rest = args.trim();
    let (mut write, mut always) = (false, false);
    loop {
        let before = rest;
        for (flag, seen) in [("--write", &mut write), ("--always", &mut always)] {
            if rest == flag {
                *seen = true;
                rest = "";
            } else if let Some(tail) = rest.strip_prefix(flag).filter(|t| t.starts_with(' ')) {
                *seen = true;
                rest = tail.trim_start();
            } else if let Some(head) = rest.strip_suffix(flag).filter(|h| h.ends_with(' ')) {
                *seen = true;
                rest = head.trim_end();
            }
        }
        if rest == before {
            break;
        }
    }
    let path = unquote(rest);
    if path.is_empty() {
        return Err(USAGE.to_owned());
    }
    Ok(ApprovalGrant::Folder {
        path: path.to_owned(),
        write,
        always,
    })
}

/// `s` without one pair of matching quotes around it.
fn unquote(s: &str) -> &str {
    let s = s.trim();
    for quote in ['"', '\''] {
        if let Some(inner) = s
            .strip_prefix(quote)
            .and_then(|rest| rest.strip_suffix(quote))
        {
            return inner.trim();
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(path: &str, write: bool, always: bool) -> ApprovalGrant {
        ApprovalGrant::Folder {
            path: path.into(),
            write,
            always,
        }
    }

    #[test]
    fn a_folder_with_flags_in_either_place() {
        assert_eq!(parse_allow("~/notes"), Ok(folder("~/notes", false, false)));
        assert_eq!(
            parse_allow("~/notes --write --always"),
            Ok(folder("~/notes", true, true))
        );
        assert_eq!(
            parse_allow("--always ~/notes"),
            Ok(folder("~/notes", false, true))
        );
        assert_eq!(
            parse_allow("folder --write ../data set"),
            Ok(folder("../data set", true, false)),
            "a path may hold spaces"
        );
        assert_eq!(
            parse_allow("\"/Users/me/My Notes\" --write"),
            Ok(folder("/Users/me/My Notes", true, false))
        );
    }

    #[test]
    fn a_command_is_taken_whole() {
        assert_eq!(
            parse_allow("command cargo check --workspace"),
            Ok(ApprovalGrant::AlwaysCommand {
                prefix: "cargo check --workspace".into()
            })
        );
        assert_eq!(
            parse_allow("cmd  git   status"),
            Ok(ApprovalGrant::AlwaysCommand {
                prefix: "git   status".into()
            })
        );
    }

    #[test]
    fn nothing_to_allow_shows_the_usage() {
        for empty in [
            "",
            "  ",
            "--write",
            "--write --always",
            "command",
            "folder",
            "\"\"",
        ] {
            assert_eq!(parse_allow(empty), Err(USAGE.to_owned()), "`{empty}`");
        }
    }
}
