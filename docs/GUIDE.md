# epiCradle user guide

[First session](../README.md#first-session) · [Contributing](../CONTRIBUTING.md) · [Commands](#cli-commands) · [Terminal controls](#interactive-tui-controls) · [Development](#development--verification)

## Find your way around

Run commands that start with `epicradle` in a shell from your project directory. Enter commands that start with `/` in a epiCradle chat. Press Ctrl+K in the terminal or dashboard to search for an action.

| I want to… | Start here |
| --- | --- |
| Explore a project before editing | [First session](../README.md#first-session) and [sandbox diagnostics](SANDBOX.md#check-native-isolation) |
| Choose a provider or use different models for coding and review | [Connections](#live-llm-providers--configuration-connectllm) and [model routing](#model-routing-and-delegation) |
| Review a command, edit or folder request | [Approvals and folder access](#approvals-folders-and-queued-messages) and [tool permissions](CAPABILITIES.md) |
| Find a tool result, resume a chat or undo a change | [Workspace controls](#workspace-controls) and [sessions and checkpoints](#working-with-sessions) |
| Work from a browser or editor | [Dashboard](WEB_UI.md) and [ACP clients](#connect-an-acp-client) |
| Adapt epiCradle to our team | [Project instructions](#project-instructions), [skills](#run-an-existing-agent-skill), [task runners](#project-tasks-task_list-task_run) and [sandbox providers](PROVIDERS.md) |
| Maintain a shared installation | [Operations, backup and recovery](OPERATIONS.md) |

## Project instructions

From the project root, run `epicradle inspect context`. Look under **Provenance** to see which files supplied the instructions. You can keep using `AGENTS.md` or `CLAUDE.md`. Add a short, specific rule to reflect how the team works. Here’s one example for a Rust project.

> When fixing a bug, add a regression test in the affected crate. Run that test first and include the exact command in your summary.

For notes specific to epiCradle, add `.epicradle/memory.md`. To start with the built-in templates, run `epicradle init`. It creates missing files in `.epicradle/` and leaves existing files alone. Review your changes before using `--force`, which replaces the starter files.

| Starter file | What to customize |
| --- | --- |
| `systemprompt.md` | The assistant’s role and how you want it to communicate |
| `guardrails.md` | Project conventions and mistakes to watch for |
| `tool_guidance.md` | How the assistant should choose and use tools |
| `policy.cedar` | [Policy rules](#your-own-policy-rules) for a trusted workspace |

Run `epicradle inspect context` again and review any validation messages. Keep credentials out of these files. Instructions can become part of a model request. Use [policy](#your-own-policy-rules) and [sandbox permissions](SANDBOX.md) to enforce access restrictions.

## Run an existing Agent Skill

Keep the skill directory intact, including any `references/`, `assets/`, and `scripts/`. The following example uses the [Agent Skills format](https://agentskills.io/specification). Run it from the epiCradle checkout, or copy the example folder from the archive into your project under `examples/`. The review uses your staged Git changes and a configured model.

```bash
epicradle skill show examples/review-changes/SKILL.md
epicradle skill run examples/review-changes/SKILL.md "Review my staged changes"
```

For discovery by name, put the directory in `.agents/skills/review-changes/`. A path you type on the command line may point anywhere, including outside the workspace; epiCradle reads that folder without changing it. With `--attach`, use names.

Skills are found in this order. The first folder with a matching name wins as a whole, so workspace skills win over personal ones:

1. In the workspace: `.epicradle/skills/`, `.agents/skills/`, `.claude/skills/`, then `.codex/skills/`. Each can hold skills directly (`<root>/<name>/SKILL.md`) or one folder deeper (`<root>/<category>/<name>/SKILL.md`, the layout of Google's skills repository).
2. In your own folders: the `skills` folder of the epiCradle data directory (`~/.epicradle/skills`), then `~/.agents/skills`, then `~/.claude/skills` (same two layouts).

The model loads any listed skill with the `skill` tool (it gives a name, never a path, and gets only that skill's `SKILL.md`). It may run the helper scripts of workspace skills, including skills in category folders, but only in a trusted workspace, under policy and in the sandbox. A skill from your own folders is loaded the same way, but its helper scripts are not run (`epicradle skill show` says so). Links that leave a skill's folder are refused, and size limits apply everywhere.

The skill list in the model's prompt shows each skill's full description (up to the 1,024 characters the Agent Skills specification allows). If the list outgrows its size budget, every long description is cut at the same length, and the list says how many were shortened or left out and how to see them.

```bash
epicradle skill list
epicradle skill show review-changes
epicradle skill run review-changes "Review my staged changes"
```

Use `/skill review-changes Review my staged changes` in chat to select only that workflow. epiCradle also recognizes `$review-changes`, `/review-changes` and whole-name mentions. The model can read relevant skills by description. Set `disable-model-invocation: true` to require explicit invocation.

A minimal `review-changes/SKILL.md` looks like this.

```markdown
---
name: review-changes
description: >
  Review staged changes for regressions and missing tests.
  Use when the user requests a pre-commit review.
---

Inspect the staged diff. List findings by severity with file and line references.
```

`list` and `show` work offline and print each skill's `metadata.version`, `license`, `compatibility` and `allowed-tools`. `run` submits a normal headless agent turn. Skill metadata, including `allowed-tools`, grants no permissions. Helper execution requires a trusted workspace and remains subject to policy, approvals and the OS sandbox. Headless runs deny interactive approval requests. Use chat when you want to review each request. Python, Node.js, Bash and POSIX shell helpers require the corresponding interpreter on the host.

## Web dashboard

Run `epicradle web` and open the private loopback URL it prints. Use **Ctrl+K** or **⌘K** to search actions and CLI help. Open **Inspector** for workspace health, session limits, history, crew, missions, artifacts, and policy. See the [dashboard guide and feature coverage](WEB_UI.md).

## Model settings

Each setting changes how a model is called. Unset keeps the model's own default except for OpenAI GPT-6.3 Astra, where epiCradle uses medium effort. Set a default with `epicradle config set KEY VALUE` (operator config), for one run with `--effort LEVEL` or `--setting KEY=VALUE`, and for one chat with `/effort LEVEL` or `/set KEY VALUE` in the TUI and the web dashboard. A change in a chat applies from the next request and `default` gives the setting back to the configured default. Workers started with `session_spawn` use their role defaults, each fitted to its own model.

| Setting | Values | What it does |
| :--- | :--- | :--- |
| `effort` | `none`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max` | How hard the model thinks. epiCradle shows the thinking summary when the model returns one. A level the model lacks is sent as the nearest one, and a notice says so |
| `effort_policy` | `manual` (default), `lower`, `bounded:LEVEL` | Which temporary effort requests can run without a separate operator decision |
| `speed` | `standard`, `fast` | Faster output at a higher price, on models that offer it |
| `service_tier` | `auto`, `standard_only` | Whether priority capacity may serve the call |
| `inference_geo` | `us`, `global`, ... | Where the provider may run the call |
| `verbosity` | `low`, `medium`, `high` | How long the answers are, on providers that support it |
| `web_search`, `web_fetch`, `code_execution` | `on`, `off` | Let the provider search the web, fetch a page or run code in its own sandbox for the model. Provider fees and limits vary. OpenAI Responses allows up to five built-in calls per request in epiCradle. The search terms and URLs go to the provider. While `web_search` or `web_fetch` is on, the provider's tool takes the place of epiCradle's own tool of that name, so epiCradle's address checks and untrusted-content marking do not apply to it |
| `file_search` | Comma-separated IDs or `off` | Search OpenAI vector stores or xAI collections |
| `x_search` | `on`, `off` | Let Grok search X posts and profiles. Requires a pinned xAI model |
| `refusal_fallback` | `default` or a model id | When the model declines, let the provider try another |

### Adaptive reasoning effort

Use `effort` and `effort_policy` for defaults. Prefix either with `orchestrator_`, `coder_`, `lite_` or `reviewer_` for a role. For example:

```sh
epicradle config set orchestrator_effort xhigh
epicradle config set orchestrator_effort_policy lower
epicradle config set lite_effort low
epicradle config set coder_effort_policy bounded:high --workspace-scope
```

The last example applies only to this canonical workspace path. epiCradle stores workspace effort overrides in **your global config**, not in repository-controlled files. Use `default` with the same key and scope to remove an override. Restart epiCradle to pick up file changes. Workspace values replace matching global keys; role-specific keys then take precedence over generic ones. Launch settings override these defaults. In a local chat, `/set effort_policy bounded:medium` sets the current session policy and `/effort high` sets its baseline. `/set coder_effort low` targets directly spawned coder workers; the parent's generic chat override and temporary changes do not transfer. A worker's own settings take precedence.

The `request_effort` tool asks to change **only the calling agent**, starting with its next model response. `manual` requires one-time approval. `lower` permits levels at or below the configured baseline (asks if unknown); `bounded:high` permits up to high regardless of baseline. Outside the automatic range, or after untrusted input, epiCradle asks even in Auto mode. With no approver it declines. These rules never override a Cedar denial. A bound limits automatic requests, not your baseline, provider billing, or explicit one-time approvals.

The default window is four subsequent tool calls or 120 seconds. A request can set `tool_calls` (1–32) and `seconds` (1–600). The first limit, turn end, model change or change of baseline/policy ends the override. Checks happen between model requests: an in-flight response or parallel batch is not interrupted. The agent can reevaluate and request a fresh window; this does not reset normal budget or step limits. Sessions with an older pinned tool list need a new chat to discover the tool. Provider support and actual effort levels vary.

Changing `effort` or thinking in the middle of a chat can make the provider re-read the conversation once at full price, because Anthropic does not reuse cached messages made with different thinking settings (the system prompt and tools stay cached). Anything the provider ignored or changed in a request, and every refusal with its reason, appears in the chat as a note.

### Live LLM Providers & Configuration (`connectllm`)

epiCradle routes live model traffic through the in-process `connectllm` SDK. See [dependency sources](../vendor/README.md). Use `epicradle models xai` to query xAI alone. Run `epicradle models` to check all providers, which can trigger keyring prompts.

List OpenAI and xAI together with `epicradle models openai xai`. If one provider is unavailable, you still get results from the others. In JSON output, `providers` contains the selected accounts, `models` combines their results and `error` reports any failures. The singular `provider` is set only for a single selection.

To load several providers at startup, run `epicradle --provider openai --provider xai`. The first provider is the default. You can also separate names with commas. The shortcut `epicradle --openai models` still lists OpenAI Responses models.

Use the full name shown under **Discovered Chat Models** in place of `PROVIDER/MODEL`. The first command starts a read-only session. The second saves a default for future sessions in this project.

```sh
epicradle --plan --model PROVIDER/MODEL
epicradle config set model PROVIDER/MODEL --workspace-scope
```

Check `epicradle config show` when a chat uses a different model than expected. A [role assignment](#model-routing-and-delegation) can take precedence over the default. Supply API keys through provider environment variables or [saved credentials](#reuse-an-openai-api-key).

- **Anthropic:** `ANTHROPIC_API_KEY`, optional `ANTHROPIC_BASE_URL` (`--provider anthropic`)
- **OpenAI Chat / Responses:** `OPENAI_API_KEY`, optional `OPENAI_BASE_URL` (`--provider openai-chat`, `--provider openai`)
- **Google Gemini:** `GEMINI_API_KEY`, optional `GEMINI_BASE_URL` (`--provider gemini`)
- **Local Runtimes:** `OLLAMA_URL` (`--provider ollama`), `LMSTUDIO_URL` (`--provider lmstudio`), `LLAMACPP_URL` (`--provider llamacpp`)
- **Additional Cloud Presets:** `GROQ_API_KEY` (`--provider groq`), `DEEPSEEK_API_KEY` (`--provider deepseek`), `TOGETHER_API_KEY` (`--provider together`), `FIREWORKS_API_KEY` (`--provider fireworks`), `XAI_API_KEY` (`--provider xai`)
- **Automatic routing** uses the provider prefix of the selected model. A bare model name uses the default endpoint.

Persistent defaults can be stored globally in `<data_dir>/config.json` or per workspace in `.epicradle/config.json` (`--workspace-scope`). Effort settings are the exception described above: workspace scope is stored in the operator's global file.
- **Supported config keys:** `provider`, `model`, `orchestrator`, `coder`, `lite`, `reviewer`, `lmstudio_url`, `lmstudio_servers.<name>`, `budget_usd`, `max_steps`, `raw`, `auto_approve`, `policy_bundle`, `theme`, `effort`, `speed`, `service_tier`, `inference_geo`, `verbosity`, `web_search`, `x_search`, `web_fetch`, `file_search`, `code_execution`, `refusal_fallback`
- **Security isolation:** Workspace `.epicradle/config.json` cannot inject provider URLs, `budget_usd`, `max_steps`, `auto_approve`, `policy_bundle`, or any model setting (the last group changes what a call costs and what leaves your machine).

### Using Grok

Set `XAI_API_KEY` or save the key in Settings. Choose an available model from discovery or specify the route directly. These examples send project context to xAI and may incur charges.

```sh
epicradle --model xai/grok-4.7 --effort high exec "Review the working tree"
epicradle --model xai/grok-4.7 --setting x_search=on exec "Find recent X posts about Rust releases"
```

epiCradle streams [Responses](https://docs.x.ai/developers/rest-api-reference/inference/chat) with `store=false` and replays [encrypted reasoning](https://docs.x.ai/developers/model-capabilities/text/reasoning) from local history. Keep a conversation on the same xAI team. Older Grok history tagged with the shared OpenAI protocol loses its encrypted context on upgrade.

On [Grok 4.7](https://docs.x.ai/developers/models/grok-4.7), use `low`, `medium`, `high` or `xhigh`. epiCradle maps `minimal` to `low` and `max` to `xhigh`. Only Grok 4.3 accepts `none`. Leave `verbosity`, `inference_geo`, `refusal_fallback` and provider-run `web_fetch` unset. For priority service use `speed=fast`. The `standard_only` tier is unavailable.

Opt into hosted tools with `web_search=on`, [`x_search=on`](https://docs.x.ai/developers/tools/x-search), `code_execution=on` or `file_search=collection_ID`. Supply up to ten comma-separated [collection IDs](https://docs.x.ai/developers/tools/collections-search). Use `off` before switching providers. Hosted tools run on xAI and may add fees. epiCradle requests at most five agentic turns per response. Each turn can include multiple calls, and X search charges depend on posts and profiles fetched.

### Connect your own provider

For a custom server that implements Chat Completions or Responses, add an entry under `providers.custom` in your global `config.json`. You can also use `epicradle config set providers.custom.NAME 'JSON'`. Replace `NAME` with a unique name and `JSON` with an object containing the following fields.

| Field | Value |
| --- | --- |
| `protocol` | `openai-chat` for Chat Completions or `openai-responses` for Responses |
| `base_url` | The trusted server’s API base URL, including the version prefix if required |
| `api_key_env` | The name of a dedicated environment variable holding the key. Omit for anonymous access. |

Choose a name of up to 64 lowercase letters, digits, hyphens or underscores, starting with a letter. Built-in names are reserved. A configured name takes precedence over a matching model namespace.

Workspace settings cannot define endpoints. Named endpoints receive your requests and the selected credential. They never inherit a saved OpenAI key. Restart after changing the global file or environment. If discovery is unavailable, enter the full `provider/model` name manually in the picker. Update saved role assignments before removing an endpoint with `epicradle config set providers.custom.NAME unset`.

### Choosing an OpenAI API

**Upgrading a pre-release installation?** `openai` now uses Responses. Change existing `openai/MODEL` selections to `openai-chat/MODEL` to keep Chat Completions, including any saved role assignments. The old `openai-responses` name remains an alias for `openai`. Both built-in routes share the same OpenAI account.

[Create an API key](https://platform.openai.com/api-keys) for your project. Start a chat with `epicradle --openai` or run a single prompt. These examples send project context to OpenAI and can incur API charges. Choose a model your project can access.

```sh
epicradle --openai --plan exec "Explain the current diff"
epicradle --model openai/gpt-6.3-astra --effort high exec "Explain the current diff"
epicradle --model openai-chat/gpt-5 exec "Explain the current diff"
```

The first two commands use Responses. The third uses Chat Completions. With `--openai`, a matching configured orchestrator or model takes precedence over the fallback [GPT-6.3 Astra](https://developers.openai.com/api/docs/models/gpt-6.3-astra) (`gpt-6.3-astra`). Both OpenAI routes default to medium effort for this model. Override either setting with `--model` or `--effort`. Use `epicradle openai request GET models` to check API access without starting an agent session.

Run `epicradle models openai` to list your project’s chat models for Responses or `epicradle models openai-chat` for Chat Completions. The list uses the provider’s creation timestamps, newest first. Undated entries come last. In the terminal, open `/model` and choose a role to browse or type a full model ID such as `openai/gpt-6.3-astra`. If discovery fails, the provider-specific command shows the error.

Choosing an OpenAI orchestrator opens the effort picker. Open it anytime with `/effort`. Use the arrow keys or type to filter, press Enter to apply, or Esc to keep your current effort. For GPT-6.3 Astra, choose low, medium, high, xhigh or max. `/effort high` applies the value directly and `/effort default` clears the session override.

**Credentials.** Both APIs and the direct commands check a nonblank `OPENAI_API_KEY` first, then [saved credentials](#reuse-an-openai-api-key) (OS keyring first, file fallback). If neither is available, enter the key at the hidden terminal prompt. epiCradle keeps that entry in memory for this run and does not save it. Check the destination before entering a key. A custom `openai_base_url` or `OPENAI_BASE_URL` receives your key and requests. Use only a trusted endpoint with the API prefix (usually `/v1`). Agent mode also supports keyless OpenAI-compatible servers, so supply credentials ahead of time for a custom server that requires them.

For other API-key providers, explicitly select the provider and model, for example `epicradle --provider anthropic --model MODEL_ID`. Chat, resume, `exec` and skill runs can prompt when you explicitly select a provider or qualified model. Local runtimes need no key. Bedrock can use AWS credentials and Vertex uses Application Default Credentials. Configure attached sessions on the daemon host.

**Scripts and CI.** Inject the provider variable from a secret manager. When stdin or stderr is redirected, epiCradle skips the prompt and reports the missing variable. Never paste keys into command arguments, chat, repository files or shell history. Use a separate key per user, restrict its permissions and rotate exposed keys. See [OpenAI’s API key safety guidance](https://help.openai.com/en/articles/5112595-best-practices-for-api-key-safety).

| Feature | `openai` | `openai-chat` |
| :--- | :--- | :--- |
| Endpoint | [Responses](https://developers.openai.com/api/reference/resources/responses/methods/create) | [Chat Completions](https://developers.openai.com/api/reference/resources/chat/subresources/completions/methods/create) |
| Streaming, image input, function calls and strict JSON output (`exec --output-schema`) | Yes, model dependent | Yes, model dependent |
| Reasoning | Effort, summaries when returned, and encrypted reasoning replay | Effort on supported models |
| Provider-run tools | Opt in with `--setting web_search=on` or `--setting code_execution=on` or `--setting file_search=vs_ID`. The five-call cap is shared. | Use epiCradle function tools |
| Output limit | `max_output_tokens` | `max_completion_tokens` on OpenAI hosts, `max_tokens` on third-party compatible servers |
| Prompt caching on supported models | epiCradle requests cache lifetimes for reusable prefixes | epiCradle leaves breakpoint lifetimes to the server for compatibility |

epiCradle sends `store=false` on Responses and replays history from the local session. The request still goes to the configured provider. [OpenAI data controls](https://developers.openai.com/api/docs/guides/your-data) describe retention and abuse monitoring.

On both routes, `service_tier=standard_only` selects OpenAI's default tier. `speed=fast` requests priority processing and may cost more. These settings conflict. Leave `inference_geo` and provider-run `web_fetch` unset for OpenAI. To select a region, use the regional base URL for your project.

### Reuse an OpenAI API key

**Across terminal sessions**, run these commands separately. Paste the complete key only at epiCradle’s hidden login prompt.

```sh
unset OPENAI_API_KEY
epicradle openai login
epicradle models openai
```

Login replaces the shared OpenAI key in the OS keyring (login Keychain on macOS, Secret Service on Linux). epiCradle reads it back to verify that the complete value was stored. Login makes no network request, never falls back to a file and leaves existing file copies in place. The models command checks API access using the configured endpoint. Restart existing epiCradle sessions or daemons to pick up the change.

**If a new key is rejected on macOS**, the [macOS security tool](https://github.com/apple-oss-distributions/Security/blob/main/SecurityTool/macOS/keychain_add.c) uses [getpass](https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man3/getpass.3.html) for its hidden password prompt. It discards input after 128 characters. If you used that prompt, replace the entry with `epicradle openai login`. A truncated key cannot be recovered from Keychain. If you no longer have the full key, create a replacement in the [OpenAI dashboard](https://platform.openai.com/api-keys) and revoke the unusable one.

Approve Keychain access only for a epiCradle binary you trust. To remove the entry, use Keychain Access to delete the generic password with service `dev.epicradle.credentials` and account `openai`. Removing a local copy does not revoke the key at OpenAI.

**For several runs in one terminal**, use the shell’s hidden `read` prompt. In zsh (the macOS default), run

```zsh
read -rs 'OPENAI_API_KEY?OpenAI API key: ' && export OPENAI_API_KEY
```

In Bash, run

```bash
IFS= read -rs -p 'OpenAI API key: ' OPENAI_API_KEY && export OPENAI_API_KEY
```

Enter the key when prompted and press Return. Programs started from that shell inherit the key until you run `unset OPENAI_API_KEY` or close the shell. Already running programs keep their copies. Avoid putting the key in shell startup files or printing it to verify setup.

**Startup and provider switching.** epiCradle checks stored keys only for the selected providers and configured model roles. OpenAI Chat and Responses share one lookup. A nonblank provider API key in the environment skips its stored key. Local models need no key. With several cloud providers configured, macOS may still request access separately for each account. epiCradle does not retry a missing or denied key on every turn; restart after changing Keychain access.

**Diagnose repeated prompts.** For one launch, run `EPICRADLE_KEYRING_TRACE=1 epicradle`. Look for `[epicradle:keyring …]` lines on stderr. Each `begin` and `end` with the same process and call ID brackets one native operation. `provider` means an API key, `provider-index` means the stored provider list, and `other` covers non-provider storage. The trace records elapsed time, not account names, key values, results or error text. It does not observe other apps or macOS internals: two dialogs do not necessarily mean two epiCradle reads. Share only the trace lines, not passwords or full terminal logs.

Open `/model` to browse currently available models without unlocking other accounts. To check additional accounts during chat, enter `/model openai xai` or `/models openai xai`. Choose a text role, then select a model or type a full `provider/model` name. The provider filter applies only to that picker. Reopen `/model` to browse all available models again.

`epicradle doctor` reports provider configuration and recognizes environment keys without reading saved provider keys. Run `epicradle doctor --check-credentials` to include saved keys for all providers. This can trigger an OS keyring prompt. The check looks for keys locally without validating them against provider APIs. In JSON, `stored_credentials_requested` records whether you requested the lookup. When it is false, a provider with `configured: false` may still have a saved key.

**Web Settings** tries the OS keyring (Keychain on macOS, Secret Service on Linux). If disabled or unavailable, epiCradle can save keys as plaintext in `<data-dir>/credentials.json` with owner-only permissions (`0600`). Keyring access is disabled for data directories under the system temporary directory or when `EPICRADLE_DISABLE_KEYRING=1` or `true`. Use `epicradle openai login` for keyring-only storage.

### Direct OpenAI commands

Apart from local `login`, `epicradle openai` subcommands call ConnectLLM using the same global endpoint and credentials. API charges may apply. Direct API calls run independently of chat, local voice, the workspace and the agent tool loop. They reject attached sessions, agent policy bundles and session budgets because they have no session accounting. Set a provider-side spending limit. Only run these commands with inputs you intend to send. JSON request files can enable remote tools or storage.

Use native JSON objects for model-specific options. The examples below use placeholder IDs. Replace them with IDs returned by the preceding operations. Inspect each response before proceeding. Output files must be new. epiCradle writes a temporary file beside the destination and publishes it after the download succeeds.

**Hosted file search.** Uploaded files and stores remain on the provider until deleted or expired. Indexing is asynchronous. Wait for completion and check failed file counts before querying.

```sh
epicradle openai upload assistants manual.pdf
epicradle openai store manuals file-ABC
epicradle openai status vector-stores vs_ABC
printf '%s\n' '{"query":"What is the warranty?"}' > query.json
epicradle openai search vs_ABC query.json
epicradle --model openai/gpt-5 --setting file_search=vs_ABC exec "Find the warranty terms"
```

In a chat, use `/set file_search vs_ABC` or supply comma-separated store IDs. Use `off` to disable inherited search. The hosted tool shares the five-call limit with web search and code execution. Only explicitly selected Responses routes accept store IDs. To remove hosted resources, run `epicradle openai delete vector-stores vs_ABC` and separately `epicradle openai delete files file-ABC`.

**Media.** Supply the model and prompt in an [image request](https://developers.openai.com/api/docs/guides/image-generation) or the model, voice and input in a [speech request](https://developers.openai.com/api/docs/guides/text-to-speech). Match the file extension to the requested output format. Disclose generated speech to listeners. Transcription sends the named file to the configured endpoint.

```sh
epicradle openai image image.json illustration.png
epicradle openai speech speech.json narration.mp3
epicradle openai transcribe recording.wav --model gpt-transcribe --field language=en
```

**Background and batch processing.** Background submission requires provider storage. It sets `background=true` and `store=true` and rejects a request that disables storage. Keep the returned response ID. Batch submission takes the file ID of an uploaded [batch JSONL file](https://developers.openai.com/api/docs/guides/batch). Use the status result's output and error file IDs to download each file.

```sh
epicradle openai background response.json
epicradle openai status responses resp_ABC
epicradle openai upload batch requests.jsonl
epicradle openai batch file-ABC --endpoint /v1/responses
epicradle openai status batches batch_ABC
epicradle openai download file-OUTPUT results.jsonl
```

Use `epicradle openai cancel responses resp_ABC` or `epicradle openai cancel batches batch_ABC` for active jobs. Cancellation can still incur charges. Delete a stored response with `epicradle openai delete responses resp_ABC`.

**Duplex events.** Send one [WebSocket event](https://developers.openai.com/api/docs/guides/realtime-websocket) per line on stdin. Read JSON events from stdout. Audio travels as base64. The command never opens the microphone, plays audio or executes returned function calls. Keep stdin open for ongoing sessions. After EOF, epiCradle waits for explicitly requested responses to finish. For Live, send `session.start` first. epiCradle waits for `session.started` before forwarding more events, sends `session.close` on EOF and waits for final usage.

```sh
epicradle openai realtime --model gpt-realtime-2.1 < events.jsonl
epicradle openai realtime --protocol live < live.jsonl
epicradle openai realtime --protocol responses < responses.jsonl
```

**Other operations.** `request` accepts a path relative to the configured API base, repeatable `--query key=value`, and either `--body request.json` or multipart `--field key=value` and `--file key=path`. Native responses, including server-sent events, pass through unchanged. Select `--output` for binary data. The API's storage defaults apply to native requests. Include `"store":false` in a Responses request for stateless use.

```sh
epicradle openai request GET models
epicradle openai request POST responses --body response.json
epicradle openai request POST images/edits --field model=gpt-image-1 --field 'prompt=Add a blue border' --file image=source.png --output edited.json
```

---

## Global CLI Flags & Environment Variables

| Flag | Env Var | Scope | Purpose |
| :--- | :--- | :--- | :--- |
| `--sandbox <native\|srt\|external>` | — | Global | Select a [sandbox provider](PROVIDERS.md) for this process |
| `--sandbox-executable <PATH>` | — | Global | Absolute path to a trusted SRT or external provider executable |
| `--sandbox-domain <HOST>` | — | Global | Repeatable SRT network ceiling for commands with network permission |
| `--workspace <PATH>` | — | Global | Target workspace directory (defaults to CWD) |
| `--data-dir <PATH>` | `EPICRADLE_HOME` | Global | Where epiCradle keeps settings, saved sessions (`events.db`), files (`blobs/`), `experience.json` and `epicradle.sock` (default `~/.epicradle`) |
| `--openai` | `OPENAI_API_KEY` | Global | Select OpenAI Responses for agent use. Conflicts with `--provider` |
| `--provider <KIND>` | — | Global | Repeat to load multiple providers. The first is the default. Use `auto` alone or choose from `bedrock`, `vertex`, `anthropic`, `openai`, `openai-chat`, `gemini`, `ollama`, `lmstudio`, `llamacpp`, `groq`, `deepseek`, `together`, `fireworks`, `xai` |
| `--model <NAME>` | — | Global | Model identifier override |
| `--raw` / `--no-raw` | — | Global | Start in Raw inline scrollback mode instead of Workspace mode (`--no-raw` overrides `raw` in config) |
| `--theme <PRESET>` | — | Global | Choose one of 28 [color themes](#color-themes). Names ignore case, spaces, hyphens and underscores. |
| `--budget-usd <F64>` | — | Global | Per-session USD budget circuit breaker |
| `--effort <LEVEL>` | — | Global | How hard the model thinks: `none`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`. Higher costs more and takes longer |
| `--setting <KEY=VALUE>` | — | Global | Another [model setting](#model-settings) for this run. Repeat for more than one |
| `--auto-approve` / `--no-auto-approve` | — | Global | Automatically approve matching mutating tools in clean/trusted contexts (`--no-auto-approve` overrides `auto_approve` in config) |
| `--plan` | — | Global | Enforce Cedar read-only Plan mode (overrides `--auto-approve`). Reading and searching work, and so do workers, which are read-only too |
| `--dev` | `EPICRADLE_DEV=1` | Global | [Developer mode](#developer-mode): give the model read-only `dev_sql`, `dev_schema`, `dev_events` and `dev_blob` tools for epiCradle's own database (conversation history and raw logs). Off by default; the tools do not exist without it |
| `--policy-bundle <PATH>` | `EPICRADLE_POLICY_BUNDLE` | Global | Signed enterprise Cedar policy bundle JSON enforced at runtime |
| `--policy-secret <STR>` / `--policy-secret-file <PATH>` | `EPICRADLE_POLICY_SECRET` | Global | Keyed secret verifying `--policy-bundle`. Prefer the file or the environment: a value on the command line is visible to other processes (a warning is printed) |
| `--auth-token <STR>` / `--auth-token-file <PATH>` | `EPICRADLE_MESH_TOKEN` | Global | Bearer token for an authenticated TCP/Tailscale daemon. Other secret flags (`channel add --secret`, `mesh node add --token`, `schedule add --webhook-secret`, `policy sign\|verify --secret`) also take a `*-file` form and an environment variable |
| `--attach <SOCKET>` | `EPICRADLE_SOCKET` | Global (Unix) | Attach to a running `epicradle daemon` Unix socket |
| `--session <ID>` | — | Root TUI | Open a saved session by its ID |
| `-c` / `--continue` / `--resume` | — | Root TUI | Open the latest session in this workspace |

Exit codes: `0` success, `1` general error, `2` usage error, `3` denied by policy (tool calls were denied, including mutating tools auto-denied by headless `exec`), `4` budget exceeded, `5` cancelled (signal or operator).

### Developer mode

`epicradle --dev` (or `EPICRADLE_DEV=1`) is for people working on epiCradle itself. It gives the model four read-only tools over epiCradle's own data, so you (and the model) can inspect conversation history and raw logs. Without the flag the tools are not registered and nothing changes.

| Tool | What it does |
| :--- | :--- |
| `dev_sql` | Runs **one** `SELECT`, `WITH`, `EXPLAIN SELECT` or read-only `PRAGMA` (such as `table_info`) against `<data-dir>/events.db`. Inserts, updates, deletes, DDL, `ATTACH`, `PRAGMA` assignments such as `writable_schema=1`, and several statements are rejected. At most 1000 rows (default 100), text cells cut at 2000 characters, about 200 KB per result; the result says `truncated` when anything was cut |
| `dev_schema` | Lists the tables, views, columns and indexes, so queries can be written (`sessions`, `events`, `events_fts`, `provider_attempts`, ...) |
| `dev_events` | The events of one session (`session_id`, optional `from_seq`, `to_seq`, `kind`, `limit`, `order`, `payload_chars`), with parsed payloads |
| `dev_blob` | One blob from `<data-dir>/blobs` by its 64-character hash, as text, or a note that it is binary (default 64 KiB, at most 256 KiB) |

Every call opens its own `SQLITE_OPEN_READ_ONLY` connection with `PRAGMA query_only=ON`; the writer connection is never used and nothing is written. Text goes through the same secret redactor as tool output, and values of columns named like credentials (`*secret*`, `*token*`, `*password*`, ...) are masked. Secrets kept in the OS keyring are only markers in the database. Results are marked untrusted, because history contains web pages, file contents and earlier prompts. The tools are listed in `epicradle --dev` sessions only and are not part of the generated [capability matrix](CAPABILITIES.md). With `epicradle web`, each project's tools read that project's database under `<data-dir>/projects/`.

---

## CLI Commands

`epicradle --help` lists the commands in these groups. Run `epicradle help <command>` for the details of one.

**Get started**

| Command | What you get |
| :--- | :--- |
| `epicradle init [--force]` | A `.epicradle/` folder with starter instruction files. Your `AGENTS.md` and `CLAUDE.md` keep working, and a `.epicradle/memory.md` adds to them |
| `epicradle plugins [--check] [--json]` | Inspect workspace plugin manifests, permissions and trust without launching code |
| `epicradle doctor [--json] [--require-sandbox] [--verify-blobs] [--check-credentials]` | Check the terminal, sandbox, Git, policy, code intelligence, MCP, providers and storage. Add `--verify-blobs` to check a stopped backup for missing or damaged data. |
| `epicradle models [<provider>...] [--json]` | The models you can use now. Local runtimes show `running` or `not running`; cloud providers show `key [REDACTED]` (the key itself is never printed) or `no key` and the variable to set |
| `epicradle config show [--json]`, `epicradle config set <key> <value> [--workspace-scope]` | Show or change settings, globally or in this workspace's `.epicradle/config.json` |

**Start and run**

| Command | What you get |
| :--- | :--- |
| `epicradle` | The interactive screen (needs a terminal; use `exec` for scripts and pipes) |
| `epicradle resume [ID]` | The latest session in this workspace, or a particular one |
| `epicradle exec ["<prompt>"] [--session <ID> \| -c] [--auto-approve] [--json] [--output-schema <file>]` | One prompt (or piped input, up to 1 MiB) answered without the interactive screen, with a saved session and optional JSON lines |
| `epicradle sessions <subcommand>` | `list [--limit N] [--json]` (newest first, with when each was last active, its model and title), `search <words>`, `show <id>`, `fork <id> --at <event>`, `compact <id>`, `export <id> [--format markdown\|otlp] [--out <file>]`, `attempts`, `confirm-attempt` |
| `epicradle skill list\|show\|run` | Find, read and run Agent Skills (see above) |
| `epicradle web [--bind <addr>]` | The [web screen](WEB_UI.md) for this workspace or an attached daemon |

**Work with a team**

| Command | What you get |
| :--- | :--- |
| `epicradle delegate <worker> "<task>" [--session <ID>] [--json]` | One task done by a worker on its own, with a short summary back |
| `epicradle swarm plan "<goal>" [--template] [--mermaid] [--json]` | The steps for a goal (2 to 12), planned by the model and checked, without running them. It says so plainly if no model is set up or the plan cannot be made valid. `--template` prints a fixed offline example instead |
| `epicradle swarm run "<goal>" [--template] [--max-concurrency N] [--isolated] [--json]` | The goal planned as above, then the steps run in parallel by several workers (default 4; `--isolated` gives each its own git worktree) |
| `epicradle mission plan\|run\|resume\|list\|show` | A larger goal as saved steps that can resume after a crash |
| `epicradle crewmate create\|list\|show\|status\|send` | Long-lived helpers with their own name, role, budget and ongoing session |
| `epicradle inbox list\|create\|resolve` | Requests that need a person (approvals, decisions, plans) |
| `epicradle schedule add\|list\|pause\|resume\|tick\|webhook\|runs` | Work on a timer or webhook that calls the model only when something changed |

**Administration and integration**

| Command | What you get |
| :--- | :--- |
| `epicradle grants list\|add\|remove` | Review or change saved permissions for outside folders and commands |
| `epicradle sandbox list\|suggest\|presets\|allow\|remove` | Inspect and configure [cache access and file reads](#cache-access-and-file-reads-epicradle-sandbox) |
| `epicradle openai <subcommand>` | Save an API key with `login` or use [direct OpenAI commands](#direct-openai-commands) |
| `epicradle voice models` | List speech model options in a [voice-enabled build](../vendor/README.md#local-voice-build) |
| `epicradle sandbox providers\|capabilities\|doctor` | List provider types, inspect capabilities or probe the selected launcher |
| `epicradle sandbox openshell [-- COMMAND ...]` | Preview the [experimental worker check](SANDBOX.md#experimental-openshell-worker-check). Use `--check` for offline policy validation or `--run` for a disposable fixture or an explicit image command. |
| `epicradle policy sign\|verify\|keygen` | Signed bundles of company-wide security rules (`--policy-bundle` enforces one) |
| `epicradle pack list\|inspect\|install` | Ready-made packs: a crewmate with skills and schedules |
| `epicradle mesh local\|node\|principal\|sync\|dispatch` | Several machines sharing files and work |
| `epicradle channel add\|list\|bind\|bindings\|preview\|callback\|briefing` | Slack, Discord, Telegram, GitHub or Linear connected to your inbox |
| `epicradle deploy propose\|list\|reap` | Deployments of saved outputs, within security rules and a cost limit |
| `epicradle artifact publish\|list\|show` | Saved outputs (reports, diffs, apps) with proof of where they came from |
| `epicradle memory record\|list\|promote` | Facts epiCradle should remember, with how far each can be trusted |
| `epicradle telemetry export <ID> [--out <file>] [--endpoint <url>]` | OpenTelemetry trace data for a session |
| `epicradle eval [--json]` | epiCradle's built-in [self-checks](CAPABILITIES.md) |
| `epicradle reflect [--session <ID>] [--json]` | Notes on what worked in saved sessions, kept in `<data_dir>/experience.json` |
| `epicradle evolve [--objective "..."] [--mode static\|probe] [--diff] [--apply] [--json]` | Drafts instruction changes from your saved lessons, as on-demand skills, never into the always-on files. Without `--mode probe` they are "proposed, not measured" and never applied. With `--mode probe`, `--apply` writes only changes that made the workspace checks better |
| `epicradle export harness [--format claude-md\|agents-md\|json] [--out <file>]` | The loaded instructions as `CLAUDE.md` (default), `AGENTS.md` or JSON. With `--out` on an existing Markdown file, only the block between the `BEGIN EPICRADLE EXPORT` and `END EPICRADLE EXPORT` lines is replaced, or added at the end the first time; your own text stays |
| `epicradle inspect context [--json]` | What the model is given: instructions, checks, size and where each file came from (non-zero exit if invalid) |
| `epicradle inspect map [--max-tokens N] [--focus <path>] [--json]` | A map of the repository and its symbols (default 1,200 tokens) |
| `epicradle acp` | Serve epiCradle to a code editor over the Agent Client Protocol |
| `epicradle daemon [--socket <path>] [--tcp <addr>] [--web <addr>]` | Keep epiCradle running so several clients can share it (socket mode `0o600`, default `<data_dir>/epicradle.sock`) |
| `epicradle --attach <socket> <command>` | Use a running daemon for the chat, `exec`, `acp`, `swarm run`, `delegate`, `reflect`, `evolve`, `telemetry` or `sessions` |

---

## Run a local ACP agent

Use an absolute path to a trusted offline ACP v1 executable. Supply any agent arguments after `--`.

```sh
epicradle acp run --executable /opt/bin/reviewer --prompt "Explain the project structure" --timeout 120 --json
```

epiCradle starts one turn in the selected read-only sandbox. The agent may be able to read host files beyond the workspace. Network access is blocked, including connections to local HTTP model servers. epiCradle denies permission requests, provides no client-side tools and does not retry the turn. The default timeout is 120 seconds. This command requires working sandbox isolation and rejects daemon attachment and signed policy bundles.

## Connect an ACP client

Start `epicradle acp` in the project directory. The process reads and writes newline-delimited JSON-RPC over stdio. Use the same absolute directory for `session/new` and pass an empty `mcpServers` array. Configure tools in epiCradle before launch. If you attach to a daemon, make sure it serves the same project.

For [ACP v1](https://agentclientprotocol.com/protocol/prompt-turn) text turns, pass an array of text blocks as the prompt. For example, after initialization and session creation, substitute the returned session ID in this request.

```json
{"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"sessionId":"SESSION_ID","prompt":[{"type":"text","text":"Explain the staged diff."}]}}
```

Read streamed replies from `session/update` in `params.update`. Handle [permission requests](https://agentclientprotocol.com/protocol/tool-calls) by replying to the request ID with the selected option. epiCradle offers one-time approval or denial. Send `session/cancel` with the session ID to stop a turn. The prompt response includes `stopReason`. This interface supports text only. It does not implement ACP v2.

Existing epiCradle clients can keep sending a string prompt. They receive `params.event`, respond to approvals with `session/approve` and read `finishReason`.

## Built-in Tools & Offline Eval Gates

See the [generated capability matrix](CAPABILITIES.md) for tool availability, supported command hooks, and offline checks. Regenerate it with `cargo run --locked -p epicradle-runtime --example capabilities > docs/CAPABILITIES.md`.

- **ACP JSON-RPC 2.0 Server (`epicradle acp`):** Supports `initialize`, `session/new`, `session/list`, `session/prompt`, `session/fork`, `session/approve`, `session/cancel`, `session/search`, `session/reflect`, `session/compact`, `session/delegate`, `repo/map`, `swarm/plan`, `harness/evolve`, `harness/eval`, plus `session/update` notifications.

---

### Waiting and checking progress

The `wait` tool accepts Standby durations such as `500ms`, `2s` and `1m15s` up to 120 seconds. For managed jobs, `bg_process` supports `list` and `read` without approval under the default policy. Its `read` action accepts `wait_ms` up to 120000 and returns as soon as the process exits or prints new output, so one call waits out a build.

epiCradle handles simple `sleep`, `standby sleep`, `pwd`, `date`, `date -u`, `true`, `false` and literal `echo` calls internally. These operations also accept a bounded `timeout` or `standby timeout` prefix. For builds and tests, set `timeout_secs` on the shell tool: the default is 120 seconds and the most is 3600. A command that runs out of time is stopped, and the model still gets the output it wrote; jobs that take longer belong in `bg_process`. External commands, pipelines, redirects and substitutions keep their usual approval checks.

### Reading files and finding project tasks

`read_file` takes `start_line` and `end_line`, `tail_lines`, or `ranges`: up to 20 `{start_line, end_line}` spans of one file in one call. Overlapping or touching spans are merged and shown in file order with a `…` between gaps. To read several files, call it once per file in the same turn. `list_dir`, `glob_files` and `grep_search` replace `ls`, `find` and `grep`, and need no shell approval.

For Rust line counts per crate, call `glob_files` with `{"path":"crates","pattern":"*.rs","summary_depth":1}`. The depth groups files by directory below the search path. Use zero for totals only. The test column counts lines in files matching `**/tests/**` by default. Override `test_pattern` for other layouts. Inline tests stay in the source file count. Measuring coverage requires running coverage tooling.

`workspace_info` lists the project's manifests (Cargo, npm, Python, Go, Swift, Ruby, JVM, PHP and others) and any task-runner file at the root (`justfile`, `Taskfile.yml`) with the command that lists its tasks and whether that program is installed.

### Project tasks (`task_list`, `task_run`)

A project names its build, test and release steps in a task file: a `justfile`, `Taskfile.yml`, `Makefile`, or the `scripts` of a `package.json` (npm, pnpm, yarn or bun). `task_list` shows them in one shape (name, parameters, one-line summary, the safety class the file declares) and `task_list task=<name>` shows one task's definition and the exact command. `task_run` runs one and returns a short result: the status, the end of the output, and the path of the full log (`.epicradle/state/tasks/<runner>-<task>.log`). The model uses these instead of guessing `cargo` or `npm` flags, and you approve a named task instead of an opaque shell string.

- **No runner is required.** Each runner is a small adapter in `crates/epicradle-tasks` (add one with one `Runner` implementation). A task is started as a program and its arguments, never as a shell string, so a value cannot become shell syntax.
- **A task its file declares `read_only`** runs without asking, in a read-only workspace with no network. The sandbox makes the claim true: a task that lies is stopped by the read-only workspace and told why.
- **Other tasks ask before the first run of each command.** The prompt shows the command, the sandbox it gets and the task's source. Choosing "this chat" or "always" remembers the task file, reported definition, working directory, program, arguments, runner environment and state directories. Changing these asks again. epiCradle checks them again before launch. Grants from the earlier format need fresh approval. A script called by a task may change independently of its definition. "Always" is kept with your other allowed commands (`epicradle grants list`). A task its file marks `destructive`, and any run with `network: true`, asks every time and is never remembered.
- **Output is bounded.** Success is a status line and the last 20 lines; failure is the last 80 lines and where the rest is. Secrets are redacted in both the result and the log.
- Runners that list their tasks by running a program (`just`, `task`) do so in the OS sandbox: read-only workspace, no network, no input.

### Cache access and file reads (`epicradle sandbox`)

When you trust a workspace, epiCradle scans for project files and selects matching cache presets. For example, `Cargo.toml` selects Rust and a nested `package.json` adds Node. Shared cache writes can affect other projects. Preview with `epicradle sandbox suggest` and check effective access with `epicradle sandbox list`. Use `epicradle sandbox remove rust --project` to exclude Rust or set `"sandbox": {"auto_presets": false}` in your global config to disable automatic selection.

For more control, disable automatic selection and give a build the smallest existing directory it needs. For example, allow Cargo to update its registry cache for just this project, then inspect the result.

```sh
epicradle sandbox allow --project ~/.cargo/registry
epicradle sandbox list
epicradle sandbox remove --project ~/.cargo/registry
```

Omit `--project` to apply a setting to every workspace using the same data directory. You can pass several directories in one command. File tools have an independent read setting.

```sh
epicradle sandbox allow ~/.cargo/registry ~/.cargo/git
epicradle sandbox allow --read-only --project ~/work/shared-api
epicradle sandbox remove --read-only --project ~/work/shared-api
epicradle sandbox presets --json
epicradle sandbox list --json
```

epiCradle has 21 built-in cache presets. Run a preview to see the matching manifests, candidate directories and policy decisions for a project. You can select specific names or save all detected names after review.

```sh
epicradle sandbox suggest
epicradle sandbox presets rust
epicradle sandbox allow rust --project

# For a monorepo, rescan and select all matching presets
epicradle sandbox allow --detected --project
epicradle sandbox list
```

epiCradle saves the detected names with the trust decision. New manifests and upgrades leave existing approvals unchanged. Use `--detected --project` to save a fresh selection explicitly.

The [cache and config reference](SANDBOX.md) covers `rust`, `node`, `python`, `go`, `jvm`, `swift`, `dotnet`, `cpp`, `ruby`, `php`, `dart`, `android`, `elixir`, `haskell`, `zig`, `deno`, `r`, `julia`, `scala`, `clojure` and `lua`. It also explains environment overrides, [custom presets](SANDBOX.md#define-a-team-preset) and Cedar rules. The Rust preset selects existing `registry` and `git` directories under `CARGO_HOME` or `~/.cargo`. Cargo's top-level lock files, programs, settings and credentials stay outside that grant.

For any other ecosystem, put directories in `<data_dir>/config.json` or the project's `.epicradle/config.json`. For example, a project can select the Python caches, one additional build cache and a shared read directory.

```json
{
  "sandbox": {
    "presets": ["python"],
    "write_roots": ["~/.cache/my-builder"],
    "read_roots": ["$HOME/work/shared-api"]
  }
}
```

- Only trusted project settings apply. Review project files before approving them. A `sandbox allow` or `sandbox remove` edit preserves existing trust for that exact change. Hand edits require renewed trust. Running chats pick up changes on the next call. Restart running background jobs to change their access.
- Configured writes apply to foreground and background shell commands, the console and writable project tasks. Read-only tasks retain their own runner state rules. Cache access does not approve a command, enable downloads or grant file-tool reads. For a recurring build in this workspace, review the command separately with `epicradle grants add command cargo check`. This covers that prefix with additional arguments.
- Configured reads let file tools use the directory without a folder prompt. Sensitive targets still go through Cedar. A chat that has read untrusted content suspends configured file reads. `read_roots` does not limit the native shell's existing read access.
- Explicit folders must exist. Config files support absolute paths, `~`, `$VAR` and `${VAR}` prefixes. The CLI also accepts workspace-relative paths and saves a resolved path. Missing or blocked entries appear in `sandbox list`. Removing one setting leaves overlapping grants and presets in effect.
- Use `request_folder_access` or `/allow` in a chat for one-off needs. An existing matching setting normally satisfies the request without a new grant. An interactive write grant also includes file-tool reads.

### Working across sibling repositories

Keep the current chat open and name a second Git checkout **next to** the primary one. For example, from `/work/epicradle`, run `/allow /work/turboedit --write` to grant this chat access. A write grant includes shell writes, so omit `--write` for inspection. The model can also request the exact checkout with `request_folder_access`. A grant for `/work`, a sandbox preset or a configured command write root does not substitute for your explicit grant to `/work/turboedit`.

The model passes the physical absolute checkout as `repository` and a clean path relative to that checkout. For example, `code_graph` can use `{"repository":"/work/turboedit","action":"outline","path":"crates/turboedit-workspace/src/lib.rs"}`. Omit `repository` to work in the primary checkout. For ordinary file reads, use the absolute path as before.

- `code_graph` and `git_inspect` require a read grant. Git also requires that you separately trust the sibling. epiCradle refuses Git configurations such as external filters, includes and alternate object stores; open those projects separately.
- `write_file`, `edit_file` and `apply_patch` require an exact write grant **and** approval of that single operation, even in Auto mode. Without an approval channel the operation is denied. One patch cannot span checkouts. `file_manage` does not accept the selector.
- The root must be a standalone checkout with a physical `.git` directory. Linked worktrees, paths through symlinks, paths inside nested checkouts and siblings with their own `.epicradle/policy.cedar` are not supported. The primary chat retains its own policy and hooks. Use an independent session if the second project needs its own harness.
- Each checkout has its own transaction journal. In **Diffs**, undo individual files by their recorded paths. Undo requires a current write grant, the original checkout identity and an unchanged post-edit file. Renew an expired turn grant first. A primary checkpoint cannot restore another repository: undo pending sibling edits in the affected range before a code rewind, or fork the conversation without changing files.

### Your own policy rules

Add Cedar rules in `<data_dir>/policy.cedar` for every project, or in a trusted project's `.epicradle/policy.cedar`. A locked enterprise bundle excludes both local Cedar files. A rule file that fails to parse is ignored as a unit by the runtime. Check `epicradle doctor --json` for warnings. Restart epiCradle after editing global rules.

Cedar checks each proposed folder with `Action::"sandbox_write"` for command writes or `Action::"sandbox_read"` for file-tool reads. The resource is the canonical directory. The origin is `global`, `project` or `grant` (interactive and persistent folder grants). The preset field is empty for explicit paths. Rules filter the proposed roots. A permit alone cannot add one. A forbid on a specific directory evaluates the proposed root, so review broader parent grants too.

For example, a team can require project caches to be selected by the operator globally, or disable shared writes after untrusted input.

```cedar
@id("no-project-cache-writes")
forbid (principal, action == Action::"sandbox_write", resource)
when { context.sandbox_origin == "project" };

@id("no-shared-writes-after-taint")
forbid (principal, action == Action::"sandbox_write", resource)
when { context.tainted };
```

Use `epicradle sandbox list --json` to inspect roots, origins, ignored project settings and policy denials for a new chat. Use `epicradle --plan sandbox list` to preview Plan mode. Commands still follow their ordinary Cedar rules and approval workflow.

### Model routing and delegation

On startup with the default loopback LM Studio server, epiCradle prefers a single loaded chat model unless you supply `--model`. Named server assignments stay pinned. Discovery ignores models marked as lacking tool support. If discovery fails or multiple eligible models are loaded, the configured model remains in effect. Other providers use their configured ConnectLLM routes. The worker defaults to the orchestrator, Lite defaults to the worker, and Reviewer defaults to the orchestrator. Explicit role settings take precedence.

#### Multiple LM Studio servers

Keep `lmstudio/<model>` for the default server (`lmstudio_url`, `LMSTUDIO_URL` or `http://127.0.0.1:1234`). Give each additional server a unique name of 1–64 lowercase ASCII letters, digits, underscores or hyphens. The model ID can contain slashes. For example, to run the same model locally and on another machine, use

```sh
epicradle config set lmstudio_servers.office http://192.168.1.20:1234
epicradle config set orchestrator lmstudio/team/model
epicradle config set coder lmstudio@office/team/model
epicradle config set lite lmstudio/team/small
epicradle config set reviewer lmstudio@office/team/review
```

- In the **TUI**, use `/studio office http://192.168.1.20:1234`, then `/model` to choose a role and a discovered model or type the full spec. Use `/studio` to list servers and `/studio office unset` to remove one.
- In **Web Settings**, choose **Add server**, enter its name and URL, and save. Reopen Settings and turn off **Use same model for all classes** to set global defaults. The session and bot editors also accept role overrides.
- Server URLs are global. Workspaces can select a registered server by name. Removing a server leaves its saved model assignments in place. Select another server before using those roles again.

ConnectLLM handles discovery and inference. These self-hosted endpoints use no API credentials and incur no provider charge in epiCradle. Use HTTPS for hostnames outside loopback. Plain HTTP also works for explicitly configured private IPv4 and unique-local IPv6 addresses on a trusted LAN. HTTP exposes prompts, tool output and replies to anyone who can observe that traffic.

#### MCP servers

epiCradle uses TurboMCP core and protocol with its existing stdio and Streamable HTTP transports. Configure `mcpServers` in `.epicradle/mcp.json` or `.mcp.json`. Repository trust gates connection and discovery. Tool results and resource contents carry external, untrusted provenance.

The client offers the stateful `2025-11-25` revision and accepts earlier stateful revisions through `2024-11-05`. It uses the negotiated version for HTTP requests and renegotiates after session expiry. Tool and resource listings each support up to 64 pages and 4 MiB combined per listing. The client rejects repeated cursors and oversized schemas. Stateless-only `2026-07-28` servers require a different handshake and are unsupported.

A session's model is checked against what its provider lists before each turn, for local runtimes (LM Studio, Ollama, llama.cpp, vLLM), whose list is the whole truth about what they can run. A model that is no longer in the library is not sent to the server. In a chat, epiCradle asks which of the available models to use and keeps the answer for that chat. A worker whose model is not offered uses the model of the chat that started it, and says so. A run with nobody to ask (`exec`, a scheduled run) refuses the turn and lists the available models. A server that does not answer is left to report its own error, and cloud providers are not checked, because their lists are not complete.

### Context and response limits

Each agent uses the limits for its own model. epiCradle checks live discovery first, then the ConnectLLM catalog. When only the context window is known, a reply can use the remaining space. An unknown window defaults to 128,000 tokens. If neither limit is known, replies default to 4,096 tokens.

ConnectLLM estimates the request including messages, images, tool definitions and any response schema. epiCradle reserves 1/32 of the window for estimation error and framing, bounded to 64–4,096 tokens. The reply must fit the remaining space, the provider output limit and any explicit budget. The session meter distinguishes estimated context from recorded usage. A turn may take up to 100 steps that use tools (set `max_steps` in the global config to change it). The meter line shows the step, the model is told when few steps remain, and when the limit is reached one last reply without tools says what is done, what remains and how to continue. A worker that stops this way returns that reply to its parent with a note. The step limit is separate from token limits.

epiCradle uses the ConnectLLM and CompressLLM libraries. When estimated input reaches 90% of the window, epiCradle folds older history into a checkpoint, before a turn and between the steps of a long tool loop. The newest turns stay word for word, up to a fifth of the window (4,000 to 64,000 tokens). The checkpoint quotes every earlier request in full and keeps exact paths, commands and errors. The folded events stay in the archive. A tool result longer than about a fortieth of the model's window (4,000 to 20,000 tokens) is stored whole and shown as its first and last lines, cut at line ends (mostly the end for command output, mostly the start for files), with a note that names the lines left out. The `read_output` tool returns any line range, or the lines that match a pattern, from the stored result, for results of this session and its workers, with the trust level of the original. Use `/compact` to fold earlier. It keeps the same word-for-word tail, and when everything already fits that tail it still folds all but the newest turn. A long tool loop is one turn, so a finished turn that alone takes more than one and a half times the tail is folded in part too: its newest steps stay and its older steps fold, with the request it answered kept word for word. `/compact` says what it did to the context (for example "Context 504k → 71k tokens (7% of 1.0M)"), and the terminal status bar and the web header show the size of the chat's next request now, which compaction lowers. The "total ↓ ↑" figures in the status bar are what the chat has used in all, so they only grow. A single request larger than the window can still exhaust it.

### Working with a team

The orchestrator can give routine first passes to Lite, scoped implementation to Coder and independent checks to Reviewer. It assigns distinct questions and one writer per file. You can keep chatting while background work runs. For example, ask “Have someone map the callers while we discuss the API,” then “Redirect that worker to the CLI,” “Stop the scan,” or “Restart it with the new requirements.”

- New Lite and Reviewer workers get smaller tool lists. Both can search, inspect code, use MCP and report through `team`; neither is offered built-in file editing or worker management. Reviewer also gets shell, background process, script and project task execution for verification. Choose Coder for edits or Orchestrator for delegation. These lists reduce context, not permissions: policy and approvals still apply. Each session keeps its original tool list when resumed.
- `session_spawn` is the one way a model starts a worker. Built-in roles need no workspace files. Example: `{"agent_class":"lite","task":"Map callers of parse_config in src/","wait":true}`. Without `wait` the worker runs in the background and the call returns its session id. With `wait: true` the call waits (up to `wait_secs`, default 120) and returns the reply. If the wait runs out the worker keeps running, and the result says how to read it with `session_read`. A custom `agent` selects a workspace persona from `sub_agents/<name>/AGENT.md`. A worker that needs approval asks through the same prompt as the parent, labelled with the worker's title, whether or not the call waits. Only in a run with no prompt (such as `exec` without `--auto-approve`) does the step fail, and the worker reports the blocker.

- `code_graph` answers questions about the code from the source, with no language server: `find` (where a function, method or type is defined), `callers`, `callees`, `impact` (what changing it could reach, and which tests reach it) and `outline` (the entities of a file or folder). It covers Rust, Go, Java, Python, TypeScript, JavaScript and Markdown, follows file edits, honours `.gitignore` and a `.semignore` file (same syntax) for paths to leave out, and lists same-named entities instead of guessing. A call whose target shares its name with other functions is checked against the source text: when the call site names its target (`Type::name(`, `self.name(` inside that type, a bare call to a function of the same file or one imported by a `use` line) the link stands, otherwise it is marked `[unconfirmed]` and listed after the confirmed ones, and `impact` says how many dependents are reached only through such links. `impact` also lists only the tests that reach the change without going through an entry point used by 25 or more entities; the rest are counted, with the entry points named. The first call in a workspace parses it all (about a quarter of a second for this repository); later calls re-parse only the files that changed. It is static analysis: calls through function pointers, macros or reflection can be missing, so it says to grep before a signature changes. Use `lsp_query` for types and exact definitions.
- `team` is how the sessions of one chat (the chat and every worker it started, and theirs) see each other. `status` lists them with what each is running and the files each wrote; `files` shows who wrote which file; `send` posts a message to one session (`to` is a session id, `parent`, `lead`, `all` or part of a title) with a `kind` of note, question, answer, handoff or warning. A message is read before the receiver's next step as a `Team update`, so no one waits on a reply. A message from the session that started you is an instruction, a peer's is information, and a sender's taint follows the message. When two sessions write the same file, the second one's tool result says so, and the first one is told at its next step. For code files it also says which functions each changed: different functions are "probably compatible", the same function "collides", and `team files` marks it `COLLIDE on ...`. A worker also gets its peers listed when its turn starts. Limits: 20 messages a minute per sender, 40 unread per receiver, 2,000 characters a message. The board is in memory; each message is also a `peer_message_sent` event. Only sessions created after this was added have the tool.
- Workers run in the approval mode of the chat that started them, so a worker started in Plan mode is read-only too. Interactive workers route `ask_user` questions to the parent chat as well, naming the worker.
- A worker also holds the standing approvals the user gave the chat that started it ("allow every `shell` call", "always allow `cargo test`"), so it does not ask again for what the chat already allows. What the user allows at a worker's prompt stays with that worker, and a worker that has read untrusted web content asks every time, as the chat does. Revoking an approval from the chat's list takes it from its workers too.
- Synchronous worker turns have a 120-second deadline, including time awaiting approvals. Set `EPICRADLE_WORKER_WAIT_SECS` before launch to change it (1–86,400 seconds). A timeout cancels the worker and returns its session ID. Waiting for a free worker slot is bounded separately at 30 seconds. Background workers can continue beyond the synchronous deadline.
- `session_status` returns the caller’s workers and their finish reasons. Worker tools reject attempts to read, redirect, change the model of or stop the caller, its ancestors or unrelated chats.
- Workers choose their report format and length. The orchestrator receives the final answer with a warning if tools failed. `session_read` returns the latest result or current status. Set `wait_ms` to wait up to 30 seconds. Request `view: "trace"` to inspect the task, tool calls, approvals, errors and replies. Page backward with `before_seq`. Normal redaction and context limits apply.
- `session_send` with `steer: true` interrupts a running turn and starts a new one with updated instructions. `session_stop` cancels work. Use `session_send` to resume a stopped or archived worker in the same session. Stopping preserves existing file changes.

## Interactive TUI controls

In Workspace, click **epiCradle ▾** (☰ on small screens) for the workspace menu. Choose any inspector tab, then **Chat** to return to the composer. Scroll the menu if the window is short. **Commands** opens the searchable command list.

- Click in a prompt to place the caret. **Save draft** keeps the text for later. While a turn is running, **Queue** adds a message and **Stop** cancels the turn.
- Drag the scrollbars to review a conversation, patch, policy audit, or approval. Dragging in a command or session list highlights a row. Click the row to run the action or resume the session.
- Click a question choice to select it, or click several checkboxes. **Send** confirms the answer and **Skip** declines. For a spoken reply, click **Dictate**, then **End mic** and review the text. When giving a denial reason, **Back** returns to the choices and **Deny** sends the reason.
- In a narrow inbox, use **‹** and **›** to review the available actions. Click the action itself to resolve the request.

### Color themes

Start with `epicradle --theme kanagawa` or open `/theme` to compare swatches and preview the workspace. Wider terminals also show a code sample and status colors.

- **Dark** includes `dark`, `contrast`, `solarized-dark`, `nord`, `dracula`, `gruvbox-dark`, `tokyo-night`, `catppuccin-mocha`, `catppuccin-frappe`, `catppuccin-macchiato`, `ocean-dark`, `monokai`, `one-dark`, `rose-pine`, `kanagawa`, `everforest`, `github-dark`, `ayu-mirage`, `midnight-oled` and `amber-crt`.
- **Light** includes `light`, `solarized-light`, `catppuccin-latte`, `github-light`, `gruvbox-light`, `rose-pine-dawn` and `ayu-light`.
- **Terminal** uses your emulator’s ANSI colors and default background. Choose `terminal` to follow your local palette.

Fenced code uses theme colors for keywords, strings, types, numbers and comments. epiCradle uses Tree-sitter for Rust, Go, Python, Java, JavaScript and TypeScript, and bundled syntax definitions for languages including Bash, JSON, TOML, YAML, SQL and Ruby. Blocks above 128 KiB stay plain. The fallback highlighter stops at a line over 4096 bytes.

To try a scripted conversation in a temporary workspace, run `cargo run --locked -p epicradle-tui --example terminal_preview -- rose-pine` from the repository. Press Ctrl+L, type `read_file` and press Enter to see the file read in context.

### Workspace controls

Open **Ctrl+K** to search actions, shortcuts and CLI help. Rows marked **Help** show a command description and its `--help` invocation in the conversation. Selecting one preserves your draft and executes no shell command.

| Task | Controls |
| --- | --- |
| Compose | Enter sends. While a turn runs, Enter queues your message and sends it when the turn ends (Esc stops the turn and puts queued text back in the composer). Shift+Enter or Ctrl+J inserts a newline. Up and Down recall history. Ctrl+A and Ctrl+E move to the ends of the line. Type `/help`, or `?` in an empty composer, for every command. |
| Navigate | Tab cycles panes in Workspace view. Raw view has only the prompt, so Tab does nothing there. Drag the dividers to resize. Below 76 columns, the inspector fills the workspace when focused. Tab returns to the prompt. |
| Inspect | Alt+1 through Alt+9 open X-Ray, Diffs, Policy, Events, Code, Workers, Crew, Missions and Mesh, and refresh what the tab shows, the same as its `/xray`, `/diff`, `/policy`, `/events`, `/map`, `/workers`, `/crew`, `/missions` and `/mesh` command. From Raw view they switch to Workspace view and say so in the status line. Crew, Missions and Mesh stay empty until you create something with `epicradle crewmate`, `epicradle mission` or `epicradle mesh`. |
| Find and copy inspector details | Policy opens first. Click **Find / expand** or press Ctrl+F in Workspace to browse the current tab. Type to filter, Ctrl+U clears, ↑/↓ select and Page Up/Down scroll the detail. Drag to copy a passage, or use Ctrl+Y for the entire detail. Esc returns to the pane. Reopen to refresh the list. |
| Manage crew | Select a crewmate, then **Manage**. Check the record’s update date and role. **Block** pauses new turns, scheduled work and missions for that crewmate. **Archive** also clears the row while keeping history. Restore from **Manage**, then unblock when ready. Existing turns can finish. |
| Edit missions | Select a stopped mission and click **Manage**. Edit its title, goal description, parallelism or retry count. Click **Save** or press Ctrl+S. Editing the description keeps the existing node prompts. **Archive** keeps checkpoints, verification receipts and artifacts. Use **Manage** to restore a mission to Paused. Run it separately when ready. |
| Inspect workers | Scroll the team board and click a worker. Switch between **Activity**, **Files** and **Messages**. Files highlights shared writes. **Top** jumps to the beginning, **Live** follows updates and **Copy** copies the current page. Use **Manage** to stop one turn, or return to **Team** and open **Manage** to stop all workers in this chat. |
| Resize dialogs | Use **Expand** or **Shrink** in the command and theme pickers, Resume, Inbox, questions and approvals. The size preference carries over between dialogs in this session. |
| Read code | In **Code**, scroll over the file list to select a file. Scroll over the lower pane to read its symbols, MCP tools and diagnostics without changing files. The X-Ray preview scrolls the same way. Drag the scrollbar for larger jumps. |
| Read Markdown | Workspace renders headings, lists, checkboxes, quotes, inline code and tables. Simple tables align when there is room. In a completed answer, **Copy code** copies just the fenced content. **Expand** (↗ in a narrow pane) opens a numbered reader with independent scrolling. Esc returns to your place in chat. Tabs display at four-column stops. Copying preserves the original characters. |
| Review changes | In Diffs, use ←/→ or the wheel over the history to switch edits. Scroll over the patch to read it. Ctrl+F searches paths, labels and patch text. Enter selects the result in the pane. |
| Edit local instructions and skills | In X-Ray, choose a row and click **Edit**, or press Ctrl+F and Enter on a source. Paste or type, then Ctrl+S to validate and save. Esc asks before discarding changes. To create a skill, type `+review-code` in X-Ray search, press Enter and edit the template. Built-ins and personal skills get workspace overrides. **Reload** reads external changes. Restart epiCradle after editing hooks. Remote inspectors are read-only for these files. |
| Choose models | Open `/model` or click the model in the header. Use `/model xai ollama` to narrow discovery. Choose Orchestrator, Coder, Lite or Reviewer to search discovered models or enter `provider/model`. Choose STT or TTS for installed local speech models. Changes apply to this local session. With no model set, the first screen offers **Choose model**. |
| Copy a reply | Use **Copy** beside an assistant reply, or Ctrl+Y or `/copy` for the latest completed reply. Drag over part of a reply and release to copy just that text. Local macOS uses `pbcopy`. Other terminals need OSC 52 clipboard support. |
| Find a prompt | Ctrl+P or `/prompts` searches the current chat. Alt+↑ and Alt+↓ cycle through prompts without changing the draft or restoring files. |
| Focus on chat | **Focus**, Alt+0 or `/focus` gives chat the full width. Tab still reaches the inspector. Choose **Split** or press Alt+0 again to restore your divider position. |
| Review tool activity | Consecutive calls share one summary. Σ adds up tool times, which can overlap. Failed calls stay visible with the first line of the error. Click a summary to see individual calls, then a call to see its output. Alt+→ or `/unfold` lists all calls in the chat. Alt+← or `/fold` closes results and folds the groups. |
| Find a tool result | **Tools**, Ctrl+L or `/tools` lists completed calls, newest first. Type to filter by name, request or result. Ctrl+U clears the filter. ↑/↓ select a call and ←/→ switch between output, request and both. Page Up/Down scroll the detail. Ctrl+Y copies the displayed part. Enter jumps to the result in chat. Esc returns to your previous position. Reopen to include newly completed calls. |
| Review a conversation | Scroll up or press Page Up to pause following. Scroll or page back to the bottom, click **↓ Latest**, or press End to resume. Thinking streams in as it is written and stays open. Click a tool or thinking entry's title to collapse or expand it. The title of an open entry that is taller than the pane floats on the top row, so one click closes it from anywhere in it. |
| Review an approval | Use Up and Down to read long details. A allows this one call. S allows every call to that tool for the rest of the session (every `shell` command, for example). P always allows commands that start with the suggested prefix, such as `cargo test`, and appears only when a safe prefix exists. D or Esc denies. R denies and lets you type why: the model reads your reason with the denial, so it can change course instead of retrying (Enter sends it, Esc goes back to the choices, and an empty reason is a plain denial). The web dashboard has the same **Deny with reason…** button, and `session/approve` (ACP and daemon) takes an optional `reason`. Enter leaves the request pending. The Policy tab lists these standing approvals with a **revoke** button each, or use `/revoke N`. |
| Set the approval mode | `/ask` asks before changes and commands, `/plan` is read-only, `/auto` runs without asking in a trusted workspace. Clicking the mode in the header cycles through them. `/policy` opens the Policy tab and changes nothing. |
| Manage work | Ctrl+O searches sessions. Ctrl+B opens the inbox. Ctrl+R reloads crew, missions, mesh and the inbox. Ctrl+T toggles the sandboxed console. The status bar shows how many workers are running in both views. |
| Change view | Ctrl+G switches between Workspace and Raw. Raw uses native terminal scrollback with mouse capture off. Click the header theme or type `/theme` to search [color themes](#color-themes). Hover or use the arrow keys to preview. Click or press Enter to keep a theme. Esc restores the previous one. |
| Stop | Esc stops a running turn, dismisses a dialog, or clears the draft (press Up to bring the draft back). Ctrl+C stops a turn, or clears a draft first and quits on the next press. `/exit` quits, and `/quit` and `/q` do the same. Starting a new chat or opening another chat while a turn runs asks first: repeat the request to confirm. |

### Terminal dictation and spoken summaries

**Optional source build.** Follow the [Epichord build instructions](../vendor/README.md#local-voice-build) for Apple silicon or Linux x86-64. Standard binaries omit speech. Use a release build for interactive voice. On macOS, grant your terminal microphone access when prompted. On Linux, check that ALSA has a default input device and that `/usr/bin/aplay` is installed.

Run `epicradle voice models` to see compatible checkpoints. Install them in the local Hugging Face cache (`HF_HUB_CACHE` or `HF_HOME/hub`). MLX uses Cohere Transcribe 2.0 and Kokoro-82M. ONNX Runtime uses `onnx-community/cohere-transcribe-2.0-nano-ONNX` and `onnx-community/Kokoro-82M-v1.0-ONNX`. epiCradle never downloads speech models. Configured models can warm up without opening the microphone.

Press **Ctrl+V** to record through the default microphone and again to finish. Recording stops after two minutes. A rolling preview shows recent speech while you talk. Only the final transcript covers the full recording. Dictation inserts at the current cursor in chat and source editors, including skills and system prompts. In search fields, answers and denial reasons it appends text. Ctrl+V can also replace a selection in a source editor. Leaving the field cancels pending dictation. Only an empty chat composer can auto-send. Confirm answers, denials and source saves yourself. **Esc** discards a recording or stops voice processing or playback. Starting a recording interrupts speech.

Click the **TTS** badge in the status bar or open `/voice` to change recording, transcription and playback settings. Type to filter, then click or press Enter to toggle a setting or open its choices. Esc goes back. Polish starts off. Settings apply across chats for this run. On a local connection, choose **Save as global defaults** or run `/voice save` to keep them.

Both `/voice` and `/model` let you choose installed STT and TTS checkpoints. **Loading model** appears during initialization. Epichord continues warming up in the background. Use `/voice status` to see the last recognizer and the time spent on local finalization and optional Lite polishing after you stop.

| Command | Effect |
| --- | --- |
| `/voice key space` | Tap Space in an empty field to toggle recording. In terminals reporting key repeats and releases, hold Space at the cursor until Recording appears, speak, then release to finish. A tap in existing text types a space. Space still picks choices in multiple-choice questions. Use Ctrl+V there or if your terminal lacks hold support. |
| `/voice key right-alt` | Tap Right Option alone in terminals supporting Kitty modifier key events. Ctrl+V always works as a fallback. Use `/voice key ctrl-v` to restore the default. |
| `/voice send on` | Finish a recording to send or queue its text. Combine with `/voice polish on` to correct dictation first. Use `/voice send off` to review first. |
| `/voice stt nano` | Prefer Cohere Nano for lower latency (default). If unavailable, use Epichord’s automatic selection. |
| `/voice stt auto` | Use Epichord’s preference order, which favors the full Cohere model on MLX when installed. |
| `/voice language en` | Set a two-letter transcription language. Use `auto` for automatic detection (default). |
| `/voice timing` | Open speech timing. Select a preset or type a number and press Enter. |
| `/voice pauses on` | Finalize segments as you pause and combine them into one transcript. Pauses never trigger sending. |
| `/voice clean on` | Ask the local recognizer to remove fillers and false starts. |
| `/voice polish on` | Send the transcript to the Lite model **before review** to apply spoken corrections. “Let's do zyx, I meant to say xyz” should become “Let's do xyz.” If polishing fails, review the original transcript. |
| `/voice tts on` | Speak successful short replies locally. For longer replies, ask Lite for a summary and any next action. If Lite is unavailable or takes over eight seconds, read a short local excerpt when possible. |
| `/voice think on` | Enable **Think aloud** to read visible progress updates locally before tool calls. This works independently of final summaries. |
| `/voice speaker af_heart` | Select an installed Kokoro voice. |
| `/voice speed 1.1` | Set playback speed from 0.5 to 2.0. Default is 1.0. |

Automatic sending requires an empty composer and an explicit stop. Existing drafts, edits while waiting, timeouts, failed polishing and slash commands stay in the composer for review.

The status badge shows which speech options are active. The spoken text appears above the composer during playback. Think aloud reads the first nonempty line before a code fence, up to 320 characters. It skips updates while audio is busy. A completed turn stops any progress audio so the final summary can play. Esc stops the current clip.

Automatic sending, clean mode, polish, final summaries and Think aloud default to off. Use `off` in place of `on` to disable each. Audio stays on the Mac. Polish and final summaries use separate, budgeted text requests to the configured Lite provider, which may be remote. Choose Lite with `/model`.

#### Speech timing

Open **Speech timing** in `/voice` or run `/voice timing`. With **Split at pauses** enabled, Epichord starts a segment after 90 ms of speech, prepares a transcript after 240 ms of silence, and commits the segment after 480 ms of silence or 24 seconds total. Try 750 ms for **End after silence** if you pause mid-sentence. Set **Prepare after** to zero to disable early decoding. Timings round up to 10 ms. Segments stay together until you finish the recording.

For playback, **Natural** preserves sentence pacing. **Inherit** applies the sentence setting to blank lines. Enter 0 to remove a gap or a duration up to 60,000 ms. **SSML break tags** is off by default. Enable it to interpret explicit pauses such as `<break time="500ms"/>` in spoken text. Epichord supports only break tags and rejects other markup in this mode.

Use **Test speaker** to hear a sample with your settings. Default playback streams by phrase. Custom timing buffers short summaries before playback to preserve the requested gaps, so the first sound can take longer. Use `/voice save` to keep your settings.

#### Shared voice service

By default, the first interactive epiCradle launch starts a private local worker in the background, even when neither speech model is set to preload. Later windows reuse that process. TUI windows using the same data directory share one recognizer and one synthesizer. Changing the selected checkpoint replaces the cached model for that task. The terminal owns the microphone and speaker. Audio and previews travel over a local Unix socket. The workspace daemon does not receive microphone audio.

Use `/voice stop` or **Stop shared service** to shut down the process across all windows. The next speech request or `/voice start` can restart it. To keep the worker off, choose **Background service → Off** in `/voice` or run `/voice background off`. This stops the process and switches this window to in-process speech. Use `/voice save` to keep that preference across launches. Other open windows with background speech enabled can still restart the worker.

In `/voice`, **Preload STT** and **Preload TTS** cycle through Auto, On and Off. Auto warms the recognizer when dictation is configured and the synthesizer when either playback mode is enabled. **Keep resident** disables the idle timeout, which defaults to 30 minutes after the last voice client disconnects. Save global defaults to apply idle and login settings. On macOS, **Start at login** is off by default. Enabling and saving it installs `~/Library/LaunchAgents/dev.epicradle.voice.plist` for the next login, pointing to the current epiCradle executable. Disable it and save to remove the agent.

| Command | Purpose |
|---|---|
| `epicradle voice models` | List Epichord’s supported checkpoints and show which are installed without starting the service or downloading anything. |
| `epicradle voice status` | Show the process ID, idle policy and initialized models without starting the worker. |
| `epicradle voice start` | Start or reuse the service and request configured preloads. |
| `epicradle voice warm` | Request background warm-up of both models. |
| `epicradle voice check` | Synthesize a fixed sentence and transcribe it through the service without using either audio device. |
| `epicradle voice test` | Play a sample using the configured speaker and speed without calling Lite. Also available as **Test speaker** in `/voice`. |
| `epicradle voice stop` | Stop the shared worker, interrupting active speech. The next speech request starts it again. |

After updating the binary or changing model cache paths, stop the old voice worker so the next request uses the new executable and environment.

### Web chat

The dashboard shares the runtime’s model routing, budgets, context estimates, tool permissions and delegation settings. Use **Prompts** or Ctrl+P to search this chat and Alt+↑/↓ to move between prompts. **Copy** keeps the original Markdown. Select rendered text and choose **Copy selection** for an excerpt, or copy a code block directly. Ctrl+Y copies the latest completed reply. Ctrl+U clears the draft. **Clear** starts a new chat, and **Rewind** searches prompts with checkpoints.

**Workers** shows the current chat’s worker groups. Open a worker to inspect live tool results, approvals and replies. Background workers leave the composer available for follow-ups. **Mermaid** includes graph history, source, copy and download. The web viewer displays arbitrary Mermaid blocks as text with simplified arrows. **Manual…** previews a separate run and asks for confirmation. The cross-project board remains separate.

### Approvals, folders and queued messages

- **A prompt never takes the keys you are typing.** An approval or question that arrives while you are typing (or with a draft you touched in the last few seconds) waits behind a warning label on the composer. Press Tab or click the label to review it. The kernel keeps waiting meanwhile.
- **Commands are approved link by link.** `ls | head`, `git status && git diff` and `cargo test 2>&1 | tail` are split at pipes and chains. P allows the links not approved yet for this chat, and F allows them for good on this workspace (kept in `<data_dir>/command_allowlist.json`). A link that is risky on its own (a redirect to a file, a subshell, `rm`, a network tool, `&`, `if`/`for`) still asks every time, and so does a command that mixes it in. The Policy tab lists what is allowed, each with a `[revoke]` button.
- **Harmless setup does not hide the command.** `export TMPDIR=$PWD/target/tmp CARGO_INCREMENTAL=0 && cargo check 2>&1 | head`, `RUST_BACKTRACE=1 cargo test` and `cargo test 2>/dev/null` still offer the command's prefix (P and F), so you can allow `cargo check` without allowing every shell call. Only variables that tune a program count (temporary folder, colour, logging, `CARGO_INCREMENTAL`, and the like, with a plain value or a path under `$PWD`), and only a redirect to `/dev/null` writes nothing. `PATH`, `RUSTFLAGS`, `LD_PRELOAD`, any other variable, a value that runs something, or a redirect to a real file makes the command ask as before.
- **The Policy tab says how each "ask" ended.** `ASK` is still waiting for you. `STANDING` means an approval you gave earlier covered it, so nobody was asked; `APPROVED` and `DECLINED` are your answers.
- **Inspect a link.** `file_info` reports a final symbolic link as `kind: "symlink"` with its own path and `exists: true`, even for a dangling link. It does not show the target or count its contents. Inspecting a link outside the workspace requires access to its containing folder, not its destination. Reading through a link still checks the destination. `file_manage` refuses to delete or move links because rewind cannot yet restore them.
- **Folders outside the workspace.** A file tool aimed at another folder, or the model's `request_folder_access` call, asks you instead of failing. Choose **this turn** (A), **this chat** (S) or **always on this workspace** (F). File tools can then read the folder (and only it, `..` cannot leave it), and a policy block on `.env` and credential files still applies. With a write grant, shell commands can also write there (inside the sandbox, with `.git/hooks` and `.git/config` kept read-only). Never for the disk root, system folders, your home folder (for writing) or credential folders. Grants live in `<data_dir>/folder_grants.json` and are listed in the Policy tab. After the chat has read untrusted web content, only this turn's grants apply, as for standing approvals.
- **Allow things ahead of time.** In a chat, `/allow ~/notes` lets the agent read a folder outside the workspace for this chat, `/allow ~/notes --write --always` allows reading and writing it in every chat on this workspace, and `/allow command cargo check` allows one plain command for good. `epicradle grants list`, `epicradle grants add folder <path> [--write]`, `epicradle grants add command cargo test` and the matching `remove` do the same from a terminal, with no chat open; a chat that is already running notices the change on its next tool call. Everything is checked like a prompt's answer would be: the disk root, system folders, your home folder and credential folders are refused, and only a plain command (not `rm`, a network tool, a redirect, a wrapper or a chain) can be allowed. `epicradle grants add command cargo test --release` allows `cargo test`, whatever arguments follow it. Remove an allowance with `/revoke <number>` (see the Policy tab) or `epicradle grants remove`.
- **Messages you type during a turn are queued, shown above the composer, and read by the model between tool calls.** Click one to take it back into the composer, `[×]` to drop it, or press Up (empty composer) to edit the newest. A message the model has not read when the turn ends is sent as the next prompt. If the turn is stopped or fails, the text comes back to the composer.
- **A message that starts with `# ` (a hash and a space) is a draft: Enter keeps it above the composer and never sends it** (during a turn or not). `#123`, `## Heading` and `#!/bin/sh` are ordinary messages, and `\#` sends a message that starts with `# `. In the terminal, click a draft to edit it (it comes back as `# text`, so Enter keeps it again; delete the `# ` to send it), `[×]` drops it, `/drafts` lists them, `/drafts <n>` edits one and `/drafts clear` drops all. The terminal keeps drafts for the run only (they are shared by all chats and lost on quit). The web page keeps them per chat in the browser, with Edit and Remove buttons, and `/drafts <n>` works there too.
- **Web research.** On a supported route, `/set web_search on` replaces the local search function with the provider’s search. Direct Lite workers on the same model inherit that choice unless they override it. A Lite worker is not a security boundary: it inherits the chat’s data restrictions. For epiCradle’s native `web_search` and `web_fetch`, when the only denial is mixed workspace and external content, an interactive unlocked session can request **Allow once** for the displayed query or URL. Review it for private data. No standing exception is saved; other policy denials, locked policy, unsafe previews and missing prompts still block the request. New results remain untrusted.
- **A chat that read untrusted content (a web page, a fetched file) keeps no standing approvals.** The header says `[TAINTED]` and the Policy tab says what brought the content in. S, P and F then allow only the call in front of you, and the prompt says so. After you have reviewed what it read, `/untaint` (run twice to confirm), or `u` in the approval prompt (press twice), treats the chat as clean from here on, and records that in the chat's log so it stays clean after a restart. Content read later taints it again.
- **A prompt for a chain says what holds it back.** When a prefix is offered, the prompt says which links it does not remember (`not \`echo exit=$?\``). When everything that could be remembered already is, no prefix is offered; the prompt then says `Already allowed: …` and names the links that still ask. "Detected binaries" lists each binary once.
- **`shell` and `bg_process start` take a `cwd`** (a folder inside the workspace). A leading `cd some/dir &&` is moved there for you, so the prompt shows `Runs in: some/dir` and the command's prefix is judged without the `cd`.
- **`bg_process` is approved one action at a time.** The prompts for `start`, `stop` and `write` say what they do and to which process, and S allows only that action. `start` offers a command prefix like `shell` does, or says why not. `list` and `read` never ask.
- **Agent session tools.** In a new chat, the model can call `handoff` with no arguments for an immediate `/handoff` save. It goes through normal write authorization and returns the per-chat path, not the transcript. Use `update_checklist` first if the next step has changed. Delegated workers cannot publish a handoff. `session_inspect` is read-only: set `view` to `checklist`, `meter`, `xray` or `checkpoints` (the ten newest summaries). `xray` estimates tokens for the pinned system text and framing, pinned tool schemas, tool results and other messages in replayed history. Its `pressure.headroom_tokens` is the space before the earlier of the compaction threshold and model window, using the calibrated estimate. When one large inline tool result could exhaust that space, `pressure.advice` suggests a next step. This is a snapshot, not reserved space: X-Ray never folds history or returns prompts, file names or tool output. Its raw total can differ from `meter` (calibrated using provider feedback and the current harness); neither is a billing record. Neither tool accepts a session ID, path or slash command. Listing and pulling other chats' handoffs and restoring files remain operator actions. A handoff is not a workspace checkpoint or a context fold.
- **Handoff.** Each chat keeps its own file, `.epicradle/state/handoffs/<chat id>.md` (git ignores it), up to date at the end of every turn and a few seconds after the checklist changes: the first request, the checklist, files changed, the latest commands and whether they passed, what was left open and the next step. A chat only rewrites its own file, so no chat can destroy another's, and a chat with nothing in it (no request, checklist, file change or command) writes none. `.epicradle/state/handoff.md` is a copy of the one written last. `/handoff` writes the file now and prints the path; `/handoff list` numbers the handoffs of other chats, newest first; in a new chat `/handoff pull` takes the newest one (never the chat's own), `/handoff pull 2` takes the second, and `epicradle --handoff` takes the newest at startup. It sends the handoff as the first message and restores the checklist, and the new chat's own handoff then says which chat it continues. Old files are removed when a handoff is written: the newest 3 and the writer's own always stay; the rest go when a later chat has carried on from them, when they are older than 14 days or beyond the newest 10. A handoff with unfinished checklist items lasts longer (60 days, up to 20 files) unless it was carried on. It is built from the chat's log, so a crash or a `/clear` still leaves one.
- **Stopping a turn stops the workers it started.** Esc with nothing running and no draft stops workers that are still going.
- **The composer scrolls its own text.** Up, Down and the mouse wheel move through what you are typing (including wrapped rows). Up reaches earlier prompts only from the first row.

### Recall, resume and copy

- In a fresh chat, ↑ recalls earlier prompts from this workspace. ↓ returns to your draft. Recall loads up to 100 prompts, skipping worker assignments and inherited copies of earlier turns. Recalled text stays in the composer until you send it.
- Use **Resume** or `/resume` (also `/sessions`) to choose a saved chat. Ctrl+O opens the terminal picker, and times are shown in your local time zone. From the shell, `epicradle resume` prefers the most recent unarchived chat. `epicradle resume <ID>` opens a specific session. Resuming reopens the conversation and leaves workspace files alone.
- Open a terminal tool result to reveal its copy controls. **Call** copies the redacted JSON request, **Output** copies the result and **Both** includes both. **Inspect** (↗ in a narrow pane) opens the request in the Tools view. Drag across expanded text for an excerpt. On the web, expand the tool to access the copy choices. `/copy-tool` copies the latest completed call and output.
- Adjacent identical worker status or read results share a card with a repeat count. The event log retains every call. Reopening an unchanged briefing during the same turn keeps one copy.

### Working with sessions

- Check current spend, turn limits and context occupancy with `/meter`.
- Choose **Rewind** or `/rewind` to search prompts with pre-turn checkpoints. Confirm to restore the workspace and branch the chat immediately before the selected prompt. The prompt returns as an editable draft. The original chat keeps the safety checkpoint. In **Diffs**, **Undo edit to FILE** undoes the latest edit to the file in the selected diff.
- `/rewind 42` or `/rewind <checkpoint>` shows what it will do and waits for `/rewind confirm`. After a restore, `/rewind undo` puts your files back the way they were just before it.
- **New chat** or `/clear` opens a fresh chat. Reopen earlier chats with Ctrl+O. Ctrl+U clears only the draft.
- Select **View in Workers** in chat or click a worker in **Workers** (`/workers`, also `/swarm`) to inspect its tool calls, approvals, failures and report. Scroll with ↑/↓ and choose **← Workers** to return. **Mesh** lists machines and links to the workers. The web chat opens worker activity in a dialog. The orchestrator decides when to delegate independent tasks. The worker model handles coder tasks. Set `EPICRADLE_MAX_WORKERS` before launch to limit concurrent delegates per parent (1–8, default 4). This also sets the default for Swarm runs. The web task board has its own worker setting. Delegates share the workspace. Use `epicradle swarm run --isolated` for separate Git worktrees.
- With workers running, the Swarm tab (terminal) and `/swarm` (web) show the live team: each session's state, tool and files written, the files more than one session wrote, and the latest messages. **Mermaid** or `/mermaid` draws the same picture as a graph (who started whom, who told whom, shared files); Source and Copy give the Mermaid text.
- Open **Mermaid** or `/mermaid` to browse this chat’s worker teams, task plans, runs and fenced Mermaid diagrams. Use ←/→ to cycle, ↑/↓ to scroll and Esc to return. **Source** and **Copy** expose Mermaid text for external rendering. The terminal draws native workflows as branches and simplifies arrows in arbitrary Mermaid blocks.
- **Manual…** previews a separate four-task workflow for the draft goal. Only **Run draft** launches it. Chat delegation works independently.
- Save the workspace with `/checkpoint before edits`. Use `/checkpoints` to list checkpoints by name and event number.
- Review the changes for event 42 with `/preview 42`. The preview leaves files untouched. **`/rewind 42` restores files** after you confirm. You can also pass a checkpoint ID to `/rewind`.
- Use `/compact`, `/reflect`, `/evolve`, `/eval` and `/export` for history, learning, harness evaluation and transcript export. Each shows a status and a spinner while it runs.
- Explore `/map`, `/diag`, `/mcp`, `/workers`, `/mermaid`, `/crew`, `/missions`, `/mesh`, `/briefing` and `/inbox`. Type `/` or `/help` for the full action list.
- `/policy` opens the policy inspector. `/ask`, `/plan` and `/auto` set the approval mode.
- `/checklist` shows the model's checklist for this chat. The model keeps it with `update_checklist` on work with three or more parts, and it shows in a strip above the composer ("Checklist 2/5 · current step"; click it on the web to open the whole list). It is saved with the chat, so it survives restarts, forks and rewinds.
- `ask_user` lets the model ask a free-text question or offer two to four choices. In the terminal workspace, drag across the question to copy a selection, use **Copy** for the full prompt, or **Copy code** for an individual inline or fenced Markdown snippet. Copying never sends a reply. Long replies wrap and follow the caret; **Expand** gives you more room. Pick a number or arrow and press Enter, or type your own answer; Esc skips. Your answer comes back as your words and never approves a tool call. It works in Plan mode. Headless `epicradle exec`, ACP, scheduled runs and bots have no one to ask, so the model is told to choose, say what it assumed and carry on.

---

## Extending epiCradle

For a reusable workflow, start with [an Agent Skill](#run-an-existing-agent-skill). For a project command, use a supported task file. For tools hosted in a separate service, configure [MCP](#mcp-servers).

Rust hosts can install their own trusted task adapters through [`ToolRegistry::with_task_runners`](../crates/epicradle-runtime/src/tools.rs). The adapters supply discovery, parsing and commands. The kernel owns approval and sandbox execution. [The extension guide](ARCHITECTURE.md#extension-points) shows how to choose a subset.

To review proposed plugins before installing a launcher in a host, put each manifest in `.epicradle/plugins/<folder>/plugin.toml` and run `epicradle plugins --check --json`. This inspects declarations only. It returns a nonzero status for invalid entries, including duplicate IDs. Workspace trust and a separate capability grant are required for launch. The stock CLI does not run manifest code.

## Workspace layout

```text
crates/
├── epicradle-types      Canonical IDs, EventEnvelope, HarnessTree IR, BudgetLedger
├── epicradle-storage    SQLite WAL + FTS5 EventStore, BLAKE3 CAS blob store
├── epicradle-harness    c1..c8 loader, importers, SurfaceSpec validator, ContextCompiler
├── epicradle-policy     Cedar v4 PolicyEngine, Ed25519 or keyed BLAKE3 authenticated bundles, shell AST risk, SecretRedactor, TaintTracker, TrustStore
├── epicradle-sandbox    macOS Seatbelt SBPL / Linux bwrap runner, env scrubbing, network isolation
├── epicradle-codeintel  PageRank repo-map, multi-language symbol outliner, lazy stdio LSP bridge, Cargo JSON diagnostics
├── epicradle-mcp        Stdio + Streamable HTTP JSON-RPC 2.0 MCP client & trust-gated Pack Router
├── epicradle-mcp-server Embeddable MCP server with per-client permissions and audit records
├── epicradle-plugin     Typed extension registry, capabilities and manifest discovery
├── epicradle-repl       Session and backend interfaces for host-provided interpreters
├── epicradle-tasks      Task discovery, argument binding and runner adapters
├── epicradle-swarm      Spec DAG, Kahn cycle validator, Mermaid export, bounded parallel orchestrator
├── epicradle-evolve     Native Harness Propose–Probe–Compose engine & ExperienceLibrary
├── epicradle-runtime    KernelService, LocalKernel, RemoteKernel IPC, c8 HookBus, streaming providers, tools, OTLP exporter
├── epicradle-web        Mission Control HTTP and WebSocket server, projects and bots
├── epicradle-tui        Ratatui + Termina dual-mode TEA UI, HitMap, themes, Kitty graphics encoder
└── epicradle        Unified clap v4 CLI, Unix socket daemon, & ACP stdio JSON-RPC server
```

---

## Development & Verification

Use Rust 1.101 or newer. Shell execution and command hooks require working Seatbelt on macOS or bubblewrap on Linux. A parent sandbox can restrict nested isolation. Run `epicradle doctor --require-sandbox` under the service account to test workspace writes and read-only enforcement. Docker is optional. Regular-file transactions require a private, same-filesystem TurboEdit journal. See [operational limits and recovery](OPERATIONS.md).

Run `cargo fetch --locked` once to cache dependencies for offline checks. With [Just](https://just.systems/) installed, run `just --list` to see the recipes or `just ci` for formatting, lint, workspace tests and web syntax checks. Pass Cargo arguments directly, for example `just suite -p epicradle-runtime --lib`. The test recipes set `TMPDIR=/tmp` to keep temporary workspaces outside the checkout. You can also use the Cargo commands below.

Use `just recovery` for a disposable backup and restore drill, `just bench` for release latency measurements and `just native` for sandbox, task runner and HTTP MCP tests. Run native checks from a terminal with Python 3 and Just installed. The [dashboard checks](WEB_UI.md#verification) include a Chromium keyboard test at desktop and phone widths.

```bash
cargo fmt --all -- --check
cargo run --locked -p epicradle-runtime --example capabilities | diff -u docs/CAPABILITIES.md -
cargo clippy --workspace --all-targets --locked -- -D warnings
TMPDIR=/tmp cargo test --workspace --locked --no-fail-fast
cargo doc --workspace --no-deps --locked
cargo run --locked -p epicradle -- eval --json
```
