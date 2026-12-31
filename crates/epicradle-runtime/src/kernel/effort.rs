//! Temporary reasoning effort. A lease belongs to the running turn, not the session log:
//! replay, worker forks, cancellation and a new prompt cannot revive it.
use epicradle_types::{Effort, EffortPolicy, ModelSettings};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    effort: Effort,
    #[serde(default = "default_calls")]
    tool_calls: usize,
    #[serde(default = "default_seconds")]
    seconds: u64,
}

const fn default_calls() -> usize {
    4
}
const fn default_seconds() -> u64 {
    120
}

impl Request {
    pub(super) fn parse(args: &serde_json::Value) -> Result<Self, String> {
        let req: Self = serde_json::from_value(args.clone()).map_err(|_| {
            "Expected effort (none, minimal, low, medium, high, xhigh or max), optional tool_calls and seconds."
        })?;
        if !(1..=32).contains(&req.tool_calls) || !(1..=600).contains(&req.seconds) {
            return Err("Use 1–32 tool calls and 1–600 seconds.".into());
        }
        Ok(req)
    }

    pub(super) fn automatic(self, settings: &ModelSettings) -> bool {
        let cap = match settings.effort_policy.unwrap_or_default() {
            EffortPolicy::Manual => return false,
            EffortPolicy::Lower => settings.effort,
            EffortPolicy::Bounded(cap) => Some(cap),
        };
        // Effort::ALL is ordered from none to max. An unknown provider baseline cannot
        // establish that a change is a reduction.
        cap.is_some_and(|limit| {
            Effort::ALL
                .iter()
                .take_while(|&&v| v != limit)
                .any(|&v| v == self.effort)
                || limit == self.effort
        })
    }

    pub(super) fn scope(self) -> String {
        format!(
            "{} effort this turn (tool call limit: {}; time limit: {}s; whichever comes first)",
            self.effort, self.tool_calls, self.seconds
        )
    }
}

pub(super) struct Lease {
    request: Request,
    expires: Instant,
    model: String,
    baseline: Option<Effort>,
    policy: Option<EffortPolicy>,
}

impl Lease {
    pub(super) fn new(request: Request, model: &str, settings: &ModelSettings) -> Self {
        Self {
            request,
            expires: Instant::now() + Duration::from_secs(request.seconds),
            model: model.to_owned(),
            baseline: settings.effort,
            policy: settings.effort_policy,
        }
    }

    pub(super) fn remaining(&self) -> String {
        format!(
            "{} call{} or {}s left",
            self.request.tool_calls,
            if self.request.tool_calls == 1 {
                ""
            } else {
                "s"
            },
            self.expires
                .saturating_duration_since(Instant::now())
                .as_secs()
        )
    }

    pub(super) fn charge(&mut self, calls: usize) {
        self.request.tool_calls = self.request.tool_calls.saturating_sub(calls);
    }

    /// Check at each provider boundary, including retries. Never interrupt an in-flight reply.
    pub(super) fn apply(&self, model: &str, settings: &mut ModelSettings) -> bool {
        if self.request.tool_calls == 0
            || Instant::now() >= self.expires
            || self.model != model
            || self.baseline != settings.effort
            || self.policy != settings.effort_policy
        {
            return false;
        }
        settings.effort = Some(self.request.effort);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn effort_policy_requires_explicit_authority_and_bounded_inputs() {
        let req = Request::parse(&json!({"effort":"high"})).unwrap();
        let mut settings = ModelSettings::default();
        assert!(!req.automatic(&settings));
        settings.effort_policy = Some(EffortPolicy::Lower);
        assert!(!req.automatic(&settings));
        settings.effort = Some(Effort::XHigh);
        assert!(req.automatic(&settings));
        settings.effort_policy = Some(EffortPolicy::Bounded(Effort::Medium));
        assert!(!req.automatic(&settings));
        for args in [
            json!({"effort":"high","seconds":601}),
            json!({"effort":"high","tool_calls":0}),
            json!({"effort":"high","session_id":"other"}),
            json!({"effort":"turbo"}),
        ] {
            assert!(Request::parse(&args).is_err());
        }
    }

    #[test]
    fn effort_lease_expires_on_time_batch_model_or_operator_change() {
        let req = Request::parse(&json!({"effort":"low"})).unwrap();
        let base = ModelSettings::default();
        let mut lease = Lease::new(req, "m", &base);
        assert!(lease.apply("m", &mut base.clone()));
        assert!(!lease.apply("other", &mut base.clone()));
        let mut changed = base.clone();
        changed.effort = Some(Effort::Medium);
        assert!(!lease.apply("m", &mut changed));
        lease.expires = Instant::now();
        assert!(!lease.apply("m", &mut base.clone()));
        let mut lease = Lease::new(req, "m", &base);
        lease.charge(8);
        assert!(!lease.apply("m", &mut base.clone()));
    }
}
