use std::time::Duration;

use epicradle_codeintel::{
    DiagnosticSeverity, DiagnosticsError, LspClient, build_repo_map, encode_lsp_frame,
    read_lsp_frame, run_workspace_diagnostics, try_run_workspace_diagnostics,
};
use serde_json::json;
use tokio::io::{AsyncWriteExt, BufReader};

#[tokio::test]
async fn lsp_timeout_mid_frame_poisons_the_client() {
    let (client_stream, server_stream) = tokio::io::duplex(8192);
    let (c_read, c_write) = tokio::io::split(client_stream);
    let (s_read, mut s_write) = tokio::io::split(server_stream);
    tokio::spawn(async move {
        let mut reader = BufReader::new(s_read);
        let _ = read_lsp_frame(&mut reader).await;
        // Send a header and half a body, then stall.
        s_write
            .write_all(b"Content-Length: 100\r\n\r\n{\"jsonrpc\":")
            .await
            .unwrap();
        s_write.flush().await.unwrap();
        tokio::time::sleep(Duration::from_secs(30)).await;
    });
    let client = LspClient::from_streams(BufReader::new(c_read), c_write)
        .with_timeout(Duration::from_millis(200));
    let dir = tempfile::tempdir().unwrap();
    let first = client.initialize(dir.path()).await.unwrap_err();
    assert!(first.to_string().contains("timed out"), "{first}");
    let second = client
        .hover(&dir.path().join("a.rs"), 1, 0)
        .await
        .unwrap_err();
    assert!(second.to_string().contains("out of sync"), "{second}");
}

#[tokio::test]
async fn lsp_workspace_configuration_gets_one_null_per_item() {
    let (client_stream, server_stream) = tokio::io::duplex(8192);
    let (c_read, c_write) = tokio::io::split(client_stream);
    let (s_read, mut s_write) = tokio::io::split(server_stream);
    let server = tokio::spawn(async move {
        let mut reader = BufReader::new(s_read);
        let req = read_lsp_frame(&mut reader).await.unwrap().unwrap();
        let id = req["id"].as_u64().unwrap();
        let ask = encode_lsp_frame(&json!({
            "jsonrpc": "2.0", "id": 99, "method": "workspace/configuration",
            "params": { "items": [{"section": "a"}, {"section": "b"}, {"section": "c"}] }
        }));
        s_write.write_all(&ask).await.unwrap();
        let ack = read_lsp_frame(&mut reader).await.unwrap().unwrap();
        assert_eq!(ack["id"], 99);
        let done = encode_lsp_frame(&json!({"jsonrpc":"2.0","id":id,"result":{}}));
        s_write.write_all(&done).await.unwrap();
        s_write.flush().await.unwrap();
        let _ = read_lsp_frame(&mut reader).await;
        ack["result"].clone()
    });
    let client = LspClient::from_streams(BufReader::new(c_read), c_write);
    let dir = tempfile::tempdir().unwrap();
    client.initialize(dir.path()).await.unwrap();
    assert_eq!(server.await.unwrap(), json!([null, null, null]));
}

#[test]
fn repo_map_is_deterministic_and_reports_nothing_omitted_when_small() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..12 {
        let body = format!(
            "pub fn item_{i}() {{ item_{}(); item_{}(); }}\n",
            (i + 1) % 12,
            (i + 5) % 12
        );
        std::fs::write(dir.path().join(format!("m{i}.rs")), body).unwrap();
    }
    let a = build_repo_map(dir.path(), 2000, None).unwrap();
    for _ in 0..5 {
        let b = build_repo_map(dir.path(), 2000, None).unwrap();
        assert_eq!(a, b);
    }
    assert!(!a.summary.contains("not indexed"));
}

#[tokio::test]
async fn missing_cargo_manifest_is_not_a_failure() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        try_run_workspace_diagnostics(dir.path()).await,
        Ok(Vec::new())
    );
}

#[tokio::test]
async fn broken_cargo_run_is_an_error_not_no_errors() {
    let dir = tempfile::tempdir().unwrap();
    // A manifest that cargo cannot parse: cargo fails without any compiler message.
    std::fs::write(dir.path().join("Cargo.toml"), "this is not toml [[[").unwrap();
    let result = try_run_workspace_diagnostics(dir.path()).await;
    assert!(
        matches!(
            result,
            Err(DiagnosticsError::Failed(_) | DiagnosticsError::Sandbox(_))
        ),
        "{result:?}"
    );
    let list = run_workspace_diagnostics(dir.path()).await;
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].severity, DiagnosticSeverity::Error);
}
