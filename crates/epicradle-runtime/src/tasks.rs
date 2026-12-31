//! Project tasks as tools: `task_list` and `task_run`.
//!
//! A project names its build, test and release steps in a task file (a `Mustfile`, `justfile`,
//! `Taskfile.yml`, `Makefile`, the scripts of a `package.json`). [`epicradle_tasks`] reads those
//! files into one shape; this module decides how they run.
//!
//! - **Listing** runs the runner's own list command in the OS sandbox: read-only workspace, no
//!   network, no input. A runner that needs no command (`package.json`) is read directly.
//! - **A task its file declares `read_only`** runs in a read-only workspace with no network. The
//!   sandbox makes the claim true, so no one is asked.
//! - **Any other task** asks. The approval is bound to the task's definition digest: a chat or
//!   "always" approval covers that exact definition, and an edit to it asks again. A task its file
//!   marks `destructive`, and any run with network, asks every time and is never remembered.
//! - **A run** is a program and its arguments (never a shell string) started in the sandbox with
//!   input closed. Its output is kept whole in a log file; the model gets the status and the end.
//!
//! The kernel asks [`TaskService::classify`] before it decides about approval, records the answer
//! with [`TaskService::authorize`], and the tool checks at run time that what it is about to run
//! is what was approved.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use epicradle_policy::SecretRedactor;
use epicradle_sandbox::{
    ArgvRun, EgressPolicy, SandboxError, SandboxMode, SandboxedOutput, run_sandboxed_argv,
};
use epicradle_tasks::{
    Catalog, CatalogEntry, Invocation, RunReport, Runner, Safety, Source, TaskArgs, TaskError,
    TaskInfo, all_runners, binary_on_path, definition_digest, grant_key, render_detail,
    render_list, render_result, short_digest,
};
use epicradle_types::sync::lock;
use epicradle_types::{SessionId, ToolDefinition, ToolOutput, TrustLevel};
use serde_json::{Value, json};

use crate::tools::{Tool, ToolContext, ToolExecution, ToolFuture, resolve_workspace_path};

/// Longest a list or definition command may run.
const LIST_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a listing is trusted when the task file has not changed.
const CACHE_TTL: Duration = Duration::from_secs(60);
const DEFAULT_RUN_TIMEOUT_SECS: u64 = 600;
const MAX_RUN_TIMEOUT_SECS: u64 = 3_600;
/// Where the output of each run is kept, relative to the workspace.
const LOG_DIR: &str = ".epicradle/state/tasks";

/// What the kernel needs to know about a `task_run` call before it decides on approval.
#[derive(Debug, Clone)]
pub(crate) struct TaskClass {
    /// Runs in a read-only workspace without network: no approval needed.
    pub read_only: bool,
    /// The run asked for network.
    pub network: bool,
    /// What an approval of exactly this definition is remembered under. `None` when it must be
    /// asked every time.
    pub key: Option<String>,
    /// The policy target: runner, task and words.
    pub target: String,
    /// One line for the approval prompt's title.
    pub reason: String,
    /// What the run is for, when the model gave no intent.
    pub intent: String,
    /// The prompt's body.
    pub detail: String,
    /// Whether the prompt shows a high risk.
    pub high_risk: bool,
    /// The digest of the definition that was classified.
    pub digest: String,
}

#[derive(Clone)]
struct Authorized {
    digest: String,
    network: bool,
}

struct Cached {
    digest: String,
    at: Instant,
    listing: Vec<TaskInfo>,
}

/// A request, read from the tool's arguments.
struct Request {
    task: String,
    runner: Option<String>,
    dir: PathBuf,
    dir_rel: String,
    args: TaskArgs,
    network: bool,
    timeout: Duration,
    show_all: bool,
}

/// A request matched to a task, with everything a decision and a run need.
struct Resolved {
    request: Request,
    source: Source,
    task: TaskInfo,
    invocation: Invocation,
    definition: String,
    digest: String,
    read_only: bool,
    destructive: bool,
}

