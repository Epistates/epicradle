//! Token usage metrics, prompt-cache accounting, and circuit-breaker budgets.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Errors raised when an execution breaches its configured budget limits.
#[derive(Debug, Error, Clone, PartialEq)]
pub enum BudgetError {
    /// Cumulative USD spend exceeded `max_usd`.
    #[error("budget exceeded: spent ${spent:.4} >= max ${max:.4}")]
    UsdLimitExceeded { spent: f64, max: f64 },
    /// Turn count exceeded `max_turns`.
    #[error("turn limit exceeded: {turns} >= max {max}")]
    TurnLimitExceeded { turns: u32, max: u32 },
    /// Cumulative output tokens exceeded `max_output_tokens`.
    #[error("output token limit exceeded: {tokens} >= max {max}")]
    OutputTokenLimitExceeded { tokens: u64, max: u64 },
}

/// Token consumption metrics for a single model call or aggregated session.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageMetrics {
    /// Uncached input tokens billed at full prompt rate.
    pub input_tokens: u64,
    /// Generated output tokens (including thinking tokens where applicable).
    pub output_tokens: u64,
    /// Input tokens served from provider KV prefix cache.
    pub cache_read_tokens: u64,
    /// Input tokens written into provider KV prefix cache.
    pub cache_write_tokens: u64,
}

impl UsageMetrics {
    /// Accumulates another metrics sample into `self`.
    pub fn add_assign(&mut self, other: Self) {
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.cache_read_tokens = self
            .cache_read_tokens
            .saturating_add(other.cache_read_tokens);
        self.cache_write_tokens = self
            .cache_write_tokens
            .saturating_add(other.cache_write_tokens);
    }

    /// Total prompt tokens across uncached, cache-read, and cache-write buckets.
    pub const fn total_prompt_tokens(self) -> u64 {
        self.input_tokens
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_write_tokens)
    }

    /// Prompt cache hit ratio in `[0.0, 1.0]`.
    pub fn cache_hit_ratio(self) -> f64 {
        let total = self.total_prompt_tokens();
        if total == 0 {
            return 0.0;
        }
        self.cache_read_tokens as f64 / total as f64
    }

    /// Estimates USD cost from per-million-token pricing (`in_per_m`, `out_per_m`, `cache_read_per_m`).
    pub fn estimate_usd(self, in_per_m: f64, out_per_m: f64, cache_read_per_m: f64) -> f64 {
        let m = 1_000_000.0;
        (self.input_tokens as f64 / m) * in_per_m
            + (self.output_tokens as f64 / m) * out_per_m
            + (self.cache_read_tokens as f64 / m) * cache_read_per_m
            + (self.cache_write_tokens as f64 / m) * (in_per_m * 1.25)
    }
}

/// A token count short enough for a status line: `842`, `13.3k`, `504k`, `1.0M`.
#[must_use]
pub fn compact_tokens(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=9_949 => format!("{:.1}k", n as f64 / 1_000.0),
        9_950..=999_499 => format!("{}k", (n + 500) / 1_000),
        _ => format!("{:.1}M", n as f64 / 1_000_000.0),
    }
}

/// Optional circuit-breaker bounds enforced by [`BudgetLedger`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BudgetLimits {
    /// Maximum USD allowed for the session or run.
    pub max_usd: Option<f64>,
    /// Maximum user/model turns allowed.
    pub max_turns: Option<u32>,
    /// Maximum cumulative output tokens allowed.
    pub max_output_tokens: Option<u64>,
}

/// Deterministic budget & rollout ledger.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct BudgetLedger {
    /// Configured circuit-breaker limits.
    pub limits: BudgetLimits,
    /// Cumulative token metrics.
    pub usage: UsageMetrics,
    /// Cumulative USD spent.
    pub total_usd: f64,
    /// Total model call steps recorded.
    pub model_calls: u32,
    /// Total completed turns recorded.
    pub turns: u32,
    /// Total tool calls recorded.
    pub tool_calls: u32,
}

impl BudgetLedger {
    /// Creates a new ledger enforcing `limits`.
    pub const fn new(limits: BudgetLimits) -> Self {
        Self {
            limits,
            usage: UsageMetrics {
                input_tokens: 0,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
            },
            total_usd: 0.0,
            model_calls: 0,
            turns: 0,
            tool_calls: 0,
        }
    }

