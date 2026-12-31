//! `Propose–Probe–Compose` engine operating strictly over `SurfaceSpec` + `HarnessTree`.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use epicradle_harness::{ContextCompiler, autotrigger, normalize_rel, validate_tree};
use epicradle_types::{BlobHash, HarnessTree, SurfaceSpec};
use serde::{Deserialize, Serialize};

use crate::EvolveError;
use crate::experience::{
    ExperienceLesson, ExperienceLibrary, LessonCategory, MAX_INSIGHT_CHARS, MAX_TITLE_CHARS,
    UNTRUSTED_NOTICE, sanitize_untrusted,
};

/// Longest objective written into a prompt file.
const MAX_OBJECTIVE_CHARS: usize = 200;

/// Proposed candidate mutation over the baseline [`HarnessTree`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessCandidate {
    /// Short candidate identifier (e.g., `"memory-distill"`).
    pub id: String,
    /// Human-readable label.
    pub label: String,
    /// Optimization hypothesis motivating the mutation.
    pub hypothesis: String,
    /// Relative harness paths added or modified by this candidate.
    pub touched_paths: Vec<String>,
    /// Complete mutated [`HarnessTree`].
    pub tree: HarnessTree,
    /// Deterministic BLAKE3 fingerprint of `tree`.
    pub fingerprint: BlobHash,
}

/// Deterministic validation + budget + coverage score produced during the `Probe` phase.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProbeScore {
    /// Candidate identifier (`"baseline"` for original tree).
    pub candidate_id: String,
    /// Display label.
    pub label: String,
    /// Whether `validate_tree` passed with zero errors.
    pub valid: bool,
    /// Number of validation issues reported.
    pub issue_count: usize,
    /// Always-on (`c1..c4`) character footprint.
    pub always_on_chars: usize,
    /// Always-on budget utilization percentage (`0.0..=100.0+`).
    pub budget_pct: f64,
    /// Validity and always-on budget headroom, plus whatever the probe measured. Text a
    /// candidate adds about itself (lesson titles, objective words) earns nothing.
    pub score: f64,
    /// What the probe measured for this tree, with its own notes. `None` when no probe ran.
    #[serde(default)]
    pub measured: Option<f64>,
    /// Diagnostic notes explaining score components.
    pub notes: Vec<String>,
}

/// Final outcome of one `Propose–Probe–Compose` pass.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvolutionReport {
    /// Fingerprint prior to evolution.
    pub baseline_fingerprint: BlobHash,
    /// Fingerprint of `composed_tree`.
    pub winner_fingerprint: BlobHash,
    /// Baseline probe score.
    pub baseline_score: f64,
    /// Final composed probe score.
    pub winner_score: f64,
    /// Score improvement (`winner_score - baseline_score`).
    pub delta_score: f64,
    /// True only when a probe measured the composed harness and it came out better than the
    /// baseline, it validates and it fits the always-on budget. Nothing else is accepted, and
    /// nothing is applied unless this is true.
    pub accepted: bool,
    /// Whether a probe ran. Without one the changes are only proposed.
    #[serde(default)]
    pub measured: bool,
    /// One plain-words statement of what happened and what to do next.
    #[serde(default)]
    pub summary: String,
    /// Probe results for baseline and every proposed candidate.
    pub candidates: Vec<ProbeScore>,
    /// Relative harness paths of the proposed (or, when measured, the improving) changes.
    pub composed_paths: Vec<String>,
    /// Final validated & autotriggered [`HarnessTree`].
    pub composed_tree: HarnessTree,
}

/// Optimization strategy for [`HarnessEvolver`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvolutionMode {
    /// Drafts changes and checks they are valid and fit the always-on budget. Nothing is run,
    /// so the result is "proposed, not measured" and is never applied.
    #[default]
    Static,
    /// Also runs the workspace checks (`epicradle eval`) on each draft. A change is kept only when
    /// those checks come out better than for the current instructions.
    Probe,
}

/// Deterministic `Propose–Probe–Compose` optimizer.
pub struct HarnessEvolver;

