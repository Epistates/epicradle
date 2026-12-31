use std::fs;
use std::path::Path;

use epicradle_harness::{ContextCompiler, load_workspace_harness_with};

fn write_skill(root: &Path, rel: &str, name: &str) {
    let dir = root.join(rel);
    fs::create_dir_all(dir.join("scripts")).unwrap();
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: Does {name}.\n---\nDo the {name} thing.\n"),
    )
    .unwrap();
    fs::write(dir.join("scripts/run.sh"), "echo hi\n").unwrap();
}

#[test]
fn a_skill_in_a_category_folder_keeps_its_scripts() {
    let ws = tempfile::tempdir().unwrap();
    write_skill(ws.path(), ".agents/skills/cloud/deploy-app", "deploy-app");
    write_skill(ws.path(), ".agents/skills/direct", "direct");
    let loaded = load_workspace_harness_with(ws.path(), &[]).unwrap();
    for name in ["deploy-app", "direct"] {
        assert_eq!(
            loaded.tree.get(&format!("skills/{name}/scripts/run.sh")),
            Some("echo hi\n"),
            "{name}"
        );
    }
    let record = loaded
        .provenance
        .iter()
        .find(|p| p.target_path == "skills/deploy-app/scripts/run.sh")
        .expect("the script has a provenance record");
    assert_eq!(
        record.source_path,
        ".agents/skills/cloud/deploy-app/scripts/run.sh"
    );
    let census =
        ContextCompiler::compile(&loaded.surface, &loaded.tree, loaded.provenance, vec![]).census;
    assert!(
        census
            .scripts
            .contains(&"skills/deploy-app/scripts/run.sh".to_owned())
    );
}

#[test]
fn user_level_skills_still_load_no_scripts() {
    let ws = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    write_skill(home.path(), "cat/personal", "personal");
    let loaded = load_workspace_harness_with(ws.path(), &[home.path().to_path_buf()]).unwrap();
    assert!(loaded.tree.get("skills/personal/SKILL.md").is_some());
    assert!(loaded.tree.get("skills/personal/scripts/run.sh").is_none());
}

#[test]
fn the_index_points_every_skill_at_the_skill_tool() {
    let ws = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    write_skill(ws.path(), ".agents/skills/direct", "direct");
    write_skill(home.path(), "personal", "personal");
    let loaded = load_workspace_harness_with(ws.path(), &[home.path().to_path_buf()]).unwrap();
    let prefix = ContextCompiler::compile(&loaded.surface, &loaded.tree, loaded.provenance, vec![])
        .cached_prefix;
    assert!(
        prefix.contains("load the skill with the `skill` tool"),
        "{prefix}"
    );
    assert!(
        prefix.contains("`personal` (outside this workspace: load it with the `skill` tool)"),
        "{prefix}"
    );
    assert!(!prefix.contains("ask the user to run"), "{prefix}");
}
