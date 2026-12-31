# epiCradle architecture

epiCradle is an event-sourced Rust coding assistant. The kernel coordinates provider calls, authorization, tools, checkpoints and session history. The terminal, dashboard and daemon share the kernel interface.

---

## 1. Workspace Topology

### CLI dependencies

```text
epicradle           (clap v4 binary: workspace/raw tui, init, exec, plugins, export, eval, config, delegate, daemon, acp, swarm, reflect, evolve, telemetry, policy, doctor, sessions)
 ├── epicradle-web      (Mission Control, projects and bots)
 ├── epicradle-plugin   (manifest inspection)
 ├── epicradle-tui      (Ratatui 0.30.2 + ratatui-termina Workspace-default TEA UI, Inspector tabs, Console Drawer, Kitty RGB)
 ├── epicradle-runtime  (KernelService, ConnectLlmProvider + LlmProvider streams, sandboxed tools, CAS rewind, OTLP/JSON GenAI telemetry)
 │    ├── connectllm       (provider SDK and native OpenAI operations)
 │    ├── compressllm      (context compaction and checkpoint verification)
 │    ├── epicradle-tasks     (discovery, parsing and command planning)
 │    ├── epicradle-policy    (cedar-policy v4, Ed25519 or keyed BLAKE3 authenticated enterprise bundles, shell AST risk, SecretRedactor, TaintTracker, TrustStore)
 │    ├── epicradle-sandbox   (macOS Seatbelt SBPL / Linux bwrap runner, environment allowlist, network isolation, bounded console runner)
 │    ├── epicradle-codeintel (PageRank repo-map, multi-language symbol outliner, lazy stdio LSP bridge, Cargo JSON diagnostics)
 │    ├── epicradle-mcp       (stdio + Streamable HTTP JSON-RPC 2.0 client + lazy Pack Router gating & untrusted taint)
 │    ├── epicradle-swarm     (Spec DAG + Kahn cycle validation + Mermaid export + bounded parallel orchestrator)
 │    ├── epicradle-evolve    (Native Harness Propose–Probe–Compose engine + passive /reflect ExperienceLibrary)
 │    ├── epicradle-harness   (c1..c8 HarnessTree IR, importers, SurfaceSpec validator, ContextCompiler)
 │    └── epicradle-storage   (SQLite WAL + FTS5 EventStore, blake3 CAS blob store)
 └── epicradle-types    (Canonical IDs, EventEnvelope, PolicyAuditEntry, HarnessTree IR, BudgetLedger)
```

---

### Extension points

[Sandbox providers](PROVIDERS.md) implement the command launcher behind `epicradle-sandbox`. The host selects one provider before kernel creation. Native, SRT and external launchers share path validation, environment filtering, process groups and bounded capture. OpenShell workers run separately with an explicit image and lifecycle.

For task integration, implement [`epicradle_tasks::Runner`](../crates/epicradle-tasks/src/runner.rs) in trusted Rust code. Choose the adapters at registry construction. This example exposes only Make tasks.

```rust
use epicradle_runtime::ToolRegistry;
use epicradle_tasks::runners::make::Make;

let tools = ToolRegistry::with_builtins()
    .with_task_runners(vec![Box::new(Make)])?;
```

To add a runner to the defaults, append it to `epicradle_tasks::all_runners()` and pass the vector to the same method. Both tool schemas advertise the selected IDs. Adapters run in the host process, so only install code you trust. They should describe commands as argument vectors. The task service runs them in the sandbox. Use the explicit `runner` argument to avoid probing other adapters. Listings may be reused for up to 60 seconds across at most 16 directory and runner pairs. A run reads the definitions afresh for classification and execution.

The [plugin registry](../crates/epicradle-plugin/src/lib.rs) provides tool providers and typed extensions. A host supplies launchers, an explicit grant and a current trust decision. Discovery reads declarations only. [REPL](../crates/epicradle-repl/src/lib.rs) backends implement the interpreter interface. The [MCP server](../crates/epicradle-mcp-server/src/lib.rs) exposes a separate embedding API for external clients. Neither library installs a command or a service by itself.

## 2. Canonical `c1..c8` Harness IR (`epicradle-harness`)

epiCradle treats the agent harness as a typed, statically validated, content-addressed `HarnessTree` rather than ad-hoc markdown:

