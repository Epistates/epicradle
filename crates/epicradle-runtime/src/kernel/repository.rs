//! Sibling operations never change the session's primary workspace. The selector
//! names one physical checkout; a grant is authorization, not a path alias.
use super::{
    ApprovalMode, EventEnvelope, EventKind, LocalKernel, Path, PathBuf, PolicyEffect, PolicyInput,
    RuntimeError, SessionId, ToolCall, TurnId, lock,
};
use crate::KernelService;
use epicradle_harness::workspace::FileBatch;
use epicradle_types::events::RepositoryIdentity;
use std::os::unix::fs::MetadataExt as _;

fn relative(path: &str) -> Result<&str, String> {
    if path.is_empty()
        || path.contains('\\')
        || path.chars().any(char::is_control)
        || path.split('/').any(|part| {
            part.is_empty()
                || matches!(part, "." | "..")
                || part.eq_ignore_ascii_case(".git")
                || part.eq_ignore_ascii_case(".epicradle")
        })
        || epicradle_policy::is_sensitive_path(path)
    {
        return Err(
            "Use a clean repository-relative path outside sensitive and control directories."
                .into(),
        );
    }
    Ok(path)
}

fn root_arg(call: &ToolCall) -> Result<&Path, String> {
    let raw = call.arguments["repository"]
        .as_str()
        .ok_or("repository must be an absolute sibling checkout path")?;
    let root = Path::new(raw);
    if !root.is_absolute()
        || raw.contains('\\')
        || raw.chars().any(char::is_control)
        || raw.split('/').skip(1).any(|p| matches!(p, "" | "." | ".."))
    {
        return Err("repository must be an absolute sibling checkout path".into());
    }
    Ok(root)
}

/// Use both address forms for Cedar, so rules protecting a relative path still
/// apply. Display the absolute paths first, including both sides of any rename.
pub(super) fn targets(call: &ToolCall) -> Result<Vec<String>, String> {
    let root = root_arg(call)?;
    let paths = match call.name.as_str() {
        "write_file" | "edit_file" => vec![
            call.arguments["path"]
                .as_str()
                .ok_or("missing path")?
                .to_owned(),
        ],
        "apply_patch" => crate::tools::extract_patch_targets(
            call.arguments["patch"].as_str().ok_or("missing patch")?,
        )?,
        "code_graph" | "git_inspect" => match call.arguments.get("path") {
            Some(path) => vec![path.as_str().ok_or("invalid path")?.to_owned()],
            None => return Ok(vec![root.display().to_string()]),
        },
        _ => return Err("This tool does not support a repository selector.".into()),
    };
    if paths.is_empty() {
        return Err("No repository targets.".into());
    }
    let mut all = Vec::new();
    for path in &paths {
        all.push(root.join(relative(path)?).display().to_string());
    }
    all.extend(paths);
    Ok(all)
}

