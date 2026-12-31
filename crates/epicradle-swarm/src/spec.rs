//! Spec DAG data structures, cycle validation, Mermaid export, and builders.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use ulid::Ulid;

use crate::SwarmError;

/// Specialization role assigned to one node inside a [`SpecDag`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeRole {
    /// Decomposes goals and inspects constraints.
    Planner,
    /// Reads codebase, repo-map, and architecture without mutating.
    Researcher,
    /// Produces scoped code or spec changes.
    Coder,
    /// Reviews diffs, Cedar posture, and invariants.
    Reviewer,
    /// Executes tests and static checks (`cargo clippy`, `cargo test`).
    Verifier,
}

impl NodeRole {
    /// Concise human-readable role tag.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Planner => "Planner",
            Self::Researcher => "Researcher",
            Self::Coder => "Coder",
            Self::Reviewer => "Reviewer",
            Self::Verifier => "Verifier",
        }
    }
}

/// Lifecycle state of a [`SpecNode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeStatus {
    /// Waiting on dependencies or concurrency slot.
    Pending,
    /// Currently executing in parallel worker task.
    Running,
    /// Finished successfully with output summary.
    Completed,
    /// Failed during execution.
    Failed,
    /// Skipped because an upstream dependency failed.
    Blocked,
    /// Aborted due to cancellation or fail-fast.
    Cancelled,
}

impl NodeStatus {
    /// Human-readable status string.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pending => "Pending",
            Self::Running => "Running",
            Self::Completed => "Done",
            Self::Failed => "Failed",
            Self::Blocked => "Blocked",
            Self::Cancelled => "Cancelled",
        }
    }

    /// Single-character badge icon for compact TUI tables.
    pub const fn icon(self) -> &'static str {
        match self {
            Self::Pending => "○",
            Self::Running => "◔",
            Self::Completed => "✓",
            Self::Failed => "✗",
            Self::Blocked => "⊘",
            Self::Cancelled => "■",
        }
    }
}

/// One executable work unit inside a [`SpecDag`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecNode {
    /// Unique identifier within the DAG (e.g. `"plan"`, `"verify"`).
    pub id: String,
    /// Short display title.
    pub title: String,
    /// Execution specialization.
    pub role: NodeRole,
    /// Self-contained prompt / task brief handed to the worker.
    pub prompt: String,
    /// Upstream node IDs that must reach [`NodeStatus::Completed`] first.
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// Current lifecycle state.
    pub status: NodeStatus,
    /// Concise summary produced by the worker on completion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_summary: Option<String>,
    /// Execution wall-time in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Error message when `status == NodeStatus::Failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Optional peer capability tags required to run this node on the Crew Mesh.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_capabilities: Vec<String>,
}

/// Fewest tasks a planned graph may have: one task is not a plan.
pub const MIN_PLAN_TASKS: usize = 2;
/// Most tasks a planned graph may have, so a plan stays reviewable.
pub const MAX_PLAN_TASKS: usize = 12;

/// One task of a plan proposed by a planner, before it becomes a [`SpecNode`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedTask {
    /// Short unique id other tasks name in `depends_on`.
    pub id: String,
    /// Short display title.
    pub title: String,
    /// Which kind of worker runs it.
    pub role: NodeRole,
    /// Self-contained brief for the worker.
    pub prompt: String,
    /// Ids of tasks that must finish first.
    #[serde(default)]
    pub depends_on: Vec<String>,
}

/// Words Mermaid treats as syntax when they stand alone as a node id.
const MERMAID_RESERVED: [&str; 9] = [
    "end",
    "graph",
    "flowchart",
    "subgraph",
    "style",
    "class",
    "click",
    "default",
    "linkStyle",
];

