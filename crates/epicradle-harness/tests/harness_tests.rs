use epicradle_harness::{
    ContextCompiler, autotrigger, epicradle_default_surface, load_workspace_harness, normalize_rel,
    validate_tree,
};
use epicradle_types::{ContextChunk, HarnessTree, TrustLevel};
use pretty_assertions::assert_eq;
use tempfile::tempdir;

#[test]
fn normalize_rel_rejects_traversal_and_absolute_paths() {
    assert!(normalize_rel("../secret.txt").is_err());
    assert!(normalize_rel("skills/../../etc/passwd").is_err());
    assert!(normalize_rel("/etc/passwd").is_err());
    assert_eq!(
        normalize_rel("./skills/rust/SKILL.md").unwrap(),
        "skills/rust/SKILL.md"
    );
}

#[test]
fn validator_catches_untriggered_skills_and_autotrigger_repairs_them() {
    let surface = epicradle_default_surface();
    let mut tree = HarnessTree::new();
    tree.insert("systemprompt.md", "You are a helpful agent.");
    tree.insert(
        "skills/rust_check/SKILL.md",
        "---\ndescription: Run cargo clippy and tests cleanly.\n---\nRun cargo test.",
    );

    let report = validate_tree(&surface, &tree);
    assert!(!report.is_valid());
    assert!(report.format_errors().contains("rust_check"));

    let fixed = autotrigger(&surface, &mut tree);
    assert_eq!(fixed, vec!["rust_check"]);

    let report_after = validate_tree(&surface, &tree);
    assert!(report_after.is_valid(), "{}", report_after.format_errors());
}

#[test]
fn validator_catches_always_on_cap_missing_scripts_and_bad_hooks() {
    let mut surface = epicradle_default_surface();
    surface.always_on_max_chars = 50;

    let mut tree = HarnessTree::new();
    tree.insert("systemprompt.md", "x".repeat(60));
    tree.insert(
        "guardrails.md",
        "Run scripts/missing_checker.py before finishing.",
    );
    tree.insert(
        "hooks.json",
        r#"{"hooks": {"BogusEvent": [{"hooks": [{"type": "command", "command": "echo hi"}]}]}}"#,
    );

    let report = validate_tree(&surface, &tree);
    assert!(!report.is_valid());
    let errs = report.format_errors();
    assert!(errs.contains("exceeding the 50 char cap"));
    assert!(errs.contains("scripts/missing_checker.py"));
    assert!(errs.contains("BogusEvent"));
}

#[test]
fn loader_imports_compat_files_and_compiler_preserves_cache_hash() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("AGENTS.md"), "Always use `cargo test`.").unwrap();
    std::fs::write(dir.path().join("CLAUDE.md"), "Keep diffs minimal.").unwrap();
    std::fs::create_dir_all(dir.path().join(".agents/skills/db_check")).unwrap();
    std::fs::write(
        dir.path().join(".agents/skills/db_check/SKILL.md"),
        "---\nname: db_check\ndescription: Verify SQLite migrations.\n---\nCheck schema.",
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join(".epicradle")).unwrap();
    std::fs::write(
        dir.path().join(".epicradle/guardrails.md"),
        "- When checking SQLite, use `db_check`.",
    )
    .unwrap();

    let loaded = load_workspace_harness(dir.path()).unwrap();
    let report = validate_tree(&loaded.surface, &loaded.tree);
    assert!(report.is_valid(), "{}", report.format_errors());
    assert!(loaded.tree.get("memory.md").unwrap().contains("AGENTS.md"));
    assert!(loaded.tree.get("memory.md").unwrap().contains("CLAUDE.md"));

    let b1 = ContextCompiler::compile(
        &loaded.surface,
        &loaded.tree,
        loaded.provenance.clone(),
        vec![],
    );
    let b2 = ContextCompiler::compile(
        &loaded.surface,
        &loaded.tree,
        loaded.provenance,
        vec![ContextChunk {
            label: "lsp:diagnostics".into(),
            trust: TrustLevel::WorkspaceData,
            content: "warning: unused variable".into(),
        }],
    );

    // KV Prompt-Cache Invariant: dynamic chunks must NEVER alter cached_prefix_hash!
    assert_eq!(b1.cached_prefix_hash, b2.cached_prefix_hash);
    assert_eq!(b1.census.skills, vec!["db_check"]);
}

