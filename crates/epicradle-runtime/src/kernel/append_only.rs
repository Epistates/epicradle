//! Keeps every request an extension of the one before it.
//!
//! On models with preserved thinking, each thinking block is signed against `system`, `tools` and
//! every earlier message. A change to anything already sent makes that thinking invalid, and it
//! also breaks the prompt cache on every provider. So within a session:
//!
//! - `system` and `tools` are pinned at the first request and sent unchanged afterwards. A
//!   harness that changes later is announced in a stored message at the end.
//! - Everything the kernel adds to the model's input (turn context, the meter line, harness
//!   updates) is stored as an event where it was first sent, and replay puts it back there.
//! - Text that people other than the operator can edit (workspace instruction files, stored
//!   memory facts) stays out of `system` and out of user message text unless the user trusts it.
//!   It is sent as a tool call epiCradle writes and the call's result, placed after the next user
//!   message, and a changed version is a new pair with a new id.
//! - Instructions from the operator (role guidance, harness updates) are system messages that
//!   stay where they were first sent.
//! - Images the request budget left out stay out.
//!
//! Compaction is the one place the history is allowed to change. See `history_at_head`.
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use super::{
    BlobHash, BudgetLedger, ContentBlock, ContextBundle, EventKind, LocalKernel, Message, Role,
    RuntimeError, SessionId, TrustLevel, TurnId,
};
use epicradle_harness::MemoryDocument;
use epicradle_types::{
    MemoryFact, MemoryTier, ModelInputSource, ToolCall, ToolCallId, ToolDefinition, ToolOutput,
};

/// The `system` text and tool list a session sends on every request.
pub(super) struct PinnedRequest {
    pub system: String,
    pub system_hash: BlobHash,
    pub tools: Vec<ToolDefinition>,
    /// Whether the workspace instruction files are sent in messages. A session pinned before
    /// that has them in `system`.
    pub workspace_text_in_messages: bool,
}

impl LocalKernel {
    /// Returns the `system` text and tools this session pinned. When it has not pinned yet (a new
    /// session, or one from before pinning existed) the current ones are returned with `true`,
    /// and the caller stores them with [`Self::store_pin`] before the first request. A new pin
    /// must be compiled without the workspace instruction files (see
    /// [`LocalKernel::session_context_bundle`]).
    pub(super) fn load_or_make_pin(
        &self,
        session_id: &SessionId,
        system: &str,
    ) -> Result<(PinnedRequest, bool), RuntimeError> {
        if let Some(pin) = self.load_pin(session_id)? {
            return Ok((pin, false));
        }
        Ok((
            PinnedRequest {
                system: system.to_owned(),
                system_hash: BlobHash::digest(system.as_bytes()),
                tools: self.new_pin_tools(*session_id)?,
                workspace_text_in_messages: true,
            },
            true,
        ))
    }

