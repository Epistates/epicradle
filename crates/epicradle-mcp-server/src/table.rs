//! The tool table: every MCP tool epiCradle offers, its risk class, its JSON schema and where it goes.
//!
//! Tools are data, not code. A row is `(name, risk, route, description, schema)`; most routes are a
//! daemon method (`session/list`), a few are answered by a local handler. The risk class is part
//! of the row, so a tool cannot be added without deciding who may call it, and the authorization
//! check reads the same row that generates the listing.
//!
//! Schemas declare every argument and set `additionalProperties: false`. The dispatcher validates
//! arguments against them before the handler runs, and only declared keys are ever forwarded, so a
//! client cannot smuggle a daemon parameter (`granted_by`, `human_approved`, `apply`) that the table
//! does not offer. Where the daemon takes such a field, the server sets it itself ([`Fixup`]).

use serde_json::{Value, json};

use crate::caps::Risk;

/// A tool answered by this crate instead of one daemon method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Local {
    /// Who the calling client is and what it may do.
    Whoami,
    /// Model, approval mode, trust, policy and MCP summary.
    Status,
    /// Events of a session, paged and filtered.
    SessionEvents,
    /// Running turn, last finish and pending approvals of a session.
    SessionStatus,
    /// Diffs the tools produced in a session.
    SessionDiffs,
    /// The model's latest checklist.
    SessionChecklist,
    /// Open approval requests and questions.
    ApprovalsPending,
    /// Context x-ray: what is in the prompt.
    ContextXray,
    /// Skills the harness found.
    SkillsList,
    /// One skill's instructions.
    SkillRead,
    /// The tools the model can call.
    ToolsCatalog,
    /// Effective configuration.
    ConfigGet,
    /// Change one configuration key.
    ConfigSet,
    /// Start a turn in a session.
    SessionPrompt,
    /// Registered MCP clients of this server.
    McpClients,
    /// Revoke one MCP client.
    McpClientRevoke,
    /// This server's audit list.
    McpAudit,
}

/// Where a tool goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// One daemon JSON-RPC method.
    Rpc(&'static str),
    /// A local handler.
    Local(Local),
}

/// A parameter the server sets itself, after the client's arguments are checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fixup {
    /// Nothing to set.
    None,
    /// `human_approved = false`: an agent can never claim a human approved a memory fact.
    NotHumanApproved,
    /// `granted_by = "mcp:<client>"`.
    GrantedBy,
    /// `approved_by = "mcp:<client>"`.
    ApprovedBy,
    /// `resolved_by = "mcp:<client>"`.
    ResolvedBy,
    /// `apply = false`: propose a harness change, never write it.
    ProposeOnly,
}

/// One row of the table.
#[derive(Debug, Clone)]
pub struct ToolSpec {
    /// Tool name (`snake_case`).
    pub name: &'static str,
    /// What the tool does.
    pub description: &'static str,
    /// Who may call it.
    pub risk: Risk,
    /// Where it goes.
    pub route: Route,
    /// JSON Schema of the arguments.
    pub schema: Value,
    /// Parameters the server sets.
    pub fixup: Fixup,
    /// The client's text reaches a chat's model-visible state through this tool, so the chat is
    /// marked untrusted first (for clients with `taint_sessions`), as `session_prompt` does.
    pub taints: bool,
}

fn s(desc: &str) -> Value {
    json!({ "type": "string", "description": desc })
}
fn i(desc: &str) -> Value {
    json!({ "type": "integer", "minimum": 0, "description": desc })
}
fn b(desc: &str) -> Value {
    json!({ "type": "boolean", "description": desc })
}
fn o(desc: &str) -> Value {
    json!({ "type": "object", "description": desc })
}
fn strings(desc: &str) -> Value {
    json!({ "type": "array", "items": { "type": "string" }, "description": desc })
}
fn sid() -> Value {
    s("Session id (a ULID from session_list or session_create).")
}

fn schema(props: Vec<(&str, Value)>, required: &[&str]) -> Value {
    let mut map = serde_json::Map::new();
    for (k, v) in props {
        map.insert(k.to_owned(), v);
    }
    json!({
        "type": "object",
        "properties": map,
        "required": required,
        "additionalProperties": false,
    })
}

fn row(
    name: &'static str,
    risk: Risk,
    route: Route,
    description: &'static str,
    props: Vec<(&str, Value)>,
    required: &[&str],
) -> ToolSpec {
    ToolSpec {
        name,
        description,
        risk,
        route,
        schema: schema(props, required),
        fixup: Fixup::None,
        taints: false,
    }
}

