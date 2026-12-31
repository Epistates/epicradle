# epiCradle feature guide

[Watch the 37-second intro](../epicradle-intro.mp4) · [User guide](../GUIDE.md) · [Tool registry](../CAPABILITIES.md#tool-registry) · [Planned GitHub repository](https://github.com/epistates/epicradle)

The opening demonstrations use an illustrated session. The timestamps below show when each feature first comes into focus. The closing reel repeats all 36 entries from 31.50 to 33.00 seconds. Commands starting with `/` run in chat. Use `epicradle` commands in your shell. Tools such as `code_graph` are available to the agent, subject to policy. Some features need configured providers, additional services or a voice-enabled build.

## Choose models by role

Open `/model` and select a role. Pick a discovered model or type its full `provider/model` name. The film switches one role at a time, then cycles through all eight ways to divide these three roles between local and cloud models.

| Agent | All local at 2.60 s | All cloud at 5.65 s | Mixed team at 8.29 s |
| --- | --- | --- | --- |
| Orchestrator | Llama | GPT via OpenAI | GPT via OpenAI |
| Coder | Qwen Coder | Claude via Anthropic | Qwen Coder running locally |
| Reviewer | Gemma | Gemini via Google | Claude via Anthropic |

These are illustrative model families. Use the specific tool-capable models available in your [local runtime or provider account](../GUIDE.md#live-llm-providers--configuration-connectllm). Cloud roles can send project context to their providers and incur charges. See [model routing and delegation](../GUIDE.md#model-routing-and-delegation) for role defaults and overrides.

## Dictate a prompt

At 9.10 seconds, the developer says “Add dark mode to the app.” epiCradle previews the words as they speak and inserts the transcript directly. The demo uses `/voice send on` with an empty chat prompt, so finishing the recording sends the request to the agents. Use `/voice send off` to review the text before sending.

[Local dictation and spoken summaries](../GUIDE.md#terminal-dictation-and-spoken-summaries) need a voice-enabled source build and local speech models. Standard binaries omit speech.

## On screen

| Second | Feature | What you can do | Where to start |
| ---: | --- | --- | --- |
| 2.60 | Model routing | Run every agent locally, each with a different model. | `/model` |
| 4.45 | Mixed providers | Use different cloud providers alongside a local coder in the same team. | `/model` |
| 9.10 | Voice input | Dictate directly into the prompt and optionally send when recording ends. | **Dictate** · `/voice` |
| 12.60 | Parallel agents | Split a goal across workers and follow their progress. | `/workers` · `epicradle swarm run --help` |
| 14.60 | Edit approvals | Decide whether to allow an edit once, grant wider permission or deny it. | `/ask` |
| 17.60 | Checkpoints | Preview changes and restore files after confirmation. | `/checkpoint before edits` · `/rewind` |
| 20.10 | Web dashboard | Open the local dashboard for chats, workers and approvals. | `epicradle web` |
| 22.10 | Editor integration | Run epiCradle as an agent for an ACP-compatible editor. | `epicradle acp` |
| 23.60 | Agent Skills | Load a reusable workflow with its own instructions and supporting files. | `epicradle skill list` |
| 24.70 | Code maps | Find files and symbols without making a model request. | `epicradle inspect map` |
| 25.50 | MCP tools | Discover and use tools from configured MCP servers in trusted projects. | `/mcp` |
| 26.10 | Plan mode | Explore the repository with read-only tools. | `/plan` |
| 26.50 | Project memory | Inspect saved facts and the sources they came from. | `epicradle memory list` |
| 26.87 | Session forks | Branch a saved conversation at an event. | `epicradle sessions fork --help` |
| 27.20 | Session search | Find earlier conversations by their contents. | `epicradle sessions search --help` |
| 27.50 | Git worktrees | Give parallel workers isolated working directories. | `epicradle swarm run --help` · `--isolated` |
| 27.77 | Git diffs | Review changed files and patches. | `/diff` |
| 28.00 | Checklists | Follow the steps of a multi-part request. | `/checklist` |
| 28.20 | Code search | Find text or outline a file’s symbols. | `grep_search` · `symbol_outline` |
| 28.37 | Code graph | Trace connections between symbols and follow function calls. | `code_graph` |
| 28.53 | Web search | Look up external sources using an approved search tool. | `web_search` |
| 28.70 | Spoken replies | Hear a summary of the assistant’s response. | `/voice` |
| 28.83 | Command palette | Search actions, shortcuts and CLI help. | `Ctrl+K` |
| 28.97 | Prompt queue | Line up a follow-up request while the current turn runs. | Enter during a turn |
| 29.10 | Drafts | Save an unsent prompt and return to it later. | `/drafts` |
| 29.23 | Focus mode | Expand chat to the full width of the terminal. | `/focus` |
| 29.37 | Themes | Preview terminal palettes and code highlighting. | `/theme` |
| 29.50 | Crews | Inspect persistent helpers with roles, budgets and session history. | `/crew` |
| 29.63 | Worker messages | Send a note or question to another worker in the same chat. | `team` · `send` |
| 29.77 | Mermaid diagrams | Visualize worker teams, plans and diagrams in the terminal. | `/mermaid` |
| 29.90 | Missions | Resume a saved sequence of work. | `/missions` |
| 30.03 | Schedules | Inspect tasks triggered by a timer. | `epicradle schedule list` |
| 30.17 | Webhooks | Trigger configured work when an event arrives. | `epicradle schedule webhook --help` |
| 30.30 | Approval inbox | Resolve approvals, plans and other decisions in one place. | `/inbox` |
| 30.43 | Sandboxing | Check what the selected sandbox can enforce. | `epicradle sandbox capabilities` |
| 30.57 | Context X-Ray | Inspect the context and instructions sent to the model. | `/xray` |
| 30.70 | Usage meters | Check spend, turn limits and context use. | `/meter` |
| 30.83 | OpenTelemetry | Export a session as trace data. | `epicradle telemetry export --help` |
| 30.97 | Shell scripting | Send a request from a shell script or pipeline. | `epicradle exec --help` |
| 31.10 | Task runner | Discover and run commands defined by the project. | `task_list` · `task_run` |
| 31.23 | Tool history | Search tool calls and jump back to them in the conversation. | `Ctrl+L` |
| 31.37 | Handoffs | Save a summary of the current work for a later session. | `/handoff` |

## Complete top-level command inventory

Run `epicradle` alone to open the interactive workspace. Add `--help` after any command below for its options. This list covers all 35 command families in [the CLI definition](../../crates/epicradle/src/main.rs). The built-in help action and the `skills` alias for `skill` are omitted from the count.

| Command | Purpose |
| --- | --- |
| `epicradle acp` | Serve an editor over the Agent Client Protocol. |
| `epicradle artifact` | Publish, list or inspect outputs and their provenance. |
| `epicradle channel` | Connect an inbox to a supported chat or issue service. |
| `epicradle config` | Inspect and change global or workspace settings. |
| `epicradle crewmate` | Create persistent helpers and send them work. |
| `epicradle daemon` | Share a running epiCradle service across clients. |
| `epicradle delegate` | Give one worker a task and receive a summary. |
| `epicradle deploy` | Propose, inspect and clean up deployments of saved outputs. |
| `epicradle doctor` | Check local setup and sandbox readiness. |
| `epicradle eval` | Run the built-in offline checks. |
| `epicradle evolve` | Draft changes to project instructions from saved lessons. |
| `epicradle exec` | Run one prompt from a script or pipe, with optional structured output. |
| `epicradle export` | Write loaded project instructions to a file. |
| `epicradle grants` | Review standing access to commands and external folders. |
| `epicradle inbox` | Review and answer requests for human decisions. |
| `epicradle init` | Create project instruction files. |
| `epicradle inspect` | Check the loaded context or map repository symbols. |
| `epicradle memory` | Record, list and promote facts. |
| `epicradle mesh` | Coordinate machines that share work. |
| `epicradle mission` | Plan, run, inspect and resume multi-step goals. |
| `epicradle models` | List models available from configured providers. |
| `epicradle openai` | Configure OpenAI access and use direct API commands. |
| `epicradle pack` | Inspect and install reusable bundles of helpers, skills and schedules. |
| `epicradle plugins` | Inspect plugin manifests and requested permissions. |
| `epicradle policy` | Create, sign and verify policy bundles. |
| `epicradle reflect` | Extract lessons from earlier sessions. |
| `epicradle resume` | Reopen the latest workspace chat or select a session by ID. |
| `epicradle sandbox` | Inspect providers, cache permissions and allowed file roots. |
| `epicradle schedule` | Manage scheduled and webhook-triggered work. |
| `epicradle sessions` | Find, view, fork, compact and export session history. |
| `epicradle skill` | Discover, inspect and run Agent Skills. |
| `epicradle swarm` | Plan work or run several workers in parallel. |
| `epicradle telemetry` | Export session traces for OpenTelemetry. |
| `epicradle voice` | Manage local speech models and the voice service. |
| `epicradle web` | Open the browser dashboard. |

## More ways to work

- [Terminal controls](../GUIDE.md#interactive-tui-controls) cover the command palette, prompt history, grouped activity, focus mode, workers, Markdown, selection, drafts and queued requests.
- [Session controls](../GUIDE.md#working-with-sessions) cover diagrams, compaction, restoring a checkpoint, undoing a restore and inspecting earlier chats.
- [Tools and tasks](../GUIDE.md#built-in-tools--offline-eval-gates) cover file operations, background commands, project tasks, web access, workers and tool permissions.
- [Web dashboard](../WEB_UI.md) covers browser chat, shared sessions, provider settings and approval choices.
