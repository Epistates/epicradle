//! Behavior of the model-facing tool surface: one way to start a worker, a swarm planner that
//! asks the model, and messages that tell the model what to do next.

use std::sync::Arc;

use epicradle_harness::load_workspace_harness;
use epicradle_runtime::{
    ApprovalMode, KernelConfig, KernelService, LlmProvider, LocalKernel, MockProvider,
    ProviderDelta, ProviderRequest, ProviderStream, RuntimeError, ToolRegistry,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_types::{
    BudgetLimits, EventKind, FinishReason, SessionId, ToolCall, ToolCallId, UsageMetrics,
};
use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};
use tokio_util::sync::CancellationToken;

fn kernel(dir: &TempDir, mode: ApprovalMode, turns: Vec<Vec<ProviderDelta>>) -> LocalKernel {
    LocalKernel::new(
        KernelConfig {
            workspace: dir.path().to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: mode,
            max_tokens: 1024,
        },
        EventStore::open_in_memory().unwrap(),
        CasStore::open(dir.path().join(".cas")).unwrap(),
        Arc::new(MockProvider::scripted(turns)),
        ToolRegistry::with_builtins(),
        load_workspace_harness(dir.path()).unwrap(),
    )
}

/// A provider that answers by who is asking: a worker's first message names its task, so a
/// parent and a background worker never take each other's scripted reply.
type Answer = Box<dyn Fn(&ProviderRequest) -> Vec<ProviderDelta> + Send + Sync>;

struct Router {
    answer: Answer,
}

impl LlmProvider for Router {
    fn name(&self) -> &'static str {
        "mock"
    }

    #[allow(clippy::unnecessary_literal_bound)]
    fn model(&self) -> &str {
        "epicradle-mock-test"
    }

    fn estimate_cost_usd(&self, _usage: UsageMetrics) -> f64 {
        0.0
    }

    fn stream_turn(
        &self,
        request: ProviderRequest,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<ProviderStream, RuntimeError>> + Send + '_>,
    > {
        let steps: Vec<Result<ProviderDelta, RuntimeError>> =
            (self.answer)(&request).into_iter().map(Ok).collect();
        Box::pin(async move { Ok(Box::pin(futures::stream::iter(steps)) as ProviderStream) })
    }
}

fn routed(
    dir: &TempDir,
    mode: ApprovalMode,
    answer: impl Fn(&ProviderRequest) -> Vec<ProviderDelta> + Send + Sync + 'static,
) -> LocalKernel {
    LocalKernel::new(
        KernelConfig {
            workspace: dir.path().to_path_buf(),
            budget_limits: BudgetLimits::default(),
            approval_mode: mode,
            max_tokens: 1024,
        },
        EventStore::open_in_memory().unwrap(),
        CasStore::open(dir.path().join(".cas")).unwrap(),
        Arc::new(Router {
            answer: Box::new(answer),
        }),
        ToolRegistry::with_builtins(),
        load_workspace_harness(dir.path()).unwrap(),
    )
}

fn has_tool_result(request: &ProviderRequest) -> bool {
    request.messages.iter().any(|m| {
        m.content
            .iter()
            .any(|b| matches!(b, epicradle_types::ContentBlock::ToolResult { .. }))
    })
}

fn asked(request: &ProviderRequest, marker: &str) -> bool {
    request
        .messages
        .iter()
        .any(|m| m.joined_text().contains(marker))
}

fn call(name: &str, args: Value) -> Vec<ProviderDelta> {
    vec![
        ProviderDelta::ToolUse(ToolCall::new(ToolCallId::new(), name, args)),
        ProviderDelta::Done(FinishReason::ToolUse),
    ]
}

fn say(text: &str) -> Vec<ProviderDelta> {
    vec![
        ProviderDelta::TextDelta(text.into()),
        ProviderDelta::Done(FinishReason::Stop),
    ]
}

