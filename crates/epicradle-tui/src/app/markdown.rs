//! Render Markdown on source-indexed rows. Table padding is tracked separately
//! from the original bytes so mouse selection never copies presentation cells.
use super::{Frame, Rect, Style, Theme, cells};
use epicradle_codeintel::symbols::TokenKind;
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag};
use std::{borrow::Cow, ops::Range};

#[derive(Debug, Clone)]
pub(super) struct Block {
    pub language: String,
    pub body: Range<usize>,
    fence: Range<usize>,
}

#[derive(Debug, Clone)]
struct Mark {
    bytes: Range<usize>,
    style: Style,
    replacement: Option<&'static str>,
    through: usize,
}

/// Cumulative extra columns at each separator, indexed by original byte offset.
#[derive(Debug, Clone)]
pub(super) struct TableRow {
    width: usize,
    end: usize,
    stops: Vec<(usize, usize)>,
    rule: bool,
}

impl TableRow {
    pub(super) fn shift(&self, byte: usize) -> usize {
        let n = self.stops.partition_point(|&(at, _)| at <= byte);
        if n == 0 { 0 } else { self.stops[n - 1].1 }
    }

    fn render(&self, frame: &mut Frame<'_>, rect: Rect, source: &str, start: usize, t: Theme) {
        let mut line = String::new();
        let mut previous = start;
        let mut extra = 0;
        for &(at, shift) in &self.stops {
            line.push_str(&source[previous..at]);
            line.extend(std::iter::repeat_n(' ', shift - extra));
            line.push('│');
            previous = at + 1;
            extra = shift;
        }
        line.push_str(&source[previous..self.end]);
        if self.rule {
            line = line
                .chars()
                .map(|c| if c == '│' { '┼' } else { '─' })
                .collect();
        }
        frame.buffer_mut().set_stringn(
            rect.x,
            rect.y,
            line,
            usize::from(rect.width),
            if self.rule {
                t.muted_style()
            } else {
                Style::new()
            },
        );
    }
}

/// Map original bytes to terminal columns for both painting and selection.
/// Table padding and inline formatting are mutually exclusive on a single row.
#[derive(Default)]
pub(super) struct Columns<'a> {
    table: Option<&'a TableRow>,
    hidden: &'a [usize],
}

