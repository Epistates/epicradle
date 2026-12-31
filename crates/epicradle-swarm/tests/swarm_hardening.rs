//! Slow consumers, hung nodes, oversized context and untrusted graph text.

use std::time::{Duration, Instant};

use epicradle_swarm::{
    NodeStatus, SpecDag, SpecNode, SwarmConfig, SwarmError, SwarmOrchestrator, SwarmUpdate,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

fn node(id: &str, deps: &[&str]) -> SpecNode {
    SpecNode {
        id: id.into(),
        title: format!("Title {id}"),
        role: epicradle_swarm::NodeRole::Coder,
        prompt: "do it".into(),
        depends_on: deps.iter().map(|d| (*d).into()).collect(),
        status: NodeStatus::Pending,
        output_summary: None,
        duration_ms: None,
        error: None,
        required_capabilities: Vec::new(),
    }
}

fn dag(nodes: Vec<SpecNode>) -> SpecDag {
    SpecDag {
        id: "d".into(),
        title: "t".into(),
        goal: "g".into(),
        nodes,
    }
}

#[tokio::test]
async fn a_consumer_that_never_reads_does_not_stall_the_scheduler() {
    // Capacity one and nobody reading: every update past the first used to block the loop.
    let (tx, _rx) = mpsc::channel::<SwarmUpdate>(1);
    let started = Instant::now();
    let done = SwarmOrchestrator::execute(
        SpecDag::fixed_example_for_goal("g"),
        SwarmConfig {
            update_flush_timeout: Duration::from_millis(100),
            ..SwarmConfig::default()
        },
        CancellationToken::new(),
        Some(tx),
        |_| async { Ok("ok".to_owned()) },
    )
    .await
    .unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(done.nodes.iter().all(|n| n.status == NodeStatus::Completed));
}

#[tokio::test]
async fn cancel_is_honored_while_the_update_consumer_is_stuck() {
    let (tx, _rx) = mpsc::channel::<SwarmUpdate>(1);
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        trigger.cancel();
    });
    let started = Instant::now();
    let done = SwarmOrchestrator::execute(
        dag(vec![node("a", &[]), node("b", &[]), node("c", &[])]),
        SwarmConfig {
            update_flush_timeout: Duration::from_millis(100),
            ..SwarmConfig::default()
        },
        cancel,
        Some(tx),
        |_| async {
            tokio::time::sleep(Duration::from_secs(60)).await;
            Ok(String::new())
        },
    )
    .await
    .unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(done.nodes.iter().all(|n| n.status == NodeStatus::Cancelled));
}

#[tokio::test]
async fn updates_still_arrive_in_order_for_a_live_consumer() {
    let (tx, mut rx) = mpsc::channel::<SwarmUpdate>(1);
    let reader = tokio::spawn(async move {
        let mut seen = Vec::new();
        while let Some(update) = rx.recv().await {
            seen.push(update);
        }
        seen
    });
    SwarmOrchestrator::execute(
        dag(vec![node("a", &[]), node("b", &["a"])]),
        SwarmConfig::default(),
        CancellationToken::new(),
        Some(tx),
        |_| async { Ok("ok".to_owned()) },
    )
    .await
    .unwrap();
    let seen = reader.await.unwrap();
    assert_eq!(seen.len(), 4);
    assert!(matches!(seen[0], SwarmUpdate::NodeStarted { .. }));
    assert!(matches!(seen[3], SwarmUpdate::NodeCompleted { .. }));
}

#[tokio::test]
async fn a_hung_node_fails_at_its_timeout_and_blocks_its_dependents() {
    let started = Instant::now();
    let done = SwarmOrchestrator::execute(
        dag(vec![
            node("hang", &[]),
            node("after", &["hang"]),
            node("ok", &[]),
        ]),
        SwarmConfig {
            node_timeout: Some(Duration::from_millis(100)),
            ..SwarmConfig::default()
        },
        CancellationToken::new(),
        None,
        |input| async move {
            if input.node.id == "hang" {
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
            Ok("fine".to_owned())
        },
    )
    .await
    .unwrap();
    assert!(started.elapsed() < Duration::from_secs(10));
    let by = |id: &str| done.nodes.iter().find(|n| n.id == id).unwrap();
    assert_eq!(by("hang").status, NodeStatus::Failed);
    assert!(by("hang").error.as_deref().unwrap().contains("timed out"));
    assert_eq!(by("after").status, NodeStatus::Blocked);
    assert_eq!(by("ok").status, NodeStatus::Completed);
}

#[tokio::test]
async fn upstream_context_is_bounded() {
    let mut parents: Vec<SpecNode> = (0..10).map(|n| node(&format!("p{n}"), &[])).collect();
    parents.push(node(
        "child",
        &(0..10)
            .map(|n| format!("p{n}"))
            .collect::<Vec<_>>()
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
    ));
    let done = SwarmOrchestrator::execute(
        dag(parents),
        SwarmConfig::default(),
        CancellationToken::new(),
        None,
        |input| async move {
            if input.node.id == "child" {
                Ok(input.upstream_context.chars().count().to_string())
            } else {
                Ok("x".repeat(1_000_000))
            }
        },
    )
    .await
    .unwrap();
    let child = done.nodes.iter().find(|n| n.id == "child").unwrap();
    let len: usize = child.output_summary.as_deref().unwrap().parse().unwrap();
    assert!(len <= 16_000, "{len}");
    assert!(len > 4_000, "{len}");
}

#[tokio::test]
async fn preset_running_or_failed_nodes_are_rejected_before_execution() {
    for status in [
        NodeStatus::Running,
        NodeStatus::Failed,
        NodeStatus::Blocked,
        NodeStatus::Cancelled,
    ] {
        let mut graph = dag(vec![node("a", &[])]);
        graph.nodes[0].status = status;
        let err = SwarmOrchestrator::execute(
            graph,
            SwarmConfig::default(),
            CancellationToken::new(),
            None,
            |_| async { Ok(String::new()) },
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, SwarmError::InvalidStatus { .. }),
            "{status:?}"
        );
    }
}

#[test]
fn mermaid_output_escapes_ids_and_titles() {
    let mut hostile = node("a\"]\n  click a call evil()", &[]);
    hostile.title = "x\"]\nsubgraph pwn <b>\"".into();
    let graph = dag(vec![
        hostile,
        node("end", &["a\"]\n  click a call evil()"]),
        node("ok_1", &[]),
    ]);
    let out = graph.to_mermaid();
    // Hostile text may appear, but only inside a quoted label, never as its own statement.
    for line in out.lines() {
        let t = line.trim_start();
        assert!(
            !t.starts_with("click") && !t.starts_with("subgraph"),
            "{out}"
        );
    }
    for line in out.lines().skip(1) {
        assert!(line.starts_with("    "), "{line:?}");
    }
    assert_eq!(out.lines().count(), 1 + 3 + 1, "{out}");
    assert!(out.contains("    ok_1[\"Title ok_1 (Coder) [Pending]\"]"));
    assert!(
        !out.contains(" end["),
        "reserved word must be encoded: {out}"
    );
}
