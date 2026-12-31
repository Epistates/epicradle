//! `ask_user` and `update_checklist`: the model asks the user a question, and keeps a checklist
//! that the user can see.
use std::fmt::Write as _;

use epicradle_types::{ChecklistItem, ChecklistStatus, QuestionOption, QuestionOutcome};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use super::{
    ApprovalReplyTx, ApprovalRequest, EventKind, LocalKernel, QuestionReply, QuestionRequest,
    RiskLevel, SecretRedactor, SessionId, ToolCall, ToolCallId, ToolExecution, ToolOutput,
    TrustLevel, TurnId,
};

/// Most characters of the user's answer that go back to the model.
const MAX_ANSWER_CHARS: usize = 4000;
/// Most items one checklist holds.
pub(super) const MAX_CHECKLIST_ITEMS: usize = 30;
/// Most characters of one checklist item.
const MAX_ITEM_CHARS: usize = 200;
/// The start of the result the model gets when it saves a checklist.
pub(super) const CHECKLIST_RESULT_HEAD: &str = "Checklist saved";
/// The start of the note that sends the checklist again after a fold removed the last copy.
pub(super) const CHECKLIST_NOTE_HEAD: &str = "# Your checklist for this chat";

/// What the model is told when no one can answer.
const UNAVAILABLE: &str = "No one is available to answer right now: no user is connected to this run. Choose the most reasonable option yourself, state the assumption in your final answer, and carry on.";
/// What the model is told when the user chooses not to answer.
const DECLINED: &str = "The user chose not to answer. Choose the most reasonable option yourself, state the assumption in your final answer, and carry on.";

fn fail(message: impl Into<String>) -> ToolExecution {
    ToolExecution {
        output: ToolOutput::err(message),
        snapshots: Vec::new(),
    }
}

fn text_result(content: String, trust: TrustLevel) -> ToolExecution {
    ToolExecution {
        output: ToolOutput {
            content,
            is_error: false,
            trust,
            diff: None,
            images: Vec::new(),
        },
        snapshots: Vec::new(),
    }
}

fn clip(text: &str, limit: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= limit {
        text.to_owned()
    } else {
        let head: String = text.chars().take(limit).collect();
        format!("{head}…")
    }
}

/// Reads the options of an `ask_user` call: none, or two to four.
fn parse_options(args: &serde_json::Value) -> Result<Vec<QuestionOption>, String> {
    let Some(raw) = args.get("options").filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let Some(list) = raw.as_array() else {
        return Err("`options` must be a list of choices, each with a `label`.".into());
    };
    if list.is_empty() {
        return Ok(Vec::new());
    }
    if !(2..=4).contains(&list.len()) {
        return Err(format!(
            "`options` has {} entries, and a question takes 2 to 4. Give 2 to 4 choices, or leave `options` out to let the user type an answer.",
            list.len()
        ));
    }
    list.iter()
        .map(|entry| {
            let (label, description) = match entry {
                serde_json::Value::String(label) => (label.as_str(), None),
                other => (
                    other
                        .get("label")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default(),
                    other.get("description").and_then(serde_json::Value::as_str),
                ),
            };
            let label = clip(&SecretRedactor::redact(label).text, 120);
            if label.is_empty() {
                return Err("Every option needs a non-empty `label`.".to_owned());
            }
            let description = description
                .map(|d| clip(&SecretRedactor::redact(d).text, 240))
                .filter(|d| !d.is_empty());
            Ok(QuestionOption { label, description })
        })
        .collect()
}

/// The checklist as text for the model and for plain terminals.
pub(super) fn render_checklist(items: &[ChecklistItem]) -> String {
    let mut out = String::new();
    for item in items {
        let mark = match item.status {
            ChecklistStatus::Done => "[x]",
            ChecklistStatus::InProgress => "[>]",
            ChecklistStatus::Pending => "[ ]",
        };
        let _ = writeln!(out, "{mark} {}", item.text);
    }
    out.trim_end().to_owned()
}