    /// Return the original request prefix without rebuilding the current registry.
    pub(super) fn load_pin(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<PinnedRequest>, RuntimeError> {
        let stored = self
            .store
            .lock()
            .latest_event(session_id, "request_pinned")?;
        if let Some(EventKind::RequestPinned {
            system: system_hash,
            tools: tools_hash,
            workspace_text_in_messages,
        }) = stored.map(|env| env.kind)
        {
            let loaded = self
                .cas
                .get(&system_hash)
                .ok()
                .flatten()
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .zip(
                    self.cas
                        .get(&tools_hash)
                        .ok()
                        .flatten()
                        .and_then(|bytes| serde_json::from_slice(&bytes).ok()),
                );
            if let Some((system, tools)) = loaded {
                return Ok(Some(PinnedRequest {
                    system,
                    system_hash,
                    tools,
                    workspace_text_in_messages,
                }));
            }
            tracing::warn!(%session_id, "the pinned request is missing from the store; pinning the current one");
        }
        Ok(None)
    }

    /// Stores a pin made by [`Self::load_or_make_pin`]. Returns the new last sequence number.
    pub(super) fn store_pin(
        &self,
        session_id: &SessionId,
        pinned: &PinnedRequest,
        parent_seq: u64,
    ) -> Result<u64, RuntimeError> {
        let system_hash = self.cas.put(pinned.system.as_bytes())?;
        let tools_json = serde_json::to_vec(&pinned.tools)
            .map_err(|e| RuntimeError::InvalidInput(format!("tool list: {e}")))?;
        let tools_hash = self.cas.put(&tools_json)?;
        debug_assert_eq!(system_hash, pinned.system_hash);
        Ok(self
            .persist_and_emit(
                session_id,
                Some(parent_seq),
                EventKind::RequestPinned {
                    system: system_hash,
                    tools: tools_hash,
                    workspace_text_in_messages: pinned.workspace_text_in_messages,
                },
            )?
            .seq)
    }

    /// The hash of the compiled harness text the model has been told about: the newest harness
    /// update, or the pinned text when there is none.
    pub(super) fn announced_harness(
        &self,
        session_id: &SessionId,
        pinned: &PinnedRequest,
    ) -> Result<BlobHash, RuntimeError> {
        let latest = self
            .store
            .lock()
            .latest_event(session_id, "harness_updated")?;
        Ok(match latest.map(|env| env.kind) {
            Some(EventKind::HarnessUpdated { system_hash, .. }) => system_hash,
            _ => pinned.system_hash.clone(),
        })
    }

    /// Stores and returns a message for the model when the compiled harness is not the one it
    /// was told about. Returns the event too, so the caller can chain its next event after it.
    pub(super) fn harness_update(
        &self,
        session_id: &SessionId,
        turn_id: TurnId,
        pinned: &PinnedRequest,
        announced: &mut BlobHash,
        current: &ContextBundle,
        parent_seq: u64,
    ) -> Result<Option<(Message, u64)>, RuntimeError> {
        let current_hash = &current.cached_prefix_hash;
        if current_hash == announced {
            return Ok(None);
        }
        // An instruction from the operator, so a system message that stays in place.
        let message = Message::text(
            Role::System,
            TrustLevel::TrustedSystem,
            harness_update_text(&pinned.system, &current.cached_prefix),
        );
        let env = self.persist_and_emit(
            session_id,
            Some(parent_seq),
            EventKind::HarnessUpdated {
                turn_id,
                system_hash: current_hash.clone(),
                message: message.clone(),
            },
        )?;
        tracing::info!(%session_id, "the harness changed during the session; the model is told in a new message");
        current_hash.clone_into(announced);
        Ok(Some((message, env.seq)))
    }

    /// Stores a message added to the model's input and returns the event's sequence number.
    pub(super) fn store_model_input(
        &self,
        session_id: &SessionId,
        turn_id: TurnId,
        source: ModelInputSource,
        message: &Message,
        parent_seq: u64,
    ) -> Result<u64, RuntimeError> {
        Ok(self
            .persist_and_emit(
                session_id,
                Some(parent_seq),
                EventKind::ModelInput {
                    turn_id,
                    source,
                    message: message.clone(),
                },
            )?
            .seq)
    }

    /// The raw bytes of the images this request may carry, within the size budget.
    ///
    /// An image the budget left out stays out of every later request, because it would otherwise
    /// appear in a message the model has already read. The set is stored with the session.
    pub(super) fn hydrate_request_image_blobs(
        &self,
        session_id: &SessionId,
        messages: &[Message],
    ) -> BTreeMap<BlobHash, Vec<u8>> {
        const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
        const MAX_TOTAL_BYTES: usize = 20 * 1024 * 1024;
        let mut excluded: Vec<BlobHash> = match self
            .store
            .lock()
            .latest_event(session_id, "images_excluded")
        {
            Ok(Some(env)) => match env.kind {
                EventKind::ImagesExcluded { blob_hashes } => blob_hashes,
                _ => Vec::new(),
            },
            _ => Vec::new(),
        };
        let known = excluded.len();
        let mut out = BTreeMap::new();
        let mut total = 0usize;
        let consider = |hash: &BlobHash,
                        out: &mut BTreeMap<BlobHash, Vec<u8>>,
                        total: &mut usize,
                        excluded: &mut Vec<BlobHash>| {
            if out.contains_key(hash) || excluded.contains(hash) {
                return;
            }
            match self.cas.get(hash) {
                Ok(Some(bytes))
                    if bytes.len() <= MAX_IMAGE_BYTES
                        && *total + bytes.len() <= MAX_TOTAL_BYTES =>
                {
                    *total += bytes.len();
                    out.insert(hash.clone(), bytes);
                }
                _ => excluded.push(hash.clone()),
            }
        };
        for msg in messages {
            for block in &msg.content {
                match block {
                    ContentBlock::ImageRef { blob_hash, .. } => {
                        consider(blob_hash, &mut out, &mut total, &mut excluded);
                    }
                    ContentBlock::ToolResult { output, .. } => {
                        for img in &output.images {
                            consider(&img.blob_hash, &mut out, &mut total, &mut excluded);
                        }
                    }
                    _ => {}
                }
            }
        }
        if excluded.len() > known
            && let Err(err) = self.persist_and_emit(
                session_id,
                None,
                EventKind::ImagesExcluded {
                    blob_hashes: excluded,
                },
            )
        {
            tracing::warn!(%session_id, %err, "could not store which images the request left out");
        }
        out
    }
}

/// Begins the wire id of a tool call epiCradle wrote itself.
const SYNTHETIC_CALL_PREFIX: &str = "toolu_epicradle_ctx_";
/// Key under which the memory facts are tracked.
const FACTS_KEY: &str = "facts";
/// What a file's text is replaced with when the file is gone.
const REMOVED_NOTE: &str =
    "This file no longer exists. Ignore what it said earlier in the conversation.";
/// What the memory facts are replaced with when none are active.
const NO_FACTS_NOTE: &str = "No memory facts are active now. Ignore any listed earlier.";
/// Starts a user message that carries a trusted workspace instruction file.
const TRUSTED_FILE_HEADER: &str = "[Workspace instructions: ";

/// The memory facts as text: tiers in a fixed order, each fact with its key.
pub(super) fn memory_facts_text(facts: &[MemoryFact]) -> String {
    use std::fmt::Write as _;
    let mut out = String::from("# Active Persistent Memory Facts\n");
    for tier in [
        MemoryTier::PolicyDirective,
        MemoryTier::VerifiedFact,
        MemoryTier::ObservedHypothesis,
    ] {
        let group: Vec<&MemoryFact> = facts.iter().filter(|f| f.tier == tier).collect();
        if group.is_empty() {
            continue;
        }
        let _ = write!(out, "\n## {}\n", tier.as_cedar_str());
        for fact in group {
            let untrusted_tag = if fact.trust == TrustLevel::UntrustedExternal {
                " [UNTRUSTED]"
            } else {
                ""
            };
            let _ = writeln!(out, "- `{}`{untrusted_tag}: {}", fact.key, fact.content);
        }
    }
    out
}

fn file_key(path: &str) -> String {
    format!("file:{path}")
}

/// Tool call and result for text that other people can edit, written by epiCradle as if the model
/// had read it. The call is `read_file` for a file and `memory_query` for the memory facts.
fn read_pair(key: &str, text: &str) -> [Message; 2] {
    let (name, arguments) = key.strip_prefix("file:").map_or_else(
        || ("memory_query", serde_json::json!({ "status": "active" })),
        |path| ("read_file", serde_json::json!({ "path": path })),
    );
    let id = ToolCallId::new();
    let mut call = ToolCall::new(id, name, arguments);
    call.provider_call_id = Some(format!("{SYNTHETIC_CALL_PREFIX}{id}"));
    let mut output = ToolOutput::ok(text);
    output.trust = TrustLevel::WorkspaceData;
    [
        Message {
            role: Role::Assistant,
            trust: TrustLevel::TrustedSystem,
            content: vec![ContentBlock::ToolUse { call }],
        },
        Message {
            role: Role::Tool,
            trust: TrustLevel::WorkspaceData,
            content: vec![ContentBlock::ToolResult {
                call_id: id,
                output,
            }],
        },
    ]
}

/// The key a synthetic call stands for, when `call` is one epiCradle wrote.
fn synthetic_key(call: &ToolCall) -> Option<String> {
    if !call
        .provider_call_id
        .as_deref()
        .is_some_and(|id| id.starts_with(SYNTHETIC_CALL_PREFIX))
    {
        return None;
    }
    match call.name.as_str() {
        "memory_query" => Some(FACTS_KEY.to_owned()),
        "read_file" => call
            .arguments
            .get("path")
            .and_then(serde_json::Value::as_str)
            .map(file_key),
        _ => None,
    }
}

/// What the model has been shown of each tracked text, from the history it will be sent: the
/// newest text for each file path and for the memory facts. A text a compaction folded away is
/// not here, so it is sent again.
pub(super) fn delivered_texts(messages: &[Message]) -> HashMap<String, String> {
    let mut calls: HashMap<ToolCallId, String> = HashMap::new();
    let mut shown: HashMap<String, String> = HashMap::new();
    for message in messages {
        for block in &message.content {
            match block {
                ContentBlock::ToolUse { call } => {
                    if let Some(key) = synthetic_key(call) {
                        calls.insert(call.id, key);
                    }
                }
                ContentBlock::ToolResult { call_id, output } => {
                    if let Some(key) = calls.get(call_id) {
                        shown.insert(key.clone(), output.content.clone());
                    }
                }
                ContentBlock::Text { text, .. } if message.role == Role::User => {
                    if let Some(rest) = text.strip_prefix(TRUSTED_FILE_HEADER)
                        && let Some((path, body)) = rest.split_once("]\n\n")
                    {
                        shown.insert(file_key(path), body.to_owned());
                    }
                }
                _ => {}
            }
        }
    }
    shown
}

/// A workspace instruction file the user trusts, as a user message. The user expects the model to
/// follow it.
fn trusted_file_message(path: &str, text: &str) -> Message {
    Message::text(
        Role::User,
        TrustLevel::WorkspaceData,
        format!("{TRUSTED_FILE_HEADER}{path}]\n\n{text}"),
    )
}

/// The messages that bring the model up to date on the workspace instruction files and the
/// memory facts, given what it has been shown (`shown`, from [`delivered_texts`]).
///
/// `files` is `None` for a session whose `system` still holds the files. `facts` is the text of
/// the active facts, or `None` when there are none. A file in a trusted workspace is a user
/// message, because the user expects the model to follow it. Anything else is a tool call and
/// its result: the model reads it as data, not as a command from the user. Only what changed is
/// sent.
pub(super) fn workspace_text_updates(
    shown: &HashMap<String, String>,
    files: Option<&[MemoryDocument]>,
    facts: Option<&str>,
    repo_trusted: bool,
) -> Vec<(Message, ModelInputSource)> {
    let mut users: Vec<Message> = Vec::new();
    let mut pairs: Vec<[Message; 2]> = Vec::new();
    if let Some(files) = files {
        let mut gone: Vec<&String> = shown
            .iter()
            .filter(|(key, text)| {
                key.starts_with("file:")
                    && text.as_str() != REMOVED_NOTE
                    && !files.iter().any(|f| file_key(&f.path) == **key)
            })
            .map(|(key, _)| key)
            .collect();
        gone.sort();
        for doc in files {
            if shown.get(&file_key(&doc.path)) == Some(&doc.text) {
                continue;
            }
            if repo_trusted {
                users.push(trusted_file_message(&doc.path, &doc.text));
            } else {
                pairs.push(read_pair(&file_key(&doc.path), &doc.text));
            }
        }
        for key in gone {
            let path = key.trim_start_matches("file:");
            if repo_trusted {
                users.push(trusted_file_message(path, REMOVED_NOTE));
            } else {
                pairs.push(read_pair(key, REMOVED_NOTE));
            }
        }
    }
    let wanted = facts.unwrap_or(NO_FACTS_NOTE);
    let current = shown.get(FACTS_KEY).map(String::as_str);
    if current != Some(wanted) && (facts.is_some() || current.is_some()) {
        pairs.push(read_pair(FACTS_KEY, wanted));
    }
    users
        .into_iter()
        .map(|m| (m, ModelInputSource::WorkspaceText))
        .chain(
            pairs
                .into_iter()
                .flatten()
                .map(|m| (m, ModelInputSource::WorkspaceText)),
        )
        .collect()
}

/// The messages in the order the provider accepts.
///
/// A system message that stays in place must follow a user turn and be followed by an assistant
/// turn or nothing. The kernel stores messages in the order it made them, so a system message
/// can have a user message (the meter, the next prompt) right after it. Such a message moves
/// behind the user messages that follow, up to the next assistant message. The result depends
/// only on the messages, so every request and every replay places it the same way, and a
/// message that has an assistant turn after it is never moved.
pub(super) fn place_system_messages(messages: &[Message]) -> Vec<Message> {
    let mut out = Vec::with_capacity(messages.len());
    let mut held: Vec<Message> = Vec::new();
    for message in messages {
        match message.role {
            Role::System => held.push(message.clone()),
            Role::Assistant => {
                out.append(&mut held);
                out.push(message.clone());
            }
            Role::User | Role::Tool => out.push(message.clone()),
        }
    }
    out.append(&mut held);
    out
}

/// Whether `message` is a meter line.
pub(super) fn is_meter(message: &Message) -> bool {
    message.role == Role::User
        && matches!(message.content.as_slice(), [ContentBlock::Text { text, .. }] if text.starts_with("[Meter |"))
}

/// Adds the meter of the request about to be sent. A meter at the end belongs to a request the
/// provider refused before the model answered, so nothing was built on it: it is replaced.
pub(super) fn push_meter(messages: &mut Vec<Message>, meter: Message) {
    if messages.last().is_some_and(is_meter) {
        messages.pop();
    }
    messages.push(meter);
}

/// How the steps of a turn are counted for the meter.
#[derive(Debug, Clone, Copy)]
pub(super) struct StepCount {
    /// This request's step, from 1. The step after the last tool step is the final answer.
    pub step: usize,
    /// How many steps of a turn may use tools.
    pub max: usize,
}

/// Steps left at which the model is told the turn is about to end.
const STEP_WARNING_WINDOW: usize = 3;

/// The meter line for one request: what the model can act on, and nothing else. Context used and
/// the window, the step in this turn, the budget left when one is set, and a note when the turn
/// is close to its step limit or at it.
pub(super) fn meter_line(est: u64, win: u64, ledger: &BudgetLedger, steps: StepCount) -> String {
    let pct = (est as f64 / win.max(1) as f64) * 100.0;
    let step_shown = steps.step.min(steps.max);
    let mut line = format!(
        "[Meter | context ~{est}/{win} tokens ({pct:.0}%) | step {step_shown} of {}",
        steps.max
    );
    if let Some(max_usd) = ledger.limits.max_usd {
        let _ = write!(
            line,
            " | budget left ${:.2}",
            (max_usd - ledger.total_usd).max(0.0)
        );
    }
    line.push(']');
    let after = steps.max.saturating_sub(steps.step);
    if steps.step > steps.max {
        line.push_str(
            "\nThis turn reached its step limit. You have no tools for this reply. Say what is done, what remains and how to continue, so the work can pick up from your answer.",
        );
    } else if after == 0 {
        line.push_str(
            "\nThis is the last step of this turn in which you can use tools. The reply after it has no tools: it must say what is done, what remains and how to continue.",
        );
    } else if after < STEP_WARNING_WINDOW {
        let _ = write!(
            line,
            "\n{after} more {} with tools after this one, then the turn ends with a reply without tools. Finish the essential work, or get ready to say what remains.",
            if after == 1 { "step" } else { "steps" }
        );
    }
    line
}

/// What to tell the model when the harness text differs from the `system` text pinned at the
/// start of the session: the lines that are new or changed, and the lines that are gone.
pub(super) fn harness_update_text(pinned: &str, current: &str) -> String {
    let mut counts: HashMap<&str, i64> = HashMap::new();
    for line in pinned.lines().filter(|l| !l.trim().is_empty()) {
        *counts.entry(line).or_default() -= 1;
    }
    for line in current.lines().filter(|l| !l.trim().is_empty()) {
        *counts.entry(line).or_default() += 1;
    }
    let mut added = String::new();
    let mut seen_added: HashMap<&str, i64> = HashMap::new();
    for line in current.lines().filter(|l| !l.trim().is_empty()) {
        let have = counts.get(line).copied().unwrap_or(0);
        let used = seen_added.entry(line).or_default();
        if have > 0 && *used < have {
            *used += 1;
            added.push_str(line);
            added.push('\n');
        }
    }
    let mut removed = String::new();
    let mut seen_removed: HashMap<&str, i64> = HashMap::new();
    for line in pinned.lines().filter(|l| !l.trim().is_empty()) {
        let have = -counts.get(line).copied().unwrap_or(0);
        let used = seen_removed.entry(line).or_default();
        if have > 0 && *used < have {
            *used += 1;
            removed.push_str(line);
            removed.push('\n');
        }
    }
    let mut out = String::from(
        "[Harness update] The workspace instructions changed after this conversation began. The system prompt above is unchanged. Where it differs from this update, follow this update.\n",
    );
    if added.is_empty() && removed.is_empty() {
        out.push_str(
            "\nAny earlier harness update no longer applies: the instructions are as in the system prompt.",
        );
        return out;
    }
    if !added.is_empty() {
        out.push_str("\nNew or changed lines:\n");
        out.push_str(&added);
    }
    if !removed.is_empty() {
        out.push_str("\nLines that no longer apply:\n");
        out.push_str(&removed);
    }
    out
}

/// Removes the thinking blocks from `message`. Returns whether the message still has content.
pub(super) fn strip_thinking(message: &mut Message) -> bool {
    message.content.retain(|block| {
        !matches!(
            block,
            ContentBlock::SignedThinking { .. } | ContentBlock::Thinking { .. }
        )
    });
    !message.content.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ledger(max_usd: Option<f64>, spent: f64) -> BudgetLedger {
        let mut ledger = BudgetLedger::new(epicradle_types::BudgetLimits {
            max_usd,
            ..epicradle_types::BudgetLimits::default()
        });
        ledger.total_usd = spent;
        ledger
    }

    #[test]
    fn the_meter_shows_context_step_and_budget_left_only() {
        let line = meter_line(
            1_200,
            200_000,
            &ledger(Some(5.0), 1.25),
            StepCount { step: 4, max: 100 },
        );
        assert_eq!(
            line,
            "[Meter | context ~1200/200000 tokens (1%) | step 4 of 100 | budget left $3.75]"
        );
        let without_budget = meter_line(
            1_200,
            200_000,
            &ledger(None, 1.25),
            StepCount { step: 4, max: 100 },
        );
        assert_eq!(
            without_budget,
            "[Meter | context ~1200/200000 tokens (1%) | step 4 of 100]"
        );
    }

    #[test]
    fn the_meter_warns_before_the_limit_and_at_it() {
        let at = |step| meter_line(10, 1_000, &ledger(None, 0.0), StepCount { step, max: 10 });
        assert!(!at(7).contains('\n'), "no warning far from the limit");
        assert!(at(8).contains("2 more steps with tools"));
        assert!(at(9).contains("1 more step with tools"));
        assert!(at(10).contains("last step of this turn in which you can use tools"));
        let last = at(11);
        assert!(last.contains("step 10 of 10"), "{last}");
        assert!(last.contains("no tools for this reply"));
        assert!(is_meter(&Message::text(
            Role::User,
            TrustLevel::TrustedSystem,
            last
        )));
    }

    #[test]
    fn an_update_lists_new_and_removed_lines_only() {
        let text = harness_update_text("keep\nold rule\nkeep too\n", "keep\nnew rule\nkeep too\n");
        assert!(text.contains("New or changed lines:\nnew rule\n"));
        assert!(text.contains("Lines that no longer apply:\nold rule\n"));
        assert!(!text.contains("keep"));
    }

    #[test]
    fn an_update_that_returns_to_the_pinned_text_says_so() {
        let text = harness_update_text("same\n", "same\n");
        assert!(text.contains("no longer applies"));
    }

    #[test]
    fn a_repeated_line_added_twice_is_listed_twice() {
        let text = harness_update_text("a\n", "a\nb\nb\n");
        assert!(text.contains("b\nb\n"));
    }

    #[test]
    fn stripping_thinking_keeps_the_rest_in_order() {
        let mut message = Message {
            role: Role::Assistant,
            trust: TrustLevel::TrustedSystem,
            content: vec![
                ContentBlock::Thinking { text: "x".into() },
                ContentBlock::text("hi"),
            ],
        };
        assert!(strip_thinking(&mut message));
        assert_eq!(message.content.len(), 1);
        message.content.clear();
        assert!(!strip_thinking(&mut message));
    }
}
