//! In-loop sandboxed `c8` lifecycle [`HookBus`] executing `hooks.json` handlers with JSON stdin.

use std::path::Path;
use std::time::Duration;

use epicradle_sandbox::{EgressPolicy, SandboxMode, run_sandboxed_shell_with_input};
use epicradle_types::HarnessTree;
use serde_json::{Value, json};

const HOOK_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_HOOK_NOTE_BYTES: usize = 2048;

/// Decision produced by evaluating blocking `c8` hooks (`PreToolUse`, `UserPromptSubmit`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookDecision {
    /// Proceed with execution.
    Allow,
    /// Block execution before it runs.
    Deny,
}

/// Outcome returned by [`HookBus::run_pre_tool`] and [`HookBus::run_user_prompt_submit`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookOutcome {
    /// Whether execution may proceed.
    pub decision: HookDecision,
    /// Human-readable denial reason or non-empty diagnostic stdout note when allowed.
    pub message: String,
    /// Identifier of the hook rule that produced a denial (empty when allowed).
    pub hook_label: String,
}

impl HookOutcome {
    /// Constructs an allowing outcome with no diagnostic note.
    #[must_use]
    pub const fn allow() -> Self {
        Self {
            decision: HookDecision::Allow,
            message: String::new(),
            hook_label: String::new(),
        }
    }

    /// Returns `true` when the hook allowed execution.
    #[must_use]
    pub const fn is_allowed(&self) -> bool {
        matches!(self.decision, HookDecision::Allow)
    }
}

#[derive(Debug, Clone)]
struct HookRule {
    matcher: Option<HookMatcher>,
    commands: Vec<String>,
}

impl HookRule {
    fn matches(&self, key: &str) -> bool {
        self.matcher.as_ref().is_none_or(|m| m.matches(key))
    }
}

/// A `hooks.json` matcher: `|`-separated alternatives, each a `*` glob (`Edit`, `mcp__*`,
/// `*file*`) or, when it uses other regex syntax (`Notebook.*`, `(read|write)_file`), a regex
/// anchored to the whole key. Claude Code hook files use both forms, and a security hook whose
/// matcher silently never matched would fail open.
#[derive(Debug, Clone)]
enum HookMatcher {
    Any,
    Alternatives(Vec<MatcherAlt>),
}

#[derive(Debug, Clone)]
enum MatcherAlt {
    Glob(String),
    Regex(regex::Regex),
}

impl HookMatcher {
    fn parse(raw: &str) -> Self {
        let pattern = raw.trim();
        if pattern.is_empty() || pattern == "*" {
            return Self::Any;
        }
        let is_glob = |alt: &str| {
            alt.chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '*' | '_' | '-' | ':' | '/'))
        };
        if pattern.split('|').all(|alt| is_glob(alt.trim())) {
            return Self::Alternatives(
                pattern
                    .split('|')
                    .map(|alt| MatcherAlt::Glob(alt.trim().to_owned()))
                    .collect(),
            );
        }
        // Compile the whole pattern so grouped alternation such as `(read|write)_file` works.
        match regex::Regex::new(&format!("^(?:{pattern})$")) {
            Ok(re) => Self::Alternatives(vec![MatcherAlt::Regex(re)]),
            Err(err) => {
                // Not a valid regex either: run the hook for every key rather than skip it.
                tracing::warn!(
                    "hooks.json matcher `{pattern}` is not a valid pattern ({err}); running it for every tool"
                );
                Self::Any
            }
        }
    }

    fn matches(&self, key: &str) -> bool {
        match self {
            Self::Any => true,
            Self::Alternatives(alts) => alts.iter().any(|alt| match alt {
                MatcherAlt::Regex(re) => re.is_match(key),
                MatcherAlt::Glob(glob) => glob_matches(glob, key),
            }),
        }
    }
}

fn glob_matches(pattern: &str, key: &str) -> bool {
    if pattern.is_empty() || pattern == "*" {
        return true;
    }
    if let Some(mid) = pattern.strip_prefix('*').and_then(|s| s.strip_suffix('*')) {
        return key.contains(mid);
    }
    if let Some(prefix) = pattern.strip_suffix('*') {
        return key.starts_with(prefix);
    }
    if let Some(suffix) = pattern.strip_prefix('*') {
        return key.ends_with(suffix);
    }
    pattern == key
}

/// Longest string value passed to a hook in `tool_input`. Longer values are cut and say so.
const MAX_HOOK_ARG_CHARS: usize = 16 * 1024;

