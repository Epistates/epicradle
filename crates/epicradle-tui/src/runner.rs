//! Async Tokio event loop uniting `termina::EventReader`, `KernelService` streams,
//! mouse hover/drag/click routing, bracketed paste, window resize, and idle-aware `tick_rate()`.

use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;

use epicradle_evolve::render_evolution_diff;
use epicradle_runtime::{ApprovalRequest, KernelService, QuestionReply, export_session_markdown};
use epicradle_types::{ActionCardStatus, ApprovalDecision, BudgetLedger, BudgetLimits, SessionId};
use ratatui_termina::termina::event::{
    KeyCode, KeyEvent, KeyEventKind, Modifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui_termina::termina::{Event, EventReader};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::app::{
    Command, ControlPlaneSnapshot, Message, Model, ModelInit, PendingApproval, PendingQuestion,
    UiMode,
};
use crate::terminal::{EpiCradleTerminal, is_cursor_report};
use crate::theme::ThemePreset;

mod voice;
#[cfg(all(feature = "local-voice", unix))]
pub use voice::local::service::voice_command;

enum RuntimeInput {
    Term(Event),
    InputClosed,
}

enum AsyncMsg {
    Search(String, Vec<epicradle_storage::SessionSearchHit>),
    Workers(SessionId, crate::app::workers::WorkerPanel),
    Global(Message),
    Session(SessionId, Message),
}

/// The workers of `parent` as list rows, and how many of them are working right now.
fn worker_activity(
    mut board: Vec<epicradle_runtime::SessionBoardItem>,
    parent: SessionId,
) -> (Vec<(SessionId, String, u64)>, usize, usize) {
    use epicradle_types::SessionActivityState;
    board.retain(|item| {
        let s = &item.session;
        item.is_subagent
            && (s.parent_session_id == Some(parent) || s.root_session_id == Some(parent))
    });
    let running = board
        .iter()
        .filter(|item| {
            matches!(
                item.state,
                SessionActivityState::Working
                    | SessionActivityState::NeedsApproval
                    | SessionActivityState::NeedsInput
            )
        })
        .count();
    let flagged = board.iter().filter(|item| item.tainted).count();
    // Keep running jobs visible in short inspectors, newest first within each group.
    board.sort_by_key(|item| {
        matches!(
            item.state,
            SessionActivityState::Ready | SessionActivityState::Archived
        )
    });
    let rows = board
        .into_iter()
        .map(|item| {
            let s = item.session;
            let role = s.agent_class.map_or("worker", |c| c.as_str());
            let title = s
                .title
                .strip_prefix("[Subagent:")
                .and_then(|t| t.split_once("] "))
                .map_or(s.title.as_str(), |(_, t)| t);
            let activity = item.active_tool.as_deref().unwrap_or(match item.state {
                SessionActivityState::NeedsApproval => "Awaiting approval",
                SessionActivityState::NeedsInput => "Waiting",
                SessionActivityState::Archived => "Archived",
                SessionActivityState::Working => "Running",
                SessionActivityState::Ready => "Idle",
            });
            (
                s.id,
                format!(
                    "{}{activity} · {role} · {} · {}",
                    if item.tainted { "[TAINTED] " } else { "" },
                    title.replace(['\n', '\r'], " "),
                    s.model
                ),
                s.event_count,
            )
        })
        .collect();
    (rows, running, flagged)
}

async fn fetch_control_plane_snapshot(kernel: &Arc<dyn KernelService>) -> ControlPlaneSnapshot {
    let (
        pending_cards,
        crewmates,
        memory_facts,
        missions,
        schedules,
        artifacts,
        deployments,
        mesh_nodes,
        shared_principals,
        channel_bridges,
    ) = tokio::join!(
        kernel.list_action_cards(Some(ActionCardStatus::Pending), 50),
        kernel.list_crewmates(None),
        kernel.list_memory_facts(None, None, false),
        kernel.list_missions(None, 500),
        kernel.list_schedules(None),
        kernel.list_artifacts(None, 30),
        kernel.list_deployments(None),
        kernel.list_mesh_nodes(None),
        kernel.list_shared_principals(),
        kernel.list_channel_bridges(),
    );
    ControlPlaneSnapshot {
        pending_cards: pending_cards.unwrap_or_default(),
        crewmates: crewmates.unwrap_or_default(),
        memory_facts: memory_facts.unwrap_or_default(),
        missions: missions.unwrap_or_default(),
        schedules: schedules.unwrap_or_default(),
        artifacts: artifacts.unwrap_or_default(),
        deployments: deployments.unwrap_or_default(),
        mesh_nodes: mesh_nodes.unwrap_or_default(),
        shared_principals: shared_principals.unwrap_or_default(),
        channel_bridges: channel_bridges.unwrap_or_default(),
        local_capabilities: Some(kernel.local_capabilities()),
    }
}

/// Writes an export file. Without `overwrite` an existing file is never replaced (the check
/// and the create are one step, so a file made in between is not lost either).
fn write_export(dest: &std::path::Path, body: &[u8], overwrite: bool) -> std::io::Result<()> {
    use std::io::Write as _;
    if overwrite {
        return fs::write(dest, body);
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)?;
    file.write_all(body)
}

/// What the UI does after a rewind created `fork_id`. If the new chat cannot be loaded, the
/// current chat stays open and the operator is told where to find the new one.
fn rewound_messages(
    fork_id: SessionId,
    prompt: String,
    history: Result<Vec<epicradle_types::EventEnvelope>, impl std::fmt::Display>,
) -> (Option<SessionId>, Vec<Message>) {
    match history {
        Ok(history) => (
            Some(fork_id),
            vec![
                Message::SessionSwitched {
                    session_id: fork_id,
                    history,
                },
                Message::DraftPrompt(prompt),
                Message::SystemNotice(
                    "Restored files and chat. Edit the prompt to continue. Original chat saved."
                        .into(),
                ),
            ],
        ),
        Err(err) => (
            None,
            vec![Message::SystemNotice(format!(
                "Files were restored, but the new chat could not be opened: {err}. Find it with /resume. Original chat saved."
            ))],
        ),
    }
}

/// What a restore tells the operator, and how to undo it.
fn restored_notice(what: &str, files: usize, undoable: bool) -> String {
    let files_text = match files {
        0 => "No files needed to change".to_owned(),
        1 => format!("Restored 1 file {what}"),
        n => format!("Restored {n} files {what}"),
    };
    if undoable {
        format!(
            "{files_text}. Your files from just before this are saved as a checkpoint. To undo this restore, type /rewind undo."
        )
    } else {
        format!("{files_text}.")
    }
}

/// Where the answer to the prompt on screen goes: an approval or a question from the model.
enum PromptReply {
    Approval(epicradle_runtime::ApprovalReplyTx),
    Question(oneshot::Sender<QuestionReply>),
}

impl PromptReply {
    fn is_closed(&self) -> bool {
        match self {
            Self::Approval(tx) => tx.is_closed(),
            Self::Question(tx) => tx.is_closed(),
        }
    }

    /// Answers "no" for a prompt that is being dropped: deny an approval, decline a question.
    fn refuse(self) {
        match self {
            Self::Approval(tx) => {
                let _ = tx.send(ApprovalDecision::Deny);
            }
            Self::Question(tx) => {
                let _ = tx.send(QuestionReply::Declined);
            }
        }
    }
}

/// A prompt waiting behind the one on screen.
struct QueuedPrompt {
    approval: PendingApproval,
    question: Option<PendingQuestion>,
    reply: PromptReply,
}

impl QueuedPrompt {
    /// The message that puts this prompt on screen, and the channel its answer goes to.
    fn into_message(self) -> (Message, PromptReply) {
        let message = match self.question {
            Some(question) => Message::QuestionArrived(self.approval, question),
            None => Message::ApprovalArrived(self.approval),
        };
        (message, self.reply)
    }
}

/// Cancels the running turn and gives it a moment to record how it ended.
async fn stop_turn(
    active_cancel: &mut Option<CancellationToken>,
    active_turn: &mut Option<tokio::task::JoinHandle<()>>,
    pending_reply: &mut Option<PromptReply>,
    queued: &mut VecDeque<QueuedPrompt>,
) {
    if let Some(cancel) = active_cancel.take() {
        cancel.cancel();
    }
    drain_pending_approvals(pending_reply, queued);
    if let Some(turn) = active_turn.take() {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(3), turn).await;
    }
}

fn drain_pending_approvals(
    pending_reply: &mut Option<PromptReply>,
    queued: &mut VecDeque<QueuedPrompt>,
) {
    if let Some(reply) = pending_reply.take() {
        reply.refuse();
    }
    while let Some(prompt) = queued.pop_front() {
        prompt.reply.refuse();
    }
}

/// Runs the interactive dual-mode Ratatui + Termina event loop for `session_id`.
pub async fn run_tui(
    kernel: Arc<dyn KernelService>,
    session_id: SessionId,
    model_name: String,
    initial_mode: UiMode,
    initial_theme: ThemePreset,
    budget_limits: BudgetLimits,
) -> color_eyre::Result<()> {
    run_tui_with_catalog(
        kernel,
        session_id,
        model_name,
        initial_mode,
        initial_theme,
        budget_limits,
        Vec::new(),
    )
    .await
}

/// Run the interactive UI with searchable, read-only CLI command descriptions.
pub async fn run_tui_with_catalog(
    kernel: Arc<dyn KernelService>,
    session_id: SessionId,
    model_name: String,
    initial_mode: UiMode,
    initial_theme: ThemePreset,
    budget_limits: BudgetLimits,
    catalog: Vec<(String, String)>,
) -> color_eyre::Result<()> {
    run_tui_with_options(
        kernel,
        session_id,
        model_name,
        initial_mode,
        initial_theme,
        budget_limits,
        TuiOptions {
            catalog,
            config_path: None,
            continue_from_handoff: false,
        },
    )
    .await
}

