//! Embedded zero-bloat Web Mission Control server (`epicradle daemon --web` / `epicradle web`).
//!
//! Serves a self-contained single-page application directly from the Rust binary with strict
//! bearer token authentication, Origin/CSRF protection, Host DNS-rebinding guards, sandboxed
//! raw artifact previews, and an RFC 6455 WebSocket live event stream.

pub mod api;
pub mod bot_workspace;
pub mod bots;
pub mod errors;
pub mod http;
pub mod projects;
pub mod security;
pub mod webhook;
pub mod ws;

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use epicradle_runtime::{CrossProjectCoordinator, KernelService};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::api::AppState;
pub use crate::bots::BotKernelFactory;
use crate::bots::BotManager;
use crate::projects::ProjectManager;
pub use crate::projects::{KernelFactory, ProjectSummary, WebBroadcastEvent};
pub use crate::security::{WebError, generate_session_token, validate_bind_policy};

/// Configuration for the embedded Web Mission Control server.
#[derive(Clone)]
pub struct WebServerConfig {
    /// TCP bind socket address (defaults to `127.0.0.1:8787`).
    pub bind: SocketAddr,
    /// Visible CLI command paths and summaries for read-only browser help.
    pub command_catalog: Vec<(String, String)>,
    /// Optional explicit bearer token (auto-generated when `None` on loopback binds).
    pub auth_token: Option<String>,
    /// Additional allowed browser `Origin` headers (beyond exact local loopback origin).
    pub allowed_origins: Vec<String>,
    /// Additional allowed HTTP `Host` headers (for SSH/Tailscale port-forward aliases).
    pub extra_hosts: Vec<String>,
    /// Local workspace path of the initial project (enables safe file browser & project ID).
    pub workspace_path: Option<PathBuf>,
    /// Global epiCradle home directory (`~/.epicradle`) for reading/saving `config.json`.
    pub data_dir: Option<PathBuf>,
    /// Optional factory to boot isolated kernels for parallel projects opened in the Web UI.
    pub kernel_factory: Option<KernelFactory>,
    /// Optional factory to boot an isolated persistent Global Bot kernel (`~/.epicradle/bots`).
    pub bot_kernel_factory: Option<BotKernelFactory>,
    /// Directories the browser may browse and open projects in. When empty, the
    /// `EPICRADLE_PROJECT_ROOTS` path list is used, then the home directory minus credential
    /// directories (`~/.ssh`, `~/.aws`, `~/.config`, `~/Library`, ...).
    pub project_roots: Vec<PathBuf>,
}

impl std::fmt::Debug for WebServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebServerConfig")
            .field("bind", &self.bind)
            .field("command_catalog", &self.command_catalog.len())
            .field("has_auth_token", &self.auth_token.is_some())
            .field("allowed_origins", &self.allowed_origins)
            .field("extra_hosts", &self.extra_hosts)
            .field("workspace_path", &self.workspace_path)
            .field("data_dir", &self.data_dir)
            .field("has_kernel_factory", &self.kernel_factory.is_some())
            .field("has_bot_kernel_factory", &self.bot_kernel_factory.is_some())
            .field("project_roots", &self.project_roots)
            .finish()
    }
}

impl Default for WebServerConfig {
    fn default() -> Self {
        Self {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8787),
            command_catalog: Vec::new(),
            auth_token: None,
            allowed_origins: Vec::new(),
            extra_hosts: Vec::new(),
            workspace_path: None,
            data_dir: None,
            kernel_factory: None,
            bot_kernel_factory: None,
            project_roots: Vec::new(),
        }
    }
}

/// Handle to a running background Web Mission Control server instance.
#[derive(Debug)]
pub struct WebServerHandle {
    /// Actual bound TCP address (useful when binding port `0` in tests).
    pub addr: SocketAddr,
    /// Active bearer authentication token required by API & WebSocket clients.
    pub auth_token: String,
    /// Background server task handle.
    pub task: JoinHandle<()>,
}

impl WebServerHandle {
    /// Returns the authenticated local dashboard URL (`http://<addr>/#token=<token>`).
    #[must_use]
    pub fn dashboard_url(&self) -> String {
        let encoded = percent_encoding::utf8_percent_encode(
            &self.auth_token,
            percent_encoding::NON_ALPHANUMERIC,
        );
        format!("http://{}/#token={encoded}", self.addr)
    }
}

/// Validates security invariants, binds the TCP listener, and spawns the accept loop.
pub async fn spawn_web_server(
    kernel: Arc<dyn KernelService>,
    config: WebServerConfig,
    cancel: CancellationToken,
) -> Result<WebServerHandle, WebError> {
    validate_bind_policy(config.bind, config.auth_token.as_deref())?;
    let auth_token = config
        .auth_token
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(generate_session_token);

    let listener = TcpListener::bind(config.bind)
        .await
        .map_err(WebError::Bind)?;
    let local_addr = listener.local_addr().map_err(WebError::Bind)?;

    let default_kernel = Arc::clone(&kernel);
    // Restoring saved projects boots kernels: keep that off the async workers.
    let projects = {
        let workspace_path = config.workspace_path.clone();
        let data_dir = config.data_dir.clone();
        let factory = config.kernel_factory.clone();
        let roots = config.project_roots.clone();
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || {
            Arc::new(ProjectManager::new(
                kernel,
                workspace_path.as_deref(),
                data_dir.as_deref(),
                factory,
                &roots,
                cancel,
            ))
        })
        .await
        .map_err(|e| WebError::Io(io::Error::other(e)))?
    };
    let bots = Arc::new(BotManager::new(
        Arc::clone(&projects),
        config.data_dir.as_deref(),
        cancel.clone(),
    ));
    let (bot_kernel, seed_lead_now) = if let Some(ref factory) = config.bot_kernel_factory {
        let factory = Arc::clone(factory);
        let coordinator = Arc::clone(&bots) as Arc<dyn CrossProjectCoordinator>;
        let built = tokio::task::spawn_blocking(move || factory(coordinator))
            .await
            .map_err(|e| WebError::Io(io::Error::other(e)))?;
        match built {
            Ok(bk) => (bk, true),
            Err(err) => {
                tracing::warn!(error = %err, "failed to initialize isolated bot kernel; falling back to default project kernel");
                (default_kernel, false)
            }
        }
    } else {
        (default_kernel, false)
    };
    bots.attach_bot_kernel(bot_kernel, seed_lead_now).await;

    let state = Arc::new(AppState {
        command_catalog: config.command_catalog,
        projects,
        bots,
        data_dir: config.data_dir,
        auth_token: auth_token.clone(),
        local_addr,
        allowed_origins: config.allowed_origins,
        extra_hosts: config.extra_hosts,
        cancel: cancel.clone(),
    });

    let router = api::build_router(state);
    let task = tokio::spawn(async move {
        if let Err(err) = axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                cancel.cancelled().await;
            })
            .await
        {
            tracing::warn!(error = %err, "web server error");
        }
    });

    Ok(WebServerHandle {
        addr: local_addr,
        auth_token,
        task,
    })
}

/// Runs the embedded Web Mission Control server in the foreground until `cancel` is triggered.
pub async fn run_web_server(
    kernel: Arc<dyn KernelService>,
    config: WebServerConfig,
    cancel: CancellationToken,
) -> Result<(), WebError> {
    let handle = spawn_web_server(kernel, config, cancel).await?;
    let _ = handle.task.await;
    Ok(())
}
