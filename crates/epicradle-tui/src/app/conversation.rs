//! Conversation layout in terminal cells, including the first-run launchers.

use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::{Block, Scrollbar, ScrollbarOrientation, ScrollbarState},
};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::{
    Model, RegionId, Theme, TranscriptEntry, TranscriptKind, activity, cell_rows, cells, markdown,
    wrap_len,
};

/// Scroll position in wrapped transcript rows. A missing anchor follows new output.
#[derive(Debug, Clone, Default)]
pub struct TranscriptState {
    pub(super) rows: usize,
    start: usize,
    anchor: Option<usize>,
}

impl TranscriptState {
    pub const fn offset(&self) -> usize {
        self.start
    }

    pub const fn is_following_last(&self) -> bool {
        self.anchor.is_none()
    }

    pub const fn follow_last(&mut self) {
        self.anchor = None;
    }

    fn seek(&mut self, row: usize, max: usize) {
        self.start = row.min(max);
        self.anchor = (row < max).then_some(row);
    }
}

// Each wrapped row points into the original entry. Hidden calls keep their entry
// indices but take zero rows. Painting a long open result only visits the viewport.
#[derive(Clone, Debug)]
enum HistoryRow {
    Group(usize),
    Header(usize),
    CopyTool(usize),
    Failure(usize),
    Body(usize, Range<usize>),
}

#[derive(Debug, Clone, Default)]
pub(super) struct RowIndex {
    width: usize,
    rows: Vec<HistoryRow>,
    ends: Vec<usize>,
    runs: Vec<activity::Run>,
    documents: Vec<Option<markdown::Document>>,
    theme: Option<Theme>,
    pending_jump: Option<usize>,
}

impl RowIndex {
    pub(super) fn record_tool(&mut self, idx: usize, name: &str, error: bool, ms: u64) {
        if self.runs.last().is_none_or(|r| idx > r.end) {
            self.runs.push(activity::Run::new(idx));
        }
        let run = self.runs.last_mut().unwrap();
        // Only the transition from a single row to a group changes earlier layout.
        let was_single = !run.grouped();
        run.record(idx, name, error, ms);
        if was_single && run.grouped() {
            self.invalidate_from(idx - 1);
        }
    }

    fn run_index(&self, idx: usize) -> Option<usize> {
        let i = self.runs.partition_point(|r| r.end <= idx);
        self.runs.get(i).filter(|r| r.start <= idx).map(|_| i)
    }

    fn start(&self, idx: usize) -> usize {
        idx.checked_sub(1)
            .and_then(|i| self.ends.get(i))
            .copied()
            .unwrap_or_default()
    }

    // Keep the same passage at the top when a divider moves or the inspector
    // disappears. A byte in the original message survives rewrapping.
    fn anchor(&self, row: usize) -> Option<(usize, usize)> {
        let idx = self.ends.partition_point(|&end| end <= row);
        let byte = match self.rows.get(row)? {
            HistoryRow::Body(_, range) => range.start,
            _ => 0,
        };
        Some((idx, byte))
    }

    fn locate(&self, (idx, byte): (usize, usize)) -> usize {
        let start = self.start(idx);
        if byte == 0 {
            return start;
        }
        let rows = &self.rows[start..self.ends[idx]];
        start
            + rows
                .partition_point(|row| match row {
                    HistoryRow::Body(_, range) => range.start <= byte,
                    _ => true,
                })
                .saturating_sub(1)
    }

    fn invalidate_from(&mut self, index: usize) {
        self.ends.truncate(index);
        self.rows
            .truncate(self.ends.last().copied().unwrap_or_default());
    }

    pub(super) fn block(&self, entry: usize, block: usize) -> Option<&markdown::Block> {
        self.documents.get(entry)?.as_ref()?.blocks.get(block)
    }

    fn sync(&mut self, entries: &[TranscriptEntry], width: usize) -> usize {
        if width != self.width {
            self.width = width;
            self.invalidate_from(0);
        }
        self.invalidate_from(entries.len());
        for (idx, entry) in entries.iter().enumerate().skip(self.ends.len()) {
            self.append(idx, entry, width);
            self.ends.push(self.rows.len());
        }
        self.rows.len()
    }

    fn append(&mut self, idx: usize, entry: &TranscriptEntry, width: usize) {
        if matches!(
            entry.kind,
            TranscriptKind::System {
                show_quick_actions: true
            }
        ) {
            return;
        }
        let body = if let TranscriptKind::Tool {
            is_error,
            expanded,
            ref detail,
            ..
        } = entry.kind
        {
            if let Some(i) = self.run_index(idx) {
                let run = &self.runs[i];
                if run.grouped() {
                    if run.start == idx {
                        self.rows.push(HistoryRow::Group(i));
                    }
                    // A failed call is always visible, even inside a folded run.
                    if !run.open && !is_error {
                        return;
                    }
                }
            }
            self.rows.push(HistoryRow::Header(idx));
            if !expanded {
                if is_error {
                    self.rows.push(HistoryRow::Failure(idx));
                }
                return;
            }
            self.rows.push(HistoryRow::CopyTool(idx));
            detail
        } else {
            self.rows.push(HistoryRow::Header(idx));
            if matches!(entry.kind, TranscriptKind::Thinking { expanded: false }) {
                return;
            }
            &entry.body
        };
        // The result is the suffix of the combined clipboard text. Keep original
        // offsets so a drag copies exactly those bytes, including tabs and CRLF.
        let mut offset = entry.body.len() - body.len();
        for raw in body.split_inclusive('\n') {
            let source = raw.trim_end_matches(['\r', '\n']);
            let mut pos = offset;
            offset += raw.len();
            for text in cell_rows(source, width) {
                let end = pos + text.len();
                self.rows.push(HistoryRow::Body(idx, pos..end));
                pos = end;
            }
        }
    }
}

