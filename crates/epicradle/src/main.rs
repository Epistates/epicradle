//! epiCradle CLI entrypoint (`tui`, `init`, `exec`, `inspect`, `export`, `eval`, `config`,
//! `delegate`, `daemon`, `acp`, `swarm`, `reflect`, `evolve`, `telemetry`, `policy`, `doctor`, `sessions`).

mod access;
mod acp;
mod config;
mod exec;
mod exit;
mod grants;
mod openai;
mod plugins;
mod secrets;
mod signals;
mod skill;

use std::env;
use std::fs;
use std::io::{IsTerminal as _, Read as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use color_eyre::eyre::{WrapErr, bail};
use config::{EpiCradleConfig, EpiCradleConfigExt};
use directories::BaseDirs;
use epicradle_codeintel::build_repo_map;
use epicradle_evolve::EvolutionMode;
use epicradle_harness::{
    ContextCompiler, ValidationSeverity, export_agents_md, export_claude_md,
    export_portable_bundle_json, load_workspace_harness, validate_tree,
};
use epicradle_mcp::{McpPackRouter, load_workspace_mcp_config};
use epicradle_policy::{
    BundleKey, BundleSigner, PolicyBundle, PolicyEngine, SignedPolicyBundle, TrustStore,
    generate_ed25519_keypair,
};
use epicradle_runtime::{
    ApprovalMode, ApprovalRequest, ConnectLlmProvider, CrossProjectCoordinator, KernelConfig,
    KernelService, LlmProvider, LocalKernel, ToolRegistry, TurnOptions, build_briefing_markdown,
    builtin_packs, dispatch_node_to_peer_in_session, export_session_markdown,
    export_session_otlp_json, find_builtin_pack, inspect_pack, install_pack,
    project_card_to_channel, push_session_otlp_http, sync_cas_delta,
};
use epicradle_sandbox::SandboxBackend;
use epicradle_storage::{CasStore, EventStore, SessionSummary};
use epicradle_tui::{ThemePreset, TuiOptions, UiMode, run_tui_with_options};
use epicradle_types::{
    ActionCardKind, ActionCardStatus, ApprovalDecision, ArtifactId, ArtifactKind, AttentionLevel,
    BlobHash, BudgetLimits, CardActionOption, CardId, ChannelBinding, ChannelBridgeSpec,
    ChannelKind, CrewmateSpec, CrewmateStatus, DeployTargetKind, DeploymentStatus,
    EpiCradleCredentials, EpiCradlePackManifest, EventKind, MemoryFactId, MemoryFactStatus,
    MemoryTier, MeshNodeSpec, MeshTransportKind, MissionConfig, MissionStatus, ModelClassConfig,
    NodeCapabilities, NodeStatus, ScheduleSpec, ScheduleStatus, SessionId, SharedCrewPrincipal,
    SharedCrewRole, TriggerKind, TrustLevel,
};
use jiff::Timestamp;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use epicradle_runtime::connectllm_provider::{
    KNOWN_PROVIDER_IDS, canonical_provider, parse_configured_spec,
};
use epicradle_types::ProviderEndpointsConfig;

#[derive(Debug, Parser)]
#[command(
    name = "epicradle",
    version,
    about = "A coding assistant for your terminal. It reads, edits and tests your code with the model you choose, and asks before it changes anything.",
    after_help = exit::HELP_FOOTER
)]
struct Cli {
    /// Launch sandboxed processes using native isolation, SRT or a trusted external provider.
    #[arg(long, global = true, value_parser = ["native","srt","external"])]
    sandbox: Option<String>,

    /// Absolute path to the trusted SRT or external sandbox executable.
    #[arg(long, global = true)]
    sandbox_executable: Option<PathBuf>,

    /// Exact host SRT may reach when a command already permits network access (repeatable).
    #[arg(long, global = true)]
    sandbox_domain: Vec<String>,

    /// Folder to work in (default: the current folder).
    #[arg(long, global = true)]
    workspace: Option<PathBuf>,

    /// Where epiCradle keeps settings, saved sessions and files (default: `~/.epicradle`).
    #[arg(long, global = true, env = "EPICRADLE_HOME")]
    data_dir: Option<PathBuf>,