/// Optional command descriptions and local operator config for interactive use.
#[derive(Default)]
pub struct TuiOptions {
    /// Static command descriptions.
    pub catalog: Vec<(String, String)>,
    /// Global config file. Omitted for remote connections.
    pub config_path: Option<PathBuf>,
    /// Start by carrying on from the workspace's handoff file (`epicradle --handoff`).
    pub continue_from_handoff: bool,
}

/// An error text without the kernel's "invalid input: " label, which means nothing to a user.
fn plain_error(text: &str) -> String {
    text.strip_prefix("invalid input: ")
        .unwrap_or(text)
        .to_owned()
}

/// Takes another chat's handoff (the newest, or number `pick`), restores its checklist into
/// `sid`, and sends the message that carries on from it (or why there is none) to the app.
fn spawn_pull_handoff(
    kernel: Arc<dyn KernelService>,
    tx: mpsc::Sender<AsyncMsg>,
    sid: SessionId,
    pick: Option<usize>,
) {
    tokio::spawn(async move {
        let answer = kernel
            .restore_handoff(sid, pick)
            .await
            .map_err(|err| plain_error(&err.to_string()));
        let _ = tx
            .send(AsyncMsg::Session(sid, Message::HandoffPulled(answer)))
            .await;
    });
}

/// Runs the terminal UI with operator settings available for named LM Studio servers.
pub async fn run_tui_with_options(
    kernel: Arc<dyn KernelService>,
    mut session_id: SessionId,
    model_name: String,
    initial_mode: UiMode,
    initial_theme: ThemePreset,
    budget_limits: BudgetLimits,
    options: TuiOptions,
) -> color_eyre::Result<()> {
    let (mut terminal, reader) = EpiCradleTerminal::open(initial_mode)?;
    let result = run_loop(
        &mut terminal,
        reader,
        kernel,
        &mut session_id,
        (model_name, options),
        initial_theme,
        budget_limits,
    )
    .await;
    let restore_res = terminal.restore();
    result?;
    restore_res?;
    Ok(())
}

fn studio_command(
    kernel: &dyn KernelService,
    path: Option<&std::path::Path>,
    args: &str,
) -> Result<String, String> {
    const HELP: &str = "/studio NAME URL to add or update, /studio NAME unset to remove. Choose a server and model per role with /model. Use HTTPS or a trusted private IP (HTTP is unencrypted).";
    if args.is_empty() {
        let mut rows = vec![HELP.to_owned()];
        rows.extend(
            kernel
                .available_providers()
                .into_iter()
                .filter(|p| p.id == "lmstudio" || p.id.starts_with("lmstudio@"))
                .map(|p| format!("{}  {}", p.id, p.detail)),
        );
        return Ok(rows.join("\n"));
    }
    let mut parts = args.split_whitespace();
    let (Some(name), Some(url), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(HELP.into());
    };
    let path = path.ok_or("Edit servers in the local epiCradle instance.")?;
    let current = epicradle_types::EpiCradleSettings::load_file(path)?;
    let previous = current.providers.clone();
    let mut preview = current;
    apply_studio_change(&mut preview, name, url)?;
    kernel
        .reconfigure_providers(preview.providers.clone())
        .map_err(|e| e.to_string())?;
    // Write under the config lock, re-applying the change to whatever is on disk now.
    if let Err(err) = epicradle_types::EpiCradleSettings::update_file(path, |settings| {
        apply_studio_change(settings, name, url)
    }) {
        kernel
            .reconfigure_providers(previous)
            .map_err(|e| format!("{err}. Rollback failed: {e}"))?;
        return Err(err);
    }
    Ok(format!(
        "Updated lmstudio@{name}. Use /model to select a model for each role."
    ))
}

fn apply_studio_change(
    settings: &mut epicradle_types::EpiCradleSettings,
    name: &str,
    url: &str,
) -> Result<(), String> {
    if url == "unset" {
        if settings.providers.lmstudio_servers.remove(name).is_none() {
            return Err(format!("Unknown LM Studio server {name}"));
        }
    } else {
        settings
            .providers
            .lmstudio_servers
            .insert(name.into(), url.into());
    }
    epicradle_runtime::connectllm_provider::validate_studio_servers(&settings.providers)
        .map_err(|e| e.to_string())
}

// Only probe registered runtimes. A listed model need not be loaded.
async fn local_model_status(kernel: &dyn KernelService, spec: String, delay: bool) -> &'static str {
    if delay {
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
    }
    let (provider, wire) = epicradle_runtime::parse_model_spec(&spec, "");
    if !kernel.available_providers().iter().any(|p| {
        p.id == provider && (p.local || provider == "lmstudio" || provider.starts_with("lmstudio@"))
    }) {
        return std::future::pending().await;
    }
    let result = kernel.discover_models_for_provider(provider).await;
    if result.error.is_some() {
        "Discovery failed"
    } else if let Some(found) = result.models.iter().find(|m| m.model == wire) {
        if found.loaded { "Loaded" } else { "Listed" }
    } else {
        "Not listed"
    }
}

