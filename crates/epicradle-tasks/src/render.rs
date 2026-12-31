//! The text the model reads: a task list, one task in detail, and the result of a run. Kept in
//! one place and pure so what a call costs in tokens is easy to see and to test.

use std::fmt::Write as _;
use std::time::Duration;

use crate::catalog::{Catalog, CatalogEntry};
use crate::model::{Safety, TaskInfo};

/// Most tasks listed per runner before the rest is counted.
const MAX_LISTED: usize = 200;
/// Lines of output kept after a successful run.
const SUCCESS_TAIL_LINES: usize = 20;
/// Lines of output kept after a failed run.
const FAILURE_TAIL_LINES: usize = 80;
/// Longest line shown, in characters.
const MAX_LINE_CHARS: usize = 400;
/// Most bytes of output returned when everything is asked for.
const MAX_ALL_BYTES: usize = 64 * 1024;

/// The task list: each runner, its file, and one line per public task.
#[must_use]
pub fn render_list(catalog: &Catalog) -> String {
    if catalog.entries.is_empty() {
        return "No task file found (justfile, Taskfile.yml, Makefile or package.json scripts) in this directory.".into();
    }
    let mut out = String::new();
    for entry in &catalog.entries {
        let _ = writeln!(out, "{} ({})", entry.source.runner, entry.source.file);
        if let Some(error) = &entry.error {
            let _ = writeln!(out, "  cannot list: {error}");
            continue;
        }
        let public: Vec<&TaskInfo> = entry.tasks.iter().filter(|t| !t.private).collect();
        if public.is_empty() {
            out.push_str("  (no tasks)\n");
        }
        for task in public.iter().take(MAX_LISTED) {
            let _ = writeln!(out, "  {}", task_line(task));
        }
        if public.len() > MAX_LISTED {
            let _ = writeln!(out, "  … {} more", public.len() - MAX_LISTED);
        }
    }
    out
}

fn task_line(task: &TaskInfo) -> String {
    let mut line = task.signature();
    if !task.summary.is_empty() {
        let _ = write!(line, " — {}", clip(&task.summary, 120));
    }
    if task.safety != Safety::Unknown {
        let _ = write!(line, " {{{}}}", task.safety.as_str());
    }
    line
}

/// One task in full: where it comes from, what it takes, what the file says about its safety,
/// the command that would run and the task's own source.
#[must_use]
pub fn render_detail(
    entry: &CatalogEntry,
    task: &TaskInfo,
    command: &str,
    definition: Option<&str>,
) -> String {
    let mut out = format!(
        "{} {} ({}, {})\n",
        task.runner,
        task.signature(),
        entry.source.file,
        task.safety.as_str()
    );
    if !task.summary.is_empty() {
        let _ = writeln!(out, "{}", task.summary);
    }
    let _ = writeln!(out, "runs: {command}");
    if let Some(note) = &task.unsupported {
        let _ = writeln!(out, "note: {note}");
    }
    if let Some(text) = definition.filter(|t| !t.trim().is_empty()) {
        out.push_str("definition:\n");
        for line in text.lines().take(60) {
            let _ = writeln!(out, "  {}", clip(line, MAX_LINE_CHARS));
        }
        if text.lines().count() > 60 {
            out.push_str("  …\n");
        }
    }
    out
}

/// What happened in one run, for [`render_result`].
#[derive(Debug, Clone)]
pub struct RunReport<'a> {
    /// Runner id.
    pub runner: &'a str,
    /// Task name.
    pub task: &'a str,
    /// Exit code; `None` when the process was killed (timeout, signal).
    pub exit_code: Option<i32>,
    /// Whether the time limit ended it.
    pub timed_out: bool,
    /// The limit, for the message.
    pub timeout: Duration,
    /// Wall time.
    pub duration: Duration,
    /// Everything it printed, both streams, in order as far as the host could keep it.
    pub output: &'a str,
    /// Where the whole output was saved, workspace-relative.
    pub log_path: Option<&'a str>,
    /// Whether it ran with a read-only workspace.
    pub read_only_sandbox: bool,
    /// Return the output, not just its end, even after success.
    pub show_all: bool,
    /// Something the host wants the reader to know about this run (how to allow a blocked write).
    pub note: Option<&'a str>,
}

