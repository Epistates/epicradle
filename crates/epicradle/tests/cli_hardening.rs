#![allow(clippy::disallowed_methods)] // tests may spawn helper programs directly
use std::fs;
use std::process::{Command, Output};

fn epicradle(data: &std::path::Path, ws: &std::path::Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_epicradle"))
        .env_remove("EPICRADLE_SOCKET")
        .env_remove("EPICRADLE_POLICY_SECRET")
        .env_remove("EPICRADLE_HOME")
        .arg("--workspace")
        .arg(ws)
        .arg("--data-dir")
        .arg(data)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn renamed_cli_separates_global_and_workspace_settings_from_the_old_namespace() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("project");
    let old = root.path().join("old");
    let new = root.path().join("new");
    fs::create_dir_all(workspace.join(".cradle")).unwrap();
    fs::write(
        workspace.join(".cradle/config.json"),
        r#"{"model":"ollama/old"}"#,
    )
    .unwrap();
    let run = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_epicradle"))
            .env_clear()
            .env("HOME", root.path())
            .env("CRADLE_HOME", &old)
            .env("EPICRADLE_HOME", &new)
            .current_dir(&workspace)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    assert_eq!(
        run(&["--version"]).trim(),
        concat!("epicradle ", env!("CARGO_PKG_VERSION"))
    );
    run(&["config", "set", "model", "ollama/new"]);
    assert!(new.join("config.json").is_file());
    assert!(!old.exists());
    let settings = run(&["config", "show"]);
    assert!(settings.contains("ollama/new") && !settings.contains("ollama/old"));
    run(&["init"]);
    assert!(workspace.join(".epicradle/systemprompt.md").is_file());
    assert!(!workspace.join(".cradle/systemprompt.md").exists());
}