/// Tools that carry the client's own text into a chat the model reads (besides `session_prompt`,
/// which does its own tainting). Each takes a `session_id`; the chat is marked untrusted first.
const TAINTING: &[&str] = &[
    "session_queue_message",
    "session_write_handoff",
    "session_restore_handoff",
    "session_delegate",
    "session_answer",
    "swarm_plan",
    "swarm_run",
    "memory_record",
    "card_create",
    "artifact_publish",
];

fn with_fixup(mut spec: ToolSpec, fixup: Fixup) -> ToolSpec {
    spec.fixup = fixup;
    spec
}

use Risk::{Admin, Approve, Drive, Read};

/// Builds the table. Order is the listing order and is stable.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn tool_table() -> Vec<ToolSpec> {
    let rpc = Route::Rpc;
    let local = Route::Local;
    let mut table = vec![
        // ---- who and what -------------------------------------------------------------------
        row(
            "whoami",
            Read,
            local(Local::Whoami),
            "Who you are to this server: client id, capability set, transport, and what each risk class lets you call.",
            vec![],
            &[],
        ),
        row(
            "epicradle_status",
            Read,
            local(Local::Status),
            "epiCradle's model, approval mode, workspace trust, policy posture and MCP summary.",
            vec![],
            &[],
        ),
        // ---- sessions (read) ----------------------------------------------------------------
        row(
            "session_list",
            Read,
            rpc("session/list"),
            "Recent chats, newest first.",
            vec![("limit", i("Most sessions to return (default 20)."))],
            &[],
        ),
        row(
            "session_search",
            Read,
            rpc("session/search"),
            "Full-text search over past chats.",
            vec![
                ("query", s("Words to look for.")),
                ("limit", i("Most hits (default 20).")),
            ],
            &["query"],
        ),
        row(
            "session_board",
            Read,
            rpc("session/board"),
            "Every chat with its state (working, needs approval, needs input, ready), active tool and pending counts.",
            vec![],
            &[],
        ),
        row(
            "session_history",
            Read,
            rpc("session/history"),
            "Chat history list for the workspace.",
            vec![],
            &[],
        ),
        row(
            "session_events",
            Read,
            local(Local::SessionEvents),
            "Events of one chat in order, paged. Use `after_seq` to continue and `kinds` to filter (for example approval_requested, tool_call_completed, assistant_message).",
            vec![
                ("session_id", sid()),
                ("after_seq", i("Only events after this sequence number.")),
                ("limit", i("Most events (default 100, at most 500).")),
                ("kinds", strings("Event type names to keep.")),
                (
                    "tail",
                    b("Return the newest `limit` matching events instead of the oldest."),
                ),
            ],
            &["session_id"],
        ),
        row(
            "session_status",
            Read,
            local(Local::SessionStatus),
            "Whether a turn is running in a chat, how the last turn started over MCP ended, token meter and pending approvals.",
            vec![("session_id", sid())],
            &["session_id"],
        ),
        row(
            "session_meter",
            Read,
            rpc("session/meter"),
            "Token, cost and context meter of a chat.",
            vec![("session_id", sid())],
            &["session_id"],
        ),
        row(
            "session_team",
            Read,
            rpc("session/team"),
            "Workers of a chat and what each is doing.",
            vec![("session_id", sid())],
            &["session_id"],
        ),
        row(
            "session_diffs",
            Read,
            local(Local::SessionDiffs),
            "Diffs the tools produced in a chat (file edits, patches), newest last.",
            vec![
                ("session_id", sid()),
                ("limit", i("Most diffs (default 20).")),
            ],
            &["session_id"],
        ),
        row(
            "session_checklist",
            Read,
            local(Local::SessionChecklist),
            "The model's latest checklist for a chat.",
            vec![("session_id", sid())],
            &["session_id"],
        ),
        row(
            "session_handoffs",
            Read,
            rpc("session/list_handoffs"),
            "Saved handoff notes for a chat.",
            vec![("session_id", sid())],
            &["session_id"],
        ),
        row(
            "session_telemetry",
            Read,
            rpc("session/telemetry"),
            "OTLP/JSON GenAI telemetry export of a chat.",
            vec![("session_id", sid())],
            &["session_id"],
        ),
        row(
            "checkpoints_list",
            Read,
            rpc("checkpoints/list"),
            "Checkpoints (rewind points) of a chat.",
            vec![("session_id", sid())],
            &["session_id"],
        ),
        row(
            "checkpoints_preview",
            Read,
            rpc("checkpoints/preview"),
            "What rewinding a chat to a sequence number would change, without doing it.",
            vec![
                ("session_id", sid()),
                ("at_seq", i("Sequence number to rewind to.")),
            ],
            &["session_id", "at_seq"],
        ),
        // ---- approvals and policy (read) -----------------------------------------------------
        row(
            "approvals_pending",
            Read,
            local(Local::ApprovalsPending),
            "Open approval requests and questions waiting for a human (tool, reason, risk, intent, call id). Listing never approves anything.",
            vec![(
                "session_id",
                s("Limit to one chat. Without it, every chat that needs approval."),
            )],
            &[],
        ),
        row(
            "policy_snapshot",
            Read,
            rpc("policy/snapshot"),
            "Policy posture: workspace trust, approval mode, policy bundle, recent decisions.",
            vec![],
            &[],
        ),
        row(
            "policy_grants",
            Read,
            rpc("policy/grants"),
            "Approvals and folder/command grants a chat holds, including its workers'.",
            vec![("session_id", sid())],
            &["session_id"],
        ),
        // ---- config, catalog, skills, x-ray ---------------------------------------------------
        row(
            "config_get",
            Read,
            local(Local::ConfigGet),
            "Effective configuration (global layered with the workspace's safe keys). Credentials are never included.",
            vec![],
            &[],
        ),
        row(
            "tools_catalog",
            Read,
            local(Local::ToolsCatalog),
            "The tools the model can call: name, description, schema, read-only flag.",
            vec![("name", s("One tool's name for its full schema."))],
            &[],
        ),
        row(
            "skills_list",
            Read,
            local(Local::SkillsList),
            "Skills and subagents the harness loaded.",
            vec![],
            &[],
        ),
        row(
            "skill_read",
            Read,
            local(Local::SkillRead),
            "A skill's SKILL.md or a subagent's AGENT.md.",
            vec![("name", s("Skill or subagent name."))],
            &["name"],
        ),
        row(
            "context_xray",
            Read,
            local(Local::ContextXray),
            "Context x-ray: the cached prefix hash, always-on size against its cap, skills, subagents, scripts, hooks and where each file came from.",
            vec![("session_id", s("Add this chat's token meter."))],
            &[],
        ),
        row(
            "codeintel_diagnostics",
            Read,
            rpc("codeintel/diagnostics"),
            "Compiler diagnostics for the workspace.",
            vec![],
            &[],
        ),
        row(
            "swarm_snapshot",
            Read,
            rpc("swarm/snapshot"),
            "The current swarm DAG and node states.",
            vec![],
            &[],
        ),
        // ---- crew, memory, artifacts, cards, missions, schedules (read) -----------------------
        row(
            "crewmate_list",
            Read,
            rpc("crewmate/list"),
            "Crewmates.",
            vec![("status", s("Filter by status."))],
            &[],
        ),
        row(
            "crewmate_get",
            Read,
            rpc("crewmate/get"),
            "One crewmate.",
            vec![("slug_or_id", s("Slug or id."))],
            &["slug_or_id"],
        ),
        row(
            "memory_list",
            Read,
            rpc("memory/list"),
            "Remembered facts.",
            vec![
                ("crewmate_id", s("Owner.")),
                ("status", s("Filter by status.")),
                ("check_staleness", b("Mark facts whose files changed.")),
            ],
            &[],
        ),
        row(
            "artifact_list",
            Read,
            rpc("artifact/list"),
            "Published artifacts.",
            vec![
                ("slug", s("Filter by slug.")),
                ("limit", i("Most artifacts.")),
            ],
            &[],
        ),
        row(
            "artifact_read",
            Read,
            rpc("artifact/read"),
            "One artifact's record and bytes.",
            vec![("id_or_slug", s("Artifact id or slug."))],
            &["id_or_slug"],
        ),
        row(
            "card_list",
            Read,
            rpc("card/list"),
            "Action cards (decisions waiting for a human).",
            vec![
                ("status", s("Filter by status.")),
                ("limit", i("Most cards.")),
            ],
            &[],
        ),
        row(
            "mission_list",
            Read,
            rpc("mission/list"),
            "Missions.",
            vec![
                ("status", s("Filter by status.")),
                ("limit", i("Most missions.")),
            ],
            &[],
        ),
        row(
            "mission_get",
            Read,
            rpc("mission/get"),
            "One mission.",
            vec![("slug_or_id", s("Slug or id."))],
            &["slug_or_id"],
        ),
        row(
            "schedule_list",
            Read,
            rpc("schedule/list"),
            "Schedules and triggers.",
            vec![("status", s("Filter by status."))],
            &[],
        ),
        row(
            "schedule_runs",
            Read,
            rpc("schedule/runs"),
            "Recent runs of a schedule.",
            vec![("slug_or_id", s("Slug or id.")), ("limit", i("Most runs."))],
            &["slug_or_id"],
        ),
        row(
            "deploy_list",
            Read,
            rpc("deploy/list"),
            "Deployments.",
            vec![("status", s("Filter by status."))],
            &[],
        ),
        // ---- MCP client side (read) ------------------------------------------------------------
        row(
            "mcp_servers",
            Read,
            rpc("mcp/list"),
            "External MCP servers epiCradle uses: status, transport, last error, latency, tool/resource/prompt counts. Secrets are redacted.",
            vec![],
            &[],
        ),
        row(
            "mcp_server_tools",
            Read,
            rpc("mcp/tools"),
            "Tools of one connected external MCP server, with schemas.",
            vec![("server", s("Server name."))],
            &["server"],
        ),
        row(
            "mcp_server_resources",
            Read,
            rpc("mcp/resources"),
            "Resources of one external MCP server.",
            vec![("server", s("Server name."))],
            &["server"],
        ),
        row(
            "mcp_server_prompts",
            Read,
            rpc("mcp/prompts"),
            "Prompts of one external MCP server.",
            vec![("server", s("Server name."))],
            &["server"],
        ),
        row(
            "mcp_calls",
            Read,
            rpc("mcp/calls"),
            "Bounded log of calls epiCradle made to external MCP servers (server, tool, duration, ok, size). No arguments or results.",
            vec![
                ("server", s("Only this server.")),
                ("limit", i("Most entries (default 100).")),
            ],
            &[],
        ),
        // ---- drive ------------------------------------------------------------------------------
        row(
            "session_create",
            Drive,
            rpc("session/create"),
            "Start a new chat.",
            vec![("title", s("Chat title."))],
            &[],
        ),
        row(
            "session_prompt",
            Drive,
            local(Local::SessionPrompt),
            "Send a prompt to a chat. The turn runs in the background under epiCradle's normal policy: tools that need approval wait for a human. Returns at once, or waits up to `wait_secs` for the turn to end. Follow with session_status and session_events.",
            vec![
                ("session_id", sid()),
                ("prompt", s("What to ask epiCradle to do.")),
                (
                    "wait_secs",
                    i("Wait this long (at most 300) for the turn to finish. Default 0."),
                ),
            ],
            &["session_id", "prompt"],
        ),
        row(
            "session_cancel",
            Drive,
            rpc("session/cancel"),
            "Stop the running turn of a chat.",
            vec![("session_id", sid())],
            &["session_id"],
        ),
        row(
            "session_cancel_workers",
            Drive,
            rpc("session/cancel_workers"),
            "Stop the running workers of a chat.",
            vec![("session_id", sid())],
            &["session_id"],
        ),
        row(
            "session_queue_message",
            Drive,
            rpc("session/queue_message"),
            "Hold a message for the running turn to read before its next model request.",
            vec![("session_id", sid()), ("text", s("The message."))],
            &["session_id", "text"],
        ),
        row(
            "session_unqueue_message",
            Drive,
            rpc("session/unqueue_message"),
            "Take back a queued message.",
            vec![
                ("session_id", sid()),
                ("id", i("Id returned by session_queue_message.")),
            ],
            &["session_id", "id"],
        ),
        row(
            "session_fork",
            Drive,
            rpc("session/fork"),
            "Branch a chat from a point in its history.",
            vec![
                ("session_id", sid()),
                ("at_seq", i("Sequence number to branch at.")),
            ],
            &["session_id", "at_seq"],
        ),
        row(
            "session_compact",
            Drive,
            rpc("session/compact"),
            "Fold older turns of a chat into a summary (the raw events stay).",
            vec![("session_id", sid())],
            &["session_id"],
        ),
        row(
            "session_reflect",
            Drive,
            rpc("session/reflect"),
            "Extract lessons from a chat.",
            vec![("session_id", sid())],
            &["session_id"],
        ),
        row(
            "session_delegate",
            Drive,
            rpc("session/delegate"),
            "Run an isolated subagent from `.epicradle/sub_agents/` and record its summary.",
            vec![
                ("session_id", sid()),
                ("agent_name", s("Subagent folder name or `default`.")),
                ("task", s("The task.")),
            ],
            &["session_id", "agent_name", "task"],
        ),
        row(
            "session_write_handoff",
            Drive,
            rpc("session/write_handoff"),
            "Write the chat's handoff note.",
            vec![("session_id", sid())],
            &["session_id"],
        ),
        row(
            "session_restore_handoff",
            Drive,
            rpc("session/restore_handoff"),
            "Load a handoff note into a chat.",
            vec![("session_id", sid()), ("pick", s("Which handoff."))],
            &["session_id"],
        ),
        row(
            "session_answer",
            Drive,
            rpc("session/answer"),
            "Answer a question the model asked the user (not an approval).",
            vec![
                ("call_id", s("Call id from approvals_pending.")),
                ("session_id", sid()),
                ("reply", o("The answer, as the question's options define.")),
            ],
            &["call_id", "reply"],
        ),
        row(
            "checkpoints_capture",
            Drive,
            rpc("checkpoints/capture"),
            "Capture a checkpoint of a chat and the workspace tree.",
            vec![("session_id", sid()), ("label", s("Label."))],
            &["session_id"],
        ),
        row(
            "swarm_plan",
            Drive,
            rpc("swarm/plan"),
            "Plan a swarm DAG for a goal.",
            vec![("session_id", sid()), ("goal", s("The goal."))],
            &["session_id", "goal"],
        ),
        row(
            "swarm_run",
            Drive,
            rpc("swarm/run"),
            "Run a planned swarm DAG with parallel workers.",
            vec![
                ("session_id", sid()),
                ("dag", o("The DAG from swarm_plan.")),
                ("max_concurrency", i("Parallel workers.")),
                ("isolated", b("Run each worker in its own git worktree.")),
            ],
            &["session_id", "dag"],
        ),
        with_fixup(
            row(
                "memory_record",
                Drive,
                rpc("memory/record"),
                "Record a fact. An agent can never mark a fact as human-approved; verified facts from a tainted chat are refused by policy.",
                vec![
                    ("session_id", sid()),
                    ("crewmate_id", s("Owner.")),
                    ("key", s("Fact key.")),
                    ("content", s("The fact.")),
                    ("tier", s("Tier.")),
                    ("linked_paths", strings("Files the fact depends on.")),
                ],
                &["session_id", "key", "content", "tier"],
            ),
            Fixup::NotHumanApproved,
        ),
        row(
            "artifact_publish",
            Drive,
            rpc("artifact/publish"),
            "Publish a versioned artifact.",
            vec![
                ("session_id", sid()),
                ("slug", s("Slug.")),
                ("title", s("Title.")),
                ("kind", s("Kind.")),
                ("media_type", s("MIME type.")),
                ("content_hex", s("Content, hex-encoded.")),
                ("crewmate_id", s("Owner.")),
            ],
            &[
                "session_id",
                "slug",
                "title",
                "kind",
                "media_type",
                "content_hex",
            ],
        ),
        row(
            "card_create",
            Drive,
            rpc("card/create"),
            "Raise an action card: a decision for a human.",
            vec![
                ("session_id", sid()),
                ("crewmate_id", s("Owner.")),
                ("kind", s("Kind.")),
                ("attention", s("Attention level.")),
                ("title", s("Title.")),
                ("summary", s("Summary.")),
                ("payload_json", s("JSON payload.")),
                ("options", o("Choices.")),
            ],
            &["session_id", "kind", "title", "summary"],
        ),
        row(
            "mission_run",
            Approve,
            rpc("mission/run"),
            "Run a mission: unattended model turns, so this is an approval-class tool.",
            vec![("slug_or_id", s("Slug or id."))],
            &["slug_or_id"],
        ),
        row(
            "schedule_tick",
            Approve,
            rpc("schedule/tick"),
            "Evaluate a schedule now. It can start unattended model turns, so this is an approval-class tool.",
            vec![
                ("slug_or_id", s("Slug or id.")),
                ("force", b("Run even if not due.")),
            ],
            &["slug_or_id"],
        ),
        row(
            "codeintel_refresh_map",
            Drive,
            rpc("codeintel/refresh_map"),
            "Rebuild the repo map.",
            vec![],
            &[],
        ),
        row(
            "harness_eval",
            Drive,
            rpc("harness/eval"),
            "Run the offline harness and security evaluation gates.",
            vec![],
            &[],
        ),
        // ---- admin ------------------------------------------------------------------------------
        row(
            "config_set",
            Admin,
            local(Local::ConfigSet),
            "Set one configuration key: model, provider, theme, raw, budget_usd, max_steps, orchestrator, coder, lite, reviewer. `auto_approve`, `policy_bundle` and provider URLs cannot be set over MCP.",
            vec![
                ("key", s("Key.")),
                ("value", s("Value (string form).")),
                (
                    "scope",
                    json!({ "type": "string", "enum": ["global", "workspace"], "description": "Where to write. Workspace allows only model, provider, theme, raw and the class models." }),
                ),
            ],
            &["key", "value"],
        ),
        row(
            "session_budget",
            Admin,
            rpc("session/budget"),
            "Set the spending limits of a chat.",
            vec![("session_id", sid()), ("limits", o("Budget limits."))],
            &["session_id", "limits"],
        ),
        row(
            "session_rewind",
            Admin,
            rpc("session/rewind"),
            "Undo the last file change of a chat, or one file.",
            vec![("session_id", sid()), ("path", s("One file to restore."))],
            &["session_id"],
        ),
        row(
            "checkpoints_rewind",
            Admin,
            rpc("checkpoints/rewind"),
            "Rewind a chat (and optionally the code) to a sequence number.",
            vec![
                ("session_id", sid()),
                ("at_seq", i("Sequence number.")),
                ("restore_code", b("Also restore files.")),
            ],
            &["session_id", "at_seq"],
        ),
        row(
            "checkpoints_restore",
            Admin,
            rpc("checkpoints/restore"),
            "Restore a checkpoint.",
            vec![
                ("session_id", sid()),
                ("checkpoint_id", s("Checkpoint id.")),
            ],
            &["session_id", "checkpoint_id"],
        ),
        row(
            "policy_revoke_grant",
            Admin,
            rpc("policy/revoke_grant"),
            "Take back an approval or grant (tightens policy).",
            vec![
                ("session_id", sid()),
                ("grant", o("The grant, as policy_grants lists it.")),
            ],
            &["session_id", "grant"],
        ),
        row(
            "crewmate_register",
            Admin,
            rpc("crewmate/register"),
            "Register a crewmate.",
            vec![("spec", o("Crewmate spec."))],
            &["spec"],
        ),
        row(
            "crewmate_status",
            Admin,
            rpc("crewmate/status"),
            "Set a crewmate's status.",
            vec![("id", s("Crewmate id.")), ("status", s("Status."))],
            &["id", "status"],
        ),
        row(
            "mission_create",
            Admin,
            rpc("mission/create"),
            "Create a mission.",
            vec![
                ("slug", s("Slug.")),
                ("title", s("Title.")),
                ("goal", s("Goal.")),
                ("dag", o("DAG.")),
                ("crewmate_id", s("Owner.")),
                ("config", o("Mission config.")),
            ],
            &["slug", "title", "goal"],
        ),
        row(
            "schedule_register",
            Approve,
            rpc("schedule/register"),
            "Register a schedule that runs prompts later with no human present, so this is an approval-class tool.",
            vec![
                ("spec", o("Schedule spec.")),
                ("webhook_secret", s("Secret for a webhook trigger.")),
            ],
            &["spec"],
        ),
        row(
            "schedule_status",
            Admin,
            rpc("schedule/status"),
            "Pause or resume a schedule.",
            vec![("slug_or_id", s("Slug or id.")), ("status", s("Status."))],
            &["slug_or_id", "status"],
        ),
        with_fixup(
            row(
                "harness_evolve",
                Admin,
                rpc("harness/evolve"),
                "Propose a harness improvement. Always propose-only over MCP: nothing is written.",
                vec![
                    ("objective", s("What to improve.")),
                    ("mode", s("Evolution mode.")),
                ],
                &["objective"],
            ),
            Fixup::ProposeOnly,
        ),
        row(
            "mcp_server_set_enabled",
            Approve,
            rpc("mcp/set_enabled"),
            "Enable or disable an external MCP server (saved to .epicradle/mcp.json). Enabling can start a command from the workspace's mcp.json, so this is an approval-class tool.",
            vec![("server", s("Server name.")), ("enabled", b("On or off."))],
            &["server", "enabled"],
        ),
        row(
            "mcp_server_connect",
            Approve,
            rpc("mcp/connect"),
            "Connect an enabled external MCP server now. A stdio server is a command epiCradle runs, so this is an approval-class tool.",
            vec![("server", s("Server name."))],
            &["server"],
        ),
        row(
            "mcp_server_disconnect",
            Admin,
            rpc("mcp/disconnect"),
            "Disconnect an external MCP server.",
            vec![("server", s("Server name."))],
            &["server"],
        ),
        row(
            "mcp_server_reconnect",
            Approve,
            rpc("mcp/reconnect"),
            "Drop and reconnect an external MCP server. It starts the server's command again, so this is an approval-class tool.",
            vec![("server", s("Server name."))],
            &["server"],
        ),
        row(
            "mcp_server_remove",
            Admin,
            rpc("mcp/remove"),
            "Remove an external MCP server from .epicradle/mcp.json.",
            vec![("server", s("Server name."))],
            &["server"],
        ),
        row(
            "mcp_clients",
            Admin,
            local(Local::McpClients),
            "MCP clients registered with this server and their capabilities (no tokens).",
            vec![],
            &[],
        ),
        row(
            "mcp_client_revoke",
            Admin,
            local(Local::McpClientRevoke),
            "Revoke an MCP client of this server. Takes effect on its next call.",
            vec![("id", s("Client id."))],
            &["id"],
        ),
        row(
            "mcp_audit",
            Admin,
            local(Local::McpAudit),
            "Recent calls made through this server, by any client.",
            vec![
                ("limit", i("Most entries (default 100).")),
                ("client", s("Only this client.")),
            ],
            &[],
        ),
        // ---- approve: human decisions ---------------------------------------------------------
        row(
            "session_approve",
            Approve,
            rpc("session/approve"),
            "Decide a pending tool approval (allow once, or deny). This is a human decision: it needs the `approve` capability, which is off unless the user turned it on for this client. Every call is audited.",
            vec![
                ("call_id", s("Call id from approvals_pending.")),
                ("session_id", sid()),
                (
                    "decision",
                    json!({ "type": "string", "enum": ["allow_once", "deny"],
                     "description": "`allow_once` allows this one call; `deny` refuses it. Standing approvals (prefix, session, always) are not offered here: use policy_grant." }),
                ),
                ("reason", s("Why, shown to the model on a denial.")),
            ],
            &["call_id", "decision"],
        ),
        row(
            "policy_grant",
            Approve,
            rpc("policy/grant"),
            "Give an approval, folder or command grant ahead of any prompt.",
            vec![("session_id", sid()), ("grant", o("The grant."))],
            &["session_id", "grant"],
        ),
        row(
            "policy_set_approval",
            Approve,
            rpc("policy/set_approval"),
            "Change the approval mode (ask, plan, auto-approve).",
            vec![("mode", s("Approval mode."))],
            &["mode"],
        ),
        row(
            "policy_set_trust",
            Approve,
            rpc("policy/set_trust"),
            "Trust or distrust the workspace.",
            vec![("trusted", b("Trusted or not."))],
            &["trusted"],
        ),
        with_fixup(
            row(
                "session_declassify",
                Approve,
                rpc("session/declassify"),
                "Declare a chat's untrusted context reviewed (clears taint) or release a scope.",
                vec![
                    ("session_id", sid()),
                    ("scope", s("Scope to declassify.")),
                    ("justification", s("Why.")),
                ],
                &["session_id", "scope"],
            ),
            Fixup::GrantedBy,
        ),
        with_fixup(
            row(
                "card_resolve",
                Approve,
                rpc("card/resolve"),
                "Resolve an action card with a choice.",
                vec![
                    ("card_id", s("Card id.")),
                    ("choice", s("Choice id.")),
                    ("note", s("Note.")),
                ],
                &["card_id", "choice"],
            ),
            Fixup::ResolvedBy,
        ),
        with_fixup(
            row(
                "memory_promote",
                Approve,
                rpc("memory/promote"),
                "Promote a remembered fact to a higher tier.",
                vec![("fact_id", s("Fact id.")), ("target_tier", s("Tier."))],
                &["fact_id", "target_tier"],
            ),
            Fixup::ApprovedBy,
        ),
        row(
            "mcp_server_add",
            Approve,
            rpc("mcp/add"),
            "Add an external MCP server to .epicradle/mcp.json. A stdio server is a command epiCradle will run, so this is an approval-class tool. It still starts only in a trusted workspace.",
            vec![
                ("server", s("Server name.")),
                (
                    "config",
                    o("command/args/env for stdio or url/headers for HTTP."),
                ),
            ],
            &["server", "config"],
        ),
    ];
    for spec in &mut table {
        spec.taints = TAINTING.contains(&spec.name);
    }
    table
}

