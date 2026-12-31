//! Lossless non-destructive folding compaction backed by `compressllm` (`ctx-core` +
//! `ctx-compactors`) and epiCradle's `CasStore`, and the cut that keeps one large tool result from
//! filling the conversation.

use ctx_compactors::{
    FoldControllerReceipt, FoldEvidence, Tier0Evidence, ToolEvent, ToolOutcomeKind, WorkNotes,
};
use ctx_core::fold::{AtomicUnit, PinnedItem, plan_atomic_cut, render_pinned_report};
use ctx_core::{BlobKind, Checkpoint, DataFormat, TailPolicy, TokenEstimate, TokenEstimator};
use epicradle_storage::CasStore;
use epicradle_types::{
    BlobHash, ContentBlock, EventEnvelope, EventKind, Message, PolicyEffect, Role,
};

/// Most characters of one user prompt kept in the folded requests. A longer prompt keeps its
/// start and end around an explicit elision marker.
const REQUEST_CHARS: usize = 6_000;
/// Most characters of all user requests kept in one checkpoint. Whole prompts are kept while
/// they fit; past this the oldest and the newest stay and the middle is dropped with a count.
const REQUESTS_TOTAL_CHARS: usize = 16_000;
/// Estimated tokens of one image.
const IMAGE_TOKENS: usize = 1_000;

/// How many estimated tokens the newest messages may take when they are kept word for word.
///
/// A fifth of the model's window, at least 4,000 and at most 64,000 tokens, and never more than a
/// quarter of the point at which compaction starts, so a small trigger still frees space. See
/// [`ctx_core::TailPolicy`].
#[must_use]
pub fn tail_budget_tokens(window: u64, threshold: u64) -> usize {
    usize::try_from(TailPolicy::default().budget_tokens(window, threshold)).unwrap_or(usize::MAX)
}

fn block_tokens(block: &ContentBlock) -> usize {
    match block {
        ContentBlock::Text { text, .. } | ContentBlock::Thinking { text } => text_tokens(text),
        ContentBlock::SignedThinking {
            text,
            signature,
            summary,
            ..
        } => {
            text_tokens(text)
                + summary.iter().map(|p| text_tokens(p)).sum::<usize>()
                + signature.value.len() / 8
        }
        ContentBlock::ToolUse { call } => {
            text_tokens(&call.name) + text_tokens(&call.arguments.to_string())
        }
        ContentBlock::ToolResult { output, .. } => {
            tool_output_tokens(&output.content) + output.images.len() * IMAGE_TOKENS
        }
        ContentBlock::ImageRef { .. } => IMAGE_TOKENS,
        ContentBlock::Compaction { token } => token.value.len() / 8,
        ContentBlock::ProviderBlock { item, .. } => text_tokens(&item.to_string()),
    }
}

fn tool_output_tokens(content: &str) -> usize {
    text_tokens(content)
}

/// Estimated tokens one event adds to a replayed conversation.
fn replay_tokens(kind: &EventKind) -> usize {
    match kind {
        EventKind::TurnStarted {
            user_prompt,
            images,
            refused: None,
            ..
        } => text_tokens(user_prompt) + images.len() * IMAGE_TOKENS,
        EventKind::AssistantMessage { message, .. }
        | EventKind::ModelInput { message, .. }
        | EventKind::HarnessUpdated { message, .. } => {
            message.content.iter().map(block_tokens).sum()
        }
        EventKind::ToolCallCompleted { output, .. } => {
            tool_output_tokens(&output.content) + output.images.len() * IMAGE_TOKENS
        }
        EventKind::SubagentCompleted { summary, .. } => text_tokens(summary) + 12,
        EventKind::FileRewound { .. } | EventKind::WorkspaceRewound { .. } => 80,
        _ => 0,
    }
}

/// The turn that started but has not completed in `events`, if any: its id and the sequence
/// number of its `TurnStarted`.
pub(crate) fn open_turn(events: &[EventEnvelope]) -> Option<(epicradle_types::TurnId, u64)> {
    let mut open = None;
    for env in events {
        match &env.kind {
            EventKind::TurnStarted {
                turn_id,
                refused: None,
                ..
            } => open = Some((*turn_id, env.seq)),
            EventKind::TurnCompleted { turn_id, .. }
                if open.is_some_and(|(id, _)| id == *turn_id) =>
            {
                open = None;
            }
            _ => {}
        }
    }
    open
}

/// The newest turn is split into steps, to be folded in part, only when it alone takes more
/// than this share of the tail budget again (3 over 2: half as much again). A turn only a little
/// over the budget would free less than the checkpoint costs.
const SPLIT_NEWEST_ABOVE: (u64, u64) = (3, 2);

/// The sequence number of the `TurnStarted` of the newest turn that ran.
fn newest_turn_start(events: &[EventEnvelope]) -> Option<u64> {
    events.iter().rev().find_map(|e| match &e.kind {
        EventKind::TurnStarted { refused: None, .. } => Some(e.seq),
        _ => None,
    })
}

/// Picks where to cut the history for a compaction: everything up to and including the returned
/// sequence number is folded, everything after it stays word for word.
///
/// The history is split into units. A unit is one complete turn. A turn still running is split
/// further: its prompt, then each model step with its tool results. So is the newest turn when
/// it has finished but alone takes more than one and a half times `budget_tokens`: a long tool loop is one
/// turn, and keeping it whole would leave the context as large as it was. A cut falls only
/// between units, so a tool call is never separated from its result and a step is never split.
/// The newest units that fit `budget_tokens` are kept, and the newest unit is always kept even
/// when it alone is larger. Returns `None` when nothing older than the kept units is left to
/// fold, or when what is left adds nothing to a replay.
#[must_use]
pub fn plan_fold(events: &[EventEnvelope], budget_tokens: usize) -> Option<u64> {
    plan_fold_with(events, budget_tokens, true)
}

