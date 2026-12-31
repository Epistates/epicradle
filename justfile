# Run cargo fetch --locked once before the offline checks.
set positional-arguments
export CARGO_INCREMENTAL := "0"

# List available checks.
default:
    @just --list

# Check formatting across the workspace.
format-check:
    cargo fmt --all -- --check

# Format all Rust sources.
format:
    cargo fmt --all

# Check all targets without producing binaries.
compile *args:
    cargo check --locked --offline --all-targets "$@"

# Treat Clippy warnings as errors.
lint *args:
    cargo clippy --locked --offline --all-targets "$@" -- -D warnings

# Run outside an enclosing sandbox. Keep test workspaces outside the checkout.
suite *args:
    TMPDIR=/tmp cargo test --locked --offline "$@"

# Check the dashboard and browser test scripts.
web-syntax:
    node --check crates/epicradle-web/assets/app.js
    node --check crates/epicradle-web/tests/browser.cjs

# Exercise backup, restore, undo and corruption detection on disposable data.
recovery:
    TMPDIR=/tmp cargo test --locked --offline -p epicradle --test recovery

# Check native isolation, Just and authenticated HTTP MCP.
native:
    TMPDIR=/tmp python3 scripts/native.py

# Measure release latency without contacting a model provider.
bench:
    TMPDIR=/tmp cargo run --release --locked --offline -p epicradle-runtime --example turn_latency
    TMPDIR=/tmp cargo run --release --locked --offline -p epicradle-runtime --example checkpoint_latency

# Run formatting, lint, tests and web syntax checks.
ci: format-check lint suite web-syntax

# Install the release CLI; `just install voice` selects Metal on Apple silicon or ONNX on Linux x86-64.
install $variant="standard":
    #!/usr/bin/env bash
    set -euo pipefail
    bin="${EPICRADLE_INSTALL_DIR:-$HOME/.local/bin}"
    target="${CARGO_TARGET_DIR:-target}"
    if [[ "$variant" == voice ]]; then
        case "$(uname -s)-$(uname -m)" in
            Darwin-arm64) variant=voice-metal ;;
            Linux-x86_64) variant=voice-onnx ;;
            *) echo 'Local voice requires Apple silicon or Linux x86-64.' >&2; exit 2 ;;
        esac
    fi
    set --
    case "$variant" in
        standard) ;;
        voice-metal|voice-mlx|voice-onnx|voice-cuda) set -- --features "$variant" ;;
        *) echo 'Usage: just install [standard|voice|voice-metal|voice-mlx|voice-onnx|voice-cuda]' >&2; exit 2 ;;
    esac
    cargo build --release --locked -p epicradle --bin epicradle --target-dir "$target" "$@"
    mkdir -p "$bin"
    install -m 755 "$target/release/epicradle" "$bin/epicradle"
    "$bin/epicradle" --version
    echo "Installed $bin/epicradle"
