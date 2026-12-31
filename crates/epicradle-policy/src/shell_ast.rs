//! Real POSIX/Bash shell AST risk analyzer powered by `brush-parser` for defense-in-depth authorization.

use std::io::Cursor;

use brush_parser::ast::{
    AndOr, AndOrList, Assignment, AssignmentName, AssignmentValue, Command,
    CommandPrefixOrSuffixItem, CompoundCommand, CompoundList, ExtendedTestExpr, FunctionDefinition,
    IoFileRedirectKind, IoFileRedirectTarget, IoRedirect, Pipeline, ProcessSubstitutionKind,
    Program, RedirectList, SeparatorOperator, SimpleCommand,
};
use brush_parser::word::{WordPiece, WordPieceWithSource};
use brush_parser::{Parser, ParserOptions, word as brush_word};
use epicradle_types::RiskLevel;
use serde::{Deserialize, Serialize};

use crate::shell_tables::{
    DELETE_WORD_CLIS, DESTRUCTIVE_SUBCOMMANDS, DESTRUCTIVE_TOOLS, EVAL_TOOLS, INTERPRETER_TOOLS,
    MAX_COMMAND_BYTES, MAX_NESTING_DEPTH, NETWORK_SUBCOMMANDS, NETWORK_TOOLS, OPAQUE_WRAPPER_TOOLS,
    POSIX_SHELL_TOOLS, SHELL_KEYWORDS, TRANSPARENT_PREFIXES, canonical_binary, is_benign_env,
    is_code_exec_env,
};

const MAX_SUBSHELL_DEPTH: u8 = 8;

/// Structural risk breakdown of a shell command string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellRiskReport {
    /// Leading command binaries detected across pipeline/chain segments.
    pub commands: Vec<String>,
    /// Contains `|`.
    pub has_pipe: bool,
    /// Contains `;`, `&`, `&&`, `||`, or multi-command newlines.
    pub has_chain: bool,
    /// Contains output/duplex redirection (`>`, `>>`, `&>`, `>(...)`).
    pub has_redirection: bool,
    /// Contains subshell, command substitution (`$(...)` / backticks), process substitution, or coprocess.
    pub has_subshell: bool,
    /// Invokes a network transfer/socket utility.
    pub has_network_tool: bool,
    /// Invokes a destructive or privilege-escalating binary.
    pub has_destructive_tool: bool,
    /// Invokes dynamic inline code evaluation (`eval`, `python -c`, `node -e`, `sh -c`, heredoc-to-shell, `xargs`, `find -exec`, dynamic command name).
    pub has_dynamic_eval: bool,
    /// Synthesized risk classification.
    pub risk: RiskLevel,
    /// The source text of words that are the search pattern of `grep` or `rg`, not file names,
    /// so a regex such as `'a.*b'` is not read as a glob that could name `.env`. Only filled in
    /// when every option of that command is known and the word expands to itself.
    #[serde(default)]
    pub search_patterns: Vec<String>,
}

impl Default for ShellRiskReport {
    fn default() -> Self {
        Self {
            commands: Vec::new(),
            has_pipe: false,
            has_chain: false,
            has_redirection: false,
            has_subshell: false,
            has_network_tool: false,
            has_destructive_tool: false,
            has_dynamic_eval: false,
            risk: RiskLevel::Medium,
            search_patterns: Vec::new(),
        }
    }
}

/// Parses and analyzes a shell command string into structured risk signals for Cedar evaluation.
///
/// The analyzer fails closed: input it cannot fully understand (parse errors, oversize input,
/// excessive nesting, obfuscated command words) sets `has_dynamic_eval`, so it is never treated
/// as safe.
pub fn analyze_shell_command(cmd: &str) -> ShellRiskReport {
    let mut report = ShellRiskReport::default();
    if exceeds_parse_bounds(cmd) {
        report.has_dynamic_eval = true;
        fallback_token_scan(cmd, &mut report);
    } else {
        analyze_into(cmd, &mut report, 0);
    }

    if report.has_network_tool
        || report.has_destructive_tool
        || report.has_dynamic_eval
        || report.has_subshell
    {
        report.risk = RiskLevel::High;
    }
    report
}