/// Wrapped rows of a growing text (streaming output).
///
/// The text only grows at its end, so rows that are complete never change. Each call wraps
/// only what was added since the last one, instead of the whole text. The last row stays
/// open, because the next characters may extend it.
#[derive(Debug, Clone, Default)]
pub(super) struct StreamWrap {
    width: usize,
    /// Complete rows, as byte ranges of the text.
    rows: Vec<Range<usize>>,
    /// Start of the open (last) row.
    open: usize,
    /// Checks that the text is still the one the rows were made from.
    fingerprint: u64,
}

impl StreamWrap {
    fn fingerprint(text: &str, open: usize) -> u64 {
        use std::hash::{Hash, Hasher};
        let bytes = text.as_bytes();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        open.hash(&mut hasher);
        bytes[..open.min(32)].hash(&mut hasher);
        bytes[open.saturating_sub(32)..open].hash(&mut hasher);
        hasher.finish()
    }

    /// Brings the rows up to date with `text` at `width` cells.
    pub(super) fn sync(&mut self, text: &str, width: usize) {
        let width = width.max(1);
        let valid = self.width == width
            && self.open <= text.len()
            && text.is_char_boundary(self.open)
            && self.fingerprint == Self::fingerprint(text, self.open);
        if !valid {
            self.width = width;
            self.rows.clear();
            self.open = 0;
        }
        let mut pos = self.open;
        loop {
            let newline = text[pos..].find('\n');
            let line_end = newline.map_or(text.len(), |i| pos + i);
            let wrap_end = pos + text[pos..line_end].trim_end_matches('\r').len();
            let mut row_start = pos;
            loop {
                let rest = &text[row_start..wrap_end];
                let len = wrap_len(rest, width);
                let row_end = row_start + len;
                if row_end >= wrap_end {
                    if newline.is_some() {
                        self.rows.push(row_start..row_end);
                    } else {
                        self.open = row_start;
                    }
                    break;
                }
                self.rows.push(row_start..row_end);
                row_start = row_end;
            }
            match newline {
                Some(_) => pos = line_end + 1,
                None => break,
            }
        }
        self.fingerprint = Self::fingerprint(text, self.open);
    }

    /// Number of rows, including the open one.
    pub(super) fn count(&self) -> usize {
        self.rows.len() + 1
    }

    /// Rows `from..to` of `text` (call [`Self::sync`] first).
    pub(super) fn rows_in<'a>(&self, text: &'a str, from: usize, to: usize) -> Vec<&'a str> {
        (from..to.min(self.count()))
            .map(|i| {
                self.rows.get(i).map_or_else(
                    || text[self.open..].trim_end_matches('\r'),
                    |range| &text[range.clone()],
                )
            })
            .collect()
    }

    /// The last `n` rows of `text`.
    pub(super) fn tail<'a>(&mut self, text: &'a str, width: usize, n: usize) -> Vec<&'a str> {
        self.sync(text, width);
        let total = self.count();
        self.rows_in(text, total.saturating_sub(n), total)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Source {
    Entry(usize),
    Question(super::ToolCallId),
}

#[derive(Debug, Clone)]
pub(super) struct Selection {
    pub(super) source: Source,
    anchor: Range<usize>,
    end: Option<Range<usize>>,
}

impl Selection {
    pub(super) fn text<'a>(&self, model: &'a Model) -> Option<&'a str> {
        let text = match self.source {
            Source::Entry(idx) => &model.entries.get(idx)?.body,
            Source::Question(id) if model.pending_approval.as_ref()?.call_id == id => {
                &model.pending_question.as_ref()?.question
            }
            Source::Question(_) => return None,
        };
        text.get(self.range()?)
    }

    pub(super) fn range(&self) -> Option<Range<usize>> {
        let end = self.end.as_ref()?;
        Some(self.anchor.start.min(end.start)..self.anchor.end.max(end.end))
    }
}