#[test]
fn dynamic_skill_matching_preserves_cached_prefix_hash() {
    let surface = epicradle_default_surface();
    let mut tree = HarnessTree::new();
    tree.insert("systemprompt.md", "System role");
    tree.insert(
        "guardrails.md",
        "Read skills/sql-audit/SKILL.md when auditing SQL.",
    );
    tree.insert(
        "skills/sql-audit/SKILL.md",
        "---\ndescription: Audit SQL queries\ntriggers: postgres, migration\n---\n# SQL Audit\nAlways check indexes.",
    );

    let untriggered = ContextCompiler::match_triggered_skills(&surface, &tree, "Fix CSS padding");
    assert_eq!(untriggered.len(), 0);

    let by_slug = ContextCompiler::match_triggered_skills(&surface, &tree, "Run /sql-audit now");
    assert_eq!(by_slug.len(), 1);
    assert_eq!(by_slug[0].label, "skill:sql-audit");
    assert!(by_slug[0].content.contains("Always check indexes."));

    let by_trigger =
        ContextCompiler::match_triggered_skills(&surface, &tree, "Review this postgres schema");
    assert_eq!(by_trigger.len(), 1);

    let b_idle = ContextCompiler::compile(&surface, &tree, vec![], untriggered);
    let b_active = ContextCompiler::compile(&surface, &tree, vec![], by_slug);
    assert_eq!(b_idle.cached_prefix_hash, b_active.cached_prefix_hash);
}

#[test]
fn exporter_emits_claude_md_agents_md_and_portable_json() {
    let surface = epicradle_default_surface();
    let mut tree = HarnessTree::new();
    tree.insert("systemprompt.md", "# Core Role\nShip verified Rust.");
    tree.insert(
        "guardrails.md",
        "Read skills/audit/SKILL.md for security checks.",
    );
    tree.insert(
        "skills/audit/SKILL.md",
        "---\ndescription: Security audit\n---\nCheck Cedar rules.",
    );
    tree.insert(
        "sub_agents/reviewer/AGENT.md",
        "---\ndescription: Isolated code reviewer\n---\nReview diffs carefully.",
    );

    let claude = epicradle_harness::export_claude_md(&surface, &tree);
    assert!(claude.contains("Exported to CLAUDE.md"));
    assert!(claude.contains("Ship verified Rust."));
    assert!(claude.contains("`audit`"));
    assert!(claude.contains("`reviewer`"));

    let agents = epicradle_harness::export_agents_md(&surface, &tree);
    assert!(agents.contains("Exported to AGENTS.md"));
    assert!(agents.contains("Ship verified Rust."));

    let bundle = epicradle_harness::export_portable_bundle_json(&surface, &tree);
    assert_eq!(bundle["format"], "epicradle-harness-v1");
    assert_eq!(bundle["fingerprint"], tree.fingerprint().as_str());
    assert!(bundle["files"]["systemprompt.md"].is_string());
}

#[test]
fn match_triggered_skills_handles_non_ascii_prompts_without_panic() {
    let surface = epicradle_default_surface();
    let mut tree = HarnessTree::new();
    tree.insert("systemprompt.md", "System role");
    tree.insert(
        "guardrails.md",
        "Use skills/sec/SKILL.md when checking security.",
    );
    tree.insert(
        "skills/sec/SKILL.md",
        "---\ndescription: Security audit\ntriggers: café, security-check\n---\nCheck rules.",
    );

    let hits = ContextCompiler::match_triggered_skills(
        &surface,
        &tree,
        "café résumé 日本語 café_not_word security-check",
    );
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].label, "skill:sec");

    let no_partial =
        ContextCompiler::match_triggered_skills(&surface, &tree, "decaféinated 日本語");
    assert_eq!(no_partial.len(), 0);
}

