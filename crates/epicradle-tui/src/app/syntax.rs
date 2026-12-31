//! Use the same bundled syntax definitions as treemd, with epiCradle's semantic colors.
use epicradle_codeintel::symbols::{TokenKind, syntax_tokens};
use std::{ops::Range, sync::LazyLock};
use two_face::re_exports::syntect::{
    easy::ScopeRangeIterator,
    parsing::{ParseState, Scope, ScopeStack, SyntaxSet},
};

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);

static ROLES: LazyLock<Vec<(Scope, TokenKind)>> = LazyLock::new(|| {
    use TokenKind::{Comment, Keyword, Number, String, Type};
    [
        ("comment", Comment),
        ("string", String),
        ("constant", Number),
        ("keyword", Keyword),
        ("storage", Keyword),
        ("entity", Type),
        ("support", Type),
        ("variable", Type),
        ("meta.mapping.key", Type),
        ("markup.inserted", String),
        ("markup.deleted", Keyword),
    ]
    .into_iter()
    .map(|(scope, kind)| (Scope::new(scope).expect("static syntax scope"), kind))
    .collect()
});

/// Keep tree-sitter on the languages indexed by the workspace. For other tags,
/// carry the grammar state across lines but never feed an enormous generated line
/// into a regular expression grammar on the interactive render thread.
pub(super) fn tokens(language: &str, source: &str) -> Vec<(Range<usize>, TokenKind)> {
    let lower = language.to_ascii_lowercase();
    let tag = match lower.as_str() {
        "" | "text" | "txt" | "plain" | "plaintext" => return vec![],
        "shell" | "console" | "sh" | "zsh" => "bash",
        "yml" => "yaml",
        "rs" | "rust" | "python" | "py" | "js" | "javascript" | "jsx" | "typescript" | "ts"
        | "tsx" | "go" | "java" => return syntax_tokens(language, source),
        tag => tag,
    };
    let Some(syntax) = SYNTAXES.find_syntax_by_token(tag) else {
        return vec![];
    };
    let mut parser = ParseState::new(syntax);
    let mut stack = ScopeStack::new();
    let mut result = Vec::new();
    let mut start = 0;
    for line in source.split_inclusive('\n') {
        if line.len() > 4096 {
            break;
        }
        let Ok(ops) = parser.parse_line(line, &SYNTAXES) else {
            break;
        };
        for (span, op) in ScopeRangeIterator::new(&ops, line) {
            if stack.apply(op).is_err() {
                return result;
            }
            if span.is_empty() {
                continue;
            }
            let role = stack
                .as_slice()
                .iter()
                .rev()
                .find_map(|scope| ROLES.iter().find(|(prefix, _)| prefix.is_prefix_of(*scope)));
            if let Some((_, kind)) = role {
                result.push((start + span.start..start + span.end, *kind));
            }
        }
        start += line.len();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::tokens;
    #[test]
    fn extra_languages_produce_source_aligned_tokens() {
        for (tag, source) in [
            ("bash", "echo \"hello $USER\"\n"),
            ("json", "{\"city\":\"東京\",\"count\":42}"),
            ("toml", "[settings]\nname = \"epiCradle\""),
            ("yaml", "language: en\nflag: true"),
            ("sql", "SELECT name FROM users WHERE id = 1;"),
            ("html", "<p class=\"test\">hello</p>"),
            ("css", "body { color: red; }"),
            ("ruby", "puts 'hello'"),
            ("Dockerfile", "FROM scratch\nCOPY app /app"),
        ] {
            let spans = tokens(tag, source);
            assert!(!spans.is_empty(), "{tag}");
            assert!(
                spans
                    .iter()
                    .all(|(range, _)| source.get(range.clone()).is_some())
            );
        }
    }
}
