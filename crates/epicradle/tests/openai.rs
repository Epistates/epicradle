//! Invoke the installed CLI shape with fake credentials and loopback only.
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::Path,
    process::Output,
    time::Duration,
};

fn invoke(root: &Path, base: &str, args: &[&str]) -> Output {
    invoke_cli(root, base, &[&["openai"][..], args].concat())
}

fn invoke_cli(root: &Path, base: &str, args: &[&str]) -> Output {
    epicradle_types::process::std_command(env!("CARGO_BIN_EXE_epicradle"))
        .current_dir(root)
        .env_clear()
        .env("HOME", root)
        .env("EPICRADLE_HOME", root.join("data"))
        .env("OPENAI_API_KEY", "test-only")
        .env("OPENAI_BASE_URL", base)
        .env("EPICRADLE_DISABLE_KEYRING", "1")
        .args(args)
        .output()
        .unwrap()
}

fn exchange(root: &Path, args: &[&str], path: &str, reply: &str) -> Vec<u8> {
    exchange_cli(root, &[&["openai"][..], args].concat(), path, reply).0
}

fn exchange_cli(root: &Path, args: &[&str], path: &str, reply: &str) -> (Vec<u8>, Output) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let reply = reply.to_owned();
    let server = std::thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut wire = BufReader::new(socket);
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            assert_ne!(wire.read_line(&mut head).unwrap(), 0);
        }
        let lower = head.to_ascii_lowercase();
        assert!(lower.contains("authorization: bearer test-only\r\n"));
        let len = lower
            .lines()
            .find_map(|l| l.strip_prefix("content-length: "))
            .map_or(0, |s| s.parse().unwrap());
        let mut payload = vec![0; len];
        wire.read_exact(&mut payload).unwrap();
        write!(
            wire.get_mut(),
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
            reply.len()
        )
        .unwrap();
        (head, payload)
    });
    let out = invoke_cli(root, &base, args);
    assert!(out.status.success(), "{out:?}");
    let (head, body) = server.join().unwrap();
    assert!(head.starts_with(path), "{head}");
    (body, out)
}

#[test]
fn model_listing_scopes_accounts_and_keeps_partial_results() {
    let dir = tempfile::tempdir().unwrap();
    let reply = r#"{"object":"list","data":[{"id":"gpt-5","created":123,"object":"model","owned_by":"openai"}]}"#;
    for (args, id, multi) in [
        (&["--openai", "models"][..], "openai", false),
        (&["models", "openai-chat"], "openai-chat", false),
        (&["models", "openai"], "openai", false),
        (
            &["models", "OpenAI-Responses", "xai,openai"],
            "openai",
            true,
        ),
        (
            &["--provider", "openai", "--provider", "xai", "models"],
            "openai",
            true,
        ),
    ] {
        let (_, out) = exchange_cli(
            dir.path(),
            &[args, &["--json"]].concat(),
            "GET /v1/models ",
            reply,
        );
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        let providers = result["providers"].as_array().unwrap();
        assert_eq!(providers.len(), if multi { 2 } else { 1 });
        assert!(providers.iter().any(|p| p["id"] == id));
        assert_eq!(result["models"][0]["spec"], format!("{id}/gpt-5"));
        if multi {
            assert!(result["provider"].is_null());
            assert!(providers.iter().any(|p| p["id"] == "xai"));
            assert!(result["error"].as_str().unwrap().starts_with("xai:"));
        } else {
            assert_eq!(result["provider"], id);
            assert!(result["error"].is_null());
        }
    }
}

#[test]
fn both_openai_routes_share_one_catalog_in_selection_order() {
    let dir = tempfile::tempdir().unwrap();
    let (_, out) = exchange_cli(
        dir.path(),
        &["models", "openai-chat", "openai", "--json"],
        "GET /v1/models ",
        r#"{"object":"list","data":[{"id":"gpt-5","created":123,"object":"model","owned_by":"openai"}]}"#,
    );
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(result["error"].is_null());
    assert_eq!(result["models"][0]["spec"], "openai-chat/gpt-5");
    assert_eq!(result["models"][1]["spec"], "openai/gpt-5");
}

