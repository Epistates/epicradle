//! OS-sandboxed bounded command runner with mandatory isolation.

pub mod openshell;
pub mod provider;
use provider::{LaunchRequest, active_provider};

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::egress::EgressPolicy;

use crate::seatbelt::generate_seatbelt_profile_with_roots;

/// Filesystem/process isolation level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxMode {
    /// Read-only filesystem access; writes denied.
    ReadOnly,
    /// Writes allowed strictly inside the workspace root and temporary directories.
    WorkspaceWrite,
    /// Full host access (env-scrubbed only).
    DangerFullAccess,
}

/// Available OS sandboxing substrate on the current host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxBackend {
    /// Apple Seatbelt via `/usr/bin/sandbox-exec`.
    MacOsSeatbelt,
    /// Linux `bubblewrap` (`bwrap`) / namespaces.
    LinuxBubblewrap,
    /// Anthropic Sandbox Runtime.
    Srt,
    /// Trusted operator-supplied sandbox provider.
    External,
    /// No OS isolation. Only available with explicit unrestricted access.
    EnvScrubbedFallback,
}

impl SandboxBackend {
    /// Identifies the installed executable for the [`SandboxBackend`].
    pub fn detect() -> Self {
        active_provider().backend()
    }

    fn native() -> Self {
        if cfg!(target_os = "macos") && Path::new("/usr/bin/sandbox-exec").is_file() {
            return Self::MacOsSeatbelt;
        }
        if cfg!(target_os = "linux") && Path::new("/usr/bin/bwrap").is_file() {
            return Self::LinuxBubblewrap;
        }
        Self::EnvScrubbedFallback
    }

    /// Human-readable label displayed in UI badges and `epicradle doctor`.
    pub const fn label(self) -> &'static str {
        match self {
            Self::MacOsSeatbelt => "Seatbelt (SBPL) + EnvScrub",
            Self::LinuxBubblewrap => "Bubblewrap + EnvScrub",
            Self::Srt => "Anthropic Sandbox Runtime",
            Self::External => "External sandbox provider",
            Self::EnvScrubbedFallback => "No OS sandbox",
        }
    }
}

/// Errors raised by [`run_sandboxed_shell`].
#[derive(Debug, Error)]
pub enum SandboxError {
    /// Subprocess spawn or I/O failure.
    #[error("sandbox process error: {0}")]
    Io(#[from] std::io::Error),
    /// Command exceeded its configured timeout.
    #[error("sandboxed command timed out after {0}s")]
    Timeout(u64),
    /// Strict sandbox mode refused to fail open when OS kernel enforcement could not apply.
    #[error("strict sandbox enforcement failed: {0}")]
    EnforcementFailed(String),
}

/// Output captured from executing a sandboxed command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxedOutput {
    /// Exit status code (`-1` if terminated by signal).
    pub exit_code: i32,
    /// Captured stdout bytes (UTF-8 lossy).
    pub stdout: String,
    /// Captured stderr bytes (UTF-8 lossy).
    pub stderr: String,
    /// Backend that attempted/executed the command.
    pub backend: SandboxBackend,
    /// True for isolated execution. False only for explicit unrestricted access.
    pub sandbox_applied: bool,
    /// True when the command was stopped at its timeout. `exit_code` is `-1` then, and
    /// `stdout` and `stderr` hold what the command wrote before it was stopped.
    pub timed_out: bool,
}

use crate::env::{PROTECTED_WORKSPACE_PATHS, SENSITIVE_HOME_LITERALS, SENSITIVE_HOME_SUBPATHS};

/// Native enforcement checks. A missing result means the check never ran.
#[derive(Debug, Default, Serialize)]
pub struct SandboxChecks {
    pub launch: Option<bool>,
    pub workspace_write: Option<bool>,
    pub read_only: Option<bool>,
}

