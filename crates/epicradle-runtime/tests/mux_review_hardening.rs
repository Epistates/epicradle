//! Review fixes for the shared daemon connection: abandoned calls, control methods that are
//! never starved, and a daemon error that cannot name its request.
#![cfg(unix)]

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use epicradle_harness::load_workspace_harness;
use epicradle_runtime::{
    ApprovalMode, KernelConfig, KernelService, LlmProvider, LocalKernel, ProviderRequest,
    ProviderStream, RemoteKernel, RuntimeError, ToolRegistry, handle_ipc_mux_stream,
    run_daemon_server,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::{BudgetLimits, UsageMetrics};
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio_util::sync::CancellationToken;

/// A provider that never answers. Each request that reaches it counts as a started turn.
struct HangingProvider {
    started: Arc<AtomicUsize>,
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
        self.started.fetch_add(1, Ordering::SeqCst);
        Box::pin(std::future::pending())
    }
}

fn hanging_kernel(dir: &Path) -> (Arc<LocalKernel>, Arc<AtomicUsize>) {
    let started = Arc::new(AtomicUsize::new(0));
    let kernel = Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: dir.to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AutoApproveAll,
            max_tokens: 2048,
        },
        EventStore::open_in_memory().unwrap(),
        CasStore::open(dir.join(".cas")).unwrap(),
        Arc::new(HangingProvider {
            started: started.clone(),
        }),
        ToolRegistry::with_builtins(),
        load_workspace_harness(dir).unwrap(),
    ));
    (kernel, started)
}