async fn run(kernel: &LocalKernel, session: SessionId, prompt: &str) {
    kernel
        .submit_turn(session, prompt.into(), CancellationToken::new(), None)
        .await
        .unwrap();
}

/// The output of every completed call of `tool` in `session`.
async fn outputs(kernel: &LocalKernel, session: SessionId, tool: &str) -> Vec<(bool, String)> {
    kernel
        .load_events(session)
        .await
        .unwrap()
        .into_iter()
        .filter_map(|event| match event.kind {
            EventKind::ToolCallCompleted {
                tool_name, output, ..
            } if tool_name == tool => Some((output.is_error, output.content)),
            _ => None,
        })
        .collect()
}

fn child_of(events: &[epicradle_types::EventEnvelope]) -> SessionId {
    events
        .iter()
        .find_map(|event| match event.kind {
            EventKind::SubagentStarted {
                child_session_id, ..
            } => Some(child_session_id),
            _ => None,
        })
        .expect("a worker was started")
}

#[test]
fn the_registry_has_one_way_to_start_a_worker_and_no_swarm_plan_tool() {
    let names: Vec<String> = ToolRegistry::with_builtins()
        .definitions()
        .into_iter()
        .map(|def| def.name)
        .collect();
    assert!(names.contains(&"session_spawn".to_owned()));
    assert!(!names.contains(&"delegate_subagent".to_owned()));
    assert!(!names.contains(&"swarm_plan".to_owned()));
}

#[test]
fn unknown_tool_names_list_close_matches_and_say_where_retired_tools_went() {
    let registry = ToolRegistry::with_builtins();
    let typo = registry.unknown_tool_message("read_fiel");
    assert!(typo.contains("`read_file`"), "{typo}");
    let old = registry.unknown_tool_message("delegate_subagent");
    assert!(old.contains("session_spawn"), "{old}");
    let plan = registry.unknown_tool_message("swarm_plan");
    assert!(plan.contains("session_spawn"), "{plan}");
    let nonsense = registry.unknown_tool_message("zzzzzzzzzzzzzz");
    assert!(nonsense.contains("tool list"), "{nonsense}");
}

#[tokio::test]
async fn waiting_for_a_worker_returns_its_answer_in_the_tool_result() {
    let dir = tempdir().unwrap();
    let kernel = kernel(
        &dir,
        ApprovalMode::AutoApproveAll,
        vec![
            call(
                "session_spawn",
                json!({"task": "Count the callers", "agent_class": "lite", "wait": true}),
            ),
            say("There are exactly 3 callers"),
            say("parent done"),
        ],
    );
    let parent = kernel.create_session("spawn".into()).await.unwrap().id;
    run(&kernel, parent, "go").await;
    let spawn = outputs(&kernel, parent, "session_spawn").await;
    assert_eq!(spawn.len(), 1);
    let (is_error, content) = &spawn[0];
    assert!(!is_error, "{content}");
    let body: Value = serde_json::from_str(content).unwrap();
    assert_eq!(body["status"], "completed");
    assert!(
        body["reply"]
            .as_str()
            .unwrap()
            .contains("exactly 3 callers"),
        "{content}"
    );
}