/// Finds, lists and runs the project's tasks. One per tool registry.
pub struct TaskService {
    runners: Vec<Box<dyn Runner>>,
    cache: Mutex<HashMap<(PathBuf, &'static str), Cached>>,
    authorized: Mutex<HashMap<(SessionId, String), Vec<Authorized>>>,
}

impl Default for TaskService {
    fn default() -> Self {
        Self::new()
    }
}

impl TaskService {
    /// A service with every runner [`epicradle_tasks`] knows, running in the OS sandbox.
    #[must_use]
    pub fn new() -> Self {
        Self::with_runners(all_runners()).expect("built-in task runner ids are unique")
    }

    pub(crate) fn with_runners(runners: Vec<Box<dyn Runner>>) -> Result<Self, TaskError> {
        if runners.is_empty() {
            return Err(TaskError::BadValue(
                "at least one task runner is required".into(),
            ));
        }
        let mut ids = std::collections::HashSet::new();
        for runner in &runners {
            let id = runner.id();
            if id.is_empty()
                || !id.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-')
                })
                || !ids.insert(id)
            {
                return Err(TaskError::BadValue(format!(
                    "invalid or duplicate task runner id `{id}`"
                )));
            }
        }
        Ok(Self {
            runners,
            cache: Mutex::new(HashMap::new()),
            authorized: Mutex::new(HashMap::new()),
        })
    }

    fn runner_ids(&self) -> Vec<&'static str> {
        self.runners.iter().map(|r| r.id()).collect()
    }

    fn runner(&self, id: &str) -> Option<&dyn Runner> {
        self.runners
            .iter()
            .find(|r| r.id() == id)
            .map(AsRef::as_ref)
    }

    // ---- reading the project -------------------------------------------------------------

    /// Only browsing may reuse external listings. Classification and execution
    /// both re-read imported recipes, which can change independently of the root.
    async fn catalog(
        &self,
        ws: &Path,
        dir: &Path,
        strict: bool,
        selected: Option<&str>,
        browse: bool,
    ) -> Catalog {
        let mut entries = Vec::new();
        for runner in &self.runners {
            if selected.is_some_and(|id| runner.id() != id) {
                continue;
            }
            let source = match runner.detect(dir) {
                Ok(Some(source)) if source.runner == runner.id() && source.dir == dir => source,
                Ok(Some(_)) => {
                    tracing::warn!("runner {} returned a mismatched source", runner.id());
                    continue;
                }
                Ok(None) => continue,
                Err(err) => {
                    entries.push(CatalogEntry {
                        source: Source {
                            runner: runner.id(),
                            dir: dir.to_owned(),
                            file: "discovery".into(),
                            text: String::new(),
                            detail: std::collections::BTreeMap::new(),
                        },
                        tasks: Vec::new(),
                        error: Some(err.to_string()),
                    });
                    continue;
                }
            };
            let listing = if browse {
                self.browse_tasks(ws, runner.as_ref(), &source, strict)
                    .await
            } else {
                self.list_tasks(ws, runner.as_ref(), &source, strict).await
            };
            entries.push(match listing {
                Ok(tasks) => CatalogEntry {
                    source,
                    tasks,
                    error: None,
                },
                Err(error) => CatalogEntry {
                    source,
                    tasks: Vec::new(),
                    error: Some(error),
                },
            });
        }
        Catalog { entries }
    }

    async fn browse_tasks(
        &self,
        ws: &Path,
        runner: &dyn Runner,
        source: &Source,
        strict: bool,
    ) -> Result<Vec<TaskInfo>, String> {
        const MAX_CACHED_LISTS: usize = 16;
        let digest = definition_digest(
            runner.id(),
            &source.file,
            &source.text,
            &serde_json::to_string(&source.detail).map_err(|e| e.to_string())?,
        );
        let key = (source.dir.clone(), runner.id());
        if let Some(hit) = lock(&self.cache)
            .get(&key)
            .filter(|c| c.digest == digest && c.at.elapsed() < CACHE_TTL)
        {
            return Ok(hit.listing.clone());
        }
        let listing = self.list_tasks(ws, runner, source, strict).await?;
        let mut cache = lock(&self.cache);
        if cache.len() >= MAX_CACHED_LISTS
            && let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, v)| v.at)
                .map(|(k, _)| k.clone())
        {
            cache.remove(&oldest);
        }
        cache.insert(
            key,
            Cached {
                digest,
                at: Instant::now(),
                listing: listing.clone(),
            },
        );
        Ok(listing)
    }

    async fn list_tasks(
        &self,
        ws: &Path,
        runner: &dyn Runner,
        source: &Source,
        strict: bool,
    ) -> Result<Vec<TaskInfo>, String> {
        let stdout = match runner.list_command(source) {
            None => String::new(),
            Some(command) => self
                .read_command(ws, source, &command, strict)
                .await
                .map_err(|error| runner.list_error(error))?,
        };
        runner
            .parse_list(source, &stdout)
            .map_err(|e| e.to_string())
    }

    /// The text a runner prints for `command`, run read-only and offline. Used to list tasks and
    /// to read one's definition.
    async fn read_command(
        &self,
        ws: &Path,
        source: &Source,
        command: &Invocation,
        strict: bool,
    ) -> Result<String, String> {
        if !binary_on_path(&command.program) {
            return Err(format!(
                "`{}` is not installed (not found on PATH), so its tasks cannot be listed or run",
                command.program
            ));
        }
        let roots = state_roots(&source.dir, &command.state_dirs, false);
        let out = self
            .exec(&ExecSpec {
                ws,
                cwd: &source.dir,
                command,
                read_only: true,
                network: false,
                timeout: LIST_TIMEOUT,
                strict,
                roots: &roots,
                merge: false,
            })
            .await
            .map_err(|e| e.to_string())?;
        if out.timed_out {
            return Err(format!(
                "`{}` took longer than {}s",
                command.display(),
                LIST_TIMEOUT.as_secs()
            ));
        }
        if out.exit_code != 0 {
            let said = if out.stderr.trim().is_empty() {
                &out.stdout
            } else {
                &out.stderr
            };
            return Err(format!(
                "`{}` exited {}: {}",
                command.display(),
                out.exit_code,
                first_lines(said, 6)
            ));
        }
        Ok(out.stdout)
    }

    /// Runs `spec` in the OS sandbox: a read-only workspace for a read-only run, otherwise
    /// writes inside the workspace; no network unless asked.
    async fn exec(&self, spec: &ExecSpec<'_>) -> Result<SandboxedOutput, SandboxError> {
        let egress = if spec.network {
            EgressPolicy {
                allow_network: true,
                allowed_domains: Vec::new(),
            }
        } else {
            EgressPolicy::deny_all()
        };
        run_sandboxed_argv(&ArgvRun {
            workspace: spec.ws,
            cwd: spec.cwd,
            program: &spec.command.program,
            args: &spec.command.args,
            env: &spec.command.env,
            mode: if spec.read_only {
                SandboxMode::ReadOnly
            } else {
                SandboxMode::WorkspaceWrite
            },
            egress: &egress,
            timeout: spec.timeout,
            strict: spec.strict,
            write_roots: spec.roots,
            merge_streams: spec.merge,
        })
        .await
    }

    /// The text of one task's definition: from the listing, or from the runner's own command.
    async fn definition_of(
        &self,
        ws: &Path,
        runner: &dyn Runner,
        source: &Source,
        task: &TaskInfo,
        strict: bool,
    ) -> Result<String, String> {
        if let Some(text) = &task.definition {
            return Ok(text.clone());
        }
        let Some(command) = runner.definition_command(source, task) else {
            return Ok(String::new());
        };
        self.read_command(ws, source, &command, strict)
            .await
            .map_err(|e| format!("cannot read the definition of `{}`: {e}", task.name))
    }

    // ---- requests ------------------------------------------------------------------------

    fn parse_request(ws: &Path, args: &Value) -> Result<Request, String> {
        let text = |key: &str| {
            args.get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        };
        let task = text("task")
            .ok_or("`task` is required: the name of a task from `task_list`")?
            .to_owned();
        let raw_dir = text("dir").unwrap_or(".");
        let (dir, dir_rel) =
            resolve_workspace_path(ws, raw_dir, true).map_err(|e| e.to_string())?;
        if !dir.is_dir() {
            return Err(format!("`{raw_dir}` is not a folder"));
        }
        let task_args =
            TaskArgs::from_json(args.get("args"), args.get("extra")).map_err(|e| e.to_string())?;
        let timeout_secs = args
            .get("timeout_secs")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_RUN_TIMEOUT_SECS)
            .clamp(1, MAX_RUN_TIMEOUT_SECS);
        Ok(Request {
            task,
            runner: text("runner").map(str::to_owned),
            dir,
            dir_rel,
            args: task_args,
            network: args
                .get("network")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            timeout: Duration::from_secs(timeout_secs),
            show_all: text("output") == Some("all"),
        })
    }

    async fn resolve(&self, ws: &Path, args: &Value, strict: bool) -> Result<Resolved, String> {
        let request = Self::parse_request(ws, args)?;
        let catalog = self
            .catalog(ws, &request.dir, strict, request.runner.as_deref(), false)
            .await;
        let (entry, task) = catalog
            .find(request.runner.as_deref(), &request.task)
            .map_err(|e| e.to_string())?;
        let (source, task) = (entry.source.clone(), task.clone());
        let runner = self
            .runner(source.runner)
            .ok_or_else(|| format!("no runner `{}`", source.runner))?;
        let definition = self
            .definition_of(ws, runner, &source, &task, strict)
            .await?;
        let destructive = task.safety == Safety::Destructive;
        let invocation = runner
            .run_command(&source, &task, &request.args, destructive)
            .map_err(|e| e.to_string())?;
        if !binary_on_path(&invocation.program) {
            return Err(format!(
                "`{}` is not installed (not found on PATH), so task `{}` cannot run",
                invocation.program, task.name
            ));
        }
        // Scope reusable grants to the directory and actual argv shown to the
        // operator, including the resolved package manager and runner settings.
        let scope = serde_json::to_string(&(
            &request.dir_rel,
            &source.file,
            &invocation.program,
            &invocation.args,
            &invocation.env,
            &invocation.state_dirs,
            task.safety,
        ))
        .map_err(|e| e.to_string())?;
        let recipe = definition_digest(source.runner, &task.name, &source.text, &definition);
        let digest = definition_digest(source.runner, &task.name, &recipe, &scope);
        let read_only = task.safety == Safety::ReadOnly && !request.network;
        Ok(Resolved {
            request,
            source,
            task,
            invocation,
            definition,
            digest,
            read_only,
            destructive,
        })
    }

    // ---- approval ------------------------------------------------------------------------

    /// What the kernel needs to decide about a `task_run` call.
    pub(crate) async fn classify(
        &self,
        ws: &Path,
        args: &Value,
        strict: bool,
        repo_trusted: bool,
    ) -> Result<TaskClass, String> {
        let r = self.resolve(ws, args, strict).await?;
        let runner = r.source.runner;
        let name = &r.task.name;
        let network = r.request.network;
        let words: Vec<String> = r
            .request
            .args
            .named
            .iter()
            .map(|(k, v)| format!("{k}={}", v.join(",")))
            .chain(r.request.args.extra.iter().cloned())
            .collect();
        let target = if words.is_empty() {
            format!("{runner}:{name}")
        } else {
            format!("{runner}:{name} {}", words.join(" "))
        };
        let key = (!r.destructive && !network).then(|| grant_key(runner, name, &r.digest, false));
        let mut detail = format!("Task: {} ({})\n", r.task.signature(), r.source.file);
        if !r.task.summary.is_empty() {
            let _ = writeln!(detail, "About: {}", r.task.summary);
        }
        let _ = writeln!(detail, "Runs: {}", r.invocation.display());
        let place = if r.request.dir_rel.is_empty() || r.request.dir_rel == "." {
            "the workspace root".to_owned()
        } else {
            r.request.dir_rel.clone()
        };
        let _ = writeln!(detail, "In: {place}");
        let declared = match r.task.safety {
            Safety::Unknown => "nothing declared",
            Safety::Destructive => "destructive, so it is asked about every time",
            Safety::ReadOnly => "read_only",
            Safety::Idempotent => "idempotent",
        };
        let _ = writeln!(detail, "The task file says: {declared}");
        detail.push_str(if network {
            "Sandbox: can write inside the workspace; NETWORK ALLOWED for this run.\n"
        } else if r.read_only {
            "Sandbox: read-only workspace, no network.\n"
        } else {
            "Sandbox: can write inside the workspace; no network.\n"
        });
        if !r.definition.trim().is_empty() {
            detail.push_str("Definition:\n");
            for line in r.definition.lines().take(25) {
                let _ = writeln!(detail, "  {line}");
            }
            if r.definition.lines().count() > 25 {
                detail.push_str("  …\n");
            }
        }
        if let Some(key) = &key {
            let _ = writeln!(
                detail,
                "\"This chat\" or \"always\" remembers `{key}`: this exact definition ({}), command and folder, offline. Editing the task asks again.",
                short_digest(&r.digest)
            );
        } else {
            detail.push_str("This is asked every time and never remembered.\n");
        }
        if !repo_trusted {
            detail.push_str(
                "This workspace is not trusted: the task file comes from the repository.\n",
            );
        }
        let intent = if r.task.summary.is_empty() {
            format!("Run the `{name}` task ({runner})")
        } else {
            format!("Run the `{name}` task ({runner}): {}", r.task.summary)
        };
        Ok(TaskClass {
            read_only: r.read_only,
            network,
            key,
            target,
            reason: format!("task_run {runner}:{name}"),
            intent,
            detail,
            high_risk: r.destructive || network,
            digest: r.digest,
        })
    }

    /// Records that the run described by `args` was allowed with this `class`, so the tool can
    /// check it is running what was decided on, even if the task file changed while a person
    /// was being asked. Called by the kernel once it has decided.
    pub(crate) fn authorize(&self, session: SessionId, args: &Value, class: &TaskClass) {
        lock(&self.authorized)
            .entry((session, args.to_string()))
            .or_default()
            .push(Authorized {
                digest: class.digest.clone(),
                network: class.network,
            });
    }

    /// Consume one decision before resolution, including on error or cancellation.
    fn take_authorization(&self, session: SessionId, args: &Value) -> Option<Authorized> {
        let mut map = lock(&self.authorized);
        let key = (session, args.to_string());
        let list = map.get_mut(&key)?;
        let decision = list.pop();
        if list.is_empty() {
            map.remove(&key);
        }
        decision
    }

    // ---- the tools -----------------------------------------------------------------------

    async fn list_output(&self, ctx: &ToolContext, args: &Value) -> ToolOutput {
        let dir_arg = args.get("dir").and_then(Value::as_str).unwrap_or(".");
        let dir = match resolve_workspace_path(&ctx.workspace_root, dir_arg, true) {
            Ok((dir, _)) if dir.is_dir() => dir,
            Ok(_) => return ToolOutput::err(format!("`{dir_arg}` is not a folder")),
            Err(err) => return ToolOutput::err(err.to_string()),
        };
        let wanted = args
            .get("task")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let runner = args.get("runner").and_then(Value::as_str);
        let catalog = self
            .catalog(
                &ctx.workspace_root,
                &dir,
                ctx.strict_sandbox,
                runner,
                wanted.is_none(),
            )
            .await;
        let Some(name) = wanted else {
            return ToolOutput::ok(render_list(&catalog));
        };
        let (entry, task) = match catalog.find(runner, name) {
            Ok(found) => found,
            Err(err) => return ToolOutput::err(err.to_string()),
        };
        let Some(runner) = self.runner(entry.source.runner) else {
            return ToolOutput::err("unknown runner");
        };
        let definition = self
            .definition_of(
                &ctx.workspace_root,
                runner,
                &entry.source,
                task,
                ctx.strict_sandbox,
            )
            .await
            .unwrap_or_else(|e| e);
        let command = match runner.run_command(&entry.source, task, &TaskArgs::default(), false) {
            Ok(inv) => inv.display(),
            Err(TaskError::MissingArg { arg, .. }) => format!("(needs `{arg}`)"),
            Err(err) => format!("({err})"),
        };
        ToolOutput::ok(render_detail(entry, task, &command, Some(&definition)))
    }

    async fn run_output(&self, ctx: &ToolContext, args: &Value) -> ToolOutput {
        let ws = &ctx.workspace_root;
        let authorization = ctx
            .session_id
            .and_then(|session| self.take_authorization(session, args));
        let r = match self.resolve(ws, args, ctx.strict_sandbox).await {
            Ok(r) => r,
            Err(message) => return ToolOutput::err(message),
        };
        if ctx.session_id.is_some() {
            // Driven by the kernel: what runs must be what was approved. Only a read-only run,
            // which the sandbox holds to its claim, needs no record.
            let approved = authorization
                .is_some_and(|a| a.digest == r.digest && a.network == r.request.network);
            if !approved && !r.read_only {
                return ToolOutput::err(
                    "this task was not approved as it now reads (its definition may have changed since you were asked). Run `task_run` again.",
                );
            }
        }
        let roots = if r.read_only {
            state_roots(&r.source.dir, &r.invocation.state_dirs, true)
        } else {
            ctx.extra_write_roots.clone()
        };
        let started = Instant::now();
        let outcome = self
            .exec(&ExecSpec {
                ws,
                cwd: &r.source.dir,
                command: &r.invocation,
                read_only: r.read_only,
                network: r.request.network,
                timeout: r.request.timeout,
                strict: ctx.strict_sandbox,
                roots: &roots,
                merge: true,
            })
            .await;
        let out = match outcome {
            Ok(out) => out,
            Err(SandboxError::EnforcementFailed(why)) => {
                return ToolOutput::err(format!(
                    "the OS sandbox could not start, so the task did not run: {why}"
                ));
            }
            Err(err) => return ToolOutput::err(format!("the task could not start: {err}")),
        };
        let text = SecretRedactor::redact(&out.stdout).text;
        let log = write_log(ws, r.source.runner, &r.task.name, &text);
        let hint = if out.exit_code == 0 || out.timed_out {
            None
        } else {
            epicradle_sandbox::access::denial_hint_for_user(&text, ws)
        };
        let (content, is_error) = render_result(&RunReport {
            runner: r.source.runner,
            task: &r.task.name,
            exit_code: (!out.timed_out && out.exit_code >= 0).then_some(out.exit_code),
            timed_out: out.timed_out,
            timeout: r.request.timeout,
            duration: started.elapsed(),
            output: &text,
            log_path: log.as_deref(),
            read_only_sandbox: r.read_only,
            show_all: r.request.show_all,
            note: hint.as_deref(),
        });
        let mut output = ToolOutput::ok(content);
        output.is_error = is_error;
        if r.request.network {
            output.trust = TrustLevel::UntrustedExternal;
        }
        output
    }
}

