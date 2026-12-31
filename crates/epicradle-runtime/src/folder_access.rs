//! Folders outside the workspace that the user allowed, and how a tool call finds the one that
//! covers it.
//!
//! A grant names an absolute folder and says whether it is for writing as well as reading. It
//! lasts for one turn, for one chat, or for every chat on the workspace ("always", kept in
//! `<data_dir>/folder_grants.json`). Ordinary path-based access is read-only; shell commands
//! can use write grants. A sibling checkout also requires a separate explicit repository
//! selector and one-shot approval for every native edit. Sensitive paths stay blocked.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use epicradle_types::{SessionId, ToolCall, TurnId};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// File in the data directory that keeps the "always" grants.
pub const GRANTS_FILE: &str = "folder_grants.json";

/// What a grants file looked like when it was last read: when it changed and how long it was.
/// A different stamp means another process (`epicradle grants`, a second window) edited it.
pub(crate) type FileStamp = Option<(SystemTime, u64)>;

/// The stamp of `file`, or `None` when it does not exist.
pub(crate) fn file_stamp(file: &Path) -> FileStamp {
    let meta = fs::metadata(file).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// One folder the user allowed.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FolderGrant {
    /// Canonical absolute path of the folder.
    pub path: PathBuf,
    /// Enables shell writes and separately approved native sibling edits, as well as reads.
    #[serde(default)]
    pub write: bool,
}

impl FolderGrant {
    /// True when this grant lets a call reach `path` (canonical) for reading, or for writing
    /// when `write` is set.
    #[must_use]
    pub fn covers(&self, path: &Path, write: bool) -> bool {
        path.starts_with(&self.path) && (self.write || !write)
    }
}

/// How long a grant lasts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantScope {
    /// The turn that asked.
    Turn,
    /// Every turn of this chat.
    Chat,
    /// Every chat on this workspace, kept across restarts.
    Always,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct GrantsFile {
    #[serde(default)]
    workspaces: HashMap<PathBuf, Vec<FolderGrant>>,
}

/// The grants in force, shared by a kernel and the workers it starts.
#[derive(Debug, Default)]
pub struct FolderGrants {
    turn: HashMap<SessionId, (TurnId, Vec<FolderGrant>)>,
    chat: HashMap<SessionId, Vec<FolderGrant>>,
    always: Vec<FolderGrant>,
    /// Where the "always" grants of `workspace` are kept, when they are kept at all.
    store: Option<(PathBuf, PathBuf)>,
    /// The file as this process last read or wrote it.
    stamp: FileStamp,
}

impl FolderGrants {
    /// Loads the "always" grants of `workspace` from `<data_dir>/folder_grants.json`. A missing
    /// or unreadable file means no grants.
    pub fn load(&mut self, data_dir: &Path, workspace: &Path) {
        let file = data_dir.join(GRANTS_FILE);
        let key = fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
        self.always = read_file(&file).workspaces.remove(&key).unwrap_or_default();
        self.always.sort();
        self.stamp = file_stamp(&file);
        self.store = Some((file, key));
    }

    /// Reads the "always" grants again when another process changed the file since this one
    /// last looked, so `epicradle grants add` takes effect in a running chat and a second window
    /// does not undo it. Grants held only in memory (turn and chat) are untouched.
    pub fn refresh(&mut self) {
        let Some((file, key)) = self.store.clone() else {
            return;
        };
        let stamp = file_stamp(&file);
        if stamp == self.stamp {
            return;
        }
        let mut list = read_file(&file).workspaces.remove(&key).unwrap_or_default();
        list.sort();
        self.always = list;
        self.stamp = stamp;
    }