impl Model {
    fn answer_cell(&self, col: u16, row: u16) -> Option<(Source, Range<usize>)> {
        let region = self.hitmap.hit_test(col, row)?;
        if !matches!(
            region,
            RegionId::AnswerText(..) | RegionId::QuestionText(..)
        ) {
            return None;
        }
        let rect = self.hitmap.rect_of(region)?;
        let x = usize::from(col.checked_sub(rect.x)?);
        let mut column = 0;
        let (source, start, end, text, columns) = match region {
            RegionId::AnswerText(idx, start, end) => {
                let text = self.entries.get(idx)?.body.get(start..end)?;
                let columns = self
                    .transcript_index
                    .documents
                    .get(idx)?
                    .as_ref()
                    .map_or_default(|doc| doc.columns(start, text, rect.width));
                (Source::Entry(idx), start, end, text, columns)
            }
            RegionId::QuestionText(start, end) => (
                Source::Question(self.pending_approval.as_ref()?.call_id),
                start,
                end,
                self.pending_question.as_ref()?.question.get(start..end)?,
                markdown::Columns::default(),
            ),
            _ => return None,
        };
        for (i, g) in text.grapheme_indices(true) {
            let width = cells::advance(column, g);
            let left = columns.column(start + i, column);
            let right = columns.column(start + i + g.len(), column + width);
            if x < left {
                return Some((source, start + i..start + i));
            }
            if x < right {
                return Some((source, start + i..start + i + g.len()));
            }
            column += width;
        }
        Some((source, end..end))
    }

    pub(super) fn begin_selection(&mut self, col: u16, row: u16) {
        self.selection = self
            .answer_cell(col, row)
            .map(|(source, anchor)| Selection {
                source,
                anchor,
                end: None,
            });
    }

    pub(super) fn extend_selection(&mut self, col: u16, row: u16) {
        if let Some((source, cell)) = self.answer_cell(col, row)
            && let Some(selection) = &mut self.selection
            && selection.source == source
        {
            selection.end = Some(cell);
        }
    }

    pub(super) fn show_tool_calls(&mut self, open: bool) {
        let index = &mut self.transcript_index;
        if index.runs.is_empty() {
            self.status_line = "No completed tools in this chat".into();
            return;
        }
        if let Some(row) = self.transcript_state.anchor
            && let Some((idx, _)) = index.anchor(row)
        {
            index.pending_jump = Some(index.run_index(idx).map_or(idx, |i| index.runs[i].start));
        }
        for run in &mut index.runs {
            run.open = open;
            if !open {
                for entry in &mut self.entries[run.start..run.end] {
                    if let TranscriptKind::Tool { expanded, .. } = &mut entry.kind {
                        *expanded = false;
                    }
                }
            }
        }
        index.invalidate_from(index.runs[0].start);
        self.selection = None;
        if self.active_pane == super::PaneId::Inspector {
            self.active_pane = super::PaneId::Conversation;
        }
    }

    pub(super) fn toggle_group(&mut self, start: usize) {
        let index = &mut self.transcript_index;
        if let Some(i) = index.run_index(start) {
            let run = &mut index.runs[i];
            run.open = !run.open;
            if self.transcript_state.is_following_last() && run.open {
                index.pending_jump = Some(start);
            }
            index.invalidate_from(start);
            self.active_pane = super::PaneId::Conversation;
            self.selection = None;
        }
    }

    pub(super) fn toggle_entry(&mut self, idx: usize, reveal: bool) {
        let Some(entry) = self.entries.get_mut(idx) else {
            return;
        };
        let index = &mut self.transcript_index;
        let mut from = idx;
        match &mut entry.kind {
            TranscriptKind::Tool {
                expanded, is_error, ..
            } => {
                *expanded = reveal || !*expanded;
                if let Some(i) = index.run_index(idx) {
                    let run = &mut index.runs[i];
                    if !run.grouped() {
                        // If a second call arrives while the user is reading the
                        // first, keep that detail in view.
                        run.open = *expanded;
                    } else if !run.open && (reveal || !*is_error) {
                        run.open = true;
                        from = run.start;
                    }
                }
            }
            TranscriptKind::Thinking { expanded } => *expanded = !*expanded,
            _ => return,
        }
        self.selection = None;
        // Opening a long result should show its beginning. Closing a floating
        // header should leave the collapsed row within reach.
        if reveal
            || self.transcript_state.is_following_last()
            || self.transcript_state.offset() > index.start(idx)
        {
            index.pending_jump = Some(idx);
        }
        index.invalidate_from(from);
        if reveal {
            self.prompt_focus = None;
            self.active_pane = super::PaneId::Conversation;
        }
    }

    pub(super) fn jump_to_prompt(&mut self, index: usize, cmds: &mut Vec<super::Command>) {
        if self.mode == super::UiMode::Raw {
            cmds.extend(self.update(super::Message::ToggleMode));
        }
        self.prompt_focus = Some(index);
        self.transcript_index.pending_jump = Some(index);
        self.active_pane = super::PaneId::Conversation;
        self.status_line = "Alt+↑/↓ cycle prompts · End returns to latest".into();
    }

    pub(super) fn scroll_transcript(&mut self, down: bool, amount: usize) {
        self.prompt_focus = None;
        let offset = self.transcript_state.offset();
        let next = if down {
            offset.saturating_add(amount)
        } else {
            offset.saturating_sub(amount)
        };
        self.seek_transcript(next);
    }

    pub(super) fn seek_transcript(&mut self, next: usize) {
        let max = self
            .transcript_state
            .rows
            .saturating_sub(self.transcript_height);
        self.transcript_state.seek(next, max);
    }