impl HarnessEvolver {
    /// Drafts changes from saved lessons and checks that they are valid and fit the always-on
    /// budget. Nothing is run to see whether they help, so the report says "proposed, not
    /// measured" and `accepted` is false.
    pub fn run(
        surface: &SurfaceSpec,
        baseline: &HarnessTree,
        lessons: &[ExperienceLesson],
        objective: Option<&str>,
    ) -> EvolutionReport {
        Self::evolve(
            surface,
            baseline,
            lessons,
            objective,
            Vec::new(),
            None::<&fn(&HarnessTree) -> (f64, Vec<String>)>,
        )
    }

    /// Like [`Self::run`], with `extra_candidates` and a `probe_eval(&tree)` that measures a
    /// tree (returning a number, higher is better, and notes). A change is kept only when the
    /// probe measured the composed result as better than the baseline.
    pub fn run_with_probes<F>(
        surface: &SurfaceSpec,
        baseline: &HarnessTree,
        lessons: &[ExperienceLesson],
        objective: Option<&str>,
        extra_candidates: Vec<HarnessCandidate>,
        probe_eval: F,
    ) -> EvolutionReport
    where
        F: Fn(&HarnessTree) -> (f64, Vec<String>),
    {
        Self::evolve(
            surface,
            baseline,
            lessons,
            objective,
            extra_candidates,
            Some(&probe_eval),
        )
    }

    fn evolve<F>(
        surface: &SurfaceSpec,
        baseline: &HarnessTree,
        lessons: &[ExperienceLesson],
        objective: Option<&str>,
        extra_candidates: Vec<HarnessCandidate>,
        probe_eval: Option<&F>,
    ) -> EvolutionReport
    where
        F: Fn(&HarnessTree) -> (f64, Vec<String>),
    {
        let measure = |probe: &mut ProbeScore, tree: &HarnessTree| {
            if let Some(eval) = probe_eval
                && probe.valid
            {
                let (value, notes) = eval(tree);
                probe.score += value;
                probe.measured = Some(value);
                probe.notes.extend(notes);
            }
        };
        let fits = |probe: &ProbeScore| probe.valid && probe.budget_pct <= 100.0;

        let mut base_probe = score_tree(surface, "baseline", "Baseline Harness", baseline);
        measure(&mut base_probe, baseline);

        let mut proposals = propose_candidates(surface, baseline, lessons, objective);
        proposals.extend(extra_candidates);

        let mut probe_scores = vec![base_probe.clone()];
        let mut kept_candidates = Vec::new();
        let mut proposed_count = 0usize;
        for cand in proposals {
            let mut probe = score_tree(surface, &cand.id, &cand.label, &cand.tree);
            measure(&mut probe, &cand.tree);
            if fits(&probe) {
                proposed_count += 1;
                // With a probe, only a measured improvement is kept. Without one, every
                // valid draft is shown as a proposal.
                let keep = match (probe.measured, base_probe.measured) {
                    (Some(now), Some(before)) => now > before,
                    _ => probe_eval.is_none(),
                };
                if keep {
                    kept_candidates.push(cand);
                }
            }
            probe_scores.push(probe);
        }

        // Compose the kept, non-conflicting file patches into a unified tree.
        let mut composed = baseline.clone();
        let mut composed_paths = Vec::new();
        for cand in &kept_candidates {
            for rel in &cand.touched_paths {
                if let Some(content) = cand.tree.get(rel) {
                    composed.insert(rel.clone(), content.to_owned());
                    if !composed_paths.contains(rel) {
                        composed_paths.push(rel.clone());
                    }
                }
            }
        }
        let repaired = autotrigger(surface, &mut composed);
        if !repaired.is_empty()
            && !composed_paths.is_empty()
            && !composed_paths.contains(&surface.autotrigger_file)
        {
            composed_paths.push(surface.autotrigger_file.clone());
        }

        let mut final_probe = score_tree(surface, "composed", "Composed Winner", &composed);
        measure(&mut final_probe, &composed);
        let baseline_fingerprint = baseline.fingerprint();
        let winner_fingerprint = composed.fingerprint();
        let delta_score = final_probe.score - base_probe.score;
        let measured = probe_eval.is_some();
        let accepted = measured
            && fits(&final_probe)
            && !composed_paths.is_empty()
            && matches!(
                (final_probe.measured, base_probe.measured),
                (Some(now), Some(before)) if now > before
            );
        let summary = summarize(
            measured,
            accepted,
            proposed_count,
            &composed_paths,
            final_probe
                .measured
                .zip(base_probe.measured)
                .map(|(a, b)| a - b),
        );

        EvolutionReport {
            baseline_fingerprint,
            winner_fingerprint,
            baseline_score: base_probe.score,
            winner_score: final_probe.score,
            delta_score,
            accepted,
            measured,
            summary,
            candidates: probe_scores,
            composed_paths,
            composed_tree: composed,
        }
    }
}