impl Columns<'_> {
    pub(super) fn column(&self, byte: usize, raw: usize) -> usize {
        let removed = self.hidden.partition_point(|&i| i < byte);
        raw.saturating_sub(removed) + self.table.map_or(0, |grid| grid.shift(byte))
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct Document {
    marks: Vec<Mark>,
    delimiters: Vec<usize>,
    tables: std::collections::BTreeMap<usize, TableRow>,
    pub blocks: Vec<Block>,
}

impl Document {
    pub(super) fn columns(&self, start: usize, text: &str, width: u16) -> Columns<'_> {
        let end = start + text.len();
        let table = self
            .tables
            .get(&start)
            .filter(|r| r.end == end && r.width <= usize::from(width));
        // Keep tabs at their source tab stops, and leave table widths to TableRow.
        let hidden = if table.is_some() || text.contains('\t') {
            &[][..]
        } else {
            let from = self.delimiters.partition_point(|&i| i < start);
            let to = self.delimiters.partition_point(|&i| i < end);
            &self.delimiters[from..to]
        };
        Columns { table, hidden }
    }

    pub(super) fn display<'a>(&self, start: usize, text: &'a str, width: u16) -> Cow<'a, str> {
        let columns = self.columns(start, text, width);
        if columns.hidden.is_empty() {
            return cells::expand(text);
        }
        let mut visible = String::with_capacity(text.len());
        let mut cursor = 0;
        for &byte in columns.hidden {
            visible.push_str(&text[cursor..byte - start]);
            cursor = byte - start + 1;
        }
        visible.push_str(&text[cursor..]);
        Cow::Owned(visible)
    }

    // Align simple grids only when the complete table fits. On narrow terminals,
    // escaped separators, or irregular rows, keep the normal wrapped source layout.
    fn table(&mut self, source: &str, range: Range<usize>) {
        let text = &source[range.clone()];
        if text.contains(['\t', '\\']) {
            return;
        }
        let mut rows = Vec::new();
        let mut widths = Vec::new();
        for line in text.lines() {
            let cells: Vec<_> = line.split('|').map(cells::width).collect();
            if rows.is_empty() {
                widths.clone_from(&cells);
            }
            if cells.len() != widths.len() || cells.len() > 128 {
                return;
            }
            for (w, &value) in widths.iter_mut().zip(&cells) {
                *w = (*w).max(value);
            }
            rows.push((line, cells));
        }
        let width = widths.iter().sum::<usize>() + widths.len().saturating_sub(1);
        if width > usize::from(u16::MAX) {
            return;
        }
        for (i, (line, cells)) in rows.into_iter().enumerate() {
            let start = line.as_ptr() as usize - source.as_ptr() as usize;
            let mut shift = 0;
            let stops = line
                .match_indices('|')
                .enumerate()
                .map(|(j, (at, _))| {
                    shift += widths[j] - cells[j];
                    (at + start, shift)
                })
                .collect();
            self.tables.insert(
                start,
                TableRow {
                    width,
                    end: start + line.len(),
                    stops,
                    rule: i == 1,
                },
            );
        }
    }

    fn mark(&mut self, bytes: Range<usize>, style: Style, replacement: Option<&'static str>) {
        self.marks.push(Mark {
            bytes,
            style,
            replacement,
            through: 0,
        });
    }

    fn syntax(&mut self, source: &str, language: &str, start: usize, t: Theme) {
        // Large generated files still support scrolling, selection and lossless copy.
        if source.len() > 128 * 1024 {
            return;
        }
        for (r, kind) in super::syntax::tokens(language, source) {
            let style = match kind {
                TokenKind::Comment => t.muted_style().italic(),
                TokenKind::String => Style::new().fg(t.ok),
                TokenKind::Number => Style::new().fg(t.warn),
                TokenKind::Type => Style::new().fg(t.secondary),
                TokenKind::Keyword => Style::new().fg(t.accent).bold(),
            };
            self.mark(start + r.start..start + r.end, style, None);
        }
    }

    pub(super) fn snippet(source: &str, language: &str, t: Theme) -> Self {
        let mut doc = Self::default();
        doc.syntax(source, language, 0, t);
        doc.index();
        doc
    }

    fn index(&mut self) {
        self.delimiters.sort_unstable();
        self.delimiters.dedup();
        self.marks.sort_by_key(|m| m.bytes.start);
        let mut through = 0;
        for m in &mut self.marks {
            through = through.max(m.bytes.end);
            m.through = through;
        }
    }

    pub(super) fn parse(source: &str, t: Theme) -> Self {
        Self::read(source, t, true, true)
    }

    pub(super) fn preview(source: &str, t: Theme) -> Self {
        Self::read(source, t, false, true)
    }

    pub(super) fn source(source: &str, t: Theme) -> Self {
        Self::read(source, t, true, false)
    }

    fn read(source: &str, t: Theme, highlight: bool, align: bool) -> Self {
        let mut doc = Self::default();
        let options = Options::ENABLE_TABLES
            | Options::ENABLE_STRIKETHROUGH
            | Options::ENABLE_TASKLISTS
            | Options::ENABLE_GFM;
        for (event, r) in Parser::new_ext(source, options).into_offset_iter() {
            let text = &source[r.clone()];
            let style = match &event {
                Event::Start(Tag::Heading { .. }) => {
                    let n = text.bytes().take_while(|&c| c == b'#').count().min(6);
                    if n > 0 {
                        doc.mark(
                            r.start..r.start + n,
                            t.active_border(),
                            Some(["", "◆", "◇ ", "▸  ", "▸   ", "▸    ", "▸     "][n]),
                        );
                    }
                    Style::new().fg(t.accent).bold()
                }
                Event::Start(Tag::Table(_)) => {
                    if align {
                        doc.table(source, r.clone());
                    }
                    for (offset, ch) in text.match_indices('|') {
                        if !text[..offset].ends_with('\\') {
                            let at = r.start + offset;
                            doc.mark(at..at + ch.len(), t.muted_style(), Some("│"));
                        }
                    }
                    continue;
                }
                Event::Start(Tag::BlockQuote(_)) => {
                    if text.starts_with('>') {
                        doc.mark(r.start..r.start + 1, t.active_border(), Some("▎"));
                    }
                    Style::new().fg(t.secondary).italic()
                }
                Event::Start(Tag::TableHead) => Style::new().fg(t.secondary).bold().underlined(),
                Event::Start(Tag::Strong) => Style::new().bold().fg(t.accent),
                Event::Start(Tag::Emphasis) => Style::new().italic(),
                Event::Start(Tag::Strikethrough) => Style::new().crossed_out(),
                Event::Start(Tag::Link { .. }) => Style::new().fg(t.secondary).underlined(),
                Event::Code(_) => Style::new().fg(t.warn).bg(t.chip_bg),
                Event::TaskListMarker(done) => {
                    doc.mark(
                        r,
                        Style::new().fg(if *done { t.ok } else { t.muted }),
                        Some(if *done { "[✓]" } else { "[ ]" }),
                    );
                    continue;
                }
                Event::Start(Tag::Item) if text.starts_with(['*', '-', '+']) => {
                    doc.mark(
                        r.start..r.start + 1,
                        Style::new().fg(t.secondary),
                        Some("•"),
                    );
                    continue;
                }
                Event::Rule => t.muted_style(),
                Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) => {
                    let language = info
                        .split_whitespace()
                        .next()
                        .unwrap_or_default()
                        .to_owned();
                    let open = text.find('\n').map_or(text.len(), |i| i + 1);
                    let marker = text.chars().next().unwrap_or('`');
                    let count = text.chars().take_while(|c| *c == marker).count();
                    let last = text
                        .trim_end_matches(['\n', '\r'])
                        .rfind('\n')
                        .map_or(0, |i| i + 1);
                    let tail = text[last..].trim();
                    let end =
                        if last >= open && tail.len() >= count && tail.chars().all(|c| c == marker)
                        {
                            last
                        } else {
                            text.len()
                        };
                    let body = r.start + open..r.start + end;
                    if highlight {
                        doc.syntax(&source[body.clone()], &language, body.start, t);
                    }
                    if count >= 3 && matches!(marker, '`' | '~') {
                        doc.mark(r.start..r.start + 3, t.active_border(), Some("╭─ "));
                        if end < text.len() && tail.len() >= 3 {
                            let close = r.start + text.trim_end().len() - tail.len();
                            doc.mark(close..close + 3, t.muted_style(), Some("╰──"));
                        }
                    }
                    doc.blocks.push(Block {
                        language,
                        body,
                        fence: r,
                    });
                    continue;
                }
                Event::Start(Tag::CodeBlock(CodeBlockKind::Indented)) => {
                    Style::new().bg(t.surface_bg).fg(t.secondary)
                }
                _ => continue,
            };
            // Clear just the parsed delimiters. Asterisks inside source code stay literal.
            let delimiter = match event {
                Event::Start(Tag::Strong) => 2,
                Event::Start(Tag::Strikethrough) => {
                    text.bytes().take_while(|&c| c == b'~').count().min(2)
                }
                Event::Start(Tag::Emphasis) => 1,
                Event::Code(_) => text.bytes().take_while(|&c| c == b'`').count(),
                _ => 0,
            };
            if delimiter > 0
                && text.len() >= delimiter * 2
                && text.as_bytes()[..delimiter].is_ascii()
                && text.as_bytes()[text.len() - delimiter..].is_ascii()
            {
                for offset in 0..delimiter {
                    if align {
                        doc.delimiters
                            .extend([r.start + offset, r.end - offset - 1]);
                    }
                    doc.mark(r.start + offset..r.start + offset + 1, style, Some(" "));
                    doc.mark(r.end - offset - 1..r.end - offset, style, Some(" "));
                }
            }
            doc.mark(r, style, None);
        }
        doc.index();
        doc
    }

    /// Returns the block whose opening fence starts on this row, if any.
    pub(super) fn paint(
        &self,
        frame: &mut Frame<'_>,
        rect: Rect,
        source: &str,
        row: Range<usize>,
        t: Theme,
    ) -> Option<usize> {
        if rect.is_empty() {
            return None;
        }
        let mut opening = None;
        let block_index = self.blocks.partition_point(|b| b.fence.end <= row.start);
        if let Some(b) = self
            .blocks
            .get(block_index)
            .filter(|b| b.fence.start <= row.end)
        {
            let fence = row.start < b.body.start || row.start >= b.body.end;
            let style = if fence {
                t.muted_style().bg(t.chip_bg)
            } else {
                Style::new().bg(t.surface_bg).fg(t.text)
            };
            frame.buffer_mut().set_style(rect, style);
            if row.contains(&b.fence.start) {
                opening = Some(block_index);
            }
        }
        let columns = self.columns(row.start, &source[row.clone()], rect.width);
        if let Some(grid) = columns.table {
            grid.render(frame, rect, source, row.start, t);
            if grid.rule {
                return None;
            }
        }
        let first = self.marks.partition_point(|m| m.through <= row.start);
        let mut cursor = row.start;
        let mut column = 0;
        for m in self.marks[first..]
            .iter()
            .take_while(|m| m.bytes.start < row.end)
        {
            let a = m.bytes.start.max(row.start);
            let z = m.bytes.end.min(row.end);
            if z <= a {
                continue;
            }
            column = cells::end_column(&source[cursor..a], column);
            cursor = a;
            let end = cells::end_column(&source[a..z], column);
            let left = columns.column(a, column);
            let right = columns.column(z, end);
            let x = rect.x.saturating_add(left as u16);
            let area =
                Rect::new(x, rect.y, right.saturating_sub(left) as u16, 1).intersection(rect);
            if area.is_empty() {
                continue;
            }
            frame.buffer_mut().set_style(area, m.style);
            if let Some(label) = m.replacement
                && a == m.bytes.start
                && z == m.bytes.end
            {
                frame
                    .buffer_mut()
                    .set_stringn(x, rect.y, label, usize::from(area.width), m.style);
            }
        }
        opening
    }
}
