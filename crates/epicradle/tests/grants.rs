#![allow(clippy::disallowed_methods)] // tests may spawn helper programs directly
use std::process::{Command, Output};

struct EpiCradle {
    workspace: tempfile::TempDir,
    data: tempfile::TempDir,
}

impl EpiCradle {
    fn new() -> Self {
        Self {
            workspace: tempfile::tempdir().unwrap(),
            data: tempfile::tempdir().unwrap(),
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_epicradle"))
            .env_remove("EPICRADLE_SOCKET")
            .env("HOME", self.data.path())
            .arg("--workspace")
            .arg(self.workspace.path())
            .arg("--data-dir")
            .arg(self.data.path())
            .arg("grants")
            .args(args)
            .output()
            .unwrap()
    }

    fn list(&self) -> serde_json::Value {
        let out = self.run(&["list", "--json"]);
        assert!(out.status.success(), "{}", stderr(&out));
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn folders_and_commands_can_be_allowed_listed_and_taken_away() {
    let epicradle = EpiCradle::new();
    let outside = tempfile::tempdir().unwrap();
    let outside_path = outside.path().to_str().unwrap();

    let empty = epicradle.list();
    assert_eq!(empty["folders"], serde_json::json!([]));
    assert_eq!(empty["commands"], serde_json::json!([]));

    let added = epicradle.run(&["add", "folder", outside_path, "--write"]);
    assert!(added.status.success(), "{}", stderr(&added));
    // Extra arguments after the command are not part of the allowed prefix.
    let added = epicradle.run(&["add", "command", "cargo", "test", "--release"]);
    assert!(added.status.success(), "{}", stderr(&added));
    assert!(
        String::from_utf8_lossy(&added.stdout).contains("`cargo test`"),
        "{}",
        String::from_utf8_lossy(&added.stdout)
    );

    let listed = epicradle.list();
    assert_eq!(listed["commands"], serde_json::json!(["cargo test"]));
    assert_eq!(listed["folders"].as_array().unwrap().len(), 1);
    assert_eq!(listed["folders"][0]["write"], true);
    let canonical = std::fs::canonicalize(outside.path()).unwrap();
    assert_eq!(
        listed["folders"][0]["path"].as_str().unwrap(),
        canonical.to_str().unwrap()
    );

    // The same file is read by a running chat, so the change must be on disk, per workspace.
    let other = EpiCradle {
        workspace: tempfile::tempdir().unwrap(),
        data: tempfile::tempdir().unwrap(),
    };
    assert_eq!(other.list()["commands"], serde_json::json!([]));

    let removed = epicradle.run(&["remove", "folder", outside_path]);
    assert!(removed.status.success(), "{}", stderr(&removed));
    let removed = epicradle.run(&["remove", "command", "cargo", "test", "-p", "x"]);
    assert!(removed.status.success(), "{}", stderr(&removed));
    let after = epicradle.list();
    assert_eq!(after["folders"], serde_json::json!([]));
    assert_eq!(after["commands"], serde_json::json!([]));

    let again = epicradle.run(&["remove", "command", "cargo", "test"]);
    assert!(!again.status.success(), "removing what is not there fails");
    assert!(
        stderr(&again).contains("not on the list"),
        "{}",
        stderr(&again)
    );
}

#[test]
fn what_a_prompt_would_refuse_is_refused_here_too() {
    let epicradle = EpiCradle::new();
    let inside = epicradle.workspace.path().to_str().unwrap().to_owned();
    for (args, why) in [
        (vec!["add", "folder", "/"], "the top of the disk"),
        (vec!["add", "folder", "/etc", "--write"], "a system folder"),
        (
            vec!["add", "folder", inside.as_str()],
            "the workspace itself",
        ),
        (vec!["add", "folder", "/no/such/folder"], "a missing folder"),
        (
            vec!["add", "command", "rm", "-rf", "target"],
            "a destructive command",
        ),
        (
            vec!["add", "command", "curl", "https://example.com"],
            "a network tool",
        ),
        (
            vec!["add", "command", "cargo"],
            "a tool without its subcommand",
        ),
    ] {
        let out = epicradle.run(&args);
        assert!(!out.status.success(), "{why} must be refused");
        assert!(!stderr(&out).trim().is_empty(), "{why} says why");
    }
    let listed = epicradle.list();
    assert_eq!(listed["folders"], serde_json::json!([]));
    assert_eq!(listed["commands"], serde_json::json!([]));
}
