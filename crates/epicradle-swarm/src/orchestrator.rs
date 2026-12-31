//! Bounded parallel Tokio orchestrator for executing validated [`SpecDag`] graphs.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::SwarmError;
use crate::spec::{NodeRole, NodeStatus, SpecDag, SpecNode};

/// Longest summary taken from one upstream node, in characters.
pub const MAX_UPSTREAM_SUMMARY_CHARS: usize = 4_000;
/// Longest combined upstream context handed to one node, in characters.
pub const MAX_UPSTREAM_CONTEXT_CHARS: usize = 16_000;

/// Execution bounds controlling [`SwarmOrchestrator`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwarmConfig {
    /// Maximum worker tasks running concurrently.
    pub max_concurrency: usize,
    /// Stop launching new nodes after any node fails.
    pub fail_fast: bool,
    /// Longest a single node may run before it is failed. `None` means no limit.
    pub node_timeout: Option<Duration>,
    /// How long to wait at the end for a slow update consumer to take the last updates.
    pub update_flush_timeout: Duration,
}

impl Default for SwarmConfig {
    fn default() -> Self {
        Self {
            max_concurrency: 4,
            fail_fast: false,
            node_timeout: Some(Duration::from_mins(30)),
            update_flush_timeout: Duration::from_secs(5),
        }
    }
}

/// Live lifecycle notification emitted by [`SwarmOrchestrator::execute`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwarmUpdate {
    /// A node began executing.
    NodeStarted {
        dag_id: String,
        node_id: String,
        role: NodeRole,
    },
    /// A node finished successfully.
    NodeCompleted {
        dag_id: String,
        node_id: String,
        role: NodeRole,
        summary: String,
        duration_ms: u64,
    },
    /// A node failed during execution.
    NodeFailed {
        dag_id: String,
        node_id: String,
        role: NodeRole,
        error: String,
    },
}

/// Execution context handed to each worker invocation.
#[derive(Debug, Clone)]
pub struct NodeWorkInput {
    /// Owning DAG identifier.
    pub dag_id: String,
    /// Snapshot of the node being executed.
    pub node: SpecNode,
    /// Concatenated summaries from completed upstream dependency nodes.
    pub upstream_context: String,
}

/// Orchestrates parallel, dependency-ordered execution across a [`SpecDag`].
pub struct SwarmOrchestrator;

