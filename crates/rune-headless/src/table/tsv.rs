//! Spreadsheet-compatible 2D TSV (tab-separated values) serializer and parser for rectangular
//! grid copy/paste operations, cleanly preserving quoted tabs, newlines, and embedded quotes.

use std::ops::ControlFlow;

use super::CellCoord;

/// Maximum number of cells expanded by a single `1 × 1` TSV fill-paste in
/// [`plan_tsv_paste_in_range`].
pub(super) const MAX_TSV_FILL_CELLS: usize = 1_048_576;

/// Maximum total duplicated cell-text bytes expanded by a single `1 × 1` TSV fill-paste in
/// [`plan_tsv_paste_in_range`] (32 MiB, matching the clipboard format cap).
pub(super) const MAX_TSV_FILL_BYTES: usize = 32 * 1024 * 1024;

/// Upper bound (1 MiB) on the heuristic initial buffer reservation in [`format_tsv_range`].
const MAX_TSV_RANGE_RESERVE: usize = 1 << 20;

const SWAR_LO: u64 = 0x0101_0101_0101_0101;
const SWAR_HI: u64 = 0x8080_8080_8080_8080;
const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7f;

/// Sets bit 7 of each byte lane iff that lane equals `b` (strictly carry-free across lanes).
#[inline]
const fn swar_eq_byte(w: u64, b: u8) -> u64 {
    let x = w ^ ((b as u64) * SWAR_LO);
    !((x & SWAR_LO7).wrapping_add(SWAR_LO7) | x) & SWAR_HI
}

/// Returns the byte offset of the first matching ASCII byte in `bytes` via an 8-byte SWAR scan.
#[inline]
fn swar_find(
    bytes: &[u8],
    word_mask: impl Fn(u64) -> u64,
    byte_pred: impl Fn(u8) -> bool,
) -> Option<usize> {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let mask = word_mask(u64::from_le_bytes(*chunk));
        if mask != 0 {
            return Some(idx * 8 + (mask.trailing_zeros() / 8) as usize);
        }
    }
    tail.iter().position(|&b| byte_pred(b)).map(|lane| chunks.len() * 8 + lane)
}

/// Returns the offset of the first TSV field or row delimiter (`\t`, `\n`, or `\r`) in `bytes`.
#[inline]
fn find_tsv_delim(bytes: &[u8]) -> Option<usize> {
    swar_find(
        bytes,
        |w| swar_eq_byte(w, b'\t') | swar_eq_byte(w, b'\n') | swar_eq_byte(w, b'\r'),
        |b| matches!(b, b'\t' | b'\n' | b'\r'),
    )
}

/// Returns the offset of the first byte requiring TSV quoting (`\t`, `\n`, `\r`, or `"`).
#[inline]
fn find_tsv_special(bytes: &[u8]) -> Option<usize> {
    swar_find(
        bytes,
        |w| {
            swar_eq_byte(w, b'\t')
                | swar_eq_byte(w, b'\n')
                | swar_eq_byte(w, b'\r')
                | swar_eq_byte(w, b'"')
        },
        |b| matches!(b, b'\t' | b'\n' | b'\r' | b'"'),
    )
}

/// Returns the offset of the first `"` byte in `bytes`.
#[inline]
fn find_quote(bytes: &[u8]) -> Option<usize> {
    swar_find(bytes, |w| swar_eq_byte(w, b'"'), |b| b == b'"')
}

/// Borrowed span of a single parsed TSV field inside the input string.
///
/// Materialization is deferred so clipping callers such as [`plan_tsv_paste_in_range`] skip heap
/// allocations for off-grid cells, including quoted multiline fields.
#[derive(Clone, Copy)]
enum TsvField<'a> {
    /// Contiguous slice with no `""` escapes or trailing post-quote text (covers unquoted fields
    /// and simple `"..."` fields).
    Plain(&'a str),
    /// Quoted body immediately after the opening `"` containing exactly `escapes` doubled `""`
    /// pairs, plus any unquoted trailing slice before the next delimiter or EOF.
    Quoted { body: &'a str, tail: &'a str, escapes: usize },
}