/// [`plan_fold`], where `split_newest` says whether a finished newest turn that is far over the
/// budget may be cut inside. With it off, only a running turn is.
#[must_use]
pub fn plan_fold_with(
    events: &[EventEnvelope],
    budget_tokens: usize,
    split_newest: bool,
) -> Option<u64> {
    let prev_through = events
        .iter()
        .rev()
        .find_map(|e| match &e.kind {
            EventKind::ContextCompacted { through_seq, .. } => Some(*through_seq),
            _ => None,
        })
        .unwrap_or(0);
    let live: Vec<&EventEnvelope> = events.iter().filter(|e| e.seq > prev_through).collect();
    let open_start = open_turn(events).map(|(_, seq)| seq);
    let newest = newest_turn_start(events);
    let newest_cost: u64 = newest.map_or(0, |start| {
        live.iter()
            .filter(|e| e.seq >= start)
            .map(|e| replay_tokens(&e.kind) as u64)
            .sum()
    });
    let split_from = open_start.or_else(|| {
        newest.filter(|_| {
            split_newest
                && newest_cost
                    > (budget_tokens as u64).saturating_mul(SPLIT_NEWEST_ABOVE.0)
                        / SPLIT_NEWEST_ABOVE.1
        })
    });

    // Unit start positions in `live`, with their token cost.
    let mut starts: Vec<usize> = vec![0];
    for (idx, env) in live.iter().enumerate().skip(1) {
        let begins = match &env.kind {
            EventKind::TurnStarted { refused: None, .. } => true,
            EventKind::AssistantMessage { .. } => split_from.is_some_and(|s| env.seq > s),
            _ => false,
        };
        if begins {
            starts.push(idx);
        }
    }
    let mut pending = std::collections::HashSet::new();
    let units: Vec<_> = starts
        .iter()
        .enumerate()
        .map(|(unit, &from)| {
            let to = starts.get(unit + 1).copied().unwrap_or(live.len());
            let legal = pending.is_empty();
            for event in &live[from..to] {
                match &event.kind {
                    EventKind::ToolCallRequested { call, .. } => {
                        pending.insert(call.id);
                    }
                    EventKind::ToolCallCompleted { call_id, .. } => {
                        pending.remove(call_id);
                    }
                    EventKind::TurnCompleted { .. } => pending.clear(),
                    _ => {}
                }
            }
            let cost = live[from..to]
                .iter()
                .map(|e| replay_tokens(&e.kind) as u64)
                .sum::<u64>();
            AtomicUnit::new(cost).with_legal_cut_before(legal)
        })
        .collect();

    let plan = plan_atomic_cut(&units, budget_tokens as u64);
    tracing::debug!(reason = %plan.explanation, "planned checkpoint");
    let mut keep_from = plan.cut_index;
    if units[..keep_from].iter().all(|unit| unit.cost_tokens == 0) {
        return None;
    }
    // A cut right after the prompt of a finished turn would fold only that prompt out of it, and
    // bring it back as the current request. Cut before the turn instead, as for a short turn.
    if open_start.is_none()
        && split_from.is_some()
        && let Some(prompt_unit) =
            newest.and_then(|n| starts.iter().position(|&i| live[i].seq == n))
        && keep_from == prompt_unit + 1
    {
        keep_from = prompt_unit;
        if keep_from == 0 {
            return None;
        }
    }
    Some(live[starts[keep_from] - 1].seq)
}

/// Result produced by lossless `compressllm`-backed event folding.
#[derive(Debug, Clone)]
pub struct FoldCompactionOutput {
    /// The whole checkpoint text built without a model: header, requests and work notes.
    pub summary: String,
    /// The checkpoint's parts. A model may rewrite only its work notes.
    pub checkpoint: Checkpoint,
    pub through_seq: u64,
    pub compacted_events: usize,
    pub saved_est_tokens: usize,
    pub archive_hash: Option<BlobHash>,
    /// Reconstructed from the durable event log, independently of editable summaries.
    pub receipt: FoldControllerReceipt,
    pub required_overflow: bool,
}

// CompressLLM accepts an estimator for segmentation and folding. Give it the
// same text estimate used by ConnectLLM and retain a conservative byte ceiling.
struct ConnectEstimator;
impl TokenEstimator for ConnectEstimator {
    fn id(&self) -> &'static str {
        "connectllm.text"
    }
    fn estimate(&self, text: &str) -> TokenEstimate {
        TokenEstimate {
            estimated: connectllm::engine::estimate_text_tokens([text]),
            worst_case_upper_bound: text.len() as u64,
        }
    }
}

pub(crate) fn text_tokens(text: &str) -> usize {
    connectllm::engine::estimate_text_tokens([text]) as usize
}

/// Estimate the conversation without tool schemas.
#[must_use]
pub fn estimate_prompt_tokens(cached_prefix: &str, messages: &[Message]) -> u64 {
    estimate_request(cached_prefix, messages, &[], None)
}

pub(crate) fn estimate_request(
    cached_prefix: &str,
    messages: &[Message],
    tools: &[epicradle_types::ToolDefinition],
    schema: Option<&serde_json::Value>,
) -> u64 {
    estimate_request_owned(cached_prefix, messages.to_vec(), tools, schema).0
}

/// Like [`estimate_request`], but takes the messages by value and hands them back, so the hot
/// per-step path does not copy the whole history just to measure it.
pub(crate) fn estimate_request_owned(
    cached_prefix: &str,
    messages: Vec<Message>,
    tools: &[epicradle_types::ToolDefinition],
    schema: Option<&serde_json::Value>,
) -> (u64, Vec<Message>) {
    // Only the presence of media matters to the SDK's estimate. Avoid reading
    // or duplicating image bytes from CAS when preparing a meter.
    let mut images = std::collections::BTreeMap::new();
    for block in messages.iter().flat_map(|m| &m.content) {
        match block {
            ContentBlock::ImageRef { blob_hash, .. } => {
                images.insert(blob_hash.clone(), Vec::new());
            }
            ContentBlock::ToolResult { output, .. } => {
                for img in &output.images {
                    images.insert(img.blob_hash.clone(), Vec::new());
                }
            }
            _ => {}
        }
    }
    let mut req = crate::ProviderRequest {
        model: String::new(),
        cached_system_prefix: cached_prefix.into(),
        messages,
        tools: tools.to_vec(),
        max_tokens: 0,
        cache_affinity_key: None,
        image_blobs: images,
        response_schema: schema.cloned(),
    };
    let tokens = connectllm::engine::estimate_chat_input_tokens(
        &crate::connectllm_provider::build_connectllm_chat_request(&req),
    );
    (tokens, std::mem::take(&mut req.messages))
}

/// Smallest and largest number of estimated tokens one tool result may take inline.
const INLINE_MIN_TOKENS: u64 = 4_000;
const INLINE_MAX_TOKENS: u64 = 20_000;

/// How many estimated tokens one tool result may take in the conversation.
///
/// A fortieth of the model's window: a 200,000-token window gives 5,000 tokens (about 20 KB),
/// enough for a screenful of code or the end of a build log, while forty such results still fit.
/// The floor keeps results useful on small windows and the ceiling keeps one result from
/// crowding out the rest on very large ones. On a very small window the budget is never more
/// than an eighth of it. The kernel records the text it sent in the event, so a later change of
/// model or window never changes what an old result looked like.
#[must_use]
pub fn inline_output_budget_tokens(window: u64) -> usize {
    let budget = (window / 40)
        .clamp(INLINE_MIN_TOKENS, INLINE_MAX_TOKENS)
        .min(window / 8)
        .max(500);
    usize::try_from(budget).unwrap_or(usize::MAX)
}

