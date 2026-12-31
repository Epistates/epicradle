# Web dashboard

Run `epicradle web --workspace /path/to/project` and open the printed loopback URL. Keep the URL private. Its fragment contains a bearer token. The dashboard removes the fragment and stores the accepted token in the current tab's session storage. Close the tab when done. A running server must be restarted to pick up a replacement binary.

Press **Ctrl+K** or **⌘K** to find an action, project, chat, bot, task or CLI command. Terminal help displays the command's description and invocation with `--help`. It never runs a shell command. Press **?** outside an input for shortcuts and the current composer's commands.

## First run

A new data directory has no model. The first screen of a chat lists what to do: choose a model (opens Settings for provider keys), open another project if this is not the one you want, and type a prompt. If you send a prompt before choosing a model, nothing is sent. Your text stays in the message box and the message offers **Choose a model**.

## Assign LM Studio servers by role

Open Settings and use **Add server** under **Additional LM Studio servers**. Give the server a name such as `office` and enter its base URL. Save to discover the models. Reopen Settings and uncheck **Use the same model for all roles**. Choose the Orchestrator and Coder providers and models. The Lite and Reviewer fields suggest discovered routes and accept a full route such as `lmstudio@office/team/model`. Leave a field blank to inherit its default. The chat's model editor (**Roles**, or `/model`) and bot configuration can override the defaults independently.

See [multiple LM Studio servers](GUIDE.md#multiple-lm-studio-servers) for address restrictions and equivalent terminal commands.

## Coverage

| Area | In the dashboard | Additional CLI workflows |
| --- | --- | --- |
| Projects and chat | Open and create projects, review trust, select providers and role models, add images, include files and diffs, approve tools, steer or stop work, edit a prompt and branch the chat, fork a chat | Headless execution, ACP and daemon setup |
| Inspector → Overview | Code map, project instruction files, what fills the context and where it came from, what this machine can run, chat limits, checkpoints, telemetry download, lessons from a chat and diagram download | Harness scaffolding, validation, export, evolution and diagnostics |
| Inspector → Inbox | Review inbox items, resolve choices and generate a briefing | Channel delivery configuration |
| Inspector → Crewmates & memory | Add crewmates, open front desk chats, record observations and promote memory | Crewmate lifecycle and advanced memory options |
| Inspector → Missions & schedules | Create a standard or checklist mission, inspect its plan and receipts, run it, create interval schedules, pause, resume, tick and review runs | Advanced mission settings and project cron or webhook registration |
| Inspector → Artifacts | Publish a Markdown report, inspect artifacts, propose local deployment and reap expired deployments | Binary publishing, verification and other deployment targets |
| Inspector → Shared knowledge, Policy & eval and MCP & mesh | Manage knowledge shared across projects, inspect recent policy decisions, run evals, view MCP servers, mesh peers, principals and channels | Bundle signing, pack installation, mesh and channel administration |
| Inspector → History | Search the project's event history, open a matching event, scrub through a chat and fork it | Scripted queries |
| Attention, Board and Canvases | Cross-project review, bot assignments, worker streams, scheduling, playbooks, task dependencies, patches and sandboxed dashboards | Direct swarm and delegation commands |

The header policy selector (Ask, Plan, Auto) affects all open projects; `/ask`, `/plan` and `/auto` do the same from the message box.

## Commands that match the terminal UI

The dashboard and the terminal UI drive the same runtime, so the same word means the same thing in both.

- `/new` starts a new chat. The current chat stays in history. `/clear` is a hidden alias of `/new`. To clear only the draft, press **Ctrl+U**.
- `/effort LEVEL` sets how hard the model thinks and `/set KEY VALUE` changes another model setting for the chat (see the README's Model settings). `/model` opens the model editor for the chat. `/events` opens the activity log. `/xray` shows what fills the model's context. `/history` opens the event history with search, scrub and fork (the old dashboard name was X-Ray). `/overview` opens the project overview (the old name, `/workspace`, still works). `/mcp` opens MCP servers and refreshes their status.
- `/checkpoint [label]` saves a checkpoint, a copy of the project files. `/checkpoints` lists them. **Rewind** restores the files and branches the chat before a prompt. **Undo rewind** reverses it. **Fork** branches the chat without touching files.
- `/compact` folds old history into a summary. The newest messages stay word for word.
- The chat meter opens the editor for spend, turn and output-token limits. Clearing a field removes that limit.

Commands the terminal UI has and the dashboard does not: `/diff`, `/preview`, `/shell`, `/evolve`.

## Approval choices

Open **Inspector → Policy** to see whether the project is trusted, which files changed since approval, which sandbox is selected and whether enterprise policy is locked. The trust control applies to the selected workspace. Chat review is a separate decision. Marking external content as reviewed leaves workspace trust unchanged.

When the model needs a decision only you can make, a question card appears above the composer, in the same place as approvals, with a button for each choice and a text box. Your answer is plain text for the model and never approves a tool call. Skip tells the model to choose and carry on. A chat with a model checklist shows a one-line "Checklist 2/5" strip above the composer; click it to open the whole list.


- **Allow once** covers this call only.
- **Allow `<prefix> …` in this chat** covers commands that start with that prefix, in this chat only. The arguments can differ.
- **Allow this task and arguments in this chat** covers the displayed task definition, program, arguments and folder. Editing the task or changing the invocation prompts again. Destructive or networked tasks offer a single approval only.
- **Allow all `<tool>` calls in this chat** applies only to tools that offer it. Project tasks have their own, narrower choices.
- **Deny** refuses the call. The model is told and can try another way.

Chat approvals end when the project closes or epiCradle restarts. **Always** choices persist for the workspace. Review and revoke entries under **Policy → Allowed without asking**.

## When something goes wrong

- No model chosen: the prompt is kept and the message offers **Choose a model**.
- The model server cannot be reached, or the key is refused: the message says which, and offers **Open provider settings**.
- The step limit, the output limit or the spending limit is reached: the chat shows what happened, with **Continue** and **Edit limits** where they help.
- The context is full: the message offers **Compact history**, **New chat** and **Choose a model**.
- A tool call is denied: the call is marked denied and links to the policy view.
- The live connection drops: the header shows **Offline: reconnecting…**. When it returns, the dashboard refreshes chats, approvals and running turns and says so.

Long work (compact, checks, lessons, checkpoints, opening a project, saving a provider key) shows a progress note until it ends.

On narrow screens use the menu for navigation and **Context** for files, activity and checkpoints. Horizontally scroll compact toolbars to reach additional controls.

## Verification

From the repository root, with Node 24.15+ on the 24.x line or Node 26+, and pnpm 12 installed, run

```sh
cargo build --locked -p epicradle
pnpm --dir crates/epicradle-web install --frozen-lockfile --ignore-scripts
node crates/epicradle-web/tests/dashboard.cjs target/debug/epicradle
node crates/epicradle-web/node_modules/playwright-core/cli.js install --only-shell chromium
node crates/epicradle-web/tests/dashboard.cjs target/debug/epicradle --browser
cargo test --locked -p epicradle-web
```

Both tests use a disposable workspace, a new data directory, embedded assets, a local model fixture and real HTTP and WebSocket connections. The DOM test covers invalid login, approval focus, provider disconnects and reconnection. The Chromium test checks keyboard focus, trust changes, policy rejection, project switching, a 375-pixel layout and the offline indicator. Set `EPICRADLE_CHROMIUM` to use an existing Chromium executable. Set `EPICRADLE_SCREENSHOTS` to a local directory to retain the two policy views. Touch and screen-reader usability still need human review.
