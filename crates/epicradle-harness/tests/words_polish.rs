use epicradle_harness::{load_workspace_harness, memory_documents};
use std::fs;

#[test]
fn native_memory_adds_to_imported_instructions() {
    for source in ["AGENTS.md", "CLAUDE.md"] {
        let ws = tempfile::tempdir().unwrap();
        fs::write(ws.path().join(source), "Always run `make check`.\n").unwrap();
        fs::create_dir_all(ws.path().join(".epicradle")).unwrap();
        fs::write(
            ws.path().join(".epicradle/memory.md"),
            "Our staging host is blue.\n",
        )
        .unwrap();
        let loaded = load_workspace_harness(ws.path()).unwrap();
        let memory = loaded.tree.get("memory.md").unwrap();
        assert!(memory.contains("Always run `make check`."), "{memory}");
        assert!(memory.contains("Our staging host is blue."), "{memory}");
        // The operator's own text is told apart from the imported repository file.
        let docs = memory_documents(&loaded.tree);
        assert_eq!(docs.len(), 2, "{docs:?}");
        assert_eq!(docs[0].path, ".epicradle/memory.md");
        assert_eq!(docs[1].path, source);
        assert!(docs[1].text.contains("make check"));
    }
}

#[test]
fn empty_native_memory_keeps_imported_instructions() {
    let ws = tempfile::tempdir().unwrap();
    fs::write(ws.path().join("AGENTS.md"), "Use tabs.\n").unwrap();
    fs::create_dir_all(ws.path().join(".epicradle")).unwrap();
    fs::write(ws.path().join(".epicradle/memory.md"), "\n").unwrap();
    let loaded = load_workspace_harness(ws.path()).unwrap();
    assert!(loaded.tree.get("memory.md").unwrap().contains("Use tabs."));
}

use epicradle_harness::skill::Skill;
use epicradle_harness::{ContextCompiler, LoadedHarness, load_workspace_harness_with};
use std::path::Path;

fn write_skill(root: &Path, rel: &str, name: &str, description: &str) {
    let dir = root.join(rel);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {description}\n---\nDo the {name} thing.\n"),
    )
    .unwrap();
}

fn prefix(loaded: &LoadedHarness) -> String {
    ContextCompiler::compile(
        &loaded.surface,
        &loaded.tree,
        loaded.provenance.clone(),
        Vec::new(),
    )
    .cached_prefix
}

#[test]
fn index_keeps_the_routing_clause_past_character_300() {
    let ws = tempfile::tempdir().unwrap();
    let description = format!(
        "{} Don't use for unrelated chores.",
        "Builds things.".repeat(30)
    );
    assert!(description.chars().count() > 400 && description.chars().count() < 1024);
    write_skill(ws.path(), ".agents/skills/builder", "builder", &description);
    let loaded = load_workspace_harness_with(ws.path(), &[]).unwrap();
    assert!(prefix(&loaded).contains("Don't use for unrelated chores."));
}

#[test]
fn index_over_budget_shortens_evenly_and_says_so() {
    let ws = tempfile::tempdir().unwrap();
    let long = "Does a very particular job. ".repeat(30);
    for n in 0..60 {
        write_skill(
            ws.path(),
            &format!(".agents/skills/s{n:03}"),
            &format!("s{n:03}"),
            &long,
        );
    }
    let loaded = load_workspace_harness_with(ws.path(), &[]).unwrap();
    let text = prefix(&loaded);
    let section = text.split("# AVAILABLE SKILLS").nth(1).unwrap();
    assert!(section.len() < 13_000, "{}", section.len());
    assert_eq!(
        section.matches("- `s").count(),
        60,
        "every skill keeps its name"
    );
    assert!(section.contains("descriptions are cut at"), "{section}");
    assert!(section.contains("epicradle skill list"));
}

#[test]
fn index_with_far_too_many_skills_counts_what_it_leaves_out() {
    let ws = tempfile::tempdir().unwrap();
    for n in 0..400 {
        write_skill(
            ws.path(),
            &format!(".agents/skills/skill-number-{n:03}"),
            &format!("skill-number-{n:03}"),
            &"Describes a job in detail. ".repeat(10),
        );
    }
    let loaded = load_workspace_harness_with(ws.path(), &[]).unwrap();
    let section = prefix(&loaded);
    let section = section.split("# AVAILABLE SKILLS").nth(1).unwrap();
    assert!(section.len() < 13_000, "{}", section.len());
    assert!(section.contains("by name only"), "{section}");
}

