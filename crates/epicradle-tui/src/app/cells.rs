//! Keep byte offsets in the original string. Only expand tabs at paint time.
use std::borrow::Cow;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const TAB: usize = 4;

pub(super) fn advance(column: usize, grapheme: &str) -> usize {
    if grapheme == "\t" {
        TAB - column % TAB
    } else {
        grapheme.width()
    }
}

pub(super) fn width(text: &str) -> usize {
    end_column(text, 0)
}

pub(super) fn end_column(text: &str, start: usize) -> usize {
    if !text.contains('\t') {
        return start + text.width();
    }
    text.graphemes(true)
        .fold(start, |col, g| col + advance(col, g))
}

pub(super) fn expand(text: &str) -> Cow<'_, str> {
    if !text.contains('\t') {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut col = 0;
    for g in text.graphemes(true) {
        let n = advance(col, g);
        if g == "\t" {
            out.push_str(&"    "[..n]);
        } else {
            out.push_str(g);
        }
        col = if g.ends_with('\n') { 0 } else { col + n };
    }
    Cow::Owned(out)
}
