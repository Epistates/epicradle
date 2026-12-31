//! Output and outcome handling for `epicradle exec`.

use epicradle_types::{
    ApprovalDecision, EventEnvelope, EventKind, FinishReason, PolicyEffect, SessionId,
};

use crate::exit::{self, ExitFailure};

/// Prints the events of one turn and records how it went.
pub struct ExecPrinter {
    session_id: SessionId,
    json_mode: bool,
    error_message: Option<String>,
    finish_reason: Option<FinishReason>,
    denied: usize,
    /// Reply text already written for the assistant message now streaming.
    streamed: String,
}

impl ExecPrinter {
    pub fn new(session_id: SessionId, json_mode: bool) -> Self {
        Self {
            session_id,
            json_mode,
            error_message: None,
            finish_reason: None,
            denied: 0,
            streamed: String::new(),
        }
    }

    /// The reply text of a finished assistant message that streaming has not written yet.
    ///
    /// Streamed text is live-only: a consumer that fell behind loses it, and the stored
    /// message is then the only copy. Nothing streamed means the whole text is owed. A
    /// streamed prefix means the rest is owed. Text blocks are stored joined by a newline
    /// that streaming does not send, so anything else is taken as already written.
    fn unprinted_reply(&mut self, full: &str) -> String {
        let streamed = std::mem::take(&mut self.streamed);
        if streamed.is_empty() {
            full.to_owned()
        } else {
            full.strip_prefix(streamed.as_str())
                .unwrap_or_default()
                .to_owned()
        }
    }

    /// Handles one event. Returns true once the turn has completed.
    pub fn handle(&mut self, env: &EventEnvelope) -> bool {
        if env.session_id != self.session_id {
            return false;
        }
        if self.json_mode {
            if let Ok(line) = serde_json::to_string(env) {
                println!("{line}");
            }
        } else {
            match &env.kind {
                EventKind::AssistantDelta {
                    text,
                    thinking: false,
                    ..
                } => {
                    print!("{text}");
                    self.streamed.push_str(text);
                }
                EventKind::AssistantMessage { message, .. } => {
                    let full = message.joined_text();
                    print!("{}", self.unprinted_reply(&full));
                    // Ends the line, so the text of the next step starts on its own line.
                    if !full.is_empty() && !full.ends_with('\n') {
                        println!();
                    }
                }
                EventKind::ToolCallCompleted {
                    tool_name,
                    output,
                    duration_ms,
                    ..
                } => {
                    let status = if output.is_error { "err" } else { "ok" };
                    eprintln!("[tool:{tool_name} {status} {duration_ms}ms]");
                }
                EventKind::ErrorOccurred { message } => eprintln!("[error] {message}"),
                EventKind::ProviderNotice { message, .. } => eprintln!("[note] {message}"),
                // A turn that stopped mid-reply never stored the message that ends the line.
                EventKind::TurnCompleted { .. } if !self.streamed.is_empty() => println!(),
                _ => {}
            }
        }
        match &env.kind {
            EventKind::ErrorOccurred { message } => self.error_message = Some(message.clone()),
            EventKind::PolicyEvaluated { audit, .. } if audit.effect == PolicyEffect::Deny => {
                self.denied += 1;
            }
            EventKind::ApprovalResolved {
                decision: ApprovalDecision::Deny,
                ..
            } => self.denied += 1,
            EventKind::TurnCompleted { finish_reason, .. } => {
                self.finish_reason = Some(*finish_reason);
                return true;
            }
            _ => {}
        }
        false
    }

    pub fn into_outcome(self) -> TurnOutcome {
        TurnOutcome {
            error_message: self.error_message,
            finish_reason: self.finish_reason,
            denied: self.denied,
        }
    }
}

/// What a finished turn looked like.
#[derive(Debug, Default)]
pub struct TurnOutcome {
    pub error_message: Option<String>,
    pub finish_reason: Option<FinishReason>,
    pub denied: usize,
}

/// Counts the tool calls that policy or the approval gate denied in `events`.
pub fn count_denials<'a>(events: impl IntoIterator<Item = &'a EventEnvelope>) -> usize {
    events
        .into_iter()
        .filter(|env| match &env.kind {
            EventKind::PolicyEvaluated { audit, .. } => audit.effect == PolicyEffect::Deny,
            EventKind::ApprovalResolved { decision, .. } => *decision == ApprovalDecision::Deny,
            _ => false,
        })
        .count()
}

