//! Trusted, process-wide launcher selection. A provider owns isolation, while
//! epiCradle owns path checks, policy, stdio, process groups and deadlines.
use super::{
    Command, EgressPolicy, Launch, Path, PathBuf, SandboxBackend, SandboxError, SandboxMode,
    build_bwrap_args_for, generate_seatbelt_profile_with_roots,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::OnceLock;
use std::time::Duration;

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Capabilities {
    pub read_only: bool,
    pub workspace_write: bool,
    pub extra_write_roots: bool,
    pub deny_network: bool,
    pub unrestricted_network: bool,
    pub domain_filter: bool,
}

pub struct LaunchRequest<'a> {
    pub workspace: &'a Path,
    pub cwd: &'a Path,
    pub launch: Launch<'a>,
    pub mode: SandboxMode,
    pub egress: &'a EgressPolicy,
    pub strict: bool,
    pub write_roots: &'a [PathBuf],
}

/// Providers must enforce the complete request or refuse. Never retry on the host.
pub trait SandboxProvider: Send + Sync {
    fn backend(&self) -> SandboxBackend {
        SandboxBackend::External
    }
    fn capabilities(&self) -> Capabilities;
    fn network_limit(&self) -> Option<&[String]> {
        None
    }
    fn command(&self, request: &LaunchRequest<'_>) -> Result<Command, SandboxError>;
}

static PROVIDER: OnceLock<Box<dyn SandboxProvider>> = OnceLock::new();

/// Install once during host startup, before creating kernels or accepting requests.
pub fn install(provider: impl SandboxProvider + 'static) -> Result<(), SandboxError> {
    PROVIDER
        .set(Box::new(provider))
        .map_err(|_| failed("sandbox provider already selected"))
}

pub fn active_provider() -> &'static dyn SandboxProvider {
    PROVIDER.get_or_init(|| Box::new(Native)).as_ref()
}

fn failed(message: &str) -> SandboxError {
    SandboxError::EnforcementFailed(message.into())
}

pub(super) fn validate(
    provider: &dyn SandboxProvider,
    r: &LaunchRequest<'_>,
) -> Result<SandboxBackend, SandboxError> {
    let c = provider.capabilities();
    let filtered = !r.egress.allowed_domains.is_empty();
    if filtered
        && (!r.egress.allow_network || !c.domain_filter || r.mode == SandboxMode::DangerFullAccess)
    {
        return Err(failed("domain-restricted shell networking unavailable"));
    }
    if r.mode == SandboxMode::DangerFullAccess {
        if r.strict
            || !r.egress.allow_network
            || matches!(
                provider.backend(),
                SandboxBackend::Srt | SandboxBackend::External
            )
        {
            return Err(failed("full access conflicts with required isolation"));
        }
        return Ok(SandboxBackend::EnvScrubbedFallback);
    }
    if provider.backend() == SandboxBackend::EnvScrubbedFallback {
        return Err(failed("OS sandbox unavailable"));
    }
    if (r.mode == SandboxMode::ReadOnly && !c.read_only)
        || (r.mode == SandboxMode::WorkspaceWrite && !c.workspace_write)
        || (!r.write_roots.is_empty() && !c.extra_write_roots)
        || (!r.egress.allow_network && !c.deny_network)
        || (r.egress.allow_network
            && !filtered
            && !c.unrestricted_network
            && provider.network_limit().is_none())
    {
        return Err(failed(
            "sandbox provider cannot enforce requested filesystem or network policy",
        ));
    }
    Ok(provider.backend())
}

pub struct Native;