#[tokio::test]
async fn a_worker_that_outlasts_the_wait_keeps_running_and_the_result_says_how_to_read_it() {
    let dir = tempdir().unwrap();
    // The worker asks for an approval that stays unanswered, so it cannot finish in time.
    let kernel = kernel(
        &dir,
        ApprovalMode::AskAllMutating,
        vec![
            call(
                "session_spawn",
                json!({"task": "Run the tests", "agent_class": "coder", "wait": true, "wait_secs": 1}),
            ),
            call("shell", json!({"command": "go test ./..."})),
            say("parent done"),
            say("worker done"),
        ],
    );
    let parent = kernel.create_session("long".into()).await.unwrap().id;
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    kernel
        .submit_turn(parent, "go".into(), CancellationToken::new(), Some(tx))
        .await
        .unwrap();
    let spawn = outputs(&kernel, parent, "session_spawn").await;
    let (is_error, content) = &spawn[0];
    assert!(!is_error, "{content}");
    let body: Value = serde_json::from_str(content).unwrap();
    let child = child_of(&kernel.load_events(parent).await.unwrap());
    assert_eq!(body["status"], "running", "{content}");
    assert_eq!(body["session_id"], child.to_string());
    let note = body["note"].as_str().unwrap();
    assert!(note.contains("keeps going in the background"), "{note}");
    assert!(note.contains("session_read"), "{note}");
    // The worker was not cancelled: it still waits for the user's answer.
    assert!(
        kernel
            .session_board()
            .await
            .unwrap()
            .iter()
            .any(|i| i.session.id == child)
    );
    let request = rx.recv().await.expect("the worker asked for approval");
    assert!(request.reason.contains("Worker"));
    assert!(!request.reply.is_closed(), "the question stays open");
    request
        .reply
        .send(epicradle_types::ApprovalDecision::Deny)
        .unwrap();
    for _ in 0..100 {
        let done = kernel
            .load_events(child)
            .await
            .unwrap()
            .iter()
            .any(|e| matches!(e.kind, EventKind::TurnCompleted { .. }));
        if done {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(
        kernel
            .load_events(child)
            .await
            .unwrap()
            .iter()
            .any(|e| matches!(
                e.kind,
                EventKind::TurnCompleted {
                    finish_reason: FinishReason::Stop,
                    ..
                }
            )),
        "the worker finished its task after the user answered"
    );
}

#[tokio::test]
async fn a_background_worker_that_needs_approval_is_told_to_report_the_blocker() {
    let dir = tempdir().unwrap();
    let kernel = routed(&dir, ApprovalMode::AskAllMutating, |request| {
        if asked(request, "BG-TASK") {
            if has_tool_result(request) {
                say("blocked on approval")
            } else {
                call("shell", json!({"command": "go test ./..."}))
            }
        } else if has_tool_result(request) {
            say("parent done")
        } else {
            call(
                "session_spawn",
                json!({"task": "BG-TASK run the tests", "agent_class": "coder"}),
            )
        }
    });
    let parent = kernel.create_session("bg".into()).await.unwrap().id;
    run(&kernel, parent, "go").await;
    let child = child_of(&kernel.load_events(parent).await.unwrap());
    // The worker runs in the background: wait for it to finish.
    for _ in 0..100 {
        if !outputs(&kernel, child, "shell").await.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let shell = outputs(&kernel, child, "shell").await;
    let (is_error, message) = &shell[0];
    assert!(is_error);
    assert!(message.contains("final answer"), "{message}");
    assert!(message.contains("where they can approve it"), "{message}");
    assert!(message.contains("Do not retry"), "{message}");
}

#[tokio::test]
async fn plan_mode_workers_stay_read_only_whoever_starts_them() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("notes.txt"), "hello").unwrap();
    // The model starts a coder in Plan mode: an untainted chat may, and the worker has the
    // chat's mode, so its write is refused and no file appears.
    let model = kernel(
        &dir,
        ApprovalMode::ReadOnlyPlan,
        vec![
            call(
                "session_spawn",
                json!({"task": "Add a file", "agent_class": "coder", "wait": true}),
            ),
            call(
                "write_file",
                json!({"path": "created.txt", "content": "from the worker"}),
            ),
            say("could not write"),
            say("the worker could not write"),
        ],
    );
    let chat = model.create_session("plan".into()).await.unwrap().id;
    run(&model, chat, "go").await;
    let spawn = outputs(&model, chat, "session_spawn").await;
    assert!(
        !spawn[0].0,
        "a worker may start in Plan mode: {}",
        spawn[0].1
    );
    let worker = child_of(&model.load_events(chat).await.unwrap());
    let write = outputs(&model, worker, "write_file").await;
    assert!(write[0].0 && write[0].1.contains("Plan"), "{}", write[0].1);
    assert!(
        !dir.path().join("created.txt").exists(),
        "a worker started in Plan mode must not change files"
    );

    // `epicradle delegate` still works in Plan mode, and its worker shares the mode: it can read
    // but its write is refused.
    let user = kernel(
        &dir,
        ApprovalMode::ReadOnlyPlan,
        vec![
            call("read_file", json!({"path": "notes.txt"})),
            call(
                "write_file",
                json!({"path": "created.txt", "content": "from the worker"}),
            ),
            say("could not write"),
        ],
    );
    let parent = user.create_session("delegate".into()).await.unwrap().id;
    let result = user
        .delegate_subagent(
            parent,
            "coder".into(),
            "Add a file".into(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let read = outputs(&user, result.child_session_id, "read_file").await;
    assert!(!read[0].0, "reading works: {}", read[0].1);
    let write = outputs(&user, result.child_session_id, "write_file").await;
    assert!(write[0].0 && write[0].1.contains("Plan"), "{}", write[0].1);
    assert!(
        !dir.path().join("created.txt").exists(),
        "a worker started in Plan mode must not change files"
    );
}

#[tokio::test]
async fn a_custom_persona_reaches_the_worker_and_an_unknown_one_lists_the_known_ones() {
    let dir = tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".epicradle/sub_agents/sec_reviewer")).unwrap();
    std::fs::write(
        dir.path()
            .join(".epicradle/sub_agents/sec_reviewer/AGENT.md"),
        "---\ndescription: Security auditor\n---\nAudit with PERSONA-MARKER care.\n",
    )
    .unwrap();
    let kernel = kernel(
        &dir,
        ApprovalMode::AutoApproveAll,
        vec![
            call(
                "session_spawn",
                json!({"task": "Look", "agent": "no_such_persona", "wait": true}),
            ),
            call(
                "session_spawn",
                json!({"task": "Look", "agent": "sec_reviewer", "wait": true}),
            ),
            say("audited"),
            say("parent done"),
        ],
    );
    let parent = kernel.create_session("persona".into()).await.unwrap().id;
    run(&kernel, parent, "go").await;
    let spawns = outputs(&kernel, parent, "session_spawn").await;
    assert!(spawns[0].0);
    assert!(spawns[0].1.contains("no_such_persona"), "{}", spawns[0].1);
    assert!(spawns[0].1.contains("sec_reviewer"), "{}", spawns[0].1);
    assert!(!spawns[1].0, "{}", spawns[1].1);
    let child = child_of(&kernel.load_events(parent).await.unwrap());
    let prompt = kernel
        .load_events(child)
        .await
        .unwrap()
        .into_iter()
        .find_map(|event| match event.kind {
            EventKind::TurnStarted { user_prompt, .. } => Some(user_prompt),
            _ => None,
        })
        .unwrap();
    assert!(prompt.contains("PERSONA-MARKER"), "{prompt}");
    assert!(prompt.contains("# Your role: `sec_reviewer`"), "{prompt}");
    assert!(prompt.contains("# Your task\nLook"), "{prompt}");
}

#[tokio::test]
async fn the_user_delegate_path_still_runs_a_worker_to_its_answer() {
    let dir = tempdir().unwrap();
    let kernel = kernel(
        &dir,
        ApprovalMode::AutoApproveAll,
        vec![say("delegated answer")],
    );
    let parent = kernel.create_session("user".into()).await.unwrap().id;
    let result = kernel
        .delegate_subagent(
            parent,
            "lite".into(),
            "Inspect".into(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(result.summary.contains("delegated answer"));
}

fn plan_json(tasks: &[(&str, &str, &[&str])]) -> String {
    let tasks: Vec<Value> = tasks
        .iter()
        .map(|(id, role, deps)| {
            json!({
                "id": id,
                "title": format!("Task {id}"),
                "role": role,
                "prompt": format!("Do the {id} part of translating the README"),
                "depends_on": deps,
            })
        })
        .collect();
    json!({"title": "Translate the README", "tasks": tasks}).to_string()
}

#[tokio::test]
async fn the_planner_builds_a_graph_for_the_goal_and_meters_the_call() {
    let dir = tempdir().unwrap();
    let reply = plan_json(&[
        ("read", "researcher", &[]),
        ("translate", "coder", &["read"]),
        ("check", "reviewer", &["translate"]),
    ]);
    let kernel = kernel(
        &dir,
        ApprovalMode::AutoApproveAll,
        vec![vec![
            ProviderDelta::TextDelta(format!("```json\n{reply}\n```")),
            ProviderDelta::Usage(UsageMetrics {
                input_tokens: 1_000_000,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
            }),
            ProviderDelta::Done(FinishReason::Stop),
        ]],
    );
    let session = kernel.create_session("plan".into()).await.unwrap().id;
    let dag = kernel
        .plan_swarm(session, "Translate the README to French".into())
        .await
        .unwrap();
    assert_eq!(dag.goal, "Translate the README to French");
    let ids: Vec<&str> = dag.nodes.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids, ["read", "translate", "check"]);
    assert!(dag.nodes.iter().all(|n| !n.title.contains("PageRank")));
    dag.validate().unwrap();
    let meter = kernel.session_meter(session).await.unwrap();
    assert!(
        meter.spent_usd > 0.0,
        "the planning call is billed to the session"
    );
}

#[tokio::test]
async fn an_invalid_plan_gets_one_repair_attempt() {
    let dir = tempdir().unwrap();
    let good = plan_json(&[("a", "coder", &[]), ("b", "verifier", &["a"])]);
    let kernel = kernel(
        &dir,
        ApprovalMode::AutoApproveAll,
        vec![
            // Unknown dependency, then a valid graph.
            say(&plan_json(&[
                ("a", "coder", &["ghost"]),
                ("b", "verifier", &["a"]),
            ])),
            say(&good),
        ],
    );
    let session = kernel.create_session("plan".into()).await.unwrap().id;
    let dag = kernel.plan_swarm(session, "Do it".into()).await.unwrap();
    assert_eq!(dag.nodes.len(), 2);
}

#[tokio::test]
async fn a_plan_that_stays_invalid_is_an_error_and_never_the_fixed_template() {
    let dir = tempdir().unwrap();
    let kernel = kernel(
        &dir,
        ApprovalMode::AutoApproveAll,
        vec![
            say("not json at all"),
            say(&plan_json(&[("only", "coder", &[])])),
        ],
    );
    let session = kernel.create_session("plan".into()).await.unwrap().id;
    let err = kernel
        .plan_swarm(session, "Do it".into())
        .await
        .unwrap_err();
    assert!(
        matches!(err, epicradle_runtime::RuntimeError::Planning(_)),
        "{err:?}"
    );
    let err = err.to_string();
    // The text is what every client shows as it is: no internal prefix in front of it.
    assert!(err.starts_with("Planning failed: the model `"), "{err}");
    assert!(err.contains("did not return a valid plan"), "{err}");
    assert!(err.contains("2 to 12 tasks"), "{err}");
    assert!(!err.contains("PageRank"));
}

#[tokio::test]
async fn a_plan_with_an_unknown_role_is_refused_with_the_known_roles() {
    let dir = tempdir().unwrap();
    let wizard = plan_json(&[("a", "wizard", &[]), ("b", "coder", &["a"])]);
    let kernel = kernel(
        &dir,
        ApprovalMode::AutoApproveAll,
        vec![say(&wizard), say(&wizard)],
    );
    let session = kernel.create_session("plan".into()).await.unwrap().id;
    let err = kernel
        .plan_swarm(session, "Do it".into())
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("planner, researcher, coder, reviewer or verifier"),
        "{err}"
    );
}

#[tokio::test]
async fn an_empty_goal_is_refused_before_any_model_call() {
    let dir = tempdir().unwrap();
    let kernel = kernel(&dir, ApprovalMode::AutoApproveAll, Vec::new());
    let session = kernel.create_session("plan".into()).await.unwrap().id;
    let err = kernel
        .plan_swarm(session, "   ".into())
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("goal"), "{err}");
}

