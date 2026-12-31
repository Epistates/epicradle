//! Keeps a turn on a model its provider offers. A session can hold a model that has since left
//! a local server's library, or a worker's model can name one that was never installed here.
//! Before the turn runs, the kernel checks the model against what the provider lists now. A
//! worker falls back to the model of the chat that started it. Otherwise the user chooses among
//! the models that are available, or, with no one to ask, the turn is refused and says which
//! models are.
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use epicradle_types::{AgentClass, DiscoveredModel, EventKind, QuestionOption, QuestionOutcome};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{ApprovalRequest, KernelService, LocalKernel, QuestionReply, SessionId, TurnId};

/// How long a provider's list of models is trusted when it says a model is there. A list that
/// lacks the model is always asked for again.
const ROSTER_TTL: Duration = Duration::from_secs(20);
/// Most models named in a message or offered as choices.
const MAX_LISTED: usize = 8;
const MAX_OPTIONS: usize = 4;
const CANCEL_LABEL: &str = "Cancel this message";

/// What the provider says about one model.
#[derive(Debug)]
pub(super) enum ModelCheck {
    /// The provider lists the model.
    Available,
    /// Not checked: a cloud provider, whose list is not complete, or a server that did not
    /// answer, whose own error is the better message.
    Unverified,
    /// The provider answered with models, and this one is not among them.
    Missing {
        provider: String,
        available: Vec<DiscoveredModel>,
    },
}

/// What a turn does about its model.
#[derive(Debug)]
pub(super) enum ModelOutcome {
    /// Run the turn. The model is the one to use, and a note says if it changed.
    Proceed { note: Option<String> },
    /// Do not run the turn: the message says why.
    Refuse(String),
    /// The turn was cancelled while the user was being asked.
    Cancelled,
}

/// Local servers list the models they have, and that list is the whole truth about what a
/// request to them can use.
fn is_local_provider(provider: &str) -> bool {
    provider.starts_with("lmstudio@")
        || matches!(provider, "lmstudio" | "ollama" | "llamacpp" | "vllm")
}

fn names(models: &[DiscoveredModel]) -> String {
    let mut text = models
        .iter()
        .take(MAX_LISTED)
        .map(|m| format!("`{}`", m.model))
        .collect::<Vec<_>>()
        .join(", ");
    if models.len() > MAX_LISTED {
        let _ = write!(text, " and {} more", models.len() - MAX_LISTED);
    }
    text
}

/// The message for a turn that cannot run because its model is not offered.
pub(super) fn not_offered(model: &str, provider: &str, available: &[DiscoveredModel]) -> String {
    format!(
        "The model `{model}` is not one `{provider}` offers now. Available: {}. Choose one with `/model`, or start with `--model {provider}/<name>`.",
        names(available)
    )
}

/// The available model an answer names, by its spec, its id or its display name.
fn pick<'a>(answer: &str, available: &'a [DiscoveredModel]) -> Option<&'a DiscoveredModel> {
    let answer = answer.trim().trim_matches('`');
    available.iter().find(|m| {
        m.spec.eq_ignore_ascii_case(answer)
            || m.model.eq_ignore_ascii_case(answer)
            || m.display_name
                .as_deref()
                .is_some_and(|d| d.eq_ignore_ascii_case(answer))
    })
}

impl LocalKernel {
    /// Asks the model's provider whether it offers `model`.
    pub(super) async fn check_model(&self, model: &str) -> ModelCheck {
        let spec = self.provider.model_spec(model);
        let Some((provider, _)) = spec.split_once('/') else {
            return ModelCheck::Unverified;
        };
        if !is_local_provider(provider) {
            return ModelCheck::Unverified;
        }
        let trusted = lock_roster(self, provider, |entry| {
            entry.is_some_and(|(at, models)| {
                at.elapsed() < ROSTER_TTL && models.iter().any(|m| m.spec == spec)
            })
        });
        if trusted {
            return ModelCheck::Available;
        }
        let found = self.provider.discover_models_for_provider(provider).await;
        if found.models.is_empty() {
            // The server is down or has nothing: the provider call reports that itself.
            return ModelCheck::Unverified;
        }
        let listed = found.models.iter().any(|m| m.spec == spec);
        super::lock(&self.model_rosters)
            .insert(provider.to_owned(), (Instant::now(), found.models.clone()));
        if listed {
            ModelCheck::Available
        } else {
            ModelCheck::Missing {
                provider: provider.to_owned(),
                available: found.models,
            }
        }
    }

