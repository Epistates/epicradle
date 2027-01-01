# Dependency sources

`Cargo.toml` selects crates.io releases of Standby 0.3.0, TurboMCP 4.0.1 and optional Epichord 0.2.1. `Cargo.lock` records the resolved sources. Run `cargo fetch --locked` to prepare for offline builds.

* ConnectLLM is not embedded. epiCradle uses the 0.4.2 SDK, engine and core from crates.io with Bedrock, Vertex and the CLI’s `openai-native` feature enabled. epiCradle relies on `TrustedHostPolicy::for_local_runtime`, which lets it reach an unauthenticated LM Studio server over HTTP at one explicitly configured private IP and port, and on `request_timeout` acting as an idle read limit, so a stream runs as long as chunks keep arriving, up to `max_stream_bytes` (256 MiB by default). See [accounting and reconciliation](../docs/OPERATIONS.md#connectllm-accounting). The upstream manifest offers MIT or Apache-2.0.
* epiCradle uses `compressllm-core` and `compressllm-compactors` 0.4.0 from crates.io. Compactor defaults stay disabled to avoid pulling in a second version of Tree-sitter through the optional AST feature. epiCradle uses the fold and checkpoint APIs to keep recent turns intact, preserve user requests, collect tool evidence and verify rewritten notes. The optional provider integration stays disabled. Both crates offer MIT or Apache-2.0.
* sem is not embedded. epiCradle depends on `sem-core` from crates.io (`0.30.1`, MIT or Apache-2.0: the entity parser and call graph) with `default-features = false` and the `grammar-core` and `parallel` features: no git2, no SQLite cache, no memory-mapped index. The `code_graph` tool and the entity-level file-conflict notes in `team` use it through `epicradle-codeintel::graph`. sem-core needs `tree-sitter` 0.26, which links a native library, so the resolved graph must have a single Tree-sitter version.
* The terminal uses the crates.io releases of Ratatui 0.30.2, ratatui-core 0.1.2 and ratatui-termina 0.1.0. epiCradle tracks transcript scrolling and resizes the inline composer on the shared terminal.
* TurboMCP is not embedded. epiCradle pins the published `=4.0.1` crates (client, core, protocol, server, service and HTTP transport) from crates.io. It uses the stdio and HTTP client transports, JSON-RPC envelopes, protocol versions, typed tool and resource results, and schema budget. The transport and repository trust policy live in `epicradle-mcp`.
* Standby 0.3.0 provides duration parsing for runtime tools through crates.io.
* [TurboEdit](https://github.com/epistates/turboedit) supplies recoverable file transactions under MIT OR Apache-2.0. The published [turboedit-workspace 0.5.0](https://crates.io/crates/turboedit-workspace/0.5.0) includes bounded writer-lock retries. Run `cargo test --locked -p epicradle-harness` to check the integration.

epiCradle is available under [MIT](../LICENSE-MIT) or [Apache-2.0](../LICENSE-APACHE), at your option. Third-party dependencies retain their own licenses.

To upgrade, update each library’s related crates together, regenerate the lockfile and review the diff. Check the minimum Rust toolchain and run the locked workspace suite before shipping.

## Checking for updates

Run `cargo update --dry-run --verbose` to review compatible lockfile updates. With cargo-edit installed, `cargo upgrade --dry-run --incompatible allow --pinned allow` also shows new major versions outside the manifest requirements. In `crates/epicradle-web`, run `pnpm outdated` for direct dependencies, `pnpm update --lockfile-only --ignore-scripts` to refresh transitive versions, then `pnpm install --frozen-lockfile --ignore-scripts` and `pnpm audit`. Run the [dashboard suite](../docs/WEB_UI.md#verification) after updating.

Tree-sitter remains on 0.26 until sem-core accepts 0.27. Axum requires exactly `matchit` 0.8.4, and `crypto-common` 0.1.7 requires exactly `generic-array` 0.14.7. Recheck these constraints when upgrading the parent crates.

epiCradle uses `keyring-core` with the native Keychain and Windows stores and the D-Bus Secret Service store on Linux. This preserves the Linux backend across the upgrade. Run the [keyring restore test](../docs/OPERATIONS.md#recovery-evidence) in an isolated session when changing these dependencies.

## Event stream parser

epiCradle’s provider adapters and TurboMCP’s HTTP transport use `eventsource-stream2` 0.4.0. Both reassemble a leading UTF-8 byte order mark if it spans network chunks. The previous `eventsource-stream` parser was affected by [RUSTSEC-2026-0733](https://rustsec.org/advisories/RUSTSEC-2026-0733.html).

## Transaction locks

TurboEdit retries a busy writer lock for up to two seconds. A forked child can briefly retain a duplicate descriptor until exec, even after the previous writer closed it. Persistent contention returns `WouldBlock` without starting the transaction.

## Local voice build

epiCradle uses [Epichord 0.2.1](https://crates.io/crates/epichord/0.2.1) from crates.io. Standard binaries omit voice. Choose one feature when building from source. All four leave Epichord’s model downloader disabled.

| Platform | Feature | Requirements |
| --- | --- | --- |
| Apple silicon | `voice-metal` | Xcode with the Metal toolchain and CMake |
| Apple silicon | `voice-mlx` | CPU inference with Accelerate and CMake |
| Linux x86-64 | `voice-onnx` | CPU build of ONNX Runtime 1.32.0 |
| Linux x86-64 with NVIDIA | `voice-cuda` | GPU build of ONNX Runtime 1.32.0, matching NVIDIA driver, CUDA and cuDNN |

On Apple silicon, build from the repository root with the desired feature.

```sh
cargo build --locked --release -p epicradle --features voice-metal
target/release/epicradle voice models
```

On Linux, install ALSA development headers for microphone capture and `aplay` for playback (`libasound2-dev` and `alsa-utils` on Debian and Ubuntu). Extract the matching [ONNX Runtime archive](https://github.com/microsoft/onnxruntime/releases/tag/v1.32.0) and point the linker and loader at its library directory. Keep the provider libraries together. Substitute `voice-cuda` for NVIDIA.

```sh
export ORT_LIB_PATH=/opt/onnxruntime/lib
export ORT_PREFER_DYNAMIC_LINK=1
export LD_LIBRARY_PATH="$ORT_LIB_PATH${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
cargo build --locked --release -p epicradle --features voice-onnx
target/release/epicradle voice models
```

Keep the runtime on the library search path when launching epiCradle. See [voice settings](../docs/GUIDE.md#terminal-dictation-and-spoken-summaries) for model formats and permissions. Epichord also supports Windows. epiCradle currently requires Unix filesystem operations and local sockets, so Windows users need a Linux environment such as WSL2 with audio configured.
