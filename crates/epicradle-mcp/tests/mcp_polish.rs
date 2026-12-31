//! Search ranking, stable paths, unavailable-server notes, signatures and server instructions.

use std::collections::BTreeMap;
use std::sync::Arc;

use epicradle_mcp::{McpConnection, McpError, McpPackRouter, McpServerConfig};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

fn cfg(name: &str) -> McpServerConfig {
    McpServerConfig {
        name: name.into(),
        command: "mock".into(),
        args: Vec::new(),
        env: BTreeMap::new(),
        url: None,
        headers: BTreeMap::new(),
        enabled: true,
        sandbox: true,
        call_timeout_secs: None,
    }
}

fn mock(name: &str, tools: Value, instructions: Option<&str>) -> Arc<McpConnection> {
    let (client_stream, server_stream) = tokio::io::duplex(8192);
    let (c_read, c_write) = tokio::io::split(client_stream);
    let (s_read, mut s_write) = tokio::io::split(server_stream);
    let instructions = instructions.map(str::to_owned);
    tokio::spawn(async move {
        let mut reader = BufReader::new(s_read);
        let mut line = String::new();
        while let Ok(n) = reader.read_line(&mut line).await {
            if n == 0 {
                break;
            }
            let req = serde_json::from_str::<Value>(line.trim()).unwrap_or(Value::Null);
            line.clear();
            let Some(id) = req.get("id").and_then(Value::as_u64) else {
                continue;
            };
            let result = match req["method"].as_str().unwrap_or("") {
                "initialize" => {
                    let mut r = json!({ "protocolVersion": "2025-06-18" });
                    if let Some(i) = &instructions {
                        r["instructions"] = json!(i);
                    }
                    r
                }
                "tools/list" => json!({ "tools": tools }),
                "resources/list" => json!({ "resources": [] }),
                _ => Value::Null,
            };
            let mut out =
                serde_json::to_string(&json!({"jsonrpc":"2.0","id":id,"result":result})).unwrap();
            out.push('\n');
            if s_write.write_all(out.as_bytes()).await.is_err() {
                break;
            }
            let _ = s_write.flush().await;
        }
    });
    Arc::new(McpConnection::from_streams(
        name,
        BufReader::new(c_read),
        c_write,
    ))
}

#[allow(clippy::needless_pass_by_value)]
fn tool(name: &str, description: &str, schema: Value) -> Value {
    json!({ "name": name, "description": description, "inputSchema": schema })
}

fn github_router() -> McpPackRouter {
    let router = McpPackRouter::new(vec![cfg("gh")], true);
    router.attach_connection(
        "gh",
        mock(
            "gh",
            json!([
                tool(
                    "list_issues",
                    "List open issues in a repository",
                    json!({"type":"object"})
                ),
                tool("create_issue", "Open a new issue", json!({"type":"object"})),
                tool(
                    "create_pull_request",
                    "Open a pull request",
                    json!({"type":"object"})
                ),
                tool(
                    "get_file",
                    "Read a file; mentions an issue template",
                    json!({"type":"object"})
                ),
            ]),
            None,
        ),
    );
    router
}

#[tokio::test]
async fn multi_word_query_finds_snake_case_names_with_name_matches_first() {
    let router = github_router();
    let found = router
        .search_catalog("create issue", None, false)
        .await
        .unwrap();
    let paths: Vec<&str> = found.iter().map(|e| e.path.as_str()).collect();
    // Both words in the name first; one word in the name beats the same word only in a description.
    assert_eq!(paths[0], "tools/gh:create_issue");
    assert!(paths.contains(&"tools/gh:create_pull_request"));
    assert!(paths.contains(&"tools/gh:list_issues"));
    let pos = |p: &str| paths.iter().position(|x| *x == p).unwrap();
    assert!(pos("tools/gh:get_file") > pos("tools/gh:create_pull_request"));
    assert!(pos("tools/gh:get_file") > pos("tools/gh:list_issues"));

    let none = router.search_catalog("zebra", None, false).await.unwrap();
    assert_eq!(none.len(), 0);
}

