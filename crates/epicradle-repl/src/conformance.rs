//! A backend-agnostic conformance suite.
//!
//! Every REPL backend has to behave the same way where it matters for safety: state persists,
//! nothing ambient exists, budgets stop runaway code, values cross by value, permissions gate host
//! functions, agents are isolated. Write a [`Dialect`] (how to say those things in your language)
//! and run [`run_all`] from a test:
//!
//! ```ignore
//! #[tokio::test(flavor = "multi_thread")]
//! async fn conforms() {
//!     epicradle_repl::conformance::run_all(Arc::new(MyFactory), &MyDialect).await;
//! }
//! ```
//!
//! Each check panics with a message naming the rule it enforces.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::engine::{CancelToken, ErrorKind, EvalRequest, ReplFactory};
use crate::limits::ReplLimits;
use crate::manager::{ReplKey, ReplManager, ToolHost, ToolHostReply};
use crate::permission::{PermissionKind, ReplPermission};
use epicradle_plugin::BoxFuture;

/// How to express each probe in the language under test. Every method returns source text.
pub trait Dialect: Send + Sync {
    /// Source that sets the persistent variable `name` to the integer `value`.
    fn set_var(&self, name: &str, value: i64) -> String;
    /// Source whose value is the variable `name` (an error when it does not exist).
    fn read_var(&self, name: &str) -> String;
    /// Source whose value is `true` when a global called `name` exists.
    fn has_global(&self, name: &str) -> String;
    /// Source that never finishes by itself.
    fn infinite_loop(&self) -> String;
    /// Source that allocates without bound.
    fn memory_bomb(&self) -> String;
    /// Source that prints `text` to the console.
    fn print(&self, text: &str) -> String;
    /// Source that prints at least `bytes` bytes.
    fn print_at_least(&self, bytes: usize) -> String;
    /// Source whose value is the result of calling host function `function` with the JSON array
    /// `arguments`.
    fn call_host(&self, function: &str, arguments: &Value) -> String;
    /// Source that does not parse.
    fn syntax_error(&self) -> String;
    /// Source that throws an error with `message`.
    fn throw(&self, message: &str) -> String;
    /// Names that must not exist in a fresh REPL (`fs`, `fetch`, `setTimeout`, `process`, ...).
    fn forbidden_globals(&self) -> Vec<&'static str>;
}

/// A [`ToolHost`] that records calls and answers each with `reply`.
#[derive(Default)]
pub struct RecordingHost {
    /// `(tool, arguments)` of every call, in order.
    pub calls: Mutex<Vec<(String, Value)>>,
}