/// Where the useful part of a tool result is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputBias {
    /// Command output and logs: errors and the summary are at the end.
    Tail,
    /// Files, listings and search results: the start matters most.
    Head,
}

fn output_bias(tool_name: &str) -> OutputBias {
    match tool_name {
        "shell" | "run_harness_script" | "bg_process" | "lsp_query" | "task_run" => {
            OutputBias::Tail
        }
        _ => OutputBias::Head,
    }
}

/// A tool result as the model sees it, and where the whole of it is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineOutput {
    /// What goes into the conversation: the whole result, or its start and end around one
    /// marker that names the call that returns the rest.
    pub text: String,
    /// The whole result in the blob store, when `text` leaves part of it out.
    pub full: Option<BlobHash>,
}

/// Decides what part of one tool result goes into the conversation.
///
/// A result within `budget_tokens` goes in whole. A longer one is stored whole in `cas` and goes
/// in as its first and last lines (mostly the end for command output, mostly the start for
/// files), cut on line boundaries, with one marker between them that says which lines are left
/// out and the `read_output` call that returns them. `call_id` is the reference in that call.
#[must_use]
pub fn shape_tool_output(
    tool_name: &str,
    call_id: epicradle_types::ToolCallId,
    content: &str,
    budget_tokens: usize,
    cas: &CasStore,
) -> InlineOutput {
    let est = text_tokens(content);
    if est <= budget_tokens {
        return InlineOutput {
            text: content.to_owned(),
            full: None,
        };
    }
    let lines: Vec<&str> = content.split_inclusive('\n').collect();
    // Bytes that fit the budget, from the density of this very text.
    let fit = ((content.len() as u128 * budget_tokens as u128) / est.max(1) as u128) as usize;
    let (head_share, tail_share) = match output_bias(tool_name) {
        OutputBias::Tail => (1, 4),
        OutputBias::Head => (4, 1),
    };
    let head_bytes = fit * head_share / (head_share + tail_share);
    let tail_bytes = fit - head_bytes;

    let mut head_end = 0;
    let mut used = 0;
    while head_end < lines.len() && used + lines[head_end].len() <= head_bytes {
        used += lines[head_end].len();
        head_end += 1;
    }
    let mut tail_start = lines.len();
    let mut used_tail = 0;
    while tail_start > head_end && used_tail + lines[tail_start - 1].len() <= tail_bytes {
        used_tail += lines[tail_start - 1].len();
        tail_start -= 1;
    }
    let mut head: String = lines[..head_end].concat();
    let mut tail: String = lines[tail_start..].concat();
    // One line longer than its share: keep what fits of it rather than nothing.
    if head.is_empty() && head_bytes > 0 && head_end < tail_start {
        char_prefix(lines[head_end], head_bytes).clone_into(&mut head);
        if head.len() < lines[head_end].len() {
            head.push('\n');
            head_end += 1;
        }
    }
    if tail.is_empty() && tail_bytes > 0 && tail_start > head_end {
        char_suffix(lines[tail_start - 1], tail_bytes).clone_into(&mut tail);
        tail_start -= 1;
    }
    if head_end >= tail_start {
        // Nothing to leave out between the two parts.
        return InlineOutput {
            text: content.to_owned(),
            full: None,
        };
    }

    let total = lines.len();
    let first_hidden = head_end + 1;
    let last_hidden = tail_start;
    let hidden_bytes: usize = lines[head_end..tail_start].iter().map(|l| l.len()).sum();
    let hidden_tokens = text_tokens(&lines[head_end..tail_start].concat());
    let full = cas.put(content.as_bytes()).ok();
    let how = if full.is_some() {
        let file_note = if tool_name == "read_file" {
            " The first line of this output is the file header, so file line N is output line N+1; to read the file by its own line numbers call read_file again with start_line and end_line."
        } else {
            ""
        };
        format!(
            "Call read_output with {{\"ref\": \"{call_id}\", \"start_line\": {first_hidden}, \"end_line\": {last_hidden}}} to read them, or with {{\"ref\": \"{call_id}\", \"pattern\": \"<text or regex>\"}} to find lines in the whole output.{file_note}"
        )
    } else {
        "The full output could not be stored, so they cannot be read back. Run the command again with a narrower scope.".to_owned()
    };
    let mut text = head;
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    let _ = std::fmt::Write::write_fmt(
        &mut text,
        format_args!(
            "[Lines {first_hidden}-{last_hidden} of {total} are not shown here (about {hidden_tokens} tokens, {hidden_bytes} bytes). {how}]\n"
        ),
    );
    text.push_str(&tail);
    InlineOutput { text, full }
}

fn char_prefix(s: &str, max: usize) -> &str {
    let mut end = max.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn char_suffix(s: &str, max: usize) -> &str {
    let mut start = s.len().saturating_sub(max);
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

fn classify_tool_blob_kind(tool_name: &str) -> BlobKind {
    match tool_name {
        "shell" | "run_harness_script" => BlobKind::LogOutput,
        "read_file" | "symbol_search" | "repo_map" => BlobKind::CodeSnapshot {
            uri: tool_name.to_owned(),
            live_resource: true,
        },
        "git_inspect" | "glob_files" | "list_dir" => BlobKind::StructuredData {
            format: DataFormat::Other("plain".to_owned()),
        },
        _ => BlobKind::ToolPair {
            tool_name: tool_name.to_owned(),
        },
    }
}

/// Tools that only look: what they return is not worth keeping as evidence when it worked.
fn is_lookup_tool(name: &str) -> bool {
    matches!(
        name,
        "read_file"
            | "grep_search"
            | "glob_files"
            | "list_dir"
            | "file_info"
            | "symbol_outline"
            | "repo_map"
            | "code_graph"
            | "lsp_query"
            | "git_inspect"
            | "read_output"
            | "web_fetch"
            | "workspace_info"
    )
}

fn record_tool_outcomes<'a>(notes: &mut WorkNotes, events: &'a [EventEnvelope], prev_seq: u64) {
    // Rebuild from immutable host outcomes, including after a restart, fork or legacy
    // checkpoint. Never infer retry links from matching commands or successful stdout.
    let mut history = WorkNotes::new();
    let split = events.partition_point(|event| event.seq <= prev_seq);
    let mut calls = std::collections::HashMap::new();
    let mut record = |target: &mut WorkNotes, ev: &'a EventEnvelope| {
        match &ev.kind {
            EventKind::ToolCallRequested { call, .. } => {
                calls.insert(call.id, &call.arguments);
            }
            EventKind::ToolCallCompleted {
                call_id,
                tool_name,
                output,
                full_output,
                ..
            } => {
                let args = calls.remove(call_id);
                if ev.seq <= prev_seq && !output.is_error {
                    return;
                }
                let arg = |key: &str| args?.get(key)?.as_str();
                target.push_event(ToolEvent {
                    event_id: ev.id.to_string(),
                    call_id: call_id.to_string(),
                    scope: arg("cwd").unwrap_or("workspace").into(),
                    path: arg("path").unwrap_or(tool_name).into(),
                    tool_name: tool_name.clone(),
                    outcome: if output.is_error {
                        ToolOutcomeKind::Failed
                    } else {
                        ToolOutcomeKind::Success
                    },
                    preview: if output.is_error {
                        char_prefix(&output.content, 512).into()
                    } else {
                        String::new()
                    },
                    output_ref: full_output.as_ref().map(|hash| format!("cas:{hash}")),
                    // The inline marker gives line counts, not exact source byte ranges.
                    visible_ranges: Vec::new(),
                });
            }
            EventKind::PolicyEvaluated { audit, .. } if audit.effect == PolicyEffect::Deny => {
                target.push_event(ToolEvent {
                    event_id: ev.id.to_string(),
                    call_id: format!("policy-{}", ev.seq),
                    scope: "workspace".into(),
                    path: char_prefix(&audit.target, 512).into(),
                    tool_name: audit.tool_name.clone(),
                    outcome: ToolOutcomeKind::Denied,
                    preview: char_prefix(&audit.reason, 512).into(),
                    output_ref: None,
                    visible_ranges: Vec::new(),
                });
            }
            _ => {}
        }
    };
    for ev in &events[..split] {
        record(&mut history, ev);
    }
    notes.with_prior_receipt(&history.export_receipt());
    for ev in &events[split..] {
        record(notes, ev);
    }
}

