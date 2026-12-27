//! Incremental row-append extension for settled top-level GFM Markdown tables.
//!
//! When a document ends in a top-level GFM table whose header and delimiter rows are already
//! terminated by `\n`, appending tokens to the trailing row(s) parses only a tiny synthetic
//! header/delimiter prefix plus the unsettled tail rows (`src[tail_start..]`) instead of
//! re-parsing the entire table from row 0 (`O(R)` total bytes across an `R`-row stream instead of
//! `O(R²)`). Settled header cells, alignments, earlier `Vec<Inline>` rows, `SpanMap`s, and
//! `PreRow` digests are reused in place with zero cloning when uniquely owned.

use std::mem::size_of;
use std::rc::Rc;

use super::super::memo;
use super::super::parser::{
    BlockMap, Cut, MAX_TABLE_COLUMNS, MAX_TABLE_PARSED_CELLS, ParsedDoc, SpanMap,
};
use super::super::{Align, Block, Dialect, Inline};
#[cfg(test)]
use super::{PARSES, REPARSED_BLOCKS};

#[cfg(test)]
thread_local! {
    static TABLE_TAIL_CLONES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(in crate::markdown) fn reset_table_tail_clones() {
    TABLE_TAIL_CLONES.with(|n| n.set(0));
}

#[cfg(test)]
pub(in crate::markdown) fn table_tail_clones() -> usize {
    TABLE_TAIL_CLONES.with(std::cell::Cell::get)
}
use super::{Parsed, bytes, deep_tail, detect_eof_deep_tail, last_newline_after, rc_into_inner, rc_into_vec, ref_def};

/// Shared cell ceiling matching [`MAX_TABLE_PARSED_CELLS`] so incremental tail parsing bails out
/// before a full-document parse can hit its per-table retained-cell cap.
const MAX_TABLE_TAIL_CELLS: usize = MAX_TABLE_PARSED_CELLS;

/// Metadata for a settled top-level GFM table at EOF that can absorb streamed row appends
/// without re-parsing earlier rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct OpenTableTail {
    /// Byte offset of the table's header line in `src`.
    pub(super) table_start: usize,
    /// Number of leading body rows in `Block::Table.rows` terminated by `\n`, unmodified by
    /// `stream::close_tail`, and frozen across future appends.
    pub(super) settled_rows: usize,
    /// Byte offset in `src` immediately after the `\n` ending row `settled_rows - 1` (or after
    /// the delimiter row's `\n` when `settled_rows == 0`).
    pub(super) tail_start: usize,
    /// Column count (`1..=MAX_TABLE_COLUMNS`) matching `Table::align.len()` and the delimiter row.
    pub(super) cols: u16,
}

/// Explicit state machine tracking whether a cached [`Parsed`] ends in an incrementally extendable
/// top-level GFM table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum TableTail {
    /// Document does not end in an extendable top-level GFM table (or the table has been closed by
    /// a blank line / following block, patched by `stream::close_tail` before `tail_start`, or an
    /// input transform edited the slice).
    #[default]
    None,
    /// Document ends in a settled top-level GFM table eligible for incremental row-append parsing.
    Open(OpenTableTail),
}

/// Classification of the body bytes `src[body_start..]` against the number of parsed table rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BodyLayout {
    /// Every `\n`-terminated line produced one table row and `body` ends at `\n`.
    SettledToEof { settled: usize },
    /// Every `\n`-terminated line produced one table row and an incomplete trailing line remains
    /// starting at `next_tail_start`.
    SettledWithTail { settled: usize, next_tail_start: usize },
    /// A completed line did not produce a table row (for example, a blank line ended the table) or
    /// the row count does not match `\n` boundaries cleanly.
    Closed,
}

/// True when `bytes` contains a `\r` followed by any byte other than `\n` (standalone CR line
/// endings). A trailing `\r` at EOF is permitted so CRLF `\r\n` split across tokens stays fast.
#[inline]
fn has_non_eof_bare_cr(bytes: &[u8]) -> bool {
    bytes.windows(2).any(|w| w[0] == b'\r' && w[1] != b'\n')
}