#[test]
fn validation_matches_runtime_and_counts_unicode_scalars() {
    let surface = epicradle_default_surface();
    let mut tree = HarnessTree::new();
    tree.insert("systemprompt.md", "日".repeat(9000));
    assert!(validate_tree(&surface, &tree).is_valid());
    let bundle = ContextCompiler::compile(&surface, &tree, vec![], vec![]);
    assert_eq!(
        bundle.census.always_on_chars,
        bundle.cached_prefix.chars().count()
    );
    for (event, kind) in [
        ("PreCompact", "command"),
        ("PreToolUse", "http"),
        ("Stop", "wasm"),
    ] {
        tree.insert(
            "hooks.json",
            serde_json::json!({"hooks":{(event):[{"hooks":[{"type":kind,"command":"true"}]}]}})
                .to_string(),
        );
        assert!(!validate_tree(&surface, &tree).is_valid());
    }
}

#[cfg(unix)]
#[test]
fn links_and_partial_batches_are_rejected() {
    use std::{fs, os::unix::fs::symlink, path::Path};
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("a"), "old").unwrap();
    let mut batch = epicradle_harness::workspace::FileBatch::new(root).unwrap();
    batch.stage(Path::new("a"), Some(b"new")).unwrap();
    batch.stage(Path::new("b"), Some(b"value")).unwrap();
    symlink("a", root.join("b")).unwrap();
    assert!(batch.commit().is_err());
    assert_eq!(fs::read(root.join("a")).unwrap(), b"old");
    symlink(".", root.join(".epicradle")).unwrap();
    assert!(load_workspace_harness(root).is_err());
}

#[test]
fn standard_skill_needs_no_guardrail_and_resources_stay_lazy() {
    use std::fs;
    let dir = tempdir().unwrap();
    let root = dir.path().join(".agents/skills/check-data");
    for child in ["scripts/lib", "references", "assets"] {
        fs::create_dir_all(root.join(child)).unwrap();
    }
    let document = format!(
        "\u{feff}---\nname: check-data\nmetadata:\n  description: wrong\n  detail: {}\ndescription: >-\n  Check data:\n  summarize results.\ntriggers: [reports, 'Café']\nallowed-tools: Bash\n---\nRun scripts/lib/report.py. Read references/guide.md.",
        "x".repeat(800)
    );
    fs::write(root.join("SKILL.md"), document.replace('\n', "\r\n")).unwrap();
    fs::write(root.join("scripts/lib/report.py"), "print('HELPER')").unwrap();
    fs::write(root.join("references/guide.md"), "REFERENCE").unwrap();
    fs::write(root.join("assets/image.png"), [0xff, 0xfe]).unwrap();
    let loaded = load_workspace_harness(dir.path()).unwrap();
    let report = validate_tree(&loaded.surface, &loaded.tree);
    assert!(report.is_valid(), "{}", report.format_errors());
    assert!(!dir.path().join(".epicradle").exists());
    let bundle = ContextCompiler::compile(&loaded.surface, &loaded.tree, loaded.provenance, vec![]);
    assert!(
        bundle
            .cached_prefix
            .contains("Check data: summarize results.")
    );
    assert!(
        bundle
            .cached_prefix
            .contains(".agents/skills/check-data/SKILL.md")
    );
    for absent in ["REFERENCE", "HELPER", "report.py", "allowed-tools", "wrong"] {
        assert!(!bundle.cached_prefix.contains(absent));
    }
    for prompt in [
        "CAFÉ",
        "reports",
        "$check-data",
        "/check-data",
        "/skill check-data",
    ] {
        let hits = ContextCompiler::match_triggered_skills(&loaded.surface, &loaded.tree, prompt);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].trust, TrustLevel::WorkspaceData);
        assert!(hits[0].content.starts_with("Run scripts/"));
    }
    for prompt in [
        "reports_old",
        "/check-data-long",
        "/check-database",
        "unrelated",
    ] {
        assert_eq!(
            ContextCompiler::match_triggered_skills(&loaded.surface, &loaded.tree, prompt),
            Vec::<ContextChunk>::new()
        );
    }
}

#[test]
fn named_skill_invocation_is_exact_and_respects_manual_only() {
    let surface = epicradle_default_surface();
    let mut tree = HarnessTree::new();
    tree.insert(
        "skills/check/SKILL.md",
        "---\nname: check\ndescription: Automatic\n---\nCheck first.",
    );
    tree.insert("skills/review/SKILL.md", "---\nname: review\ndescription: Manual\ndisable-model-invocation: true\ntriggers:\n  - diff\n---\nReview first.");
    let matched = |prompt| ContextCompiler::match_triggered_skills(&surface, &tree, prompt);
    assert_eq!(matched("review the diff"), Vec::<ContextChunk>::new());
    assert_eq!(matched("/skill missing check"), Vec::<ContextChunk>::new());
    assert_eq!(matched("/review").len(), 1);
    assert_eq!(matched("/skill review\ncheck the diff").len(), 1);
    assert_eq!(
        matched("/skill review\ncheck the diff")[0].label,
        "skill:review"
    );
    assert!(
        !ContextCompiler::compile(&surface, &tree, vec![], vec![])
            .cached_prefix
            .contains("Manual")
    );
}