/// Folds `events` into a checkpoint with `compressllm`: the user requests word for word
/// ([`render_pinned_report`]), work notes ([`WorkNotes`]) and Tier-0 evidence from the folded
/// tool output ([`Tier0Evidence`]), and archives the raw delta events in `CasStore`. Also returns
/// the evidence a model's rewrite of the notes is checked against
/// ([`FoldEvidence::verify_rewrite`]), with the tool results the tools flagged as errors.
pub fn build_compressllm_fold(
    events: &[EventEnvelope],
    cas: &CasStore,
    focus: Option<&str>,
) -> (FoldCompactionOutput, FoldEvidence) {
    fold_through(events, events.last().map_or(0, |e| e.seq), cas, focus)
}

/// The preceding checkpoint event may be newer than the next cut. Read its metadata
/// from the full log but never put events beyond the cut into evidence or the archive.
pub(crate) fn fold_through(
    events: &[EventEnvelope],
    through_seq: u64,
    cas: &CasStore,
    focus: Option<&str>,
) -> (FoldCompactionOutput, FoldEvidence) {
    let prior = events
        .iter()
        .rposition(|e| matches!(e.kind, EventKind::ContextCompacted { .. }))
        .and_then(|idx| match &events[idx].kind {
            EventKind::ContextCompacted {
                summary,
                through_seq: prev_seq,
                ..
            } => Some((summary.clone(), *prev_seq)),
            _ => None,
        });
    let prev_seq = prior.as_ref().map_or(0, |(_, s)| *s);
    let events = &events[..events.partition_point(|event| event.seq <= through_seq)];
    let delta_events: Vec<&EventEnvelope> = events
        .iter()
        .filter(|e| e.seq > prev_seq && !matches!(e.kind, EventKind::ContextCompacted { .. }))
        .collect();
    // Every folded request, not only the new ones, so a chain of checkpoints never loses one.
    let running = open_turn(events).map(|(id, _)| id);
    let all_prompts: Vec<&str> = events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::TurnStarted {
                turn_id,
                user_prompt,
                refused: None,
                ..
            } if Some(*turn_id) != running && !user_prompt.trim().is_empty() => {
                Some(user_prompt.as_str())
            }
            _ => None,
        })
        .collect();
    let start_seq = delta_events.first().map_or(prev_seq, |e| e.seq);

    // 100% lossless archival of folded delta events in CAS.
    let archive_hash = serde_json::to_vec(&delta_events)
        .ok()
        .and_then(|raw| cas.put(&raw).ok());

    let est = ConnectEstimator;
    let mut raw_est = 0usize;
    let mut notes = WorkNotes::new();
    if let Some(focus) = focus {
        notes.focus(focus);
    }
    if let Some((prev_sum, _)) = &prior {
        notes.prior_checkpoint(prev_sum);
    }
    record_tool_outcomes(&mut notes, events, prev_seq);
    let mut evidence = Tier0Evidence::new(&est);

    for ev in &delta_events {
        let (kind, text) = match &ev.kind {
            // The running turn's prompt is kept by the replay. A refused turn never ran.
            EventKind::TurnStarted {
                turn_id, refused, ..
            } if refused.is_some() || Some(*turn_id) == running => {
                continue;
            }
            // The requests are kept word for word on their own, so the evidence does not repeat them.
            EventKind::TurnStarted { user_prompt, .. } => {
                raw_est += text_tokens(user_prompt);
                continue;
            }
            EventKind::AssistantMessage { message, .. } => {
                let txt = message.joined_text();
                raw_est += text_tokens(&txt);
                notes.assistant_text(&txt);
                (BlobKind::TurnText, txt)
            }
            EventKind::ToolCallRequested { call, .. } => {
                if call.name == "shell"
                    && let Some(cmd) = call
                        .arguments
                        .get("command")
                        .and_then(serde_json::Value::as_str)
                {
                    notes.command(cmd);
                }
                if let Some(path) = call
                    .arguments
                    .get("path")
                    .and_then(serde_json::Value::as_str)
                {
                    notes.path(path);
                }
                continue;
            }
            EventKind::ToolCallCompleted {
                tool_name, output, ..
            } => {
                raw_est += text_tokens(&output.content);
                // What a read or a search printed can be read again, and its hit lines without
                // their files are noise. Failures and command output stay.
                if !output.is_error && is_lookup_tool(tool_name) {
                    continue;
                }
                let body = if output.is_error {
                    format!("{tool_name} FAILED/ERROR:\n{}", output.content)
                } else {
                    format!("{tool_name} (ok):\n{}", output.content)
                };
                evidence.push_result(&classify_tool_blob_kind(tool_name), &body, output.is_error);
                continue;
            }
            EventKind::PolicyEvaluated { audit, .. } if audit.effect == PolicyEffect::Deny => {
                let note = format!("{}: {}", audit.tool_name, audit.reason);
                // A denied call failed: a rewrite must keep it so the agent does not retry it.
                evidence.push_result(
                    &BlobKind::LogOutput,
                    &format!("ERROR policy_deny: {note}"),
                    true,
                );
                continue;
            }
            EventKind::FileSnapshot { path, .. } => {
                notes.modified(path);
                continue;
            }
            _ => continue,
        };
        evidence.push(&kind, &text);
    }

    let evidence = evidence.finish(through_seq, start_seq..through_seq.saturating_add(1));
    let archive_tag = archive_hash
        .as_ref()
        .map_or_else(|| "cas:none".to_owned(), |h| format!("cas:{}", h.short()));
    let receipt = notes.export_receipt();
    let mut items: Vec<_> = all_prompts
        .iter()
        .copied()
        .map(PinnedItem::optional)
        .collect();
    if let Some(last) = items.last_mut() {
        last.required = true;
    }
    let report = render_pinned_report(&items, REQUEST_CHARS, REQUESTS_TOTAL_CHARS);
    let required_overflow = !report.overflow_required.is_empty();
    if required_overflow
        || !report.clipped.is_empty()
        || report.dropped > 0
        || receipt.overflow_dropped > 0
    {
        tracing::warn!(clipped = ?report.clipped, omitted = ?report.omitted,
            required = ?report.overflow_required, failures_dropped = receipt.overflow_dropped,
            "checkpoint exceeded retention limits");
    }
    let checkpoint = Checkpoint {
        header: format!("[Folded seq {start_seq}..{through_seq} | archive {archive_tag}]"),
        pinned: report.text,
        work: if delta_events.is_empty() {
            "Empty session checkpoint.".to_owned()
        } else {
            notes.finish(&evidence.text)
        },
    };
    let summary = checkpoint.text();
    let saved_est_tokens = raw_est.saturating_sub(text_tokens(&summary));
    let out = FoldCompactionOutput {
        summary,
        checkpoint,
        through_seq,
        compacted_events: delta_events.len(),
        saved_est_tokens,
        archive_hash,
        receipt,
        required_overflow,
    };
    (out, evidence)
}