/// Whether `cell` is a valid GFM delimiter cell (`:?-+?:?` surrounded by optional spaces/tabs).
#[inline]
fn is_valid_delim_cell(cell: &str) -> bool {
    let s = cell.trim_matches([' ', '\t']);
    let s = s.strip_prefix(':').unwrap_or(s);
    let s = s.strip_suffix(':').unwrap_or(s);
    !s.is_empty() && s.bytes().all(|b| b == b'-')
}

/// Exact column count of a CommonMark/GFM delimiter row line (without trailing `\n`), or `None`
/// if the line is not a valid top-level delimiter row (e.g. 4+ space indent, missing pipe, or
/// non-delimiter cell).
fn count_gfm_delimiter_cols(line: &str) -> Option<usize> {
    let line = line.strip_suffix('\r').unwrap_or(line);
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let mut lead_spaces = 0usize;
    while i < bytes.len() && bytes[i] == b' ' {
        lead_spaces += 1;
        i += 1;
        if lead_spaces > 3 {
            return None;
        }
    }
    if bytes.get(i) == Some(&b'\t') {
        return None;
    }
    let trimmed = line[i..].trim_end_matches([' ', '\t']);
    if !trimmed.contains('|') {
        return None;
    }
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    if inner.is_empty() {
        return None;
    }
    let mut count = 0usize;
    for cell in inner.split('|') {
        if !is_valid_delim_cell(cell) {
            return None;
        }
        count += 1;
    }
    Some(count)
}

/// Classifies `body = &src.as_bytes()[body_start..]` given `rows` parsed body rows for that slice.
///
/// Because a GFM table ends permanently at the first blank or interrupting line and produces at
/// most one row per line, when `body` has no non-EOF bare `\r` and `nl_count` `\n` bytes:
/// - `ends_with_nl && rows == nl_count` implies every line produced exactly one settled row;
/// - `!ends_with_nl && (rows == nl_count || rows == nl_count + 1)` implies all `nl_count` lines
///   before the final `\n` produced settled rows and the unfinished tail starts right after it.
fn classify_body_tail(body: &[u8], body_start: usize, rows: usize) -> BodyLayout {
    if has_non_eof_bare_cr(body) {
        return BodyLayout::Closed;
    }
    let mut nl_count = 0usize;
    let mut last_nl = None;
    for (i, &b) in body.iter().enumerate() {
        if b == b'\n' {
            nl_count += 1;
            last_nl = Some(i);
        }
    }
    let ends_with_nl = body.last() == Some(&b'\n');
    if nl_count == 0 {
        if rows <= 1 {
            BodyLayout::SettledWithTail { settled: 0, next_tail_start: body_start }
        } else {
            BodyLayout::Closed
        }
    } else if ends_with_nl {
        if rows == nl_count { BodyLayout::SettledToEof { settled: nl_count } } else { BodyLayout::Closed }
    } else if (rows == nl_count || rows == nl_count + 1)
        && let Some(nl) = last_nl
    {
        BodyLayout::SettledWithTail { settled: nl_count, next_tail_start: body_start + nl + 1 }
    } else {
        BodyLayout::Closed
    }
}

