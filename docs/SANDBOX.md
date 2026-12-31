# Toolchain caches and sandbox permissions

See [Bring your own sandbox](PROVIDERS.md) for local launcher selection, SRT network controls and the external provider protocol.

## Check native isolation

For a quick check of the selected launcher, run `epicradle sandbox doctor`. For a full report, including storage and policy, run `epicradle doctor --require-sandbox --json`. Neither command needs a model or saved provider keys.

Run the full check as the user who will run epiCradle, in the same terminal, service or container. Check both the exit status and `sandbox_ready`. Doctor launches fixed commands in a temporary workspace, checks that a file can be written and then verifies that read-only mode protects it. The JSON field `sandbox_checks` reports `launch`, `workspace_write` and `read_only` in order. A failed check is `false`. Checks that could not run are `null`. Network isolation and cache permissions need separate tests.

| Result | Next step |
| --- | --- |
| macOS Seatbelt reports `Operation not permitted` | Retry in a native terminal session under the same account. If only a parent application or service fails, investigate its restrictions. A second failure leaves isolation unverified. |
| Linux cannot start bubblewrap | Install `bubblewrap` at `/usr/bin/bwrap` and check whether the host permits the required namespaces for that user. A container may restrict nested namespaces. |
| The launcher starts but a file check fails | Stop command execution and retain the doctor output for diagnosis. Check the same binary on a supported native host. |

Keep strict enforcement enabled. If the host cannot provide isolation, run epiCradle in a separate environment that passes the checks. For an untrusted project, use a disposable VM with a copy of the project and no personal files or credentials.

