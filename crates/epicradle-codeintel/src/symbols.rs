//! Polyglot `tree-sitter` AST symbol and import extraction for `PageRank` repo-mapping.

use std::path::Path;

use serde::{Deserialize, Serialize};
use tree_sitter::{Language, Node, Parser};

/// Structural kind of an extracted code symbol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolKind {
    Function,
    Struct,
    Enum,
    Trait,
    Impl,
    Class,
    Interface,
    TypeAlias,
    Module,
    Const,
}

impl SymbolKind {
    /// Short display tag used in repo-map summaries and TUI outlines.
    pub const fn short_tag(self) -> &'static str {
        match self {
            Self::Function => "fn",
            Self::Struct => "struct",
            Self::Enum => "enum",
            Self::Trait => "trait",
            Self::Impl => "impl",
            Self::Class => "class",
            Self::Interface => "iface",
            Self::TypeAlias => "type",
            Self::Module => "mod",
            Self::Const => "const",
        }
    }
}

/// One extracted symbol definition inside a source file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolInfo {
    /// Identifier name (e.g., `"LocalKernel"` or `"run_tui"`).
    pub name: String,
    /// Structural symbol kind.
    pub kind: SymbolKind,
    /// 1-based line number in the file.
    pub line: usize,
    /// Compact signature including the source line’s leading indentation.
    pub signature: String,
    /// Whether the symbol appears exported / public.
    pub is_public: bool,
}

/// Extracted symbols and import targets for one source file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileSymbols {
    /// Workspace-relative POSIX path.
    pub path: String,
    /// Detected language label (`"rust"`, `"typescript"`, `"javascript"`, `"python"`, `"go"`, `"java"`).
    pub language: String,
    /// Extracted symbols in source order.
    pub symbols: Vec<SymbolInfo>,
    /// Normalized import/module references discovered in the file.
    pub imports: Vec<String>,
}

/// Returns the supported language identifier for `rel_path`, if any.
pub fn language_for_path(rel_path: &str) -> Option<&'static str> {
    let ext = Path::new(rel_path).extension()?.to_str()?;
    match ext.to_ascii_lowercase().as_str() {
        "rs" => Some("rust"),
        "ts" | "tsx" | "mts" | "cts" => Some("typescript"),
        "js" | "jsx" | "mjs" | "cjs" => Some("javascript"),
        "py" => Some("python"),
        "go" => Some("go"),
        "java" => Some("java"),
        _ => None,
    }
}

fn ts_language_for_path(rel_path: &str, lang_label: &str) -> Option<Language> {
    let ext = Path::new(rel_path)
        .extension()
        .and_then(|e| e.to_str())
        .map_or_default(str::to_ascii_lowercase);
    match lang_label {
        "rust" => Some(tree_sitter_rust::LANGUAGE.into()),
        "typescript" | "javascript" => {
            if matches!(ext.as_str(), "tsx" | "jsx" | "js" | "mjs" | "cjs") {
                Some(tree_sitter_typescript::LANGUAGE_TSX.into())
            } else {
                Some(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into())
            }
        }
        "python" => Some(tree_sitter_python::LANGUAGE.into()),
        "go" => Some(tree_sitter_go::LANGUAGE.into()),
        "java" => Some(tree_sitter_java::LANGUAGE.into()),
        _ => None,
    }
}

/// Result of parsing one file to check that it is syntactically valid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyntaxCheck {
    /// The language has no parser here, so the file was not checked.
    Unsupported,
    /// The file parsed without errors.
    Valid,
    /// The parser found a syntax error.
    Invalid {
        /// 1-based line of the first error.
        line: usize,
        /// 1-based column of the first error.
        column: usize,
        /// Short description of the first error.
        message: String,
    },
}

