# Bring your own sandbox

epiCradle uses the native launcher by default. Choose another launcher when you start the CLI or daemon. This is an experimental extension point for trusted operators. An executable you select runs with your account’s privileges **before** it isolates a command. Review its code, dependencies and installation location, and use a trusted system PATH. Even a capabilities query runs the external handshake.

| Choice | Where the command runs | Network control |
| --- | --- | --- |
| `native` | Seatbelt on macOS or bubblewrap on Linux | Deny or allow |
| `srt` | Anthropic Sandbox Runtime on the same host | Deny or restrict to exact hosts |
| `external` | A trusted v1 launcher with the same workspace paths | Declared during startup |
| [OpenShell worker](SANDBOX.md#experimental-openshell-worker-check) | A separate disposable image on a gateway | Fixed policy with no network rules |

## Select a launcher

```sh
epicradle sandbox providers
epicradle sandbox capabilities
epicradle sandbox doctor
```

Capabilities describe what the launcher claims to support. Doctor checks that a process launches, a workspace write succeeds and read-only execution protects the same file. It cannot establish the trustworthiness of a provider or verify network isolation. Run the [deployment checks](OPERATIONS.md#deployment-acceptance) on each host.

Selection lasts for one process. Repeat the flags on each invocation or use a trusted shell function. Set them on the daemon when using a remote client. epiCradle rejects provider selection with `--attach`. Project settings, skills and model messages cannot select the host launcher. Keep the executable and its dependencies outside every checkout and writable cache. Supply an absolute executable path.

### Anthropic Sandbox Runtime

Install [SRT](https://github.com/anthropics/sandbox-runtime) separately. The adapter targets 0.0.84 and uses Bash process substitution to pass a per-command settings file without taking over stdin. Review the path returned by `command -v srt` before using it.

```sh
srt_bin="$(command -v srt)"
epicradle --sandbox srt --sandbox-executable "$srt_bin" sandbox doctor
epicradle --sandbox srt --sandbox-executable "$srt_bin" --sandbox-domain registry.npmjs.org --plan
```

Network access stays disabled by default. Repeat `--sandbox-domain` for each permitted hostname. This sets a ceiling on commands that already have network permission. An offline command stays offline. Wildcards, ports and paths are rejected. SRT receives epiCradle’s write roots, protected paths and credential masks. Its own platform defaults and mandatory restrictions also apply. epiCradle supplies the whole policy, so review any restrictions you normally keep in your personal SRT settings before switching. Paths that could be interpreted as glob or expansion syntax are rejected.

### External executable

The [Python example](../examples/sandbox-provider/provider.py) implements an offline-only launcher using a sibling SRT executable. It requires Python 3.9 or newer at `/usr/bin/python3`. Copy it into a **new directory outside the checkout** with a trusted SRT link.

```sh
provider_dir="$(mktemp -d)"
install -m 755 examples/sandbox-provider/provider.py "$provider_dir/provider"
ln -s "$(command -v srt)" "$provider_dir/srt"
epicradle --sandbox external --sandbox-executable "$provider_dir/provider" sandbox capabilities
epicradle --sandbox external --sandbox-executable "$provider_dir/provider" sandbox doctor
```

After the checks pass, use the same flags with your usual command. Normal sessions using SRT or an external launcher run the disposable probe at startup. A provider must support both workspace modes and offline operation to pass. Failure stops startup. There is no automatic retry with another launcher.

## What the launcher controls

The common command builder covers shell tools, background shell jobs, project tasks, command hooks, sandboxed language servers, sandboxed stdio MCP servers and sandboxed ACP clients. epiCradle resolves paths and applies its ordinary trust, approval and policy checks. The launcher must enforce the complete request. A launcher cannot opt a command into full host access.

A sandboxed MCP server fails to launch when isolation is unavailable. File tools, model API requests, the daemon itself and explicitly unsandboxed services have separate controls. Network rules here do not limit those paths. Custom process environment overrides are rejected for SRT and external launchers, except the built-in `MUST_AGENT` task marker. This includes sandboxed MCP servers with an explicit environment. Use a provider that supports your workflow and keep strict checks enabled.

## Implement protocol v1

A provider is a trusted executable. It must work from an arbitrary working directory without loading code or configuration from that directory. Preserve the caller’s process group and never detach a workload. The v1 interface assumes a shared local filesystem. Remote workers need their own workspace transfer, cancellation and cleanup protocol.

### Capability handshake

epiCradle starts `provider --epicradle-sandbox-v1` in `/` with a reduced environment, writes one JSON-RPC request to stdin and closes it.

```json
{"jsonrpc":"2.0","id":1,"method":"sandbox.capabilities","params":{"version":1}}
```

Write one JSON response to stdout and exit successfully within five seconds. The maximum accepted response is 16 KiB. Return all six booleans and no extra fields. Send diagnostics only to stderr.

```json
{"jsonrpc":"2.0","id":1,"result":{"version":1,"capabilities":{"read_only":true,"workspace_write":true,"extra_write_roots":true,"deny_network":true,"unrestricted_network":false,"domain_filter":false}}}
```

### Launch

For each command, epiCradle starts a separate process with these arguments.

```text
provider --epicradle-exec-v1 POLICY_JSON -- PROGRAM ARG...
```

The policy is one argument. The following abbreviated example omits most protected paths.

```json
{
  "version": 1,
  "workspace": "/work/app",
  "cwd": "/work/app/src",
  "mode": "read_only",
  "strict": true,
  "egress": {"allow_network": false, "allowed_domains": []},
  "filesystem": {
    "allow_write": [],
    "deny_write": [],
    "deny_read": ["/home/user/.ssh"]
  }
}
```

- Use the supplied working directory. Preserve argument boundaries, stdin, stdout, stderr and exit status. Shell launches already supply `/bin/sh -c`. Never concatenate arguments or evaluate them a second time.
- Deny writes outside `allow_write`. Honor every denial, including through symlinks and beneath writable roots. A read-only task may still have an explicitly authorized state directory.
- Deny all network traffic when `allow_network` is false. When true, an empty host list means unrestricted networking. Otherwise enforce the supplied hosts and reject unsupported patterns.
- Reject unknown versions, malformed requests and unsupported policies before running the program, even if `strict` is false. Never replay a failed command. epiCradle manages the process group, output limits and timeouts.
- Keep secrets out of argument lists. Policy and command arguments may be visible to local process inspection.

### Rust hosts and tests

Implement `epicradle_sandbox::runner::provider::SandboxProvider` and call `provider::install` before the first backend lookup or kernel creation. The selection is immutable for the life of the process. The CLI uses the same interface. See [provider tests](../crates/epicradle-sandbox/tests/providers.rs) and [CLI checks](../crates/epicradle/tests/sandbox_providers.rs).

```sh
cargo test --locked -p epicradle-sandbox --test providers
cargo test --locked -p epicradle --test sandbox_providers --test openshell
```

These tests use recording fixtures. Before distributing a launcher, verify real filesystem denial, network denial, process-tree cancellation, stdin forwarding, credential masks and stdout framing on each supported OS. Contributions and new provider examples are welcome.