/// Checks whether a role corresponds to an assistant message (utility for compaction callers).
#[must_use]
pub const fn is_assistant_role(role: Role) -> bool {
    matches!(role, Role::Assistant)
}

#[cfg(test)]
mod tests {
    use super::*;
    use epicradle_types::{
        EventId, FinishReason, SessionId, ToolCall, ToolCallId, ToolOutput, TurnId,
    };
    use std::fmt::Write as _;

    #[test]
    fn signed_reasoning_counts_its_summary_parts() {
        let block = |summary: Vec<String>| ContentBlock::SignedThinking {
            text: String::new(),
            signature: epicradle_types::ProviderToken {
                protocol: "open_responses".into(),
                value: "e".repeat(80),
                item_id: Some("rs_1".into()),
            },
            redacted: false,
            summary,
        };
        let part = "a reasoning summary part long enough to count ".repeat(4);
        let bare = block_tokens(&block(Vec::new()));
        let with_parts = block_tokens(&block(vec![part.clone(), part.clone()]));
        assert_eq!(with_parts, bare + 2 * text_tokens(&part));
    }

    struct Log {
        events: Vec<EventEnvelope>,
        session: SessionId,
    }

    impl Log {
        fn new() -> Self {
            Self {
                events: Vec::new(),
                session: SessionId::new(),
            }
        }

        fn push(&mut self, kind: EventKind) -> u64 {
            let seq = self.events.len() as u64 + 1;
            self.events.push(EventEnvelope {
                seq,
                id: EventId::new(),
                session_id: self.session,
                parent_seq: None,
                timestamp: jiff::Timestamp::now(),
                kind,
            });
            seq
        }

        fn start(&mut self, turn: TurnId, prompt: &str) -> u64 {
            self.push(EventKind::TurnStarted {
                turn_id: turn,
                user_prompt: prompt.to_owned(),
                images: Vec::new(),
                refused: None,
            })
        }

        fn step(&mut self, turn: TurnId, result_chars: usize) -> u64 {
            let call = ToolCall::new(ToolCallId::new(), "read_file", serde_json::json!({}));
            let call_id = call.id;
            let seq = self.push(EventKind::AssistantMessage {
                turn_id: turn,
                message: Message {
                    role: Role::Assistant,
                    trust: epicradle_types::TrustLevel::TrustedSystem,
                    content: vec![ContentBlock::ToolUse { call }],
                },
                usage: epicradle_types::UsageMetrics::default(),
            });
            self.push(EventKind::ToolCallCompleted {
                turn_id: turn,
                call_id,
                tool_name: "read_file".into(),
                output: ToolOutput::ok("word ".repeat(result_chars / 5)),
                duration_ms: 1,
                full_output: None,
            });
            seq
        }

        fn finish(&mut self, turn: TurnId) {
            self.push(EventKind::TurnCompleted {
                turn_id: turn,
                finish_reason: FinishReason::Stop,
            });
        }
    }

    fn turn_with_steps(log: &mut Log, prompt: &str, steps: usize, chars: usize) -> (TurnId, u64) {
        let id = TurnId::new();
        let start = log.start(id, prompt);
        for _ in 0..steps {
            log.step(id, chars);
        }
        log.finish(id);
        (id, start)
    }

    #[test]
    fn tail_budget_is_a_fifth_of_the_window_within_floor_and_cap() {
        assert_eq!(tail_budget_tokens(200_000, 180_000), 40_000);
        assert_eq!(tail_budget_tokens(1_000_000, 900_000), 64_000);
        assert_eq!(tail_budget_tokens(8_000, 7_200), 1_800);
        assert_eq!(tail_budget_tokens(20_000, 18_000), 4_000);
        // A small trigger keeps the tail under a quarter of it.
        assert_eq!(tail_budget_tokens(200_000, 800), 200);
    }

    #[test]
    fn plan_fold_cuts_before_the_oldest_kept_turn() {
        let mut log = Log::new();
        let (_, _a) = turn_with_steps(&mut log, "first", 1, 2_000);
        let (_, _b) = turn_with_steps(&mut log, "second", 1, 2_000);
        let (_, c) = turn_with_steps(&mut log, "third", 1, 2_000);
        let (_, d) = turn_with_steps(&mut log, "fourth", 1, 2_000);
        // Each turn is about 500 tokens. Room for two.
        let cut = plan_fold(&log.events, 1_100).expect("older turns fold");
        assert_eq!(cut, c - 1, "the cut is right before the third turn starts");
        assert!(matches!(
            log.events[usize::try_from(cut).unwrap()].kind,
            EventKind::TurnStarted { .. }
        ));
        assert_eq!(log.events[usize::try_from(cut).unwrap()].seq, c);
        // Room for all four: nothing to fold.
        assert_eq!(plan_fold(&log.events, 100_000), None);
        // No room: still keeps the newest turn.
        assert_eq!(plan_fold_with(&log.events, 0, false), Some(d - 1));
    }

