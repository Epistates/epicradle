//! Streamable HTTP transport with per-client bearer tokens.
//!
//! The listener policy mirrors the daemon's TCP policy (`epicradle daemon --tcp`): loopback by
//! default, a non-loopback address only with an explicit cleartext opt-in, and a token on every
//! request. `turbomcp-transport-http` adds the Host and Origin allowlist for loopback listeners
//! (DNS-rebinding defence). Tokens are the per-client tokens of the registry; revoking a client
//! stops its token on the next request.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use epicradle_types::sync::lock;
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;
use turbomcp_server::IntoServerBuilder as _;
use turbomcp_service::{AuthDecision, AuthFuture, HttpAuthenticator, bearer_of};
use turbomcp_transport_http::{Http, HttpConfig, Identity};

use crate::audit::AuditLog;
use crate::clients::ClientRegistry;
use crate::error::ServerError;
use crate::server::EpiCradleMcpServer;

/// Checks `Authorization: Bearer <token>` against the client registry.
pub struct RegistryAuthenticator {
    registry: Arc<ClientRegistry>,
    audit: Option<Arc<AuditLog>>,
    failures: Mutex<Failures>,
}

/// Free failed sign-ins per minute before each further one is made to wait.
const FREE_FAILURES: usize = 10;
/// Longest a failed sign-in waits.
const MAX_FAILURE_DELAY: Duration = Duration::from_secs(2);
/// A failed sign-in is written to the audit list at most this often.
const FAILURE_RECORD_EVERY: Duration = Duration::from_secs(10);

/// Failed sign-ins of the last minute. A valid token is never delayed: only a failure waits,
/// and longer the more recent ones there are, so a guesser slows down and a real client does not
/// notice.
#[derive(Debug, Default)]
struct Failures {
    recent: VecDeque<Instant>,
    last_recorded: Option<Instant>,
    unrecorded: u32,
}

impl Failures {
    /// Notes a failure at `now`. Returns how long to make it wait, and the `(recent, unrecorded)`
    /// counts when this one should be written to the audit list.
    fn note(&mut self, now: Instant) -> (Duration, Option<(usize, u32)>) {
        while self
            .recent
            .front()
            .is_some_and(|at| now.duration_since(*at) > Duration::from_secs(60))
        {
            self.recent.pop_front();
        }
        self.recent.push_back(now);
        let over = self.recent.len().saturating_sub(FREE_FAILURES);
        let delay = (Duration::from_millis(100) * u32::try_from(over).unwrap_or(u32::MAX))
            .min(MAX_FAILURE_DELAY);
        let due = self
            .last_recorded
            .is_none_or(|at| now.duration_since(at) >= FAILURE_RECORD_EVERY);
        if due {
            let unrecorded = std::mem::take(&mut self.unrecorded);
            self.last_recorded = Some(now);
            (delay, Some((self.recent.len(), unrecorded)))
        } else {
            self.unrecorded = self.unrecorded.saturating_add(1);
            (delay, None)
        }
    }
}

impl RegistryAuthenticator {
    /// An authenticator over `registry`.
    #[must_use]
    pub fn new(registry: Arc<ClientRegistry>) -> Self {
        Self {
            registry,
            audit: None,
            failures: Mutex::new(Failures::default()),
        }
    }

    /// Writes refused sign-ins to `audit` (at a bounded rate).
    #[must_use]
    pub fn with_audit(mut self, audit: Arc<AuditLog>) -> Self {
        self.audit = Some(audit);
        self
    }

    /// Notes a refused sign-in: records it, and waits when they come in a stream.
    async fn refuse(&self, reason: &str) {
        let (delay, record) = lock(&self.failures).note(Instant::now());
        if let (Some(audit), Some((recent, unrecorded))) = (&self.audit, record) {
            audit.record_auth_failure(reason, recent, unrecorded);
        }
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
    }
}

const CHALLENGE: &str = "Bearer realm=\"epicradle-mcp\", error=\"invalid_token\"";

impl HttpAuthenticator for RegistryAuthenticator {
    fn authenticate<'a>(&'a self, authorization: Option<&'a str>) -> AuthFuture<'a> {
        Box::pin(async move {
            let Some(token) = bearer_of(authorization) else {
                self.refuse("no bearer token").await;
                return AuthDecision::challenge(401, "Bearer realm=\"epicradle-mcp\"");
            };
            if let Some(err) = self.registry.load_error() {
                tracing::warn!("MCP client registry unreadable, refusing HTTP clients: {err}");
                return AuthDecision::challenge(401, CHALLENGE);
            }
            if let Some(client) = self.registry.authenticate_token(token.secret()) {
                let mut claims = Map::new();
                claims.insert("epicradle_client".to_owned(), json!(client.id));
                return AuthDecision::Allow(Identity::bearer(client.id, claims));
            }
            self.refuse("bearer token not recognised or revoked").await;
            AuthDecision::challenge(401, CHALLENGE)
        })
    }

    fn resource_metadata(&self) -> Value {
        json!({ "resource": "epicradle-mcp", "bearer_methods_supported": ["header"] })
    }
}