impl SandboxChecks {
    /// Exercise the same strict launcher as shell commands, with disposable input.
    /// Stop on the first failure so later checks cannot report misleading results.
    pub async fn probe(&mut self) -> Result<(), SandboxError> {
        *self = Self::default();
        let root = tempfile::tempdir()?;
        let marker = root.path().join("marker");
        let policy = EgressPolicy::deny_all();
        for (stage, check, mode, command) in [
            (
                "launch",
                &mut self.launch,
                SandboxMode::ReadOnly,
                "printf ok",
            ),
            (
                "workspace write",
                &mut self.workspace_write,
                SandboxMode::WorkspaceWrite,
                "printf 'probe\n' > marker && printf ok",
            ),
            (
                "read-only",
                &mut self.read_only,
                SandboxMode::ReadOnly,
                "read -r value < marker && [ \"$value\" = probe ] || exit 2; if (printf changed > marker) 2>/dev/null; then exit 3; fi; printf ok",
            ),
        ] {
            *check = Some(false);
            let result = run_sandboxed_shell_with_strict(
                root.path(),
                command,
                mode,
                &policy,
                Duration::from_secs(5),
                true,
            )
            .await?;
            if !result.sandbox_applied
                || result.exit_code != 0
                || result.stdout != "ok"
                || (stage != "launch" && fs::read(&marker)? != b"probe\n")
            {
                let detail: String = result.stderr.trim().chars().take(300).collect();
                return Err(SandboxError::EnforcementFailed(format!(
                    "{stage} probe failed (exit {}) {}",
                    result.exit_code,
                    detail.escape_debug()
                )));
            }
            *check = Some(true);
        }
        Ok(())
    }
}

/// Check native enforcement without retaining individual diagnostic results.
pub async fn probe_sandbox() -> Result<(), SandboxError> {
    SandboxChecks::default().probe().await
}

/// Builds the argument vector passed to `/usr/bin/bwrap` for Linux Bubblewrap sandboxing.
#[must_use]
pub fn build_bwrap_args(
    workspace: &Path,
    mode: SandboxMode,
    allow_network: bool,
    command: &str,
) -> Vec<String> {
    let home = crate::env::home_dir();
    build_bwrap_args_with_home(workspace, home.as_deref(), mode, allow_network, command)
}

/// Builds the argument vector passed to `/usr/bin/bwrap`, masking sensitive credential paths
/// under an optional `home` directory with empty `--tmpfs` / `/dev/null` mounts.
#[must_use]
pub fn build_bwrap_args_with_home(
    workspace: &Path,
    home: Option<&Path>,
    mode: SandboxMode,
    allow_network: bool,
    command: &str,
) -> Vec<String> {
    build_bwrap_args_with_roots(workspace, home, mode, allow_network, command, &[])
}

/// Like [`build_bwrap_args_with_home`], with more folders a command may write to. Each gets the
/// protections the workspace has. Roots apply in every mode: in [`SandboxMode::ReadOnly`] they
/// are the only places that stay writable.
#[must_use]
pub fn build_bwrap_args_with_roots(
    workspace: &Path,
    home: Option<&Path>,
    mode: SandboxMode,
    allow_network: bool,
    command: &str,
    extra_write_roots: &[PathBuf],
) -> Vec<String> {
    build_bwrap_args_for(
        workspace,
        workspace,
        home,
        mode,
        allow_network,
        Launch::Shell(command),
        extra_write_roots,
    )
}