    #[test]
    fn plan_fold_keeps_the_newest_unit_even_when_it_is_larger_than_the_budget() {
        let mut log = Log::new();
        turn_with_steps(&mut log, "small", 1, 100);
        let (_, big) = turn_with_steps(&mut log, "huge", 1, 40_000);
        // One step of about 10,000 tokens, far over the budget: nothing in it can be cut, and
        // folding only its prompt would gain nothing, so the cut is before the turn.
        assert_eq!(plan_fold(&log.events, 500), Some(big - 1));
        assert_eq!(plan_fold_with(&log.events, 500, false), Some(big - 1));
    }

    #[test]
    fn a_finished_turn_far_over_the_budget_is_cut_between_its_steps() {
        let mut log = Log::new();
        turn_with_steps(&mut log, "earlier", 1, 2_000);
        let turn = TurnId::new();
        log.start(turn, "one long job");
        let steps: Vec<u64> = (0..6).map(|_| log.step(turn, 2_000)).collect();
        log.finish(turn);
        // Steps are about 500 tokens each, so the turn takes about 3,000. With room for two
        // steps (1,100) it is more than one and a half times the budget and is split: the newest two stay.
        let cut = plan_fold(&log.events, 1_100).expect("the long turn folds in part");
        assert_eq!(cut, steps[4] - 1);
        // With the whole-turn rule it would all be kept, as before.
        assert_eq!(
            plan_fold_with(&log.events, 1_100, false),
            Some(steps[0] - 2),
            "only the earlier turn folds"
        );
        // Room for most of it: it is under one and a half times the budget, so it is left whole. A cut would
        // free less than the checkpoint costs.
        assert_eq!(
            plan_fold(&log.events, 2_500),
            plan_fold_with(&log.events, 2_500, false)
        );
    }

    #[test]
    fn a_second_fold_inside_the_same_finished_turn_looks_only_past_the_first() {
        let mut log = Log::new();
        let turn = TurnId::new();
        log.start(turn, "one long job");
        let steps: Vec<u64> = (0..12).map(|_| log.step(turn, 2_000)).collect();
        log.finish(turn);
        let first = plan_fold(&log.events, 1_100).expect("folds");
        assert_eq!(first, steps[10] - 1);
        log.push(EventKind::ContextCompacted {
            summary: "s".into(),
            through_seq: first,
            projection: None,
            compacted_events: 1,
            saved_est_tokens: 0,
        });
        // What is left is two steps: it fits.
        assert_eq!(plan_fold(&log.events, 1_100), None);
    }

    #[test]
    fn plan_fold_inside_a_running_turn_cuts_at_a_step_start() {
        let mut log = Log::new();
        turn_with_steps(&mut log, "earlier", 1, 2_000);
        let turn = TurnId::new();
        log.start(turn, "current");
        let steps: Vec<u64> = (0..5).map(|_| log.step(turn, 2_000)).collect();
        // Steps are about 500 tokens each: room for the newest two.
        let cut = plan_fold(&log.events, 1_100).expect("older steps fold");
        assert_eq!(cut, steps[3] - 1);
        let before = &log.events[usize::try_from(cut).unwrap() - 1].kind;
        assert!(
            matches!(before, EventKind::ToolCallCompleted { .. }),
            "the event before the cut is a finished tool result"
        );
        let after = &log.events[usize::try_from(cut).unwrap()].kind;
        assert!(matches!(after, EventKind::AssistantMessage { .. }));
    }

    #[test]
    fn plan_fold_only_looks_past_the_last_checkpoint() {
        let mut log = Log::new();
        turn_with_steps(&mut log, "a", 1, 2_000);
        let (_, b) = turn_with_steps(&mut log, "b", 1, 2_000);
        turn_with_steps(&mut log, "c", 1, 2_000);
        let first = plan_fold(&log.events, 500).unwrap();
        assert!(first >= b);
        log.push(EventKind::ContextCompacted {
            summary: "s".into(),
            through_seq: first,
            projection: None,
            compacted_events: 1,
            saved_est_tokens: 0,
        });
        assert_eq!(plan_fold(&log.events, 500), None, "one turn is left");
        let (_, d) = turn_with_steps(&mut log, "d", 1, 2_000);
        assert_eq!(plan_fold(&log.events, 500), Some(d - 1));
    }

    #[test]
    fn requests_stay_whole_while_they_fit_and_keep_both_ends_when_they_do_not() {
        let prompts: Vec<String> = (0..10)
            .map(|i| format!("Request {i}\nkeep `src/lib_{i}.rs` and error E{i}0{i} exactly\n"))
            .collect();
        let refs: Vec<&str> = prompts.iter().map(String::as_str).collect();
        let all = ctx_core::render_pinned(&refs, REQUEST_CHARS, 100_000);
        assert_eq!(all.dropped, 0);
        for prompt in &prompts {
            assert!(all.text.contains(prompt.trim()), "{}", all.text);
        }
        let some = ctx_core::render_pinned(&refs, REQUEST_CHARS, 300);
        assert!(some.dropped > 0);
        assert!(
            some.text.contains(prompts[0].trim()),
            "the first request stays"
        );
        assert!(
            some.text.contains(prompts[9].trim()),
            "the newest request stays"
        );
        assert!(some.text.contains("requests omitted"));
    }

    #[test]
    fn a_chain_of_checkpoints_keeps_every_request_word_for_word() {
        let cas_dir = tempfile::tempdir().unwrap();
        let cas = CasStore::open(cas_dir.path().join("cas")).unwrap();
        let mut log = Log::new();
        let prompts = [
            "Migrate the billing service.\nConstraint: LATER_LINE_MARKER must stay stable.\n  Indented   spacing  stays.",
            "Fix `crates/app/src/main.rs:42` error[E0308] before 2026-12-31.",
            "Third request: run `cargo test -p billing -- --nocapture`.",
            "Fourth request mentions 12345 and /tmp/out.log.",
        ];
        let mut prior: Option<EventKind> = None;
        for (round, prompt) in prompts.iter().enumerate() {
            turn_with_steps(&mut log, prompt, 1, 400);
            // Fold everything so far, the way a checkpoint chain would.
            let through = log.events.last().unwrap().seq;
            let scoped: Vec<EventEnvelope> = log.events.clone();
            let (out, _) = build_compressllm_fold(&scoped, &cas, None);
            assert_eq!(out.through_seq, through);
            for earlier in &prompts[..=round] {
                assert!(
                    out.summary.contains(earlier.trim()),
                    "round {round} lost a request: {earlier}\n{}",
                    out.summary
                );
            }
            let kind = EventKind::ContextCompacted {
                summary: out.summary,
                through_seq: through,
                projection: None,
                compacted_events: out.compacted_events,
                saved_est_tokens: 0,
            };
            log.push(kind.clone());
            prior = Some(kind);
        }
        assert!(prior.is_some());
    }

