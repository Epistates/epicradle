use std::fs;

use epicradle_codeintel::{
    DiagnosticSeverity, LspClient, SymbolKind, build_repo_map, encode_lsp_frame,
    extract_file_symbols, parse_cargo_diagnostics, read_lsp_frame,
};
use pretty_assertions::assert_eq;
use tempfile::tempdir;

#[test]
fn extracts_symbols_across_rust_typescript_and_python() {
    let rust = "
        use crate::core::Kernel;
        pub struct Engine { id: u64 }
        pub async fn execute_plan(k: &Kernel) -> bool { true }
        impl Engine { pub fn new() -> Self { Self { id: 0 } } }
    ";
    let rs = extract_file_symbols("src/engine.rs", rust);
    assert_eq!(rs.language, "rust");
    assert_eq!(rs.imports, vec!["crate::core::Kernel"]);
    assert!(
        rs.symbols
            .iter()
            .any(|s| s.name == "Engine" && s.kind == SymbolKind::Struct)
    );
    assert!(
        rs.symbols
            .iter()
            .any(|s| s.name == "execute_plan" && s.is_public)
    );

    let ts = r#"
        import { Client } from "./client";
        export interface PolicySpec { name: string }
        export async function evaluatePolicy(c: Client): Promise<void> {}
    "#;
    let ts_syms = extract_file_symbols("src/policy.ts", ts);
    assert_eq!(ts_syms.language, "typescript");
    assert_eq!(ts_syms.imports, vec!["./client"]);
    assert!(ts_syms.symbols.iter().any(|s| s.name == "PolicySpec"));
    assert!(ts_syms.symbols.iter().any(|s| s.name == "evaluatePolicy"));

    let py = "from .helpers import clamp\nclass Runner:\n    pass\ndef run_all():\n    return 1\n";
    let py_syms = extract_file_symbols("app/runner.py", py);
    assert_eq!(py_syms.language, "python");
    assert!(
        py_syms
            .symbols
            .iter()
            .any(|s| s.name == "Runner" && s.kind == SymbolKind::Class)
    );
    assert!(py_syms.symbols.iter().any(|s| s.name == "run_all"));
}

#[test]
fn pagerank_prioritizes_central_referenced_file_and_respects_budget() {
    let dir = tempdir().unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("src/core.rs"),
        "pub struct CoreLedger { pub total: usize }\npub fn record_usage() {}\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("src/worker.rs"),
        "use crate::core::CoreLedger;\npub fn run_worker(l: &CoreLedger) { crate::core::record_usage(); }\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("src/cli.rs"),
        "use crate::core::CoreLedger;\npub fn main_cli(l: &CoreLedger) {}\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("src/leaf.rs"),
        "pub fn standalone_helper() {}\n",
    )
    .unwrap();

    let map = build_repo_map(dir.path(), 500, None).unwrap();
    assert_eq!(map.files_indexed, 4);
    assert_eq!(map.ranked_files[0].path, "src/core.rs");
    assert!(map.estimated_tokens <= 500);
    assert!(map.summary.contains("src/core.rs"));
}

#[test]
fn parses_cargo_json_compiler_messages() {
    let ndjson = r#"{"reason":"compiler-artifact","target":{"name":"x"}}
{"reason":"compiler-message","message":{"code":{"code":"E0308"},"level":"error","message":"mismatched types","spans":[{"file_name":"src/lib.rs","line_start":42,"column_start":9,"is_primary":true}]}}
{"reason":"compiler-message","message":{"code":null,"level":"warning","message":"unused variable","spans":[{"file_name":"src/main.rs","line_start":12,"column_start":5,"is_primary":true}]}}
"#;
    let diags = parse_cargo_diagnostics(ndjson);
    assert_eq!(diags.len(), 2);
    assert_eq!(diags[0].severity, DiagnosticSeverity::Error);
    assert_eq!(diags[0].code.as_deref(), Some("E0308"));
    assert_eq!(diags[0].file, "src/lib.rs");
    assert_eq!(diags[0].line, 42);
    assert_eq!(diags[1].severity, DiagnosticSeverity::Warning);
}

#[tokio::test]
async fn lsp_client_handles_definition_references_and_hover_over_framed_streams() {
    use serde_json::json;
    use tokio::io::{AsyncWriteExt, BufReader};

    let (client_stream, server_stream) = tokio::io::duplex(8192);
    let (c_read, c_write) = tokio::io::split(client_stream);
    let (s_read, mut s_write) = tokio::io::split(server_stream);

    let dir = tempdir().unwrap();
    let target_file = dir.path().join("src/lib.rs");
    let target_uri = epicradle_codeintel::lsp::file_uri(&target_file);

    let server_uri = target_uri.clone();
    tokio::spawn(async move {
        let mut reader = BufReader::new(s_read);
        while let Ok(Some(msg)) = read_lsp_frame(&mut reader).await {
            let Some(id) = msg.get("id").and_then(serde_json::Value::as_u64) else {
                continue;
            };
            let method = msg
                .get("method")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let result = match method {
                "initialize" => json!({ "capabilities": { "definitionProvider": true } }),
                "textDocument/definition" => json!([{
                    "uri": server_uri,
                    "range": { "start": { "line": 4, "character": 7 }, "end": { "line": 4, "character": 15 } }
                }]),
                "textDocument/references" => json!([
                    { "uri": server_uri, "range": { "start": { "line": 4, "character": 7 }, "end": { "line": 4, "character": 15 } } },
                    { "uri": server_uri, "range": { "start": { "line": 12, "character": 4 }, "end": { "line": 12, "character": 12 } } }
                ]),
                "textDocument/hover" => json!({
                    "contents": { "kind": "markdown", "value": "```rust\npub fn demo()\n```" }
                }),
                _ => serde_json::Value::Null,
            };
            let frame = encode_lsp_frame(&json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": result
            }));
            if s_write.write_all(&frame).await.is_err() {
                break;
            }
            let _ = s_write.flush().await;
        }
    });

    let client = LspClient::from_streams(BufReader::new(c_read), c_write);
    client.initialize(dir.path()).await.unwrap();
    client
        .did_open(&target_file, "rust", "pub fn demo() {}\n")
        .await
        .unwrap();

    let defs = client
        .definition(dir.path(), &target_file, 10, 2)
        .await
        .unwrap();
    assert_eq!(defs.len(), 1);
    assert_eq!(defs[0].path, "src/lib.rs");
    assert_eq!(defs[0].line, 5);
    assert_eq!(defs[0].character, 7);

    let refs = client
        .references(dir.path(), &target_file, 5, 7)
        .await
        .unwrap();
    assert_eq!(refs.len(), 2);
    assert_eq!(refs[1].line, 13);

    let hover = client.hover(&target_file, 5, 7).await.unwrap();
    assert_eq!(hover.as_deref(), Some("```rust\npub fn demo()\n```"));
}