    pub(super) fn render_conversation_pane(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        block: Block<'_>,
    ) {
        let inner = block.inner(area);
        frame.render_widget(block.title(" Chat "), area);
        if inner.width < 4 || inner.is_empty() {
            return;
        }
        let welcome = |kind: &TranscriptKind| {
            matches!(
                kind,
                TranscriptKind::System {
                    show_quick_actions: true
                }
            )
        };
        if self.entries.len() == 1
            && welcome(&self.entries[0].kind)
            && !self.is_busy
            && self.streaming_text.is_empty()
            && self.streaming_thinking.is_empty()
        {
            self.render_start(frame, inner);
            self.chat_controls(frame, area, true);
            return;
        }
        let t = self.theme;
        let width = usize::from(inner.width - 3);
        // A row always belongs to the original entry, even when its header scrolled away.
        let height = usize::from(inner.height);
        self.transcript_height = height;
        let reflow = self
            .transcript_state
            .anchor
            .filter(|_| self.transcript_index.width != width)
            .and_then(|row| self.transcript_index.anchor(row));
        let history = self.transcript_index.sync(&self.entries, width);
        if self.transcript_index.theme != Some(t) {
            self.transcript_index.documents.clear();
            self.transcript_index.theme = Some(t);
        }
        self.transcript_index
            .documents
            .resize_with(self.entries.len(), || None);
        let streaming_rows = if self.streaming_text.is_empty() {
            0
        } else {
            self.stream_wrap.sync(&self.streaming_text, width);
            1 + self.stream_wrap.count()
        };
        // Thinking streams in as it is written: a header, then its wrapped rows.
        let live_thinking = if self.streaming_thinking.is_empty() {
            0
        } else {
            self.thinking_wrap.sync(&self.streaming_thinking, width);
            1 + self.thinking_wrap.count()
        };
        let len = history + streaming_rows + live_thinking;
        let max = len.saturating_sub(height);
        let state = &mut self.transcript_state;
        let target = self.transcript_index.pending_jump.take().map_or_else(
            || {
                reflow.map_or_else(
                    || state.anchor.unwrap_or(max),
                    |a| self.transcript_index.locate(a),
                )
            },
            |index| self.transcript_index.start(index),
        );
        state.rows = len;
        state.seek(target, max);
        let start = state.offset();
        let following = state.is_following_last();
        let stream = self.entries.len();
        // Only the streaming rows inside the window are built, however long the text is.
        let window = start..start + height;
        let mut stream_rows: Vec<(usize, Line, Option<Range<usize>>)> = Vec::new();
        let mut live_markdown = None;
        let mut next_row = history;
        if !self.streaming_thinking.is_empty() {
            if window.contains(&next_row) {
                stream_rows.push((
                    stream,
                    Line::styled(" ▾ Thinking…", Style::new().fg(t.secondary).bold().italic()),
                    None,
                ));
            }
            let first_thinking_row = next_row + 1;
            let from = window.start.saturating_sub(first_thinking_row);
            let to = window.end.saturating_sub(first_thinking_row);
            if to > from {
                stream_rows.extend(
                    self.thinking_wrap
                        .rows_in(&self.streaming_thinking, from, to)
                        .into_iter()
                        .map(|s| {
                            (
                                stream,
                                Line::from(vec![
                                    Span::raw("  "),
                                    Span::styled(cells::expand(s), t.muted_style().italic()),
                                ]),
                                None,
                            )
                        }),
                );
            }
            next_row += live_thinking;
        }
        if !self.streaming_text.is_empty() {
            if window.contains(&next_row) {
                stream_rows.push((
                    stream,
                    Line::styled(" ◆ Assistant", Style::new().fg(t.secondary).bold()),
                    None,
                ));
            }
            let first_text_row = next_row + 1;
            let from = window.start.saturating_sub(first_text_row);
            let to = window.end.saturating_sub(first_text_row);
            if to > from {
                let visible = self.stream_wrap.rows_in(&self.streaming_text, from, to);
                // Bound Markdown parsing during generation. A completed answer is indexed
                // once, with full fence context and syntax colours.
                if let Some(first) = visible.first() {
                    let start = first.as_ptr() as usize - self.streaming_text.as_ptr() as usize;
                    let prefix = &self.streaming_text[..start];
                    let lower = prefix.ceil_char_boundary(start.saturating_sub(8192));
                    let begin = if lower == 0 {
                        0
                    } else {
                        prefix[lower..].find('\n').map_or(start, |n| lower + n + 1)
                    };
                    let last = visible.last().unwrap_or(first);
                    let end =
                        last.as_ptr() as usize - self.streaming_text.as_ptr() as usize + last.len();
                    let excerpt = &self.streaming_text[begin..end];
                    let doc = markdown::Document::preview(excerpt, t);
                    stream_rows.extend(visible.into_iter().map(|s| {
                        let offset = s.as_ptr() as usize - excerpt.as_ptr() as usize;
                        (
                            stream,
                            Line::from(vec![
                                Span::raw("  "),
                                Span::raw(doc.display(offset, s, width as u16)),
                            ]),
                            Some(offset..offset + s.len()),
                        )
                    }));
                    live_markdown = Some((excerpt, doc));
                }
            }
        }
        let mut stream_rows = stream_rows.into_iter();
        let mut buttons = Vec::new();
        for i in 0..height {
            let rect = Rect::new(inner.x, inner.y + i as u16, inner.width - 1, 1);
            let (idx, line, range) = match self.transcript_index.rows.get(start + i) {
                None => {
                    let Some(row) = stream_rows.next() else { break };
                    row
                }
                Some(HistoryRow::Group(group)) => {
                    let run = &self.transcript_index.runs[*group];
                    let id = RegionId::ToolGroup(run.start);
                    frame.render_widget(run.summary(t, rect.width, self.hovered == Some(id)), rect);
                    self.hitmap.push(rect, id);
                    continue;
                }
                Some(HistoryRow::CopyTool(idx)) => {
                    let idx = *idx;
                    let mut x = rect.x + 1;
                    let inspect = if rect.width >= 41 {
                        " Inspect ↗ "
                    } else {
                        " ↗ "
                    };
                    let w = inspect.width() as u16;
                    buttons.push((
                        Rect::new(x, rect.y, w, 1),
                        inspect,
                        RegionId::InspectTool(idx),
                    ));
                    x += w + 1;
                    if rect.right().saturating_sub(x) >= 27 {
                        frame.render_widget(
                            Line::styled("Copy", t.muted_style()),
                            Rect::new(x, rect.y, 4, 1),
                        );
                        x += 5;
                    } else {
                        continue;
                    }
                    for (label, id) in [
                        (" Call ", RegionId::CopyToolCall(idx)),
                        (" Output ", RegionId::CopyToolOutput(idx)),
                        (" Both ", RegionId::CopyAnswer(idx)),
                    ] {
                        let w = label.width() as u16;
                        if x + w > rect.right() {
                            break;
                        }
                        buttons.push((Rect::new(x, rect.y, w, 1), label, id));
                        x += w + 1;
                    }
                    continue;
                }
                Some(HistoryRow::Failure(idx)) => {
                    if let TranscriptKind::Tool { detail, .. } = &self.entries[*idx].kind {
                        frame.render_widget(activity::failure(detail, t), rect);
                        self.hitmap.push(rect, RegionId::TranscriptEntry(*idx));
                    }
                    continue;
                }
                Some(HistoryRow::Header(idx) | HistoryRow::Body(idx, _)) => {
                    let idx = *idx;
                    let entry = &self.entries[idx];
                    let row = &self.transcript_index.rows[start + i];
                    let sticky = i == 0
                        && matches!(row, HistoryRow::Body(..))
                        && matches!(
                            entry.kind,
                            TranscriptKind::Tool { .. } | TranscriptKind::Thinking { .. }
                        );
                    if let HistoryRow::Body(_, range) = row
                        && !sticky
                    {
                        if matches!(entry.kind, TranscriptKind::Assistant) {
                            self.transcript_index.documents[idx]
                                .get_or_insert_with(|| markdown::Document::parse(&entry.body, t));
                        }
                        let (prefix, style) = match entry.kind {
                            TranscriptKind::User => (
                                Span::styled("▌ ", Style::new().fg(t.accent)),
                                Style::new().fg(t.text),
                            ),
                            TranscriptKind::Tool { .. } => {
                                (Span::styled("│ ", t.muted_style()), Style::new())
                            }
                            TranscriptKind::Thinking { .. } => {
                                (Span::raw("  "), t.muted_style().italic())
                            }
                            _ => (Span::raw("  "), Style::new()),
                        };
                        let raw = &entry.body[range.clone()];
                        let text = self.transcript_index.documents[idx].as_ref().map_or_else(
                            || cells::expand(raw),
                            |doc| doc.display(range.start, raw, width as u16),
                        );
                        (
                            idx,
                            Line::from(vec![prefix, Span::styled(text, style)]),
                            Some(range.clone()),
                        )
                    } else {
                        if sticky {
                            frame
                                .buffer_mut()
                                .set_style(rect, Style::new().bg(t.surface_bg));
                        }
                        let id = RegionId::TranscriptEntry(idx);
                        let hovered = self.hovered == Some(id);
                        if matches!(entry.kind, TranscriptKind::Tool { .. }) {
                            let nested = self
                                .transcript_index
                                .run_index(idx)
                                .is_some_and(|r| self.transcript_index.runs[r].grouped());
                            frame.render_widget(
                                activity::header(entry, nested, rect.width, t, hovered),
                                rect,
                            );
                            self.hitmap.push(rect, id);
                            continue;
                        }
                        let (color, prefix) = match entry.kind {
                            TranscriptKind::Thinking { expanded } => {
                                (t.secondary, if expanded { "▾" } else { "▸" })
                            }
                            TranscriptKind::Worker(_) => (t.accent, "↗"),
                            TranscriptKind::Assistant => (t.secondary, "◆"),
                            _ => (t.muted, "·"),
                        };
                        let mut header = if matches!(entry.kind, TranscriptKind::User) {
                            Line::styled(
                                "  You  ",
                                Style::new()
                                    .fg(t.on_accent())
                                    .bg(if hovered { t.hover } else { t.accent })
                                    .bold(),
                            )
                        } else {
                            Line::styled(
                                format!(" {prefix} {}", entry.title),
                                Style::new()
                                    .fg(if hovered { t.hover } else { color })
                                    .bold(),
                            )
                        };
                        if sticky {
                            header
                                .push_span(Span::styled("  · click to collapse", t.muted_style()));
                        }
                        if self.prompt_focus == Some(idx) {
                            header
                                .push_span(Span::styled("  ◀ selected prompt", t.active_border()));
                        }
                        (idx, header, None)
                    }
                }
            };
            if idx < stream && matches!(self.entries[idx].kind, TranscriptKind::User) {
                frame
                    .buffer_mut()
                    .set_style(rect, Style::new().bg(t.chip_bg));
            }
            frame.render_widget(line, rect);
            if idx == stream
                && let Some(range) = &range
                && let Some((source, doc)) = &live_markdown
            {
                doc.paint(
                    frame,
                    Rect::new(rect.x + 2, rect.y, rect.width.saturating_sub(2), 1),
                    source,
                    range.clone(),
                    t,
                );
            }
            if idx < stream {
                self.hitmap.push(rect, RegionId::TranscriptEntry(idx));
                if let TranscriptKind::Worker(id) = self.entries[idx].kind {
                    self.hitmap.push(rect, RegionId::InspectWorker(id));
                }
                if matches!(
                    self.entries[idx].kind,
                    TranscriptKind::Assistant
                        | TranscriptKind::Tool { .. }
                        | TranscriptKind::User
                        | TranscriptKind::System { .. }
                ) {
                    if let Some(range) = range {
                        let text_rect =
                            Rect::new(rect.x + 2, rect.y, rect.width.saturating_sub(2), 1);
                        self.hitmap
                            .push(text_rect, RegionId::AnswerText(idx, range.start, range.end));
                        if let Some(doc) = &self.transcript_index.documents[idx]
                            && let Some(block) = doc.paint(
                                frame,
                                text_rect,
                                &self.entries[idx].body,
                                range.clone(),
                                t,
                            )
                        {
                            let mut x = text_rect.right();
                            let used = cells::width(&self.entries[idx].body[range.clone()]);
                            let compact = usize::from(text_rect.width) < used + 21;
                            for (label, id) in [
                                (
                                    if compact { "[Copy]" } else { "[Copy code]" },
                                    RegionId::CopyCode(idx, block),
                                ),
                                (
                                    if compact { "[↗]" } else { "[Expand]" },
                                    RegionId::ExpandCode(idx, block),
                                ),
                            ] {
                                let w = label.width() as u16;
                                if usize::from(x.saturating_sub(text_rect.x))
                                    <= used + usize::from(w)
                                {
                                    break;
                                }
                                x -= w;
                                buttons.push((Rect::new(x, rect.y, w, 1), label, id));
                                x -= 1;
                            }
                        }
                        if let Some(selection) = self
                            .selection
                            .as_ref()
                            .filter(|s| s.source == Source::Entry(idx))
                            .and_then(Selection::range)
                        {
                            let from = range.start.max(selection.start);
                            let to = range.end.min(selection.end);
                            if from < to {
                                let body = &self.entries[idx].body;
                                let columns = self.transcript_index.documents[idx]
                                    .as_ref()
                                    .map_or_default(|doc| {
                                        doc.columns(
                                            range.start,
                                            &body[range.clone()],
                                            text_rect.width,
                                        )
                                    });
                                let position = |byte| {
                                    columns.column(byte, cells::width(&body[range.start..byte]))
                                };
                                let first = position(from);
                                let x = text_rect.x + first as u16;
                                let w = position(to).saturating_sub(first) as u16;
                                frame.buffer_mut().set_style(
                                    Rect::new(x, rect.y, w, 1).intersection(text_rect),
                                    t.highlight_style(),
                                );
                            }
                        }
                    } else if rect.width >= 22
                        && (matches!(self.entries[idx].kind, TranscriptKind::Assistant)
                            || matches!(self.hovered, Some(RegionId::TranscriptEntry(n) | RegionId::CopyAnswer(n)) if n == idx))
                    {
                        let id = RegionId::CopyAnswer(idx);
                        let button = Rect::new(rect.right() - 6, rect.y, 6, 1);
                        frame.render_widget(
                            Line::styled(
                                " Copy ",
                                t.pill_style(t.accent, self.hovered == Some(id)),
                            ),
                            button,
                        );
                        self.hitmap.push(button, id);
                    }
                }
            }
        }
        for (rect, label, id) in buttons {
            self.button(frame, rect, label, id, t.secondary);
        }
        if max > 0 && height > 2 {
            let track = Rect::new(inner.right() - 1, inner.y, 1, inner.height);
            let mut state = ScrollbarState::new(max + 1)
                .position(start)
                .viewport_content_length(height);
            frame.render_stateful_widget(
                Scrollbar::new(ScrollbarOrientation::VerticalRight).style(t.muted_style()),
                track,
                &mut state,
            );
            self.hitmap.push(track, RegionId::ConvScrollbarTrack);
        }
        self.chat_controls(frame, area, following);
    }

