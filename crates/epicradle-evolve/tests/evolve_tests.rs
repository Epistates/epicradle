use std::fs;

use epicradle_evolve::{ExperienceLibrary, HarnessEvolver, LessonCategory, apply_composed_tree};
use epicradle_harness::{epicradle_default_surface, load_workspace_harness, validate_tree};
use epicradle_types::{
    EventEnvelope, EventId, EventKind, PolicyAuditEntry, PolicyEffect, SessionId, ToolCallId,
    ToolOutput, TurnId,
};
use jiff::Timestamp;
use pretty_assertions::assert_eq;
use tempfile::tempdir;

#[test]
fn experience_library_mines_persists_and_deduplicates_lessons() {
    let dir = tempdir().unwrap();
    let sid = SessionId::new();
    let tid = TurnId::new();

    let events = vec![
        EventEnvelope {
            seq: 1,
            id: EventId::new(),
            session_id: sid,
            parent_seq: None,
            timestamp: Timestamp::now(),
            kind: EventKind::PolicyEvaluated {
                turn_id: tid,
                audit: PolicyAuditEntry {
                    tool_name: "read_file".into(),
                    target: ".env".into(),
                    effect: PolicyEffect::Deny,
                    matched_policies: vec!["forbid-sensitive-paths".into()],
                    reason: "Forbidden by Cedar".into(),
                    eval_micros: 120,
                    tainted: false,
                    settled: None,
                },
            },
        },
        EventEnvelope {
            seq: 2,
            id: EventId::new(),
            session_id: sid,
            parent_seq: None,
            timestamp: Timestamp::now(),
            kind: EventKind::ToolCallCompleted {
                turn_id: tid,
                call_id: ToolCallId::new(),
                tool_name: "list_dir".into(),
                output: ToolOutput::ok("src/"),
                duration_ms: 2,
                full_output: None,
            },
        },
        EventEnvelope {
            seq: 3,
            id: EventId::new(),
            session_id: sid,
            parent_seq: None,
            timestamp: Timestamp::now(),
            kind: EventKind::ToolCallCompleted {
                turn_id: tid,
                call_id: ToolCallId::new(),
                tool_name: "read_file".into(),
                output: ToolOutput::ok("Cargo.toml"),
                duration_ms: 3,
                full_output: None,
            },
        },
        EventEnvelope {
            seq: 4,
            id: EventId::new(),
            session_id: sid,
            parent_seq: None,
            timestamp: Timestamp::now(),
            kind: EventKind::FileRewound {
                path: "src/lib.rs".into(),
                restored_hash: None,
            },
        },
    ];

    let mined = ExperienceLibrary::mine_session_events(sid, &events);
    assert!(
        mined
            .iter()
            .any(|l| l.category == LessonCategory::PolicyGuardrail)
    );
    assert!(
        mined
            .iter()
            .any(|l| l.category == LessonCategory::FailureRecovery)
    );
    assert!(
        mined
            .iter()
            .any(|l| l.category == LessonCategory::WorkflowSkill)
    );

    let mut lib = ExperienceLibrary::open(dir.path()).unwrap();
    let added = lib.record_lessons(mined.clone()).unwrap();
    assert_eq!(added, 3);
    assert_eq!(
        lib.record_lessons(mined).unwrap(),
        0,
        "deduplicates repeated lessons"
    );

    let reloaded = ExperienceLibrary::open(dir.path()).unwrap();
    assert_eq!(reloaded.lessons().len(), 3);
}

