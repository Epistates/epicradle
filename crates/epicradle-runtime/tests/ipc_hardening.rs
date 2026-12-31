//! Hardening tests for the daemon protocol, its transports and the standalone providers.
#![cfg(unix)]

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use epicradle_harness::load_workspace_harness;
use epicradle_runtime::{
    ApprovalMode, KernelConfig, KernelService, LlmProvider, LocalKernel, MockProvider,
    ProviderDelta, ProviderRequest, ProviderStream, RemoteKernel, RuntimeError, TcpDaemonOptions,
    ToolRegistry, handle_ipc_mux_stream, run_daemon_server, run_tcp_daemon_server_with_options,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::{BudgetLimits, EventKind, FinishReason, UsageMetrics};
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

fn kernel_with(
    dir: &std::path::Path,
    provider: Arc<dyn LlmProvider>,
    approval_mode: ApprovalMode,
) -> Arc<LocalKernel> {
    Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: dir.to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode,
            max_tokens: 2048,
        },
        EventStore::open_in_memory().unwrap(),
        CasStore::open(dir.join(".cas")).unwrap(),
        provider,
        ToolRegistry::with_builtins(),
        load_workspace_harness(dir).unwrap(),
    ))
}

fn scripted_kernel(dir: &std::path::Path, turns: Vec<Vec<ProviderDelta>>) -> Arc<LocalKernel> {
    kernel_with(
        dir,
        Arc::new(MockProvider::scripted(turns)),
        ApprovalMode::AskAllMutating,
    )
}

/// `n` scripted turns that each answer "ok".
fn quick_turns(n: usize) -> Vec<Vec<ProviderDelta>> {
    (0..n)
        .map(|_| {
            vec![
                ProviderDelta::TextDelta("ok".into()),
                ProviderDelta::Done(FinishReason::Stop),
            ]
        })
        .collect()
}

/// A provider that never answers and records when its request is dropped.
struct HangingProvider {
    started: Arc<tokio::sync::Notify>,
    dropped: Arc<AtomicBool>,
}

struct SetOnDrop(Arc<AtomicBool>);
impl Drop for SetOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl LlmProvider for HangingProvider {
    fn name(&self) -> &'static str {
        "hanging"
    }
    fn model(&self) -> &'static str {
        "hanging-mock"
    }
    fn estimate_cost_usd(&self, _usage: UsageMetrics) -> f64 {
        0.0
    }
    fn stream_turn(
        &self,
        _request: ProviderRequest,
    ) -> Pin<Box<dyn Future<Output = Result<ProviderStream, RuntimeError>> + Send + '_>> {
        let started = self.started.clone();
        let guard = SetOnDrop(self.dropped.clone());
        Box::pin(async move {
            let _guard = guard;
            started.notify_one();
            std::future::pending().await
        })
    }
}

fn hanging_kernel(
    dir: &std::path::Path,
) -> (Arc<LocalKernel>, Arc<tokio::sync::Notify>, Arc<AtomicBool>) {
    let started = Arc::new(tokio::sync::Notify::new());
    let dropped = Arc::new(AtomicBool::new(false));
    let kernel = kernel_with(
        dir,
        Arc::new(HangingProvider {
            started: started.clone(),
            dropped: dropped.clone(),
        }),
        ApprovalMode::AutoApproveAll,
    );
    (kernel, started, dropped)
}

async fn read_json_line<R: tokio::io::AsyncBufRead + Unpin>(reader: &mut R) -> Value {
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(10), reader.read_line(&mut line))
        .await
        .expect("daemon should answer")
        .unwrap();
    serde_json::from_str(line.trim()).unwrap_or_else(|e| panic!("bad line `{line}`: {e}"))
}

// I2: one persistent connection carries requests, events, cancel and reconnects.

type ServerHandles = Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>;

