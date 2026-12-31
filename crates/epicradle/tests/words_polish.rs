#![allow(clippy::disallowed_methods)] // tests may spawn helper programs directly
use std::{fs, path::Path, process::Command};

fn epicradle(ws: &Path, data: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_epicradle"))
        .env_remove("EPICRADLE_SOCKET")
        .env_remove("EPICRADLE_HOME")
        .env("HOME", data)
        .arg("--workspace")
        .arg(ws)
        .arg("--data-dir")
        .arg(data)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn init_keeps_repository_instructions_visible() {
    for source in ["AGENTS.md", "CLAUDE.md"] {
        let ws = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        fs::write(ws.path().join(source), "Repository rule: run make check.\n").unwrap();
        let before = epicradle(
            ws.path(),
            data.path(),
            &["export", "harness", "--format", "json"],
        );
        assert!(before.status.success());
        assert!(String::from_utf8_lossy(&before.stdout).contains("run make check"));
        let init = epicradle(ws.path(), data.path(), &["init"]);
        assert!(
            init.status.success(),
            "{}",
            String::from_utf8_lossy(&init.stderr)
        );
        let text = String::from_utf8_lossy(&init.stdout).into_owned();
        assert!(text.contains("epicradle doctor"), "{text}");
        assert!(!text.contains("fingerprint"), "{text}");
        assert!(!ws.path().join(".epicradle/memory.md").exists());
        assert!(!ws.path().join(".epicradle/hooks.json").exists());
        let after = epicradle(
            ws.path(),
            data.path(),
            &["export", "harness", "--format", "json"],
        );
        assert!(
            String::from_utf8_lossy(&after.stdout).contains("run make check"),
            "init hid {source}"
        );
    }
}

#[test]
fn export_keeps_the_users_own_text() {
    let ws = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    fs::write(ws.path().join("AGENTS.md"), "Repository rule: tabs.\n").unwrap();
    let target = ws.path().join("out/CLAUDE.md");
    let export = |format: &str| {
        let out = epicradle(
            ws.path(),
            data.path(),
            &[
                "export",
                "harness",
                "--format",
                format,
                "--out",
                target.to_str().unwrap(),
            ],
        );
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    // New file.
    export("claude-md");
    let first = fs::read_to_string(&target).unwrap();
    assert!(first.starts_with("<!-- BEGIN EPICRADLE EXPORT") && first.contains("tabs"));
    // File with a block: only the block changes.
    fs::write(&target, format!("Mine above\n\n{first}\nMine below\n")).unwrap();
    fs::write(ws.path().join("AGENTS.md"), "Repository rule: spaces.\n").unwrap();
    let said = export("claude-md");
    assert!(said.contains("Updated"), "{said}");
    let second = fs::read_to_string(&target).unwrap();
    assert!(second.starts_with("Mine above\n") && second.ends_with("Mine below\n"));
    assert!(second.contains("spaces") && !second.contains("tabs"));
    // File without a block: appended, and the user is told.
    fs::write(&target, "Only mine\n").unwrap();
    let said = export("agents-md");
    assert!(said.contains("added at the end"), "{said}");
    let third = fs::read_to_string(&target).unwrap();
    assert!(third.starts_with("Only mine\n\n<!-- BEGIN EPICRADLE EXPORT"));
}

fn write_skill(dir: &Path, name: &str, extra: &str) {
    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join("SKILL.md"),
        format!(
            "---\nname: {name}\ndescription: Does {name} work.\n{extra}---\nBody for {name}.\n"
        ),
    )
    .unwrap();
}

#[test]
fn skill_show_accepts_a_path_outside_the_workspace_and_prints_its_facts() {
    let ws = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let away = tempfile::tempdir().unwrap();
    write_skill(
        &away.path().join("away"),
        "away",
        "license: MIT\nmetadata:\n  version: 2.0.1\nallowed-tools: Read Bash\n",
    );
    let path = away.path().join("away/SKILL.md");
    let shown = epicradle(
        ws.path(),
        data.path(),
        &["skill", "show", path.to_str().unwrap()],
    );
    assert!(
        shown.status.success(),
        "{}",
        String::from_utf8_lossy(&shown.stderr)
    );
    assert!(String::from_utf8_lossy(&shown.stdout).contains("Body for away."));
    let note = String::from_utf8_lossy(&shown.stderr);
    assert!(
        note.contains("version 2.0.1") && note.contains("license MIT"),
        "{note}"
    );
    assert!(note.contains("grants nothing by itself"), "{note}");
    // The user's own folder is also a skill root, and the model-facing list says so.
    write_skill(&data.path().join(".agents/skills/mine"), "mine", "");
    let list = epicradle(ws.path(), data.path(), &["skill", "list", "--json"]);
    let rows: serde_json::Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(rows[0]["name"], "mine");
    assert!(
        rows[0]["path"]
            .as_str()
            .unwrap()
            .ends_with(".agents/skills/mine/SKILL.md")
    );
}

#[test]
fn sessions_list_shows_when_model_title_and_a_copyable_id_newest_first() {
    let ws = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut store = epicradle_storage::EventStore::open(&data.path().join("events.db")).unwrap();
    let hash = epicradle_types::BlobHash::digest(b"x");
    let first = store
        .create_session(
            ws.path(),
            "Older chat about tests",
            "ollama/qwen",
            hash.clone(),
        )
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    let second = store
        .create_session(ws.path(), "Fix the login bug", "lmstudio/gemma", hash)
        .unwrap();
    drop(store);
    let out = epicradle(ws.path(), data.path(), &["sessions", "list"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(text.contains("just now"), "{text}");
    assert!(
        text.contains("lmstudio/gemma") && text.contains("Fix the login bug"),
        "{text}"
    );
    assert!(
        text.contains(&format!("epicradle resume {}", second.id)),
        "{text}"
    );
    assert!(!text.contains("events="), "{text}");
    assert!(
        text.find("Fix the login bug") < text.find("Older chat about tests"),
        "{text}"
    );
    let json = epicradle(ws.path(), data.path(), &["sessions", "list", "--json"]);
    let rows: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(rows[0]["id"], second.id.to_string());
    assert_eq!(rows[1]["id"], first.id.to_string());
    assert!(rows[0]["model"] == "lmstudio/gemma" && rows[0]["event_count"].is_number());
}

#[test]
fn top_level_help_is_grouped_and_in_plain_words() {
    let ws = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let out = epicradle(ws.path(), data.path(), &["--help"]);
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(text.find("Get started").unwrap() < text.find("Work with a team").unwrap());
    assert!(text.find("  init ").unwrap() < text.find("  skill ").unwrap());
    for jargon in ["c1..c8", "Spec DAG", "KV-cache", "ActionCard", "CAS"] {
        assert!(!text.contains(jargon), "{jargon} in help:\n{text}");
    }
    assert!(text.contains("Exit codes:"));
}

#[test]
fn exec_without_a_model_says_how_to_choose_one() {
    let ws = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_epicradle"))
        .env_remove("EPICRADLE_SOCKET")
        .env_remove("EPICRADLE_HOME")
        .env("HOME", data.path())
        .env("LMSTUDIO_URL", "http://127.0.0.1:9")
        .env("OLLAMA_URL", "http://127.0.0.1:9")
        .env("LLAMACPP_URL", "http://127.0.0.1:9")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .arg("--workspace")
        .arg(ws.path())
        .arg("--data-dir")
        .arg(data.path())
        .args(["exec", "hello"])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(err.contains("No model selected"), "{err}");
    assert!(
        err.contains("epicradle models") && err.contains("--model provider/name"),
        "{err}"
    );
    assert!(err.contains("epicradle config set model"), "{err}");
    assert!(
        !err.contains("toolbar") && !err.contains("Settings"),
        "{err}"
    );
}

#[test]
fn models_says_whether_a_local_runtime_answered_and_which_key_is_missing() {
    let ws = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_epicradle"))
        .env_remove("EPICRADLE_SOCKET")
        .env_remove("EPICRADLE_HOME")
        .env("HOME", data.path())
        .env("LMSTUDIO_URL", "http://127.0.0.1:9")
        .env("OLLAMA_URL", "http://127.0.0.1:9")
        .env("LLAMACPP_URL", "http://127.0.0.1:9")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .arg("--workspace")
        .arg(ws.path())
        .arg("--data-dir")
        .arg(data.path())
        .arg("models")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let line = |id: &str| {
        text.lines()
            .find(|l| l.trim_start().starts_with(id))
            .unwrap_or("")
            .to_owned()
    };
    assert!(line("ollama").contains("not running"), "{text}");
    assert!(line("llamacpp").contains("not running"), "{text}");
    assert!(
        line("anthropic").contains("no key (set ANTHROPIC_API_KEY)"),
        "{text}"
    );
    assert!(
        line("openai").contains("no key (set OPENAI_API_KEY)"),
        "{text}"
    );
    assert!(!text.contains("ready"), "{text}");
}