/// Where and how to listen.
#[derive(Debug, Clone)]
pub struct HttpServeOptions {
    /// Address to bind. Loopback unless `allow_cleartext_remote`.
    pub addr: SocketAddr,
    /// Allow a non-loopback address. The token and all traffic then cross the network unencrypted.
    pub allow_cleartext_remote: bool,
    /// Stops the listener when cancelled.
    pub shutdown: CancellationToken,
}

/// Refuses an address the policy does not allow.
pub fn check_bind_policy(
    addr: SocketAddr,
    allow_cleartext_remote: bool,
) -> Result<(), ServerError> {
    if addr.ip().is_loopback() {
        return Ok(());
    }
    if allow_cleartext_remote {
        return Ok(());
    }
    Err(ServerError::Refused(format!(
        "MCP HTTP bind `{addr}` would send bearer tokens and all traffic unencrypted; bind a loopback address and tunnel over SSH, or opt in explicitly with --allow-cleartext-remote on a network you trust"
    )))
}

/// Serves `server` over Streamable HTTP until `options.shutdown` fires.
pub async fn serve_http(
    server: EpiCradleMcpServer,
    registry: Arc<ClientRegistry>,
    options: HttpServeOptions,
) -> Result<(), ServerError> {
    check_bind_policy(options.addr, options.allow_cleartext_remote)?;
    let audit = server.audit_log();
    let server = server.for_http();
    let stop = turbomcp_core::CancellationToken::new();
    let bridge = stop.clone();
    let shutdown = options.shutdown.clone();
    let host_server = server.clone();
    tokio::spawn(async move {
        shutdown.cancelled().await;
        host_server.shutdown();
        bridge.cancel();
    });
    let config = HttpConfig::new()
        .with_authenticator(Arc::new(
            RegistryAuthenticator::new(registry).with_audit(audit),
        ))
        .with_shutdown(stop);
    server
        .into_server()
        .into_runtime()
        .serve(Http::bind(options.addr).with_config(config))
        .await
        .map_err(|e| ServerError::Transport(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caps::Preset;

    #[test]
    fn loopback_binds_are_allowed_and_remote_ones_need_the_flag() {
        check_bind_policy("127.0.0.1:0".parse().unwrap(), false).unwrap();
        check_bind_policy("[::1]:0".parse().unwrap(), false).unwrap();
        assert!(check_bind_policy("0.0.0.0:9000".parse().unwrap(), false).is_err());
        assert!(check_bind_policy("192.168.1.5:9000".parse().unwrap(), false).is_err());
        check_bind_policy("192.168.1.5:9000".parse().unwrap(), true).unwrap();
    }

    #[test]
    fn failures_wait_only_after_a_burst_and_are_recorded_at_a_bounded_rate() {
        let mut failures = Failures::default();
        let start = Instant::now();
        let mut recorded = 0;
        for i in 0..FREE_FAILURES {
            let (delay, record) = failures.note(start + Duration::from_millis(i as u64));
            assert!(delay.is_zero(), "the first {FREE_FAILURES} are free");
            recorded += usize::from(record.is_some());
        }
        assert_eq!(recorded, 1, "one record, not one per attempt");
        let (delay, record) = failures.note(start + Duration::from_millis(50));
        assert_eq!(delay, Duration::from_millis(100));
        assert!(record.is_none());
        // A long burst is capped, and a quiet minute forgets it.
        let mut last = Duration::ZERO;
        for i in 0..100 {
            last = failures.note(start + Duration::from_millis(60 + i)).0;
        }
        assert_eq!(last, MAX_FAILURE_DELAY);
        let (delay, record) = failures.note(start + Duration::from_secs(120));
        assert!(delay.is_zero());
        let (recent, unrecorded) = record.expect("due again after the interval");
        assert_eq!(recent, 1);
        assert!(
            unrecorded > 100,
            "the suppressed ones are counted: {unrecorded}"
        );
    }

    #[tokio::test]
    async fn the_authenticator_maps_tokens_to_clients_and_refuses_everything_else() {
        let dir = tempfile::tempdir().unwrap();
        let registry = Arc::new(ClientRegistry::open(ClientRegistry::default_path(
            dir.path(),
        )));
        let (_, token) = registry.add("agent", "", Preset::Drive, false).unwrap();
        let auth = RegistryAuthenticator::new(registry.clone());

        let ok = auth.authenticate(Some(&format!("Bearer {token}"))).await;
        let AuthDecision::Allow(identity) = ok else {
            panic!("a valid token must be allowed");
        };
        assert_eq!(identity.subject(), Some("agent"));

        for header in [
            None,
            Some("Bearer cmcp_nope"),
            Some("Basic abc"),
            Some("Bearer"),
        ] {
            assert!(
                matches!(
                    auth.authenticate(header).await,
                    AuthDecision::Challenge { status: 401, .. }
                ),
                "{header:?}"
            );
        }

        registry.revoke("agent").unwrap();
        assert!(matches!(
            auth.authenticate(Some(&format!("Bearer {token}"))).await,
            AuthDecision::Challenge { status: 401, .. }
        ));
    }
}
