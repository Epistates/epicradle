//! Folders outside the workspace: a file tool asks, the user chooses how long to allow the
//! folder, and the tool reads it without being able to leave it.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use epicradle_harness::load_workspace_harness;
use epicradle_runtime::{
    ApprovalMode, ApprovalRequest, KernelConfig, KernelService, LocalKernel, MockProvider,
    ProviderDelta, ToolRegistry,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::{
    ApprovalDecision, BudgetLimits, EventKind, FinishReason, FolderAccess, SessionId, ToolCall,
    ToolCallId,
};
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// One model step that calls `tool`, then one that ends the turn.
fn call_then_stop(tool: &str, args: Value) -> Vec<Vec<ProviderDelta>> {
    vec![
        vec![
            ProviderDelta::ToolUse(ToolCall::new(ToolCallId::new(), tool, args)),
            ProviderDelta::Done(FinishReason::ToolUse),
        ],
        vec![
            ProviderDelta::TextDelta("ok".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ],
    ]
}

struct Harness {
    kernel: LocalKernel,
    session: SessionId,
    ws: tempfile::TempDir,
}

fn harness(script: Vec<Vec<ProviderDelta>>) -> Harness {
    harness_with_trust(script, epicradle_policy::TrustStore::in_memory())
}

fn harness_with_trust(
    script: Vec<Vec<ProviderDelta>>,
    trust: epicradle_policy::TrustStore,
) -> Harness {
    let ws = tempdir().unwrap();
    let provider: Arc<dyn epicradle_runtime::LlmProvider> =
        Arc::new(MockProvider::scripted(script));
    let kernel = LocalKernel::with_trust_store(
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
        trust,
    );
    Harness {
        kernel,
        session: SessionId::new(),
        ws,
    }
}

/// What the user was asked, in order.
type Asked = Arc<Mutex<Vec<(String, Option<FolderAccess>)>>>;

/// Runs one turn. Every prompt is answered with `answer`, and recorded in `asked`.
async fn run_turn(
    h: &Harness,
    answer: epicradle_runtime::ApprovalAnswer,
    asked: &Asked,
) -> Vec<EventKind> {
    let (tx, mut rx) = mpsc::channel::<ApprovalRequest>(8);
    let log = asked.clone();
    let responder = tokio::spawn(async move {
        while let Some(req) = rx.recv().await {
            log.lock()
                .unwrap()
                .push((req.tool_name.clone(), req.access.clone()));
            let _ = req.reply.send_answer(answer.clone());
        }
    });
    h.kernel
        .submit_turn(h.session, "go".into(), CancellationToken::new(), Some(tx))
        .await
        .unwrap();
    responder.await.unwrap();
    h.kernel
        .load_events(h.session)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.kind)
        .collect()
}

async fn session(h: &mut Harness) {
    h.session = h.kernel.create_session("Outside".into()).await.unwrap().id;
}

fn tool_result(events: &[EventKind], tool: &str) -> (bool, String) {
    events
        .iter()
        .find_map(|kind| match kind {
            EventKind::ToolCallCompleted {
                tool_name, output, ..
            } if tool_name == tool => Some((output.is_error, output.content.clone())),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no result for {tool}"))
}

fn outside_file(name: &str, text: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempdir().unwrap();
    let path = dir.path().join(name);
    std::fs::write(&path, text).unwrap();
    let path = path.canonicalize().unwrap();
    (dir, path)
}

fn allow(decision: ApprovalDecision) -> epicradle_runtime::ApprovalAnswer {
    decision.into()
}

#[cfg(unix)]
#[tokio::test]
async fn file_info_never_requests_a_grant_for_a_workspace_links_destination() {
    let (_outside, file) = outside_file("outside.txt", "outside text");
    let mut paths = vec!["dangling".to_owned(); 49];
    paths.push(file.display().to_string()); // beyond the combined 50-path limit
    let mut script = call_then_stop("file_info", json!({"path":"link", "paths": paths}));
    script.extend(call_then_stop("read_file", json!({"path":"link"})));
    let mut h = harness(script);
    std::os::unix::fs::symlink(&file, h.ws.path().join("link")).unwrap();
    std::os::unix::fs::symlink("missing", h.ws.path().join("dangling")).unwrap();
    session(&mut h).await;
    let asked = Asked::default();
    let events = run_turn(&h, allow(ApprovalDecision::AllowOnce), &asked).await;
    let (error, content) = tool_result(&events, "file_info");
    assert!(!error, "{content}");
    assert_eq!(content.matches("\"symlink\"").count(), 2, "{content}");
    assert!(content.contains("not_checked"));
    assert!(!content.contains("outside.txt"));
    assert!(asked.lock().unwrap().is_empty());
    let events = run_turn(&h, allow(ApprovalDecision::AllowOnce), &asked).await;
    assert_eq!(asked.lock().unwrap()[0].0, "read_file");
    assert!(tool_result(&events, "read_file").1.contains("outside text"));
}

#[cfg(unix)]
#[tokio::test]
async fn external_directory_link_inspection_requests_only_its_parent() {
    let parent = tempdir().unwrap();
    let target = tempdir().unwrap();
    let link = parent.path().join("shortcut");
    std::os::unix::fs::symlink(target.path(), &link).unwrap();
    let mut h = harness(call_then_stop("file_info", json!({"path":link})));
    session(&mut h).await;
    let asked = Asked::default();
    let events = run_turn(&h, allow(ApprovalDecision::AllowOnce), &asked).await;
    let (error, content) = tool_result(&events, "file_info");
    assert!(!error && content.contains("symlink"), "{content}");
    let log = asked.lock().unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(
        log[0].1.as_ref().unwrap().folder,
        parent.path().canonicalize().unwrap().to_string_lossy()
    );
}

#[tokio::test]
async fn a_file_tool_aimed_outside_the_workspace_asks_for_the_folder_then_reads_it() {
    let (_outside, file) = outside_file("note.txt", "outside text");
    let mut h = harness(call_then_stop("read_file", json!({ "path": file })));
    session(&mut h).await;
    let asked = Asked::default();
    let events = run_turn(&h, allow(ApprovalDecision::AllowOnce), &asked).await;

    let asked = asked.lock().unwrap();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0].0, "read_file");
    assert_eq!(
        asked[0].1,
        Some(FolderAccess {
            folder: file.parent().unwrap().to_string_lossy().into_owned(),
            write: false,
        }),
        "the prompt names the folder, for reading only"
    );
    let (is_error, content) = tool_result(&events, "read_file");
    assert!(!is_error, "{content}");
    assert!(content.contains("outside text"), "{content}");
    assert!(content.contains("Outside the workspace"), "{content}");
}

#[tokio::test]
async fn allowing_the_folder_for_the_chat_is_asked_once_and_one_turn_is_asked_again() {
    let (_outside, file) = outside_file("note.txt", "outside text");
    let script = || {
        let mut script = call_then_stop("read_file", json!({ "path": file }));
        script.extend(call_then_stop("read_file", json!({ "path": file })));
        script
    };

    // For this chat: the second turn does not ask.
    let mut chat = harness(script());
    session(&mut chat).await;
    let asked = Asked::default();
    run_turn(&chat, allow(ApprovalDecision::AllowSession), &asked).await;
    run_turn(&chat, allow(ApprovalDecision::AllowSession), &asked).await;
    assert_eq!(asked.lock().unwrap().len(), 1, "a chat grant lasts");

    // For one turn: the next turn asks again.
    let mut once = harness(script());
    session(&mut once).await;
    let asked = Asked::default();
    run_turn(&once, allow(ApprovalDecision::AllowOnce), &asked).await;
    run_turn(&once, allow(ApprovalDecision::AllowOnce), &asked).await;
    assert_eq!(asked.lock().unwrap().len(), 2, "a one-turn grant ends");
}

#[tokio::test]
async fn denying_the_folder_tells_the_model_why_and_reads_nothing() {
    let (_outside, file) = outside_file("secret-plans.txt", "do not read me");
    let mut h = harness(call_then_stop("read_file", json!({ "path": file })));
    session(&mut h).await;
    let asked = Asked::default();
    let events = run_turn(
        &h,
        epicradle_runtime::ApprovalAnswer::deny_because("that folder is private"),
        &asked,
    )
    .await;
    let (is_error, content) = tool_result(&events, "read_file");
    assert!(is_error);
    assert!(content.contains("that folder is private"), "{content}");
    assert!(!content.contains("do not read me"));
}

#[tokio::test]
async fn an_allowed_folder_still_blocks_sensitive_files() {
    let (_outside, file) = outside_file(".env", "TOP_SECRET=1");
    let mut h = harness(call_then_stop("read_file", json!({ "path": file })));
    session(&mut h).await;
    let asked = Asked::default();
    let events = run_turn(&h, allow(ApprovalDecision::AllowSession), &asked).await;
    let (is_error, content) = tool_result(&events, "read_file");
    assert!(is_error, "{content}");
    assert!(!content.contains("TOP_SECRET"), "{content}");
    assert!(content.contains("Blocked by Cedar policy"), "{content}");
}

#[tokio::test]
async fn a_path_with_dot_dot_is_judged_where_it_really_points() {
    let (_outside, file) = outside_file("note.txt", "outside text");
    let sibling = tempdir().unwrap();
    std::fs::write(sibling.path().join("other.txt"), "sibling text").unwrap();
    // A route to the sibling through the first folder's parent.
    let roundabout = file
        .parent()
        .unwrap()
        .join("..")
        .join(sibling.path().file_name().unwrap())
        .join("other.txt");
    let mut h = harness(call_then_stop("read_file", json!({ "path": roundabout })));
    session(&mut h).await;
    let asked = Asked::default();
    let events = run_turn(&h, allow(ApprovalDecision::AllowOnce), &asked).await;
    let asked = asked.lock().unwrap();
    assert_eq!(asked.len(), 1, "{asked:?}");
    let access = asked[0].1.as_ref().expect("a folder prompt");
    assert_eq!(
        Path::new(&access.folder),
        sibling.path().canonicalize().unwrap(),
        "the prompt names the folder the file is really in, not the one the path starts from"
    );
    let (is_error, content) = tool_result(&events, "read_file");
    assert!(!is_error, "{content}");
    assert!(content.contains("sibling text"), "{content}");
}

#[tokio::test]
async fn request_folder_access_refuses_the_top_of_the_disk_without_asking() {
    let mut h = harness(call_then_stop(
        "request_folder_access",
        json!({ "path": "/", "write": true }),
    ));
    session(&mut h).await;
    let asked = Asked::default();
    let events = run_turn(&h, allow(ApprovalDecision::AllowSession), &asked).await;
    assert!(asked.lock().unwrap().is_empty(), "nothing to ask about");
    let (is_error, content) = tool_result(&events, "request_folder_access");
    assert!(is_error);
    assert!(content.contains("too broad"), "{content}");
}

#[tokio::test]
async fn request_folder_access_asks_and_then_reports_the_folder_allowed() {
    let (outside, _file) = outside_file("note.txt", "x");
    let mut h = harness(call_then_stop(
        "request_folder_access",
        json!({ "path": outside.path(), "reason": "to read the notes" }),
    ));
    session(&mut h).await;
    let asked = Asked::default();
    let events = run_turn(&h, allow(ApprovalDecision::AllowAlways), &asked).await;
    let asked = asked.lock().unwrap();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].0, "request_folder_access");
    assert!(asked[0].1.as_ref().is_some_and(|a| !a.write));
    let (is_error, content) = tool_result(&events, "request_folder_access");
    assert!(!is_error, "{content}");
    assert!(content.contains("allowed access"), "{content}");
}

