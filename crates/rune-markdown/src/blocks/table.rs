//! GFM §4.10 pipe-table delimiter-row and cell-row splitting.

use alloc::vec::Vec;

use crate::event::Alignment;
use crate::util::trim_span;

use super::html::find_byte;

/// Maximum number of columns parsed in a single GFM table.
pub(crate) const MAX_TABLE_COLUMNS: usize = 1024;

/// Maximum number of automatically padded (missing trailing) empty cells emitted per
/// GFM table, matching `pulldown-cmark`'s `MAX_AUTOCOMPLETED_CELLS`.
pub(crate) const MAX_AUTOCOMPLETED_CELLS: usize = 1 << 18;

/// Raw (pipe-delimited) and trimmed source slices for one cell in a GFM table row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TableCellSlice {
    pub(crate) raw_start: usize,
    pub(crate) raw_end: usize,
    pub(crate) start: usize,
    pub(crate) end: usize,
    /// True when the cell contains at least one backslash-escaped pipe (`\|`).
    pub(crate) has_escaped_pipe: bool,
}

/// Parses a GFM table delimiter row (e.g. `| :--- | :---: | ---: |`).
///
/// Returns `None` if the line lacks a `|`, any cell is not `:?-{1,}:?`, or the row has
/// more than [`MAX_TABLE_COLUMNS`] columns (stopping as soon as column
/// `MAX_TABLE_COLUMNS + 1` begins).
pub(crate) fn parse_delimiter_row(line: &str) -> Option<Vec<Alignment>> {
    let bytes = line.as_bytes();
    let (s, e, has_leading_pipe, has_trailing_pipe) = strip_outer_pipes(bytes, 0, bytes.len());
    let had_outer_pipe = has_leading_pipe || has_trailing_pipe;
    let first_pipe = find_byte(&bytes[s..e], b'|');
    if !had_outer_pipe && first_pipe.is_none() {
        return None;
    }
    let mut aligns = Vec::new();
    let mut cell_start = s;
    let mut next_pipe = first_pipe.map(|rel| s + rel);
    while let Some(i) = next_pipe {
        if i > s && bytes[i - 1] == b'\\' {
            return None;
        }
        // An unescaped pipe inside `s..e` terminates the current cell and starts
        // another, so `MAX_TABLE_COLUMNS - 1` completed cells already implies at
        // least `MAX_TABLE_COLUMNS + 1` columns.
        if aligns.len() + 1 >= MAX_TABLE_COLUMNS {
            return None;
        }
        aligns.push(parse_delimiter_cell(bytes, cell_start, i)?);
        cell_start = i + 1;
        next_pipe = find_byte(&bytes[cell_start..e], b'|').map(|rel| cell_start + rel);
    }
    aligns.push(parse_delimiter_cell(bytes, cell_start, e)?);
    Some(aligns)
}

fn parse_delimiter_cell(bytes: &[u8], cell_start: usize, cell_end: usize) -> Option<Alignment> {
    let (cs, ce) = trim_span(bytes, cell_start, cell_end);
    if cs >= ce {
        return None;
    }
    let slice = &bytes[cs..ce];
    let left = slice[0] == b':';
    let right = slice.len() > 1 && slice[slice.len() - 1] == b':';
    let mid_start = usize::from(left);
    let mid_end = slice.len() - usize::from(right);
    if mid_start >= mid_end || !slice[mid_start..mid_end].iter().all(|&b| b == b'-') {
        return None;
    }
    Some(match (left, right) {
        (true, true) => Alignment::Center,
        (true, false) => Alignment::Left,
        (false, true) => Alignment::Right,
        (false, false) => Alignment::None,
    })
}

fn strip_outer_pipes(bytes: &[u8], start: usize, end: usize) -> (usize, usize, bool, bool) {
    let (mut s, mut e) = trim_span(bytes, start, end);
    let has_leading_pipe = s < e && bytes[s] == b'|';
    if has_leading_pipe {
        s += 1;
    }
    let has_trailing_pipe = e > s && bytes[e - 1] == b'|' && !(e - 1 > s && bytes[e - 2] == b'\\');
    if has_trailing_pipe {
        e -= 1;
    }
    (s, e, has_leading_pipe, has_trailing_pipe)
}

/// Splits a non-blank GFM table row `src[start..end]` on unescaped `|` delimiters,
/// stripping optional single outer pipes and trimming ASCII spaces/tabs per cell.
///
/// Matches `pulldown-cmark` 0.13: any `|` immediately preceded by `\` stays inside
/// the cell regardless of backslash parity (including `\\|`). When `out` is `Some`,
/// appends at most `max_cols.min(MAX_TABLE_COLUMNS)` cells into it; returns the column
/// count capped at `cap + 1`, stopping early once the row exceeds `cap`.
pub(crate) fn split_table_row_into(
    src: &str,
    start: usize,
    end: usize,
    max_cols: usize,
    mut out: Option<&mut Vec<TableCellSlice>>,
) -> usize {
    let cap = max_cols.min(MAX_TABLE_COLUMNS);
    if cap == 0 {
        return 1;
    }
    let bytes = src.as_bytes();
    let (s, e, _, has_trailing_pipe) = strip_outer_pipes(bytes, start, end);
    let mut count = 0usize;
    let mut cell_start = s;
    let mut has_escaped = false;
    let mut cursor = s;
    while let Some(rel) = find_byte(&bytes[cursor..e], b'|') {
        let i = cursor + rel;
        if i > s && bytes[i - 1] == b'\\' {
            has_escaped = true;
        } else {
            if let Some(cells) = out.as_deref_mut() {
                let (cs, ce) = trim_span(bytes, cell_start, i);
                cells.push(TableCellSlice {
                    raw_start: cell_start,
                    raw_end: i,
                    start: cs,
                    end: ce,
                    has_escaped_pipe: has_escaped,
                });
            }
            count += 1;
            if count >= cap {
                return cap + 1;
            }
            cell_start = i + 1;
            has_escaped = false;
        }
        cursor = i + 1;
    }
    if let Some(cells) = out {
        let (cs, ce) = trim_span(bytes, cell_start, e);
        cells.push(TableCellSlice {
            raw_start: cell_start,
            raw_end: if has_trailing_pipe { e } else { end },
            start: cs,
            end: ce,
            has_escaped_pipe: has_escaped,
        });
    }
    count + 1
}
