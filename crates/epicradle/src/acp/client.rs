//! One explicit, offline ACP v1 turn. The child gets no client-side tools.
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use color_eyre::eyre::{Result, WrapErr, bail, eyre};
use epicradle_sandbox::{
    EgressPolicy, Launch, SandboxMode, runner::ShellProcessGroup, sandboxed_command,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncWrite, BufReader};

use super::{Framed, LineFramer, MAX_REQUEST_BYTES, write_json_line};

#[derive(Debug, clap::Subcommand)]
pub enum Action {
    /// Ask an installed offline agent one question in a read-only sandbox.
    Run {
        /// Absolute path to a trusted ACP agent. epiCradle never downloads it.
        #[arg(long)]
        executable: PathBuf,
        /// Text to send to the local agent.
        #[arg(long)]
        prompt: String,
        /// Maximum seconds for the entire exchange.
        #[arg(long, default_value_t = 120, value_parser = clap::value_parser!(u64).range(1..=3600))]
        timeout: u64,
        /// Print the reply and stop reason as JSON.
        #[arg(long)]
        json: bool,
        /// Arguments for the executable, following --.
        #[arg(last = true)]
        args: Vec<String>,
    },
}

impl Action {
    pub async fn run(&self, workspace: &Path) -> Result<()> {
        let Self::Run {
            executable,
            prompt,
            timeout,
            json,
            args,
        } = self;
        if !executable.is_absolute() || !executable.is_file() {
            bail!("--executable must name an existing file by its absolute path");
        }
        if prompt.trim().is_empty() || prompt.len() > 1024 * 1024 {
            bail!("provide a nonempty prompt of at most 1 MiB");
        }
        let program = executable
            .to_str()
            .ok_or_else(|| eyre!("expected a UTF-8 executable path"))?;
        let cwd = workspace
            .to_str()
            .ok_or_else(|| eyre!("expected a UTF-8 workspace path"))?;
        let (mut command, _) = sandboxed_command(
            workspace,
            workspace,
            Launch::Argv { program, args },
            SandboxMode::ReadOnly,
            &EgressPolicy::deny_all(),
            true,
            &[],
            &[],
        )?;
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .wrap_err("launch sandboxed ACP agent")?;
        let group = ShellProcessGroup::for_child(&child);
        let input = child
            .stdout
            .take()
            .ok_or_else(|| eyre!("missing agent output"))?;
        let mut output = child
            .stdin
            .take()
            .ok_or_else(|| eyre!("missing agent input"))?;
        let mut reader = BufReader::new(input);
        let result = tokio::select! {
            () = crate::signals::termination() => Err(eyre!("ACP turn interrupted")),
            r = tokio::time::timeout(Duration::from_secs(*timeout),
                exchange(&mut reader, &mut output, cwd, prompt)) =>
                r.unwrap_or_else(|_| Err(eyre!("ACP turn timed out"))),
        };
        drop(output);
        drop(group);
        let _ = child.start_kill();
        tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await
            .wrap_err("timeout reaping ACP agent")?
            .wrap_err("reap ACP agent")?;
        let reply = result?;
        if *json {
            println!("{}", json!({"text":reply, "stopReason":"end_turn"}));
        } else {
            let printable: String = reply
                .chars()
                .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
                .collect();
            println!("{printable}");
        }
        Ok(())
    }
}