#[tokio::test]
async fn grants_are_listed_and_can_be_revoked() {
    let (_outside, file) = outside_file("note.txt", "outside text");
    let mut h = harness(call_then_stop("read_file", json!({ "path": file })));
    session(&mut h).await;
    let asked = Asked::default();
    run_turn(&h, allow(ApprovalDecision::AllowSession), &asked).await;

    let grants = h.kernel.approval_grants(h.session).await.unwrap();
    let folder = grants
        .iter()
        .find(|g| matches!(g, epicradle_runtime::ApprovalGrant::Folder { .. }))
        .cloned()
        .unwrap_or_else(|| panic!("no folder grant in {grants:?}"));
    assert!(
        h.kernel
            .revoke_approval_grant(h.session, folder)
            .await
            .unwrap()
    );
    let after = h.kernel.approval_grants(h.session).await.unwrap();
    assert!(
        !after
            .iter()
            .any(|g| matches!(g, epicradle_runtime::ApprovalGrant::Folder { .. })),
        "{after:?}"
    );
}

#[tokio::test]
async fn a_folder_allowed_ahead_of_time_is_read_without_asking() {
    use epicradle_runtime::ApprovalGrant;
    let (_outside, file) = outside_file("note.txt", "outside text");
    let mut h = harness(call_then_stop("read_file", json!({ "path": file })));
    session(&mut h).await;
    let folder = file.parent().unwrap().to_string_lossy().into_owned();
    let want = ApprovalGrant::Folder {
        path: folder,
        write: false,
        always: false,
    };
    let recorded = h
        .kernel
        .grant_approval(h.session, want.clone())
        .await
        .unwrap();
    assert_eq!(recorded, want, "the grant comes back in canonical form");
    assert!(
        h.kernel
            .approval_grants(h.session)
            .await
            .unwrap()
            .contains(&want)
    );

    let asked = Asked::default();
    // Any prompt would be denied, so a read that works was never asked about.
    let events = run_turn(&h, allow(ApprovalDecision::Deny), &asked).await;
    assert!(
        asked.lock().unwrap().is_empty(),
        "{:?}",
        asked.lock().unwrap()
    );
    let (is_error, content) = tool_result(&events, "read_file");
    assert!(!is_error, "{content}");
    assert!(content.contains("outside text"), "{content}");
}