#[test]
fn malformed_skills_are_diagnosed_and_never_activated() {
    for document in [
        "---\nname: other\ndescription: test\n---\nbody",
        "---\nmetadata:\n  description: nested\n---\nbody",
        "---\ndescription: test\nbody",
        "---\ndescription: [broken\n---\nbody",
        "---\ndescription: test\ndescription: test\n---\nbody",
        "---\ndescription: '  '\n---\nbody",
        "---\ndescription: empty\n---\n  ",
    ] {
        let surface = epicradle_default_surface();
        let mut tree = HarnessTree::new();
        tree.insert("systemprompt.md", "use review");
        tree.insert("skills/review/SKILL.md", document);
        assert!(
            validate_tree(&surface, &tree)
                .format_errors()
                .contains("skills/review/SKILL.md"),
            "{document}"
        );
        assert_eq!(
            ContextCompiler::match_triggered_skills(&surface, &tree, "/review"),
            Vec::<ContextChunk>::new()
        );
    }
}

#[test]
fn duplicate_skills_do_not_inherit_shadowed_scripts() {
    use std::fs;
    let dir = tempdir().unwrap();
    for layer in [".agents", ".codex", ".claude", ".epicradle"] {
        let root = dir.path().join(format!("{layer}/skills/summary"));
        fs::create_dir_all(root.join("scripts")).unwrap();
        fs::write(
            root.join("SKILL.md"),
            format!("---\nname: summary\ndescription: {layer}\n---\nUse scripts/local.py"),
        )
        .unwrap();
        if layer != ".epicradle" {
            fs::write(root.join("scripts/local.py"), "print('wrong')").unwrap();
        }
    }
    let mut loaded = load_workspace_harness(dir.path()).unwrap();
    assert!(
        loaded
            .tree
            .get("skills/summary/SKILL.md")
            .unwrap()
            .contains(".epicradle")
    );
    assert!(loaded.tree.get("skills/summary/scripts/local.py").is_none());
    let report = validate_tree(&loaded.surface, &loaded.tree);
    assert!(report.is_valid(), "{}", report.format_errors());
    assert_eq!(report.issues.len(), 1);
    assert!(report.issues[0].message.contains("scripts/local.py"));
    assert!(
        loaded
            .include_skill(dir.path(), ".agents/skills/summary/SKILL.md")
            .is_err()
    );
    assert!(
        loaded
            .include_skill(dir.path(), "../outside/summary/SKILL.md")
            .is_err()
    );
    std::os::unix::fs::symlink(dir.path().join(".agents"), dir.path().join("alias")).unwrap();
    assert!(
        loaded
            .include_skill(dir.path(), "alias/skills/summary/SKILL.md")
            .is_err()
    );
}

#[test]
fn skill_frontmatter_rejects_yaml_anchors_but_keeps_ordinary_asterisks() {
    use epicradle_harness::skill::Skill;
    let bomb = "---\nname: bomb\ndescription: x\nx: &a [1,1,1,1]\ny: &b [*a,*a,*a,*a]\ntriggers: [*b, *b]\n---\nBody\n";
    let err = Skill::parse("bomb", bomb).unwrap_err();
    assert!(err.contains("anchors or aliases"), "{err}");

    let alias_only = "---\nname: bomb\ndescription: x\ntriggers:\n  - *a\n---\nBody\n";
    assert!(Skill::parse("bomb", alias_only).is_err());

    let fine = "---\nname: report\ndescription: \"*Bold* reports for R&D and Tom & Jerry\"\ntriggers: \"glob *.rs, a & b\"\n---\nUse **bold** and *args.\n";
    let skill = Skill::parse("report", fine).unwrap();
    assert_eq!(skill.description, "*Bold* reports for R&D and Tom & Jerry");
}
