//! Restore a stopped, file-backed store and exercise the same paths an operator uses.
#![allow(clippy::disallowed_methods)]

use epicradle_runtime::checkpoint_store::{
    capture_workspace_checkpoint, diff_workspace_checkpoint, restore_workspace_checkpoint,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::{BlobHash, CheckpointKind, EventKind, TurnId};
use std::{fs, path::Path, process::Command};

fn doctor(ws: &Path, data: &Path, expected: bool) -> serde_json::Value {
    let output = Command::new(env!("CARGO_BIN_EXE_epicradle"))
        .env_remove("EPICRADLE_SOCKET")
        .env_remove("EPICRADLE_POLICY_SECRET")
        .arg("--workspace")
        .arg(ws)
        .arg("--data-dir")
        .arg(data)
        .args(["doctor", "--verify-blobs", "--json"])
        .output()
        .unwrap();
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.success(), expected, "{report}");
    assert_eq!(report["storage"]["event_store_ok"], true);
    assert_eq!(report["storage"]["cas_ok"], expected);
    let checks = &report["sandbox_checks"];
    let results = [
        &checks["launch"],
        &checks["workspace_write"],
        &checks["read_only"],
    ];
    assert_eq!(report["sandbox_ready"], results.iter().all(|v| **v == true));
    for pair in results.windows(2) {
        if pair[0] != true {
            assert!(pair[1].is_null(), "{checks}");
        }
    }
    if report["sandbox_ready"] == false {
        assert!(report["sandbox_guidance"].is_string());
    }
    report["storage"].clone()
}

#[test]
fn stopped_backup_replays_and_checks_every_checkpoint_file() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("project");
    let state = ws.join(".epicradle/state");
    let data = dir.path().join("original");
    let restored = dir.path().join("restored");
    let scratch = dir.path().join("scratch");
    fs::create_dir_all(&state).unwrap();
    fs::write(state.join("handoff.md"), "first").unwrap();
    // Exercise the parallel and deduplicated paths together.
    for i in 0..40 {
        fs::write(ws.join(format!("item-{i}")), [0xff, i % 20, 0]).unwrap();
    }
    let sid = {
        let cas = CasStore::open(data.join("blobs")).unwrap();
        let mut store = EventStore::open(&data.join("events.db")).unwrap();
        let sid = store
            .create_session(&ws, "Recovery", "mock", BlobHash::digest(b"test"))
            .unwrap()
            .id;
        let kind = capture_workspace_checkpoint(&ws, &cas, &scratch, "before").unwrap();
        assert!(matches!(
            kind,
            CheckpointKind::CasManifest { file_count: 40, .. }
        ));
        store
            .append_event(
                &sid,
                None,
                EventKind::WorkspaceCheckpoint {
                    checkpoint_id: "before".into(),
                    turn_id: TurnId::new(),
                    label: "before".into(),
                    kind,
                },
            )
            .unwrap();
        sid
    };
    fs::create_dir(&restored).unwrap();
    fs::copy(data.join("events.db"), restored.join("events.db")).unwrap();
    let source = CasStore::open(data.join("blobs")).unwrap();
    let cas = CasStore::open(restored.join("blobs")).unwrap();
    for hash in source.list_hashes().unwrap() {
        assert_eq!(cas.put(&source.get(&hash).unwrap().unwrap()).unwrap(), hash);
    }
    let report = doctor(&ws, &restored, true);
    assert_eq!(report["blob_verification"]["manifests"], 1);
    assert_eq!(report["blob_verification"]["references"], 20);
    let store = EventStore::open(&restored.join("events.db")).unwrap();
    let events = store.load_events(&sid, 1).unwrap();
    let EventKind::WorkspaceCheckpoint { kind, .. } = &events.last().unwrap().kind else {
        panic!("missing checkpoint")
    };
    drop(store);
    fs::write(state.join("handoff.md"), "other chat").unwrap();
    fs::write(ws.join("item-0"), [4, 5, 6]).unwrap();
    let before = cas.list_hashes().unwrap();
    assert_eq!(
        diff_workspace_checkpoint(&ws, &cas, &scratch, kind)
            .unwrap()
            .0,
        ["item-0"]
    );
    assert_eq!(
        cas.list_hashes().unwrap(),
        before,
        "preview should not create blobs"
    );
    let safety = capture_workspace_checkpoint(&ws, &cas, &scratch, "undo").unwrap();
    assert_eq!(
        restore_workspace_checkpoint(&ws, &cas, &scratch, kind).unwrap(),
        ["item-0"]
    );
    assert_eq!(fs::read(ws.join("item-0")).unwrap(), [0xff, 0, 0]);
    restore_workspace_checkpoint(&ws, &cas, &scratch, &safety).unwrap();
    assert_eq!(fs::read(ws.join("item-0")).unwrap(), [4, 5, 6]);
    assert_eq!(
        fs::read_to_string(state.join("handoff.md")).unwrap(),
        "other chat"
    );
    let files = epicradle_harness::workspace::WorkspaceFiles::open(&ws).unwrap();
    let receipts = fs::read_dir(files.journal_dir())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .map(|path| serde_json::from_slice::<serde_json::Value>(&fs::read(path).unwrap()).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(receipts.len(), 2);
    assert_ne!(receipts[0]["operation"], receipts[1]["operation"]);
    for receipt in receipts {
        assert_eq!(receipt["status"], "Committed");
        assert_eq!(receipt["changes"][0]["path"], "item-0");
    }
    assert!(!files.journal_dir().join("pending").exists());
    let hash = BlobHash::digest(&[0xff, 0, 0]);
    let blob = cas.root().join(hash.shard_prefix()).join(hash.as_str());
    fs::write(&blob, [9, 9, 9]).unwrap();
    let corrupt = doctor(&ws, &restored, false);
    assert!(
        corrupt["blob_error"]
            .as_str()
            .unwrap()
            .contains("integrity mismatch")
    );
    fs::remove_file(blob).unwrap();
    assert!(
        doctor(&ws, &restored, false)["blob_error"]
            .as_str()
            .unwrap()
            .contains("missing recovery blob")
    );
    assert!(restore_workspace_checkpoint(&ws, &cas, &scratch, kind).is_err());
    assert_eq!(fs::read(ws.join("item-0")).unwrap(), [4, 5, 6]);
}