#[test]
fn named_accounts_never_inherit_the_openai_key() {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| invoke_cli(dir.path(), "http://127.0.0.1:1/v1", args);
    let endpoint = r#"{"protocol":"openai-chat","base_url":"https://example.org/v1","api_key_env":"COMPANY_KEY"}"#;
    let set = ["config", "set", "providers.custom.company", endpoint];
    assert!(
        !run(&[&set[..], &["--workspace-scope"]].concat())
            .status
            .success()
    );
    let saved = run(&set);
    assert!(saved.status.success(), "{saved:?}");
    let result = run(&["--provider", "company", "models", "--json"]);
    assert!(result.status.success(), "{result:?}");
    let json: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(json["providers"][0]["configured"], false);
    assert!(json["error"].as_str().unwrap().contains("COMPANY_KEY"));
    assert!(
        !run(&["config", "set", "providers.custom.openai", endpoint])
            .status
            .success()
    );
}

#[test]
fn native_media_and_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("request.json"),
        r#"{"model":"demo","input":"hello"}"#,
    )
    .unwrap();
    exchange(
        root,
        &["image", "request.json", "result.png"],
        "POST /v1/images/generations ",
        r#"{"data":[{"b64_json":"YWJj"}]}"#,
    );
    assert_eq!(fs::read(root.join("result.png")).unwrap(), b"abc");
    exchange(
        root,
        &["speech", "request.json", "speech.wav"],
        "POST /v1/audio/speech ",
        "audio-bytes",
    );
    let upload = exchange(
        root,
        &["transcribe", "speech.wav", "--model", "demo"],
        "POST /v1/audio/transcriptions ",
        "{}",
    );
    assert!(String::from_utf8_lossy(&upload).contains("audio-bytes"));
    exchange(
        root,
        &["download", "file-a", "result.jsonl"],
        "GET /v1/files/file-a/content ",
        "row",
    );
    assert_eq!(fs::read(root.join("result.jsonl")).unwrap(), b"row");
}

#[test]
fn jobs_and_retrieval() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("input.json"),
        r#"{"model":"demo","input":"hello"}"#,
    )
    .unwrap();
    let body = exchange(
        root,
        &["background", "input.json"],
        "POST /v1/responses ",
        "{}",
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap(),
        json!({"model":"demo","input":"hello","background":true,"store":true})
    );
    exchange(root, &["batch", "file-a"], "POST /v1/batches ", "{}");
    exchange(
        root,
        &["status", "batches", "batch_a"],
        "GET /v1/batches/batch_a ",
        "{}",
    );
    exchange(
        root,
        &["cancel", "responses", "resp_a"],
        "POST /v1/responses/resp_a/cancel ",
        "{}",
    );
    exchange(
        root,
        &["store", "docs", "file-a"],
        "POST /v1/vector_stores ",
        "{}",
    );
    exchange(
        root,
        &["search", "vs_a", "input.json"],
        "POST /v1/vector_stores/vs_a/search ",
        "{}",
    );
    exchange(
        root,
        &["delete", "vector-stores", "vs_a"],
        "DELETE /v1/vector_stores/vs_a ",
        "{}",
    );
    exchange(
        root,
        &["request", "GET", "models", "--query", "limit=1"],
        "GET /v1/models?limit=1 ",
        "{}",
    );
}