fn build_bwrap_args_for(
    workspace: &Path,
    cwd: &Path,
    home: Option<&Path>,
    mode: SandboxMode,
    allow_network: bool,
    launch: Launch<'_>,
    extra_write_roots: &[PathBuf],
) -> Vec<String> {
    let ws = workspace.to_string_lossy().into_owned();
    let mut args = vec![
        "--die-with-parent".into(),
        "--new-session".into(),
        "--unshare-pid".into(),
        "--unshare-ipc".into(),
        "--unshare-uts".into(),
        "--cap-drop".into(),
        "ALL".into(),
        "--ro-bind".into(),
        "/".into(),
        "/".into(),
        "--dev".into(),
        "/dev".into(),
        "--proc".into(),
        "/proc".into(),
        "--tmpfs".into(),
        "/tmp".into(),
    ];
    if mode == SandboxMode::WorkspaceWrite || workspace.starts_with("/tmp") {
        args.push(
            if mode == SandboxMode::WorkspaceWrite {
                "--bind"
            } else {
                "--ro-bind"
            }
            .into(),
        );
        args.push(ws.clone());
        args.push(ws.clone());
    }
    // Make every writable mount first, then overlay the protections. A nested mount
    // must never replace a read-only bind added for an earlier root.
    for root in extra_write_roots {
        let path = root.to_string_lossy().into_owned();
        args.extend(["--bind".into(), path.clone(), path]);
    }
    let workspace_write = (mode == SandboxMode::WorkspaceWrite).then_some(workspace);
    for root in workspace_write
        .into_iter()
        .chain(extra_write_roots.iter().map(PathBuf::as_path))
    {
        let protected_paths = PROTECTED_WORKSPACE_PATHS
            .iter()
            .map(|rel| root.join(rel))
            .chain(crate::env::root_write_protected(root, home));
        for protected in protected_paths {
            if protected.exists() {
                let path = protected.to_string_lossy().into_owned();
                args.extend(["--ro-bind".into(), path.clone(), path]);
            }
        }
    }
    if let Some(home_dir) = home {
        for rel in SENSITIVE_HOME_SUBPATHS {
            let candidate = home_dir.join(rel);
            if candidate.is_dir() && !workspace.starts_with(&candidate) {
                args.push("--tmpfs".into());
                args.push(candidate.to_string_lossy().into_owned());
            }
        }
        for candidate in SENSITIVE_HOME_LITERALS
            .iter()
            .map(|rel| home_dir.join(rel))
            .chain(crate::env::cargo_credentials(home))
        {
            if candidate.is_file() && !workspace.starts_with(&candidate) {
                args.push("--ro-bind".into());
                args.push("/dev/null".into());
                args.push(candidate.to_string_lossy().into_owned());
            }
        }
    }
    args.push("--chdir".into());
    args.push(cwd.to_string_lossy().into_owned());
    if !allow_network {
        args.push("--unshare-net".into());
    }
    args.push("--".into());
    args.extend(launch.argv());
    args
}

/// What a sandboxed process runs: a command line for `/bin/sh -c`, or a program with its
/// arguments exactly as given (no shell between, so no value can become shell syntax).
#[derive(Debug, Clone, Copy)]
pub enum Launch<'a> {
    /// `/bin/sh -c <command>`.
    Shell(&'a str),
    /// `program arg...`, looked up on `PATH`.
    Argv {
        /// Program name or path.
        program: &'a str,
        /// Its arguments.
        args: &'a [String],
    },
}

impl Launch<'_> {
    fn argv(&self) -> Vec<String> {
        match self {
            Self::Shell(command) => vec!["/bin/sh".into(), "-c".into(), (*command).to_owned()],
            Self::Argv { program, args } => {
                let mut out = vec![(*program).to_owned()];
                out.extend(args.iter().cloned());
                out
            }
        }
    }
}

/// Executes `command` under `mode`, `egress`, and credential-scrubbed environment variables.
pub async fn run_sandboxed_shell(
    workspace: &Path,
    command: &str,
    mode: SandboxMode,
    egress: &EgressPolicy,
    timeout: Duration,
) -> Result<SandboxedOutput, SandboxError> {
    run_sandboxed_shell_with_strict(workspace, command, mode, egress, timeout, false).await
}