impl SwarmOrchestrator {
    /// Validates `dag` and executes ready nodes concurrently up to `config.max_concurrency`.
    pub async fn execute<F, Fut>(
        mut dag: SpecDag,
        config: SwarmConfig,
        cancel: CancellationToken,
        updates: Option<mpsc::Sender<SwarmUpdate>>,
        worker: F,
    ) -> Result<SpecDag, SwarmError>
    where
        F: Fn(NodeWorkInput) -> Fut + Send + Sync + Clone + 'static,
        Fut: Future<Output = Result<String, String>> + Send + 'static,
    {
        dag.validate()?;
        dag.validate_runnable()?;
        let max_conc = config.max_concurrency.max(1);
        // Updates go through an unbounded queue and a forwarding task, so a slow or stuck
        // consumer can never stall scheduling or cancellation. A graph has a fixed number of
        // nodes, so the queue is bounded by three updates per node.
        let (updates, forwarder) = match updates {
            Some(tx) => {
                let (queue, mut rx) = mpsc::unbounded_channel::<SwarmUpdate>();
                let task = tokio::spawn(async move {
                    while let Some(update) = rx.recv().await {
                        if tx.send(update).await.is_err() {
                            break;
                        }
                    }
                });
                (Some(queue), Some(task))
            }
            None => (None, None),
        };
        let mut in_flight: JoinSet<(usize, Result<String, String>, u64)> = JoinSet::new();
        let mut running = HashMap::new();
        let mut halted_by_fail_fast = false;

        loop {
            propagate_blocked(&mut dag);

            if !halted_by_fail_fast && !cancel.is_cancelled() {
                for idx in dag.ready_indices() {
                    if in_flight.len() >= max_conc {
                        break;
                    }
                    let upstream_context = collect_upstream_context(&dag, idx);
                    let dag_id = dag.id.clone();
                    let node_snapshot = dag.nodes[idx].clone();
                    dag.nodes[idx].status = NodeStatus::Running;

                    if let Some(tx) = &updates {
                        let _ = tx.send(SwarmUpdate::NodeStarted {
                            dag_id: dag_id.clone(),
                            node_id: node_snapshot.id.clone(),
                            role: node_snapshot.role,
                        });
                    }

                    let worker_fn = worker.clone();
                    let node_timeout = config.node_timeout;
                    let task = in_flight.spawn(async move {
                        let started = Instant::now();
                        let work = worker_fn(NodeWorkInput {
                            dag_id,
                            node: node_snapshot,
                            upstream_context,
                        });
                        let res = match node_timeout {
                            Some(limit) => {
                                tokio::time::timeout(limit, work).await.unwrap_or_else(|_| {
                                    Err(format!("node timed out after {}s", limit.as_secs()))
                                })
                            }
                            None => work.await,
                        };
                        let elapsed = started.elapsed().as_millis() as u64;
                        (idx, res, elapsed)
                    });
                    running.insert(task.id(), idx);
                }
            }

            if in_flight.is_empty() {
                break;
            }

            tokio::select! {
                () = cancel.cancelled(), if !in_flight.is_empty() => {
                    in_flight.abort_all();
                    while let Some(res) = in_flight.join_next().await {
                        if let Ok((idx, _, _)) = res {
                            dag.nodes[idx].status = NodeStatus::Cancelled;
                        }
                    }
                    for node in &mut dag.nodes {
                        if matches!(node.status, NodeStatus::Pending | NodeStatus::Running) {
                            node.status = NodeStatus::Cancelled;
                        }
                    }
                    break;
                }
                Some(joined) = in_flight.join_next_with_id() => {
                    let task_id=match &joined {Ok((id,_))=>*id,Err(e)=>e.id()};
                    let node_idx=running.remove(&task_id).expect("registered swarm task");
                    let joined=joined.map_or_else(|err|(node_idx,Err(err.to_string()),0),|(_,res)|res);
                    match joined {
                        (idx, Ok(summary), duration_ms) => {
                            let node_id = dag.nodes[idx].id.clone();
                            let role = dag.nodes[idx].role;
                            dag.nodes[idx].status = NodeStatus::Completed;
                            dag.nodes[idx].output_summary = Some(summary.clone());
                            dag.nodes[idx].duration_ms = Some(duration_ms);
                            if let Some(tx) = &updates {
                                let _ = tx.send(SwarmUpdate::NodeCompleted {
                                    dag_id: dag.id.clone(),
                                    node_id,
                                    role,
                                    summary,
                                    duration_ms,
                                });
                            }
                        }
                        (idx, Err(err), duration_ms) => {
                            let node_id = dag.nodes[idx].id.clone();
                            let role = dag.nodes[idx].role;
                            dag.nodes[idx].status = NodeStatus::Failed;
                            dag.nodes[idx].error = Some(err.clone());
                            dag.nodes[idx].duration_ms = Some(duration_ms);
                            if let Some(tx) = &updates {
                                let _ = tx.send(SwarmUpdate::NodeFailed {
                                    dag_id: dag.id.clone(),
                                    node_id,
                                    role,
                                    error: err,
                                });
                            }
                            if config.fail_fast {
                                halted_by_fail_fast = true;
                            }
                        }

                    }
                }
            }
        }

        if halted_by_fail_fast || cancel.is_cancelled() {
            for node in &mut dag.nodes {
                if matches!(node.status, NodeStatus::Pending | NodeStatus::Running) {
                    node.status = NodeStatus::Cancelled;
                }
            }
        }
        propagate_blocked(&mut dag);
        // Let the consumer take what is queued, but never wait on it for long.
        drop(updates);
        if let Some(mut task) = forwarder
            && tokio::time::timeout(config.update_flush_timeout, &mut task)
                .await
                .is_err()
        {
            task.abort();
        }
        if dag
            .nodes
            .iter()
            .any(|n| matches!(n.status, NodeStatus::Pending | NodeStatus::Running))
        {
            return Err(SwarmError::Incomplete);
        }
        Ok(dag)
    }
}

fn collect_upstream_context(dag: &SpecDag, idx: usize) -> String {
    let deps = &dag.nodes[idx].depends_on;
    if deps.is_empty() {
        return String::new();
    }
    let map: HashMap<&str, &SpecNode> = dag.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let mut out = String::new();
    for dep in deps {
        if let Some(up) = map.get(dep.as_str())
            && let Some(sum) = &up.output_summary
        {
            let part = format!(
                "[{}: {}] {}",
                up.id,
                up.role.label(),
                truncate_chars(sum, MAX_UPSTREAM_SUMMARY_CHARS)
            );
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            out.push_str(&part);
            if out.chars().count() > MAX_UPSTREAM_CONTEXT_CHARS {
                out = truncate_chars(&out, MAX_UPSTREAM_CONTEXT_CHARS);
                break;
            }
        }
    }
    out
}

/// Cuts `text` to at most `max` characters, marking the cut.
fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('\u{2026}');
    out
}

fn propagate_blocked(dag: &mut SpecDag) {
    loop {
        let halted_ids: HashSet<&str> = dag
            .nodes
            .iter()
            .filter(|n| {
                matches!(
                    n.status,
                    NodeStatus::Failed | NodeStatus::Blocked | NodeStatus::Cancelled
                )
            })
            .map(|n| n.id.as_str())
            .collect();

        let to_block: Vec<usize> = dag
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| {
                n.status == NodeStatus::Pending
                    && n.depends_on.iter().any(|d| halted_ids.contains(d.as_str()))
            })
            .map(|(i, _)| i)
            .collect();

        if to_block.is_empty() {
            break;
        }
        for idx in to_block {
            dag.nodes[idx].status = NodeStatus::Blocked;
        }
    }
}
