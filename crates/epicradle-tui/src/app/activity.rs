//! Compact activity in the conversation. Runs reference the original transcript
//! so copying, replay and Raw scrollback all use the same request and result.
use super::{Line, Span, Style, Theme, TranscriptEntry, TranscriptKind, cell_prefix};
use unicode_width::UnicodeWidthStr;

fn one_line(text: &str) -> String {
    let text = text.trim();
    let prefix = cell_prefix(text, 160);
    let mut result = prefix.replace(char::is_control, " ");
    if prefix.len() < text.len() {
        result.push('…');
    }
    result
}

#[derive(Clone, Debug)]
pub(super) struct Pending {
    pub request: String,
    pub title: String,
}

impl Pending {
    pub fn new(name: &str, request: String) -> Self {
        Self {
            title: label(name, &request),
            request,
        }
    }
}

impl super::Model {
    pub(super) fn running_tools(&self) -> String {
        if self.pending_calls.len() == 1
            && let Some(call) = self.pending_calls.values().next()
        {
            let action = call.title.strip_prefix("Run ").unwrap_or(&call.title);
            format!("Running · {action}")
        } else {
            format!("Running · {} tools", self.pending_calls.len())
        }
    }
}

/// Use only the redacted request. Unknown tools do not expose arbitrary arguments.
fn label(name: &str, request: &str) -> String {
    let (verb, key) = match name {
        "read_file" => ("Read", "path"),
        "list_dir" => ("List", "path"),
        "file_info" => ("Inspect", "path"),
        "edit_file" => ("Edit", "path"),
        "write_file" => ("Write", "path"),
        "grep_search" => ("Search", "pattern"),
        "glob_files" => ("Find", "pattern"),
        "shell" => ("Run", "command"),
        "task_run" => ("Run", "task"),
        "web_search" => ("Search web", "query"),
        "git_inspect" => ("Git", "action"),
        "mcp_call" => ("MCP", "tool"),
        "apply_patch" => return "Apply patch".into(),
        _ => return one_line(name),
    };
    if let Ok(json) = serde_json::from_str::<serde_json::Value>(request)
        && let Some(value) = json["arguments"][key].as_str()
        && !value.trim().is_empty()
    {
        return format!("{verb} {}", one_line(value));
    }
    one_line(name)
}

pub(super) fn duration(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else {
        format!("{:.1}s", ms as f64 / 1000.0)
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Run {
    pub start: usize,
    pub end: usize,
    pub open: bool,
    counts: [usize; 6],
    failures: usize,
    elapsed: u64,
}

impl Run {
    pub fn new(start: usize) -> Self {
        Self {
            start,
            ..Self::default()
        }
    }

    pub fn grouped(&self) -> bool {
        self.end > self.start + 1
    }

    pub fn record(&mut self, idx: usize, name: &str, error: bool, ms: u64) {
        self.end = idx + 1;
        self.elapsed = self.elapsed.saturating_add(ms);
        self.failures += usize::from(error);
        self.counts[match name {
            "edit_file" | "write_file" | "apply_patch" | "file_manage" => 0,
            "shell" | "task_run" | "bg_process" | "run_harness_script" => 1,
            "read_file" | "file_info" | "list_dir" | "read_output" => 2,
            "grep_search" | "glob_files" | "web_search" | "mcp_search" => 3,
            "session_read" | "session_status" => 4,
            _ => 5,
        }] += 1;
    }

    pub fn summary(&self, t: Theme, width: u16, hover: bool) -> Line<'static> {
        let count = self.counts.iter().sum::<usize>();
        let labels = [
            ("edit", "edits"),
            ("command", "commands"),
            ("read", "reads"),
            ("search", "searches"),
            ("poll", "polls"),
            ("other", "other"),
        ];
        let category = self.counts[..5]
            .iter()
            .position(|&n| n == count)
            .map_or("calls", |i| labels[i].1);
        let arrow = if self.open { '▾' } else { '▸' };
        let mut line = Line::styled(
            format!(" {arrow} {count} {category}"),
            Style::new()
                .fg(if hover { t.hover } else { t.secondary })
                .bold(),
        );
        if self.failures > 0 {
            line.push_span(Span::styled(
                format!(" · {} failed", self.failures),
                Style::new().fg(t.danger).bold(),
            ));
        }
        let mut left = count;
        for (n, (single, plural)) in self.counts.into_iter().zip(labels) {
            if n == 0 || n == count {
                continue;
            }
            let part = format!(" · {n} {}", if n == 1 { single } else { plural });
            if line.width() + part.width() > usize::from(width) {
                if left < count && line.width() + 4 + left.to_string().len() <= usize::from(width) {
                    line.push_span(Span::styled(format!(" · +{left}"), t.muted_style()));
                }
                break;
            }
            line.push_span(Span::styled(part, t.muted_style()));
            left -= n;
        }
        // These may have run concurrently. This is the sum of tool times.
        timed(line, &format!("Σ {}", duration(self.elapsed)), width, t)
    }
}

fn timed(mut line: Line<'static>, time: &str, width: u16, t: Theme) -> Line<'static> {
    let room = usize::from(width).saturating_sub(line.width());
    if room >= time.width() + 3 {
        line.push_span(Span::styled(format!("{time:>room$}"), t.muted_style()));
    }
    line
}

pub(super) fn header(
    entry: &TranscriptEntry,
    nested: bool,
    width: u16,
    t: Theme,
    hover: bool,
) -> Line<'static> {
    let TranscriptKind::Tool {
        is_error,
        expanded,
        duration_ms,
        ..
    } = entry.kind
    else {
        unreachable!()
    };
    let indent = if nested { "   " } else { " " };
    let arrow = if expanded { '▾' } else { '▸' };
    let state = if is_error { "Failed · " } else { "" };
    let color = if is_error {
        t.danger
    } else if hover {
        t.hover
    } else {
        t.text
    };
    let mut line = Line::from(vec![
        Span::styled(
            format!("{indent}{arrow} "),
            Style::new().fg(if hover { t.hover } else { t.secondary }),
        ),
        Span::styled(state, Style::new().fg(t.danger).bold()),
    ]);
    let room = usize::from(width).saturating_sub(line.width());
    let title = if entry.title.width() > room {
        format!("{}…", cell_prefix(&entry.title, room.saturating_sub(1)))
    } else {
        entry.title.clone()
    };
    line.push_span(Span::styled(title, Style::new().fg(color)));
    timed(line, &duration(duration_ms), width, t)
}

pub(super) fn failure(detail: &str, t: Theme) -> Line<'static> {
    let reason = detail
        .lines()
        .find(|s| !s.trim().is_empty())
        .unwrap_or("No output");
    Line::styled(
        format!("     ╰ {}", one_line(reason)),
        Style::new().fg(t.danger),
    )
}
