//! `shell` takes a `cwd`, and a leading `cd folder &&` is moved into it.

use std::sync::Arc;

use epicradle_runtime::tools::{lift_leading_cd, split_leading_cd};
use epicradle_runtime::{ToolContext, ToolRegistry};
use epicradle_storage::CasStore;
use epicradle_types::{ToolCall, ToolCallId};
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

fn shell_call(args: Value) -> ToolCall {
    ToolCall::new(ToolCallId::new(), "shell", args)
}

#[test]
fn a_plain_leading_cd_is_split_off() {
    let pair = |dir: &str, rest: &str| Some((dir.to_owned(), rest.to_owned()));
    assert_eq!(
        split_leading_cd("cd crates/x && cargo test"),
        pair("crates/x", "cargo test")
    );
    assert_eq!(
        split_leading_cd("  cd  sub   &&   ls -la | head"),
        pair("sub", "ls -la | head")
    );
    assert_eq!(
        split_leading_cd("cd 'my dir' && make"),
        pair("my dir", "make")
    );
    assert_eq!(split_leading_cd("cd \"a/b\" && make"), pair("a/b", "make"));
    assert_eq!(
        split_leading_cd("cd ./a/../b && make"),
        pair("./a/../b", "make")
    );
}

#[test]
fn anything_that_is_not_a_plain_cd_and_chain_is_left_alone() {
    for command in [
        "cd",
        "cd sub",
        "cd sub; cargo test",
        "cd sub || cargo test",
        "cd sub | cat",
        "cd sub & cargo test",
        "cd sub && ",
        "cd - && ls",
        "cd -P sub && ls",
        "cd ~ && ls",
        "cd $HOME && ls",
        "cd \"$HOME\" && ls",
        "cd `pwd` && ls",
        "cd s* && ls",
        "cd 'a;b' && ls",
        "cd '' && ls",
        "cd ' x' && ls",
        "cdx sub && ls",
        "echo cd sub && ls",
        "cargo test && cd sub && ls",
    ] {
        assert_eq!(split_leading_cd(command), None, "`{command}`");
    }
}

#[test]
fn lifting_moves_the_folder_into_cwd_only_for_a_folder_in_the_workspace() {
    let dir = tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("crates/x")).unwrap();
    std::fs::write(dir.path().join("file.txt"), "").unwrap();

    let mut call = shell_call(json!({ "command": "cd crates/x && cargo test", "timeout_secs": 5 }));
    assert!(lift_leading_cd(&mut call, dir.path()));
    assert_eq!(call.arguments["command"], "cargo test");
    assert_eq!(call.arguments["cwd"], "crates/x");
    assert_eq!(call.arguments["timeout_secs"], 5);

    // `cd .` and the workspace root need no `cwd`.
    let mut here = shell_call(json!({ "command": "cd . && ls" }));
    assert!(lift_leading_cd(&mut here, dir.path()));
    assert_eq!(here.arguments["command"], "ls");
    assert!(here.arguments.get("cwd").is_none());

    // Not lifted: outside the workspace, missing, a file, already has a `cwd`, another tool.
    for args in [
        json!({ "command": "cd .. && ls" }),
        json!({ "command": "cd /etc && ls" }),
        json!({ "command": "cd nope && ls" }),
        json!({ "command": "cd file.txt && ls" }),
        json!({ "command": "cd crates && ls", "cwd": "crates/x" }),
    ] {
        let mut call = shell_call(args.clone());
        assert!(!lift_leading_cd(&mut call, dir.path()), "{args}");
        assert_eq!(call.arguments, args);
    }
    let mut other = ToolCall::new(
        ToolCallId::new(),
        "bg_process",
        json!({ "action": "write", "process_id": "p", "command": "cd crates/x && ls" }),
    );
    assert!(!lift_leading_cd(&mut other, dir.path()));

    // A background start takes the same shortcut.
    let mut bg = ToolCall::new(
        ToolCallId::new(),
        "bg_process",
        json!({ "action": "start", "command": "cd crates/x && cargo watch" }),
    );
    assert!(lift_leading_cd(&mut bg, dir.path()));
    assert_eq!(bg.arguments["command"], "cargo watch");
    assert_eq!(bg.arguments["cwd"], "crates/x");
}