/// Returns `true` when `cmd` is too large or too deeply nested to hand to the parser.
fn exceeds_parse_bounds(cmd: &str) -> bool {
    if cmd.len() > MAX_COMMAND_BYTES {
        return true;
    }
    let mut depth = 0usize;
    let mut backticks = 0usize;
    for c in cmd.chars() {
        match c {
            '(' | '{' => {
                depth += 1;
                if depth > MAX_NESTING_DEPTH {
                    return true;
                }
            }
            ')' | '}' => depth = depth.saturating_sub(1),
            '`' => {
                backticks += 1;
                if backticks > MAX_NESTING_DEPTH * 2 {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn analyze_into(cmd: &str, report: &mut ShellRiskReport, depth: u8) {
    if cmd.trim().is_empty() {
        return;
    }
    if depth > MAX_SUBSHELL_DEPTH {
        report.has_dynamic_eval = true;
        return;
    }
    let opts = ParserOptions::default();
    let mut parser = Parser::new(Cursor::new(cmd), &opts);
    if let Ok(program) = parser.parse_program() {
        walk_program(&program, &opts, report, depth);
    } else {
        // Fail safe on malformed or intentionally obfuscated shell syntax.
        report.has_dynamic_eval = true;
        fallback_token_scan(cmd, report);
    }
}

fn walk_program(program: &Program, opts: &ParserOptions, report: &mut ShellRiskReport, depth: u8) {
    if program.complete_commands.len() > 1 {
        report.has_chain = true;
    }
    for cl in &program.complete_commands {
        walk_compound_list(cl, opts, report, depth);
    }
}

fn walk_compound_list(
    list: &CompoundList,
    opts: &ParserOptions,
    report: &mut ShellRiskReport,
    depth: u8,
) {
    if list.0.len() > 1 {
        report.has_chain = true;
    }
    for (idx, item) in list.0.iter().enumerate() {
        let trailing_async_or_mid_sep =
            idx + 1 < list.0.len() || matches!(item.1, SeparatorOperator::Async);
        if trailing_async_or_mid_sep {
            report.has_chain = true;
        }
        walk_and_or(&item.0, opts, report, depth);
    }
}

fn walk_and_or(and_or: &AndOrList, opts: &ParserOptions, report: &mut ShellRiskReport, depth: u8) {
    if !and_or.additional.is_empty() {
        report.has_chain = true;
    }
    walk_pipeline(&and_or.first, opts, report, depth);
    for extra in &and_or.additional {
        match extra {
            AndOr::And(p) | AndOr::Or(p) => walk_pipeline(p, opts, report, depth),
        }
    }
}

fn walk_pipeline(
    pipeline: &Pipeline,
    opts: &ParserOptions,
    report: &mut ShellRiskReport,
    depth: u8,
) {
    if pipeline.seq.len() > 1 {
        report.has_pipe = true;
    }
    for (idx, cmd) in pipeline.seq.iter().enumerate() {
        walk_command(cmd, idx > 0, opts, report, depth);
    }
}

fn walk_command(
    cmd: &Command,
    piped_into: bool,
    opts: &ParserOptions,
    report: &mut ShellRiskReport,
    depth: u8,
) {
    match cmd {
        Command::Simple(simple) => walk_simple(simple, piped_into, opts, report, depth),
        Command::Compound(compound, redirects) => {
            if let Some(rl) = redirects {
                walk_redirect_list(rl, opts, report, depth);
            }
            walk_compound_command(compound, opts, report, depth);
        }
        Command::Function(FunctionDefinition { body, .. }) => {
            if let Some(rl) = &body.1 {
                walk_redirect_list(rl, opts, report, depth);
            }
            walk_compound_command(&body.0, opts, report, depth);
        }
    }
}

fn walk_compound_command(
    compound: &CompoundCommand,
    opts: &ParserOptions,
    report: &mut ShellRiskReport,
    depth: u8,
) {
    match compound {
        CompoundCommand::Subshell(sub) => {
            report.has_subshell = true;
            walk_compound_list(&sub.list, opts, report, depth);
        }
        CompoundCommand::BraceGroup(bg) => {
            walk_compound_list(&bg.list, opts, report, depth);
        }
        CompoundCommand::IfClause(ic) => {
            walk_compound_list(&ic.condition, opts, report, depth);
            walk_compound_list(&ic.then, opts, report, depth);
            if let Some(elses) = &ic.elses {
                for el in elses {
                    if let Some(cond) = &el.condition {
                        walk_compound_list(cond, opts, report, depth);
                    }
                    walk_compound_list(&el.body, opts, report, depth);
                }
            }
        }
        CompoundCommand::WhileClause(wc) | CompoundCommand::UntilClause(wc) => {
            walk_compound_list(&wc.0, opts, report, depth);
            walk_compound_list(&wc.1.list, opts, report, depth);
        }
        CompoundCommand::ForClause(fc) => {
            if let Some(vals) = &fc.values {
                for w in vals {
                    inspect_word(&w.value, false, opts, report, depth);
                }
            }
            walk_compound_list(&fc.body.list, opts, report, depth);
        }
        CompoundCommand::ArithmeticForClause(afc) => {
            for expr in [&afc.initializer, &afc.condition, &afc.updater]
                .into_iter()
                .flatten()
            {
                inspect_word(&expr.value, false, opts, report, depth);
            }
            walk_compound_list(&afc.body.list, opts, report, depth);
        }
        CompoundCommand::CaseClause(cc) => {
            inspect_word(&cc.value.value, false, opts, report, depth);
            for item in &cc.cases {
                for pat in &item.patterns {
                    inspect_word(&pat.value, false, opts, report, depth);
                }
                if let Some(body) = &item.cmd {
                    walk_compound_list(body, opts, report, depth);
                }
            }
        }
        CompoundCommand::Coprocess(cp) => {
            report.has_subshell = true;
            walk_command(&cp.body, false, opts, report, depth);
        }
        CompoundCommand::Arithmetic(arith) => {
            inspect_word(&arith.expr.value, false, opts, report, depth);
        }
        CompoundCommand::ExtendedTest(test) => {
            walk_extended_test(&test.expr, opts, report, depth);
        }
    }
}

fn walk_extended_test(
    expr: &ExtendedTestExpr,
    opts: &ParserOptions,
    report: &mut ShellRiskReport,
    depth: u8,
) {
    match expr {
        ExtendedTestExpr::And(a, b) | ExtendedTestExpr::Or(a, b) => {
            walk_extended_test(a, opts, report, depth);
            walk_extended_test(b, opts, report, depth);
        }
        ExtendedTestExpr::Not(e) | ExtendedTestExpr::Parenthesized(e) => {
            walk_extended_test(e, opts, report, depth);
        }
        ExtendedTestExpr::UnaryTest(_, w) => {
            inspect_word(&w.value, false, opts, report, depth);
        }
        ExtendedTestExpr::BinaryTest(_, a, b) => {
            inspect_word(&a.value, false, opts, report, depth);
            inspect_word(&b.value, false, opts, report, depth);
        }
    }
}

fn walk_redirect_list(
    redirects: &RedirectList,
    opts: &ParserOptions,
    report: &mut ShellRiskReport,
    depth: u8,
) {
    for r in &redirects.0 {
        walk_redirect(r, opts, report, depth);
    }
}

fn walk_redirect(r: &IoRedirect, opts: &ParserOptions, report: &mut ShellRiskReport, depth: u8) {
    match r {
        IoRedirect::File(_, kind, target) => {
            if !matches!(
                kind,
                IoFileRedirectKind::Read | IoFileRedirectKind::DuplicateInput
            ) {
                report.has_redirection = true;
            }
            match target {
                IoFileRedirectTarget::Filename(w) | IoFileRedirectTarget::Duplicate(w) => {
                    inspect_word(&w.value, false, opts, report, depth);
                }
                IoFileRedirectTarget::ProcessSubstitution(proc_kind, subshell) => {
                    report.has_subshell = true;
                    if matches!(proc_kind, ProcessSubstitutionKind::Write) {
                        report.has_redirection = true;
                    }
                    walk_compound_list(&subshell.list, opts, report, depth);
                }
                IoFileRedirectTarget::Fd(_) => {}
            }
        }
        IoRedirect::OutputAndError(w, _) => {
            report.has_redirection = true;
            inspect_word(&w.value, false, opts, report, depth);
        }
        IoRedirect::HereDocument(_, hd) => {
            if hd.requires_expansion {
                inspect_word(&hd.doc.value, false, opts, report, depth);
            }
        }
        IoRedirect::HereString(_, w) => {
            inspect_word(&w.value, false, opts, report, depth);
        }
    }
}

fn walk_simple(
    simple: &SimpleCommand,
    piped_into: bool,
    opts: &ParserOptions,
    report: &mut ShellRiskReport,
    depth: u8,
) {
    let mut heredocs: Vec<String> = Vec::new();
    let mut has_herestring = false;
    let mut raw_tokens: Vec<(String, bool)> = Vec::new();
    // The source text of each token, in the same order (`None` for an assignment word).
    let mut source_words: Vec<Option<&str>> = Vec::new();

    if let Some(prefix) = &simple.prefix {
        for item in &prefix.0 {
            walk_prefix_or_suffix(
                item,
                opts,
                report,
                depth,
                &mut heredocs,
                &mut has_herestring,
                None,
            );
        }
    }

    if let Some(cmd_word) = &simple.word_or_name {
        let (decoded, is_dynamic) = inspect_word(&cmd_word.value, true, opts, report, depth);
        raw_tokens.push((decoded, is_dynamic));
        source_words.push(Some(&cmd_word.value));
    }

    if let Some(suffix) = &simple.suffix {
        for item in &suffix.0 {
            match item {
                CommandPrefixOrSuffixItem::Word(w) => source_words.push(Some(&w.value)),
                CommandPrefixOrSuffixItem::AssignmentWord(..) => source_words.push(None),
                _ => {}
            }
            walk_prefix_or_suffix(
                item,
                opts,
                report,
                depth,
                &mut heredocs,
                &mut has_herestring,
                Some(&mut raw_tokens),
            );
        }
    }

    if raw_tokens.is_empty() {
        return;
    }

    let words_only: Vec<String> = raw_tokens.iter().map(|(w, _)| w.clone()).collect();
    let mut opaque_wrapper = false;
    let idx = skip_transparent_prefixes(&words_only, &mut opaque_wrapper);
    if opaque_wrapper {
        report.has_dynamic_eval = true;
    }
    let Some((raw_bin, bin_dynamic)) = raw_tokens.get(idx) else {
        return;
    };
    if *bin_dynamic {
        report.has_dynamic_eval = true;
    }

    let bin_lower = binary_name(raw_bin);
    if !bin_lower.is_empty() {
        report.commands.push(bin_lower.clone());
        classify_binary(&bin_lower, report);
    }

    let rest = &words_only[idx + 1..];
    classify_invoked_args(&bin_lower, rest, piped_into, report);

    let canonical = canonical_binary(&bin_lower);
    // Only when every argument reaches the program as written: a `$X` or a glob could add an
    // `-e`, and then the word taken for the pattern would be a file name.
    if source_words.len() == raw_tokens.len()
        && source_words[idx + 1..]
            .iter()
            .all(|w| w.is_some_and(|s| expands_to_itself(s, opts)))
    {
        for pos in search_pattern_positions(canonical, rest) {
            if let Some(Some(source)) = source_words.get(idx + 1 + pos) {
                report.search_patterns.push((*source).to_owned());
            }
        }
    }
    if (has_herestring || !heredocs.is_empty()) && INTERPRETER_TOOLS.contains(&canonical) {
        report.has_dynamic_eval = true;
    }
    if POSIX_SHELL_TOOLS.contains(&canonical) {
        for doc in heredocs {
            analyze_into(&doc, report, depth + 1);
        }
    }
}

fn walk_prefix_or_suffix(
    item: &CommandPrefixOrSuffixItem,
    opts: &ParserOptions,
    report: &mut ShellRiskReport,
    depth: u8,
    heredocs: &mut Vec<String>,
    has_herestring: &mut bool,
    tokens_out: Option<&mut Vec<(String, bool)>>,
) {
    match item {
        CommandPrefixOrSuffixItem::IoRedirect(r) => {
            match r {
                IoRedirect::HereDocument(_, hd) => heredocs.push(hd.doc.value.clone()),
                IoRedirect::HereString(_, _) => *has_herestring = true,
                _ => {}
            }
            walk_redirect(r, opts, report, depth);
        }
        CommandPrefixOrSuffixItem::Word(w) => {
            let is_cmd_pos = tokens_out.as_ref().is_some_and(|v| v.is_empty());
            let (decoded, is_dynamic) = inspect_word(&w.value, is_cmd_pos, opts, report, depth);
            if let Some(out) = tokens_out {
                out.push((decoded, is_dynamic));
            }
        }
        CommandPrefixOrSuffixItem::AssignmentWord(assignment, w) => {
            let name = match &assignment.name {
                AssignmentName::VariableName(n) | AssignmentName::ArrayElementName(n, _) => n,
            };
            if is_code_exec_env(name) {
                report.has_dynamic_eval = true;
            }
            let (decoded, _) = inspect_word(&w.value, false, opts, report, depth);
            if let Some(out) = tokens_out {
                out.push((decoded, false));
            }
        }
        CommandPrefixOrSuffixItem::ProcessSubstitution(proc_kind, subshell) => {
            report.has_subshell = true;
            if matches!(proc_kind, ProcessSubstitutionKind::Write) {
                report.has_redirection = true;
            }
            walk_compound_list(&subshell.list, opts, report, depth);
        }
    }
}

/// Unquotes a word via `brush_parser::word::parse` and inspects embedded command substitutions.
/// Returns `(unquoted_text, has_dynamic_command_expansion)`.
fn inspect_word(
    raw: &str,
    command_position: bool,
    opts: &ParserOptions,
    report: &mut ShellRiskReport,
    depth: u8,
) -> (String, bool) {
    let Ok(pieces) = brush_word::parse(raw, opts) else {
        if command_position {
            report.has_dynamic_eval = true;
        }
        return (raw.to_owned(), command_position);
    };
    let mut buf = String::with_capacity(raw.len());
    let mut dynamic_cmd = false;
    walk_word_pieces(
        &pieces,
        command_position,
        report,
        depth,
        &mut buf,
        &mut dynamic_cmd,
    );
    (buf, dynamic_cmd)
}

fn walk_word_pieces(
    pieces: &[WordPieceWithSource],
    command_position: bool,
    report: &mut ShellRiskReport,
    depth: u8,
    out: &mut String,
    dynamic_cmd: &mut bool,
) {
    for wp in pieces {
        match &wp.piece {
            WordPiece::Text(t) => {
                if command_position && t != "[" && t.contains(['*', '?', '[', '{']) {
                    // Globs and brace expansion choose the command at run time.
                    *dynamic_cmd = true;
                }
                out.push_str(t);
            }
            WordPiece::SingleQuotedText(t) | WordPiece::EscapeSequence(t) => {
                out.push_str(t);
            }
            WordPiece::AnsiCQuotedText(t) => {
                out.push_str(&decode_ansi_c_escapes(t));
            }
            WordPiece::DoubleQuotedSequence(inner)
            | WordPiece::GettextDoubleQuotedSequence(inner) => {
                walk_word_pieces(inner, command_position, report, depth, out, dynamic_cmd);
            }
            WordPiece::CommandSubstitution(sub_cmd)
            | WordPiece::BackquotedCommandSubstitution(sub_cmd) => {
                report.has_subshell = true;
                if command_position {
                    *dynamic_cmd = true;
                }
                analyze_into(sub_cmd, report, depth + 1);
            }
            WordPiece::ParameterExpansion(_) => {
                if command_position {
                    *dynamic_cmd = true;
                }
                out.push_str("$VAR");
            }
            WordPiece::TildeExpansion(_) => {
                out.push('~');
            }
            WordPiece::ArithmeticExpression(_) => {
                if command_position {
                    *dynamic_cmd = true;
                }
            }
        }
    }
}

fn decode_ansi_c_escapes(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '\\' || i + 1 >= chars.len() {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let esc = chars[i + 1];
        i += 2;
        match esc {
            'a' => out.push('\u{7}'),
            'b' => out.push('\u{8}'),
            'e' | 'E' => out.push('\u{1b}'),
            'f' => out.push('\u{c}'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'v' => out.push('\u{b}'),
            '0'..='7' => {
                let mut val = esc.to_digit(8).unwrap_or(0);
                let mut taken = 1;
                while taken < 3
                    && let Some(d) = chars.get(i).and_then(|c| c.to_digit(8))
                {
                    val = val * 8 + d;
                    i += 1;
                    taken += 1;
                }
                out.push(char::from((val & 0xff) as u8));
            }
            'x' | 'u' | 'U' => {
                let max = match esc {
                    'x' => 2,
                    'u' => 4,
                    _ => 8,
                };
                let mut val = 0u32;
                let mut taken = 0;
                while taken < max
                    && let Some(d) = chars.get(i).and_then(|c| c.to_digit(16))
                {
                    val = val.saturating_mul(16).saturating_add(d);
                    i += 1;
                    taken += 1;
                }
                if taken == 0 {
                    out.push('\\');
                    out.push(esc);
                } else if esc == 'x' {
                    out.push(char::from((val & 0xff) as u8));
                } else {
                    out.push(char::from_u32(val).unwrap_or('\u{fffd}'));
                }
            }
            'c' => {
                if let Some(c) = chars.get(i) {
                    out.push(char::from((*c as u32 & 0x1f) as u8));
                    i += 1;
                }
            }
            '\\' | '\'' | '"' | '?' => out.push(esc),
            other => {
                out.push('\\');
                out.push(other);
            }
        }
    }
    out
}

fn fallback_token_scan(cmd: &str, report: &mut ShellRiskReport) {
    if cmd.contains("$(") || cmd.contains('`') || cmd.contains("<(") || cmd.contains(">(") {
        report.has_subshell = true;
    }
    if cmd.contains('>') {
        report.has_redirection = true;
    }
    if cmd.contains('|') {
        report.has_pipe = true;
    }
    if cmd.contains(';') || cmd.contains("&&") || cmd.contains("||") {
        report.has_chain = true;
    }
    for tok in cmd.split(|c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | ')')) {
        let cleaned = tok.trim_matches(|c| c == '\'' || c == '"');
        if !cleaned.is_empty() {
            let bin = binary_name(cleaned);
            classify_binary(&bin, report);
        }
    }
}

fn binary_name(raw: &str) -> String {
    raw.rsplit('/').next().unwrap_or(raw).to_ascii_lowercase()
}

fn classify_binary(bin_lower: &str, report: &mut ShellRiskReport) {
    if NETWORK_TOOLS.contains(&bin_lower) {
        report.has_network_tool = true;
    }
    if DESTRUCTIVE_TOOLS.contains(&bin_lower) {
        report.has_destructive_tool = true;
    }
    if EVAL_TOOLS.contains(&bin_lower) || OPAQUE_WRAPPER_TOOLS.contains(&bin_lower) {
        report.has_dynamic_eval = true;
    }
}

fn has_short_flag(args_lower: &[String], flag: char) -> bool {
    args_lower
        .iter()
        .any(|a| a.starts_with('-') && !a.starts_with("--") && a.chars().skip(1).any(|c| c == flag))
}

/// Finds the subcommand of `git`, skipping global options and their values.
fn git_subcommand(args: &[String]) -> Option<&str> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if matches!(
            arg.as_str(),
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--exec-path"
        ) {
            iter.next();
            continue;
        }
        if arg.starts_with('-') {
            continue;
        }
        return Some(arg.as_str());
    }
    None
}

fn subcommand_listed(table: &[(&str, &[&str])], bin: &str, args_lower: &[String]) -> bool {
    let Some((_, subs)) = table.iter().find(|(b, _)| *b == bin) else {
        return false;
    };
    if bin == "git" {
        return git_subcommand(args_lower).is_some_and(|s| subs.contains(&s));
    }
    args_lower
        .iter()
        .take_while(|a| a.as_str() != "--")
        .any(|a| subs.contains(&a.as_str()))
}

fn is_delete_word(arg: &str) -> bool {
    matches!(arg, "delete" | "rm" | "remove" | "destroy" | "purge")
        || arg.starts_with("delete-")
        || arg.starts_with("terminate")
        || arg.starts_with("remove-")
}

fn classify_invoked_args(
    bin_lower: &str,
    args: &[String],
    piped_into: bool,
    report: &mut ShellRiskReport,
) {
    let args_lower: Vec<String> = args.iter().map(|a| a.to_ascii_lowercase()).collect();
    let bin = canonical_binary(bin_lower);
    if piped_into
        && INTERPRETER_TOOLS.contains(&bin)
        && args_lower.iter().all(|a| a == "-" || a.starts_with('-'))
    {
        report.has_dynamic_eval = true;
    }
    if subcommand_listed(NETWORK_SUBCOMMANDS, bin, &args_lower) {
        report.has_network_tool = true;
    }
    if subcommand_listed(DESTRUCTIVE_SUBCOMMANDS, bin, &args_lower)
        || (DELETE_WORD_CLIS.contains(&bin) && args_lower.iter().any(|a| is_delete_word(a)))
    {
        report.has_destructive_tool = true;
    }
    match bin {
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish" | "csh" | "tcsh" | "python" | "python2"
        | "python3" | "pwsh" => {
            if has_short_flag(&args_lower, 'c') || args_lower.iter().any(|a| a == "--command") {
                report.has_dynamic_eval = true;
            }
        }
        "node" | "nodejs" | "perl" | "ruby" | "lua" => {
            if has_short_flag(&args_lower, 'e')
                || (matches!(bin, "node" | "nodejs") && has_short_flag(&args_lower, 'p'))
                || args_lower.iter().any(|a| a == "--eval" || a == "--print")
            {
                report.has_dynamic_eval = true;
            }
        }
        "deno" => {
            if args_lower.iter().any(|a| a == "eval" || a == "repl") {
                report.has_dynamic_eval = true;
            }
        }
        "php" => {
            if has_short_flag(&args_lower, 'r') {
                report.has_dynamic_eval = true;
            }
        }
        "git" => {
            // `git -c alias.x=!cmd`, `core.sshCommand`, `core.pager` and similar run commands.
            if args.iter().take(8).any(|a| a == "-c") {
                report.has_dynamic_eval = true;
            }
            if git_subcommand(&args_lower) == Some("push")
                && args_lower.iter().any(|a| {
                    a == "-f"
                        || a == "--force"
                        || a.starts_with("--force-")
                        || a == "--delete"
                        || a == "-d"
                        || a.starts_with('+')
                })
            {
                report.has_destructive_tool = true;
            }
            if git_subcommand(&args_lower) == Some("branch")
                && args_lower
                    .iter()
                    .any(|a| a == "-D" || a == "-d" || a == "--delete")
            {
                report.has_destructive_tool = true;
            }
            if git_subcommand(&args_lower) == Some("stash")
                && args_lower.iter().any(|a| a == "drop" || a == "clear")
            {
                report.has_destructive_tool = true;
            }
            if git_subcommand(&args_lower) == Some("checkout")
                && args_lower
                    .iter()
                    .any(|a| a == "--" || a == "-f" || a == "--force")
            {
                report.has_destructive_tool = true;
            }
        }
        "rsync" => {
            if args_lower
                .iter()
                .any(|a| a.starts_with("--delete") || a == "--remove-source-files")
            {
                report.has_destructive_tool = true;
            }
        }
        "xargs" => {
            report.has_dynamic_eval = true;
            for tok in args {
                if !tok.starts_with('-') {
                    let sub_bin = binary_name(tok);
                    classify_binary(&sub_bin, report);
                    break;
                }
            }
        }
        "find" => {
            for (pos, tok) in args_lower.iter().enumerate() {
                if tok == "-delete" {
                    report.has_destructive_tool = true;
                }
                if matches!(tok.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
                    report.has_dynamic_eval = true;
                    if let Some(exec_bin) = args.get(pos + 1) {
                        classify_binary(&binary_name(exec_bin), report);
                    }
                }
            }
        }
        "awk" | "gawk" | "mawk" | "nawk" if args_lower.iter().any(|a| a.contains("system(")) => {
            report.has_dynamic_eval = true;
        }
        _ => {}
    }
}

/// Skips `env`, `nice` and similar wrappers plus `NAME=value` words, returning the index of the
/// real command word. Sets `opaque` when a wrapper hides what runs (`env -S`, code-loading
/// environment variables).
fn skip_transparent_prefixes(tokens: &[String], opaque: &mut bool) -> usize {
    let mut idx = 0usize;
    loop {
        if let Some(tok) = tokens.get(idx)
            && (is_env_assignment(tok)
                || SHELL_KEYWORDS.contains(&tok.to_ascii_lowercase().as_str()))
        {
            if let Some((name, _)) = tok.split_once('=')
                && is_code_exec_env(name)
            {
                *opaque = true;
            }
            idx += 1;
            continue;
        }
        let Some(raw) = tokens.get(idx) else {
            return idx;
        };
        let bin = binary_name(raw);
        if !TRANSPARENT_PREFIXES.contains(&bin.as_str()) {
            return idx;
        }
        idx += 1;
        while idx < tokens.len() && tokens[idx].starts_with('-') {
            let flag = tokens[idx].as_str();
            idx += 1;
            if bin == "env"
                && (flag == "--split-string"
                    || flag.starts_with("--split-string=")
                    || (!flag.starts_with("--") && flag.contains('S')))
            {
                *opaque = true;
            }
            if matches!(
                (bin.as_str(), flag),
                ("env", "-u" | "--unset" | "-C" | "-S")
                    | ("nice", "-n")
                    | ("timeout", "-s" | "-k")
                    | ("stdbuf", "-i" | "-o" | "-e")
            ) && idx < tokens.len()
            {
                idx += 1;
            }
        }
        if bin == "timeout"
            && tokens
                .get(idx)
                .is_some_and(|t| t.chars().next().is_some_and(|c| c.is_ascii_digit()))
        {
            idx += 1;
        }
    }
}

fn is_env_assignment(tok: &str) -> bool {
    !tok.starts_with('-') && tok.split_once('=').is_some_and(|(k, _)| !k.is_empty())
}

const SUBCOMMAND_CLIS: &[&str] = &[
    "cargo",
    "git",
    "npm",
    "pnpm",
    "yarn",
    "bun",
    "npx",
    "docker",
    "podman",
    "kubectl",
    "helm",
    "gh",
    "glab",
    "rustup",
    "go",
    "uv",
    "pip",
    "pip3",
    "poetry",
    "terraform",
    "tofu",
    "aws",
    "gcloud",
    "az",
    "brew",
    "make",
    "just",
    "mise",
    "bazel",
    "blaze",
    "systemctl",
    "dotnet",
    "mvn",
    "gradle",
    "mix",
    "bundle",
    "rails",
    "prisma",
    "diesel",
    "sqlx",
];

const DANGEROUS_SUBCOMMANDS: &[(&str, &str)] = &[
    ("git", "push"),
    ("git", "reset"),
    ("git", "clean"),
    ("git", "rebase"),
    ("git", "checkout"),
    ("git", "config"),
    ("git", "remote"),
    ("git", "filter-branch"),
    ("git", "filter-repo"),
    ("cargo", "publish"),
    ("cargo", "install"),
    ("cargo", "yank"),
    ("cargo", "login"),
    ("npm", "publish"),
    ("npm", "exec"),
    ("pnpm", "publish"),
    ("yarn", "publish"),
    ("bun", "publish"),
    ("docker", "run"),
    ("docker", "exec"),
    ("docker", "rm"),
    ("docker", "rmi"),
    ("docker", "system"),
    ("docker", "push"),
    ("podman", "run"),
    ("podman", "exec"),
    ("podman", "rm"),
    ("kubectl", "apply"),
    ("kubectl", "delete"),
    ("kubectl", "exec"),
    ("kubectl", "patch"),
    ("kubectl", "edit"),
    ("terraform", "apply"),
    ("terraform", "destroy"),
    ("tofu", "apply"),
    ("tofu", "destroy"),
    ("gh", "api"),
    ("gh", "auth"),
    ("gh", "secret"),
    ("gh", "repo"),
    ("aws", "iam"),
    ("aws", "s3"),
    ("gcloud", "auth"),
    ("az", "login"),
    ("brew", "install"),
    ("brew", "uninstall"),
    ("pip", "install"),
    ("pip3", "install"),
    ("uv", "pip"),
    ("rustup", "self"),
];

const UNSAFE_PREFIX_BINARIES: &[&str] = &[
    "xargs",
    "find",
    "osascript",
    "open",
    "launchctl",
    "crontab",
    "tee",
    "dd",
];

fn word_has_dynamic_expansion(pieces: &[WordPieceWithSource]) -> bool {
    pieces.iter().any(|wp| match &wp.piece {
        WordPiece::CommandSubstitution(_)
        | WordPiece::BackquotedCommandSubstitution(_)
        | WordPiece::ParameterExpansion(_)
        | WordPiece::ArithmeticExpression(_) => true,
        WordPiece::DoubleQuotedSequence(inner) | WordPiece::GettextDoubleQuotedSequence(inner) => {
            word_has_dynamic_expansion(inner)
        }
        WordPiece::Text(_)
        | WordPiece::SingleQuotedText(_)
        | WordPiece::EscapeSequence(_)
        | WordPiece::AnsiCQuotedText(_)
        | WordPiece::TildeExpansion(_) => false,
    })
}

/// Where the search patterns are among `args` (the words after the program) when `tool` is
/// `grep`, `egrep`, `fgrep` or `rg`: the values of `-e` / `--regexp`, or else the first word that
/// is not an option.
///
/// Every mistake here would let a file name pass as a pattern, so it gives up (no positions)
/// on anything it does not know: an option outside its tables, an option after the first
/// positional word (GNU grep reorders those, BSD grep and `rg` do not), `-f` (patterns from a
/// file), and a context length in its own word (BSD grep once took it optionally attached).
fn search_pattern_positions(tool: &str, args: &[String]) -> Vec<usize> {
    const PLAIN_LONG: &[&str] = &[
        "--basic-regexp",
        "--binary",
        "--byte-offset",
        "--case-sensitive",
        "--column",
        "--count",
        "--extended-regexp",
        "--files-with-matches",
        "--files-without-match",
        "--fixed-strings",
        "--follow",
        "--heading",
        "--hidden",
        "--ignore-case",
        "--invert-match",
        "--json",
        "--line-number",
        "--line-regexp",
        "--multiline",
        "--no-filename",
        "--no-heading",
        "--no-ignore",
        "--no-line-number",
        "--no-messages",
        "--null",
        "--only-matching",
        "--pcre2",
        "--perl-regexp",
        "--quiet",
        "--recursive",
        "--search-zip",
        "--silent",
        "--smart-case",
        "--stats",
        "--text",
        "--trim",
        "--unrestricted",
        "--vimgrep",
        "--with-filename",
        "--word-regexp",
    ];
    // Short options that take no value, and those whose value follows (in the same word or the
    // next). `e` and `f` are handled apart.
    let (plain, valued): (&str, &str) = match tool {
        "grep" | "egrep" | "fgrep" => ("EFGHILPRTUZabchilnoqrsvwxyz", "dD"),
        "rg" => ("FHILNPSUabcilnopqsuvwxz", "ABCEMTgjmrt"),
        _ => return Vec::new(),
    };
    // Context lengths: grep's only attached (`-A3`), so a separate word is never misread.
    let attached_only = if tool == "rg" { "" } else { "ABCm" };

    let mut patterns = Vec::new();
    let mut first_positional = None;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--" {
            if first_positional.is_none() && i + 1 < args.len() {
                first_positional = Some(i + 1);
            }
            break;
        }
        if !arg.starts_with('-') || arg == "-" {
            if first_positional.is_none() {
                first_positional = Some(i);
            }
            i += 1;
            continue;
        }
        if first_positional.is_some() {
            return Vec::new();
        }
        if let Some(long) = arg.strip_prefix("--") {
            match long.split_once('=') {
                Some(("regexp", _)) => patterns.push(i),
                Some(("file", _)) => return Vec::new(),
                Some(_) => {}
                None if long == "regexp" => {
                    if i + 1 >= args.len() {
                        return Vec::new();
                    }
                    i += 1;
                    patterns.push(i);
                }
                None if PLAIN_LONG.contains(&arg) => {}
                None => return Vec::new(),
            }
            i += 1;
            continue;
        }
        // A cluster of short options: `-rn`, `-A3`, `-ie PATTERN`.
        let cluster = &arg[1..];
        let mut next_is_value = None;
        for (at, c) in cluster.char_indices() {
            let attached = &cluster[at + c.len_utf8()..];
            if c == 'e' {
                if attached.is_empty() {
                    next_is_value = Some(true);
                } else {
                    // The whole word is the option and its pattern.
                    patterns.push(i);
                }
                break;
            }
            if c == 'f' {
                return Vec::new();
            }
            if attached_only.contains(c) {
                if attached.is_empty() || !attached.bytes().all(|b| b.is_ascii_digit()) {
                    return Vec::new();
                }
                break;
            }
            if valued.contains(c) {
                if attached.is_empty() {
                    next_is_value = Some(false);
                }
                break;
            }
            if !plain.contains(c) {
                return Vec::new();
            }
        }
        if let Some(is_pattern) = next_is_value {
            if i + 1 >= args.len() {
                return Vec::new();
            }
            i += 1;
            if is_pattern {
                patterns.push(i);
            }
        }
        i += 1;
    }
    if patterns.is_empty() {
        first_positional.into_iter().collect()
    } else {
        patterns
    }
}

/// Whether the shell passes `source` on unchanged as one word: quoted or plain text, with no
/// expansion, substitution or glob outside quotes.
fn expands_to_itself(source: &str, opts: &ParserOptions) -> bool {
    fn plain(pieces: &[WordPieceWithSource]) -> bool {
        pieces.iter().all(|wp| match &wp.piece {
            WordPiece::Text(t) => !t.contains(['*', '?', '[', '{', '~']),
            WordPiece::SingleQuotedText(_) | WordPiece::EscapeSequence(_) => true,
            WordPiece::DoubleQuotedSequence(inner) => inner
                .iter()
                .all(|iwp| matches!(iwp.piece, WordPiece::Text(_) | WordPiece::EscapeSequence(_))),
            _ => false,
        })
    }
    brush_word::parse(source, opts).is_ok_and(|pieces| !pieces.is_empty() && plain(&pieces))
}

fn word_as_strict_literal(pieces: &[WordPieceWithSource], buf: &mut String) -> bool {
    for wp in pieces {
        match &wp.piece {
            WordPiece::Text(t) | WordPiece::SingleQuotedText(t) => buf.push_str(t),
            WordPiece::EscapeSequence(t) => {
                // `EscapeSequence` includes the leading backslash in brush-parser or escaped char;
                // strip any single leading `\` if present? Let's keep literal-safe behavior: reject
                // escape sequences on command/subcommand tokens to stay strictly literal.
                let _ = t;
                return false;
            }
            WordPiece::DoubleQuotedSequence(inner) => {
                for iwp in inner {
                    match &iwp.piece {
                        WordPiece::Text(t) => buf.push_str(t),
                        _ => return false,
                    }
                }
            }
            _ => return false,
        }
    }
    !buf.is_empty()
}

fn is_valid_subcommand_token(tok: &str) -> bool {
    let mut chars = tok.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Extracts an AST-safe command (or `command subcommand`) prefix suitable for scoped session approvals
/// when arguments may vary safely (e.g. `cargo build --release` -> `cargo build`).
///
/// Returns `None` for pipelines, command chains, redirections, subshells, assignments, wrappers,
/// interpreters, dynamic expansions (`$VAR`, `$(...)`, backticks), destructive/network utilities,
/// or high-risk subcommands (`git push`, `cargo publish`, `docker run`, `kubectl delete`, etc.).
pub fn extract_safe_command_prefix(cmd: &str) -> Option<String> {
    let report = analyze_shell_command(cmd);
    if report.has_pipe
        || report.has_chain
        || report.has_redirection
        || report.has_subshell
        || report.has_network_tool
        || report.has_destructive_tool
        || report.has_dynamic_eval
        || report.risk == RiskLevel::High
    {
        return None;
    }

    let opts = ParserOptions::default();
    let mut parser = Parser::new(Cursor::new(cmd), &opts);
    let program = parser.parse_program().ok()?;
    if program.complete_commands.len() != 1 {
        return None;
    }
    let cl = &program.complete_commands[0];
    if cl.0.len() != 1 {
        return None;
    }
    let item = &cl.0[0];
    if matches!(item.1, SeparatorOperator::Async) {
        return None;
    }
    let and_or = &item.0;
    if !and_or.additional.is_empty() || and_or.first.seq.len() != 1 {
        return None;
    }
    let Command::Simple(simple) = &and_or.first.seq[0] else {
        return None;
    };
    match safe_link_of_simple(simple, &opts, false)? {
        Link::Prefix(prefix) => Some(prefix),
        // Only environment settings: there is no command to approve.
        Link::EnvOnly => None,
    }
}

/// True for a redirection that only points one output stream at another (`2>&1`, `>&2`), which
/// writes no file.
fn is_stream_duplication(redirect: &IoRedirect) -> bool {
    match redirect {
        IoRedirect::File(_, IoFileRedirectKind::DuplicateOutput, target) => match target {
            IoFileRedirectTarget::Fd(_) => true,
            IoFileRedirectTarget::Duplicate(word) => {
                !word.value.is_empty() && word.value.chars().all(|c| c.is_ascii_digit())
            }
            IoFileRedirectTarget::Filename(_) | IoFileRedirectTarget::ProcessSubstitution(..) => {
                false
            }
        },
        _ => false,
    }
}

/// True for an output redirect whose target is exactly `/dev/null` (`2>/dev/null`,
/// `> /dev/null`, `&>/dev/null`): the output is thrown away, so no file is written.
fn is_discard_redirect(redirect: &IoRedirect) -> bool {
    match redirect {
        IoRedirect::File(
            _,
            IoFileRedirectKind::Write | IoFileRedirectKind::Append | IoFileRedirectKind::Clobber,
            IoFileRedirectTarget::Filename(word),
        )
        | IoRedirect::OutputAndError(word, _) => word.value == "/dev/null",
        _ => false,
    }
}

/// The safe prefix of every command in a pipeline or chain (`a | b`, `a && b`, `a; b`), in
/// order, without repeats. Each command must be one [`extract_safe_command_prefix`] would accept
/// on its own, except that `2>&1` and a redirect to `/dev/null` are allowed. Returns `None`
/// when any part is unsafe or hard to judge: a redirection to a file, a subshell or substitution, a variable assignment, a
/// background job (`&`), a compound command (`if`, `for`, `{ }`), a wrapper or interpreter, a
/// network or destructive tool, a dynamic word. A caller that approves commands by prefix can
/// then approve a chain only when every link is approved.
pub fn extract_safe_command_prefixes(cmd: &str) -> Option<Vec<String>> {
    let report = analyze_shell_command(cmd);
    if report.has_subshell
        || report.has_network_tool
        || report.has_destructive_tool
        || report.has_dynamic_eval
        || report.risk == RiskLevel::High
    {
        return None;
    }
    collect_prefixes(cmd, false)
}

/// The prefixes of the links of `cmd` that one could be remembered for, when some other link
/// cannot be (`cargo test && rm -rf x` gives `cargo test`; so does `cargo test > out.log`).
/// Unlike [`extract_safe_command_prefixes`] this never says the command is safe: a command is
/// approved by prefix only when that function accepts every link of it, so remembering a prefix
/// from here lets nothing else through. Empty when nothing in it can be remembered.
pub fn extract_approvable_command_prefixes(cmd: &str) -> Vec<String> {
    collect_prefixes(cmd, true).unwrap_or_default()
}

/// The links of `cmd`, as written, that no prefix can approve: what keeps a chain from being
/// approved by prefix (`echo exit=$?`, `cargo test > out.log`, `rm -rf x`, a loop). Empty when
/// every link can be approved, and when the command does not parse.
pub fn unapprovable_command_links(cmd: &str) -> Vec<String> {
    let opts = ParserOptions::default();
    let mut parser = Parser::new(Cursor::new(cmd), &opts);
    let Ok(program) = parser.parse_program() else {
        return Vec::new();
    };
    let mut links: Vec<String> = Vec::new();
    let mut add = |text: String| {
        if !links.contains(&text) {
            links.push(text);
        }
    };
    for complete in &program.complete_commands {
        for item in &complete.0 {
            let and_or = &item.0;
            let pipelines =
                std::iter::once(&and_or.first).chain(and_or.additional.iter().map(|extra| {
                    match extra {
                        AndOr::And(p) | AndOr::Or(p) => p,
                    }
                }));
            let background = matches!(item.1, SeparatorOperator::Async);
            for pipeline in pipelines {
                for command in &pipeline.seq {
                    let approvable = !background
                        && !pipeline.bang
                        && pipeline.timed.is_none()
                        && matches!(command, Command::Simple(simple)
                            if safe_link_of_simple(simple, &opts, false).is_some());
                    if !approvable {
                        // The parser prints `2>&1` as `2>& 1`; put it back as it is written.
                        add(command.to_string().replace(">& ", ">&"));
                    }
                }
            }
        }
    }
    links
}

/// The shared walk. Strict (`partial` false): `None` when any link cannot be approved.
/// Partial: such links are skipped, and a redirect to a file does not stop a link from naming
/// its prefix.
fn collect_prefixes(cmd: &str, partial: bool) -> Option<Vec<String>> {
    let opts = ParserOptions::default();
    let mut parser = Parser::new(Cursor::new(cmd), &opts);
    let program = parser.parse_program().ok()?;
    let mut prefixes: Vec<String> = Vec::new();
    for complete in &program.complete_commands {
        for item in &complete.0 {
            if matches!(item.1, SeparatorOperator::Async) {
                if partial {
                    continue;
                }
                return None;
            }
            let and_or = &item.0;
            let pipelines =
                std::iter::once(&and_or.first).chain(and_or.additional.iter().map(|extra| {
                    match extra {
                        AndOr::And(p) | AndOr::Or(p) => p,
                    }
                }));
            for pipeline in pipelines {
                if pipeline.bang || pipeline.timed.is_some() {
                    if partial {
                        continue;
                    }
                    return None;
                }
                for command in &pipeline.seq {
                    let Command::Simple(simple) = command else {
                        if partial {
                            continue;
                        }
                        return None;
                    };
                    let link = if partial {
                        let Some(link) = safe_link_of_simple(simple, &opts, true) else {
                            continue;
                        };
                        link
                    } else {
                        safe_link_of_simple(simple, &opts, false)?
                    };
                    match link {
                        Link::Prefix(prefix) => {
                            if !prefixes.contains(&prefix) {
                                prefixes.push(prefix);
                            }
                        }
                        // `export CARGO_INCREMENTAL=0`: nothing to approve, and it cannot
                        // change what the other links do.
                        Link::EnvOnly => {}
                    }
                }
            }
        }
    }
    (!prefixes.is_empty()).then_some(prefixes)
}

/// One command of a pipeline or chain, as far as approving by prefix goes.
enum Link {
    /// A command that one prefix approves.
    Prefix(String),
    /// Only sets harmless environment variables (`export TMPDIR=$PWD/tmp`, `CI=1`). There is
    /// no command in it to approve.
    EnvOnly,
}

/// True for `NAME=value` where `NAME` only tunes a program (see [`is_benign_env`]) and the value
/// is plain text, or a path under the working directory (`$PWD/tmp`). Appends, array elements,
/// substitutions and every other variable are not.
fn is_benign_assignment(assignment: &Assignment, opts: &ParserOptions) -> bool {
    let (AssignmentName::VariableName(name), AssignmentValue::Scalar(word), false) =
        (&assignment.name, &assignment.value, assignment.append)
    else {
        return false;
    };
    if !is_benign_env(name) {
        return false;
    }
    // The working directory is the one variable a value may use, at its start.
    let raw = word.value.as_str();
    let value = if raw == "$PWD" || raw == "${PWD}" {
        "/cwd".to_owned()
    } else if let Some(rest) = raw
        .strip_prefix("$PWD/")
        .or_else(|| raw.strip_prefix("${PWD}/"))
    {
        format!("/cwd/{rest}")
    } else {
        raw.to_owned()
    };
    let Ok(pieces) = brush_word::parse(&value, opts) else {
        return false;
    };
    let mut literal = String::new();
    !word_has_dynamic_expansion(&pieces) && word_as_strict_literal(&pieces, &mut literal)
}

/// The [`Link`] of one simple command, or `None` when it cannot be approved by prefix (see
/// [`extract_safe_command_prefix`]). Leading `NAME=value` settings are allowed when every one is
/// benign, and `export NAME=value` counts as a link that needs no approval.
fn safe_link_of_simple(
    simple: &SimpleCommand,
    opts: &ParserOptions,
    partial: bool,
) -> Option<Link> {
    let all_benign = |items: &[CommandPrefixOrSuffixItem]| {
        items.iter().all(|item| {
            matches!(item, CommandPrefixOrSuffixItem::AssignmentWord(a, _) if is_benign_assignment(a, opts))
        })
    };
    let prefix_items = simple.prefix.as_ref().map_or(&[][..], |p| p.0.as_slice());
    if !all_benign(prefix_items) {
        return None;
    }
    let Some(command) = &simple.word_or_name else {
        // `FOO=1` alone sets a variable for the links after it.
        return (!prefix_items.is_empty() && simple.suffix.is_none()).then_some(Link::EnvOnly);
    };
    if command.value == "export" {
        let suffix_items = simple.suffix.as_ref().map_or(&[][..], |s| s.0.as_slice());
        return (prefix_items.is_empty() && !suffix_items.is_empty() && all_benign(suffix_items))
            .then_some(Link::EnvOnly);
    }
    safe_prefix_of_simple(simple, opts, partial).map(Link::Prefix)
}

/// The safe prefix of one simple command's words (see [`extract_safe_command_prefix`]). Leading
/// `NAME=value` settings were judged by the caller.
fn safe_prefix_of_simple(
    simple: &SimpleCommand,
    opts: &ParserOptions,
    partial: bool,
) -> Option<String> {
    let mut words: Vec<&str> = Vec::new();
    if let Some(cmd_word) = &simple.word_or_name {
        words.push(&cmd_word.value);
    }
    if let Some(suffix) = &simple.suffix {
        for sitem in &suffix.0 {
            match sitem {
                CommandPrefixOrSuffixItem::Word(w) => words.push(&w.value),
                CommandPrefixOrSuffixItem::IoRedirect(r)
                    if partial || is_stream_duplication(r) || is_discard_redirect(r) => {}
                CommandPrefixOrSuffixItem::IoRedirect(_)
                | CommandPrefixOrSuffixItem::AssignmentWord(_, _)
                | CommandPrefixOrSuffixItem::ProcessSubstitution(_, _) => return None,
            }
        }
    }
    if words.is_empty() {
        return None;
    }

    let mut parsed_words = Vec::with_capacity(words.len());
    for raw in &words {
        let pieces = brush_word::parse(raw, opts).ok()?;
        if word_has_dynamic_expansion(&pieces) {
            return None;
        }
        parsed_words.push(pieces);
    }

    let mut cmd_literal = String::new();
    if !word_as_strict_literal(&parsed_words[0], &mut cmd_literal) {
        return None;
    }
    if cmd_literal.starts_with('-') || cmd_literal.contains(['*', '?', '[', ']']) {
        return None;
    }
    let cmd_name = binary_name(&cmd_literal);
    if cmd_name.is_empty()
        || DESTRUCTIVE_TOOLS.contains(&cmd_name.as_str())
        || NETWORK_TOOLS.contains(&cmd_name.as_str())
        || EVAL_TOOLS.contains(&cmd_name.as_str())
        || TRANSPARENT_PREFIXES.contains(&cmd_name.as_str())
        || INTERPRETER_TOOLS.contains(&canonical_binary(&cmd_name))
        || OPAQUE_WRAPPER_TOOLS.contains(&cmd_name.as_str())
        || SHELL_KEYWORDS.contains(&cmd_name.as_str())
        || UNSAFE_PREFIX_BINARIES.contains(&cmd_name.as_str())
    {
        return None;
    }

    if SUBCOMMAND_CLIS.contains(&cmd_name.as_str()) {
        let sub_pieces = parsed_words.get(1)?;
        let mut sub_literal = String::new();
        if !word_as_strict_literal(sub_pieces, &mut sub_literal) {
            return None;
        }
        let sub_lower = sub_literal.to_ascii_lowercase();
        if !is_valid_subcommand_token(&sub_lower) {
            return None;
        }
        if DANGEROUS_SUBCOMMANDS.contains(&(cmd_name.as_str(), sub_lower.as_str())) {
            return None;
        }
        return Some(format!("{cmd_name} {sub_lower}"));
    }

    Some(cmd_name)
}

#[cfg(test)]
mod tests {
    use super::{analyze_shell_command, extract_safe_command_prefix, search_pattern_positions};

    fn positions(tool: &str, args: &str) -> Vec<usize> {
        let args: Vec<String> = args.split_whitespace().map(str::to_owned).collect();
        search_pattern_positions(tool, &args)
    }

    #[test]
    fn search_patterns_are_found_only_where_every_option_is_known() {
        assert_eq!(positions("grep", "-rn pat src"), [1]);
        assert_eq!(positions("grep", "-e a -ie b file"), [1, 3]);
        assert_eq!(positions("grep", "-eabc file"), [0]);
        assert_eq!(positions("grep", "--regexp=a --regexp b f"), [0, 2]);
        assert_eq!(positions("grep", "-A3 -d skip -- -pat f"), [4]);
        assert_eq!(positions("rg", "-t rust -A 2 pat ."), [4]);
        assert_eq!(positions("egrep", "pat"), [0]);
        for gives_up in [
            ("grep", "pat f -e x"),
            ("grep", "-f pats f"),
            ("grep", "--file=pats f"),
            ("grep", "-A 3 pat f"),
            ("grep", "-Q pat f"),
            ("grep", "--color pat f"),
            ("grep", "-e"),
            ("rg", "--files x"),
            ("rg", "-h pat"),
            ("sed", "s/.*// f"),
            ("cat", ".*"),
        ] {
            assert_eq!(
                positions(gives_up.0, gives_up.1),
                Vec::<usize>::new(),
                "{gives_up:?}"
            );
        }
    }

    #[test]
    fn only_patterns_that_reach_grep_as_written_are_recorded() {
        let report = analyze_shell_command("grep -n 'a.*b' src | head");
        assert_eq!(report.search_patterns, ["'a.*b'"]);
        for none in [
            "grep a.* src",
            "grep 'a' src/*.rs",
            "grep \"$P\" src",
            "grep 'a' $DIR",
            "grep 'a' ~/x",
        ] {
            assert!(
                analyze_shell_command(none).search_patterns.is_empty(),
                "{none}"
            );
        }
    }

    #[test]
    fn extract_safe_command_prefix_handles_subcommands_and_rejects_unsafe_shapes() {
        assert_eq!(
            extract_safe_command_prefix("cargo build --release").as_deref(),
            Some("cargo build")
        );
        assert_eq!(
            extract_safe_command_prefix("cargo test -p epicradle-web -- --nocapture").as_deref(),
            Some("cargo test")
        );
        assert_eq!(
            extract_safe_command_prefix("git status -s").as_deref(),
            Some("git status")
        );
        assert_eq!(
            extract_safe_command_prefix("pytest tests/a.py -k foo").as_deref(),
            Some("pytest")
        );

        for rejected in [
            "git push --force",
            "cargo publish",
            "docker run --rm alpine",
            "kubectl delete pod foo",
            "cargo build && rm -rf /",
            "cargo build | head -20",
            "cargo build > out.txt",
            "cargo build $(id)",
            "cargo test $ARG",
            "bash -c \"cargo test\"",
            "env A=1 cargo test",
            "git -c a=b status",
            "cargo",
            "rm -rf target",
            "curl https://example.com",
        ] {
            assert_eq!(
                extract_safe_command_prefix(rejected),
                None,
                "expected None for `{rejected}`"
            );
        }
    }
}
