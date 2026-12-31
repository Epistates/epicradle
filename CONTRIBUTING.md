# Contributing to epiCradle

Pull requests are very welcome, including first contributions. You can open a small PR directly. For a larger design change, an issue or draft PR is a good way to get feedback early.

For suspected vulnerabilities, follow the [private reporting instructions](SECURITY.md) before posting an issue or patch.

## Try an idea

You can adapt epiCradle without building it. Start with [the review skill](examples/review-changes/SKILL.md), change one item in its [checklist](examples/review-changes/references/checklist.md), and try it on a staged change. See [Make it yours](README.md#make-it-yours) for the commands. Keep personal conventions in your own copy. If a workflow would help other projects, consider sharing an example with a sample prompt and the result you expect.

## Make a first contribution

- **Improve a guide.** Try the [first session](README.md#first-session) in a small project. If you had to guess what a command would do, show the step and the result you expected. A documentation-only PR is welcome.
- **Share a skill.** Include a sample prompt, a small input others can recreate and the behavior to look for. Use fictional data so anyone can try it.
- **Report a bug.** Include the operating system, `epicradle --version`, the shortest steps you can reproduce, and what happened. For terminal layout issues, include the terminal application and window size. Check screenshots for private details.

## Work on the code

Fork the repository, clone your fork and create a branch. Follow the [source prerequisites](README.md#install), then run these commands from the checkout root. They leave your installed copy of epiCradle alone.

```sh
cargo build --locked -p epicradle
target/debug/epicradle --version
target/debug/epicradle inspect map
target/debug/epicradle skill show examples/review-changes/SKILL.md
```

These examples assume Cargo’s default target directory. If you set `CARGO_TARGET_DIR`, use that directory in place of `target`.

| If you want to change… | Start here |
| --- | --- |
| A command or its help | `crates/epicradle` and the [CLI reference](docs/GUIDE.md#cli-commands) |
| Terminal keys, themes or layout | `crates/epicradle-tui` and [terminal controls](docs/GUIDE.md#interactive-tui-controls) |
| Dashboard behavior | `crates/epicradle-web` and the [browser tests](docs/WEB_UI.md#verification) |
| Model responses, context or tools | `crates/epicradle-runtime` and the [architecture guide](docs/ARCHITECTURE.md) |
| Permissions or command isolation | `crates/epicradle-policy`, `crates/epicradle-sandbox` and the [sandbox guide](docs/SANDBOX.md) |

## Check your change

For a documentation change, try the commands you edited and check the links. If a new example or asset belongs in binary archives, include it in `scripts/package.py` and check the [extracted archive](docs/OPERATIONS.md#preparing-a-binary-release). For code, start with the affected crate. For example, `cargo test --locked -p epicradle-tui --lib` runs the terminal unit tests. Add a regression test when fixing a bug. Use fixtures for model responses so contributors can run the test without credentials.

If you use [Just](https://just.systems/), run `cargo fetch --locked` once, then `just --list` to see the checks. Try `just suite -p epicradle-tui --lib` for a focused run or `just ci` for formatting, lint, workspace tests and web syntax. Run `just native` separately for the native integration tests.

For changes across crates, see the [workspace checks](docs/GUIDE.md#development--verification). Shell and hook tests need native isolation. If `target/debug/epicradle doctor --require-sandbox` fails, include the platform and sanitized error in your PR. If you change tool permissions, regenerate the capability table from the repository root and review the diff.

```sh
cargo run --locked -p epicradle-runtime --example capabilities > docs/CAPABILITIES.md
```

## Send a pull request

Describe what you were trying to do, what changed, and how someone else can try it. Mention the checks you ran and anything you couldn’t verify. For a visible change, a small before-and-after example or screenshot helps. Remove keys, dashboard URLs, private prompts and identifying workspace details before sharing logs or images.

Please keep each PR focused so reviewers can try the change on its own. Documentation fixes, accessibility improvements, small examples and new features are all welcome.