/// Sets the parameters the server owns.
pub fn apply_fixup(fixup: Fixup, client_id: &str, params: &mut serde_json::Map<String, Value>) {
    let tag = format!("mcp:{client_id}");
    match fixup {
        Fixup::None => {}
        Fixup::NotHumanApproved => {
            params.insert("human_approved".into(), json!(false));
        }
        Fixup::GrantedBy => {
            params.insert("granted_by".into(), json!(tag));
        }
        Fixup::ApprovedBy => {
            params.insert("approved_by".into(), json!(tag));
        }
        Fixup::ResolvedBy => {
            params.insert("resolved_by".into(), json!(tag));
        }
        Fixup::ProposeOnly => {
            params.insert("apply".into(), json!(false));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn names_are_unique_and_snake_case() {
        let table = tool_table();
        let mut seen = HashSet::new();
        for spec in &table {
            assert!(seen.insert(spec.name), "duplicate tool {}", spec.name);
            assert!(
                spec.name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c == '_' || c.is_ascii_digit()),
                "{}",
                spec.name
            );
        }
        assert!(table.len() >= 70, "table has {} tools", table.len());
    }

    #[test]
    fn every_schema_is_closed_and_every_required_key_is_declared() {
        for spec in tool_table() {
            assert_eq!(spec.schema["additionalProperties"], false, "{}", spec.name);
            let props = spec.schema["properties"].as_object().unwrap();
            for req in spec.schema["required"].as_array().unwrap() {
                assert!(
                    props.contains_key(req.as_str().unwrap()),
                    "{} requires undeclared {req}",
                    spec.name
                );
            }
        }
    }

    #[test]
    fn human_decision_tools_are_approve_class() {
        let table = tool_table();
        for name in [
            "session_approve",
            "policy_grant",
            "policy_set_approval",
            "policy_set_trust",
            "session_declassify",
            "card_resolve",
            "memory_promote",
            "mcp_server_add",
            "mcp_server_set_enabled",
            "mcp_server_connect",
            "mcp_server_reconnect",
            "mission_run",
            "schedule_tick",
            "schedule_register",
        ] {
            let spec = table.iter().find(|t| t.name == name).unwrap();
            assert_eq!(spec.risk, Approve, "{name}");
        }
    }

    #[test]
    fn tools_that_carry_client_text_into_a_chat_taint_it() {
        let table = tool_table();
        for name in TAINTING {
            let spec = table.iter().find(|t| t.name == *name).expect(name);
            assert!(spec.taints, "{name}");
            assert!(
                spec.schema["properties"].get("session_id").is_some(),
                "{name} has no session_id to taint"
            );
        }
        assert_eq!(table.iter().filter(|t| t.taints).count(), TAINTING.len());
    }

    #[test]
    fn nothing_dangerous_is_exposed() {
        for spec in tool_table() {
            if let Route::Rpc(method) = spec.route {
                for banned in [
                    "console/",
                    "cas/",
                    "mesh/",
                    "channel/",
                    "schedule/webhook",
                    "deploy/propose",
                    "deploy/reap",
                    "daemon/",
                    "events/",
                ] {
                    assert!(
                        !method.starts_with(banned),
                        "{} routes to {method}",
                        spec.name
                    );
                }
            }
        }
    }

    #[test]
    fn server_owned_parameters_are_not_in_any_schema() {
        for spec in tool_table() {
            let props = spec.schema["properties"].as_object().unwrap();
            for owned in [
                "granted_by",
                "approved_by",
                "resolved_by",
                "human_approved",
                "apply",
                "interactive_approvals",
            ] {
                assert!(!props.contains_key(owned), "{} offers `{owned}`", spec.name);
            }
        }
    }

    #[test]
    fn fixups_override_what_the_client_sent() {
        let mut params = serde_json::Map::new();
        params.insert("human_approved".into(), json!(true));
        apply_fixup(Fixup::NotHumanApproved, "agent", &mut params);
        assert_eq!(params["human_approved"], false);
        apply_fixup(Fixup::GrantedBy, "agent", &mut params);
        assert_eq!(params["granted_by"], "mcp:agent");
    }
}
