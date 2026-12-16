//! Lightweight `Lang::PLAIN` storage: line splitting and batch edits over an owned `String`.

use std::borrow::Cow;

use super::super::types::EditRange;
use super::super::{EditError, LineChange, LineEnding, SessionEdit};
use super::{
    ResolvedEdit, append_merged, checked_byte_to_utf16, checked_utf16_to_byte,
    push_coalesced_line_change, sort_and_check_overlaps,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::session) struct PlainLine {
    pub(in crate::session) start: usize,
    pub(in crate::session) end: usize,
    pub(in crate::session) ending: LineEnding,
}

pub(in crate::session) struct PlainDoc {
    pub(in crate::session) text: String,
    pub(in crate::session) lines: Vec<PlainLine>,
}

impl PlainDoc {
    pub(in crate::session) fn new(src: &str) -> Self {
        let text = src.to_owned();
        let lines = split_plain_lines(&text);
        Self { text, lines }
    }

    pub(in crate::session) fn line_str(&self, line: usize) -> Option<&str> {
        let l = self.lines.get(line)?;
        Some(&self.text[l.start..l.end])
    }

    pub(in crate::session) fn memory_bytes(&self) -> usize {
        self.text.capacity() + self.lines.capacity() * size_of::<PlainLine>()
    }

    pub(in crate::session) fn line_of_byte(&self, byte: usize) -> usize {
        let clamped = byte.min(self.text.len());
        let idx = self.lines.partition_point(|l| l.start <= clamped);
        idx.saturating_sub(1)
    }
}

fn split_plain_lines(src: &str) -> Vec<PlainLine> {
    let bytes = src.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\n' => {
                lines.push(PlainLine { start, end: i, ending: LineEnding::Lf });
                i += 1;
                start = i;
            }
            b'\r' => {
                if bytes.get(i + 1) == Some(&b'\n') {
                    lines.push(PlainLine { start, end: i, ending: LineEnding::Crlf });
                    i += 2;
                } else {
                    lines.push(PlainLine { start, end: i, ending: LineEnding::Cr });
                    i += 1;
                }
                start = i;
            }
            _ => i += 1,
        }
    }
    lines.push(PlainLine { start, end: bytes.len(), ending: LineEnding::None });
    lines
}

pub(super) fn apply_edits_plain(
    doc: &mut PlainDoc,
    edits: &[SessionEdit<'_>],
) -> Result<Vec<LineChange>, EditError> {
    let line_count = doc.lines.len();
    let mut items = Vec::with_capacity(edits.len());
    for edit in edits {
        let (sl, sc_u16, sc_byte, el, ec_u16, ec_byte) = match edit.range {
            EditRange::LineBytes { start, end } => {
                let s_text = doc
                    .line_str(start.line)
                    .ok_or(EditError::LineOutOfBounds { line: start.line, line_count })?;
                let sc_u16 = checked_byte_to_utf16(start.line, s_text, None, start.byte)?;
                let e_text = doc
                    .line_str(end.line)
                    .ok_or(EditError::LineOutOfBounds { line: end.line, line_count })?;
                let ec_u16 = checked_byte_to_utf16(end.line, e_text, None, end.byte)?;
                if (start.line, start.byte) > (end.line, end.byte) {
                    return Err(EditError::InvertedRange);
                }
                (start.line, sc_u16, start.byte, end.line, ec_u16, end.byte)
            }
            EditRange::Utf16 { start, end } => {
                let s_text = doc
                    .line_str(start.line)
                    .ok_or(EditError::LineOutOfBounds { line: start.line, line_count })?;
                let sc_byte = checked_utf16_to_byte(start.line, s_text, None, start.unit)?;
                let e_text = doc
                    .line_str(end.line)
                    .ok_or(EditError::LineOutOfBounds { line: end.line, line_count })?;
                let ec_byte = checked_utf16_to_byte(end.line, e_text, None, end.unit)?;
                if (start.line, start.unit) > (end.line, end.unit) {
                    return Err(EditError::InvertedRange);
                }
                (start.line, start.unit, sc_byte, end.line, end.unit, ec_byte)
            }
        };
        items.push(ResolvedEdit {
            sl,
            sc_u16,
            sc_byte,
            el,
            ec_u16,
            ec_byte,
            new_text: Cow::Borrowed(edit.new_text),
        });
    }
    sort_and_check_overlaps(&mut items)?;

    let mut merged: Vec<ResolvedEdit<'_>> = Vec::with_capacity(items.len());
    for e in items {
        let a = doc.lines[e.sl].start + e.sc_byte;
        let b = doc.lines[e.el].start + e.ec_byte;
        if doc.text[a..b] == *e.new_text {
            continue;
        }
        if let Some(prev) = merged.last_mut()
            && prev.el == e.sl
        {
            let gap_start = doc.lines[e.sl].start + prev.ec_byte;
            let gap_end = doc.lines[e.sl].start + e.sc_byte;
            append_merged(&mut prev.new_text, &doc.text[gap_start..gap_end], &e.new_text);
            prev.el = e.el;
            prev.ec_u16 = e.ec_u16;
            prev.ec_byte = e.ec_byte;
        } else {
            merged.push(e);
        }
    }
    if merged.is_empty() {
        return Ok(Vec::new());
    }

    let mut next_text = String::with_capacity(doc.text.len());
    let mut spans = Vec::with_capacity(merged.len());
    let mut cur = 0usize;
    for e in &merged {
        let a = doc.lines[e.sl].start + e.sc_byte;
        let b = doc.lines[e.el].start + e.ec_byte;
        next_text.push_str(&doc.text[cur..a]);
        let coalesces_prev_cr = e.sl > 0
            && e.sc_byte == 0
            && next_text.ends_with('\r')
            && (e.new_text.starts_with('\n')
                || (e.new_text.is_empty() && doc.text[b..].starts_with('\n')));
        let (old_start, new_start_byte) = if coalesces_prev_cr {
            (e.sl - 1, next_text.len() - 1)
        } else {
            (e.sl, next_text.len())
        };
        next_text.push_str(&e.new_text);
        let new_end_byte = next_text.len();
        spans.push((old_start..e.el + 1, new_start_byte, new_end_byte));
        cur = b;
    }
    next_text.push_str(&doc.text[cur..]);
    doc.text = next_text;
    doc.lines = split_plain_lines(&doc.text);

    let mut changes = Vec::with_capacity(spans.len());
    for (old_lines, new_start_byte, new_end_byte) in spans {
        let ns = doc.line_of_byte(new_start_byte);
        let ne = (doc.line_of_byte(new_end_byte) + 1).min(doc.lines.len());
        push_coalesced_line_change(&mut changes, old_lines, ns..ne);
    }
    Ok(changes)
}
