//! Unix-socket and TCP clients share one persistent multiplexed connection (audit I16).
#![cfg(unix)]

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use epicradle_harness::load_workspace_harness;
use epicradle_runtime::{
    ApprovalMode, KernelConfig, KernelService, LocalKernel, MockProvider, RemoteKernel,
    TcpDaemonOptions, ToolRegistry, run_daemon_server, run_tcp_daemon_server_with_options,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::BudgetLimits;
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UnixListener, UnixStream};
use tokio_util::sync::CancellationToken;

const TOKEN: &str = "mux-token";

fn kernel(dir: &Path) -> Arc<dyn KernelService> {
    Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: dir.to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AskAllMutating,
            max_tokens: 2048,
        },
        EventStore::open_in_memory().unwrap(),
        CasStore::open(dir.join(".cas")).unwrap(),
        Arc::new(MockProvider::scripted(vec![])),
        ToolRegistry::with_builtins(),
        load_workspace_harness(dir).unwrap(),
    ))
}

/// What a counting proxy saw between the clients and the daemon.
#[derive(Default)]
struct Seen {
    connections: AtomicUsize,
    auths: AtomicUsize,
}

impl Seen {
    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
    fn auths(&self) -> usize {
        self.auths.load(Ordering::SeqCst)
    }
}

/// Copies bytes both ways and counts `mesh/auth` handshakes on the way to the daemon.
fn pump<C, U>(client: C, upstream: U, seen: Arc<Seen>)
where
    C: AsyncRead + AsyncWrite + Send + 'static,
    U: AsyncRead + AsyncWrite + Send + 'static,
{
    let (mut client_read, mut client_write) = tokio::io::split(client);
    let (mut up_read, mut up_write) = tokio::io::split(upstream);
    tokio::spawn(async move {
        let mut buf = vec![0u8; 8192];
        while let Ok(n) = client_read.read(&mut buf).await {
            if n == 0 {
                break;
            }
            if buf[..n].windows(9).any(|w| w == b"mesh/auth") {
                seen.auths.fetch_add(1, Ordering::SeqCst);
            }
            if up_write.write_all(&buf[..n]).await.is_err() {
                break;
            }
        }
        let _ = up_write.shutdown().await;
    });
    tokio::spawn(async move {
        let _ = tokio::io::copy(&mut up_read, &mut client_write).await;
        // Like a real hop, pass the daemon's hang-up on to the client.
        let _ = client_write.shutdown().await;
    });
}

/// A TCP proxy in front of `upstream`. Its address stays the same when the daemon restarts.
async fn tcp_proxy(upstream: SocketAddr) -> (SocketAddr, Arc<Seen>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Seen::default());
    let counted = seen.clone();
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            counted.connections.fetch_add(1, Ordering::SeqCst);
            if let Ok(up) = TcpStream::connect(upstream).await {
                pump(client, up, counted.clone());
            }
        }
    });
    (addr, seen)
}

fn unix_proxy(listen: PathBuf, upstream: PathBuf) -> Arc<Seen> {
    let listener = UnixListener::bind(listen).unwrap();
    let seen = Arc::new(Seen::default());
    let counted = seen.clone();
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            counted.connections.fetch_add(1, Ordering::SeqCst);
            if let Ok(up) = UnixStream::connect(&upstream).await {
                pump(client, up, counted.clone());
            }
        }
    });
    seen
}

fn free_addr() -> SocketAddr {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
}

type Server = tokio::task::JoinHandle<Result<(), epicradle_runtime::RuntimeError>>;