    /// Records one model invocation's usage and USD cost.
    ///
    /// A cost that is NaN or infinite counts as unbounded spend, so the USD breaker trips
    /// instead of being disabled. A negative cost is ignored.
    pub fn record_model_call(&mut self, usage: UsageMetrics, cost_usd: f64) {
        self.usage.add_assign(usage);
        self.total_usd = if cost_usd.is_finite() {
            let sum = self.total_usd + cost_usd.max(0.0);
            let rounded = (sum * 1_000_000.0).round() / 1_000_000.0;
            if rounded.is_finite() {
                rounded
            } else {
                f64::MAX
            }
        } else {
            f64::MAX
        };
        self.model_calls = self.model_calls.saturating_add(1);
    }

    /// Records one completed turn.
    pub fn record_turn(&mut self) {
        self.turns = self.turns.saturating_add(1);
    }

    /// Records one executed tool call.
    pub fn record_tool_call(&mut self) {
        self.tool_calls = self.tool_calls.saturating_add(1);
    }

    /// Verifies that cumulative usage remains strictly below configured limits.
    pub fn check_within_limits(&self) -> Result<(), BudgetError> {
        if let Some(max) = self.limits.max_usd
            // Written so that a NaN on either side counts as exceeded.
            && self.total_usd.partial_cmp(&max) != Some(std::cmp::Ordering::Less)
        {
            return Err(BudgetError::UsdLimitExceeded {
                spent: self.total_usd,
                max,
            });
        }
        if let Some(max) = self.limits.max_turns
            && self.turns >= max
        {
            return Err(BudgetError::TurnLimitExceeded {
                turns: self.turns,
                max,
            });
        }
        if let Some(max) = self.limits.max_output_tokens
            && self.usage.output_tokens >= max
        {
            return Err(BudgetError::OutputTokenLimitExceeded {
                tokens: self.usage.output_tokens,
                max,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn token_counts_are_short_enough_for_a_status_line() {
        assert_eq!(compact_tokens(0), "0");
        assert_eq!(compact_tokens(842), "842");
        assert_eq!(compact_tokens(13_333), "13k");
        assert_eq!(compact_tokens(9_949), "9.9k");
        assert_eq!(compact_tokens(9_950), "10k");
        assert_eq!(compact_tokens(504_282), "504k");
        assert_eq!(compact_tokens(999_499), "999k");
        assert_eq!(compact_tokens(999_500), "1.0M");
        assert_eq!(compact_tokens(1_000_000), "1.0M");
        assert!(compact_tokens(u64::MAX).ends_with('M'));
    }

    use super::*;

    fn ledger(max_usd: f64) -> BudgetLedger {
        BudgetLedger::new(BudgetLimits {
            max_usd: Some(max_usd),
            ..BudgetLimits::default()
        })
    }

    #[test]
    fn non_finite_cost_trips_the_usd_breaker() {
        for cost in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut l = ledger(1.0);
            l.record_model_call(UsageMetrics::default(), cost);
            assert!(l.total_usd.is_finite(), "{cost}");
            assert!(l.check_within_limits().is_err(), "{cost}");
            // Later normal costs must not clear it.
            l.record_model_call(UsageMetrics::default(), 0.0);
            assert!(l.check_within_limits().is_err(), "{cost}");
        }
    }

    #[test]
    fn negative_cost_does_not_reduce_spend() {
        let mut l = ledger(1.0);
        l.record_model_call(UsageMetrics::default(), 0.5);
        l.record_model_call(UsageMetrics::default(), -10.0);
        assert!((l.total_usd - 0.5).abs() < 1e-9);
    }

    #[test]
    fn usage_counters_saturate() {
        let big = UsageMetrics {
            input_tokens: u64::MAX,
            output_tokens: u64::MAX,
            cache_read_tokens: u64::MAX,
            cache_write_tokens: u64::MAX,
        };
        let mut m = big;
        m.add_assign(big);
        assert_eq!(m, big);
        assert_eq!(big.total_prompt_tokens(), u64::MAX);
        let mut l = ledger(1.0);
        l.model_calls = u32::MAX;
        l.record_model_call(big, 0.0);
        assert_eq!(l.model_calls, u32::MAX);
    }
}