impl LocalKernel {
    fn sibling_identity(
        &self,
        session: SessionId,
        turn: TurnId,
        root: &Path,
        write: bool,
    ) -> Result<RepositoryIdentity, String> {
        if self.read_limited(session) || self.config.workspace != self.trust_scope {
            return Err("Restricted sessions cannot select sibling repositories.".into());
        }
        if write && self.approval_mode() == ApprovalMode::ReadOnlyPlan {
            return Err("Plan mode cannot change another repository.".into());
        }
        let primary = self
            .config
            .workspace
            .canonicalize()
            .map_err(|e| e.to_string())?;
        if root.parent() != primary.parent() || root == primary || root.file_name().is_none() {
            return Err(
                "Select a direct sibling of the primary workspace by its absolute path.".into(),
            );
        }
        let tainted = self.taint_for(session).is_tainted();
        let scopes = self.approval_scopes(session);
        let explicit = lock(&self.folder_grants).effective(&scopes, turn, tainted);
        if !explicit
            .iter()
            .any(|g| g.path == root && (!write || g.write))
            || epicradle_sandbox::folder_grant_problem(root, write).is_some()
        {
            return Err(format!(
                "Use request_folder_access for this exact sibling root with write: {write} before selecting it. Shell-only settings are not a repository grant."
            ));
        }
        let trusted = self.is_repo_trusted();
        for mode in std::iter::once(false).chain(write.then_some(true)) {
            let audit = crate::sandbox_access::SandboxPolicy {
                engine: &lock(&self.policy),
                trusted,
                tainted,
                plan_mode: self.approval_mode() == ApprovalMode::ReadOnlyPlan,
            }
            .grant(root, mode);
            if audit.effect != PolicyEffect::Allow {
                return Err(audit.reason);
            }
        }
        if root
            .canonicalize()
            .map(PathBuf::into_os_string)
            .as_deref()
            .ok()
            != Some(root.as_os_str())
            || !root
                .join(".git")
                .symlink_metadata()
                .is_ok_and(|m| m.is_dir())
        {
            return Err(
                "Expected a physical sibling Git checkout, not a link or linked worktree.".into(),
            );
        }
        // Never ignore a second project's local policy or load its hooks into
        // the primary kernel. Such projects need their own kernel for now.
        let policy =
            epicradle_harness::workspace::confined(root, Path::new(".epicradle/policy.cedar"))
                .map_err(|e| e.to_string())?;
        if policy.try_exists().map_err(|e| e.to_string())? {
            return Err("Open this repository separately to apply its own Cedar policy.".into());
        }
        let meta = root.symlink_metadata().map_err(|e| e.to_string())?;
        if !meta.is_dir() {
            return Err("Repository is not a directory.".into());
        }
        Ok(RepositoryIdentity {
            root: root.to_owned(),
            device: meta.dev(),
            inode: meta.ino(),
        })
    }

    pub(super) fn sibling_for(
        &self,
        session: SessionId,
        turn: TurnId,
        call: &ToolCall,
    ) -> Result<RepositoryIdentity, String> {
        let paths = targets(call)?;
        let root = root_arg(call)?;
        let write = matches!(
            call.name.as_str(),
            "edit_file" | "write_file" | "apply_patch"
        );
        let binding = self.sibling_identity(session, turn, root, write)?;
        if call.name == "git_inspect" && !lock(&self.trust).store.status(root).is_trusted() {
            return Err("Trust the sibling checkout separately before invoking Git there.".into());
        }
        for path in paths.iter().filter(|p| !Path::new(p).is_absolute()) {
            check_entry(root, path)?;
        }
        Ok(binding)
    }

    /// The primary project's trust is not transferable. Check current policy
    /// again after hooks and operator interaction, not just the folder grant.
    pub(super) fn sibling_still_allowed(
        &self,
        session: SessionId,
        turn: TurnId,
        call: &ToolCall,
        binding: &RepositoryIdentity,
    ) -> bool {
        if self.sibling_for(session, turn, call).as_ref().ok() != Some(binding) {
            return false;
        }
        let read_only = matches!(call.name.as_str(), "git_inspect" | "code_graph");
        let tracker = self.taint_for(session);
        let trusted = self.is_repo_trusted() && lock(&self.trust).store.is_trusted(&binding.root);
        let Ok(paths) = targets(call) else {
            return false;
        };
        paths.into_iter().all(|target| {
            let verdict = lock(&self.policy).evaluate(&PolicyInput {
                principal: "interactive".into(),
                tool_name: call.name.clone(),
                target,
                read_only,
                repo_trusted: trusted,
                tainted: tracker.is_tainted(),
                confidential_data: tracker.has_confidential_data(),
                plan_mode: self.approval_mode() == ApprovalMode::ReadOnlyPlan,
                ..PolicyInput::default()
            });
            verdict.effect == PolicyEffect::Allow
                || (!read_only && verdict.effect == PolicyEffect::RequireApproval)
        })
    }