/// Inspects a freshly parsed document and enters [`TableTail::Open`] when it ends in a settled
/// top-level GFM table whose header and delimiter rows are terminated by `\n` and whose settled
/// rows (`..tail_start`) were not patched by `stream::close_tail`.
#[allow(clippy::too_many_arguments)]
pub(super) fn detect_table_tail(
    src: &str,
    blocks: &[Block],
    cuts: &[Cut],
    starts: &[usize],
    maps: &[BlockMap],
    has_ref_def: bool,
    edited: bool,
    patch_start: Option<usize>,
    streaming: bool,
    dialect: Dialect,
) -> TableTail {
    if has_ref_def || edited {
        return TableTail::None;
    }
    let (Some(Block::Table(t)), Some(BlockMap::Table(table_map))) =
        (blocks.last(), maps.last())
    else {
        return TableTail::None;
    };
    let cols = t.align.len();
    if cols == 0
        || cols > MAX_TABLE_COLUMNS
        || t.head.len() != cols
        || table_map.head.len() != cols
        || t.rows.len() != table_map.rows.len()
    {
        return TableTail::None;
    }
    let Some(&table_start) = starts.last() else {
        return TableTail::None;
    };
    let last_idx = blocks.len() - 1;
    let Some(last_cut) = cuts.last() else {
        return TableTail::None;
    };
    if last_cut.at != table_start || last_cut.blocks != last_idx || table_start >= src.len() {
        return TableTail::None;
    }
    let bytes = src.as_bytes();
    let Some(rel_nl0) = bytes[table_start..].iter().position(|&b| b == b'\n') else {
        return TableTail::None;
    };
    let nl0 = table_start + rel_nl0;
    if has_non_eof_bare_cr(&bytes[table_start..=nl0]) {
        return TableTail::None;
    }
    let delim_start = nl0 + 1;
    let Some(rel_nl1) = bytes[delim_start..].iter().position(|&b| b == b'\n') else {
        return TableTail::None;
    };
    let nl1 = delim_start + rel_nl1;
    if has_non_eof_bare_cr(&bytes[delim_start..=nl1]) {
        return TableTail::None;
    }
    if count_gfm_delimiter_cols(&src[delim_start..nl1]) != Some(cols) {
        return TableTail::None;
    }
    let body_start = nl1 + 1;
    let (settled_rows, tail_start) = match classify_body_tail(&bytes[body_start..], body_start, t.rows.len()) {
        BodyLayout::SettledToEof { settled } => (settled, src.len()),
        BodyLayout::SettledWithTail { settled, next_tail_start } => (settled, next_tail_start),
        BodyLayout::Closed => return TableTail::None,
    };
    // Authoritative streaming parity guard: if `stream::close_tail` started patching at or before
    // `tail_start` (e.g. an unclosed backtick, `[...](`, or dropped trailing marker inside a
    // `\n`-terminated row or the header), that row is not settled yet and may change or leak into
    // later empty rows on subsequent tokens.
    if patch_start.is_some_and(|at| at < tail_start) {
        return TableTail::None;
    }
    // An unfinished trailing line (such as a lone `|`) can temporarily advance `b.tail` and mask
    // an unclosed span in the settled prefix until the next byte turns that line into an empty
    // cell (`||`). Verify the `\n`-terminated prefix directly when a partial tail line is present.
    if streaming
        && tail_start < src.len()
        && super::super::stream::parse_streaming_with_refs(&src[table_start..tail_start], dialect).2.is_some()
    {
        return TableTail::None;
    }
    if settled_rows.saturating_add(1).saturating_mul(cols) >= MAX_TABLE_TAIL_CELLS {
        return TableTail::None;
    }
    TableTail::Open(OpenTableTail { table_start, settled_rows, tail_start, cols: cols as u16 })
}

/// Checks whether `base` can be extended incrementally via its trailing settled GFM table for the
/// append `base_len..src.len()`, advancing `base.eof_scan` over only the newly appended bytes
/// (`O(delta)`).
pub(super) fn plan_table_tail(
    base: &Parsed,
    base_len: usize,
    src: &str,
) -> Option<(OpenTableTail, ref_def::ScanState)> {
    if base.has_ref_def {
        return None;
    }
    let TableTail::Open(open) = base.table_tail else {
        return None;
    };
    if open.tail_start > base_len || base_len >= src.len() {
        return None;
    }
    let cols = open.cols as usize;
    if open.settled_rows.saturating_add(1).saturating_mul(cols) >= MAX_TABLE_TAIL_CELLS {
        return None;
    }
    let (Some(Block::Table(t)), Some(BlockMap::Table(tm))) = (base.doc.0.last(), base.doc.4.last())
    else {
        return None;
    };
    if t.align.len() != cols
        || t.head.len() != cols
        || t.rows.len() != tm.rows.len()
        || open.settled_rows > t.rows.len()
        || base.doc.3.last() != Some(&open.table_start)
    {
        return None;
    }
    let (next_scan, may_have_ref_def) = ref_def::scan_from(base.eof_scan, &src.as_bytes()[base_len..]);
    if may_have_ref_def {
        return None;
    }
    Some((open, next_scan))
}

