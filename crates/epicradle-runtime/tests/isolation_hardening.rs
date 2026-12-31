#![allow(clippy::disallowed_methods)] // the control cases spawn with std on purpose
//! F1: child processes must not inherit descriptors the parent forgot to mark close-on-exec.
//!
//! On macOS std and mio set close-on-exec in a second step, so another thread can spawn a child
//! inside the gap. These tests recreate the leaked descriptor directly by clearing `FD_CLOEXEC`.

#![cfg(unix)]

use std::{
    io::Read,
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::net::UnixListener,
    },
    process::Stdio,
    time::Duration,
};

use epicradle_sandbox::EgressPolicy;
use epicradle_sandbox::runner::{SandboxBackend, SandboxError, SandboxMode, run_sandboxed_shell};
use epicradle_types::process::{command, std_command};
use nix::fcntl::{FcntlArg, FdFlag, fcntl};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn leak(fd: &impl AsFd) {
    fcntl(fd, FcntlArg::F_SETFD(FdFlag::empty())).expect("clear FD_CLOEXEC");
}

/// Prints `open` or `closed` for the descriptor number given as `$0`.
const PROBE: &str = r#"if [ -e "/dev/fd/$0" ]; then echo open; else echo closed; fi"#;

fn listener() -> (tempfile::TempDir, UnixListener) {
    let dir = tempfile::tempdir().unwrap();
    let listener = UnixListener::bind(dir.path().join("s")).unwrap();
    leak(&listener);
    (dir, listener)
}

#[test]
fn control_plain_std_spawn_inherits_a_leaked_descriptor() {
    let (_dir, listener) = listener();
    let out = std::process::Command::new("/bin/sh")
        .args(["-c", PROBE])
        .arg(listener.as_raw_fd().to_string())
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "open");
}

#[test]
fn std_command_closes_leaked_sockets() {
    let (_dir, listener) = listener();
    let out = std_command("/bin/sh")
        .args(["-c", PROBE])
        .arg(listener.as_raw_fd().to_string())
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "closed");
}

#[tokio::test]
async fn tokio_command_closes_leaked_sockets() {
    let (_dir, listener) = listener();
    let out = command("/bin/sh")
        .args(["-c", PROBE])
        .arg(listener.as_raw_fd().to_string())
        .output()
        .await
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "closed");
}

#[tokio::test]
async fn spawned_programs_keep_working_arguments_environment_and_stdio() {
    let mut child = command("/bin/sh")
        .args([
            "-c",
            r#"read line; echo "$line:$0:$1:$EPICRADLE_X:$(pwd)""#,
            "a b",
            "$c",
        ])
        .env("EPICRADLE_X", "env")
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"in\n").await.unwrap();
    drop(stdin);
    let mut out = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut out)
        .await
        .unwrap();
    assert_eq!(out.trim(), "in:a b:$c:env:/");
    assert!(child.wait().await.unwrap().success());
}

/// The prologue shell must not run code from the environment before it closes descriptors.
#[tokio::test]
async fn the_prologue_shell_runs_no_code_from_the_environment() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("sourced");
    let startup = dir.path().join("startup.sh");
    std::fs::write(&startup, format!("touch '{}'\n", marker.display())).unwrap();
    let out = command("/bin/echo")
        .arg("ran")
        .env("BASH_ENV", &startup)
        .env("ENV", &startup)
        .env("BASH_FUNC_exec%%", "() { echo hijacked; }")
        .output()
        .await
        .unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ran");
    assert!(
        !marker.exists(),
        "the prologue shell sourced a startup file"
    );
}

#[tokio::test]
async fn a_missing_program_fails_instead_of_running_anything() {
    let status = command("epicradle-no-such-program-xyz")
        .stderr(Stdio::null())
        .status()
        .await
        .unwrap();
    assert_eq!(status.code(), Some(127));
}

/// A child holding another child's pipe write end would delay EOF for the reader.
#[tokio::test]
async fn a_leaked_pipe_write_end_does_not_delay_eof() {
    let (read, write) = nix::unistd::pipe().unwrap();
    leak(&write);
    let mut sleeper = command("/bin/sleep")
        .arg("30")
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    drop::<OwnedFd>(write);
    let mut reader = std::fs::File::from(read);
    let eof = tokio::task::spawn_blocking(move || {
        let mut buf = Vec::new();
        reader.read_to_end(&mut buf).map(|_| ())
    });
    tokio::time::timeout(Duration::from_secs(10), eof)
        .await
        .expect("read-to-end must see EOF while the sleeper is alive")
        .unwrap()
        .unwrap();
    sleeper.start_kill().unwrap();
}

#[tokio::test]
async fn sandboxed_shell_cannot_see_leaked_sockets() {
    let (_dir, listener) = listener();
    let workspace = tempfile::tempdir().unwrap();
    let fd = listener.as_raw_fd();
    let script = format!("if [ -e /dev/fd/{fd} ]; then echo open; else echo closed; fi");
    let out = match run_sandboxed_shell(
        workspace.path(),
        &script,
        SandboxMode::WorkspaceWrite,
        &EgressPolicy::deny_all(),
        Duration::from_secs(20),
    )
    .await
    {
        Ok(out) => out,
        Err(SandboxError::EnforcementFailed(why)) => {
            eprintln!("skipping: no OS sandbox here ({why})");
            return;
        }
        Err(err) => panic!("sandboxed shell failed: {err}"),
    };
    if out.backend == SandboxBackend::EnvScrubbedFallback {
        return;
    }
    assert_eq!(out.stdout.trim(), "closed", "stderr: {}", out.stderr);
}