#[tokio::test]
async fn mission_plan_requires_a_checklist_and_says_the_user_starts_it() {
    let dir = tempdir().unwrap();
    let kernel = kernel(
        &dir,
        ApprovalMode::AutoApproveAll,
        vec![
            call("mission_plan", json!({"slug": "m1", "goal": "Ship it"})),
            call(
                "mission_plan",
                json!({
                    "slug": "m1",
                    "goal": "Ship it",
                    "checklist_markdown": "- [ ] build: Build it\n- [ ] test: Test it (depends: build)"
                }),
            ),
            say("planned"),
        ],
    );
    let session = kernel.create_session("mission".into()).await.unwrap().id;
    run(&kernel, session, "go").await;
    let results = outputs(&kernel, session, "mission_plan").await;
    assert!(results[0].0);
    assert!(
        results[0].1.contains("checklist_markdown"),
        "{}",
        results[0].1
    );
    assert!(results[0].1.contains("- [ ] build:"), "{}", results[0].1);
    assert!(!results[1].0, "{}", results[1].1);
    assert!(
        results[1].1.contains("epicradle mission run m1"),
        "{}",
        results[1].1
    );
}

#[test]
fn the_root_guidance_is_short_and_explains_when_to_delegate() {
    let text = epicradle_runtime::role_doctrine_for_class(
        epicradle_types::AgentClass::Orchestrator,
        false,
    );
    // The old text was about 2,300 characters of tool mechanics.
    assert!(text.len() < 1100, "{} characters", text.len());
    assert!(text.contains("directly by default"));
    assert!(text.contains("one writer per file"));
    assert!(text.contains("what you checked and what you did not"));
    assert!(!text.contains("offload"));
    for tool in [
        "session_status",
        "session_read",
        "session_send",
        "session_stop",
        "wait_ms",
        "view=trace",
        "delegate_subagent",
    ] {
        assert!(
            !text.contains(tool),
            "mechanics belong in the tool text: {tool}"
        );
    }
}