/// Executes `command` under `mode`, `egress`, and credential-scrubbed environment variables,
/// failing closed with [`SandboxError::EnforcementFailed`] when `strict_sandbox == true` and
/// OS kernel sandboxing cannot be applied.
pub async fn run_sandboxed_shell_with_strict(
    workspace: &Path,
    command: &str,
    mode: SandboxMode,
    egress: &EgressPolicy,
    timeout: Duration,
    strict_sandbox: bool,
) -> Result<SandboxedOutput, SandboxError> {
    run_sandboxed_shell_with_input(
        workspace,
        command,
        mode,
        egress,
        timeout,
        strict_sandbox,
        None,
    )
    .await
}

/// Executes `command` under `mode`, `egress`, credential-scrubbed environment variables, and an
/// optional `stdin_payload` (used by `c8` hooks to receive JSON payloads on stdin).
pub async fn run_sandboxed_shell_with_input(
    workspace: &Path,
    command: &str,
    mode: SandboxMode,
    egress: &EgressPolicy,
    timeout: Duration,
    strict_sandbox: bool,
    stdin_payload: Option<&[u8]>,
) -> Result<SandboxedOutput, SandboxError> {
    let out = run_sandboxed_capture(
        workspace,
        command,
        mode,
        egress,
        timeout,
        strict_sandbox,
        stdin_payload,
        &[],
    )
    .await?;
    if out.timed_out {
        return Err(SandboxError::Timeout(timeout.as_secs()));
    }
    Ok(out)
}

/// Like [`run_sandboxed_shell_with_strict`], but a command that runs past `timeout` is stopped
/// (its whole process group is killed) and returned as a [`SandboxedOutput`] with `timed_out` set
/// and the output it wrote so far, instead of an error that discards that output.
pub async fn run_sandboxed_shell_keeping_partial(
    workspace: &Path,
    command: &str,
    mode: SandboxMode,
    egress: &EgressPolicy,
    timeout: Duration,
    strict_sandbox: bool,
) -> Result<SandboxedOutput, SandboxError> {
    run_sandboxed_shell_keeping_partial_with_roots(
        workspace,
        command,
        mode,
        egress,
        timeout,
        strict_sandbox,
        &[],
    )
    .await
}