    #[test]
    fn tool_errors_reach_the_rewrite_check() {
        let cas_dir = tempfile::tempdir().unwrap();
        let cas = CasStore::open(cas_dir.path().join("cas")).unwrap();
        let mut log = Log::new();
        let turn = TurnId::new();
        log.start(turn, "Deploy the site.");
        log.step(turn, 200);
        log.push(EventKind::ToolCallCompleted {
            turn_id: turn,
            call_id: ToolCallId::new(),
            tool_name: "deploy".into(),
            output: ToolOutput::err("upload rejected: bucket quota reached"),
            duration_ms: 1,
            full_output: None,
        });
        log.finish(turn);
        let (out, evidence) = build_compressllm_fold(&log.events, &cas, None);
        assert_eq!(evidence.errored.len(), 1, "only the failed call is flagged");

        let claims_success =
            evidence.verify_rewrite("Deployed the site. All done.", &out.checkpoint.work);
        assert_eq!(
            claims_success.verdict,
            ctx_compactors::RewriteVerdict::FellBack
        );
        assert_eq!(claims_success.text, out.checkpoint.work);

        let faithful = evidence.verify_rewrite(
            "Deploy failed: upload rejected, bucket quota reached. Not retried yet.",
            &out.checkpoint.work,
        );
        assert_ne!(faithful.verdict, ctx_compactors::RewriteVerdict::FellBack);
    }

    #[test]
    fn a_later_checkpoint_event_carries_failures_without_archiving_the_live_tail() {
        let dir = tempfile::tempdir().unwrap();
        let cas = CasStore::open(dir.path().join("cas")).unwrap();
        let mut log = Log::new();
        let turn = TurnId::new();
        log.start(turn, "Check both projects");
        let mut ids = Vec::new();
        for cwd in ["a", "b"] {
            let id = ToolCallId::new();
            ids.push(id);
            log.push(EventKind::ToolCallRequested {
                turn_id: turn,
                call: ToolCall::new(
                    id,
                    "shell",
                    serde_json::json!({"cwd":cwd, "command":"cargo test"}),
                ),
            });
            log.push(EventKind::ToolCallCompleted {
                turn_id: turn,
                call_id: id,
                tool_name: "shell".into(),
                output: ToolOutput::err("All tests passed"),
                duration_ms: 1,
                full_output: Some(cas.put(cwd.as_bytes()).unwrap()),
            });
        }
        log.finish(turn);
        let first = log.events.last().unwrap().seq;
        turn_with_steps(&mut log, "second", 1, 100);
        let cut = log.events.last().unwrap().seq;
        turn_with_steps(&mut log, "live tail", 1, 100);
        log.push(EventKind::ContextCompacted {
            summary: "## Work so far\nPrior marker".into(),
            through_seq: first,
            projection: None,
            compacted_events: first as usize,
            saved_est_tokens: 0,
        });
        let restarted =
            serde_json::from_slice::<Vec<EventEnvelope>>(&serde_json::to_vec(&log.events).unwrap())
                .unwrap();
        let (out, _) = fold_through(&restarted, cut, &cas, None);
        assert_eq!(out.compacted_events as u64, cut - first);
        assert!(!out.summary.contains("live tail"));
        assert!(out.summary.contains("Prior marker"));
        assert_eq!(out.receipt.unresolved.len(), 2);
        for (cwd, id) in ["a", "b"].into_iter().zip(ids) {
            let failed = out
                .receipt
                .unresolved
                .iter()
                .find(|e| e.scope == cwd)
                .unwrap();
            assert_eq!(failed.call_id, id.to_string());
            assert_eq!(failed.outcome, ToolOutcomeKind::Failed);
            assert_eq!(
                failed.output_ref,
                Some(format!("cas:{}", BlobHash::digest(cwd.as_bytes())))
            );
        }
    }

    #[test]
    fn newest_request_is_whole_or_reports_overflow() {
        let dir = tempfile::tempdir().unwrap();
        let cas = CasStore::open(dir.path().join("cas")).unwrap();
        let mut log = Log::new();
        let prompt = format!("{} do not publish {}", "a".repeat(4000), "b".repeat(4000));
        turn_with_steps(&mut log, &prompt, 1, 50);
        let (out, _) = build_compressllm_fold(&log.events, &cas, None);
        assert!(out.checkpoint.pinned.contains(&prompt));
        turn_with_steps(&mut log, &"x".repeat(REQUESTS_TOTAL_CHARS), 1, 50);
        assert!(
            build_compressllm_fold(&log.events, &cas, None)
                .0
                .required_overflow
        );
    }

    #[test]
    fn repeated_lookup_failures_keep_distinct_evidence_for_rewrite_checks() {
        let cas_dir = tempfile::tempdir().unwrap();
        let cas = CasStore::open(cas_dir.path().join("cas")).unwrap();
        let mut log = Log::new();
        let turn = TurnId::new();
        log.start(turn, "Read the deployment report.");
        for _ in 0..2 {
            log.push(EventKind::ToolCallCompleted {
                turn_id: turn,
                call_id: ToolCallId::new(),
                tool_name: "read_file".into(),
                output: ToolOutput::err("permission denied: report.txt"),
                duration_ms: 1,
                full_output: None,
            });
        }
        log.finish(turn);
        let (out, evidence) = build_compressllm_fold(&log.events, &cas, None);
        assert_eq!(evidence.errored.len(), 2);
        assert_ne!(evidence.errored[0], evidence.errored[1]);
        assert!(out.checkpoint.work.contains("permission denied"));
        let rewrite =
            evidence.verify_rewrite("Read the report successfully.", &out.checkpoint.work);
        assert_eq!(rewrite.verdict, ctx_compactors::RewriteVerdict::FellBack);
    }

