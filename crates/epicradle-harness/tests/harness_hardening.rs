//! Loader tolerance (links, large skills, odd names) and bounded skill routing.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

use epicradle_harness::{ContextCompiler, epicradle_default_surface, load_workspace_harness};
use epicradle_types::HarnessTree;
use tempfile::tempdir;

fn skill(root: &Path, name: &str, description: &str, extra: &str) {
    let dir = root.join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {description}\n{extra}---\nDo the {name} thing."),
    )
    .unwrap();
}

#[test]
fn symlinked_claude_md_inside_the_workspace_loads() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("AGENTS.md"), "Shared project rules.").unwrap();
    symlink("AGENTS.md", dir.path().join("CLAUDE.md")).unwrap();
    let loaded = load_workspace_harness(dir.path()).unwrap();
    assert!(
        loaded
            .tree
            .get("memory.md")
            .unwrap()
            .contains("Shared project rules.")
    );
}

#[test]
fn links_that_leave_the_workspace_or_hit_secrets_are_skipped_not_fatal() {
    let outside = tempdir().unwrap();
    fs::write(outside.path().join("notes.md"), "OUTSIDE-SECRET").unwrap();
    let dir = tempdir().unwrap();
    fs::write(dir.path().join(".env"), "TOKEN=hunter2").unwrap();
    symlink(
        outside.path().join("notes.md"),
        dir.path().join("CLAUDE.md"),
    )
    .unwrap();
    symlink(".env", dir.path().join("AGENTS.md")).unwrap();
    symlink("missing.md", dir.path().join(".codex-missing")).unwrap();
    fs::create_dir_all(dir.path().join(".kiro")).unwrap();
    symlink(outside.path(), dir.path().join(".kiro/steering")).unwrap();
    let loaded = load_workspace_harness(dir.path()).unwrap();
    let memory = loaded.tree.get("memory.md").unwrap_or("");
    assert!(!memory.contains("OUTSIDE-SECRET"));
    assert!(!memory.contains("hunter2"));
}

#[test]
fn a_symlinked_skill_root_inside_the_workspace_is_used() {
    let dir = tempdir().unwrap();
    skill(
        &dir.path().join(".agents/skills"),
        "shared",
        "Shared skill.",
        "",
    );
    fs::create_dir_all(dir.path().join(".claude")).unwrap();
    symlink("../.agents/skills", dir.path().join(".claude/skills")).unwrap();
    let loaded = load_workspace_harness(dir.path()).unwrap();
    assert!(loaded.tree.get("skills/shared/SKILL.md").is_some());
}

#[test]
fn large_references_do_not_count_against_the_load_limits() {
    let dir = tempdir().unwrap();
    let root = dir.path().join(".agents/skills");
    skill(&root, "bulky", "Skill with a big corpus.", "");
    fs::create_dir_all(root.join("bulky/references")).unwrap();
    fs::create_dir_all(root.join("bulky/assets")).unwrap();
    // Each file is over the per-file limit; together they are over the total byte limit.
    for n in 0..10 {
        fs::write(
            root.join(format!("bulky/references/big{n}.txt")),
            vec![b'a'; 3 * 1024 * 1024],
        )
        .unwrap();
    }
    for n in 0..5000 {
        fs::write(root.join(format!("bulky/assets/f{n}")), b"x").unwrap();
    }
    let loaded = load_workspace_harness(dir.path()).unwrap();
    assert!(loaded.tree.get("skills/bulky/SKILL.md").is_some());
}

#[test]
fn a_skill_with_a_capital_letter_does_not_block_the_others() {
    let dir = tempdir().unwrap();
    let root = dir.path().join(".agents/skills");
    skill(&root, "good-one", "A fine skill.", "");
    fs::create_dir_all(root.join("BadName")).unwrap();
    fs::write(
        root.join("BadName/SKILL.md"),
        "---\ndescription: Capitals.\n---\nbody",
    )
    .unwrap();
    let loaded = load_workspace_harness(dir.path()).unwrap();
    assert!(loaded.tree.get("skills/good-one/SKILL.md").is_some());
    assert!(loaded.tree.get("skills/BadName/SKILL.md").is_none());
}

#[test]
fn skill_index_and_triggers_are_bounded() {
    let surface = epicradle_default_surface();
    let mut tree = HarnessTree::new();
    tree.insert("systemprompt.md", "You are an agent.");
    for n in 0..100 {
        tree.insert(
            format!("skills/s{n:03}/SKILL.md"),
            format!(
                "---\nname: s{n:03}\ndescription: {}\ntriggers: shared\n---\nInstructions {n}.",
                "word ".repeat(200)
            ),
        );
    }
    let bundle = ContextCompiler::compile(&surface, &tree, Vec::new(), Vec::new());
    // Every skill keeps its line; long descriptions share one cut-off, and the note says so.
    let listed = bundle.cached_prefix.matches("- `s").count();
    assert_eq!(listed, 100);
    assert!(bundle.cached_prefix.contains("descriptions are cut at"));
    assert!(
        bundle.cached_prefix.len() < 14_000,
        "{}",
        bundle.cached_prefix.len()
    );

    // Short descriptions all fit in full.
    let mut short = HarnessTree::new();
    short.insert("systemprompt.md", "You are an agent.");
    for n in 0..100 {
        short.insert(
            format!("skills/s{n:03}/SKILL.md"),
            format!("---\nname: s{n:03}\ndescription: Tiny.\n---\nBody."),
        );
    }
    let bundle = ContextCompiler::compile(&surface, &short, Vec::new(), Vec::new());
    assert_eq!(bundle.cached_prefix.matches("- `s").count(), 100);
    assert!(!bundle.cached_prefix.contains("not listed"));

    let chunks = ContextCompiler::match_triggered_skills(&surface, &tree, "please do shared work");
    assert_eq!(chunks.len(), 8);
}

#[test]
fn trigger_keywords_are_capped_and_oversized_skills_are_truncated() {
    let surface = epicradle_default_surface();
    let mut tree = HarnessTree::new();
    tree.insert("systemprompt.md", "You are an agent.");
    let many: Vec<String> = (0..100).map(|n| format!("kw{n}")).collect();
    tree.insert(
        "skills/many/SKILL.md",
        format!(
            "---\nname: many\ndescription: Many triggers.\ntriggers: [{}, {}]\n---\n{}",
            many.join(", "),
            "z".repeat(200),
            "body ".repeat(40_000)
        ),
    );
    let skill =
        epicradle_harness::skill::Skill::parse("many", tree.get("skills/many/SKILL.md").unwrap())
            .unwrap();
    assert_eq!(skill.triggers.len(), 32);
    assert!(skill.triggers.iter().all(|t| t.chars().count() <= 64));
    // A keyword past the cap is not a trigger; the capped ones still are.
    assert_eq!(
        ContextCompiler::match_triggered_skills(&surface, &tree, "kw99").len(),
        0
    );
    let hit = ContextCompiler::match_triggered_skills(&surface, &tree, "kw3");
    assert_eq!(hit.len(), 1);
    assert!(hit[0].content.len() <= 64 * 1024 + 64);
    assert!(hit[0].content.ends_with("[skill instructions truncated]"));
}
