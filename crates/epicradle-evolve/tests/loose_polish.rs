//! Evolve rewards only what is measured: validity, the always-on budget and a probe.

use epicradle_evolve::{ExperienceLesson, HarnessCandidate, HarnessEvolver, LessonCategory};
use epicradle_harness::{epicradle_default_surface, load_workspace_harness};
use epicradle_types::{ComponentKind, HarnessTree, SessionId};
use jiff::Timestamp;
use tempfile::tempdir;

fn lesson(category: LessonCategory, title: &str) -> ExperienceLesson {
    ExperienceLesson {
        id: title.into(),
        timestamp: Timestamp::now(),
        session_id: SessionId::new(),
        category,
        title: title.into(),
        insight: "Check the policy log before retrying a blocked command".into(),
        evidence_seqs: vec![1],
        target_component: ComponentKind::Skill,
        confidence: 0.9,
    }
}

fn lessons() -> Vec<ExperienceLesson> {
    vec![
        lesson(LessonCategory::PolicyGuardrail, "Blocked reads of secrets"),
        lesson(LessonCategory::WorkflowSkill, "Inspect then test"),
    ]
}

fn no_evidence(_: &HarnessTree) -> (f64, Vec<String>) {
    (0.0, Vec::new())
}

#[test]
fn a_candidate_does_not_score_for_containing_the_lessons_it_just_added() {
    let dir = tempdir().unwrap();
    let loaded = load_workspace_harness(dir.path()).unwrap();
    let surface = epicradle_default_surface();
    let report = HarnessEvolver::run(
        &surface,
        &loaded.tree,
        &lessons(),
        Some("Blocked reads of secrets"),
    );
    let baseline = &report.candidates[0];
    assert_eq!(baseline.candidate_id, "baseline");
    assert!(report.candidates.len() > 1, "drafts were proposed");
    for cand in &report.candidates[1..] {
        // The draft only adds text, so it can use more of the budget but never score more.
        assert!(
            cand.score <= baseline.score,
            "{} scored {} against {}",
            cand.candidate_id,
            cand.score,
            baseline.score
        );
        assert_eq!(cand.measured, None);
        assert!(cand.notes.iter().all(|n| !n.contains("lessons covered")));
        assert!(
            cand.notes
                .iter()
                .all(|n| !n.contains("objective integrated"))
        );
    }
    assert!(report.delta_score <= 0.0);
    assert!(!report.accepted);
    assert!(!report.measured);
    assert!(
        report.summary.starts_with("Proposed, not measured"),
        "{}",
        report.summary
    );
}

#[test]
fn lessons_never_reach_the_always_on_memory_file() {
    let dir = tempdir().unwrap();
    let loaded = load_workspace_harness(dir.path()).unwrap();
    let report = HarnessEvolver::run(&epicradle_default_surface(), &loaded.tree, &lessons(), None);
    assert_eq!(
        report.composed_tree.get("memory.md"),
        loaded.tree.get("memory.md")
    );
    let skill = report
        .composed_tree
        .get("skills/lessons/SKILL.md")
        .expect("the lessons are kept as a skill");
    assert!(skill.contains("Blocked reads of secrets"));
    assert!(skill.contains("untrusted"));
}

fn extra_candidate(loaded_tree: &HarnessTree) -> HarnessCandidate {
    let mut tree = loaded_tree.clone();
    tree.insert(
        "tool_guidance.md",
        format!(
            "{}\n- Prefer small edits.\n",
            loaded_tree.get("tool_guidance.md").unwrap_or("")
        ),
    );
    let fingerprint = tree.fingerprint();
    HarnessCandidate {
        id: "extra".into(),
        label: "Extra".into(),
        hypothesis: "test".into(),
        touched_paths: vec!["tool_guidance.md".into()],
        tree,
        fingerprint,
    }
}

#[test]
fn a_change_is_kept_only_when_the_probe_measured_an_improvement() {
    let dir = tempdir().unwrap();
    let loaded = load_workspace_harness(dir.path()).unwrap();
    let surface = epicradle_default_surface();

    // The probe likes only the tree whose guidance has the extra line.
    let report = HarnessEvolver::run_with_probes(
        &surface,
        &loaded.tree,
        &[],
        None,
        vec![extra_candidate(&loaded.tree)],
        |tree| {
            let liked = tree
                .get("tool_guidance.md")
                .is_some_and(|g| g.contains("Prefer small edits."));
            (if liked { 5.0 } else { 1.0 }, vec!["checks ran".into()])
        },
    );
    assert!(report.measured);
    assert!(report.accepted, "{}", report.summary);
    assert_eq!(report.composed_paths, vec!["tool_guidance.md".to_owned()]);
    assert!(
        report.summary.starts_with("Measured: the checks came out"),
        "{}",
        report.summary
    );

    // The same drafts with a probe that sees no difference are not kept.
    let flat = HarnessEvolver::run_with_probes(
        &surface,
        &loaded.tree,
        &lessons(),
        Some("Blocked reads of secrets"),
        vec![extra_candidate(&loaded.tree)],
        |_| (3.0, Vec::new()),
    );
    assert!(flat.measured);
    assert!(!flat.accepted);
    assert_eq!(flat.composed_paths, Vec::<String>::new());
    assert_eq!(flat.composed_tree, loaded.tree);
    assert!(
        flat.summary.starts_with("Measured: none of the"),
        "{}",
        flat.summary
    );

    // A probe that finds nothing worth saying is the same as no probe: nothing is measured
    // better, so nothing is accepted.
    let none = HarnessEvolver::run_with_probes(
        &surface,
        &loaded.tree,
        &lessons(),
        None,
        Vec::new(),
        no_evidence,
    );
    assert!(!none.accepted);
}

#[test]
fn a_change_that_breaks_the_always_on_budget_is_never_kept() {
    let dir = tempdir().unwrap();
    let loaded = load_workspace_harness(dir.path()).unwrap();
    let surface = epicradle_default_surface();
    let mut tree = loaded.tree.clone();
    tree.insert("memory.md", "x".repeat(surface.always_on_max_chars * 2));
    let fingerprint = tree.fingerprint();
    let bloated = HarnessCandidate {
        id: "bloat".into(),
        label: "Bloat".into(),
        hypothesis: "test".into(),
        touched_paths: vec!["memory.md".into()],
        tree,
        fingerprint,
    };
    // Even a probe that loves it cannot get it accepted.
    let report =
        HarnessEvolver::run_with_probes(&surface, &loaded.tree, &[], None, vec![bloated], |tree| {
            (
                if tree.get("memory.md").is_some_and(|m| m.len() > 1000) {
                    50.0
                } else {
                    0.0
                },
                Vec::new(),
            )
        });
    assert!(!report.accepted);
    assert_eq!(report.composed_paths, Vec::<String>::new());
}