#[tokio::test]
async fn lsp_client_handles_server_requests_sharing_id_and_enforces_uri_boundary() {
    use serde_json::json;
    use tokio::io::{AsyncWriteExt, BufReader};

    let root = std::path::Path::new("/tmp/app");
    assert_eq!(
        epicradle_codeintel::uri_to_rel_path("file:///tmp/app/src/main%20file.rs", root),
        "src/main file.rs"
    );
    assert_eq!(
        epicradle_codeintel::uri_to_rel_path("file:///tmp/app-secret/x.rs", root),
        "/tmp/app-secret/x.rs"
    );

    let (client_stream, server_stream) = tokio::io::duplex(8192);
    let (c_read, c_write) = tokio::io::split(client_stream);
    let (s_read, mut s_write) = tokio::io::split(server_stream);

    tokio::spawn(async move {
        let mut reader = BufReader::new(s_read);
        let req = read_lsp_frame(&mut reader).await.unwrap().unwrap();
        let req_id = req["id"].as_u64().unwrap();

        let srv_req = encode_lsp_frame(&json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "workspace/configuration",
            "params": { "items": [] }
        }));
        s_write.write_all(&srv_req).await.unwrap();
        s_write.flush().await.unwrap();

        let ack = read_lsp_frame(&mut reader).await.unwrap().unwrap();
        assert_eq!(ack["id"], req_id);
        assert!(ack.get("result").is_some());

        let init_resp = encode_lsp_frame(&json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": { "capabilities": {} }
        }));
        s_write.write_all(&init_resp).await.unwrap();
        s_write.flush().await.unwrap();

        let _ = read_lsp_frame(&mut reader).await;
    });

    let dir = tempdir().unwrap();
    let client = LspClient::from_streams(BufReader::new(c_read), c_write);
    client.initialize(dir.path()).await.unwrap();
}

#[test]
fn tree_sitter_extracts_multiline_go_and_java_and_ignores_fake_strings() {
    let rust = r##"
        pub fn real_fn(
            arg_a: String,
            arg_b: usize,
        ) -> bool {
            let s = "/* not a comment\npub fn fake_in_string() {}\n";
            let r = r#"pub struct FakeStruct;"#;
            !s.is_empty() && !r.is_empty()
        }
    "##;
    let rs_syms = extract_file_symbols("src/multi.rs", rust);
    assert_eq!(rs_syms.symbols.len(), 1);
    assert_eq!(rs_syms.symbols[0].name, "real_fn");
    assert!(
        !rs_syms
            .symbols
            .iter()
            .any(|s| s.name.contains("fake") || s.name.contains("Fake"))
    );

    let ts = r"
        export const fetchUser = async (
            id: string
        ) => {
            const tpl = `export function fakeTs() {}`;
            return tpl + id;
        };
    ";
    let ts_syms = extract_file_symbols("src/user.tsx", ts);
    assert!(
        ts_syms
            .symbols
            .iter()
            .any(|s| s.name == "fetchUser" && s.kind == SymbolKind::Function)
    );
    assert!(!ts_syms.symbols.iter().any(|s| s.name == "fakeTs"));

    let go = r#"
        package server
        import (
            "context"
            "net/http"
        )
        type ServerConfig struct { Port int }
        func NewServer(ctx context.Context) *ServerConfig { return nil }
    "#;
    let go_syms = extract_file_symbols("server/main.go", go);
    assert_eq!(go_syms.language, "go");
    assert_eq!(go_syms.imports, vec!["context", "net/http"]);
    assert!(
        go_syms
            .symbols
            .iter()
            .any(|s| s.name == "ServerConfig" && s.kind == SymbolKind::Struct)
    );
    assert!(
        go_syms
            .symbols
            .iter()
            .any(|s| s.name == "NewServer" && s.is_public)
    );

    let java = r"
        package dev.epicradle;
        import java.util.List;
        public class SchedulerService {
            public void dispatchAll(List<String> jobs) {}
        }
    ";
    let java_syms = extract_file_symbols("SchedulerService.java", java);
    assert_eq!(java_syms.language, "java");
    assert_eq!(java_syms.imports, vec!["java.util.List"]);
    assert!(
        java_syms
            .symbols
            .iter()
            .any(|s| s.name == "SchedulerService" && s.kind == SymbolKind::Class && s.is_public)
    );
    assert!(
        java_syms
            .symbols
            .iter()
            .any(|s| s.name == "dispatchAll" && s.kind == SymbolKind::Function)
    );
}