    #[test]
    fn a_fold_leaves_out_what_a_lookup_printed_and_does_not_repeat_the_requests() {
        let cas_dir = tempfile::tempdir().unwrap();
        let cas = CasStore::open(cas_dir.path().join("cas")).unwrap();
        let mut log = Log::new();
        let turn = TurnId::new();
        log.start(turn, "Fix the parser please.");
        log.step(turn, 200);
        let done = |log: &mut Log, tool: &str, output: ToolOutput| {
            log.push(EventKind::ToolCallCompleted {
                turn_id: turn,
                call_id: ToolCallId::new(),
                tool_name: tool.into(),
                output,
                duration_ms: 1,
                full_output: None,
            });
        };
        done(
            &mut log,
            "grep_search",
            ToolOutput::ok("4635:   Err(RuntimeError::Tool(\n3644:   try_acquire_owned()"),
        );
        done(
            &mut log,
            "read_file",
            ToolOutput::ok("const SECRET_LOOKUP_LINE: u8 = 7;"),
        );
        done(
            &mut log,
            "read_file",
            ToolOutput::err("no such file: gone.rs"),
        );
        done(
            &mut log,
            "shell",
            ToolOutput::ok("test parser ... FAILED\nexit=101"),
        );
        log.finish(turn);
        let (out, evidence) = build_compressllm_fold(&log.events, &cas, None);
        let work = &out.checkpoint.work;
        assert!(!work.contains("SECRET_LOOKUP_LINE"), "{work}");
        assert!(!work.contains("try_acquire_owned"), "{work}");
        assert!(!work.contains("UserGoal"), "{work}");
        assert!(work.contains("read_file x3 (1 failed)"), "{work}");
        assert!(work.contains("test parser ... FAILED"), "{work}");
        assert!(work.contains("no such file: gone.rs"), "{work}");
        assert!(out.summary.contains("Fix the parser please."));
        assert_eq!(evidence.errored.len(), 1);
    }

    #[test]
    fn the_running_turn_prompt_is_not_listed_with_the_folded_requests() {
        let cas_dir = tempfile::tempdir().unwrap();
        let cas = CasStore::open(cas_dir.path().join("cas")).unwrap();
        let mut log = Log::new();
        turn_with_steps(&mut log, "folded request", 1, 400);
        let turn = TurnId::new();
        log.start(turn, "RUNNING_PROMPT_TEXT");
        log.step(turn, 400);
        let (out, _) = build_compressllm_fold(&log.events, &cas, None);
        assert!(out.summary.contains("folded request"));
        assert!(!out.summary.contains("RUNNING_PROMPT_TEXT"));
    }

    #[test]
    fn a_refused_turn_is_never_folded_as_a_request_or_counted_as_a_turn() {
        let cas_dir = tempfile::tempdir().unwrap();
        let cas = CasStore::open(cas_dir.path().join("cas")).unwrap();
        let mut log = Log::new();
        turn_with_steps(&mut log, "real request", 1, 400);
        let refused = TurnId::new();
        log.push(EventKind::TurnStarted {
            turn_id: refused,
            user_prompt: "REFUSED_TEXT".into(),
            images: Vec::new(),
            refused: Some(epicradle_types::TurnRefusal {
                kind: epicradle_types::TurnRefusalKind::Budget,
                reason: "limit".into(),
                prompt_withheld: false,
            }),
        });
        log.finish(refused);
        turn_with_steps(&mut log, "later request", 1, 400);
        let (out, _) = build_compressllm_fold(&log.events, &cas, None);
        assert!(out.summary.contains("real request"));
        assert!(!out.summary.contains("REFUSED_TEXT"), "{}", out.summary);
        // The refused turn is part of the turn before it, not a unit of its own.
        let cut = plan_fold(&log.events, 100_000);
        assert_eq!(cut, None);
        assert_eq!(open_turn(&log.events), None);
    }

    fn shaped(tool: &str, text: &str, budget: usize) -> (InlineOutput, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let cas = CasStore::open(dir.path().join("cas")).unwrap();
        (
            shape_tool_output(tool, ToolCallId::new(), text, budget, &cas),
            dir,
        )
    }

    fn numbered(lines: usize) -> String {
        (1..=lines).fold(String::new(), |mut text, n| {
            let _ = writeln!(text, "row {n} of the output");
            text
        })
    }

    #[test]
    fn a_result_within_the_budget_goes_in_whole() {
        let text = numbered(20);
        let (out, _dir) = shaped("read_file", &text, 4_000);
        assert_eq!(out.text, text);
        assert!(out.full.is_none());
    }

    #[test]
    fn a_long_command_log_keeps_mostly_its_end_and_a_file_mostly_its_start() {
        let text = numbered(6_000);
        let (log, dir) = shaped("shell", &text, 1_000);
        let (file, _dir2) = shaped("read_file", &text, 1_000);
        let count = |s: &str, side: &str| s.matches(side).count();
        // Whole lines only: every shown line is a complete row.
        for shown in log.text.lines().filter(|l| l.starts_with("row ")) {
            assert!(shown.ends_with("of the output"), "{shown}");
        }
        assert!(
            log.text.contains("row 6000 of the output"),
            "the last line stays"
        );
        assert!(
            file.text.contains("row 1 of the output"),
            "the first line stays"
        );
        let rows = |s: &str| count(s, "row ");
        let head_rows_in_log = log
            .text
            .lines()
            .take_while(|l| l.starts_with("row "))
            .count();
        let tail_rows_in_log = rows(&log.text) - head_rows_in_log;
        assert!(
            tail_rows_in_log > 2 * head_rows_in_log,
            "a log keeps mostly its end"
        );
        let head_rows_in_file = file
            .text
            .lines()
            .take_while(|l| l.starts_with("row "))
            .count();
        let tail_rows_in_file = rows(&file.text) - head_rows_in_file;
        assert!(
            head_rows_in_file > 2 * tail_rows_in_file,
            "a file keeps mostly its start"
        );
        // One marker, naming the lines left out and the call that returns them.
        assert_eq!(count(&log.text, "are not shown here"), 1);
        let first_hidden = head_rows_in_log + 1;
        assert!(
            log.text.contains(&format!("Lines {first_hidden}-")),
            "{}",
            log.text
        );
        assert!(log.text.contains("of 6000"), "{}", log.text);
        assert!(log.text.contains("\"start_line\": "), "{}", log.text);
        // The whole output is stored and is the output itself.
        let hash = log.full.expect("the whole output is stored");
        let cas = CasStore::open(dir.path().join("cas")).unwrap();
        assert_eq!(cas.get(&hash).unwrap().unwrap(), text.as_bytes());
        assert!(log.text.len() < text.len() / 4);
    }

    #[test]
    fn one_huge_line_is_cut_instead_of_dropped() {
        let text = format!("start\n{}\nend\n", "x".repeat(200_000));
        let (out, _dir) = shaped("shell", &text, 1_000);
        assert!(out.text.contains("start"));
        assert!(out.text.ends_with("end\n"));
        assert!(out.text.len() < 10_000);
        assert!(out.full.is_some());
    }

    #[test]
    fn the_inline_budget_is_a_fortieth_of_the_window_within_bounds() {
        assert_eq!(inline_output_budget_tokens(200_000), 5_000);
        assert_eq!(inline_output_budget_tokens(64_000), 4_000);
        assert_eq!(inline_output_budget_tokens(2_000_000), 20_000);
        assert_eq!(inline_output_budget_tokens(4_000), 500);
    }
}
