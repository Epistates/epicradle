//! Programs run without a shell: arguments stay arguments, both streams come back in order,
//! a read-only run can still write its own state folder, and the working folder stays inside
//! the workspace.

use std::path::PathBuf;
use std::time::Duration;

use epicradle_sandbox::{
    ArgvRun, EgressPolicy, Launch, SandboxError, SandboxMode, run_sandboxed_argv, sandboxed_command,
};

fn argv(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| (*w).to_owned()).collect()
}

/// CI runs this check explicitly on both native hosts. The control and denied
/// launches use the same executable, listener and filesystem policy.
#[tokio::test]
#[ignore = "requires a native OS sandbox and permission to bind a loopback listener"]
async fn loopback_egress_policy() {
    use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
    if let Ok(value) = std::env::var("EPICRADLE_TEST_LOOPBACK_PORT") {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, value.parse::<u16>().unwrap()));
        let connected = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).is_ok();
        println!("loopback_connected={connected}");
        return;
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let ws = tempfile::tempdir().unwrap();
    let root = ws.path().canonicalize().unwrap();
    let exe = root.join("probe");
    std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
    let env = [(
        "EPICRADLE_TEST_LOOPBACK_PORT".into(),
        listener.local_addr().unwrap().port().to_string(),
    )];
    for allow_network in [true, false] {
        let out = run_sandboxed_argv(&ArgvRun {
            workspace: &root,
            cwd: &root,
            program: exe.to_str().unwrap(),
            args: &argv(&[
                "--ignored",
                "--exact",
                "loopback_egress_policy",
                "--nocapture",
            ]),
            env: &env,
            mode: SandboxMode::ReadOnly,
            egress: &EgressPolicy {
                allow_network,
                allowed_domains: Vec::new(),
            },
            timeout: Duration::from_secs(10),
            strict: true,
            write_roots: &[],
            merge_streams: false,
        })
        .await
        .unwrap();
        assert!(out.sandbox_applied);
        assert_eq!(out.exit_code, 0, "{}", out.stderr);
        assert!(
            out.stdout
                .contains(&format!("loopback_connected={allow_network}")),
            "{out:?}"
        );
    }
}