    /// Makes sure the turn of `session_id` runs on a model its provider offers, changing the
    /// session's model when it must.
    pub(super) async fn ensure_model_offered(
        &self,
        session_id: SessionId,
        turn_id: TurnId,
        approvals: Option<&mpsc::Sender<ApprovalRequest>>,
        cancel: &CancellationToken,
    ) -> ModelOutcome {
        let model = self.resolve_model_for_session(&session_id, AgentClass::Orchestrator);
        if super::is_unset_model(&model) {
            return ModelOutcome::Proceed { note: None };
        }
        let ModelCheck::Missing {
            provider,
            available,
        } = self.check_model(&model).await
        else {
            return ModelOutcome::Proceed { note: None };
        };

        // A worker takes the model of the chat that started it.
        let parent = self
            .store
            .lock()
            .get_session(&session_id)
            .ok()
            .flatten()
            .and_then(|s| s.parent_session_id);
        if let Some(parent) = parent {
            let parent_model = self.resolve_model_for_session(&parent, AgentClass::Orchestrator);
            if parent_model != model
                && !super::is_unset_model(&parent_model)
                && !matches!(
                    self.check_model(&parent_model).await,
                    ModelCheck::Missing { .. }
                )
                && self
                    .set_session_role_model(
                        session_id,
                        AgentClass::Orchestrator,
                        parent_model.clone(),
                    )
                    .is_ok()
            {
                return ModelOutcome::Proceed {
                    note: Some(format!(
                        "The model `{model}` is not one `{provider}` offers now, so this worker uses `{parent_model}`, the model of the chat that started it."
                    )),
                };
            }
        }

        let refusal = not_offered(&model, &provider, &available);
        let Some(tx) = approvals else {
            return ModelOutcome::Refuse(refusal);
        };
        let mut options: Vec<QuestionOption> = available
            .iter()
            .take(MAX_OPTIONS)
            .map(|m| QuestionOption {
                label: m.model.clone(),
                description: Some(
                    if m.loaded {
                        "loaded now"
                    } else {
                        "in the library"
                    }
                    .into(),
                ),
            })
            .collect();
        if options.len() < 2 {
            options.push(QuestionOption {
                label: CANCEL_LABEL.into(),
                description: Some("Leave this chat's model as it is.".into()),
            });
        }
        let question = format!(
            "The model `{model}` is not one `{provider}` offers now. Which model should this chat use? Available: {}.",
            names(&available)
        );
        let call_id = epicradle_types::ToolCallId::new();
        let reply = match self
            .pose_question(
                session_id, turn_id, call_id, &question, options, false, tx, cancel,
            )
            .await
        {
            Ok(Some(reply)) => reply,
            Ok(None) => return ModelOutcome::Cancelled,
            Err(_) => return ModelOutcome::Refuse(refusal),
        };
        let chosen = match &reply {
            QuestionReply::Answered(text) => pick(text, &available).cloned(),
            _ => None,
        };
        let (outcome, answer) = match (&reply, &chosen) {
            (_, Some(m)) => (QuestionOutcome::Answered, Some(m.spec.clone())),
            (QuestionReply::Unavailable, _) => (QuestionOutcome::Unavailable, None),
            _ => (QuestionOutcome::Declined, None),
        };
        let _ = self.persist_and_emit(
            &session_id,
            None,
            EventKind::QuestionResolved {
                turn_id,
                call_id,
                outcome,
                answer,
            },
        );
        let Some(chosen) = chosen else {
            return ModelOutcome::Refuse(refusal);
        };
        match self.set_session_role_model(session_id, AgentClass::Orchestrator, chosen.spec.clone())
        {
            Ok(()) => ModelOutcome::Proceed {
                note: Some(format!("This chat now uses `{}`.", chosen.spec)),
            },
            Err(err) => ModelOutcome::Refuse(format!("{refusal} ({err})")),
        }
    }
}

fn lock_roster<T>(
    kernel: &LocalKernel,
    provider: &str,
    read: impl FnOnce(Option<&(Instant, Vec<DiscoveredModel>)>) -> T,
) -> T {
    read(super::lock(&kernel.model_rosters).get(provider))
}