/// The result as the model reads it, and whether it counts as an error.
///
/// Success is one line and the last few lines of output (the test summary). Failure is the last
/// part of the output and where the rest is. The whole output is in the log either way.
#[must_use]
pub fn render_result(report: &RunReport<'_>) -> (String, bool) {
    let ok = !report.timed_out && report.exit_code == Some(0);
    let lines: Vec<&str> = report.output.lines().collect();
    let status = if report.timed_out {
        format!("TIMED OUT after {}", fmt_duration(report.timeout))
    } else {
        match report.exit_code {
            Some(0) => "ok".to_owned(),
            Some(code) => format!("FAILED exit {code}"),
            None => "FAILED (killed by a signal)".to_owned(),
        }
    };
    let mut out = format!(
        "{status}: {} ({}) · {} · {} lines\n",
        report.task,
        report.runner,
        fmt_duration(report.duration),
        lines.len()
    );
    let keep = if report.show_all {
        usize::MAX
    } else if ok {
        SUCCESS_TAIL_LINES
    } else {
        FAILURE_TAIL_LINES
    };
    let start = lines.len().saturating_sub(keep);
    let mut shown = String::new();
    for line in &lines[start..] {
        let _ = writeln!(shown, "{}", clip(line, MAX_LINE_CHARS));
    }
    if shown.len() > MAX_ALL_BYTES {
        let mut cut = shown.len() - MAX_ALL_BYTES;
        while !shown.is_char_boundary(cut) {
            cut += 1;
        }
        shown = format!("[earlier output cut]\n{}", &shown[cut..]);
    }
    if start > 0 {
        let _ = writeln!(out, "[{start} earlier lines not shown]");
    }
    out.push_str(&shown);
    if !ok && report.read_only_sandbox && mentions_denied_write(report.output) {
        out.push_str("note: this task is declared read_only, so it ran with a read-only workspace and a write was refused. If it must write, its task file's safety class is wrong.\n");
    }
    if let Some(note) = report.note {
        let _ = writeln!(out, "{note}");
    }
    if let Some(log) = report.log_path
        && (start > 0 || !ok)
    {
        let _ = writeln!(
            out,
            "full output: {log} (read it with read_file `tail_lines` or `ranges`, or grep_search)"
        );
    }
    (out, !ok)
}

fn mentions_denied_write(output: &str) -> bool {
    [
        "Read-only file system",
        "Operation not permitted",
        "Permission denied",
    ]
    .iter()
    .any(|needle| output.contains(needle))
}

fn clip(line: &str, max: usize) -> String {
    if line.chars().count() <= max {
        return line.to_owned();
    }
    let head: String = line.chars().take(max).collect();
    format!("{head}…")
}

fn fmt_duration(d: Duration) -> String {
    let secs = d.as_secs_f64();
    if secs < 10.0 {
        format!("{secs:.1}s")
    } else if secs < 120.0 {
        format!("{secs:.0}s")
    } else {
        format!("{}m{:02}s", d.as_secs() / 60, d.as_secs() % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(exit: Option<i32>, output: &str) -> RunReport<'_> {
        RunReport {
            runner: "must",
            task: "suite",
            exit_code: exit,
            timed_out: false,
            timeout: Duration::from_secs(600),
            duration: Duration::from_millis(4200),
            output,
            log_path: Some(".epicradle/state/tasks/must-suite.log"),
            read_only_sandbox: false,
            show_all: false,
            note: None,
        }
    }

    fn many(n: usize) -> String {
        (1..=n).fold(String::new(), |mut s, i| {
            let _ = writeln!(s, "line {i}");
            s
        })
    }

    #[test]
    fn success_is_a_line_and_the_end_and_failure_keeps_more() {
        let long = many(100);
        let (ok, is_error) = render_result(&report(Some(0), &long));
        assert!(!is_error);
        assert!(
            ok.starts_with("ok: suite (must) · 4.2s · 100 lines"),
            "{ok}"
        );
        assert!(
            ok.contains("[80 earlier lines not shown]")
                && ok.contains("line 100")
                && !ok.contains("line 80\n")
        );
        assert!(ok.contains("full output: .epicradle/state/tasks/must-suite.log"));

        let (bad, is_error) = render_result(&report(Some(101), &long));
        assert!(
            is_error && bad.starts_with("FAILED exit 101: suite"),
            "{bad}"
        );
        assert!(bad.contains("line 21\n") && !bad.contains("line 20\n"));

        // A short, clean run needs no pointer to a log.
        let (short, _) = render_result(&report(Some(0), "done\n"));
        assert!(!short.contains("full output"), "{short}");
    }

    #[test]
    fn a_timeout_and_a_refused_write_are_explained() {
        let mut r = report(None, "partial\n");
        r.timed_out = true;
        let (text, is_error) = render_result(&r);
        assert!(
            is_error && text.starts_with("TIMED OUT after 10m00s"),
            "{text}"
        );

        let mut r = report(Some(1), "error: Read-only file system (os error 30)\n");
        r.read_only_sandbox = true;
        let (text, _) = render_result(&r);
        assert!(text.contains("declared read_only"), "{text}");
    }

    #[test]
    fn the_detail_notes_what_the_adapter_cannot_bind() {
        let mut task = TaskInfo {
            runner: "just".into(),
            name: "opt".into(),
            summary: String::new(),
            params: Vec::new(),
            safety: Safety::Unknown,
            private: false,
            definition: None,
            unsupported: None,
        };
        let entry = CatalogEntry {
            source: crate::Source {
                runner: "just",
                dir: "/w".into(),
                file: "justfile".into(),
                text: String::new(),
                detail: std::collections::BTreeMap::new(),
            },
            tasks: vec![task.clone()],
            error: None,
        };
        let plain = render_detail(&entry, &task, "just opt", None);
        assert!(!plain.contains("note:"), "{plain}");
        task.unsupported = Some("takes options; use extra".into());
        let text = render_detail(&entry, &task, "just opt", Some("echo"));
        let runs = text.find("runs: just opt\n").expect("runs line");
        let note = text
            .find("note: takes options; use extra\n")
            .expect("note line");
        assert!(
            note > runs && note < text.find("definition:").unwrap(),
            "{text}"
        );
    }

    #[test]
    fn a_very_long_line_is_clipped() {
        let line = "x".repeat(5000);
        let (text, _) = render_result(&report(Some(0), &line));
        assert!(text.len() < 1000, "{}", text.len());
    }
}
