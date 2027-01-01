# epiCradle

**A coding assistant you can make your own.** Explore a codebase, plan a change, and review the diff in your terminal. Run a model on your machine or connect a cloud provider. Use the instructions already in your repository, approve commands as you go, and pick up the same work in the local dashboard.

[Install](#install) · [First session](#first-session) · [Make it yours](#make-it-yours) · [User guide](docs/GUIDE.md) · [Contribute](CONTRIBUTING.md)

[![Watch the epiCradle intro, a 37-second tour of the terminal coding assistant](docs/intro/poster.jpg)](docs/epicradle-intro.mp4)

**[Watch the 37-second intro](docs/epicradle-intro.mp4)** · [Follow along with the commands](docs/intro/FEATURES.md)

Follow a dark mode request from voice input to a reviewed edit. See how to switch models by role, run tasks in parallel, approve a change and rewind to a checkpoint. The illustrated session uses a [voice-enabled build](#build-from-source).

## What you can do

- **Trace a feature across files.** Start with a symbol map, then ask a model to follow a request from the CLI to storage in read-only Plan mode.
- **Review the work as it happens.** Group repeated tool calls, search their results with Ctrl+L, and jump back to the relevant message. Preview a [checkpoint restore](docs/GUIDE.md#working-with-sessions) before applying it.
- **Get a second opinion.** [Assign different models](docs/GUIDE.md#model-routing-and-delegation) to coding and review, or delegate a focused question to a worker.
- **Work where you prefer.** [Connect your editor](docs/GUIDE.md#connect-an-acp-client), use [local voice](docs/GUIDE.md#terminal-dictation-and-spoken-summaries), or open the [dashboard](docs/WEB_UI.md) to review pending decisions across projects.

## Install

**Download a binary.** Choose your platform on the [releases page](https://github.com/Epistates/epicradle/releases/latest) and follow the [verification and installation steps](#binary-archives). The CLI and dashboard are included. You can skip the Rust and Node.js toolchains.

**Install with Cargo.** To build [epiCradle from crates.io](https://crates.io/crates/epicradle), install Rust 1.101 or later, Git and a C/C++ toolchain.

- **macOS** — Install the Xcode command line tools. epiCradle uses Seatbelt for command isolation.
- **Debian or Ubuntu** — Install `build-essential`, `cmake`, `pkg-config`, `libdbus-1-dev` and `bubblewrap`. A running Secret Service is required for keyring storage.
- **Windows** — Try Linux under WSL2 and check sandbox support inside the distribution. Native Windows builds are unavailable.

```sh
cargo install epicradle --locked
epicradle --version
```

Cargo installs into `$CARGO_HOME/bin` (usually `~/.cargo/bin`). To install from a checkout, run `cargo install --locked --path crates/epicradle` at the repository root. See [other build options](#build-from-source) for Just and local voice support.

## First session

### 1. Explore a project without a model

Open a project directory in your terminal. These commands work without an API key.

```sh
epicradle inspect map
epicradle inspect context
epicradle doctor --require-sandbox
```

The map shows files and symbols. The context report shows which instructions epiCradle found. The sandbox check tests command launch, workspace writes and read-only enforcement. If it fails, follow the [host setup guide](docs/SANDBOX.md#check-native-isolation) before running commands through epiCradle.

### 2. Choose a model

For a local session, start your model server and load a model. For a hosted session, configure the provider’s API key. Cloud requests can include project context and incur charges.

| Provider | Find available models |
| --- | --- |
| Ollama | `epicradle models ollama` |
| LM Studio | `epicradle models lmstudio` |
| [OpenAI Responses](#use-the-openai-api) | `epicradle models openai` |
| OpenAI Chat Completions | `epicradle models openai-chat` |
| [Grok](docs/GUIDE.md#using-grok) | `epicradle models xai` |
| Anthropic | `epicradle models anthropic` |
| Google Gemini | `epicradle models gemini` |

Copy the full `provider/model` name from **Discovered Chat Models**. Replace `PROVIDER/MODEL` below with that name, or run `epicradle --plan` and choose a model with `/model`.

```sh
epicradle --plan --model PROVIDER/MODEL
```

To compare OpenAI and Grok, run `epicradle models openai xai`. In a running chat, type `/model openai xai`, choose a role, then select a model. You can switch again without restarting.

See [all supported providers](docs/GUIDE.md#live-llm-providers--configuration-connectllm) or [connect your own endpoint](docs/GUIDE.md#connect-your-own-provider).

**A note on saved keys.** Unfiltered `epicradle models` checks all providers and may prompt for keyring access. Routine `epicradle doctor` skips saved provider keys. Use `epicradle doctor --check-credentials` to include them.

### 3. Go from a question to a reviewed change

Try a question you can check against the code.

> Where does this project validate user input? Show me one test that covers invalid input and one case it misses. Cite the files and lines.

Stay in Plan mode while you explore. When you’re ready, enter `/ask` and ask epiCradle to add the missing test and run just that test. Review the proposed changes and commands before approving them. Open `/diff` to see what changed.

| Next step | Where to run it |
| --- | --- |
| See available actions or leave the chat | In chat, enter `/help` or `/exit` |
| Resume the latest chat in this workspace | `epicradle resume` |
| Run a single prompt from a script | `epicradle --plan exec "Summarize the staged changes"` |
| Open the dashboard and get a private local URL | `epicradle web` |
| Start an agent for an ACP editor | `epicradle acp` |

## Make it yours

**Start with one project convention.** epiCradle reads existing `AGENTS.md` and `CLAUDE.md` files. Try adding a note about your preferred test command or how to handle generated files, then run `epicradle inspect context` to see what epiCradle picked up. For more control, `epicradle init` creates [starter files](docs/GUIDE.md#project-instructions) in `.epicradle/` and skips existing files by default.

**Set up your workspace.** Use `/theme` to preview [color themes](docs/GUIDE.md#color-themes) or `/focus` to give chat the full terminal. For command isolation, you can [bring your own sandbox](docs/PROVIDERS.md), use the native defaults, or try Anthropic Sandbox Runtime.

**Teach epiCradle a repeatable review.** Copy the entire [review-changes](examples/review-changes/SKILL.md) folder from the checkout or archive into your project at `.agents/skills/review-changes/`. Edit its [checklist](examples/review-changes/references/checklist.md) to reflect a bug your team has seen before. With a model configured and changes staged, try the skill from your project root.

```sh
epicradle skill show review-changes
epicradle skill run review-changes "Review my staged changes"
```

![epiCradle reviews a staged change, spots a failure on empty carts and suggests a regression test.](docs/review.gif)

*Illustrative review using the [included skill](examples/review-changes/SKILL.md), a sample diff and a scripted response.*

You can keep the skill personal, share it with your team, or [send a pull request](CONTRIBUTING.md). For more options, see [skills, project tasks and MCP tools](docs/GUIDE.md#extending-epicradle).

## Troubleshooting

| Symptom | First check |
| --- | --- |
| The shell can’t find epiCradle or shows an older version | Run `command -v epicradle` and check that the intended install directory comes first on `PATH`. |
| No local models appear | Check that the model server is running, then list just that provider. See [endpoint settings](docs/GUIDE.md#live-llm-providers--configuration-connectllm). |
| A saved key appears to be missing | Check the [credential lookup order](docs/GUIDE.md#reuse-an-openai-api-key). A routine doctor report can show an unchecked account as unconfigured. |
| A command cannot start in the sandbox | Run `epicradle sandbox doctor` in a native terminal under the same user account. See [platform-specific fixes](docs/SANDBOX.md#check-native-isolation). |

When asking for help, include `epicradle --version`, your operating system and a minimal example. Remove keys, private paths and dashboard URLs. Please [report security issues privately](SECURITY.md).

## Use the OpenAI API

Run `epicradle --openai` for chat with the [Responses API](docs/GUIDE.md#choosing-an-openai-api). The default is GPT-6.3 Astra with medium reasoning effort. Use `/model` to browse models and `/effort` to change how much reasoning the model uses.

```sh
epicradle models openai
epicradle --openai --plan exec "Explain the current diff"
```

epiCradle checks `OPENAI_API_KEY`, then saved credentials, then asks in a hidden terminal prompt for this run only. Run `epicradle openai login` to save the full key in the OS keyring. See [macOS Keychain and shell sessions](docs/GUIDE.md#reuse-an-openai-api-key). For automation, inject the variable from a secret manager. Keep keys out of shell history, project files and chat.

## Build from source

With [Just](https://just.systems/) installed, run `just install` to build the release CLI and install or replace `~/.local/bin/epicradle`. Set `EPICRADLE_INSTALL_DIR` to choose another bin directory. Check `command -v epicradle` if you have multiple copies.

To build just the CLI and its dependencies, use `cargo build --release --locked -p epicradle`. Run `./target/release/epicradle --version` with the default target directory. Building leaves the installed copy unchanged.

For local dictation and spoken replies, check the [Epichord prerequisites](vendor/README.md#local-voice-build), then run `just install voice` (Metal on Apple silicon, ONNX Runtime on Linux x86-64). For CPU inference on Apple silicon use `just install voice-mlx`. For NVIDIA on Linux use `just install voice-cuda`. Run `epicradle voice models` to inspect model options. Plain `just install` replaces the binary with a build without voice.

## Binary archives

For a published version, download the matching archive and its `.sha256` file from **Releases**. For development builds, use artifacts from a successful Actions run. Prebuilt archives require neither Rust nor Node.js.

| System | Archive suffix |
| --- | --- |
| macOS on Apple silicon | `aarch64-apple-darwin.tar.gz` |
| macOS on Intel | `x86_64-apple-darwin.tar.gz` |
| Linux on Intel or AMD | `x86_64-unknown-linux-gnu.tar.gz` |
| Linux on Arm64 | `aarch64-unknown-linux-gnu.tar.gz` |

Check your CPU with `uname -m`. Linux binaries target glibc and are built on Ubuntu 22.04. On Ubuntu or Debian, install `git`, `bubblewrap` and `libdbus-1-3`. Tagged macOS releases require Developer ID signing and Apple notarization. macOS may contact Apple on first launch to verify the standalone CLI. Development artifacts from branch builds lack a Developer ID signature and may be blocked by Gatekeeper.

For an Actions artifact, unzip it first. In a directory containing just the archive and checksum, run the following commands. The install step replaces any existing `~/.local/bin/epicradle`.

```sh
shasum -a 256 -c epicradle-*.tar.gz.sha256 &&
  tar -xzf epicradle-*.tar.gz &&
  mkdir -p "$HOME/.local/bin" &&
  install -m 755 epicradle-*/epicradle "$HOME/.local/bin/epicradle" &&
  export PATH="$HOME/.local/bin:$PATH" &&
  epicradle --version
```

Stop if verification fails. On Linux, `sha256sum -c epicradle-*.tar.gz.sha256` also works. Add the PATH line to your shell profile to keep it across sessions. Keep the extracted folder for the offline guides, video and example skills.

## Contributing

**First pull request? You’re welcome here.** Start with something you’ve noticed while using epiCradle. Clarify a setup step, share a skill, improve a keyboard shortcut or add a test for a bug you hit. The [contributing guide](CONTRIBUTING.md) maps each area to its code and shows how to test a change.

Feel free to fork epiCradle and shape it around your own workflow. If an idea might help others, open a pull request or start a discussion in an issue. A short example of what you tried is enough to get the conversation started.

## Documentation

- [User guide](docs/GUIDE.md) covers skills, models, keyboard shortcuts, workers, MCP and the full CLI.
- [Dashboard guide](docs/WEB_UI.md) walks through local setup and shows which features are available in the browser.
- [Sandbox permissions](docs/SANDBOX.md) and [capabilities](docs/CAPABILITIES.md) explain what tools can access.
- [Architecture](docs/ARCHITECTURE.md), [development checks](docs/GUIDE.md#development--verification) and [dependency sources](vendor/README.md) cover contributing.
- [Operations and recovery](docs/OPERATIONS.md) covers upgrades, backups and deployment checks.

Copyright (c) 2026 Epistates, Inc. epiCradle is licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