| Component | Path in `.epicradle/` | Context Cost | Role |
| :--- | :--- | :--- | :--- |
| **`c1` System Prompt** | `systemprompt.md` | Always-On (capped) | Core role and workflow discipline |
| **`c2` Guardrails** | `guardrails.md` | Always-On (capped) | Standing invariants and skill trigger lines |
| **`c3` Durable Memory** | `memory.md` | Always-On (capped) | Reusable domain facts (never stale matter guesses) |
| **`c4` Tool Guidance** | `tool_guidance.md` | Always-On (capped) | Compact tool usage rules |
| **`c5` Subagents** | `sub_agents/<name>/AGENT.md` | Isolated Context | Large-input / small-output delegation (`description:` required) |
| **`c6` Skills / Packs** | `skills/<name>/SKILL.md` | On-Demand | Procedural workflows; index advertised, body loaded on trigger |
| **`c7` Deterministic Helpers** | `scripts/*`, `skills/<n>/scripts/*` | Zero until run | Repeatable verification/extraction helpers |
| **`c8` In-Loop Hooks** | `hooks.json` (WASI plugins planned on roadmap) | Zero prompt tokens | Non-skippable lifecycle enforcement (`PreToolUse`, `PostToolUse`, etc.) |

### Compatibility Layering & Precedence
`load_workspace_harness()` layers with full provenance tracking:
1. Built-in concise epiCradle defaults
2. Drop-in importers: `AGENTS.md`, `CLAUDE.md`, `.agents/skills/*/SKILL.md`, `.claude/skills/*/SKILL.md`, `.codex/skills/*/SKILL.md`, `.kiro/steering/*.md`, `.codex/hooks.json`
3. Workspace `.epicradle/` native files (highest precedence). A native file replaces a built-in default of the same name. A native `.epicradle/memory.md` is the exception: it adds to what the importers read from `AGENTS.md`, `CLAUDE.md` and steering files, and goes first, so the operator's own text stays distinguishable from imported repository text.

Skills are also found one category folder deeper (`<root>/<category>/<name>/SKILL.md`) and, after the workspace roots, in the user's own folders (`<data_dir>/skills`, `~/.agents/skills`, `~/.claude/skills`). The workspace wins on a name clash. Only the `SKILL.md` of a user-level skill is loaded: the model cannot read outside the workspace, and helper scripts run only from workspace skills. `LoadedHarness::include_skill_at` loads one skill folder the user named on the command line, read-only.

### Static Pre-Flight Validation (`validate_tree`)
- Path normalization & traversal rejection (`..`, leading `/`, off-surface files)
- Hard always-on character cap (`24,000` chars default)
- Skills require a YAML description and nonempty Markdown instructions. Named skills must match the parent directory and can run without guardrail edits. Legacy unnamed skills still use always-on trigger lines. `autotrigger()` can repair missing triggers. The optional `triggers` extension accepts a comma-separated string or a YAML list.
- Subagent frontmatter (`description:` required, `allow_subagents` respected)
- Always-on and legacy script references must exist in the tree or `reserved_scripts`. Missing helper references in named skills produce warnings because examples may mention hypothetical files. Execution always checks the resolved path, active skill, trust and policy.
- `hooks.json` schema and `PascalCase` event validation
- Jinja/template brace guard warnings (`{{`, `{%`)

### KV Prompt-Cache Invariant (`ContextCompiler`)
`ContextCompiler::compile()` splits every prompt into:
- **`cached_prefix` + `cached_prefix_hash`**: Only `always_on` (`c1..c4`) + sorted compact skill/subagent index. Skill entries include their workspace source path and one-line description. Explicit-only skills stay out of the index.
- **`dynamic_context`**: Triggered skills, steering matches, diagnostics, and turn history.