impl RecordingHost {
    /// Number of calls so far.
    ///
    /// # Panics
    /// If the lock is poisoned.
    #[must_use]
    pub fn count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

impl ToolHost for RecordingHost {
    fn call_tool<'a>(&'a self, tool: &'a str, arguments: Value) -> BoxFuture<'a, ToolHostReply> {
        self.calls
            .lock()
            .unwrap()
            .push((tool.to_owned(), arguments));
        Box::pin(async move { ToolHostReply::new(format!("result of {tool}"), false, false) })
    }
}

fn lang(f: &Arc<dyn ReplFactory>) -> String {
    f.info().language
}

fn manager(factory: &Arc<dyn ReplFactory>, limits: ReplLimits) -> ReplManager {
    ReplManager::new([Arc::clone(factory)]).with_limits(limits)
}

async fn run(
    m: &ReplManager,
    key: &ReplKey,
    code: String,
    host: &dyn ToolHost,
) -> crate::engine::EvalOutcome {
    m.eval(key, EvalRequest::new(code), host, CancelToken::new())
        .await
        .expect("the manager could not run the eval")
        .outcome
}

/// Runs every check against `factory`.
pub async fn run_all(factory: Arc<dyn ReplFactory>, dialect: &dyn Dialect) {
    state_persists_until_reset(&factory, dialect).await;
    nothing_ambient_exists(&factory, dialect).await;
    syntax_and_runtime_errors_are_structured(&factory, dialect).await;
    wall_clock_budget_stops_an_infinite_loop(&factory, dialect).await;
    memory_cap_stops_a_memory_bomb(&factory, dialect).await;
    output_is_capped_and_flagged(&factory, dialect).await;
    host_functions_need_permission(&factory, dialect).await;
    permission_scope_is_enforced(&factory, dialect).await;
    agents_are_isolated(&factory, dialect).await;
    cancellation_stops_a_running_eval(&factory, dialect).await;
    host_call_budget_is_enforced(&factory, dialect).await;
}

/// State persists across evals; `reset` clears it.
pub async fn state_persists_until_reset(f: &Arc<dyn ReplFactory>, d: &dyn Dialect) {
    let m = manager(f, ReplLimits::default());
    let key = ReplKey::new("a", lang(f));
    let host = RecordingHost::default();
    assert!(run(&m, &key, d.set_var("kept", 41), &host).await.is_ok());
    let out = run(&m, &key, d.read_var("kept"), &host).await;
    assert_eq!(
        out.value,
        Some(json!(41)),
        "state must persist across evals"
    );
    let status = m.status(&key).unwrap();
    assert!(
        status.globals.iter().any(|g| g.name == "kept"),
        "status must list user globals, got {:?}",
        status.globals
    );
    m.reset(&key, false).await.unwrap();
    let after = run(&m, &key, d.read_var("kept"), &host).await;
    assert!(
        after.error.is_some() || after.value.is_none(),
        "reset must clear state, got {after:?}"
    );
}

/// A fresh REPL has none of the ambient capabilities of a host environment.
pub async fn nothing_ambient_exists(f: &Arc<dyn ReplFactory>, d: &dyn Dialect) {
    let m = manager(f, ReplLimits::default());
    let key = ReplKey::new("a", lang(f));
    let host = RecordingHost::default();
    for name in d.forbidden_globals() {
        let out = run(&m, &key, d.has_global(name), &host).await;
        assert_eq!(
            out.value,
            Some(json!(false)),
            "global `{name}` must not exist unless injected (outcome {out:?})"
        );
    }
    let status = m.status(&key).unwrap();
    assert!(status.injected.is_empty(), "no host functions at Compute");
    assert_eq!(status.permissions, vec![ReplPermission::Compute]);
}

/// Errors carry a kind and message instead of failing the session.
pub async fn syntax_and_runtime_errors_are_structured(f: &Arc<dyn ReplFactory>, d: &dyn Dialect) {
    let m = manager(f, ReplLimits::default());
    let key = ReplKey::new("a", lang(f));
    let host = RecordingHost::default();
    let bad = run(&m, &key, d.syntax_error(), &host).await;
    let err = bad
        .error
        .expect("a syntax error must be reported as an error");
    assert!(
        matches!(err.kind, ErrorKind::Syntax | ErrorKind::Runtime),
        "unexpected kind {:?}",
        err.kind
    );
    assert_ne!(err.message.len(), 0);
    let thrown = run(&m, &key, d.throw("boom-marker"), &host).await;
    let err = thrown.error.expect("a throw must be reported as an error");
    assert!(err.message.contains("boom-marker"), "message lost: {err:?}");
    // The session survives an error.
    assert!(run(&m, &key, d.set_var("still", 1), &host).await.is_ok());
}

/// An endless loop is stopped by the wall-clock budget; the session stays usable.
pub async fn wall_clock_budget_stops_an_infinite_loop(f: &Arc<dyn ReplFactory>, d: &dyn Dialect) {
    let limits = ReplLimits::default().with_wall_clock_ms(300);
    let m = manager(f, limits);
    let key = ReplKey::new("a", lang(f));
    let host = RecordingHost::default();
    let started = Instant::now();
    let out = run(&m, &key, d.infinite_loop(), &host).await;
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the loop must stop soon after the 300 ms budget"
    );
    let err = out
        .error
        .expect("an infinite loop must be stopped with an error");
    assert!(
        matches!(err.kind, ErrorKind::WallClock | ErrorKind::Instructions),
        "unexpected kind {:?}",
        err.kind
    );
    assert!(
        run(&m, &key, d.set_var("after", 7), &host).await.is_ok(),
        "the session must still work after a budget stop"
    );
}