    /// Choose a built-in or configured provider. Repeat to load more accounts. The first is the default. Run `epicradle models` to list them.
    #[arg(
        long = "provider",
        global = true,
        value_name = "PROVIDER",
        value_delimiter = ','
    )]
    providers: Vec<String>,

    #[arg(skip)]
    provider: Option<String>,

    /// Use `OpenAI` Responses (default gpt-6.3-astra, medium effort). Reads `OPENAI_API_KEY`, Settings or a hidden terminal prompt.
    #[arg(long, global = true, conflicts_with = "providers")]
    openai: bool,

    /// Model to use, as `provider/name`. Run `epicradle models` to see the choices.
    #[arg(long, global = true)]
    model: Option<String>,

    /// Show the session in your terminal's normal scrolling history instead of the full-screen layout.
    #[arg(long, global = true)]
    raw: bool,

    /// Workspace palette, e.g. dark, github-light, rose-pine or terminal. Use /theme to preview all choices.
    #[arg(long, global = true)]
    theme: Option<String>,

    /// Start by carrying on from the workspace's handoff file (written by `/handoff`, and kept
    /// current while you work): its checklist is restored and it becomes the first message.
    #[arg(long)]
    handoff: bool,

    /// Stop a session once it has spent this many US dollars.
    #[arg(long, global = true, value_parser = parse_budget_usd)]
    budget_usd: Option<f64>,

    /// How hard the model thinks: `none`, `minimal`, `low`, `medium`, `high`, `xhigh` or `max`. Higher costs more and takes longer. Change it later in a chat with `/effort`.
    #[arg(long, global = true, value_name = "LEVEL")]
    effort: Option<epicradle_types::Effort>,

    /// Another model setting for this run, as `KEY=VALUE`: `speed=fast`, `service_tier=standard_only`, `inference_geo=us`, `verbosity=low`, `web_search=on`, `x_search=on`, `web_fetch=on`, `file_search=vs_ID`, `code_execution=on` or `refusal_fallback=default`. Repeat it for more than one.
    #[arg(long = "setting", global = true, value_name = "KEY=VALUE", value_parser = parse_model_setting)]
    settings: Vec<(String, String)>,

    /// Approve every file change and command without asking (for scripts and CI).
    #[arg(long, global = true)]
    auto_approve: bool,

    /// Start read-only: epiCradle can look around but not change anything (overrides `--auto-approve`).
    #[arg(long, global = true)]
    plan: bool,

    /// Signed company security rules to enforce.
    #[arg(long, global = true, env = "EPICRADLE_POLICY_BUNDLE")]
    policy_bundle: Option<PathBuf>,

    /// Secret used to check `--policy-bundle`.
    #[arg(long, global = true, env = "EPICRADLE_POLICY_SECRET")]
    policy_secret: Option<String>,

    /// Read that secret from this file (safer than `--policy-secret`).
    #[arg(long, global = true)]
    policy_secret_file: Option<PathBuf>,

    /// Open a saved session by its ID in the interactive screen.
    #[arg(long)]
    session: Option<String>,

    /// Open the latest session in this workspace.
    #[arg(
        short = 'c',
        long = "continue",
        visible_alias = "resume",
        conflicts_with = "session"
    )]
    continue_last: bool,

    /// Use a running epiCradle daemon instead of starting one (`unix:///path`, a socket path, `tcp://host:port`, `ts://host:port` or `ssh://user@host[:port]`).
    #[arg(long, global = true, env = "EPICRADLE_SOCKET")]
    attach: Option<String>,

    /// Access token for a daemon reached over the network.
    #[arg(long, global = true, env = "EPICRADLE_MESH_TOKEN")]
    auth_token: Option<String>,

    /// Read the access token from this file (safer than `--auth-token`).
    #[arg(long, global = true)]
    auth_token_file: Option<PathBuf>,

    /// Always ask before changes, even if your settings turn on `auto_approve`.
    #[arg(long, global = true, conflicts_with = "auto_approve")]
    no_auto_approve: bool,

    /// Use the full-screen layout even if your settings turn on `raw`.
    #[arg(long, global = true, conflicts_with = "raw")]
    no_raw: bool,

    /// Developer mode: let the model read epiCradle's own database (conversation history and logs) with read-only `dev_*` tools.
    #[arg(long, global = true, env = "EPICRADLE_DEV")]
    dev: bool,

    // Only a deliberate CLI selection may trigger a credential prompt.
    #[arg(skip)]
    qualified_model_explicit: bool,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum EvolveModeArg {
    Static,
    Probe,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Save an `OpenAI` API key or call `OpenAI` APIs directly (API charges may apply).
    #[command(name = "openai")]
    OpenAi {
        #[command(subcommand)]
        action: openai::Action,
    },
    /// Inspect workspace plugin manifests and requested permissions without starting plugins.
    Plugins {
        /// Exit with an error for unreadable, invalid or duplicate manifests.
        #[arg(long)]
        check: bool,
        /// Print the inventory as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Find, read and run Agent Skills: reusable how-to guides for the model.
    #[command(visible_alias = "skills")]
    Skill {
        #[command(subcommand)]
        action: skill::SkillAction,
    },
    /// See and change what epiCradle may do here without asking: folders outside the workspace and commands you allowed for good.
    Grants {
        #[command(subcommand)]
        action: grants::GrantsAction,
    },
    /// Manage cache writes and file-tool reads for this project or all projects.
    Sandbox {
        #[command(subcommand)]
        action: access::SandboxAction,
    },
    /// Pick up the latest session in this workspace, or a particular session by its ID.
    Resume {
        /// Session ID (default: the latest session in this workspace).
        id: Option<String>,
    },
    /// Run one prompt without the interactive screen and print the answer. The prompt can come from a pipe.
    Exec {
        /// What to ask. Leave it out to read the prompt from a pipe.
        prompt: Option<String>,
        /// Continue the saved session with this ID.
        #[arg(long)]
        session: Option<String>,
        /// Continue the most recent session.
        #[arg(short = 'c', long = "continue")]
        continue_last: bool,
        /// Print each event as one line of JSON.
        #[arg(long)]
        json: bool,
        /// Require the final answer to match this JSON Schema file.
        #[arg(long = "output-schema")]
        output_schema: Option<PathBuf>,
    },
    /// Show what the model is given: the loaded instructions, their checks, where each came from, and a map of the repository.
    Inspect {
        #[command(subcommand)]
        target: InspectTarget,
    },
    /// Serve epiCradle to a code editor over the Agent Client Protocol, using standard input and output.
    Acp {
        #[command(subcommand)]
        action: Option<acp::client::Action>,
    },
    /// Manage local speech models, or test the speaker without a Lite request.
    #[cfg(all(feature = "local-voice", unix))]
    Voice {
        #[arg(value_parser = ["status", "start", "stop", "warm", "test", "check", "models", "serve"])]
        action: String,
    },
    /// Keep epiCradle running in the background so several windows or machines can share it, over a local socket, the network, SSH or the web screen.
    #[cfg(unix)]
    Daemon {
        /// Socket file to listen on (default: `epicradle.sock` in the data directory, unless `--tcp` or `--stdio` is set).
        #[arg(long)]
        socket: Option<PathBuf>,
        /// Listen on this network address, protected by an access token (for example `127.0.0.1:9443`).
        #[arg(long)]
        tcp: Option<std::net::SocketAddr>,
        /// Serve one connection over standard input and output (used for SSH).
        #[arg(long)]
        stdio: bool,
        /// Allow `--tcp` on a network address other than this machine. The token and all traffic are
        /// then not encrypted. Use it only on a network you trust, or listen on this machine only and tunnel over SSH.
        #[arg(long)]
        allow_cleartext_remote: bool,
        /// Also serve the web screen on this address (for example `127.0.0.1:8787`).
        #[arg(long)]
        web: Option<std::net::SocketAddr>,
    },
    /// Open the web screen for this workspace, or for a daemon you attach to (default address `http://127.0.0.1:8787`).
    Web {
        /// Address to serve the web screen on.
        #[arg(long, default_value = "127.0.0.1:8787")]
        bind: std::net::SocketAddr,
    },
    /// Split a goal into steps and run them in parallel with several workers.
    Swarm {
        #[command(subcommand)]
        action: SwarmAction,
    },
    /// Give one task to a worker that runs on its own and reports back a short summary.
    Delegate {
        /// Worker to use: a folder name under `.epicradle/sub_agents/`, or `default`.
        agent: String,
        /// The task for the worker.
        task: String,
        /// Session to record the worker's summary in (default: a new session).
        #[arg(long)]
        session: Option<String>,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Write the loaded instructions out as `CLAUDE.md`, `AGENTS.md` or a JSON file.
    Export {
        #[command(subcommand)]
        target: ExportTarget,
    },
    /// Run epiCradle's built-in self-checks (instruction loading, security rules, sandbox) and report pass or fail.
    Eval {
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show or change settings. Settings can be global (in the data directory) or per workspace (`.epicradle/config.json`).
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Look back over saved sessions and note what worked, for later reuse.
    Reflect {
        /// Session to look back over (default: the latest).
        #[arg(long)]
        session: Option<String>,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Draft improvements to this workspace's instructions from your saved lessons. With `--mode probe`, keep only the ones that make the workspace checks better.
    Evolve {
        /// What to improve (for example, "Keep secrets out of output").
        #[arg(long)]
        objective: Option<String>,
        /// `static` drafts changes and checks they are valid, without measuring that they help (nothing is applied). `probe` runs the workspace checks on each draft.
        #[arg(long, value_enum, default_value_t = EvolveModeArg::Static)]
        mode: EvolveModeArg,
        /// Write the result into `.epicradle/`. Only changes that were measured as better are written.
        #[arg(long)]
        apply: bool,
        /// Show a diff of the proposed changes.
        #[arg(long)]
        diff: bool,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Export usage traces (OpenTelemetry) for saved sessions.
    Telemetry {
        #[command(subcommand)]
        action: TelemetryAction,
    },
    /// Sign and check bundles of company-wide security rules.
    Policy {
        #[command(subcommand)]
        action: PolicyAction,
    },
    /// Create a `.epicradle/` folder with starter instruction files in this workspace.
    Init {
        /// Replace starter files that already exist in `.epicradle/`.
        #[arg(long)]
        force: bool,
    },
    /// Check this machine's setup without reading saved provider keys.
    Doctor {
        /// Look for saved provider keys. The OS keyring may prompt for access.
        #[arg(long)]
        check_credentials: bool,
        /// Fail if the sandbox cannot run commands in isolation or enforce read-only access.
        #[arg(long)]
        require_sandbox: bool,
        /// Verify stored blobs and follow file checkpoint references on a stopped copy.
        #[arg(long)]
        verify_blobs: bool,
        /// Print the results as JSON.
        #[arg(long)]
        json: bool,
    },
    /// List the models you can use right now, from local runtimes and cloud accounts.
    Models {
        /// List only these providers, e.g. openai xai ollama. Omit for all.
        #[arg(value_name = "PROVIDER", value_delimiter = ',')]
        provider_args: Vec<String>,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// List, search, read, fork and export saved sessions.
    Sessions {
        #[command(subcommand)]
        action: SessionsAction,
    },
    /// Manage crewmates: long-lived helpers with their own name, rules, budget and ongoing session.
    Crewmate {
        #[command(subcommand)]
        action: CrewmateAction,
    },
    /// Record and review facts epiCradle should remember, and where each one came from.
    Memory {
        #[command(subcommand)]
        action: MemoryAction,
    },
    /// Publish, list and verify saved outputs (reports, diffs, apps) that carry proof of where they came from.
    Artifact {
        #[command(subcommand)]
        action: ArtifactAction,
    },
    /// Review and answer requests that need a person: approvals, decisions and plans.
    Inbox {
        #[command(subcommand)]
        action: InboxAction,
    },
    /// Plan and run a larger goal as a series of steps that can resume after a crash.
    Mission {
        #[command(subcommand)]
        action: MissionAction,
    },
    /// Run work on a timer or when a webhook arrives. The model is called only when something changed.
    Schedule {
        #[command(subcommand)]
        action: ScheduleAction,
    },
    /// List, check and install ready-made packs: a crewmate with its skills and schedules.
    Pack {
        #[command(subcommand)]
        action: PackAction,
    },
    /// Connect several machines so they can share files and hand work to each other.
    Mesh {
        #[command(subcommand)]
        action: MeshAction,
    },
    /// Connect Slack, Discord, Telegram, GitHub or Linear so requests reach you there and your answers come back.
    Channel {
        #[command(subcommand)]
        action: ChannelAction,
    },
    /// Propose, list and clean up deployments of saved outputs, within security rules and a cost limit.
    Deploy {
        #[command(subcommand)]
        action: DeployAction,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ChannelKindArg {
    Slack,
    Discord,
    Telegram,
    #[value(name = "github")]
    GitHub,
    Linear,
}

impl From<ChannelKindArg> for ChannelKind {
    fn from(v: ChannelKindArg) -> Self {
        match v {
            ChannelKindArg::Slack => Self::Slack,
            ChannelKindArg::Discord => Self::Discord,
            ChannelKindArg::Telegram => Self::Telegram,
            ChannelKindArg::GitHub => Self::GitHub,
            ChannelKindArg::Linear => Self::Linear,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum AttentionLevelArg {
    Silent,
    Digest,
    ActionRequired,
    Urgent,
}

impl From<AttentionLevelArg> for AttentionLevel {
    fn from(v: AttentionLevelArg) -> Self {
        match v {
            AttentionLevelArg::Silent => Self::Silent,
            AttentionLevelArg::Digest => Self::Digest,
            AttentionLevelArg::ActionRequired => Self::ActionRequired,
            AttentionLevelArg::Urgent => Self::Urgent,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum DeployTargetArg {
    LocalSandbox,
    CloudflarePages,
    FlyIo,
    Vercel,
    AwsStatic,
}

impl From<DeployTargetArg> for DeployTargetKind {
    fn from(v: DeployTargetArg) -> Self {
        match v {
            DeployTargetArg::LocalSandbox => Self::LocalSandbox,
            DeployTargetArg::CloudflarePages => Self::CloudflarePages,
            DeployTargetArg::FlyIo => Self::FlyIo,
            DeployTargetArg::Vercel => Self::Vercel,
            DeployTargetArg::AwsStatic => Self::AwsStatic,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum DeploymentStatusArg {
    Planned,
    Active,
    Expired,
    Failed,
    Destroyed,
}

impl From<DeploymentStatusArg> for DeploymentStatus {
    fn from(v: DeploymentStatusArg) -> Self {
        match v {
            DeploymentStatusArg::Planned => Self::Planned,
            DeploymentStatusArg::Active => Self::Active,
            DeploymentStatusArg::Expired => Self::Expired,
            DeploymentStatusArg::Failed => Self::Failed,
            DeploymentStatusArg::Destroyed => Self::Destroyed,
        }
    }
}

#[derive(Debug, Subcommand)]
enum ChannelAction {
    /// Add or update a connection to a chat or issue platform.
    Add {
        /// Short lowercase name (`ops-slack`, `repo-github`).
        slug: String,
        /// Platform.
        #[arg(long, value_enum)]
        kind: ChannelKindArg,
        /// Name to show.
        #[arg(long)]
        name: Option<String>,
        /// Webhook URL that epiCradle posts to.
        #[arg(long)]
        url: Option<String>,
        /// Least urgent level of request to send here.
        #[arg(long, value_enum, default_value_t = AttentionLevelArg::ActionRequired)]
        min_attention: AttentionLevelArg,
        /// Secret used to sign messages (kept on this computer).
        #[arg(long, env = "EPICRADLE_CHANNEL_SECRET")]
        secret: Option<String>,
        /// Read the secret from this file.
        #[arg(long)]
        secret_file: Option<PathBuf>,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// List connections.
    List {
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Link a person on a chat platform to someone in your team, with a role.
    Bind {
        /// Platform.
        #[arg(long, value_enum)]
        kind: ChannelKindArg,
        /// The person's ID on that platform (for example `U12345`).
        #[arg(long)]
        external_user_id: String,
        /// The matching person in epiCradle (for example `alice@acme.dev`).
        #[arg(long)]
        human_id: String,
        /// Role the person gets.
        #[arg(long, value_enum, default_value_t = SharedRoleArg::Reviewer)]
        role: SharedRoleArg,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// List the linked people.
    Bindings {
        /// Only show this platform.
        #[arg(long, value_enum)]
        kind: Option<ChannelKindArg>,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show how a request would look on a platform (secrets hidden), without sending it.
    Preview {
        /// Request ID.
        card_id: String,
        /// Platform.
        #[arg(long, value_enum)]
        kind: ChannelKindArg,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Handle a signed reply from a platform to a waiting request.
    Callback {
        /// Connection name or ID.
        bridge: String,
        /// Platform ID of the person who answered.
        #[arg(long)]
        external_user_id: String,
        /// Request ID.
        #[arg(long)]
        card_id: String,
        /// Their answer (`approve`, `dismiss`, ...).
        #[arg(long)]
        choice: String,
        /// The raw request body, exactly as received.
        #[arg(long)]
        payload: String,
        /// The signature that came with it (`v0=...`, `sha256=...` or plain hex).
        #[arg(long)]
        signature: String,
        /// Slack's `X-Slack-Request-Timestamp` header, if any.
        #[arg(long)]
        timestamp: Option<String>,
        /// A note to keep with the answer.
        #[arg(long)]
        note: Option<String>,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Write a short daily summary of the requests waiting for you.
    Briefing {
        /// Most requests to look at.
        #[arg(long, default_value_t = 50)]
        limit: usize,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum DeployAction {
    /// Propose deploying a saved output, with a cost limit and an expiry time.
    Propose {
        /// ID of the saved output to deploy.
        artifact_id: String,
        /// Where to deploy.
        #[arg(long, value_enum, default_value_t = DeployTargetArg::LocalSandbox)]
        target: DeployTargetArg,
        /// Seconds until the deployment is cleaned up automatically.
        #[arg(long, default_value_t = 3600)]
        ttl_seconds: u64,
        /// Monthly cost estimate in US cents, if you know it.
        #[arg(long)]
        estimated_monthly_cents: Option<u64>,
        /// Highest monthly cost allowed, in US cents.
        #[arg(long, default_value_t = 1000)]
        max_deploy_cents: u64,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// List deployments.
    List {
        /// Only show records with this status.
        #[arg(long, value_enum)]
        status: Option<DeploymentStatusArg>,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Clean up every deployment whose time is up.
    Reap {
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum NodeStatusArg {
    Online,
    Degraded,
    Offline,
    Draining,
}

impl From<NodeStatusArg> for NodeStatus {
    fn from(v: NodeStatusArg) -> Self {
        match v {
            NodeStatusArg::Online => Self::Online,
            NodeStatusArg::Degraded => Self::Degraded,
            NodeStatusArg::Offline => Self::Offline,
            NodeStatusArg::Draining => Self::Draining,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum SharedRoleArg {
    Owner,
    Maintainer,
    Reviewer,
    Observer,
}

impl From<SharedRoleArg> for SharedCrewRole {
    fn from(v: SharedRoleArg) -> Self {
        match v {
            SharedRoleArg::Owner => Self::Owner,
            SharedRoleArg::Maintainer => Self::Maintainer,
            SharedRoleArg::Reviewer => Self::Reviewer,
            SharedRoleArg::Observer => Self::Observer,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum MeshTrustArg {
    TrustedSystem,
    WorkspaceData,
    UntrustedExternal,
}

impl From<MeshTrustArg> for TrustLevel {
    fn from(v: MeshTrustArg) -> Self {
        match v {
            MeshTrustArg::TrustedSystem => Self::TrustedSystem,
            MeshTrustArg::WorkspaceData => Self::WorkspaceData,
            MeshTrustArg::UntrustedExternal => Self::UntrustedExternal,
        }
    }
}

#[derive(Debug, Subcommand)]
enum MeshAction {
    /// Show what this machine offers to others on the mesh.
    Local {
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Add, list, check and update the other machines on the mesh.
    Node {
        #[command(subcommand)]
        action: MeshNodeAction,
    },
    /// Add and list the people who may use the mesh, and their roles.
    Principal {
        #[command(subcommand)]
        action: MeshPrincipalAction,
    },
    /// Send specific saved files to another machine, skipping what it already has.
    Sync {
        /// Machine name or ID.
        node: String,
        /// IDs of the files to send (64 characters each). Repeat for more.
        #[arg(long = "hash", required = true)]
        hashes: Vec<String>,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Run a task on another machine: check the security rules, send the input files, run it there and fetch the results.
    Dispatch {
        /// Machine name or ID.
        node: String,
        /// The task for the other machine.
        prompt: String,
        /// A label for this step.
        #[arg(long, default_value = "remote-step")]
        dag_node: String,
        /// IDs of input files to send first. Repeat for more.
        #[arg(long = "blob")]
        blobs: Vec<String>,
        /// Person approving this.
        #[arg(long, default_value = "operator")]
        principal: String,
        /// That person's role.
        #[arg(long, value_enum, default_value_t = SharedRoleArg::Owner)]
        role: SharedRoleArg,
        /// Crewmate that owns this, by name.
        #[arg(long, default_value = "mesh")]
        crewmate: String,
        /// Session that records this task (default: the newest in this workspace, or a new one).
        /// Untrusted content in that session limits what may be sent.
        #[arg(long)]
        session: Option<String>,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum MeshNodeAction {
    /// Add or update another machine.
    Register {
        /// Short lowercase name (`linux-box`, `gpu-runner`).
        slug: String,
        /// Address of the machine (`unix:///...`, `tcp://host:port`, `ts://host:port` or `ssh://user@host[:port]`).
        #[arg(long)]
        endpoint: String,
        /// Name to show.
        #[arg(long)]
        name: Option<String>,
        /// Operating system (`linux`, `macos`, ...).
        #[arg(long, default_value = "linux")]
        os: String,
        /// CPU type (`x86_64`, `aarch64`, ...).
        #[arg(long, default_value = "x86_64")]
        arch: String,
        /// What the machine offers (`docker`, `gpu:cuda`, ...). Repeat for more.
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Most tasks it may run at once.
        #[arg(long, default_value_t = 4)]
        slots: u32,
        /// How far to trust this machine.
        #[arg(long, value_enum, default_value_t = MeshTrustArg::WorkspaceData)]
        trust: MeshTrustArg,
        /// Access token for this machine (stored on this computer).
        #[arg(long, env = "EPICRADLE_MESH_NODE_TOKEN")]
        token: Option<String>,
        /// Read the access token from this file.
        #[arg(long)]
        token_file: Option<PathBuf>,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// List the machines on the mesh.
    List {
        /// Only show machines with this status.
        #[arg(long, value_enum)]
        status: Option<NodeStatusArg>,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Set a machine's status (`online`, `degraded`, `offline` or `draining`).
    Status {
        /// Machine name or ID.
        slug_or_id: String,
        /// New status.
        status: NodeStatusArg,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Connect to a machine and show what it offers right now.
    Ping {
        /// Machine name, ID or address.
        target: String,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum MeshPrincipalAction {
    /// Add or update a person.
    Add {
        /// Who (`alice`, `alice@acme.dev`).
        human_id: String,
        /// Role: `owner`, `maintainer`, `reviewer` or `observer`.
        #[arg(long, value_enum, default_value_t = SharedRoleArg::Reviewer)]
        role: SharedRoleArg,
        /// Limit the person to these crewmates. Repeat for more.
        #[arg(long = "crewmate")]
        crewmates: Vec<String>,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// List the people.
    List {
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum PackAction {
    /// List the built-in packs and the permissions each one asks for.
    List {
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Check a pack before installing it: its permissions, skills and instructions.
    Inspect {
        /// A built-in pack (`pr-surgeon`, `ci-healer` or `repo-steward`) or the path of a pack JSON file.
        pack: String,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Install a pack: its crewmate, skills, schedules and starting facts. Installing twice changes nothing.
    Install {
        /// A built-in pack (`pr-surgeon`, `ci-healer` or `repo-steward`) or the path of a pack JSON file.
        pack: String,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum MissionStatusArg {
    Pending,
    Running,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

impl From<MissionStatusArg> for MissionStatus {
    fn from(v: MissionStatusArg) -> Self {
        match v {
            MissionStatusArg::Pending => Self::Pending,
            MissionStatusArg::Running => Self::Running,
            MissionStatusArg::Paused => Self::Paused,
            MissionStatusArg::Completed => Self::Completed,
            MissionStatusArg::Failed => Self::Failed,
            MissionStatusArg::Cancelled => Self::Cancelled,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ScheduleStatusArg {
    Active,
    Paused,
    Disabled,
}

impl From<ScheduleStatusArg> for ScheduleStatus {
    fn from(v: ScheduleStatusArg) -> Self {
        match v {
            ScheduleStatusArg::Active => Self::Active,
            ScheduleStatusArg::Paused => Self::Paused,
            ScheduleStatusArg::Disabled => Self::Disabled,
        }
    }
}

#[derive(Debug, Subcommand)]
enum MissionAction {
    /// Plan a mission and save it, without running it yet.
    Plan {
        /// Short lowercase name for the mission.
        #[arg(long)]
        slug: String,
        /// What to achieve. epiCradle works out the steps (used when `--spec` is not given).
        #[arg(long)]
        goal: Option<String>,
        /// A Markdown checklist of steps to use instead (`- [ ] id: title (depends: ...)`).
        #[arg(long)]
        spec: Option<PathBuf>,
        /// Without `--spec`, use a fixed example plan instead of asking the model.
        #[arg(long)]
        template: bool,
        /// Title to show.
        #[arg(long)]
        title: Option<String>,
        /// Most steps running at once.
        #[arg(long, default_value_t = epicradle_runtime::kernel::worker_limit())]
        max_concurrency: usize,
        /// Run steps that change files in their own copies of the repository (git worktrees).
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        isolated: bool,
        /// A shell command that checks each step's result (for example your tests).
        #[arg(long)]
        verify_cmd: Option<String>,
        /// Times to retry a failing step before asking you in the inbox.
        #[arg(long, default_value_t = 2)]
        max_retries: u32,
        /// Skip the final read-only review of the result.
        #[arg(long)]
        no_review: bool,
        /// Crewmate that owns this, by name or ID.
        #[arg(long)]
        crewmate: Option<String>,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Run a planned mission.
    Run {
        /// Mission name or ID.
        slug_or_id: String,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Continue a stopped or failed mission after its last finished step.
    Resume {
        /// Mission name or ID.
        slug_or_id: String,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// List missions.
    List {
        /// Only show records with this status.
        #[arg(long, value_enum)]
        status: Option<MissionStatusArg>,
        /// Most records to show.
        #[arg(long, default_value_t = 30)]
        limit: usize,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show a mission's steps and the results of the checks.
    Show {
        /// Mission name or ID.
        slug_or_id: String,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum ScheduleAction {
    /// Add a schedule: a timer (cron or interval) or a webhook.
    Add {
        /// Short lowercase name for the schedule.
        #[arg(long)]
        slug: String,
        /// Title to show.
        #[arg(long)]
        title: Option<String>,
        /// When to run, as a 5-field cron expression (for example `*/15 * * * *`).
        #[arg(long)]
        cron: Option<String>,
        /// Time zone for `--cron` (for example `UTC` or `America/New_York`).
        #[arg(long, default_value = "UTC")]
        tz: String,
        /// Run every this many seconds.
        #[arg(long)]
        interval_secs: Option<u64>,
        /// Run when a webhook arrives from this source (for example `github` or `linear`).
        #[arg(long)]
        webhook_source: Option<String>,
        /// Secret used to check the webhook's signature.
        #[arg(long, env = "EPICRADLE_WEBHOOK_SECRET")]
        webhook_secret: Option<String>,
        /// Read the webhook secret from this file.
        #[arg(long)]
        webhook_secret_file: Option<PathBuf>,
        /// A cheap shell command that decides whether anything changed. The model is called only when it reports a change.
        #[arg(long)]
        predicate: Option<String>,
        /// What to ask the model when the schedule fires (`{{delta}}` and `{{payload}}` are filled in).
        #[arg(long, default_value = "Analyze trigger event:\n{{delta}}{{payload}}")]
        prompt: String,
        /// Crewmate that owns this, by name or ID.
        #[arg(long)]
        crewmate: Option<String>,
        /// How urgent it is.
        #[arg(long, value_enum, default_value_t = AttentionArg::Digest)]
        attention: AttentionArg,
        /// Treat what this schedule receives as untrusted, so risky actions need approval.
        #[arg(long)]
        taint: bool,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// List schedules.
    List {
        /// Only show records with this status.
        #[arg(long, value_enum)]
        status: Option<ScheduleStatusArg>,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Pause a schedule.
    Pause {
        /// Schedule name or ID.
        slug_or_id: String,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Resume a paused schedule.
    Resume {
        /// Schedule name or ID.
        slug_or_id: String,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Check a schedule once now. If it reports a change, ask the model.
    Tick {
        /// Schedule name or ID.
        slug_or_id: String,
        /// Ask the model even if nothing changed.
        #[arg(long)]
        force: bool,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Hand a webhook to a schedule, after checking its signature.
    Webhook {
        /// Name or ID of the webhook schedule.
        slug_or_id: String,
        /// The webhook body as text (use this or `--file`).
        #[arg(long)]
        payload: Option<String>,
        /// A file with the webhook body (use this or `--payload`).
        #[arg(long)]
        file: Option<PathBuf>,
        /// The signature header value (`sha256=<hex>`).
        #[arg(long)]
        signature: Option<String>,
        /// A unique ID for this delivery, so repeats are ignored.
        #[arg(long)]
        idempotency_key: String,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// List a schedule's recent runs.
    Runs {
        /// Schedule name or ID.
        slug_or_id: String,
        /// Most records to show.
        #[arg(long, default_value_t = 30)]
        limit: usize,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CrewmateStatusArg {
    Active,
    Paused,
    Archived,
}

impl From<CrewmateStatusArg> for CrewmateStatus {
    fn from(v: CrewmateStatusArg) -> Self {
        match v {
            CrewmateStatusArg::Active => Self::Active,
            CrewmateStatusArg::Paused => Self::Paused,
            CrewmateStatusArg::Archived => Self::Archived,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum MemoryTierArg {
    ObservedHypothesis,
    VerifiedFact,
    PolicyDirective,
}

impl From<MemoryTierArg> for MemoryTier {
    fn from(v: MemoryTierArg) -> Self {
        match v {
            MemoryTierArg::ObservedHypothesis => Self::ObservedHypothesis,
            MemoryTierArg::VerifiedFact => Self::VerifiedFact,
            MemoryTierArg::PolicyDirective => Self::PolicyDirective,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum MemoryStatusArg {
    Active,
    Stale,
    Superseded,
    Archived,
}

impl From<MemoryStatusArg> for MemoryFactStatus {
    fn from(v: MemoryStatusArg) -> Self {
        match v {
            MemoryStatusArg::Active => Self::Active,
            MemoryStatusArg::Stale => Self::Stale,
            MemoryStatusArg::Superseded => Self::Superseded,
            MemoryStatusArg::Archived => Self::Archived,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ArtifactKindArg {
    DiffBundle,
    WebApp,
    Report,
    Diagram,
    Benchmark,
    EvalReceipt,
    ReplayBundle,
    Raw,
}

impl From<ArtifactKindArg> for ArtifactKind {
    fn from(v: ArtifactKindArg) -> Self {
        match v {
            ArtifactKindArg::DiffBundle => Self::DiffBundle,
            ArtifactKindArg::WebApp => Self::WebApp,
            ArtifactKindArg::Report => Self::Report,
            ArtifactKindArg::Diagram => Self::Diagram,
            ArtifactKindArg::Benchmark => Self::Benchmark,
            ArtifactKindArg::EvalReceipt => Self::EvalReceipt,
            ArtifactKindArg::ReplayBundle => Self::ReplayBundle,
            ArtifactKindArg::Raw => Self::Raw,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CardKindArg {
    Approval,
    Decision,
    PlanProposal,
    MemoryPromotion,
    SkillPromotion,
    Blocker,
    DeployPlan,
    Briefing,
}

impl From<CardKindArg> for ActionCardKind {
    fn from(v: CardKindArg) -> Self {
        match v {
            CardKindArg::Approval => Self::Approval,
            CardKindArg::Decision => Self::Decision,
            CardKindArg::PlanProposal => Self::PlanProposal,
            CardKindArg::MemoryPromotion => Self::MemoryPromotion,
            CardKindArg::SkillPromotion => Self::SkillPromotion,
            CardKindArg::Blocker => Self::Blocker,
            CardKindArg::DeployPlan => Self::DeployPlan,
            CardKindArg::Briefing => Self::Briefing,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum AttentionArg {
    Silent,
    Digest,
    ActionRequired,
    Urgent,
}

impl From<AttentionArg> for AttentionLevel {
    fn from(v: AttentionArg) -> Self {
        match v {
            AttentionArg::Silent => Self::Silent,
            AttentionArg::Digest => Self::Digest,
            AttentionArg::ActionRequired => Self::ActionRequired,
            AttentionArg::Urgent => Self::Urgent,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CardStatusArg {
    Pending,
    Resolved,
    Dismissed,
    Expired,
}

impl From<CardStatusArg> for ActionCardStatus {
    fn from(v: CardStatusArg) -> Self {
        match v {
            CardStatusArg::Pending => Self::Pending,
            CardStatusArg::Resolved => Self::Resolved,
            CardStatusArg::Dismissed => Self::Dismissed,
            CardStatusArg::Expired => Self::Expired,
        }
    }
}

#[derive(Debug, Subcommand)]
enum CrewmateAction {
    /// Create a crewmate with its own ongoing session.
    Create {
        /// Short lowercase name (for example `ci-steward`).
        slug: String,
        /// Name to show.
        #[arg(long)]
        name: Option<String>,
        /// What this crewmate is for.
        #[arg(long, default_value = "Autonomous workspace steward")]
        role: String,
        /// Model for this crewmate (default: your usual model).
        #[arg(long)]
        model: Option<String>,
        /// Most it may spend per day, in US dollars.
        #[arg(long, value_parser = parse_budget_usd)]
        daily_budget_usd: Option<f64>,
        /// Extra instructions added to every turn.
        #[arg(long)]
        overlay: Option<String>,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// List crewmates.
    List {
        /// Only show records with this status.
        #[arg(long, value_enum)]
        status: Option<CrewmateStatusArg>,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show one crewmate.
    Show {
        /// Crewmate name or ID.
        slug_or_id: String,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Pause, resume or archive a crewmate.
    Status {
        /// Crewmate name or ID.
        slug_or_id: String,
        /// New status.
        #[arg(value_enum)]
        status: CrewmateStatusArg,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Send a message to a crewmate and show its reply.
    Send {
        /// Crewmate name or ID.
        slug_or_id: String,
        /// The message to send.
        prompt: String,
        /// Print each event as one line of JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum MemoryAction {
    /// Remember a fact, with how far it can be trusted.
    Record {
        /// Short name for the fact.
        key: String,
        /// The fact itself.
        content: String,
        /// Session to record it in (default: the latest, or a new one).
        #[arg(long)]
        session: Option<String>,
        /// Crewmate name or ID.
        #[arg(long)]
        crewmate: Option<String>,
        /// How far the fact can be trusted.
        #[arg(long, value_enum, default_value_t = MemoryTierArg::VerifiedFact)]
        tier: MemoryTierArg,
        /// Files the fact is about. epiCradle marks it out of date if they change or vanish.
        #[arg(long = "path")]
        paths: Vec<String>,
        /// Mark the fact as approved by a person.
        #[arg(long)]
        human_approved: bool,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// List remembered facts.
    List {
        /// Only show records for this crewmate (name or ID).
        #[arg(long)]
        crewmate: Option<String>,
        /// Only show records with this status.
        #[arg(long, value_enum)]
        status: Option<MemoryStatusArg>,
        /// Check each fact's files and mark facts whose files are gone as out of date.
        #[arg(long)]
        check_staleness: bool,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Raise a fact's trust level, with a person's approval.
    Promote {
        /// Fact ID.
        id: String,
        /// New trust level.
        #[arg(long, value_enum, default_value_t = MemoryTierArg::VerifiedFact)]
        tier: MemoryTierArg,
        /// Who approves this.
        #[arg(long, default_value = "operator")]
        by: String,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum ArtifactAction {
    /// Save an output (a file or text) as a new version, with proof of where it came from.
    Publish {
        /// Short name, shared by all versions.
        slug: String,
        /// Title to show.
        #[arg(long)]
        title: Option<String>,
        /// What kind of output it is.
        #[arg(long, value_enum, default_value_t = ArtifactKindArg::Report)]
        kind: ArtifactKindArg,
        /// File type (MIME type).
        #[arg(long, default_value = "text/markdown")]
        media_type: String,
        /// File to save (use this or `--content`).
        #[arg(long)]
        file: Option<PathBuf>,
        /// Text to save (use this or `--file`).
        #[arg(long)]
        content: Option<String>,
        /// Session that produced it (default: the latest, or a new one).
        #[arg(long)]
        session: Option<String>,
        /// Crewmate name or ID.
        #[arg(long)]
        crewmate: Option<String>,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// List saved outputs.
    List {
        /// Only show outputs with this name.
        #[arg(long)]
        slug: Option<String>,
        /// Most records to show.
        #[arg(long, default_value_t = 30)]
        limit: usize,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show a saved output and check that it is unchanged.
    Show {
        /// Output ID or name (the latest version).
        id_or_slug: String,
        /// Write the verified contents to this file.
        #[arg(long)]
        out: Option<PathBuf>,
        /// Print details and a text preview as JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum InboxAction {
    /// List the requests in your inbox.
    List {
        /// Only show records with this status.
        #[arg(long, value_enum)]
        status: Option<CardStatusArg>,
        /// Most records to show.
        #[arg(long, default_value_t = 30)]
        limit: usize,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Add a request to the inbox.
    Create {
        /// Headline.
        title: String,
        /// Details.
        summary: String,
        /// What kind of request it is.
        #[arg(long, value_enum, default_value_t = CardKindArg::Decision)]
        kind: CardKindArg,
        /// How urgent it is.
        #[arg(long, value_enum, default_value_t = AttentionArg::ActionRequired)]
        attention: AttentionArg,
        /// Related session (default: the latest, or a new one).
        #[arg(long)]
        session: Option<String>,
        /// Crewmate name or ID.
        #[arg(long)]
        crewmate: Option<String>,
        /// Extra data, as JSON text.
        #[arg(long)]
        payload: Option<String>,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Answer or dismiss a request.
    Resolve {
        /// Request ID.
        id: String,
        /// Your answer (for example `approve`, `reject` or `dismiss`).
        #[arg(long)]
        choice: String,
        /// Who is answering.
        #[arg(long, default_value = "operator")]
        by: String,
        /// A note to keep with the answer.
        #[arg(long)]
        note: Option<String>,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum TelemetryAction {
    /// Write a session as OpenTelemetry trace data.
    Export {
        /// Session ID.
        id: String,
        /// File to write (default: print to the screen).
        #[arg(long)]
        out: Option<PathBuf>,
        /// Send the data to this collector URL instead (for example `http://localhost:4318/v1/traces`).
        #[arg(long)]
        endpoint: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum PolicyAction {
    /// Sign a `.cedar` rules file into a bundle that epiCradle will trust.
    Sign {
        /// The `.cedar` rules file to sign.
        file: PathBuf,
        /// Who is issuing the bundle (recorded in it).
        #[arg(long, default_value = "enterprise-security")]
        issuer: String,
        /// Name of the signing key (recorded in the bundle).
        #[arg(long, default_value = "org-key-1")]
        key_id: String,
        /// Key to sign with: a shared secret, `@FILE`, `env:NAME` or `ed25519-seed:<hex>` (or set
        /// `EPICRADLE_POLICY_SECRET`). Prefer `@FILE` or the environment over typing it on the command line.
        #[arg(long, env = "EPICRADLE_POLICY_SECRET")]
        secret: Option<String>,
        /// Read the secret from this file.
        #[arg(long)]
        secret_file: Option<PathBuf>,
        /// Bundle version. epiCradle rejects a version older than the newest it has accepted for this key.
        #[arg(long, default_value_t = 1)]
        bundle_version: u32,
        /// Lock the rules so a workspace's own `.epicradle/policy.cedar` cannot override them.
        #[arg(long)]
        locked: bool,
        /// Where to write the signed bundle.
        #[arg(long)]
        out: PathBuf,
    },
    /// Check a signed bundle against its key.
    Verify {
        /// The signed bundle file.
        bundle: PathBuf,
        /// Key to check with: a shared secret, `@FILE`, `env:NAME` or `ed25519:<hex>` (or set
        /// `EPICRADLE_POLICY_SECRET`).
        #[arg(long, env = "EPICRADLE_POLICY_SECRET")]
        secret: Option<String>,
        /// Read the secret from this file.
        #[arg(long)]
        secret_file: Option<PathBuf>,
    },
    /// Make a new key pair for signing bundles.
    Keygen,
}

#[derive(Debug, Subcommand)]
enum SwarmAction {
    /// Ask the model for the steps of a goal and check them, without running anything.
    Plan {
        /// The goal to split into steps.
        goal: String,
        /// Skip the model and print a fixed example plan. Works offline.
        #[arg(long)]
        template: bool,
        /// Print the plan as a Mermaid diagram.
        #[arg(long)]
        mermaid: bool,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Run the steps for a goal in parallel with several workers.
    Run {
        /// The goal to carry out.
        goal: String,
        /// Skip the model and run a fixed example plan instead of a planned one.
        #[arg(long)]
        template: bool,
        /// Most workers running at once.
        #[arg(long, default_value_t = epicradle_runtime::kernel::worker_limit())]
        max_concurrency: usize,
        /// Give each worker its own copy of the repository (a git worktree, removed afterwards).
        #[arg(long)]
        isolated: bool,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum InspectTarget {
    /// Show the instructions and settings loaded for this workspace, and whether they pass the checks.
    Context {
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show a map of the repository: the most important files and symbols.
    Map {
        /// Rough size limit for the map, in tokens.
        #[arg(long, default_value_t = 1200)]
        max_tokens: usize,
        /// A file or folder to put first.
        #[arg(long)]
        focus: Option<String>,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigAction {
    /// Show the settings in effect (global and workspace combined).
    Show {
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Save a setting. Effort settings always live in the operator's global file.
    /// Use `effort_policy` (`manual`, `lower`, or `bounded:high` for example) to control automatic changes.
    /// Prefix `effort` or `effort_policy` with `orchestrator_`, `coder_`, `lite_` or `reviewer_` for role defaults.
    /// Settings you can change: `model`, `orchestrator`, `coder`, `lite`, `reviewer`, `lmstudio_url`, `lmstudio_servers.<name>`, `providers.custom.<name>`, `ollama_url`, `llamacpp_url`, `bedrock_region`, `vertex_project`, `vertex_location`, `anthropic_base_url`, `openai_base_url`, `gemini_base_url`, `provider`, `budget_usd`, `max_steps`, `raw`, `auto_approve`, `policy_bundle`, `theme`, `effort`, `speed`, `service_tier`, `inference_geo`, `verbosity`, `web_search`, `x_search`, `web_fetch`, `file_search`, `code_execution`, `refusal_fallback`.
    Set {
        /// Setting name.
        key: String,
        /// New value.
        value: String,
        /// Scope to this workspace. Effort keys use its canonical path in global config;
        /// other permitted keys go in this workspace's `.epicradle/config.json`.
        #[arg(long)]
        workspace_scope: bool,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum HarnessExportFormat {
    ClaudeMd,
    AgentsMd,
    Json,
}

#[derive(Debug, Subcommand)]
enum ExportTarget {
    /// Write this workspace's loaded instructions as `CLAUDE.md`, `AGENTS.md` or JSON.
    Harness {
        /// File format: `claude-md`, `agents-md` or `json`.
        #[arg(long, value_enum, default_value_t = HarnessExportFormat::ClaudeMd)]
        format: HarnessExportFormat,
        /// File to write. For `claude-md` and `agents-md` only a marked block is replaced; your other text stays. Without it, print to the screen.
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum SessionExportFormat {
    Markdown,
    Otlp,
}

#[derive(Debug, Subcommand)]
enum SessionsAction {
    /// List recent sessions, newest first.
    List {
        /// Most sessions to show.
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// Print the sessions as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Search the text of saved sessions.
    Search {
        /// Words to search for.
        query: String,
        /// Most results to show.
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Show what happened in a session.
    Show {
        /// Session ID.
        id: String,
    },
    /// Show a session's pending and settled model charges as JSON.
    Attempts {
        /// Session ID.
        id: String,
        /// Only show charges that are not settled yet.
        #[arg(long)]
        unresolved: bool,
    },
    /// Settle a pending model charge against your provider's billing record.
    ConfirmAttempt {
        /// Session ID.
        id: String,
        /// ID of the charge to settle (see `epicradle sessions attempts`).
        attempt: String,
        /// Revision number shown for that charge.
        #[arg(long)]
        revision: u64,
        /// Actual cost from the billing record, in millionths of a US dollar.
        #[arg(long)]
        microdollars: u64,
    },
    /// Copy a session up to a chosen point and continue from there.
    Fork {
        /// ID of the session to copy.
        id: String,
        /// Event number to copy up to.
        #[arg(long)]
        at: u64,
    },
    /// Shrink a long session's saved history so it fits the model again, without losing anything.
    Compact {
        /// Session ID.
        id: String,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Write a session out as a Markdown transcript or as trace data.
    Export {
        /// Session ID.
        id: String,
        /// `markdown` for a transcript, `otlp` for trace data.
        #[arg(long, value_enum, default_value_t = SessionExportFormat::Markdown)]
        format: SessionExportFormat,
        /// File to write (default: print to the screen).
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

/// Accepts a finite, non-negative dollar amount. `NaN` would disable the breaker, since no
/// spend compares greater than it.
fn parse_model_setting(raw: &str) -> Result<(String, String), String> {
    let (key, value) = raw
        .split_once('=')
        .ok_or_else(|| "expected KEY=VALUE, such as `speed=fast`".to_owned())?;
    // Checked now so a typo stops the run before any work starts.
    epicradle_types::ModelSettings::default().set(key.trim(), value.trim())?;
    Ok((key.trim().to_owned(), value.trim().to_owned()))
}

fn parse_budget_usd(raw: &str) -> Result<f64, String> {
    let value: f64 = raw
        .trim()
        .parse()
        .map_err(|_| format!("`{raw}` is not a number"))?;
    if value.is_finite() && value >= 0.0 {
        Ok(value)
    } else {
        Err("the budget must be a finite, non-negative number of dollars".into())
    }
}

/// How `epicradle` looks for a loaded LM Studio model when none is configured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StudioProbe {
    No,
    /// Wait (briefly) before the first turn, for commands that run one at once.
    Blocking,
    /// Start at once and apply the model when the probe answers.
    Background,
}

/// True if a model spec from the config file may be used with the `--provider` the user gave.
/// Without an explicit provider every spec fits.
fn spec_fits_provider(spec: &str, provider: Option<&str>, cfg: &ProviderEndpointsConfig) -> bool {
    let Some(provider) = provider.filter(|p| *p != "auto") else {
        return true;
    };
    let (endpoint, _) = parse_configured_spec(spec, "", cfg);
    endpoint.is_empty()
        || endpoint == provider
        || (provider == "lmstudio" && endpoint.starts_with("lmstudio@"))
}

/// Looks for a single loaded LM Studio model without holding up startup, and uses it as the
/// orchestrator model if none has been chosen by then.
fn spawn_studio_autodetect(kernel: Arc<dyn KernelService>) {
    tokio::spawn(async move {
        let Ok(result) = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            kernel.discover_models_for_provider("lmstudio".into()),
        )
        .await
        else {
            return;
        };
        if result.error.is_some() {
            return;
        }
        if let Some(spec) = sole_loaded_model(&result.models) {
            let mut classes = kernel.model_classes();
            if classes.orchestrator.is_none() {
                classes.orchestrator = Some(spec);
                let _ = kernel.set_model_classes(classes);
            }
        }
    });
}

// A loaded chat model is usable immediately. Never guess between multiple residents.
fn sole_loaded_model(models: &[epicradle_types::DiscoveredModel]) -> Option<String> {
    let mut loaded = models
        .iter()
        .filter(|m| m.local && m.loaded && m.supports_tools != Some(false));
    let first = loaded.next()?;
    loaded.next().is_none().then(|| first.spec.clone())
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    if let Err(err) = color_eyre::install() {
        eprintln!("epicradle: {err}");
        return std::process::ExitCode::from(exit::GENERAL);
    }
    match run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(report) => {
            let code = exit::code_for(&report);
            if report.downcast_ref::<exit::ExitFailure>().is_some() {
                eprintln!("Error: {report}");
            } else {
                eprintln!("Error: {report:?}");
            }
            std::process::ExitCode::from(code)
        }
    }
}

/// The top-level commands in the order people use them. A command missing here is still shown,
/// under "More commands".
const COMMAND_GROUPS: &[(&str, &[&str])] = &[
    ("Get started", &["init", "doctor", "models", "config"]),
    (
        "Start and run (`epicradle` alone starts an interactive session)",
        &["resume", "exec", "sessions", "skill", "web"],
    ),
    (
        "Work with a team",
        &[
            "delegate", "swarm", "mission", "crewmate", "inbox", "schedule",
        ],
    ),
    (
        "Administration and integration",
        &[
            "policy",
            "sandbox",
            "plugins",
            "grants",
            "pack",
            "mesh",
            "channel",
            "deploy",
            "artifact",
            "memory",
            "telemetry",
            "eval",
            "reflect",
            "evolve",
            "export",
            "inspect",
            "acp",
            "openai",
            "daemon",
        ],
    ),
];

/// Wraps `text` to `width` columns, indenting every line after the first by `indent`.
fn wrap_hanging(text: &str, indent: usize, width: usize) -> String {
    let mut out = String::new();
    let mut line_len = indent;
    for (i, word) in text.split_whitespace().enumerate() {
        if i > 0 && line_len + 1 + word.len() > width {
            out.push('\n');
            out.push_str(&" ".repeat(indent));
            line_len = indent;
        } else if i > 0 {
            out.push(' ');
            line_len += 1;
        }
        out.push_str(word);
        line_len += word.len();
    }
    out
}

/// The top-level help: commands in the groups above instead of one flat list.
fn grouped_help_template(cmd: &clap::Command) -> String {
    let describe = |name: &str| -> Option<String> {
        let sub = cmd.find_subcommand(name).filter(|c| !c.is_hide_set())?;
        let about = sub.get_about().map_or_default(ToString::to_string);
        let aliases: Vec<_> = sub.get_visible_aliases().collect();
        let alias = if aliases.is_empty() {
            String::new()
        } else {
            format!(" (also: {})", aliases.join(", "))
        };
        Some(format!(
            "  {name:<10} {}",
            wrap_hanging(&format!("{about}{alias}"), 13, 100)
        ))
    };
    let mut listed: Vec<&str> = vec!["help"];
    let mut text = String::new();
    for (heading, names) in COMMAND_GROUPS {
        text.push_str(heading);
        text.push_str(":\n");
        for name in *names {
            if let Some(line) = describe(name) {
                text.push_str(&line);
                text.push('\n');
                listed.push(name);
            }
        }
        text.push('\n');
    }
    let rest: Vec<String> = cmd
        .get_subcommands()
        .filter(|c| !c.is_hide_set() && !listed.contains(&c.get_name()))
        .filter_map(|c| describe(c.get_name()))
        .collect();
    if !rest.is_empty() {
        text.push_str("More commands:\n");
        text.push_str(&rest.join("\n"));
        text.push_str("\n\n");
    }
    text.push_str("Run `epicradle help <command>` for the details of one command.\n");
    // The template language treats braces as tags.
    let text = text.replace('{', "{{").replace('}', "}}");
    format!(
        "{{about-with-newline}}\n{{usage-heading}} {{usage}}\n\n{text}\nOptions:\n{{options}}\n\n{{after-help}}"
    )
}

fn grouped_command() -> clap::Command {
    let cmd = Cli::command();
    let template = grouped_help_template(&cmd);
    cmd.help_template(template)
}

async fn run() -> color_eyre::Result<()> {
    let mut cli =
        Cli::from_arg_matches(&grouped_command().get_matches()).unwrap_or_else(|err| err.exit());
    #[cfg(all(feature = "local-voice", unix))]
    if let Some(Commands::Voice { action }) = &cli.command {
        let root = resolve_data_dir(cli.data_dir.as_deref());
        return epicradle_tui::runner::voice_command(action, &root)
            .await
            .map_err(|e| color_eyre::eyre::eyre!("{e}"));
    }
    if cli.openai {
        cli.providers.push("openai".into());
    }
    if cli.providers.iter().any(|p| p.trim().is_empty()) {
        bail!("Expected a provider name");
    }
    cli.providers = epicradle_runtime::provider::provider_ids(std::mem::take(&mut cli.providers));
    cli.provider = cli.providers.first().cloned();
    if cli.providers.len() > 1 && cli.providers.iter().any(|p| p == "auto") {
        bail!("Choose named providers or use --provider auto by itself");
    }
    if let Some(Commands::Models { provider_args, .. }) = &mut cli.command {
        if provider_args.iter().any(|name| name.trim().is_empty()) {
            bail!("Expected a provider name");
        }
        let named = cli
            .providers
            .iter()
            .filter(|p| p.as_str() != "auto")
            .cloned();
        *provider_args =
            epicradle_runtime::provider::provider_ids(named.chain(provider_args.iter().cloned()));
    }
    if let Some(Commands::OpenAi { action }) = &cli.command {
        return openai::run(&cli, action).await;
    }
    cli.policy_secret = secrets::resolve(
        "--policy-secret",
        cli.policy_secret.as_deref(),
        cli.policy_secret_file.as_deref(),
    )?;
    cli.auth_token = secrets::resolve(
        "--auth-token",
        cli.auth_token.as_deref(),
        cli.auth_token_file.as_deref(),
    )?;

    let workspace = match cli.workspace {
        Some(ref w) => w.clone(),
        None => env::current_dir().wrap_err("read current working directory")?,
    };
    // Keep chat history scoped to the same workspace for "." and absolute paths.
    let workspace = fs::canonicalize(&workspace).unwrap_or(workspace);
    let data_dir = resolve_data_dir(cli.data_dir.as_deref());
    access::select_provider(&cli, &workspace).await?;
    // Skills in the user's own folders (see the README) are read by every later harness load.
    epicradle_harness::set_user_skill_roots(epicradle_harness::default_user_skill_roots(&data_dir));

    // A global config that does not parse used to load as defaults, silently dropping its
    // policy bundle, budget and approval settings. Refuse to run instead; `config` stays
    // available so the file can be inspected and repaired.
    if !matches!(cli.command, Some(Commands::Config { .. }))
        && let Err(err) = EpiCradleConfig::load_file(&EpiCradleConfig::global_path(&data_dir))
    {
        bail!("{err}. Fix or remove the file before running epiCradle.");
    }
    if let Err(err) = EpiCradleConfig::load_file(&EpiCradleConfig::workspace_path(&workspace)) {
        eprintln!("epicradle: ignoring workspace config: {err}");
    }
    #[cfg(unix)]
    if cli.attach.is_some() {
        // The daemon enforces its own policy and budget; these flags would silently do nothing.
        let ignored: Vec<&str> = [
            ("--policy-bundle", cli.policy_bundle.is_some()),
            ("--policy-secret", cli.policy_secret.is_some()),
            ("--budget-usd", cli.budget_usd.is_some()),
            ("--effort", cli.effort.is_some()),
            ("--setting", !cli.settings.is_empty()),
        ]
        .into_iter()
        .filter_map(|(flag, set)| set.then_some(flag))
        .collect();
        if !ignored.is_empty() {
            bail!(
                "{} cannot be used with --attach: the daemon enforces its own policy and budget. \
                 Pass them to `epicradle daemon` instead.",
                ignored.join(", ")
            );
        }
    }
    let cfg = EpiCradleConfig::load_merged(&data_dir, &workspace);
    if cli.openai
        && cli
            .model
            .as_deref()
            .is_some_and(|m| !spec_fits_provider(m, cli.provider.as_deref(), &cfg.providers))
    {
        bail!("--openai requires a bare model ID or openai/model");
    }
    cli.qualified_model_explicit = cli
        .model
        .as_deref()
        .is_some_and(|m| !parse_configured_spec(m, "", &cfg.providers).0.is_empty());
    let explicit_cli_provider = cli.providers.first().map(String::as_str);
    if cli.provider.is_none()
        && let Some(p) = cfg.provider.as_deref()
    {
        cli.provider = Some(canonical_provider(&p.trim().to_ascii_lowercase()).to_owned());
    }
    let selected =
        if cli.providers.is_empty() && !matches!(cli.command, Some(Commands::Config { .. })) {
            cli.provider.as_slice()
        } else {
            cli.providers.as_slice()
        };
    for id in selected {
        if id != "auto"
            && !KNOWN_PROVIDER_IDS.contains(&id.as_str())
            && !cfg.providers.custom.contains_key(id)
        {
            bail!("Unknown provider `{id}`. Run `epicradle models` to see configured providers.");
        }
    }
    let mut studio_probe = StudioProbe::No;
    if cli.model.is_none() {
        // An explicit `--provider` wins over a model the config file names for another one.
        let fits = |spec: &&String| spec_fits_provider(spec, explicit_cli_provider, &cfg.providers);
        cli.model = cfg
            .model_classes
            .orchestrator
            .iter()
            .find(fits)
            .or_else(|| cfg.model.iter().find(fits))
            .cloned();
        let endpoint = cli
            .model
            .as_ref()
            .map_or_default(|spec| parse_configured_spec(spec, "", &cfg.providers).0);
        let use_studio = match explicit_cli_provider {
            Some("lmstudio") => true,
            Some("auto") | None => {
                endpoint == "lmstudio"
                    || (endpoint.is_empty()
                        && matches!(cli.provider.as_deref(), None | Some("auto" | "lmstudio")))
            }
            _ => false,
        };
        if use_studio && !endpoint.starts_with("lmstudio@") && cli.attach.is_none() {
            studio_probe = match &cli.command {
                // A turn runs right away, so the model has to be known first.
                Some(
                    Commands::Exec { .. }
                    | Commands::Skill {
                        action: skill::SkillAction::Run { .. },
                    },
                ) => StudioProbe::Blocking,
                // Interactive and server modes start at once and pick the model up later.
                None | Some(Commands::Resume { .. } | Commands::Web { .. }) => {
                    StudioProbe::Background
                }
                #[cfg(unix)]
                Some(Commands::Daemon { .. }) => StudioProbe::Background,
                _ => StudioProbe::No,
            };
        }
        if matches!(studio_probe, StudioProbe::Blocking) {
            let hub = ConnectLlmProvider::hub(&cfg.providers, "lmstudio/")?;
            if let Ok(result) = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                hub.discover_models_for_provider("lmstudio"),
            )
            .await
                && result.error.is_none()
                && let Some(spec) = sole_loaded_model(&result.models)
            {
                cli.model = Some(spec);
            }
        }
    }
    if cli.model.is_none()
        && let Some(provider @ ("openai-chat" | "openai")) = cli.provider.as_deref()
    {
        cli.model = Some(format!("{provider}/gpt-6.3-astra"));
    }
    if cli.budget_usd.is_none() {
        cli.budget_usd = cfg.budget_usd;
    }
    if !cli.raw && !cli.no_raw && cfg.raw.unwrap_or(false) {
        cli.raw = true;
    }
    if !cli.auto_approve && !cli.no_auto_approve && cfg.auto_approve.unwrap_or(false) {
        cli.auto_approve = true;
    }
    if cli.policy_bundle.is_none() {
        cli.policy_bundle = cfg.policy_bundle.clone();
    }
    if cli.theme.is_none() {
        cli.theme = cfg.theme.clone();
    }
    {
        let mut launch = epicradle_types::ModelSettings {
            effort: cli.effort,
            ..epicradle_types::ModelSettings::default()
        };
        for (key, value) in &cli.settings {
            launch
                .set(key, value)
                .map_err(|e| color_eyre::eyre::eyre!("{e}"))?;
        }
        epicradle_runtime::set_launch_model_settings(launch);
    }

    match &cli.command {
        #[cfg(all(feature = "local-voice", unix))]
        Some(Commands::Voice { .. }) => unreachable!("handled before loading the workspace"),
        Some(Commands::OpenAi { .. }) => unreachable!("handled before loading the workspace"),
        Some(Commands::Skill { action }) => {
            skill::command(&cli, &workspace, &data_dir, action).await
        }
        Some(Commands::Grants { action }) => grants::command(&cli, &workspace, &data_dir, action),
        Some(Commands::Plugins { json, check }) => {
            if cli.attach.is_some() {
                bail!("Run `epicradle plugins` on the machine that owns the workspace.");
            }
            plugins::command(&workspace, &data_dir, *json, *check)
        }
        Some(Commands::Sandbox { action }) => {
            access::command(&cli, &workspace, &data_dir, action).await
        }
        Some(Commands::Config { action }) => run_config(&workspace, &data_dir, action),
        Some(Commands::Init { force }) => run_init(&workspace, *force),
        Some(Commands::Doctor {
            json,
            require_sandbox,
            verify_blobs,
            ..
        }) => {
            let mut checks = epicradle_sandbox::SandboxChecks::default();
            let sandbox = checks.probe().await;
            run_doctor(
                &cli,
                &workspace,
                &data_dir,
                *json,
                *verify_blobs,
                &checks,
                sandbox.as_ref().err(),
            )?;
            if *require_sandbox {
                sandbox.wrap_err("OS sandbox required for shell commands and hooks")?;
            }
            Ok(())
        }
        Some(Commands::Models {
            provider_args,
            json,
        }) => run_models(&cli, &workspace, &data_dir, provider_args, *json).await,
        Some(Commands::Inspect {
            target: InspectTarget::Context { json },
        }) => run_inspect_context(&workspace, *json),
        Some(Commands::Inspect {
            target:
                InspectTarget::Map {
                    max_tokens,
                    focus,
                    json,
                },
        }) => run_inspect_map(&workspace, *max_tokens, focus.as_deref(), *json),
        Some(Commands::Acp {
            action: Some(action),
        }) => {
            if cli.policy_bundle.is_some() {
                bail!("External ACP runs cannot enforce signed policy bundles.");
            }
            if cli.attach.is_some() {
                bail!("Run `epicradle acp run` locally without --attach.");
            }
            action.run(&workspace).await
        }
        Some(Commands::Acp { action: None }) => {
            let kernel = resolve_service(&cli, &workspace, &data_dir, cli.auto_approve).await?;
            tokio::select! {
                res = acp::run_acp_stdio(kernel, &workspace) => res,
                () = signals::termination() => Ok(()),
            }
        }
        #[cfg(unix)]
        Some(Commands::Daemon {
            socket,
            tcp,
            stdio,
            allow_cleartext_remote,
            web,
        }) => {
            let (shared_provider, shared_classes) =
                build_provider_hub(&cli, &workspace, &data_dir)?;
            let kernel: Arc<dyn KernelService> = build_kernel_with_provider(
                &workspace,
                &data_dir,
                Arc::clone(&shared_provider),
                shared_classes.clone(),
                approval_mode_for_cli(&cli, cli.auto_approve),
                cli.budget_usd,
                cli.policy_bundle.as_deref(),
                cli.policy_secret.as_deref(),
                cli.dev,
            )?;
            if studio_probe == StudioProbe::Background {
                spawn_studio_autodetect(Arc::clone(&kernel));
            }
            let cancel = CancellationToken::new();
            signals::cancel_on_termination(cancel.clone());
            if *stdio {
                epicradle_runtime::run_stdio_daemon_server(kernel, cancel).await?;
                return Ok(());
            }
            if let Some(web_bind) = web {
                let web_factory = build_web_kernel_factory(
                    &cli,
                    &data_dir,
                    cli.auto_approve,
                    Arc::clone(&shared_provider),
                    shared_classes.clone(),
                );
                let bot_factory = build_bot_kernel_factory(
                    &cli,
                    &data_dir,
                    cli.auto_approve,
                    shared_provider,
                    shared_classes,
                );
                let web_handle = epicradle_web::spawn_web_server(
                    Arc::clone(&kernel),
                    epicradle_web::WebServerConfig {
                        command_catalog: command_catalog(),
                        bind: *web_bind,
                        auth_token: cli.auth_token.clone(),
                        workspace_path: Some(workspace.clone()),
                        data_dir: Some(data_dir.clone()),
                        kernel_factory: Some(web_factory),
                        bot_kernel_factory: Some(bot_factory),
                        ..epicradle_web::WebServerConfig::default()
                    },
                    cancel.child_token(),
                )
                .await?;
                println!(
                    "epiCradle Web Mission Control listening on {}",
                    web_handle.dashboard_url()
                );
            }
            if let Some(addr) = tcp {
                println!("epiCradle TCP mesh daemon listening on {addr}");
                // Without a configured token the daemon makes one, even on loopback. Clients on
                // this machine find it in the token file under the data directory.
                let token_file = epicradle_runtime::tcp_token_file(&data_dir);
                if cli.auth_token.is_none() {
                    println!(
                        "No --auth-token set; generated one in {}",
                        token_file.display()
                    );
                }
                epicradle_runtime::run_tcp_daemon_server_with_options(
                    kernel,
                    *addr,
                    epicradle_runtime::TcpDaemonOptions {
                        auth_token: cli.auth_token.clone(),
                        allow_cleartext_remote: *allow_cleartext_remote,
                        token_file: Some(token_file),
                    },
                    cancel,
                )
                .await?;
                return Ok(());
            }
            let sock_path = socket
                .clone()
                .unwrap_or_else(|| data_dir.join("epicradle.sock"));
            println!("epiCradle daemon listening on {}", sock_path.display());
            epicradle_runtime::run_daemon_server(kernel, &sock_path, cancel).await?;
            Ok(())
        }
        Some(Commands::Web { bind }) => {
            let is_remote = cli.attach.is_some();
            let (kernel, ws_path, factory, bot_factory): (Arc<dyn KernelService>, _, _, _) =
                if is_remote {
                    (
                        resolve_service(&cli, &workspace, &data_dir, cli.auto_approve).await?,
                        None,
                        None,
                        None,
                    )
                } else {
                    let (shared_provider, shared_classes) =
                        build_provider_hub(&cli, &workspace, &data_dir)?;
                    let k = build_kernel_with_provider(
                        &workspace,
                        &data_dir,
                        Arc::clone(&shared_provider),
                        shared_classes.clone(),
                        approval_mode_for_cli(&cli, cli.auto_approve),
                        cli.budget_usd,
                        cli.policy_bundle.as_deref(),
                        cli.policy_secret.as_deref(),
                        cli.dev,
                    )?;
                    let f = build_web_kernel_factory(
                        &cli,
                        &data_dir,
                        cli.auto_approve,
                        Arc::clone(&shared_provider),
                        shared_classes.clone(),
                    );
                    let bf = build_bot_kernel_factory(
                        &cli,
                        &data_dir,
                        cli.auto_approve,
                        shared_provider,
                        shared_classes,
                    );
                    (
                        k as Arc<dyn KernelService>,
                        Some(workspace.clone()),
                        Some(f),
                        Some(bf),
                    )
                };
            if studio_probe == StudioProbe::Background {
                spawn_studio_autodetect(Arc::clone(&kernel));
            }
            let cancel = CancellationToken::new();
            signals::cancel_on_termination(cancel.clone());
            let handle = epicradle_web::spawn_web_server(
                kernel,
                epicradle_web::WebServerConfig {
                    command_catalog: command_catalog(),
                    bind: *bind,
                    auth_token: cli.auth_token.clone(),
                    workspace_path: ws_path,
                    data_dir: Some(data_dir.clone()),
                    kernel_factory: factory,
                    bot_kernel_factory: bot_factory,
                    ..epicradle_web::WebServerConfig::default()
                },
                cancel,
            )
            .await?;
            println!(
                "epiCradle Web Mission Control listening on {}",
                handle.dashboard_url()
            );
            let _ = handle.task.await;
            Ok(())
        }
        Some(Commands::Swarm {
            action:
                SwarmAction::Plan {
                    goal,
                    template,
                    mermaid,
                    json,
                },
        }) => {
            let dag = if *template {
                epicradle_swarm::SpecDag::fixed_example_for_goal(goal)
            } else {
                let kernel = resolve_service(&cli, &workspace, &data_dir, cli.auto_approve).await?;
                plan_goal(kernel.as_ref(), goal).await?
            };
            run_swarm_plan(&dag, *mermaid, *json)
        }
        Some(Commands::Swarm {
            action:
                SwarmAction::Run {
                    goal,
                    template,
                    max_concurrency,
                    isolated,
                    json,
                },
        }) => {
            let kernel = resolve_service(&cli, &workspace, &data_dir, cli.auto_approve).await?;
            let dag = if *template {
                epicradle_swarm::SpecDag::fixed_example_for_goal(goal)
            } else {
                plan_goal(kernel.as_ref(), goal).await?
            };
            run_swarm_run(kernel, goal, dag, *max_concurrency, *isolated, *json).await
        }
        Some(Commands::Delegate {
            agent,
            task,
            session,
            json,
        }) => {
            let kernel = resolve_service(&cli, &workspace, &data_dir, cli.auto_approve).await?;
            run_delegate(kernel, agent, task, session.as_deref(), *json).await
        }
        Some(Commands::Export {
            target: ExportTarget::Harness { format, out },
        }) => run_export_harness(&workspace, *format, out.as_deref()),
        Some(Commands::Eval { json }) => {
            let kernel = build_kernel(&cli, &workspace, &data_dir, cli.auto_approve)?;
            run_eval(kernel.as_ref(), *json)
        }
        Some(Commands::Reflect { session, json }) => {
            let kernel = resolve_service(&cli, &workspace, &data_dir, cli.auto_approve).await?;
            run_reflect(kernel, session.as_deref(), *json).await
        }
        Some(Commands::Evolve {
            objective,
            mode,
            apply,
            diff,
            json,
        }) => {
            let kernel = resolve_service(&cli, &workspace, &data_dir, cli.auto_approve).await?;
            let evo_mode = match mode {
                EvolveModeArg::Static => EvolutionMode::Static,
                EvolveModeArg::Probe => EvolutionMode::Probe,
            };
            run_evolve(kernel, objective.clone(), evo_mode, *apply, *diff, *json).await
        }
        Some(Commands::Telemetry { action }) => {
            let kernel = resolve_service(&cli, &workspace, &data_dir, cli.auto_approve).await?;
            run_telemetry(kernel, action).await
        }
        Some(Commands::Policy { action }) => run_policy(action),
        Some(Commands::Sessions { action }) => {
            if cli.attach.is_some() || matches!(action, SessionsAction::Compact { .. }) {
                let kernel = resolve_service(&cli, &workspace, &data_dir, cli.auto_approve).await?;
                run_sessions_via_kernel(kernel, action).await
            } else {
                run_sessions(&data_dir, action)
            }
        }
        Some(Commands::Crewmate { action }) => {
            let kernel = resolve_service(&cli, &workspace, &data_dir, cli.auto_approve).await?;
            run_crewmate(kernel, action).await
        }
        Some(Commands::Memory { action }) => {
            let kernel = resolve_service(&cli, &workspace, &data_dir, cli.auto_approve).await?;
            run_memory(kernel, &workspace, action).await
        }
        Some(Commands::Artifact { action }) => {
            let kernel = resolve_service(&cli, &workspace, &data_dir, cli.auto_approve).await?;
            run_artifact(kernel, &workspace, action).await
        }
        Some(Commands::Inbox { action }) => {
            let kernel = resolve_service(&cli, &workspace, &data_dir, cli.auto_approve).await?;
            run_inbox(kernel, &workspace, action).await
        }
        Some(Commands::Mission { action }) => {
            let kernel = resolve_service(&cli, &workspace, &data_dir, cli.auto_approve).await?;
            run_mission(kernel, action).await
        }
        Some(Commands::Schedule { action }) => {
            let kernel = resolve_service(&cli, &workspace, &data_dir, cli.auto_approve).await?;
            run_schedule(kernel, action).await
        }
        Some(Commands::Pack { action }) => run_pack(&cli, &workspace, &data_dir, action).await,
        Some(Commands::Mesh { action }) => run_mesh(&cli, &workspace, &data_dir, action).await,
        Some(Commands::Channel { action }) => {
            let kernel = resolve_service(&cli, &workspace, &data_dir, cli.auto_approve).await?;
            run_channel(kernel, action).await
        }
        Some(Commands::Deploy { action }) => {
            let kernel = resolve_service(&cli, &workspace, &data_dir, cli.auto_approve).await?;
            run_deploy(kernel, action).await
        }
        Some(Commands::Exec {
            prompt,
            session,
            continue_last,
            json,
            output_schema,
        }) => {
            let effective_prompt = read_exec_prompt(prompt.as_deref())?;
            let kernel = resolve_service(&cli, &workspace, &data_dir, cli.auto_approve).await?;
            run_exec(
                kernel,
                &workspace,
                effective_prompt,
                session.as_deref().or(cli.session.as_deref()),
                *continue_last || cli.continue_last,
                *json,
                output_schema.as_deref(),
            )
            .await
        }
        None | Some(Commands::Resume { .. }) => {
            if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
                bail!(
                    "interactive TUI requires a TTY; use `epicradle exec` for non-interactive or piped runs"
                );
            }
            let limits = BudgetLimits {
                max_usd: cli.budget_usd,
                ..BudgetLimits::default()
            };
            let kernel = resolve_service(&cli, &workspace, &data_dir, cli.auto_approve).await?;
            let session_id = resolve_chat_id(
                kernel.as_ref(),
                &workspace,
                match &cli.command {
                    Some(Commands::Resume { id }) => id.as_deref(),
                    _ => cli.session.as_deref(),
                },
                cli.continue_last || matches!(cli.command, Some(Commands::Resume { .. })),
                "Interactive Session",
            )
            .await?;
            let initial_mode = if cli.raw {
                UiMode::Raw
            } else {
                UiMode::Workspace
            };
            let initial_theme = if let Some(raw_theme) = cli.theme.as_deref() {
                ThemePreset::from_config_str(raw_theme).ok_or_else(|| {
                    color_eyre::eyre::eyre!(
                        "invalid `--theme` value `{raw_theme}` (expected {})",
                        epicradle_types::theme_keys_list()
                    )
                })?
            } else {
                ThemePreset::Dark
            };
            if studio_probe == StudioProbe::Background {
                spawn_studio_autodetect(Arc::clone(&kernel));
            }
            let model_name = kernel.model_name();
            run_tui_with_options(
                kernel,
                session_id,
                model_name,
                initial_mode,
                initial_theme,
                limits,
                TuiOptions {
                    catalog: command_catalog(),
                    config_path: cli
                        .attach
                        .is_none()
                        .then(|| EpiCradleConfig::global_path(&data_dir)),
                    continue_from_handoff: cli.handoff,
                },
            )
            .await
        }
    }
}

// Only publish the command tree and static descriptions. Argument defaults
// can contain environment values and must stay out of the UI.
fn command_catalog() -> Vec<(String, String)> {
    fn visit(parent: &clap::Command, prefix: &str, out: &mut Vec<(String, String)>) {
        for cmd in parent.get_subcommands().filter(|c| !c.is_hide_set()) {
            let name = format!("{prefix} {}", cmd.get_name());
            out.push((
                name.clone(),
                cmd.get_about().map_or_default(ToString::to_string),
            ));
            visit(cmd, &name, out);
        }
    }
    let mut catalog = Vec::new();
    visit(&Cli::command(), "epicradle", &mut catalog);
    catalog
}

fn resolve_data_dir(explicit: Option<&Path>) -> PathBuf {
    if let Some(dir) = explicit {
        return dir.to_path_buf();
    }
    if let Some(base) = BaseDirs::new() {
        return base.home_dir().join(".epicradle");
    }
    env::temp_dir().join("epicradle-data")
}

fn load_cli_bundle(
    cli: &Cli,
    data_dir: &Path,
    policy_engine: &mut PolicyEngine,
) -> color_eyre::Result<()> {
    if let Some(bundle_path) = cli.policy_bundle.as_deref() {
        let Some(secret) = cli.policy_secret.as_deref().filter(|s| !s.is_empty()) else {
            bail!("--policy-bundle requires --policy-secret (or EPICRADLE_POLICY_SECRET)");
        };
        let bytes = fs::read(bundle_path)
            .wrap_err_with(|| format!("read signed policy bundle {}", bundle_path.display()))?;
        let signed: SignedPolicyBundle =
            serde_json::from_slice(&bytes).wrap_err("parse signed policy bundle JSON")?;
        let key = BundleKey::resolve(secret).wrap_err("resolve policy bundle key")?;
        policy_engine
            .track_bundle_versions_at(&data_dir.join("policy-bundle-versions.json"))
            .wrap_err("open policy bundle version state")?;
        policy_engine
            .load_bundle(&signed, &key)
            .wrap_err("verify and enforce signed enterprise policy bundle")?;
    }

    Ok(())
}

const fn approval_mode_for_cli(cli: &Cli, auto_approve: bool) -> ApprovalMode {
    if cli.plan {
        ApprovalMode::ReadOnlyPlan
    } else if auto_approve {
        ApprovalMode::AutoApproveAll
    } else {
        ApprovalMode::AskAllMutating
    }
}

fn build_provider_hub(
    cli: &Cli,
    workspace: &Path,
    data_dir: &Path,
) -> color_eyre::Result<(Arc<dyn LlmProvider>, ModelClassConfig)> {
    let mut cfg = EpiCradleConfig::load_merged(data_dir, workspace);

    let explicit_model_spec = cli
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|model_raw| {
            let (parsed_ep, _) = parse_configured_spec(model_raw, "", &cfg.providers);
            if !parsed_ep.is_empty() {
                model_raw.to_owned()
            } else if let Some(p) = cli.provider.as_deref().filter(|p| *p != "auto") {
                format!("{p}/{model_raw}")
            } else {
                model_raw.to_owned()
            }
        });

    // An explicit `--provider` wins over config entries that name another provider.
    let explicit_provider = cli.providers.first().map(String::as_str);
    if explicit_provider.is_some() {
        let fits = |spec: &Option<String>| {
            spec.as_deref().is_none_or(|s| {
                cli.providers
                    .iter()
                    .any(|p| spec_fits_provider(s, Some(p), &cfg.providers))
            })
        };
        let classes = &mut cfg.model_classes;
        for slot in [
            &mut classes.orchestrator,
            &mut classes.coder,
            &mut classes.lite,
            &mut classes.reviewer,
        ] {
            if !fits(slot) {
                *slot = None;
            }
        }
        if !fits(&cfg.model) {
            cfg.model = None;
        }
    }

    let default_model_spec = explicit_model_spec
        .clone()
        .or_else(|| cfg.model_classes.orchestrator.clone())
        .or_else(|| cfg.model_classes.coder.clone())
        .or_else(|| cfg.model.clone())
        .unwrap_or_default();

    let (endpoint, _) = parse_configured_spec(&default_model_spec, "", &cfg.providers);
    let mut classes = cfg.model_classes;
    if let Some(ref explicit) = explicit_model_spec {
        classes.orchestrator = Some(explicit.clone());
    }
    let selected = match &cli.command {
        Some(Commands::Models { provider_args, .. }) => {
            (!provider_args.is_empty()).then(|| provider_args.clone())
        }
        Some(Commands::Doctor {
            check_credentials: false,
            ..
        }) => {
            // Do not even register a deferred reader for routine diagnostics.
            let hub = ConnectLlmProvider::hub(&cfg.providers, default_model_spec)?;
            return Ok((Arc::new(hub), classes));
        }
        Some(Commands::Doctor {
            check_credentials: true,
            ..
        }) => None,
        _ => Some(
            [
                &classes.orchestrator,
                &classes.coder,
                &classes.lite,
                &classes.reviewer,
            ]
            .into_iter()
            .flatten()
            .map(|spec| parse_configured_spec(spec, "", &cfg.providers).0)
            .chain(std::iter::once(endpoint.clone()))
            .chain(cli.providers.iter().cloned())
            .collect(),
        ),
    };
    // Only explicit all-provider diagnostics and listings probe the complete catalog.
    let selected = selected.unwrap_or_else(|| {
        epicradle_runtime::connectllm_provider::KNOWN_PROVIDER_IDS
            .iter()
            .map(|id| (*id).to_owned())
            .collect()
    });
    let hub = ConnectLlmProvider::hub_with_stored_credentials(
        &cfg.providers,
        default_model_spec,
        EpiCradleCredentials::path(data_dir),
        &selected,
    )?;
    // A multi-provider listing can still show usable accounts when another has no key.
    let listing = match &cli.command {
        Some(Commands::Models {
            provider_args,
            json: false,
        }) if std::io::stdin().is_terminal() && std::io::stderr().is_terminal() => {
            match provider_args.as_slice() {
                [id] => Some(id.as_str()),
                _ => None,
            }
        }
        _ => None,
    };
    if listing.is_some()
        || (explicit_provider.is_some_and(|p| p != "auto") || cli.qualified_model_explicit)
            && cli.attach.is_none()
            && matches!(
                cli.command,
                None | Some(
                    Commands::Resume { .. }
                        | Commands::Exec { .. }
                        | Commands::Skill {
                            action: skill::SkillAction::Run { .. }
                        }
                )
            )
    {
        let selected = if let Some(provider) = listing {
            provider
        } else if endpoint.is_empty() {
            explicit_provider.unwrap_or_default()
        } else {
            &endpoint
        };
        let id = epicradle_runtime::connectllm_provider::key_account(selected);
        if let Some(info) = hub.available_providers().into_iter().find(|p| p.id == id)
            && !info.configured
            && info.requires_api_key
            && let Some(var) = info.env_var
        {
            let base = match id {
                "anthropic" => cfg
                    .providers
                    .anthropic_base_url
                    .or_else(|| env::var("ANTHROPIC_BASE_URL").ok()),
                "gemini" => cfg
                    .providers
                    .gemini_base_url
                    .or_else(|| env::var("GEMINI_BASE_URL").ok()),
                _ => None,
            };
            let key = secrets::prompt_api_key(&var, base.as_deref())?;
            hub.set_session_key(id, key)
                .map_err(|e| color_eyre::eyre::eyre!("{e}"))?;
        }
    }
    Ok((Arc::new(hub) as Arc<dyn LlmProvider>, classes))
}

#[allow(clippy::too_many_arguments)]
fn build_kernel_with_provider_and_trust(
    workspace: &Path,
    data_dir: &Path,
    trust_dir: &Path,
    provider: Arc<dyn LlmProvider>,
    model_classes: ModelClassConfig,
    approval_mode: ApprovalMode,
    budget_usd: Option<f64>,
    policy_bundle: Option<&Path>,
    policy_secret: Option<&str>,
    tools: ToolRegistry,
    coordinator: Option<Arc<dyn CrossProjectCoordinator>>,
    harness: epicradle_harness::LoadedHarness,
) -> color_eyre::Result<Arc<LocalKernel>> {
    std::fs::create_dir_all(data_dir)?;
    let store = EventStore::open(&data_dir.join("events.db"))?;
    let cas = CasStore::open(data_dir.join("blobs"))?;
    let report = validate_tree(&harness.surface, &harness.tree);
    if !report.is_valid() {
        bail!(
            "workspace harness validation failed:\n{}",
            report.format_errors()
        );
    }
    let trust_store = TrustStore::open(trust_dir).wrap_err("open workspace trust store")?;

    let mut kernel = LocalKernel::with_trust_store(
        KernelConfig {
            workspace: workspace.to_path_buf(),
            budget_limits: BudgetLimits {
                max_usd: budget_usd,
                ..BudgetLimits::default()
            },
            approval_mode,
            max_tokens: 0,
        },
        store,
        cas,
        provider,
        tools,
        harness,
        trust_store,
    )
    .with_experience_dir(data_dir)
    // The global file lives in the root data directory, which is the trust directory; a web
    // project keeps its own sessions in a folder under it.
    .with_global_settings(trust_dir)
    .with_model_classes(model_classes);

    if let Some(coord) = coordinator {
        kernel = kernel.with_cross_project_coordinator(coord);
    }

    if let Some(bundle_path) = policy_bundle {
        let Some(secret) = policy_secret.filter(|s| !s.is_empty()) else {
            bail!("--policy-bundle requires --policy-secret (or EPICRADLE_POLICY_SECRET)");
        };
        let bytes = fs::read(bundle_path)
            .wrap_err_with(|| format!("read signed policy bundle {}", bundle_path.display()))?;
        let signed: SignedPolicyBundle =
            serde_json::from_slice(&bytes).wrap_err("parse signed policy bundle JSON")?;
        let key = BundleKey::resolve(secret).wrap_err("resolve policy bundle key")?;
        kernel = kernel
            .with_signed_policy_bundle_key(
                &signed,
                &key,
                Some(&data_dir.join("policy-bundle-versions.json")),
            )
            .wrap_err("verify and enforce signed enterprise policy bundle")?;
    }

    Ok(Arc::new(kernel))
}

/// The built-in tools. In developer mode (`--dev`) the read-only `dev_*` tools for epiCradle's own
/// database under `data_dir` are added; without it they do not exist.
fn builtin_tools(dev: bool, data_dir: &Path) -> ToolRegistry {
    let mut tools = ToolRegistry::with_builtins();
    if dev {
        epicradle_runtime::dev_tools::register_dev_tools(&mut tools, data_dir);
    }
    tools
}

#[allow(clippy::too_many_arguments)]
fn build_kernel_with_provider(
    workspace: &Path,
    data_dir: &Path,
    provider: Arc<dyn LlmProvider>,
    model_classes: ModelClassConfig,
    approval_mode: ApprovalMode,
    budget_usd: Option<f64>,
    policy_bundle: Option<&Path>,
    policy_secret: Option<&str>,
    dev: bool,
) -> color_eyre::Result<Arc<LocalKernel>> {
    build_kernel_with_provider_and_trust(
        workspace,
        data_dir,
        data_dir,
        provider,
        model_classes,
        approval_mode,
        budget_usd,
        policy_bundle,
        policy_secret,
        builtin_tools(dev, data_dir),
        None,
        load_workspace_harness(workspace)?,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_kernel_with_provider_and_tools(
    workspace: &Path,
    data_dir: &Path,
    provider: Arc<dyn LlmProvider>,
    model_classes: ModelClassConfig,
    approval_mode: ApprovalMode,
    budget_usd: Option<f64>,
    policy_bundle: Option<&Path>,
    policy_secret: Option<&str>,
    tools: ToolRegistry,
    coordinator: Option<Arc<dyn CrossProjectCoordinator>>,
) -> color_eyre::Result<Arc<LocalKernel>> {
    build_kernel_with_provider_and_trust(
        workspace,
        data_dir,
        data_dir,
        provider,
        model_classes,
        approval_mode,
        budget_usd,
        policy_bundle,
        policy_secret,
        tools,
        coordinator,
        load_workspace_harness(workspace)?,
    )
}

fn build_kernel(
    cli: &Cli,
    workspace: &Path,
    data_dir: &Path,
    auto_approve: bool,
) -> color_eyre::Result<Arc<LocalKernel>> {
    let (provider, classes) = build_provider_hub(cli, workspace, data_dir)?;
    build_kernel_with_provider(
        workspace,
        data_dir,
        provider,
        classes,
        approval_mode_for_cli(cli, auto_approve),
        cli.budget_usd,
        cli.policy_bundle.as_deref(),
        cli.policy_secret.as_deref(),
        cli.dev,
    )
}

fn build_web_kernel_factory(
    cli: &Cli,
    base_data_dir: &Path,
    auto_approve: bool,
    provider: Arc<dyn LlmProvider>,
    model_classes: ModelClassConfig,
) -> epicradle_web::KernelFactory {
    let approval_mode = approval_mode_for_cli(cli, auto_approve);
    let root_data_dir = base_data_dir.to_path_buf();
    let budget_usd = cli.budget_usd;
    let dev = cli.dev;
    let policy_bundle = cli.policy_bundle.clone();
    let policy_secret = cli.policy_secret.clone();

    Arc::new(move |ws_path: &Path| {
        let digest = epicradle_types::BlobHash::digest(ws_path.to_string_lossy().as_bytes());
        let proj_dir = root_data_dir.join("projects").join(&digest.as_str()[..16]);
        let ws_cfg = EpiCradleConfig::load_merged(&root_data_dir, ws_path);
        let merged_classes = model_classes.merge_overlay(&ws_cfg.model_classes);
        let kernel = build_kernel_with_provider_and_trust(
            ws_path,
            &proj_dir,
            &root_data_dir,
            Arc::clone(&provider),
            merged_classes,
            approval_mode,
            budget_usd,
            policy_bundle.as_deref(),
            policy_secret.as_deref(),
            builtin_tools(dev, &proj_dir),
            None,
            load_workspace_harness(ws_path).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        Ok(kernel as Arc<dyn KernelService>)
    })
}

fn build_bot_kernel_factory(
    cli: &Cli,
    base_data_dir: &Path,
    auto_approve: bool,
    provider: Arc<dyn LlmProvider>,
    model_classes: ModelClassConfig,
) -> epicradle_web::BotKernelFactory {
    let approval_mode = approval_mode_for_cli(cli, auto_approve);
    let bot_dir = base_data_dir.join("bots");
    let budget_usd = cli.budget_usd;
    let policy_bundle = cli.policy_bundle.clone();
    let policy_secret = cli.policy_secret.clone();

    Arc::new(move |coord: Arc<dyn CrossProjectCoordinator>| {
        std::fs::create_dir_all(&bot_dir).map_err(|e| format!("create bot dir: {e}"))?;
        let kernel = build_kernel_with_provider_and_tools(
            &bot_dir,
            &bot_dir,
            Arc::clone(&provider),
            model_classes.clone(),
            approval_mode,
            budget_usd,
            policy_bundle.as_deref(),
            policy_secret.as_deref(),
            ToolRegistry::for_global_bot(),
            Some(coord),
        )
        .map_err(|e| e.to_string())?;
        Ok(kernel as Arc<dyn KernelService>)
    })
}

async fn resolve_service(
    cli: &Cli,
    workspace: &Path,
    data_dir: &Path,
    auto_approve: bool,
) -> color_eyre::Result<Arc<dyn KernelService>> {
    #[cfg(unix)]
    if let Some(endpoint_uri) = cli.attach.as_deref() {
        // A loopback TCP daemon started without a token wrote one under the data directory.
        let token = cli
            .auth_token
            .clone()
            .or_else(|| epicradle_runtime::local_tcp_token_for(endpoint_uri, data_dir));
        let remote = epicradle_runtime::RemoteKernel::connect_uri(endpoint_uri, token)
            .await
            .wrap_err_with(|| format!("attach to epicradle daemon `{endpoint_uri}`"))?;
        if cli.plan {
            remote
                .set_approval_mode_sync(ApprovalMode::ReadOnlyPlan)
                .await
                .wrap_err("failed to set daemon approval mode to plan")?;
        } else if auto_approve {
            remote
                .set_approval_mode_sync(ApprovalMode::AutoApproveAll)
                .await
                .wrap_err("failed to set daemon approval mode to auto-approve")?;
        }
        return Ok(Arc::new(remote));
    }
    #[cfg(not(unix))]
    if cli.attach.is_some() {
        bail!("--attach Unix socket daemon is only supported on Unix platforms");
    }

    let local = build_kernel(cli, workspace, data_dir, auto_approve)?;
    Ok(local)
}

const MAX_EXEC_STDIN_BYTES: u64 = 1_048_576;

/// How long `epicradle exec "prompt"` waits for piped stdin to produce its first byte. A parent
/// that leaves an idle pipe open (CI runners, `ssh` without `-n`, process spawners) would
/// otherwise hang `exec` forever.
const EXEC_STDIN_FIRST_BYTE_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

fn read_exec_prompt(arg_prompt: Option<&str>) -> color_eyre::Result<String> {
    if std::io::stdin().is_terminal() {
        return read_exec_prompt_from::<std::io::Stdin>(arg_prompt, None);
    }
    let has_prompt = arg_prompt.is_some_and(|p| !p.trim().is_empty());
    if !has_prompt {
        // stdin is the prompt, so waiting for it is the point.
        return read_exec_prompt_from(arg_prompt, Some(std::io::stdin()));
    }
    if let Some(read) = read_if_it_speaks(std::io::stdin(), EXEC_STDIN_FIRST_BYTE_WAIT) {
        let bytes = read.wrap_err("read piped stdin for `epicradle exec`")?;
        return read_exec_prompt_from(arg_prompt, Some(std::io::Cursor::new(bytes)));
    }
    eprintln!(
        "epicradle exec: stdin produced no data within {}s, so it is ignored. \
         Close stdin (for example `< /dev/null`) to skip this wait.",
        EXEC_STDIN_FIRST_BYTE_WAIT.as_secs()
    );
    read_exec_prompt_from::<std::io::Stdin>(arg_prompt, None)
}

/// Reads all of `reader` (up to the exec limit plus one byte) on a helper thread, giving up
/// if the first read does not return within `first_byte_wait`. EOF counts as an answer.
fn read_if_it_speaks<R: std::io::Read + Send + 'static>(
    mut reader: R,
    first_byte_wait: std::time::Duration,
) -> Option<std::io::Result<Vec<u8>>> {
    let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<std::io::Result<Vec<u8>>>();
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let mut chunk = [0u8; 8192];
        let mut first = true;
        let result = loop {
            match reader.read(&mut chunk) {
                Ok(n) => {
                    if first {
                        first = false;
                        let _ = started_tx.send(());
                    }
                    if n == 0 {
                        break Ok(out);
                    }
                    out.extend_from_slice(&chunk[..n]);
                    if out.len() as u64 > MAX_EXEC_STDIN_BYTES {
                        break Ok(out);
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                Err(err) => {
                    let _ = started_tx.send(());
                    break Err(err);
                }
            }
        };
        let _ = done_tx.send(result);
    });
    started_rx.recv_timeout(first_byte_wait).ok()?;
    // Data is flowing: wait for the producer to finish, however long it takes.
    done_rx.recv().ok()
}

fn read_exec_prompt_from<R: std::io::Read>(
    arg_prompt: Option<&str>,
    stdin_reader: Option<R>,
) -> color_eyre::Result<String> {
    let mut piped = String::new();
    if let Some(reader) = stdin_reader {
        let mut raw = Vec::new();
        reader
            .take(MAX_EXEC_STDIN_BYTES + 1)
            .read_to_end(&mut raw)
            .wrap_err("read piped stdin for `epicradle exec`")?;
        if raw.len() as u64 > MAX_EXEC_STDIN_BYTES {
            bail!(
                "`epicradle exec` piped stdin exceeds maximum limit of {} bytes",
                MAX_EXEC_STDIN_BYTES
            );
        }
        piped =
            String::from_utf8(raw).wrap_err("`epicradle exec` piped stdin must be valid UTF-8")?;
    }
    let piped_trimmed = piped.trim();
    match (
        arg_prompt.map(str::trim).filter(|s| !s.is_empty()),
        piped_trimmed.is_empty(),
    ) {
        (Some(p), false) => Ok(format!("{p}\n\n```stdin\n{}\n```", piped.trim_end())),
        (Some(p), true) => Ok(p.to_owned()),
        (None, false) => Ok(piped_trimmed.to_owned()),
        (None, true) => bail!("`epicradle exec` requires a prompt argument or piped stdin"),
    }
}

async fn resolve_chat_id(
    kernel: &dyn KernelService,
    workspace: &Path,
    session_opt: Option<&str>,
    continue_last: bool,
    fallback_title: &str,
) -> color_eyre::Result<SessionId> {
    if let Some(raw_sid) = session_opt {
        let sid: SessionId = raw_sid.parse()?;
        let session = kernel
            .list_sessions(500)
            .await?
            .into_iter()
            .find(|s| s.id == sid);
        if let Some(saved) = session {
            if fs::canonicalize(&saved.workspace).unwrap_or(saved.workspace) != workspace {
                bail!("session `{sid}` belongs to another workspace");
            }
            if saved.archived_at.is_some() {
                kernel.set_session_archived(sid, false).await?;
            }
        } else if kernel.load_events(sid).await?.is_empty() {
            bail!("session `{sid}` not found");
        }
        return Ok(sid);
    }
    if continue_last {
        let history = kernel.chat_history().await?;
        if let Some(latest) = history
            .chats
            .iter()
            .find(|s| s.archived_at.is_none())
            .or_else(|| history.chats.first())
        {
            if latest.archived_at.is_some() {
                kernel.set_session_archived(latest.id, false).await?;
            }
            return Ok(latest.id);
        }
    }
    Ok(kernel.create_session(fallback_title.to_owned()).await?.id)
}

// Non-chat actions can intentionally target sessions with no conversation.
async fn resolve_session_id(
    kernel: &dyn KernelService,
    workspace: &Path,
    session_opt: Option<&str>,
    continue_last: bool,
    fallback_title: &str,
) -> color_eyre::Result<SessionId> {
    if let Some(raw_sid) = session_opt {
        let sid: SessionId = raw_sid.parse()?;
        let exists_in_list = kernel
            .list_sessions(500)
            .await?
            .into_iter()
            .any(|s| s.id == sid);
        if !exists_in_list && kernel.load_events(sid).await?.is_empty() {
            bail!("session `{sid}` not found");
        }
        return Ok(sid);
    }
    if continue_last {
        let target_ws = fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
        if let Some(latest) = kernel.list_sessions(50).await?.into_iter().find(|s| {
            fs::canonicalize(&s.workspace).unwrap_or_else(|_| s.workspace.clone()) == target_ws
        }) {
            return Ok(latest.id);
        }
    }
    Ok(kernel.create_session(fallback_title.to_owned()).await?.id)
}

async fn run_exec(
    kernel: Arc<dyn KernelService>,
    workspace: &Path,
    prompt: String,
    session_opt: Option<&str>,
    continue_last: bool,
    json_mode: bool,
    output_schema: Option<&Path>,
) -> color_eyre::Result<()> {
    let fallback_title: String = prompt.chars().take(48).collect();
    let session_id = resolve_chat_id(
        kernel.as_ref(),
        workspace,
        session_opt,
        continue_last,
        &fallback_title,
    )
    .await?;

    let Some(schema_path) = output_schema else {
        return execute_session_turn(kernel, session_id, prompt, json_mode).await;
    };

    let raw_schema = fs::read_to_string(schema_path)
        .wrap_err_with(|| format!("read JSON schema file {}", schema_path.display()))?;
    let schema: serde_json::Value = serde_json::from_str(&raw_schema)
        .wrap_err_with(|| format!("parse JSON schema file {}", schema_path.display()))?;
    let validator = jsonschema::validator_for(&schema).map_err(|err| {
        color_eyre::eyre::eyre!("invalid JSON schema `{}`: {err}", schema_path.display())
    })?;

    run_exec_with_schema(kernel, session_id, prompt, &schema, &validator, json_mode).await
}

async fn run_exec_with_schema(
    kernel: Arc<dyn KernelService>,
    session_id: SessionId,
    prompt: String,
    schema: &serde_json::Value,
    validator: &jsonschema::Validator,
    json_mode: bool,
) -> color_eyre::Result<()> {
    const MAX_REPAIR_TURNS: usize = 2;
    let schema_text = serde_json::to_string_pretty(schema).unwrap_or_else(|_| schema.to_string());
    let mut current_prompt = format!(
        "{prompt}\n\nRespond ONLY with valid JSON conforming strictly to this JSON Schema (no markdown or commentary):\n{schema_text}"
    );

    let cancel = CancellationToken::new();
    signals::cancel_on_termination(cancel.clone());
    for attempt in 0..=MAX_REPAIR_TURNS {
        let before_len = kernel.load_events(session_id).await?.len();
        let (app_tx, mut app_rx) = mpsc::channel::<ApprovalRequest>(8);
        tokio::spawn(async move {
            while let Some(mut req) = app_rx.recv().await {
                // No one can answer a question in a headless run.
                if req.refuse_question() {
                    continue;
                }
                let _ = req.reply.send(ApprovalDecision::Deny);
            }
        });

        let fr = kernel
            .submit_turn_with_options(
                session_id,
                current_prompt,
                TurnOptions {
                    images: Vec::new(),
                    response_schema: Some(schema.clone()),
                },
                cancel.clone(),
                Some(app_tx),
            )
            .await?;

        let events = kernel.load_events(session_id).await?;
        if json_mode {
            for env in events.iter().skip(before_len) {
                if let Ok(line) = serde_json::to_string(env) {
                    println!("{line}");
                }
            }
        }
        let denied = exec::count_denials(events.iter().skip(before_len));
        exec::check_outcome(Some(fr), None, denied)?;

        let assistant_text = events
            .iter()
            .skip(before_len)
            .rev()
            .find_map(|env| match &env.kind {
                EventKind::AssistantMessage { message, .. } => Some(message.joined_text()),
                _ => None,
            })
            .unwrap_or_default();

        match extract_and_validate_json_output(&assistant_text, validator) {
            Ok(validated) => {
                if !json_mode {
                    println!("{}", serde_json::to_string_pretty(&validated)?);
                }
                return Ok(());
            }
            Err(err_msg) => {
                if attempt == MAX_REPAIR_TURNS {
                    bail!(
                        "output failed JSON schema validation after {MAX_REPAIR_TURNS} repair attempt(s): {err_msg}"
                    );
                }
                current_prompt = format!(
                    "Your previous response failed JSON Schema validation:\n{err_msg}\n\nRespond ONLY with valid JSON matching the schema."
                );
            }
        }
    }
    unreachable!("loop returns or bails")
}

fn extract_and_validate_json_output(
    raw_text: &str,
    validator: &jsonschema::Validator,
) -> Result<serde_json::Value, String> {
    let trimmed = raw_text.trim();
    let stripped = if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = rest.split_once('\n').map_or(rest, |(_, body)| body);
        after_lang
            .trim_end()
            .strip_suffix("```")
            .unwrap_or(after_lang)
            .trim()
    } else {
        trimmed
    };
    let parsed: serde_json::Value =
        serde_json::from_str(stripped).map_err(|e| format!("invalid JSON: {e}"))?;
    let errors: Vec<String> = validator
        .iter_errors(&parsed)
        .take(8)
        .map(|e| e.to_string())
        .collect();
    if !errors.is_empty() {
        return Err(format!(
            "JSON schema validation error(s): {}",
            errors.join("; ")
        ));
    }
    Ok(parsed)
}

async fn execute_session_turn(
    kernel: Arc<dyn KernelService>,
    session_id: SessionId,
    prompt: String,
    json_mode: bool,
) -> color_eyre::Result<()> {
    let mut rx = kernel.subscribe();
    let mut cursor = epicradle_tui::SeqCursor::new(
        kernel
            .load_events(session_id)
            .await?
            .last()
            .map_or(0, |env| env.seq),
    );
    let (done_tx, mut done_rx) = tokio::sync::oneshot::channel::<()>();

    let printer_kernel = Arc::clone(&kernel);
    let printer = tokio::spawn(async move {
        let mut printer = exec::ExecPrinter::new(session_id, json_mode);
        loop {
            tokio::select! {
                res = rx.recv() => {
                    match res {
                        Ok(env) => {
                            if env.session_id == session_id
                                && cursor.admit(&env)
                                && printer.handle(&env)
                            {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            let missed = epicradle_tui::resync_after(
                                printer_kernel.as_ref(), session_id, &mut cursor,
                            ).await;
                            if missed.iter().any(|env| printer.handle(env)) {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
                _ = &mut done_rx => {
                    while let Ok(env) = rx.try_recv() {
                        if env.session_id == session_id
                            && cursor.admit(&env)
                            && printer.handle(&env)
                        {
                            break;
                        }
                    }
                    // Anything the channel dropped is still in the event store.
                    for env in epicradle_tui::resync_after(
                        printer_kernel.as_ref(), session_id, &mut cursor,
                    ).await {
                        printer.handle(&env);
                    }
                    break;
                }
            }
        }
        printer.into_outcome()
    });

    let (app_tx, mut app_rx) = mpsc::channel::<ApprovalRequest>(8);
    tokio::spawn(async move {
        while let Some(mut req) = app_rx.recv().await {
            // No one can answer a question in a headless run, and the model is told so.
            if req.refuse_question() {
                continue;
            }
            if !json_mode {
                eprintln!(
                    "[approval denied] {}: {} (pass --auto-approve to allow mutating tools in headless exec)",
                    req.tool_name, req.reason
                );
            }
            let _ = req.reply.send(ApprovalDecision::Deny);
        }
    });

    // A termination signal cancels the turn so it can record how it ended.
    let cancel = CancellationToken::new();
    signals::cancel_on_termination(cancel.clone());
    let submit_res = kernel
        .submit_turn(session_id, prompt, cancel, Some(app_tx))
        .await;
    let _ = done_tx.send(());
    let outcome = printer.await.unwrap_or_default();
    let submit_fr = submit_res.map_err(with_model_hint)?;
    exec::check_outcome(
        outcome.finish_reason.or(Some(submit_fr)),
        outcome.error_message.as_deref(),
        outcome.denied,
    )
}

/// How to choose a model from the command line, added when a turn failed for lack of one.
const CHOOSE_MODEL_HINT: &str = "Run `epicradle models` to see what you can use, then pass `--model provider/name` or save one with `epicradle config set model provider/name`.";

fn with_model_hint(err: epicradle_runtime::RuntimeError) -> color_eyre::Report {
    let text = err.to_string();
    let text = text.trim_start_matches("invalid input: ");
    if text.starts_with("No model selected") {
        exit::ExitFailure::report(exit::GENERAL, format!("{text}\n{CHOOSE_MODEL_HINT}"))
    } else {
        err.into()
    }
}

fn run_inspect_context(workspace: &Path, json_mode: bool) -> color_eyre::Result<()> {
    let loaded = load_workspace_harness(workspace)?;
    let report = validate_tree(&loaded.surface, &loaded.tree);
    let bundle =
        ContextCompiler::compile(&loaded.surface, &loaded.tree, loaded.provenance, Vec::new());

    if json_mode {
        let payload = serde_json::json!({
            "valid": report.is_valid(),
            "issues": report.issues,
            "tree_fingerprint": loaded.tree.fingerprint(),
            "cached_prefix_hash": bundle.cached_prefix_hash,
            "census": bundle.census,
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        println!("epiCradle Harness Context Inspection");
        println!("Workspace:           {}", workspace.display());
        println!("Surface:             {}", loaded.surface.name);
        println!("Tree Fingerprint:    {}", loaded.tree.fingerprint());
        println!("Cached Prefix Hash:  {}", bundle.cached_prefix_hash);
        println!(
            "Always-On Budget:    {} / {} chars ({:.1}%, ~{} est tokens)",
            bundle.census.always_on_chars,
            bundle.census.always_on_max_chars,
            bundle.census.always_on_budget_pct(),
            bundle.census.always_on_est_tokens
        );
        println!(
            "Components:          {} files | {} skills | {} workers | {} scripts | {} hooks",
            bundle.census.total_files,
            bundle.census.skills.len(),
            bundle.census.subagents.len(),
            bundle.census.scripts.len(),
            bundle.census.hooks
        );
        println!(
            "Validation:          {}",
            if report.is_valid() {
                "VALID"
            } else {
                "INVALID"
            }
        );
        for issue in &report.issues {
            println!(
                "  [{:?}] {:?}: {}",
                issue.severity, issue.path, issue.message
            );
        }
        println!("\nProvenance:");
        for rec in &bundle.census.provenance {
            println!(
                "  {:<24} <- {:<32} ({}, {:?})",
                rec.target_path, rec.source_path, rec.format, rec.component
            );
        }
    }
    if !report.is_valid() {
        let error_count = report
            .issues
            .iter()
            .filter(|i| i.severity == ValidationSeverity::Error)
            .count();
        bail!("harness validation failed ({error_count} error(s))");
    }
    Ok(())
}

fn run_inspect_map(
    workspace: &Path,
    max_tokens: usize,
    focus: Option<&str>,
    json_mode: bool,
) -> color_eyre::Result<()> {
    let map = build_repo_map(workspace, max_tokens, focus)?;
    if json_mode {
        println!("{}", serde_json::to_string_pretty(&map)?);
        return Ok(());
    }
    println!("epiCradle PageRank Repo-Map");
    println!("Workspace:           {}", workspace.display());
    println!(
        "Indexed:             {} files | {} symbols (~{} est tokens)",
        map.files_indexed, map.total_symbols, map.estimated_tokens
    );
    println!("\n{}", map.summary);
    Ok(())
}

/// Asks the model for a task graph for `goal`, using a scratch session to meter the call.
async fn plan_goal(
    kernel: &dyn KernelService,
    goal: &str,
) -> color_eyre::Result<epicradle_swarm::SpecDag> {
    let session = kernel
        .create_session(format!(
            "Plan: {}",
            goal.chars().take(48).collect::<String>()
        ))
        .await?;
    let planned = kernel.plan_swarm(session.id, goal.to_owned()).await;
    // The scratch session only carries the cost of this one call: keep it out of the chat list.
    let _ = kernel.set_session_archived(session.id, true).await;
    planned.map_err(|err| match err {
        epicradle_runtime::RuntimeError::Planning(why) => color_eyre::eyre::eyre!(
            "{why} For a fixed example graph without a model, pass `--template`."
        ),
        other => other.into(),
    })
}

fn run_swarm_plan(
    dag: &epicradle_swarm::SpecDag,
    mermaid: bool,
    json_mode: bool,
) -> color_eyre::Result<()> {
    dag.validate()?;
    if json_mode {
        println!("{}", serde_json::to_string_pretty(dag)?);
        return Ok(());
    }
    if mermaid {
        println!("{}", dag.to_mermaid());
        return Ok(());
    }
    println!("Plan: {}", dag.title);
    println!("ID: {}", dag.id);
    for node in &dag.nodes {
        let deps = if node.depends_on.is_empty() {
            "none".into()
        } else {
            node.depends_on.join(", ")
        };
        println!(
            "  [{:<10}] {:<12} {} (deps: {})",
            node.role.label(),
            node.id,
            node.title,
            deps
        );
    }
    Ok(())
}

async fn run_swarm_run(
    kernel: Arc<dyn KernelService>,
    goal: &str,
    dag: epicradle_swarm::SpecDag,
    max_concurrency: usize,
    isolated: bool,
    json_mode: bool,
) -> color_eyre::Result<()> {
    let session = kernel.create_session(format!("Swarm: {goal}")).await?;
    let done = kernel
        .run_swarm_dag_isolated(
            session.id,
            dag,
            max_concurrency,
            isolated,
            CancellationToken::new(),
        )
        .await?;
    let (completed, _, halted, total) = done.progress();
    if json_mode {
        println!("{}", serde_json::to_string_pretty(&done)?);
    } else {
        println!(
            "Swarm Completed ({completed}/{total} done, {halted} halted) | Session: {}",
            session.id
        );
        for node in &done.nodes {
            let ms = node
                .duration_ms
                .map_or_else(|| "—".into(), |d| format!("{d}ms"));
            let summary = node
                .error
                .as_deref()
                .or(node.output_summary.as_deref())
                .unwrap_or("");
            let first_line = summary.lines().next().unwrap_or("");
            println!(
                "  {} {:<12} [{}] ({ms}) {}",
                node.status.icon(),
                node.id,
                node.role.label(),
                first_line
            );
        }
    }
    if halted > 0 {
        bail!("swarm finished with {halted} halted node(s)");
    }
    Ok(())
}

fn run_init(workspace: &Path, force: bool) -> color_eyre::Result<()> {
    let epicradle_dir = workspace.join(".epicradle");
    fs::create_dir_all(&epicradle_dir)?;

    let starter_files: &[(&str, &str)] = &[
        (
            "systemprompt.md",
            epicradle_harness::loader::DEFAULT_SYSTEM_PROMPT,
        ),
        (
            "guardrails.md",
            epicradle_harness::loader::DEFAULT_GUARDRAILS,
        ),
        (
            "tool_guidance.md",
            epicradle_harness::loader::DEFAULT_TOOL_GUIDANCE,
        ),
        (
            "policy.cedar",
            "// Workspace-scoped Cedar v4 policy additions (ignored when an enterprise bundle is locked).\n@id(\"workspace-forbid-private-keys\")\nforbid (\n    principal,\n    action,\n    resource\n) when {\n    context.is_sensitive_path == true\n};\n",
        ),
    ];

    let mut created = Vec::new();
    let mut skipped = Vec::new();
    for (rel, content) in starter_files {
        let dest = epicradle_dir.join(rel);
        if dest.exists() && !force {
            skipped.push(*rel);
            continue;
        }
        fs::write(&dest, content)?;
        created.push(*rel);
    }

    let loaded = load_workspace_harness(workspace)?;
    let report = validate_tree(&loaded.surface, &loaded.tree);
    if !report.is_valid() {
        bail!(
            "initialized `.epicradle/` failed harness validation:\n{}",
            report.format_errors()
        );
    }

    println!(
        "Initialized epiCradle harness in {}",
        epicradle_dir.display()
    );
    if !created.is_empty() {
        println!("  Created: {}", created.join(", "));
    }
    if !skipped.is_empty() {
        println!(
            "  Skipped (use --force to overwrite): {}",
            skipped.join(", ")
        );
    }
    println!("  Checked: the harness loads and validates.");
    println!();
    println!("Next steps:");
    println!("  1. Run `epicradle doctor` to check your setup.");
    println!("  2. Run `epicradle models` to see which models you can use.");
    println!("  3. Run `epicradle` to start a chat in this folder.");
    println!(
        "Your AGENTS.md or CLAUDE.md is read as it is. Add `.epicradle/memory.md` for notes that only epiCradle should see."
    );
    Ok(())
}

fn run_doctor(
    cli: &Cli,
    workspace: &Path,
    data_dir: &Path,
    json_mode: bool,
    verify_blobs: bool,
    checks: &epicradle_sandbox::SandboxChecks,
    sandbox_error: Option<&epicradle_sandbox::SandboxError>,
) -> color_eyre::Result<()> {
    let term = env::var("TERM").unwrap_or_else(|_| "(unset)".into());
    let term_program = env::var("TERM_PROGRAM").unwrap_or_else(|_| "(unset)".into());
    let colorterm = env::var("COLORTERM").unwrap_or_else(|_| "(unset)".into());

    let git_ok = epicradle_types::process::std_command("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());

    let sandbox_backend = SandboxBackend::detect();
    let sandbox_guidance = sandbox_error.map(|_| match sandbox_backend {
        SandboxBackend::External | SandboxBackend::Srt => "Verify the selected provider with sandbox capabilities and check its installation, permissions and isolation rules.",
        SandboxBackend::MacOsSeatbelt => "Run doctor in the service account's native macOS session. An outer sandbox can prevent Seatbelt from starting.",
        SandboxBackend::LinuxBubblewrap => "Run doctor as the service user on a Linux host that supports unprivileged user namespaces. A container may prohibit nested namespaces.",
        SandboxBackend::EnvScrubbedFallback => "Use a macOS host with Seatbelt or a Linux host with bubblewrap installed at /usr/bin/bwrap.",
    });
    let mut policy_engine = PolicyEngine::default();
    let mut warnings = Vec::new();
    let trust = TrustStore::open(data_dir).map_or_else(
        |err| {
            warnings.push(format!("Cannot read workspace approvals. {err}"));
            epicradle_policy::TrustStatus::Untrusted
        },
        |store| store.status(workspace),
    );
    let workspace_trusted = trust.is_trusted();
    let plugins = plugins::inventory(workspace, workspace_trusted);
    let invalid_plugins = plugins::invalid_count(&plugins);
    if invalid_plugins > 0 {
        warnings.push(format!(
            "{invalid_plugins} invalid plugin entries. Run `epicradle plugins --check` for details."
        ));
    }

    load_cli_bundle(cli, data_dir, &mut policy_engine)?;
    let enterprise_locked = policy_engine.is_locked();
    if !enterprise_locked {
        if policy_engine
            .load_user_policy(&data_dir.join("policy.cedar"))
            .is_err()
        {
            warnings.push(
                "Cannot load the user policy.cedar. Check its syntax and permissions.".into(),
            );
        }
        if policy_engine
            .reload_workspace_policy(workspace, workspace_trusted)
            .is_err()
        {
            warnings.push(
                "Cannot load .epicradle/policy.cedar. Check its syntax and permissions.".into(),
            );
        }
    }
    let repo_map = build_repo_map(workspace, 600, None).unwrap_or_else(|err| {
        warnings.push(format!("Cannot build the code map. {err}"));
        epicradle_codeintel::RepoMap::default()
    });
    let mcp_configs = load_workspace_mcp_config(workspace).unwrap_or_else(|_| {
        warnings
            .push("Cannot read MCP configuration. Check .epicradle/mcp.json or .mcp.json.".into());
        Vec::new()
    });
    let mcp_snap = McpPackRouter::new(mcp_configs, workspace_trusted).snapshot();

    let (provider_hub, _) = build_provider_hub(cli, workspace, data_dir)?;
    let check_credentials = matches!(
        cli.command,
        Some(Commands::Doctor {
            check_credentials: true,
            ..
        })
    );
    let mut providers = provider_hub.available_providers();
    if !check_credentials {
        for p in &mut providers {
            if p.requires_api_key && !p.configured {
                p.detail = "Saved keys not checked. Run epicradle doctor --check-credentials to include them.".into();
            }
        }
    }

    std::fs::create_dir_all(data_dir)?;
    // Opening no longer hashes every session, so doctor runs the full chain check.
    let store = EventStore::open(&data_dir.join("events.db"));
    let store_ok = store.as_ref().is_ok_and(|store| {
        store
            .verify_all_sessions()
            .is_ok_and(|damaged| damaged.is_empty())
    });
    let cas = CasStore::open(data_dir.join("blobs"));
    let verification = match (&store, &cas) {
        (Ok(store), Ok(cas)) if verify_blobs && store_ok => Some(
            epicradle_runtime::checkpoint_store::verify_recovery_blobs(store, cas),
        ),
        _ => None,
    };
    let cas_ok = cas.is_ok() && verification.as_ref().is_none_or(Result::is_ok);
    let blob_report = verification
        .as_ref()
        .and_then(|result| result.as_ref().ok());
    let blob_error = verification
        .as_ref()
        .and_then(|result| result.as_ref().err());
    let storage_result = if store_ok && cas_ok {
        Ok(())
    } else {
        Err(color_eyre::eyre::eyre!(
            "storage check failed in {} (event_store={}, cas={})",
            data_dir.display(),
            if store_ok { "ok" } else { "err" },
            if cas_ok { "ok" } else { "err" }
        ))
    };

    if json_mode {
        let mut providers_json = serde_json::Map::new();
        for p in &providers {
            providers_json.insert(
                p.id.clone(),
                serde_json::json!({
                    "configured": p.configured,
                    "credential_source": p.credential_source,
                    "detail": p.detail,
                }),
            );
        }
        let payload = serde_json::json!({
            "os": env::consts::OS,
            "arch": env::consts::ARCH,
            "workspace": workspace,
            "terminal": {
                "term": term,
                "term_program": term_program,
                "colorterm": colorterm,
            },
            "git_available": git_ok,
            "sandbox_backend": sandbox_backend.label(),
            "sandbox_capabilities": epicradle_sandbox::runner::provider::active_provider().capabilities(),
            "sandbox_ready": sandbox_error.is_none(),
            "sandbox_checks": checks,
            "sandbox_error": sandbox_error.map(ToString::to_string),
            "sandbox_guidance": sandbox_guidance,
            "policy": {
                "rule_count": policy_engine.policy_count(),
                "workspace_trusted": workspace_trusted,
                "trust_note": trust.note(),
                "enterprise_locked": enterprise_locked,
            },
            "codeintel": {
                "files_indexed": repo_map.files_indexed,
                "total_symbols": repo_map.total_symbols,
            },
            "plugins": { "entries": plugins.len(), "invalid": invalid_plugins, "inspection_only": true },
            "warnings": warnings,
            "mcp_servers": mcp_snap.servers.len(),
            "provider_substrate": "connectllm",
            "stored_credentials_requested": check_credentials,
            "providers": providers_json,
            "storage": {
                "data_dir": data_dir,
                "event_store_ok": store_ok,
                "cas_ok": cas_ok,
                "blob_verification": blob_report,
                "blob_error": blob_error,
            }
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return storage_result;
    }

    println!("epiCradle Preflight Doctor");
    println!(
        "OS / Arch:           {} / {}",
        env::consts::OS,
        env::consts::ARCH
    );
    println!("Workspace:           {}", workspace.display());
    println!("Terminal:            TERM={term} TERM_PROGRAM={term_program} COLORTERM={colorterm}");
    println!(
        "Git CLI:             {}",
        if git_ok { "available" } else { "missing" }
    );
    println!("OS Sandbox Backend:  {}", sandbox_backend.label());
    match sandbox_error {
        Some(error) => {
            let stage = if checks.launch.is_none() {
                "temporary workspace setup"
            } else if checks.workspace_write.is_none() {
                "launcher"
            } else if checks.read_only.is_none() {
                "workspace write"
            } else {
                "read-only enforcement"
            };
            println!("Sandbox probe:       FAILED at {stage} ({error})");
        }
        None => println!("Sandbox probe:       workspace write and read-only checks passed"),
    }
    if let Some(hint) = sandbox_guidance {
        println!("{hint}");
    }
    if let Some(report) = blob_report {
        println!(
            "Verified {} blobs ({} bytes), {} checkpoint manifests and {} distinct file and session references.",
            report.blobs, report.bytes, report.manifests, report.references
        );
    } else if let Some(err) = blob_error {
        println!("Blob verification failed. {}", err.escape_debug());
    } else if verify_blobs {
        println!("Blob verification skipped because a storage prerequisite failed.");
    }
    println!(
        "Cedar Policy:        {} static policies | workspace_trusted={workspace_trusted} | enterprise_locked={enterprise_locked}",
        policy_engine.policy_count()
    );
    println!(
        "CodeIntel & MCP:     {} source files ({} symbols) | {} configured MCP servers",
        repo_map.files_indexed,
        repo_map.total_symbols,
        mcp_snap.servers.len()
    );
    if let Some(note) = trust.note() {
        println!("Trust · {}", note.escape_debug());
    }
    println!(
        "Workspace plugins · {} entries, {invalid_plugins} invalid (inspection only)",
        plugins.len()
    );
    for warning in warnings {
        println!("Warning · {}", warning.escape_debug());
    }
    let provider_summary = providers
        .iter()
        .map(|p| {
            let state = if p.configured {
                let source = p.credential_source.as_deref().unwrap_or("configured");
                // A key from the environment or the saved settings is never printed.
                let key = if matches!(source, "env" | "stored") {
                    ", key [REDACTED]"
                } else {
                    ""
                };
                format!("{source} (ready{key})")
            } else if p.requires_api_key && !check_credentials {
                "unchecked".to_owned()
            } else {
                "unset".to_owned()
            };
            format!("{}={state}", p.id)
        })
        .collect::<Vec<_>>()
        .join(" ");
    println!("Providers (connectllm): {provider_summary}");
    if !check_credentials {
        println!(
            "Saved provider keys skipped. Run epicradle doctor --check-credentials to include them."
        );
    }
    println!(
        "Storage ({}): event_store={} cas={}",
        data_dir.display(),
        if store_ok { "ok" } else { "err" },
        if cas_ok { "ok" } else { "err" }
    );
    storage_result
}

/// What a provider's state means to a person. A local runtime is "running" only when it answered
/// the model discovery; a cloud provider says whether a key was found and where to set it.
fn provider_status(
    p: &epicradle_types::ProviderInfo,
    models: &[epicradle_types::DiscoveredModel],
) -> String {
    if p.local {
        return if models
            .iter()
            .any(|m| m.provider.eq_ignore_ascii_case(&p.id))
        {
            "running".into()
        } else {
            "not running".into()
        };
    }
    let var = p.env_var.as_deref().filter(|v| !v.is_empty());
    if p.configured {
        match (p.credential_source.as_deref(), var) {
            (Some("env"), Some(var)) => format!("key [REDACTED] ({var})"),
            (Some("stored"), _) => "key [REDACTED] (saved)".into(),
            (Some("aws_profile"), _) => "AWS profile found".into(),
            (Some("adc"), _) => "Google login found".into(),
            _ if !p.requires_api_key => "configured".into(),
            _ => "key set".into(),
        }
    } else {
        let what = if p.requires_api_key {
            "no key"
        } else {
            "not set up"
        };
        match var {
            Some(var) => format!("{what} (set {var})"),
            None => what.into(),
        }
    }
}

async fn run_models(
    cli: &Cli,
    workspace: &Path,
    data_dir: &Path,
    filters: &[String],
    json_mode: bool,
) -> color_eyre::Result<()> {
    use epicradle_runtime::provider::discover_selected;
    let (mut providers, models, discovery_error) = if cli.attach.is_some() {
        let kernel = resolve_service(cli, workspace, data_dir, false).await?;
        let (models, error) = if filters.is_empty() {
            (kernel.discover_models().await, None)
        } else {
            discover_selected(filters, |id| {
                kernel.discover_models_for_provider(id.to_owned())
            })
            .await
        };
        (kernel.available_providers(), models, error)
    } else {
        let (provider, _) = build_provider_hub(cli, workspace, data_dir)?;
        let (models, error) = if filters.is_empty() {
            (provider.discover_models().await, None)
        } else {
            discover_selected(filters, |id| provider.discover_models_for_provider(id)).await
        };
        (provider.available_providers(), models, error)
    };
    if !filters.is_empty() {
        providers.retain(|p| filters.contains(&p.id));
    }
    if json_mode {
        let provider_rows: Vec<_> = providers
            .iter()
            .map(|p| {
                let mut row = serde_json::to_value(p).unwrap_or_default();
                row["status"] = provider_status(p, &models).into();
                row
            })
            .collect();
        let single = match filters {
            [id] => Some(id),
            _ => None,
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "provider": single,
                "providers": provider_rows,
                "models": models,
                "error": discovery_error,
            }))?
        );
        return Ok(());
    }

    println!("Providers:");
    for p in &providers {
        // An unset cloud provider's status already names the variable to set.
        let detail = if p.local || p.configured || p.env_var.is_none() {
            p.detail.as_str()
        } else {
            ""
        };
        println!(
            "  {:<12} {:<34} {}",
            p.id,
            provider_status(p, &models),
            detail
        );
    }

    if !models.is_empty()
        && let Some(error) = &discovery_error
    {
        eprintln!("Model discovery: {error}");
    }
    println!("\nDiscovered Chat Models ({}):", models.len());
    if models.is_empty() {
        if let Some(ref err) = discovery_error {
            println!("  Unable to find models: {err}");
        } else {
            println!(
                "  None found. Start a local runtime such as LM Studio or Ollama, or set an API key."
            );
        }
        return Ok(());
    }
    for m in &models {
        let mut tags = Vec::new();
        if m.local {
            tags.push(if m.loaded { "loaded local" } else { "local" }.to_owned());
        } else if m.is_inference_profile {
            tags.push("cloud profile".to_owned());
        } else {
            tags.push("cloud".to_owned());
        }
        if let Some(ref q) = m.quantization {
            tags.push(q.clone());
        }
        if let Some(ctx) = m.context_window
            && ctx >= 1000
        {
            tags.push(format!("{}k ctx", ctx / 1000));
        }
        if let Some(name) = m
            .display_name
            .as_deref()
            .filter(|n| !n.is_empty() && *n != m.model)
        {
            println!("  {:<46} [{}] ({})", m.spec, tags.join(", "), name);
        } else {
            println!("  {:<46} [{}]", m.spec, tags.join(", "));
        }
    }
    Ok(())
}

/// A Debug-formatted enum name as plain words: `ActionRequired` becomes `action required`.
fn plain(value: &impl std::fmt::Debug) -> String {
    let text = format!("{value:?}");
    let mut out = String::new();
    for (i, c) in text.chars().enumerate() {
        if c.is_uppercase() && i > 0 {
            out.push(' ');
        }
        out.extend(c.to_lowercase());
    }
    out
}

/// "just now", "5 minutes ago", "yesterday", or the local date for anything older than a week.
fn when_text(then: Timestamp, now: Timestamp) -> String {
    let secs = now.as_second() - then.as_second();
    let plural = |n: i64, unit: &str| format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" });
    match secs {
        i64::MIN..=44 => "just now".to_owned(),
        45..=3599 => plural((secs + 30) / 60, "minute"),
        3600..=86_399 => plural(secs / 3600, "hour"),
        86_400..=172_799 => "yesterday".to_owned(),
        172_800..=604_799 => plural(secs / 86_400, "day"),
        _ => then
            .to_zoned_datetime(jiff::tz::TimeZone::system())
            .strftime("%Y-%m-%d %H:%M")
            .to_string(),
    }
}

/// Prints sessions newest first: when each was last active, its title and model, and its ID to
/// copy into `epicradle resume <id>`. With `json` the full records are printed instead.
fn print_session_list(
    sessions: &[SessionSummary],
    json: bool,
    now: Timestamp,
) -> color_eyre::Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(sessions)?);
        return Ok(());
    }
    if sessions.is_empty() {
        println!("No saved sessions yet. Run `epicradle` to start one.");
        return Ok(());
    }
    for s in sessions {
        let title = if s.title.trim().is_empty() {
            "(no title)".to_owned()
        } else {
            let mut title: String = s.title.chars().take(72).collect();
            if s.title.chars().count() > 72 {
                title.push('\u{2026}');
            }
            title
        };
        println!("{:<18}  {title}", when_text(s.updated_at, now));
        let events = if s.event_count == 1 {
            "event"
        } else {
            "events"
        };
        println!(
            "                    {} | {} {events} | epicradle resume {}",
            if s.model.is_empty() {
                "no model"
            } else {
                &s.model
            },
            s.event_count,
            s.id
        );
    }
    Ok(())
}

fn run_sessions(data_dir: &Path, action: &SessionsAction) -> color_eyre::Result<()> {
    let mut store = EventStore::open(&data_dir.join("events.db"))?;
    match action {
        SessionsAction::Attempts { id, unresolved } => {
            let rows = store.provider_attempts(&id.parse()?, *unresolved)?;
            println!("{}", serde_json::to_string_pretty(&rows)?);
        }
        SessionsAction::ConfirmAttempt {
            id,
            attempt,
            revision,
            microdollars,
        } => {
            store.confirm_attempt(&id.parse()?, attempt, *revision, *microdollars)?;
            println!("Confirmed {attempt} at {microdollars} microdollars.");
        }
        SessionsAction::List { limit, json } => {
            print_session_list(&store.list_sessions(*limit)?, *json, Timestamp::now())?;
        }
        SessionsAction::Search { query, limit } => {
            let hits = store.search_sessions(query, *limit)?;
            if hits.is_empty() {
                println!("No matching session events for `{query}`.");
                return Ok(());
            }
            for hit in hits {
                println!(
                    "{}  #{:<4} {}  — {}",
                    hit.session_id, hit.seq, hit.title, hit.snippet
                );
            }
        }
        SessionsAction::Show { id } => {
            let sid: SessionId = id.parse()?;
            let events = store.load_events(&sid, 1)?;
            for env in events {
                println!(
                    "#{:>04} {} {}",
                    env.seq,
                    env.kind.kind_name(),
                    serde_json::to_string(&env.kind)?
                );
            }
        }
        SessionsAction::Fork { id, at } => {
            let sid: SessionId = id.parse()?;
            let forked = store.fork_session(&sid, *at)?;
            println!("Forked {}@{} -> {}", sid, at, forked.id);
        }
        SessionsAction::Compact { .. } => {
            unreachable!("SessionsAction::Compact is handled via resolve_service in main()")
        }
        SessionsAction::Export { id, format, out } => {
            let sid: SessionId = id.parse()?;
            let Some(summary) = store.get_session(&sid)? else {
                bail!("session `{sid}` not found");
            };
            let events = store.load_events(&sid, 1)?;
            let rendered = match format {
                SessionExportFormat::Markdown => export_session_markdown(&summary, &events),
                SessionExportFormat::Otlp => {
                    serde_json::to_string_pretty(&export_session_otlp_json(&summary, &events))?
                }
            };
            if let Some(path) = out {
                if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                    fs::create_dir_all(parent)?;
                }
                fs::write(path, rendered)?;
                println!("Exported session {sid} ({format:?}) -> {}", path.display());
            } else {
                println!("{rendered}");
            }
        }
    }
    Ok(())
}

async fn run_sessions_via_kernel(
    kernel: Arc<dyn KernelService>,
    action: &SessionsAction,
) -> color_eyre::Result<()> {
    match action {
        SessionsAction::Attempts { .. } | SessionsAction::ConfirmAttempt { .. } => {
            color_eyre::eyre::bail!(
                "provider accounting requires local access to the session database"
            )
        }
        SessionsAction::List { limit, json } => {
            let sessions = kernel.list_sessions(*limit).await?;
            print_session_list(&sessions, *json, Timestamp::now())?;
        }
        SessionsAction::Search { query, limit } => {
            let hits = kernel.search_sessions(query.clone(), *limit).await?;
            if hits.is_empty() {
                println!("No matching session events for `{query}`.");
                return Ok(());
            }
            for hit in hits {
                println!(
                    "{}  #{:<4} {}  — {}",
                    hit.session_id, hit.seq, hit.title, hit.snippet
                );
            }
        }
        SessionsAction::Show { id } => {
            let sid: SessionId = id.parse()?;
            let events = kernel.load_events(sid).await?;
            for env in events {
                println!(
                    "#{:>04} {} {}",
                    env.seq,
                    env.kind.kind_name(),
                    serde_json::to_string(&env.kind)?
                );
            }
        }
        SessionsAction::Fork { id, at } => {
            let sid: SessionId = id.parse()?;
            let forked = kernel.fork_session(sid, *at).await?;
            println!("Forked {}@{} -> {}", sid, at, forked.id);
        }
        SessionsAction::Compact { id, json } => {
            let sid: SessionId = id.parse()?;
            let report = kernel.compact_session(sid).await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!("{}", report.describe());
            }
        }
        SessionsAction::Export { id, format, out } => {
            let sid: SessionId = id.parse()?;
            let rendered = match format {
                SessionExportFormat::Markdown => {
                    let Some(summary) = kernel
                        .list_sessions(1000)
                        .await?
                        .into_iter()
                        .find(|s| s.id == sid)
                    else {
                        bail!("session `{sid}` not found");
                    };
                    let events = kernel.load_events(sid).await?;
                    export_session_markdown(&summary, &events)
                }
                SessionExportFormat::Otlp => {
                    serde_json::to_string_pretty(&kernel.export_telemetry(sid).await?)?
                }
            };
            if let Some(path) = out {
                if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                    fs::create_dir_all(parent)?;
                }
                fs::write(path, rendered)?;
                println!("Exported session {sid} ({format:?}) -> {}", path.display());
            } else {
                println!("{rendered}");
            }
        }
    }
    Ok(())
}

async fn run_delegate(
    kernel: Arc<dyn KernelService>,
    agent: &str,
    task: &str,
    session: Option<&str>,
    json_mode: bool,
) -> color_eyre::Result<()> {
    let parent_sid = if let Some(raw) = session {
        raw.parse::<SessionId>()?
    } else {
        kernel.create_session(format!("Delegate:{agent}")).await?.id
    };
    let res = kernel
        .delegate_subagent(
            parent_sid,
            agent.to_owned(),
            task.to_owned(),
            CancellationToken::new(),
        )
        .await?;
    if json_mode {
        println!("{}", serde_json::to_string_pretty(&res)?);
        return Ok(());
    }
    println!(
        "Worker `{}` finished (session {}, worker session {}):\n{}",
        res.agent_name, parent_sid, res.child_session_id, res.summary
    );
    Ok(())
}

fn run_export_harness(
    workspace: &Path,
    format: HarnessExportFormat,
    out: Option<&Path>,
) -> color_eyre::Result<()> {
    let mut loaded = load_workspace_harness(workspace)?;
    // Skills from the user's own folders are personal: leave them out of a file that may be shared.
    let personal: Vec<String> = loaded
        .provenance
        .iter()
        .filter(|p| p.format == "user_skills")
        .map(|p| p.target_path.clone())
        .collect();
    loaded.tree.files.retain(|path, _| !personal.contains(path));
    let rendered = match format {
        HarnessExportFormat::ClaudeMd => export_claude_md(&loaded.surface, &loaded.tree),
        HarnessExportFormat::AgentsMd => export_agents_md(&loaded.surface, &loaded.tree),
        HarnessExportFormat::Json => serde_json::to_string_pretty(&export_portable_bundle_json(
            &loaded.surface,
            &loaded.tree,
        ))?,
    };
    if let Some(path) = out {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        if matches!(format, HarnessExportFormat::Json) {
            fs::write(path, rendered)?;
            println!("Wrote the harness bundle to {}.", path.display());
        } else {
            // Never overwrite what the user wrote: epiCradle owns only its marked block.
            let existing = match fs::read_to_string(path) {
                Ok(text) => Some(text),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.into()),
            };
            let (merged, kind) =
                epicradle_harness::exporter::merge_export_block(existing.as_deref(), &rendered);
            fs::write(path, merged)?;
            let shown = path.display();
            match kind {
                epicradle_harness::exporter::ExportMerge::NewFile => {
                    println!("Wrote {shown}.");
                }
                epicradle_harness::exporter::ExportMerge::ReplacedBlock => {
                    println!(
                        "Updated the epiCradle block in {shown}. The rest of the file is unchanged."
                    );
                }
                epicradle_harness::exporter::ExportMerge::AppendedBlock => println!(
                    "{shown} already exists and had no epiCradle block, so the export was added at the end. Your text is unchanged."
                ),
            }
        }
    } else {
        println!("{rendered}");
    }
    Ok(())
}

fn run_eval(kernel: &dyn KernelService, json_mode: bool) -> color_eyre::Result<()> {
    // The kernel's active policy (including an enterprise bundle) gates the eval, not the default.
    let report = kernel.run_eval();
    if json_mode {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "epiCradle Enterprise Eval ({}/{} passed) | Workspace: {}",
            report.passed,
            report.total,
            report.workspace.display()
        );
        for check in &report.checks {
            let status = if check.passed { "PASS" } else { "FAIL" };
            println!(
                "  [{status}] {:<26} ({:<16}, {:>3}ms) {}",
                check.id, check.category, check.duration_ms, check.detail
            );
        }
    }
    if !report.all_passed {
        bail!(
            "evaluation suite failed ({}/{} gates passed)",
            report.passed,
            report.total
        );
    }
    Ok(())
}

fn run_config(workspace: &Path, data_dir: &Path, action: &ConfigAction) -> color_eyre::Result<()> {
    match action {
        ConfigAction::Show { json } => {
            let mut merged = EpiCradleConfig::load_merged(data_dir, workspace);
            merged.model_settings = merged.model_settings_for_workspace(workspace);
            // Show only this workspace's effective values, not other workspace paths.
            merged.workspace_effort.clear();
            if *json {
                println!("{}", serde_json::to_string_pretty(&merged)?);
                return Ok(());
            }
            println!(
                "epiCradle Configuration (global: {}, workspace: {})",
                EpiCradleConfig::global_path(data_dir).display(),
                EpiCradleConfig::workspace_path(workspace).display()
            );
            println!(
                "  provider:      {}",
                merged.provider.as_deref().unwrap_or("(multi-provider hub)")
            );
            println!(
                "  model:         {}",
                merged.model.as_deref().unwrap_or("(unset / default)")
            );
            println!(
                "  orchestrator:  {}",
                merged
                    .model_classes
                    .orchestrator
                    .as_deref()
                    .unwrap_or("(fallback to model)")
            );
            println!(
                "  coder:         {}",
                merged
                    .model_classes
                    .coder
                    .as_deref()
                    .unwrap_or("(fallback to orchestrator)")
            );
            println!(
                "  lite:          {}",
                merged
                    .model_classes
                    .lite
                    .as_deref()
                    .unwrap_or("(fallback to orchestrator)")
            );
            println!(
                "  reviewer:      {}",
                merged
                    .model_classes
                    .reviewer
                    .as_deref()
                    .unwrap_or("(fallback to orchestrator)")
            );
            println!(
                "  lmstudio_url:  {}",
                merged
                    .providers
                    .lmstudio_url
                    .as_deref()
                    .unwrap_or("http://127.0.0.1:1234")
            );
            for (name, url) in &merged.providers.lmstudio_servers {
                println!("  lmstudio@{name}: {url}");
            }
            println!(
                "  ollama_url:    {}",
                merged
                    .providers
                    .ollama_url
                    .as_deref()
                    .unwrap_or("http://127.0.0.1:11434")
            );
            println!(
                "  bedrock_reg:   {}",
                merged
                    .providers
                    .bedrock_region
                    .as_deref()
                    .unwrap_or("(env/aws-default)")
            );
            println!(
                "  budget_usd:    {}",
                merged
                    .budget_usd
                    .map_or_else(|| "(unset)".into(), |v| format!("${v:.4}"))
            );
            println!(
                "  raw:           {}",
                merged
                    .raw
                    .map_or_else(|| "(unset / false)".into(), |v| v.to_string())
            );
            println!(
                "  theme:         {}",
                merged.theme.as_deref().unwrap_or("(unset / dark)")
            );
            println!("  model settings: {}", merged.model_settings.summary());
            println!(
                "  auto_approve:  {}",
                merged
                    .auto_approve
                    .map_or_else(|| "(unset / false)".into(), |v| v.to_string())
            );
            println!(
                "  policy_bundle: {}",
                merged
                    .policy_bundle
                    .as_ref()
                    .map_or_else(|| "(unset)".into(), |p| p.display().to_string())
            );
            Ok(())
        }
        ConfigAction::Set {
            key,
            value,
            workspace_scope,
        } => {
            let scoped_effort =
                *workspace_scope && epicradle_types::ModelSettings::is_effort_key(key);
            let repo_scope = *workspace_scope && !scoped_effort;
            if repo_scope && !EpiCradleConfig::is_workspace_allowed_key(key) {
                bail!(
                    "`{key}` is security-sensitive and cannot be persisted in workspace `.epicradle/config.json`; set it in global config (without `--workspace-scope`) or pass a CLI flag"
                );
            }
            let target_path = if repo_scope {
                EpiCradleConfig::workspace_path(workspace)
            } else {
                EpiCradleConfig::global_path(data_dir)
            };
            // Locked read-modify-write that keeps keys this version does not know.
            EpiCradleConfig::update_file(&target_path, |cfg| {
                if scoped_effort {
                    let path = workspace
                        .canonicalize()
                        .map_err(|e| format!("resolve workspace {}: {e}", workspace.display()))?;
                    let settings = cfg.workspace_effort.entry(path.clone()).or_default();
                    settings.set(key, value)?;
                    if settings.is_empty() {
                        cfg.workspace_effort.remove(&path);
                    }
                    return Ok(());
                }
                cfg.set_key(key, value).map_err(|e| e.to_string())?;
                if key == "lmstudio_url"
                    || key.starts_with("lmstudio_servers.")
                    || key.starts_with("providers.custom.")
                {
                    epicradle_runtime::connectllm_provider::validate_provider_endpoints(
                        &cfg.providers,
                    )
                    .map_err(|e| e.to_string())?;
                }
                Ok(())
            })
            .map_err(|e| color_eyre::eyre::eyre!("{e}"))?;
            println!("Saved `{key}={value}` -> {}", target_path.display());
            Ok(())
        }
    }
}

async fn run_reflect(
    kernel: Arc<dyn KernelService>,
    session: Option<&str>,
    json_mode: bool,
) -> color_eyre::Result<()> {
    let sid = if let Some(raw) = session {
        raw.parse::<SessionId>()?
    } else {
        let sessions = kernel.list_sessions(1).await?;
        let Some(latest) = sessions.first() else {
            bail!("no persisted sessions found to reflect");
        };
        latest.id
    };
    let lessons = kernel.reflect_session(sid).await?;
    if json_mode {
        println!("{}", serde_json::to_string_pretty(&lessons)?);
        return Ok(());
    }
    println!("Reflected {} lessons from session {sid}:", lessons.len());
    for lesson in &lessons {
        println!(
            "  [{} -> {:?}] {}: {}",
            lesson.category.label(),
            lesson.target_component,
            lesson.title,
            lesson.insight
        );
    }
    Ok(())
}

async fn run_evolve(
    kernel: Arc<dyn KernelService>,
    objective: Option<String>,
    mode: EvolutionMode,
    apply: bool,
    show_diff: bool,
    json_mode: bool,
) -> color_eyre::Result<()> {
    let baseline = show_diff.then(|| kernel.harness_tree());
    let report = kernel
        .evolve_harness_with_mode(objective, mode, apply)
        .await?;
    if json_mode {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    println!("{}", report.summary);
    if apply {
        if report.accepted {
            println!("Applied to .epicradle/.");
        } else {
            println!("Nothing was applied.");
        }
    }
    for candidate in &report.candidates {
        let checks = candidate
            .measured
            .map_or_else(|| "not measured".to_owned(), |m| format!("checks {m:+.1}"));
        println!(
            "  {:<18} valid={} issues={} always_on={} chars ({:.1}%) {checks}",
            candidate.candidate_id,
            candidate.valid,
            candidate.issue_count,
            candidate.always_on_chars,
            candidate.budget_pct
        );
    }
    if !report.composed_paths.is_empty() {
        println!("Files: {}", report.composed_paths.join(", "));
    }
    if let Some(base) = baseline {
        println!(
            "\n{}",
            epicradle_evolve::render_evolution_diff(&base, &report)
        );
    }
    Ok(())
}

async fn run_telemetry(
    kernel: Arc<dyn KernelService>,
    action: &TelemetryAction,
) -> color_eyre::Result<()> {
    match action {
        TelemetryAction::Export { id, out, endpoint } => {
            let sid: SessionId = id.parse()?;
            let otlp = kernel.export_telemetry(sid).await?;
            if let Some(path) = out {
                if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                    fs::create_dir_all(parent)?;
                }
                fs::write(path, serde_json::to_vec_pretty(&otlp)?)?;
                println!(
                    "Wrote OTLP/JSON trace for session {sid} -> {}",
                    path.display()
                );
            }
            if let Some(url) = endpoint {
                let status = push_session_otlp_http(url, &otlp).await?;
                println!("Pushed OTLP/JSON trace for session {sid} -> {url} (HTTP {status})");
            }
            if out.is_none() && endpoint.is_none() {
                println!("{}", serde_json::to_string_pretty(&otlp)?);
            }
            Ok(())
        }
    }
}

fn run_policy(action: &PolicyAction) -> color_eyre::Result<()> {
    match action {
        PolicyAction::Sign {
            file,
            issuer,
            key_id,
            secret,
            secret_file,
            bundle_version,
            locked,
            out,
        } => {
            let secret = secrets::resolve_required(
                "--secret",
                "EPICRADLE_POLICY_SECRET",
                secret.as_deref(),
                secret_file.as_deref(),
            )?;
            let cedar_source = fs::read_to_string(file)
                .wrap_err_with(|| format!("read cedar policy {}", file.display()))?;
            let bundle = PolicyBundle {
                version: *bundle_version,
                issuer: issuer.clone(),
                issued_at: Timestamp::now(),
                expires_at: None,
                cedar_source,
                locked: *locked,
            };
            let signed = BundleSigner::resolve(&secret)
                .wrap_err("resolve policy signing key")?
                .sign(bundle, key_id);
            if let Some(parent) = out.parent().filter(|p| !p.as_os_str().is_empty()) {
                fs::create_dir_all(parent)?;
            }
            fs::write(out, serde_json::to_vec_pretty(&signed)?)?;
            println!(
                "Signed enterprise policy bundle -> {} (key_id={}, locked={}, sha={})",
                out.display(),
                signed.key_id,
                signed.bundle.locked,
                signed.signature_hex
            );
            Ok(())
        }
        PolicyAction::Verify {
            bundle,
            secret,
            secret_file,
        } => {
            let secret = secrets::resolve_required(
                "--secret",
                "EPICRADLE_POLICY_SECRET",
                secret.as_deref(),
                secret_file.as_deref(),
            )?;
            let bytes = fs::read(bundle)
                .wrap_err_with(|| format!("read signed bundle {}", bundle.display()))?;
            let signed: SignedPolicyBundle =
                serde_json::from_slice(&bytes).wrap_err("parse signed policy bundle JSON")?;
            let key = BundleKey::resolve(&secret).wrap_err("resolve policy verification key")?;
            signed
                .verify_with(&key)
                .wrap_err("verify signed enterprise policy bundle")?;
            println!(
                "Verified bundle: issuer={} key_id={} locked={} version={}",
                signed.bundle.issuer, signed.key_id, signed.bundle.locked, signed.bundle.version
            );
            Ok(())
        }
        PolicyAction::Keygen => {
            let (signing, verifying) = generate_ed25519_keypair();
            let hex = |b: &[u8]| {
                b.iter().fold(String::new(), |mut acc, x| {
                    use std::fmt::Write as _;
                    let _ = write!(acc, "{x:02x}");
                    acc
                })
            };
            println!(
                "verifying key (give to endpoints): ed25519:{}",
                hex(&verifying)
            );
            println!(
                "signing key (keep offline):        ed25519-seed:{}",
                hex(&signing)
            );
            Ok(())
        }
    }
}

async fn resolve_optional_crewmate_id(
    kernel: &dyn KernelService,
    slug_or_id: Option<&str>,
) -> color_eyre::Result<Option<epicradle_types::CrewmateId>> {
    let Some(raw) = slug_or_id else {
        return Ok(None);
    };
    let rec = kernel
        .get_crewmate(raw.to_owned())
        .await?
        .ok_or_else(|| color_eyre::eyre::eyre!("crewmate `{raw}` not found"))?;
    Ok(Some(rec.id))
}

async fn run_crewmate(
    kernel: Arc<dyn KernelService>,
    action: &CrewmateAction,
) -> color_eyre::Result<()> {
    match action {
        CrewmateAction::Create {
            slug,
            name,
            role,
            model,
            daily_budget_usd,
            overlay,
            json,
        } => {
            let rec = kernel
                .register_crewmate(CrewmateSpec {
                    slug: slug.clone(),
                    display_name: name.clone().unwrap_or_else(|| slug.clone()),
                    role: role.clone(),
                    model_override: model.clone(),
                    daily_budget_usd: *daily_budget_usd,
                    harness_overlay: overlay.clone(),
                })
                .await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&rec)?);
            } else {
                println!(
                    "Registered crewmate `{}` ({}) -> front_desk={} model={}",
                    rec.slug, rec.id, rec.front_desk_session_id, rec.model
                );
            }
            Ok(())
        }
        CrewmateAction::List { status, json } => {
            let list = kernel.list_crewmates(status.map(Into::into)).await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&list)?);
                return Ok(());
            }
            if list.is_empty() {
                println!("No crewmates registered.");
                return Ok(());
            }
            for c in &list {
                println!(
                    "{:<18} {:<10} {} (session={}, model={})",
                    c.slug,
                    plain(&c.status),
                    c.role,
                    c.front_desk_session_id,
                    c.model
                );
            }
            Ok(())
        }
        CrewmateAction::Show { slug_or_id, json } => {
            let rec = kernel
                .get_crewmate(slug_or_id.clone())
                .await?
                .ok_or_else(|| color_eyre::eyre::eyre!("crewmate `{slug_or_id}` not found"))?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&rec)?);
            } else {
                println!("Crewmate:    {} ({})", rec.display_name, rec.slug);
                println!("ID:          {}", rec.id);
                println!("Status:      {}", plain(&rec.status));
                println!("Role:        {}", rec.role);
                println!("Session:     {}", rec.front_desk_session_id);
                println!("Model:       {}", rec.model);
                if let Some(cap) = rec.daily_budget_usd {
                    println!("Daily Cap:   ${cap:.2}");
                }
            }
            Ok(())
        }
        CrewmateAction::Status {
            slug_or_id,
            status,
            json,
        } => {
            let existing = kernel
                .get_crewmate(slug_or_id.clone())
                .await?
                .ok_or_else(|| color_eyre::eyre::eyre!("crewmate `{slug_or_id}` not found"))?;
            let updated = kernel
                .set_crewmate_status(existing.id, (*status).into())
                .await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&updated)?);
            } else {
                println!(
                    "Crewmate `{}` status -> {}",
                    updated.slug,
                    plain(&updated.status)
                );
            }
            Ok(())
        }
        CrewmateAction::Send {
            slug_or_id,
            prompt,
            json,
        } => {
            let existing = kernel
                .get_crewmate(slug_or_id.clone())
                .await?
                .ok_or_else(|| color_eyre::eyre::eyre!("crewmate `{slug_or_id}` not found"))?;
            execute_session_turn(
                kernel,
                existing.front_desk_session_id,
                prompt.clone(),
                *json,
            )
            .await
        }
    }
}

async fn run_memory(
    kernel: Arc<dyn KernelService>,
    workspace: &Path,
    action: &MemoryAction,
) -> color_eyre::Result<()> {
    match action {
        MemoryAction::Record {
            key,
            content,
            session,
            crewmate,
            tier,
            paths,
            human_approved,
            json,
        } => {
            let sid = resolve_session_id(
                kernel.as_ref(),
                workspace,
                session.as_deref(),
                true,
                "Memory Session",
            )
            .await?;
            let crewmate_id =
                resolve_optional_crewmate_id(kernel.as_ref(), crewmate.as_deref()).await?;
            let fact = kernel
                .record_memory_fact(
                    sid,
                    crewmate_id,
                    key.clone(),
                    content.clone(),
                    (*tier).into(),
                    paths.clone(),
                    *human_approved,
                )
                .await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&fact)?);
            } else {
                println!(
                    "Recorded memory `{}` ({}) [tier={}, trust={:?}]",
                    fact.key,
                    fact.id,
                    fact.tier.as_cedar_str(),
                    fact.trust
                );
            }
            Ok(())
        }
        MemoryAction::List {
            crewmate,
            status,
            check_staleness,
            json,
        } => {
            let crewmate_id =
                resolve_optional_crewmate_id(kernel.as_ref(), crewmate.as_deref()).await?;
            let list = kernel
                .list_memory_facts(crewmate_id, status.map(Into::into), *check_staleness)
                .await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&list)?);
                return Ok(());
            }
            if list.is_empty() {
                println!("No memory facts found.");
                return Ok(());
            }
            for f in &list {
                println!(
                    "{} [{:?} | {} | {:?}] {}: {}",
                    f.id,
                    f.status,
                    f.tier.as_cedar_str(),
                    f.trust,
                    f.key,
                    f.content
                );
            }
            Ok(())
        }
        MemoryAction::Promote { id, tier, by, json } => {
            let fact_id: MemoryFactId = id.parse()?;
            let updated = kernel
                .promote_memory_fact(fact_id, (*tier).into(), by.clone())
                .await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&updated)?);
            } else {
                println!(
                    "Promoted memory `{}` ({}) -> {} (approved by {by})",
                    updated.key,
                    updated.id,
                    updated.tier.as_cedar_str()
                );
            }
            Ok(())
        }
    }
}

async fn run_artifact(
    kernel: Arc<dyn KernelService>,
    workspace: &Path,
    action: &ArtifactAction,
) -> color_eyre::Result<()> {
    match action {
        ArtifactAction::Publish {
            slug,
            title,
            kind,
            media_type,
            file,
            content,
            session,
            crewmate,
            json,
        } => {
            let bytes = match (file, content) {
                (Some(path), None) => fs::read(path)
                    .wrap_err_with(|| format!("read artifact payload {}", path.display()))?,
                (None, Some(inline)) => inline.as_bytes().to_vec(),
                (Some(_), Some(_)) => bail!("pass either `--file` or `--content`, not both"),
                (None, None) => bail!("pass `--file <path>` or `--content <text>`"),
            };
            let sid = resolve_session_id(
                kernel.as_ref(),
                workspace,
                session.as_deref(),
                true,
                "Artifact Session",
            )
            .await?;
            let crewmate_id =
                resolve_optional_crewmate_id(kernel.as_ref(), crewmate.as_deref()).await?;
            let rec = kernel
                .publish_artifact(
                    sid,
                    slug.clone(),
                    title.clone().unwrap_or_else(|| slug.clone()),
                    (*kind).into(),
                    media_type.clone(),
                    bytes,
                    crewmate_id,
                )
                .await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&rec)?);
            } else {
                println!(
                    "Published artifact `{}` v{} ({}) [{} bytes, cas={}, cost=${:.4}]",
                    rec.slug,
                    rec.version,
                    rec.id,
                    rec.size_bytes,
                    rec.blob_hash.short(),
                    rec.provenance.cost_usd
                );
            }
            Ok(())
        }
        ArtifactAction::List { slug, limit, json } => {
            let list = kernel.list_artifacts(slug.clone(), *limit).await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&list)?);
                return Ok(());
            }
            if list.is_empty() {
                println!("No artifacts published.");
                return Ok(());
            }
            for a in &list {
                println!(
                    "{:<18} v{:<3} {:<12} {} ({} bytes, cas={})",
                    a.slug,
                    a.version,
                    plain(&a.kind),
                    a.title,
                    a.size_bytes,
                    a.blob_hash.short()
                );
            }
            Ok(())
        }
        ArtifactAction::Show {
            id_or_slug,
            out,
            json,
        } => {
            let (rec, bytes) = kernel.read_artifact(id_or_slug.clone()).await?;
            if let Some(out_path) = out {
                if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
                    fs::create_dir_all(parent)?;
                }
                fs::write(out_path, &bytes)?;
            }
            if *json {
                let text = String::from_utf8(bytes.clone()).ok();
                let payload = serde_json::json!({
                    "record": rec,
                    "text": text,
                    "byte_len": bytes.len(),
                });
                println!("{}", serde_json::to_string_pretty(&payload)?);
            } else {
                println!("Artifact:  {} v{} ({})", rec.slug, rec.version, rec.id);
                println!("Title:     {}", rec.title);
                println!("Kind:      {} ({})", plain(&rec.kind), rec.media_type);
                println!("File ID:   {}", rec.blob_hash);
                println!(
                    "Provenance: session={} seq={}..{} model={} cost=${:.4} tainted={}",
                    rec.provenance.session_id,
                    rec.provenance.seq_start,
                    rec.provenance.seq_end,
                    rec.provenance.model,
                    rec.provenance.cost_usd,
                    rec.provenance.tainted
                );
                if out.is_none()
                    && let Ok(text) = std::str::from_utf8(&bytes)
                {
                    println!("\n{text}");
                }
            }
            Ok(())
        }
    }
}

async fn run_inbox(
    kernel: Arc<dyn KernelService>,
    workspace: &Path,
    action: &InboxAction,
) -> color_eyre::Result<()> {
    match action {
        InboxAction::List {
            status,
            limit,
            json,
        } => {
            let list = kernel
                .list_action_cards(status.map(Into::into), *limit)
                .await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&list)?);
                return Ok(());
            }
            if list.is_empty() {
                println!("Inbox is empty.");
                return Ok(());
            }
            for c in &list {
                println!(
                    "{} [{:?} | {:?} | {:?}] {}: {}",
                    c.id, c.status, c.attention, c.kind, c.title, c.summary
                );
            }
            Ok(())
        }
        InboxAction::Create {
            title,
            summary,
            kind,
            attention,
            session,
            crewmate,
            payload,
            json,
        } => {
            let sid = resolve_session_id(
                kernel.as_ref(),
                workspace,
                session.as_deref(),
                true,
                "Inbox Session",
            )
            .await?;
            let crewmate_id =
                resolve_optional_crewmate_id(kernel.as_ref(), crewmate.as_deref()).await?;
            let payload_json = match payload.as_deref() {
                Some(raw) => serde_json::from_str(raw).wrap_err("parse `--payload` JSON")?,
                None => serde_json::json!({}),
            };
            let options = vec![
                CardActionOption {
                    id: "approve".into(),
                    label: "Approve".into(),
                    style: "primary".into(),
                },
                CardActionOption {
                    id: "dismiss".into(),
                    label: "Dismiss".into(),
                    style: "secondary".into(),
                },
            ];
            let card = kernel
                .create_action_card(
                    sid,
                    crewmate_id,
                    (*kind).into(),
                    (*attention).into(),
                    title.clone(),
                    summary.clone(),
                    payload_json,
                    options,
                )
                .await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&card)?);
            } else {
                println!(
                    "Added request {} [{}]: {}",
                    card.id, card.title, card.summary
                );
            }
            Ok(())
        }
        InboxAction::Resolve {
            id,
            choice,
            by,
            note,
            json,
        } => {
            let card_id: CardId = id.parse()?;
            let updated = kernel
                .resolve_action_card(card_id, choice.clone(), by.clone(), note.clone())
                .await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&updated)?);
            } else {
                println!(
                    "Answered request {} -> {} (answer: {}, by: {})",
                    updated.id,
                    plain(&updated.status),
                    updated.resolved_choice.as_deref().unwrap_or(""),
                    updated.resolved_by.as_deref().unwrap_or("")
                );
            }
            Ok(())
        }
    }
}

async fn run_mission(
    kernel: Arc<dyn KernelService>,
    action: &MissionAction,
) -> color_eyre::Result<()> {
    match action {
        MissionAction::Plan {
            slug,
            goal,
            spec,
            template,
            title,
            max_concurrency,
            isolated,
            verify_cmd,
            max_retries,
            no_review,
            crewmate,
            json,
        } => {
            let goal_text = goal
                .clone()
                .unwrap_or_else(|| format!("Execute mission `{slug}`"));
            let mission_title = title.clone().unwrap_or_else(|| slug.clone());
            let dag = if let Some(spec_path) = spec {
                let md = fs::read_to_string(spec_path)
                    .wrap_err_with(|| format!("read mission spec {}", spec_path.display()))?;
                epicradle_swarm::SpecDag::from_markdown_checklist(&mission_title, &goal_text, &md)
            } else if *template {
                epicradle_swarm::SpecDag::fixed_example_for_goal(&goal_text)
            } else {
                plan_goal(kernel.as_ref(), &goal_text).await?
            };
            let crewmate_id =
                resolve_optional_crewmate_id(kernel.as_ref(), crewmate.as_deref()).await?;
            let config = MissionConfig {
                max_concurrency: (*max_concurrency).max(1),
                isolated: *isolated,
                max_retries_per_node: *max_retries,
                verify_command: verify_cmd.clone(),
                reviewer_model: None,
                enable_adversarial_review: !*no_review,
                budget_usd: None,
            };
            let rec = kernel
                .create_mission(
                    slug.clone(),
                    mission_title,
                    goal_text,
                    dag,
                    crewmate_id,
                    config,
                )
                .await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&rec)?);
            } else {
                println!(
                    "Planned mission `{}` ({}) -> session={} status={:?}",
                    rec.slug, rec.id, rec.session_id, rec.status
                );
            }
            Ok(())
        }
        MissionAction::Run { slug_or_id, json } | MissionAction::Resume { slug_or_id, json } => {
            let rec = kernel
                .run_mission(slug_or_id.clone(), CancellationToken::new())
                .await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&rec)?);
            } else {
                println!(
                    "Mission `{}` ({}) -> status={:?} receipts={} artifact={}",
                    rec.slug,
                    rec.id,
                    rec.status,
                    rec.verification_receipts.len(),
                    rec.artifact_id
                        .map_or_else(|| "none".into(), |id| id.to_string())
                );
            }
            Ok(())
        }
        MissionAction::List {
            status,
            limit,
            json,
        } => {
            let list = kernel.list_missions(status.map(Into::into), *limit).await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&list)?);
                return Ok(());
            }
            if list.is_empty() {
                println!("No missions found.");
                return Ok(());
            }
            for m in &list {
                println!(
                    "{:<20} {:<10} {} (receipts={}, artifact={})",
                    m.slug,
                    plain(&m.status),
                    m.title,
                    m.verification_receipts.len(),
                    m.artifact_id.map_or_else(|| "-".into(), |a| a.to_string())
                );
            }
            Ok(())
        }
        MissionAction::Show { slug_or_id, json } => {
            let rec = kernel
                .get_mission(slug_or_id.clone())
                .await?
                .ok_or_else(|| color_eyre::eyre::eyre!("mission `{slug_or_id}` not found"))?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&rec)?);
            } else {
                println!("Mission:  {} ({})", rec.title, rec.slug);
                println!("ID:       {}", rec.id);
                println!("Status:   {}", plain(&rec.status));
                println!("Session:  {}", rec.session_id);
                println!("Receipts: {}", rec.verification_receipts.len());
                if let Some(aid) = rec.artifact_id {
                    println!("Artifact: {aid}");
                }
            }
            Ok(())
        }
    }
}

async fn run_schedule(
    kernel: Arc<dyn KernelService>,
    action: &ScheduleAction,
) -> color_eyre::Result<()> {
    match action {
        ScheduleAction::Add {
            slug,
            title,
            cron,
            tz,
            interval_secs,
            webhook_source,
            webhook_secret,
            webhook_secret_file,
            predicate,
            prompt,
            crewmate,
            attention,
            taint,
            json,
        } => {
            let webhook_secret = secrets::resolve(
                "--webhook-secret",
                webhook_secret.as_deref(),
                webhook_secret_file.as_deref(),
            )?;
            let trigger = match (cron.as_deref(), *interval_secs, webhook_source.as_deref()) {
                (Some(expr), None, None) => TriggerKind::Cron {
                    expr: expr.to_owned(),
                    timezone: tz.clone(),
                },
                (None, Some(secs), None) => TriggerKind::IntervalWatch {
                    interval_secs: secs,
                },
                (None, None, Some(source)) => TriggerKind::Webhook {
                    source: source.to_owned(),
                    has_secret: webhook_secret.as_deref().is_some_and(|s| !s.is_empty()),
                },
                _ => bail!(
                    "pass exactly one trigger mode: `--cron <expr>`, `--interval-secs <n>`, or `--webhook-source <src>`"
                ),
            };
            let crewmate_id =
                resolve_optional_crewmate_id(kernel.as_ref(), crewmate.as_deref()).await?;
            let rec = kernel
                .register_schedule(
                    ScheduleSpec {
                        slug: slug.clone(),
                        title: title.clone().unwrap_or_else(|| slug.clone()),
                        trigger,
                        crewmate_id,
                        predicate_command: predicate.clone(),
                        prompt_template: prompt.clone(),
                        attention: (*attention).into(),
                        max_budget_usd: None,
                        taint_on_fire: *taint,
                    },
                    webhook_secret.clone(),
                )
                .await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&rec)?);
            } else {
                println!(
                    "Registered schedule `{}` ({}) -> {} [next={}]",
                    rec.slug,
                    rec.id,
                    rec.trigger.label(),
                    rec.next_run_at
                        .map_or_else(|| "webhook-driven".into(), |t| t.to_string())
                );
            }
            Ok(())
        }
        ScheduleAction::List { status, json } => {
            let list = kernel.list_schedules(status.map(Into::into)).await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&list)?);
                return Ok(());
            }
            if list.is_empty() {
                println!("No schedules registered.");
                return Ok(());
            }
            for s in &list {
                println!(
                    "{:<18} {:<9} {:<26} failures={} next={}",
                    s.slug,
                    plain(&s.status),
                    s.trigger.label(),
                    s.consecutive_failures,
                    s.next_run_at.map_or_else(|| "-".into(), |t| t.to_string())
                );
            }
            Ok(())
        }
        ScheduleAction::Pause { slug_or_id, json } => {
            let rec = kernel
                .set_schedule_status(slug_or_id.clone(), ScheduleStatus::Paused)
                .await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&rec)?);
            } else {
                println!("Paused schedule `{}`", rec.slug);
            }
            Ok(())
        }
        ScheduleAction::Resume { slug_or_id, json } => {
            let rec = kernel
                .set_schedule_status(slug_or_id.clone(), ScheduleStatus::Active)
                .await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&rec)?);
            } else {
                println!("Resumed schedule `{}`", rec.slug);
            }
            Ok(())
        }
        ScheduleAction::Tick {
            slug_or_id,
            force,
            json,
        } => {
            let run = kernel
                .evaluate_schedule_tick(slug_or_id.clone(), *force, CancellationToken::new())
                .await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&run)?);
            } else {
                println!(
                    "Tick `{}` -> {:?} (llm_invoked={}, {}ms): {}",
                    slug_or_id, run.outcome, run.llm_invoked, run.duration_ms, run.summary
                );
            }
            Ok(())
        }
        ScheduleAction::Webhook {
            slug_or_id,
            payload,
            file,
            signature,
            idempotency_key,
            json,
        } => {
            let bytes = match (payload, file) {
                (Some(inline), None) => inline.as_bytes().to_vec(),
                (None, Some(path)) => fs::read(path)
                    .wrap_err_with(|| format!("read webhook payload {}", path.display()))?,
                (Some(_), Some(_)) => bail!("pass either `--payload` or `--file`, not both"),
                (None, None) => bail!("pass `--payload` or `--file`"),
            };
            let run = kernel
                .dispatch_webhook(
                    slug_or_id.clone(),
                    bytes,
                    signature.clone(),
                    idempotency_key.clone(),
                    CancellationToken::new(),
                )
                .await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&run)?);
            } else {
                println!(
                    "Webhook `{}` -> {:?} (llm_invoked={}, tainted={}): {}",
                    slug_or_id, run.outcome, run.llm_invoked, run.tainted, run.summary
                );
            }
            Ok(())
        }
        ScheduleAction::Runs {
            slug_or_id,
            limit,
            json,
        } => {
            let runs = kernel.list_trigger_runs(slug_or_id.clone(), *limit).await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&runs)?);
                return Ok(());
            }
            if runs.is_empty() {
                println!("No trigger runs recorded for `{slug_or_id}`.");
                return Ok(());
            }
            for r in &runs {
                println!(
                    "{} [{:?}] llm={} tainted={} ({}ms): {}",
                    r.created_at, r.outcome, r.llm_invoked, r.tainted, r.duration_ms, r.summary
                );
            }
            Ok(())
        }
    }
}

fn resolve_pack_manifest(spec: &str) -> color_eyre::Result<EpiCradlePackManifest> {
    if let Some(builtin) = find_builtin_pack(spec) {
        return Ok(builtin);
    }
    let path = Path::new(spec);
    if path.exists() {
        let raw = fs::read_to_string(path)
            .wrap_err_with(|| format!("read pack manifest `{}`", path.display()))?;
        let manifest: EpiCradlePackManifest = serde_json::from_str(&raw)
            .wrap_err_with(|| format!("parse pack JSON manifest `{}`", path.display()))?;
        return Ok(manifest);
    }
    bail!(
        "unknown epiCradle Pack `{spec}` (available built-ins: {})",
        builtin_packs()
            .into_iter()
            .map(|p| p.slug)
            .collect::<Vec<_>>()
            .join(", ")
    );
}

async fn run_pack(
    cli: &Cli,
    workspace: &Path,
    data_dir: &Path,
    action: &PackAction,
) -> color_eyre::Result<()> {
    match action {
        PackAction::List { json } => {
            let packs = builtin_packs();
            if *json {
                println!("{}", serde_json::to_string_pretty(&packs)?);
                return Ok(());
            }
            for p in &packs {
                println!(
                    "{:<14} v{:<8} skills={} schedules={} max_usd={:?} — {}",
                    p.slug,
                    p.version,
                    p.skills.len(),
                    p.schedules.len(),
                    p.permissions.max_daily_budget_usd,
                    p.description
                );
            }
            Ok(())
        }
        PackAction::Inspect { pack, json } => {
            let manifest = resolve_pack_manifest(pack)?;
            let report = inspect_pack(workspace, &manifest);
            if *json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "Pack `{}` (v{}) — valid={} kv_invariant={} always_on_budget={:.1}% shell={} net={}",
                    report.slug,
                    manifest.version,
                    report.valid,
                    report.kv_cache_invariant,
                    report.always_on_budget_pct,
                    report.permissions.allow_shell,
                    report.permissions.allow_network
                );
                if !report.issues.is_empty() {
                    println!("Issues:\n  - {}", report.issues.join("\n  - "));
                }
            }
            if !report.valid {
                bail!(
                    "pack `{}` failed pre-flight inspection: {}",
                    report.slug,
                    report.issues.join("; ")
                );
            }
            Ok(())
        }
        PackAction::Install { pack, json } => {
            if cli.attach.is_some() {
                bail!(
                    "`epicradle pack install` requires direct workspace access to write `.epicradle/skills/` and cannot run over `--attach`"
                );
            }
            let manifest = resolve_pack_manifest(pack)?;
            let kernel = build_kernel(cli, workspace, data_dir, cli.auto_approve)?;
            let result = install_pack(&kernel, &manifest).await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&result)?);
            } else {
                println!(
                    "Installed pack `{}` (crewmate={}, skills={:?}, schedules={:?})",
                    result.slug,
                    result.crewmate.slug,
                    result.installed_skills,
                    result.registered_schedules
                );
            }
            Ok(())
        }
    }
}

fn infer_transport_kind(endpoint: &str) -> color_eyre::Result<MeshTransportKind> {
    match epicradle_runtime::MeshEndpoint::parse(endpoint)? {
        epicradle_runtime::MeshEndpoint::Unix(_) => Ok(MeshTransportKind::UnixSocket),
        epicradle_runtime::MeshEndpoint::Tcp { is_tailscale, .. } => Ok(if is_tailscale {
            MeshTransportKind::Tailscale
        } else {
            MeshTransportKind::TcpMesh
        }),
        epicradle_runtime::MeshEndpoint::SshStdio { .. } => Ok(MeshTransportKind::SshStdio),
    }
}

async fn run_mesh(
    cli: &Cli,
    workspace: &Path,
    data_dir: &Path,
    action: &MeshAction,
) -> color_eyre::Result<()> {
    match action {
        MeshAction::Local { json } => {
            let kernel = resolve_service(cli, workspace, data_dir, cli.auto_approve).await?;
            let caps = kernel.local_capabilities();
            if *json {
                println!("{}", serde_json::to_string_pretty(&caps)?);
            } else {
                println!(
                    "os={} arch={} slots={} sandbox={} tags={:?}",
                    caps.os, caps.arch, caps.max_concurrent_slots, caps.sandbox_backend, caps.tags
                );
            }
            Ok(())
        }
        MeshAction::Node { action } => match action {
            MeshNodeAction::Register {
                slug,
                endpoint,
                name,
                os,
                arch,
                tags,
                slots,
                trust,
                token,
                token_file,
                json,
            } => {
                let token = secrets::resolve("--token", token.as_deref(), token_file.as_deref())?;
                let kernel = resolve_service(cli, workspace, data_dir, cli.auto_approve).await?;
                let transport = infer_transport_kind(endpoint)?;
                let mut merged_tags = tags.clone();
                for builtin in [
                    format!("os:{os}"),
                    format!("arch:{arch}"),
                    format!("os:{os}-{arch}"),
                ] {
                    if !merged_tags.iter().any(|t| t.eq_ignore_ascii_case(&builtin)) {
                        merged_tags.push(builtin);
                    }
                }
                let rec = kernel
                    .register_mesh_node(
                        MeshNodeSpec {
                            slug: slug.clone(),
                            display_name: name.clone().unwrap_or_else(|| slug.clone()),
                            endpoint: endpoint.clone(),
                            transport,
                            capabilities: NodeCapabilities {
                                os: os.clone(),
                                arch: arch.clone(),
                                tags: merged_tags,
                                max_concurrent_slots: *slots,
                                models: Vec::new(),
                                sandbox_backend: "remote".into(),
                            },
                            trust: (*trust).into(),
                        },
                        token,
                    )
                    .await?;
                if *json {
                    println!("{}", serde_json::to_string_pretty(&rec)?);
                } else {
                    println!(
                        "Registered mesh peer `{}` ({}) -> {} [{:?}]",
                        rec.slug, rec.id, rec.endpoint, rec.transport
                    );
                }
                Ok(())
            }
            MeshNodeAction::List { status, json } => {
                let kernel = resolve_service(cli, workspace, data_dir, cli.auto_approve).await?;
                let nodes = kernel.list_mesh_nodes(status.map(Into::into)).await?;
                if *json {
                    println!("{}", serde_json::to_string_pretty(&nodes)?);
                    return Ok(());
                }
                if nodes.is_empty() {
                    println!("No Crew Mesh peer nodes registered.");
                    return Ok(());
                }
                for n in &nodes {
                    println!(
                        "{:<16} {:<10} {:<10} {}/{} slots  {}  {}",
                        n.slug,
                        plain(&n.status),
                        plain(&n.transport),
                        n.active_slots,
                        n.capabilities.max_concurrent_slots,
                        n.endpoint,
                        n.capabilities.tags.join(",")
                    );
                }
                Ok(())
            }
            MeshNodeAction::Status {
                slug_or_id,
                status,
                json,
            } => {
                let kernel = resolve_service(cli, workspace, data_dir, cli.auto_approve).await?;
                let rec = kernel
                    .set_mesh_node_status(slug_or_id.clone(), (*status).into())
                    .await?;
                if *json {
                    println!("{}", serde_json::to_string_pretty(&rec)?);
                } else {
                    println!("Mesh peer `{}` -> {}", rec.slug, plain(&rec.status));
                }
                Ok(())
            }
            MeshNodeAction::Ping { target, json } => {
                #[cfg(unix)]
                {
                    let local = build_kernel(cli, workspace, data_dir, cli.auto_approve)?;
                    let nodes = local.list_mesh_nodes(None).await?;
                    let (uri, token) = if let Some(peer) = nodes
                        .iter()
                        .find(|n| n.slug == *target || n.id.to_string() == *target)
                    {
                        let stored_tok = local.get_mesh_node_auth_token(&peer.slug)?;
                        (peer.endpoint.clone(), cli.auth_token.clone().or(stored_tok))
                    } else {
                        (target.clone(), cli.auth_token.clone())
                    };
                    let remote = epicradle_runtime::RemoteKernel::connect_uri(&uri, token).await?;
                    let caps = remote.local_capabilities();
                    if *json {
                        println!("{}", serde_json::to_string_pretty(&caps)?);
                    } else {
                        println!(
                            "Pong `{uri}`: os={} arch={} slots={} tags={:?}",
                            caps.os, caps.arch, caps.max_concurrent_slots, caps.tags
                        );
                    }
                    Ok(())
                }
                #[cfg(not(unix))]
                {
                    let _ = (target, json);
                    bail!("mesh peer ping is only supported on Unix hosts");
                }
            }
        },
        MeshAction::Principal { action } => match action {
            MeshPrincipalAction::Add {
                human_id,
                role,
                crewmates,
                json,
            } => {
                let kernel = resolve_service(cli, workspace, data_dir, cli.auto_approve).await?;
                let rec = kernel
                    .register_shared_principal(SharedCrewPrincipal {
                        human_id: human_id.clone(),
                        role: (*role).into(),
                        allowed_crewmates: crewmates.clone(),
                        created_at: Timestamp::now(),
                    })
                    .await?;
                if *json {
                    println!("{}", serde_json::to_string_pretty(&rec)?);
                } else {
                    println!(
                        "Registered person `{}` ({})",
                        rec.human_id,
                        plain(&rec.role)
                    );
                }
                Ok(())
            }
            MeshPrincipalAction::List { json } => {
                let kernel = resolve_service(cli, workspace, data_dir, cli.auto_approve).await?;
                let list = kernel.list_shared_principals().await?;
                if *json {
                    println!("{}", serde_json::to_string_pretty(&list)?);
                    return Ok(());
                }
                if list.is_empty() {
                    println!("No Shared Crew principals registered (solo local mode).");
                    return Ok(());
                }
                for p in &list {
                    println!(
                        "{:<24} {:<12} crewmates={:?}",
                        p.human_id,
                        plain(&p.role),
                        p.allowed_crewmates
                    );
                }
                Ok(())
            }
        },
        MeshAction::Sync { node, hashes, json } => {
            #[cfg(unix)]
            {
                let local = build_kernel(cli, workspace, data_dir, cli.auto_approve)?;
                let peers = local.list_mesh_nodes(None).await?;
                let peer_rec = peers
                    .into_iter()
                    .find(|n| n.slug == *node || n.id.to_string() == *node)
                    .ok_or_else(|| color_eyre::eyre::eyre!("mesh peer `{node}` not found"))?;
                let token = cli
                    .auth_token
                    .clone()
                    .or(local.get_mesh_node_auth_token(&peer_rec.slug)?);
                let peer =
                    epicradle_runtime::RemoteKernel::connect_uri(&peer_rec.endpoint, token).await?;
                let parsed: Vec<BlobHash> = hashes
                    .iter()
                    .map(|h| h.parse())
                    .collect::<Result<Vec<_>, _>>()?;
                let report = sync_cas_delta(local.as_ref(), &peer, &parsed).await?;
                if *json {
                    println!("{}", serde_json::to_string_pretty(&report)?);
                } else {
                    println!(
                        "Synced to `{}`: requested={} present={} transferred={} bytes={}",
                        peer_rec.slug,
                        report.requested,
                        report.already_present,
                        report.transferred,
                        report.bytes_transferred
                    );
                }
                Ok(())
            }
            #[cfg(not(unix))]
            {
                let _ = (node, hashes, json);
                bail!("mesh CAS sync is only supported on Unix hosts");
            }
        }
        MeshAction::Dispatch {
            node,
            prompt,
            dag_node,
            blobs,
            principal,
            role,
            crewmate,
            session,
            json,
        } => {
            #[cfg(unix)]
            {
                let local = build_kernel(cli, workspace, data_dir, cli.auto_approve)?;
                let local_session = resolve_session_id(
                    local.as_ref(),
                    workspace,
                    session.as_deref(),
                    true,
                    "mesh dispatch",
                )
                .await?;
                let peers = local.list_mesh_nodes(None).await?;
                let peer_rec = peers
                    .into_iter()
                    .find(|n| n.slug == *node || n.id.to_string() == *node)
                    .ok_or_else(|| color_eyre::eyre::eyre!("mesh peer `{node}` not found"))?;
                let token = cli
                    .auth_token
                    .clone()
                    .or(local.get_mesh_node_auth_token(&peer_rec.slug)?);
                let peer =
                    epicradle_runtime::RemoteKernel::connect_uri(&peer_rec.endpoint, token).await?;
                let parsed_blobs: Vec<BlobHash> = blobs
                    .iter()
                    .map(|b| b.parse())
                    .collect::<Result<Vec<_>, _>>()?;
                let receipt = dispatch_node_to_peer_in_session(
                    &local,
                    local_session,
                    &peer,
                    &peer_rec,
                    dag_node.clone(),
                    prompt.clone(),
                    &parsed_blobs,
                    principal,
                    (*role).into(),
                    crewmate,
                    None,
                    CancellationToken::new(),
                )
                .await?;
                if *json {
                    println!("{}", serde_json::to_string_pretty(&receipt)?);
                } else {
                    println!(
                        "Dispatched `{}` -> `{}` ({}ms, in_blobs={}, out_blobs={}, artifact={:?})",
                        receipt.dag_node_id,
                        receipt.node_slug,
                        receipt.duration_ms,
                        receipt.input_blobs_synced,
                        receipt.output_blobs_synced,
                        receipt.output_artifact_hash.as_ref().map(BlobHash::short)
                    );
                }
                Ok(())
            }
            #[cfg(not(unix))]
            {
                let _ = (
                    node, prompt, dag_node, blobs, principal, role, crewmate, session, json,
                );
                bail!("mesh peer dispatch is only supported on Unix hosts");
            }
        }
    }
}

async fn run_channel(
    kernel: Arc<dyn KernelService>,
    action: &ChannelAction,
) -> color_eyre::Result<()> {
    match action {
        ChannelAction::Add {
            slug,
            kind,
            name,
            url,
            min_attention,
            secret,
            secret_file,
            json,
        } => {
            let secret = secrets::resolve("--secret", secret.as_deref(), secret_file.as_deref())?;
            let rec = kernel
                .register_channel_bridge(
                    ChannelBridgeSpec {
                        slug: slug.clone(),
                        kind: (*kind).into(),
                        display_name: name.clone().unwrap_or_else(|| slug.clone()),
                        outbound_url: url.clone(),
                        min_attention: (*min_attention).into(),
                        active: true,
                    },
                    secret,
                )
                .await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&rec)?);
            } else {
                println!(
                    "Registered channel `{}` ({:?}, min_attention={:?})",
                    rec.slug, rec.kind, rec.min_attention
                );
            }
            Ok(())
        }
        ChannelAction::List { json } => {
            let bridges = kernel.list_channel_bridges().await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&bridges)?);
                return Ok(());
            }
            if bridges.is_empty() {
                println!("No channel bridges registered.");
                return Ok(());
            }
            for b in &bridges {
                println!(
                    "{:<16} {:<10} active={:<5} min={:?} url={}",
                    b.slug,
                    b.kind.as_str(),
                    b.active,
                    b.min_attention,
                    b.outbound_url.as_deref().unwrap_or("none")
                );
            }
            Ok(())
        }
        ChannelAction::Bind {
            kind,
            external_user_id,
            human_id,
            role,
            json,
        } => {
            let binding = kernel
                .bind_channel_principal(ChannelBinding {
                    channel_kind: (*kind).into(),
                    external_user_id: external_user_id.clone(),
                    human_id: human_id.clone(),
                    role: (*role).into(),
                    verified: true,
                    created_at: Timestamp::now(),
                })
                .await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&binding)?);
            } else {
                println!(
                    "Bound {}:{} -> {} ({:?})",
                    binding.channel_kind.as_str(),
                    binding.external_user_id,
                    binding.human_id,
                    binding.role
                );
            }
            Ok(())
        }
        ChannelAction::Bindings { kind, json } => {
            let list = kernel.list_channel_bindings(kind.map(Into::into)).await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&list)?);
                return Ok(());
            }
            if list.is_empty() {
                println!("No channel bindings registered.");
                return Ok(());
            }
            for b in &list {
                println!(
                    "{:<10} {:<18} -> {:<24} [{:?}] verified={}",
                    b.channel_kind.as_str(),
                    b.external_user_id,
                    b.human_id,
                    b.role,
                    b.verified
                );
            }
            Ok(())
        }
        ChannelAction::Preview {
            card_id,
            kind,
            json,
        } => {
            let parsed_id: CardId = card_id.parse()?;
            let cards = kernel.list_action_cards(None, 200).await?;
            let card = cards
                .into_iter()
                .find(|c| c.id == parsed_id)
                .ok_or_else(|| color_eyre::eyre::eyre!("action card `{card_id}` not found"))?;
            let projected = project_card_to_channel((*kind).into(), &card);
            if *json {
                println!("{}", serde_json::to_string_pretty(&projected)?);
            } else {
                println!("{projected}");
            }
            Ok(())
        }
        ChannelAction::Callback {
            bridge,
            external_user_id,
            card_id,
            choice,
            payload,
            signature,
            timestamp,
            note,
            json,
        } => {
            let parsed_card: CardId = card_id.parse()?;
            let resolved = kernel
                .process_channel_callback(
                    bridge.clone(),
                    external_user_id.clone(),
                    parsed_card,
                    choice.clone(),
                    payload.as_bytes().to_vec(),
                    signature.clone(),
                    timestamp.clone(),
                    note.clone(),
                )
                .await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&resolved)?);
            } else {
                println!(
                    "Callback applied card `{}` -> {:?} ({:?})",
                    resolved.id, resolved.status, resolved.resolved_choice
                );
            }
            Ok(())
        }
        ChannelAction::Briefing { limit, json } => {
            let cards = kernel
                .list_action_cards(Some(ActionCardStatus::Pending), *limit)
                .await?;
            let md = build_briefing_markdown(&cards);
            if *json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "pending_cards": cards.len(),
                        "briefing_markdown": md,
                    }))?
                );
            } else {
                print!("{md}");
            }
            Ok(())
        }
    }
}

async fn run_deploy(
    kernel: Arc<dyn KernelService>,
    action: &DeployAction,
) -> color_eyre::Result<()> {
    match action {
        DeployAction::Propose {
            artifact_id,
            target,
            ttl_seconds,
            estimated_monthly_cents,
            max_deploy_cents,
            json,
        } => {
            let parsed_art: ArtifactId = artifact_id.parse()?;
            let (rec, card) = kernel
                .propose_deployment(
                    parsed_art,
                    (*target).into(),
                    *ttl_seconds,
                    *estimated_monthly_cents,
                    *max_deploy_cents,
                )
                .await?;
            if *json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "deployment": rec,
                        "card": card,
                    }))?
                );
            } else {
                println!(
                    "Proposed deployment `{}` -> {} (card=`{}`, est={}c, cap={}c, ttl={}s)",
                    rec.id,
                    rec.target.as_str(),
                    card.id,
                    rec.estimated_monthly_cents,
                    rec.max_deploy_cents,
                    rec.ttl_seconds
                );
            }
            Ok(())
        }
        DeployAction::List { status, json } => {
            let list = kernel.list_deployments(status.map(Into::into)).await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&list)?);
                return Ok(());
            }
            if list.is_empty() {
                println!("No deployments recorded.");
                return Ok(());
            }
            for d in &list {
                println!(
                    "{:<26} {:<16} [{:?}] est={}c url={}",
                    d.id,
                    d.artifact_slug,
                    d.status,
                    d.estimated_monthly_cents,
                    d.preview_url.as_deref().unwrap_or("pending")
                );
            }
            Ok(())
        }
        DeployAction::Reap { json } => {
            let reaped = kernel.reap_expired_deployments().await?;
            if *json {
                println!("{}", serde_json::to_string_pretty(&reaped)?);
            } else {
                println!("Reaped {} expired deployment(s).", reaped.len());
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use epicradle_types::FinishReason;

    #[test]
    fn workspace_effort_is_saved_only_in_global_config() {
        use epicradle_types::{Effort, EffortPolicy};

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join("child")).unwrap();
        let set = |key: &str, value: &str, workspace_scope| {
            run_config(
                &repo.join("child/.."),
                &home,
                &ConfigAction::Set {
                    key: key.into(),
                    value: value.into(),
                    workspace_scope,
                },
            )
        };
        set("coder_effort_policy", "manual", false).unwrap();
        set("coder_effort_policy", "bounded:high", true).unwrap();
        assert!(set("coder_effort_policy", "bounded:typo", true).is_err());
        assert!(set("web_search", "on", true).is_err());
        assert!(!EpiCradleConfig::workspace_path(&repo).exists());
        let cfg = EpiCradleConfig::load_merged(&home, &repo);
        assert_eq!(
            cfg.model_settings_for_workspace(&repo).coder_effort_policy,
            Some(EffortPolicy::Bounded(Effort::High))
        );
        assert_eq!(
            cfg.model_settings_for_workspace(&home).coder_effort_policy,
            Some(EffortPolicy::Manual)
        );
        set("coder_effort_policy", "unset", true).unwrap();
        assert!(
            EpiCradleConfig::load_merged(&home, &repo)
                .workspace_effort
                .is_empty()
        );
    }

    #[test]
    fn auto_model_requires_one_loaded_local_chat_model() {
        let model = |name: &str, loaded: bool| {
            serde_json::from_value::<epicradle_types::DiscoveredModel>(
            serde_json::json!({"spec":format!("lmstudio/{name}"),"provider":"lmstudio","model":name,"loaded":loaded,"local":true})
        ).unwrap()
        };
        assert_eq!(
            sole_loaded_model(&[model("first", false), model("second", true)]).as_deref(),
            Some("lmstudio/second")
        );
        assert_eq!(
            sole_loaded_model(&[model("first", true), model("second", true)]),
            None
        );
        assert_eq!(sole_loaded_model(&[model("only-listed", false)]), None);
        let mut unsupported = model("no-tools", true);
        unsupported.supports_tools = Some(false);
        assert_eq!(sole_loaded_model(&[unsupported]), None);
    }

    /// Every help text a user can read, with the path of the command it belongs to.
    fn help_texts(cmd: &clap::Command, path: &str, out: &mut Vec<(String, String)>) {
        for arg in cmd.get_arguments() {
            if matches!(arg.get_id().as_str(), "help" | "version") {
                continue;
            }
            let help = arg.get_help().map_or_default(ToString::to_string);
            out.push((format!("{path} --{}", arg.get_id()), help));
        }
        for sub in cmd.get_subcommands().filter(|s| s.get_name() != "help") {
            let about = sub.get_about().map_or_default(ToString::to_string);
            let sub_path = format!("{path} {}", sub.get_name());
            out.push((sub_path.clone(), about));
            help_texts(sub, &sub_path, out);
        }
    }

    #[test]
    fn every_command_and_flag_is_described_in_plain_words() {
        let mut texts = Vec::new();
        help_texts(&Cli::command(), "epicradle", &mut texts);
        let internal = [
            "c1..c8",
            "`c5`",
            "ULID",
            "DAG",
            "CAS",
            "ActionCard",
            "KV-cache",
            "NDJSON",
            "EventEnvelope",
            "subagent",
            "slug",
            "digest",
            "principal",
            "tier-",
            "Tier-",
        ];
        let mut problems = Vec::new();
        for (path, help) in &texts {
            if help.trim().is_empty() {
                problems.push(format!("{path} has no description"));
            }
            for word in internal {
                if help.contains(word) {
                    problems.push(format!("{path}: `{word}` in `{help}`"));
                }
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }

    #[test]
    fn provider_status_reads_in_plain_words() {
        let info =
            |local: bool, configured: bool, source: Option<&str>| epicradle_types::ProviderInfo {
                id: "p".into(),
                label: "P".into(),
                local,
                configured,
                detail: String::new(),
                requires_api_key: !local,
                credential_source: source.map(str::to_owned),
                env_var: Some("P_API_KEY".into()),
            };
        let model = epicradle_types::DiscoveredModel {
            spec: "p/m".into(),
            provider: "p".into(),
            model: "m".into(),
            local: true,
            loaded: true,
            display_name: None,
            context_window: None,
            max_output_tokens: None,
            quantization: None,
            is_inference_profile: false,
            supports_tools: None,
        };
        assert_eq!(
            provider_status(&info(true, true, None), &[model]),
            "running"
        );
        assert_eq!(provider_status(&info(true, true, None), &[]), "not running");
        assert_eq!(
            provider_status(&info(false, true, Some("env")), &[]),
            "key [REDACTED] (P_API_KEY)"
        );
        assert_eq!(
            provider_status(&info(false, true, Some("stored")), &[]),
            "key [REDACTED] (saved)"
        );
        assert_eq!(
            provider_status(&info(false, false, None), &[]),
            "no key (set P_API_KEY)"
        );
    }

    #[test]
    fn top_level_help_is_grouped_and_lists_every_command_once() {
        let cmd = grouped_command();
        let template = grouped_help_template(&cmd);
        for (heading, _) in COMMAND_GROUPS {
            assert!(template.contains(heading), "{heading}");
        }
        let init = template.find("  init ").unwrap();
        let skill = template.find("  skill ").unwrap();
        let mesh = template.find("  mesh ").unwrap();
        assert!(init < skill && skill < mesh);
        for sub in cmd.get_subcommands().filter(|c| c.get_name() != "help") {
            let line = format!("\n  {:<10} ", sub.get_name());
            assert_eq!(template.matches(&line).count(), 1, "{}", sub.get_name());
        }
        assert!(
            !template.contains("More commands"),
            "a command is in no group"
        );
    }

    #[test]
    fn tui_catalog_covers_visible_commands_and_nested_help() {
        let catalog = command_catalog();
        for cmd in Cli::command()
            .get_subcommands()
            .filter(|cmd| !cmd.is_hide_set())
        {
            assert!(
                catalog
                    .iter()
                    .any(|(path, _)| path == &format!("epicradle {}", cmd.get_name()))
            );
        }
        assert!(
            catalog
                .iter()
                .any(|(path, _)| path.starts_with("epicradle mesh "))
        );
        assert!(catalog.iter().all(|(path, _)| !path.contains("--")));
    }

    #[test]
    fn exec_stops_waiting_on_an_idle_stdin_pipe() {
        use std::io::Write as _;
        let wait = std::time::Duration::from_millis(200);

        let (idle_reader, idle_writer) = std::io::pipe().unwrap();
        let started = std::time::Instant::now();
        assert!(read_if_it_speaks(idle_reader, wait).is_none());
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        drop(idle_writer);

        let (reader, mut writer) = std::io::pipe().unwrap();
        writer.write_all(b"diff --git a b").unwrap();
        drop(writer);
        let bytes = read_if_it_speaks(reader, wait).unwrap().unwrap();
        assert_eq!(bytes, b"diff --git a b");

        let (closed_reader, closed_writer) = std::io::pipe().unwrap();
        drop(closed_writer);
        assert_eq!(
            read_if_it_speaks(closed_reader, wait).unwrap().unwrap(),
            b""
        );
    }

    #[test]
    fn budget_flag_rejects_nan_infinity_and_negatives() {
        assert_eq!(parse_budget_usd("2.5"), Ok(2.5));
        assert_eq!(parse_budget_usd("0"), Ok(0.0));
        for bad in ["NaN", "inf", "-1", "abc"] {
            assert!(parse_budget_usd(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn read_exec_prompt_from_handles_stdin_arg_and_size_limit() {
        assert_eq!(
            read_exec_prompt_from(
                Some("summarize"),
                Some(std::io::Cursor::new(b"diff line\n"))
            )
            .unwrap(),
            "summarize\n\n```stdin\ndiff line\n```"
        );
        assert_eq!(
            read_exec_prompt_from::<std::io::Cursor<&[u8]>>(
                None,
                Some(std::io::Cursor::new(b"  from pipe  "))
            )
            .unwrap(),
            "from pipe"
        );
        assert!(read_exec_prompt_from::<std::io::Cursor<&[u8]>>(None, None).is_err());

        let too_large = vec![b'x'; (MAX_EXEC_STDIN_BYTES as usize) + 1];
        let err = read_exec_prompt_from(None, Some(std::io::Cursor::new(too_large))).unwrap_err();
        assert!(err.to_string().contains("exceeds maximum limit"));
    }

    #[test]
    fn extract_and_validate_json_output_accepts_plain_and_fenced_and_rejects_invalid() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "status": { "type": "string", "enum": ["ok", "fail"] },
                "count": { "type": "integer", "minimum": 1 }
            },
            "required": ["status", "count"],
            "additionalProperties": false
        });
        let validator = jsonschema::validator_for(&schema).unwrap();

        let plain = extract_and_validate_json_output(r#"{"status":"ok","count":3}"#, &validator)
            .expect("plain valid json");
        assert_eq!(plain["count"], 3);

        let fenced = extract_and_validate_json_output(
            "```json\n{\"status\":\"fail\",\"count\":1}\n```",
            &validator,
        )
        .expect("fenced valid json");
        assert_eq!(fenced["status"], "fail");

        assert!(extract_and_validate_json_output("not json", &validator).is_err());
        assert!(
            extract_and_validate_json_output(r#"{"status":"ok","count":0}"#, &validator).is_err()
        );
    }

    #[tokio::test]
    async fn run_exec_output_schema_recovers_via_repair_turn_and_fails_when_exhausted() {
        use epicradle_runtime::{MockProvider, ProviderDelta};

        let dir = tempfile::tempdir().unwrap();
        let schema_path = dir.path().join("schema.json");
        let schema_json = serde_json::json!({
            "type": "object",
            "properties": { "answer": { "type": "integer" } },
            "required": ["answer"],
            "additionalProperties": false
        });
        fs::write(&schema_path, serde_json::to_string(&schema_json).unwrap()).unwrap();

        // Scenario 1: Turn 1 invalid -> Turn 2 repair succeeds cleanly.
        let provider_ok = Arc::new(MockProvider::scripted(vec![
            vec![
                ProviderDelta::TextDelta("not valid json".into()),
                ProviderDelta::Done(FinishReason::Stop),
            ],
            vec![
                ProviderDelta::TextDelta(r#"{"answer": 42}"#.into()),
                ProviderDelta::Done(FinishReason::Stop),
            ],
        ]));
        let kernel_ok: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
            KernelConfig {
                workspace: dir.path().to_path_buf(),
                budget_limits: BudgetLimits::default(),
                approval_mode: ApprovalMode::AskAllMutating,
                max_tokens: 512,
            },
            EventStore::open_in_memory().unwrap(),
            CasStore::open(dir.path().join(".cas-ok")).unwrap(),
            provider_ok,
            ToolRegistry::with_builtins(),
            load_workspace_harness(dir.path()).unwrap(),
        ));
        run_exec(
            kernel_ok,
            dir.path(),
            "Compute answer".into(),
            None,
            false,
            true,
            Some(&schema_path),
        )
        .await
        .expect("repair turn should validate and succeed");

        // Scenario 2: Exhausts 2 repair turns -> non-zero Err.
        let provider_fail = Arc::new(MockProvider::scripted(vec![
            vec![
                ProviderDelta::TextDelta("bad 1".into()),
                ProviderDelta::Done(FinishReason::Stop),
            ],
            vec![
                ProviderDelta::TextDelta(r#"{"answer": "wrong-type"}"#.into()),
                ProviderDelta::Done(FinishReason::Stop),
            ],
            vec![
                ProviderDelta::TextDelta(r#"{"wrong": 1}"#.into()),
                ProviderDelta::Done(FinishReason::Stop),
            ],
        ]));
        let kernel_fail: Arc<dyn KernelService> = Arc::new(LocalKernel::new(
            KernelConfig {
                workspace: dir.path().to_path_buf(),
                budget_limits: BudgetLimits::default(),
                approval_mode: ApprovalMode::AskAllMutating,
                max_tokens: 512,
            },
            EventStore::open_in_memory().unwrap(),
            CasStore::open(dir.path().join(".cas-fail")).unwrap(),
            provider_fail,
            ToolRegistry::with_builtins(),
            load_workspace_harness(dir.path()).unwrap(),
        ));
        let err = run_exec(
            kernel_fail,
            dir.path(),
            "Compute answer".into(),
            None,
            false,
            true,
            Some(&schema_path),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("failed JSON schema validation"));
    }

    fn mock_kernel(
        dir: &Path,
        provider: Arc<dyn LlmProvider>,
        mode: ApprovalMode,
    ) -> Arc<dyn KernelService> {
        Arc::new(LocalKernel::new(
            KernelConfig {
                workspace: dir.to_path_buf(),
                budget_limits: BudgetLimits::default(),
                approval_mode: mode,
                max_tokens: 512,
            },
            EventStore::open_in_memory().unwrap(),
            CasStore::open(dir.join(".cas")).unwrap(),
            provider,
            ToolRegistry::with_builtins(),
            load_workspace_harness(dir).unwrap(),
        ))
    }

    #[tokio::test]
    async fn exec_exits_with_the_denied_code_when_mutating_calls_are_auto_denied() {
        use epicradle_runtime::{MockProvider, ProviderDelta};
        use epicradle_types::{ToolCall, ToolCallId};

        let dir = tempfile::tempdir().unwrap();
        let provider: Arc<dyn LlmProvider> = Arc::new(MockProvider::scripted(vec![
            vec![
                ProviderDelta::ToolUse(ToolCall::new(
                    ToolCallId::new(),
                    "write_file",
                    serde_json::json!({ "path": "out.txt", "content": "blocked" }),
                )),
                ProviderDelta::Done(FinishReason::ToolUse),
            ],
            vec![
                ProviderDelta::TextDelta("I could not write the file.".into()),
                ProviderDelta::Done(FinishReason::Stop),
            ],
        ]));
        let kernel = mock_kernel(dir.path(), provider, ApprovalMode::AskAllMutating);
        let session = kernel.create_session("t".into()).await.unwrap().id;
        let err = execute_session_turn(kernel, session, "write it".into(), true)
            .await
            .unwrap_err();
        assert_eq!(exit::code_for(&err), exit::DENIED, "{err:?}");
        assert!(!dir.path().join("out.txt").exists());
    }

    #[tokio::test]
    async fn exec_succeeds_when_nothing_is_denied() {
        use epicradle_runtime::{MockProvider, ProviderDelta};

        let dir = tempfile::tempdir().unwrap();
        let provider: Arc<dyn LlmProvider> = Arc::new(MockProvider::scripted(vec![vec![
            ProviderDelta::TextDelta("done".into()),
            ProviderDelta::Done(FinishReason::Stop),
        ]]));
        let kernel = mock_kernel(dir.path(), provider, ApprovalMode::AskAllMutating);
        let session = kernel.create_session("t".into()).await.unwrap().id;
        execute_session_turn(kernel, session, "hi".into(), true)
            .await
            .unwrap();
    }

    #[test]
    fn explicit_provider_rejects_config_specs_for_other_providers() {
        let cfg = ProviderEndpointsConfig::default();
        assert!(spec_fits_provider("anthropic/claude", None, &cfg));
        assert!(spec_fits_provider("anthropic/claude", Some("auto"), &cfg));
        assert!(spec_fits_provider(
            "anthropic/claude",
            Some("anthropic"),
            &cfg
        ));
        assert!(!spec_fits_provider(
            "anthropic/claude",
            Some("ollama"),
            &cfg
        ));
        assert!(spec_fits_provider("some-bare-model", Some("ollama"), &cfg));
        assert!(spec_fits_provider(
            "lmstudio@office/m",
            Some("lmstudio"),
            &cfg
        ));
    }
}
