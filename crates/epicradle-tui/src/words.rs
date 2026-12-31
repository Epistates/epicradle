//! Plain-language text for what the terminal UI shows. Nothing here prints an internal
//! name, a Rust `Debug` form or an identifier the operator has no use for.

use std::fmt::Debug;

use epicradle_types::{ApprovalDecision, FinishReason};
use jiff::Timestamp;
use jiff::tz::TimeZone;

/// Turns the `Debug` name of a plain enum value (`StepLimit`) into lowercase words
/// (`step limit`). Values with fields keep only their name.
pub(crate) fn words(value: &dyn Debug) -> String {
    let debug = format!("{value:?}");
    let name = debug
        .split(|c: char| !c.is_alphanumeric())
        .next()
        .unwrap_or_default();
    let mut out = String::with_capacity(name.len() + 4);
    for (i, ch) in name.chars().enumerate() {
        if ch.is_uppercase() {
            if i > 0 {
                out.push(' ');
            }
            out.extend(ch.to_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

/// Uppercases the first letter: `step limit` becomes `Step limit`.
pub(crate) fn sentence(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// What the status line and a notice say when a turn ends for a reason other than a normal
/// stop. `None` means nothing needs saying.
pub(crate) fn finish_notice(reason: FinishReason) -> Option<&'static str> {
    match reason {
        FinishReason::Stop => None,
        FinishReason::Cancelled => Some("Turn cancelled."),
        FinishReason::ToolUse => Some(
            "The turn ended while the agent was waiting on tool results. Send \"continue\" to pick it up again.",
        ),
        FinishReason::MaxTokens => {
            Some("The reply was cut off at the output limit. Send \"continue\" and it will resume.")
        }
        FinishReason::BudgetExceeded => Some(
            "The session budget is used up. Run /meter to see spend and limits. To raise the limit, restart with --budget-usd <amount> or set budget_usd in your config file.",
        ),
        FinishReason::Failed => Some(
            "The turn failed. The error is shown above. Send your message again, or \"continue\", to retry.",
        ),
        FinishReason::StepLimit => Some(
            "The agent stopped because it reached the step limit for one turn. Send \"continue\" and it will carry on.",
        ),
    }
}

/// The short form of [`finish_notice`] for the status line.
pub(crate) fn finish_status(reason: FinishReason) -> &'static str {
    match reason {
        FinishReason::Stop => "Ready",
        FinishReason::Cancelled => "Turn cancelled",
        FinishReason::ToolUse => "Stopped · send \"continue\" to carry on",
        FinishReason::MaxTokens => "Reply cut off · send \"continue\" to resume",
        FinishReason::BudgetExceeded => "Budget used up · run /meter",
        FinishReason::Failed => "Turn failed · send it again to retry",
        FinishReason::StepLimit => "Step limit reached · send \"continue\" to carry on",
    }
}

/// Says what an approval answer did.
pub(crate) fn decision_text(
    decision: ApprovalDecision,
    tool: &str,
    prefix: Option<&str>,
) -> String {
    match decision {
        ApprovalDecision::AllowOnce => "Allowed this one call".into(),
        ApprovalDecision::AllowSession | ApprovalDecision::AllowPrefix if tool == "task_run" => {
            "Requested approval for this task and arguments in this chat".into()
        }
        ApprovalDecision::AllowAlways if tool == "task_run" => {
            "Requested standing approval for this task and arguments in this workspace".into()
        }
        ApprovalDecision::AllowSession => format!("Allowed every `{tool}` call for this session"),
        ApprovalDecision::AllowPrefix => match prefix {
            Some(prefix) => format!("Allowed `{prefix} …` commands"),
            None => "Allowed matching commands".into(),
        },
        ApprovalDecision::AllowAlways => match prefix {
            Some(prefix) => format!("Always allowed `{prefix} …` commands on this workspace"),
            None => "Allowed for good on this workspace".into(),
        },
        ApprovalDecision::Deny => "Denied".into(),
    }
}

/// The wording for how an approval was answered in a worker's activity.
pub(crate) fn decision_label(decision: ApprovalDecision) -> &'static str {
    match decision {
        ApprovalDecision::AllowOnce => "allowed once",
        ApprovalDecision::AllowSession => "allowed for the session",
        ApprovalDecision::AllowPrefix => "allowed by command prefix",
        ApprovalDecision::AllowAlways => "allowed for good",
        ApprovalDecision::Deny => "denied",
    }
}

/// One message for a failure the kernel also reported as an event. The kernel's wording for
/// an unset model names the web toolbar, so the terminal replaces it.
pub(crate) fn plain_error(message: &str) -> String {
    let message = message.trim();
    let message = message.strip_prefix("invalid input: ").unwrap_or(message);
    if message.starts_with("No model selected") {
        return "No model selected. Type /model to choose one.".into();
    }
    message.to_owned()
}

/// A time of day in the operator's time zone, for example `Dec 16 14:05`.
pub(crate) fn local_time(at: Timestamp) -> String {
    local_time_in(at, &TimeZone::system())
}

pub(crate) fn local_time_in(at: Timestamp, tz: &TimeZone) -> String {
    at.to_zoned_datetime(tz.clone())
        .strftime("%b %d %H:%M")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_names_become_words() {
        assert_eq!(words(&FinishReason::StepLimit), "step limit");
        assert_eq!(words(&ApprovalDecision::AllowSession), "allow session");
        assert_eq!(sentence("step limit"), "Step limit");
    }

    #[test]
    fn every_unusual_ending_says_what_to_do_next() {
        for reason in [
            FinishReason::MaxTokens,
            FinishReason::StepLimit,
            FinishReason::Failed,
            FinishReason::BudgetExceeded,
        ] {
            let text = finish_notice(reason).unwrap();
            assert!(!text.contains("StepLimit") && !text.contains("MaxTokens"));
            assert!(text.contains("continue") || text.contains("retry") || text.contains("/meter"));
        }
        assert!(finish_notice(FinishReason::Stop).is_none());
    }

    #[test]
    fn times_use_the_given_zone_not_utc() {
        let at: Timestamp = "2026-12-16T22:05:00Z".parse().unwrap();
        let tz = TimeZone::get("America/New_York").unwrap();
        assert_eq!(local_time_in(at, &tz), "Dec 16 17:05");
    }
}
