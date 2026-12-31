//! Errors of the MCP server crate.

use thiserror::Error;

/// Failures of the server's own machinery (not tool-level errors, which are results).
#[derive(Debug, Error)]
pub enum ServerError {
    /// The client registry could not be read or changed.
    #[error("MCP client registry: {0}")]
    Registry(String),
    /// A transport failed or was refused.
    #[error("MCP server transport: {0}")]
    Transport(String),
    /// The request was refused by policy before it ran.
    #[error("{0}")]
    Refused(String),
}
