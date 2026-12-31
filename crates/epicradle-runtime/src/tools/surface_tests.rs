//! Messages and limits of the file and search tools: what the model is told when a call cannot
//! do what it asked, and what it is told about results that were cut.

use super::*;

fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("src/lib.rs"),
        "fn alpha() {}\nfn beta() {}\n",
    )
    .unwrap();
    dir
}

fn text(exec: &ToolExecution) -> &str {
    &exec.output.content
}

#[test]
fn symbol_column_prefers_a_whole_word_and_counts_from_zero() {
    let source = "let foo_bar = foo(1);\n";
    // `foo` inside `foo_bar` is not the name on the line: the call at column 14 is.
    assert_eq!(symbol_column(source, 1, "foo"), Ok(14));
    assert_eq!(symbol_column(source, 1, "foo_bar"), Ok(4));
    // With no whole-word match the first occurrence is used.
    assert_eq!(symbol_column(source, 1, "oo_b"), Ok(5));
}

#[test]
fn symbol_column_counts_utf16_units_for_the_language_server() {
    // `é` is one unit, the emoji two.
    assert_eq!(symbol_column("é😀 target", 1, "target"), Ok(4));
}

#[test]
fn symbol_column_errors_say_what_is_on_the_line() {
    let err = symbol_column("fn a() {}\nfn b() {}\n", 2, "a").unwrap_err();
    assert!(err.contains("`a` is not on line 2"), "{err}");
    assert!(err.contains("fn b() {}"), "{err}");
    let err = symbol_column("fn a() {}\n", 9, "a").unwrap_err();
    assert!(err.contains("line 9 does not exist"), "{err}");
}

#[test]
fn grep_returns_at_most_max_results_and_says_how_to_get_more() {
    let dir = workspace();
    let lines = "needle\n".repeat(30);
    fs::write(dir.path().join("many.txt"), lines).unwrap();
    let cut = GrepSearchTool::run(
        dir.path(),
        &json!({"pattern": "needle", "max_results": 5}),
        None,
    )
    .unwrap();
    assert_eq!(text(&cut).matches("many.txt:").count(), 5, "{}", text(&cut));
    assert!(
        text(&cut).contains("stopped at 5 results"),
        "{}",
        text(&cut)
    );
    assert!(text(&cut).contains("raise max_results"), "{}", text(&cut));
    let all = GrepSearchTool::run(
        dir.path(),
        &json!({"pattern": "needle", "max_results": 1000}),
        None,
    )
    .unwrap();
    assert_eq!(text(&all).matches("many.txt:").count(), 30);
    assert!(!text(&all).contains("stopped at"));
    // The cap is bounded: a huge request is clamped, not honored.
    let huge = GrepSearchTool::run(
        dir.path(),
        &json!({"pattern": "needle", "max_results": 10_000_000}),
        None,
    )
    .unwrap();
    assert_eq!(text(&huge).matches("many.txt:").count(), 30);
}

#[cfg(unix)]
#[test]
fn file_info_preserves_link_identity_without_target_metadata() {
    use std::os::unix::fs::symlink;
    let dir = workspace();
    let root = dir.path();
    let outside = workspace();
    for (name, target) in [
        ("alias", "src/lib.rs"),
        ("dangling", "missing"),
        ("loop", "loop"),
        ("folder", "src"),
    ] {
        symlink(target, root.join(name)).unwrap();
        for path in [name.to_owned(), root.join(name).display().to_string()] {
            assert_eq!(
                FileInfoTool::inspect_one(root, &path).unwrap(),
                json!({"path": name, "kind":"symlink", "exists":true})
            );
        }
    }
    symlink(outside.path(), root.join("external")).unwrap();
    assert_eq!(
        FileInfoTool::inspect_one(root, "external/").unwrap()["kind"],
        "symlink"
    );
    assert!(FileInfoTool::inspect_one(root, "external/src/lib.rs").is_err());
    assert!(FileInfoTool::inspect_one(root, "src/../alias").is_err());
    assert_eq!(
        FileInfoTool::inspect_one(root, "src/lib.rs").unwrap()["line_count"],
        2
    );
    assert!(resolve_mutation_path(root, "alias", true).is_err());
}

#[test]
fn file_info_says_which_paths_it_did_not_check() {
    let dir = workspace();
    let paths: Vec<String> = (0..60).map(|n| format!("src/missing{n}.rs")).collect();
    let out = FileInfoTool::run(dir.path(), &json!({"paths": paths})).unwrap();
    assert!(
        text(&out).contains("10 paths after the first 50 were not checked"),
        "{}",
        text(&out)
    );
    let few = FileInfoTool::run(dir.path(), &json!({"paths": ["src/lib.rs"]})).unwrap();
    assert!(!text(&few).contains("not_checked"));
}