/// Like [`run_sandboxed_shell_keeping_partial`], with more folders the command may write to.
pub async fn run_sandboxed_shell_keeping_partial_with_roots(
    workspace: &Path,
    command: &str,
    mode: SandboxMode,
    egress: &EgressPolicy,
    timeout: Duration,
    strict_sandbox: bool,
    extra_write_roots: &[PathBuf],
) -> Result<SandboxedOutput, SandboxError> {
    run_sandboxed_capture(
        workspace,
        command,
        mode,
        egress,
        timeout,
        strict_sandbox,
        None,
        extra_write_roots,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_sandboxed_capture(
    workspace: &Path,
    command: &str,
    mode: SandboxMode,
    egress: &EgressPolicy,
    timeout: Duration,
    strict_sandbox: bool,
    stdin_payload: Option<&[u8]>,
    extra_write_roots: &[PathBuf],
) -> Result<SandboxedOutput, SandboxError> {
    let (mut cmd, backend) = shell_command_with_roots(
        workspace,
        command,
        mode,
        egress,
        strict_sandbox,
        extra_write_roots,
    )?;
    let out = bounded_output(&mut cmd, timeout, stdin_payload).await?;
    if let Some(status) = out.status
        && ((backend == SandboxBackend::MacOsSeatbelt
            && status.code() == Some(71)
            && out.stderr.starts_with(b"sandbox-exec: sandbox_apply:"))
            || (backend == SandboxBackend::LinuxBubblewrap
                && !status.success()
                && out.stderr.starts_with(b"bwrap:")))
    {
        return Err(SandboxError::EnforcementFailed(
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ));
    }
    Ok(SandboxedOutput {
        exit_code: out.status.and_then(|s| s.code()).unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        backend,
        sandbox_applied: mode != SandboxMode::DangerFullAccess,
        timed_out: out.status.is_none(),
    })
}

/// One program run, as [`run_sandboxed_argv`] takes it.
#[derive(Debug, Clone)]
pub struct ArgvRun<'a> {
    /// The workspace root: what the sandbox is scoped to.
    pub workspace: &'a Path,
    /// Where the program starts. Inside `workspace`.
    pub cwd: &'a Path,
    /// Program name or path, looked up on `PATH`.
    pub program: &'a str,
    /// Its arguments, passed as they are.
    pub args: &'a [String],
    /// Environment added to the minimal one (credential-looking names are dropped).
    pub env: &'a [(String, String)],
    /// Filesystem isolation.
    pub mode: SandboxMode,
    /// Network policy.
    pub egress: &'a EgressPolicy,
    /// Longest it may run.
    pub timeout: Duration,
    /// Fail closed when the OS sandbox cannot be applied.
    pub strict: bool,
    /// Folders that stay writable, in any mode (the workspace is not one of them in read-only mode).
    pub write_roots: &'a [PathBuf],
    /// Put both output streams on one pipe, in the order written (`stdout` holds both). When
    /// `false` they are kept apart, for a command whose standard output is data to parse.
    pub merge_streams: bool,
}

/// Runs a program in the OS sandbox with no shell between, so an argument cannot become shell
/// syntax. Standard input is closed, so a prompt fails instead of waiting. With
/// [`ArgvRun::merge_streams`] both output streams go to one pipe and come back in the order they
/// were written, in [`SandboxedOutput::stdout`] (`stderr` is empty). A run past its time is killed with its whole process group and returned
/// with `timed_out` set and what it wrote so far.
pub async fn run_sandboxed_argv(run: &ArgvRun<'_>) -> Result<SandboxedOutput, SandboxError> {
    let (mut cmd, backend) = sandboxed_command(
        run.workspace,
        run.cwd,
        Launch::Argv {
            program: run.program,
            args: run.args,
        },
        run.mode,
        run.egress,
        run.strict,
        run.write_roots,
        run.env,
    )?;
    if !run.merge_streams {
        let out = bounded_output(&mut cmd, run.timeout, None).await?;
        if let Some(status) = out.status
            && ((backend == SandboxBackend::MacOsSeatbelt
                && status.code() == Some(71)
                && out.stderr.starts_with(b"sandbox-exec: sandbox_apply:"))
                || (backend == SandboxBackend::LinuxBubblewrap
                    && !status.success()
                    && out.stderr.starts_with(b"bwrap:")))
        {
            return Err(SandboxError::EnforcementFailed(
                String::from_utf8_lossy(&out.stderr).into_owned(),
            ));
        }
        return Ok(SandboxedOutput {
            exit_code: out.status.and_then(|s| s.code()).unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            backend,
            sandbox_applied: run.mode != SandboxMode::DangerFullAccess,
            timed_out: out.status.is_none(),
        });
    }
    let (status, bytes) = merged_output(&mut cmd, run.timeout).await?;
    if let Some(status) = status
        && ((backend == SandboxBackend::MacOsSeatbelt
            && status.code() == Some(71)
            && bytes.starts_with(b"sandbox-exec: sandbox_apply:"))
            || (backend == SandboxBackend::LinuxBubblewrap
                && !status.success()
                && bytes.starts_with(b"bwrap:")))
    {
        return Err(SandboxError::EnforcementFailed(
            String::from_utf8_lossy(&bytes).into_owned(),
        ));
    }
    Ok(SandboxedOutput {
        exit_code: status.and_then(|s| s.code()).unwrap_or(-1),
        stdout: String::from_utf8_lossy(&bytes).into_owned(),
        stderr: String::new(),
        backend,
        sandbox_applied: run.mode != SandboxMode::DangerFullAccess,
        timed_out: status.is_none(),
    })
}

/// Runs `cmd` with stdin closed and stdout and stderr on one pipe, as `2>&1` would, keeping the
/// start and the end of what it wrote. `None` for the status means the time ran out.
async fn merged_output(
    cmd: &mut Command,
    timeout: Duration,
) -> Result<(Option<std::process::ExitStatus>, Vec<u8>), SandboxError> {
    let (reader, writer) = std::io::pipe()?;
    let writer_for_stderr = writer.try_clone()?;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::from(writer))
        .stderr(Stdio::from(writer_for_stderr));
    let mut child = cmd.spawn()?;
    // The command still holds the write ends. Let go of them, or the pipe never ends.
    cmd.stdout(Stdio::null()).stderr(Stdio::null());
    let group = ShellProcessGroup::for_child(&child);
    let receiver = tokio::net::unix::pipe::Receiver::from_owned_fd(reader.into())?;
    let kept = SharedRetained::default();
    let mut reader_task = tokio::spawn(drain(receiver, kept.clone()));
    let run = async move {
        let status = child.wait().await;
        // Descendants may still hold the pipe.
        drop(group);
        status
    };
    let status = match tokio::time::timeout(timeout, run).await {
        Ok(status) => Some(status?),
        Err(_) => None,
    };
    let grace = if status.is_some() {
        Duration::from_secs(30)
    } else {
        Duration::from_millis(300)
    };
    if tokio::time::timeout(grace, &mut reader_task).await.is_err() {
        reader_task.abort();
    }
    Ok((status, retained_bytes(&kept)))
}