impl SandboxProvider for Native {
    fn backend(&self) -> SandboxBackend {
        SandboxBackend::native()
    }
    fn capabilities(&self) -> Capabilities {
        let available = self.backend() != SandboxBackend::EnvScrubbedFallback;
        Capabilities {
            read_only: available,
            workspace_write: available,
            extra_write_roots: available,
            deny_network: available,
            unrestricted_network: available,
            domain_filter: false,
        }
    }
    fn command(&self, request: &LaunchRequest<'_>) -> Result<Command, SandboxError> {
        let LaunchRequest {
            workspace: root,
            cwd,
            mode,
            launch,
            egress,
            write_roots: extra,
            ..
        } = *request;
        let backend = validate(self, request)?;
        let cmd = match backend {
            SandboxBackend::MacOsSeatbelt => {
                let mut c = epicradle_types::process::command("/usr/bin/sandbox-exec");
                c.args([
                    "-p",
                    &generate_seatbelt_profile_with_roots(
                        root,
                        crate::env::home_dir().as_deref(),
                        mode,
                        egress.allow_network,
                        extra,
                    ),
                ]);
                c.args(launch.argv());
                c
            }
            SandboxBackend::LinuxBubblewrap => {
                let mut c = epicradle_types::process::command("/usr/bin/bwrap");
                c.args(build_bwrap_args_for(
                    root,
                    cwd,
                    crate::env::home_dir().as_deref(),
                    mode,
                    egress.allow_network,
                    launch,
                    extra,
                ));
                c
            }
            SandboxBackend::EnvScrubbedFallback if mode == SandboxMode::DangerFullAccess => {
                let argv = launch.argv();
                let mut c = epicradle_types::process::command(&argv[0]);
                c.args(&argv[1..]);
                c
            }
            SandboxBackend::External | SandboxBackend::Srt => unreachable!(),
            SandboxBackend::EnvScrubbedFallback => {
                return Err(SandboxError::EnforcementFailed(
                    "OS sandbox unavailable".into(),
                ));
            }
        };
        Ok(cmd)
    }
}

fn trusted_path(path: &Path) -> Result<PathBuf, SandboxError> {
    if !path.is_absolute() || !path.is_file() {
        return Err(failed(
            "expected an absolute path to a trusted provider executable",
        ));
    }
    Ok(path.canonicalize()?)
}

#[derive(Serialize)]
struct Restrictions {
    allow_write: Vec<PathBuf>,
    deny_write: Vec<PathBuf>,
    deny_read: Vec<PathBuf>,
}

impl Restrictions {
    fn new(r: &LaunchRequest<'_>) -> Self {
        use crate::env::{
            PROTECTED_WORKSPACE_PATHS, SENSITIVE_HOME_LITERALS, SENSITIVE_HOME_SUBPATHS,
            cargo_credentials, home_dir, root_write_protected,
        };
        let home = home_dir();
        let mut allow_write = r.write_roots.to_vec();
        if r.mode == SandboxMode::WorkspaceWrite {
            allow_write.push(r.workspace.to_owned());
        }
        let mut deny_write = Vec::new();
        for root in &allow_write {
            deny_write.extend(PROTECTED_WORKSPACE_PATHS.iter().map(|p| root.join(p)));
            deny_write.extend(root_write_protected(root, home.as_deref()));
        }
        let mut deny_read = Vec::new();
        if let Some(home) = home.as_deref() {
            deny_read.extend(
                SENSITIVE_HOME_LITERALS
                    .iter()
                    .chain(SENSITIVE_HOME_SUBPATHS)
                    .map(|p| home.join(p)),
            );
            deny_read.extend(cargo_credentials(Some(home)));
        }
        Self {
            allow_write,
            deny_write,
            deny_read,
        }
    }

    fn check(&self, exe: &Path, r: &LaunchRequest<'_>) -> Result<(), SandboxError> {
        if exe.starts_with(r.workspace) || self.allow_write.iter().any(|root| exe.starts_with(root))
        {
            return Err(failed("provider executable must be outside writable roots"));
        }
        if [r.workspace, r.cwd]
            .iter()
            .any(|path| path.to_str().is_none())
            || self
                .allow_write
                .iter()
                .chain(&self.deny_write)
                .chain(&self.deny_read)
                .any(|path| path.to_str().is_none())
        {
            return Err(failed("provider requires UTF-8 paths"));
        }
        Ok(())
    }
}

/// Versioned control handshake followed by one transparent stdio process per launch.
pub struct External {
    executable: PathBuf,
    capabilities: Capabilities,
}