#[test]
fn git_init_changes_the_backend_and_legacy_rewinds_preserve_live_state() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("project");
    let state = ws.join(".epicradle/state");
    let scratch = dir.path().join("scratch");
    fs::create_dir_all(&state).unwrap();
    fs::write(state.join("handoff.md"), "old").unwrap();
    fs::write(ws.join("source"), "old").unwrap();
    let cas = CasStore::open(dir.path().join("blobs")).unwrap();
    let capture = || capture_workspace_checkpoint(&ws, &cas, &scratch, "cp").unwrap();
    assert!(matches!(capture(), CheckpointKind::CasManifest { .. }));
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(&ws)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q"]);
    git(&["add", "-f", "."]);
    let old = CheckpointKind::GitTree {
        tree_oid: git(&["write-tree"]),
        base_head: None,
        ref_name: None,
    };
    let current = capture();
    assert!(matches!(current, CheckpointKind::GitTree { .. }));
    fs::write(state.join("handoff.md"), "new").unwrap();
    for cp in [current, old] {
        fs::write(ws.join("source"), "new").unwrap();
        assert_eq!(
            diff_workspace_checkpoint(&ws, &cas, &scratch, &cp)
                .unwrap()
                .0,
            ["source"]
        );
        assert_eq!(
            restore_workspace_checkpoint(&ws, &cas, &scratch, &cp).unwrap(),
            ["source"]
        );
        assert_eq!(fs::read_to_string(state.join("handoff.md")).unwrap(), "new");
        assert_eq!(fs::read_to_string(ws.join("source")).unwrap(), "old");
    }
}

#[test]
fn retained_git_checkpoint_survives_an_independent_backup() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let copy = dir.path().join("copy");
    let scratch = dir.path().join("scratch");
    let cas = CasStore::open(dir.path().join("blobs")).unwrap();
    let git = |root: &Path, args: &[&str]| {
        let out = Command::new("git")
            .current_dir(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    fs::create_dir(&source).unwrap();
    fs::create_dir(&copy).unwrap();
    git(&source, &["init", "-q"]);
    fs::write(source.join("item"), [0xff, 0]).unwrap();
    let cp = capture_workspace_checkpoint(&source, &cas, &scratch, "retained").unwrap();
    let CheckpointKind::GitTree {
        ref_name: Some(name),
        tree_oid,
        ..
    } = &cp
    else {
        panic!("checkpoint must have a retention ref")
    };
    // No branch points at this commit. Transfer only the retained checkpoint.
    git(&source, &["bundle", "create", "../backup.bundle", name]);
    git(&copy, &["init", "-q"]);
    git(
        &copy,
        &["fetch", "../backup.bundle", &format!("{name}:{name}")],
    );
    git(&copy, &["gc", "--prune=now"]);
    assert_eq!(
        git(&copy, &["rev-parse", &format!("{name}^{{tree}}")]),
        *tree_oid
    );
    fs::write(copy.join("item"), "changed").unwrap();
    let undo = capture_workspace_checkpoint(&copy, &cas, &scratch, "undo").unwrap();
    restore_workspace_checkpoint(&copy, &cas, &scratch, &cp).unwrap();
    assert_eq!(fs::read(copy.join("item")).unwrap(), [0xff, 0]);
    restore_workspace_checkpoint(&copy, &cas, &scratch, &undo).unwrap();
    assert_eq!(fs::read(copy.join("item")).unwrap(), b"changed");
}