impl TsvField<'_> {
    #[inline]
    fn into_string(self) -> String {
        match self {
            Self::Plain(s) => String::from(s),
            Self::Quoted { body, tail, escapes } => {
                let mut out = String::with_capacity(body.len() - escapes + tail.len());
                let mut rest = body;
                while let Some(q) = find_quote(rest.as_bytes()) {
                    out.push_str(&rest[..q]);
                    out.push('"');
                    // `scan_field` retains a `"` inside `body` only as part of a `""` pair.
                    rest = &rest[q + 2..];
                }
                out.push_str(rest);
                out.push_str(tail);
                out
            }
        }
    }
}

/// Scans one TSV field starting at UTF-8 boundary `start`, returning its deferred [`TsvField`] and
/// the byte offset of the terminating delimiter (`\t`, `\r`, or `\n`) or `input.len()`.
#[inline]
fn scan_field(input: &str, start: usize) -> (TsvField<'_>, usize) {
    let bytes = input.as_bytes();
    if bytes.get(start).copied() != Some(b'"') {
        let end = find_tsv_delim(&bytes[start..]).map_or(bytes.len(), |rel| start + rel);
        return (TsvField::Plain(&input[start..end]), end);
    }
    let body_start = start + 1;
    let mut scan = body_start;
    let mut escapes = 0usize;
    let (body_end, after_quote) = loop {
        let Some(rel) = find_quote(&bytes[scan..]) else {
            break (bytes.len(), bytes.len());
        };
        let q = scan + rel;
        if bytes.get(q + 1).copied() != Some(b'"') {
            break (q, q + 1);
        }
        escapes += 1;
        scan = q + 2;
    };
    let field_end = match bytes.get(after_quote).copied() {
        None | Some(b'\t' | b'\r' | b'\n') => after_quote,
        Some(_) => {
            find_tsv_delim(&bytes[after_quote..]).map_or(bytes.len(), |rel| after_quote + rel)
        }
    };
    let body = &input[body_start..body_end];
    if escapes == 0 && field_end == after_quote {
        return (TsvField::Plain(body), field_end);
    }
    (TsvField::Quoted { body, tail: &input[after_quote..field_end], escapes }, field_end)
}

/// Streams parsed TSV cells in row-major order as `(row_idx, col_idx, field)`, stopping early when
/// `visit` returns `ControlFlow::Break(())`.
fn for_each_tsv_cell<'a>(
    input: &'a str,
    mut visit: impl FnMut(usize, usize, TsvField<'a>) -> ControlFlow<()>,
) {
    if input.is_empty() {
        return;
    }
    let bytes = input.as_bytes();
    let mut pos = 0usize;
    let mut row = 0usize;
    let mut col = 0usize;
    loop {
        let (field, end) = scan_field(input, pos);
        if visit(row, col, field).is_break() {
            return;
        }
        match bytes.get(end).copied() {
            None => return,
            Some(b'\t') => {
                pos = end + 1;
                col += 1;
            }
            Some(b'\r') => {
                pos = if bytes.get(end + 1).copied() == Some(b'\n') { end + 2 } else { end + 1 };
                if pos == bytes.len() {
                    return;
                }
                row += 1;
                col = 0;
            }
            Some(_) => {
                // `scan_field` stops only at EOF, `\t`, `\r`, or `\n`.
                pos = end + 1;
                if pos == bytes.len() {
                    return;
                }
                row += 1;
                col = 0;
            }
        }
    }
}

/// Appends a single cell formatted for spreadsheet-compatible TSV, quoting the cell with `"` and
/// doubling interior quotes whenever it contains a tab, newline, carriage return, or quote.
fn push_tsv_cell(out: &mut String, cell: &str) {
    let Some(first) = find_tsv_special(cell.as_bytes()) else {
        out.push_str(cell);
        return;
    };
    out.reserve(cell.len() + 2);
    out.push('"');
    out.push_str(&cell[..first]);
    let mut rest = &cell[first..];
    while let Some(q) = find_quote(rest.as_bytes()) {
        out.push_str(&rest[..q]);
        out.push_str("\"\"");
        rest = &rest[q + 1..];
    }
    out.push_str(rest);
    out.push('"');
}