    fn chat_controls(&mut self, frame: &mut Frame<'_>, area: Rect, following: bool) {
        let wide = frame.area().width >= 76;
        let tools = !self.transcript_index.runs.is_empty();
        let prompts = !self.rewind_prompts.is_empty();
        let mut right = area.right().saturating_sub(1);
        let left = area.x + 8;
        for (show, label, id) in [
            (
                !following,
                if area.width >= 36 {
                    " ↓ Latest · End "
                } else {
                    " ↓ End "
                },
                RegionId::FollowLastButton,
            ),
            (
                wide,
                if self.focus_chat {
                    " Split "
                } else {
                    " Focus "
                },
                RegionId::FocusChat,
            ),
            (tools, " Tools ⌃L ", RegionId::Tools),
            (prompts, " Prompts ", RegionId::Prompts),
        ] {
            let width = label.width() as u16;
            if !show || right.saturating_sub(left) < width {
                continue;
            }
            right -= width;
            let rect = Rect::new(right, area.y, width, 1);
            let color = if id == RegionId::FollowLastButton {
                self.theme.accent
            } else {
                self.theme.secondary
            };
            self.button(frame, rect, label, id, color);
            right = right.saturating_sub(1);
        }
        if self.hitmap.rect_of(RegionId::Prompts).is_some() && right.saturating_sub(left) >= 7 {
            for (label, next) in [(" ↓ ", true), (" ↑ ", false)] {
                self.button(
                    frame,
                    Rect::new(right - 3, area.y, 3, 1),
                    label,
                    RegionId::CyclePrompt(next),
                    self.theme.secondary,
                );
                right -= 4;
            }
        }
    }