#[test]
fn a_cwd_that_leaves_the_workspace_is_refused() {
    let dir = tempdir().unwrap();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("file.txt"), "").unwrap();
    let outside = tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();

    let run = |cwd: String| {
        let ctx = ctx(dir.path());
        async move {
            ToolRegistry::with_builtins()
                .get("shell")
                .unwrap()
                .execute(&ctx, json!({ "command": "pwd", "cwd": cwd }))
                .await
        }
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    for cwd in ["..", "../x", "/etc", "link", "missing", "file.txt"] {
        let message = match rt.block_on(run(cwd.to_owned())) {
            Err(err) => err.to_string(),
            Ok(_) => panic!("`cwd` {cwd} should be refused"),
        };
        // Refused before any process starts, not by the sandbox.
        assert!(!message.contains("sandbox"), "`cwd` {cwd}: {message}");
    }
}

#[tokio::test]
async fn a_command_runs_in_its_cwd() {
    let dir = tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("a b/c")).unwrap();
    let ws = dir.path().canonicalize().unwrap();
    let out = ToolRegistry::with_builtins()
        .get("shell")
        .unwrap()
        .execute(
            &ctx(dir.path()),
            json!({ "command": "pwd; echo hi > made.txt", "cwd": "a b/c" }),
        )
        .await
        .unwrap();
    assert!(!out.output.is_error, "{}", out.output.content);
    assert!(
        out.output
            .content
            .contains(ws.join("a b/c").to_str().unwrap()),
        "{}",
        out.output.content
    );
    assert!(ws.join("a b/c/made.txt").exists());
}

#[tokio::test]
async fn a_cd_and_chain_reaches_the_prompt_and_the_log_as_a_cwd() {
    use epicradle_harness::load_workspace_harness;
    use epicradle_runtime::{
        ApprovalMode, ApprovalRequest, KernelConfig, KernelService, LocalKernel, MockProvider,
        ProviderDelta,
    };
    use epicradle_storage::EventStore;
    use epicradle_types::{ApprovalDecision, BudgetLimits, EventKind, FinishReason};
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    let ws = tempdir().unwrap();
    std::fs::create_dir_all(ws.path().join("crates/x")).unwrap();
    let script = vec![
        vec![
            ProviderDelta::ToolUse(shell_call(
                json!({ "command": "cd crates/x && cargo test" }),
            )),
            ProviderDelta::Done(FinishReason::ToolUse),
        ],
        vec![
            ProviderDelta::TextDelta("ok".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ],
    ];
    let provider: Arc<dyn epicradle_runtime::LlmProvider> =
        Arc::new(MockProvider::scripted(script));
    let kernel = LocalKernel::new(
        KernelConfig {
            workspace: ws.path().to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AskAllMutating,
            max_tokens: 2048,
        },
        EventStore::open_in_memory().unwrap(),
        CasStore::open(ws.path().join(".cas")).unwrap(),
        provider,
        ToolRegistry::with_builtins(),
        load_workspace_harness(ws.path()).unwrap(),
    );
    let session = kernel.create_session("cwd".into()).await.unwrap().id;

    let (tx, mut rx) = mpsc::channel::<ApprovalRequest>(8);
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = asked.clone();
    let responder = tokio::spawn(async move {
        while let Some(req) = rx.recv().await {
            log.lock()
                .unwrap()
                .push((req.reason.clone(), req.detail.clone()));
            // Declined, so nothing runs.
            let _ = req.reply.send(ApprovalDecision::Deny);
        }
    });
    kernel
        .submit_turn(session, "go".into(), CancellationToken::new(), Some(tx))
        .await
        .unwrap();
    responder.await.unwrap();

    {
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert_eq!(asked[0].0, "shell `cargo test` in crates/x");
        let detail = asked[0].1.as_deref().unwrap();
        assert!(detail.contains("cargo test"), "{detail}");
        assert!(!detail.contains("cd crates/x"), "{detail}");
        assert!(detail.contains("Runs in: crates/x"), "{detail}");
    }

    let events = kernel.load_events(session).await.unwrap();
    let requested = events
        .iter()
        .find_map(|e| match &e.kind {
            EventKind::ToolCallRequested { call, .. } if call.name == "shell" => {
                Some(call.arguments.clone())
            }
            _ => None,
        })
        .expect("the call is logged");
    assert_eq!(requested["command"], "cargo test");
    assert_eq!(requested["cwd"], "crates/x");
}