#[test]
fn refuses_unsafe_requests_before_network() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    fs::write(root.join("saved"), "original").unwrap();
    fs::write(root.join("private.json"), r#"{"store":false}"#).unwrap();
    for args in [
        &["download", "file-1", "saved"][..],
        &["request", "GET", "../models"],
        &["background", "private.json"],
        &["status", "files", "file-a", "--budget-usd", "1"],
    ] {
        let out = invoke(root, &base, args);
        assert!(!out.status.success());
        assert!(!String::from_utf8_lossy(&out.stderr).contains("test-only"));
    }
    assert_eq!(fs::read(root.join("saved")).unwrap(), b"original");
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[tokio::test]
async fn sockets_drain_after_stdin_closes() {
    use futures::{SinkExt, StreamExt};
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;
    use tokio_tungstenite::tungstenite::Message;
    let root = tempfile::tempdir().unwrap();
    for protocol in ["realtime", "responses", "live"] {
        let live = protocol == "live";
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let mut command = epicradle_types::process::command(env!("CARGO_BIN_EXE_epicradle"));
        command
            .current_dir(root.path())
            .env_clear()
            .env("HOME", root.path())
            .env("OPENAI_API_KEY", "test-only")
            .env("OPENAI_BASE_URL", base)
            .args(["openai", "realtime", "--protocol", protocol])
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if protocol == "realtime" {
            command.args(["--model", "demo"]);
        }
        let mut child = command.spawn().unwrap();
        let first = if live {
            "session.start"
        } else {
            "response.create"
        };
        let last = match protocol {
            "live" => "session.closed",
            "responses" => "response.completed",
            _ => "response.done",
        };
        let message = format!("{}\n", json!({"type":first}));
        child
            .stdin
            .take()
            .unwrap()
            .write_all(message.as_bytes())
            .await
            .unwrap();
        let check = async {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            let event = socket.next().await.unwrap().unwrap().into_text().unwrap();
            assert!(event.contains(first));
            if live {
                socket
                    .send(Message::Text(
                        json!({"type":"session.started"}).to_string().into(),
                    ))
                    .await
                    .unwrap();
                assert!(
                    socket
                        .next()
                        .await
                        .unwrap()
                        .unwrap()
                        .into_text()
                        .unwrap()
                        .contains("session.close")
                );
            }
            socket
                .send(Message::Text(
                    json!({"type":last,"usage":{"total_tokens":9}})
                        .to_string()
                        .into(),
                ))
                .await
                .unwrap();
            let output = child.wait_with_output().await.unwrap();
            assert!(output.status.success(), "{output:?}");
            let text = String::from_utf8(output.stdout).unwrap();
            let final_event: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
            assert_eq!(final_event["type"], last);
            assert_eq!(final_event["usage"]["total_tokens"], 9);
        };
        tokio::time::timeout(Duration::from_secs(10), check)
            .await
            .unwrap();
    }
}

#[test]
fn scripts_get_credential_guidance_without_a_prompt() {
    let root = tempfile::tempdir().unwrap();
    for (args, var) in [
        (&["--openai", "exec", "hello"][..], "OPENAI_API_KEY"),
        (
            &["--model", "openai/gpt-5", "exec", "hello"],
            "OPENAI_API_KEY",
        ),
        (
            &["--provider", "groq", "--model", "demo", "exec", "hello"],
            "GROQ_API_KEY",
        ),
        (&["openai", "request", "GET", "models"], "OPENAI_API_KEY"),
    ] {
        let out = epicradle_types::process::std_command(env!("CARGO_BIN_EXE_epicradle"))
            .current_dir(root.path())
            .env_clear()
            .env("HOME", root.path())
            .env("EPICRADLE_HOME", root.path().join("data"))
            .env("OPENAI_API_KEY", "  ")
            .args(args)
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success() && err.contains(var) && !err.contains("Enter "),
            "{out:?}"
        );
    }
}

#[test]
fn login_never_falls_back_to_a_credentials_file() {
    let root = tempfile::tempdir().unwrap();
    let out = epicradle_types::process::std_command(env!("CARGO_BIN_EXE_epicradle"))
        .env_clear()
        .env("HOME", root.path())
        .env("EPICRADLE_HOME", root.path())
        .env("EPICRADLE_DISABLE_KEYRING", "1")
        .env("OPENAI_API_KEY", "test-only")
        .args(["openai", "login"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success() && err.contains("keyring disabled"),
        "{err}"
    );
    assert!(!err.contains("test-only"));
    assert!(!root.path().join("credentials.json").exists());
}
