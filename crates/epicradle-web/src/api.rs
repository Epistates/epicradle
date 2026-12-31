//! Embedded Web Mission Control HTTP router and WebSocket upgrade
//! projecting multi-project [`epicradle_runtime::KernelService`] parity, interactive approvals,
//! CAS file rewind, and safe workspace file browsing.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::{Arc, OnceLock};

use axum::Router;
use axum::body::to_bytes;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{FromRequestParts as _, Request, State};
use axum::http::Method;
use axum::response::{IntoResponse as _, Response};
use base64::Engine as _;
use epicradle_policy::PolicySnapshot;
use epicradle_runtime::{
    ApprovalMode, ApprovalRequest, CrossProjectCoordinator as _, QuestionReply, RuntimeError,
    SessionBoardItem, TurnOptions, build_briefing_markdown,
};
use epicradle_storage::{SessionSearchHit, SessionSummary};
use epicradle_swarm::SpecDag;
use epicradle_types::{
    ActionCard, ActionCardStatus, ApprovalDecision, ArtifactId, ArtifactKind, ArtifactRecord,
    AttentionLevel, BlobHash, BudgetLimits, CardId, ChannelBridgeRecord, ContextBundle,
    CrewmateRecord, CrewmateSpec, DeployTargetKind, DeploymentRecord, EpiCradleCredentials,
    EpiCradleSettings, EventEnvelope, ForkApproachSpec, ImageAttachment, MemoryFact, MemoryFactId,
    MemoryTier, MeshNodeRecord, MissionConfig, MissionRecord, ModelClassConfig, NodeCapabilities,
    ProviderEndpointsConfig, ProviderInfo, ScheduleRecord, ScheduleSpec, ScheduleStatus,
    SessionActivityState, SessionId, SharedCrewPrincipal, SwarmKnowledgeTier, TriggerKind,
};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::bots::{BOTS_PROJECT_ID, BotManager};
use crate::errors::{internal_error, sanitize_error_response, turn_error_message};
use crate::http::{
    HttpRequest, HttpResponse, MAX_BODY_BYTES, headers_to_btree, percent_decode, query_param,
};
use crate::projects::{
    PendingApprovalView, PendingWebApproval, ProjectEntry, ProjectManager, ProjectSummary,
    WebBroadcastEvent, browse_directory, list_project_files, read_project_file,
};
use crate::security::{
    CANVAS_SANDBOX_CSP, SANDBOX_CSP, SPA_CSP, ct_eq, extract_auth_token, page_load_token,
    require_csrf_header, session_cookie_header, validate_host_header, validate_origin_header,
};
use crate::ws::handle_websocket;
use epicradle_types::sync::lock;

const INDEX_HTML: &str = include_str!("../assets/index.html");
const APP_CSS: &str = include_str!("../assets/app.css");
const APP_JS: &str = include_str!("../assets/app.js");
const CANVAS_SANDBOX_HTML: &str = include_str!("../assets/canvas-sandbox.html");

fn asset_version() -> &'static str {
    static VER: OnceLock<String> = OnceLock::new();
    VER.get_or_init(|| {
        let combined = format!("{APP_CSS}\n{APP_JS}");
        let digest = BlobHash::digest(combined.as_bytes());
        digest.as_str()[..12].to_owned()
    })
}

fn versioned_index_html() -> &'static [u8] {
    static HTML: OnceLock<Vec<u8>> = OnceLock::new();
    HTML.get_or_init(|| {
        let ver = asset_version();
        INDEX_HTML
            .replace(
                "\"/assets/app.css\"",
                &format!("\"/assets/app.css?v={ver}\""),
            )
            .replace("\"/assets/app.js\"", &format!("\"/assets/app.js?v={ver}\""))
            .into_bytes()
    })
}

/// Shared server state threaded across every incoming TCP connection.
pub struct AppState {
    /// Searchable CLI reference supplied by the host.
    pub command_catalog: Vec<(String, String)>,
    /// Multi-project workspace & live event manager.
    pub projects: Arc<ProjectManager>,
    /// Persistent cross-project Global Bots manager.
    pub bots: Arc<BotManager>,
    /// Optional global epiCradle home directory (`~/.epicradle`) for `config.json` & `bots.json` persistence.
    pub data_dir: Option<PathBuf>,
    /// High-entropy bearer token protecting all `/api/*`, `/ws/*`, and mutating routes.
    pub auth_token: String,
    /// Bound socket address used for DNS-rebinding & Origin verification.
    pub local_addr: SocketAddr,
    /// Optional explicit extra allowed CORS/CSWSH origins.
    pub allowed_origins: Vec<String>,
    /// Optional explicit extra allowed `Host` headers.
    pub extra_hosts: Vec<String>,
    /// Server shutdown token.
    pub cancel: CancellationToken,
}

#[derive(Debug, Serialize)]
struct SnapshotPayload {
    running_sessions: Vec<SessionId>,
    worker_limit: usize,
    project: ProjectSummary,
    projects: Vec<ProjectSummary>,
    can_open_projects: bool,
    pending_approvals: Vec<PendingApprovalView>,
    model_name: String,
    model_classes: ModelClassConfig,
    providers: Vec<ProviderInfo>,
    approval_mode: String,
    context_bundle: ContextBundle,
    policy_snapshot: PolicySnapshot,
    mcp_snapshot: serde_json::Value,
    repo_map: serde_json::Value,
    local_capabilities: NodeCapabilities,
    sessions: Vec<SessionSummary>,
    session_board: Vec<SessionBoardItem>,
    pending_cards: Vec<ActionCard>,
    cards: Vec<ActionCard>,
    crewmates: Vec<CrewmateRecord>,
    memory_facts: Vec<MemoryFact>,
    missions: Vec<MissionRecord>,
    schedules: Vec<ScheduleRecord>,
    artifacts: Vec<ArtifactRecord>,
    deployments: Vec<DeploymentRecord>,
    mesh_nodes: Vec<MeshNodeRecord>,
    shared_principals: Vec<SharedCrewPrincipal>,
    channel_bridges: Vec<ChannelBridgeRecord>,
}