async fn until(what: &str, mut ready: impl FnMut() -> bool) {
    for _ in 0..400 {
        if ready() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for {what}");
}

async fn unix_daemon(
    kernel: Arc<LocalKernel>,
    sock: &Path,
) -> (CancellationToken, tokio::task::JoinHandle<()>) {
    let cancel = CancellationToken::new();
    let server = tokio::spawn({
        let (cancel, sock) = (cancel.clone(), sock.to_owned());
        async move {
            let kernel: Arc<dyn KernelService> = kernel;
            if let Err(err) = run_daemon_server(kernel, &sock, cancel).await {
                eprintln!("daemon failed: {err}");
            }
        }
    });
    for _ in 0..200 {
        if UnixStream::connect(sock).await.is_ok() {
            return (cancel, server);
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("daemon did not start");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dropping_a_turn_future_cancels_the_daemon_turn_and_frees_the_session() {
    let dir = tempdir().unwrap();
    let (kernel, started) = hanging_kernel(dir.path());
    let sock = dir.path().join("d.sock");
    let (cancel, _server) = unix_daemon(kernel.clone(), &sock).await;
    let remote = RemoteKernel::connect(&sock).await.unwrap();
    let session = remote.create_session("drop".into()).await.unwrap().id;
    let alive = || {
        tokio::runtime::Handle::current()
            .metrics()
            .num_alive_tasks()
    };

    // Let the connection settle, then count the tasks that exist without a turn.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let baseline = alive();

    let (approval_tx, _approval_rx) = tokio::sync::mpsc::channel(4);
    {
        let turn = remote.submit_turn(
            session,
            "first".into(),
            CancellationToken::new(),
            Some(approval_tx),
        );
        // Abandon the call once the daemon is inside the turn, as a caller that gives up would.
        tokio::select! {
            res = turn => panic!("the hanging turn ended: {res:?}"),
            () = until("the first turn", || started.load(Ordering::SeqCst) == 1) => {}
        }
    }

    // The abandoned turn is cancelled on the daemon, so the session takes a new prompt. The
    // old turn needs a moment to unwind, so a prompt right behind the drop may see a conflict.
    let mut accepted = false;
    for _ in 0..40 {
        tokio::select! {
            res = remote.submit_turn(session, "second".into(), CancellationToken::new(), None) => {
                match res {
                    Err(err) if err.to_string().contains("already has an active turn") => {}
                    other => panic!("unexpected result: {other:?}"),
                }
            }
            () = until("the second turn", || started.load(Ordering::SeqCst) == 2) => {
                accepted = true;
            }
        }
        if accepted {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(accepted, "the abandoned turn is still running");

    // Helper tasks (approval bridge, cancel forwarder, cancel requests) end with the calls.
    let mut settled = false;
    for _ in 0..200 {
        if alive() <= baseline {
            settled = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(settled, "helper tasks leaked: {} > {baseline}", alive());
    cancel.cancel();
}

/// Switches a raw Unix connection to the multiplexed protocol and returns its two halves.
async fn raw_mux(
    sock: &Path,
) -> (
    BufReader<tokio::io::ReadHalf<UnixStream>>,
    tokio::io::WriteHalf<UnixStream>,
) {
    let stream = UnixStream::connect(sock).await.unwrap();
    let (read, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read);
    write
        .write_all(b"{\"id\":1,\"method\":\"daemon/mux\",\"params\":{}}\n")
        .await
        .unwrap();
    assert_eq!(read_json(&mut read).await["result"]["mux"], true);
    (read, write)
}

async fn read_json<R: AsyncBufReadExt + Unpin>(reader: &mut R) -> Value {
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(10), reader.read_line(&mut line))
        .await
        .expect("daemon should answer")
        .unwrap();
    serde_json::from_str(line.trim()).unwrap_or_else(|e| panic!("bad line `{line}`: {e}"))
}

async fn send(write: &mut tokio::io::WriteHalf<UnixStream>, value: Value) {
    write
        .write_all(format!("{value}\n").as_bytes())
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_approve_and_ping_still_work_when_the_connection_is_full_of_long_calls() {
    let dir = tempdir().unwrap();
    let (kernel, started) = hanging_kernel(dir.path());
    let sock = dir.path().join("d.sock");
    let (cancel, _server) = unix_daemon(kernel.clone(), &sock).await;

    let mut sessions = Vec::new();
    for i in 0..64 {
        sessions.push(kernel.create_session(format!("s{i}")).await.unwrap().id);
    }
    let (mut read, mut write) = raw_mux(&sock).await;
    for (i, sid) in sessions.iter().enumerate() {
        send(
            &mut write,
            json!({ "id": 100 + i, "method": "session/prompt",
                    "params": { "session_id": sid.to_string(), "prompt": "go" } }),
        )
        .await;
    }
    until("64 turns to start", || started.load(Ordering::SeqCst) == 64).await;

    // The 65th long call is refused, as before.
    let extra = kernel.create_session("extra".into()).await.unwrap().id;
    send(
        &mut write,
        json!({ "id": 900, "method": "session/prompt",
                "params": { "session_id": extra.to_string(), "prompt": "go" } }),
    )
    .await;
    let busy = read_json(&mut read).await;
    assert_eq!(busy["id"], 900);
    assert_eq!(busy["error_code"], "busy", "{busy}");

    // Control methods are not.
    send(
        &mut write,
        json!({ "id": 901, "method": "daemon/ping", "params": {} }),
    )
    .await;
    let pong = read_json(&mut read).await;
    assert_eq!(pong["id"], 901);
    assert_eq!(pong["result"]["pong"], true, "{pong}");

    send(
        &mut write,
        json!({ "id": 902, "method": "session/cancel",
                "params": { "session_id": sessions[0].to_string() } }),
    )
    .await;
    let mut cancelled = None;
    for _ in 0..5 {
        let line = read_json(&mut read).await;
        if line["id"] == 902 {
            cancelled = Some(line);
            break;
        }
    }
    let cancelled = cancelled.expect("cancel got no reply");
    assert_eq!(cancelled["result"]["cancelled"], true, "{cancelled}");
    cancel.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_error_reply_without_an_id_fails_waiting_calls_and_the_next_call_reconnects() {
    let dir = tempdir().unwrap();
    let (kernel, started) = hanging_kernel(dir.path());
    let connects = Arc::new(AtomicUsize::new(0));
    // The most recent connection's hook for injecting a daemon line the client cannot match.
    let inject: Arc<std::sync::Mutex<Option<tokio::sync::mpsc::Sender<()>>>> =
        Arc::new(std::sync::Mutex::new(None));

    let remote = RemoteKernel::connect_with_stream_factory({
        let (kernel, connects, inject) = (kernel.clone(), connects.clone(), inject.clone());
        move || {
            connects.fetch_add(1, Ordering::SeqCst);
            let kernel: Arc<dyn KernelService> = kernel.clone();
            let inject = inject.clone();
            async move {
                let (client, client_side) = tokio::io::duplex(64 * 1024);
                let (daemon, daemon_side) = tokio::io::duplex(64 * 1024);
                tokio::spawn(async move {
                    let _ =
                        handle_ipc_mux_stream(kernel, daemon_side, CancellationToken::new()).await;
                });
                let (mut from_daemon, mut to_daemon) = tokio::io::split(daemon);
                let (mut client_read, mut client_write) = tokio::io::split(client_side);
                tokio::spawn(async move {
                    let _ = tokio::io::copy(&mut client_read, &mut to_daemon).await;
                });
                let (tx, mut rx) = tokio::sync::mpsc::channel::<()>(1);
                *inject.lock().unwrap() = Some(tx);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    loop {
                        tokio::select! {
                            read = tokio::io::AsyncReadExt::read(&mut from_daemon, &mut buf) => {
                                match read {
                                    Ok(n) if n > 0 => {
                                        if client_write.write_all(&buf[..n]).await.is_err() {
                                            break;
                                        }
                                    }
                                    _ => break,
                                }
                            }
                            Some(()) = rx.recv() => {
                                let line = b"{\"id\":null,\"error\":\"parse error: bad\",\"error_code\":\"parse_error\"}\n";
                                if client_write.write_all(line).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                });
                Ok::<_, RuntimeError>(client)
            }
        }
    })
    .await
    .unwrap();
    let remote = Arc::new(remote);
    let session = remote.create_session("null-id".into()).await.unwrap().id;
    assert_eq!(connects.load(Ordering::SeqCst), 1);

    let waiting = tokio::spawn({
        let remote = remote.clone();
        async move {
            remote
                .submit_turn(session, "go".into(), CancellationToken::new(), None)
                .await
        }
    });
    until("the turn to start", || started.load(Ordering::SeqCst) == 1).await;
    let tx = inject.lock().unwrap().clone().unwrap();
    tx.send(()).await.unwrap();

    let res = tokio::time::timeout(Duration::from_secs(5), waiting)
        .await
        .expect("a waiting call must fail fast")
        .unwrap();
    assert!(matches!(res, Err(RuntimeError::Transport(_))), "{res:?}");

    // The next call opens a new connection.
    until("a new connection", || connects.load(Ordering::SeqCst) >= 2).await;
    remote.create_session("after".into()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelling_a_request_by_id_ends_that_turn_and_never_a_newer_one() {
    let dir = tempdir().unwrap();
    let (kernel, started) = hanging_kernel(dir.path());
    let sock = dir.path().join("d.sock");
    let (cancel, _server) = unix_daemon(kernel.clone(), &sock).await;
    let session = kernel.create_session("by-id".into()).await.unwrap().id;
    let (mut read, mut write) = raw_mux(&sock).await;
    let prompt = |id: u64| {
        json!({ "id": id, "method": "session/prompt",
                "params": { "session_id": session.to_string(), "prompt": "go" } })
    };

    send(&mut write, prompt(5)).await;
    until("the first turn", || started.load(Ordering::SeqCst) == 1).await;
    send(
        &mut write,
        json!({ "id": 6, "method": "daemon/cancel_request", "params": { "id": 5 } }),
    )
    .await;
    // Both the cancel's answer and the cancelled turn's own reply arrive, in either order.
    let mut cancel_answer = None;
    let mut turn_reply = None;
    while cancel_answer.is_none() || turn_reply.is_none() {
        let line = read_json(&mut read).await;
        match line["id"].as_u64() {
            Some(6) => cancel_answer = Some(line),
            Some(5) => turn_reply = Some(line),
            _ => panic!("unexpected line: {line}"),
        }
    }
    assert_eq!(cancel_answer.unwrap()["result"]["cancelled"], true);
    // The turn ended and released the session, so a new prompt is accepted at once.
    send(&mut write, prompt(7)).await;
    until("the second turn", || started.load(Ordering::SeqCst) == 2).await;

    // A late cancel for the finished request 5 finds nothing and leaves turn 7 alone.
    send(
        &mut write,
        json!({ "id": 8, "method": "daemon/cancel_request", "params": { "id": 5 } }),
    )
    .await;
    let stale = read_json(&mut read).await;
    assert_eq!(stale["id"], 8);
    assert_eq!(stale["result"]["cancelled"], false, "{stale}");
    // Turn 7 is still running: a session cancel finds it.
    send(
        &mut write,
        json!({ "id": 9, "method": "session/cancel",
                "params": { "session_id": session.to_string() } }),
    )
    .await;
    let found = read_json(&mut read).await;
    assert_eq!(found["id"], 9);
    assert_eq!(found["result"]["cancelled"], true, "{found}");
    cancel.cancel();
}
