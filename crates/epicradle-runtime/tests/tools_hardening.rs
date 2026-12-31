#![allow(clippy::disallowed_methods)] // tests may spawn helper programs directly
use std::sync::Arc;

use epicradle_harness::load_workspace_harness;
use epicradle_runtime::process_manager::BackgroundProcessManager;
use epicradle_runtime::{
    ApprovalMode, InstallOptions, KernelConfig, LocalKernel, MockProvider, ToolContext,
    ToolRegistry, install_pack, install_pack_with, pack_tool_denial,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::{
    AttentionLevel, BudgetLimits, CrewmateSpec, EpiCradlePackManifest, MemoryTier,
    PackPermissionManifest, ScheduleSpec, TriggerKind,
};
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
    let reg = ToolRegistry::with_builtins();
    reg.get(tool)
        .unwrap()
        .execute(&ctx(ws), args)
        .await
        .unwrap()
}

#[tokio::test]
async fn glob_supports_braces_classes_and_segment_aware_star() {
    let dir = tempdir().unwrap();
    let ws = dir.path();
    std::fs::create_dir_all(ws.join("src/deep")).unwrap();
    for f in [
        "src/a.rs",
        "src/b.ts",
        "src/c.md",
        "src/deep/d.rs",
        "x1.txt",
        "xz.txt",
    ] {
        std::fs::write(ws.join(f), "x").unwrap();
    }
    let out = run(ws, "glob_files", json!({ "pattern": "*.{rs,ts}" })).await;
    let text = out.output.content;
    assert!(
        text.contains("src/a.rs") && text.contains("src/b.ts") && text.contains("src/deep/d.rs")
    );
    assert!(!text.contains("c.md"));

    let out = run(ws, "glob_files", json!({ "pattern": "x[0-9].txt" })).await;
    assert!(out.output.content.contains("x1.txt") && !out.output.content.contains("xz.txt"));

    // With a slash, `*` stays inside one directory and `**` crosses them.
    let out = run(ws, "glob_files", json!({ "pattern": "src/*.rs" })).await;
    assert!(out.output.content.contains("src/a.rs") && !out.output.content.contains("deep"));
    let out = run(ws, "glob_files", json!({ "pattern": "src/**/*.rs" })).await;
    assert!(out.output.content.contains("src/deep/d.rs"));
}

#[tokio::test]
async fn invalid_glob_is_an_error_not_a_silent_miss() {
    let dir = tempdir().unwrap();
    let reg = ToolRegistry::with_builtins();
    let err = reg
        .get("glob_files")
        .unwrap()
        .execute(&ctx(dir.path()), json!({ "pattern": "src/{a,b" }))
        .await;
    assert!(err.is_err());
}

#[tokio::test]
async fn capped_listings_say_how_much_was_left_out() {
    let dir = tempdir().unwrap();
    let ws = dir.path();
    for i in 0..30 {
        std::fs::write(ws.join(format!("f{i:02}.txt")), "needle\n").unwrap();
    }
    let out = run(
        ws,
        "glob_files",
        json!({ "pattern": "*.txt", "max_results": 10 }),
    )
    .await;
    assert!(
        out.output.content.contains("20 more not shown"),
        "{}",
        out.output.content
    );
    assert!(
        out.output.content.contains("f00.txt"),
        "sorted prefix is kept"
    );

    let out = run(ws, "list_dir", json!({ "max_entries": 10 })).await;
    assert!(
        out.output.content.contains("more not shown"),
        "{}",
        out.output.content
    );
}

