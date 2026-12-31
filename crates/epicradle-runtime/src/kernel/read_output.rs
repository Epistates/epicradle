//! `read_output`: reads back the part of a long tool result that was left out of the conversation.
use std::fmt::Write as _;
use std::str::FromStr;

use super::{
    EventKind, LocalKernel, SessionId, ToolCall, ToolCallId, ToolExecution, ToolOutput, TrustLevel,
};

/// Most lines one pattern search returns.
const MAX_MATCHES: usize = 300;

impl LocalKernel {
    /// Returns a line range, or the lines that match a pattern, from a stored tool result.
    ///
    /// Only results produced in `session_id` or by one of its workers can be read. The result
    /// carries the trust level of the original, so text from the web, an MCP server or the
    /// repository comes back as the same kind of text.
    pub(super) fn read_stored_output(
        &self,
        session_id: SessionId,
        call: &ToolCall,
    ) -> ToolExecution {
        let fail = |message: String| ToolExecution {
            output: ToolOutput::err(message),
            snapshots: Vec::new(),
        };
        let args = &call.arguments;
        let Some(reference) = args.get("ref").and_then(serde_json::Value::as_str) else {
            return fail(
                "read_output needs `ref`: the reference in the \"are not shown here\" note of the result you want to read.".into(),
            );
        };
        let Ok(call_id) = ToolCallId::from_str(reference.trim()) else {
            return fail(format!(
                "`{}` is not a result reference. Copy `ref` from the \"are not shown here\" note of the result.",
                reference.trim()
            ));
        };
        let pattern = args
            .get("pattern")
            .and_then(serde_json::Value::as_str)
            .filter(|p| !p.is_empty());
        let line_arg = |key: &str| {
            args.get(key)
                .and_then(serde_json::Value::as_u64)
                .map(|v| v as usize)
        };
        let (start_arg, end_arg) = (line_arg("start_line"), line_arg("end_line"));

        let Some((tool_name, trust, full)) = self.find_stored_output(session_id, call_id) else {
            return fail(
                "No stored result has that reference in this session or its workers. Use the reference from the note in the result.".into(),
            );
        };
        let Some(bytes) = self.cas.get(&full).ok().flatten() else {
            return fail("The stored result is no longer available.".into());
        };
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.lines().collect();
        let total = lines.len();
        let start = start_arg.unwrap_or(1).max(1);
        let end = end_arg.unwrap_or(total).min(total);
        if start > total.max(1) || start > end {
            return fail(format!(
                "That range is outside the result: it has {total} lines. Ask for lines 1 to {total}."
            ));
        }

        let mut out = String::new();
        if let Some(pattern) = pattern {
            let regex = regex::RegexBuilder::new(pattern)
                .size_limit(1 << 20)
                .build()
                .or_else(|_| regex::Regex::new(&regex::escape(pattern)));
            let Ok(regex) = regex else {
                return fail("That pattern could not be used. Try a shorter one.".into());
            };
            let mut found = 0usize;
            for (idx, line) in lines.iter().enumerate().take(end).skip(start - 1) {
                if regex.is_match(line) {
                    found += 1;
                    if found <= MAX_MATCHES {
                        let _ = writeln!(out, "{}: {line}", idx + 1);
                    }
                }
            }
            let header = if found == 0 {
                format!(
                    "[No line of the output of {tool_name} (lines {start}-{end} of {total}) matches `{pattern}`.]\n"
                )
            } else if found > MAX_MATCHES {
                format!(
                    "[{found} lines of the output of {tool_name} match `{pattern}`; the first {MAX_MATCHES} follow. Narrow the pattern or the line range to see the rest.]\n"
                )
            } else {
                format!(
                    "[{found} lines of the output of {tool_name} match `{pattern}` (lines {start}-{end} of {total}). Each line starts with its number.]\n"
                )
            };
            out.insert_str(0, &header);
        } else {
            let _ = writeln!(
                out,
                "[Lines {start}-{end} of {total} of the output of {tool_name}.]"
            );
            for line in &lines[start - 1..end] {
                out.push_str(line);
                out.push('\n');
            }
        }
        let mut output = ToolOutput::ok(out);
        output.trust = trust;
        ToolExecution {
            output,
            snapshots: Vec::new(),
        }
    }

    /// The tool name, trust level and stored copy of the result of `call_id`, searched in the
    /// session and in the workers it started.
    fn find_stored_output(
        &self,
        session_id: SessionId,
        call_id: ToolCallId,
    ) -> Option<(String, TrustLevel, epicradle_types::BlobHash)> {
        let mut candidates = vec![session_id];
        let children = self
            .store
            .lock()
            .list_child_sessions(&session_id)
            .unwrap_or_default();
        candidates.extend(
            children
                .into_iter()
                .map(|s| s.id)
                .filter(|id| self.owns_worker(session_id, *id)),
        );
        for candidate in candidates {
            let events = self.store.lock().load_events(&candidate, 1).ok()?;
            let found = events.into_iter().find_map(|env| match env.kind {
                EventKind::ToolCallCompleted {
                    call_id: id,
                    tool_name,
                    output,
                    full_output: Some(full),
                    ..
                } if id == call_id => Some((tool_name, output.trust, full)),
                _ => None,
            });
            if found.is_some() {
                return found;
            }
        }
        None
    }
}
