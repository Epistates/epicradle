//! Word-based ranking and compact rendering for the MCP catalog.

use serde_json::Value;

const STOPWORDS: &[&str] = &[
    "a", "an", "the", "and", "or", "of", "to", "in", "on", "for", "with", "by", "from", "is",
    "are", "be", "it", "this", "that", "as", "at", "me", "my", "tool", "tools", "use", "using",
];

/// Splits `text` into lowercase words at case changes, digits-to-letters stay together, and any
/// character that is not a letter or digit (`_`, `-`, `.`, `:`, spaces). Plural `s` is dropped from
/// words longer than three letters so `issues` matches `issue`.
pub(crate) fn words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = text.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if !c.is_alphanumeric() {
            flush(&mut cur, &mut out);
            continue;
        }
        if c.is_uppercase() && !cur.is_empty() {
            let prev = chars[i - 1];
            let next_lower = chars.get(i + 1).is_some_and(|n| n.is_lowercase());
            if prev.is_lowercase() || (prev.is_uppercase() && next_lower) {
                flush(&mut cur, &mut out);
            }
        }
        cur.push(c.to_ascii_lowercase());
    }
    flush(&mut cur, &mut out);
    out
}

fn flush(cur: &mut String, out: &mut Vec<String>) {
    if cur.is_empty() {
        return;
    }
    let mut w = std::mem::take(cur);
    if w.len() > 3 && w.ends_with('s') && !["ss", "us", "is"].iter().any(|e| w.ends_with(e)) {
        w.pop();
    }
    out.push(w);
}

/// Query words with stopwords removed. If only stopwords were typed, they are kept.
pub(crate) fn query_words(query: &str) -> Vec<String> {
    let all = words(query);
    let kept: Vec<String> = all
        .iter()
        .filter(|w| !STOPWORDS.contains(&w.as_str()))
        .cloned()
        .collect();
    let mut kept = if kept.is_empty() { all } else { kept };
    kept.dedup();
    kept
}

fn word_matches(q: &str, doc: &[String]) -> bool {
    doc.iter()
        .any(|d| d == q || (q.len() >= 3 && d.starts_with(q)))
}

/// Match quality of one entry; higher sorts first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Score {
    /// Query words found anywhere.
    pub matched: usize,
    /// Query words found in the name.
    pub in_name: usize,
    /// Query words found in the description (and not the name).
    pub in_description: usize,
}

/// Scores an entry against `query` (already split by [`query_words`]). `None` means no query
/// word matched. An empty query matches everything with the lowest score.
pub(crate) fn score(query: &[String], name: &str, description: &str) -> Option<Score> {
    if query.is_empty() {
        return Some(Score {
            matched: 0,
            in_name: 0,
            in_description: 0,
        });
    }
    let name_w = words(name);
    let desc_w = words(description);
    let mut s = Score {
        matched: 0,
        in_name: 0,
        in_description: 0,
    };
    for q in query {
        if word_matches(q, &name_w) {
            s.matched += 1;
            s.in_name += 1;
        } else if word_matches(q, &desc_w) {
            s.matched += 1;
            s.in_description += 1;
        }
    }
    (s.matched > 0).then_some(s)
}

/// First line of `text`, cut to `max` characters.
pub(crate) fn short(text: &str, max: usize) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty());
    let line = line.unwrap_or("");
    if line.chars().count() <= max {
        return line.to_owned();
    }
    let cut: String = line.chars().take(max.saturating_sub(3)).collect();
    format!("{}...", cut.trim_end())
}