#[tokio::test]
async fn grants_made_ahead_of_time_meet_the_refusals_a_prompt_would() {
    use epicradle_runtime::ApprovalGrant;
    let mut h = harness(vec![]);
    session(&mut h).await;
    let inside = h.ws.path().to_string_lossy().into_owned();
    let (outside, _file) = outside_file("note.txt", "x");
    let outside_dir = outside.path().to_string_lossy().into_owned();
    let folder = |path: &str, write: bool| ApprovalGrant::Folder {
        path: path.to_owned(),
        write,
        always: false,
    };
    let command = |prefix: &str| ApprovalGrant::AlwaysCommand {
        prefix: prefix.to_owned(),
    };

    for (grant, why) in [
        (folder("/", false), "the disk root"),
        (folder("/etc", true), "a system folder for writing"),
        (folder(&inside, false), "the workspace itself"),
        (
            folder("/definitely/not/here", false),
            "a folder that does not exist",
        ),
        (folder("", false), "no folder"),
        (command("rm -rf target"), "a destructive command"),
        (command("curl https://example.com"), "a network tool"),
        (command("cargo build && ls"), "a chain"),
        (
            ApprovalGrant::Tool {
                tool: "shell".into(),
            },
            "every call of a tool",
        ),
    ] {
        let err = h.kernel.grant_approval(h.session, grant).await.unwrap_err();
        assert!(
            matches!(err, epicradle_runtime::RuntimeError::InvalidInput(_)),
            "{why}: {err:?}"
        );
    }

    // Plan mode is read-only: reading may be given, writing may not.
    h.kernel.set_approval_mode(ApprovalMode::ReadOnlyPlan);
    assert!(
        h.kernel
            .grant_approval(h.session, folder(&outside_dir, true))
            .await
            .is_err()
    );
    assert!(
        h.kernel
            .grant_approval(h.session, folder(&outside_dir, false))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn a_command_allowed_ahead_of_time_is_not_asked_about_again() {
    use epicradle_runtime::ApprovalGrant;
    let mut h = harness(call_then_stop("shell", json!({ "command": "echo hi" })));
    session(&mut h).await;
    let recorded = h
        .kernel
        .grant_approval(
            h.session,
            ApprovalGrant::AlwaysCommand {
                prefix: "  echo   hello there ".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        recorded,
        ApprovalGrant::AlwaysCommand {
            prefix: "echo".into()
        },
        "it is kept the way a prompt would have kept it"
    );
    let asked = Asked::default();
    run_turn(&h, allow(ApprovalDecision::Deny), &asked).await;
    assert!(
        asked.lock().unwrap().is_empty(),
        "echo was allowed, so no prompt: {:?}",
        asked.lock().unwrap()
    );
    assert!(
        h.kernel
            .revoke_approval_grant(h.session, recorded)
            .await
            .unwrap()
    );
}

/// The Policy tab's list: each call that needed approval, and how that ended.
fn ask_outcomes(h: &Harness) -> Vec<(String, Option<epicradle_types::ApprovalSettlement>)> {
    h.kernel
        .policy_snapshot()
        .recent_audits
        .into_iter()
        .filter(|a| {
            a.tool_name == "write_file"
                && a.effect == epicradle_types::PolicyEffect::RequireApproval
        })
        .map(|a| (a.target, a.settled))
        .collect()
}

#[tokio::test]
async fn the_policy_log_says_how_each_ask_ended() {
    use epicradle_types::ApprovalSettlement::{Approved, Declined, Standing};
    let mut script = call_then_stop("write_file", json!({ "path": "one.txt", "content": "1" }));
    script.extend(call_then_stop(
        "write_file",
        json!({ "path": "two.txt", "content": "2" }),
    ));
    let mut h = harness(script);
    session(&mut h).await;

    // The first call asks, and the answer is "every write_file call in this chat".
    let asked = Asked::default();
    run_turn(&h, allow(ApprovalDecision::AllowSession), &asked).await;
    assert_eq!(asked.lock().unwrap().len(), 1);
    // The second is covered by it: no prompt (a prompt would be denied), and the log says so.
    run_turn(&h, allow(ApprovalDecision::Deny), &asked).await;
    assert_eq!(
        asked.lock().unwrap().len(),
        1,
        "the second call was not asked"
    );
    let outcomes = ask_outcomes(&h);
    assert_eq!(
        outcomes.iter().map(|(_, s)| *s).collect::<Vec<_>>(),
        [Some(Approved), Some(Standing)],
        "{outcomes:?}"
    );

    // A declined ask is recorded as declined.
    let mut h = harness(call_then_stop(
        "write_file",
        json!({ "path": "three.txt", "content": "3" }),
    ));
    session(&mut h).await;
    run_turn(&h, allow(ApprovalDecision::Deny), &Asked::default()).await;
    assert_eq!(
        ask_outcomes(&h).iter().map(|(_, s)| *s).collect::<Vec<_>>(),
        [Some(Declined)]
    );
}

#[tokio::test]
async fn configured_writes_skip_repeat_requests_without_granting_file_reads() {
    let data = tempdir().unwrap();
    let (cache, file) = outside_file("note.txt", "cache data");
    let root = cache.path();
    let mut script = call_then_stop(
        "request_folder_access",
        json!({"path": root, "write": true}),
    );
    script.extend(call_then_stop("read_file", json!({"path": file})));
    script.extend(call_then_stop(
        "request_folder_access",
        json!({"path": root, "write": true}),
    ));
    let mut h = harness(script);
    let config = data.path().join("config.json");
    std::fs::write(
        &config,
        json!({"sandbox":{"write_roots":[root]}}).to_string(),
    )
    .unwrap();
    h.kernel = h.kernel.with_global_settings(data.path());
    session(&mut h).await;
    let asked = Asked::default();
    let events = run_turn(&h, allow(ApprovalDecision::Deny), &asked).await;
    assert!(!tool_result(&events, "request_folder_access").0);
    assert!(asked.lock().unwrap().is_empty());
    let events = run_turn(&h, allow(ApprovalDecision::Deny), &asked).await;
    assert!(tool_result(&events, "read_file").0);
    assert_eq!(asked.lock().unwrap().len(), 1);

    // Removing the setting must revoke it without another grant surviving in memory.
    std::fs::write(&config, "{}").unwrap();
    run_turn(&h, allow(ApprovalDecision::Deny), &asked).await;
    assert_eq!(asked.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn trusted_project_read_roots_stop_applying_when_the_config_changes() {
    let data = tempdir().unwrap();
    let (cache, file) = outside_file("note.txt", "cache data");
    let read = || call_then_stop("read_file", json!({"path": file}));
    let mut script = read();
    script.extend(read());
    script.extend(read());
    let mut h = harness(script);
    let config = epicradle_types::EpiCradleSettings::workspace_path(h.ws.path());
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    let body = json!({"sandbox":{"read_roots":[cache.path()]}}).to_string();
    std::fs::write(&config, &body).unwrap();
    h.kernel = h.kernel.with_global_settings(data.path());
    session(&mut h).await;
    let asked = Asked::default();
    let first = run_turn(&h, allow(ApprovalDecision::Deny), &asked).await;
    assert!(tool_result(&first, "read_file").0);
    h.kernel.set_workspace_trusted(true).unwrap();
    let events = run_turn(&h, allow(ApprovalDecision::Deny), &asked).await;
    assert!(events.iter().any(|event| matches!(event,
        EventKind::ToolCallCompleted { output, .. } if !output.is_error && output.content.contains("cache data")
    )));
    assert_eq!(asked.lock().unwrap().len(), 1);
    std::fs::write(&config, format!("{body}\n")).unwrap();
    run_turn(&h, allow(ApprovalDecision::Deny), &asked).await;
    assert_eq!(asked.lock().unwrap().len(), 2);
    assert!(!h.kernel.policy_snapshot().repo_trusted);
}

#[tokio::test]
async fn cedar_forbid_cannot_be_overridden_by_config_or_an_approval_prompt() {
    let data = tempdir().unwrap();
    let cache = tempdir().unwrap();
    let mut h = harness(call_then_stop(
        "request_folder_access",
        json!({"path": cache.path(), "write": true}),
    ));
    std::fs::write(
        data.path().join("config.json"),
        json!({
            "sandbox": {"write_roots":[cache.path()]}
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(data.path().join("policy.cedar"),
        r#"@id("no-shared-writes") forbid(principal, action == Action::"sandbox_write", resource);"#).unwrap();
    h.kernel = h.kernel.with_global_settings(data.path());
    session(&mut h).await;
    let asked = Asked::default();
    let events = run_turn(&h, allow(ApprovalDecision::AllowAlways), &asked).await;
    assert!(asked.lock().unwrap().is_empty());
    let (error, content) = tool_result(&events, "request_folder_access");
    assert!(error && content.contains("no-shared-writes"), "{content}");
    assert_eq!(
        h.kernel.approval_grants(h.session).await.unwrap(),
        Vec::new()
    );
}

// The checkout root is a physical sibling of the harness's temporary workspace.
fn sibling() -> (tempfile::TempDir, PathBuf) {
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir(root.join(".git")).unwrap();
    (dir, root)
}

async fn grant_sibling(h: &Harness, root: &Path, write: bool) -> epicradle_runtime::ApprovalGrant {
    h.kernel
        .grant_approval(
            h.session,
            epicradle_runtime::ApprovalGrant::Folder {
                path: root.display().to_string(),
                write,
                always: false,
            },
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn sibling_writes_and_undo_never_touch_a_matching_primary_file() {
    let (_dir, root) = sibling();
    let mut script = call_then_stop(
        "write_file",
        json!({"repository": root, "path":"same.txt", "content":"one\n"}),
    );
    script.extend(call_then_stop(
        "edit_file",
        json!({"repository":root,"path":"same.txt","target":"one","replacement":"two"}),
    ));
    script.extend(call_then_stop("apply_patch", json!({"repository":root,"patch":"--- a/same.txt\n+++ b/same.txt\n@@ -1 +1 @@\n-two\n+three\n"})));
    let mut h = harness(script);
    let primary = h.ws.path().join("same.txt");
    let file = root.join("same.txt");
    std::fs::write(&primary, "three\n").unwrap();
    session(&mut h).await;
    let grant = grant_sibling(&h, &root, true).await;
    let asked = Asked::default();
    for (tool, expected) in [
        ("write_file", "one\n"),
        ("edit_file", "two\n"),
        ("apply_patch", "three\n"),
    ] {
        let events = run_turn(&h, allow(ApprovalDecision::AllowOnce), &asked).await;
        let (failed, text) = tool_result(&events, tool);
        assert!(!failed, "{tool}: {text}");
        assert!(text.contains(root.to_str().unwrap()));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), expected);
        assert_eq!(std::fs::read_to_string(&primary).unwrap(), "three\n");
        assert!(events.iter().any(|e| matches!(e, EventKind::FileSnapshot {repository:Some(repo),path,..} if repo.root == root && path == file.to_str().unwrap())));
    }
    assert_eq!(asked.lock().unwrap().len(), 3);
    assert!(h.kernel.rewind_to_seq(h.session, 1, true).await.is_err());
    let events = h.kernel.load_events(h.session).await.unwrap();
    let prompt = events
        .iter()
        .find(|e| matches!(e.kind, EventKind::TurnStarted { .. }))
        .unwrap()
        .seq;
    let checkpoint = events
        .iter()
        .find_map(|e| match &e.kind {
            EventKind::WorkspaceCheckpoint { checkpoint_id, .. } => Some(checkpoint_id.clone()),
            _ => None,
        })
        .expect("pre-turn checkpoint");
    let after = events.last().unwrap().seq;
    assert!(
        h.kernel
            .preview_rewind_to_seq(h.session, after)
            .await
            .unwrap_err()
            .to_string()
            .contains("sibling edit")
    );
    assert!(
        h.kernel
            .restore_checkpoint(h.session, checkpoint)
            .await
            .unwrap_err()
            .to_string()
            .contains("sibling edit")
    );
    assert!(
        h.kernel
            .rewind_prompt(h.session, prompt)
            .await
            .unwrap_err()
            .to_string()
            .contains("sibling edit")
    );
    assert!(
        h.kernel
            .rewind_file(h.session, "same.txt".into())
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        h.kernel
            .revoke_approval_grant(h.session, grant)
            .await
            .unwrap()
    );
    assert!(h.kernel.rewind_last_snapshot(h.session).await.is_err());
    grant_sibling(&h, &root, true).await;
    std::fs::write(&file, "user change").unwrap();
    assert!(h.kernel.rewind_last_snapshot(h.session).await.is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "user change");
    std::fs::write(&file, "three\n").unwrap();
    for expected in ["two\n", "one\n"] {
        assert_eq!(
            h.kernel
                .rewind_file(h.session, file.display().to_string())
                .await
                .unwrap()
                .as_deref(),
            file.to_str()
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), expected);
    }
    h.kernel
        .rewind_last_snapshot(h.session)
        .await
        .unwrap()
        .unwrap();
    assert!(!file.exists());
    assert_eq!(std::fs::read_to_string(&primary).unwrap(), "three\n");
}

#[tokio::test]
async fn sibling_selection_fails_closed_before_and_after_approval() {
    let (_dir, root) = sibling();
    let write = || {
        call_then_stop(
            "write_file",
            json!({"repository":root,"path":"result","content":"wrong"}),
        )
    };
    let mut script = write();
    script.extend(write());
    script.extend(write());
    script.extend(write());
    let mut h = harness(script);
    session(&mut h).await;
    let asked = Asked::default();
    run_turn(&h, allow(ApprovalDecision::AllowOnce), &asked).await;
    grant_sibling(&h, &root, false).await;
    run_turn(&h, allow(ApprovalDecision::AllowOnce), &asked).await;
    assert!(asked.lock().unwrap().is_empty());
    grant_sibling(&h, &root, true).await;
    run_turn(&h, allow(ApprovalDecision::AllowSession), &asked).await;
    assert_eq!(asked.lock().unwrap().len(), 1);
    let (tx, mut rx) = mpsc::channel::<ApprovalRequest>(1);
    let request = h
        .kernel
        .submit_turn(h.session, "go".into(), CancellationToken::new(), Some(tx));
    let parking = tempdir().unwrap();
    let replace = async {
        let req = rx.recv().await.unwrap();
        assert!(req.reason.contains(root.to_str().unwrap()));
        let old = parking.path().join("old");
        std::fs::rename(&root, &old).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        req.reply.send(ApprovalDecision::AllowOnce).unwrap();
        old
    };
    let (outcome, old) = tokio::join!(request, replace);
    outcome.unwrap();
    assert!(!root.join("result").exists());
    assert!(!old.join("result").exists());
    assert!(!h.ws.path().join("result").exists());
}

#[tokio::test]
async fn sibling_graph_uses_the_granted_root_and_no_primary_entities() {
    let (_dir, root) = sibling();
    std::fs::write(root.join("lib.rs"), "pub fn sibling_only() {}\n").unwrap();
    let mut h = harness(call_then_stop(
        "code_graph",
        json!({"repository":root,"action":"outline","path":"lib.rs"}),
    ));
    std::fs::write(h.ws.path().join("lib.rs"), "pub fn primary_only() {}\n").unwrap();
    session(&mut h).await;
    grant_sibling(&h, &root, false).await;
    let events = run_turn(&h, allow(ApprovalDecision::Deny), &Asked::default()).await;
    let (error, body) = tool_result(&events, "code_graph");
    assert!(
        !error && body.contains("sibling_only") && !body.contains("primary_only"),
        "{body}"
    );
}

#[tokio::test]
async fn sibling_git_requires_separate_trust_and_cannot_discover_other_checkouts() {
    let (_dir, root) = sibling();
    let git = |args: &[&str]| {
        let status = epicradle_types::process::std_command("git")
            .current_dir(&root)
            .env_clear()
            .envs(epicradle_sandbox::env::child_env())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(args)
            .status()
            .unwrap();
        assert!(status.success());
    };
    git(&["init", "-q"]);
    std::fs::write(root.join("only-sibling.txt"), "text").unwrap();
    let status = || call_then_stop("git_inspect", json!({"repository":root,"action":"status"}));
    let mut untrusted = harness(status());
    session(&mut untrusted).await;
    grant_sibling(&untrusted, &root, false).await;
    let asked = Asked::default();
    let events = run_turn(&untrusted, allow(ApprovalDecision::AllowOnce), &asked).await;
    assert!(tool_result(&events, "git_inspect").0);
    let mut trust = epicradle_policy::TrustStore::in_memory();
    trust.set_trusted(&root, true).unwrap();
    let mut h = harness_with_trust([status(), status(), status()].concat(), trust);
    session(&mut h).await;
    grant_sibling(&h, &root, false).await;
    std::fs::write(h.ws.path().join("only-primary.txt"), "primary").unwrap();
    let events = run_turn(&h, allow(ApprovalDecision::Deny), &asked).await;
    let (failed, text) = tool_result(&events, "git_inspect");
    assert!(
        !failed && text.contains("only-sibling.txt") && !text.contains("only-primary.txt"),
        "{text}"
    );
    git(&["config", "core.worktree", h.ws.path().to_str().unwrap()]);
    let events = run_turn(&h, allow(ApprovalDecision::Deny), &asked).await;
    assert!(events.iter().rev().any(|e| matches!(e, EventKind::ToolCallCompleted {output, ..} if output.is_error && output.content.contains("Git metadata"))));
    std::fs::rename(root.join(".git"), root.join("old-git")).unwrap();
    std::fs::write(root.join(".git"), "gitdir: old-git\n").unwrap();
    let events = run_turn(&h, allow(ApprovalDecision::Deny), &asked).await;
    assert!(events.iter().any(|e| matches!(e,EventKind::ToolCallCompleted {output,..} if output.is_error && output.content.contains("physical sibling"))));
    assert!(asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn sibling_grant_is_explicit_even_when_shell_writes_are_configured() {
    let (_dir, root) = sibling();
    let data = tempdir().unwrap();
    std::fs::write(
        data.path().join("config.json"),
        json!({"sandbox":{"write_roots":[root]}}).to_string(),
    )
    .unwrap();
    let mut script = call_then_stop("request_folder_access", json!({"path":root,"write":true}));
    script.extend(call_then_stop(
        "write_file",
        json!({"repository":root,"path":"old.txt","content":"new"}),
    ));
    let mut h = harness(script);
    h.kernel = h.kernel.with_global_settings(data.path());
    session(&mut h).await;
    let asked = Asked::default();
    run_turn(&h, allow(ApprovalDecision::AllowSession), &asked).await;
    assert_eq!(asked.lock().unwrap().len(), 1);
    std::fs::write(root.join("old.txt"), "old").unwrap();
    let events = run_turn(&h, allow(ApprovalDecision::AllowOnce), &asked).await;
    assert!(events.iter().any(|e| matches!(e, EventKind::ApprovalRequested {intent:Some(intent), reason,..} if intent.contains("Overwrite existing file") && reason.contains(root.to_str().unwrap()))));
    assert_eq!(
        std::fs::read_to_string(root.join("old.txt")).unwrap(),
        "new"
    );
}

#[tokio::test]
async fn sibling_edits_refuse_aliases_links_nested_repos_and_unsafe_patch_targets() {
    let (_dir, root) = sibling();
    let actual = root.join("my\u{202f}file.txt");
    std::fs::write(&actual, "old").unwrap();
    std::os::unix::fs::symlink(&actual, root.join("alias")).unwrap();
    std::fs::create_dir_all(root.join("nested/.git")).unwrap();
    let mut script = call_then_stop(
        "edit_file",
        json!({"repository":root,"path":"my file.txt","append":"bad"}),
    );
    for path in [
        "nested/test",
        "../escape",
        "alias",
        ".git/config",
        ".epicradle/config.json",
        "x/./test",
    ] {
        script.extend(call_then_stop(
            "write_file",
            json!({"repository":root,"path":path,"content":"bad"}),
        ));
    }
    script.extend(call_then_stop(
        "write_file",
        json!({"repository":format!("{}/.", root.display()),"path":"new","content":"bad"}),
    ));
    script.extend(call_then_stop("apply_patch", json!({"repository":root,"patch":"--- /dev/null\n+++ b/new\n@@ -0,0 +1 @@\n+bad\n--- /dev/null\n+++ b/../escape\n@@ -0,0 +1 @@\n+bad\n"})));
    let turns = script.len() / 2;
    let mut h = harness(script);
    session(&mut h).await;
    grant_sibling(&h, &root, true).await;
    let asked = Asked::default();
    for _ in 0..turns {
        let events = run_turn(&h, allow(ApprovalDecision::AllowOnce), &asked).await;
        let last = events
            .iter()
            .rev()
            .find_map(|e| match e {
                EventKind::ToolCallCompleted { output, .. } => Some(output),
                _ => None,
            })
            .unwrap();
        assert!(last.is_error, "{}", last.content);
    }
    assert_eq!(std::fs::read_to_string(actual).unwrap(), "old");
    assert!(!root.join("new").exists());
    assert!(!root.join("nested/test").exists());
    assert!(asked.lock().unwrap().len() <= 1);
}

#[tokio::test]
async fn sibling_denials_cover_absolute_and_relative_policy_plan_and_custom_policy() {
    let (_dir, root) = sibling();
    let data = tempdir().unwrap();
    let policy = format!(
        r#"
        @id("block-relative") forbid(principal, action == Action::"write_file", resource == Resource::"relative.txt");
        @id("block-absolute") forbid(principal, action == Action::"write_file", resource == Resource::"{}/absolute.txt");
    "#,
        root.display()
    );
    std::fs::write(data.path().join("policy.cedar"), policy).unwrap();
    let paths = ["relative.txt", "absolute.txt", "plan.txt", "custom.txt"];
    let script = paths
        .iter()
        .flat_map(|name| {
            call_then_stop(
                "write_file",
                json!({"repository":root,"path":name,"content":"denied"}),
            )
        })
        .collect();
    let mut h = harness(script);
    h.kernel = h.kernel.with_global_settings(data.path());
    session(&mut h).await;
    grant_sibling(&h, &root, true).await;
    let asked = Asked::default();
    for (path, why) in paths.into_iter().zip([
        "block-relative",
        "block-absolute",
        "Plan mode",
        "own Cedar policy",
    ]) {
        if path == "plan.txt" {
            h.kernel.set_approval_mode(ApprovalMode::ReadOnlyPlan);
        }
        if path == "custom.txt" {
            h.kernel.set_approval_mode(ApprovalMode::AutoApproveAll);
            std::fs::create_dir(root.join(".epicradle")).unwrap();
            std::fs::write(root.join(".epicradle/policy.cedar"), "").unwrap();
        }
        let events = run_turn(&h, allow(ApprovalDecision::AllowOnce), &asked).await;
        let result = events
            .iter()
            .rev()
            .find_map(|e| match e {
                EventKind::ToolCallCompleted { output, .. } => Some(output),
                _ => None,
            })
            .unwrap();
        assert!(
            result.is_error && result.content.contains(why),
            "{}",
            result.content
        );
        assert!(!root.join(path).exists());
        assert!(!h.ws.path().join(path).exists());
    }
    assert!(asked.lock().unwrap().is_empty());
}