/// Parses `content` with the `tree-sitter` grammar for `rel_path` and reports the first syntax
/// error. Files in a language without a grammar return [`SyntaxCheck::Unsupported`].
pub fn check_syntax(rel_path: &str, content: &str) -> SyntaxCheck {
    let Some(label) = language_for_path(rel_path) else {
        return SyntaxCheck::Unsupported;
    };
    let Some(ts_lang) = ts_language_for_path(rel_path, label) else {
        return SyntaxCheck::Unsupported;
    };
    let mut parser = Parser::new();
    if parser.set_language(&ts_lang).is_err() {
        return SyntaxCheck::Unsupported;
    }
    let Some(tree) = parser.parse(content, None) else {
        return SyntaxCheck::Invalid {
            line: 1,
            column: 1,
            message: "the parser gave up".into(),
        };
    };
    let root = tree.root_node();
    if !root.has_error() {
        return SyntaxCheck::Valid;
    }
    let (node, message) = first_error(root).map_or_else(
        || (root, "syntax error".to_owned()),
        |n| {
            let message = if n.is_missing() {
                format!("missing `{}`", n.kind())
            } else {
                let text: String = node_text(n, content).chars().take(40).collect();
                format!("unexpected `{}`", text.lines().next().unwrap_or("").trim())
            };
            (n, message)
        },
    );
    let pos = node.start_position();
    SyntaxCheck::Invalid {
        line: pos.row + 1,
        column: pos.column + 1,
        message,
    }
}