/// Serializes a 2D sequence of rows and cells into spreadsheet-compatible TSV (`\t`-delimited
/// columns, `\n`-delimited rows), quoting cells that contain tabs, newlines, or double quotes.
///
/// Single-column empty rows emit `""` so empty single-cell copies and trailing single-column blank
/// rows round-trip losslessly through [`parse_tsv`] while still stripping spreadsheet trailing
/// newlines.
pub fn format_tsv<R, C, S>(rows: R) -> String
where
    R: IntoIterator<Item = C>,
    C: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut out = String::new();
    for (r_idx, row) in rows.into_iter().enumerate() {
        if r_idx > 0 {
            out.push('\n');
        }
        let mut iter = row.into_iter().peekable();
        let mut c_idx = 0usize;
        while let Some(cell) = iter.next() {
            if c_idx > 0 {
                out.push('\t');
            }
            let s = cell.as_ref();
            if c_idx == 0 && s.is_empty() && iter.peek().is_none() {
                out.push_str("\"\"");
            } else {
                push_tsv_cell(&mut out, s);
            }
            c_idx += 1;
        }
    }
    out
}

/// Serializes the inclusive rectangular cell range `top_left..=bottom_right` into 2D TSV text by
/// querying `cell_text` in row-major order.
pub fn format_tsv_range(
    top_left: CellCoord,
    bottom_right: CellCoord,
    mut cell_text: impl FnMut(CellCoord) -> String,
) -> String {
    let r_lo = top_left.row.min(bottom_right.row);
    let r_hi = top_left.row.max(bottom_right.row);
    let c_lo = top_left.col.min(bottom_right.col);
    let c_hi = top_left.col.max(bottom_right.col);
    let single_col = c_lo == c_hi;
    let row_count = (r_hi - r_lo).saturating_add(1);
    let col_count = (c_hi - c_lo).saturating_add(1);
    let reserve = row_count.saturating_mul(col_count).saturating_mul(4).min(MAX_TSV_RANGE_RESERVE);
    let mut out = String::with_capacity(reserve);
    for r in r_lo..=r_hi {
        if r > r_lo {
            out.push('\n');
        }
        for c in c_lo..=c_hi {
            if c > c_lo {
                out.push('\t');
            }
            let text = cell_text(CellCoord::new(r, c));
            if single_col && text.is_empty() {
                out.push_str("\"\"");
            } else {
                push_tsv_cell(&mut out, &text);
            }
        }
    }
    out
}

/// Parses spreadsheet-compatible 2D TSV text into rows of cell strings, handling `\r\n` / `\n` /
/// `\r` row endings, trailing final row terminators, and double-quoted fields containing tabs,
/// newlines, or doubled `""` quotes.
///
/// Returns an empty `Vec` when `input` is empty.
pub fn parse_tsv(input: &str) -> Vec<Vec<String>> {
    if input.is_empty() {
        return Vec::new();
    }
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut current: Vec<String> = Vec::new();
    for_each_tsv_cell(input, |r, _c, field| {
        if r > rows.len() {
            rows.push(std::mem::take(&mut current));
            let col_hint = rows.last().map_or(0, Vec::len);
            current = Vec::with_capacity(col_hint);
        }
        current.push(field.into_string());
        ControlFlow::Continue(())
    });
    rows.push(current);
    rows
}