#[tokio::test]
async fn grep_skips_binary_clips_long_lines_and_reports_the_cap() {
    let dir = tempdir().unwrap();
    let ws = dir.path();
    std::fs::write(ws.join("bin.dat"), b"needle\0\0binary").unwrap();
    std::fs::write(ws.join("long.js"), format!("needle {}\n", "z".repeat(5000))).unwrap();
    let out = run(ws, "grep_search", json!({ "pattern": "needle" })).await;
    let text = out.output.content;
    assert!(!text.contains("bin.dat"), "{text}");
    assert!(
        text.contains("long.js") && text.contains("chars]"),
        "{text}"
    );
    assert!(text.len() < 1000, "long line was clipped");

    let many = "needle line\n".repeat(200);
    std::fs::write(ws.join("many.txt"), many).unwrap();
    let out = run(
        ws,
        "grep_search",
        json!({ "pattern": "needle", "glob": "many.txt" }),
    )
    .await;
    assert!(
        out.output.content.contains("stopped at 150 results"),
        "{}",
        out.output.content
    );
}

#[tokio::test]
async fn patch_hunk_counts_are_validated() {
    let dir = tempdir().unwrap();
    let ws = dir.path();
    std::fs::write(ws.join("a.txt"), "one\ntwo\nthree\n").unwrap();
    let bad = "--- a/a.txt\n+++ b/a.txt\n@@ -1,3 +1,3 @@\n one\n-two\n+TWO\n";
    let out = run(ws, "apply_patch", json!({ "patch": bad })).await;
    assert!(out.output.is_error, "{}", out.output.content);
    assert!(
        out.output.content.contains("declares 3 old"),
        "{}",
        out.output.content
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("a.txt")).unwrap(),
        "one\ntwo\nthree\n"
    );

    let extra = "--- a/a.txt\n+++ b/a.txt\n@@ -1,2 +1,2 @@\n one\n-two\n+TWO\n three\n";
    let out = run(ws, "apply_patch", json!({ "patch": extra })).await;
    assert!(out.output.is_error, "{}", out.output.content);

    let good = "--- a/a.txt\n+++ b/a.txt\n@@ -1,3 +1,3 @@\n one\n-two\n+TWO\n three\n";
    let out = run(ws, "apply_patch", json!({ "patch": good })).await;
    assert!(!out.output.is_error, "{}", out.output.content);
    assert_eq!(
        std::fs::read_to_string(ws.join("a.txt")).unwrap(),
        "one\nTWO\nthree\n"
    );
}

#[tokio::test]
async fn patch_rename_reads_the_old_path_and_removes_it() {
    let dir = tempdir().unwrap();
    let ws = dir.path();
    std::fs::write(ws.join("old.txt"), "alpha\nbeta\n").unwrap();
    let patch = "--- a/old.txt\n+++ b/new.txt\n@@ -1,2 +1,2 @@\n alpha\n-beta\n+gamma\n";
    let out = run(ws, "apply_patch", json!({ "patch": patch })).await;
    assert!(!out.output.is_error, "{}", out.output.content);
    assert!(!ws.join("old.txt").exists());
    assert_eq!(
        std::fs::read_to_string(ws.join("new.txt")).unwrap(),
        "alpha\ngamma\n"
    );
    assert_eq!(out.snapshots.len(), 2);

    std::fs::write(ws.join("src.txt"), "q\n").unwrap();
    std::fs::write(ws.join("taken.txt"), "q\n").unwrap();
    let patch = "--- a/src.txt\n+++ b/taken.txt\n@@ -1 +1 @@\n-q\n+r\n";
    let out = run(ws, "apply_patch", json!({ "patch": patch })).await;
    assert!(out.output.is_error);
    assert!(ws.join("src.txt").exists());
}

