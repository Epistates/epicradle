//! Question clipboard targets and the tail-following reply field.
use super::{Model, RegionId, cell_rows, cells, conversation};
use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use ratatui::{Frame, layout::Rect, text::Line};

/// Use Markdown's code contents, not screen rows or the fence's language tag.
/// Drop the closing fence's line break so a shell paste doesn't press Enter.
pub(super) fn snippets(prompt: &str) -> Vec<String> {
    let mut snippets = Vec::new();
    let mut block = None;
    for event in Parser::new(prompt) {
        match event {
            Event::Code(code) => snippets.push(code.into_string()),
            Event::Start(Tag::CodeBlock(_)) => block = Some(String::new()),
            Event::Text(text) => {
                if let Some(body) = &mut block {
                    body.push_str(&text);
                }
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some(mut body) = block.take() {
                    body.truncate(body.trim_end_matches(['\r', '\n']).len());
                    snippets.push(body);
                }
            }
            _ => {}
        }
    }
    snippets.retain(|s| !s.trim().is_empty());
    snippets
}

impl Model {
    pub(super) fn reply_rows(
        &self,
        typed: &str,
        hint: &str,
        width: usize,
        limit: usize,
    ) -> Vec<Line<'static>> {
        let text = if typed.is_empty() && cells::width(hint) + 3 <= width {
            format!("{hint}: ▏")
        } else {
            format!("{typed}▏")
        };
        let rows: Vec<_> = cell_rows(&text, width).collect();
        let start = rows.len().saturating_sub(limit);
        rows[start..]
            .iter()
            .map(|row| Line::styled(cells::expand(row).into_owned(), self.theme.muted_style()))
            .collect()
    }

    pub(super) fn question_targets(
        &mut self,
        frame: &mut Frame<'_>,
        body: Rect,
        prompt: &str,
        rows: &[std::ops::Range<usize>],
        count: usize,
    ) {
        let selected = self
            .selection
            .as_ref()
            .filter(|s| {
                self.pending_approval
                    .as_ref()
                    .is_some_and(|ap| s.source == conversation::Source::Question(ap.call_id))
            })
            .and_then(conversation::Selection::range);
        for y in 0..body.height {
            let index = self.approval_scroll + usize::from(y);
            let rect = Rect::new(body.x, body.y + y, body.width, 1);
            if let Some(range) = rows.get(index) {
                self.hitmap
                    .push(rect, RegionId::QuestionText(range.start, range.end));
                if let Some(selection) = &selected {
                    let left = range.start.max(selection.start);
                    let right = range.end.min(selection.end);
                    if left < right {
                        let x = |byte| {
                            cells::width(&prompt[range.start..byte]).min(usize::from(rect.width))
                                as u16
                        };
                        let start = x(left);
                        frame.buffer_mut().set_style(
                            Rect::new(rect.x + start, rect.y, x(right).saturating_sub(start), 1),
                            self.theme.highlight_style(),
                        );
                    }
                }
            } else if index - rows.len() < count {
                let i = index - rows.len();
                self.button(
                    frame,
                    Rect::new(rect.x, rect.y, rect.width.min(9), 1),
                    "Copy code",
                    RegionId::CopyQuestion(Some(i)),
                    self.theme.secondary,
                );
            }
        }
    }
}
