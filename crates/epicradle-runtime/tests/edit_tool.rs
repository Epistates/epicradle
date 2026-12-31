//! `edit_file` covers what people reach for `sed`, `perl` or a shell heredoc to do, and a path
//! typed with a plain space finds a file whose name has another kind of space.

use std::sync::Arc;

use epicradle_runtime::{ToolContext, ToolRegistry};
use epicradle_storage::CasStore;
use serde_json::{Value, json};
use tempfile::tempdir;

fn ctx(ws: &std::path::Path) -> ToolContext {
    ToolContext {
        workspace_root: ws.canonicalize().unwrap(),
        cas: Arc::new(CasStore::open(ws.join(".cas")).unwrap()),
        mcp_router: None,
        processes: None,
        repo_trusted: true,
        strict_sandbox: false,
        session_id: None,
        read_paths: None,
        extra_write_roots: Vec::new(),
    }
}

async fn run(ws: &std::path::Path, tool: &str, args: Value) -> epicradle_runtime::ToolExecution {
    ToolRegistry::with_builtins()
        .get(tool)
        .unwrap()
        .execute(&ctx(ws), args)
        .await
        .unwrap()
}

fn read(ws: &std::path::Path, name: &str) -> String {
    std::fs::read_to_string(ws.join(name)).unwrap()
}

#[tokio::test]
async fn append_adds_text_at_the_end_with_a_newline_when_needed() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "one\ntwo").unwrap();
    let out = run(
        dir.path(),
        "edit_file",
        json!({ "path": "a.txt", "append": "three\n" }),
    )
    .await;
    assert!(!out.output.is_error, "{}", out.output.content);
    assert_eq!(read(dir.path(), "a.txt"), "one\ntwo\nthree\n");

    run(
        dir.path(),
        "edit_file",
        json!({ "path": "a.txt", "append": "four\n" }),
    )
    .await;
    assert_eq!(read(dir.path(), "a.txt"), "one\ntwo\nthree\nfour\n");
}

#[tokio::test]
async fn prepend_adds_text_at_the_start() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "body\n").unwrap();
    run(
        dir.path(),
        "edit_file",
        json!({ "path": "a.txt", "prepend": "header" }),
    )
    .await;
    assert_eq!(read(dir.path(), "a.txt"), "header\nbody\n");
}

#[tokio::test]
async fn insert_at_line_puts_text_before_that_line_or_at_the_end() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "one\nthree\n").unwrap();
    run(
        dir.path(),
        "edit_file",
        json!({ "path": "a.txt", "insert_at_line": 2, "replacement": "two" }),
    )
    .await;
    assert_eq!(read(dir.path(), "a.txt"), "one\ntwo\nthree\n");

    // The line count plus one adds at the end.
    run(
        dir.path(),
        "edit_file",
        json!({ "path": "a.txt", "insert_at_line": 4, "replacement": "four" }),
    )
    .await;
    assert_eq!(read(dir.path(), "a.txt"), "one\ntwo\nthree\nfour\n");

    let out = run(
        dir.path(),
        "edit_file",
        json!({ "path": "a.txt", "insert_at_line": 9, "replacement": "x" }),
    )
    .await;
    assert!(out.output.is_error, "{}", out.output.content);
    assert_eq!(read(dir.path(), "a.txt"), "one\ntwo\nthree\nfour\n");
}