/// Builds the `tool_input` object hooks receive: every argument the model passed, plus the
/// resolved `target`. Hooks that guard a tool need the real arguments (a file's new content, a
/// patch, a command), not just the target path.
pub(crate) fn hook_tool_input(target: &str, arguments: &Value) -> Value {
    fn clip(value: &Value) -> Value {
        match value {
            Value::String(text) if text.chars().count() > MAX_HOOK_ARG_CHARS => {
                let head: String = text.chars().take(MAX_HOOK_ARG_CHARS).collect();
                let rest = text.chars().count() - MAX_HOOK_ARG_CHARS;
                Value::String(format!("{head}... [+{rest} chars not shown]"))
            }
            Value::Array(items) => Value::Array(items.iter().map(clip).collect()),
            Value::Object(map) => {
                Value::Object(map.iter().map(|(k, v)| (k.clone(), clip(v))).collect())
            }
            other => other.clone(),
        }
    }
    let mut input = match clip(arguments) {
        Value::Object(map) => map,
        Value::Null => serde_json::Map::new(),
        other => {
            let mut map = serde_json::Map::new();
            map.insert("value".into(), other);
            map
        }
    };
    input.insert("target".into(), Value::String(target.to_owned()));
    Value::Object(input)
}

/// Runtime dispatcher for declarative `c8` `hooks.json` lifecycle hooks.
#[derive(Debug, Default, Clone)]
pub struct HookBus {
    pre_tool_use: Vec<HookRule>,
    post_tool_use: Vec<HookRule>,
    user_prompt_submit: Vec<HookRule>,
    stop: Vec<HookRule>,
}

impl HookBus {
    /// Parses `PreToolUse`, `PostToolUse`, `UserPromptSubmit`, and `Stop` rules from `hooks_file`
    /// inside `tree`.
    #[must_use]
    pub fn from_tree(tree: &HarnessTree, hooks_file: Option<&str>) -> Self {
        let path = hooks_file.unwrap_or("hooks.json");
        let Some(raw) = tree.get(path) else {
            return Self::default();
        };
        let Ok(doc) = serde_json::from_str::<Value>(raw) else {
            return Self::default();
        };
        let Some(hooks_obj) = doc.get("hooks").and_then(Value::as_object) else {
            return Self::default();
        };

        Self {
            pre_tool_use: parse_event_rules(hooks_obj.get("PreToolUse")),
            post_tool_use: parse_event_rules(hooks_obj.get("PostToolUse")),
            user_prompt_submit: parse_event_rules(hooks_obj.get("UserPromptSubmit")),
            stop: parse_event_rules(hooks_obj.get("Stop")),
        }
    }

    /// Returns total number of parsed command handlers across all supported lifecycle events.
    #[must_use]
    pub fn handler_count(&self) -> usize {
        self.pre_tool_use
            .iter()
            .chain(self.post_tool_use.iter())
            .chain(self.user_prompt_submit.iter())
            .chain(self.stop.iter())
            .map(|r| r.commands.len())
            .sum()
    }

    /// Runs matching `PreToolUse` command hooks inside a read-only, network-disabled OS sandbox,
    /// piping structured JSON event metadata on `stdin`.
    ///
    /// Untrusted workspaces never execute repository-defined hooks.
    pub async fn run_pre_tool(
        &self,
        workspace: &Path,
        tool_name: &str,
        target: &str,
        repo_trusted: bool,
        strict_sandbox: bool,
    ) -> HookOutcome {
        self.run_pre_tool_with_input(
            workspace,
            tool_name,
            target,
            &Value::Null,
            repo_trusted,
            strict_sandbox,
        )
        .await
    }

    /// Like [`Self::run_pre_tool`], and also passes the tool call's full `arguments` to the hook
    /// in `tool_input` (long strings are clipped).
    pub async fn run_pre_tool_with_input(
        &self,
        workspace: &Path,
        tool_name: &str,
        target: &str,
        arguments: &Value,
        repo_trusted: bool,
        strict_sandbox: bool,
    ) -> HookOutcome {
        if !repo_trusted || self.pre_tool_use.is_empty() {
            return HookOutcome::allow();
        }
        let payload = json!({
            "hook_event_name": "PreToolUse",
            "tool_name": tool_name,
            "tool_input": hook_tool_input(target, arguments),
            "cwd": workspace.display().to_string(),
        })
        .to_string();

        run_blocking_rules(
            &self.pre_tool_use,
            workspace,
            "PreToolUse",
            tool_name,
            target,
            payload.as_bytes(),
            strict_sandbox,
        )
        .await
    }

    /// Runs matching `PostToolUse` command hooks inside a read-only, network-disabled OS sandbox.
    ///
    /// Non-empty stdout notes are returned to append to the tool observation; failures are non-fatal.
    pub async fn run_post_tool(
        &self,
        workspace: &Path,
        tool_name: &str,
        target: &str,
        repo_trusted: bool,
        strict_sandbox: bool,
    ) -> Option<String> {
        self.run_post_tool_with_input(
            workspace,
            tool_name,
            target,
            &Value::Null,
            repo_trusted,
            strict_sandbox,
        )
        .await
    }

