//! A plan proposed by a model becomes a graph only when it passes the rules.

use epicradle_swarm::{MAX_PLAN_TASKS, MIN_PLAN_TASKS, NodeRole, PlannedTask, SpecDag, SwarmError};

fn task(id: &str, deps: &[&str]) -> PlannedTask {
    PlannedTask {
        id: id.into(),
        title: format!("Task {id}"),
        role: NodeRole::Coder,
        prompt: format!("Do {id}"),
        depends_on: deps.iter().map(|d| (*d).to_owned()).collect(),
    }
}

fn rejected(tasks: Vec<PlannedTask>) -> String {
    SpecDag::from_plan("goal", "title", tasks)
        .unwrap_err()
        .to_string()
}

#[test]
fn a_valid_plan_keeps_the_goal_the_tasks_and_their_order() {
    let dag = SpecDag::from_plan(
        "Translate the README",
        "Translate",
        vec![task("read", &[]), task("write", &["read"])],
    )
    .unwrap();
    assert_eq!(dag.goal, "Translate the README");
    assert_eq!(dag.title, "Translate");
    assert_eq!(dag.nodes[1].depends_on, ["read"]);
    assert_eq!(dag.nodes[0].prompt, "Do read");
}

#[test]
fn the_number_of_tasks_is_bounded() {
    let one = rejected(vec![task("a", &[])]);
    assert!(
        one.contains(&format!("{MIN_PLAN_TASKS} to {MAX_PLAN_TASKS} tasks")),
        "{one}"
    );
    let many: Vec<PlannedTask> = (0..=MAX_PLAN_TASKS)
        .map(|n| task(&format!("t{n}"), &[]))
        .collect();
    assert!(rejected(many).contains("13"));
    let edge: Vec<PlannedTask> = (0..MAX_PLAN_TASKS)
        .map(|n| task(&format!("t{n}"), &[]))
        .collect();
    assert!(SpecDag::from_plan("g", "t", edge).is_ok());
}

#[test]
fn unknown_dependencies_cycles_and_duplicate_ids_are_rejected() {
    let unknown = SpecDag::from_plan("g", "t", vec![task("a", &["ghost"]), task("b", &[])]);
    assert!(matches!(unknown, Err(SwarmError::UnknownDependency { .. })));
    let cycle = SpecDag::from_plan("g", "t", vec![task("a", &["b"]), task("b", &["a"])]);
    assert!(matches!(cycle, Err(SwarmError::CycleDetected)));
    let twice = SpecDag::from_plan("g", "t", vec![task("a", &[]), task("a", &[])]);
    assert!(matches!(twice, Err(SwarmError::DuplicateNode(_))));
}

#[test]
fn ids_titles_and_prompts_must_be_usable() {
    assert!(rejected(vec![task("has space", &[]), task("b", &[])]).contains("letters, digits"));
    assert!(rejected(vec![task("", &[]), task("b", &[])]).contains("letters, digits"));
    let mut blank = task("a", &[]);
    blank.prompt = "  ".into();
    assert!(rejected(vec![blank, task("b", &[])]).contains("needs a title and a prompt"));
}

#[test]
fn the_fixed_example_is_a_four_task_graph_whatever_the_goal() {
    let a = SpecDag::fixed_example_for_goal("Translate the README to French");
    let b = SpecDag::fixed_example_for_goal("Fix the login bug");
    let ids = |dag: &SpecDag| dag.nodes.iter().map(|n| n.id.clone()).collect::<Vec<_>>();
    assert_eq!(ids(&a), ids(&b));
    assert_eq!(a.nodes.len(), 4);
}