/// Writes a minimal synthetic GFM header and delimiter row matching `align` so `pulldown-cmark`
/// parses appended body rows with identical column count and alignment semantics.
fn write_synthetic_header(align: &[Align], out: &mut String) {
    out.push('|');
    for _ in align {
        out.push_str("a|");
    }
    out.push('\n');
    out.push('|');
    for a in align {
        match a {
            Align::Start => out.push_str("-|"),
            Align::Center => out.push_str(":-:|"),
            Align::End => out.push_str("-:|"),
        }
    }
    out.push('\n');
}

#[inline]
fn remap_offset(off: usize, prefix_len: usize, tail_start: usize) -> Option<usize> {
    off.checked_sub(prefix_len)?.checked_add(tail_start)
}

fn remap_span_map(map: &mut SpanMap, prefix_len: usize, tail_start: usize) -> Option<()> {
    for entry in &mut map.0 {
        let s = remap_offset(entry.src_start as usize, prefix_len, tail_start)?;
        let e = remap_offset(entry.src_end as usize, prefix_len, tail_start)?;
        entry.src_start = u32::try_from(s).ok()?;
        entry.src_end = u32::try_from(e).ok()?;
    }
    Some(())
}

fn remap_block_map(root: &mut BlockMap, prefix_len: usize, tail_start: usize) -> Option<()> {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node {
            BlockMap::Inline(m)
            | BlockMap::Code(m)
            | BlockMap::Diff { map: m, .. }
            | BlockMap::DeepTail { map: m, .. } => remap_span_map(m, prefix_len, tail_start)?,
            BlockMap::List(items) => {
                for item in items {
                    for child in item {
                        stack.push(child);
                    }
                }
            }
            BlockMap::Quote(inner, _) => {
                for child in inner {
                    stack.push(child);
                }
            }
            BlockMap::Table(tm) => {
                for m in &mut tm.head {
                    remap_span_map(m, prefix_len, tail_start)?;
                }
                for row in &mut tm.rows {
                    for m in row {
                        remap_span_map(m, prefix_len, tail_start)?;
                    }
                }
            }
            BlockMap::None => {}
        }
    }
    Some(())
}

/// Extends a trailing settled GFM table in place (when uniquely owned) by parsing only the
/// unsettled tail `src[open.tail_start..]` beneath a minimal synthetic header/delimiter prefix.
///
/// Returns `None` on any condition that requires a full document parse (for example, a newly
/// registered link reference definition, standalone `\r` line breaks, a streaming tail patch that
/// touched the synthetic prefix, or an unexpected offset underflow).
#[allow(clippy::too_many_arguments)]
pub(super) fn extend_table_tail_owned(
    base: Parsed,
    base_len: usize,
    open: OpenTableTail,
    eof_scan: ref_def::ScanState,
    src: &str,
    parse: fn(&str, Dialect) -> (ParsedDoc, bool, Option<usize>),
    streaming: bool,
    dialect: Dialect,
) -> Option<Parsed> {
    extend_table_tail_with_limit(
        base,
        base_len,
        open,
        eof_scan,
        src,
        parse,
        streaming,
        dialect,
        MAX_TABLE_TAIL_CELLS,
    )
}