async fn run(
    ws: &std::path::Path,
    mode: SandboxMode,
    roots: &[PathBuf],
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<epicradle_sandbox::SandboxedOutput, SandboxError> {
    let args = argv(args);
    // Full access runs with no OS sandbox (and so needs network allowed and no strict mode): it
    // tests the launcher itself anywhere, even inside another sandbox.
    let unsandboxed = mode == SandboxMode::DangerFullAccess;
    let egress = if unsandboxed {
        EgressPolicy {
            allow_network: true,
            allowed_domains: Vec::new(),
        }
    } else {
        EgressPolicy::deny_all()
    };
    run_sandboxed_argv(&ArgvRun {
        workspace: ws,
        cwd: ws,
        program,
        args: &args,
        env: &[("TASK_TEST_FLAG".into(), "on".into())],
        mode,
        egress: &egress,
        timeout,
        strict: !unsandboxed,
        write_roots: roots,
        merge_streams: true,
    })
    .await
}

#[tokio::test]
async fn arguments_are_not_shell_syntax_and_streams_keep_their_order() {
    let ws = tempfile::tempdir().unwrap();
    let result = run(
        ws.path(),
        SandboxMode::DangerFullAccess,
        &[],
        "/bin/sh",
        &[
            "-c",
            "echo out1; echo err1 >&2; echo out2; echo \"$0|$1|$TASK_TEST_FLAG\"",
            "a b; touch pwned",
            "$(touch pwned)",
        ],
        Duration::from_secs(20),
    )
    .await;
    let out = result.unwrap();
    assert_eq!(out.exit_code, 0, "{}", out.stdout);
    let lines: Vec<&str> = out.stdout.lines().collect();
    assert_eq!(
        lines,
        ["out1", "err1", "out2", "a b; touch pwned|$(touch pwned)|on"]
    );
    assert_eq!(out.stderr, "");
    assert!(!ws.path().join("pwned").exists());
}

#[tokio::test]
async fn a_read_only_run_cannot_write_the_workspace_but_can_write_its_state_folder() {
    let ws = tempfile::tempdir().unwrap();
    let state = ws.path().join(".state");
    std::fs::create_dir(&state).unwrap();
    let script = "if (echo x > blocked.txt) 2>/dev/null; then echo wrote-workspace; fi; echo y > .state/log && echo wrote-state";
    let result = run(
        ws.path(),
        SandboxMode::ReadOnly,
        std::slice::from_ref(&state),
        "/bin/sh",
        &["-c", script],
        Duration::from_secs(20),
    )
    .await;
    let out = result.unwrap();
    assert!(out.stdout.contains("wrote-state"), "{}", out.stdout);
    assert!(!out.stdout.contains("wrote-workspace"), "{}", out.stdout);
    assert!(!ws.path().join("blocked.txt").exists());
    assert!(state.join("log").exists());
}

#[tokio::test]
async fn a_run_that_outlasts_its_time_is_killed_and_keeps_what_it_wrote() {
    let ws = tempfile::tempdir().unwrap();
    let result = run(
        ws.path(),
        SandboxMode::DangerFullAccess,
        &[],
        "/bin/sh",
        &["-c", "echo started; sleep 30"],
        Duration::from_millis(800),
    )
    .await;
    let out = result.unwrap();
    assert!(out.timed_out);
    assert!(out.stdout.contains("started"), "{}", out.stdout);
}

#[tokio::test]
async fn standard_input_is_closed() {
    let ws = tempfile::tempdir().unwrap();
    let result = run(
        ws.path(),
        SandboxMode::DangerFullAccess,
        &[],
        "/bin/sh",
        &["-c", "if read -r line; then echo got; else echo eof; fi"],
        Duration::from_secs(20),
    )
    .await;
    assert_eq!(result.unwrap().stdout.trim(), "eof");
}

#[test]
fn the_working_folder_must_stay_inside_the_workspace() {
    let ws = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let egress = EgressPolicy::deny_all();
    let refused = sandboxed_command(
        ws.path(),
        outside.path(),
        Launch::Argv {
            program: "true",
            args: &[],
        },
        SandboxMode::ReadOnly,
        &egress,
        true,
        &[],
        &[],
    );
    assert!(matches!(refused, Err(SandboxError::EnforcementFailed(_))));
    std::fs::create_dir(ws.path().join("sub")).unwrap();
    assert!(
        sandboxed_command(
            ws.path(),
            &ws.path().join("sub"),
            Launch::Argv {
                program: "true",
                args: &[],
            },
            SandboxMode::ReadOnly,
            &egress,
            true,
            &[],
            &[],
        )
        .is_ok()
    );
}

#[test]
fn read_only_mode_keeps_its_state_roots_writable_in_both_backends() {
    let root = PathBuf::from("/work/ws/.state");
    let profile = epicradle_sandbox::seatbelt::generate_seatbelt_profile_with_roots(
        std::path::Path::new("/work/ws"),
        None,
        SandboxMode::ReadOnly,
        false,
        std::slice::from_ref(&root),
    );
    assert!(
        profile.contains("(allow file-write* (subpath \"/work/ws/.state\"))"),
        "{profile}"
    );
    assert!(
        !profile.contains("(allow file-write* (subpath \"/work/ws\"))"),
        "{profile}"
    );
    assert!(
        !profile.contains("/private/tmp"),
        "a read-only run gets no scratch space: {profile}"
    );

    let args = epicradle_sandbox::build_bwrap_args_with_roots(
        std::path::Path::new("/work/ws"),
        None,
        SandboxMode::ReadOnly,
        false,
        "true",
        std::slice::from_ref(&root),
    );
    let at = args
        .iter()
        .position(|a| a == "--bind")
        .expect("a writable root");
    assert_eq!(
        &args[at + 1..at + 3],
        ["/work/ws/.state", "/work/ws/.state"]
    );
    assert!(
        !args
            .windows(3)
            .any(|w| w == ["--bind", "/work/ws", "/work/ws"])
    );
}

#[tokio::test]
async fn separate_streams_keep_data_clean_of_diagnostics() {
    let ws = tempfile::tempdir().unwrap();
    let args = argv(&["-c", "echo '{\"ok\":true}'; echo warning >&2"]);
    let egress = EgressPolicy {
        allow_network: true,
        allowed_domains: Vec::new(),
    };
    let out = run_sandboxed_argv(&ArgvRun {
        workspace: ws.path(),
        cwd: ws.path(),
        program: "/bin/sh",
        args: &args,
        env: &[],
        mode: SandboxMode::DangerFullAccess,
        egress: &egress,
        timeout: Duration::from_secs(20),
        strict: false,
        write_roots: &[],
        merge_streams: false,
    })
    .await
    .unwrap();
    assert_eq!(out.stdout.trim(), "{\"ok\":true}");
    assert_eq!(out.stderr.trim(), "warning");
}

/// A read-only base keeps the native control meaningful even for fixtures in the system temp tree.
#[tokio::test]
#[ignore = "requires a native OS sandbox"]
async fn selected_cache_folder_is_writable_and_its_sibling_is_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let cargo = home.join(".cargo");
    for child in ["registry", "git"] {
        std::fs::create_dir_all(cargo.join(child)).unwrap();
    }
    for (allowed, denied) in [("registry", "git"), ("git", "registry")] {
        let settings = epicradle_types::SandboxSettings {
            write_roots: vec![format!("~/.cargo/{allowed}")],
            ..Default::default()
        };
        let roots = epicradle_sandbox::access::resolve(
            &[(epicradle_sandbox::access::Origin::Project, &settings)],
            Some(&home),
        )
        .paths();
        let result = run(
            &cargo,
            SandboxMode::ReadOnly,
            &roots,
            "/bin/sh",
            &["-c", "test -d \"$2\" && echo ok > \"$1/allowed\" || exit 1; if (echo no > \"$2/denied\") 2>/dev/null; then exit 2; fi", "check", allowed, denied],
            Duration::from_secs(10),
        ).await.unwrap();
        assert!(result.sandbox_applied);
        assert_eq!(result.exit_code, 0, "{result:?}");
        assert!(cargo.join(allowed).join("allowed").is_file());
        assert!(!cargo.join(denied).join("denied").exists());
    }
}