    fn launchers(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let actions = self.quick_actions();
        let mut remaining = actions.iter().enumerate().peekable();
        for y in area.top()..area.bottom() {
            let mut row = Vec::new();
            let mut used = 0;
            while let Some(&(idx, (label, _))) = remaining.peek() {
                let w = label.width() as u16 + 2;
                let gap = u16::from(!row.is_empty());
                if w > area.width {
                    remaining.next();
                    continue;
                }
                if used + gap + w > area.width {
                    break;
                }
                used += w + gap;
                row.push((idx, label, w));
                remaining.next();
            }
            let mut x = area.x + (area.width - used) / 2;
            for (idx, label, w) in row {
                let id = RegionId::QuickAction(idx);
                let rect = Rect::new(x, y, w, 1);
                let color = if idx == 0 {
                    self.theme.accent
                } else {
                    self.theme.text
                };
                frame.render_widget(
                    Line::styled(
                        format!(" {label} "),
                        self.theme.pill_style(color, self.hovered == Some(id)),
                    ),
                    rect,
                );
                self.hitmap.push(rect, id);
                x += w + 1;
            }
        }
    }

    fn render_start(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let t = self.theme;
        let width = area.width.saturating_sub(4).min(56);
        let left = area.x + (area.width - width) / 2;
        let tall = area.height >= 15 && width >= 36;
        let height = if tall { 14 } else { 7 };
        let top = area.y + area.height.saturating_sub(height) / 2;
        let row = |i| Rect::new(left, top + i, width, u16::from(top + i < area.bottom()));
        if tall {
            for (i, glyph) in [
                "       ◆       ",
                "    ╲     ╱    ",
                "  ╲  ╰───╯  ╱  ",
                "   ╰───────╯   ",
            ]
            .into_iter()
            .enumerate()
            {
                frame.render_widget(
                    Line::styled(
                        glyph,
                        Style::new().fg(if i % 2 == 0 { t.secondary } else { t.accent }),
                    )
                    .centered(),
                    row(i as u16),
                );
            }
        }
        let y = if tall { 5 } else { 0 };
        frame.render_widget(
            Line::styled("What shall we build?", Style::new().fg(t.text).bold()).centered(),
            row(y),
        );
        if area.height > 2 {
            let hint = if width >= 41 {
                "Type a prompt or choose a starting point"
            } else {
                "Type a prompt or pick a task"
            };
            frame.render_widget(Line::styled(hint, t.muted_style()).centered(), row(y + 1));
        }
        let first = top + y + 3;
        if first < area.bottom() {
            self.launchers(
                frame,
                Rect::new(left, first, width, (area.bottom() - first).min(3)),
            );
        }
        if tall {
            let cp = &self.control_plane;
            let stats: Vec<String> = [
                (cp.crewmates.len(), "crew"),
                (cp.missions.len(), "missions"),
                (cp.pending_cards.len(), "waiting for you"),
            ]
            .into_iter()
            .filter(|(count, _)| *count > 0)
            .map(|(count, label)| format!("{count} {label}"))
            .collect();
            if !stats.is_empty() {
                frame.render_widget(
                    Line::styled(stats.join("  ·  "), t.muted_style()).centered(),
                    row(12),
                );
            }
        }
        if area.height >= 9 && width >= 11 {
            let shortcuts = [
                ("⌃K Commands", RegionId::OpenPalette),
                ("⌃B Inbox", RegionId::OpenInbox),
                ("⌃O Sessions", RegionId::OpenSessions),
            ];
            let mut used = 0;
            let visible: Vec<_> = shortcuts
                .into_iter()
                .filter(|(label, id)| {
                    let cells = label.width() as u16 + if used > 0 { 3 } else { 0 };
                    if self.hitmap.rect_of(*id).is_some() || used + cells > width {
                        return false;
                    }
                    used += cells;
                    true
                })
                .collect();
            if visible.is_empty() {
                return;
            }
            let visible = visible.as_slice();
            let mut x = left + width.saturating_sub(used) / 2;
            for &(label, id) in visible {
                let rect = Rect::new(x, area.bottom() - 1, label.width() as u16, 1);
                let style = if self.hovered == Some(id) {
                    t.hover_border().underlined()
                } else {
                    Style::new().fg(t.secondary)
                };
                frame.render_widget(Line::styled(label, style), rect);
                self.hitmap.push(rect, id);
                x = rect.right() + 3;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expected(text: &str, width: usize) -> Vec<String> {
        cell_rows(text, width).map(ToOwned::to_owned).collect()
    }

    fn actual(wrap: &StreamWrap, text: &str) -> Vec<String> {
        wrap.rows_in(text, 0, wrap.count())
            .into_iter()
            .map(ToOwned::to_owned)
            .collect()
    }

    #[test]
    fn incremental_wrapping_matches_wrapping_the_whole_text() {
        let samples = [
            "plain words that wrap at a small width\nsecond line\n\nfourth",
            "wide characters 日本語のテキストが折り返されます and emoji 👨‍👩‍👧 mixed in\nx",
            "exactly4\nabcd\nabcd\n",
            "tabs\tand\r\ncrlf lines\r\nend",
        ];
        for sample in samples {
            for width in [1, 3, 4, 7, 20] {
                // Grow the text a few bytes at a time, like streamed deltas.
                let mut wrap = StreamWrap::default();
                let mut grown = String::new();
                for ch in sample.chars() {
                    grown.push(ch);
                    wrap.sync(&grown, width);
                    assert_eq!(
                        actual(&wrap, &grown),
                        expected(&grown, width),
                        "width {width}, text {grown:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn rows_break_at_spaces_instead_of_inside_words() {
        let text = "The conversation pane wraps at the column limit instead of at word boundaries.";
        // At least as wide as the longest word ("conversation" is 12 cells), so none is cut.
        for width in [12, 14, 17, 30] {
            let rows: Vec<&str> = cell_rows(text, width).collect();
            assert_eq!(
                rows.concat(),
                text,
                "width {width}: the rows cover the text"
            );
            let (last, rest) = rows.split_last().unwrap();
            for row in rest {
                assert!(row.ends_with(' '), "width {width}: {row:?} cuts a word");
                assert!(row.trim_end().width() <= width, "width {width}: {row:?}");
            }
            assert!(last.width() <= width, "width {width}: {last:?}");
        }
    }

    #[test]
    fn a_long_path_breaks_after_a_slash_and_a_long_word_is_cut() {
        let path = "/Users/developer01/work/sample/exports/screenshots/one.png";
        let rows: Vec<&str> = cell_rows(path, 20).collect();
        assert_eq!(rows.concat(), path);
        for row in &rows[..rows.len() - 1] {
            assert!(row.ends_with('/'), "{row:?}");
            assert!(row.width() <= 20, "{row:?}");
        }
        let word = "x".repeat(25);
        let rows: Vec<&str> = cell_rows(&word, 10).collect();
        assert_eq!(rows, ["xxxxxxxxxx", "xxxxxxxxxx", "xxxxx"]);
    }

    #[test]
    fn a_row_never_starts_with_nothing_to_show_and_always_makes_progress() {
        for text in [
            "   indented words here",
            "a b c d e f g",
            "   ",
            "\u{3000}\u{3000}x",
        ] {
            for width in 1..8 {
                let rows: Vec<&str> = cell_rows(text, width).collect();
                assert_eq!(rows.concat(), text, "width {width}");
                assert!(
                    rows.iter().all(|r| !r.is_empty()),
                    "width {width}: {rows:?}"
                );
            }
        }
    }

    #[test]
    fn replacing_the_text_resets_the_rows() {
        let mut wrap = StreamWrap::default();
        let first = "one\ntwo\nthree\nfour";
        wrap.sync(first, 10);
        let second = "ONE\nTWO\nTHREE\nFOUR\nfive";
        wrap.sync(second, 10);
        assert_eq!(actual(&wrap, second), expected(second, 10));
    }

    #[test]
    fn tail_returns_the_last_rows() {
        let mut wrap = StreamWrap::default();
        let text = (0..100)
            .map(|n| format!("row {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(wrap.tail(&text, 40, 3), ["row 97", "row 98", "row 99"]);
    }
}