#[tokio::test]
async fn new_files_use_the_umask_not_0600() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir().unwrap();
    let ws = dir.path();
    std::fs::write(ws.join("reference.txt"), "x").unwrap();
    let expected = std::fs::metadata(ws.join("reference.txt"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    let out = run(
        ws,
        "write_file",
        json!({ "path": "made.txt", "content": "hi" }),
    )
    .await;
    assert!(!out.output.is_error, "{}", out.output.content);
    let mode = std::fs::metadata(ws.join("made.txt"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, expected);
    assert_eq!(mode & 0o111, 0, "never executable");
}

#[tokio::test]
async fn file_manage_copies_directories_and_refuses_to_move_symlinks() {
    let dir = tempdir().unwrap();
    let ws = dir.path();
    std::fs::create_dir_all(ws.join("tree/sub")).unwrap();
    std::fs::write(ws.join("tree/a.txt"), "A").unwrap();
    std::fs::write(ws.join("tree/sub/b.txt"), "B").unwrap();
    let out = run(
        ws,
        "file_manage",
        json!({ "op": "copy", "path": "tree", "destination": "tree2" }),
    )
    .await;
    assert!(!out.output.is_error, "{}", out.output.content);
    assert_eq!(
        std::fs::read_to_string(ws.join("tree2/sub/b.txt")).unwrap(),
        "B"
    );
    assert!(ws.join("tree/a.txt").exists(), "source untouched");

    let out = run(
        ws,
        "file_manage",
        json!({ "op": "copy", "path": "tree", "destination": "tree/inner" }),
    )
    .await;
    assert!(out.output.is_error);

    std::os::unix::fs::symlink("tree/a.txt", ws.join("link.txt")).unwrap();
    let reg = ToolRegistry::with_builtins();
    let moved = reg
        .get("file_manage")
        .unwrap()
        .execute(
            &ctx(ws),
            json!({ "op": "move", "path": "link.txt", "destination": "moved.txt" }),
        )
        .await;
    assert!(moved.is_err() || moved.unwrap().output.is_error);
    assert!(ws.join("tree/a.txt").exists(), "target was not moved");
    assert!(!ws.join("moved.txt").exists());
}

#[tokio::test]
async fn read_file_still_reads_through_the_single_open() {
    let dir = tempdir().unwrap();
    let ws = dir.path();
    std::fs::write(ws.join("r.txt"), "line1\nline2\n").unwrap();
    let out = run(ws, "read_file", json!({ "path": "r.txt" })).await;
    assert!(
        out.output.content.contains("2: line2"),
        "{}",
        out.output.content
    );
    let out = run(ws, "read_file", json!({ "path": "." })).await;
    assert!(out.output.is_error, "directories are not regular files");
}

fn perms(shell: bool, network: bool) -> PackPermissionManifest {
    PackPermissionManifest {
        read_paths: vec!["src/**".into()],
        write_paths: vec!["docs/**".into()],
        allow_shell: shell,
        allow_network: network,
        max_daily_budget_usd: Some(2.0),
        requested_memory_tiers: vec![MemoryTier::VerifiedFact],
    }
}

fn pack(
    slug: &str,
    permissions: PackPermissionManifest,
    predicate: Option<&str>,
) -> EpiCradlePackManifest {
    let mut skills = std::collections::BTreeMap::new();
    skills.insert(
        "demo-skill".to_owned(),
        "---\ndescription: Demo skill for the pack tests.\n---\n\n# Demo\n\nDo the thing.\n"
            .to_owned(),
    );
    EpiCradlePackManifest {
        slug: slug.into(),
        version: "0.1.0".into(),
        name: "Demo".into(),
        description: "Demo pack".into(),
        crewmate: CrewmateSpec {
            slug: slug.into(),
            display_name: "Demo".into(),
            role: "Demo".into(),
            model_override: None,
            daily_budget_usd: Some(1.0),
            harness_overlay: None,
        },
        skills,
        schedules: predicate.map_or_default(|cmd| {
            vec![ScheduleSpec {
                slug: format!("{slug}-watch"),
                title: "Watch".into(),
                trigger: TriggerKind::IntervalWatch { interval_secs: 300 },
                crewmate_id: None,
                predicate_command: Some(cmd.into()),
                prompt_template: "{{delta}}".into(),
                attention: AttentionLevel::Digest,
                max_budget_usd: Some(1.0),
                taint_on_fire: false,
            }]
        }),
        permissions,
    }
}

fn kernel(ws: &std::path::Path) -> LocalKernel {
    LocalKernel::new(
        KernelConfig {
            workspace: ws.to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::AskAllMutating,
            max_tokens: 1024,
        },
        EventStore::open_in_memory().unwrap(),
        CasStore::open(ws.join(".cas")).unwrap(),
        Arc::new(MockProvider::demo()),
        ToolRegistry::with_builtins(),
        load_workspace_harness(ws).unwrap(),
    )
}

fn manifest_with_skill_write(mut p: PackPermissionManifest) -> PackPermissionManifest {
    p.write_paths.push(".epicradle/skills/demo-skill/**".into());
    p
}

#[test]
fn pack_tool_calls_are_checked_against_the_manifest() {
    let dir = tempdir().unwrap();
    let ws = dir.path();
    std::fs::create_dir_all(ws.join(".epicradle/packs")).unwrap();
    let write = |slug: &str, p: &PackPermissionManifest| {
        std::fs::write(
            ws.join(format!(".epicradle/packs/{slug}.json")),
            serde_json::to_string(p).unwrap(),
        )
        .unwrap();
    };
    write("locked", &perms(false, false));
    write("open", &perms(true, true));

    let denial = |slug: &str, tool: &str, args: Value| pack_tool_denial(ws, slug, tool, &args);

    // Undeclared shell and network are denied; declared ones pass.
    assert!(
        denial("locked", "shell", json!({ "command": "ls" }))
            .unwrap()
            .contains("allow_shell")
    );
    assert!(
        denial(
            "locked",
            "web_fetch",
            json!({ "url": "https://example.com" })
        )
        .unwrap()
        .contains("allow_network")
    );
    assert!(denial("open", "shell", json!({ "command": "ls" })).is_none());
    assert!(denial("open", "web_fetch", json!({ "url": "https://example.com" })).is_none());

    // Writes only inside write_paths; reads only inside read_paths.
    assert!(
        denial(
            "open",
            "write_file",
            json!({ "path": "docs/a.md", "content": "x" })
        )
        .is_none()
    );
    assert!(
        denial(
            "open",
            "write_file",
            json!({ "path": "src/a.rs", "content": "x" })
        )
        .unwrap()
        .contains("write_paths")
    );
    assert!(denial("open", "read_file", json!({ "path": "src/a.rs" })).is_none());
    assert!(
        denial("open", "read_file", json!({ "path": "secrets/a.txt" }))
            .unwrap()
            .contains("read_paths")
    );
    let patch = "--- a/src/x.rs\n+++ b/src/x.rs\n@@ -1 +1 @@\n-a\n+b\n";
    assert!(
        denial("open", "apply_patch", json!({ "patch": patch }))
            .unwrap()
            .contains("write_paths")
    );
    assert!(
        denial(
            "locked",
            "bg_process",
            json!({ "action": "start", "command": "x" })
        )
        .is_some()
    );
    assert!(denial("locked", "bg_process", json!({ "action": "list" })).is_none());

    // A crewmate that is not a pack is unrestricted; a corrupt file denies everything.
    assert!(denial("plain", "shell", json!({ "command": "ls" })).is_none());
    std::fs::write(ws.join(".epicradle/packs/broken.json"), "{ nope").unwrap();
    assert!(
        denial("broken", "read_file", json!({ "path": "src/a.rs" }))
            .unwrap()
            .contains("corrupt")
    );
}

#[tokio::test]
async fn install_rejects_packs_that_exceed_their_manifest() {
    let dir = tempdir().unwrap();
    let ws = dir.path();
    let k = kernel(ws);

    // Shell predicate without allow_shell.
    let p = pack(
        "needs-shell",
        manifest_with_skill_write(perms(false, false)),
        Some("git status"),
    );
    let err = install_pack(&k, &p).await.unwrap_err().to_string();
    assert!(err.contains("allow_shell"), "{err}");

    // Network predicate without allow_network.
    let p = pack(
        "needs-net",
        manifest_with_skill_write(perms(true, false)),
        Some("curl https://example.com"),
    );
    let err = install_pack(&k, &p).await.unwrap_err().to_string();
    assert!(err.contains("allow_network"), "{err}");

    // Skill path outside write_paths.
    let p = pack("no-write", perms(true, true), None);
    let err = install_pack(&k, &p).await.unwrap_err().to_string();
    assert!(err.contains("write_paths"), "{err}");

    // Budget above the declared cap.
    let mut over = pack(
        "over-budget",
        manifest_with_skill_write(perms(true, true)),
        None,
    );
    over.crewmate.daily_budget_usd = Some(50.0);
    let err = install_pack(&k, &over).await.unwrap_err().to_string();
    assert!(err.contains("cap"), "{err}");
    assert!(
        !ws.join(".epicradle/skills/demo-skill/SKILL.md").exists(),
        "nothing written on refusal"
    );
}

#[tokio::test]
async fn install_is_atomic_idempotent_and_never_clobbers_or_follows_symlinks() {
    let dir = tempdir().unwrap();
    let ws = dir.path();
    let k = kernel(ws);
    let p = pack(
        "ok-pack",
        manifest_with_skill_write(perms(true, false)),
        Some("git status"),
    );

    install_pack(&k, &p).await.unwrap();
    let skill = ws.join(".epicradle/skills/demo-skill/SKILL.md");
    assert!(skill.is_file());
    assert!(ws.join(".epicradle/packs/ok-pack.json").is_file());
    // Same pack again: identical content is fine.
    install_pack(&k, &p).await.unwrap();

    // A user-edited skill is not overwritten.
    std::fs::write(
        &skill,
        "---\ndescription: mine, hands off please.\n---\n\nUser text.\n",
    )
    .unwrap();
    let err = install_pack(&k, &p).await.unwrap_err().to_string();
    assert!(err.contains("already exists"), "{err}");
    assert!(
        std::fs::read_to_string(&skill)
            .unwrap()
            .contains("User text.")
    );
    // Unless asked to.
    install_pack_with(
        &k,
        &p,
        InstallOptions {
            overwrite_existing_skills: true,
        },
    )
    .await
    .unwrap();
    assert!(
        std::fs::read_to_string(&skill)
            .unwrap()
            .contains("Do the thing.")
    );

    // A symlinked skills directory is refused and nothing is written through it.
    let dir2 = tempdir().unwrap();
    let ws2 = dir2.path();
    let outside = tempdir().unwrap();
    std::fs::create_dir_all(ws2.join(".epicradle")).unwrap();
    let k2 = kernel(ws2);
    std::os::unix::fs::symlink(outside.path(), ws2.join(".epicradle/skills")).unwrap();
    let err = install_pack(&k2, &p).await;
    assert!(err.is_err());
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn bg_process_read_returns_as_soon_as_output_arrives() {
    let dir = tempdir().unwrap();
    let mgr = BackgroundProcessManager::new();
    let ws = dir.path().canonicalize().unwrap();
    let summary = mgr
        .start(&ws, "echo ready; sleep 20", None, None)
        .await
        .unwrap();
    let started = std::time::Instant::now();
    let (_, out) = mgr.read(&summary.process_id, 1024, 5000).await.unwrap();
    assert!(out.contains("ready"), "{out}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(3),
        "read waited the full time: {:?}",
        started.elapsed()
    );
    mgr.stop(&summary.process_id).await.unwrap();
}

#[tokio::test]
async fn bg_process_kills_leftover_children_when_the_leader_exits() {
    let dir = tempdir().unwrap();
    let mgr = BackgroundProcessManager::new();
    let ws = dir.path().canonicalize().unwrap();
    let summary = mgr
        .start(&ws, "sleep 60 & echo $!; exit 0", None, None)
        .await
        .unwrap();
    let (_, out) = mgr.read(&summary.process_id, 1024, 3000).await.unwrap();
    let child_pid: i32 = out
        .lines()
        .next()
        .unwrap_or_default()
        .trim()
        .parse()
        .unwrap_or_else(|err| panic!("expected child PID, got {out:?}: {err}"));
    let mut gone = false;
    for _ in 0..50 {
        let alive = std::process::Command::new("kill")
            .args(["-0", &child_pid.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success();
        if !alive {
            gone = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(gone, "leftover child {child_pid} still running");
}