    /// Like [`Self::run_post_tool`], and also passes the tool call's full `arguments` to the hook
    /// in `tool_input` (long strings are clipped).
    pub async fn run_post_tool_with_input(
        &self,
        workspace: &Path,
        tool_name: &str,
        target: &str,
        arguments: &Value,
        repo_trusted: bool,
        strict_sandbox: bool,
    ) -> Option<String> {
        if !repo_trusted || self.post_tool_use.is_empty() {
            return None;
        }
        let payload = json!({
            "hook_event_name": "PostToolUse",
            "tool_name": tool_name,
            "tool_input": hook_tool_input(target, arguments),
            "cwd": workspace.display().to_string(),
        })
        .to_string();

        run_advisory_rules(
            &self.post_tool_use,
            workspace,
            "PostToolUse",
            tool_name,
            target,
            payload.as_bytes(),
            strict_sandbox,
        )
        .await
    }

    /// Runs matching `UserPromptSubmit` hooks inside a read-only, network-disabled OS sandbox.
    ///
    /// Non-zero exit denies turn submission; exit 0 collects optional stdout context notes.
    pub async fn run_user_prompt_submit(
        &self,
        workspace: &Path,
        session_id: &str,
        prompt: &str,
        repo_trusted: bool,
        strict_sandbox: bool,
    ) -> HookOutcome {
        if !repo_trusted || self.user_prompt_submit.is_empty() {
            return HookOutcome::allow();
        }
        let payload = json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": session_id,
            "prompt": prompt,
            "cwd": workspace.display().to_string(),
        })
        .to_string();

        run_blocking_rules(
            &self.user_prompt_submit,
            workspace,
            "UserPromptSubmit",
            "",
            session_id,
            payload.as_bytes(),
            strict_sandbox,
        )
        .await
    }

    /// Runs matching `Stop` hooks after a turn completes inside a read-only, network-disabled OS sandbox.
    pub async fn run_stop(
        &self,
        workspace: &Path,
        session_id: &str,
        finish_reason: &str,
        repo_trusted: bool,
        strict_sandbox: bool,
    ) -> Option<String> {
        if !repo_trusted || self.stop.is_empty() {
            return None;
        }
        let payload = json!({
            "hook_event_name": "Stop",
            "session_id": session_id,
            "finish_reason": finish_reason,
            "cwd": workspace.display().to_string(),
        })
        .to_string();

        run_advisory_rules(
            &self.stop,
            workspace,
            "Stop",
            finish_reason,
            session_id,
            payload.as_bytes(),
            strict_sandbox,
        )
        .await
    }
}

async fn run_blocking_rules(
    rules: &[HookRule],
    workspace: &Path,
    event_name: &str,
    match_key: &str,
    target: &str,
    stdin_bytes: &[u8],
    strict_sandbox: bool,
) -> HookOutcome {
    let mut notes = Vec::new();
    for (idx, rule) in rules.iter().enumerate() {
        if !rule.matches(match_key) {
            continue;
        }
        for command in &rule.commands {
            let wrapped = wrap_hook_command(event_name, match_key, target, command);
            let label = format!("c8-hook:{event_name}[{idx}]");
            match run_sandboxed_shell_with_input(
                workspace,
                &wrapped,
                SandboxMode::ReadOnly,
                &EgressPolicy::deny_all(),
                HOOK_TIMEOUT,
                strict_sandbox,
                Some(stdin_bytes),
            )
            .await
            {
                Ok(out) if out.exit_code == 0 => {
                    let trimmed = out.stdout.trim();
                    if !trimmed.is_empty() {
                        notes.push(trimmed.to_owned());
                    }
                }
                Ok(out) => {
                    let detail = if out.stderr.trim().is_empty() {
                        out.stdout.trim().to_owned()
                    } else {
                        out.stderr.trim().to_owned()
                    };
                    let msg = if detail.is_empty() {
                        format!("blocked by `{label}` (exit code {})", out.exit_code)
                    } else {
                        format!("blocked by `{label}` (exit {}): {detail}", out.exit_code)
                    };
                    return HookOutcome {
                        decision: HookDecision::Deny,
                        message: truncate_utf8(msg, MAX_HOOK_NOTE_BYTES),
                        hook_label: label,
                    };
                }
                Err(err) => {
                    return HookOutcome {
                        decision: HookDecision::Deny,
                        message: format!("hook `{label}` failed: {err}"),
                        hook_label: label,
                    };
                }
            }
        }
    }

    HookOutcome {
        decision: HookDecision::Allow,
        message: if notes.is_empty() {
            String::new()
        } else {
            truncate_utf8(notes.join("\n"), MAX_HOOK_NOTE_BYTES)
        },
        hook_label: String::new(),
    }
}