    /// Records `grant` for `scope`. An "always" grant is written to disk.
    ///
    /// # Errors
    /// Returns the I/O error when an "always" grant could not be saved. The grant still holds
    /// until the process ends.
    pub fn add(
        &mut self,
        scope: GrantScope,
        session: SessionId,
        turn: TurnId,
        grant: FolderGrant,
    ) -> io::Result<()> {
        match scope {
            GrantScope::Turn => {
                let entry = self
                    .turn
                    .entry(session)
                    .or_insert_with(|| (turn, Vec::new()));
                if entry.0 != turn {
                    *entry = (turn, Vec::new());
                }
                merge(&mut entry.1, grant);
                Ok(())
            }
            GrantScope::Chat => {
                merge(self.chat.entry(session).or_default(), grant);
                Ok(())
            }
            GrantScope::Always => {
                // Build on what is on disk, so another process's grant is kept.
                self.refresh();
                merge(&mut self.always, grant);
                self.save()
            }
        }
    }

    /// Removes a grant of the chat or an "always" grant. Returns whether one was removed.
    pub fn remove(
        &mut self,
        session: SessionId,
        path: &Path,
        write: bool,
        always: bool,
    ) -> io::Result<bool> {
        if always {
            self.refresh();
        }
        let list = if always {
            &mut self.always
        } else if let Some(list) = self.chat.get_mut(&session) {
            list
        } else {
            return Ok(false);
        };
        let before = list.len();
        list.retain(|g| !(g.path == path && g.write == write));
        let removed = list.len() != before;
        if removed && always {
            self.save()?;
        }
        Ok(removed)
    }

    /// Every grant that applies to a call of `turn` made by any of `sessions` (a worker also
    /// holds what its parent chat was granted).
    ///
    /// A session that has read untrusted outside content (`tainted`) keeps only the grants of
    /// this turn: what was allowed for a chat or for good is asked again, as standing tool
    /// approvals are.
    #[must_use]
    pub fn effective(
        &mut self,
        sessions: &[SessionId],
        turn: TurnId,
        tainted: bool,
    ) -> Vec<FolderGrant> {
        self.refresh();
        let mut out = if tainted {
            Vec::new()
        } else {
            self.always.clone()
        };
        for session in sessions {
            if !tainted && let Some(list) = self.chat.get(session) {
                out.extend(list.iter().cloned());
            }
            if let Some((held, list)) = self.turn.get(session)
                && *held == turn
            {
                out.extend(list.iter().cloned());
            }
        }
        out
    }

    /// The grants of one chat that outlast a turn, and the "always" ones, for listing.
    #[must_use]
    pub fn standing(&mut self, session: SessionId) -> Vec<(FolderGrant, GrantScope)> {
        self.refresh();
        let mut out: Vec<(FolderGrant, GrantScope)> = self
            .chat
            .get(&session)
            .into_iter()
            .flatten()
            .map(|g| (g.clone(), GrantScope::Chat))
            .collect();
        out.extend(self.always.iter().map(|g| (g.clone(), GrantScope::Always)));
        out.sort();
        out
    }

    /// Forgets what a chat was granted.
    pub fn forget_chat(&mut self, session: SessionId) {
        self.chat.remove(&session);
        self.turn.remove(&session);
    }

    fn save(&mut self) -> io::Result<()> {
        let Some((file, key)) = self.store.clone() else {
            return Ok(());
        };
        // Start from what is on disk now, so a change another process made to a different
        // workspace's list (or to this one, since the last refresh) is not lost for the others.
        let mut doc = read_file(&file);
        if self.always.is_empty() {
            doc.workspaces.remove(&key);
        } else {
            doc.workspaces.insert(key, self.always.clone());
        }
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(&doc).map_err(io::Error::other)?;
        let tmp = file.with_extension("json.tmp");
        fs::write(&tmp, json)?;
        fs::rename(&tmp, &file)?;
        self.stamp = file_stamp(&file);
        Ok(())
    }
}

/// Adds `grant`, letting a write grant replace a read grant of the same folder.
fn merge(list: &mut Vec<FolderGrant>, grant: FolderGrant) {
    if list
        .iter()
        .any(|g| g.path == grant.path && g.write >= grant.write)
    {
        return;
    }
    list.retain(|g| g.path != grant.path);
    list.push(grant);
    list.sort();
}