/// Starts a TCP daemon, retrying the bind while another test's port probe still holds the port.
async fn start_tcp(
    kernel: &Arc<dyn KernelService>,
    addr: SocketAddr,
    token: &str,
) -> (CancellationToken, Server) {
    for _ in 0..100 {
        let cancel = CancellationToken::new();
        let server = tokio::spawn({
            let (kernel, cancel, token) = (kernel.clone(), cancel.clone(), token.to_owned());
            async move {
                run_tcp_daemon_server_with_options(
                    kernel,
                    addr,
                    TcpDaemonOptions {
                        auth_token: Some(token),
                        ..TcpDaemonOptions::default()
                    },
                    cancel,
                )
                .await
            }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        if !server.is_finished() {
            return (cancel, server);
        }
        let err = server.await.unwrap().unwrap_err().to_string();
        assert!(err.contains("Address already in use"), "{err}");
    }
    panic!("could not bind {addr}");
}

fn start_unix(kernel: &Arc<dyn KernelService>, sock: &Path) -> (CancellationToken, Server) {
    let cancel = CancellationToken::new();
    let server = tokio::spawn({
        let (kernel, cancel, sock) = (kernel.clone(), cancel.clone(), sock.to_owned());
        async move { run_daemon_server(kernel, &sock, cancel).await }
    });
    (cancel, server)
}

async fn wait_for_unix(sock: &Path) {
    for _ in 0..200 {
        if UnixStream::connect(sock).await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("nothing listening on {}", sock.display());
}

async fn wait_for_tcp(addr: SocketAddr) {
    for _ in 0..200 {
        if TcpStream::connect(addr).await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("nothing listening on {addr}");
}

/// Sequential and concurrent calls, each checked against its own reply.
async fn exercise(remote: &Arc<RemoteKernel>) {
    for i in 0..20 {
        let title = format!("seq-{i}");
        assert_eq!(
            remote.create_session(title.clone()).await.unwrap().title,
            title
        );
    }
    let mut calls = tokio::task::JoinSet::new();
    for i in 0..40 {
        let remote = remote.clone();
        calls.spawn(async move {
            let title = format!("par-{i}");
            let made = remote.create_session(title.clone()).await.unwrap();
            assert_eq!(made.title, title, "a reply went to the wrong caller");
            title
        });
    }
    let mut titles = Vec::new();
    while let Some(done) = calls.join_next().await {
        titles.push(done.unwrap());
    }
    assert_eq!(titles.len(), 40);
    let listed = remote.list_sessions(1000).await.unwrap();
    for i in 0..40 {
        let want = format!("par-{i}");
        assert!(listed.iter().any(|s| s.title == want), "{want} is missing");
    }
}

#[tokio::test]
async fn unix_clients_use_one_connection_for_every_call() {
    let dir = tempdir().unwrap();
    let real = dir.path().join("d.sock");
    let front = dir.path().join("front.sock");
    let k = kernel(dir.path());
    let (cancel, server) = start_unix(&k, &real);
    wait_for_unix(&real).await;
    let seen = unix_proxy(front.clone(), real);

    let remote = Arc::new(RemoteKernel::connect(&front).await.unwrap());
    exercise(&remote).await;
    assert_eq!(
        seen.connections(),
        1,
        "one connection must carry everything"
    );

    drop(remote);
    cancel.cancel();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn tcp_clients_use_one_connection_and_one_auth_handshake() {
    let dir = tempdir().unwrap();
    let k = kernel(dir.path());
    let real = free_addr();
    let (cancel, server) = start_tcp(&k, real, TOKEN).await;
    let (front, seen) = tcp_proxy(real).await;

    let remote = Arc::new(
        RemoteKernel::connect_tcp(&front.to_string(), Some(TOKEN.into()))
            .await
            .unwrap(),
    );
    exercise(&remote).await;
    assert_eq!(
        seen.connections(),
        1,
        "one connection must carry everything"
    );
    assert_eq!(seen.auths(), 1, "one handshake per connection");

    drop(remote);
    cancel.cancel();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn calls_work_again_after_a_unix_daemon_restarts() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("d.sock");
    let k = kernel(dir.path());
    let (cancel, server) = start_unix(&k, &sock);
    wait_for_unix(&sock).await;
    let remote = RemoteKernel::connect(&sock).await.unwrap();
    remote.create_session("before".into()).await.unwrap();

    cancel.cancel();
    server.await.unwrap().unwrap();
    let (cancel, server) = start_unix(&k, &sock);
    wait_for_unix(&sock).await;

    let mut answered = false;
    for _ in 0..100 {
        if remote.create_session("after".into()).await.is_ok() {
            answered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(answered, "the client must reconnect by itself");
    cancel.cancel();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn calls_work_again_after_a_tcp_daemon_restarts_with_a_new_handshake() {
    let dir = tempdir().unwrap();
    let k = kernel(dir.path());
    let real = free_addr();
    let (cancel, server) = start_tcp(&k, real, TOKEN).await;
    let (front, seen) = tcp_proxy(real).await;
    let remote = RemoteKernel::connect_tcp(&front.to_string(), Some(TOKEN.into()))
        .await
        .unwrap();
    remote.create_session("before".into()).await.unwrap();

    cancel.cancel();
    server.await.unwrap().unwrap();
    let (cancel, server) = start_tcp(&k, real, TOKEN).await;
    wait_for_tcp(real).await;

    let mut answered = false;
    for _ in 0..100 {
        if remote.create_session("after".into()).await.is_ok() {
            answered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(answered, "the client must reconnect by itself");
    assert_eq!(seen.auths(), 2, "a new connection authenticates once");
    cancel.cancel();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_connection_that_fails_auth_backs_off_instead_of_spinning() {
    let dir = tempdir().unwrap();
    let k = kernel(dir.path());
    let real = free_addr();
    let (cancel, server) = start_tcp(&k, real, TOKEN).await;
    let (front, seen) = tcp_proxy(real).await;
    let remote = RemoteKernel::connect_tcp(&front.to_string(), Some(TOKEN.into()))
        .await
        .unwrap();

    // The daemon comes back with another token, so every reconnect is refused. Count the
    // attempts while it is down and after it is back: backoff doubles from 250ms, so 4s
    // allows about five, where a spinning client would make hundreds.
    let before = seen.connections();
    cancel.cancel();
    server.await.unwrap().unwrap();
    let (cancel, server) = start_tcp(&k, real, "a-different-token").await;
    tokio::time::sleep(Duration::from_millis(4000)).await;
    let attempts = seen.connections() - before;
    assert!(attempts >= 2, "the client should keep trying: {attempts}");
    assert!(
        attempts <= 8,
        "{attempts} reconnects in 4s: backoff is not applied"
    );
    // A direct call fails cleanly instead of hanging.
    assert!(remote.create_session("nope".into()).await.is_err());

    cancel.cancel();
    server.await.unwrap().unwrap();
}

async fn read_json<R: AsyncBufReadExt + Unpin>(reader: &mut R) -> Value {
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(10), reader.read_line(&mut line))
        .await
        .expect("daemon should answer")
        .unwrap();
    serde_json::from_str(line.trim()).unwrap_or_else(|e| panic!("bad line `{line}`: {e}"))
}

#[tokio::test]
async fn an_old_style_unix_connection_still_serves_one_request_at_a_time() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("d.sock");
    let k = kernel(dir.path());
    k.create_session("legacy".into()).await.unwrap();
    let (cancel, server) = start_unix(&k, &sock);
    wait_for_unix(&sock).await;

    let (read, mut write) = UnixStream::connect(&sock).await.unwrap().into_split();
    let mut reader = BufReader::new(read);
    for id in 1..=2 {
        let req = json!({ "id": id, "method": "session/list", "params": { "limit": 10 } });
        write
            .write_all(format!("{req}\n").as_bytes())
            .await
            .unwrap();
        let resp = read_json(&mut reader).await;
        assert_eq!(resp["id"], id);
        assert_eq!(resp["result"][0]["title"], "legacy");
    }
    cancel.cancel();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn an_old_style_tcp_connection_authenticates_then_serves_requests() {
    let dir = tempdir().unwrap();
    let k = kernel(dir.path());
    k.create_session("legacy".into()).await.unwrap();
    let addr = free_addr();
    let (cancel, server) = start_tcp(&k, addr, TOKEN).await;

    let (read, mut write) = TcpStream::connect(addr).await.unwrap().into_split();
    let mut reader = BufReader::new(read);
    let auth = json!({ "id": 0, "method": "mesh/auth", "params": { "token": TOKEN } });
    write
        .write_all(format!("{auth}\n").as_bytes())
        .await
        .unwrap();
    assert_eq!(
        read_json(&mut reader).await["result"]["authenticated"],
        true
    );
    let req = json!({ "id": 1, "method": "session/list", "params": { "limit": 10 } });
    write
        .write_all(format!("{req}\n").as_bytes())
        .await
        .unwrap();
    assert_eq!(read_json(&mut reader).await["result"][0]["title"], "legacy");
    cancel.cancel();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn requests_sent_right_behind_daemon_mux_are_not_lost() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("d.sock");
    let k = kernel(dir.path());
    let (cancel, server) = start_unix(&k, &sock);
    wait_for_unix(&sock).await;

    let (read, mut write) = UnixStream::connect(&sock).await.unwrap().into_split();
    let mut reader = BufReader::new(read);
    // One write: the switch and two requests that follow it.
    let batch = format!(
        "{}\n{}\n{}\n",
        json!({ "id": 1, "method": "daemon/mux", "params": {} }),
        json!({ "id": 7, "method": "session/list", "params": { "limit": 5 } }),
        json!({ "id": 8, "method": "session/list", "params": { "limit": 5 } }),
    );
    write.write_all(batch.as_bytes()).await.unwrap();
    let mut ids = Vec::new();
    for _ in 0..3 {
        ids.push(read_json(&mut reader).await["id"].as_u64().unwrap());
    }
    ids.sort_unstable();
    assert_eq!(ids, vec![1, 7, 8]);
    cancel.cancel();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn daemon_mux_before_auth_is_refused_on_tcp() {
    let dir = tempdir().unwrap();
    let k = kernel(dir.path());
    let addr = free_addr();
    let (cancel, server) = start_tcp(&k, addr, TOKEN).await;

    let (read, mut write) = TcpStream::connect(addr).await.unwrap().into_split();
    let mut reader = BufReader::new(read);
    let req = json!({ "id": 1, "method": "daemon/mux", "params": {} });
    write
        .write_all(format!("{req}\n").as_bytes())
        .await
        .unwrap();
    let resp = read_json(&mut reader).await;
    assert!(resp.get("error").is_some(), "{resp}");
    assert!(resp.get("result").is_none(), "{resp}");
    let mut tail = String::new();
    assert_eq!(
        reader.read_line(&mut tail).await.unwrap(),
        0,
        "must be closed"
    );
    cancel.cancel();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn trust_updates_report_rejected_policy_and_wait_for_the_daemon() {
    let dir = tempdir().unwrap();
    let sock = dir.path().join("trust.sock");
    let local = kernel(dir.path());
    let count = local.policy_snapshot().total_policies;
    let (cancel, server) = start_unix(&local, &sock);
    wait_for_unix(&sock).await;
    let remote = RemoteKernel::connect(&sock).await.unwrap();
    let policy = dir.path().join(".epicradle/policy.cedar");
    std::fs::create_dir_all(policy.parent().unwrap()).unwrap();
    std::fs::write(&policy, "incomplete rule").unwrap();
    assert!(remote.update_workspace_trust(true).await.is_err());
    assert!(!remote.policy_snapshot().repo_trusted);
    assert!(!local.policy_snapshot().repo_trusted);
    std::fs::write(&policy, "forbid(principal, action, resource);").unwrap();
    remote.update_workspace_trust(true).await.unwrap();
    assert!(remote.policy_snapshot().repo_trusted);
    assert_eq!(local.policy_snapshot().total_policies, count + 1);
    std::fs::write(&policy, "// changed").unwrap();
    let reset = local.policy_snapshot();
    assert!(!reset.repo_trusted);
    assert_eq!(reset.total_policies, count);
    assert!(reset.trust_note.unwrap().contains("policy.cedar"));
    remote.update_workspace_trust(false).await.unwrap();
    assert!(!remote.policy_snapshot().repo_trusted);
    drop(remote);
    cancel.cancel();
    server.await.unwrap().unwrap();
}
