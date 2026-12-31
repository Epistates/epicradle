//! Literal, in-process operations. Never pass a recognized command to a shell.
use super::{
    Duration, Path, RuntimeError, Tool, ToolContext, ToolDefinition, ToolExecution, ToolFuture,
    ToolOutput, Value, json,
};

pub(super) struct WaitTool;
const MAX_WAIT: Duration = Duration::from_secs(120);

fn duration(raw: &str) -> Option<Duration> {
    standby::time::parse_duration(raw)
        .ok()?
        .to_std()
        .filter(|d| *d <= MAX_WAIT)
}

impl Tool for WaitTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "wait".into(),
            description: "Pause before checking a running task again. Duration examples: 500ms, 2s, 1m15s. Maximum 120 seconds. Does not execute commands.".into(),
            input_schema: json!({"type":"object","properties":{"duration":{"type":"string"}},"required":["duration"],"additionalProperties":false}),
            read_only: true,
        }
    }

    fn execute<'a>(&'a self, _: &'a ToolContext, args: Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let delay = args
                .get("duration")
                .and_then(Value::as_str)
                .and_then(duration)
                .ok_or_else(|| {
                    RuntimeError::Tool("Expected a finite duration up to 120s, e.g. 500ms".into())
                })?;
            tokio::time::sleep(delay).await;
            Ok(ToolExecution {
                output: ToolOutput::ok(format!("Waited {delay:?}")),
                snapshots: vec![],
            })
        })
    }
}

pub(crate) struct Utility {
    delay: Duration,
    limit: Duration,
    output: String,
    status: i32,
}

impl Utility {
    pub(crate) fn parse(command: &str) -> Option<Self> {
        if command.len() > 4096 || command.contains(['\n', '\r', '\0']) {
            return None;
        }
        let words: Vec<_> = command.split_ascii_whitespace().collect();
        let (limit, args) = match words.as_slice() {
            ["timeout", raw, rest @ ..] | ["standby", "timeout", raw, rest @ ..] => {
                let limit = duration(raw)?;
                if limit.is_zero() {
                    return None;
                }
                (limit, rest)
            }
            args => (MAX_WAIT, args),
        };
        let mut op = Self {
            delay: Duration::ZERO,
            limit,
            output: String::new(),
            status: 0,
        };
        match args {
            ["sleep", raw] | ["standby", "sleep", raw] => op.delay = duration(raw)?,
            ["true"] => {}
            ["false"] => op.status = 1,
            ["pwd"] => op.output = "pwd".into(),
            ["date", "-u"] | ["date"] => op.output = "date".into(),
            ["echo", parts @ ..]
                if parts.iter().all(|part| {
                    !part.starts_with('-')
                        && part
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._-/+".contains(&b))
                }) =>
            {
                op.output = format!("{}\n", parts.join(" "));
            }
            _ => return None,
        }
        Some(op)
    }

    pub(crate) async fn run(self, workspace: &Path, budget: Duration) -> ToolExecution {
        let limit = self.limit.min(budget);
        let timed_out = self.delay > limit;
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay.min(limit)).await;
        }
        let status = if timed_out { 124 } else { self.status };
        let text = match self.output.as_str() {
            "pwd" => workspace.display().to_string(),
            "date" => jiff::Timestamp::now().to_string(),
            _ if timed_out => format!("Timed out after {limit:?}"),
            _ => self.output,
        };
        let mut output = ToolOutput::ok(format!("exit: {status} [native]\n{text}"));
        output.is_error = status != 0;
        ToolExecution {
            output,
            snapshots: vec![],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn bounded_wait_never_authorizes_external_commands() {
        for cmd in [
            "sleep infinity",
            "sleep 121s",
            "timeout 1 cargo test",
            "standby timeout 2 sh -c true",
            "sleep 1; true",
            "echo $(pwd)",
            "pwd > out",
            "sleep 1\nfalse",
            "./sleep 1",
        ] {
            assert!(Utility::parse(cmd).is_none(), "{cmd}");
        }
        for cmd in [
            "sleep 1ms",
            "standby sleep 1m1s",
            "timeout 1s pwd",
            "echo done",
            "date -u",
        ] {
            assert!(Utility::parse(cmd).is_some(), "{cmd}");
        }
        let out = Utility::parse("standby timeout 1ms sleep 1s")
            .unwrap()
            .run(Path::new("."), MAX_WAIT)
            .await;
        assert!(out.output.is_error && out.output.content.contains("124"));
    }
}
