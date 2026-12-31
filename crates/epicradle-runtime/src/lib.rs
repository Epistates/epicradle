//! Async agent kernel, streaming LLM providers, and workspace-rooted tools.

mod accounting;
pub mod channels;
pub mod checkpoint_store;
mod code_graph;
pub mod command_allowlist;
pub mod compaction;
pub mod connectllm_provider;
pub mod deploy;
pub mod dev_tools;
pub mod error;
pub mod eval;
pub mod folder_access;
pub mod handoff;
pub mod hooks;
#[cfg(unix)]
pub mod ipc;
pub mod kernel;
pub mod mesh;
pub mod mission;
pub mod packs;
pub mod process_manager;
pub mod provider;
pub mod sandbox_access;
pub mod scheduler;
mod tasks;
pub mod team;
pub mod telemetry;
pub mod tools;
pub mod web_tools;

pub use channels::{
    MAX_SIGNATURE_AGE_SECS, ReplayGuard, build_briefing_markdown, deliver_card_webhook,
    project_card_to_channel, should_deliver, verify_channel_signature, verify_channel_signature_at,
};
pub use connectllm_provider::{
    ConnectLlmProvider, KNOWN_PROVIDER_IDS, build_connectllm_chat_request,
    connectllm_usage_to_epicradle, parse_model_spec,
};
pub use deploy::{
    cleanup_deployment_bundle, default_estimated_monthly_cents, materialize_deployment_bundle,
};

pub use epicradle_sandbox::scrub_env;
pub use error::RuntimeError;
pub use eval::{EvalCheckResult, EvalReport, run_workspace_eval, run_workspace_eval_with_policy};
pub use hooks::{HookBus, HookDecision, HookOutcome};
#[cfg(unix)]
pub use ipc::{
    LocalRpc, RemoteKernel, TcpDaemonOptions, generate_mesh_token, handle_ipc_mux_stream,
    local_tcp_token_for, posix_shell_quote, read_tcp_token_file, run_daemon_server,
    run_stdio_daemon_server, run_tcp_daemon_server, run_tcp_daemon_server_with_options,
    ssh_remote_command, tcp_token_file, write_tcp_token_file,
};
pub use kernel::{
    ApprovalAnswer, ApprovalGrant, ApprovalMode, ApprovalReplyTx, ApprovalRequest,
    BotRuntimeContext, CompactionReport, CrossProjectCoordinator, CrossProjectSummary,
    IsolatedTurnFuture, IsolatedTurnOutcome, KernelConfig, KernelService, LocalKernel,
    MAX_DENIAL_REASON_CHARS, QUEUED_MESSAGE_PREFIX, QuestionReply, QuestionRequest,
    SessionBoardItem, SubagentResult, TurnOptions, UNTRUSTED_CONTEXT_SCOPE, VoiceTask,
    model_context_window_tokens, role_doctrine_for_class, set_launch_model_settings,
};
pub use mesh::{
    MeshEndpoint, detect_local_capabilities, dispatch_node_to_peer,
    dispatch_node_to_peer_in_session, plan_dag_placement, select_best_node, sync_cas_delta,
};
pub use mission::{execute_or_resume_mission, run_four_stage_verification_gate};
pub use packs::{
    InstallOptions, builtin_packs, find_builtin_pack, inspect_pack, install_pack,
    install_pack_with, pack_tool_denial,
};
pub use provider::{
    AnthropicProvider, GeminiProvider, LlmProvider, MockProvider, OpenAiCompatProvider,
    ProviderCallContext, ProviderDelta, ProviderRequest, ProviderStream,
    build_anthropic_request_body, build_gemini_request_body, build_openai_request_body,
    is_retryable_status, parse_gemini_sse_chunk, retry_delay_for,
};
pub use scheduler::{
    CronExpr, backoff_seconds, compute_next_run_at, hmac_sha256, hmac_sha256_hex, sha256_bytes,
    verify_webhook_signature,
};
pub use telemetry::{export_session_markdown, export_session_otlp_json, push_session_otlp_http};
pub use tools::{Tool, ToolContext, ToolExecution, ToolRegistry};