#[tokio::test]
async fn a_regex_edit_replaces_with_groups_and_needs_replace_all_for_many_matches() {
    let dir = tempdir().unwrap();
    std::fs::write(
        dir.path().join("a.rs"),
        "read_paths: None,\n    read_paths: None,\n",
    )
    .unwrap();

    // Two matches: refused without replace_all, and the file is untouched.
    let refused = run(
        dir.path(),
        "edit_file",
        json!({ "path": "a.rs", "regex": true, "target": "^(\\s*)read_paths: None,$", "replacement": "$1read_paths: None,\n$1extra: Vec::new()," }),
    )
    .await;
    assert!(refused.output.is_error);
    assert!(refused.output.content.contains("matched 2 times"));
    assert_eq!(
        read(dir.path(), "a.rs"),
        "read_paths: None,\n    read_paths: None,\n"
    );

    run(
        dir.path(),
        "edit_file",
        json!({ "path": "a.rs", "regex": true, "replace_all": true, "target": "^(\\s*)read_paths: None,$", "replacement": "$1read_paths: None,\n$1extra: Vec::new()," }),
    )
    .await;
    assert_eq!(
        read(dir.path(), "a.rs"),
        "read_paths: None,\nextra: Vec::new(),\n    read_paths: None,\n    extra: Vec::new(),\n"
    );
}

#[tokio::test]
async fn a_bad_regex_is_an_error_and_a_miss_says_so() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "text\n").unwrap();
    let bad = run(
        dir.path(),
        "edit_file",
        json!({ "path": "a.txt", "regex": true, "target": "(", "replacement": "x" }),
    )
    .await;
    assert!(bad.output.is_error);
    assert!(bad.output.content.contains("regular expression"));
    let miss = run(
        dir.path(),
        "edit_file",
        json!({ "path": "a.txt", "regex": true, "target": "nothing", "replacement": "x" }),
    )
    .await;
    assert!(miss.output.is_error);
    assert!(miss.output.content.contains("matched nothing"));
    assert_eq!(read(dir.path(), "a.txt"), "text\n");
}

#[tokio::test]
async fn regex_works_inside_a_multi_edit_and_is_all_or_nothing() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "v1 and v2\n").unwrap();
    run(
        dir.path(),
        "edit_file",
        json!({ "path": "a.txt", "edits": [
            { "target": "v(\\d)", "replacement": "version $1", "replace_all": true, "regex": true },
            { "target": "and", "replacement": "&" }
        ]}),
    )
    .await;
    assert_eq!(read(dir.path(), "a.txt"), "version 1 & version 2\n");

    let failed = run(
        dir.path(),
        "edit_file",
        json!({ "path": "a.txt", "edits": [
            { "target": "version", "replacement": "v", "replace_all": true },
            { "target": "absent", "replacement": "x" }
        ]}),
    )
    .await;
    assert!(failed.output.is_error);
    assert_eq!(read(dir.path(), "a.txt"), "version 1 & version 2\n");
}

#[tokio::test]
async fn a_path_with_a_plain_space_finds_a_file_named_with_a_narrow_no_break_space() {
    let dir = tempdir().unwrap();
    // macOS puts U+202F before "PM" in screenshot names.
    let real = "Screenshot 2026-12-17 at 2.49.46\u{202f}PM.txt";
    std::fs::write(dir.path().join(real), "pixels").unwrap();
    let typed = "Screenshot 2026-12-17 at 2.49.46 PM.txt";
    assert_ne!(real, typed);

    let out = run(dir.path(), "read_file", json!({ "path": typed })).await;
    assert!(!out.output.is_error, "{}", out.output.content);
    assert!(
        out.output.content.contains("pixels"),
        "{}",
        out.output.content
    );

    // A folder name works the same way, and a name that really differs still fails.
    std::fs::create_dir(dir.path().join("my\u{a0}folder")).unwrap();
    std::fs::write(dir.path().join("my\u{a0}folder/in.txt"), "inside").unwrap();
    let nested = run(
        dir.path(),
        "read_file",
        json!({ "path": "my folder/in.txt" }),
    )
    .await;
    assert!(
        nested.output.content.contains("inside"),
        "{}",
        nested.output.content
    );
    let missing = ToolRegistry::with_builtins()
        .get("read_file")
        .unwrap()
        .execute(&ctx(dir.path()), json!({ "path": "my folder/other.txt" }))
        .await;
    assert!(
        missing.is_err() || missing.unwrap().output.is_error,
        "a file that does not exist stays an error"
    );
}