fn read_file(file: &Path) -> GrantsFile {
    fs::read_to_string(file)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

/// The paths a file tool call reads, or `None` for a tool this does not apply to. Only the
/// tools that read are included: the grants never let a file tool write outside the workspace.
#[must_use]
pub fn read_tool_paths(call: &ToolCall) -> Option<Vec<String>> {
    let text = |key: &str| {
        call.arguments
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
    };
    match call.name.as_str() {
        "read_file" | "list_dir" | "glob_files" | "grep_search" | "symbol_outline" => {
            text("path").map(|p| vec![p])
        }
        "file_info" => {
            let (paths, _) = crate::tools::file_info_paths(&call.arguments);
            (!paths.is_empty()).then(|| paths.into_iter().map(str::to_owned).collect())
        }
        _ => None,
    }
}

/// Only `file_info` addresses a final symlink itself. Reading the contents with
/// any other tool still requires access to the resolved destination.
pub(crate) fn outside_read_path(workspace: &Path, tool: &str, raw: &str) -> Option<PathBuf> {
    if tool == "file_info"
        && let Some(entry) = crate::tools::link_entry(&workspace.join(expand_home(raw)))
    {
        return (!entry.starts_with(workspace.canonicalize().ok()?)).then_some(entry);
    }
    outside_path(workspace, raw)
}

/// The canonical path `raw` names when it lies outside `workspace` and exists, or `None` when
/// it is inside the workspace or does not exist. A relative path is taken from the workspace.
#[must_use]
pub fn outside_path(workspace: &Path, raw: &str) -> Option<PathBuf> {
    let root = fs::canonicalize(workspace).ok()?;
    let candidate = expand_home(raw);
    let joined = if candidate.is_absolute() {
        candidate
    } else {
        root.join(candidate)
    };
    let canonical = fs::canonicalize(&joined)
        .ok()
        .or_else(|| fs::canonicalize(crate::tools::match_unicode_spaces(&joined)?).ok())?;
    (!canonical.starts_with(&root)).then_some(canonical)
}

/// The folder a grant for `path` would name: the path itself for a folder, else its parent.
#[must_use]
pub fn folder_for(path: &Path) -> PathBuf {
    if fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir()) {
        path.to_path_buf()
    } else {
        path.parent()
            .map_or_else(|| path.to_path_buf(), Path::to_path_buf)
    }
}

/// Expands a leading `~` to the user's home folder. Anything else is returned as typed.
fn expand_home(raw: &str) -> PathBuf {
    let home = || {
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
    };
    match raw {
        "~" => home().unwrap_or_else(|| PathBuf::from(raw)),
        _ => raw
            .strip_prefix("~/")
            .and_then(|rest| home().map(|h| h.join(rest)))
            .unwrap_or_else(|| PathBuf::from(raw)),
    }
}

/// The folder a person's explicit grant (`/allow`, `epicradle grants add folder`) names: `raw`
/// as typed (`~` and relative paths work; a relative path is taken from the workspace),
/// canonical, existing, outside the workspace, a folder, and one that may be granted at all.
///
/// # Errors
/// Returns a sentence saying why `raw` cannot be granted.
pub fn resolve_grant_folder(workspace: &Path, raw: &str, write: bool) -> Result<PathBuf, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("Name the folder to allow.".into());
    }
    let root = fs::canonicalize(workspace)
        .map_err(|err| format!("The workspace cannot be read: {err}"))?;
    let typed = expand_home(raw);
    let joined = if typed.is_absolute() {
        typed
    } else {
        root.join(typed)
    };
    let canonical = fs::canonicalize(&joined)
        .ok()
        .or_else(|| fs::canonicalize(crate::tools::match_unicode_spaces(&joined)?).ok())
        .ok_or_else(|| format!("`{raw}` does not exist."))?;
    if canonical.starts_with(&root) {
        return Err(format!(
            "`{raw}` is inside the workspace, which epiCradle can already use."
        ));
    }
    if !canonical.is_dir() {
        return Err(format!(
            "`{raw}` is a file. Name its folder: a grant covers a whole folder."
        ));
    }
    match epicradle_sandbox::folder_grant_problem(&canonical, write) {
        Some(problem) => Err(problem),
        None => Ok(canonical),
    }
}

