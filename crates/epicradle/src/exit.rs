//! Process exit codes.
//!
//! `0` means success. `1` is any other failure, and `2` is a usage error (command line
//! parsing, reported by clap). The codes below let scripts tell apart the failures they may
//! want to handle differently.

use std::fmt;

/// Any failure not covered by a more specific code.
pub const GENERAL: u8 = 1;
/// The command line was not valid.
pub const USAGE: u8 = 2;
/// The task could not do its work because tool calls were denied by policy or by the
/// headless auto-deny of mutating tools.
pub const DENIED: u8 = 3;
/// The session budget limit was reached.
pub const BUDGET_EXCEEDED: u8 = 4;
/// The run was cancelled by a signal or by the operator.
pub const CANCELLED: u8 = 5;

/// Text added to `--help`.
pub const HELP_FOOTER: &str = "\
Exit codes:
  0  success
  1  general error
  2  usage error
  3  denied by policy (tool calls were denied; `exec` auto-denies mutating tools without --auto-approve)
  4  budget exceeded
  5  cancelled (signal or operator)";

/// An error that carries the exit code the process should end with.
#[derive(Debug)]
pub struct ExitFailure {
    pub code: u8,
    pub message: String,
}

impl ExitFailure {
    pub fn report(code: u8, message: impl Into<String>) -> color_eyre::Report {
        color_eyre::Report::new(Self {
            code,
            message: message.into(),
        })
    }
}

impl fmt::Display for ExitFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ExitFailure {}

/// The exit code for `report`.
pub fn code_for(report: &color_eyre::Report) -> u8 {
    report
        .downcast_ref::<ExitFailure>()
        .map_or(GENERAL, |failure| failure.code)
}