/// Build the same OS-enforced command for foreground and managed background jobs.
/// Only explicit full access can run without an OS sandbox.
pub fn shell_command(
    workspace: &Path,
    command: &str,
    mode: SandboxMode,
    egress: &EgressPolicy,
    strict: bool,
) -> Result<(Command, SandboxBackend), SandboxError> {
    shell_command_with_roots(workspace, command, mode, egress, strict, &[])
}

/// Like [`shell_command`], with more folders the command may write to. Folders that do not
/// exist are left out.
pub fn shell_command_with_roots(
    workspace: &Path,
    command: &str,
    mode: SandboxMode,
    egress: &EgressPolicy,
    strict: bool,
    extra_write_roots: &[PathBuf],
) -> Result<(Command, SandboxBackend), SandboxError> {
    sandboxed_command(
        workspace,
        workspace,
        Launch::Shell(command),
        mode,
        egress,
        strict,
        extra_write_roots,
        &[],
    )
}

/// The OS-enforced command for any [`Launch`], started in `cwd` (inside `workspace`), with
/// `env` added to the minimal environment (credential-looking names are dropped).
#[allow(clippy::too_many_arguments)] // one launch: every field is a distinct fact
pub fn sandboxed_command(
    workspace: &Path,
    cwd: &Path,
    launch: Launch<'_>,
    mode: SandboxMode,
    egress: &EgressPolicy,
    strict: bool,
    extra_write_roots: &[PathBuf],
    env: &[(String, String)],
) -> Result<(Command, SandboxBackend), SandboxError> {
    let root = fs::canonicalize(workspace)?;
    let cwd = fs::canonicalize(cwd)?;
    if !cwd.starts_with(&root) {
        return Err(SandboxError::EnforcementFailed(format!(
            "working folder {} is outside the workspace",
            cwd.display()
        )));
    }
    let mut extra = Vec::new();
    for path in extra_write_roots {
        let canonical = fs::canonicalize(path)?;
        // Roots supplied by the runtime were already resolved and authorized. Do not
        // silently substitute another folder when a component changes before launch.
        let expected = path
            .strip_prefix(workspace)
            .map_or_else(|_| path.clone(), |relative| root.join(relative));
        if canonical != expected || !canonical.is_dir() || canonical.to_str().is_none() {
            return Err(SandboxError::EnforcementFailed(format!(
                "write root {} must be a canonical directory",
                path.display()
            )));
        }
        if !extra.contains(&canonical) {
            extra.push(canonical);
        }
    }
    extra.sort();
    let provider = active_provider();
    let request = LaunchRequest {
        workspace: &root,
        cwd: &cwd,
        launch,
        mode,
        egress,
        strict,
        write_roots: &extra,
    };
    let backend = provider::validate(provider, &request)?;
    if matches!(backend, SandboxBackend::Srt | SandboxBackend::External)
        && env.iter().any(|(key, _)| key != "MUST_AGENT")
    {
        return Err(SandboxError::EnforcementFailed(
            "custom process environment unsupported by this sandbox provider".into(),
        ));
    }
    let mut cmd = provider.command(&request)?;
    #[cfg(unix)]
    cmd.process_group(0);
    cmd.current_dir(cwd)
        .env_clear()
        .envs(crate::env::child_env())
        .envs(crate::access::cache_environment(&extra))
        .envs(
            env.iter()
                .filter(|(name, _)| !crate::env::is_sensitive_env_key(name))
                .map(|(name, value)| (name, value)),
        )
        .kill_on_drop(true);
    if let Some(cargo) = crate::env::custom_cargo_home(crate::env::home_dir().as_deref())
        && extra.iter().any(|path| path.starts_with(&cargo))
    {
        cmd.env("CARGO_HOME", cargo);
    }
    Ok((cmd, backend))
}