/// Renders `name(a: string, b?: integer)` and the parameter descriptions beneath, or `None`
/// when the schema is too complex to summarise (unions, references, nested objects).
pub(crate) fn signature(name: &str, schema: &Value) -> Option<String> {
    let obj = schema.as_object()?;
    for key in ["anyOf", "oneOf", "allOf", "$ref", "not", "if"] {
        if obj.contains_key(key) {
            return None;
        }
    }
    if obj.get("type").is_some_and(|t| t != "object") {
        return None;
    }
    if obj
        .get("additionalProperties")
        .is_some_and(Value::is_object)
    {
        return None;
    }
    let empty = serde_json::Map::new();
    let props = obj
        .get("properties")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let required: Vec<&str> = obj
        .get("required")
        .and_then(Value::as_array)
        .map_or_default(|a| a.iter().filter_map(Value::as_str).collect());
    let mut params = Vec::new();
    let mut notes = Vec::new();
    for (key, prop) in props {
        let ty = type_of(prop)?;
        let opt = if required.contains(&key.as_str()) {
            ""
        } else {
            "?"
        };
        params.push(format!("{key}{opt}: {ty}"));
        if let Some(d) = prop.get("description").and_then(Value::as_str) {
            let d = short(d, 160);
            if !d.is_empty() {
                notes.push(format!("  {key}: {d}"));
            }
        }
    }
    let mut out = format!("{name}({})", params.join(", "));
    if !notes.is_empty() {
        out.push('\n');
        out.push_str(&notes.join("\n"));
    }
    Some(out)
}

fn type_of(prop: &Value) -> Option<String> {
    let obj = prop.as_object()?;
    for key in ["anyOf", "oneOf", "allOf", "$ref", "not"] {
        if obj.contains_key(key) {
            return None;
        }
    }
    if let Some(values) = obj.get("enum").and_then(Value::as_array) {
        let parts: Vec<String> = values
            .iter()
            .map(|v| {
                v.as_str()
                    .map_or_else(|| v.to_string(), |s| format!("\"{s}\""))
            })
            .collect();
        return (!parts.is_empty()).then(|| parts.join(" | "));
    }
    let ty = match obj.get("type")? {
        Value::String(s) => s.clone(),
        Value::Array(list) => {
            let names: Vec<&str> = list.iter().filter_map(Value::as_str).collect();
            if names.is_empty() {
                return None;
            }
            return Some(names.join(" | "));
        }
        _ => return None,
    };
    match ty.as_str() {
        "array" => {
            let inner = obj
                .get("items")
                .map_or_else(|| Some("any".to_owned()), type_of)?;
            Some(format!("{inner}[]"))
        }
        "object"
            if obj
                .get("properties")
                .is_some_and(|p| p.as_object().is_some_and(|m| !m.is_empty())) =>
        {
            None
        }
        other => Some(other.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn splits_words_on_case_and_separators() {
        assert_eq!(words("createIssue"), ["create", "issue"]);
        assert_eq!(
            words("create_issue-v2.list"),
            ["create", "issue", "v2", "list"]
        );
        assert_eq!(words("HTTPServer"), ["http", "server"]);
        assert_eq!(words("Lists issues"), ["list", "issue"]);
    }

    #[test]
    fn drops_stopwords_but_keeps_an_all_stopword_query() {
        assert_eq!(
            query_words("create an issue for the repo"),
            ["create", "issue", "repo"]
        );
        assert_eq!(query_words("the"), ["the"]);
    }

    #[test]
    fn renders_signature_and_falls_back() {
        let schema = json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "What to find."},
                "limit": {"type": "integer"},
                "kind": {"enum": ["a", "b"]},
                "tags": {"type": "array", "items": {"type": "string"}}
            },
            "required": ["query"]
        });
        let sig = signature("search", &schema).unwrap();
        assert!(sig.starts_with("search("));
        assert!(sig.contains("query: string"));
        assert!(sig.contains("limit?: integer"));
        assert!(sig.contains("kind?: \"a\" | \"b\""));
        assert!(sig.contains("tags?: string[]"));
        assert!(sig.contains("\n  query: What to find."));

        let complex = json!({"type": "object", "properties": {"x": {"anyOf": [{"type": "string"}, {"type": "integer"}]}}});
        assert!(signature("t", &complex).is_none());
        let nested = json!({"type": "object", "properties": {"x": {"type": "object", "properties": {"y": {"type": "string"}}}}});
        assert!(signature("t", &nested).is_none());
        assert_eq!(
            signature("ping", &json!({"type": "object"})).unwrap(),
            "ping()"
        );
    }
}
