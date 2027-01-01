# epiCradle

An AI coding assistant for your terminal. Explore a project in read-only Plan mode, assign local or hosted models to different roles, and review proposed edits and commands before they run.

## Install

Use Rust 1.101 or later on macOS or Linux. See the [installation guide](https://github.com/Epistates/epicradle#install) for system dependencies.

```sh
cargo install epicradle --locked
```

## Try it in a project

Open a project directory. These checks work without an API key.

```sh
epicradle inspect map
epicradle inspect context
epicradle doctor --require-sandbox
```

Start a local model server or configure a hosted provider. Run `epicradle --plan` and type `/model` to choose a model. Try asking where your project validates user input and which tests cover it.

[First session](https://github.com/Epistates/epicradle#first-session) · [User guide](https://github.com/Epistates/epicradle/blob/main/docs/GUIDE.md) · [Contribute](https://github.com/Epistates/epicradle/blob/main/CONTRIBUTING.md)