/// One program run, as [`TaskService::exec`] takes it.
struct ExecSpec<'a> {
    ws: &'a Path,
    cwd: &'a Path,
    command: &'a Invocation,
    read_only: bool,
    network: bool,
    timeout: Duration,
    strict: bool,
    roots: &'a [PathBuf],
    merge: bool,
}

/// The runner's own state folders under `dir`, as absolute paths. A name that is absolute or
/// climbs out is dropped. `create` makes the folder first: the sandbox leaves out one that is
/// missing.
fn state_roots(dir: &Path, names: &[String], create: bool) -> Vec<PathBuf> {
    names
        .iter()
        .filter_map(|name| child_directory(dir, Path::new(name), create))
        .collect()
}

fn child_directory(dir: &Path, name: &Path, create: bool) -> Option<PathBuf> {
    if name
        .components()
        .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return None;
    }
    let mut path = dir.to_owned();
    for component in name.components() {
        path.push(component);
        if create
            && let Err(err) = fs::create_dir(&path)
            && err.kind() != std::io::ErrorKind::AlreadyExists
        {
            return None;
        }
        if !fs::symlink_metadata(&path).ok()?.is_dir() {
            return None;
        }
    }
    (path != dir).then_some(path)
}

fn first_lines(text: &str, n: usize) -> String {
    text.lines().take(n).collect::<Vec<_>>().join(" | ")
}