#[derive(Debug, Deserialize)]
struct OpenProjectBody {
    path: String,
    name: Option<String>,
    create_if_missing: Option<bool>,
    init_git: Option<bool>,
    scaffold_harness: Option<bool>,
    #[serde(default)]
    trust_workspace: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct BrowseDirBody {
    path: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CreateSessionBody {
    title: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ForkSessionBody {
    at_seq: u64,
}

#[derive(Debug, Deserialize)]
struct EditSessionBody {
    at_seq: u64,
    prompt: String,
    #[serde(default)]
    restore_code: bool,
}

#[derive(Debug, Deserialize)]
struct RewindSessionBody {
    #[serde(default)]
    at_seq: Option<u64>,
    #[serde(default)]
    checkpoint_id: Option<String>,
    #[serde(default)]
    restore_code: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct ForkApproachesBody {
    #[serde(default)]
    at_seq: Option<u64>,
    #[serde(default)]
    checkpoint_id: Option<String>,
    #[serde(default)]
    project: Option<String>,
    approaches: Vec<ForkApproachSpec>,
}

#[derive(Debug, Deserialize)]
#[allow(clippy::struct_field_names)]
struct SessionBudgetBody {
    #[serde(default)]
    max_usd: Option<f64>,
    #[serde(default)]
    max_turns: Option<u32>,
    #[serde(default)]
    max_output_tokens: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct DeclassifyBody {
    scope: String,
    #[serde(default)]
    justification: Option<String>,
}

/// A message typed while a turn runs, held for the turn to read between tool calls.
#[derive(Debug, Deserialize)]
struct QueueMessageBody {
    text: String,
}

/// Takes a queued message back, by the id [`QueueMessageBody`]'s reply gave.
#[derive(Debug, Deserialize)]
struct UnqueueMessageBody {
    id: u64,
}

#[derive(Debug, Deserialize)]
struct EpicBudgetBody {
    epic_id: String,
    #[serde(default)]
    max_usd: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct EditBotMessageBody {
    at_seq: u64,
    prompt: String,
    #[serde(default)]
    target_project: Option<String>,
}

#[derive(Debug, Deserialize)]
struct PromptBody {
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    images: Vec<ImageAttachment>,
    #[serde(default)]
    target_project: Option<String>,
}

fn parse_approval_decision(raw: &str) -> Result<(ApprovalDecision, &'static str), String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "allow_once" | "allow" | "once" => Ok((ApprovalDecision::AllowOnce, "allow_once")),
        "allow_prefix" | "prefix" => Ok((ApprovalDecision::AllowPrefix, "allow_prefix")),
        "allow_session" | "session" => Ok((ApprovalDecision::AllowSession, "allow_session")),
        "allow_always" | "always" => Ok((ApprovalDecision::AllowAlways, "allow_always")),
        "deny" | "reject" => Ok((ApprovalDecision::Deny, "deny")),
        other => Err(format!(
            "unknown approval decision `{other}` (expected allow_once|allow_prefix|allow_session|deny)"
        )),
    }
}

#[derive(Debug, Deserialize)]
struct UploadImageBody {
    mime_type: String,
    data_base64: String,
    #[serde(default)]
    alt: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ResolveApprovalBody {
    decision: String,
    /// Why the call is denied, in the user's words. Used only with a `deny` decision.
    #[serde(default)]
    reason: Option<String>,
}

/// The user's answer to a question from the model, or a request to skip it.
#[derive(Debug, Deserialize)]
struct AnswerQuestionBody {
    #[serde(default)]
    answer: Option<String>,
    #[serde(default)]
    declined: bool,
}

#[derive(Debug, Deserialize)]
struct ResolveCardBody {
    choice: String,
    resolved_by: Option<String>,
    note: Option<String>,
}

#[derive(Debug, Deserialize)]
struct PromoteMemoryBody {
    target_tier: MemoryTier,
    approved_by: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TickScheduleBody {
    force: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct ProposeDeployBody {
    target: DeployTargetKind,
    ttl_seconds: Option<u64>,
    estimated_monthly_cents: Option<u64>,
    max_deploy_cents: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct PolicyModeBody {
    mode: String,
    #[serde(default)]
    all_projects: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct PolicyTrustBody {
    trusted: bool,
}

#[derive(Debug, Deserialize)]
struct UpdateSettingsBody {
    model: Option<String>,
    model_classes: Option<ModelClassConfig>,
    providers: Option<ProviderEndpointsConfig>,
    budget_usd: Option<f64>,
    /// Steps of one turn that may use tools. A per-person setting, saved with the global
    /// settings (the same one `epicradle config set max_steps` changes).
    max_steps: Option<u32>,
    auto_approve: Option<bool>,
    theme: Option<String>,
}

#[derive(Deserialize)]
struct SetModelSettingBody {
    key: String,
    value: String,
}

#[derive(Debug, Deserialize)]
struct SetSessionModelBody {
    model: String,
    model_classes: Option<ModelClassConfig>,
}

#[derive(Debug, Deserialize)]
struct RenameSessionBody {
    title: String,
}

#[derive(Debug, Deserialize)]
struct ArchiveSessionBody {
    archived: bool,
}

#[derive(Deserialize)]
struct SaveCredentialBody {
    provider: String,
    api_key: String,
}

#[derive(Debug, Deserialize)]
struct CreateBotBody {
    slug: String,
    display_name: String,
    role: String,
    instructions: Option<String>,
    project_ids: Option<Vec<String>>,
    model_classes: Option<ModelClassConfig>,
}

#[derive(Debug, Deserialize)]
struct UpdateBotBody {
    display_name: Option<String>,
    role: Option<String>,
    instructions: Option<String>,
    project_ids: Option<Vec<String>>,
    model_classes: Option<ModelClassConfig>,
}

#[derive(Debug, Deserialize)]
struct BoardSettingsBody {
    auto_drive: Option<bool>,
    max_parallel_workers: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct WakeBotBody {
    message: Option<String>,
}

/// Builds the `axum` [`Router`] enforcing Host DNS-rebinding protection, Origin checks,
/// constant-time bearer auth, CSRF checks, `/ws/events`, and REST routes.
pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .fallback(handle_axum_request)
        .with_state(state)
}

async fn handle_axum_request(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let (mut parts, body) = req.into_parts();
    let method = parts.method.clone();
    let uri = parts.uri.clone();
    let headers = headers_to_btree(&parts.headers);
    let path = if uri.path().is_empty() {
        "/"
    } else {
        uri.path()
    };
    let query = uri.query().unwrap_or("");

    let host_hdr = headers.get("host").map(String::as_str);
    if !validate_host_header(host_hdr, state.local_addr, &state.extra_hosts) {
        return HttpResponse::error_json(403, "rejected Host header (DNS rebinding protection)")
            .into_axum_response();
    }

    // Public unauthenticated SPA shell & health check.
    if method == Method::GET {
        match path {
            "/" | "/index.html" => {
                // A browser navigation cannot set headers, so `?token=` is accepted here only.
                // A valid token is exchanged for an HttpOnly cookie and dropped from the URL.
                if let Some(tok) = page_load_token(query)
                    && ct_eq(tok.as_bytes(), state.auth_token.as_bytes())
                {
                    let secure = headers
                        .get("x-forwarded-proto")
                        .is_some_and(|v| v.eq_ignore_ascii_case("https"));
                    return HttpResponse::bytes(303, "text/plain; charset=utf-8", Vec::new())
                        .with_header("Location", "/")
                        .with_header("Set-Cookie", session_cookie_header(&tok, secure))
                        .with_header("Cache-Control", "no-store")
                        .into_axum_response();
                }
                return HttpResponse::bytes(
                    200,
                    "text/html; charset=utf-8",
                    versioned_index_html().to_vec(),
                )
                .with_header("Content-Security-Policy", SPA_CSP)
                .with_header("Cache-Control", "no-store")
                .into_axum_response();
            }
            "/assets/app.css" => {
                return HttpResponse::bytes(
                    200,
                    "text/css; charset=utf-8",
                    APP_CSS.as_bytes().to_vec(),
                )
                .with_header("Content-Security-Policy", SPA_CSP)
                .with_header("Cache-Control", "no-store")
                .into_axum_response();
            }
            "/assets/app.js" => {
                return HttpResponse::bytes(
                    200,
                    "application/javascript; charset=utf-8",
                    APP_JS.as_bytes().to_vec(),
                )
                .with_header("Content-Security-Policy", SPA_CSP)
                .with_header("Cache-Control", "no-store")
                .into_axum_response();
            }
            "/assets/canvas-sandbox.html" => {
                return HttpResponse::bytes(
                    200,
                    "text/html; charset=utf-8",
                    CANVAS_SANDBOX_HTML.as_bytes().to_vec(),
                )
                .with_header("Content-Security-Policy", CANVAS_SANDBOX_CSP)
                .with_header("X-Frame-Options", "SAMEORIGIN")
                .with_header("Cache-Control", "no-store")
                .into_axum_response();
            }
            "/api/health" => {
                // Liveness only: no model, mode, or project details without a token.
                return HttpResponse::json(200, &serde_json::json!({ "ok": true }))
                    .into_axum_response();
            }
            _ => {}
        }
    }

    // All remaining routes validate Origin + constant-time Bearer token.
    let origin_hdr = headers.get("origin").map(String::as_str);
    if !validate_origin_header(origin_hdr, state.local_addr, &state.allowed_origins) {
        return HttpResponse::error_json(403, "rejected Origin header").into_axum_response();
    }

    let provided_tok = extract_auth_token(&headers);
    let authed = provided_tok
        .as_deref()
        .is_some_and(|tok| ct_eq(tok.as_bytes(), state.auth_token.as_bytes()));
    // An HMAC-signed external webhook needs no bearer token: the handler verifies the signature
    // against the schedule's secret. Anything else without a token is rejected here.
    let signed_webhook_target = (method == Method::POST && origin_hdr.is_none())
        .then(|| bot_webhook_target(path))
        .flatten()
        .filter(|_| {
            headers.contains_key("x-epicradle-signature-256")
                || headers.contains_key("x-hub-signature-256")
        });
    if !authed && signed_webhook_target.is_none() {
        return HttpResponse::error_json(401, "unauthorized: valid bearer token required")
            .into_axum_response();
    }

    if path == "/ws/events" {
        if method != Method::GET {
            return HttpResponse::error_json(405, "GET required for /ws/events")
                .into_axum_response();
        }
        return match WebSocketUpgrade::from_request_parts(&mut parts, &state).await {
            Ok(ws) => {
                let projects = Arc::clone(&state.projects);
                let cancel = state.cancel.child_token();
                ws.protocols(["epicradle.v1"])
                    .on_upgrade(move |socket| handle_websocket(socket, projects, cancel))
                    .into_response()
            }
            Err(rejection) => rejection.into_response(),
        };
    }

    if matches!(
        method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    ) && signed_webhook_target.is_none()
        && !require_csrf_header(&headers)
    {
        return HttpResponse::error_json(403, "missing required X-epiCradle-CSRF: 1 header")
            .into_axum_response();
    }

    // Base64 for a 1.5 MiB image fills the normal body limit before the JSON envelope.
    let body_limit = if path == "/api/uploads/image" && method == Method::POST {
        MAX_BODY_BYTES + 4096
    } else {
        MAX_BODY_BYTES
    };
    if let Some(len) = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        && len > body_limit
    {
        return HttpResponse::error_json(413, "request headers or payload too large")
            .into_axum_response();
    }

    let body_bytes = match to_bytes(body, body_limit).await {
        Ok(bytes) => bytes.to_vec(),
        Err(_) => {
            return HttpResponse::error_json(413, "request headers or payload too large")
                .into_axum_response();
        }
    };

    let http_req = HttpRequest::from_parts(&method, &uri, &parts.headers, body_bytes);
    if !authed && let Some((bot_slug, sched_slug)) = signed_webhook_target {
        return sanitize_error_response(
            run_webhook(&state, bot_slug, sched_slug, &http_req, false).await,
        )
        .into_axum_response();
    }
    sanitize_error_response(route_api(&state, http_req).await).into_axum_response()
}

/// Returns `(bot_slug, schedule_slug)` when `path` is `/api/bots/{bot}/webhooks/{schedule}`.
fn bot_webhook_target(path: &str) -> Option<(&str, &str)> {
    let mut segs = path
        .trim_start_matches('/')
        .split('/')
        .filter(|s| !s.is_empty());
    match (
        segs.next(),
        segs.next(),
        segs.next(),
        segs.next(),
        segs.next(),
        segs.next(),
    ) {
        (Some("api"), Some("bots"), Some(bot), Some("webhooks"), Some(sched), None) => {
            Some((bot, sched))
        }
        _ => None,
    }
}

async fn run_webhook(
    state: &AppState,
    bot_slug_raw: &str,
    sched_slug_raw: &str,
    req: &HttpRequest,
    bearer_authed: bool,
) -> HttpResponse {
    let bot_slug = percent_decode(bot_slug_raw);
    let sched_slug = percent_decode(sched_slug_raw);
    match state
        .bots
        .trigger_webhook(
            &bot_slug,
            &sched_slug,
            &req.headers,
            bearer_authed,
            &req.body,
        )
        .await
    {
        Ok(res) => HttpResponse::json(200, &res),
        Err((status, msg)) => HttpResponse::error_json(status, &msg),
    }
}

fn resolve_project_for_request(
    state: &AppState,
    req: &HttpRequest,
) -> Result<Arc<ProjectEntry>, HttpResponse> {
    let from_query = query_param(&req.query, "project");
    let from_hdr = req.headers.get("x-epicradle-project").cloned();
    let hint = from_query
        .as_deref()
        .or(from_hdr.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    state.projects.resolve(hint).ok_or_else(|| {
        HttpResponse::error_json(404, "requested project is not open in this server")
    })
}

async fn route_api(state: &AppState, req: HttpRequest) -> HttpResponse {
    let trimmed = req.path.trim_matches('/');
    let segments: Vec<&str> = if trimmed.is_empty() {
        Vec::new()
    } else {
        trimmed.split('/').collect()
    };

    // Global multi-project routes (do not depend on active project resolution).
    match (req.method.as_str(), segments.as_slice()) {
        ("GET", ["api", "commands"]) => return HttpResponse::json(200, &state.command_catalog),
        ("GET", ["api", "projects"]) => {
            return HttpResponse::json(
                200,
                &serde_json::json!({
                    "projects": state.projects.list_summaries(),
                    "default_project_id": state.projects.default_project_id(),
                    "can_open_projects": state.projects.can_open_projects(),
                }),
            );
        }
        ("POST", ["api", "projects", "open"]) => {
            let body: OpenProjectBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            let projects = Arc::clone(&state.projects);
            let opened = blocking(move || {
                projects.open_or_create_project(
                    &body.path,
                    body.name,
                    body.create_if_missing.unwrap_or(false),
                    body.init_git.unwrap_or(false),
                    body.scaffold_harness.unwrap_or(false),
                    body.trust_workspace,
                )
            })
            .await;
            return match opened {
                Ok(Ok(summary)) => HttpResponse::json(200, &summary),
                Ok(Err((status, msg))) => HttpResponse::error_json(status, &msg),
                Err(resp) => resp,
            };
        }
        ("POST", ["api", "projects", "browse"]) => {
            let body: BrowseDirBody = if req.body.is_empty() {
                BrowseDirBody { path: None }
            } else {
                match serde_json::from_slice(&req.body) {
                    Ok(v) => v,
                    Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
                }
            };
            let projects = Arc::clone(&state.projects);
            let listed =
                blocking(move || browse_directory(projects.roots(), body.path.as_deref())).await;
            return match listed {
                Ok(Ok(res)) => HttpResponse::json(200, &res),
                Ok(Err((status, msg))) => HttpResponse::error_json(status, &msg),
                Err(resp) => resp,
            };
        }
        ("DELETE", ["api", "projects", pid_raw]) => {
            let pid = percent_decode(pid_raw);
            return match state.projects.close_project(&pid) {
                Ok(()) => HttpResponse::json(200, &serde_json::json!({ "closed": pid })),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("GET", ["api", "settings"]) => {
            return build_settings_response(state).await;
        }
        ("POST", ["api", "settings"]) => {
            return update_settings_response(state, &req.body).await;
        }
        ("GET", ["api", "models", "discover"]) => {
            let Some(proj) = state.projects.resolve(None) else {
                return HttpResponse::error_json(404, "no active project available");
            };
            let providers = proj.kernel.available_providers();
            if let Some(pid) = query_param(&req.query, "provider")
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
            {
                let result = proj.kernel.discover_models_for_provider(pid).await;
                return HttpResponse::json(
                    200,
                    &serde_json::json!({
                        "providers": providers,
                        "provider": result.provider,
                        "models": result.models,
                        "error": result.error,
                    }),
                );
            }
            let models = proj.kernel.discover_models().await;
            return HttpResponse::json(
                200,
                &serde_json::json!({
                    "providers": providers,
                    "models": models,
                    "error": Option::<String>::None,
                }),
            );
        }
        ("POST", ["api", "credentials"]) => {
            return update_credentials_response(state, &req.body).await;
        }
        ("GET", ["api", "bots"]) => {
            return HttpResponse::json(200, &state.bots.list_bots_payload().await);
        }
        ("POST", ["api", "bots"]) => {
            let body: CreateBotBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            return match state
                .bots
                .create_bot(
                    body.slug,
                    body.display_name,
                    body.role,
                    body.instructions,
                    body.project_ids.unwrap_or_default(),
                    body.model_classes.unwrap_or_default(),
                )
                .await
            {
                Ok(bot) => HttpResponse::json(200, &bot),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("GET", ["api", "bots", "messages"]) => {
            let bot = query_param(&req.query, "bot");
            return HttpResponse::json(200, &state.bots.list_messages_payload(bot.as_deref()));
        }
        ("POST", ["api", "bots", "messages"]) => {
            let mut body: serde_json::Value = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            let from_bot = body
                .get("from_bot")
                .and_then(serde_json::Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "operator".to_owned());
            if let Some(obj) = body.as_object_mut() {
                obj.remove("from_bot");
            }
            return match state.bots.send_bot_message(from_bot, body).await {
                Ok(res) => HttpResponse::json(200, &res),
                Err(err) => runtime_err_response(&err),
            };
        }
        ("GET", ["api", "board"]) => {
            let bot = query_param(&req.query, "bot");
            let project = query_param(&req.query, "project");
            let epic_id = query_param(&req.query, "epic_id");
            let column = query_param(&req.query, "column");
            return HttpResponse::json(
                200,
                &state.bots.board_snapshot_payload(
                    bot.as_deref(),
                    project.as_deref(),
                    epic_id.as_deref(),
                    column.as_deref(),
                ),
            );
        }
        ("POST", ["api", "board", "tasks"]) => {
            let body: serde_json::Value = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            let caller = body
                .get("owner_bot")
                .and_then(serde_json::Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "lead".to_owned());
            return match state.bots.board_create_tasks(caller, body).await {
                Ok(res) => HttpResponse::json(200, &res),
                Err(err) => runtime_err_response(&err),
            };
        }
        ("POST", ["api", "board", "tasks", id_raw, "update"]) => {
            let task_id = percent_decode(id_raw);
            let mut body: serde_json::Value = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            if let Some(obj) = body.as_object_mut() {
                obj.insert("task_id".to_owned(), serde_json::Value::String(task_id));
            }
            return match state.bots.board_update("lead".to_owned(), body).await {
                Ok(res) => HttpResponse::json(200, &res),
                Err(err) => runtime_err_response(&err),
            };
        }
        ("POST", ["api", "board", "tasks", id_raw, "delete"]) => {
            let task_id = percent_decode(id_raw);
            return match state.bots.delete_board_task(&task_id) {
                Ok(res) => {
                    state.bots.drive_board_if_auto().await;
                    HttpResponse::json(200, &res)
                }
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("GET", ["api", "board", "tasks", id_raw, "patch"]) => {
            let task_id = percent_decode(id_raw);
            return match state.bots.board_task_patch_payload(&task_id).await {
                Ok(res) => HttpResponse::json(200, &res),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("GET", ["api", "board", "tasks", id_raw, "worker-events"]) => {
            let task_id = percent_decode(id_raw);
            return match state.bots.board_task_worker_events(&task_id).await {
                Ok(res) => HttpResponse::json(200, &res),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("POST", ["api", "board", "tasks", id_raw, "steer"]) => {
            let task_id = percent_decode(id_raw);
            let body: serde_json::Value = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            let msg = body
                .get("message")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            return match state.bots.steer_board_task(&task_id, msg).await {
                Ok(res) => HttpResponse::json(200, &res),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("GET", ["api", "attention"]) => {
            return HttpResponse::json(200, &state.bots.attention_queue_payload().await);
        }
        ("GET", ["api", "knowledge"]) => {
            let query = query_param(&req.query, "query");
            let tier = query_param(&req.query, "tier");
            let project = query_param(&req.query, "project");
            return HttpResponse::json(
                200,
                &state.bots.knowledge_list_payload(
                    query.as_deref(),
                    tier.as_deref(),
                    project.as_deref(),
                ),
            );
        }
        ("POST", ["api", "knowledge"]) => {
            let body: serde_json::Value = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            return match state.bots.knowledge_record_op("operator", false, &body) {
                Ok(res) => HttpResponse::json(200, &res),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("POST", ["api", "knowledge", id_raw, "promote"]) => {
            let id = percent_decode(id_raw);
            let body: serde_json::Value = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            let target = match body
                .get("tier")
                .and_then(serde_json::Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .as_deref()
            {
                Some("directive" | "policy_directive") => SwarmKnowledgeTier::Directive,
                Some("hypothesis") => SwarmKnowledgeTier::Hypothesis,
                _ => SwarmKnowledgeTier::Verified,
            };
            return match state.bots.knowledge_promote_op(&id, target) {
                Ok(res) => HttpResponse::json(200, &res),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("POST", ["api", "knowledge", id_raw, "delete"]) => {
            let id = percent_decode(id_raw);
            return match state.bots.knowledge_delete_op(&id) {
                Ok(res) => HttpResponse::json(200, &res),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("POST", ["api", "board", "run"]) => {
            let body: serde_json::Value = if req.body.is_empty() {
                serde_json::json!({})
            } else {
                match serde_json::from_slice(&req.body) {
                    Ok(v) => v,
                    Err(e) => {
                        return HttpResponse::error_json(400, &format!("invalid JSON: {e}"));
                    }
                }
            };
            return match state.bots.board_run_ready(None, body).await {
                Ok(res) => HttpResponse::json(200, &res),
                Err(err) => runtime_err_response(&err),
            };
        }
        ("POST", ["api", "board", "epic-budget"]) => {
            let body: EpicBudgetBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            return match state.bots.set_epic_budget(&body.epic_id, body.max_usd) {
                Ok(res) => HttpResponse::json(200, &res),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("POST", ["api", "board", "settings"]) => {
            let body: BoardSettingsBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            return match state
                .bots
                .update_board_settings(body.auto_drive, body.max_parallel_workers)
            {
                Ok(res) => {
                    state.bots.drive_board_if_auto().await;
                    HttpResponse::json(200, &res)
                }
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("POST", ["api", "board", "clear-done"]) => {
            return match state.bots.clear_done_board_tasks() {
                Ok(res) => HttpResponse::json(200, &res),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("GET", ["api", "canvases"]) => {
            let bot = query_param(&req.query, "bot");
            let pinned_only = query_param(&req.query, "pinned")
                .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
            return HttpResponse::json(
                200,
                &state.bots.canvas_list_payload(bot.as_deref(), pinned_only),
            );
        }
        ("POST", ["api", "canvases"]) => {
            let body: serde_json::Value = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            let caller = body
                .get("owner_bot")
                .and_then(serde_json::Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "operator".to_owned());
            return match state.bots.canvas_create_op(&caller, &body) {
                Ok(res) => HttpResponse::json(200, &res),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("GET", ["api", "canvases", slug_raw]) => {
            let slug = percent_decode(slug_raw);
            let version = query_param(&req.query, "version").and_then(|v| v.parse::<u32>().ok());
            return match state.bots.canvas_read_payload(&slug, version) {
                Ok(res) => HttpResponse::json(200, &res),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("POST", ["api", "canvases", slug_raw, "update"]) => {
            let slug = percent_decode(slug_raw);
            let body: serde_json::Value = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            return match state.bots.canvas_update_op("operator", &slug, &body) {
                Ok(res) => HttpResponse::json(200, &res),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("POST", ["api", "canvases", slug_raw, "data"]) => {
            let slug = percent_decode(slug_raw);
            let body: serde_json::Value = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            let data = body.get("data").unwrap_or(&body);
            let replace = body
                .get("replace")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            return match state
                .bots
                .canvas_set_data_op("operator", &slug, data, replace)
            {
                Ok(res) => HttpResponse::json(200, &res),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("POST", ["api", "canvases", slug_raw, "rollback"]) => {
            let slug = percent_decode(slug_raw);
            let body: serde_json::Value = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            let Some(ver) = body
                .get("version")
                .and_then(serde_json::Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
            else {
                return HttpResponse::error_json(400, "rollback requires integer `version`");
            };
            return match state.bots.canvas_rollback_op(&slug, ver, "operator") {
                Ok(res) => HttpResponse::json(200, &res),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("POST", ["api", "canvases", slug_raw, "delete"]) => {
            let slug = percent_decode(slug_raw);
            return match state.bots.canvas_delete_op(&slug) {
                Ok(res) => HttpResponse::json(200, &res),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("GET", ["api", "bot-schedules"]) => {
            let bot = query_param(&req.query, "bot");
            return HttpResponse::json(200, &state.bots.schedule_list_payload(bot.as_deref()));
        }
        ("POST", ["api", "bot-schedules"]) => {
            let body: serde_json::Value = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            return match state.bots.schedule_create_op("operator", &body) {
                Ok(res) => HttpResponse::json(200, &res),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("POST", ["api", "bot-schedules", id_raw, "update"]) => {
            let id = percent_decode(id_raw);
            let body: serde_json::Value = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            return match state.bots.schedule_update_op("operator", &id, &body) {
                Ok(res) => HttpResponse::json(200, &res),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("POST", ["api", "bot-schedules", id_raw, "tick"]) => {
            let id = percent_decode(id_raw);
            let force = if req.body.is_empty() {
                true
            } else {
                serde_json::from_slice::<serde_json::Value>(&req.body)
                    .ok()
                    .and_then(|v| v.get("force").and_then(serde_json::Value::as_bool))
                    .unwrap_or(true)
            };
            return match state.bots.tick_schedule(&id, "manual", force, None).await {
                Ok(res) => HttpResponse::json(200, &res),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("POST", ["api", "bot-schedules", id_raw, "delete"]) => {
            let id = percent_decode(id_raw);
            return match state.bots.schedule_delete_op("operator", &id) {
                Ok(res) => HttpResponse::json(200, &res),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("GET", ["api", "bots", slug_raw]) => {
            let slug = percent_decode(slug_raw);
            return match state.bots.bot_detail_payload(&slug).await {
                Ok(payload) => HttpResponse::json(200, &payload),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("POST", ["api", "bots", slug_raw, "update"]) => {
            let slug = percent_decode(slug_raw);
            let body: UpdateBotBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            return match state
                .bots
                .update_bot(
                    &slug,
                    body.display_name,
                    body.role,
                    body.instructions,
                    body.project_ids,
                    body.model_classes,
                )
                .await
            {
                Ok(bot) => HttpResponse::json(200, &bot),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("POST", ["api", "bots", slug_raw, "delete"]) => {
            let slug = percent_decode(slug_raw);
            return match state.bots.delete_bot(&slug) {
                Ok(()) => HttpResponse::json(200, &serde_json::json!({ "deleted": slug })),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("POST", ["api", "bots", slug_raw, "prompt"]) => {
            let slug = percent_decode(slug_raw);
            let body: PromptBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            return match state
                .bots
                .prompt_bot(&slug, &body.prompt, body.target_project.as_deref())
            {
                Ok(res) => HttpResponse::json(200, &res),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("POST", ["api", "bots", slug_raw, "cancel"]) => {
            let slug = percent_decode(slug_raw);
            let cancelled = state.bots.cancel_bot(&slug);
            return HttpResponse::json(200, &serde_json::json!({ "cancelled": cancelled }));
        }
        ("POST", ["api", "bots", slug_raw, "edit"]) => {
            let slug = percent_decode(slug_raw);
            let body: EditBotMessageBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            return match state
                .bots
                .edit_bot_message(
                    &slug,
                    body.at_seq,
                    &body.prompt,
                    body.target_project.as_deref(),
                )
                .await
            {
                Ok(res) => HttpResponse::json(200, &res),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("POST", ["api", "bots", slug_raw, "reset"]) => {
            let slug = percent_decode(slug_raw);
            return match state.bots.reset_bot_session(&slug).await {
                Ok(res) => HttpResponse::json(200, &res),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("POST", ["api", "bots", slug_raw, "cleanup"]) => {
            let slug = percent_decode(slug_raw);
            return match state.bots.cleanup_bot_tasks(Some(slug)).await {
                Ok(res) => HttpResponse::json(200, &res),
                Err(err) => runtime_err_response(&err),
            };
        }
        ("POST", ["api", "bots", slug_raw, "signals", "clear"]) => {
            let slug = percent_decode(slug_raw);
            state.bots.clear_signals(&slug);
            return HttpResponse::json(200, &serde_json::json!({ "cleared": true }));
        }
        ("POST", ["api", "bots", slug_raw, "wake"]) => {
            let slug = percent_decode(slug_raw);
            let body: WakeBotBody = if req.body.is_empty() {
                WakeBotBody { message: None }
            } else {
                match serde_json::from_slice(&req.body) {
                    Ok(v) => v,
                    Err(e) => {
                        return HttpResponse::error_json(400, &format!("invalid JSON: {e}"));
                    }
                }
            };
            let msg = body
                .message
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Review your pending Kanban board tasks, unread peer messages, and active workers.")
                .to_owned();
            let woken = state.bots.wake_bot(&slug, msg, true);
            return HttpResponse::json(200, &serde_json::json!({ "woken": woken }));
        }
        ("POST", ["api", "bots", slug_raw, "webhooks", sched_slug_raw]) => {
            return run_webhook(state, slug_raw, sched_slug_raw, &req, true).await;
        }
        ("GET", ["api", "bots", slug_raw, "todos"]) => {
            let slug = percent_decode(slug_raw);
            let include_done = query_param(&req.query, "include_done")
                .is_none_or(|v| v != "0" && !v.eq_ignore_ascii_case("false"));
            return HttpResponse::json(200, &state.bots.bot_todos_payload(&slug, include_done));
        }
        ("POST", ["api", "bots", slug_raw, "todos"]) => {
            let slug = percent_decode(slug_raw);
            let body: serde_json::Value = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            return match state.bots.bot_todo_add_op(&slug, &body) {
                Ok(res) => HttpResponse::json(200, &res),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("POST", ["api", "bots", slug_raw, "todos", id_raw, "update"]) => {
            let slug = percent_decode(slug_raw);
            let todo_id = percent_decode(id_raw);
            let body: serde_json::Value = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            return match state.bots.bot_todo_update_op(&slug, &todo_id, &body).await {
                Ok(res) => HttpResponse::json(200, &res),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("POST", ["api", "bots", slug_raw, "todos", id_raw, "delete"]) => {
            let slug = percent_decode(slug_raw);
            let todo_id = percent_decode(id_raw);
            return match state.bots.bot_todo_delete_op(&slug, &todo_id) {
                Ok(res) => HttpResponse::json(200, &res),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("GET", ["api", "bots", slug_raw, "playbook"]) => {
            let slug = percent_decode(slug_raw);
            return match state.bots.bot_playbook_get(&slug) {
                Ok(res) => HttpResponse::json(200, &res),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("POST", ["api", "bots", slug_raw, "playbook"]) => {
            let slug = percent_decode(slug_raw);
            let body: serde_json::Value = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            let pb = body
                .get("playbook")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            return match state.bots.bot_playbook_update_op(&slug, pb) {
                Ok(res) => HttpResponse::json(200, &res),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("POST", ["api", "approvals", call_id_raw, "resolve"])
            if query_param(&req.query, "project").as_deref() == Some(BOTS_PROJECT_ID) =>
        {
            let call_id = percent_decode(call_id_raw);
            let body: ResolveApprovalBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            let (decision, label) = match parse_approval_decision(&body.decision) {
                Ok(pair) => pair,
                Err(msg) => return HttpResponse::error_json(400, &msg),
            };
            return match state.bots.resolve_approval(&call_id, decision, label) {
                Ok(()) => HttpResponse::json(
                    200,
                    &serde_json::json!({ "call_id": call_id, "decision": label }),
                ),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            };
        }
        ("GET", ["api", "sessions", "board"]) => {
            let mut out = Vec::new();
            for entry in state.projects.all_entries() {
                let sessions = build_project_session_board(&entry).await;
                out.push(serde_json::json!({
                    "project_id": entry.id,
                    "project_name": entry.name,
                    "sessions": sessions,
                }));
            }
            return HttpResponse::json(200, &serde_json::json!({ "projects": out }));
        }
        _ => {}
    }

    let project = match resolve_project_for_request(state, &req) {
        Ok(p) => p,
        Err(resp) => return resp,
    };

    match (req.method.as_str(), segments.as_slice()) {
        ("POST", ["api", "crewmates"]) => {
            let Ok(spec) = serde_json::from_slice::<CrewmateSpec>(&req.body) else {
                return HttpResponse::error_json(400, "invalid crewmate");
            };
            if spec.role.trim().is_empty() || spec.daily_budget_usd.is_some_and(|n| n <= 0.0) {
                return HttpResponse::error_json(
                    400,
                    "provide a role and a positive optional budget",
                );
            }
            created(project.kernel.register_crewmate(spec).await)
        }
        ("POST", ["api", "memory"]) => {
            #[derive(Deserialize)]
            struct Observation {
                session_id: SessionId,
                key: String,
                content: String,
                #[serde(default)]
                linked_paths: Vec<String>,
            }
            let Ok(body) = serde_json::from_slice::<Observation>(&req.body) else {
                return HttpResponse::error_json(400, "invalid observation");
            };
            if body.key.trim().is_empty() || body.content.trim().is_empty() {
                return HttpResponse::error_json(400, "provide both key and observation");
            }
            created(
                project
                    .kernel
                    .record_memory_fact(
                        body.session_id,
                        None,
                        body.key,
                        body.content,
                        MemoryTier::ObservedHypothesis,
                        body.linked_paths,
                        false,
                    )
                    .await,
            )
        }
        ("POST", ["api", "artifacts"]) => {
            #[derive(Deserialize)]
            struct Report {
                session_id: SessionId,
                slug: String,
                title: String,
                content: String,
            }
            let Ok(body) = serde_json::from_slice::<Report>(&req.body) else {
                return HttpResponse::error_json(400, "invalid report");
            };
            if body.content.trim().is_empty() {
                return HttpResponse::error_json(400, "report cannot be empty");
            }
            created(
                project
                    .kernel
                    .publish_artifact(
                        body.session_id,
                        body.slug,
                        body.title,
                        ArtifactKind::Report,
                        "text/markdown".to_owned(),
                        body.content.into_bytes(),
                        None,
                    )
                    .await,
            )
        }
        ("POST", ["api", "missions"]) => {
            #[derive(Deserialize)]
            struct Mission {
                slug: String,
                title: String,
                goal: String,
                checklist: Option<String>,
                budget_usd: Option<f64>,
            }
            let Ok(body) = serde_json::from_slice::<Mission>(&req.body) else {
                return HttpResponse::error_json(400, "invalid mission");
            };
            if body.goal.trim().is_empty() || body.budget_usd.is_some_and(|n| n <= 0.0) {
                return HttpResponse::error_json(
                    400,
                    "provide a goal and a positive optional budget",
                );
            }
            let dag = if let Some(md) = body.checklist.filter(|md| !md.trim().is_empty()) {
                SpecDag::from_markdown_checklist(&body.title, &body.goal, &md)
            } else {
                {
                    // The model plans the steps. A scratch session meters that one call.
                    let planning = match project
                        .kernel
                        .create_session(format!("Plan: {}", body.title))
                        .await
                    {
                        Ok(session) => session,
                        Err(err) => return runtime_err_response(&err),
                    };
                    let planned = project
                        .kernel
                        .plan_swarm(planning.id, body.goal.clone())
                        .await;
                    // The scratch chat only carries the cost of this one call.
                    let _ = project.kernel.set_session_archived(planning.id, true).await;
                    match planned {
                        Ok(dag) => dag,
                        Err(RuntimeError::Planning(why)) => {
                            return HttpResponse::error_json(
                                424,
                                &format!("{why} Or write the steps yourself in the checklist."),
                            );
                        }
                        Err(err) => return runtime_err_response(&err),
                    }
                }
            };
            let config = MissionConfig {
                budget_usd: body.budget_usd,
                ..MissionConfig::default()
            };
            created(
                project
                    .kernel
                    .create_mission(body.slug, body.title, body.goal, dag, None, config)
                    .await,
            )
        }
        ("POST", ["api", "schedules"]) => {
            #[derive(Deserialize)]
            struct Watch {
                slug: String,
                title: String,
                interval_secs: u64,
                prompt_template: String,
                max_budget_usd: Option<f64>,
            }
            let Ok(body) = serde_json::from_slice::<Watch>(&req.body) else {
                return HttpResponse::error_json(400, "invalid interval schedule");
            };
            if body.interval_secs == 0
                || body.interval_secs > 31_536_000
                || body.prompt_template.trim().is_empty()
                || body.max_budget_usd.is_some_and(|n| n <= 0.0)
            {
                return HttpResponse::error_json(
                    400,
                    "provide a prompt, interval of 1 second to 365 days and a positive optional budget",
                );
            }
            let spec = ScheduleSpec {
                slug: body.slug,
                title: body.title,
                trigger: TriggerKind::IntervalWatch {
                    interval_secs: body.interval_secs,
                },
                crewmate_id: None,
                predicate_command: None,
                prompt_template: body.prompt_template,
                attention: AttentionLevel::Digest,
                max_budget_usd: body.max_budget_usd,
                taint_on_fire: false,
            };
            created(project.kernel.register_schedule(spec, None).await)
        }
        ("POST", ["api", "schedules", slug, action @ ("pause" | "resume")]) => {
            let status = if *action == "pause" {
                ScheduleStatus::Paused
            } else {
                ScheduleStatus::Active
            };
            match project
                .kernel
                .set_schedule_status(percent_decode(slug), status)
                .await
            {
                Ok(record) => HttpResponse::json(200, &record),
                Err(err) => runtime_err_response(&err),
            }
        }
        ("GET", ["api", "schedules", slug, "runs"]) => {
            match project
                .kernel
                .list_trigger_runs(percent_decode(slug), 50)
                .await
            {
                Ok(runs) => HttpResponse::json(200, &runs),
                Err(err) => runtime_err_response(&err),
            }
        }
        ("GET", ["api", "snapshot"]) => build_snapshot_response(state, &project).await,
        ("GET", ["api", "briefing"]) => match project
            .kernel
            .list_action_cards(Some(ActionCardStatus::Pending), 100)
            .await
        {
            Ok(mut cards) => {
                sort_cards_urgent_first(&mut cards);
                let markdown = build_briefing_markdown(&cards);
                HttpResponse::json(200, &serde_json::json!({ "markdown": markdown }))
            }
            Err(err) => runtime_err_response(&err),
        },
        ("GET", ["api", "files"]) => {
            let Some(root) = project.path.as_deref() else {
                return HttpResponse::error_json(
                    400,
                    "local workspace file tree is unavailable when attached remotely",
                );
            };
            let dir = query_param(&req.query, "path");
            let root = root.to_path_buf();
            match blocking(move || list_project_files(&root, dir.as_deref())).await {
                Ok(Ok(res)) => HttpResponse::json(200, &res),
                Ok(Err((status, msg))) => HttpResponse::error_json(status, &msg),
                Err(resp) => resp,
            }
        }
        ("GET", ["api", "files", "read"]) => {
            let Some(root) = project.path.as_deref() else {
                return HttpResponse::error_json(
                    400,
                    "local workspace file reader is unavailable when attached remotely",
                );
            };
            let Some(rel_path) = query_param(&req.query, "path") else {
                return HttpResponse::error_json(400, "missing `path` query parameter");
            };
            let root = root.to_path_buf();
            match blocking(move || read_project_file(&root, &rel_path)).await {
                Ok(Ok(res)) => HttpResponse::json(200, &res),
                Ok(Err((status, msg))) => HttpResponse::error_json(status, &msg),
                Err(resp) => resp,
            }
        }
        ("GET", ["api", "git", "diff"]) => {
            let Some(root) = project.path.as_deref() else {
                return HttpResponse::error_json(
                    400,
                    "local workspace git diff is unavailable when attached remotely",
                );
            };
            match epicradle_runtime::tools::run_readonly_workspace_tool(
                root,
                "git_inspect",
                serde_json::json!({ "action": "diff" }),
            )
            .await
            {
                Ok(out) if out.is_error => HttpResponse::error_json(400, &out.content),
                Ok(mut out) => {
                    if out.content.trim().is_empty()
                        && let Ok(staged) = epicradle_runtime::tools::run_readonly_workspace_tool(
                            root,
                            "git_inspect",
                            serde_json::json!({ "action": "diff_staged" }),
                        )
                        .await
                        && !staged.is_error
                        && !staged.content.trim().is_empty()
                    {
                        out = staged;
                    }
                    HttpResponse::json(200, &serde_json::json!({ "diff": out.content }))
                }
                Err(err) => runtime_err_response(&err),
            }
        }
        ("GET", ["api", "approvals"]) => HttpResponse::json(200, &project.pending_approval_views()),
        ("POST", ["api", "approvals", call_id_raw, "resolve"]) => {
            let call_id = percent_decode(call_id_raw);
            let body: ResolveApprovalBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            let (decision, label) = match parse_approval_decision(&body.decision) {
                Ok(pair) => pair,
                Err(msg) => return HttpResponse::error_json(400, &msg),
            };
            let removed = {
                let mut pending = lock(&project.pending_approvals);
                if pending
                    .get(&call_id)
                    .is_some_and(|p| p.question_reply.is_some())
                {
                    return HttpResponse::error_json(
                        409,
                        "that is a question from the model, not an approval. Answer it with the question's own answer button.",
                    );
                }
                pending.remove(&call_id)
            };
            let Some(pending) = removed else {
                return HttpResponse::error_json(
                    404,
                    &format!("no pending approval found for `{call_id}`"),
                );
            };
            let answer = match (decision, body.reason.as_deref()) {
                (ApprovalDecision::Deny, Some(reason)) => {
                    epicradle_runtime::ApprovalAnswer::deny_because(reason)
                }
                _ => decision.into(),
            };
            let _ = pending.reply.send_answer(answer);
            state
                .projects
                .broadcast(WebBroadcastEvent::ApprovalResolved {
                    project_id: project.id.clone(),
                    call_id: call_id.clone(),
                    decision: label.to_owned(),
                });
            HttpResponse::json(
                200,
                &serde_json::json!({ "resolved": true, "call_id": call_id, "decision": label }),
            )
        }
        ("POST", ["api", "questions", call_id_raw, "answer"]) => {
            let call_id = percent_decode(call_id_raw);
            let body: AnswerQuestionBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            let answer = body.answer.as_deref().map_or_default(str::trim);
            if !body.declined && answer.is_empty() {
                return HttpResponse::error_json(
                    400,
                    "send an `answer`, or `declined: true` to skip the question",
                );
            }
            let removed = {
                let mut pending = lock(&project.pending_approvals);
                // Only a question takes an answer. An approval is resolved with its own route, so
                // an answer can never approve a tool call.
                if pending
                    .get(&call_id)
                    .is_some_and(|p| p.question_reply.is_none())
                {
                    return HttpResponse::error_json(
                        409,
                        "that is an approval, not a question. Resolve it with allow or deny.",
                    );
                }
                pending.remove(&call_id)
            };
            let Some(mut pending) = removed else {
                return HttpResponse::error_json(
                    404,
                    &format!("no open question found for `{call_id}`"),
                );
            };
            let (reply, label) = if body.declined {
                (QuestionReply::Declined, "declined")
            } else {
                (QuestionReply::Answered(answer.to_owned()), "answered")
            };
            if let Some(sender) = pending.question_reply.take() {
                let _ = sender.send(reply);
            }
            state
                .projects
                .broadcast(WebBroadcastEvent::ApprovalResolved {
                    project_id: project.id.clone(),
                    call_id: call_id.clone(),
                    decision: label.to_owned(),
                });
            HttpResponse::json(
                200,
                &serde_json::json!({ "resolved": true, "call_id": call_id, "outcome": label }),
            )
        }
        ("GET", ["api", "chat-history"]) => match project.kernel.chat_history().await {
            Ok(history) => HttpResponse::json(200, &history),
            Err(err) => runtime_err_response(&err),
        },
        ("GET", ["api", "sessions"]) => {
            if let Some(q) = query_param(&req.query, "q").filter(|s| !s.trim().is_empty()) {
                match project.kernel.search_sessions(q, 30).await {
                    Ok(hits) => {
                        let out: Vec<SessionSearchHit> = hits;
                        HttpResponse::json(200, &serde_json::json!({ "hits": out }))
                    }
                    Err(err) => runtime_err_response(&err),
                }
            } else {
                match project.kernel.list_sessions(50).await {
                    Ok(sessions) => HttpResponse::json(200, &sessions),
                    Err(err) => runtime_err_response(&err),
                }
            }
        }
        ("POST", ["api", "sessions"]) => {
            let body: CreateSessionBody = if req.body.is_empty() {
                CreateSessionBody { title: None }
            } else {
                match serde_json::from_slice(&req.body) {
                    Ok(v) => v,
                    Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
                }
            };
            let title = body
                .title
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| "New chat".to_owned());
            match project.kernel.create_session(title).await {
                Ok(summary) => HttpResponse::json(200, &summary),
                Err(err) => runtime_err_response(&err),
            }
        }
        ("GET", ["api", "sessions", sid_raw, "events"]) => {
            let sid = match SessionId::from_str(&percent_decode(sid_raw)) {
                Ok(id) => id,
                Err(e) => return HttpResponse::error_json(400, &e.to_string()),
            };
            let include_meter = query_param(&req.query, "include_meter").as_deref() == Some("1");
            let page = EventPage::from_query(&req.query);
            match project.kernel.load_events(sid).await {
                Ok(events) => {
                    let (out, has_more) = page.apply(events);
                    let next_after = out.last().map(|e| e.seq);
                    let mut resp = if include_meter {
                        let meter = if page.after.is_none() && page.offset == 0 {
                            project.kernel.session_meter(sid).await.ok()
                        } else {
                            None
                        };
                        HttpResponse::json(
                            200,
                            &serde_json::json!({
                                "events": out,
                                "meter": meter,
                                "has_more": has_more,
                                "next_after": next_after,
                            }),
                        )
                    } else {
                        HttpResponse::json(200, &out)
                    };
                    // Plain-array callers read paging state from headers.
                    resp = resp.with_header("X-epiCradle-Has-More", has_more.to_string());
                    if let Some(seq) = next_after {
                        resp = resp.with_header("X-epiCradle-Next-After", seq.to_string());
                    }
                    resp
                }
                Err(err) => runtime_err_response(&err),
            }
        }
        ("GET", ["api", "workspace"]) => {
            let harness = project.kernel.harness_tree();
            HttpResponse::json(
                200,
                &serde_json::json!({
                    "harness_files": harness.files.keys().collect::<Vec<_>>(),
                    "mermaid": project.kernel.swarm_snapshot().map(|dag| dag.to_mermaid()),
                }),
            )
        }
        ("POST", ["api", "sessions", sid_raw, "checkpoints" | "reflect"])
        | ("GET", ["api", "sessions", sid_raw, "telemetry"]) => {
            let sid = match SessionId::from_str(&percent_decode(sid_raw)) {
                Ok(id) => id,
                Err(e) => return HttpResponse::error_json(400, &e.to_string()),
            };
            match segments[3] {
                "telemetry" => match project.kernel.export_telemetry(sid).await {
                    Ok(value) => HttpResponse::json(200, &value),
                    Err(err) => runtime_err_response(&err),
                },
                "reflect" => match project.kernel.reflect_session(sid).await {
                    Ok(lessons) => HttpResponse::json(200, &lessons),
                    Err(err) => runtime_err_response(&err),
                },
                _ => {
                    #[derive(Deserialize)]
                    struct CaptureBody {
                        label: String,
                    }
                    let Ok(body) = serde_json::from_slice::<CaptureBody>(&req.body) else {
                        return HttpResponse::error_json(400, "expected a checkpoint label");
                    };
                    let label = body.label.trim();
                    if label.is_empty()
                        || label.chars().count() > 120
                        || label.chars().any(char::is_control)
                    {
                        return HttpResponse::error_json(
                            400,
                            "use 1–120 printable characters for the label",
                        );
                    }
                    match project
                        .kernel
                        .capture_session_checkpoint(sid, label.to_owned())
                        .await
                    {
                        Ok(cp) => HttpResponse::json(201, &cp),
                        Err(err) => runtime_err_response(&err),
                    }
                }
            }
        }
        ("GET", ["api", "sessions", sid_raw, "meter"]) => {
            let sid = match SessionId::from_str(&percent_decode(sid_raw)) {
                Ok(id) => id,
                Err(e) => return HttpResponse::error_json(400, &e.to_string()),
            };
            match project.kernel.session_meter(sid).await {
                Ok(meter) => HttpResponse::json(200, &meter),
                Err(err) => runtime_err_response(&err),
            }
        }
        ("GET", ["api", "sessions", sid_raw, "checkpoints"]) => {
            let sid = match SessionId::from_str(&percent_decode(sid_raw)) {
                Ok(id) => id,
                Err(e) => return HttpResponse::error_json(400, &e.to_string()),
            };
            match project.kernel.list_checkpoints(sid).await {
                Ok(checkpoints) => {
                    HttpResponse::json(200, &serde_json::json!({ "checkpoints": checkpoints }))
                }
                Err(err) => runtime_err_response(&err),
            }
        }
        ("GET", ["api", "sessions", sid_raw, "rewind-preview"]) => {
            let sid = match SessionId::from_str(&percent_decode(sid_raw)) {
                Ok(id) => id,
                Err(e) => return HttpResponse::error_json(400, &e.to_string()),
            };
            let at_seq = query_param(&req.query, "at_seq")
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(1);
            match project.kernel.preview_rewind_to_seq(sid, at_seq).await {
                Ok(preview) => HttpResponse::json(200, &preview),
                Err(err) => runtime_err_response(&err),
            }
        }
        (
            "POST",
            [
                "api",
                "sessions",
                sid_raw,
                action @ ("fork" | "rewind-prompt"),
            ],
        ) => {
            let sid = match SessionId::from_str(&percent_decode(sid_raw)) {
                Ok(id) => id,
                Err(e) => return HttpResponse::error_json(400, &e.to_string()),
            };
            let body: ForkSessionBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            let result = if *action == "rewind-prompt" {
                project.kernel.rewind_prompt(sid, body.at_seq).await
            } else {
                project.kernel.fork_session(sid, body.at_seq).await
            };
            match result {
                Ok(forked) => HttpResponse::json(200, &forked),
                Err(err) => runtime_err_response(&err),
            }
        }
        ("POST", ["api", "sessions", sid_raw, "model"]) => {
            let sid = match SessionId::from_str(&percent_decode(sid_raw)) {
                Ok(id) => id,
                Err(e) => return HttpResponse::error_json(400, &e.to_string()),
            };
            let body: SetSessionModelBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            let classes = body.model_classes.unwrap_or_default();
            match project
                .kernel
                .set_session_model(sid, body.model, classes)
                .await
            {
                Ok(updated) => HttpResponse::json(200, &updated),
                Err(err) => runtime_err_response(&err),
            }
        }
        ("GET", ["api", "sessions", sid_raw, "settings"]) => {
            let sid = match SessionId::from_str(&percent_decode(sid_raw)) {
                Ok(id) => id,
                Err(e) => return HttpResponse::error_json(400, &e.to_string()),
            };
            HttpResponse::json(
                200,
                &serde_json::json!({
                    "settings": project.kernel.session_model_settings(sid),
                    "summary": project.kernel.session_model_settings(sid).summary(),
                    "keys": epicradle_types::ModelSettings::KEYS,
                }),
            )
        }
        ("POST", ["api", "sessions", sid_raw, "settings"]) => {
            let sid = match SessionId::from_str(&percent_decode(sid_raw)) {
                Ok(id) => id,
                Err(e) => return HttpResponse::error_json(400, &e.to_string()),
            };
            let body: SetModelSettingBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            match project
                .kernel
                .set_session_model_setting(sid, &body.key, &body.value)
            {
                Ok(settings) => HttpResponse::json(
                    200,
                    &serde_json::json!({ "settings": settings, "summary": settings.summary() }),
                ),
                Err(err) => runtime_err_response(&err),
            }
        }
        ("POST", ["api", "crewmates", "lead"]) => {
            match project.kernel.ensure_lead_crewmate().await {
                Ok(rec) => HttpResponse::json(200, &rec),
                Err(err) => runtime_err_response(&err),
            }
        }
        ("POST", ["api", "sessions", sid_raw, "rename"]) => {
            let sid = match SessionId::from_str(&percent_decode(sid_raw)) {
                Ok(id) => id,
                Err(e) => return HttpResponse::error_json(400, &e.to_string()),
            };
            let body: RenameSessionBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            match project.kernel.rename_session(sid, body.title).await {
                Ok(updated) => HttpResponse::json(200, &updated),
                Err(err) => runtime_err_response(&err),
            }
        }
        ("POST", ["api", "sessions", sid_raw, "archive"]) => {
            let sid = match SessionId::from_str(&percent_decode(sid_raw)) {
                Ok(id) => id,
                Err(e) => return HttpResponse::error_json(400, &e.to_string()),
            };
            let body: ArchiveSessionBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            if body.archived {
                let tok = lock(&project.active_turns).get(&sid).cloned();
                if let Some(t) = tok {
                    t.cancel();
                }
            }
            match project
                .kernel
                .set_session_archived(sid, body.archived)
                .await
            {
                Ok(updated) => HttpResponse::json(200, &updated),
                Err(err) => runtime_err_response(&err),
            }
        }
        ("GET", ["api", "sessions", sid_raw, "grants"]) => {
            let Ok(sid) = SessionId::from_str(&percent_decode(sid_raw)) else {
                return HttpResponse::error_json(400, "invalid chat id");
            };
            match project.kernel.approval_grants(sid).await {
                Ok(grants) => HttpResponse::json(200, &grants),
                Err(err) => runtime_err_response(&err),
            }
        }
        ("POST", ["api", "sessions", sid_raw, "grants", "revoke"]) => {
            let Ok(sid) = SessionId::from_str(&percent_decode(sid_raw)) else {
                return HttpResponse::error_json(400, "invalid chat id");
            };
            let grant: epicradle_runtime::ApprovalGrant = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            match project.kernel.revoke_approval_grant(sid, grant).await {
                Ok(revoked) => HttpResponse::json(200, &serde_json::json!({ "revoked": revoked })),
                Err(err) => runtime_err_response(&err),
            }
        }
        // `/allow`: a standing approval given ahead of any prompt. Only a folder outside the
        // workspace and a command prefix can be given this way; the kernel refuses the rest.
        ("POST", ["api", "sessions", sid_raw, "grants"]) => {
            let Ok(sid) = SessionId::from_str(&percent_decode(sid_raw)) else {
                return HttpResponse::error_json(400, "invalid chat id");
            };
            let grant: epicradle_runtime::ApprovalGrant = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            match project.kernel.grant_approval(sid, grant).await {
                Ok(recorded) => HttpResponse::json(200, &recorded),
                Err(err) => runtime_err_response(&err),
            }
        }
        // A message typed while a turn runs. The turn reads it before its next model request.
        ("POST", ["api", "sessions", sid_raw, "queue"]) => {
            let Ok(sid) = SessionId::from_str(&percent_decode(sid_raw)) else {
                return HttpResponse::error_json(400, "invalid chat id");
            };
            let body: QueueMessageBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            if body.text.trim().is_empty() {
                return HttpResponse::error_json(400, "the message is empty");
            }
            // The turn may have ended a moment ago. 409 tells the page to send it as a prompt.
            if !lock(&project.active_turns).contains_key(&sid) {
                return HttpResponse::error_json(
                    409,
                    "no turn is running in this chat, so there is nothing to queue behind",
                );
            }
            match project.kernel.queue_user_message(sid, body.text).await {
                Ok(id) => HttpResponse::json(200, &serde_json::json!({ "id": id })),
                Err(err) => runtime_err_response(&err),
            }
        }
        ("POST", ["api", "sessions", sid_raw, "queue", "remove"]) => {
            let Ok(sid) = SessionId::from_str(&percent_decode(sid_raw)) else {
                return HttpResponse::error_json(400, "invalid chat id");
            };
            let body: UnqueueMessageBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            match project.kernel.unqueue_user_message(sid, body.id).await {
                Ok(removed) => HttpResponse::json(200, &serde_json::json!({ "removed": removed })),
                Err(err) => runtime_err_response(&err),
            }
        }
        ("GET", ["api", "sessions", sid_raw, "swarm"]) => {
            use epicradle_types::EventKind;
            let Ok(sid) = SessionId::from_str(&percent_decode(sid_raw)) else {
                return HttpResponse::error_json(400, "invalid chat id");
            };
            let mut events = match project.kernel.load_events(sid).await {
                Ok(events) => events,
                Err(err) => return runtime_err_response(&err),
            };
            events.retain(|event| match &event.kind {
                EventKind::TurnStarted { .. }
                | EventKind::SubagentStarted { .. }
                | EventKind::SubagentCompleted { .. }
                | EventKind::SwarmGraphStarted { .. }
                | EventKind::SwarmNodeUpdated { .. } => true,
                EventKind::AssistantMessage { message, .. } => message
                    .joined_text()
                    .to_ascii_lowercase()
                    .contains("```mermaid"),
                _ => false,
            });
            let mut workers = build_project_session_board(&project).await;
            workers.retain(|w| {
                w.is_subagent
                    && (w.session.parent_session_id == Some(sid)
                        || w.session.root_session_id == Some(sid))
            });
            let team = project.kernel.team_snapshot(sid).await;
            let team_mermaid = (team.members.len() > 1).then(|| team.to_mermaid());
            HttpResponse::json(
                200,
                &serde_json::json!({
                    "events": events,
                    "workers": workers,
                    "team": team,
                    "team_mermaid": team_mermaid,
                }),
            )
        }
        ("POST", ["api", "sessions", sid_raw, "swarm"]) => {
            #[derive(Deserialize)]
            struct ManualRun {
                goal: String,
            }
            let Ok(sid) = SessionId::from_str(&percent_decode(sid_raw)) else {
                return HttpResponse::error_json(400, "invalid chat id");
            };
            let Ok(body) = serde_json::from_slice::<ManualRun>(&req.body) else {
                return HttpResponse::error_json(400, "expected a draft goal");
            };
            let goal = body.goal.trim();
            if goal.is_empty() {
                return HttpResponse::error_json(400, "enter a draft goal");
            }
            let board = match project.kernel.session_board().await {
                Ok(board) => board,
                Err(err) => return runtime_err_response(&err),
            };
            let Some(item) = board.iter().find(|item| item.session.id == sid) else {
                return HttpResponse::error_json(404, "unknown chat");
            };
            if item.is_subagent || item.state != SessionActivityState::Ready {
                return HttpResponse::error_json(409, "select an idle chat for a manual run");
            }
            let dag = match project.kernel.plan_swarm(sid, goal.to_owned()).await {
                Ok(dag) => dag,
                Err(err) => return runtime_err_response(&err),
            };
            let cancel = match reserve_session(state, &project, sid) {
                Ok(token) => token,
                Err((code, msg)) => return HttpResponse::error_json(code, &msg),
            };
            let graph = epicradle_runtime::kernel::swarm_graph_event(&dag);
            let projects = Arc::clone(&state.projects);
            let runner = Arc::clone(&project);
            tokio::spawn(async move {
                let result = runner
                    .kernel
                    .run_swarm_dag(sid, dag, epicradle_runtime::kernel::worker_limit(), cancel)
                    .await;
                lock(&runner.active_turns).remove(&sid);
                projects.broadcast(WebBroadcastEvent::TurnFinished {
                    project_id: runner.id.clone(),
                    session_id: sid,
                    finish_reason: if result.is_err() { "error" } else { "stop" }.to_owned(),
                    error: result.err().map(|e| e.to_string()),
                });
            });
            HttpResponse::json(202, &graph)
        }
        ("POST", ["api", "sessions", sid_raw, "cancel"]) => {
            let sid = match SessionId::from_str(&percent_decode(sid_raw)) {
                Ok(id) => id,
                Err(e) => return HttpResponse::error_json(400, &e.to_string()),
            };
            let cancelled = cancel_session_and_approvals(state, &project, sid);
            HttpResponse::json(200, &serde_json::json!({ "cancelled": cancelled }))
        }
        ("POST", ["api", "sessions", sid_raw, "edit"]) => {
            let sid = match SessionId::from_str(&percent_decode(sid_raw)) {
                Ok(id) => id,
                Err(e) => return HttpResponse::error_json(400, &e.to_string()),
            };
            let body: EditSessionBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            let prompt = body.prompt.trim().to_owned();
            if prompt.is_empty() {
                return HttpResponse::error_json(400, "prompt cannot be empty");
            }
            let _ = cancel_session_and_approvals(state, &project, sid);
            let rewind_report = if body.restore_code {
                match project.kernel.rewind_to_seq(sid, body.at_seq, true).await {
                    Ok(rep) => Some(rep),
                    Err(err) => return runtime_err_response(&err),
                }
            } else {
                None
            };
            let source_title = project
                .kernel
                .list_sessions(200)
                .await
                .ok()
                .and_then(|list| list.into_iter().find(|s| s.id == sid))
                .map_or_default(|s| s.title);
            let fork_at = body.at_seq.saturating_sub(1);
            let forked = match project.kernel.fork_session(sid, fork_at).await {
                Ok(f) => f,
                Err(err) => return runtime_err_response(&err),
            };
            let clean_title = derive_clean_fork_title(body.at_seq, &source_title, &prompt);
            let final_session = project
                .kernel
                .rename_session(forked.id, clean_title)
                .await
                .unwrap_or(forked);
            match spawn_session_turn(
                state,
                Arc::clone(&project),
                final_session.id,
                prompt,
                Vec::new(),
            )
            .await
            {
                Ok(()) => HttpResponse::json(
                    200,
                    &serde_json::json!({
                        "session": final_session,
                        "started": true,
                        "previous_session_id": sid,
                        "rewind": rewind_report,
                    }),
                ),
                Err((status, msg)) => HttpResponse::error_json(status, &msg),
            }
        }
        ("POST", ["api", "sessions", sid_raw, "compact"]) => {
            let sid = match SessionId::from_str(&percent_decode(sid_raw)) {
                Ok(id) => id,
                Err(e) => return HttpResponse::error_json(400, &e.to_string()),
            };
            match project.kernel.compact_session(sid).await {
                Ok(summary) => HttpResponse::json(200, &summary),
                Err(err) => runtime_err_response(&err),
            }
        }
        ("POST", ["api", "sessions", sid_raw, "rewind"]) => {
            let sid = match SessionId::from_str(&percent_decode(sid_raw)) {
                Ok(id) => id,
                Err(e) => return HttpResponse::error_json(400, &e.to_string()),
            };
            let body: RewindSessionBody = if req.body.is_empty() {
                RewindSessionBody {
                    at_seq: None,
                    checkpoint_id: None,
                    restore_code: None,
                }
            } else {
                match serde_json::from_slice(&req.body) {
                    Ok(v) => v,
                    Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
                }
            };
            if let Some(cp_id) = body.checkpoint_id.filter(|s| !s.trim().is_empty()) {
                match project.kernel.restore_checkpoint(sid, cp_id).await {
                    Ok(rep) => HttpResponse::json(200, &rep),
                    Err(err) => runtime_err_response(&err),
                }
            } else if let Some(at_seq) = body.at_seq {
                match project
                    .kernel
                    .rewind_to_seq(sid, at_seq, body.restore_code.unwrap_or(true))
                    .await
                {
                    Ok(rep) => HttpResponse::json(200, &rep),
                    Err(err) => runtime_err_response(&err),
                }
            } else {
                match project.kernel.rewind_last_snapshot(sid).await {
                    Ok(rewound_path) => HttpResponse::json(
                        200,
                        &serde_json::json!({ "rewound_path": rewound_path }),
                    ),
                    Err(err) => runtime_err_response(&err),
                }
            }
        }
        ("POST", ["api", "sessions", sid_raw, "fork-approaches"]) => {
            let sid = match SessionId::from_str(&percent_decode(sid_raw)) {
                Ok(id) => id,
                Err(e) => return HttpResponse::error_json(400, &e.to_string()),
            };
            let body: ForkApproachesBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            let proj_ref = body.project.as_deref().unwrap_or(&project.id);
            match state
                .bots
                .fork_approaches_from_checkpoint(
                    "lead",
                    Some(proj_ref),
                    Some(sid),
                    body.at_seq,
                    body.checkpoint_id.as_deref(),
                    body.approaches,
                )
                .await
            {
                Ok(res) => HttpResponse::json(200, &res),
                Err(err) => runtime_err_response(&err),
            }
        }
        ("POST", ["api", "sessions", sid_raw, "budget"]) => {
            let sid = match SessionId::from_str(&percent_decode(sid_raw)) {
                Ok(id) => id,
                Err(e) => return HttpResponse::error_json(400, &e.to_string()),
            };
            let body: SessionBudgetBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            let limits = BudgetLimits {
                max_usd: body.max_usd.filter(|v| v.is_finite() && *v > 0.0),
                max_turns: body.max_turns.filter(|v| *v > 0),
                max_output_tokens: body.max_output_tokens.filter(|v| *v > 0),
            };
            match project.kernel.set_session_budget(sid, limits).await {
                Ok(saved) => HttpResponse::json(200, &serde_json::json!({ "limits": saved })),
                Err(err) => runtime_err_response(&err),
            }
        }
        ("POST", ["api", "sessions", sid_raw, "declassify"]) => {
            let sid = match SessionId::from_str(&percent_decode(sid_raw)) {
                Ok(id) => id,
                Err(e) => return HttpResponse::error_json(400, &e.to_string()),
            };
            let body: DeclassifyBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            let justification = body
                .justification
                .unwrap_or_else(|| "Operator approved via Web API".to_owned());
            match project
                .kernel
                .grant_declassification(sid, body.scope, justification, "operator".to_owned())
                .await
            {
                Ok(()) => HttpResponse::json(200, &serde_json::json!({ "ok": true })),
                Err(err) => runtime_err_response(&err),
            }
        }
        // `/untaint`: the operator reviewed the untrusted content this chat read, so it is
        // treated as clean from here. Content it reads later taints it again.
        ("POST", ["api", "sessions", sid_raw, "untaint"]) => {
            let Ok(sid) = SessionId::from_str(&percent_decode(sid_raw)) else {
                return HttpResponse::error_json(400, "invalid chat id");
            };
            match project
                .kernel
                .grant_declassification(
                    sid,
                    epicradle_runtime::UNTRUSTED_CONTEXT_SCOPE.to_owned(),
                    "The operator reviewed the untrusted content this chat read.".to_owned(),
                    "operator".to_owned(),
                )
                .await
            {
                Ok(()) => HttpResponse::json(
                    200,
                    &serde_json::json!({
                        "ok": true,
                        "policy_snapshot": project.kernel.policy_snapshot(),
                    }),
                ),
                Err(err) => runtime_err_response(&err),
            }
        }
        ("POST", ["api", "sessions", sid_raw, "prompt"]) => {
            let sid = match SessionId::from_str(&percent_decode(sid_raw)) {
                Ok(id) => id,
                Err(e) => return HttpResponse::error_json(400, &e.to_string()),
            };
            let body: PromptBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            let prompt = if body.prompt.trim().is_empty() && !body.images.is_empty() {
                "Inspect the attached image(s).".to_owned()
            } else {
                body.prompt.trim().to_owned()
            };
            if prompt.is_empty() && body.images.is_empty() {
                return HttpResponse::error_json(400, "prompt cannot be empty");
            }
            if let Err((status, msg)) =
                spawn_session_turn(state, Arc::clone(&project), sid, prompt, body.images).await
            {
                return HttpResponse::error_json(status, &msg);
            }
            HttpResponse::json(
                202,
                &serde_json::json!({
                    "accepted": true,
                    "project_id": project.id,
                    "session_id": sid
                }),
            )
        }
        ("POST", ["api", "uploads", "image"]) => {
            const MAX_IMAGE_UPLOAD_BYTES: usize = 1_572_864;
            let body: UploadImageBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            let req_mime = body.mime_type.trim().to_ascii_lowercase();
            if !matches!(
                req_mime.as_str(),
                "image/png" | "image/jpeg" | "image/webp" | "image/gif"
            ) {
                return HttpResponse::error_json(
                    400,
                    "unsupported image mime_type (allowed: image/png, image/jpeg, image/webp, image/gif)",
                );
            }
            let raw_b64 = body.data_base64.trim();
            let b64_payload = if let Some((_, tail)) = raw_b64.split_once(";base64,")
                && raw_b64.starts_with("data:")
            {
                tail
            } else {
                raw_b64
            };
            let bytes = match base64::engine::general_purpose::STANDARD.decode(b64_payload.trim()) {
                Ok(b) => b,
                Err(e) => {
                    return HttpResponse::error_json(400, &format!("invalid base64 payload: {e}"));
                }
            };
            if bytes.is_empty() {
                return HttpResponse::error_json(400, "image payload cannot be empty");
            }
            if bytes.len() > MAX_IMAGE_UPLOAD_BYTES {
                return HttpResponse::error_json(413, "decoded image exceeds 1.5 MiB upload limit");
            }
            let Some(sniffed) = sniff_image_mime(&bytes) else {
                return HttpResponse::error_json(
                    400,
                    "uploaded bytes are not a valid PNG, JPEG, WEBP, or GIF image",
                );
            };
            if sniffed != req_mime {
                return HttpResponse::error_json(
                    400,
                    &format!(
                        "image magic bytes ({sniffed}) do not match declared mime_type ({req_mime})"
                    ),
                );
            }
            let byte_len = bytes.len();
            let alt = body.alt.as_deref().map_or("", str::trim).to_owned();
            match project.kernel.cas_put_blob(bytes).await {
                Ok(blob_hash) => HttpResponse::json(
                    200,
                    &serde_json::json!({
                        "blob_hash": blob_hash,
                        "mime_type": sniffed,
                        "alt": alt,
                        "bytes": byte_len,
                    }),
                ),
                Err(err) => runtime_err_response(&err),
            }
        }
        ("GET", ["api", "blobs", hash_raw]) => {
            let hash = match BlobHash::from_str(&percent_decode(hash_raw)) {
                Ok(h) => h,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid blob hash: {e}")),
            };
            match project.kernel.cas_get_blob(hash).await {
                Ok(Some(bytes)) => {
                    let Some(mime) = sniff_image_mime(&bytes) else {
                        return HttpResponse::error_json(
                            415,
                            "only validated image blobs can be served from /api/blobs",
                        );
                    };
                    HttpResponse::bytes(200, mime, bytes)
                        .with_header("Content-Security-Policy", "default-src 'none'; sandbox")
                        .with_header("Cache-Control", "private, max-age=3600")
                }
                Ok(None) => HttpResponse::error_json(404, "blob not found"),
                Err(err) => runtime_err_response(&err),
            }
        }
        ("GET", ["api", "cards"]) => {
            let status = match query_param(&req.query, "status")
                .as_deref()
                .map(str::to_ascii_lowercase)
                .as_deref()
            {
                Some("pending") => Some(ActionCardStatus::Pending),
                Some("resolved") => Some(ActionCardStatus::Resolved),
                Some("dismissed") => Some(ActionCardStatus::Dismissed),
                Some("expired") => Some(ActionCardStatus::Expired),
                Some("all") | None => None,
                Some(other) => {
                    return HttpResponse::error_json(
                        400,
                        &format!("unknown inbox status filter `{other}`"),
                    );
                }
            };
            match project.kernel.list_action_cards(status, 100).await {
                Ok(mut cards) => {
                    sort_cards_urgent_first(&mut cards);
                    HttpResponse::json(200, &cards)
                }
                Err(err) => runtime_err_response(&err),
            }
        }
        ("POST", ["api", "cards", cid_raw, "resolve"]) => {
            let cid = match CardId::from_str(&percent_decode(cid_raw)) {
                Ok(id) => id,
                Err(e) => return HttpResponse::error_json(400, &e.to_string()),
            };
            let body: ResolveCardBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            if body.choice.trim().is_empty() {
                return HttpResponse::error_json(400, "choice cannot be empty");
            }
            let resolved_by = body
                .resolved_by
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "web-operator".to_owned());
            match project
                .kernel
                .resolve_action_card(cid, body.choice, resolved_by, body.note)
                .await
            {
                Ok(card) => HttpResponse::json(200, &card),
                Err(err) => runtime_err_response(&err),
            }
        }
        ("POST", ["api", "memory", mid_raw, "promote"]) => {
            let mid = match MemoryFactId::from_str(&percent_decode(mid_raw)) {
                Ok(id) => id,
                Err(e) => return HttpResponse::error_json(400, &e.to_string()),
            };
            let body: PromoteMemoryBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            let approved_by = body
                .approved_by
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "web-operator".to_owned());
            match project
                .kernel
                .promote_memory_fact(mid, body.target_tier, approved_by)
                .await
            {
                Ok(fact) => HttpResponse::json(200, &fact),
                Err(err) => runtime_err_response(&err),
            }
        }
        ("POST", ["api", "missions", slug_raw, "run"]) => {
            let slug = percent_decode(slug_raw);
            match project
                .kernel
                .run_mission(slug, state.cancel.child_token())
                .await
            {
                Ok(mission) => HttpResponse::json(200, &mission),
                Err(err) => runtime_err_response(&err),
            }
        }
        ("POST", ["api", "schedules", slug_raw, "tick"]) => {
            let slug = percent_decode(slug_raw);
            let body: TickScheduleBody = if req.body.is_empty() {
                TickScheduleBody { force: Some(true) }
            } else {
                match serde_json::from_slice(&req.body) {
                    Ok(v) => v,
                    Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
                }
            };
            match project
                .kernel
                .evaluate_schedule_tick(
                    slug,
                    body.force.unwrap_or(true),
                    state.cancel.child_token(),
                )
                .await
            {
                Ok(run) => HttpResponse::json(200, &run),
                Err(err) => runtime_err_response(&err),
            }
        }
        ("GET", ["api", "artifacts", id_raw]) => {
            let id_or_slug = percent_decode(id_raw);
            match project.kernel.read_artifact(id_or_slug).await {
                Ok((record, bytes)) => {
                    let is_binary = std::str::from_utf8(&bytes).is_err();
                    let content_utf8 = String::from_utf8_lossy(&bytes).into_owned();
                    let size_bytes = bytes.len();
                    HttpResponse::json(
                        200,
                        &serde_json::json!({
                            "record": record,
                            "content_utf8": content_utf8,
                            "is_binary": is_binary,
                            "size_bytes": size_bytes,
                        }),
                    )
                }
                Err(err) => runtime_err_response(&err),
            }
        }
        ("GET", ["api", "artifacts", id_raw, "raw"]) => {
            let id_or_slug = percent_decode(id_raw);
            match project.kernel.read_artifact(id_or_slug).await {
                Ok((record, bytes)) => HttpResponse::bytes(200, record.media_type, bytes)
                    .with_header("Content-Security-Policy", SANDBOX_CSP)
                    .with_header("Cache-Control", "no-store"),
                Err(err) => runtime_err_response(&err),
            }
        }
        ("POST", ["api", "artifacts", id_raw, "deploy"]) => {
            let decoded = percent_decode(id_raw);
            let artifact_id = match ArtifactId::from_str(&decoded) {
                Ok(id) => id,
                Err(_) => match project.kernel.read_artifact(decoded).await {
                    Ok((record, _)) => record.id,
                    Err(err) => return runtime_err_response(&err),
                },
            };
            let body: ProposeDeployBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            match project
                .kernel
                .propose_deployment(
                    artifact_id,
                    body.target,
                    body.ttl_seconds.unwrap_or(3600),
                    body.estimated_monthly_cents,
                    body.max_deploy_cents.unwrap_or(2000),
                )
                .await
            {
                Ok((deployment, card)) => HttpResponse::json(
                    200,
                    &serde_json::json!({
                        "deployment": deployment,
                        "card": card,
                    }),
                ),
                Err(err) => runtime_err_response(&err),
            }
        }
        ("POST", ["api", "deployments", "reap"]) => {
            match project.kernel.reap_expired_deployments().await {
                Ok(reaped) => HttpResponse::json(200, &reaped),
                Err(err) => runtime_err_response(&err),
            }
        }
        ("POST", ["api", "policy", "mode"]) => {
            let body: PolicyModeBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            let mode = match body.mode.trim().to_ascii_lowercase().as_str() {
                "ask" | "ask_all_mutating" => ApprovalMode::AskAllMutating,
                "plan" | "read_only_plan" => ApprovalMode::ReadOnlyPlan,
                "auto" | "auto_approve_all" => ApprovalMode::AutoApproveAll,
                other => {
                    return HttpResponse::error_json(
                        400,
                        &format!("unknown approval mode `{other}` (expected ask|plan|auto)"),
                    );
                }
            };
            project.kernel.set_approval_mode(mode);
            state.bots.set_approval_mode(mode);
            if body.all_projects == Some(true) {
                state.projects.set_default_approval_mode(mode);
                for entry in state.projects.all_entries() {
                    entry.kernel.set_approval_mode(mode);
                }
            }
            HttpResponse::json(
                200,
                &serde_json::json!({
                    "approval_mode": approval_mode_label(project.kernel.approval_mode()),
                    "policy_snapshot": project.kernel.policy_snapshot(),
                }),
            )
        }
        ("POST", ["api", "policy", "trust"]) => {
            let body: PolicyTrustBody = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
            };
            if let Err(err) = project.kernel.update_workspace_trust(body.trusted).await {
                if matches!(
                    err,
                    RuntimeError::Policy(epicradle_policy::PolicyError::CedarParse(_))
                ) {
                    return HttpResponse::error_json(
                        400,
                        "Workspace trust was unchanged. Correct the Cedar rules in .epicradle/policy.cedar and try again.",
                    );
                }
                return runtime_err_response(&err);
            }
            HttpResponse::json(
                200,
                &serde_json::json!({
                    "policy_snapshot": project.kernel.policy_snapshot(),
                }),
            )
        }
        ("GET", ["api", "eval"]) => {
            let report = project.kernel.run_eval();
            HttpResponse::json(200, &report)
        }
        ("GET", ["api", "mcp", "catalog"]) => {
            let snap = project.kernel.mcp_snapshot();
            HttpResponse::json(200, &serde_json::json!({ "mcp_snapshot": snap }))
        }
        _ => HttpResponse::error_json(404, "unknown API endpoint"),
    }
}

async fn build_snapshot_response(state: &AppState, project: &ProjectEntry) -> HttpResponse {
    let (
        sessions,
        session_board,
        pending_cards,
        cards,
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
        project.kernel.list_sessions(50),
        build_project_session_board(project),
        project
            .kernel
            .list_action_cards(Some(ActionCardStatus::Pending), 100),
        project.kernel.list_action_cards(None, 100),
        project.kernel.list_crewmates(None),
        project.kernel.list_memory_facts(None, None, false),
        project.kernel.list_missions(None, 50),
        project.kernel.list_schedules(None),
        project.kernel.list_artifacts(None, 50),
        project.kernel.list_deployments(None),
        project.kernel.list_mesh_nodes(None),
        project.kernel.list_shared_principals(),
        project.kernel.list_channel_bridges(),
    );

    let mut pending = pending_cards.unwrap_or_default();
    sort_cards_urgent_first(&mut pending);

    // Release the lock before project.summary() reads the turn count.
    let running_sessions = lock(&project.active_turns).keys().copied().collect();
    let payload = SnapshotPayload {
        running_sessions,
        worker_limit: epicradle_runtime::kernel::worker_limit(),
        project: project.summary(),
        projects: state.projects.list_summaries(),
        can_open_projects: state.projects.can_open_projects(),
        pending_approvals: project.pending_approval_views(),
        model_name: project.kernel.model_name(),
        model_classes: project.kernel.model_classes(),
        providers: project.kernel.available_providers(),
        approval_mode: approval_mode_label(project.kernel.approval_mode()).to_owned(),
        context_bundle: project.kernel.context_bundle(),
        policy_snapshot: project.kernel.policy_snapshot(),
        mcp_snapshot: serde_json::to_value(project.kernel.mcp_snapshot())
            .unwrap_or(serde_json::Value::Null),
        repo_map: serde_json::to_value(project.kernel.repo_map())
            .unwrap_or(serde_json::Value::Null),
        local_capabilities: project.kernel.local_capabilities(),
        sessions: sessions.unwrap_or_default(),
        session_board,
        pending_cards: pending,
        cards: cards.unwrap_or_default(),
        crewmates: crewmates.unwrap_or_default(),
        memory_facts: memory_facts.unwrap_or_default(),
        missions: missions.unwrap_or_default(),
        schedules: schedules.unwrap_or_default(),
        artifacts: artifacts.unwrap_or_default(),
        deployments: deployments.unwrap_or_default(),
        mesh_nodes: mesh_nodes.unwrap_or_default(),
        shared_principals: shared_principals.unwrap_or_default(),
        channel_bridges: channel_bridges.unwrap_or_default(),
    };

    HttpResponse::json(200, &payload)
}

const fn approval_mode_label(mode: ApprovalMode) -> &'static str {
    match mode {
        ApprovalMode::AskAllMutating => "ask",
        ApprovalMode::ReadOnlyPlan => "plan",
        ApprovalMode::AutoApproveAll => "auto",
    }
}

fn cancel_session_and_approvals(state: &AppState, project: &ProjectEntry, sid: SessionId) -> bool {
    let tok = lock(&project.active_turns).get(&sid).cloned();
    let mut cancelled = false;
    if let Some(t) = tok {
        t.cancel();
        cancelled = true;
    }
    if project.kernel.cancel_session_turn(sid) {
        cancelled = true;
    }
    let drained: Vec<(String, PendingWebApproval)> = {
        let mut approvals = lock(&project.pending_approvals);
        let ids: Vec<String> = approvals
            .iter()
            .filter(|(_, p)| p.view.session_id == sid)
            .map(|(k, _)| k.clone())
            .collect();
        ids.into_iter()
            .filter_map(|id| approvals.remove(&id).map(|p| (id, p)))
            .collect()
    };
    for (call_id, pending) in drained {
        let _ = pending.reply.send(ApprovalDecision::Deny);
        state
            .projects
            .broadcast(WebBroadcastEvent::ApprovalResolved {
                project_id: project.id.clone(),
                call_id,
                decision: "deny".to_owned(),
            });
        cancelled = true;
    }
    cancelled
}

fn derive_clean_fork_title(at_seq: u64, source_title: &str, prompt: &str) -> String {
    if at_seq <= 1 {
        let first_line = prompt.lines().next().unwrap_or(prompt).trim();
        let truncated: String = first_line.chars().take(64).collect();
        if truncated.is_empty() {
            "Edited chat".to_owned()
        } else {
            truncated
        }
    } else {
        let base = if let Some(idx) = source_title.rfind(" (fork @") {
            source_title[..idx].trim()
        } else {
            source_title.trim()
        };
        if base.is_empty() {
            "Edited Branch".to_owned()
        } else {
            format!("{base} (edited)")
        }
    }
}

// Keep the reservation through cancellation until the task has unwound.
fn reserve_session(
    state: &AppState,
    project: &ProjectEntry,
    sid: SessionId,
) -> Result<CancellationToken, (u16, String)> {
    let mut turns = lock(&project.active_turns);
    let std::collections::hash_map::Entry::Vacant(slot) = turns.entry(sid) else {
        return Err((
            409,
            "a turn is already running in this chat; wait for it to finish or stop it first"
                .to_owned(),
        ));
    };
    let token = state.cancel.child_token();
    slot.insert(token.clone());
    Ok(token)
}

async fn spawn_session_turn(
    state: &AppState,
    project: Arc<ProjectEntry>,
    sid: SessionId,
    prompt: String,
    images: Vec<ImageAttachment>,
) -> Result<(), (u16, String)> {
    let turn_cancel = reserve_session(state, &project, sid)?;
    let guard = TurnGuard::new(Arc::clone(&project), Arc::clone(&state.projects), sid);
    let _ = project.kernel.set_session_archived(sid, false).await;
    let (approval_tx, mut approval_rx) = mpsc::channel::<ApprovalRequest>(16);
    let proj_for_approvals = Arc::clone(&project);
    let pm_for_approvals = Arc::clone(&state.projects);
    tokio::spawn(async move {
        while let Some(mut req) = approval_rx.recv().await {
            // A worker can time out while the parent continues. Retire its
            // prompt immediately, independently of the parent turn's cleanup.
            let (reply, decision) = epicradle_runtime::ApprovalReplyTx::channel();
            let mut worker = std::mem::replace(&mut req.reply, reply);
            // A question has its own reply channel. It is swapped the same way, so the answer
            // reaches the turn and the prompt goes away if the turn does.
            let mut question_worker = None;
            let mut answer = None;
            if let Some(question) = req.question.as_mut() {
                let (reply, receiver) = tokio::sync::oneshot::channel();
                question_worker = Some(std::mem::replace(&mut question.reply, reply));
                answer = Some(receiver);
            }
            let pending = PendingWebApproval::from_request(req);
            let call_id = pending.view.call_id.clone();
            let view = pending.view.clone();
            lock(&proj_for_approvals.pending_approvals).insert(call_id.clone(), pending);
            pm_for_approvals.broadcast(WebBroadcastEvent::ApprovalRequested {
                project_id: proj_for_approvals.id.clone(),
                approval: view,
            });
            let project = Arc::clone(&proj_for_approvals);
            let projects = Arc::clone(&pm_for_approvals);
            tokio::spawn(async move {
                // A question is forwarded on its own, so an answer cannot lose a race with the
                // approval channel closing. The prompt goes away when the turn stops asking.
                if let (Some(receiver), Some(sender)) = (answer, question_worker) {
                    tokio::select! {
                        value = receiver => {
                            let _ = sender.send(value.unwrap_or(QuestionReply::Unavailable));
                        }
                        () = worker.closed() => {
                            if lock(&project.pending_approvals).remove(&call_id).is_some() {
                                projects.broadcast(WebBroadcastEvent::ApprovalResolved {
                                    project_id: project.id.clone(), call_id, decision: "declined".to_owned(),
                                });
                            }
                        }
                    }
                    return;
                }
                tokio::select! {
                    value = decision => {
                        let _ = worker.send_answer(
                            value.unwrap_or_else(|_| ApprovalDecision::Deny.into()),
                        );
                    }
                    () = worker.closed() => {
                        if lock(&project.pending_approvals).remove(&call_id).is_some() {
                            projects.broadcast(WebBroadcastEvent::ApprovalResolved {
                                project_id: project.id.clone(), call_id, decision: "deny".to_owned(),
                            });
                        }
                    }
                }
            });
        }
    });

    tokio::spawn(async move {
        let outcome = guard
            .project
            .kernel
            .submit_turn_with_options(
                sid,
                prompt,
                TurnOptions {
                    images,
                    response_schema: None,
                },
                turn_cancel,
                Some(approval_tx),
            )
            .await;
        match outcome {
            Ok(reason) => guard.finish(format!("{reason:?}"), None),
            Err(err) => {
                tracing::error!(
                    project_id = %guard.project.id,
                    session_id = %sid,
                    error = %err,
                    "web turn failed"
                );
                guard.finish("error".to_owned(), Some(turn_error_message(&err)));
            }
        }
    });
    Ok(())
}

/// Owns one running turn's bookkeeping: the `active_turns` reservation and the session's pending
/// approvals. Dropping it, including while a panic unwinds, always releases both so a crashed
/// turn cannot leave the session answering `409` forever.
struct TurnGuard {
    project: Arc<ProjectEntry>,
    projects: Arc<ProjectManager>,
    sid: SessionId,
    finished: bool,
}

impl TurnGuard {
    fn new(project: Arc<ProjectEntry>, projects: Arc<ProjectManager>, sid: SessionId) -> Self {
        Self {
            project,
            projects,
            sid,
            finished: false,
        }
    }

    fn release(&self) {
        lock(&self.project.active_turns).remove(&self.sid);
        let expired: Vec<(String, PendingWebApproval)> = {
            let mut approvals = lock(&self.project.pending_approvals);
            let ids: Vec<String> = approvals
                .iter()
                .filter(|(_, p)| p.view.session_id == self.sid)
                .map(|(k, _)| k.clone())
                .collect();
            ids.into_iter()
                .filter_map(|k| approvals.remove(&k).map(|p| (k, p)))
                .collect()
        };
        for (call_id, p) in expired {
            let _ = p.reply.send(ApprovalDecision::Deny);
            self.projects
                .broadcast(WebBroadcastEvent::ApprovalResolved {
                    project_id: self.project.id.clone(),
                    call_id,
                    decision: "deny".to_owned(),
                });
        }
    }

    fn broadcast_finished(&self, finish_reason: String, error: Option<String>) {
        self.projects.broadcast(WebBroadcastEvent::TurnFinished {
            project_id: self.project.id.clone(),
            session_id: self.sid,
            finish_reason,
            error,
        });
    }

    fn finish(mut self, finish_reason: String, error: Option<String>) {
        self.finished = true;
        self.release();
        self.broadcast_finished(finish_reason, error);
    }
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        self.release();
        let message = if std::thread::panicking() {
            turn_error_message(&"the turn task panicked")
        } else {
            turn_error_message(&"the turn task ended without a result")
        };
        self.broadcast_finished("error".to_owned(), Some(message));
    }
}

fn attention_rank(a: AttentionLevel) -> u8 {
    match a {
        AttentionLevel::Urgent => 0,
        AttentionLevel::ActionRequired => 1,
        AttentionLevel::Digest => 2,
        AttentionLevel::Silent => 3,
    }
}

fn sort_cards_urgent_first(cards: &mut [ActionCard]) {
    cards.sort_by_key(|c| (attention_rank(c.attention), Reverse(c.created_at)));
}

/// Adds each chat's own count to its parent and root chats, so a chat shows what its workers wait on.
fn roll_up_counts(
    board: &[SessionBoardItem],
    own_counts: &HashMap<SessionId, usize>,
) -> HashMap<SessionId, usize> {
    let mut rollup: HashMap<SessionId, usize> = HashMap::new();
    for item in board {
        let own = own_counts.get(&item.session.id).copied().unwrap_or(0);
        if own > 0 {
            if let Some(parent) = item.session.parent_session_id {
                *rollup.entry(parent).or_insert(0) += own;
            }
            if let Some(root) = item.session.root_session_id
                && Some(root) != item.session.parent_session_id
            {
                *rollup.entry(root).or_insert(0) += own;
            }
        }
    }
    rollup
}

async fn build_project_session_board(project: &ProjectEntry) -> Vec<SessionBoardItem> {
    let mut board = project.kernel.session_board().await.unwrap_or_default();
    // Approvals and questions from the model wait in the same list. A chat that waits on an
    // approval needs approval. One that only waits on a question needs input.
    let mut approval_counts: HashMap<SessionId, usize> = HashMap::new();
    let mut question_counts: HashMap<SessionId, usize> = HashMap::new();
    for ap in &project.pending_approval_views() {
        let counts = if ap.question.is_some() {
            &mut question_counts
        } else {
            &mut approval_counts
        };
        *counts.entry(ap.session_id).or_insert(0) += 1;
    }

    let rollup_approvals = roll_up_counts(&board, &approval_counts);
    let rollup_questions = roll_up_counts(&board, &question_counts);

    let web_active: Vec<SessionId> = lock(&project.active_turns).keys().copied().collect();

    for item in &mut board {
        let id = item.session.id;
        let total_ap = approval_counts.get(&id).copied().unwrap_or(0)
            + rollup_approvals.get(&id).copied().unwrap_or(0);
        let total_questions = question_counts.get(&id).copied().unwrap_or(0)
            + rollup_questions.get(&id).copied().unwrap_or(0);
        if total_ap > 0 {
            item.pending_approvals = total_ap;
            if item.session.archived_at.is_none() {
                item.state = SessionActivityState::NeedsApproval;
            }
        } else if total_questions > 0 && item.session.archived_at.is_none() {
            item.pending_cards += total_questions;
            item.state = SessionActivityState::NeedsInput;
        } else if item.state == SessionActivityState::Ready && web_active.contains(&id) {
            item.state = SessionActivityState::Working;
        }
    }

    board
}

async fn build_settings_response(state: &AppState) -> HttpResponse {
    let Some(proj) = state.projects.resolve(None) else {
        return HttpResponse::error_json(404, "no active project available");
    };
    let config_path = state
        .data_dir
        .as_deref()
        .map(EpiCradleSettings::global_path);
    let load_path = config_path.clone();
    let mut settings = match blocking(move || {
        load_path
            .as_deref()
            .and_then(|p| EpiCradleSettings::load_file(p).ok())
            .unwrap_or_default()
    })
    .await
    {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let active_classes = proj.kernel.model_classes();
    if settings.model_classes.is_empty() && !active_classes.is_empty() {
        settings.model_classes = active_classes.clone();
    }
    let providers = proj.kernel.available_providers();
    let models = proj.kernel.discover_models().await;
    HttpResponse::json(
        200,
        &serde_json::json!({
            "home_dir": state.data_dir.as_ref().map(|p| p.display().to_string()),
            "config_path": config_path.as_ref().map(|p| p.display().to_string()),
            "can_save": state.data_dir.is_some(),
            "settings": settings,
            "active_model_classes": active_classes,
            "default_model": proj.kernel.model_name(),
            "max_steps": proj.kernel.max_steps(),
            "providers": providers,
            "models": models,
        }),
    )
}

/// Default and maximum events returned per `GET /api/sessions/{id}/events` page.
const EVENT_PAGE_DEFAULT: usize = 2000;
const EVENT_PAGE_MAX: usize = 5000;

/// Paging window for a session's event list: events with `seq > after`, then `offset` skipped,
/// then at most `limit` returned.
#[derive(Debug, Clone, Copy)]
struct EventPage {
    after: Option<u64>,
    offset: usize,
    limit: usize,
}

impl EventPage {
    fn from_query(query: &str) -> Self {
        let num = |key: &str| query_param(query, key).and_then(|v| v.trim().parse::<u64>().ok());
        Self {
            after: num("after"),
            offset: num("offset").map_or(0, |n| usize::try_from(n).unwrap_or(usize::MAX)),
            limit: num("limit")
                .map_or(EVENT_PAGE_DEFAULT, |n| {
                    usize::try_from(n).unwrap_or(EVENT_PAGE_MAX)
                })
                .clamp(1, EVENT_PAGE_MAX),
        }
    }

    /// Returns the page and whether more events follow it.
    fn apply(&self, events: Vec<EventEnvelope>) -> (Vec<EventEnvelope>, bool) {
        let mut rest = events
            .into_iter()
            .filter(|e| self.after.is_none_or(|a| e.seq > a))
            .skip(self.offset);
        let page: Vec<EventEnvelope> = rest.by_ref().take(self.limit).collect();
        let has_more = rest.next().is_some();
        (page, has_more)
    }
}

/// Runs blocking work (file I/O, git, keychain, kernel boot) off the async workers.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, HttpResponse> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| internal_error("blocking task failed", &e))
}

/// Guards read-modify-write of the global settings and credentials files.
static CONFIG_WRITE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn update_settings_response(state: &AppState, raw_body: &[u8]) -> HttpResponse {
    let body: UpdateSettingsBody = match serde_json::from_slice(raw_body) {
        Ok(v) => v,
        Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
    };
    if let Some(b) = body.budget_usd
        && (!b.is_finite() || b < 0.0)
    {
        return HttpResponse::error_json(400, "`budget_usd` must be a finite non-negative number");
    }
    if body.max_steps == Some(0) {
        return HttpResponse::error_json(400, "`max_steps` must be a whole number of at least 1");
    }
    if let Some(ref theme) = body.theme
        && !theme.trim().is_empty()
        && epicradle_types::normalize_theme_key(theme).is_none()
    {
        return HttpResponse::error_json(
            400,
            &format!(
                "`theme` must be one of: {}",
                epicradle_types::theme_keys_list()
            ),
        );
    }

    // Serialize read-modify-write so two concurrent saves cannot drop each other's change.
    let _config_guard = CONFIG_WRITE_LOCK.lock().await;
    let config_path = state
        .data_dir
        .as_deref()
        .map(EpiCradleSettings::global_path);
    let load_path = config_path.clone();
    let loaded =
        match blocking(move || load_path.as_deref().map(EpiCradleSettings::load_file)).await {
            Ok(l) => l,
            Err(resp) => return resp,
        };
    let mut settings = match loaded {
        Some(Ok(loaded)) => loaded,
        // A config that exists but does not parse must not be overwritten with defaults,
        // which would silently drop its policy bundle, budget and endpoints.
        Some(Err(err)) => return internal_error("loading settings", &err),
        None => EpiCradleSettings::default(),
    };

    if let Some(m) = body.model {
        let trimmed = m.trim();
        settings.model = (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }
    if let Some(mut mc) = body.model_classes {
        mc.normalize();
        settings.model_classes = mc;
    }
    if let Some(mut pe) = body.providers {
        // Named providers may reference process environment variables. Only the global file defines them.
        pe.custom.clone_from(&settings.providers.custom);
        pe.normalize_empty();
        if let Err(err) = epicradle_runtime::connectllm_provider::validate_provider_endpoints(&pe) {
            return HttpResponse::error_json(400, &err.to_string());
        }
        settings.providers = pe;
    }
    if body.budget_usd.is_some() {
        settings.budget_usd = body.budget_usd;
    }
    let body_max_steps = body.max_steps;
    if body.max_steps.is_some() {
        settings.max_steps = body.max_steps;
    }
    if body.auto_approve.is_some() {
        settings.auto_approve = body.auto_approve;
    }
    if let Some(theme) = body.theme {
        // Already validated above: empty clears the setting, anything else is a known theme.
        settings.theme = epicradle_types::normalize_theme_key(&theme).map(str::to_owned);
    }

    if let Some(path) = config_path.clone() {
        let to_save = settings.clone();
        match blocking(move || to_save.save(&path)).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => return internal_error("saving settings", &err),
            Err(resp) => return resp,
        }
    }

    if let Some(default_proj) = state.projects.resolve(None)
        && let Err(err) = default_proj
            .kernel
            .reconfigure_providers(settings.providers.clone())
    {
        return runtime_err_response(&err);
    }

    for entry in state.projects.all_entries() {
        let _ = entry
            .kernel
            .set_model_classes(settings.model_classes.clone());
        if let Some(steps) = body_max_steps {
            entry.kernel.set_max_steps(steps as usize);
        }
    }
    state.bots.reconfigure_providers(settings.providers.clone());
    state.bots.set_model_classes(settings.model_classes.clone());

    build_settings_response(state).await
}

async fn update_credentials_response(state: &AppState, raw_body: &[u8]) -> HttpResponse {
    let body: SaveCredentialBody = match serde_json::from_slice(raw_body) {
        Ok(v) => v,
        Err(e) => return HttpResponse::error_json(400, &format!("invalid JSON: {e}")),
    };
    let provider = body.provider.trim().to_ascii_lowercase();
    if !matches!(
        provider.as_str(),
        "anthropic"
            | "openai"
            | "openai-chat"
            | "openai-responses"
            | "gemini"
            | "bedrock"
            | "vertex"
            | "groq"
            | "deepseek"
            | "together"
            | "fireworks"
            | "xai"
    ) {
        return HttpResponse::error_json(
            400,
            &format!("provider `{provider}` does not accept an API key"),
        );
    }

    let Some(ref data_dir) = state.data_dir else {
        return HttpResponse::error_json(
            400,
            "persistent credential storage requires a configured epiCradle home directory",
        );
    };

    let _config_guard = CONFIG_WRITE_LOCK.lock().await;
    let cred_path = EpiCradleCredentials::path(data_dir);
    let trimmed_key = body.api_key.trim().to_owned();
    // The keychain and credential file are blocking calls.
    let saved = {
        let provider = provider.clone();
        let key = (!trimmed_key.is_empty()).then(|| trimmed_key.clone());
        blocking(move || {
            let mut creds = EpiCradleCredentials::load_secure(&cred_path)?;
            let account = epicradle_runtime::connectllm_provider::key_account(&provider);
            creds.set(account, key);
            let backend = creds.save_secure(&cred_path)?;
            Ok::<_, String>((creds, backend))
        })
        .await
    };
    let (creds, storage_backend) = match saved {
        Ok(Ok(pair)) => pair,
        Ok(Err(err)) => return internal_error("saving credentials", &err),
        Err(resp) => return resp,
    };

    for entry in state.projects.all_entries() {
        if let Err(err) = entry.kernel.reconfigure_credentials(creds.clone()) {
            return runtime_err_response(&err);
        }
    }
    state.bots.reconfigure_credentials(creds);

    let Some(default_proj) = state.projects.resolve(None) else {
        return HttpResponse::error_json(404, "no active project available");
    };
    let providers = default_proj.kernel.available_providers();
    let discovery = default_proj
        .kernel
        .discover_models_for_provider(provider.clone())
        .await;
    HttpResponse::json(
        200,
        &serde_json::json!({
            "saved": true,
            "provider": provider,
            "cleared": trimmed_key.is_empty(),
            "storage_backend": storage_backend,
            "providers": providers,
            "models": discovery.models,
            "error": discovery.error,
        }),
    )
}

fn sniff_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some("image/png");
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

fn created<T: Serialize>(result: Result<T, RuntimeError>) -> HttpResponse {
    match result {
        Ok(record) => HttpResponse::json(201, &record),
        Err(err) => runtime_err_response(&err),
    }
}

fn runtime_err_response(err: &RuntimeError) -> HttpResponse {
    let msg = err.to_string();
    let status = match err {
        RuntimeError::PolicyDenied(_) => 403,
        RuntimeError::InvalidInput(_) | RuntimeError::PathEscape(_) => 400,
        // The model, not this server, failed: the person needs the reason, so it must not
        // be replaced by an error id the way a 5xx is.
        RuntimeError::Planning(_) | RuntimeError::ProviderCall(_) => 424,
        _ if msg.to_ascii_lowercase().contains("not found") => 404,
        _ => 500,
    };
    HttpResponse::error_json(status, &msg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use epicradle_runtime::{KernelConfig, KernelService, LocalKernel, MockProvider, ToolRegistry};
    use epicradle_storage::{CasStore, EventStore};
    use epicradle_types::BudgetLimits;

    fn manager() -> (tempfile::TempDir, Arc<ProjectManager>) {
        let dir = tempfile::tempdir().unwrap();
        let kernel: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
            KernelConfig {
                workspace: dir.path().to_path_buf(),
                budget_limits: BudgetLimits::default(),
                approval_mode: ApprovalMode::AskAllMutating,
                max_tokens: 256,
            },
            EventStore::open_in_memory().unwrap(),
            CasStore::open(dir.path().join(".cas")).unwrap(),
            Arc::new(MockProvider::scripted(vec![])),
            ToolRegistry::with_builtins(),
            epicradle_harness::load_workspace_harness(dir.path()).unwrap(),
        ));
        let pm = ProjectManager::new(
            kernel,
            Some(dir.path()),
            None,
            None,
            &[],
            CancellationToken::new(),
        );
        (dir, Arc::new(pm))
    }

    #[tokio::test]
    async fn a_panicking_turn_releases_its_session_reservation() {
        let (_dir, pm) = manager();
        let project = pm.resolve(None).unwrap();
        let sid = SessionId::new();
        lock(&project.active_turns).insert(sid, CancellationToken::new());
        let mut events = pm.subscribe();

        let guard = TurnGuard::new(Arc::clone(&project), Arc::clone(&pm), sid);
        let crashed = std::thread::spawn(move || {
            let _held = guard;
            panic!("turn blew up");
        })
        .join();
        assert!(crashed.is_err());
        assert!(lock(&project.active_turns).is_empty());

        // Observers hear that the turn ended in an error, with no internal detail.
        let WebBroadcastEvent::TurnFinished {
            finish_reason,
            error,
            ..
        } = events.recv().await.unwrap()
        else {
            panic!("expected TurnFinished");
        };
        assert_eq!(finish_reason, "error");
        assert!(!error.unwrap().contains("blew up"));
    }

    #[tokio::test]
    async fn a_finished_turn_releases_once_and_reports_its_reason() {
        let (_dir, pm) = manager();
        let project = pm.resolve(None).unwrap();
        let sid = SessionId::new();
        lock(&project.active_turns).insert(sid, CancellationToken::new());
        let mut events = pm.subscribe();
        TurnGuard::new(Arc::clone(&project), Arc::clone(&pm), sid).finish("Stop".to_owned(), None);
        assert!(lock(&project.active_turns).is_empty());
        let WebBroadcastEvent::TurnFinished { finish_reason, .. } = events.recv().await.unwrap()
        else {
            panic!("expected TurnFinished");
        };
        assert_eq!(finish_reason, "Stop");
        assert!(events.try_recv().is_err(), "no second event from Drop");
    }
}