The native sandbox limits writes and can deny networking. Native shell and direct executable launches reject domain filters. The optional SRT adapter can limit network-enabled commands to specific hosts. Shell commands can read beyond the workspace, subject to host permissions and selected credential masks. File-tool read grants are separate. Doctor does not test network isolation, resource limits or the behavior of external MCP servers. See [deployment checks](OPERATIONS.md#deployment-acceptance) for the separate network and cache tests.

## Experimental OpenShell worker check

`epicradle sandbox openshell` tests a disposable worker with a fixed scratch-file exercise. It does not change how epiCradle runs chat commands, tasks or hooks. Continue to use [strict doctor](#check-native-isolation) for native isolation.

Preview the policy without installing anything. To validate it offline with the [OpenShell CLI](https://docs.nvidia.com/openshell/latest/about/installation), pass the absolute path of a trusted installation. The offline check has been tested with OpenShell 0.1.13.

```sh
epicradle sandbox openshell
openshell_bin="$(command -v openshell)"
epicradle sandbox openshell --check --executable "$openshell_bin"
```

For a live trial, use a registered test gateway and a reviewed Linux image containing `/bin/sh`. Set `GATEWAY` to the gateway name and `IMAGE` to the full registry path with an immutable digest, such as `registry.example.com/team/image@sha256:<64 lowercase hex digits>`. Verify the gateway's compute driver, effective policy and resource controls independently. The gateway may charge for compute or pull the selected image.

```sh
epicradle sandbox openshell --gateway "$GATEWAY" --image "$IMAGE"
```

Inspect the JSON preview. The command below starts the trial. Each run gets a new worker name and label.

```sh
epicradle sandbox openshell --gateway "$GATEWAY" --image "$IMAGE" --executable "$openshell_bin" --run
```

To run a command from the pinned image, append its executable and arguments after `--`. Preview first. The worker can see the command arguments, so keep secrets out of them. Put required tools and inputs in the image under a path readable by the policy. The checkout stays on the host. There is no automatic delegation, file upload or patch import.

```sh
epicradle sandbox openshell --gateway "$GATEWAY" --image "$IMAGE" -- /usr/bin/check-project
epicradle sandbox openshell --gateway "$GATEWAY" --image "$IMAGE" --executable "$openshell_bin" --run -- /usr/bin/check-project
```

For a custom command, a successful run prints JSON with the worker name, bounded CLI stdout and removal confirmation. The fixed fixture marker is required only when no command is supplied.

epiCradle runs the local OpenShell CLI in a temporary directory. It passes the home directory, executable search path and XDG config and data locations for gateway discovery. The request includes no project files, host mounts, API keys or provider attachments. It requests mandatory Landlock enforcement, no network rules, one CPU and 1 GiB of memory. See the [OpenShell policy schema](https://docs.nvidia.com/openshell/latest/how-it-works/policies/schema).

Success requires offline validation, a successful worker exit, the expected result for a fixture run and an empty list for that worker's label. After a successful worker launch epiCradle also checks for removal if the expected output is missing, then reports the missing result. A failed request is never replayed locally. On interruption, timeout or connection loss, use the printed name to check the worker in the [gateway](https://docs.nvidia.com/openshell/latest/how-it-works/sandboxes/overview). A local timeout cannot guarantee remote cleanup. This trial does not certify VM isolation, resource enforcement or network denial.

## Configure project access

Use `epicradle sandbox` on the machine that runs your commands. Start by previewing the current workspace. The preview shows which filenames matched, the existing cache directories and which proposed writes pass trust and Cedar checks.

```sh
epicradle sandbox suggest
epicradle sandbox presets rust
epicradle sandbox allow rust --project
epicradle sandbox list
```

## Automatic selection

When you grant workspace trust, epiCradle scans the workspace, including nested projects, and saves matching built-in names in the local trust record. For example, `Cargo.toml` and `web/package.json` select `rust` and `node`. The scan leaves the repository untouched. An incomplete scan selects nothing. Opening a trusted project again preserves the snapshot, even when manifests change. Projects trusted before this feature have no automatic selection until you revoke and grant trust again.

Use `epicradle sandbox list --json` to compare `auto_presets` with the effective `roots`. Automatic selections follow the same directory and Cedar checks as explicit project presets. Revoking trust or changing a trust-sensitive file suspends project access.

- Set `"sandbox": {"auto_presets": false}` in the global or project config to disable automatic selection. A project cannot override a global opt-out. If disabled globally at approval time, epiCradle skips the scan.
- Use `epicradle sandbox remove rust --project` to exclude an automatic selection. epiCradle records it in `sandbox.excluded_presets`. You can also set this list globally. Explicit grants still apply. Running `epicradle sandbox allow rust --project` clears the project exclusion and explicitly selects Rust.

To add presets after trust, review the suggestions and choose **one** way to save them.

```sh
# Pin the names you reviewed
epicradle sandbox allow rust node python --project

# Or rescan now and save all detected names for this project
epicradle sandbox allow --detected --project
```

The second command takes a snapshot of **names**. A new manifest tomorrow cannot activate another preset. Cache directories are resolved again at launch, so a directory that appears later can become writable. Each preset covers the ecosystem, including other package managers with matching caches. For a single cache, use an explicit path such as `epicradle sandbox allow ~/.cargo/registry --project`.

## Retrying a blocked cache write

When a foreground shell command reports a permission error for one recognized cache, epiCradle can ask you to allow that folder and retry the command once. The prompt identifies the directory, the command and its working directory. Review any changes the first attempt may already have made. Denying access leaves the original failure in the chat.

The usual folder choices apply for this turn, this chat or all chats in this workspace. A folder grant also permits file tools to read the folder. To allow command writes alone, decline the prompt and use `epicradle sandbox allow <folder> --project`. Omit `--project` for all workspaces. Command approval is separate and may be requested again.

epiCradle only offers a retry in an interactive, trusted workspace with an enforced sandbox and a clean chat. It checks the command, cache preset and folder against policy. Complex commands, timeouts, recognized network failures and ambiguous cache matches receive no automatic retry. An error message alone never grants access.

## Scope and rollback

| Goal | Command | Where epiCradle stores it |
| --- | --- | --- |
| Allow NuGet caches for one trusted workspace | `epicradle sandbox allow dotnet --project` | `<workspace>/.epicradle/config.json` |
| Allow Go and Zig caches in every workspace using this data directory | `epicradle sandbox allow go zig` | `<data_dir>/config.json`, usually `~/.epicradle/config.json` |
| Let file tools read a shared directory | `epicradle sandbox allow ~/work/shared --read-only --project` | Project file under `read_roots` |
| Stop selecting a preset | `epicradle sandbox remove dotnet --project` | Removes that name in the selected scope |
| Check the effective permissions for a new chat | `epicradle sandbox list --json` | Includes active roots, persistent grants, problems, trust and Cedar decisions |

Repository settings are inactive until you trust the project. Review changes before renewing trust. The CLI preserves existing trust for its own exact settings edit. A hand edit to a trusted project file requires review again. Running chats pick up new settings on their next command. Restart an existing process to change its access.

Cache writes can change code consumed by other builds. Use separate caches for unrelated trust domains. Cache permissions leave command approval, networking, and file-tool reads independent. A recurring command can have its own [approval rule](GUIDE.md#cache-access-and-file-reads-epicradle-sandbox). Removing a preset leaves other matching permissions in effect. Android and JVM share Gradle directories, and JVM and Clojure share Maven artifacts.

**Upgrading existing settings.** The Node preset now selects the pnpm store, the Go preset selects the module cache under `pkg/mod`, and SwiftPM selects its cache directories. Older versions also selected their parent directories. Run `epicradle sandbox list` to review the narrower access. Existing explicit folder settings are unchanged.

## Cache and config reference

These are common candidates on Linux and macOS. **The config column is for reference only.** epiCradle does not parse these files for cache paths or include them in a preset. Run `epicradle sandbox presets <name>` for the full list of variables, defaults, filename matches and tradeoffs. Paths below the home directory start with `~/`. Paths such as `local.properties` are project files.

| Preset | Common writable cache candidates | Settings to check when paths differ |
| --- | --- | --- |
| `rust` | [Cargo](https://doc.rust-lang.org/cargo/guide/cargo-home.html) `$CARGO_HOME/{registry,git}`, default `~/.cargo/{registry,git}` | `~/.cargo/config.toml`, `$CARGO_HOME/config.toml` |
| `node` | npm `~/.npm`, Yarn `~/.cache/yarn` or `~/Library/Caches/Yarn`, pnpm `~/.local/share/pnpm/store` or `~/Library/pnpm/store`, Bun `~/.bun/install/cache` | `~/.npmrc`, `~/.yarnrc.yml`, `~/.config/pnpm/rc`, `~/.bunfig.toml` |
| `python` | `pip`, `uv` and `pypoetry` under `~/.cache` or `~/Library/Caches` | `~/.config/pip/pip.conf`, `~/.config/uv/uv.toml`, `~/.config/pypoetry/config.toml`, or pip and Poetry settings in `~/Library/Application Support` |
| `go` | `$GOMODCACHE`, `$GOPATH/pkg/mod` or `~/go/pkg/mod`, plus `$GOCACHE` or `go-build` under the cache directory | `~/.config/go/env`, `~/Library/Application Support/go/env` |
| `jvm` | Java, Kotlin and other JVM projects using `~/.gradle/{caches,wrapper/dists}` and `~/.m2/repository` | `~/.gradle/gradle.properties`, `~/.gradle/init.d`, `~/.m2/settings.xml` |
| `swift` | [SwiftPM](https://docs.swift.org/main/documentation/packagemanagerdocs/troubleshootingartifactbundles/) `org.swift.swiftpm` under `~/.cache` or `~/Library/Caches`, Xcode `~/Library/Developer/Xcode/DerivedData` | `~/.swiftpm/configuration`, `~/Library/org.swift.swiftpm/configuration` |
| `dotnet` | [NuGet](https://learn.microsoft.com/en-us/nuget/consume-packages/managing-the-global-packages-and-cache-folders) `~/.nuget/packages`, `~/.local/share/NuGet/{http-cache,v3-cache}`, `$NUGET_PACKAGES`, `$NUGET_HTTP_CACHE_PATH` | `~/.nuget/NuGet/NuGet.Config`, `~/.config/NuGet/NuGet.Config` |
| `cpp` | C and C++ with [ccache](https://ccache.dev/manual/latest.html) `~/.cache/ccache`, Conan `~/.conan2/p` or `~/.conan/data`, [vcpkg](https://learn.microsoft.com/en-us/vcpkg/consume/binary-caching-default) `~/.cache/vcpkg/archives` | `~/.config/ccache/ccache.conf`, `~/.conan2/global.conf`, `~/.conan2/profiles`, `vcpkg-configuration.json` |
| `ruby` | [RubyGems](https://guides.rubygems.org/environment-variables/) `~/.gem/specs`, `~/.cache/gem/specs`, `$GEM_HOME/cache`, [Bundler](https://bundler.io/v2.0/man/bundle-config.1.html) `~/.bundle/cache` | `~/.gemrc`, `~/.bundle/config` |
| `php` | [Composer](https://getcomposer.org/doc/06-config.md#cache-dir) `~/.cache/composer`, `~/Library/Caches/composer`, `~/.composer/cache` | `~/.config/composer/config.json`, `~/.composer/config.json` |
| `dart` | Dart and Flutter [pub](https://github.com/dart-lang/pub/blob/master/doc/cache_layout.md) `~/.pub-cache/{hosted,hosted-hashes,git,_temp}` or the same folders under `$PUB_CACHE` | `pubspec.yaml`, `~/.config/dart`, `~/.flutter_settings` |
| `android` | [Android](https://developer.android.com/tools/variables/) `~/.android/{cache,build-cache}` and Gradle caches and wrapper distributions | `local.properties`, `~/.gradle/gradle.properties`, `~/.android/avd` |
| `elixir` | Hex `~/.hex/packages`, [Mix](https://mix.hexdocs.pm/Mix.html) `~/.cache/mix/installs` and [Rebar3](https://rebar3.org/docs/configuration/dependencies/) `~/.cache/rebar3` | `~/.hex/hex.config`, `~/.mix/config.exs`, `~/.config/rebar3/rebar.config` |
| `haskell` | [Cabal](https://cabal.readthedocs.io/en/3.14/config.html) `~/.cache/cabal/packages`, `~/.local/state/cabal/store`, legacy `~/.cabal/{packages,store}`, [Stack](https://docs.haskellstack.org/en/latest/topics/stack_root/) `~/.stack/pantry` | `~/.config/cabal/config`, `~/.cabal/config`, `~/.stack/config.yaml` |
| `zig` | [Zig](https://ziglang.org/documentation/master/build.html) `$ZIG_GLOBAL_CACHE_DIR`, `~/.cache/zig`, `~/Library/Caches/zig` | `build.zig`, `build.zig.zon` |
| `deno` | [Deno](https://docs.deno.com/runtime/getting_started/installation/) `$DENO_DIR`, `~/.cache/deno`, `~/Library/Caches/deno` | `deno.json`, `deno.jsonc` |
| `r` | [renv](https://rstudio.github.io/renv/reference/paths.html) `$RENV_PATHS_CACHE`, `~/.cache/R/renv/cache`, `~/Library/Caches/org.R-project.R/R/renv/cache` | `~/.Rprofile`, `~/.Renviron`, `renv/settings.json` |
| `julia` | [Julia depot](https://docs.julialang.org/en/v1/base/constants/#Base.DEPOT_PATH) `~/.julia/{packages,artifacts,compiled,registries,clones,scratchspaces}` | `~/.julia/config/startup.jl`, `~/.julia/environments` |
| `scala` | sbt `~/.sbt/boot`, Ivy `~/.ivy2/cache`, [Coursier](https://get-coursier.io/docs/cache) `~/.cache/coursier/v1` or `~/Library/Caches/Coursier/v1` | `~/.sbt/1.0`, `~/.sbt/repositories`, `~/.ivy2/ivysettings.xml` |
| `clojure` | [Clojure CLI](https://clojure.org/reference/deps_edn) and Leiningen `~/.m2/repository`, `~/.gitlibs`, `~/.clojure/.cpcache` | `~/.clojure/deps.edn`, `~/.lein/profiles.clj` |
| `lua` | [LuaRocks](https://github.com/luarocks/luarocks/blob/main/src/luarocks/core/cfg.lua) `~/.cache/luarocks` | `~/.config/luarocks/config.lua`, `~/.luarocks/config.lua` |

### How epiCradle picks directories

- A preset groups candidates by cache. Within a group the first configured location variable wins, including supported XDG variables. Without an override epiCradle considers all listed defaults that exist. An invalid, relative or missing override never falls back to an unrelated default. Use an absolute first entry for `GOPATH` and `JULIA_DEPOT_PATH`. Later search entries grant no writes.
- The daemon's environment determines the paths at launch. epiCradle passes recognized cache variables to commands when their corresponding directories are approved. Custom variable names in settings can resolve a path without being exported to the child. Run previews with the service account and its environment.
- epiCradle skips absent directories, symlinked cache folders and protected paths. Built-ins also skip broad cache parents such as `~/.cache` and directories containing protected settings. For a first build, create only the needed directory yourself or bootstrap the toolchain in a trusted environment. Recheck with `epicradle sandbox list`. For a relocated cache, review the canonical directory and allow it explicitly.
- A preset may cover only part of a build. For example, `rust` leaves Cargo's top-level lock files, configuration, binaries and credentials outside its grant. If Cargo needs those locks, use a dedicated writable Cargo home for the project. Keep build outputs under the workspace when possible.
- epiCradle scans filenames up to 12 directory levels deep and 50,000 entries. It skips symlinks, hidden directories and common output and dependency trees such as `target`, `node_modules`, `vendor` and `build`. No package manager runs. Examples and fixtures can still match. An incomplete scan disables bulk selection. Select individual names in that case.

## Define a team preset

Use the same structure in either config file. For example, this project selects a custom cache set alongside Rust and gives file tools access to a separate API directory.

```json
{
  "sandbox": {
    "custom_presets": {
      "assets": ["~/.cache/acme/shaders", "$ACME_BUILD_CACHE/textures"]
    },
    "presets": ["rust", "assets"],
    "write_roots": ["~/.cache/acme/index"],
    "read_roots": ["~/work/shared-api"]
  }
}
```

A definition alone grants nothing. Define and select the name in the same file. Use a lowercase letter first, followed by lowercase letters, digits, hyphens or underscores, up to 64 characters total. Built-in names are reserved. Automatic selection covers built-ins only. Use `epicradle sandbox presets assets --project` to inspect the definition. Use `epicradle sandbox allow assets --project` or `epicradle sandbox remove assets --project` to toggle it without losing the definition.

## Policy and diagnostics

`epicradle sandbox suggest --json` shows up to four examples per name in `matches`, the `incomplete` flag, and the existing directories in `candidates`. Its `roots` are the proposed project roots that pass current trust and policy checks in isolation. An untrusted project has no active preview roots. Use `epicradle sandbox list --json` to check the actual combination of global settings, trusted project settings and persistent grants. Both commands accept `--plan`.

Cedar receives `Action::"sandbox_write"` with the canonical folder as the resource, `context.sandbox_origin` and `context.sandbox_preset`. Custom names use the same fields. For example, to prevent a project setting from selecting the shared NuGet cache preset, put this rule in `<data_dir>/policy.cedar` and restart the service.

```cedar
@id("restrict-project-nuget")
forbid (principal, action == Action::"sandbox_write", resource)
when {
    context.sandbox_origin == "project" &&
    context.sandbox_preset == "dotnet"
};
```

A name-based rule controls that source. Explicit paths, other presets and broader parent directories can independently cover the same cache. Review the resolved paths and overlapping permissions when protecting a directory. A locked enterprise bundle controls which rules apply. See [Cedar configuration](GUIDE.md#your-own-policy-rules) and the [operations checklist](OPERATIONS.md).