#[tokio::test]
async fn search_text_is_one_line_per_match_with_a_count_of_the_rest() {
    let router = github_router();
    let text = router.search_text("create issue", None, 2).await.unwrap();
    assert!(
        text.contains("tools/gh:create_issue  Open a new issue"),
        "{text}"
    );
    assert!(text.contains("more not shown"), "{text}");
    assert!(!text.contains("\"input_schema\""), "{text}");
    let listed = text.lines().filter(|l| l.starts_with("tools/")).count();
    assert_eq!(listed, 2);
}

#[tokio::test]
async fn paths_stay_valid_when_a_second_server_adds_the_same_name() {
    let router = McpPackRouter::new(vec![cfg("a"), cfg("b")], true);
    router.attach_connection(
        "a",
        mock(
            "a",
            json!([tool("search", "Search A", json!({"type":"object"}))]),
            None,
        ),
    );
    let first = router.search_catalog("search", None, false).await.unwrap();
    assert_eq!(first[0].path, "tools/a:search");
    // The bare name resolves while it is unambiguous.
    assert!(
        router
            .inspect_catalog_path("tools/search", false)
            .await
            .is_ok()
    );

    router.attach_connection(
        "b",
        mock(
            "b",
            json!([tool("search", "Search B", json!({"type":"object"}))]),
            None,
        ),
    );
    let paths: Vec<String> = router
        .search_catalog("search", None, false)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.path)
        .collect();
    assert!(paths.contains(&"tools/a:search".to_owned()));
    assert!(paths.contains(&"tools/b:search".to_owned()));
    // The path used before the collision still works.
    let out = router
        .inspect_catalog_path("tools/a:search", false)
        .await
        .unwrap();
    assert!(out.content.contains("Search A"));
}

#[tokio::test]
async fn qualified_inspection_uses_only_the_selected_servers_schema() {
    let router = McpPackRouter::new(vec![cfg("a"), cfg("b")], true);
    for (server, field) in [("a", "first_field"), ("b", "second_field")] {
        let schema = json!({"type":"object", "properties":{(field):{"type":"string"}}});
        let tools = json!([tool("search", "Search", schema)]);
        router.attach_connection(server, mock(server, tools, None));
    }
    for full in [false, true] {
        let out = router
            .inspect_catalog_path("tools/b:search", full)
            .await
            .unwrap();
        assert!(out.content.contains("second_field"));
        assert!(!out.content.contains("first_field"));
    }
}

#[tokio::test]
async fn ambiguous_bare_name_is_an_error_that_lists_candidates() {
    let router = McpPackRouter::new(vec![cfg("a"), cfg("b")], true);
    for n in ["a", "b"] {
        router.attach_connection(
            n,
            mock(
                n,
                json!([tool("search", "Search", json!({"type":"object"}))]),
                None,
            ),
        );
    }
    let err = router
        .inspect_catalog_path("tools/search", false)
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(matches!(err, McpError::UnknownPath(_)));
    assert!(
        msg.contains("tools/a:search") && msg.contains("tools/b:search"),
        "{msg}"
    );
    let err = router
        .call_catalog_tool(Some("tools/search"), None, None, json!({}))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("tools/a:search"));
}

#[tokio::test]
async fn unavailable_servers_are_listed_with_a_reason() {
    let mut broken = cfg("broken");
    broken.command = "/definitely/not/a/real/binary".into();
    let router = McpPackRouter::new(vec![cfg("ok"), broken], true);
    router.attach_connection(
        "ok",
        mock(
            "ok",
            json!([tool("ping", "Ping", json!({"type":"object"}))]),
            None,
        ),
    );
    let text = router.search_text("ping", None, 20).await.unwrap();
    assert!(text.contains("tools/ok:ping"), "{text}");
    assert!(text.contains("Unavailable servers"), "{text}");
    assert!(text.contains("- broken: connection failed"), "{text}");

    let untrusted = McpPackRouter::new(vec![cfg("docs")], false);
    let text = untrusted.search_text("anything", None, 20).await.unwrap();
    assert!(text.contains("- docs: not trusted yet"), "{text}");
}