/// A memory bomb hits the memory cap instead of the host's memory.
pub async fn memory_cap_stops_a_memory_bomb(f: &Arc<dyn ReplFactory>, d: &dyn Dialect) {
    let limits = ReplLimits::default()
        .with_memory_bytes(8 * 1024 * 1024)
        .with_wall_clock_ms(20_000);
    let m = manager(f, limits);
    let key = ReplKey::new("a", lang(f));
    let host = RecordingHost::default();
    let out = run(&m, &key, d.memory_bomb(), &host).await;
    let err = out
        .error
        .expect("a memory bomb must be stopped with an error");
    assert_eq!(err.kind, ErrorKind::Memory, "got {err:?}");
    assert!(run(&m, &key, d.set_var("alive", 1), &host).await.is_ok());
}

/// Console output past the cap is dropped and the result says so.
pub async fn output_is_capped_and_flagged(f: &Arc<dyn ReplFactory>, d: &dyn Dialect) {
    let limits = ReplLimits::default().with_output_bytes(1_000);
    let m = manager(f, limits);
    let key = ReplKey::new("a", lang(f));
    let host = RecordingHost::default();
    let small = run(&m, &key, d.print("hello"), &host).await;
    assert!(small.stdout.contains("hello"));
    assert!(!small.truncated);
    let big = run(&m, &key, d.print_at_least(50_000), &host).await;
    assert!(
        big.stdout.len() <= 1_000,
        "stdout is {} bytes",
        big.stdout.len()
    );
    assert!(big.truncated, "a cut output must set `truncated`");
}

/// No host function works at Compute; after a grant the allowed ones do, through the tool host.
pub async fn host_functions_need_permission(f: &Arc<dyn ReplFactory>, d: &dyn Dialect) {
    let m = manager(f, ReplLimits::default());
    let key = ReplKey::new("a", lang(f));
    let host = RecordingHost::default();
    let denied = run(
        &m,
        &key,
        d.call_host("fs.read", &json!(["src/a.txt"])),
        &host,
    )
    .await;
    assert!(
        denied.error.is_some(),
        "fs.read must fail at Compute: {denied:?}"
    );
    assert_eq!(
        host.count(),
        0,
        "a denied call must never reach the tool host"
    );

    let status = m
        .grant(
            &key,
            ReplPermission::ReadFs {
                paths: vec!["src/**".into()],
            },
            "test",
        )
        .await
        .unwrap();
    assert!(status.injected.iter().any(|h| h.name == "fs.read"));
    assert!(
        !status.injected.iter().any(|h| h.name == "sh.run"),
        "only unlocked functions"
    );
    let ok = run(
        &m,
        &key,
        d.call_host("fs.read", &json!(["src/a.txt"])),
        &host,
    )
    .await;
    assert!(ok.is_ok(), "granted call failed: {ok:?}");
    assert_eq!(
        ok.value,
        Some(json!("result of read_file")),
        "values come back by value"
    );
    assert_eq!(ok.host_calls, 1);
    assert_eq!(
        host.calls.lock().unwrap()[0],
        ("read_file".to_owned(), json!({"path": "src/a.txt"}))
    );
    // `sh.run` was never unlocked.
    let sh = run(&m, &key, d.call_host("sh.run", &json!(["ls"])), &host).await;
    assert!(sh.error.is_some(), "sh.run must stay unavailable: {sh:?}");
    // Revoking withdraws the functions again.
    let after = m
        .revoke(&key, PermissionKind::ReadFs, "test")
        .await
        .unwrap();
    assert_eq!(after.injected.len(), 0);
    let gone = run(
        &m,
        &key,
        d.call_host("fs.read", &json!(["src/a.txt"])),
        &host,
    )
    .await;
    assert!(gone.error.is_some());
    assert!(
        m.status(&key)
            .unwrap()
            .audit
            .iter()
            .any(|a| a.event == "grant"),
        "grants are audited"
    );
}