async fn mux_remote(
    kernel: Arc<dyn KernelService>,
    connects: Arc<AtomicUsize>,
    servers: ServerHandles,
) -> RemoteKernel {
    RemoteKernel::connect_with_stream_factory(move || {
        connects.fetch_add(1, Ordering::SeqCst);
        let (client, server) = tokio::io::duplex(256 * 1024);
        let kernel = kernel.clone();
        servers.lock().unwrap().push(tokio::spawn(async move {
            let _ = handle_ipc_mux_stream(kernel, server, CancellationToken::new()).await;
        }));
        async move { Ok(client) }
    })
    .await
    .expect("mux connect")
}

#[tokio::test]
async fn one_multiplexed_connection_carries_events_and_cancel() {
    let dir = tempdir().unwrap();
    let (kernel, started, dropped) = hanging_kernel(dir.path());
    let connects = Arc::new(AtomicUsize::new(0));
    let remote = mux_remote(
        kernel.clone(),
        connects.clone(),
        Arc::new(Mutex::new(Vec::new())),
    )
    .await;

    let mut events = remote.subscribe();
    let session = remote.create_session("mux".into()).await.unwrap();

    // A turn blocks one request on the connection; cancel must still get through on it.
    let cancel = CancellationToken::new();
    let remote = Arc::new(remote);
    let turn = {
        let remote = remote.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move {
            remote
                .submit_turn(session.id, "think".into(), cancel, None)
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .expect("the turn must reach the provider");
    let first = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("an event must arrive over the same connection")
        .unwrap();
    assert!(matches!(first.kind, EventKind::TurnStarted { .. }));
    // Other requests are answered while the turn is still running.
    let listed = tokio::time::timeout(Duration::from_secs(5), remote.list_sessions(10))
        .await
        .expect("a request must not wait behind the running turn")
        .unwrap();
    assert_eq!(listed.len(), 1);

    cancel.cancel();
    let reason = tokio::time::timeout(Duration::from_secs(10), turn)
        .await
        .expect("cancel must reach the turn")
        .unwrap()
        .unwrap();
    assert_eq!(reason, FinishReason::Cancelled);
    assert!(dropped.load(Ordering::SeqCst));
    assert_eq!(
        connects.load(Ordering::SeqCst),
        1,
        "everything must share one connection"
    );
}

#[tokio::test]
async fn a_dead_multiplexed_connection_is_replaced_on_the_next_call() {
    let dir = tempdir().unwrap();
    let kernel = scripted_kernel(dir.path(), quick_turns(2));
    let connects = Arc::new(AtomicUsize::new(0));
    let servers: ServerHandles = Arc::new(Mutex::new(Vec::new()));
    let remote = mux_remote(kernel.clone(), connects.clone(), servers.clone()).await;
    remote.create_session("before".into()).await.unwrap();

    // Kill the peer, as when an ssh child dies.
    for handle in servers.lock().unwrap().drain(..) {
        handle.abort();
    }
    let mut after = None;
    for _ in 0..40 {
        match remote.create_session("after".into()).await {
            Ok(session) => {
                after = Some(session);
                break;
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
    assert!(after.is_some(), "a new connection must serve the next call");
    assert!(connects.load(Ordering::SeqCst) >= 2);
    // Events flow again on the new connection.
    let mut events = remote.subscribe();
    let watched = kernel.create_session("watched".into()).await.unwrap();
    kernel
        .submit_turn(watched.id, "go".into(), CancellationToken::new(), None)
        .await
        .unwrap();
    let ev = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("events must resume after the reconnect")
        .unwrap();
    assert!(matches!(ev.kind, EventKind::TurnStarted { .. }));
}

// I4: TCP daemons always authenticate.

fn free_addr() -> std::net::SocketAddr {
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    probe.local_addr().unwrap()
}

async fn wait_for_port(addr: std::net::SocketAddr) {
    for _ in 0..100 {
        if tokio::net::TcpStream::connect(addr).await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("nothing listening on {addr}");
}

#[tokio::test]
async fn tcp_loopback_without_a_configured_token_generates_one() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempdir().unwrap();
    let kernel: Arc<dyn KernelService> = scripted_kernel(dir.path(), vec![]);
    let addr = free_addr();
    let token_file = epicradle_runtime::tcp_token_file(dir.path());
    let cancel = CancellationToken::new();
    let server = tokio::spawn({
        let (kernel, cancel, token_file) = (kernel.clone(), cancel.clone(), token_file.clone());
        async move {
            run_tcp_daemon_server_with_options(
                kernel,
                addr,
                TcpDaemonOptions {
                    auth_token: None,
                    allow_cleartext_remote: false,
                    token_file: Some(token_file),
                },
                cancel,
            )
            .await
        }
    });
    wait_for_port(addr).await;

    let uri = format!("tcp://{addr}");
    assert!(
        RemoteKernel::connect_uri(&uri, None).await.is_err(),
        "a loopback daemon must not serve unauthenticated clients"
    );
    let mode = std::fs::metadata(&token_file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let token = epicradle_runtime::local_tcp_token_for(&uri, dir.path()).expect("token file");
    RemoteKernel::connect_uri(&uri, Some(token))
        .await
        .expect("the stored token must work");
    // A remote host never gets this machine's token.
    assert!(epicradle_runtime::local_tcp_token_for("tcp://203.0.113.9:9443", dir.path()).is_none());

    cancel.cancel();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn binding_a_non_loopback_address_needs_an_explicit_cleartext_opt_in() {
    let dir = tempdir().unwrap();
    let kernel: Arc<dyn KernelService> = scripted_kernel(dir.path(), vec![]);
    let denied = run_tcp_daemon_server_with_options(
        kernel.clone(),
        "0.0.0.0:0".parse().unwrap(),
        TcpDaemonOptions {
            auth_token: Some("secret".into()),
            ..TcpDaemonOptions::default()
        },
        CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(&denied, RuntimeError::PolicyDenied(m) if m.contains("unencrypted")),
        "{denied:?}"
    );

    let cancel = CancellationToken::new();
    let server = tokio::spawn({
        let cancel = cancel.clone();
        async move {
            run_tcp_daemon_server_with_options(
                kernel,
                "0.0.0.0:0".parse().unwrap(),
                TcpDaemonOptions {
                    auth_token: Some("secret".into()),
                    allow_cleartext_remote: true,
                    token_file: None,
                },
                cancel,
            )
            .await
        }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!server.is_finished(), "the opted-in bind must keep serving");
    cancel.cancel();
    server.await.unwrap().unwrap();
}

// I5: the client keeps its event stream across a daemon restart.

#[tokio::test]
async fn the_event_stream_reconnects_after_the_daemon_restarts() {
    let dir = tempdir().unwrap();
    let kernel: Arc<dyn KernelService> = scripted_kernel(dir.path(), quick_turns(80));
    let session = kernel.create_session("restart".into()).await.unwrap();
    let addr = free_addr();
    let start = |cancel: CancellationToken| {
        let kernel = kernel.clone();
        tokio::spawn(async move {
            run_tcp_daemon_server_with_options(
                kernel,
                addr,
                TcpDaemonOptions {
                    auth_token: Some("restart-token".into()),
                    ..TcpDaemonOptions::default()
                },
                cancel,
            )
            .await
        })
    };
    let first_cancel = CancellationToken::new();
    let first = start(first_cancel.clone());
    wait_for_port(addr).await;
    let remote = RemoteKernel::connect_tcp(&addr.to_string(), Some("restart-token".into()))
        .await
        .unwrap();
    let mut events = remote.subscribe();

    first_cancel.cancel();
    first.await.unwrap().unwrap();
    // Releasing the port lets another test's `free_addr` probe take it for a moment, so the
    // restart retries the bind until the port is ours again.
    let mut attempts = 0;
    let (second_cancel, second) = loop {
        let cancel = CancellationToken::new();
        let server = start(cancel.clone());
        tokio::time::sleep(Duration::from_millis(50)).await;
        if !server.is_finished() {
            break (cancel, server);
        }
        let err = server.await.unwrap().unwrap_err().to_string();
        attempts += 1;
        assert!(
            err.contains("Address already in use") && attempts < 100,
            "the restarted daemon must bind: {err}"
        );
    };
    wait_for_port(addr).await;

    // Events created after the restart must still reach the client.
    let mut seen = false;
    for _ in 0..60 {
        kernel
            .submit_turn(session.id, "again".into(), CancellationToken::new(), None)
            .await
            .unwrap();
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(250), events.recv()).await
            && matches!(ev.kind, EventKind::TurnStarted { .. })
        {
            seen = true;
            break;
        }
    }
    assert!(seen, "the event subscription must come back by itself");
    second_cancel.cancel();
    second.await.unwrap().unwrap();
}

// I19: a cancel that races turn registration still cancels the turn.

#[tokio::test]
async fn cancel_sent_right_away_still_stops_the_turn() {
    let dir = tempdir().unwrap();
    let (kernel, _started, dropped) = hanging_kernel(dir.path());
    let cancel = CancellationToken::new();
    let remote = RemoteKernel::connect_in_memory(kernel.clone(), cancel.clone())
        .await
        .unwrap();
    let session = remote.create_session("race".into()).await.unwrap();
    for _ in 0..5 {
        let turn_cancel = CancellationToken::new();
        let fut = remote.submit_turn(session.id, "go".into(), turn_cancel.clone(), None);
        turn_cancel.cancel();
        let reason = tokio::time::timeout(Duration::from_secs(10), fut)
            .await
            .expect("an immediate cancel must not be lost")
            .unwrap();
        assert_eq!(reason, FinishReason::Cancelled);
    }
    let _ = dropped;
}

// A client can stop the workers of a chat that has no turn of its own running.

#[tokio::test]
async fn a_client_can_stop_the_workers_of_an_idle_chat() {
    let dir = tempdir().unwrap();
    let (kernel, started, dropped) = hanging_kernel(dir.path());
    let remote = Arc::new(
        RemoteKernel::connect_in_memory(kernel.clone(), CancellationToken::new())
            .await
            .unwrap(),
    );
    let parent = remote.create_session("parent".into()).await.unwrap();
    assert_eq!(
        remote.cancel_session_workers(parent.id).await,
        0,
        "no worker, nothing to stop"
    );

    let delegation = {
        let remote = Arc::clone(&remote);
        let id = parent.id;
        tokio::spawn(async move {
            remote
                .delegate_subagent(
                    id,
                    "default".into(),
                    "wait forever".into(),
                    CancellationToken::new(),
                )
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(10), started.notified())
        .await
        .expect("the worker must start");

    assert_eq!(remote.cancel_session_workers(parent.id).await, 1);
    tokio::time::timeout(Duration::from_secs(10), delegation)
        .await
        .expect("the delegation must end once its worker is stopped")
        .unwrap()
        .ok();
    assert!(
        dropped.load(Ordering::SeqCst),
        "the worker's model request must be dropped"
    );
}

// I8: a client that disconnects stops every kind of long request, not only prompts.

#[tokio::test]
async fn disconnecting_stops_a_delegation_the_client_started() {
    let dir = tempdir().unwrap();
    let (kernel, started, dropped) = hanging_kernel(dir.path());
    let session = kernel.create_session("parent".into()).await.unwrap();
    let (client, server) = tokio::io::duplex(1024 * 1024);
    let daemon = tokio::spawn(epicradle_runtime::ipc::handle_ipc_stream(
        kernel.clone(),
        server,
        CancellationToken::new(),
    ));
    let (read_half, mut write_half) = tokio::io::split(client);
    let request = json!({
        "id": 1,
        "method": "session/delegate",
        "params": { "session_id": session.id.to_string(), "task": "wait forever" },
    });
    write_half
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), started.notified())
        .await
        .expect("the delegation must start");

    drop(write_half);
    drop(read_half);
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .expect("the daemon must stop serving a client that left")
        .unwrap()
        .ok();
    assert!(
        dropped.load(Ordering::SeqCst),
        "the abandoned delegation must be cancelled"
    );
}

// I20 and I21: subscribers that leave are noticed, and a subscription can be narrowed.

#[tokio::test]
async fn a_subscriber_that_leaves_is_noticed_without_any_event() {
    let dir = tempdir().unwrap();
    let kernel: Arc<dyn KernelService> = scripted_kernel(dir.path(), vec![]);
    let (client, server) = tokio::io::duplex(64 * 1024);
    let daemon = tokio::spawn(epicradle_runtime::ipc::handle_ipc_stream(
        kernel,
        server,
        CancellationToken::new(),
    ));
    let (read_half, mut write_half) = tokio::io::split(client);
    write_half
        .write_all(b"{\"id\":1,\"method\":\"events/subscribe\",\"params\":{}}\n")
        .await
        .unwrap();
    let mut reader = BufReader::new(read_half);
    let ack = read_json_line(&mut reader).await;
    assert_eq!(ack["result"]["subscribed"], true);

    drop(write_half);
    drop(reader);
    tokio::time::timeout(Duration::from_secs(5), daemon)
        .await
        .expect("a departed subscriber must free its handler even when no event fires")
        .unwrap()
        .ok();
}

#[tokio::test]
async fn a_subscription_can_be_limited_to_one_session() {
    let dir = tempdir().unwrap();
    let kernel: Arc<dyn KernelService> = scripted_kernel(dir.path(), quick_turns(2));
    let chosen = kernel.create_session("chosen".into()).await.unwrap();
    let other = kernel.create_session("other".into()).await.unwrap();
    let (client, server) = tokio::io::duplex(1024 * 1024);
    tokio::spawn(epicradle_runtime::ipc::handle_ipc_stream(
        kernel.clone(),
        server,
        CancellationToken::new(),
    ));
    let (read_half, mut write_half) = tokio::io::split(client);
    let request = json!({
        "id": 1,
        "method": "events/subscribe",
        "params": { "session_id": chosen.id.to_string() },
    });
    write_half
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    let mut reader = BufReader::new(read_half);
    assert_eq!(
        read_json_line(&mut reader).await["result"]["subscribed"],
        true
    );

    // The other session's turn comes first; only the chosen session's events may arrive.
    for id in [other.id, chosen.id] {
        kernel
            .submit_turn(id, "go".into(), CancellationToken::new(), None)
            .await
            .unwrap();
    }
    let mut seen = Vec::new();
    while let Ok(Ok(line)) = tokio::time::timeout(Duration::from_millis(500), async {
        let mut line = String::new();
        reader.read_line(&mut line).await.map(|_| line)
    })
    .await
    {
        if line.is_empty() {
            break;
        }
        let ev: Value = serde_json::from_str(line.trim()).unwrap();
        seen.push(ev["event"]["session_id"].as_str().unwrap().to_owned());
    }
    assert!(!seen.is_empty(), "the chosen session's events must arrive");
    assert!(
        seen.iter().all(|sid| *sid == chosen.id.to_string()),
        "events of other sessions leaked through: {seen:?}"
    );
}

// I17: errors carry a stable code next to the text.

#[tokio::test]
async fn daemon_errors_carry_a_stable_code() {
    let dir = tempdir().unwrap();
    let kernel: Arc<dyn KernelService> = scripted_kernel(dir.path(), vec![]);
    let (client, server) = tokio::io::duplex(64 * 1024);
    tokio::spawn(epicradle_runtime::ipc::handle_ipc_stream(
        kernel,
        server,
        CancellationToken::new(),
    ));
    let (read_half, mut write_half) = tokio::io::split(client);
    let mut reader = BufReader::new(read_half);
    for (request, code) in [
        (
            r#"{"id":1,"method":"no/such","params":{}}"#,
            "method_not_found",
        ),
        (
            r#"{"id":2,"method":"session/events","params":{}}"#,
            "invalid_params",
        ),
        (r#"{"id":3,"method":"#, "parse_error"),
    ] {
        write_half
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        let reply = read_json_line(&mut reader).await;
        assert!(reply["error"].is_string(), "{reply}");
        assert_eq!(reply["error_code"], code, "{reply}");
    }
}

/// Leaves a socket file at `path` that nothing listens on, like the one a crashed daemon leaves.
///
/// A bound but never listening socket is used on purpose. `UnixListener::bind` leaves a window
/// on macOS where another test's child process inherits the listening descriptor, and the
/// inherited copy keeps the "stale" socket answering connections.
fn make_stale_socket(path: &std::path::Path) {
    use nix::sys::socket::{AddressFamily, SockFlag, SockType, UnixAddr, bind, socket};
    let fd = socket(
        AddressFamily::Unix,
        SockType::Stream,
        SockFlag::empty(),
        None,
    )
    .unwrap();
    bind(
        std::os::fd::AsRawFd::as_raw_fd(&fd),
        &UnixAddr::new(path).unwrap(),
    )
    .unwrap();
}

// I9: unix socket startup.

#[tokio::test]
async fn a_second_daemon_does_not_steal_a_live_socket() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempdir().unwrap();
    let kernel: Arc<dyn KernelService> = scripted_kernel(dir.path(), vec![]);
    let sock = dir.path().join("epicradle.sock");

    // A stale socket file from a crashed daemon is replaced.
    make_stale_socket(&sock);
    assert!(sock.exists());

    let cancel = CancellationToken::new();
    let first = tokio::spawn({
        let (kernel, sock, cancel) = (kernel.clone(), sock.clone(), cancel.clone());
        async move { run_daemon_server(kernel, &sock, cancel).await }
    });
    let mut up = false;
    for _ in 0..100 {
        if tokio::net::UnixStream::connect(&sock).await.is_ok() {
            up = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(up, "the daemon must replace a stale socket");
    assert_eq!(
        std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let second = run_daemon_server(kernel.clone(), &sock, CancellationToken::new()).await;
    assert!(
        second.is_err(),
        "a live daemon's socket must not be unlinked"
    );
    RemoteKernel::connect(&sock)
        .await
        .expect("the first daemon must still answer");

    cancel.cancel();
    first.await.unwrap().unwrap();
    assert!(!sock.exists(), "the socket is removed on shutdown");
}

// I10: shutdown waits for handlers.

#[tokio::test]
async fn shutdown_waits_for_running_handlers() {
    let dir = tempdir().unwrap();
    let (kernel, started, dropped) = hanging_kernel(dir.path());
    let session = kernel.create_session("busy".into()).await.unwrap();
    let sock = dir.path().join("d.sock");
    let cancel = CancellationToken::new();
    let server = tokio::spawn({
        let (kernel, sock, cancel) = (kernel.clone(), sock.clone(), cancel.clone());
        async move { run_daemon_server(kernel, &sock, cancel).await }
    });
    let mut stream = loop {
        match tokio::net::UnixStream::connect(&sock).await {
            Ok(s) => break s,
            Err(_) => tokio::time::sleep(Duration::from_millis(25)).await,
        }
    };
    let request = json!({
        "id": 1,
        "method": "session/prompt",
        "params": { "session_id": session.id.to_string(), "prompt": "hang" },
    });
    stream
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), started.notified())
        .await
        .expect("the turn must start");

    cancel.cancel();
    server.await.unwrap().unwrap();
    assert!(
        dropped.load(Ordering::SeqCst),
        "the server must not return before its handlers have wound down"
    );
    let mut rest = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut rest)).await;
}

// I18: run_eval must not panic on a current-thread runtime.

#[tokio::test]
async fn run_eval_over_ipc_works_on_a_current_thread_runtime() {
    let dir = tempdir().unwrap();
    let kernel: Arc<dyn KernelService> = scripted_kernel(dir.path(), vec![]);
    let remote = RemoteKernel::connect_in_memory(kernel, CancellationToken::new())
        .await
        .unwrap();
    let report = remote.run_eval();
    assert!(
        report.total > 0,
        "the eval report must come back: {report:?}"
    );
}
