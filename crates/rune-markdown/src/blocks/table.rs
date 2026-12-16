//! GFM §4.10 pipe-table delimiter-row and cell-row splitting.

use alloc::vec::Vec;

use crate::event::Alignment;
use crate::util::trim_span;

/// Maximum number of columns parsed in a single GFM table.
pub(crate) const MAX_TABLE_COLUMNS: usize = 1024;

/// Maximum number of automatically padded (missing trailing) empty cells emitted per
/// GFM table, matching `pulldown-cmark`'s `MAX_AUTOCOMPLETED_CELLS`.
pub(crate) const MAX_AUTOCOMPLETED_CELLS: usize = 1 << 18;

/// Raw (pipe-delimited) and trimmed source slices for one cell in a GFM table row.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TableCellSlice {
    pub(crate) raw_start: usize,
    pub(crate) raw_end: usize,
    pub(crate) start: usize,
    pub(crate) end: usize,
    /// True when the cell contains at least one backslash-escaped pipe (`\|`).
    pub(crate) has_escaped_pipe: bool,
}

/// Parses a GFM table delimiter row (e.g. `| :--- | :---: | ---: |`).
/// Returns `None` if the line lacks a `|` or any cell is not `:?-{1,}:?`.
pub(crate) fn parse_delimiter_row(line: &str) -> Option<Vec<Alignment>> {
    let bytes = line.as_bytes();
    if !bytes.contains(&b'|') {
        return None;
    }
    let cells = split_table_row(line, 0, bytes.len());
    if cells.is_empty() {
        return None;
    }
    let mut aligns = Vec::with_capacity(cells.len());
    for cell in cells {
        if cell.has_escaped_pipe || cell.start >= cell.end {
            return None;
        }
        let slice = &bytes[cell.start..cell.end];
        let left = slice[0] == b':';
        let right = slice.len() > 1 && slice[slice.len() - 1] == b':';
        let mid_start = usize::from(left);
        let mid_end = slice.len() - usize::from(right);
        if mid_start >= mid_end || !slice[mid_start..mid_end].iter().all(|&b| b == b'-') {
            return None;
        }
        let align = match (left, right) {
            (true, true) => Alignment::Center,
            (true, false) => Alignment::Left,
            (false, true) => Alignment::Right,
            (false, false) => Alignment::None,
        };
        aligns.push(align);
    }
    Some(aligns)
}

/// Splits a non-blank GFM table row `src[start..end]` on unescaped `|` delimiters,
/// stripping optional single outer pipes and trimming ASCII spaces/tabs per cell.
///
/// Matches `pulldown-cmark` 0.13: any `|` immediately preceded by `\` stays inside
/// the cell regardless of backslash parity (including `\\|`).
pub(crate) fn split_table_row(src: &str, start: usize, end: usize) -> Vec<TableCellSlice> {
    let bytes = src.as_bytes();
    let (mut s, mut e) = trim_span(bytes, start, end);
    if s < e && bytes[s] == b'|' {
        s += 1;
    }
    let has_trailing_pipe = e > s && bytes[e - 1] == b'|' && !(e - 1 > s && bytes[e - 2] == b'\\');
    if has_trailing_pipe {
        e -= 1;
    }
    let mut cells = Vec::new();
    let mut cell_start = s;
    let mut has_escaped = false;
    let mut i = s;
    while i < e {
        if bytes[i] == b'|' {
            if i > s && bytes[i - 1] == b'\\' {
                has_escaped = true;
            } else {
                let (cs, ce) = trim_span(bytes, cell_start, i);
                cells.push(TableCellSlice {
                    raw_start: cell_start,
                    raw_end: i,
                    start: cs,
                    end: ce,
                    has_escaped_pipe: has_escaped,
                });
                if cells.len() >= MAX_TABLE_COLUMNS {
                    return cells;
                }
                cell_start = i + 1;
                has_escaped = false;
            }
        }
        i += 1;
    }
    let (cs, ce) = trim_span(bytes, cell_start, e);
    cells.push(TableCellSlice {
        raw_start: cell_start,
        raw_end: if has_trailing_pipe { e } else { end },
        start: cs,
        end: ce,
        has_escaped_pipe: has_escaped,
    });
    cells
}