/// Answers every Anthropic Messages request with one streamed text reply, sent as `chunks`.
/// Other requests (model discovery) get an empty list. Returns the base URL.
fn serve_streamed_reply(chunks: &'static [&'static str]) -> String {
    use std::fmt::Write as _;
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for sock in listener.incoming() {
            let Ok(mut sock) = sock else { return };
            let mut raw = Vec::new();
            let mut buf = [0u8; 16 * 1024];
            let mut needed = usize::MAX;
            while raw.len() < needed {
                let n = sock.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&raw);
                if let Some(end) = text.find("\r\n\r\n") {
                    let length = text[..end]
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    needed = end + 4 + length;
                }
            }
            let head = String::from_utf8_lossy(&raw);
            let (kind, body) = if head.contains("/v1/messages") {
                let mut sse = String::from(
                    "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5-5\",\"content\":[],\"usage\":{\"input_tokens\":10,\"output_tokens\":1}}}\n\n\
                     event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                );
                for chunk in chunks {
                    let _ = write!(
                        sse,
                        "event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"{chunk}\"}}}}\n\n"
                    );
                }
                sse.push_str(
                    "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
                     event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":5}}\n\n\
                     event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
                );
                ("text/event-stream", sse)
            } else {
                ("application/json", r#"{"data":[]}"#.to_owned())
            };
            let _ = write!(
                sock,
                "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    base
}

/// `epicradle exec` against the fake provider above.
fn exec_against(base: &str, extra: &[&str]) -> Output {
    let ws = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_epicradle"))
        .env_remove("EPICRADLE_SOCKET")
        .env_remove("EPICRADLE_HOME")
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", base)
        .arg("--workspace")
        .arg(ws.path())
        .arg("--data-dir")
        .arg(data.path())
        .args(["--model", "anthropic/claude-sonnet-5-5", "exec", "Say it"])
        .args(extra)
        .output()
        .unwrap()
}

#[test]
fn exec_prints_the_streamed_reply_once() {
    let base = serve_streamed_reply(&["Hello ", "from the ", "model."]);
    let out = exec_against(&base, &[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "Hello from the model.\n"
    );
}

#[test]
fn exec_json_carries_the_streamed_text_and_the_stored_message() {
    let base = serve_streamed_reply(&["Hello ", "again."]);
    let out = exec_against(&base, &["--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let events: Vec<serde_json::Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let streamed: String = events
        .iter()
        .filter(|e| e["kind"]["type"] == "assistant_delta")
        .filter_map(|e| e["kind"]["text"].as_str())
        .collect();
    assert_eq!(streamed, "Hello again.");
    let stored = events
        .iter()
        .find(|e| e["kind"]["type"] == "assistant_message")
        .expect("the stored message");
    assert_eq!(
        stored["kind"]["message"]["content"][0]["text"],
        "Hello again."
    );
}

#[test]
fn config_set_keeps_unknown_keys() {
    let ws = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    fs::write(
        data.path().join("config.json"),
        r#"{"model":"x/y","from_the_future":{"a":[1,2]}}"#,
    )
    .unwrap();
    let out = epicradle(data.path(), ws.path(), &["config", "set", "theme", "light"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(data.path().join("config.json")).unwrap())
            .unwrap();
    assert_eq!(value["theme"], "light");
    assert_eq!(value["model"], "x/y");
    assert_eq!(value["from_the_future"]["a"][1], 2);
}

#[test]
fn doctor_only_reads_saved_keys_on_request() {
    let data = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    fs::write(
        data.path().join("credentials.json"),
        r#"{"api_keys":{"anthropic":"test-saved-secret"}}"#,
    )
    .unwrap();
    for check in [false, true] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_epicradle"));
        cmd.env_clear()
            .env("EPICRADLE_DISABLE_KEYRING", "1")
            .env("OPENAI_API_KEY", "test-env-secret")
            .arg("--workspace")
            .arg(ws.path())
            .arg("--data-dir")
            .arg(data.path())
            .args(["doctor", "--json"]);
        if check {
            cmd.arg("--check-credentials");
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        for stream in [&out.stdout, &out.stderr] {
            let text = String::from_utf8_lossy(stream);
            assert!(!text.contains("test-saved-secret"));
            assert!(!text.contains("test-env-secret"));
        }
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["stored_credentials_requested"], check);
        let providers = &report["providers"];
        assert_eq!(providers["openai"]["credential_source"], "env");
        assert_eq!(providers["anthropic"]["configured"], check);
        if check {
            assert_eq!(providers["anthropic"]["credential_source"], "stored");
        } else {
            assert!(
                providers["anthropic"]["detail"]
                    .as_str()
                    .unwrap()
                    .contains("--check-credentials")
            );
        }
    }
}

#[test]
fn doctor_fails_on_broken_storage() {
    let ws = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    // A directory where the database should be makes the event store unopenable.
    fs::create_dir_all(data.path().join("events.db")).unwrap();
    let out = epicradle(data.path(), ws.path(), &["doctor", "--json"]);
    assert!(!out.status.success());
    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\"event_store_ok\": false"), "{stdout}");
}

#[test]
fn help_documents_exit_codes() {
    let ws = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let out = epicradle(data.path(), ws.path(), &["--help"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("Exit codes:"), "{text}");
    assert!(text.contains("denied by policy"));
    assert!(text.contains("budget exceeded"));
    assert!(text.contains("cancelled"));
}

#[test]
fn secret_can_come_from_a_file_and_argv_form_warns() {
    let ws = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let cedar = ws.path().join("p.cedar");
    fs::write(&cedar, "permit(principal, action, resource);\n").unwrap();
    let secret_file = ws.path().join("secret");
    fs::write(&secret_file, "s3cret\n").unwrap();
    let bundle = ws.path().join("bundle.json");
    let out = epicradle(
        data.path(),
        ws.path(),
        &[
            "policy",
            "sign",
            cedar.to_str().unwrap(),
            "--secret-file",
            secret_file.to_str().unwrap(),
            "--out",
            bundle.to_str().unwrap(),
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!String::from_utf8_lossy(&out.stderr).contains("visible to other processes"));

    let verify_file = epicradle(
        data.path(),
        ws.path(),
        &[
            "policy",
            "verify",
            bundle.to_str().unwrap(),
            "--secret-file",
            secret_file.to_str().unwrap(),
        ],
    );
    assert!(verify_file.status.success());

    let verify_argv = epicradle(
        data.path(),
        ws.path(),
        &[
            "policy",
            "verify",
            bundle.to_str().unwrap(),
            "--secret",
            "s3cret",
        ],
    );
    assert!(verify_argv.status.success());
    assert!(
        String::from_utf8_lossy(&verify_argv.stderr).contains("visible to other processes"),
        "{}",
        String::from_utf8_lossy(&verify_argv.stderr)
    );

    let missing = epicradle(
        data.path(),
        ws.path(),
        &["policy", "verify", bundle.to_str().unwrap()],
    );
    assert_eq!(missing.status.code(), Some(2));
}

#[test]
fn no_auto_approve_and_no_raw_conflict_with_their_positive_flags() {
    let ws = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let out = epicradle(
        data.path(),
        ws.path(),
        &["--auto-approve", "--no-auto-approve", "doctor"],
    );
    assert_eq!(out.status.code(), Some(2));
    let out = epicradle(data.path(), ws.path(), &["--raw", "--no-raw", "doctor"]);
    assert_eq!(out.status.code(), Some(2));
}

mod acp_framing {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};

    fn run_acp(input: &[u8]) -> Vec<serde_json::Value> {
        let ws = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_epicradle"))
            .env_remove("EPICRADLE_SOCKET")
            .arg("--workspace")
            .arg(ws.path())
            .arg("--data-dir")
            .arg(data.path())
            .arg("acp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let input = input.to_vec();
        let writer = std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
        let lines: Vec<serde_json::Value> = BufReader::new(stdout)
            .lines()
            .map(|l| serde_json::from_str(&l.unwrap()).unwrap())
            .collect();
        writer.join().unwrap();
        child.wait().unwrap();
        lines
    }

    #[test]
    fn batches_are_rejected_with_an_invalid_request_error() {
        let out = run_acp(
            b"[{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}]\n\
              {\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"initialize\"}\n",
        );
        assert_eq!(out[0]["error"]["code"], -32600, "{out:?}");
        assert!(
            out[0]["error"]["message"]
                .as_str()
                .unwrap()
                .contains("batch")
        );
        assert_eq!(out[1]["id"], 2);
        assert!(out[1]["result"].is_object());
    }

    #[test]
    fn an_oversize_line_is_skipped_and_the_server_keeps_serving() {
        let mut input = vec![b'x'; 9 * 1024 * 1024];
        input.push(b'\n');
        input.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"initialize\"}\n");
        let out = run_acp(&input);
        assert_eq!(out[0]["error"]["code"], -32600, "{out:?}");
        assert_eq!(out[1]["id"], 7);
        assert!(out[1]["result"].is_object());
    }
}

#[test]
fn plugins_lists_permissions_without_execution_and_checks_duplicates() {
    let ws = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let manifest = r#"
[plugin]
id = "format"
name = "Format"
version = "1"
api_version = 1
[runtime]
kind = "process"
command = ["uninstalled-formatter", "private-argument"]
[capabilities]
shell = true
[[provides]]
kind = "tool"
name = "format"
"#;
    let write = |name: &str| {
        let dir = ws.path().join(".epicradle/plugins").join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("plugin.toml"), manifest).unwrap();
    };
    write("one");
    let run = || epicradle(data.path(), ws.path(), &["plugins", "--json", "--check"]);
    let out = run();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!String::from_utf8_lossy(&out.stdout).contains("private-argument"));
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["plugins"][0]["status"]["state"], "awaiting_trust");
    assert_eq!(report["plugins"][0]["capabilities"][0], "shell");
    write("two");
    let out = run();
    assert!(!out.status.success());
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["invalid"], 2);
    fs::write(ws.path().join(".mcp.json"), "incomplete").unwrap();
    let doctor = epicradle(data.path(), ws.path(), &["doctor", "--json"]);
    let report: serde_json::Value = serde_json::from_slice(&doctor.stdout).unwrap();
    assert_eq!(report["plugins"]["invalid"], 2);
    assert!(report["warnings"].to_string().contains("MCP configuration"));
}

#[test]
fn sandbox_cli_resolves_and_revokes_portable_paths_and_obeys_cedar() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let cache = home.path().join(".cargo/registry");
    fs::create_dir_all(&cache).unwrap();
    fs::create_dir_all(home.path().join(".cargo/git")).unwrap();
    fs::create_dir_all(home.path().join(".cargo/bin")).unwrap();
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_epicradle"))
            .env_remove("EPICRADLE_SOCKET")
            .env_remove("EPICRADLE_HOME")
            .env_remove("EPICRADLE_POLICY_BUNDLE")
            .env_remove("CARGO_HOME")
            .env("HOME", home.path())
            .arg("--data-dir")
            .arg(data.path())
            .arg("--workspace")
            .arg(ws.path())
            .arg("sandbox")
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let list = || serde_json::from_str::<serde_json::Value>(&run(&["list", "--json"])).unwrap();
    let presets: serde_json::Value = serde_json::from_str(&run(&["presets", "--json"])).unwrap();
    assert!(
        presets
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "rust")
    );
    run(&["allow", "$HOME/.cargo/registry"]);
    run(&["allow", cache.to_str().unwrap()]);
    run(&["allow", "--read-only", "~/.cargo/git"]);
    let doc = list();
    assert_eq!(doc["roots"].as_array().unwrap().len(), 2);
    assert_eq!(doc["roots"][0]["source"], "~/.cargo/registry");
    assert_eq!(doc["roots"][1]["write"], false);
    run(&["remove", cache.to_str().unwrap()]);
    run(&["remove", "--read-only", "~/.cargo/git"]);
    assert_eq!(list()["roots"], serde_json::json!([]));

    run(&["allow", "rust", "--project"]);
    assert_eq!(list()["project_settings_ignored"], true);
    let mut trust = epicradle_policy::TrustStore::open(data.path()).unwrap();
    trust.set_trusted(ws.path(), true).unwrap();
    let doc = list();
    assert_eq!(doc["roots"].as_array().unwrap().len(), 2);
    assert!(doc["roots"].as_array().unwrap().iter().all(|root| {
        let path = std::path::Path::new(root["path"].as_str().unwrap());
        path.ends_with(".cargo/registry") || path.ends_with(".cargo/git")
    }));
    fs::write(
        data.path().join("policy.cedar"),
        r#"
        @id("no-project-rust")
        forbid (principal, action == Action::"sandbox_write", resource)
        when { context.sandbox_origin == "project" && context.sandbox_preset == "rust" };
    "#,
    )
    .unwrap();
    let doc = list();
    assert_eq!(doc["roots"], serde_json::json!([]));
    assert_eq!(doc["denied"][0]["matched_policies"][0], "no-project-rust");
    run(&["remove", "--project", "rust"]);
    assert!(trust.is_trusted(ws.path()));
    assert_eq!(list()["denied"], serde_json::json!([]));
}