fn summarize(
    measured: bool,
    accepted: bool,
    proposed: usize,
    paths: &[String],
    gain: Option<f64>,
) -> String {
    let files = paths.join(", ");
    if !measured {
        if paths.is_empty() {
            return "Nothing to propose yet: there are no saved lessons to turn into instructions. Run /reflect in a few chats first.".into();
        }
        return format!(
            "Proposed, not measured. epiCradle drafted changes to {files} from your saved lessons, but nothing was run to check that they help, so none is applied. Read the diff and copy what you agree with, or run `epicradle evolve --mode probe` to check them against the workspace checks."
        );
    }
    if accepted {
        return format!(
            "Measured: the checks came out {:.1} better with changes to {files}.",
            gain.unwrap_or_default()
        );
    }
    if proposed == 0 {
        "Measured: no valid change was drafted, so nothing is kept.".into()
    } else {
        format!(
            "Measured: none of the {proposed} drafted change{} made the checks better, so nothing is kept.",
            if proposed == 1 { "" } else { "s" }
        )
    }
}

/// Materializes `composed_paths` from `tree` into `<workspace>/.epicradle/<rel>` safely.
pub fn apply_composed_tree(
    workspace: &Path,
    composed_paths: &[String],
    tree: &HarnessTree,
) -> Result<Vec<PathBuf>, EvolveError> {
    let epicradle_root = workspace.join(".epicradle");
    let mut batch = epicradle_harness::workspace::FileBatch::new(workspace)?;
    let mut written = Vec::new();
    for rel in composed_paths {
        let normalized = normalize_rel(rel)?;
        if !epicradle_harness::is_allowed(
            &epicradle_harness::epicradle_default_surface(),
            &normalized,
        ) {
            return Err(epicradle_harness::HarnessError::PathEscape(normalized).into());
        }
        let content = tree.get(rel).ok_or_else(|| {
            epicradle_harness::HarnessError::ValidationFailed(format!("missing {rel}"))
        })?;
        batch.stage(
            &Path::new(".epicradle").join(&normalized),
            Some(content.as_bytes()),
        )?;
        written.push(epicradle_root.join(normalized));
    }
    batch.commit()?;
    Ok(written)
}

