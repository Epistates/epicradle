//! A stream-factory connection (the SSH stdio path) checks the peer's protocol version when the
//! stream opens, so an older `epicradle` on the remote host is named, not hit by a later call.
#![cfg(unix)]

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use epicradle_harness::load_workspace_harness;
use epicradle_runtime::{
    ApprovalMode, KernelConfig, KernelService, LlmProvider, LocalKernel, ProviderRequest,
    ProviderStream, RemoteKernel, RuntimeError, ToolRegistry, handle_ipc_mux_stream,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::{BudgetLimits, UsageMetrics};
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

struct IdleProvider;

impl LlmProvider for IdleProvider {
    fn name(&self) -> &'static str {
        "idle"
    }
    fn model(&self) -> &'static str {
        "idle-mock"
    }
    fn estimate_cost_usd(&self, _usage: UsageMetrics) -> f64 {
        0.0
    }
    fn stream_turn(
        &self,
        _request: ProviderRequest,
    ) -> Pin<Box<dyn Future<Output = Result<ProviderStream, RuntimeError>> + Send + '_>> {
        Box::pin(std::future::pending())
    }
}

/// A peer that reads one request line and answers it with `reply`, then keeps the stream open.
fn fake_peer(reply: Value) -> tokio::io::DuplexStream {
    let (client, server) = tokio::io::duplex(64 * 1024);
    tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server);
        let mut line = String::new();
        let mut read = BufReader::new(read);
        read.read_line(&mut line).await.unwrap();
        let request: Value = serde_json::from_str(line.trim()).unwrap();
        let mut reply = reply;
        reply["id"] = request["id"].clone();
        write
            .write_all(format!("{reply}\n").as_bytes())
            .await
            .unwrap();
        // Hold the stream open, as a live ssh child would.
        tokio::time::sleep(Duration::from_secs(30)).await;
    });
    client
}

async fn connect_to_fake(reply: Value) -> (Result<RemoteKernel, RuntimeError>, usize) {
    let connects = Arc::new(AtomicUsize::new(0));
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        RemoteKernel::connect_with_stream_factory({
            let connects = connects.clone();
            move || {
                connects.fetch_add(1, Ordering::SeqCst);
                let stream = fake_peer(reply.clone());
                async move { Ok::<_, RuntimeError>(stream) }
            }
        }),
    )
    .await
    .expect("an incompatible peer must be reported promptly");
    // Give a supervisor that wrongly kept going time to reconnect.
    tokio::time::sleep(Duration::from_millis(600)).await;
    (result, connects.load(Ordering::SeqCst))
}

#[tokio::test]
async fn a_peer_without_daemon_hello_is_reported_as_older_and_asked_once() {
    let (result, connects) = connect_to_fake(
        json!({ "error": "unknown daemon method `daemon/hello`", "error_code": "method_not_found" }),
    )
    .await;
    match result {
        Err(RuntimeError::IncompatibleDaemon(advice)) => {
            assert!(
                advice.contains("Update epiCradle on the remote host"),
                "{advice}"
            );
        }
        Err(other) => panic!("wrong error: {other}"),
        Ok(_) => panic!("an older peer must not connect"),
    }
    assert_eq!(connects, 1, "an incompatible peer must not be retried");
}

#[tokio::test]
async fn a_peer_without_a_coded_error_is_still_recognised_as_older() {
    // The oldest daemons send the message and no code.
    let (result, connects) =
        connect_to_fake(json!({ "error": "unknown daemon method `daemon/hello`" })).await;
    assert!(matches!(result, Err(RuntimeError::IncompatibleDaemon(_))));
    assert_eq!(connects, 1);
}

#[tokio::test]
async fn a_peer_with_a_lower_protocol_is_reported_with_its_version() {
    let (result, connects) =
        connect_to_fake(json!({ "result": { "protocol": 0, "version": "0.0.1-old" } })).await;
    match result {
        Err(RuntimeError::IncompatibleDaemon(advice)) => {
            assert!(advice.contains("0.0.1-old"), "{advice}");
        }
        Err(other) => panic!("wrong error: {other}"),
        Ok(_) => panic!("an older peer must not connect"),
    }
    assert_eq!(connects, 1);
}

#[tokio::test]
async fn a_silent_peer_times_out_instead_of_hanging() {
    // A peer that never answers `daemon/hello` is a transport failure, not a hang.
    let outcome = tokio::time::timeout(
        Duration::from_secs(20),
        RemoteKernel::connect_with_stream_factory(move || {
            let (client, keep) = tokio::io::duplex(1024);
            // Keep the far end open and silent for the rest of the test.
            std::mem::forget(keep);
            async move { Ok::<_, RuntimeError>(client) }
        }),
    )
    .await
    .expect("the hello must be bounded by a timeout");
    assert!(matches!(outcome, Err(RuntimeError::Transport(_))));
}

#[tokio::test]
async fn a_current_daemon_over_a_stream_connects() {
    let dir = tempdir().unwrap();
    let kernel: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: dir.path().to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AutoApproveAll,
            max_tokens: 2048,
        },
        EventStore::open_in_memory().unwrap(),
        CasStore::open(dir.path().join(".cas")).unwrap(),
        Arc::new(IdleProvider),
        ToolRegistry::with_builtins(),
        load_workspace_harness(dir.path()).unwrap(),
    ));
    let cancel = CancellationToken::new();
    let remote = RemoteKernel::connect_with_stream_factory({
        let cancel = cancel.clone();
        move || {
            let (client, server) = tokio::io::duplex(256 * 1024);
            let kernel = kernel.clone();
            let cancel = cancel.clone();
            tokio::spawn(async move {
                let _ = handle_ipc_mux_stream(kernel, server, cancel).await;
            });
            async move { Ok::<_, RuntimeError>(client) }
        }
    })
    .await
    .expect("a current peer connects");
    remote
        .create_session("hello".into())
        .await
        .expect("calls work after the hello");
    cancel.cancel();
}