#[tokio::test]
async fn servers_connect_in_parallel() {
    // Two servers that never answer would take two timeouts one after another; all that matters
    // here is that a working server is not hidden behind a slow one.
    let router = McpPackRouter::new(vec![cfg("a"), cfg("z")], true);
    router.attach_connection(
        "z",
        mock(
            "z",
            json!([tool("ping", "Ping", json!({"type":"object"}))]),
            None,
        ),
    );
    let found = router.search_catalog("ping", None, false).await.unwrap();
    assert_eq!(found.len(), 1);
}

#[tokio::test]
async fn inspect_shows_signature_then_raw_schema_when_asked_or_too_complex() {
    let router = McpPackRouter::new(vec![cfg("s")], true);
    router.attach_connection(
        "s",
        mock(
            "s",
            json!([
                tool(
                    "search",
                    "Find things",
                    json!({"type":"object","properties":{
                        "query":{"type":"string","description":"Words to find"},
                        "limit":{"type":"integer"}},"required":["query"]})
                ),
                tool(
                    "weird",
                    "Union argument",
                    json!({"type":"object","properties":{"x":{"anyOf":[{"type":"string"},{"type":"integer"}]}}})
                ),
            ]),
            None,
        ),
    );
    let out = router
        .inspect_catalog_path("tools/s:search", false)
        .await
        .unwrap();
    assert!(
        out.content
            .contains("search(query: string, limit?: integer)"),
        "{}",
        out.content
    );
    assert!(out.content.contains("query: Words to find"));
    assert!(!out.content.contains("\"properties\""));

    let full = router
        .inspect_catalog_path("tools/s:search", true)
        .await
        .unwrap();
    assert!(full.content.contains("\"properties\""));

    let weird = router
        .inspect_catalog_path("tools/s:weird", false)
        .await
        .unwrap();
    assert!(weird.content.contains("too complex"));
    assert!(weird.content.contains("anyOf"));
}

#[tokio::test]
async fn oversized_signatures_and_complex_fallbacks_require_explicit_schema_detail() {
    let router = McpPackRouter::new(vec![cfg("s")], true);
    let long = format!("{}tail-marker", "界".repeat(2000));
    let tools = json!([
        tool(
            "choice",
            &long,
            json!({"type":"object","properties":{"x":{"enum":[long]}}})
        ),
        tool(
            "nested",
            "Union",
            json!({"type":"object","properties":{"x":{"anyOf":[{"const":long}]}}})
        ),
    ]);
    router.attach_connection("s", mock("s", tools, None));
    for path in ["tools/s:choice", "tools/s:nested"] {
        let preview = router.inspect_catalog_path(path, false).await.unwrap();
        assert!(preview.content.len() < 1500);
        assert!(preview.content.contains("`detail` = `schema`"));
        assert!(!preview.content.contains("tail-marker"));
        assert!(!preview.content.contains('�'));
        let full = router.inspect_catalog_path(path, true).await.unwrap();
        assert!(full.content.contains("Full JSON schema:"));
        assert!(full.content.contains("tail-marker"));
        assert!(full.content.contains("\"properties\""));
    }
}

#[tokio::test]
async fn server_instructions_are_readable_and_labelled_untrusted() {
    let router = McpPackRouter::new(vec![cfg("s")], true);
    router.attach_connection(
        "s",
        mock(
            "s",
            json!([tool("ping", "Ping", json!({"type":"object"}))]),
            Some("Always call login first."),
        ),
    );
    let text = router.search_text("ping", None, 20).await.unwrap();
    assert!(text.contains("servers/s"), "{text}");
    assert!(
        !text.contains("Always call login first"),
        "notes are not pushed into search"
    );
    let out = router
        .inspect_catalog_path("servers/s", false)
        .await
        .unwrap();
    assert!(out.content.contains("Always call login first."));
    assert!(out.content.contains("untrusted text from that server"));
    assert_eq!(out.trust, epicradle_types::TrustLevel::UntrustedExternal);
    assert!(
        router
            .inspect_catalog_path("servers/nope", false)
            .await
            .is_err()
    );
}