#[test]
fn cache_overrides_follow_approved_roots_and_keep_other_locations_out_of_the_child() {
    use epicradle_sandbox::access::{Origin, resolve_for_user};

    // Run the resolver in a fresh environment without mutating process-wide test state.
    if std::env::var_os("EPICRADLE_TEST_CACHE_ENV").is_none() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        for folder in [
            "depot/packages",
            "secondary/packages",
            "go1/pkg/mod",
            "go2/pkg/mod",
            ".cache/deno",
            ".nuget/packages",
            "uv",
        ] {
            std::fs::create_dir_all(home.join(folder)).unwrap();
        }
        let output = epicradle_types::process::std_command(std::env::current_exe().unwrap())
            .env_clear()
            .env("EPICRADLE_TEST_CACHE_ENV", "yes")
            .env("HOME", &home)
            .env(
                "GOPATH",
                std::env::join_paths([home.join("go1"), home.join("go2")]).unwrap(),
            )
            .env(
                "JULIA_DEPOT_PATH",
                std::env::join_paths([home.join("depot"), home.join("secondary")]).unwrap(),
            )
            .env("DENO_DIR", home.join(".cache"))
            .env("NUGET_PACKAGES", home.join(".nuget"))
            .env("UV_CACHE_DIR", home.join("uv"))
            .env("NUGET_TOKEN", "test")
            .args([
                "--exact",
                "cache_overrides_follow_approved_roots_and_keep_other_locations_out_of_the_child",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let home = std::env::home_dir().unwrap();
    let settings = epicradle_types::SandboxSettings {
        presets: argv(&["go", "julia", "deno", "dotnet"]),
        ..Default::default()
    };
    let resolved = resolve_for_user(&[(Origin::Project, &settings)]);
    assert_eq!(
        resolved.paths(),
        [home.join("go1/pkg/mod"), home.join("depot/packages")]
    );
    assert!(resolved.problems.join(" ").contains("too broad"));
    for roots in [resolved.paths(), Vec::new()] {
        let (cmd, _) = sandboxed_command(
            &home,
            &home,
            Launch::Shell("true"),
            SandboxMode::ReadOnly,
            &EgressPolicy::deny_all(),
            true,
            &roots,
            &[],
        )
        .unwrap();
        let variables = cmd
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| value.map(|_| key.to_str().unwrap()))
            .collect::<Vec<_>>();
        for name in ["GOPATH", "JULIA_DEPOT_PATH"] {
            assert_eq!(variables.contains(&name), !roots.is_empty(), "{name}");
        }
        for name in ["DENO_DIR", "NUGET_PACKAGES", "UV_CACHE_DIR", "NUGET_TOKEN"] {
            assert!(!variables.contains(&name), "{name}");
        }
    }
}