/// Depth-first search for the first `ERROR` or missing node.
fn first_error(node: Node<'_>) -> Option<Node<'_>> {
    if node.is_error() || node.is_missing() {
        return Some(node);
    }
    if !node.has_error() {
        return None;
    }
    let mut cursor = node.walk();
    node.children(&mut cursor).find_map(first_error)
}

/// Extracts top-level and structural symbols and imports from `content` via `tree-sitter`.
pub fn extract_file_symbols(rel_path: &str, content: &str) -> FileSymbols {
    let language = language_for_path(rel_path).unwrap_or("text").to_owned();
    let mut symbols = Vec::new();
    let mut imports = Vec::new();

    if let Some(ts_lang) = ts_language_for_path(rel_path, &language) {
        let mut parser = Parser::new();
        if parser.set_language(&ts_lang).is_ok()
            && let Some(tree) = parser.parse(content, None)
        {
            let root = tree.root_node();
            match language.as_str() {
                "rust" => visit_rust(root, content, &mut symbols, &mut imports),
                "typescript" | "javascript" => {
                    visit_ts(root, content, false, &mut symbols, &mut imports);
                }
                "python" => visit_python(root, content, &mut symbols, &mut imports),
                "go" => visit_go(root, content, &mut symbols, &mut imports),
                "java" => visit_java(root, content, &mut symbols, &mut imports),
                _ => {}
            }
        }
    }

    FileSymbols {
        path: rel_path.to_owned(),
        language,
        symbols,
        imports,
    }
}

fn node_text<'a>(node: Node<'a>, src: &'a str) -> &'a str {
    node.utf8_text(src.as_bytes()).unwrap_or("")
}

fn child_text(node: Node<'_>, field: &str, src: &str) -> Option<String> {
    node.child_by_field_name(field)
        .map(|n| node_text(n, src).trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn has_child_kind(node: Node<'_>, kind: &str) -> bool {
    let mut cursor = node.walk();
    node.children(&mut cursor).any(|c| c.kind() == kind)
}

fn push_node_symbol(
    symbols: &mut Vec<SymbolInfo>,
    node: Node<'_>,
    src: &str,
    name: String,
    kind: SymbolKind,
    is_public: bool,
) {
    let line = node.start_position().row + 1;
    let raw = node_text(node, src);
    let first_line = raw
        .lines()
        .next()
        .unwrap_or("")
        .trim_end_matches('{')
        .trim();
    // Tree-sitter starts at the declaration token. Recover only leading whitespace,
    // never a preceding statement on the same line. Reserve room for the name.
    let indent = &src[node.start_byte() - node.start_position().column..node.start_byte()];
    let indent = if indent.bytes().all(|c| matches!(c, b' ' | b'\t')) {
        indent
    } else {
        ""
    };
    let signature: String = indent
        .chars()
        .take(24)
        .chain(first_line.chars())
        .take(96)
        .collect();
    symbols.push(SymbolInfo {
        name,
        kind,
        line,
        signature,
        is_public,
    });
}

fn visit_rust(node: Node<'_>, src: &str, symbols: &mut Vec<SymbolInfo>, imports: &mut Vec<String>) {
    let kind_str = node.kind();
    let is_pub = has_child_kind(node, "visibility_modifier");
    match kind_str {
        "use_declaration" => {
            if let Some(arg) = node.child_by_field_name("argument") {
                let imp = node_text(arg, src).trim().to_owned();
                if !imp.is_empty() {
                    imports.push(imp);
                }
            }
            return;
        }
        "function_item" => {
            if let Some(name) = child_text(node, "name", src) {
                push_node_symbol(symbols, node, src, name, SymbolKind::Function, is_pub);
            }
        }
        "struct_item" => {
            if let Some(name) = child_text(node, "name", src) {
                push_node_symbol(symbols, node, src, name, SymbolKind::Struct, is_pub);
            }
        }
        "enum_item" => {
            if let Some(name) = child_text(node, "name", src) {
                push_node_symbol(symbols, node, src, name, SymbolKind::Enum, is_pub);
            }
        }
        "trait_item" => {
            if let Some(name) = child_text(node, "name", src) {
                push_node_symbol(symbols, node, src, name, SymbolKind::Trait, is_pub);
            }
        }
        "type_item" => {
            if let Some(name) = child_text(node, "name", src) {
                push_node_symbol(symbols, node, src, name, SymbolKind::TypeAlias, is_pub);
            }
        }
        "mod_item" => {
            if let Some(name) = child_text(node, "name", src) {
                push_node_symbol(symbols, node, src, name, SymbolKind::Module, is_pub);
            }
        }
        "const_item" | "static_item" => {
            if let Some(name) = child_text(node, "name", src) {
                push_node_symbol(symbols, node, src, name, SymbolKind::Const, is_pub);
            }
        }
        "impl_item" => {
            if let Some(ty) = node.child_by_field_name("type") {
                let raw_ty = node_text(ty, src).trim();
                let name = raw_ty
                    .split('<')
                    .next()
                    .unwrap_or(raw_ty)
                    .rsplit("::")
                    .next()
                    .unwrap_or(raw_ty)
                    .trim()
                    .to_owned();
                if !name.is_empty() {
                    push_node_symbol(symbols, node, src, name, SymbolKind::Impl, true);
                }
            }
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if !matches!(child.kind(), "string_literal" | "raw_string_literal") {
            visit_rust(child, src, symbols, imports);
        }
    }
}

fn visit_ts(
    node: Node<'_>,
    src: &str,
    exported_ctx: bool,
    symbols: &mut Vec<SymbolInfo>,
    imports: &mut Vec<String>,
) {
    let kind_str = node.kind();
    let is_export_stmt = kind_str == "export_statement";
    let is_pub = exported_ctx || is_export_stmt;

    match kind_str {
        "import_statement" => {
            if let Some(source) = node.child_by_field_name("source") {
                let cleaned = node_text(source, src)
                    .trim()
                    .trim_matches(|c| c == '"' || c == '\'')
                    .to_owned();
                if !cleaned.is_empty() {
                    imports.push(cleaned);
                }
            }
            return;
        }
        "function_declaration" | "generator_function_declaration" => {
            if let Some(name) = child_text(node, "name", src) {
                push_node_symbol(symbols, node, src, name, SymbolKind::Function, is_pub);
            }
        }
        "class_declaration" => {
            if let Some(name) = child_text(node, "name", src) {
                push_node_symbol(symbols, node, src, name, SymbolKind::Class, is_pub);
            }
        }
        "interface_declaration" => {
            if let Some(name) = child_text(node, "name", src) {
                push_node_symbol(symbols, node, src, name, SymbolKind::Interface, is_pub);
            }
        }
        "type_alias_declaration" => {
            if let Some(name) = child_text(node, "name", src) {
                push_node_symbol(symbols, node, src, name, SymbolKind::TypeAlias, is_pub);
            }
        }
        "enum_declaration" => {
            if let Some(name) = child_text(node, "name", src) {
                push_node_symbol(symbols, node, src, name, SymbolKind::Enum, is_pub);
            }
        }
        "lexical_declaration" if is_pub => {
            let mut cur = node.walk();
            for child in node.children(&mut cur) {
                if child.kind() == "variable_declarator"
                    && let Some(name) = child_text(child, "name", src)
                {
                    let is_fn = child.child_by_field_name("value").is_some_and(|v| {
                        matches!(v.kind(), "arrow_function" | "function_expression")
                    });
                    let sym_kind = if is_fn {
                        SymbolKind::Function
                    } else {
                        SymbolKind::Const
                    };
                    push_node_symbol(symbols, node, src, name, sym_kind, true);
                }
            }
            return;
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if !matches!(child.kind(), "string" | "template_string") {
            visit_ts(child, src, is_pub, symbols, imports);
        }
    }
}

fn visit_python(
    node: Node<'_>,
    src: &str,
    symbols: &mut Vec<SymbolInfo>,
    imports: &mut Vec<String>,
) {
    match node.kind() {
        "import_statement" => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if matches!(child.kind(), "dotted_name" | "aliased_import") {
                    let imp = node_text(child, src).trim().to_owned();
                    if !imp.is_empty() {
                        imports.push(imp);
                    }
                }
            }
            return;
        }
        "import_from_statement" => {
            if let Some(mod_name) = node.child_by_field_name("module_name") {
                let imp = node_text(mod_name, src).trim().to_owned();
                if !imp.is_empty() {
                    imports.push(imp);
                }
            }
            return;
        }
        "function_definition" => {
            if let Some(name) = child_text(node, "name", src) {
                let is_pub = !name.starts_with('_');
                push_node_symbol(symbols, node, src, name, SymbolKind::Function, is_pub);
            }
        }
        "class_definition" => {
            if let Some(name) = child_text(node, "name", src) {
                let is_pub = !name.starts_with('_');
                push_node_symbol(symbols, node, src, name, SymbolKind::Class, is_pub);
            }
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() != "string" {
            visit_python(child, src, symbols, imports);
        }
    }
}

fn visit_go(node: Node<'_>, src: &str, symbols: &mut Vec<SymbolInfo>, imports: &mut Vec<String>) {
    match node.kind() {
        "import_spec" => {
            if let Some(path_node) = node.child_by_field_name("path") {
                let cleaned = node_text(path_node, src)
                    .trim()
                    .trim_matches(|c| c == '"' || c == '`')
                    .to_owned();
                if !cleaned.is_empty() {
                    imports.push(cleaned);
                }
            }
            return;
        }
        "function_declaration" | "method_declaration" => {
            if let Some(name) = child_text(node, "name", src) {
                let is_pub = name.chars().next().is_some_and(char::is_uppercase);
                push_node_symbol(symbols, node, src, name, SymbolKind::Function, is_pub);
            }
        }
        "type_spec" => {
            if let Some(name) = child_text(node, "name", src) {
                let sym_kind = match node.child_by_field_name("type").map(|t| t.kind()) {
                    Some("struct_type") => SymbolKind::Struct,
                    Some("interface_type") => SymbolKind::Interface,
                    _ => SymbolKind::TypeAlias,
                };
                let is_pub = name.chars().next().is_some_and(char::is_uppercase);
                push_node_symbol(symbols, node, src, name, sym_kind, is_pub);
            }
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        visit_go(child, src, symbols, imports);
    }
}

fn visit_java(node: Node<'_>, src: &str, symbols: &mut Vec<SymbolInfo>, imports: &mut Vec<String>) {
    let is_pub = has_child_kind(node, "modifiers") && node_text(node, src).contains("public ");
    match node.kind() {
        "import_declaration" => {
            let txt = node_text(node, src)
                .trim_start_matches("import ")
                .trim_end_matches(';')
                .trim()
                .to_owned();
            if !txt.is_empty() {
                imports.push(txt);
            }
            return;
        }
        "class_declaration" => {
            if let Some(name) = child_text(node, "name", src) {
                push_node_symbol(symbols, node, src, name, SymbolKind::Class, is_pub);
            }
        }
        "interface_declaration" => {
            if let Some(name) = child_text(node, "name", src) {
                push_node_symbol(symbols, node, src, name, SymbolKind::Interface, is_pub);
            }
        }
        "enum_declaration" => {
            if let Some(name) = child_text(node, "name", src) {
                push_node_symbol(symbols, node, src, name, SymbolKind::Enum, is_pub);
            }
        }
        "record_declaration" => {
            if let Some(name) = child_text(node, "name", src) {
                push_node_symbol(symbols, node, src, name, SymbolKind::Struct, is_pub);
            }
        }
        "method_declaration" => {
            if let Some(name) = child_text(node, "name", src) {
                push_node_symbol(symbols, node, src, name, SymbolKind::Function, is_pub);
            }
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        visit_java(child, src, symbols, imports);
    }
}

/// Syntax categories used by source previews, independent of a terminal theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenKind {
    Comment,
    String,
    Number,
    Type,
    Keyword,
}

/// Non-overlapping source ranges for a fenced snippet. Unsupported languages stay plain.
pub fn syntax_tokens(language: &str, source: &str) -> Vec<(std::ops::Range<usize>, TokenKind)> {
    let language = language.to_ascii_lowercase();
    let label = match language.as_str() {
        "rs" => "rust",
        "js" | "jsx" => "javascript",
        "ts" | "tsx" => "typescript",
        "py" => "python",
        other => other,
    };
    let Some(grammar) = ts_language_for_path(&format!("snippet.{language}"), label) else {
        return vec![];
    };
    let mut parser = Parser::new();
    if parser.set_language(&grammar).is_err() {
        return vec![];
    }
    let Some(tree) = parser.parse(source, None) else {
        return vec![];
    };
    let mut cursor = tree.walk();
    let mut result = Vec::new();
    loop {
        let node = cursor.node();
        let kind = match node.kind() {
            "comment" | "line_comment" | "block_comment" => Some(TokenKind::Comment),
            "string"
            | "string_literal"
            | "interpreted_string_literal"
            | "raw_string_literal"
            | "char_literal"
            | "template_string" => Some(TokenKind::String),
            "integer"
            | "integer_literal"
            | "float"
            | "float_literal"
            | "int_literal"
            | "decimal_integer_literal"
            | "number"
            | "true"
            | "false"
            | "null"
            | "None" => Some(TokenKind::Number),
            "type_identifier" | "primitive_type" | "predefined_type" | "builtin_type" => {
                Some(TokenKind::Type)
            }
            word if !node.is_named() && word.starts_with(char::is_alphabetic) => {
                Some(TokenKind::Keyword)
            }
            _ => None,
        };
        if let Some(kind) = kind {
            result.push((node.byte_range(), kind));
        } else if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return result;
            }
        }
    }
}

#[cfg(test)]
mod syntax_tests {
    use super::*;

    #[test]
    fn symbol_signatures_keep_nested_source_indentation() {
        let file =
            extract_file_symbols("sample.py", "class Reader:\n\tdef read(self):\n\t\tpass\n");
        assert_eq!(file.symbols[1].signature, "\tdef read(self):");
        let file = extract_file_symbols("sample.rs", "mod inner { pub fn run() {} }");
        assert_eq!(file.symbols[1].signature, "pub fn run() {}");
    }

    #[test]
    fn check_syntax_reports_the_first_error_and_skips_unknown_languages() {
        assert_eq!(check_syntax("a.rs", "fn a() {}\n"), SyntaxCheck::Valid);
        assert_eq!(
            check_syntax("a.py", "def f():\n    return 1\n"),
            SyntaxCheck::Valid
        );
        assert!(matches!(
            check_syntax("a.rs", "fn a( {\n"),
            SyntaxCheck::Invalid { line: 1, .. }
        ));
        assert!(matches!(
            check_syntax("a.go", "package main\nfunc main( {\n"),
            SyntaxCheck::Invalid { .. }
        ));
        assert_eq!(check_syntax("README.md", "# hi"), SyntaxCheck::Unsupported);
    }
}