#[test]
fn sandbox_cli_is_atomic_and_uses_only_the_selected_cargo_home() {
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let cargo = home.path().join("relocated");
    fs::create_dir_all(home.path().join(".cargo/git")).unwrap();
    fs::create_dir_all(cargo.join("registry")).unwrap();
    let bad = epicradle(
        data.path(),
        ws.path(),
        &["sandbox", "allow", "rust", "nonexistent"],
    );
    assert!(!bad.status.success());
    assert!(!data.path().join("config.json").exists());
    let good = epicradle(data.path(), ws.path(), &["sandbox", "allow", "rust"]);
    assert!(good.status.success());
    let out = Command::new(env!("CARGO_BIN_EXE_epicradle"))
        .env_remove("EPICRADLE_SOCKET")
        .env_remove("EPICRADLE_HOME")
        .env("CARGO_HOME", &cargo)
        .env("HOME", home.path())
        .arg("--data-dir")
        .arg(data.path())
        .arg("--workspace")
        .arg(ws.path())
        .args(["sandbox", "list", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["roots"].as_array().unwrap().len(), 1);
    assert_eq!(
        doc["roots"][0]["path"],
        cargo
            .join("registry")
            .canonicalize()
            .unwrap()
            .to_str()
            .unwrap()
    );
    let bad = epicradle(
        data.path(),
        ws.path(),
        &["sandbox", "remove", "rust", "node"],
    );
    assert!(!bad.status.success());
    let cfg = fs::read_to_string(data.path().join("config.json")).unwrap();
    assert!(cfg.contains("rust"));
}

#[test]
fn sandbox_suggest_is_read_only_and_detected_names_are_a_trust_gated_snapshot() {
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let file = ws.path().join(".epicradle/config.json");
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_epicradle"))
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", home.path())
            .env("NUGET_PACKAGES", home.path().join("relocated"))
            .env("DENO_DIR", "relative")
            .arg("--data-dir")
            .arg(data.path())
            .arg("--workspace")
            .arg(ws.path())
            .arg("sandbox")
            .args(args)
            .output()
            .unwrap()
    };
    let json = |args: &[&str]| {
        let out = run(args);
        assert!(
            out.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    for dir in [
        "relocated",
        ".nuget/packages",
        ".cache/deno",
        ".pub-cache/hosted",
        ".pub-cache/bin",
    ] {
        fs::create_dir_all(home.path().join(dir)).unwrap();
    }
    let save = ["allow", "--detected", "--project"];
    assert!(!run(&save).status.success());
    fs::create_dir_all(ws.path().join("src/api")).unwrap();
    fs::write(ws.path().join("src/api/App.csproj"), "no contents needed").unwrap();
    fs::write(ws.path().join("pubspec.yaml"), "").unwrap();
    fs::write(ws.path().join("deno.jsonc"), "").unwrap();
    for args in [
        &["allow", "--detected"][..],
        &["allow", "rust", "--detected", "--project"],
        &["allow", "--project", "--detected", "--read-only"],
    ] {
        assert!(!run(args).status.success());
    }
    let preview = json(&["suggest", "--json"]);
    assert_eq!(preview["matches"]["dotnet"][0], "src/api/App.csproj");
    assert_eq!(preview["matches"].as_object().unwrap().len(), 3);
    assert_eq!(preview["candidates"].as_array().unwrap().len(), 2);
    assert_eq!(preview["roots"], serde_json::json!([]));
    assert_eq!(preview["workspace_trusted"], false);
    assert!(!file.exists() && !data.path().join("config.json").exists());
    assert!(run(&save).status.success());
    assert_eq!(json(&["list", "--json"])["project_settings_ignored"], true);
    let mut trust = epicradle_policy::TrustStore::open(data.path()).unwrap();
    trust.set_trusted(ws.path(), true).unwrap();
    fs::write(
        data.path().join("policy.cedar"),
        r#"
        @id("no-dart")
        forbid (principal, action == Action::"sandbox_write", resource)
        when { context.sandbox_origin == "project" && context.sandbox_preset == "dart" };
    "#,
    )
    .unwrap();
    let preview = json(&["suggest", "--json"]);
    assert_eq!(preview["roots"].as_array().unwrap().len(), 1);
    assert_eq!(
        preview["roots"][0]["path"],
        home.path()
            .join("relocated")
            .canonicalize()
            .unwrap()
            .to_str()
            .unwrap()
    );
    assert_eq!(preview["denied"][0]["matched_policies"][0], "no-dart");
    assert!(run(&save).status.success());
    assert!(trust.is_trusted(ws.path()));
    fs::write(ws.path().join("build.zig"), "").unwrap();
    let settings: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(
        settings["sandbox"]["presets"],
        serde_json::json!(["dart", "deno", "dotnet"])
    );
    assert_eq!(json(&["list", "--json"])["roots"], preview["roots"]);
    assert!(!data.path().join("config.json").exists());
}

#[test]
fn sandbox_custom_presets_are_file_local_and_pass_through_cedar() {
    let data = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let file = ws.path().join(".epicradle/config.json");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let cfg = serde_json::json!({"sandbox":{"custom_presets":{"assets":[cache.path()]}}});
    fs::write(&file, cfg.to_string()).unwrap();
    let mut trust = epicradle_policy::TrustStore::open(data.path()).unwrap();
    trust.set_trusted(ws.path(), true).unwrap();
    let run = |args: &[&str]| epicradle(data.path(), ws.path(), args);
    let list = || {
        serde_json::from_slice::<serde_json::Value>(&run(&["sandbox", "list", "--json"]).stdout)
            .unwrap()
    };
    assert_eq!(list()["roots"], serde_json::json!([]));
    assert!(!run(&["sandbox", "allow", "assets"]).status.success());
    let catalog = run(&["sandbox", "presets", "assets", "--project", "--json"]);
    let catalog: serde_json::Value = serde_json::from_slice(&catalog.stdout).unwrap();
    assert_eq!(catalog[0]["custom"], true);
    assert!(
        run(&["sandbox", "allow", "assets", "--project"])
            .status
            .success()
    );
    assert_eq!(list()["roots"][0]["source"], "preset assets");
    fs::write(
        data.path().join("policy.cedar"),
        r#"
        @id("deny-assets")
        forbid (principal, action == Action::"sandbox_write", resource)
        when { context.sandbox_preset == "assets" };
    "#,
    )
    .unwrap();
    assert_eq!(list()["denied"][0]["matched_policies"][0], "deny-assets");
    assert!(
        run(&["sandbox", "remove", "assets", "--project"])
            .status
            .success()
    );
    assert_eq!(list()["denied"], serde_json::json!([]));
    assert!(trust.is_trusted(ws.path()));
    let after: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(
        after["sandbox"]["custom_presets"],
        cfg["sandbox"]["custom_presets"]
    );
}

#[test]
fn sandbox_automatic_presets_respect_project_removal_and_cedar() {
    let data = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let cargo = data.path().join("cargo");
    fs::create_dir_all(cargo.join("registry")).unwrap();
    let mut trust = epicradle_policy::TrustStore::open(data.path()).unwrap();
    trust
        .set_trusted_with_presets(ws.path(), true, vec!["rust".into()])
        .unwrap();
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_epicradle"))
            .env_remove("EPICRADLE_SOCKET")
            .env("CARGO_HOME", &cargo)
            .arg("--data-dir")
            .arg(data.path())
            .arg("--workspace")
            .arg(ws.path())
            .arg("sandbox")
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        out.stdout
    };
    let list = || serde_json::from_slice::<serde_json::Value>(&run(&["list", "--json"])).unwrap();
    assert_eq!(list()["auto_presets"], serde_json::json!(["rust"]));
    assert_eq!(list()["roots"][0]["source"], "preset rust");
    run(&["remove", "rust", "--project"]);
    assert!(trust.is_trusted(ws.path()));
    assert_eq!(list()["roots"], serde_json::json!([]));
    assert_eq!(list()["auto_presets"], serde_json::json!([]));
    run(&["allow", "rust", "--project"]);
    assert_eq!(list()["roots"].as_array().unwrap().len(), 1);
    run(&["remove", "rust", "--project"]);
    assert_eq!(list()["roots"], serde_json::json!([]));
    fs::write(
        data.path().join("policy.cedar"),
        r#"
        forbid (principal, action == Action::"sandbox_write", resource)
        when { context.sandbox_origin == "project" && context.sandbox_preset == "rust" };
    "#,
    )
    .unwrap();
    fs::write(ws.path().join(".epicradle/config.json"), "{}").unwrap();
    trust
        .set_trusted_with_presets(ws.path(), true, vec!["rust".into()])
        .unwrap();
    assert_eq!(list()["roots"], serde_json::json!([]));
    assert_eq!(list()["denied"].as_array().unwrap().len(), 1);
}
