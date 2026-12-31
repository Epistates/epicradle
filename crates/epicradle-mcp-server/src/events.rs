//! Views derived from a session's event log: pending approvals, diffs, checklist, event pages.
//!
//! These work on the JSON the daemon returns (`session/events`), so they depend on the event
//! schema by name only and ignore fields they do not know.

use std::collections::HashSet;

use serde_json::{Value, json};

/// Most characters of one diff or one detail kept in a view.
const MAX_FIELD_CHARS: usize = 16 * 1024;

fn kind_of(event: &Value) -> &str {
    event
        .pointer("/kind/type")
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn call_id_of(event: &Value) -> Option<&str> {
    event.pointer("/kind/call_id").and_then(Value::as_str)
}

/// `value` as a list of events, or an error that says what came back.
pub fn as_events(value: Value) -> Result<Vec<Value>, String> {
    match value {
        Value::Array(items) => Ok(items),
        other => Err(format!(
            "expected a list of events, got {}",
            match other {
                Value::Null => "null",
                Value::Object(_) => "an object",
                _ => "a scalar",
            }
        )),
    }
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let head: String = text.chars().take(max).collect();
    format!("{head}\n… (cut at {max} characters)")
}

/// Open approval requests and questions: the same rule the daemon client uses. An
/// `approval_requested`/`question_asked` with no `approval_resolved`, `question_resolved` or
/// `tool_call_completed` for its call since the last turn that ran.
#[must_use]
pub fn open_requests(events: &[Value]) -> Vec<Value> {
    let turn_start = events
        .iter()
        .rposition(|e| {
            kind_of(e) == "turn_started" && e.pointer("/kind/refused").is_none_or(Value::is_null)
        })
        .unwrap_or(0);
    let tail = &events[turn_start..];
    let settled: HashSet<&str> = tail
        .iter()
        .filter(|e| {
            matches!(
                kind_of(e),
                "approval_resolved" | "question_resolved" | "tool_call_completed"
            )
        })
        .filter_map(|e| call_id_of(e))
        .collect();
    tail.iter()
        .filter(|e| matches!(kind_of(e), "approval_requested" | "question_asked"))
        .filter(|e| call_id_of(e).is_some_and(|id| !settled.contains(id)))
        .map(|e| {
            let k = &e["kind"];
            let mut out = json!({
                "type": kind_of(e),
                "session_id": e["session_id"],
                "seq": e["seq"],
                "call_id": k["call_id"],
                "turn_id": k["turn_id"],
            });
            for field in [
                "tool_name",
                "reason",
                "risk",
                "intent",
                "suggested_prefix",
                "access",
                "question",
                "options",
                "asker",
            ] {
                if let Some(v) = k.get(field).filter(|v| !v.is_null()) {
                    out[field] = v.clone();
                }
            }
            if let Some(detail) = k.get("detail").and_then(Value::as_str) {
                out["detail"] = json!(clip(detail, MAX_FIELD_CHARS));
            }
            out
        })
        .collect()
}

/// The newest checklist: `{ items, seq }`, or an empty list when the model never wrote one.
#[must_use]
pub fn latest_checklist(events: &[Value]) -> Value {
    events
        .iter()
        .rev()
        .find(|e| kind_of(e) == "checklist_updated")
        .map_or_else(
            || json!({ "items": [], "seq": null }),
            |e| json!({ "items": e["kind"]["items"], "seq": e["seq"] }),
        )
}

/// Diffs tools produced, oldest first, newest `limit` kept.
#[must_use]
pub fn diffs(events: &[Value], limit: usize) -> Vec<Value> {
    let mut out: Vec<Value> = events
        .iter()
        .filter_map(|e| match kind_of(e) {
            "tool_call_completed" => {
                let diff = e.pointer("/kind/output/diff").and_then(Value::as_str)?;
                Some(json!({
                    "seq": e["seq"],
                    "call_id": e["kind"]["call_id"],
                    "tool": e["kind"]["tool_name"],
                    "diff": clip(diff, MAX_FIELD_CHARS),
                }))
            }
            "swarm_patch_captured" => {
                let diff = e.pointer("/kind/diff").and_then(Value::as_str)?;
                Some(json!({
                    "seq": e["seq"],
                    "tool": "swarm_patch",
                    "diff": clip(diff, MAX_FIELD_CHARS),
                }))
            }
            _ => None,
        })
        .collect();
    let skip = out.len().saturating_sub(limit);
    out.drain(..skip);
    out
}

/// One page of events: after `after_seq`, of the named `kinds` (all when empty), at most `limit`,
/// and at most `max_bytes` of JSON. `next_after_seq` says where to continue.
#[must_use]
pub fn page(
    events: &[Value],
    after_seq: u64,
    kinds: &[String],
    limit: usize,
    tail: bool,
    max_bytes: usize,
) -> Value {
    let max_seq = events
        .iter()
        .filter_map(|e| e["seq"].as_u64())
        .max()
        .unwrap_or(after_seq);
    let matching: Vec<&Value> = events
        .iter()
        .filter(|e| {
            let seq = e["seq"].as_u64().unwrap_or(0);
            (seq > after_seq || seq == 0)
                && (kinds.is_empty() || kinds.iter().any(|k| k == kind_of(e)))
        })
        .collect();
    let window: Vec<&Value> = if tail {
        matching
            .iter()
            .skip(matching.len().saturating_sub(limit))
            .copied()
            .collect()
    } else {
        matching.iter().take(limit).copied().collect()
    };
    let mut picked = Vec::new();
    let mut bytes = 0usize;
    let mut cut_by_size = false;
    for e in &window {
        let size = serde_json::to_string(e).map_or(0, |s| s.len());
        if bytes + size > max_bytes && !picked.is_empty() {
            cut_by_size = true;
            break;
        }
        bytes += size;
        picked.push((*e).clone());
    }
    let more = tail && matching.len() > window.len() || !tail && matching.len() > picked.len();
    let next_after_seq = if tail || !more && !cut_by_size {
        max_seq
    } else {
        picked
            .last()
            .and_then(|e| e["seq"].as_u64())
            .unwrap_or(after_seq)
    };
    json!({
        "events": picked,
        "next_after_seq": next_after_seq,
        "truncated": more || cut_by_size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::needless_pass_by_value)] // call sites build the value inline with `json!`
    fn ev(seq: u64, kind: Value) -> Value {
        json!({ "seq": seq, "session_id": "S", "kind": kind })
    }

    #[test]
    fn a_request_is_open_until_it_is_resolved_or_its_call_completes() {
        let events = vec![
            ev(1, json!({ "type": "turn_started", "turn_id": "t" })),
            ev(
                2,
                json!({ "type": "approval_requested", "call_id": "A", "tool_name": "write_file", "reason": "writes", "risk": "high" }),
            ),
            ev(
                3,
                json!({ "type": "approval_requested", "call_id": "B", "tool_name": "shell", "reason": "runs", "risk": "high" }),
            ),
            ev(
                4,
                json!({ "type": "approval_resolved", "call_id": "A", "decision": "deny" }),
            ),
        ];
        let open = open_requests(&events);
        assert_eq!(open.len(), 1);
        assert_eq!(open[0]["call_id"], "B");
        assert_eq!(open[0]["tool_name"], "shell");
    }

    #[test]
    fn requests_from_earlier_turns_do_not_count() {
        let events = vec![
            ev(1, json!({ "type": "turn_started" })),
            ev(2, json!({ "type": "approval_requested", "call_id": "A" })),
            ev(3, json!({ "type": "turn_started" })),
        ];
        assert_eq!(open_requests(&events).len(), 0);
    }

    #[test]
    fn the_newest_checklist_wins() {
        let events = vec![
            ev(
                1,
                json!({ "type": "checklist_updated", "items": [{ "text": "a" }] }),
            ),
            ev(
                2,
                json!({ "type": "checklist_updated", "items": [{ "text": "b" }] }),
            ),
        ];
        assert_eq!(latest_checklist(&events)["items"][0]["text"], "b");
        assert_eq!(latest_checklist(&[])["items"], json!([]));
    }

    #[test]
    fn diffs_come_from_tool_output_and_swarm_patches() {
        let events = vec![
            ev(
                1,
                json!({ "type": "tool_call_completed", "call_id": "A", "tool_name": "edit_file", "output": { "diff": "--- a\n+++ b" } }),
            ),
            ev(
                2,
                json!({ "type": "tool_call_completed", "call_id": "B", "tool_name": "read_file", "output": {} }),
            ),
            ev(
                3,
                json!({ "type": "swarm_patch_captured", "diff": "patch" }),
            ),
        ];
        let d = diffs(&events, 10);
        assert_eq!(d.len(), 2);
        assert_eq!(d[0]["tool"], "edit_file");
        assert_eq!(d[1]["tool"], "swarm_patch");
        assert_eq!(diffs(&events, 1).len(), 1);
    }

    #[test]
    fn pages_continue_where_the_last_stopped() {
        let events: Vec<Value> = (1..=10)
            .map(|n| ev(n, json!({ "type": "assistant_message" })))
            .collect();
        let first = page(&events, 0, &[], 4, false, 1_000_000);
        assert_eq!(first["events"].as_array().unwrap().len(), 4);
        assert_eq!(first["next_after_seq"], 4);
        assert_eq!(first["truncated"], true);
        let rest = page(&events, 4, &[], 100, false, 1_000_000);
        assert_eq!(rest["events"].as_array().unwrap().len(), 6);
        assert_eq!(rest["truncated"], false);
        let filtered = page(
            &events,
            0,
            &["tool_call_completed".to_owned()],
            5,
            false,
            1_000_000,
        );
        assert_eq!(filtered["events"].as_array().unwrap().len(), 0);
        assert_eq!(filtered["next_after_seq"], 10);
    }
}