/// Returns a Mermaid-safe node id. Plain ids stay as they are; anything else is hex-encoded,
/// which keeps ids distinct and keeps untrusted text out of the diagram syntax.
fn mermaid_id(id: &str) -> String {
    let plain = !id.is_empty()
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !MERMAID_RESERVED.contains(&id);
    if plain {
        return id.to_owned();
    }
    let mut out = String::from("n_");
    for b in id.bytes() {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Escapes text for use inside a quoted Mermaid label.
fn mermaid_label(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '"' => out.push_str("#quot;"),
            '<' => out.push_str("#lt;"),
            '>' => out.push_str("#gt;"),
            '[' => out.push_str("#91;"),
            ']' => out.push_str("#93;"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// Directed Acyclic Graph representing a structured engineering plan and live swarm state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecDag {
    /// Unique DAG execution identifier.
    pub id: String,
    /// Concise plan title.
    pub title: String,
    /// User goal that generated this specification DAG.
    pub goal: String,
    /// Ordered nodes inside the DAG.
    pub nodes: Vec<SpecNode>,
}

impl SpecDag {
    /// Validates node uniqueness, dependency references, and acyclicity via Kahn's algorithm.
    pub fn validate(&self) -> Result<(), SwarmError> {
        let mut by_id: HashMap<&str, usize> = HashMap::with_capacity(self.nodes.len());
        for (idx, node) in self.nodes.iter().enumerate() {
            if by_id.insert(node.id.as_str(), idx).is_some() {
                return Err(SwarmError::DuplicateNode(node.id.clone()));
            }
        }

        let mut indegree = vec![0usize; self.nodes.len()];
        let mut outgoing: Vec<Vec<usize>> = vec![Vec::new(); self.nodes.len()];

        for (idx, node) in self.nodes.iter().enumerate() {
            let mut seen_deps: HashSet<&str> = HashSet::new();
            for dep in &node.depends_on {
                let Some(&dep_idx) = by_id.get(dep.as_str()) else {
                    return Err(SwarmError::UnknownDependency {
                        node: node.id.clone(),
                        dependency: dep.clone(),
                    });
                };
                if dep_idx == idx {
                    return Err(SwarmError::CycleDetected);
                }
                if seen_deps.insert(dep.as_str()) {
                    outgoing[dep_idx].push(idx);
                    indegree[idx] += 1;
                }
            }
        }

        let mut q: VecDeque<usize> = indegree
            .iter()
            .enumerate()
            .filter_map(|(i, &d)| (d == 0).then_some(i))
            .collect();
        let mut visited = 0usize;

        while let Some(cur) = q.pop_front() {
            visited += 1;
            for &next in &outgoing[cur] {
                indegree[next] -= 1;
                if indegree[next] == 0 {
                    q.push_back(next);
                }
            }
        }

        if visited != self.nodes.len() {
            return Err(SwarmError::CycleDetected);
        }
        Ok(())
    }

    /// Checks that every node can be executed: it is either pending or already completed.
    ///
    /// A running, failed, blocked or cancelled node would never advance, so execution would stall.
    /// Callers that resume a stopped graph reset those nodes to pending first.
    pub fn validate_runnable(&self) -> Result<(), SwarmError> {
        for node in &self.nodes {
            if !matches!(node.status, NodeStatus::Pending | NodeStatus::Completed) {
                return Err(SwarmError::InvalidStatus {
                    node: node.id.clone(),
                    status: node.status.label(),
                });
            }
        }
        Ok(())
    }

    /// Returns indices of [`NodeStatus::Pending`] nodes whose dependencies are all [`NodeStatus::Completed`].
    pub fn ready_indices(&self) -> Vec<usize> {
        let status_by_id: HashMap<&str, NodeStatus> = self
            .nodes
            .iter()
            .map(|n| (n.id.as_str(), n.status))
            .collect();

        self.nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| {
                n.status == NodeStatus::Pending
                    && n.depends_on
                        .iter()
                        .all(|d| status_by_id.get(d.as_str()) == Some(&NodeStatus::Completed))
            })
            .map(|(idx, _)| idx)
            .collect()
    }

    /// Returns `(completed, running, failed_or_blocked, total)`.
    pub fn progress(&self) -> (usize, usize, usize, usize) {
        let mut completed = 0usize;
        let mut running = 0usize;
        let mut halted = 0usize;
        for n in &self.nodes {
            match n.status {
                NodeStatus::Completed => completed += 1,
                NodeStatus::Running => running += 1,
                NodeStatus::Failed | NodeStatus::Blocked | NodeStatus::Cancelled => halted += 1,
                NodeStatus::Pending => {}
            }
        }
        (completed, running, halted, self.nodes.len())
    }

    /// Returns integer percentage (`0..=100`) of completed nodes.
    pub fn progress_pct(&self) -> u16 {
        if self.nodes.is_empty() {
            return 100;
        }
        let (done, _, _, total) = self.progress();
        ((done * 100) / total).min(100) as u16
    }

    /// Exports a valid Mermaid `flowchart LR` diagram representing this DAG.
    pub fn to_mermaid(&self) -> String {
        let mut out = String::from("flowchart LR\n");
        for node in &self.nodes {
            let _ = writeln!(
                out,
                "    {}[\"{} ({}) [{}]\"]",
                mermaid_id(&node.id),
                mermaid_label(&node.title),
                node.role.label(),
                node.status.label()
            );
        }
        for node in &self.nodes {
            for dep in &node.depends_on {
                let _ = writeln!(out, "    {} --> {}", mermaid_id(dep), mermaid_id(&node.id));
            }
        }
        out
    }

    /// Builds a fixed four-task example graph (`plan`, then `map_code` and `audit_policy` in
    /// parallel, then `synthesize`) whatever the goal. It is not a plan for the goal: use it
    /// only where a fixed graph is the point (offline checks, tests, `--template`).
    pub fn fixed_example_for_goal(goal: impl Into<String>) -> Self {
        let goal = goal.into();
        let id = format!("dag-{}", Ulid::generate());
        Self {
            id,
            title: format!("Swarm Spec: {}", goal.chars().take(40).collect::<String>()),
            goal: goal.clone(),
            nodes: vec![
                SpecNode {
                    id: "plan".into(),
                    title: "Inspect & Decompose".into(),
                    role: NodeRole::Planner,
                    prompt: format!("Inspect Cargo.toml and outline architecture for goal: {goal}"),
                    depends_on: Vec::new(),
                    status: NodeStatus::Pending,
                    output_summary: None,
                    duration_ms: None,
                    error: None,
                    required_capabilities: Vec::new(),
                },
                SpecNode {
                    id: "map_code".into(),
                    title: "Build PageRank Repo-Map".into(),
                    role: NodeRole::Researcher,
                    prompt: format!("Build repo map and highlight central symbols for: {goal}"),
                    depends_on: vec!["plan".into()],
                    status: NodeStatus::Pending,
                    output_summary: None,
                    duration_ms: None,
                    error: None,
                    required_capabilities: Vec::new(),
                },
                SpecNode {
                    id: "audit_policy".into(),
                    title: "Verify Cedar Guardrails".into(),
                    role: NodeRole::Reviewer,
                    prompt: format!(
                        "Check Cedar policy protection on .env while working on: {goal}"
                    ),
                    depends_on: vec!["plan".into()],
                    status: NodeStatus::Pending,
                    output_summary: None,
                    duration_ms: None,
                    error: None,
                    required_capabilities: Vec::new(),
                },
                SpecNode {
                    id: "synthesize".into(),
                    title: "Verify & Synthesize Report".into(),
                    role: NodeRole::Verifier,
                    prompt: format!("Synthesize findings from parallel tracks for: {goal}"),
                    depends_on: vec!["map_code".into(), "audit_policy".into()],
                    status: NodeStatus::Pending,
                    output_summary: None,
                    duration_ms: None,
                    error: None,
                    required_capabilities: Vec::new(),
                },
            ],
        }
    }

    /// Builds a validated graph from the tasks a planner proposed for `goal`.
    ///
    /// The plan must have [`MIN_PLAN_TASKS`] to [`MAX_PLAN_TASKS`] tasks, each with a short
    /// unique id, a title and a prompt, and dependencies on tasks in the same plan only.
    pub fn from_plan(
        goal: impl Into<String>,
        title: &str,
        tasks: Vec<PlannedTask>,
    ) -> Result<Self, SwarmError> {
        let goal = goal.into();
        if !(MIN_PLAN_TASKS..=MAX_PLAN_TASKS).contains(&tasks.len()) {
            return Err(SwarmError::InvalidPlan(format!(
                "a plan needs {MIN_PLAN_TASKS} to {MAX_PLAN_TASKS} tasks, but it has {}",
                tasks.len()
            )));
        }
        let mut nodes = Vec::with_capacity(tasks.len());
        for task in tasks {
            let id = task.id.trim().to_owned();
            if id.is_empty()
                || id.len() > 40
                || !id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            {
                return Err(SwarmError::InvalidPlan(format!(
                    "task id `{id}` must be 1 to 40 letters, digits, `_` or `-`"
                )));
            }
            if task.title.trim().is_empty() || task.prompt.trim().is_empty() {
                return Err(SwarmError::InvalidPlan(format!(
                    "task `{id}` needs a title and a prompt"
                )));
            }
            nodes.push(SpecNode {
                id,
                title: task.title.trim().to_owned(),
                role: task.role,
                prompt: task.prompt.trim().to_owned(),
                depends_on: task.depends_on,
                status: NodeStatus::Pending,
                output_summary: None,
                duration_ms: None,
                error: None,
                required_capabilities: Vec::new(),
            });
        }
        let title = match title.trim() {
            "" => goal.chars().take(60).collect(),
            title => title.chars().take(80).collect(),
        };
        let dag = Self {
            id: format!("dag-{}", Ulid::generate()),
            title,
            goal,
            nodes,
        };
        dag.validate()?;
        Ok(dag)
    }

    /// Parses simple `- [ ] id: title (depends: a, b)` markdown checklist items into a [`SpecDag`].
    pub fn from_markdown_checklist(
        title: impl Into<String>,
        goal: impl Into<String>,
        markdown: &str,
    ) -> Self {
        let mut nodes = Vec::new();
        for (idx, line) in markdown.lines().enumerate() {
            let trimmed = line.trim();
            let Some(rest) = trimmed
                .strip_prefix("- [ ] ")
                .or_else(|| trimmed.strip_prefix("- [x] "))
            else {
                continue;
            };
            let completed = trimmed.starts_with("- [x] ");
            let (body, deps) = if let Some(paren_start) = rest.rfind("(depends:")
                && let Some(paren_end) = rest[paren_start..].find(')')
            {
                let dep_slice = &rest[paren_start + "(depends:".len()..paren_start + paren_end];
                let deps: Vec<String> = dep_slice
                    .split(',')
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .collect();
                (rest[..paren_start].trim(), deps)
            } else {
                (rest.trim(), Vec::new())
            };

            let (id, raw_title) = if let Some((left, right)) = body.split_once(':') {
                (left.trim().to_owned(), right.trim())
            } else {
                (format!("step_{}", idx + 1), body)
            };

            let (node_title, required_capabilities) = if let Some(cap_start) =
                raw_title.find("@cap(")
                && let Some(cap_end) = raw_title[cap_start..].find(')')
            {
                let caps_slice = &raw_title[cap_start + "@cap(".len()..cap_start + cap_end];
                let caps: Vec<String> = caps_slice
                    .split(',')
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .collect();
                let cleaned = format!(
                    "{} {}",
                    raw_title[..cap_start].trim(),
                    raw_title[cap_start + cap_end + 1..].trim()
                )
                .trim()
                .to_owned();
                (cleaned, caps)
            } else {
                (raw_title.to_owned(), Vec::new())
            };

            nodes.push(SpecNode {
                id,
                title: node_title.clone(),
                role: NodeRole::Coder,
                prompt: node_title,
                depends_on: deps,
                status: if completed {
                    NodeStatus::Completed
                } else {
                    NodeStatus::Pending
                },
                output_summary: None,
                duration_ms: None,
                error: None,
                required_capabilities,
            });
        }
        Self {
            id: format!("dag-{}", Ulid::generate()),
            title: title.into(),
            goal: goal.into(),
            nodes,
        }
    }
}