/// Saves the whole output of the newest run of this task and returns its workspace-relative path.
fn write_log(ws: &Path, runner: &str, task: &str, text: &str) -> Option<String> {
    use std::io::Write as _;
    let dir = child_directory(ws, Path::new(LOG_DIR), true)?;
    if let Ok(mut ignore) = fs::File::create_new(dir.join(".gitignore")) {
        let _ = ignore.write_all(b"*\n");
    }
    let safe: String = format!("{runner}-{task}")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(80)
        .collect();
    let name = format!("{safe}.log");
    let mut log = tempfile::NamedTempFile::new_in(&dir).ok()?;
    log.write_all(text.as_bytes()).ok()?;
    log.persist(dir.join(&name)).ok()?;
    Some(format!("{LOG_DIR}/{name}"))
}

// ---- the tools -----------------------------------------------------------------------------

/// `task_list`.
pub(crate) struct TaskListTool(pub Arc<TaskService>);

impl Tool for TaskListTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "task_list".into(),
            description: "List the project's tasks from its task files: name, parameters, a one-line summary and the safety class the file declares. Pass `task` to see one task's definition and the exact command it runs. Run tasks with `task_run` instead of guessing build and test commands.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "task": { "type": "string", "description": "Show this one task in full." },
                    "runner": { "type": "string", "enum": self.0.runner_ids(), "description": "Only this runner's tasks." },
                    "dir": { "type": "string", "description": "Folder to look in, relative to the workspace. Default: the workspace root." }
                }
            }),
            read_only: true,
        }
    }

    fn execute<'a>(&'a self, ctx: &'a ToolContext, args: Value) -> ToolFuture<'a> {
        Box::pin(async move {
            Ok(ToolExecution {
                output: self.0.list_output(ctx, &args).await,
                snapshots: Vec::new(),
            })
        })
    }
}

