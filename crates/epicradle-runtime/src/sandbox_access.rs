//! The folders the user's settings let sandboxed commands write to.
//!
//! Two files can say so: the global config (every project) and the project's own
//! `.epicradle/config.json`. A project file comes from the repository, so it counts only while the
//! workspace is trusted (the trust record covers that file: editing it asks for trust again).
//! Both are read again when they change, so `epicradle sandbox allow` takes effect in a running chat.
//!
//! File-tool reads are suspended after taint. Configured command writes remain subject to Cedar.

use std::path::{Path, PathBuf};

use epicradle_policy::{ApprovedSandbox, PolicyEngine, PolicyInput};
use epicradle_sandbox::access::{Origin, Resolved, resolve_for_user};
use epicradle_types::{EpiCradleSettings, PolicyAuditEntry, PolicyEffect, SandboxSettings};

use crate::folder_access::FolderGrant;

/// The same Cedar decisions apply to the CLI preview, approval requests and native launches.
pub struct SandboxPolicy<'a> {
    /// Active engine including any signed, global and trusted project rules.
    pub engine: &'a PolicyEngine,
    /// Whether the workspace trust record still matches.
    pub trusted: bool,
    /// Whether the session has read untrusted content.
    pub tainted: bool,
    /// Plan mode never supplies command write roots.
    pub plan_mode: bool,
}

impl SandboxPolicy<'_> {
    fn check(&self, path: &Path, write: bool, origin: &str, preset: &str) -> PolicyAuditEntry {
        let input = PolicyInput {
            principal: "interactive".into(),
            tool_name: if write {
                "sandbox_write"
            } else {
                "sandbox_read"
            }
            .into(),
            target: path.display().to_string(),
            read_only: !write,
            repo_trusted: self.trusted,
            tainted: self.tainted,
            plan_mode: self.plan_mode,
            ..PolicyInput::default()
        };
        self.engine.evaluate_sandbox_root(&input, origin, preset)
    }

    /// Check a folder from a chat or from the persistent grants store.
    #[must_use]
    pub fn grant(&self, path: &Path, write: bool) -> PolicyAuditEntry {
        self.check(path, write, "grant", "")
    }

    /// Restrict roots to what policy permits. Writes and file-tool reads are independent.
    pub fn filter(
        &self,
        configured: &mut Resolved,
        grants: &mut Vec<FolderGrant>,
    ) -> Vec<PolicyAuditEntry> {
        let mut denied = Vec::new();
        let mut allowed = |audit: PolicyAuditEntry| {
            if audit.effect == PolicyEffect::Allow {
                true
            } else {
                configured.problems.push(format!(
                    "{} {} — {}",
                    audit.tool_name, audit.target, audit.reason
                ));
                denied.push(audit);
                false
            }
        };
        configured.roots.retain(|root| {
            let origin = match root.origin {
                Origin::Global => "global",
                Origin::Project => "project",
            };
            let preset = root.source.strip_prefix("preset ").unwrap_or("");
            (root.write || !self.tainted)
                && allowed(self.check(&root.path, root.write, origin, preset))
        });
        grants.retain_mut(|g| {
            if !g.path.is_dir()
                || g.path.canonicalize().as_ref().ok() != Some(&g.path)
                || epicradle_sandbox::folder_grant_problem(&g.path, g.write).is_some()
            {
                return false;
            }
            if g.write {
                g.write = allowed(self.grant(&g.path, true));
            }
            allowed(self.grant(&g.path, false))
        });
        denied
    }
}

/// Approved folders, split by how they may be used.
#[derive(Default)]
pub(crate) struct Access {
    pub reads: Vec<PathBuf>,
    pub writes: Vec<PathBuf>,
}

impl Access {
    pub fn new(configured: Resolved, grants: Vec<FolderGrant>) -> Self {
        let mut access = Self::default();
        for g in grants {
            if g.write {
                access.writes.push(g.path.clone());
            }
            access.reads.push(g.path);
        }
        for root in configured.roots {
            let paths = if root.write {
                &mut access.writes
            } else {
                &mut access.reads
            };
            if !paths.contains(&root.path) {
                paths.push(root.path);
            }
        }
        access
    }

    pub fn covers(&self, path: &Path, write: bool) -> bool {
        let roots = if write { &self.writes } else { &self.reads };
        roots.iter().any(|root| path.starts_with(root))
    }
}

/// The global and project sandbox settings of one workspace.
#[derive(Debug, Default)]
pub struct SandboxAccess {
    files: Option<(PathBuf, PathBuf)>,
    /// Problems already reported, so a bad entry is logged once, not on every command.
    reported: Vec<String>,
}

impl SandboxAccess {
    /// Reads the global file in `data_dir` and the project file of `workspace`.
    pub fn load(&mut self, data_dir: &Path, workspace: &Path) {
        self.files = Some((
            EpiCradleSettings::global_path(data_dir),
            EpiCradleSettings::workspace_path(workspace),
        ));
    }

