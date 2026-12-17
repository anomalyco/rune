//! Live-engine batch resolution: UTF-8 / UTF-16 column checks, no-op skipping, same-line merging,
//! and reading the native change list back from guest memory.

use std::borrow::Cow;

use crate::Wasm;

use super::super::query::live_line_str;
use super::super::types::{EditRange, line_ending_from_flags};
use super::super::{EditError, LineChange, SessionEdit};
use super::{
    ResolvedEdit, append_merged, checked_byte_to_utf16, checked_utf16_to_byte,
    sort_and_check_overlaps,
};

pub(super) fn read_changes(wasm: &mut Wasm) -> Vec<LineChange> {
    let base = wasm.live_changes_ptr() as u32 as usize;
    let Some(header) = wasm.read_guest_fixed::<4>(base) else {
        return Vec::new();
    };
    let count = u32::from_le_bytes(header) as usize;
    if count == 0 {
        return Vec::new();
    }
    let Some(body_len) = count.checked_mul(16) else {
        return Vec::new();
    };
    let Some(body_start) = base.checked_add(4) else {
        return Vec::new();
    };
    let Some(body) = wasm.read_guest(body_start, body_len) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(count);
    for c in body.as_chunks::<16>().0 {
        let w = |o: usize| u32::from_le_bytes([c[o], c[o + 1], c[o + 2], c[o + 3]]) as usize;
        out.push(LineChange { old_lines: w(0)..w(4), new_lines: w(8)..w(12) });
    }
    out
}

pub(super) fn resolve_and_merge_live<'a>(
    wasm: &mut Wasm,
    line_count: usize,
    edits: &[SessionEdit<'a>],
) -> Result<Vec<ResolvedEdit<'a>>, EditError> {
    let mut items = Vec::with_capacity(edits.len());
    for edit in edits {
        let (sl, sc_u16, sc_byte, el, ec_u16, ec_byte) = match edit.range {
            EditRange::LineBytes { start, end } => {
                if start.line >= line_count {
                    return Err(EditError::LineOutOfBounds { line: start.line, line_count });
                }
                if end.line >= line_count {
                    return Err(EditError::LineOutOfBounds { line: end.line, line_count });
                }
                let s_u16_len = wasm.live_line_len(start.line as i32) as u32 as usize;
                let s_text = live_line_str(wasm, start.line).ok_or(EditError::Faulted)?;
                let sc_u16 = checked_byte_to_utf16(start.line, s_text, Some(s_u16_len), start.byte)?;
                let e_u16_len = wasm.live_line_len(end.line as i32) as u32 as usize;
                let e_text = live_line_str(wasm, end.line).ok_or(EditError::Faulted)?;
                let ec_u16 = checked_byte_to_utf16(end.line, e_text, Some(e_u16_len), end.byte)?;
                if (start.line, start.byte) > (end.line, end.byte) {
                    return Err(EditError::InvertedRange);
                }
                (start.line, sc_u16, start.byte, end.line, ec_u16, end.byte)
            }
            EditRange::Utf16 { start, end } => {
                if start.line >= line_count {
                    return Err(EditError::LineOutOfBounds { line: start.line, line_count });
                }
                if end.line >= line_count {
                    return Err(EditError::LineOutOfBounds { line: end.line, line_count });
                }
                let s_u16_len = wasm.live_line_len(start.line as i32) as u32 as usize;
                let s_text = live_line_str(wasm, start.line).ok_or(EditError::Faulted)?;
                let sc_byte = checked_utf16_to_byte(start.line, s_text, Some(s_u16_len), start.unit)?;
                let e_u16_len = wasm.live_line_len(end.line as i32) as u32 as usize;
                let e_text = live_line_str(wasm, end.line).ok_or(EditError::Faulted)?;
                let ec_byte = checked_utf16_to_byte(end.line, e_text, Some(e_u16_len), end.unit)?;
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
    merge_resolved_live(wasm, items)
}

pub(in crate::session) fn merge_resolved_live<'a>(
    wasm: &mut Wasm,
    items: Vec<ResolvedEdit<'a>>,
) -> Result<Vec<ResolvedEdit<'a>>, EditError> {
    let mut merged: Vec<ResolvedEdit<'a>> = Vec::with_capacity(items.len());
    for e in items {
        if is_noop_live(wasm, &e)? {
            continue;
        }
        // The native `liveApplyEdits` batch contract requires at most one entry ending/starting
        // on the same line, matching `@pierre/highlights`'s host batch preparation.
        if let Some(prev) = merged.last_mut()
            && prev.el == e.sl
        {
            let gap = live_line_str(wasm, e.sl)
                .and_then(|s| s.get(prev.ec_byte..e.sc_byte))
                .ok_or(EditError::Faulted)?;
            append_merged(&mut prev.new_text, gap, &e.new_text);
            prev.el = e.el;
            prev.ec_u16 = e.ec_u16;
            prev.ec_byte = e.ec_byte;
        } else {
            merged.push(e);
        }
    }
    Ok(merged)
}

pub(super) fn removed_bytes_live(wasm: &mut Wasm, e: &ResolvedEdit<'_>) -> usize {
    if e.sl == e.el {
        return e.ec_byte - e.sc_byte;
    }
    let first_len = wasm.live_line_byte_len(e.sl as i32) as u32 as usize;
    let first_term = line_ending_from_flags(wasm.live_line_flags(e.sl as i32)).len_bytes();
    let mut total = (first_len - e.sc_byte) + first_term;
    for l in (e.sl + 1)..e.el {
        let li = l as i32;
        total += wasm.live_line_byte_len(li) as u32 as usize;
        total += line_ending_from_flags(wasm.live_line_flags(li)).len_bytes();
    }
    total + e.ec_byte
}

fn is_noop_live(wasm: &mut Wasm, e: &ResolvedEdit<'_>) -> Result<bool, EditError> {
    let range_bytes = removed_bytes_live(wasm, e);
    if range_bytes != e.new_text.len() {
        return Ok(false);
    }
    if range_bytes == 0 {
        return Ok(true);
    }
    let target = e.new_text.as_bytes();
    let mut offset = 0usize;
    for line in e.sl..=e.el {
        let text = live_line_str(wasm, line).ok_or(EditError::Faulted)?;
        let a = if line == e.sl { e.sc_byte } else { 0 };
        let b = if line == e.el { e.ec_byte } else { text.len() };
        let slice = text.get(a..b).ok_or(EditError::Faulted)?;
        if !target.get(offset..).is_some_and(|t| t.starts_with(slice.as_bytes())) {
            return Ok(false);
        }
        offset += slice.len();
        if line < e.el {
            let term = line_ending_from_flags(wasm.live_line_flags(line as i32)).as_str();
            if !target.get(offset..).is_some_and(|t| t.starts_with(term.as_bytes())) {
                return Ok(false);
            }
            offset += term.len();
        }
    }
    Ok(offset == target.len())
}