#[test]
fn no_tool_text_shows_internal_jargon() {
    let banned = [
        "ECC-verified",
        "PageRank",
        "proof-carrying",
        "c5 ",
        "c6 ",
        "c7 ",
        "c8 ",
        "KV-cache",
        "Tier-1",
        "ActionCard",
        "SessionId ULID",
        "CAS ",
    ];
    for def in ToolRegistry::with_builtins().definitions() {
        let text = format!("{} {}", def.description, def.input_schema);
        for word in banned {
            assert!(!text.contains(word), "`{}` mentions `{word}`", def.name);
        }
    }
}

#[test]
fn every_property_of_the_tools_in_this_lane_has_a_description() {
    let described = [
        "write_file",
        "edit_file",
        "file_manage",
        "symbol_outline",
        "repo_map",
        "lsp_query",
        "apply_patch",
        "git_inspect",
        "file_info",
        "list_dir",
        "glob_files",
        "grep_search",
        "memory_query",
        "memory_record",
        "artifact_publish",
        "card_propose",
        "mission_plan",
        "crystallize_skill",
        "session_spawn",
        "session_send",
        "session_read",
        "session_stop",
        "session_cleanup",
        "session_set_model",
        "session_status",
        "crewmate_spawn",
        "fold_context",
    ];
    let registry = ToolRegistry::with_builtins();
    for name in described {
        let def = registry
            .definitions()
            .into_iter()
            .find(|d| d.name == name)
            .unwrap_or_else(|| panic!("{name} is registered"));
        for (prop, schema) in def.input_schema["properties"].as_object().unwrap() {
            let has = schema
                .get("description")
                .and_then(Value::as_str)
                .is_some_and(|d| !d.trim().is_empty());
            assert!(has, "`{name}.{prop}` has no description");
        }
    }
}