#[allow(clippy::too_many_arguments)]
fn extend_table_tail_with_limit(
    base: Parsed,
    base_len: usize,
    open: OpenTableTail,
    eof_scan: ref_def::ScanState,
    src: &str,
    parse: fn(&str, Dialect) -> (ParsedDoc, bool, Option<usize>),
    streaming: bool,
    dialect: Dialect,
    max_parsed_cells: usize,
) -> Option<Parsed> {
    let tail_src = &src[open.tail_start..];
    let tail_bytes = tail_src.as_bytes();
    if has_non_eof_bare_cr(tail_bytes) {
        return None;
    }

    let align_len = open.cols as usize;
    let mut mini_src = String::with_capacity(align_len * 6 + 6 + tail_src.len());
    let retained_cells = {
        let Some(Block::Table(base_t)) = base.doc.0.last() else {
            return None;
        };
        if base_t.align.len() != align_len || open.settled_rows > base_t.rows.len() {
            return None;
        }
        let retained: usize = base_t
            .head
            .len()
            .saturating_add(base_t.rows[..open.settled_rows].iter().map(Vec::len).sum());
        if retained >= max_parsed_cells {
            return None;
        }
        write_synthetic_header(&base_t.align, &mut mini_src);
        retained
    };
    let prefix_len = mini_src.len();
    mini_src.push_str(tail_src);

    let (mini_doc, mini_has_ref_def, mini_patch_start) = parse(&mini_src, dialect);
    if mini_has_ref_def {
        return None;
    }
    let patch_start = match mini_patch_start {
        Some(p) => Some(remap_offset(p, prefix_len, open.tail_start)?),
        None => None,
    };

    let (m_blocks, m_sources, mut m_tasks, m_cuts, m_starts, m_maps) = mini_doc;
    if m_blocks.is_empty()
        || m_blocks.len() != m_maps.len()
        || m_blocks.len() != m_starts.len()
        || m_cuts.first() != Some(&Cut { at: 0, blocks: 0, sources: 0, tasks: 0, list_items: None, list_tight: false })
        || m_starts.first() != Some(&0)
    {
        return None;
    }

    let mut m_blocks_iter = m_blocks.into_iter();
    let mut m_maps_iter = m_maps.into_iter();
    let (Some(Block::Table(mini_table)), Some(BlockMap::Table(mut mini_table_map))) =
        (m_blocks_iter.next(), m_maps_iter.next())
    else {
        return None;
    };
    let mini_row_maps = &mut mini_table_map.rows;
    if mini_table.align.len() != align_len
        || mini_table.rows.len() != mini_row_maps.len()
        || base.doc.0.last().is_none_or(|b| !matches!(b, Block::Table(bt) if bt.align == mini_table.align))
    {
        return None;
    }
    // Bail out to a full parse whenever retained prefix cells plus the appended tail could touch
    // `max_parsed_cells` (including one row of transient margin before trailing empty-cell
    // trimming), ensuring incremental tail parsing matches full-document parsing identically.
    let added_cells: usize = mini_table.rows.iter().map(Vec::len).sum();
    if retained_cells.saturating_add(added_cells).saturating_add(align_len) > max_parsed_cells {
        return None;
    }

    for row in mini_row_maps.iter_mut() {
        for map in row {
            remap_span_map(map, prefix_len, open.tail_start)?;
        }
    }

    let extra_blocks: Vec<Block> = m_blocks_iter.collect();
    let mut extra_maps: Vec<BlockMap> = m_maps_iter.collect();
    for map in &mut extra_maps {
        remap_block_map(map, prefix_len, open.tail_start)?;
    }

    let mut extra_starts = Vec::with_capacity(m_starts.len().saturating_sub(1));
    for &st in &m_starts[1..] {
        extra_starts.push(remap_offset(st, prefix_len, open.tail_start)?);
    }

    for (_, at) in m_tasks.iter_mut().flatten() {
        *at = remap_offset(*at, prefix_len, open.tail_start)?;
    }

    let last_idx = base.doc.0.len().checked_sub(1)?;
    let base_sources_len = base.doc.1.len();
    let base_tasks_len = base.doc.2.len();
    let mut extra_cuts = Vec::with_capacity(m_cuts.len().saturating_sub(1));
    for c in &m_cuts[1..] {
        if c.blocks == 0 {
            return None;
        }
        extra_cuts.push(Cut {
            at: remap_offset(c.at, prefix_len, open.tail_start)?,
            blocks: c.blocks + last_idx,
            sources: c.sources + base_sources_len,
            tasks: c.tasks + base_tasks_len,
            list_items: c.list_items,
            list_tight: c.list_tight,
        });
    }

    let added_rows = mini_table.rows.len();
    let stayed_single_table =
        extra_blocks.is_empty() && extra_cuts.is_empty() && m_sources.is_empty() && m_tasks.is_empty();

    let single_table_next = if stayed_single_table {
        match classify_body_tail(tail_bytes, open.tail_start, added_rows) {
            BodyLayout::SettledToEof { settled } => {
                let next_tail_start = src.len();
                let next_settled = open.settled_rows + settled;
                if patch_start.is_some_and(|at| at < next_tail_start) {
                    // `stream::close_tail` patched a `\n`-terminated row inside `tail_src`: keep
                    // `open`'s boundary so the next token re-parses the patched row cleanly.
                    TableTail::Open(open)
                } else if next_settled.saturating_add(1).saturating_mul(align_len) >= max_parsed_cells {
                    TableTail::None
                } else {
                    TableTail::Open(OpenTableTail {
                        table_start: open.table_start,
                        settled_rows: next_settled,
                        tail_start: next_tail_start,
                        cols: open.cols,
                    })
                }
            }
            BodyLayout::SettledWithTail { settled, next_tail_start } => {
                if settled == 0 {
                    TableTail::Open(open)
                } else {
                    let next_settled = open.settled_rows + settled;
                    let settled_prefix_end = prefix_len + (next_tail_start - open.tail_start);
                    let settled_patched = patch_start.is_some_and(|at| at < next_tail_start)
                        || (streaming && parse(&mini_src[..settled_prefix_end], dialect).2.is_some());
                    if settled_patched {
                        TableTail::Open(open)
                    } else if next_settled.saturating_add(1).saturating_mul(align_len) >= max_parsed_cells {
                        TableTail::None
                    } else {
                        TableTail::Open(OpenTableTail {
                            table_start: open.table_start,
                            settled_rows: next_settled,
                            tail_start: next_tail_start,
                            cols: open.cols,
                        })
                    }
                }
            }
            BodyLayout::Closed => TableTail::None,
        }
    } else {
        TableTail::None
    };

    #[cfg(test)]
    PARSES.with(|p| p.set((p.get().0, p.get().1 + 1)));
    #[cfg(test)]
    REPARSED_BLOCKS.with(|n| n.set(n.get() + 1 + extra_blocks.len()));

    let Parsed {
        doc: (blocks_rc, sources_rc, tasks_rc, starts_rc, maps_rc),
        cuts: cuts_rc,
        meta: meta_rc,
        chunks: chunks_rc,
        mut ast_bytes,
        mut meta_bytes,
        last_nl: base_last_nl,
        ..
    } = base;

    let prev_last_cut_at = cuts_rc.last().map_or(0, |c| c.at);

    let (mut blocks, blocks_cloned) = rc_into_vec(blocks_rc);
    let (mut maps, maps_cloned) = rc_into_vec(maps_rc);
    #[cfg(test)]
    if blocks_cloned || maps_cloned {
        TABLE_TAIL_CLONES.with(|n| n.set(n.get() + 1));
    }
    let (old_rows_cap, old_map_rows_cap, dropped_row_bytes, new_rows_cap, new_map_rows_cap, added_row_bytes) = {
        let (Some(Block::Table(t)), Some(BlockMap::Table(tm))) =
            (blocks.get_mut(last_idx), maps.get_mut(last_idx))
        else {
            return None;
        };
        let map_rows = &mut tm.rows;
        let old_rc = t.rows.capacity();
        let old_mrc = map_rows.capacity();
        let dropped = if blocks_cloned || maps_cloned {
            0
        } else {
            bytes::table_rows_slice_heap_bytes(&t.rows[open.settled_rows..])
                + bytes::table_map_rows_slice_heap_bytes(&map_rows[open.settled_rows..])
        };
        t.rows.truncate(open.settled_rows);
        t.rows.extend(mini_table.rows);
        t.open = mini_table.open;
        map_rows.truncate(open.settled_rows);
        map_rows.extend(mini_table_map.rows);
        let added = if blocks_cloned || maps_cloned {
            0
        } else {
            bytes::table_rows_slice_heap_bytes(&t.rows[open.settled_rows..])
                + bytes::table_map_rows_slice_heap_bytes(&map_rows[open.settled_rows..])
        };
        (old_rc, old_mrc, dropped, t.rows.capacity(), map_rows.capacity(), added)
    };

    let shrink_closed_table = !stayed_single_table || matches!(single_table_next, TableTail::None);
    let (mut meta, _meta_cloned) = rc_into_vec(meta_rc);
    #[cfg(test)]
    if _meta_cloned {
        TABLE_TAIL_CLONES.with(|n| n.set(n.get() + 1));
    }
    let prev_pb = meta.pop()?;
    let prev_bytes = prev_pb.heap_bytes();
    let updated_table_pb = {
        let (Some(Block::Table(t)), Some(BlockMap::Table(tm))) =
            (blocks.get(last_idx), maps.get(last_idx))
        else {
            return None;
        };
        memo::extend_table_meta(prev_pb, t, &tm.rows, open.settled_rows, shrink_closed_table)?
    };
    meta_bytes = meta_bytes.saturating_sub(prev_bytes) + updated_table_pb.heap_bytes();
    meta.push(updated_table_pb);

    let (sources, tasks, starts, cuts, sources_cloned, extra_ast_bytes) = if stayed_single_table {
        (sources_rc, tasks_rc, starts_rc, cuts_rc, false, 0usize)
    } else {
        let extra_ast = extra_blocks.iter().map(bytes::block_heap_bytes).sum::<usize>()
            + extra_maps.iter().map(bytes::block_map_heap_bytes).sum::<usize>()
            + m_sources.iter().map(bytes::source_heap_bytes).sum::<usize>();
        for (k, b) in extra_blocks.iter().enumerate() {
            let pb = memo::precompute_block(b, extra_maps.get(k));
            meta_bytes += pb.heap_bytes();
            meta.push(pb);
        }
        blocks.extend(extra_blocks);
        maps.extend(extra_maps);

        let (mut sources, sources_cloned) = rc_into_vec(sources_rc);
        sources.extend(m_sources);
        let (mut tasks, _) = rc_into_vec(tasks_rc);
        tasks.extend(m_tasks);
        let (mut starts, _) = rc_into_vec(starts_rc);
        starts.extend(extra_starts);
        let (mut cuts, _) = rc_into_vec(cuts_rc);
        cuts.extend(extra_cuts);
        (Rc::new(sources), Rc::new(tasks), Rc::new(starts), Rc::new(cuts), sources_cloned, extra_ast)
    };

    if blocks_cloned || maps_cloned || sources_cloned {
        ast_bytes = bytes::doc_ast_bytes(&blocks, &maps, &sources);
    } else {
        let old_var =
            old_rows_cap * size_of::<Vec<Inline>>() + old_map_rows_cap * size_of::<Vec<SpanMap>>() + dropped_row_bytes;
        let new_var =
            new_rows_cap * size_of::<Vec<Inline>>() + new_map_rows_cap * size_of::<Vec<SpanMap>>() + added_row_bytes;
        ast_bytes = ast_bytes.saturating_sub(old_var) + new_var + extra_ast_bytes;
    }

    let mut chunks = rc_into_inner(chunks_rc);
    if streaming {
        chunks.sync(last_idx, &blocks, &meta, &sources, &tasks, &maps);
    }

    let next_table_tail = if stayed_single_table {
        single_table_next
    } else {
        detect_table_tail(src, &blocks, &cuts, &starts, &maps, false, false, patch_start, streaming, dialect)
    };

    let eof_scan = match next_table_tail {
        TableTail::Open(next_open) if next_open.tail_start > open.tail_start => {
            ref_def::scan_from(ref_def::ScanState::default(), &src.as_bytes()[next_open.tail_start..]).0
        }
        _ if !stayed_single_table
            && eof_scan.in_fence()
            && let Some(last_cut) = cuts.last()
            && last_cut.at > prev_last_cut_at
            && !deep_tail::tail_ends_in_open_code(&sources, &maps) =>
        {
            let scan_from = last_cut.at.min(src.len());
            ref_def::scan_from(ref_def::ScanState::default(), &src.as_bytes()[scan_from..]).0
        }
        _ => eof_scan,
    };

    let eof_deep_tail = if stayed_single_table { None } else { detect_eof_deep_tail(src, &blocks, &maps) };

    Some(Parsed {
        doc: (Rc::new(blocks), sources, tasks, starts, Rc::new(maps)),
        cuts,
        meta: Rc::new(meta),
        chunks: Rc::new(chunks),
        ast_bytes,
        meta_bytes,
        has_ref_def: false,
        edited: false,
        eof_scan,
        last_nl: last_newline_after(src.as_bytes(), base_len, base_last_nl),
        eof_deep_tail,
        table_tail: next_table_tail,
    })
}

#[cfg(test)]
#[path = "table_tail_tests.rs"]
mod tests;
