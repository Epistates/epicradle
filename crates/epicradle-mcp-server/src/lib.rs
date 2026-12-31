//! epiCradle as an MCP server.
//!
//! An external agent connects over stdio or loopback Streamable HTTP and drives epiCradle through a
//! table of tools. The agent is an **untrusted principal**: each connection is a registered
//! client with a capability set ([`caps`]), every call is authorized against the risk class of its
//! tool ([`table`]), every call is audited ([`audit`]), and the work itself still goes through
//! epiCradle's policy, approval, taint and trust machinery because the tools talk to the same daemon
//! method table every other epiCradle client uses ([`backend`]). Approving, granting, trusting and
//! declassifying are human decisions: they need the `approve` capability, off unless the user
//! turned it on for that client.
//!
//! See `dogfood/design/mcp.md` for the design and threat model.

// The turbomcp server traits are `async fn`; implementations that answer from memory have no await.
#![allow(clippy::unused_async_trait_impl)]

pub mod audit;
pub mod backend;
pub mod caps;
pub mod clients;
pub mod error;
pub mod events;
pub mod http;
mod local;
pub mod server;
pub mod table;

pub use audit::{AuditEntry, AuditLog, Outcome};
pub use backend::{Backend, LocalBackend, RemoteBackend};
pub use caps::{Capabilities, Preset, Risk};
pub use clients::{BUILTIN_STDIO_ID, ClientRecord, ClientRegistry, ClientView};
pub use error::ServerError;
pub use http::{HttpServeOptions, RegistryAuthenticator, check_bind_policy, serve_http};
pub use server::{DEFAULT_MAX_RESULT_BYTES, EpiCradleMcpServer, ServerOptions};
pub use table::{ToolSpec, tool_table};

use turbomcp_server::IntoServerBuilder as _;

/// Serves `server` on any single-connection transport (an in-memory duplex in tests, a socket)
/// until the client disconnects.
pub async fn serve_on<T: turbomcp_service::Serve>(
    server: EpiCradleMcpServer,
    target: T,
) -> Result<(), ServerError> {
    let host = server.clone();
    let result = server
        .into_server()
        .into_runtime()
        .serve(target)
        .await
        .map_err(|e| ServerError::Transport(e.to_string()));
    host.shutdown();
    result
}

/// Serves `server` on this process's standard input and output until the client disconnects.
pub async fn serve_stdio(server: EpiCradleMcpServer) -> Result<(), ServerError> {
    serve_on(server, turbomcp_server::stdio()).await
}