/// Maps a finished turn to success or an error with a specific exit code.
pub fn check_outcome(
    finish_reason: Option<FinishReason>,
    error_message: Option<&str>,
    denied: usize,
) -> color_eyre::Result<()> {
    match finish_reason {
        Some(FinishReason::Cancelled) => {
            return Err(ExitFailure::report(exit::CANCELLED, "turn cancelled"));
        }
        Some(FinishReason::BudgetExceeded) => {
            return Err(ExitFailure::report(
                exit::BUDGET_EXCEEDED,
                "turn aborted: budget limit exceeded",
            ));
        }
        _ => {}
    }
    if denied > 0 {
        return Err(ExitFailure::report(
            exit::DENIED,
            format!(
                "{denied} tool call(s) were denied, so the task could not be completed \
                 (pass --auto-approve to allow mutating tools in headless exec, or adjust policy)"
            ),
        ));
    }
    if let Some(msg) = error_message {
        return Err(ExitFailure::report(
            exit::GENERAL,
            format!("turn failed: {msg}"),
        ));
    }
    match finish_reason {
        Some(FinishReason::Failed) => Err(ExitFailure::report(exit::GENERAL, "turn failed")),
        Some(FinishReason::StepLimit) => Err(ExitFailure::report(
            exit::GENERAL,
            "the turn stopped at its step limit before the work was done \
             (raise it with `epicradle config set max_steps <n>`)",
        )),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use epicradle_types::{EventId, PolicyAuditEntry, TurnId};

    fn env(session_id: SessionId, seq: u64, kind: EventKind) -> EventEnvelope {
        EventEnvelope {
            seq,
            id: EventId::new(),
            session_id,
            parent_seq: None,
            timestamp: jiff::Timestamp::now(),
            kind,
        }
    }

    fn code(result: color_eyre::Result<()>) -> u8 {
        result.map_or_else(|e| exit::code_for(&e), |()| 0)
    }

    #[test]
    fn printer_owes_whatever_reply_text_streaming_did_not_write() {
        let mut printer = ExecPrinter::new(SessionId::new(), false);
        // Nothing streamed (the consumer lagged, or the provider does not stream).
        assert_eq!(printer.unprinted_reply("hello there"), "hello there");
        // Everything streamed.
        printer.streamed.push_str("hello there");
        assert_eq!(printer.unprinted_reply("hello there"), "");
        assert!(printer.streamed.is_empty(), "each message starts afresh");
        // Only the start streamed.
        printer.streamed.push_str("hello");
        assert_eq!(printer.unprinted_reply("hello there"), " there");
        // Two text blocks: stored with a newline between them, streamed without one.
        printer.streamed.push_str("onetwo");
        assert_eq!(printer.unprinted_reply("one\ntwo"), "");
    }

    #[test]
    fn outcomes_map_to_distinct_exit_codes() {
        assert_eq!(code(check_outcome(Some(FinishReason::Stop), None, 0)), 0);
        assert_eq!(
            code(check_outcome(Some(FinishReason::Stop), None, 2)),
            exit::DENIED
        );
        assert_eq!(
            code(check_outcome(Some(FinishReason::BudgetExceeded), None, 2)),
            exit::BUDGET_EXCEEDED
        );
        assert_eq!(
            code(check_outcome(Some(FinishReason::Cancelled), None, 0)),
            exit::CANCELLED
        );
        assert_eq!(
            code(check_outcome(Some(FinishReason::Stop), Some("boom"), 0)),
            exit::GENERAL
        );
        assert_eq!(
            code(check_outcome(Some(FinishReason::Failed), None, 0)),
            exit::GENERAL
        );
    }

    #[test]
    fn printer_counts_policy_and_approval_denials() {
        let sid = SessionId::new();
        let turn_id = TurnId::new();
        let mut printer = ExecPrinter::new(sid, true);
        let deny_audit = PolicyAuditEntry {
            tool_name: "write_file".into(),
            target: "a".into(),
            effect: PolicyEffect::Deny,
            matched_policies: Vec::new(),
            reason: String::new(),
            eval_micros: 0,
            tainted: false,
            settled: None,
        };
        assert!(!printer.handle(&env(
            sid,
            1,
            EventKind::PolicyEvaluated {
                turn_id,
                audit: deny_audit,
            }
        )));
        assert!(!printer.handle(&env(
            sid,
            2,
            EventKind::ApprovalResolved {
                turn_id,
                call_id: epicradle_types::ToolCallId::new(),
                decision: ApprovalDecision::Deny,
                reason: None,
            }
        )));
        // Another session's events are ignored.
        assert!(!printer.handle(&env(
            SessionId::new(),
            3,
            EventKind::ErrorOccurred {
                message: "x".into()
            }
        )));
        let outcome = printer.into_outcome();
        assert_eq!(outcome.denied, 2);
        assert!(outcome.error_message.is_none());
    }
}