    pub(super) fn undo_batch(
        &self,
        session: SessionId,
        events: &[EventEnvelope],
        seq: u64,
        path: &str,
    ) -> Result<(FileBatch, String), RuntimeError> {
        let Some(EventKind::FileSnapshot {
            repository: Some(saved),
            ..
        }) = events.iter().find(|e| e.seq == seq).map(|e| &e.kind)
        else {
            if Path::new(path).is_absolute() {
                return Err(RuntimeError::PathEscape(path.into()));
            }
            return Ok((FileBatch::new(&self.config.workspace)?, path.to_owned()));
        };
        // Restore persisted provenance before considering a standing grant in a
        // resumed session. A turn-only grant cannot authorize a later undo.
        self.is_session_tainted(session)?;
        let invalid = RuntimeError::InvalidInput;
        let current = self
            .sibling_identity(session, TurnId::new(), &saved.root, true)
            .map_err(invalid)?;
        if current != *saved {
            return Err(invalid(
                "Sibling checkout changed since this snapshot.".into(),
            ));
        }
        let rel = Path::new(path)
            .strip_prefix(&saved.root)
            .ok()
            .and_then(Path::to_str)
            .ok_or_else(|| RuntimeError::PathEscape(path.into()))?;
        check_entry(&saved.root, relative(rel).map_err(invalid)?).map_err(invalid)?;
        let tracker = self.taint_for(session);
        let repo_trusted =
            self.is_repo_trusted() && lock(&self.trust).store.is_trusted(&saved.root);
        for target in [path, rel] {
            let audit = lock(&self.policy).evaluate(&PolicyInput {
                principal: "interactive".into(),
                tool_name: "write_file".into(),
                target: target.into(),
                repo_trusted,
                tainted: tracker.is_tainted(),
                confidential_data: tracker.has_confidential_data(),
                read_only: false,
                ..PolicyInput::default()
            });
            if audit.effect == PolicyEffect::Deny {
                return Err(invalid(audit.reason));
            }
        }
        Ok((FileBatch::for_repository(&current)?, rel.to_owned()))
    }
}

fn check_entry(root: &Path, path: &str) -> Result<(), String> {
    let entry =
        epicradle_harness::workspace::confined(root, Path::new(path)).map_err(|e| e.to_string())?;
    // A nested checkout or submodule owns a different transaction journal.
    for dir in entry.ancestors().skip(1).take_while(|dir| *dir != root) {
        match dir.join(".git").symlink_metadata() {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err("A sibling operation cannot cross into a nested checkout.".into()),
        }
    }
    if entry
        .symlink_metadata()
        .is_ok_and(|m| !m.is_file() && !m.is_dir())
    {
        return Err("Special filesystem entries are not supported in a sibling checkout.".into());
    }
    let (_, resolved) =
        crate::tools::resolve_workspace_path(root, path, false).map_err(|e| e.to_string())?;
    if resolved != path {
        return Err("Use the exact repository-relative name.".into());
    }
    Ok(())
}

/// A workspace checkpoint cannot account for another checkout. Do not silently
/// claim to restore all code or partially roll back a cross-repository turn.
pub(super) fn check_checkpoint_scope(
    events: &[EventEnvelope],
    at: u64,
) -> Result<(), RuntimeError> {
    if !events.iter().any(|e| matches!(&e.kind, EventKind::FileSnapshot {path,..} if e.seq >= at && Path::new(path).is_absolute())) {
        return Ok(());
    }
    if let Some((_, path, ..)) = super::pending_snapshots(events)
        .into_iter()
        .find(|(seq, path, ..)| *seq >= at && Path::new(path).is_absolute())
    {
        return Err(RuntimeError::InvalidInput(format!(
            "This range contains a sibling edit: {path}. Rewind that file first or fork the conversation without restoring code."
        )));
    }
    Ok(())
}