#[test]
fn skills_one_category_deeper_are_found() {
    let ws = tempfile::tempdir().unwrap();
    write_skill(
        ws.path(),
        ".agents/skills/cloud/deploy-app",
        "deploy-app",
        "Deploys.",
    );
    write_skill(ws.path(), ".agents/skills/direct", "direct", "Direct.");
    let loaded = load_workspace_harness_with(ws.path(), &[]).unwrap();
    let source =
        epicradle_harness::skill::skill_source(&loaded.provenance, "skills/deploy-app/SKILL.md");
    assert_eq!(source, ".agents/skills/cloud/deploy-app/SKILL.md");
    assert!(loaded.tree.get("skills/direct/SKILL.md").is_some());
}

#[test]
fn user_level_skills_lose_to_workspace_skills_and_stay_off_the_model_path() {
    let ws = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    write_skill(
        ws.path(),
        ".agents/skills/shared",
        "shared",
        "Workspace copy.",
    );
    write_skill(home.path(), "shared", "shared", "User copy.");
    write_skill(home.path(), "cat/personal", "personal", "Personal helper.");
    // A script next to a user-level skill is not loaded at all.
    fs::create_dir_all(home.path().join("cat/personal/scripts")).unwrap();
    fs::write(home.path().join("cat/personal/scripts/run.sh"), "echo hi\n").unwrap();
    // A skill whose SKILL.md links outside its own folder is refused.
    #[cfg(unix)]
    {
        write_skill(
            home.path(),
            "outside-target",
            "outside-target",
            "Elsewhere.",
        );
        fs::create_dir_all(home.path().join("linked")).unwrap();
        std::os::unix::fs::symlink(
            home.path().join("outside-target/SKILL.md"),
            home.path().join("linked/SKILL.md"),
        )
        .unwrap();
    }
    let loaded = load_workspace_harness_with(ws.path(), &[home.path().to_path_buf()]).unwrap();
    assert!(
        loaded
            .tree
            .get("skills/shared/SKILL.md")
            .unwrap()
            .contains("Workspace copy.")
    );
    assert!(loaded.tree.get("skills/personal/SKILL.md").is_some());
    assert!(loaded.tree.get("skills/personal/scripts/run.sh").is_none());
    assert!(loaded.tree.get("skills/linked/SKILL.md").is_none());
    let text = prefix(&loaded);
    assert!(
        text.contains("`personal` (outside this workspace: load it with the `skill` tool)"),
        "{text}"
    );
    assert!(!text.contains("ask the user"), "{text}");
    // Without the user roots nothing leaks in.
    let bare = load_workspace_harness_with(ws.path(), &[]).unwrap();
    assert!(bare.tree.get("skills/personal/SKILL.md").is_none());
}

#[test]
fn a_binary_file_in_scripts_does_not_stop_the_load() {
    let ws = tempfile::tempdir().unwrap();
    write_skill(ws.path(), ".agents/skills/tool", "tool", "Uses a binary.");
    fs::create_dir_all(ws.path().join(".agents/skills/tool/scripts")).unwrap();
    fs::write(
        ws.path().join(".agents/skills/tool/scripts/blob.bin"),
        [0xff, 0xfe, 0x00, 0x80],
    )
    .unwrap();
    fs::write(
        ws.path().join(".agents/skills/tool/scripts/ok.sh"),
        "echo ok\n",
    )
    .unwrap();
    let loaded = load_workspace_harness_with(ws.path(), &[]).unwrap();
    assert!(loaded.tree.get("skills/tool/scripts/ok.sh").is_some());
    assert!(loaded.tree.get("skills/tool/scripts/blob.bin").is_none());
}

#[test]
fn a_skill_path_outside_the_workspace_loads_read_only_when_the_user_names_it() {
    let ws = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    write_skill(elsewhere.path(), "away", "away", "Lives elsewhere.");
    let mut loaded = load_workspace_harness_with(ws.path(), &[]).unwrap();
    assert!(
        loaded
            .include_skill(ws.path(), "../x/away/SKILL.md")
            .is_err()
    );
    let name = loaded
        .include_skill_at(&elsewhere.path().join("away/SKILL.md"))
        .unwrap();
    assert_eq!(name, "away");
    assert!(loaded.tree.get("skills/away/SKILL.md").is_some());
    let record = loaded
        .provenance
        .iter()
        .find(|p| p.target_path == "skills/away/SKILL.md")
        .unwrap();
    assert_eq!(record.format, "skill_external");
}

#[test]
fn skill_frontmatter_keeps_version_license_and_allowed_tools() {
    let document = "---\nname: report\ndescription: Makes reports.\nlicense: Apache-2.0\nmetadata:\n  version: 1.2.0\nallowed-tools: Read Grep Bash(git:*)\n---\nBody.\n";
    let skill = Skill::parse("report", document).unwrap();
    assert_eq!(skill.license.as_deref(), Some("Apache-2.0"));
    assert_eq!(skill.version.as_deref(), Some("1.2.0"));
    assert_eq!(skill.allowed_tools, ["Read", "Grep", "Bash(git:*)"]);
}