    /// Scan only on a new trust decision. Never grant from a partial scan.
    pub(crate) fn detect_for_trust(&self, workspace: &Path) -> Vec<String> {
        let Some((global, _)) = &self.files else {
            return Vec::new();
        };
        let Ok(settings) = EpiCradleSettings::load_file(global) else {
            return Vec::new();
        };
        if settings.sandbox.auto_presets == Some(false) {
            return Vec::new();
        }
        let scan = epicradle_sandbox::access::detect(workspace, true);
        if scan.incomplete {
            tracing::warn!("Incomplete workspace scan, skipping automatic sandbox presets");
            return Vec::new();
        }
        scan.matches.into_keys().map(str::to_owned).collect()
    }

    fn settings(
        &self,
        approved: &ApprovedSandbox,
    ) -> (SandboxSettings, SandboxSettings, Vec<String>) {
        let Some((global, project)) = &self.files else {
            return Default::default();
        };
        let global = EpiCradleSettings::load_file(global).map_or_else(
            |err| {
                tracing::warn!("sandbox settings ignored: {err}");
                SandboxSettings {
                    auto_presets: Some(false),
                    ..Default::default()
                }
            },
            |s| s.sandbox,
        );
        let project = match &approved.config_digest {
            None => SandboxSettings::default(),
            Some(digest) => {
                let Some(settings) = std::fs::read(project)
                    .ok()
                    .filter(|bytes| blake3::hash(bytes).to_hex().as_str() == digest)
                    .and_then(|bytes| serde_json::from_slice::<EpiCradleSettings>(&bytes).ok())
                else {
                    tracing::warn!("approved project sandbox settings unavailable");
                    return (global, SandboxSettings::default(), Vec::new());
                };
                settings.sandbox
            }
        };
        let mut names = approved.auto_presets.clone();
        names.retain(|name| {
            epicradle_sandbox::access::preset(name).is_some()
                && [&global, &project].iter().all(|s| {
                    s.auto_presets != Some(false)
                        && !s
                            .excluded_presets
                            .iter()
                            .chain(&s.presets)
                            .any(|p| p.trim() == name)
                })
        });
        (global, project, names)
    }

    /// Names selected before per-directory checks and policy filtering.
    pub fn auto_presets(&self, approved: &ApprovedSandbox) -> Vec<String> {
        if approved.auto_presets.is_empty() {
            return Vec::new();
        }
        self.settings(approved).2
    }

    /// Resolve global settings and only the project bytes approved by the trust store.
    pub fn effective(&mut self, approved_config: Option<&str>) -> Resolved {
        self.resolve(&ApprovedSandbox {
            config_digest: approved_config.map(str::to_owned),
            ..Default::default()
        })
        .0
    }

    /// Apply automatic selections as ordinary project presets.
    pub fn resolve(&mut self, approved: &ApprovedSandbox) -> (Resolved, Vec<String>) {
        let (global, mut project, names) = self.settings(approved);
        project.presets.extend(names.iter().cloned());
        let resolved = resolve_for_user(&[(Origin::Global, &global), (Origin::Project, &project)]);
        for problem in &resolved.problems {
            if !self.reported.contains(problem) {
                tracing::warn!("sandbox setting left out: {problem}");
                self.reported.push(problem.clone());
            }
        }
        (resolved, names)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use epicradle_types::SandboxSettings;

    fn write(path: &Path, settings: &SandboxSettings) {
        EpiCradleSettings {
            sandbox: settings.clone(),
            ..EpiCradleSettings::default()
        }
        .save(path)
        .unwrap();
    }

    #[test]
    fn global_entries_always_count_and_project_entries_only_for_a_trusted_workspace() {
        let data = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        let (global_dir, project_dir) =
            (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        write(
            &EpiCradleSettings::global_path(data.path()),
            &SandboxSettings {
                write_roots: vec![global_dir.path().display().to_string()],
                ..SandboxSettings::default()
            },
        );
        write(
            &EpiCradleSettings::workspace_path(ws.path()),
            &SandboxSettings {
                write_roots: vec![project_dir.path().display().to_string()],
                ..SandboxSettings::default()
            },
        );
        let mut access = SandboxAccess::default();
        access.load(data.path(), ws.path());

        let untrusted = access.effective(None);
        assert_eq!(untrusted.roots.len(), 1);
        assert_eq!(untrusted.roots[0].origin, Origin::Global);
        let mut trust = epicradle_policy::TrustStore::in_memory();
        trust.set_trusted(ws.path(), true).unwrap();
        let (_, digest) = trust.status_with_config(ws.path());
        let trusted = access.effective(digest.as_deref());
        assert_eq!(trusted.roots.len(), 2);
        assert_eq!(trusted.roots[1].origin, Origin::Project);
        assert_eq!(access.effective(Some("stale")).roots.len(), 1);
    }

    #[test]
    fn a_change_to_the_file_is_noticed_without_a_restart() {
        let data = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let mut access = SandboxAccess::default();
        access.load(data.path(), ws.path());
        assert_eq!(access.effective(None).roots, Vec::new());

        write(
            &EpiCradleSettings::global_path(data.path()),
            &SandboxSettings {
                write_roots: vec![folder.path().display().to_string()],
                ..SandboxSettings::default()
            },
        );
        assert_eq!(access.effective(None).roots.len(), 1);
    }

    #[test]
    fn nothing_is_allowed_before_any_file_is_read() {
        let mut access = SandboxAccess::default();
        assert_eq!(access.effective(None).roots, Vec::new());
    }
}