#[test]
fn explain_tool_error_suggests_the_nearest_existing_path_without_hidden_names() {
    let dir = workspace();
    fs::write(dir.path().join(".env"), "SECRET=1").unwrap();
    let missing = RuntimeError::Tool("No such file or directory (os error 2)".into());
    let near = explain_tool_error(
        dir.path(),
        "file_manage",
        &json!({"path": "src/lb.rs"}),
        &missing,
    );
    assert!(near.contains("`src/lb.rs` does not exist"), "{near}");
    assert!(near.contains("Did you mean `src/lib.rs`?"), "{near}");
    // A folder name one letter off is fixed too.
    let folder = explain_tool_error(
        dir.path(),
        "read_file",
        &json!({"path": "scr/lib.rs"}),
        &missing,
    );
    assert!(folder.contains("Did you mean `src/lib.rs`?"), "{folder}");
    // A sensitive file is never offered as a suggestion.
    let hidden = explain_tool_error(dir.path(), "read_file", &json!({"path": ".en"}), &missing);
    assert!(!hidden.contains(".env"), "{hidden}");
    assert!(hidden.contains("list_dir"), "{hidden}");
    // Nothing is close: say how to look instead of guessing.
    let none = explain_tool_error(
        dir.path(),
        "read_file",
        &json!({"path": "docs/guide.md"}),
        &missing,
    );
    assert!(
        none.contains("does not exist") && none.contains("glob_files"),
        "{none}"
    );
    // Other errors keep their own text.
    let other = explain_tool_error(
        dir.path(),
        "read_file",
        &json!({"path": "a"}),
        &RuntimeError::Tool("something else".into()),
    );
    assert_eq!(other, "tool error: something else");
}

#[test]
fn edit_distance_is_levenshtein() {
    assert_eq!(edit_distance("kitten", "sitting"), 3);
    assert_eq!(edit_distance("", "abc"), 3);
    assert_eq!(edit_distance("same", "same"), 0);
}

#[test]
fn a_hunk_that_does_not_match_says_to_reread_or_use_edit_file() {
    let patch = parse_unified_patch(
        "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,2 @@\n-fn nothing() {}\n+fn something() {}\n fn beta() {}\n",
    )
    .unwrap();
    let err = apply_hunks_to_text(
        "fn alpha() {}\nfn beta() {}\n",
        &patch[0].hunks,
        "src/lib.rs",
    )
    .unwrap_err();
    assert!(
        err.contains("does not match the current text of `src/lib.rs`"),
        "{err}"
    );
    assert!(
        err.contains("read_file") && err.contains("edit_file"),
        "{err}"
    );
    let long = parse_unified_patch("--- a/x\n+++ b/x\n@@ -1,3 +1,3 @@\n a\n b\n c\n").unwrap();
    let err = apply_hunks_to_text("a\n", &long[0].hunks, "x").unwrap_err();
    assert!(err.contains("expects more lines than `x` has"), "{err}");
}

#[test]
fn glob_summary_groups_below_path_and_counts_all_groups_before_display_limit() {
    let dir = workspace();
    let root = dir.path();
    for (path, contents) in [
        ("crates/a/src/lib.rs", "one\n\ntwo"),
        ("crates/a/tests/check.rs", "test\r\n"),
        ("crates/b/src/main.rs", "main\n"),
        ("crates/b/src/empty.rs", ""),
        ("crates/b/tests/data.txt", "ignore"),
    ] {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, contents).unwrap();
    }
    let args = json!({"path":"crates","pattern":"*.rs","summary_depth":1,"max_results":1});
    let result = GlobFilesTool::run(root, &args, None).unwrap();
    let out = text(&result);
    assert!(out.contains("2\t4\t1\ta\n"), "{out}");
    assert!(
        out.contains("Additional directories included in total: 1"),
        "{out}"
    );
    assert!(out.ends_with("4\t5\t1\tTOTAL"), "{out}");
}

#[test]
fn glob_summary_respects_read_filters_and_reports_partial_counts() {
    let dir = workspace();
    let root = dir.path();
    fs::write(root.join("outside.rs"), "denied").unwrap();
    fs::write(root.join("src/data.rs"), b"abc\0").unwrap();
    fs::write(root.join("src/.ignore"), "generated.rs\n").unwrap();
    fs::write(root.join("src/generated.rs"), "ignored").unwrap();
    let allowed = globset::GlobSetBuilder::new()
        .add(globset::Glob::new("src/**").unwrap())
        .build()
        .unwrap();
    let args = json!({"pattern":"*.rs","summary_depth":0,"test_pattern":"lib.rs"});
    let result = GlobFilesTool::run(root, &args, Some(&allowed)).unwrap();
    let out = text(&result);
    assert!(out.contains("Partial totals. 1 skipped"), "{out}");
    assert!(out.ends_with("1\t2\t2\tTOTAL"), "{out}");
    assert!(!out.contains("\tsrc\n"));
    assert!(GlobFilesTool::run(root, &json!({"pattern":"*", "summary_depth":-1}), None).is_err());
}