async fn run_advisory_rules(
    rules: &[HookRule],
    workspace: &Path,
    event_name: &str,
    match_key: &str,
    target: &str,
    stdin_bytes: &[u8],
    strict_sandbox: bool,
) -> Option<String> {
    let mut notes = Vec::new();
    for rule in rules {
        if !rule.matches(match_key) {
            continue;
        }
        for command in &rule.commands {
            let wrapped = wrap_hook_command(event_name, match_key, target, command);
            if let Ok(out) = run_sandboxed_shell_with_input(
                workspace,
                &wrapped,
                SandboxMode::ReadOnly,
                &EgressPolicy::deny_all(),
                HOOK_TIMEOUT,
                strict_sandbox,
                Some(stdin_bytes),
            )
            .await
            {
                let trimmed = out.stdout.trim();
                if !trimmed.is_empty() {
                    notes.push(trimmed.to_owned());
                }
            }
        }
    }

    if notes.is_empty() {
        None
    } else {
        Some(truncate_utf8(notes.join("\n"), MAX_HOOK_NOTE_BYTES))
    }
}

fn parse_event_rules(entries: Option<&Value>) -> Vec<HookRule> {
    let Some(arr) = entries.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut rules = Vec::new();
    for entry in arr {
        let matcher = entry
            .get("matcher")
            .and_then(Value::as_str)
            .map(HookMatcher::parse);
        let Some(handlers) = entry.get("hooks").and_then(Value::as_array) else {
            continue;
        };
        let mut commands = Vec::new();
        for handler in handlers {
            if handler.get("type").and_then(Value::as_str) == Some("command")
                && let Some(cmd) = handler.get("command").and_then(Value::as_str)
                && !cmd.trim().is_empty()
            {
                commands.push(cmd.trim().to_owned());
            }
        }
        if !commands.is_empty() {
            rules.push(HookRule { matcher, commands });
        }
    }
    rules
}

fn wrap_hook_command(event: &str, tool_name: &str, target: &str, command: &str) -> String {
    format!(
        "export EPICRADLE_HOOK_EVENT={} EPICRADLE_TOOL_NAME={} EPICRADLE_TOOL_TARGET={}; {}",
        shell_quote(event),
        shell_quote(tool_name),
        shell_quote(target),
        command
    )
}

fn shell_quote(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('\'');
    for ch in raw.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

fn truncate_utf8(mut s: String, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
    s.push_str("...[truncated]");
    s
}

#[cfg(test)]
mod tests {
    use super::{MAX_HOOK_ARG_CHARS, Value, hook_tool_input};

    #[test]
    fn hook_tool_input_carries_full_arguments_and_clips_huge_values() {
        let args = serde_json::json!({
            "path": "src/a.rs",
            "content": "x".repeat(MAX_HOOK_ARG_CHARS + 10),
        });
        let input = hook_tool_input("src/a.rs", &args);
        assert_eq!(input["path"], "src/a.rs");
        assert_eq!(input["target"], "src/a.rs");
        let content = input["content"].as_str().unwrap();
        assert!(content.ends_with("[+10 chars not shown]"), "{content}");
        assert_eq!(hook_tool_input("t", &Value::Null)["target"], "t");
    }

    use super::HookMatcher;

    #[test]
    fn matchers_accept_alternation_globs_and_regexes() {
        let edit_or_write = HookMatcher::parse("edit_file|write_file");
        assert!(edit_or_write.matches("edit_file"));
        assert!(edit_or_write.matches("write_file"));
        assert!(!edit_or_write.matches("read_file"));

        let mcp = HookMatcher::parse("mcp__*| shell ");
        assert!(mcp.matches("mcp__github__create_issue"));
        assert!(mcp.matches("shell"));
        assert!(!mcp.matches("shell_exec"));

        let regex = HookMatcher::parse("(read|write)_file");
        assert!(regex.matches("read_file"));
        assert!(regex.matches("write_file"));
        assert!(!regex.matches("xread_file"), "regexes match the whole name");

        let dotted = HookMatcher::parse("Notebook.*");
        assert!(dotted.matches("NotebookEdit"));
        assert!(!dotted.matches("Edit"));
    }

    #[test]
    fn an_unparseable_matcher_runs_for_every_tool_instead_of_none() {
        let broken = HookMatcher::parse("shell(");
        assert!(broken.matches("shell"));
        assert!(broken.matches("write_file"));
    }
}