#[tokio::test]
async fn a_missing_path_names_the_path_and_suggests_the_near_match() {
    let dir = tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/lib.rs"), "fn main() {}\n").unwrap();
    let kernel = kernel(
        &dir,
        ApprovalMode::AutoApproveAll,
        vec![
            call(
                "file_manage",
                json!({"op": "copy", "path": "src/lb.rs", "destination": "src/copy.rs"}),
            ),
            say("ok"),
        ],
    );
    kernel.set_workspace_trusted(true).unwrap();
    let session = kernel.create_session("missing".into()).await.unwrap().id;
    run(&kernel, session, "go").await;
    let results = outputs(&kernel, session, "file_manage").await;
    assert!(results[0].0);
    assert!(
        results[0].1.contains("`src/lb.rs` does not exist"),
        "{}",
        results[0].1
    );
    assert!(
        results[0].1.contains("Did you mean `src/lib.rs`?"),
        "{}",
        results[0].1
    );
}

#[tokio::test]
async fn declined_approval_tells_the_model_not_to_retry() {
    let dir = tempdir().unwrap();
    let kernel = kernel(
        &dir,
        ApprovalMode::AskAllMutating,
        vec![
            call("shell", json!({"command": "go test ./..."})),
            say("could not run it"),
        ],
    );
    let session = kernel.create_session("deny".into()).await.unwrap().id;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<epicradle_runtime::ApprovalRequest>(1);
    let answer = tokio::spawn(async move {
        let request = rx.recv().await.unwrap();
        request
            .reply
            .send(epicradle_types::ApprovalDecision::Deny)
            .unwrap();
    });
    kernel
        .submit_turn(session, "go".into(), CancellationToken::new(), Some(tx))
        .await
        .unwrap();
    answer.await.unwrap();
    let shell = outputs(&kernel, session, "shell").await;
    assert!(shell[0].0);
    assert!(shell[0].1.contains("The user declined"), "{}", shell[0].1);
    assert!(shell[0].1.contains("Do not retry"), "{}", shell[0].1);
}