/// A scoped permission only covers its scope, even though the function exists.
pub async fn permission_scope_is_enforced(f: &Arc<dyn ReplFactory>, d: &dyn Dialect) {
    let m = manager(f, ReplLimits::default());
    let key = ReplKey::new("a", lang(f));
    let host = RecordingHost::default();
    m.grant(
        &key,
        ReplPermission::ReadFs {
            paths: vec!["src/**".into()],
        },
        "test",
    )
    .await
    .unwrap();
    for outside in ["Cargo.toml", "/etc/passwd", "src/../Cargo.toml"] {
        let out = run(&m, &key, d.call_host("fs.read", &json!([outside])), &host).await;
        assert!(
            out.error.is_some(),
            "`{outside}` is outside src/** and must be refused"
        );
    }
    assert_eq!(host.count(), 0);
    let audit = m.status(&key).unwrap().audit;
    assert!(
        audit.iter().any(|a| a.event == "host_denied"),
        "denials are audited"
    );
}

/// Two agents never see each other's state or permissions.
#[allow(clippy::many_single_char_names)] // two agents, two hosts: a/b and ha/hb read best
pub async fn agents_are_isolated(f: &Arc<dyn ReplFactory>, d: &dyn Dialect) {
    let m = manager(f, ReplLimits::default());
    let lang = lang(f);
    let (a, b) = (
        ReplKey::new("agent-a", lang.clone()),
        ReplKey::new("agent-b", lang),
    );
    let host = RecordingHost::default();
    assert!(run(&m, &a, d.set_var("secret", 99), &host).await.is_ok());
    let seen = run(&m, &b, d.read_var("secret"), &host).await;
    assert!(
        seen.error.is_some() || seen.value.is_none(),
        "B saw A's state: {seen:?}"
    );
    m.grant(&a, ReplPermission::Shell, "test").await.unwrap();
    assert_eq!(
        m.status(&b).map_or(1, |s| s.permissions.len()),
        1,
        "B must not inherit A's permissions"
    );
    let denied = run(&m, &b, d.call_host("sh.run", &json!(["ls"])), &host).await;
    assert!(denied.error.is_some());
    assert_eq!(m.status_for_agent("agent-a").len(), 1);
    assert_eq!(m.close_agent("agent-a"), 1);
    assert!(m.status(&a).is_none(), "a closed agent has no REPL");
}

/// Cancelling stops a running evaluation promptly.
pub async fn cancellation_stops_a_running_eval(f: &Arc<dyn ReplFactory>, d: &dyn Dialect) {
    let limits = ReplLimits::default().with_wall_clock_ms(60_000);
    let m = Arc::new(manager(f, limits));
    let key = ReplKey::new("a", lang(f));
    let cancel = CancelToken::new();
    let canceller = cancel.clone();
    let started = Instant::now();
    let task = {
        let m = Arc::clone(&m);
        let key = key.clone();
        let code = d.infinite_loop();
        tokio::spawn(async move {
            let host = RecordingHost::default();
            m.eval(&key, EvalRequest::new(code), &host, cancel).await
        })
    };
    tokio::time::sleep(Duration::from_millis(150)).await;
    canceller.cancel();
    let report = task.await.unwrap().unwrap();
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(
        report
            .outcome
            .error
            .expect("cancelled eval has an error")
            .kind,
        ErrorKind::Cancelled
    );
}

/// The per-eval host call budget is enforced by the host, not by trusting the engine.
pub async fn host_call_budget_is_enforced(f: &Arc<dyn ReplFactory>, d: &dyn Dialect) {
    let m = manager(f, ReplLimits::default().with_host_calls(2));
    let key = ReplKey::new("a", lang(f));
    let host = RecordingHost::default();
    m.grant(
        &key,
        ReplPermission::ReadFs {
            paths: vec!["**".into()],
        },
        "test",
    )
    .await
    .unwrap();
    for _ in 0..2 {
        assert!(
            run(&m, &key, d.call_host("fs.read", &json!(["a"])), &host)
                .await
                .is_ok()
        );
    }
    // The budget is per eval: a fresh eval gets fresh calls, but one eval cannot exceed it.
    let many = format!(
        "{}\n{}\n{}",
        d.call_host("fs.read", &json!(["a"])),
        d.call_host("fs.read", &json!(["b"])),
        d.call_host("fs.read", &json!(["c"]))
    );
    let out = run(&m, &key, many, &host).await;
    assert!(
        out.error.is_some(),
        "a third call in one eval must fail: {out:?}"
    );
    assert!(out.host_calls <= 2);
}