#[test]
fn harness_evolver_proposes_probes_composes_and_materializes_valid_tree() {
    let dir = tempdir().unwrap();
    let loaded = load_workspace_harness(dir.path()).unwrap();
    let surface = epicradle_default_surface();
    let sid = SessionId::new();
    let tid = TurnId::new();

    let events = vec![
        EventEnvelope {
            seq: 1,
            id: EventId::new(),
            session_id: sid,
            parent_seq: None,
            timestamp: Timestamp::now(),
            kind: EventKind::PolicyEvaluated {
                turn_id: tid,
                audit: PolicyAuditEntry {
                    tool_name: "read_file".into(),
                    target: ".env".into(),
                    effect: PolicyEffect::Deny,
                    matched_policies: vec!["forbid-sensitive-paths".into()],
                    reason: "Forbidden".into(),
                    eval_micros: 80,
                    tainted: false,
                    settled: None,
                },
            },
        },
        EventEnvelope {
            seq: 2,
            id: EventId::new(),
            session_id: sid,
            parent_seq: None,
            timestamp: Timestamp::now(),
            kind: EventKind::ToolCallCompleted {
                turn_id: tid,
                call_id: ToolCallId::new(),
                tool_name: "list_dir".into(),
                output: ToolOutput::ok("src/"),
                duration_ms: 1,
                full_output: None,
            },
        },
        EventEnvelope {
            seq: 3,
            id: EventId::new(),
            session_id: sid,
            parent_seq: None,
            timestamp: Timestamp::now(),
            kind: EventKind::ToolCallCompleted {
                turn_id: tid,
                call_id: ToolCallId::new(),
                tool_name: "repo_map".into(),
                output: ToolOutput::ok("src/lib.rs"),
                duration_ms: 4,
                full_output: None,
            },
        },
    ];

    let lessons = ExperienceLibrary::mine_session_events(sid, &events);
    let report = HarnessEvolver::run(
        &surface,
        &loaded.tree,
        &lessons,
        Some("Harden secret guardrails"),
    );

    // Nothing was run to check that the drafts help, so they are proposed, not accepted.
    assert!(!report.accepted);
    assert!(!report.measured);
    assert!(
        report.summary.starts_with("Proposed, not measured"),
        "{}",
        report.summary
    );
    assert_ne!(report.winner_fingerprint, report.baseline_fingerprint);
    assert!(validate_tree(&surface, &report.composed_tree).is_valid());
    // Lessons go to on-demand skills. The always-on files are not touched, except that each
    // new skill gets the one trigger line the harness requires of every skill.
    for rel in ["memory.md", "tool_guidance.md"] {
        assert_eq!(
            report.composed_tree.get(rel),
            loaded.tree.get(rel),
            "{rel} must stay as it was"
        );
        assert!(!report.composed_paths.contains(&rel.to_owned()), "{rel}");
    }
    let before = loaded.tree.get("guardrails.md").unwrap_or("");
    let after = report.composed_tree.get("guardrails.md").unwrap_or("");
    assert!(after.starts_with(before.trim_end()));
    for line in after[before.trim_end().len()..]
        .lines()
        .filter(|l| !l.trim().is_empty())
    {
        assert!(
            line.starts_with("- When ") && line.contains(" skill."),
            "only trigger lines may be added to the always-on file: {line}"
        );
    }
    assert!(!after.contains("Evolved Security Guardrails"));
    assert!(
        report
            .composed_tree
            .get("skills/lessons/SKILL.md")
            .is_some()
    );
    assert!(
        report
            .composed_tree
            .get("skills/evolved-workflow/SKILL.md")
            .is_some()
    );
    // The objective's words earn nothing: the same lessons score the same with or without it.
    let without_objective = HarnessEvolver::run(&surface, &loaded.tree, &lessons, None);
    for (with, without) in report.candidates.iter().zip(&without_objective.candidates) {
        assert_eq!(
            with.score.to_bits(),
            without.score.to_bits(),
            "{}",
            with.candidate_id
        );
    }

    let diff_preview = epicradle_evolve::render_evolution_diff(&loaded.tree, &report);
    assert!(diff_preview.contains("+++ b/.epicradle/skills/lessons/SKILL.md"));

    let written =
        apply_composed_tree(dir.path(), &report.composed_paths, &report.composed_tree).unwrap();
    assert_ne!(written.len(), 0);
    assert!(
        fs::read_to_string(dir.path().join(".epicradle/skills/lessons/SKILL.md"))
            .unwrap()
            .contains("untrusted")
    );
}

#[test]
fn skill_extract_only_materializes_skills_and_the_autotrigger_file_and_passes_reload_validation() {
    let dir = tempdir().unwrap();
    let loaded = load_workspace_harness(dir.path()).unwrap();
    let surface = epicradle_default_surface();
    let lessons = vec![epicradle_evolve::ExperienceLesson {
        id: "wf-1".into(),
        timestamp: Timestamp::now(),
        session_id: SessionId::new(),
        category: epicradle_evolve::LessonCategory::WorkflowSkill,
        title: "Repeated Workflow".into(),
        insight: "Inspect Cargo.toml then run unit checks".into(),
        evidence_seqs: vec![1, 2],
        target_component: epicradle_types::ComponentKind::Skill,
        confidence: 0.9,
    }];

    let report = HarnessEvolver::run(&surface, &loaded.tree, &lessons, None);
    assert!(!report.accepted, "nothing measured the change");
    assert!(
        report
            .composed_paths
            .contains(&"skills/evolved-workflow/SKILL.md".to_owned()),
        "got {:?}",
        report.composed_paths
    );
    assert!(
        report.composed_paths.contains(&"guardrails.md".to_owned()),
        "the autotrigger index lives in guardrails.md, got {:?}",
        report.composed_paths
    );
    assert!(
        !report
            .composed_paths
            .contains(&"evolved-workflow".to_owned()),
        "skill name must not be pushed into composed_paths"
    );

    apply_composed_tree(dir.path(), &report.composed_paths, &report.composed_tree).unwrap();
    let reloaded = load_workspace_harness(dir.path()).unwrap();
    assert!(
        validate_tree(&surface, &reloaded.tree).is_valid(),
        "reloaded harness after evolve --apply must remain valid"
    );
}