/// Own the process group of a child started by this module's shell command.
/// Drop immediately when the leader exits, or on task cancellation.
pub struct ShellProcessGroup {
    #[cfg(unix)]
    id: Option<rustix::process::Pid>,
}

impl ShellProcessGroup {
    pub fn for_child(child: &tokio::process::Child) -> Self {
        Self {
            #[cfg(unix)]
            id: child
                .id()
                .and_then(|id| rustix::process::Pid::from_raw(id as i32)),
        }
    }

    /// Request graceful termination without relying on an external utility.
    pub fn terminate(&self) {
        #[cfg(unix)]
        if let Some(id) = self.id {
            let _ = rustix::process::kill_process_group(id, rustix::process::Signal::TERM);
        }
    }
}

impl Drop for ShellProcessGroup {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(id) = self.id {
            let _ = rustix::process::kill_process_group(id, rustix::process::Signal::KILL);
        }
    }
}

/// Bytes kept from the start and from the end of one output stream. A stream longer than both
/// together keeps its start and its end and says how much lies between.
const KEEP_HEAD: usize = 512 * 1024;
const KEEP_TAIL: usize = 1536 * 1024;

/// The start and the end of what a command wrote to one stream.
#[derive(Default)]
struct Retained {
    head: Vec<u8>,
    tail: std::collections::VecDeque<u8>,
    dropped: u64,
}

impl Retained {
    fn push(&mut self, data: &[u8]) {
        let into_head = KEEP_HEAD.saturating_sub(self.head.len()).min(data.len());
        self.head.extend_from_slice(&data[..into_head]);
        let rest = &data[into_head..];
        self.tail.extend(rest);
        let excess = self.tail.len().saturating_sub(KEEP_TAIL);
        if excess > 0 {
            self.tail.drain(..excess);
            self.dropped += excess as u64;
        }
    }

    fn finish(&self) -> Vec<u8> {
        let mut out = self.head.clone();
        if self.dropped > 0 {
            out.extend_from_slice(
                format!(
                    "\n[... {} bytes omitted from the middle: the command wrote more than {} bytes ...]\n",
                    self.dropped,
                    KEEP_HEAD + KEEP_TAIL
                )
                .as_bytes(),
            );
        }
        out.extend(self.tail.iter());
        out
    }
}

type SharedRetained = std::sync::Arc<std::sync::Mutex<Retained>>;

async fn drain(
    mut pipe: impl tokio::io::AsyncRead + Unpin,
    kept: SharedRetained,
) -> std::io::Result<()> {
    use tokio::io::AsyncReadExt as _;
    let mut buf = vec![0u8; 8192];
    loop {
        let n = pipe.read(&mut buf).await?;
        if n == 0 {
            return Ok(());
        }
        kept.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(&buf[..n]);
    }
}