fn propose_candidates(
    surface: &SurfaceSpec,
    baseline: &HarnessTree,
    lessons: &[ExperienceLesson],
    objective: Option<&str>,
) -> Vec<HarnessCandidate> {
    let mut cands = Vec::new();
    let objective_clean = objective.map(|o| sanitize_untrusted(o, MAX_OBJECTIVE_CHARS));
    let objective = objective_clean.as_deref().filter(|o| !o.is_empty());

    // Candidate 1: keep the lessons where the model reads them only when it asks (a skill),
    // never in the always-on files, so evolving cannot grow every request.
    if !lessons.is_empty() {
        let mut tree = baseline.clone();
        let skill_path = "skills/lessons/SKILL.md".to_owned();
        let mut skill_md = String::from(
            "---\nname: lessons\ndescription: Lessons epiCradle kept from earlier chats in this workspace. Read when starting work that resembles something that went wrong or right before.\n---\n\n# Lessons from earlier chats\n\n",
        );
        let _ = write!(skill_md, "{UNTRUSTED_NOTICE}\n\n");
        if let Some(obj) = objective {
            let _ = write!(skill_md, "Focus when these were gathered: {obj}\n\n");
        }
        let distilled = ExperienceLibrary::synthesize_memory_markdown(lessons, 4000);
        for line in distilled.lines().filter(|l| l.starts_with("- ")) {
            skill_md.push_str(line);
            skill_md.push('\n');
        }
        tree.insert(skill_path.clone(), skill_md);
        let _ = autotrigger(surface, &mut tree);
        let fp = tree.fingerprint();
        cands.push(HarnessCandidate {
            id: "lessons-skill".into(),
            label: "Keep lessons as an on-demand skill (c6)".into(),
            hypothesis: "Keep what earlier chats taught where it costs nothing until it is read."
                .into(),
            touched_paths: vec![skill_path],
            tree,
            fingerprint: fp,
        });
    }

    // Candidate 3: Package reusable workflow skill into on-demand c6 + autotrigger index.
    let skill_lessons: Vec<&ExperienceLesson> = lessons
        .iter()
        .filter(|l| l.category == LessonCategory::WorkflowSkill)
        .collect();
    if !skill_lessons.is_empty() {
        let mut tree = baseline.clone();
        let skill_path = "skills/evolved-workflow/SKILL.md".to_owned();
        let mut skill_md = String::from(
            "---\nname: evolved-workflow\ndescription: Proven multi-tool inspection workflow synthesized from past epiCradle runs.\n---\n\n# Evolved Workflow\n\n",
        );
        let _ = write!(skill_md, "{UNTRUSTED_NOTICE}\n\n");
        for l in skill_lessons {
            let _ = writeln!(
                skill_md,
                "- **{}**: {}",
                sanitize_untrusted(&l.title, MAX_TITLE_CHARS),
                sanitize_untrusted(&l.insight, MAX_INSIGHT_CHARS)
            );
        }
        tree.insert(skill_path.clone(), skill_md);
        let _ = autotrigger(surface, &mut tree);
        let touched = vec![skill_path];
        let fp = tree.fingerprint();
        cands.push(HarnessCandidate {
            id: "skill-extract".into(),
            label: "Extract On-Demand Workflow Skill (c6)".into(),
            hypothesis: "Move repeatable multi-step patterns to on-demand c6 without bloating always-on tokens.".into(),
            touched_paths: touched,
            tree,
            fingerprint: fp,
        });
    }

    cands
}

/// Scores only what can be measured without running anything: the tree validates, and how
/// much of the always-on budget it uses. Words a candidate adds about its own lessons or
/// objective earn nothing.
fn score_tree(
    surface: &SurfaceSpec,
    candidate_id: &str,
    label: &str,
    tree: &HarnessTree,
) -> ProbeScore {
    let report = validate_tree(surface, tree);
    let valid = report.is_valid();
    let bundle = ContextCompiler::compile(surface, tree, Vec::new(), Vec::new());
    let always_on_chars = bundle.census.always_on_chars;
    let budget_pct = bundle.census.always_on_budget_pct();

    let mut score = if valid { 60.0 } else { 0.0 };
    let mut notes = Vec::new();

    // Reward compact budget headroom (avoid bloat in c1..c4).
    if budget_pct <= 70.0 {
        score += 15.0 * (1.0 - (budget_pct / 100.0));
    } else if budget_pct <= 100.0 {
        score += 4.0;
    } else {
        score -= 30.0;
        notes.push("always_on budget exceeded".into());
    }

    ProbeScore {
        candidate_id: candidate_id.to_owned(),
        label: label.to_owned(),
        valid,
        issue_count: report.issues.len(),
        always_on_chars,
        budget_pct,
        score,
        measured: None,
        notes,
    }
}

/// Renders a unified diff preview over every file in `report.composed_paths`.
#[must_use]
pub fn render_evolution_diff(baseline: &HarnessTree, report: &EvolutionReport) -> String {
    if report.composed_paths.is_empty() {
        return "No harness changes proposed.".to_owned();
    }
    let mut chunks = Vec::new();
    for rel in &report.composed_paths {
        let before = baseline.get(rel).unwrap_or("");
        let after = report.composed_tree.get(rel).unwrap_or("");
        if before == after {
            continue;
        }
        let patch = similar::TextDiff::from_lines(before, after)
            .unified_diff()
            .context_radius(3)
            .header(
                &format!("a/.epicradle/{rel}"),
                &format!("b/.epicradle/{rel}"),
            )
            .to_string();
        chunks.push(patch);
    }
    if chunks.is_empty() {
        "No textual harness changes proposed.".to_owned()
    } else {
        chunks.join("\n")
    }
}
