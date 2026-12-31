use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use epicradle_swarm::{
    NodeRole, NodeStatus, SpecDag, SpecNode, SwarmConfig, SwarmError, SwarmOrchestrator,
    SwarmUpdate,
};
use pretty_assertions::assert_eq;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[test]
fn validates_cycles_and_exports_mermaid() {
    let cyclic = SpecDag {
        id: "dag-cycle".into(),
        title: "Cycle".into(),
        goal: "Test".into(),
        nodes: vec![
            SpecNode {
                id: "a".into(),
                title: "A".into(),
                role: NodeRole::Planner,
                prompt: "A".into(),
                depends_on: vec!["b".into()],
                status: NodeStatus::Pending,
                output_summary: None,
                duration_ms: None,
                error: None,
                required_capabilities: Vec::new(),
            },
            SpecNode {
                id: "b".into(),
                title: "B".into(),
                role: NodeRole::Coder,
                prompt: "B".into(),
                depends_on: vec!["a".into()],
                status: NodeStatus::Pending,
                output_summary: None,
                duration_ms: None,
                error: None,
                required_capabilities: Vec::new(),
            },
        ],
    };
    assert!(matches!(cyclic.validate(), Err(SwarmError::CycleDetected)));

    let demo = SpecDag::fixed_example_for_goal("Audit runtime");
    assert!(demo.validate().is_ok());
    let mmd = demo.to_mermaid();
    assert!(mmd.contains("flowchart LR"));
    assert!(mmd.contains("plan --> map_code"));
    assert!(mmd.contains("audit_policy --> synthesize"));
}

#[test]
fn parses_markdown_checklist_into_spec_dag() {
    let md = "\
- [x] spec: Draft design
- [ ] impl: Build core (depends: spec)
- [ ] test: Verify core (depends: impl)";
    let dag = SpecDag::from_markdown_checklist("Sprint", "Ship core", md);
    assert_eq!(dag.nodes.len(), 3);
    assert_eq!(dag.nodes[0].status, NodeStatus::Completed);
    assert_eq!(dag.nodes[2].depends_on, vec!["impl"]);
    assert_eq!(dag.ready_indices(), vec![1]);
}

#[tokio::test]
async fn orchestrates_diamond_dag_with_bounded_parallelism_and_context() {
    let dag = SpecDag::fixed_example_for_goal("Verify security");
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let (tx, mut rx) = mpsc::channel::<SwarmUpdate>(16);

    let a_clone = active.clone();
    let p_clone = peak.clone();
    let result = SwarmOrchestrator::execute(
        dag,
        SwarmConfig {
            max_concurrency: 2,
            fail_fast: false,
            ..SwarmConfig::default()
        },
        CancellationToken::new(),
        Some(tx),
        move |input| {
            let a = a_clone.clone();
            let p = p_clone.clone();
            async move {
                let now = a.fetch_add(1, Ordering::SeqCst) + 1;
                p.fetch_max(now, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(20)).await;
                a.fetch_sub(1, Ordering::SeqCst);
                Ok(format!(
                    "done:{}|up={}",
                    input.node.id,
                    if input.upstream_context.is_empty() {
                        0
                    } else {
                        input.upstream_context.lines().count()
                    }
                ))
            }
        },
    )
    .await
    .unwrap();

    assert_eq!(result.progress(), (4, 0, 0, 4));
    assert_eq!(result.progress_pct(), 100);
    // `map_code` and `audit_policy` run concurrently after `plan`.
    assert_eq!(peak.load(Ordering::SeqCst), 2);
    // `synthesize` received summaries from upstream nodes.
    let synth = result.nodes.iter().find(|n| n.id == "synthesize").unwrap();
    assert!(
        synth
            .output_summary
            .as_deref()
            .is_some_and(|s| s.contains("done:synthesize") && !s.ends_with("up=0"))
    );

    let mut updates = Vec::new();
    while let Ok(u) = rx.try_recv() {
        updates.push(u);
    }
    assert!(updates.len() >= 8);
}

#[tokio::test]
async fn propagates_failure_to_blocked_dependents_without_stalling_independent_branches() {
    let dag = SpecDag {
        id: "dag-fail".into(),
        title: "Failure".into(),
        goal: "Test isolation".into(),
        nodes: vec![
            SpecNode {
                id: "bad_root".into(),
                title: "Bad Root".into(),
                role: NodeRole::Coder,
                prompt: "fail".into(),
                depends_on: Vec::new(),
                status: NodeStatus::Pending,
                output_summary: None,
                duration_ms: None,
                error: None,
                required_capabilities: Vec::new(),
            },
            SpecNode {
                id: "child_of_bad".into(),
                title: "Blocked Child".into(),
                role: NodeRole::Verifier,
                prompt: "blocked".into(),
                depends_on: vec!["bad_root".into()],
                status: NodeStatus::Pending,
                output_summary: None,
                duration_ms: None,
                error: None,
                required_capabilities: Vec::new(),
            },
            SpecNode {
                id: "good_root".into(),
                title: "Independent".into(),
                role: NodeRole::Researcher,
                prompt: "ok".into(),
                depends_on: Vec::new(),
                status: NodeStatus::Pending,
                output_summary: None,
                duration_ms: None,
                error: None,
                required_capabilities: Vec::new(),
            },
        ],
    };

    let done = SwarmOrchestrator::execute(
        dag,
        SwarmConfig::default(),
        CancellationToken::new(),
        None,
        |input| async move {
            if input.node.id == "bad_root" {
                Err("boom".into())
            } else {
                Ok("ok".into())
            }
        },
    )
    .await
    .unwrap();

    assert_eq!(done.nodes[0].status, NodeStatus::Failed);
    assert_eq!(done.nodes[1].status, NodeStatus::Blocked);
    assert_eq!(done.nodes[2].status, NodeStatus::Completed);
}

#[tokio::test]
async fn pre_cancel_and_panics_leave_no_live_nodes() {
    for fail_fast in [true, false] {
        for cancelled in [true, false] {
            let token = CancellationToken::new();
            if cancelled {
                token.cancel();
            }
            let dag = SwarmOrchestrator::execute(
                SpecDag::fixed_example_for_goal("test"),
                SwarmConfig {
                    max_concurrency: 2,
                    fail_fast,
                    ..SwarmConfig::default()
                },
                token,
                None,
                |_| async { panic!("test worker") },
            )
            .await
            .unwrap();
            assert!(
                dag.nodes
                    .iter()
                    .all(|n| !matches!(n.status, NodeStatus::Pending | NodeStatus::Running))
            );
            assert_eq!(
                dag.nodes[0].status,
                if cancelled {
                    NodeStatus::Cancelled
                } else {
                    NodeStatus::Failed
                }
            );
        }
    }
}
