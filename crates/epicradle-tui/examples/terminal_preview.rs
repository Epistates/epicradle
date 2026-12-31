//! Interactive rendering fixture. Launch with `cargo run -p epicradle-tui --example terminal_preview -- nord`.
//! Uses the production event loop, a temporary workspace and scripted read-only tools.
use epicradle_harness::load_workspace_harness;
use epicradle_runtime::{
    ApprovalMode, KernelConfig, KernelService, LocalKernel, MockProvider, ProviderDelta,
    ToolRegistry,
};
use epicradle_storage::{CasStore, EventStore};
use epicradle_tui::{ThemePreset, UiMode, run_tui};
use epicradle_types::{BudgetLimits, FinishReason, ToolCall, ToolCallId};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

const ANSWER: &str = r#"## Reading a configuration file

- [x] Preserve **nested** indentation
- [ ] Check the `port` field

```rust
fn port(config: &Config) -> u16 {
	if config.local {
		return 8080;
	}
	config.port
}
```

| Mode | Port |
| --- | --- |
| Local | 8080 |
| Production | 443 |

```json
{"local": true, "port": 443}
```

```bash
echo "Listening on ${PORT}"
```
"#;

#[tokio::main]
async fn main() -> color_eyre::Result<()> {
    let name = std::env::args().nth(1).unwrap_or_else(|| "dark".into());
    let theme = ThemePreset::from_config_str(&name)
        .ok_or_else(|| color_eyre::eyre::eyre!("Unknown theme {name}"))?;
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let functions = (1..=40)
        .map(|i| format!("\tdef handler_{i}(self):\n\t\treturn {i}\n"))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(
        root.join("handlers.py"),
        format!("class Router:\n{functions}"),
    )?;
    std::fs::write(root.join("config.json"), r#"{"local": true, "port": 443}"#)?;
    let mut tools: Vec<_> = [
        ("list_dir", serde_json::json!({"path": "."})),
        ("grep_search", serde_json::json!({"pattern": "port"})),
        ("read_file", serde_json::json!({"path": "config.json"})),
    ]
    .into_iter()
    .map(|(name, args)| ProviderDelta::ToolUse(ToolCall::new(ToolCallId::new(), name, args)))
    .collect();
    tools.push(ProviderDelta::Done(FinishReason::ToolUse));
    let provider = MockProvider::scripted(vec![
        tools,
        vec![
            ProviderDelta::TextDelta(ANSWER.into()),
            ProviderDelta::Done(FinishReason::Stop),
        ],
    ]);
    let harness = load_workspace_harness(root)?;
    let mut store = EventStore::open_in_memory()?;
    let session = store
        .create_session(root, "Terminal preview", "mock", harness.tree.fingerprint())?
        .id;
    for (title, class) in [
        ("Check port defaults", epicradle_types::AgentClass::Coder),
        ("Audit configuration", epicradle_types::AgentClass::Reviewer),
    ] {
        store.create_child_session(
            root,
            title,
            "mock",
            epicradle_types::ModelClassConfig::default(),
            harness.tree.fingerprint(),
            session,
            session,
            None,
            Some(class),
        )?;
    }
    let kernel: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
        KernelConfig {
            workspace: root.to_owned(),
            budget_limits: BudgetLimits::default(),
            approval_mode: ApprovalMode::ReadOnlyPlan,
            max_tokens: 1024,
        },
        store,
        CasStore::open(root.join(".cas"))?,
        Arc::new(provider),
        ToolRegistry::with_builtins(),
        harness,
    ));
    kernel
        .register_crewmate(epicradle_types::CrewmateSpec {
            slug: "steward".into(),
            display_name: "CI steward".into(),
            role: "Review configuration changes".into(),
            model_override: None,
            daily_budget_usd: None,
            harness_overlay: None,
        })
        .await?;
    let goal = "Validate port defaults";
    kernel
        .create_mission(
            "port-check".into(),
            "Port checks".into(),
            goal.into(),
            epicradle_swarm::SpecDag::fixed_example_for_goal(goal),
            None,
            epicradle_types::MissionConfig::default(),
        )
        .await?;
    kernel
        .submit_turn(
            session,
            "Show me the port configuration.".into(),
            CancellationToken::new(),
            None,
        )
        .await?;
    run_tui(
        kernel,
        session,
        "preview".into(),
        UiMode::Workspace,
        theme,
        BudgetLimits::default(),
    )
    .await
}