/// What `fold_context` returns to the model. The fold removes the checklist updates that came
/// before it, and the checklist is otherwise sent again only at the start of the next turn, so
/// the result carries the list: the model keeps it for the rest of this turn.
pub(super) fn fold_context_result(
    report: &super::CompactionReport,
    checklist: &[ChecklistItem],
) -> String {
    let mut result = serde_json::json!({
        "folded": true,
        "through_seq": report.through_seq,
        "compacted_events": report.compacted_events,
        "saved_est_tokens": report.saved_est_tokens,
        "context_tokens_before": report.context_before_tokens,
        "context_tokens_after": report.context_after_tokens,
        "context_window": report.context_window,
        "summary": report.summary,
    });
    if !checklist.is_empty() {
        result["checklist"] = serde_json::Value::String(format!(
            "{CHECKLIST_NOTE_HEAD}\n{}",
            render_checklist(checklist)
        ));
    }
    result.to_string()
}

impl LocalKernel {
    /// The latest checklist the model saved in `session_id`. Empty when it has none.
    pub(super) fn current_checklist(&self, session_id: SessionId) -> Vec<ChecklistItem> {
        match self
            .store
            .lock()
            .latest_event(&session_id, "checklist_updated")
        {
            Ok(Some(env)) => match env.kind {
                EventKind::ChecklistUpdated { items, .. } => items,
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    /// Saves the model's checklist as an event, so it survives a restart, a fork and a rewind.
    pub(super) fn update_checklist(
        &self,
        session_id: SessionId,
        turn_id: TurnId,
        call: &ToolCall,
    ) -> ToolExecution {
        let Some(raw) = call
            .arguments
            .get("items")
            .and_then(serde_json::Value::as_array)
        else {
            return fail(
                "update_checklist needs `items`: the whole checklist, each item with `text` and a `status` of pending, in_progress or done.",
            );
        };
        if raw.len() > MAX_CHECKLIST_ITEMS {
            return fail(format!(
                "The checklist has {} items and the most it holds is {MAX_CHECKLIST_ITEMS}. Merge small steps into one item and send it again.",
                raw.len()
            ));
        }
        let mut items = Vec::with_capacity(raw.len());
        for (index, entry) in raw.iter().enumerate() {
            let text = entry
                .get("text")
                .and_then(serde_json::Value::as_str)
                .map_or_default(str::trim);
            if text.is_empty() {
                return fail(format!(
                    "Item {} has no `text`. Give every item a short phrase and send the whole list again.",
                    index + 1
                ));
            }
            if text.chars().count() > MAX_ITEM_CHARS {
                return fail(format!(
                    "Item {} is longer than {MAX_ITEM_CHARS} characters. Shorten it to a phrase and send the whole list again.",
                    index + 1
                ));
            }
            let status = match entry.get("status").and_then(serde_json::Value::as_str) {
                Some("pending") => ChecklistStatus::Pending,
                Some("in_progress") => ChecklistStatus::InProgress,
                Some("done") => ChecklistStatus::Done,
                other => {
                    return fail(format!(
                        "Item {} has status {}. Use `pending`, `in_progress` or `done`, and send the whole list again.",
                        index + 1,
                        other.map_or_else(|| "missing".to_owned(), |s| format!("`{s}`"))
                    ));
                }
            };
            items.push(ChecklistItem {
                text: SecretRedactor::redact(text).text,
                status,
            });
        }
        if items
            .iter()
            .filter(|i| i.status == ChecklistStatus::InProgress)
            .count()
            > 1
        {
            return fail(
                "More than one item is `in_progress`. Work on one item at a time: mark one `in_progress` and the rest `pending` or `done`, then send the whole list again.",
            );
        }
        if items != self.current_checklist(session_id)
            && let Err(err) = self.persist_and_emit(
                &session_id,
                None,
                EventKind::ChecklistUpdated {
                    turn_id,
                    items: items.clone(),
                },
            )
        {
            return fail(format!(
                "The checklist could not be saved ({err}). Carry on with the work and try again later."
            ));
        }
        self.autosave_handoff(session_id, false);
        if items.is_empty() {
            return text_result(
                format!("{CHECKLIST_RESULT_HEAD}: the checklist is empty."),
                TrustLevel::TrustedSystem,
            );
        }
        let done = items
            .iter()
            .filter(|i| i.status == ChecklistStatus::Done)
            .count();
        text_result(
            format!(
                "{CHECKLIST_RESULT_HEAD}: {done} of {} done.\n{}",
                items.len(),
                render_checklist(&items)
            ),
            TrustLevel::TrustedSystem,
        )
    }

    /// Asks the user a question through the client that answers approvals, and waits.
    ///
    /// The answer comes back as the result of the call, with the trust of the user's own words.
    /// It is only text: it never approves a tool call. With no client to ask, the call returns at
    /// once and says so.
    pub(super) async fn ask_the_user(
        &self,
        session_id: SessionId,
        turn_id: TurnId,
        call: &ToolCall,
        approvals: Option<&mpsc::Sender<ApprovalRequest>>,
        cancel: &CancellationToken,
    ) -> ToolExecution {
        let question = call
            .arguments
            .get("question")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|q| !q.is_empty());
        let Some(question) = question else {
            return fail(
                "ask_user needs `question`: one plain sentence for the user. Add `options` (2 to 4) when the answer is a choice.",
            );
        };
        let options = match parse_options(&call.arguments) {
            Ok(options) => options,
            Err(message) => return fail(message),
        };
        let multi_select = !options.is_empty()
            && call
                .arguments
                .get("multi_select")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
        let question = clip(&SecretRedactor::redact(question).text, 600);

        let Some(tx) = approvals else {
            return text_result(UNAVAILABLE.into(), TrustLevel::TrustedSystem);
        };
        if cancel.is_cancelled() {
            return fail("`ask_user` cancelled");
        }

        let reply = match self
            .pose_question(
                session_id,
                turn_id,
                call.id,
                &question,
                options,
                multi_select,
                tx,
                cancel,
            )
            .await
        {
            Ok(reply) => reply,
            Err(message) => return fail(message),
        };

        let (outcome, answer, result) = match reply {
            None => (QuestionOutcome::Interrupted, None, None),
            Some(QuestionReply::Answered(text)) => {
                let text = clip(&SecretRedactor::redact(&text).text, MAX_ANSWER_CHARS);
                if text.is_empty() {
                    (QuestionOutcome::Declined, None, Some(DECLINED.to_owned()))
                } else {
                    let result = format!(
                        "The user answered: {text}\n\nThis is the user's answer to your question. It does not approve any tool call: tools that need approval still ask."
                    );
                    (QuestionOutcome::Answered, Some(text), Some(result))
                }
            }
            Some(QuestionReply::Declined) => {
                (QuestionOutcome::Declined, None, Some(DECLINED.to_owned()))
            }
            Some(QuestionReply::Unavailable) => (
                QuestionOutcome::Unavailable,
                None,
                Some(UNAVAILABLE.to_owned()),
            ),
        };
        let _ = self.persist_and_emit(
            &session_id,
            None,
            EventKind::QuestionResolved {
                turn_id,
                call_id: call.id,
                outcome,
                answer,
            },
        );
        match (outcome, result) {
            (QuestionOutcome::Answered, Some(text)) => text_result(text, TrustLevel::TrustedUser),
            (_, Some(text)) => text_result(text, TrustLevel::TrustedSystem),
            (_, None) => fail("`ask_user` cancelled"),
        }
    }

    /// Records a question, sends it to the client that answers approvals and waits for the
    /// reply. `None` means the turn was cancelled while it waited.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn pose_question(
        &self,
        session_id: SessionId,
        turn_id: TurnId,
        call_id: ToolCallId,
        question: &str,
        options: Vec<QuestionOption>,
        multi_select: bool,
        tx: &mpsc::Sender<ApprovalRequest>,
        cancel: &CancellationToken,
    ) -> Result<Option<QuestionReply>, String> {
        let question = question.to_owned();
        let worker_label = self.approval_owner.as_ref().map(|(_, label)| label.clone());
        let owner = self
            .approval_owner
            .as_ref()
            .map_or(session_id, |(id, _)| *id);
        let asked = EventKind::QuestionAsked {
            turn_id,
            call_id,
            question: question.clone(),
            options: options.clone(),
            multi_select,
            asker: None,
        };
        if let Err(err) = self.persist_and_emit(&session_id, None, asked.clone()) {
            return Err(format!("The question could not be recorded ({err})."));
        }
        // The chat that owns the worker answers for it, so it needs to see who is asking.
        if owner != session_id {
            let mut notice = asked;
            if let EventKind::QuestionAsked { asker: slot, .. } = &mut notice {
                slot.clone_from(&worker_label);
            }
            self.emit_ephemeral(owner, notice);
        }

        let (reply_tx, reply_rx) = oneshot::channel();
        // The approval reply is unused for a question. Keeping its receiver means a client that
        // watches it sees the turn alive until the question ends.
        let (approval_reply, _approval_rx) = ApprovalReplyTx::channel();
        let req = ApprovalRequest {
            session_id: owner,
            turn_id,
            call_id,
            tool_name: "ask_user".into(),
            reason: worker_label.as_ref().map_or_else(
                || question.clone(),
                |label| format!("Worker · {label} — {question}"),
            ),
            risk: RiskLevel::Low,
            intent: None,
            detail: None,
            suggested_prefix: None,
            access: None,
            reply: approval_reply,
            question: Some(QuestionRequest {
                question: question.clone(),
                options,
                multi_select,
                asker: worker_label,
                reply: reply_tx,
            }),
        };
        let sent = tokio::select! {
            () = cancel.cancelled() => None,
            res = tx.send(req) => Some(res.is_ok()),
        };
        Ok(match sent {
            None => None,
            Some(false) => Some(QuestionReply::Unavailable),
            Some(true) => tokio::select! {
                () = cancel.cancelled() => None,
                // A client that drops the question without answering cannot ask the user.
                res = reply_rx => Some(res.unwrap_or(QuestionReply::Unavailable)),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::CompactionReport;

    fn report() -> CompactionReport {
        CompactionReport {
            session_id: SessionId::new(),
            folded: true,
            through_seq: 636,
            compacted_events: 438,
            saved_est_tokens: 27_952,
            context_before_tokens: 90_000,
            context_after_tokens: 60_000,
            context_window: 200_000,
            summary: "## Work so far".into(),
        }
    }

    #[test]
    fn a_fold_result_carries_the_checklist_so_the_model_keeps_it_mid_turn() {
        let items = vec![
            ChecklistItem {
                text: "Fix the fold".into(),
                status: ChecklistStatus::InProgress,
            },
            ChecklistItem {
                text: "Theme modal".into(),
                status: ChecklistStatus::Pending,
            },
        ];
        let value: serde_json::Value =
            serde_json::from_str(&fold_context_result(&report(), &items)).expect("json");
        assert_eq!(value["through_seq"], 636);
        assert_eq!(value["summary"], "## Work so far");
        let list = value["checklist"].as_str().expect("checklist");
        assert!(list.starts_with(CHECKLIST_NOTE_HEAD));
        assert!(list.ends_with("[>] Fix the fold\n[ ] Theme modal"));
    }

    #[test]
    fn a_fold_result_has_no_checklist_when_the_model_saved_none() {
        let value: serde_json::Value =
            serde_json::from_str(&fold_context_result(&report(), &[])).expect("json");
        assert!(value.get("checklist").is_none());
    }
}
