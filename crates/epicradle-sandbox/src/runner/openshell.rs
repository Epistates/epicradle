//! Disposable operator-requested `OpenShell` workers. Never mount or synchronize the checkout.
use std::{path::Path, time::Duration};

use super::{SandboxError, bounded_output};
use epicradle_types::SessionId;

/// JSON is also valid YAML. Keep the preview and the file passed to `OpenShell` identical.
pub const POLICY: &str = r#"{
  "version": 1,
  "landlock": {"compatibility": "hard_requirement"},
  "filesystem_policy": {
    "include_workdir": false,
    "read_only": ["/bin", "/usr", "/lib", "/lib64", "/etc"],
    "read_write": ["/tmp", "/dev/null"]
  },
  "network_policies": {}
}"#;

const WORKLOAD: &str = r#"set -eu
cd /tmp
printf '%s\n' 'total = 0' > fixture
read -r line < fixture
test "$line" = 'total = 0'
printf '%s\n' 'total = 1' > fixture
read -r line < fixture
test "$line" = 'total = 1'
printf '%s\n' epicradle-pilot-ok"#;

fn failed(message: impl Into<String>) -> SandboxError {
    SandboxError::EnforcementFailed(message.into())
}

/// A single disposable worker with a unique label for the cleanup check.
pub struct Pilot {
    gateway: String,
    image: String,
    name: String,
    command: Vec<String>,
}

impl Pilot {
    pub fn new(gateway: &str, image: &str) -> Result<Self, SandboxError> {
        if !gateway.starts_with(|c: char| c.is_ascii_alphanumeric())
            || !gateway
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        {
            return Err(failed("expected a registered OpenShell gateway name"));
        }
        let invalid_image =
            || failed("expected registry/repository@sha256:<64 lowercase hex digits>");
        let (reference, digest) = image.split_once("@sha256:").ok_or_else(invalid_image)?;
        let (registry, repository) = reference.split_once('/').ok_or_else(invalid_image)?;
        let valid_part = |s: &str| {
            let alnum = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
            s.starts_with(alnum)
                && s.ends_with(alnum)
                && s.chars().all(|c| alnum(c) || "-._".contains(c))
        };
        let host = if let Some((host, port)) = registry.split_once(':') {
            if !port.bytes().all(|c| c.is_ascii_digit()) || port.parse::<u16>().unwrap_or(0) == 0 {
                return Err(invalid_image());
            }
            host
        } else {
            registry
        };
        if !host.split('.').all(valid_part)
            || !repository.split('/').all(valid_part)
            || digest.len() != 64
            || !digest
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        {
            return Err(invalid_image());
        }
        Ok(Self {
            command: Vec::new(),
            gateway: gateway.into(),
            image: image.into(),
            name: format!(
                "epicradle-{}",
                SessionId::new().to_string().to_ascii_lowercase()
            ),
        })
    }

    /// Override the smoke test with a non-interactive command from the pinned image.
    pub fn with_command(mut self, command: &[String]) -> Result<Self, SandboxError> {
        if !command.is_empty()
            && (command.len() > 256
                || command[0].is_empty()
                || command
                    .iter()
                    .any(|word| word.len() > 32 * 1024 || word.contains('\0'))
                || command.iter().map(String::len).sum::<usize>() > 256 * 1024)
        {
            return Err(failed("invalid or oversized OpenShell command"));
        }
        self.command = command.to_vec();
        Ok(self)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    fn label(&self) -> String {
        format!("epicradle-pilot={}", self.name)
    }

    /// The exact arguments used by the live check, also exposed for offline inspection.
    pub fn arguments(&self) -> Vec<String> {
        [
            "--gateway",
            &self.gateway,
            "sandbox",
            "create",
            "--name",
            &self.name,
            "--label",
            &self.label(),
            "--no-keep",
            "--no-tty",
            "--no-auto-providers",
            "--timeout",
            "90",
            "--cpu",
            "1",
            "--memory",
            "1Gi",
            "--policy",
            "policy.yaml",
            "--from",
            &self.image,
            "--",
        ]
        .into_iter()
        .map(str::to_owned)
        .chain(if self.command.is_empty() {
            vec!["/bin/sh".into(), "-c".into(), WORKLOAD.into()]
        } else {
            self.command.clone()
        })
        .collect()
    }

    /// Lint first. Return output only after confirming removal. Never replay a failed request.
    pub async fn run(&self, executable: &Path) -> Result<String, SandboxError> {
        let work = tempfile::tempdir()?;
        lint(executable, work.path()).await?;
        let args = self.arguments();
        let out = invoke(
            executable,
            work.path(),
            args.iter().map(String::as_str),
            150,
        )
        .await?;
        // A successful create may have started a worker even if its output was incomplete.
        let saw_result =
            !self.command.is_empty() || out.lines().any(|line| line == "epicradle-pilot-ok");
        // Deletion can lag command completion. Never delete by name on a failed creation.
        let label = self.label();
        let list = [
            "--gateway",
            &self.gateway,
            "sandbox",
            "list",
            "--selector",
            &label,
            "--names",
        ];
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if invoke(executable, work.path(), list, 10)
                    .await?
                    .trim()
                    .is_empty()
                {
                    return if saw_result {
                        Ok(out)
                    } else {
                        Err(failed("missing OpenShell fixture result"))
                    };
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        })
        .await
        .map_err(|_| failed("OpenShell worker cleanup was not confirmed"))?
    }
}

/// Validate the exact policy offline, without contacting a gateway.
pub async fn check_policy(executable: &Path) -> Result<(), SandboxError> {
    let work = tempfile::tempdir()?;
    lint(executable, work.path()).await
}

async fn lint(executable: &Path, dir: &Path) -> Result<(), SandboxError> {
    std::fs::write(dir.join("policy.yaml"), POLICY)?;
    let report = invoke(executable, dir, ["policy", "lint", "policy.yaml"], 15).await?;
    if !report.starts_with("Policy is valid (offline):") {
        return Err(failed(
            "OpenShell did not confirm offline policy validation",
        ));
    }
    Ok(())
}

async fn invoke<'a>(
    executable: &Path,
    dir: &Path,
    args: impl IntoIterator<Item = &'a str>,
    seconds: u64,
) -> Result<String, SandboxError> {
    if !executable.is_absolute() || !executable.is_file() {
        return Err(failed(
            "supply the absolute path to a trusted OpenShell CLI",
        ));
    }
    let mut cmd = epicradle_types::process::command(executable);
    cmd.args(args)
        .current_dir(dir)
        .env_clear()
        .kill_on_drop(true);
    for key in ["HOME", "PATH", "XDG_CONFIG_HOME", "XDG_DATA_HOME"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    #[cfg(unix)]
    cmd.process_group(0);
    let out = bounded_output(&mut cmd, Duration::from_secs(seconds), None).await?;
    let status = out.status.ok_or(SandboxError::Timeout(seconds))?;
    if !status.success() {
        return Err(failed(format!(
            "OpenShell {status}: {}",
            String::from_utf8_lossy(&out.stderr).trim().escape_debug()
        )));
    }
    String::from_utf8(out.stdout).map_err(|_| failed("invalid OpenShell response"))
}