async fn run_loop(
    terminal: &mut EpiCradleTerminal,
    reader: EventReader,
    kernel: Arc<dyn KernelService>,
    session_id: &mut SessionId,
    (model_name, options): (String, TuiOptions),
    initial_theme: ThemePreset,
    budget_limits: BudgetLimits,
) -> color_eyre::Result<()> {
    let TuiOptions {
        catalog,
        config_path,
        continue_from_handoff,
    } = options;
    let (term_tx, mut term_rx) = mpsc::channel::<RuntimeInput>(128);
    let cursor_tx = terminal.start_cursor_routing();
    thread::spawn(move || {
        loop {
            if let Ok(ev) = reader.read(|_| true) {
                if is_cursor_report(&ev) {
                    let _ = cursor_tx.try_send(ev);
                } else if term_tx.blocking_send(RuntimeInput::Term(ev)).is_err() {
                    break;
                }
            } else {
                let _ = term_tx.blocking_send(RuntimeInput::InputClosed);
                break;
            }
        }
    });

    let mut model = Model::new(ModelInit {
        session_id: *session_id,
        model_name,
        mode: terminal.mode(),
        context_bundle: kernel.context_bundle(),
        harness_tree: kernel.harness_tree(),
        policy_snapshot: kernel.policy_snapshot(),
        repo_map: kernel.repo_map(),
        mcp_snapshot: kernel.mcp_snapshot(),
        approval_mode: kernel.approval_mode(),
        ledger: BudgetLedger::new(budget_limits),
    })
    .with_theme(initial_theme);
    model.cli_catalog = catalog;
    if let Some(path) = &config_path
        && let Ok(config) = epicradle_types::EpiCradleSettings::load_file(path)
        && let Some(settings) = config.voice
    {
        model.voice.settings = settings;
    }

    // Subscribe first, so an event emitted while history loads is not missed. Events that
    // arrive twice are dropped through `live_cursor`.
    let mut kernel_events = kernel.subscribe();
    model.replay_history(kernel.load_events(*session_id).await?);
    if let Ok(m) = kernel.session_meter(*session_id).await {
        let _ = model.update(Message::ContextMeasured {
            tokens: m.est_context_tokens,
            window: m.context_window,
        });
    }
    if model.prompt_history.is_empty()
        && let Ok(history) = kernel.chat_history().await
    {
        model.prompt_history = history.prompts;
    }

    let mut events_open = true;
    let mut live_session = *session_id;
    let mut live_cursor = crate::SeqCursor::new(model.last_event_seq());
    let (approval_tx, mut approval_rx) = mpsc::channel::<ApprovalRequest>(16);
    let (async_msg_tx, mut async_msg_rx) = mpsc::channel::<AsyncMsg>(16);
    {
        let k = Arc::clone(&kernel);
        let tx = async_msg_tx.clone();
        tokio::spawn(async move {
            let snap = fetch_control_plane_snapshot(&k).await;
            let _ = tx
                .send(AsyncMsg::Global(Message::ControlPlaneUpdated(Box::new(
                    snap,
                ))))
                .await;
        });
    }
    if continue_from_handoff {
        spawn_pull_handoff(Arc::clone(&kernel), async_msg_tx.clone(), *session_id, None);
    }
    let mut pending_reply: Option<PromptReply> = None;
    let mut queued_approvals: VecDeque<QueuedPrompt> = VecDeque::new();
    let mut active_cancel: Option<CancellationToken> = None;
    let mut active_turn: Option<tokio::task::JoinHandle<()>> = None;
    let termination = crate::signals::termination();
    tokio::pin!(termination);

    let mut audio = voice::Audio::default();
    #[cfg(all(feature = "local-voice", unix))]
    {
        let s = &model.voice.settings;
        audio.configure(s, config_path.as_deref(), &async_msg_tx);
        let stt = s.preload(false);
        let tts = s.preload(true);
        if stt {
            audio.load(false, &mut model, async_msg_tx.clone());
        }
        if tts {
            audio.load(true, &mut model, async_msg_tx.clone());
        }
    }
    let mut shortcuts = voice::Shortcuts::default();
    let mut checked_session = *session_id;
    let configure = |model: &mut Model, sid| {
        let k = kernel.clone();
        let tx = async_msg_tx.clone();
        tokio::spawn(async move {
            if let Ok(grants) = k.approval_grants(sid).await {
                let _ = tx
                    .send(AsyncMsg::Session(sid, Message::GrantsUpdated(grants)))
                    .await;
            }
        });
        model.effort = kernel.session_model_settings(sid).effort;
        model.worker_spec = kernel.session_worker_spec(sid).unwrap_or_default();
        model.lite_spec = kernel
            .session_role_spec(sid, epicradle_types::AgentClass::Lite)
            .unwrap_or_default();
        model.reviewer_spec = kernel
            .session_role_spec(sid, epicradle_types::AgentClass::Reviewer)
            .unwrap_or_default();
        if let Some(spec) = kernel.session_model_spec(sid) {
            model.model_name = spec;
            model.model_status = "Configured";
        } else {
            model.model_status = "Default";
        }
        Box::pin(local_model_status(
            kernel.as_ref(),
            model.model_name.clone(),
            false,
        ))
    };
    let mut discovery_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut search_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut refreshing = false;
    let mut worker_refresh = tokio::time::interval(std::time::Duration::from_millis(700));
    worker_refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut probe = configure(&mut model, checked_session);
    loop {
        if checked_session != *session_id {
            audio.cancel();
            shortcuts = voice::Shortcuts::default();
            checked_session = *session_id;
            if model.prompt_history.is_empty()
                && let Ok(history) = kernel.chat_history().await
            {
                model.prompt_history = history.prompts;
            }
            probe = configure(&mut model, checked_session);
        }
        // A timed-out worker drops its approval receiver. Never leave a dead
        // prompt in front of the next worker or route a reply to the wrong one.
        queued_approvals.retain(|prompt| !prompt.reply.is_closed());
        if pending_reply.as_ref().is_some_and(PromptReply::is_closed) {
            pending_reply = None;
            model.pending_approval = None;
            model.pending_question = None;
            model.denial_note = None;
            model.held_prompt = None;
            model.status_line = "Prompt expired · worker stopped".into();
            if let Some(next) = queued_approvals.pop_front() {
                let (message, reply) = next.into_message();
                pending_reply = Some(reply);
                let _ = model.update(message);
            }
        }
        if model.voice_target_changed() {
            audio.cancel();
            model.voice.reset();
        }
        terminal.voice_keyboard(model.voice.settings.key)?;
        terminal.draw(|frame| model.view(frame))?;

        let tick_future = async {
            if let Some(dur) = model.tick_rate() {
                tokio::time::sleep(dur).await;
            } else {
                std::future::pending::<()>().await;
            }
        };

        let mut msgs = Vec::new();
        tokio::select! {
            result = audio.next(model.voice.settings.polish) => msgs.push(result),
            _ = worker_refresh.tick(), if !refreshing && model.watches_workers() => {
                refreshing=true;
                let (parent,selected,loaded)=(*session_id,model.workers.selected,model.workers.loaded);
                let k=kernel.clone();
                let tx=async_msg_tx.clone();
                tokio::spawn(async move {
                    let mut panel=crate::app::workers::WorkerPanel {selected,..Default::default()};
                    match k.session_board().await {
                        Ok(board)=>(panel.rows,panel.running,panel.tainted)=worker_activity(board,parent),
                        Err(err)=>panel.error=Some(format!("Worker activity unavailable · {err}")),
                    }
                    panel.team=k.team_snapshot(parent).await;
                    if let Some(id)=selected {
                        let count=panel.rows.iter().find(|row|row.0==id).map(|row|row.2);
                        if loaded.is_none() || loaded!=count {
                            match k.load_events(id).await {
                                Ok(events)=>{panel.timeline=crate::app::workers::timeline(&events);panel.loaded=count;}
                                Err(err)=>panel.timeline=format!("Activity unavailable · {err}"),
                            }
                        }
                    }
                    let _=tx.send(AsyncMsg::Workers(parent,panel)).await;
                });
            }
            status = &mut probe => {
                model.model_status = status;
                probe = Box::pin(local_model_status(kernel.as_ref(), model.model_name.clone(), true));
            }
            maybe_in = term_rx.recv() => {
                match maybe_in {
                    Some(RuntimeInput::Term(ev)) => {
                        shortcuts.input(&ev, &model, &mut msgs);
                    }
                    Some(RuntimeInput::InputClosed) | None => break,
                }
            }
            () = &mut termination => {
                // SIGTERM or SIGHUP: stop the turn and leave, so the terminal is restored.
                stop_turn(&mut active_cancel, &mut active_turn, &mut pending_reply, &mut queued_approvals).await;
                return Ok(());
            }
            res = kernel_events.recv(), if events_open => {
                if live_session != *session_id {
                    live_session = *session_id;
                    live_cursor = crate::SeqCursor::new(model.last_event_seq());
                }
                match res {
                    Ok(env) => {
                        if env.session_id == *session_id && live_cursor.admit(&env) {
                            msgs.push(Message::KernelEvent(Box::new(env)));
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        // Events were dropped. They are all in the event store.
                        let missed = crate::resync_after(
                            kernel.as_ref(),
                            *session_id,
                            &mut live_cursor,
                        )
                        .await;
                        msgs.extend(missed.into_iter().map(|env| Message::KernelEvent(Box::new(env))));
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        events_open = false;
                        msgs.push(Message::TurnFailed(
                            "Kernel event stream disconnected.".into(),
                        ));
                    }
                }
            }
            Some(ev) = async_msg_rx.recv() => {
                match ev {
                    AsyncMsg::Workers(parent,panel) => {
                        refreshing=false;
                        if parent==*session_id {
                            model.workers.rows=panel.rows;
                            model.workers.running=panel.running;
                            model.workers.tainted=panel.tainted;
                            model.workers.error=panel.error;
                            model.workers.team=panel.team;
                            if panel.selected==model.workers.selected && !panel.timeline.is_empty(){
                                model.workers.timeline=panel.timeline;
                                model.workers.loaded=panel.loaded;
                            }
                        }
                    }
                    AsyncMsg::Search(query,mut hits) => {
                        if model.sessions_modal_open && model.sessions_query.trim() == query {
                            hits.retain(|hit|model.sessions_list.iter().any(|chat|chat.id==hit.session_id));
                            hits.truncate(20);
                            msgs.push(Message::SessionSearchResults(hits));
                        }
                    }
                    AsyncMsg::Global(msg) => msgs.push(msg),
                    AsyncMsg::Session(sid, msg) if sid == *session_id => msgs.push(msg),
                    AsyncMsg::Session(_, _) => {}
                }
            }
            Some(req) = approval_rx.recv() => {
                let (reply, question) = match req.question {
                    Some(q) => (
                        PromptReply::Question(q.reply),
                        Some(PendingQuestion::new(q.question, q.options, q.multi_select, q.asker)),
                    ),
                    None => (PromptReply::Approval(req.reply), None),
                };
                if req.session_id != *session_id {
                    reply.refuse();
                    continue;
                }
                let approval = PendingApproval {
                    turn_id: req.turn_id,
                    call_id: req.call_id,
                    tool_name: req.tool_name,
                    reason: req.reason,
                    risk: req.risk,
                    intent: req.intent,
                    detail: req.detail,
                    suggested_prefix: req.suggested_prefix,
                    access: req.access,
                };
                let prompt = QueuedPrompt { approval, question, reply };
                if pending_reply.is_some() {
                    queued_approvals.push_back(prompt);
                } else {
                    // Put it on screen this round, with the rest of the messages.
                    let (message, reply) = prompt.into_message();
                    pending_reply = Some(reply);
                    msgs.push(message);
                }
            }
            () = tick_future => {
                msgs.push(Message::Tick);
            }
        }

        let mut idx = 0;
        while idx < msgs.len() {
            let m = msgs[idx].clone();
            idx += 1;

            for cmd in model.update(m) {
                match cmd {
                    Command::DiscoverVoice => {
                        let tx = async_msg_tx.clone();
                        tokio::task::spawn_blocking(move || {
                            let (stt, tts) = voice::discover();
                            let _ =
                                tx.blocking_send(AsyncMsg::Global(Message::VoiceCatalog(stt, tts)));
                        });
                    }
                    Command::LoadVoice(tts) => audio.load(tts, &mut model, async_msg_tx.clone()),
                    Command::StartVoiceService => {
                        #[cfg(all(feature = "local-voice", unix))]
                        {
                            audio.configure(
                                &model.voice.settings,
                                config_path.as_deref(),
                                &async_msg_tx,
                            );
                            for tts in [false, true] {
                                if model.voice.settings.preload(tts) {
                                    audio.load(tts, &mut model, async_msg_tx.clone());
                                }
                            }
                        }
                    }
                    Command::StopVoiceService => {
                        #[cfg(all(feature = "local-voice", unix))]
                        {
                            audio.stop_service(config_path.as_deref(), async_msg_tx.clone());
                            if !model.voice.settings.background {
                                audio.configure(
                                    &model.voice.settings,
                                    config_path.as_deref(),
                                    &async_msg_tx,
                                );
                            }
                        }
                        #[cfg(not(all(feature = "local-voice", unix)))]
                        msgs.push(Message::SystemNotice(
                            "No local voice service in this build".into(),
                        ));
                    }
                    Command::SaveVoice => {
                        let notice = match &config_path {
                            Some(path) => {
                                epicradle_types::EpiCradleSettings::update_file(path, |config| {
                                    #[cfg(all(feature = "local-voice", target_os = "macos"))]
                                    if config.voice.as_ref().is_some_and(|s| s.start_at_login)
                                        != model.voice.settings.start_at_login
                                    {
                                        voice::local::service::login(
                                            path,
                                            model.voice.settings.start_at_login,
                                        )?;
                                    }
                                    config.voice = Some(model.voice.settings.clone());
                                    Ok(())
                                })
                                .map(|_| {
                                    #[cfg(all(feature = "local-voice", unix))]
                                    voice::local::service::policy(path, &model.voice.settings);
                                })
                                .map_or_else(
                                    |e| format!("Unable to save voice settings · {e}"),
                                    |()| "Saved voice settings globally".to_owned(),
                                )
                            }
                            None => "Voice settings last for this run on remote connections".into(),
                        };
                        msgs.push(Message::SystemNotice(notice));
                    }
                    Command::Record => audio.start(
                        kernel.clone(),
                        *session_id,
                        model.voice.settings.clone(),
                        None,
                    ),
                    Command::Speak(text) => audio.start(
                        kernel.clone(),
                        *session_id,
                        model.voice.settings.clone(),
                        Some(voice::Speech::Summary(text)),
                    ),
                    Command::SpeakProgress(text) => audio.start(
                        kernel.clone(),
                        *session_id,
                        model.voice.settings.clone(),
                        Some(voice::Speech::Progress(text)),
                    ),
                    Command::FinishRecording => audio.finish(),
                    Command::CancelVoice => audio.cancel(),
                    Command::OpenSource(record) => {
                        model.source_opened(kernel.open_source(&record).map_err(|e| e.to_string()));
                    }
                    Command::SaveSource(ref edit) => model.source_result(
                        kernel
                            .save_source(edit)
                            .map(|()| (kernel.context_bundle(), kernel.harness_tree()))
                            .map_err(|e| e.to_string()),
                    ),
                    Command::ReloadSources => model.source_result(
                        kernel
                            .refresh_harness()
                            .map(|()| (kernel.context_bundle(), kernel.harness_tree()))
                            .map_err(|e| e.to_string()),
                    ),
                    Command::CopyText(text) => {
                        let notice = match terminal.copy_text(&text) {
                            Ok(status) => status.into(),
                            Err(err) => format!("Clipboard error · {err}"),
                        };
                        model.clipboard_status(notice);
                    }
                    Command::ModelSetting(key, value) => {
                        let notice = if key.is_empty() {
                            format!(
                                "Model settings: {}.\nChange one with /effort LEVEL (none, minimal, low, medium, high, xhigh, max) or /set KEY VALUE. KEY is one of {}. Use `default` as the value to go back to the default.",
                                kernel.session_model_settings(*session_id).summary(),
                                epicradle_types::ModelSettings::KEYS.join(", ")
                            )
                        } else {
                            match kernel.set_session_model_setting(*session_id, &key, &value) {
                                Ok(now) => {
                                    model.effort = now.effort;
                                    format!("Model settings: {}.", now.summary())
                                }
                                Err(err) => err.to_string(),
                            }
                        };
                        msgs.push(Message::SystemNotice(notice));
                    }
                    Command::Studio(args) => {
                        let notice = studio_command(kernel.as_ref(), config_path.as_deref(), &args)
                            .unwrap_or_else(|err| err);
                        msgs.push(Message::SystemNotice(notice));
                    }
                    Command::DiscoverModels(providers) => {
                        if let Some(previous) = discovery_task.take() {
                            previous.abort();
                        }
                        let active =
                            model
                                .model_name
                                .split_once('/')
                                .map_or_else(String::new, |(id, _)| {
                                    epicradle_runtime::connectllm_provider::canonical_provider(id)
                                        .to_owned()
                                });
                        let k = kernel.clone();
                        let tx = async_msg_tx.clone();
                        discovery_task = Some(tokio::spawn(async move {
                            let (mut models, error) = if providers.is_empty() {
                                (k.discover_models().await, None)
                            } else {
                                epicradle_runtime::provider::discover_selected(&providers, |id| {
                                    k.discover_models_for_provider(id.to_owned())
                                })
                                .await
                            };
                            models.sort_by_key(|m| (m.provider != active, !(m.local && m.loaded)));
                            let mut seen = std::collections::HashSet::new();
                            let specs = models
                                .into_iter()
                                .map(|m| m.spec)
                                .filter(|spec| seen.insert(spec.clone()))
                                .collect();
                            let _ = tx
                                .send(AsyncMsg::Global(Message::ModelsLoaded(specs)))
                                .await;
                            if let Some(error) = error {
                                let _ = tx
                                    .send(AsyncMsg::Global(Message::SystemNotice(error)))
                                    .await;
                            }
                        }));
                    }
                    Command::SetRoleModel(role, spec) => {
                        match kernel.set_session_role_model(*session_id, role, spec.clone()) {
                            Ok(()) => {
                                probe = configure(&mut model, *session_id);
                                let label = match role {
                                    epicradle_types::AgentClass::Coder => "Coder",
                                    epicradle_types::AgentClass::Lite => "Lite",
                                    epicradle_types::AgentClass::Reviewer => "Reviewer",
                                    epicradle_types::AgentClass::Orchestrator => "Orchestrator",
                                };
                                model.status_line = format!("{label} model set to {spec}");
                                if role == epicradle_types::AgentClass::Orchestrator
                                    && (spec.starts_with("openai/")
                                        || spec.starts_with("openai-chat/"))
                                {
                                    model.open_effort();
                                }
                            }
                            Err(err) => msgs.push(Message::SystemNotice(err.to_string())),
                        }
                    }
                    Command::SwitchMode(mode) => {
                        terminal.set_mode(mode)?;
                    }
                    Command::ResizeTerminal => {
                        let _ = terminal.autoresize();
                    }
                    Command::SubmitPrompt(prompt) => {
                        let cancel = CancellationToken::new();
                        active_cancel = Some(cancel.clone());
                        let k = kernel.clone();
                        let app_tx = approval_tx.clone();
                        let tx = async_msg_tx.clone();
                        let sid = *session_id;
                        active_turn = Some(tokio::spawn(async move {
                            match k.submit_turn(sid, prompt, cancel, Some(app_tx)).await {
                                Ok(fr) => {
                                    let _ = tx
                                        .send(AsyncMsg::Session(sid, Message::TurnFinished(fr)))
                                        .await;
                                }
                                Err(err) => {
                                    let _ = tx
                                        .send(AsyncMsg::Session(
                                            sid,
                                            Message::TurnFailed(err.to_string()),
                                        ))
                                        .await;
                                }
                            }
                        }));
                    }
                    Command::SendApproval(decision) => {
                        if let Some(PromptReply::Approval(tx)) = pending_reply.take() {
                            let _ = tx.send(decision);
                        }
                        if let Some(next) = queued_approvals.pop_front() {
                            let (message, reply) = next.into_message();
                            pending_reply = Some(reply);
                            msgs.push(message);
                        }
                    }
                    Command::SendDenial(reason) => {
                        if let Some(PromptReply::Approval(tx)) = pending_reply.take() {
                            let _ = tx.deny_because(reason);
                        }
                        if let Some(next) = queued_approvals.pop_front() {
                            let (message, reply) = next.into_message();
                            pending_reply = Some(reply);
                            msgs.push(message);
                        }
                    }
                    Command::SendAnswer(answer) => {
                        if let Some(PromptReply::Question(tx)) = pending_reply.take() {
                            let _ = tx.send(answer);
                        }
                        if let Some(next) = queued_approvals.pop_front() {
                            let (message, reply) = next.into_message();
                            pending_reply = Some(reply);
                            msgs.push(message);
                        }
                    }
                    Command::QueueMessage { local, text } => {
                        // The kernel hands it to the running turn between tool calls. When it
                        // cannot (the turn just ended, or this kernel cannot queue), the message
                        // stays here and is sent as the next prompt.
                        if let Ok(id) = kernel.queue_user_message(*session_id, text).await {
                            msgs.push(Message::QueueAck { local, id });
                        }
                    }
                    Command::UnqueueMessage(id) => {
                        if let Ok(false) = kernel.unqueue_user_message(*session_id, id).await {
                            msgs.push(Message::SystemNotice(
                                "That message was already read by the model, so it cannot be taken back."
                                    .into(),
                            ));
                        }
                    }
                    Command::SetApprovalMode(mode) => {
                        kernel.set_approval_mode(mode);
                    }
                    Command::SetWorkspaceTrusted(trusted) => {
                        let notice = match kernel.update_workspace_trust(trusted).await {
                            Ok(()) if trusted => "Workspace trusted.".to_owned(),
                            Ok(()) => "Workspace trust revoked.".to_owned(),
                            Err(err) => format!("Trust update failed: {err}"),
                        };
                        msgs.push(Message::SystemNotice(notice));
                    }
                    Command::RewindPrompt(seq, prompt) => {
                        match kernel.rewind_prompt(*session_id, seq).await {
                            Ok(fork) => {
                                let history = kernel.load_events(fork.id).await;
                                let (switch_to, out) = rewound_messages(fork.id, prompt, history);
                                if let Some(id) = switch_to {
                                    *session_id = id;
                                }
                                msgs.extend(out);
                            }
                            Err(err) => {
                                msgs.push(Message::SystemNotice(format!("Rewind failed: {err}")));
                            }
                        }
                    }
                    Command::RewindFile(path) => {
                        match kernel.rewind_file(*session_id, path.clone()).await {
                            Ok(Some(done)) => {
                                msgs.push(Message::SystemNotice(format!(
                                    "Undid the latest edit to `{done}`."
                                )));
                            }
                            Ok(None) => {
                                msgs.push(Message::SystemNotice(format!(
                                    "`{path}` has no edit left to undo."
                                )));
                            }
                            Err(err) => {
                                msgs.push(Message::SystemNotice(format!(
                                    "Could not undo the edit to `{path}`: {err}"
                                )));
                            }
                        }
                    }
                    Command::MeasureContext => {
                        let k = kernel.clone();
                        let tx = async_msg_tx.clone();
                        let sid = *session_id;
                        tokio::spawn(async move {
                            if let Ok(m) = k.session_meter(sid).await {
                                let _ = tx
                                    .send(AsyncMsg::Session(
                                        sid,
                                        Message::ContextMeasured {
                                            tokens: m.est_context_tokens,
                                            window: m.context_window,
                                        },
                                    ))
                                    .await;
                            }
                        });
                    }
                    Command::SessionMeter
                    | Command::CaptureCheckpoint(_)
                    | Command::PreviewRewind(_)
                    | Command::ListCheckpoints => {
                        let k = kernel.clone();
                        let tx = async_msg_tx.clone();
                        let sid = *session_id;
                        let long = !matches!(cmd, Command::SessionMeter);
                        tokio::spawn(async move {
                            let notice = match cmd {
                                Command::SessionMeter => match k.session_meter(sid).await {
                                    Ok(m) => {
                                        let budget = m.max_budget_usd.map_or_else(
                                            || "uncapped".into(),
                                            |limit| format!("${limit:.4}"),
                                        );
                                        let turns = m.max_turns.map_or_else(
                                            || "uncapped".into(),
                                            |limit| limit.to_string(),
                                        );
                                        format!(
                                            "Session usage\nEstimated context  {} / {} tokens ({:.1}% of nominal window)\nSpend    ${:.4} / {budget}\nTurns    {} / {turns}\nLatest checkpoint  {}",
                                            m.est_context_tokens,
                                            m.context_window,
                                            m.context_pct,
                                            m.spent_usd,
                                            m.turns,
                                            if m.latest_checkpoint_id.is_some() {
                                                "saved · /checkpoints"
                                            } else {
                                                "none"
                                            }
                                        )
                                    }
                                    Err(err) => format!("Session usage unavailable · {err}"),
                                },
                                Command::CaptureCheckpoint(label) => {
                                    match k.capture_session_checkpoint(sid, label).await {
                                        Ok(cp) => format!(
                                            "Saved checkpoint \"{}\" at event #{}.\nSee what restoring it would change with /preview {}. Restore it with /rewind {}.",
                                            cp.label, cp.seq, cp.seq, cp.seq
                                        ),
                                        Err(err) => format!("Checkpoint failed · {err}"),
                                    }
                                }
                                Command::PreviewRewind(seq) => {
                                    match k.preview_rewind_to_seq(sid, seq).await {
                                        Ok(preview) => format!(
                                            "Rewind preview #{seq} · {}\n{}\n{}",
                                            preview.summary,
                                            preview.changed_files.join("\n"),
                                            preview.diff_preview
                                        ),
                                        Err(err) => format!("Preview failed · {err}"),
                                    }
                                }
                                Command::ListCheckpoints => match k.list_checkpoints(sid).await {
                                    Ok(cps) if cps.is_empty() => {
                                        "No checkpoints yet. Save one with /checkpoint <name>. Checkpoints are also saved automatically before each prompt and before each rewind.".to_owned()
                                    }
                                    Ok(cps) => {
                                        let prompts: std::collections::HashMap<_, _> = k
                                            .load_events(sid)
                                            .await
                                            .unwrap_or_default()
                                            .into_iter()
                                            .filter_map(|ev| match ev.kind {
                                                epicradle_types::EventKind::TurnStarted {
                                                    turn_id,
                                                    user_prompt,
                                                    ..
                                                } => Some((
                                                    turn_id,
                                                    user_prompt
                                                        .split_whitespace()
                                                        .collect::<Vec<_>>()
                                                        .join(" ")
                                                        .chars()
                                                        .take(72)
                                                        .collect::<String>(),
                                                )),
                                                _ => None,
                                            })
                                            .collect();
                                        let lines: Vec<String> = cps
                                            .iter()
                                            .map(|cp| {
                                                let label = match cp.label.as_str() {
                                                    "pre-turn" => prompts
                                                        .get(&cp.turn_id)
                                                        .map_or("Before prompt", String::as_str),
                                                    "pre-rewind-safety" => "Before rewind",
                                                    name => name,
                                                };
                                                format!(
                                                    "- {label} (event #{})\n    restore: /rewind {}",
                                                    cp.seq, cp.checkpoint_id
                                                )
                                            })
                                            .collect();
                                        format!(
                                            "Workspace checkpoints. Preview one with /preview <event number>.\n{}",
                                            lines.join("\n")
                                        )
                                    }
                                    Err(err) => format!("Failed to list checkpoints: {err}"),
                                },
                                _ => unreachable!(),
                            };
                            let finished = if long {
                                Message::TaskFinished(notice)
                            } else {
                                Message::SystemNotice(notice)
                            };
                            let _ = tx.send(AsyncMsg::Session(sid, finished)).await;
                        });
                    }
                    Command::RewindToSeq(seq) => {
                        let k = kernel.clone();
                        let tx = async_msg_tx.clone();
                        let sid = *session_id;
                        tokio::spawn(async move {
                            let msg = match k.rewind_to_seq(sid, seq, true).await {
                                Ok(rep) => Message::Restored {
                                    notice: restored_notice(
                                        &format!("to how they were at event #{}", rep.target_seq),
                                        rep.restored_files.len(),
                                        rep.safety_checkpoint_id.is_some(),
                                    ),
                                    undo: rep.safety_checkpoint_id,
                                },
                                Err(err) => Message::TaskFinished(format!(
                                    "Rewind to event #{seq} failed: {err}"
                                )),
                            };
                            let _ = tx.send(AsyncMsg::Session(sid, msg)).await;
                        });
                    }
                    Command::RestoreCheckpoint(cp_id) => {
                        let k = kernel.clone();
                        let tx = async_msg_tx.clone();
                        let sid = *session_id;
                        tokio::spawn(async move {
                            let msg = match k.restore_checkpoint(sid, cp_id.clone()).await {
                                Ok(rep) => Message::Restored {
                                    notice: restored_notice(
                                        "from the checkpoint",
                                        rep.restored_files.len(),
                                        rep.safety_checkpoint_id.is_some(),
                                    ),
                                    undo: rep.safety_checkpoint_id,
                                },
                                Err(err) => Message::TaskFinished(format!(
                                    "Restoring the checkpoint failed: {err}"
                                )),
                            };
                            let _ = tx.send(AsyncMsg::Session(sid, msg)).await;
                        });
                    }
                    Command::ForkSessionAt(seq) => {
                        match kernel.fork_session(*session_id, seq).await {
                            Ok(forked) => {
                                if let Some(cancel) = active_cancel.take() {
                                    cancel.cancel();
                                }
                                drain_pending_approvals(&mut pending_reply, &mut queued_approvals);
                                let history = match kernel.load_events(forked.id).await {
                                    Ok(history) => history,
                                    Err(err) => {
                                        msgs.push(Message::SystemNotice(format!(
                                            "Could not load fork {}: {err}",
                                            forked.id
                                        )));
                                        continue;
                                    }
                                };
                                *session_id = forked.id;
                                msgs.push(Message::SessionSwitched {
                                    session_id: forked.id,
                                    history,
                                });
                                msgs.push(Message::SystemNotice(format!(
                                    "Branched chat at #{seq} · {}",
                                    forked.title
                                )));
                            }
                            Err(err) => {
                                msgs.push(Message::SystemNotice(format!("Fork failed: {err}")));
                            }
                        }
                    }
                    Command::RefreshPolicySnapshot => {
                        msgs.push(Message::PolicySnapshotUpdated(kernel.policy_snapshot()));
                    }
                    Command::RefreshGrants => {
                        let k = kernel.clone();
                        let tx = async_msg_tx.clone();
                        let sid = *session_id;
                        tokio::spawn(async move {
                            if let Ok(grants) = k.approval_grants(sid).await {
                                let _ = tx
                                    .send(AsyncMsg::Session(sid, Message::GrantsUpdated(grants)))
                                    .await;
                            }
                        });
                    }
                    Command::RevokeGrant(grant) => {
                        let k = kernel.clone();
                        let tx = async_msg_tx.clone();
                        let sid = *session_id;
                        tokio::spawn(async move {
                            let notice = match k.revoke_approval_grant(sid, grant).await {
                                Ok(true) => {
                                    "Removed that standing approval. The agent will ask again."
                                        .to_owned()
                                }
                                Ok(false) => "That approval was already gone.".to_owned(),
                                Err(err) => format!("Could not remove the approval: {err}"),
                            };
                            let _ = tx
                                .send(AsyncMsg::Session(sid, Message::SystemNotice(notice)))
                                .await;
                            if let Ok(grants) = k.approval_grants(sid).await {
                                let _ = tx
                                    .send(AsyncMsg::Session(sid, Message::GrantsUpdated(grants)))
                                    .await;
                            }
                        });
                    }
                    Command::GrantApproval(grant) => {
                        let k = kernel.clone();
                        let tx = async_msg_tx.clone();
                        let sid = *session_id;
                        tokio::spawn(async move {
                            let answer = k.grant_approval(sid, grant).await.map_err(|err| {
                                let text = err.to_string();
                                // The reason is a sentence for the person; drop the error label.
                                text.strip_prefix("invalid input: ")
                                    .map_or_else(|| text.clone(), ToOwned::to_owned)
                            });
                            let _ = tx
                                .send(AsyncMsg::Session(sid, Message::GrantGiven(answer)))
                                .await;
                        });
                    }
                    Command::RefreshRepoMap => {
                        let k = kernel.clone();
                        let tx = async_msg_tx.clone();
                        tokio::spawn(async move {
                            let map = tokio::task::spawn_blocking(move || k.refresh_repo_map())
                                .await
                                .unwrap_or_default();
                            let _ = tx
                                .send(AsyncMsg::Global(Message::RepoMapUpdated(map)))
                                .await;
                        });
                    }
                    Command::RunDiagnostics => {
                        let k = kernel.clone();
                        let tx = async_msg_tx.clone();
                        tokio::spawn(async move {
                            let diags = k.run_diagnostics().await;
                            let _ = tx
                                .send(AsyncMsg::Global(Message::DiagnosticsUpdated(diags)))
                                .await;
                        });
                    }
                    Command::RefreshMcpSnapshot => {
                        msgs.push(Message::McpSnapshotUpdated(kernel.mcp_snapshot()));
                    }
                    Command::PlanSwarm(goal) => {
                        let k = kernel.clone();
                        let tx = async_msg_tx.clone();
                        let sid = *session_id;
                        tokio::spawn(async move {
                            let msg = match k.plan_swarm(sid, goal).await {
                                Ok(dag) => Message::SwarmPlanned(dag),
                                Err(err) => Message::SystemNotice(match err {
                                    epicradle_runtime::RuntimeError::Planning(why) => why,
                                    other => format!("Planning failed: {other}"),
                                }),
                            };
                            let _ = tx.send(AsyncMsg::Session(sid, msg)).await;
                        });
                    }
                    Command::RunSwarm(dag) => {
                        let k = kernel.clone();
                        let tx = async_msg_tx.clone();
                        let sid = *session_id;
                        let cancel = CancellationToken::new();
                        tokio::spawn(async move {
                            match k
                                .run_swarm_dag(
                                    sid,
                                    dag,
                                    epicradle_runtime::kernel::worker_limit(),
                                    cancel,
                                )
                                .await
                            {
                                Ok(done) => {
                                    let _ = tx
                                        .send(AsyncMsg::Session(sid, Message::SwarmUpdated(done)))
                                        .await;
                                }
                                Err(err) => {
                                    let _ = tx
                                        .send(AsyncMsg::Session(
                                            sid,
                                            Message::SystemNotice(format!("Swarm failed: {err}")),
                                        ))
                                        .await;
                                }
                            }
                        });
                    }
                    Command::RunConsoleShell(cmd) => {
                        let k = kernel.clone();
                        let tx = async_msg_tx.clone();
                        tokio::spawn(async move {
                            let out = match k.run_console_shell(cmd).await {
                                Ok(text) => text,
                                Err(err) => format!("Shell error: {err}"),
                            };
                            let _ = tx
                                .send(AsyncMsg::Global(Message::ShellCommandCompleted(out)))
                                .await;
                        });
                    }
                    Command::ReflectSession => {
                        let k = kernel.clone();
                        let tx = async_msg_tx.clone();
                        let sid = *session_id;
                        tokio::spawn(async move {
                            let notice = match k.reflect_session(sid).await {
                                Ok(lessons) if lessons.is_empty() => {
                                    "Reflection finished. Nothing in this chat was worth keeping yet.".into()
                                }
                                Ok(lessons) => format!(
                                    "Reflection finished. Kept {} lesson{} from this chat for future chats.",
                                    lessons.len(),
                                    if lessons.len() == 1 { "" } else { "s" }
                                ),
                                Err(err) => format!("Reflection failed: {err}"),
                            };
                            let _ = tx
                                .send(AsyncMsg::Session(sid, Message::TaskFinished(notice)))
                                .await;
                        });
                    }
                    Command::EvolveHarness => {
                        let k = kernel.clone();
                        let tx = async_msg_tx.clone();
                        tokio::spawn(async move {
                            let baseline = k.harness_tree();
                            match k.evolve_harness(None, false).await {
                                Ok(rep) => {
                                    let diff = render_evolution_diff(&baseline, &rep);
                                    let summary = if rep.composed_paths.is_empty() {
                                        rep.summary.clone()
                                    } else {
                                        format!("{} The draft is in the Diffs tab.", rep.summary)
                                    };
                                    let diff_label = Some("proposed instructions".to_owned());
                                    let _ = tx
                                        .send(AsyncMsg::Global(Message::EvolutionCompleted {
                                            summary,
                                            diff_label,
                                            unified_diff: (!rep.composed_paths.is_empty())
                                                .then_some(diff),
                                        }))
                                        .await;
                                }
                                Err(err) => {
                                    let _ = tx
                                        .send(AsyncMsg::Global(Message::TaskFinished(format!(
                                            "Harness improvement failed: {err}"
                                        ))))
                                        .await;
                                }
                            }
                        });
                    }
                    Command::CompactSession => {
                        let k = kernel.clone();
                        let tx = async_msg_tx.clone();
                        let sid = *session_id;
                        tokio::spawn(async move {
                            let notice = match k.compact_session(sid).await {
                                Ok(rep) => rep.describe(),
                                Err(err) => format!("Compacting failed: {err}"),
                            };
                            let _ = tx
                                .send(AsyncMsg::Session(sid, Message::TaskFinished(notice)))
                                .await;
                        });
                    }
                    Command::WriteHandoff => {
                        let k = kernel.clone();
                        let tx = async_msg_tx.clone();
                        let sid = *session_id;
                        tokio::spawn(async move {
                            let notice = match k.write_handoff(sid).await {
                                Ok(path) => format!(
                                    "Handoff written to {path}. A new chat can carry on from it with /handoff pull, or `epicradle --handoff`."
                                ),
                                Err(err) => {
                                    format!(
                                        "Could not write the handoff: {}",
                                        plain_error(&err.to_string())
                                    )
                                }
                            };
                            let _ = tx
                                .send(AsyncMsg::Session(sid, Message::TaskFinished(notice)))
                                .await;
                        });
                    }
                    Command::PullHandoff(pick) => {
                        spawn_pull_handoff(kernel.clone(), async_msg_tx.clone(), *session_id, pick);
                    }
                    Command::ListHandoffs => {
                        let k = kernel.clone();
                        let tx = async_msg_tx.clone();
                        let sid = *session_id;
                        tokio::spawn(async move {
                            let notice = match k.list_handoffs(sid).await {
                                Ok(text) => text,
                                Err(err) => format!(
                                    "Could not list the handoffs: {}",
                                    plain_error(&err.to_string())
                                ),
                            };
                            let _ = tx
                                .send(AsyncMsg::Session(sid, Message::TaskFinished(notice)))
                                .await;
                        });
                    }
                    Command::Untaint => {
                        let k = kernel.clone();
                        let tx = async_msg_tx.clone();
                        let sid = *session_id;
                        tokio::spawn(async move {
                            let notice = match k
                                .grant_declassification(
                                    sid,
                                    epicradle_runtime::UNTRUSTED_CONTEXT_SCOPE.to_owned(),
                                    "The operator reviewed the untrusted content this chat read."
                                        .to_owned(),
                                    "operator".to_owned(),
                                )
                                .await
                            {
                                Ok(()) => "This chat is treated as clean from here, and so are workers that only inherited the flag. Approvals you give are remembered again, and content read later taints again. A worker that read untrusted content itself stays flagged.".to_owned(),
                                Err(err) => format!("Could not mark the chat as clean: {err}"),
                            };
                            let _ = tx
                                .send(AsyncMsg::Session(sid, Message::TaskFinished(notice)))
                                .await;
                        });
                    }
                    Command::RunEval => {
                        let k = kernel.clone();
                        let tx = async_msg_tx.clone();
                        tokio::spawn(async move {
                            let rep = tokio::task::spawn_blocking(move || k.run_eval()).await.ok();
                            let notice = match rep {
                                Some(r) if r.all_passed => {
                                    format!("Self-check passed: all {} checks are green.", r.total)
                                }
                                Some(r) => format!(
                                    "Self-check found problems: {} of {} checks passed. Run `epicradle eval` in a terminal for details.",
                                    r.passed, r.total
                                ),
                                None => "The self-check could not run.".into(),
                            };
                            let _ = tx
                                .send(AsyncMsg::Global(Message::TaskFinished(notice)))
                                .await;
                        });
                    }
                    cmd @ (Command::ExportSessionMarkdown
                    | Command::ExportSessionMarkdownOverwrite) => {
                        let overwrite = matches!(cmd, Command::ExportSessionMarkdownOverwrite);
                        let k = kernel.clone();
                        let tx = async_msg_tx.clone();
                        let sid = *session_id;
                        tokio::spawn(async move {
                            let notice = match (
                                k.list_sessions(1000).await,
                                k.load_events(sid).await,
                            ) {
                                (Ok(sessions), Ok(events)) => {
                                    if let Some(summary) =
                                        sessions.into_iter().find(|s| s.id == sid)
                                    {
                                        let md = export_session_markdown(&summary, &events);
                                        let short_id: String =
                                            sid.to_string().chars().take(8).collect();
                                        let filename = format!("epicradle-session-{short_id}.md");
                                        let dest = if summary.workspace.is_dir() {
                                            summary.workspace.join(&filename)
                                        } else {
                                            std::path::PathBuf::from(&filename)
                                        };
                                        match write_export(&dest, md.as_bytes(), overwrite) {
                                            Ok(()) => {
                                                format!("Exported this chat to {}", dest.display())
                                            }
                                            Err(err)
                                                if err.kind()
                                                    == std::io::ErrorKind::AlreadyExists =>
                                            {
                                                format!(
                                                    "{} already exists. Run /export --force to replace it.",
                                                    dest.display()
                                                )
                                            }
                                            Err(err) => format!("Export write failed: {err}"),
                                        }
                                    } else {
                                        "Export failed: this chat is not saved yet.".to_owned()
                                    }
                                }
                                (Err(err), _) | (_, Err(err)) => {
                                    format!("Export failed: {err}")
                                }
                            };
                            let _ = tx
                                .send(AsyncMsg::Session(sid, Message::TaskFinished(notice)))
                                .await;
                        });
                    }
                    Command::FlushRawScrollback => {
                        let lines = model.take_pending_scrollback_lines(terminal.width());
                        if !lines.is_empty() {
                            let height = lines.len().min(u16::MAX as usize) as u16;
                            terminal.insert_before(height, |buf| {
                                Model::render_scrollback_buffer(&lines, buf);
                            })?;
                        }
                    }
                    Command::CancelTurn => {
                        if let Some(cancel) = active_cancel.take() {
                            cancel.cancel();
                        }
                        drain_pending_approvals(&mut pending_reply, &mut queued_approvals);
                    }
                    Command::StopWorker(worker) => {
                        let k = kernel.clone();
                        let parent = *session_id;
                        let tx = async_msg_tx.clone();
                        tokio::spawn(async move {
                            let text = match k.stop_worker(parent, worker).await {
                                Ok(true) => "Worker cancellation requested".into(),
                                Ok(false) => "Worker has no active turn".into(),
                                Err(err) => format!("Stop failed · {err}"),
                            };
                            let _ = tx
                                .send(AsyncMsg::Session(parent, Message::SystemNotice(text)))
                                .await;
                        });
                    }
                    Command::CancelWorkers => {
                        let k = kernel.clone();
                        let tx = async_msg_tx.clone();
                        let sid = *session_id;
                        tokio::spawn(async move {
                            let notice = match k.cancel_session_workers(sid).await {
                                0 => "No worker had a turn to stop.".to_owned(),
                                1 => "Stopped 1 worker.".to_owned(),
                                n => format!("Stopped {n} workers."),
                            };
                            let _ = tx
                                .send(AsyncMsg::Global(Message::SystemNotice(notice)))
                                .await;
                        });
                    }
                    Command::SetTerminalProgress(state, pct) => {
                        let _ = terminal.set_progress(state, pct);
                    }
                    Command::DesktopNotify(msg) => {
                        let _ = terminal.notify(&msg);
                    }
                    Command::LoadSessionsList => {
                        let k = kernel.clone();
                        let tx = async_msg_tx.clone();
                        tokio::spawn(async move {
                            match k.chat_history().await {
                                Ok(list) => {
                                    let _ = tx
                                        .send(AsyncMsg::Global(Message::SessionsLoaded(list.chats)))
                                        .await;
                                }
                                Err(err) => {
                                    let _ = tx
                                        .send(AsyncMsg::Global(Message::SystemNotice(format!(
                                            "Failed to list sessions: {err}"
                                        ))))
                                        .await;
                                }
                            }
                        });
                    }
                    Command::SearchSessions(query) => {
                        let k = kernel.clone();
                        let tx = async_msg_tx.clone();
                        if let Some(previous) = search_task.take() {
                            previous.abort();
                        }
                        model.sessions_hits.clear();
                        search_task = Some(tokio::spawn(async move {
                            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                            if let Ok(hits) = k.search_sessions(query.clone(), 100).await {
                                let _ = tx.send(AsyncMsg::Search(query, hits)).await;
                            }
                        }));
                    }
                    Command::SwitchSession(target_sid) => {
                        if target_sid == *session_id {
                            continue;
                        }
                        match kernel.load_events(target_sid).await {
                            Ok(history) => {
                                if model
                                    .sessions_list
                                    .iter()
                                    .any(|s| s.id == target_sid && s.archived_at.is_some())
                                    && let Err(err) =
                                        kernel.set_session_archived(target_sid, false).await
                                {
                                    msgs.push(Message::SystemNotice(format!(
                                        "Unable to resume chat: {err}"
                                    )));
                                    continue;
                                }
                                if let Some(cancel) = active_cancel.take() {
                                    cancel.cancel();
                                }
                                drain_pending_approvals(&mut pending_reply, &mut queued_approvals);
                                *session_id = target_sid;
                                msgs.push(Message::SessionSwitched {
                                    session_id: target_sid,
                                    history,
                                });
                            }
                            Err(err) => {
                                msgs.push(Message::SystemNotice(format!(
                                    "Failed to switch session {target_sid}: {err}"
                                )));
                            }
                        }
                    }
                    Command::CreateNewSession => {
                        match kernel.create_session("Interactive Session".into()).await {
                            Ok(created) => {
                                if let Some(cancel) = active_cancel.take() {
                                    cancel.cancel();
                                }
                                drain_pending_approvals(&mut pending_reply, &mut queued_approvals);
                                *session_id = created.id;
                                msgs.push(Message::SessionSwitched {
                                    session_id: created.id,
                                    history: Vec::new(),
                                });
                            }
                            Err(err) => {
                                msgs.push(Message::SystemNotice(format!(
                                    "Failed to create session: {err}"
                                )));
                            }
                        }
                    }
                    Command::RefreshControlPlane => {
                        let k = Arc::clone(&kernel);
                        let tx = async_msg_tx.clone();
                        tokio::spawn(async move {
                            let snap = fetch_control_plane_snapshot(&k).await;
                            let _ = tx
                                .send(AsyncMsg::Global(Message::ControlPlaneUpdated(Box::new(
                                    snap,
                                ))))
                                .await;
                        });
                    }
                    Command::ResolveActionCard {
                        card_id,
                        choice,
                        resolved_by,
                    } => {
                        let k = Arc::clone(&kernel);
                        let tx = async_msg_tx.clone();
                        tokio::spawn(async move {
                            match k
                                .resolve_action_card(card_id, choice.clone(), resolved_by, None)
                                .await
                            {
                                Ok(card) => {
                                    let _ = tx
                                        .send(AsyncMsg::Global(Message::SystemNotice(format!(
                                            "Request \"{}\" answered: {choice}",
                                            card.title
                                        ))))
                                        .await;
                                }
                                Err(err) => {
                                    let _ = tx
                                        .send(AsyncMsg::Global(Message::SystemNotice(format!(
                                            "Could not answer the request: {err}"
                                        ))))
                                        .await;
                                }
                            }
                            let snap = fetch_control_plane_snapshot(&k).await;
                            let _ = tx
                                .send(AsyncMsg::Global(Message::ControlPlaneUpdated(Box::new(
                                    snap,
                                ))))
                                .await;
                        });
                    }
                    Command::PromoteMemoryFact {
                        fact_id,
                        target_tier,
                    } => {
                        let k = Arc::clone(&kernel);
                        let tx = async_msg_tx.clone();
                        tokio::spawn(async move {
                            match k
                                .promote_memory_fact(fact_id, target_tier, "tui-operator".into())
                                .await
                            {
                                Ok(fact) => {
                                    let _ = tx
                                        .send(AsyncMsg::Global(Message::SystemNotice(format!(
                                            "Promoted memory `{}` -> {}",
                                            fact.key,
                                            fact.tier.as_cedar_str()
                                        ))))
                                        .await;
                                }
                                Err(err) => {
                                    let _ = tx
                                        .send(AsyncMsg::Global(Message::SystemNotice(format!(
                                            "Memory promotion failed: {err}"
                                        ))))
                                        .await;
                                }
                            }
                            let snap = fetch_control_plane_snapshot(&k).await;
                            let _ = tx
                                .send(AsyncMsg::Global(Message::ControlPlaneUpdated(Box::new(
                                    snap,
                                ))))
                                .await;
                        });
                    }
                    Command::CrewStatus(id, status) => {
                        let k = kernel.clone();
                        let tx = async_msg_tx.clone();
                        tokio::spawn(async move {
                            let text = match k.set_crewmate_status(id, status).await {
                                Ok(c) => format!("Crew · {} · {:?}", c.slug, c.status),
                                Err(err) => format!("Crew update failed · {err}"),
                            };
                            let _ = tx.send(AsyncMsg::Global(Message::SystemNotice(text))).await;
                            let snap = fetch_control_plane_snapshot(&k).await;
                            let _ = tx
                                .send(AsyncMsg::Global(Message::ControlPlaneUpdated(Box::new(
                                    snap,
                                ))))
                                .await;
                        });
                    }
                    Command::EditMission(id, at, change) => {
                        let k = kernel.clone();
                        let tx = async_msg_tx.clone();
                        tokio::spawn(async move {
                            let result = k
                                .edit_mission(id, at, change.clone())
                                .await
                                .map_err(|e| e.to_string());
                            let _ = tx
                                .send(AsyncMsg::Global(Message::MissionEdited(
                                    id, at, change, result,
                                )))
                                .await;
                            let snap = fetch_control_plane_snapshot(&k).await;
                            let _ = tx
                                .send(AsyncMsg::Global(Message::ControlPlaneUpdated(Box::new(
                                    snap,
                                ))))
                                .await;
                        });
                    }
                    Command::RunMission(slug_or_id) => {
                        let k = Arc::clone(&kernel);
                        let tx = async_msg_tx.clone();
                        tokio::spawn(async move {
                            match k.run_mission(slug_or_id, CancellationToken::new()).await {
                                Ok(mission) => {
                                    let _ = tx
                                        .send(AsyncMsg::Global(Message::SystemNotice(format!(
                                            "Mission `{}`: {}",
                                            mission.slug,
                                            crate::words::words(&mission.status)
                                        ))))
                                        .await;
                                }
                                Err(err) => {
                                    let _ = tx
                                        .send(AsyncMsg::Global(Message::SystemNotice(format!(
                                            "Mission run failed: {err}"
                                        ))))
                                        .await;
                                }
                            }
                            let snap = fetch_control_plane_snapshot(&k).await;
                            let _ = tx
                                .send(AsyncMsg::Global(Message::ControlPlaneUpdated(Box::new(
                                    snap,
                                ))))
                                .await;
                        });
                    }
                    Command::TickSchedule(slug_or_id) => {
                        let k = Arc::clone(&kernel);
                        let tx = async_msg_tx.clone();
                        tokio::spawn(async move {
                            match k
                                .evaluate_schedule_tick(slug_or_id, true, CancellationToken::new())
                                .await
                            {
                                Ok(run) => {
                                    let _ = tx
                                        .send(AsyncMsg::Global(Message::SystemNotice(format!(
                                            "Schedule check · {}: {}",
                                            crate::words::words(&run.outcome),
                                            run.summary
                                        ))))
                                        .await;
                                }
                                Err(err) => {
                                    let _ = tx
                                        .send(AsyncMsg::Global(Message::SystemNotice(format!(
                                            "Schedule tick failed: {err}"
                                        ))))
                                        .await;
                                }
                            }
                            let snap = fetch_control_plane_snapshot(&k).await;
                            let _ = tx
                                .send(AsyncMsg::Global(Message::ControlPlaneUpdated(Box::new(
                                    snap,
                                ))))
                                .await;
                        });
                    }
                    Command::ProposeDeploy {
                        artifact_id,
                        target,
                    } => {
                        let k = Arc::clone(&kernel);
                        let tx = async_msg_tx.clone();
                        tokio::spawn(async move {
                            match k
                                .propose_deployment(artifact_id, target, 3600, Some(0), 2000)
                                .await
                            {
                                Ok((dep, card)) => {
                                    let _ = tx
                                        .send(AsyncMsg::Global(Message::SystemNotice(format!(
                                            "Proposed deploy of `{}`. Approve it from the inbox (Ctrl+B) to start it.{}",
                                            dep.artifact_slug,
                                            if card.title.is_empty() { String::new() } else { format!(" Request: {}", card.title) }
                                        ))))
                                        .await;
                                }
                                Err(err) => {
                                    let _ = tx
                                        .send(AsyncMsg::Global(Message::SystemNotice(format!(
                                            "Deploy proposal failed: {err}"
                                        ))))
                                        .await;
                                }
                            }
                            let snap = fetch_control_plane_snapshot(&k).await;
                            let _ = tx
                                .send(AsyncMsg::Global(Message::ControlPlaneUpdated(Box::new(
                                    snap,
                                ))))
                                .await;
                        });
                    }
                    Command::ReapDeployments => {
                        let k = Arc::clone(&kernel);
                        let tx = async_msg_tx.clone();
                        tokio::spawn(async move {
                            match k.reap_expired_deployments().await {
                                Ok(reaped) => {
                                    let _ = tx
                                        .send(AsyncMsg::Global(Message::SystemNotice(format!(
                                            "Reaped {} expired deployments",
                                            reaped.len()
                                        ))))
                                        .await;
                                }
                                Err(err) => {
                                    let _ = tx
                                        .send(AsyncMsg::Global(Message::SystemNotice(format!(
                                            "Reap deployments failed: {err}"
                                        ))))
                                        .await;
                                }
                            }
                            let snap = fetch_control_plane_snapshot(&k).await;
                            let _ = tx
                                .send(AsyncMsg::Global(Message::ControlPlaneUpdated(Box::new(
                                    snap,
                                ))))
                                .await;
                        });
                    }
                    Command::ResizeInlineViewport(height) => {
                        let _ = terminal.set_inline_height(height);
                    }
                    Command::Quit => {
                        stop_turn(
                            &mut active_cancel,
                            &mut active_turn,
                            &mut pending_reply,
                            &mut queued_approvals,
                        )
                        .await;
                        return Ok(());
                    }
                }
            }
        }
    }

    Ok(())
}

/// Translates a [`Event`] into an Elm [`Message`] for the current [`UiMode`].
pub fn map_terminal_event(event: &Event, mode: UiMode) -> Option<Message> {
    match event {
        Event::WindowResized(_) => Some(Message::WindowResized),
        Event::FocusIn => Some(Message::FocusChanged(true)),
        Event::FocusOut => Some(Message::FocusChanged(false)),
        Event::Paste(text) => Some(Message::Paste(text.clone())),
        Event::Key(KeyEvent {
            code,
            modifiers,
            kind: KeyEventKind::Press | KeyEventKind::Repeat,
            ..
        }) => {
            // Handle modified Enter (Shift+Enter, Alt+Enter, Ctrl+Enter, Super+Enter) and LF first
            // so `CONTROL` / `ALT` branches below never mask newline insertion.
            if matches!(code, KeyCode::Enter) && !modifiers.is_empty() {
                return Some(Message::InputNewline);
            }
            if matches!(code, KeyCode::Char('\n')) {
                return Some(Message::InputNewline);
            }
            if modifiers.contains(Modifiers::CONTROL) {
                return match code {
                    KeyCode::Char('f') if mode == UiMode::Workspace => {
                        Some(Message::BrowseInspector)
                    }
                    KeyCode::Char('s') if mode == UiMode::Workspace => Some(Message::SaveSource),
                    KeyCode::Char('v')
                        if matches!(
                            event,
                            Event::Key(KeyEvent {
                                kind: KeyEventKind::Press,
                                ..
                            })
                        ) =>
                    {
                        Some(Message::Dictate)
                    }
                    KeyCode::Char('y') => Some(Message::CopyLatest),
                    KeyCode::Char('p') => Some(Message::OpenPrompts),
                    KeyCode::Char('l') => Some(Message::OpenTools),
                    KeyCode::Char('b') => Some(Message::ToggleInboxModal),
                    KeyCode::Char('c') => Some(Message::Quit),
                    KeyCode::Char('g') => Some(Message::ToggleMode),
                    KeyCode::Char('j') => Some(Message::InputNewline),
                    KeyCode::Char('k') => Some(Message::TogglePalette),
                    KeyCode::Char('o') => Some(Message::OpenSessionsModal),
                    KeyCode::Char('r') => Some(Message::RefreshControlPlane),
                    KeyCode::Char('t') => Some(Message::ToggleShellDrawer),
                    KeyCode::Char('a') => Some(Message::CursorHome),
                    KeyCode::Char('e') => Some(Message::CursorEnd),
                    KeyCode::Char('u') => Some(Message::KillLine),
                    KeyCode::Char('w') => Some(Message::DeleteWord),
                    _ => None,
                };
            }
            if modifiers.contains(Modifiers::ALT) {
                return match code {
                    KeyCode::Char('0') => Some(Message::ToggleFocus),
                    KeyCode::Left => Some(Message::ShowToolCalls(false)),
                    KeyCode::Right => Some(Message::ShowToolCalls(true)),
                    KeyCode::Up => Some(Message::CyclePrompt(false)),
                    KeyCode::Down => Some(Message::CyclePrompt(true)),
                    KeyCode::Char('1') => Some(Message::SelectInspectorTab(
                        crate::app::InspectorTab::ContextXRay,
                    )),
                    KeyCode::Char('2') => {
                        Some(Message::SelectInspectorTab(crate::app::InspectorTab::Diffs))
                    }
                    KeyCode::Char('3') => Some(Message::SelectInspectorTab(
                        crate::app::InspectorTab::Policy,
                    )),
                    KeyCode::Char('4') => Some(Message::SelectInspectorTab(
                        crate::app::InspectorTab::Events,
                    )),
                    KeyCode::Char('5') => Some(Message::SelectInspectorTab(
                        crate::app::InspectorTab::CodeIntel,
                    )),
                    KeyCode::Char('6') => {
                        Some(Message::SelectInspectorTab(crate::app::InspectorTab::Swarm))
                    }
                    KeyCode::Char('7') => {
                        Some(Message::SelectInspectorTab(crate::app::InspectorTab::Crew))
                    }
                    KeyCode::Char('8') => Some(Message::SelectInspectorTab(
                        crate::app::InspectorTab::Missions,
                    )),
                    KeyCode::Char('9') => {
                        Some(Message::SelectInspectorTab(crate::app::InspectorTab::Mesh))
                    }
                    _ => None,
                };
            }
            match code {
                KeyCode::Enter => Some(Message::Submit),
                KeyCode::Backspace => Some(Message::InputBackspace),
                KeyCode::Delete => Some(Message::InputDelete),
                KeyCode::Left => Some(Message::CursorLeft),
                KeyCode::Right => Some(Message::CursorRight),
                KeyCode::Home => Some(Message::CursorHome),
                KeyCode::Tab => Some(Message::CyclePane),
                KeyCode::Up => Some(Message::ScrollUp),
                KeyCode::Down => Some(Message::ScrollDown),
                KeyCode::PageUp => Some(Message::PageTranscript(false)),
                KeyCode::PageDown => Some(Message::PageTranscript(true)),
                KeyCode::End => Some(Message::FollowLast),
                KeyCode::Escape => Some(Message::CancelOrDismiss),
                KeyCode::Char(c) => Some(Message::InputChar(*c)),
                _ => None,
            }
        }
        Event::Mouse(MouseEvent {
            kind, column, row, ..
        }) if mode == UiMode::Workspace => match kind {
            MouseEventKind::Down(MouseButton::Left) => Some(Message::MouseClick {
                col: *column,
                row: *row,
            }),
            MouseEventKind::Drag(MouseButton::Left) => Some(Message::MouseDrag {
                col: *column,
                row: *row,
            }),
            MouseEventKind::Up(MouseButton::Left) => Some(Message::MouseUp),
            MouseEventKind::Moved => Some(Message::MouseMove {
                col: *column,
                row: *row,
            }),
            MouseEventKind::ScrollUp => Some(Message::MouseScroll {
                col: *column,
                row: *row,
                down: false,
            }),
            MouseEventKind::ScrollDown => Some(Message::MouseScroll {
                col: *column,
                row: *row,
                down: true,
            }),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_never_replaces_a_file_without_force() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("chat.md");
        write_export(&dest, b"first", false).unwrap();
        let err = write_export(&dest, b"second", false).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&dest).unwrap(), b"first");
        write_export(&dest, b"second", true).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"second");
    }

    #[test]
    fn a_rewind_whose_new_chat_fails_to_load_keeps_the_current_chat() {
        let fork = SessionId::new();
        let (switch, msgs) = rewound_messages(fork, "p".into(), Err::<Vec<_>, _>("disk error"));
        assert_eq!(switch, None);
        assert!(matches!(&msgs[..], [Message::SystemNotice(text)] if text.contains("disk error")));
        let (switch, msgs) = rewound_messages(fork, "p".into(), Ok::<_, String>(Vec::new()));
        assert_eq!(switch, Some(fork));
        assert!(matches!(msgs[0], Message::SessionSwitched { .. }));
    }
}