### Append-only requests
Within a session every request extends the one before it: the same `system` and `tools`, and the same messages in the same places, with new ones only at the end. On models with preserved thinking a thinking block is signed against all of that, so a change to anything already sent invalidates it. It also breaks the prompt cache on every provider.
- **`system` and `tools`** are pinned in the event log (`request_pinned`, blobs in the CAS) at the session's first request. A harness that changes later (reload, promoted skill, installed pack, accepted evolution, edited `CLAUDE.md` on resume) is stated in a stored `harness_updated` message at the end. New sessions use the new harness.
- **Turn context, the meter line and harness updates** are stored as events (`model_input`, `harness_updated`) where they were first sent, and replay puts them back there. Context that has not changed since the model last read it (role guidance, persona) is not sent again.
- **Assistant turns go back exactly as the model sent them.** A text block stays a block (two text blocks in a row are not joined), and citations and provider fields on text and tool_use blocks (Anthropic `caller`) are stored and sent back. OpenAI Responses items keep their shape too: a reasoning summary keeps each part apart, and a message item's `id`, `status` and `phase` stay with its text, so both go back as they came. Old stored events load with those fields empty.
- **Operator instructions are system messages.** Role guidance, the worker limit, a team assignment and harness updates are stored `role: "system"` messages that stay where they were first sent, and are sent again only when the text changes. A system message must follow a user turn and be followed by an assistant turn or nothing, so when the kernel stored a user message after one (the meter, the next prompt) the request builder moves it behind the user messages up to the next assistant turn. That depends only on the stored messages, so every request and replay places it the same way. A model that does not keep a system message in place (ConnectLLM's `mid_conversation_system` capability is false or unknown) gets the same text as a user message in the same place.
- **Text other people can edit stays out of `system` and out of untrusted text.** In a new session `AGENTS.md`, `CLAUDE.md`, `.kiro/steering` and a repo `.epicradle/memory.md` are not compiled into `system`. The memory facts never are. Each file is delivered after the next user message. In an untrusted workspace, and always for the memory facts, epiCradle writes a `read_file` call (a `memory_query` call for the facts) and its result as two stored events, and the model reads the text as data. In a trusted workspace a file is a stored user message that starts `[Workspace instructions: <path>]`, because the user expects the model to follow it. A changed file is a new pair or message with a new id, and a removed file is a note that says so. Only what changed since the model last read it is sent, and a compaction that folds a copy makes the next turn send it again. The harness operator's own files (`systemprompt.md`, `guardrails.md`, `tool_guidance.md`), the skill index and the subagent list stay in `system`. A session pinned before this keeps its files in `system` (`request_pinned.workspace_text_in_messages` is false) and hears of changes in a `harness_updated` system message.
- **Compaction** is the one allowed break. On a model with preserved thinking, the thinking of the turns kept behind a fold is dropped. Thinking made after the fold stays.
- **Recovery:** if the provider rejects a thinking block as bound to a different conversation, the kernel retries once with `drop_block`, records `thinking_recovery`, and keeps `drop_block` on for the rest of the session.
- **Images** the request budget left out (`images_excluded`) stay out of later requests.
- **Safety and privacy come before keeping thinking valid.** Sensitive tool arguments (a webhook secret, for example) are redacted when the call is first received, and a tool call whose JSON did not parse is stored as the malformed-JSON marker. Both are done before the first resend, so every request carries what the model later saw, and the arguments the model gets back are not the ones it wrote. That departs from "send each turn back exactly" on purpose. A partial answer (a cancelled or failed stream, or a token-limit stop) keeps its thinking and text in order and drops only its `tool_use` blocks, which never ran and have no result to pair with.

---

## 3. Event-Sourced Storage (`epicradle-storage`)

Every session is persisted in an append-only SQLite database (WAL mode, foreign keys enforced) paired with a `blake3` Content-Addressed Store (`<data_dir>/blobs/<aa>/<hash>`):

- **`sessions`**: `id`, `created_at`, `updated_at`, `workspace`, `title`, `model`, `harness_fingerprint`, `parent_session_id`, `fork_seq`.
- **`events`**: `(session_id, seq)` primary key, `id` (ULID), `timestamp` (`jiff::Timestamp`), `kind`, `payload_json`.
- **`events_fts`**: `FTS5` virtual table indexing prompts, assistant text, and tool outputs for instant full-text session search.
- **Time-Travel Forking**: `fork_session(session_id, at_seq)` atomically clones `1..=at_seq` into a new `SessionId` and appends a `SessionForked` event.

---

## 4. Kernel & Provider Contracts (`epicradle-runtime`)

- **`KernelService`**: Async interface (`create_session`, `load_events`, `list_sessions`, `search_sessions`, `fork_session`, `compact_session`, `submit_turn`, `delegate_subagent`, `plan_swarm`, `run_swarm_dag_isolated`, `evolve_harness_with_mode`, `reflect_session`, `export_telemetry`, `subscribe`) implemented by `LocalKernel` and `RemoteKernel` (with live `session/cancel` propagation). All state transitions persist to `EventStore` first and broadcast `EventEnvelope`s to subscribers.
- **`LlmProvider`**: Unified streaming delta interface (`TextDelta`, `ThinkingDelta`, `ToolUse`, `Usage`, `Done`) implemented by:
  - `MockProvider` (deterministic multi-step tool-calling & simulated cache-read metrics for tests and `--demo`)
  - `ConnectLlmProvider` (primary embedded zero-hop `connectllm` SDK adapter supporting `anthropic`, `openai`, `openai-chat`, `gemini`, `ollama`, `lmstudio`, `llamacpp`, `groq`, `deepseek`, `together`, `fireworks`, and `xai`, named Chat Completions and Responses endpoints, plus `InProcessBackend` adapters, `Catalog`-backed model context windows & fixed-point microdollar USD pricing, prompt-cache markers, and `cache_affinity_key` propagation)
  - Standalone lightweight HTTP SSE fallbacks (`AnthropicProvider`, `OpenAiCompatProvider`, `GeminiProvider`) retained in `epicradle_runtime::provider` for direct embedding tests
- [Generated core and global bot tools](CAPABILITIES.md)

---

## 5. Dual-Mode Ratatui + Termina UI (`epicradle-tui`)

Built on `ratatui` 0.30.2 + `ratatui-termina` 0.1.0 (`termina 0.3.3`) following Ratatui's **TEA (The Elm Architecture)** pattern (`Model`, `Message`, `Command`, `tick_rate() -> Option<Duration>`):

- **Idle-Safe Tick Rate**: `Model::tick_rate()` returns `None` when idle (**0% CPU**), `Some(80ms)` while streaming or executing tools, and `Some(40ms)` briefly while theme/focus/tab transitions decay.
- **Synchronized Frames**: Draws wrapped in DECSET 2026 (`\x1b[?2026h` … `\x1b[?2026l`).
- **Workspace Mode (`UiMode::Workspace`, Default)**: Alt-screen multi-pane workspace with `Spacing::Overlap(1)` + `MergeStrategy::Exact` collapsed borders, `BorderType::Thick` active pane highlight, `Style::underline_color` tab/security accents, `TranscriptState::follow_last()` auto-tailing, 6-tab Right Inspector (`X-Ray`, `Diffs`, `Policy`, `Events`, `Code`, `Swarm`), persistent list/table scroll states with `Scrollbar` on diffs/audits & overflowing modals, full SGR mouse + hover + draggable splitters (`HitMap`), and floating `Ctrl+K` Command Palette / `Ctrl+O` Sessions / Approval modals with `Block::shadow(Shadow::custom(dimmed()))`.
- **Raw Mode (`UiMode::Raw`, `--raw` / `Ctrl+G`)**: Anchored `Viewport::Inline` at bottom showing active `[Policy:*]` + trust/taint status; completed turns, errors, and notices flush into native scrollback via `Terminal::insert_before()` (`ScrollByRegion`) at live terminal width; SGR mouse capture stays **OFF** for native scrollback/selection.
- **Modern Terminal Sequences**: Kitty keyboard push/pop, OSC 8 hyperlinks (`CellDiffOption::ForcedWidth`), OSC 9;4 progress bar, and panic-safe terminal restoration.

### ACP JSON-RPC 2.0 Surface (`epicradle acp`)
The [stdio dispatcher](../crates/epicradle/src/acp.rs) registers a turn before reading the next frame so an immediate cancellation can find it. The [v1 adapter](../crates/epicradle/src/acp/v1.rs) handles text blocks, streamed updates, one-time permission callbacks and stop reasons. String prompts retain epiCradle's existing event and approval format. Both paths use the same kernel. See [client setup](GUIDE.md#connect-an-acp-client).


---

## 6. Distribution

The CLI links the terminal UI, dashboard server and runtime into one executable. Workspace transactions use Unix filesystem operations in the [TurboEdit workspace library](../vendor/README.md#transaction-locks). Native shell isolation uses Seatbelt on macOS and bubblewrap on Linux. The [CI workflow](../.github/workflows/ci.yml) builds each platform on a matching runner. [Optional Epichord builds](../vendor/README.md#local-voice-build) use MLX on Apple silicon or ONNX Runtime on Linux x86-64. The speech worker communicates over a private Unix socket.

See the [generated inventory](CAPABILITIES.md) for the current tools and offline checks, and the [CLI reference](GUIDE.md#cli-commands) for commands.