impl External {
    pub async fn connect(path: &Path) -> Result<Self, SandboxError> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Response {
            jsonrpc: String,
            id: u64,
            result: Reply,
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Reply {
            version: u64,
            capabilities: Capabilities,
        }
        let executable = trusted_path(path)?;
        let mut cmd = epicradle_types::process::command(&executable);
        cmd.arg("--epicradle-sandbox-v1")
            .current_dir("/")
            .env_clear()
            .envs(crate::env::child_env())
            .kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);
        let input =
            br#"{"jsonrpc":"2.0","id":1,"method":"sandbox.capabilities","params":{"version":1}}
"#;
        let out = super::bounded_output(&mut cmd, Duration::from_secs(5), Some(input)).await?;
        if !out.status.is_some_and(|s| s.success()) || out.stdout.len() > 16384 {
            return Err(failed("sandbox provider handshake failed or timed out"));
        }
        let reply: Response = serde_json::from_slice(&out.stdout)
            .map_err(|_| failed("invalid sandbox provider handshake"))?;
        if reply.jsonrpc != "2.0" || reply.id != 1 || reply.result.version != 1 {
            return Err(failed("incompatible sandbox provider handshake"));
        }
        Ok(Self {
            executable,
            capabilities: reply.result.capabilities,
        })
    }
}

impl SandboxProvider for External {
    fn capabilities(&self) -> Capabilities {
        self.capabilities
    }
    fn command(&self, r: &LaunchRequest<'_>) -> Result<Command, SandboxError> {
        let restrictions = Restrictions::new(r);
        restrictions.check(&self.executable, r)?;
        let request = json!({
            "version": 1, "workspace": r.workspace, "cwd": r.cwd, "mode": r.mode,
            "strict": r.strict, "egress": r.egress, "filesystem": restrictions,
        });
        let mut cmd = epicradle_types::process::command(&self.executable);
        cmd.arg("--epicradle-exec-v1")
            .arg(request.to_string())
            .arg("--")
            .args(r.launch.argv());
        Ok(cmd)
    }
}

/// Anthropic Sandbox Runtime. Only explicitly allowed domains can receive traffic.
pub struct Srt {
    executable: PathBuf,
    domains: Vec<String>,
}

impl Srt {
    pub fn new(path: &Path, domains: Vec<String>) -> Result<Self, SandboxError> {
        check_domains(&domains)?;
        Ok(Self {
            executable: trusted_path(path)?,
            domains,
        })
    }
}

fn check_domains(domains: &[String]) -> Result<(), SandboxError> {
    for domain in domains {
        if !domain.contains('.')
            || domain.ends_with('.')
            || domain.contains('*')
            || !EgressPolicy::allow_domains(vec![domain.clone()]).is_host_allowed(domain)
        {
            return Err(failed(
                "SRT requires exact DNS names without ports or wildcards",
            ));
        }
    }
    Ok(())
}

impl SandboxProvider for Srt {
    fn network_limit(&self) -> Option<&[String]> {
        Some(&self.domains)
    }
    fn backend(&self) -> SandboxBackend {
        SandboxBackend::Srt
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            read_only: true,
            workspace_write: true,
            extra_write_roots: true,
            deny_network: true,
            unrestricted_network: false,
            domain_filter: true,
        }
    }
    fn command(&self, r: &LaunchRequest<'_>) -> Result<Command, SandboxError> {
        let fs = Restrictions::new(r);
        fs.check(&self.executable, r)?;
        for path in fs
            .allow_write
            .iter()
            .chain(&fs.deny_write)
            .chain(&fs.deny_read)
        {
            if path
                .to_str()
                .is_none_or(|s| s.contains(['*', '?', '[', ']', '{', '}', '\\', '$', '!']))
            {
                return Err(failed(
                    "SRT requires literal UTF-8 paths without glob or expansion syntax",
                ));
            }
        }
        let domains = if r.egress.allow_network && r.egress.allowed_domains.is_empty() {
            &self.domains
        } else {
            &r.egress.allowed_domains
        };
        check_domains(domains)?;
        if domains.iter().any(|d| !self.domains.contains(d)) {
            return Err(failed("requested domain outside SRT operator allowlist"));
        }
        let settings = json!({
            "network": {"allowedDomains": domains, "deniedDomains": [], "strictAllowlist": true},
            "filesystem": {
                "allowWrite": fs.allow_write, "denyRead": fs.deny_read,
                "denyWrite": fs.deny_write, "allowRead": [],
            },
        });
        // Use an inherited pipe for settings. No mutable file in the project and
        // the child's original stdin is still available for hooks and protocols.
        let mut cmd = epicradle_types::process::command("/bin/bash");
        cmd.args([
            "-p",
            "-c",
            r#"exec "$1" --settings <(printf '%s' "$2") -- "${@:3}""#,
            "epicradle-srt",
        ])
        .arg(&self.executable)
        .arg(settings.to_string())
        .args(r.launch.argv());
        Ok(cmd)
    }
}