/// `task_run`.
pub(crate) struct TaskRunTool(pub Arc<TaskService>);

impl Tool for TaskRunTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "task_run".into(),
            description: "Run one of the project's tasks (see `task_list`) in the sandbox and get a short result: status, the end of the output, and the path of the full log. Prefer it to `shell` for building, testing and linting: the task file already holds the right flags and environment. A task its file declares read_only runs with no approval in a read-only workspace; any other asks first, and an approval of \"this chat\" or \"always\" covers that definition, command and folder only. Runs offline; `network: true` asks every time.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "task": { "type": "string", "description": "Task name from `task_list`, or `runner:name` when two runners have it." },
                    "args": { "type": "object", "description": "Values for the task's parameters, by name. A list for a variadic parameter." },
                    "extra": { "type": "array", "items": { "type": "string" }, "description": "Words passed to the task after `--` (for example `[\"-p\", \"epicradle-repl\"]`)." },
                    "runner": { "type": "string", "enum": self.0.runner_ids(), "description": "Which runner, when the name is ambiguous." },
                    "dir": { "type": "string", "description": "Folder with the task file, relative to the workspace. Default: the workspace root." },
                    "output": { "type": "string", "enum": ["tail", "all"], "description": "`tail` (default): the end of the output. `all`: as much of it as fits." },
                    "network": { "type": "boolean", "description": "Allow network for this run. Asks every time." },
                    "timeout_secs": { "type": "integer", "minimum": 1, "maximum": 3600, "description": "Default 600." },
                    "intent": { "type": "string", "description": "Why you are running it, shown in the approval prompt." }
                },
                "required": ["task"]
            }),
            read_only: false,
        }
    }

    fn execute<'a>(&'a self, ctx: &'a ToolContext, args: Value) -> ToolFuture<'a> {
        Box::pin(async move {
            Ok(ToolExecution {
                output: self.0.run_output(ctx, &args).await,
                snapshots: Vec::new(),
            })
        })
    }
}

#[cfg(test)]
mod tests;
