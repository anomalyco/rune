//! Spreadsheet-compatible 2D TSV (tab-separated values) serializer and parser for rectangular
//! grid copy/paste operations, cleanly preserving quoted tabs, newlines, and embedded quotes.

use super::CellCoord;

/// Maximum number of cells expanded by a single `1 × 1` TSV fill-paste in
/// [`plan_tsv_paste_in_range`].
pub(super) const MAX_TSV_FILL_CELLS: usize = 1_048_576;

/// Maximum total string payload bytes expanded by a single `1 × 1` TSV fill-paste in
/// [`plan_tsv_paste_in_range`] (`32 MiB`, matching `rune_transfer::clipboard::MAX_FORMAT_BYTES`).
pub(super) const MAX_TSV_FILL_BYTES: usize = 32 * 1024 * 1024;

/// Appends a single cell formatted for spreadsheet-compatible TSV, quoting the cell with `"` and
/// doubling interior quotes whenever it contains a tab, newline, carriage return, or quote.
fn push_tsv_cell(out: &mut String, cell: &str) {
    if cell.contains(['\t', '\n', '\r', '"']) {
        out.push('"');
        for ch in cell.chars() {
            if ch == '"' {
                out.push_str("\"\"");
            } else {
                out.push(ch);
            }
        }
        out.push('"');
    } else {
        out.push_str(cell);
    }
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
    let mut out = String::new();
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
    let mut row: Vec<String> = Vec::new();
    let mut cell = String::new();
    let mut in_quotes = false;
    let mut at_field_start = true;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    cell.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                cell.push(ch);
            }
            continue;
        }
        if at_field_start && ch == '"' {
            in_quotes = true;
            at_field_start = false;
            continue;
        }
        match ch {
            '\t' => {
                row.push(std::mem::take(&mut cell));
                at_field_start = true;
            }
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
                at_field_start = true;
                if chars.peek().is_none() {
                    return rows;
                }
            }
            '\n' => {
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
                at_field_start = true;
                if chars.peek().is_none() {
                    return rows;
                }
            }
            _ => {
                cell.push(ch);
                at_field_start = false;
            }
        }
    }

    row.push(cell);
    rows.push(row);
    rows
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
///   the range overflows, exceeds `1_048_576` cells, exceeds `32 MiB` of total string payload
///   bytes, or fails fallible reservation.
/// - Otherwise, the parsed 2D block is anchored at `range.map_or(origin, |(lo, _)| lo)` and
///   clipped to `0..rows` × `0..cols`.
pub fn plan_tsv_paste_in_range(
    origin: CellCoord,
    range: Option<(CellCoord, CellCoord)>,
    rows: usize,
    cols: usize,
    tsv: &str,
) -> Vec<(CellCoord, String)> {
    if rows == 0 || cols == 0 {
        return Vec::new();
    }
    let parsed = parse_tsv(tsv);
    if parsed.is_empty() {
        return Vec::new();
    }
    if parsed.len() == 1
        && parsed[0].len() == 1
        && let Some((a, b)) = range
    {
        let r_lo = a.row.min(b.row);
        let r_hi = a.row.max(b.row).min(rows - 1);
        let c_lo = a.col.min(b.col);
        let c_hi = a.col.max(b.col).min(cols - 1);
        if r_lo <= r_hi && c_lo <= c_hi && (r_lo != r_hi || c_lo != c_hi) {
            let val = &parsed[0][0];
            let Some(cell_count) = (r_hi - r_lo)
                .checked_add(1)
                .and_then(|nr| (c_hi - c_lo).checked_add(1).and_then(|nc| nr.checked_mul(nc)))
                .filter(|&n| {
                    n <= MAX_TSV_FILL_CELLS
                        && n.checked_mul(val.len()).is_some_and(|bytes| bytes <= MAX_TSV_FILL_BYTES)
                })
            else {
                return Vec::new();
            };
            let mut out = Vec::new();
            if out.try_reserve_exact(cell_count).is_err() {
                return Vec::new();
            }
            for r in r_lo..=r_hi {
                for c in c_lo..=c_hi {
                    let mut cloned = String::new();
                    if !val.is_empty() {
                        if cloned.try_reserve_exact(val.len()).is_err() {
                            return Vec::new();
                        }
                        cloned.push_str(val);
                    }
                    out.push((CellCoord::new(r, c), cloned));
                }
            }
            return out;
        }
    }
    let anchor = match range {
        Some((a, b)) => CellCoord::new(a.row.min(b.row), a.col.min(b.col)),
        None => origin,
    };
    let mut out = Vec::new();
    for (dr, row_vals) in parsed.into_iter().enumerate() {
        let Some(r) = anchor.row.checked_add(dr).filter(|&r| r < rows) else {
            break;
        };
        for (dc, val) in row_vals.into_iter().enumerate() {
            let Some(c) = anchor.col.checked_add(dc).filter(|&c| c < cols) else {
                break;
            };
            if out.try_reserve(1).is_err() {
                return Vec::new();
            }
            out.push((CellCoord::new(r, c), val));
        }
    }
    out
}