#[tokio::test]
async fn a_worker_holds_the_standing_approvals_the_user_gave_its_chat() {
    let dir = tempdir().unwrap();
    let kernel = routed(&dir, ApprovalMode::AskAllMutating, |request| {
        if asked(request, "BG-TASK") {
            if has_tool_result(request) {
                say("worker done")
            } else {
                call("write_file", json!({"path": "worker.txt", "content": "w"}))
            }
        } else {
            let results = request
                .messages
                .iter()
                .flat_map(|m| &m.content)
                .filter(|b| matches!(b, epicradle_types::ContentBlock::ToolResult { .. }))
                .count();
            match results {
                0 => call("write_file", json!({"path": "parent.txt", "content": "p"})),
                1 => call(
                    "session_spawn",
                    json!({"task": "BG-TASK print", "agent_class": "coder"}),
                ),
                _ => say("parent done"),
            }
        }
    });
    let parent = kernel.create_session("grants".into()).await.unwrap().id;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<epicradle_runtime::ApprovalRequest>(4);
    let prompts = tokio::spawn(async move {
        let mut asked = 0;
        while let Some(request) = rx.recv().await {
            asked += 1;
            let _ = request
                .reply
                .send(epicradle_types::ApprovalDecision::AllowSession);
        }
        asked
    });
    // The user allows every write for the chat once, at the parent's prompt.
    kernel
        .submit_turn(
            parent,
            "go".into(),
            CancellationToken::new(),
            Some(tx.clone()),
        )
        .await
        .unwrap();
    let child = child_of(&kernel.load_events(parent).await.unwrap());
    for _ in 0..100 {
        if !outputs(&kernel, child, "write_file").await.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let shell = outputs(&kernel, child, "write_file").await;
    assert_eq!(shell.len(), 1);
    assert!(!shell[0].0, "the worker's write ran: {}", shell[0].1);
    drop(tx);
    drop(kernel);
    assert_eq!(prompts.await.unwrap(), 1, "the worker did not ask again");
}
