//! What the MCP server talks to: epiCradle's daemon method table.
//!
//! Every tool that is not answered locally becomes one daemon JSON-RPC call (`session/list`,
//! `policy/grants`, ...). Two backends exist: an attached daemon ([`RemoteKernel`]) and an
//! in-process kernel behind [`LocalRpc`]. Both run the same `dispatch_rpc`, so parameter parsing,
//! the approval registry and error text are the same as for every other epiCradle client.

use std::sync::Arc;

use epicradle_runtime::{KernelService, LocalRpc, RemoteKernel};
use epicradle_types::EventEnvelope;
use serde_json::Value;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use turbomcp_server::async_trait;

/// A callable daemon method table.
#[async_trait]
pub trait Backend: Send + Sync {
    /// Calls one daemon method with JSON params. The error is the daemon's own text.
    async fn rpc(
        &self,
        method: &str,
        params: Value,
        cancel: &CancellationToken,
    ) -> Result<Value, String>;

    /// Live events, when the backend can stream them.
    fn subscribe(&self) -> Option<broadcast::Receiver<EventEnvelope>>;
}

/// An in-process kernel.
pub struct LocalBackend {
    rpc: LocalRpc,
}

impl LocalBackend {
    /// Wraps `kernel`. `shutdown` ends turns started through this backend when it fires.
    #[must_use]
    pub fn new(kernel: Arc<dyn KernelService>, shutdown: CancellationToken) -> Self {
        Self {
            rpc: LocalRpc::new(kernel, shutdown),
        }
    }
}

#[async_trait]
impl Backend for LocalBackend {
    async fn rpc(
        &self,
        method: &str,
        params: Value,
        cancel: &CancellationToken,
    ) -> Result<Value, String> {
        self.rpc.call_cancellable(method, params, cancel).await
    }

    fn subscribe(&self) -> Option<broadcast::Receiver<EventEnvelope>> {
        Some(self.rpc.kernel().subscribe_durable())
    }
}

/// A running daemon, reached over its socket, TCP port or SSH tunnel.
pub struct RemoteBackend {
    kernel: Arc<RemoteKernel>,
}

impl RemoteBackend {
    /// Wraps an attached [`RemoteKernel`].
    #[must_use]
    pub fn new(kernel: Arc<RemoteKernel>) -> Self {
        Self { kernel }
    }
}

#[async_trait]
impl Backend for RemoteBackend {
    async fn rpc(
        &self,
        method: &str,
        params: Value,
        _cancel: &CancellationToken,
    ) -> Result<Value, String> {
        self.kernel
            .call(method, params)
            .await
            .map_err(|err| err.to_string())
    }

    fn subscribe(&self) -> Option<broadcast::Receiver<EventEnvelope>> {
        Some(self.kernel.subscribe_durable())
    }
}