fn retained_bytes(kept: &SharedRetained) -> Vec<u8> {
    kept.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .finish()
}

/// What a bounded run produced. `status` is `None` when the run was stopped at its timeout.
struct Captured {
    status: Option<std::process::ExitStatus>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

async fn bounded_output(
    cmd: &mut Command,
    timeout: Duration,
    input: Option<&[u8]>,
) -> Result<Captured, SandboxError> {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    let group = ShellProcessGroup::for_child(&child);
    let mut stdin = child.stdin.take().expect("piped stdin");
    let out = child.stdout.take().expect("piped stdout");
    let err = child.stderr.take().expect("piped stderr");
    let out_kept = SharedRetained::default();
    let err_kept = SharedRetained::default();
    let mut readers = [
        tokio::spawn(drain(out, out_kept.clone())),
        tokio::spawn(drain(err, err_kept.clone())),
    ];
    // The future owns the child and its process group. When it is dropped at the timeout, the
    // whole group is killed.
    let run = async move {
        let write = async move {
            if let Some(bytes) = input {
                let _ = stdin.write_all(bytes).await;
            }
        };
        let wait = async move {
            let status = child.wait().await;
            // Descendants may still have a copy of the output pipes.
            drop(group);
            status
        };
        let ((), status) = tokio::join!(write, wait);
        status
    };
    let status = match tokio::time::timeout(timeout, run).await {
        Ok(status) => Some(status?),
        Err(_) => None,
    };
    // After a normal exit the pipes close at once. After a kill, give the readers a moment to
    // take what is left, then stop waiting for any process that escaped the group.
    let grace = if status.is_some() {
        Duration::from_secs(30)
    } else {
        Duration::from_millis(300)
    };
    let drained = tokio::time::timeout(grace, async {
        for reader in &mut readers {
            let _ = reader.await;
        }
    })
    .await;
    if drained.is_err() {
        for reader in &readers {
            reader.abort();
        }
    }
    Ok(Captured {
        status,
        stdout: retained_bytes(&out_kept),
        stderr: retained_bytes(&err_kept),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn drains_to_eof_keeping_the_start_and_the_end() {
        let mut data = vec![b'x'; 5 * 1024 * 1024];
        data[..5].copy_from_slice(b"first");
        let end = data.len();
        data[end - 4..].copy_from_slice(b"last");
        let mut input = &data[..];
        let kept = SharedRetained::default();
        drain(&mut input, kept.clone()).await.unwrap();
        assert_eq!(input.len(), 0);
        let output = retained_bytes(&kept);
        assert!(output.len() < KEEP_HEAD + KEEP_TAIL + 256);
        assert!(output.starts_with(b"first"));
        assert!(output.ends_with(b"last"));
        let text = String::from_utf8_lossy(&output);
        assert!(text.contains("bytes omitted from the middle"));
    }

    #[test]
    fn unsupported_domain_policy_never_becomes_unrestricted() {
        let root = tempfile::tempdir().unwrap();
        let policy = EgressPolicy::allow_domains(vec!["example.org".into()]);
        for mode in [
            SandboxMode::ReadOnly,
            SandboxMode::WorkspaceWrite,
            SandboxMode::DangerFullAccess,
        ] {
            for strict in [true, false] {
                for launch in [
                    Launch::Shell("true"),
                    Launch::Argv {
                        program: "true",
                        args: &[],
                    },
                ] {
                    let result = sandboxed_command(
                        root.path(),
                        root.path(),
                        launch,
                        mode,
                        &policy,
                        strict,
                        &[],
                        &[],
                    );
                    assert!(
                        matches!(result, Err(SandboxError::EnforcementFailed(ref reason))
                        if reason.contains("domain-restricted")),
                        "{result:?}"
                    );
                }
            }
        }
    }
}