async fn exchange(
    reader: &mut (impl AsyncBufRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin + Send),
    cwd: &str,
    prompt: &str,
) -> Result<String> {
    let mut framer = LineFramer::default();
    let mut session = None::<String>;
    let mut answer = String::new();
    let mut remaining = 16 * 1024 * 1024_usize;
    for (id, method) in [(1, "initialize"), (2, "session/new"), (3, "session/prompt")] {
        let params = match id {
            1 => json!({"protocolVersion":1,"clientCapabilities":{},
                "clientInfo":{"name":"epicradle","version":env!("CARGO_PKG_VERSION")}}),
            2 => json!({"cwd":cwd, "mcpServers":[]}),
            _ => json!({"sessionId":session,"prompt":[{"type":"text","text":prompt}]}),
        };
        write_json_line(
            writer,
            &json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
        )
        .await?;
        loop {
            let line = match framer
                .next(reader, MAX_REQUEST_BYTES.min(remaining))
                .await?
            {
                Framed::Line(line) => line,
                Framed::TooLong => bail!("ACP agent exceeded the output limit"),
                Framed::Eof => bail!(
                    "agent disconnected during {method}. Check the executable and native sandbox"
                ),
            };
            remaining = remaining
                .checked_sub(line.len() + 1)
                .ok_or_else(|| eyre!("ACP agent exceeded the output limit"))?;
            let msg: Value = serde_json::from_str(&line).wrap_err("invalid ACP agent message")?;
            if msg["jsonrpc"] != "2.0" {
                bail!("expected a JSON-RPC 2.0 agent message");
            }
            if let Some(callback) = msg.get("method") {
                let params = &msg["params"];
                if let Some(request) = msg.get("id") {
                    // Never run a terminal, access files or grant a permission for a peer.
                    let response = if callback == "session/request_permission" {
                        json!({"jsonrpc":"2.0","id":request,"result":{"outcome":{"outcome":"cancelled"}}})
                    } else {
                        json!({"jsonrpc":"2.0","id":request,"error":{"code":-32601,"message":"Client capability unavailable"}})
                    };
                    write_json_line(writer, &response).await?;
                } else if callback == "session/update" {
                    if id != 3 || params["sessionId"].as_str() != session.as_deref() {
                        bail!("unexpected ACP session update");
                    }
                    let update = &params["update"];
                    if update["sessionUpdate"] == "agent_message_chunk"
                        && update["content"]["type"] == "text"
                    {
                        answer.push_str(
                            update["content"]["text"]
                                .as_str()
                                .ok_or_else(|| eyre!("missing ACP text"))?,
                        );
                    }
                }
                continue;
            }
            if msg["id"] != id || msg.get("error").is_some() || !msg["result"].is_object() {
                bail!("invalid or unsuccessful ACP response to {method}");
            }
            let result = &msg["result"];
            match id {
                1 if result["protocolVersion"] != 1 => bail!("agent does not support ACP v1"),
                2 => {
                    let sid = result["sessionId"]
                        .as_str()
                        .filter(|s| !s.is_empty() && s.len() <= 1024)
                        .ok_or_else(|| eyre!("invalid ACP session ID"))?;
                    session = Some(sid.to_owned());
                }
                3 if result["stopReason"] != "end_turn" => {
                    bail!("ACP agent did not complete its turn")
                }
                _ => {}
            }
            break;
        }
    }
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(id: u8, result: &Value) -> Value {
        json!({"jsonrpc":"2.0", "id":id, "result":result})
    }

    async fn simulate(messages: Vec<Value>) -> (Result<String>, Vec<Value>) {
        let mut wire = Vec::new();
        for msg in messages {
            write_json_line(&mut wire, &msg).await.unwrap();
        }
        let mut sent = Vec::new();
        let result = exchange(&mut wire.as_slice(), &mut sent, "/project", "Review").await;
        let frames = serde_json::Deserializer::from_slice(&sent)
            .into_iter::<Value>()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        (result, frames)
    }

    fn chunk(session: &str, kind: &str, text: &str) -> Value {
        json!({"jsonrpc":"2.0","method":"session/update","params":{
            "sessionId":session, "update":{"sessionUpdate":kind,"content":{"type":"text","text":text}}}})
    }

    #[tokio::test]
    async fn sends_no_tools_and_collects_only_agent_text() {
        let (result, frames) = simulate(vec![
            response(1, &json!({"protocolVersion":1})),
            response(2, &json!({"sessionId":"review"})),
            chunk("review","agent_thought_chunk","hidden"),
            chunk("review","agent_message_chunk","one "),
            json!({"jsonrpc":"2.0","id":3,"method":"session/request_permission","params":{"sessionId":"review"}}),
            json!({"jsonrpc":"2.0","id":"file","method":"fs/read_text_file","params":{}}),
            chunk("review","agent_message_chunk","two"),
            response(3, &json!({"stopReason":"end_turn"})),
        ]).await;
        assert_eq!(result.unwrap(), "one two");
        assert_eq!(frames.len(), 5);
        assert_eq!(frames[0]["params"]["clientCapabilities"], json!({}));
        assert_eq!(
            frames[1]["params"],
            json!({"cwd":"/project","mcpServers":[]})
        );
        assert_eq!(frames[2]["params"]["prompt"][0]["text"], "Review");
        assert_eq!(frames[3]["result"]["outcome"]["outcome"], "cancelled");
        assert_eq!(frames[4]["error"]["code"], -32601);
    }

    #[tokio::test]
    async fn refuses_wrong_session_incomplete_or_mismatched_turn_without_retry() {
        for last in [
            chunk("other", "agent_message_chunk", "wrong session"),
            response(8, &json!({"stopReason":"end_turn"})),
            response(3, &json!({"stopReason":"cancelled"})),
            json!({"jsonrpc":"2.0","id":3,"error":{"code":-1,"message":"failure"}}),
            chunk("review", "agent_message_chunk", "unfinished"),
        ] {
            let (result, frames) = simulate(vec![
                response(1, &json!({"protocolVersion":1})),
                response(2, &json!({"sessionId":"review"})),
                last,
            ])
            .await;
            assert!(result.is_err());
            assert_eq!(frames.len(), 3);
        }
    }
}