/// The folder `raw` names, for taking a grant away. Unlike [`resolve_grant_folder`] it also
/// works when the folder has been deleted since: it is then `raw` made absolute as typed.
#[must_use]
pub fn grant_path_to_remove(workspace: &Path, raw: &str) -> PathBuf {
    let typed = expand_home(raw.trim());
    let root = fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let joined = if typed.is_absolute() {
        typed
    } else {
        root.join(typed)
    };
    fs::canonicalize(&joined).unwrap_or(joined)
}

/// `path` relative to `root` for passing to a tool whose workspace is `root`. The root itself
/// is ".".
#[must_use]
pub fn relative_to(root: &Path, path: &Path) -> String {
    let rel: PathBuf = path.strip_prefix(root).map_or_default(|p| {
        p.components()
            .filter(|c| matches!(c, Component::Normal(_)))
            .collect()
    });
    if rel.as_os_str().is_empty() {
        ".".to_owned()
    } else {
        rel.to_string_lossy().replace('\\', "/")
    }
}

/// A copy of `args` with each path that lies under `root` replaced by its path relative to
/// `root`. `paths` are the canonical paths, in the order the tool reads them.
#[must_use]
pub fn reroot_arguments(args: &Value, root: &Path, canonical: &[PathBuf]) -> Value {
    let mut out = args.clone();
    let Some(map) = out.as_object_mut() else {
        return out;
    };
    let mut next = canonical.iter();
    if map
        .get("path")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
        && let Some(path) = next.next()
    {
        map.insert("path".into(), Value::String(relative_to(root, path)));
    }
    if let Some(list) = map.get_mut("paths").and_then(Value::as_array_mut) {
        for item in list.iter_mut() {
            if item.as_str().is_some_and(|s| !s.trim().is_empty())
                && let Some(path) = next.next()
            {
                *item = Value::String(relative_to(root, path));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(path: &str, write: bool) -> FolderGrant {
        FolderGrant {
            path: PathBuf::from(path),
            write,
        }
    }

    #[test]
    fn a_write_grant_covers_reads_but_a_read_grant_does_not_cover_writes() {
        let read = grant("/data/docs", false);
        let write = grant("/data/docs", true);
        assert!(read.covers(Path::new("/data/docs/a/b.md"), false));
        assert!(!read.covers(Path::new("/data/docs/a/b.md"), true));
        assert!(write.covers(Path::new("/data/docs"), true));
        assert!(write.covers(Path::new("/data/docs/a"), false));
        assert!(
            !write.covers(Path::new("/data/docs-old/a"), false),
            "a sibling that shares a name prefix is not inside the folder"
        );
    }

    #[test]
    fn grants_last_as_long_as_their_scope() {
        let (chat, other) = (SessionId::new(), SessionId::new());
        let (turn_a, turn_b) = (TurnId::new(), TurnId::new());
        let mut grants = FolderGrants::default();
        grants
            .add(GrantScope::Turn, chat, turn_a, grant("/a", false))
            .unwrap();
        grants
            .add(GrantScope::Chat, chat, turn_a, grant("/b", false))
            .unwrap();
        grants
            .add(GrantScope::Always, chat, turn_a, grant("/c", true))
            .unwrap();
        let paths = |list: Vec<FolderGrant>| -> Vec<String> {
            let mut p: Vec<String> = list
                .iter()
                .map(|g| g.path.to_string_lossy().into_owned())
                .collect();
            p.sort();
            p
        };
        assert_eq!(
            paths(grants.effective(&[chat], turn_a, false)),
            ["/a", "/b", "/c"]
        );
        assert_eq!(
            paths(grants.effective(&[chat], turn_b, false)),
            ["/b", "/c"],
            "a one-turn grant ends with its turn"
        );
        assert_eq!(
            paths(grants.effective(&[other], turn_a, false)),
            ["/c"],
            "another chat only has the always grants"
        );
        assert_eq!(
            paths(grants.effective(&[chat], turn_a, true)),
            ["/a"],
            "a tainted session keeps only what this turn was granted"
        );
    }

    #[test]
    fn always_grants_are_kept_per_workspace_and_reloaded() {
        let data = tempfile::tempdir().unwrap();
        let ws_a = tempfile::tempdir().unwrap();
        let ws_b = tempfile::tempdir().unwrap();
        let (session, turn) = (SessionId::new(), TurnId::new());

        let mut first = FolderGrants::default();
        first.load(data.path(), ws_a.path());
        first
            .add(GrantScope::Always, session, turn, grant("/shots", false))
            .unwrap();
        // A second workspace writing its own list must not erase the first's.
        let mut other = FolderGrants::default();
        other.load(data.path(), ws_b.path());
        other
            .add(GrantScope::Always, session, turn, grant("/notes", true))
            .unwrap();

        let mut again = FolderGrants::default();
        again.load(data.path(), ws_a.path());
        assert_eq!(
            again.standing(session),
            vec![(grant("/shots", false), GrantScope::Always)]
        );
        assert!(
            again
                .remove(session, Path::new("/shots"), false, true)
                .unwrap()
        );
        let mut gone = FolderGrants::default();
        gone.load(data.path(), ws_a.path());
        assert_eq!(
            gone.standing(session),
            Vec::new(),
            "the removed grant is gone"
        );
        let mut still = FolderGrants::default();
        still.load(data.path(), ws_b.path());
        assert_eq!(still.standing(session).len(), 1);
    }

    #[test]
    fn a_write_grant_replaces_a_read_grant_of_the_same_folder() {
        let (session, turn) = (SessionId::new(), TurnId::new());
        let mut grants = FolderGrants::default();
        grants
            .add(GrantScope::Chat, session, turn, grant("/x", false))
            .unwrap();
        grants
            .add(GrantScope::Chat, session, turn, grant("/x", true))
            .unwrap();
        grants
            .add(GrantScope::Chat, session, turn, grant("/x", false))
            .unwrap();
        assert_eq!(
            grants.standing(session),
            vec![(grant("/x", true), GrantScope::Chat)]
        );
    }

    #[test]
    fn paths_are_rewritten_relative_to_the_granted_folder() {
        let args = serde_json::json!({"path": "/data/docs/a.md", "paths": ["/data/docs/b/c.md", "/data/docs"]});
        let canonical = [
            PathBuf::from("/data/docs/a.md"),
            PathBuf::from("/data/docs/b/c.md"),
            PathBuf::from("/data/docs"),
        ];
        let out = reroot_arguments(&args, Path::new("/data/docs"), &canonical);
        assert_eq!(out["path"], "a.md");
        assert_eq!(out["paths"], serde_json::json!(["b/c.md", "."]));
    }

    #[test]
    fn only_read_tools_are_covered() {
        let call =
            |name: &str, args: Value| ToolCall::new(epicradle_types::ToolCallId::new(), name, args);
        assert!(read_tool_paths(&call("read_file", serde_json::json!({"path": "/x/y"}))).is_some());
        assert!(
            read_tool_paths(&call("write_file", serde_json::json!({"path": "/x/y"}))).is_none()
        );
        assert!(read_tool_paths(&call("edit_file", serde_json::json!({"path": "/x/y"}))).is_none());
        assert!(read_tool_paths(&call("read_file", serde_json::json!({}))).is_none());
    }

    #[test]
    fn outside_path_ignores_the_workspace_and_missing_files() {
        let ws = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        fs::write(ws.path().join("in.txt"), "x").unwrap();
        fs::write(elsewhere.path().join("out.txt"), "x").unwrap();
        assert!(outside_path(ws.path(), "in.txt").is_none());
        assert!(outside_path(ws.path(), "missing.txt").is_none());
        let abs = elsewhere.path().join("out.txt");
        let found = outside_path(ws.path(), abs.to_str().unwrap()).unwrap();
        assert_eq!(found, fs::canonicalize(&abs).unwrap());
        assert_eq!(
            folder_for(&found),
            fs::canonicalize(elsewhere.path()).unwrap()
        );
    }
}

#[cfg(test)]
mod grant_tests {
    use super::*;

    #[test]
    fn a_change_made_by_another_process_is_picked_up_and_not_overwritten() {
        let data = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        let (session, turn) = (SessionId::new(), TurnId::new());
        let grant = |path: &str| FolderGrant {
            path: PathBuf::from(path),
            write: false,
        };
        let mut running = FolderGrants::default();
        running.load(data.path(), ws.path());
        running
            .add(GrantScope::Always, session, turn, grant("/one"))
            .unwrap();

        let mut cli = FolderGrants::default();
        cli.load(data.path(), ws.path());
        cli.add(GrantScope::Always, session, turn, grant("/two"))
            .unwrap();

        let seen: Vec<_> = running
            .effective(&[session], turn, false)
            .into_iter()
            .map(|g| g.path)
            .collect();
        assert_eq!(seen, [PathBuf::from("/one"), PathBuf::from("/two")]);
        running
            .add(GrantScope::Always, session, turn, grant("/three"))
            .unwrap();
        let mut check = FolderGrants::default();
        check.load(data.path(), ws.path());
        assert_eq!(check.standing(session).len(), 3, "nothing was overwritten");
        // Revoking from the other side takes effect in the running chat too.
        assert!(cli.remove(session, Path::new("/one"), false, true).unwrap());
        assert_eq!(running.standing(session).len(), 2);
    }

    #[test]
    fn explicit_grants_are_checked_before_they_are_made() {
        let ws = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let file = outside.path().join("notes.txt");
        fs::write(&file, "x").unwrap();
        let sub = ws.path().join("src");
        fs::create_dir(&sub).unwrap();

        let ok = resolve_grant_folder(ws.path(), outside.path().to_str().unwrap(), true).unwrap();
        assert_eq!(ok, fs::canonicalize(outside.path()).unwrap());
        // A relative path is taken from the workspace.
        let rel = pathdiff_to(ws.path(), outside.path());
        assert_eq!(resolve_grant_folder(ws.path(), &rel, false).unwrap(), ok);
        for (raw, why) in [
            ("", "empty"),
            ("   ", "blank"),
            ("/definitely/not/here", "does not exist"),
            ("src", "inside the workspace"),
            ("/", "the disk root"),
        ] {
            assert!(
                resolve_grant_folder(ws.path(), raw, false).is_err(),
                "{why}: `{raw}`"
            );
        }
        let err = resolve_grant_folder(ws.path(), file.to_str().unwrap(), false).unwrap_err();
        assert!(err.contains("is a file"), "{err}");
    }

    /// `to` as a path relative to `from`, built from `..` components.
    fn pathdiff_to(from: &Path, to: &Path) -> String {
        let from = fs::canonicalize(from).unwrap();
        let to = fs::canonicalize(to).unwrap();
        let common = from
            .components()
            .zip(to.components())
            .take_while(|(a, b)| a == b)
            .count();
        let mut parts: Vec<String> = from
            .components()
            .skip(common)
            .map(|_| "..".to_owned())
            .collect();
        parts.extend(
            to.components()
                .skip(common)
                .map(|c| c.as_os_str().to_string_lossy().into_owned()),
        );
        parts.join("/")
    }
}
