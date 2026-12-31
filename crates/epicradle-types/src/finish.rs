//! Plain words for [`FinishReason`], shared by every client and the model-facing notes.

use crate::events::FinishReason;

impl FinishReason {
    /// Why a turn ended, as a short clause that reads after "because": for example
    /// "it reached its step limit". Never the raw variant name.
    #[must_use]
    pub const fn words(self) -> &'static str {
        match self {
            Self::Stop => "it finished",
            Self::ToolUse => "it was waiting for a tool result",
            Self::MaxTokens => "it ran out of output tokens",
            Self::BudgetExceeded => "it reached its spending limit",
            Self::Cancelled => "it was cancelled",
            Self::Failed => "it failed",
            Self::StepLimit => "it reached its step limit",
        }
    }

    /// The reason whose variant name is `name` (`Stop`, `StepLimit`), for callers that kept
    /// only the name.
    #[must_use]
    pub fn from_variant_name(name: &str) -> Option<Self> {
        [
            Self::Stop,
            Self::ToolUse,
            Self::MaxTokens,
            Self::BudgetExceeded,
            Self::Cancelled,
            Self::Failed,
            Self::StepLimit,
        ]
        .into_iter()
        .find(|reason| format!("{reason:?}") == name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_reason_reads_as_plain_words() {
        for reason in [
            FinishReason::Stop,
            FinishReason::ToolUse,
            FinishReason::MaxTokens,
            FinishReason::BudgetExceeded,
            FinishReason::Cancelled,
            FinishReason::Failed,
            FinishReason::StepLimit,
        ] {
            let words = reason.words();
            assert!(words.starts_with("it "), "{words}");
            assert!(!words.contains(&format!("{reason:?}")), "{words}");
        }
    }
}