/// Expands a single `1 × 1` value across the normalized inclusive rectangle `r_lo..=r_hi` ×
/// `c_lo..=c_hi`, returning an empty vector on overflow, budget limit, or reservation failure.
fn expand_tsv_fill(
    r_lo: usize,
    r_hi: usize,
    c_lo: usize,
    c_hi: usize,
    val: &str,
) -> Vec<(CellCoord, String)> {
    let Some(cell_count) = (r_hi - r_lo)
        .checked_add(1)
        .and_then(|nr| (c_hi - c_lo).checked_add(1).and_then(|nc| nr.checked_mul(nc)))
        .filter(|&n| n <= MAX_TSV_FILL_CELLS)
    else {
        return Vec::new();
    };
    if !cell_count.checked_mul(val.len()).is_some_and(|bytes| bytes <= MAX_TSV_FILL_BYTES) {
        return Vec::new();
    }
    let mut out = Vec::new();
    if out.try_reserve_exact(cell_count).is_err() {
        return Vec::new();
    }
    for r in r_lo..=r_hi {
        for c in c_lo..=c_hi {
            let mut copy = String::new();
            if !val.is_empty() && copy.try_reserve_exact(val.len()).is_err() {
                return Vec::new();
            }
            copy.push_str(val);
            out.push((CellCoord::new(r, c), copy));
        }
    }
    out
}

/// Plans cell updates for pasting `tsv` anchored at `origin` inside a `rows × cols` grid,
/// silently clipping any parsed cells that fall outside `0..rows` or `0..cols`.
pub fn plan_tsv_paste(
    origin: CellCoord,
    rows: usize,
    cols: usize,
    tsv: &str,
) -> Vec<(CellCoord, String)> {
    plan_tsv_paste_in_range(origin, None, rows, cols, tsv)
}

/// Plans cell updates for pasting `tsv` into a `rows × cols` grid with an optional inclusive
/// selection `range`:
///
/// - When `tsv` parses to a single `1 × 1` value and `range` spans multiple cells, that value
///   fills every cell in `range` (standard spreadsheet fill-paste), returning an empty vector if
///   the range overflows, exceeds `1_048_576` cells, exceeds `32 MiB` of duplicated cell text, or
///   cannot be reserved.
/// - Otherwise, the parsed 2D block is anchored at `range.map_or(origin, |(lo, _)| lo)` and
///   clipped to `0..rows` × `0..cols`.
pub fn plan_tsv_paste_in_range(
    origin: CellCoord,
    range: Option<(CellCoord, CellCoord)>,
    rows: usize,
    cols: usize,
    tsv: &str,
) -> Vec<(CellCoord, String)> {
    if rows == 0 || cols == 0 || tsv.is_empty() {
        return Vec::new();
    }
    let anchor = match range {
        Some((a, b)) => CellCoord::new(a.row.min(b.row), a.col.min(b.col)),
        None => origin,
    };
    if anchor.row >= rows || anchor.col >= cols {
        return Vec::new();
    }
    let max_rows = rows - anchor.row;
    let max_cols = cols - anchor.col;
    let fill_bounds = range.and_then(|(a, b)| {
        let r_lo = anchor.row;
        let r_hi = a.row.max(b.row).min(rows - 1);
        let c_lo = anchor.col;
        let c_hi = a.col.max(b.col).min(cols - 1);
        (r_lo != r_hi || c_lo != c_hi).then_some((r_lo, r_hi, c_lo, c_hi))
    });
    let mut out: Vec<(CellCoord, String)> = Vec::new();
    let mut seen_multiple = false;
    for_each_tsv_cell(tsv, |dr, dc, field| {
        if dr > 0 || dc > 0 {
            seen_multiple = true;
        }
        if dr >= max_rows {
            return ControlFlow::Break(());
        }
        if dc < max_cols {
            out.push((CellCoord::new(anchor.row + dr, anchor.col + dc), field.into_string()));
            if dr + 1 == max_rows
                && dc + 1 == max_cols
                && (fill_bounds.is_none() || seen_multiple)
            {
                return ControlFlow::Break(());
            }
        }
        ControlFlow::Continue(())
    });
    if !seen_multiple && let Some((r_lo, r_hi, c_lo, c_hi)) = fill_bounds {
        return out
            .into_iter()
            .next()
            .map_or_else(Vec::new, |(_, val)| expand_tsv_fill(r_lo, r_hi, c_lo, c_hi, &val));
    }
    out
}
