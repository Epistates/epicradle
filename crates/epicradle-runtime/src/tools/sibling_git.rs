//! A sibling must be a standalone, separately trusted checkout. Git must not
//! discover an ancestor repository, lazy-fetch objects or use ambient config.
use super::{
    GitInspectTool, Path, RuntimeError, ToolFuture, Value, child_env, confined, run_git_bounded,
};
use std::time::Duration;

pub(crate) fn configure(cmd: &mut tokio::process::Command, root: &Path) {
    cmd.env("GIT_DIR", root.join(".git"))
        .env("GIT_WORK_TREE", root)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_NO_LAZY_FETCH", "1")
        .args([
            "-c",
            "submodule.recurse=false",
            "-c",
            "diff.ignoreSubmodules=all",
        ]);
}

fn unsupported() -> RuntimeError {
    RuntimeError::Tool("Open this checkout separately: Git metadata or helpers require access beyond sibling inspection.".into())
}

pub(crate) fn run(root: &Path, args: Value) -> ToolFuture<'_> {
    Box::pin(async move {
        let dir = root.join(".git");
        for name in [
            ".git",
            ".git/config",
            ".git/HEAD",
            ".git/index",
            ".git/objects",
            ".git/refs",
            ".git/objects/info",
        ] {
            confined(root, Path::new(name)).map_err(|_| unsupported())?;
        }
        for name in [
            "commondir",
            "objects/info/alternates",
            "objects/info/http-alternates",
            "config.worktree",
        ] {
            if !matches!(dir.join(name).symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
            {
                return Err(unsupported());
            }
        }
        // Read key names only; never emit configuration values or diagnostics.
        let mut check = epicradle_types::process::command("git");
        check
            .current_dir(root)
            .env_clear()
            .envs(child_env())
            .kill_on_drop(true);
        configure(&mut check, root);
        check
            .args(["config", "--file"])
            .arg(dir.join("config"))
            .args(["--no-includes", "--null", "--name-only", "--list"]);
        let (status, keys, _, clipped) =
            tokio::time::timeout(Duration::from_secs(5), run_git_bounded(check))
                .await
                .map_err(|_| unsupported())??;
        if !status.success()
            || clipped
            || keys.split(|b| *b == 0).any(|key| {
                let key = String::from_utf8_lossy(key).to_ascii_lowercase();
                [
                    "filter.",
                    "include.",
                    "includeif.",
                    "diff.",
                    "gpg.",
                    "submodule.",
                    "core.worktree",
                    "core.attributesfile",
                    "core.excludesfile",
                    "core.sshcommand",
                    "extensions.",
                ]
                .iter()
                .any(|prefix| key.starts_with(prefix))
            })
        {
            return Err(unsupported());
        }
        GitInspectTool::run(root, &args, true).await
    })
}
