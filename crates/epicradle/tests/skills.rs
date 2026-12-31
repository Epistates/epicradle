#![allow(clippy::disallowed_methods)] // tests may spawn helper programs directly
use std::{fs, process::Command};

#[test]
fn inspect_skills_without_a_model_or_installation() {
    let ws = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_epicradle"))
            .env_remove("EPICRADLE_SOCKET")
            .env("HOME", data.path())
            .arg("--workspace")
            .arg(ws.path())
            .arg("--data-dir")
            .arg(data.path())
            .arg("skill")
            .args(args)
            .output()
            .unwrap()
    };
    let document = "---\nname: report\ndescription: >\n  Generate a\n  short report.\n---\nRead references/example.md.\n";
    fs::create_dir_all(ws.path().join("examples/report")).unwrap();
    fs::write(ws.path().join("examples/report/SKILL.md"), document).unwrap();
    let show = run(&["show", "examples/report/SKILL.md"]);
    assert!(
        show.status.success(),
        "{}",
        String::from_utf8_lossy(&show.stderr)
    );
    assert_eq!(show.stdout, document.as_bytes());
    assert!(!ws.path().join(".epicradle").exists());
    fs::create_dir_all(ws.path().join(".agents/skills")).unwrap();
    fs::rename(
        ws.path().join("examples/report"),
        ws.path().join(".agents/skills/report"),
    )
    .unwrap();
    let list = run(&["list", "--json"]);
    assert!(
        list.status.success(),
        "{}",
        String::from_utf8_lossy(&list.stderr)
    );
    let rows: serde_json::Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(rows[0]["description"], "Generate a short report.");
    assert_eq!(rows[0]["path"], ".agents/skills/report/SKILL.md");
    assert_eq!(run(&["show", "report"]).stdout, document.as_bytes());
    let missing = run(&["run", "absent"]);
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("unknown skill"));
    assert!(!data.path().join("events.db").exists());
}
