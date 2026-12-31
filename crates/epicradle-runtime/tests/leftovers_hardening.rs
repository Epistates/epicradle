//! A new client that meets a daemon older than itself fails at once with advice, and does not
//! retry.
#![cfg(unix)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use epicradle_runtime::{RemoteKernel, RuntimeError};
use serde_json::Value;
use tempfile::tempdir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

/// Serves `reply` to the first line of every connection, as an older daemon would answer a
/// method it does not know, and counts the connections.
fn fake_daemon(
    dir: &std::path::Path,
    reply: &'static str,
) -> (std::path::PathBuf, Arc<AtomicUsize>) {
    let path = dir.join("old.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let connections = Arc::new(AtomicUsize::new(0));
    let counter = connections.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            counter.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                let mut lines = BufReader::new(read).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let request: Value = serde_json::from_str(&line).unwrap();
                    assert_eq!(request["method"], "daemon/mux");
                    write.write_all(reply.as_bytes()).await.unwrap();
                    write.write_all(b"\n").await.unwrap();
                }
            });
        }
    });
    (path, connections)
}

async fn assert_incompatible(reply: &'static str) {
    let dir = tempdir().unwrap();
    let (path, connections) = fake_daemon(dir.path(), reply);
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(Duration::from_secs(5), RemoteKernel::connect(&path))
        .await
        .expect("connecting must not hang");
    let Err(RuntimeError::IncompatibleDaemon(advice)) = result else {
        panic!("expected IncompatibleDaemon for {reply}");
    };
    assert!(advice.contains("older than this client"), "{advice}");
    assert!(advice.contains("epicradle daemon"), "{advice}");
    assert!(started.elapsed() < Duration::from_secs(2));
    // No reconnect loop: nothing asks again.
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(connections.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_daemon_that_does_not_know_mux_is_reported_as_older() {
    assert_incompatible(
        r#"{"id":1,"error":"unknown daemon method `daemon/mux`","error_code":"method_not_found"}"#,
    )
    .await;
}

#[tokio::test]
async fn a_daemon_before_error_codes_is_reported_the_same_way() {
    assert_incompatible(r#"{"id":1,"error":"unknown daemon method `daemon/mux`"}"#).await;
}

#[tokio::test]
async fn a_daemon_with_a_lower_protocol_number_is_reported_as_older() {
    assert_incompatible(r#"{"id":1,"result":{"mux":true,"protocol":0}}"#).await;
}
