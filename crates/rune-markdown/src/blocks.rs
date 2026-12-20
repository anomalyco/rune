//! Iterative, bounded-depth CommonMark and GFM block parser and event driver.

mod emit;
pub(crate) mod html;
mod line;
mod refdef;
pub(crate) mod table;
#[cfg(test)]
mod tests;
mod tree;

use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;
use core::mem;
use core::ops::Range;

use crate::event::{Event, ReferenceDefinitions};
use crate::options::Options;
use crate::util::normalize_label;

use line::{
    Cursor, RawLine, match_atx_heading, match_blockquote, match_code_fence_close,
    match_code_fence_open, match_footnote_def, match_list_marker, match_setext_underline,
    match_thematic_break,
};
use table::{parse_delimiter_row, split_table_row_into};
use tree::{BlockParser, CodeLine, NodeId, NodeKind, OpenKind, SpanLines, TableNode, TableRow};

pub(crate) use line::split_lines;
pub(crate) use tree::SpanLine;

/// Byte ranges of body rows in top-level GFM tables, in source order.
///
/// Ranges match top-level tables' `Start(TableRow)` events from
/// [`Parser::new_ext_with_max_block_depth`](crate::Parser::new_ext_with_max_block_depth)
/// with the same options and block depth. Use [`crate::MAX_NESTING_DEPTH`]
/// for the default parser. Headers, delimiters, line endings and nested
/// tables are excluded. Only the block pass runs, skipping inline parsing
/// and cell padding.
#[must_use]
pub fn root_table_rows(text: &str, options: Options, max_block_depth: usize) -> Vec<Range<usize>> {
    let mut result = Vec::new();
    if options.contains(Options::ENABLE_TABLES) {
        let bp = scan_blocks(text, options, max_block_depth, false);
        let mut next = bp.arena[0].first_child;
        while let Some(id) = next {
            let block = &bp.arena[id];
            if let NodeKind::Table(table) = &block.kind {
                result.extend(table.rows.iter().map(|row| row.range.clone()));
            }
            next = block.next_sibling;
        }
    }
    result
}

fn scan_blocks(
    src: &str,
    options: Options,
    max_block_depth: usize,
    collect_cells: bool,
) -> BlockParser<'_> {
    let mut bp = BlockParser::new(src, options, max_block_depth, collect_cells);
    for raw in split_lines(src) {
        process_line(&mut bp, raw);
    }
    bp
}

/// Parses `src` under `options`, returning the full event stream with UTF-8 byte ranges
/// alongside all CommonMark §4.7 link reference definitions.
pub(crate) fn parse(
    src: &str,
    options: Options,
    max_block_depth: usize,
) -> (Vec<(Event<'_>, Range<usize>)>, ReferenceDefinitions<'_>) {
    let mut bp = scan_blocks(src, options, max_block_depth, true);
    bp.finish_all();
    let events = emit::emit(src, bp.arena, options, &bp.refdefs, &bp.footnotes);
    (events, bp.refdefs)
}

fn process_line(bp: &mut BlockParser<'_>, raw: RawLine) {
    let src = bp.src;
    let bytes = src.as_bytes();
    let mut cursor = Cursor::from_line(raw);
    let mut last_matched = 0usize;

    // Phase 1: match currently open container and leaf blocks from root downward.
    for idx in 1..bp.open.len() {
        let id = bp.open[idx];
        match bp.open_kind(id) {
            OpenKind::BlockQuote => {
                let Some(next) = match_blockquote(bytes, cursor) else {
                    break;
                };
                cursor = next;
                last_matched = idx;
            }
            OpenKind::List => {
                last_matched = idx;
            }
            OpenKind::Item(padding) => {
                if cursor.is_blank(bytes) {
                    // An empty item closes if a second blank line follows its marker.
                    if bp.arena[id].first_child.is_none() {
                        break;
                    }
                    last_matched = idx;
                } else if cursor.indent(bytes) >= padding {
                    cursor.skip_spaces_up_to(bytes, padding);
                    last_matched = idx;
                } else {
                    break;
                }
            }
            OpenKind::FootnoteDef => {
                if cursor.is_blank(bytes) {
                    last_matched = idx;
                } else if cursor.indent(bytes) >= 4 {
                    cursor.skip_spaces_up_to(bytes, 4);
                    last_matched = idx;
                } else {
                    break;
                }
            }
            OpenKind::FencedCode { ch, len, indent } => {
                bp.clear_open_blank();
                if match_code_fence_close(bytes, cursor, ch, len) {
                    bp.arena[id].end = raw.end;
                    bp.open.truncate(idx);
                    bp.close_node(id);
                    bp.extend_open_ends(raw.end);
                } else {
                    cursor.skip_spaces_up_to(bytes, indent);
                    let cl = CodeLine {
                        start: cursor.pos,
                        end: raw.content_end,
                        nl_end: raw.end,
                        virtual_spaces: cursor.virtual_spaces(),
                    };
                    if let NodeKind::CodeBlock { lines, .. } = &mut bp.arena[id].kind {
                        lines.push(cl);
                    }
                    bp.extend_open_ends(raw.end);
                }
                return;
            }
            OpenKind::IndentedCode => {
                let is_blank = cursor.is_blank(bytes);
                if is_blank {
                    if cursor.indent(bytes) >= 4 {
                        cursor.skip_spaces_up_to(bytes, 4);
                    } else {
                        cursor.skip_all_spaces(bytes);
                    }
                } else if cursor.indent(bytes) >= 4 {
                    cursor.skip_spaces_up_to(bytes, 4);
                } else {
                    break;
                }
                let cl = CodeLine {
                    start: cursor.pos,
                    end: raw.content_end,
                    nl_end: raw.end,
                    virtual_spaces: cursor.virtual_spaces(),
                };
                if let NodeKind::CodeBlock { lines, .. } = &mut bp.arena[id].kind {
                    lines.push(cl);
                }
                if is_blank {
                    bp.arena[id].last_line_blank = true;
                    bp.mark_ancestors_blank(idx);
                } else {
                    bp.clear_open_blank();
                    bp.extend_open_ends(raw.end);
                }
                return;
            }
            OpenKind::Html(kind) => {
                if (kind == 6 || kind == 7) && cursor.is_blank(bytes) {
                    break;
                }
                bp.clear_open_blank();
                let sl = SpanLine {
                    start: cursor.pos,
                    end: raw.content_end,
                    nl_end: raw.end,
                };
                let closes = html::matches_end(kind, &src[cursor.pos..raw.content_end]);
                if let NodeKind::HtmlBlock { lines, .. } = &mut bp.arena[id].kind {
                    lines.push(sl);
                }
                bp.extend_open_ends(raw.end);
                if closes {
                    bp.arena[id].end = raw.end;
                    bp.open.truncate(idx);
                    bp.close_node(id);
                }
                return;
            }
            // Stop `last_matched` at the enclosing container parent so an interrupting
            // block in Phase 2 closes the leaf paragraph/table instead of attaching as
            // its child.
            OpenKind::ParaOrTable | OpenKind::Other => break,
        }
    }

    let mut tip = bp.open[bp.open.len() - 1];
    let tip_is_leaf = matches!(
        bp.arena[tip].kind,
        NodeKind::Paragraph { .. } | NodeKind::Table(_)
    );
    let mut all_matched = last_matched + 1 == bp.open.len() - usize::from(tip_is_leaf);
    let mut maybe_lazy = !all_matched && matches!(bp.arena[tip].kind, NodeKind::Paragraph { .. });
    let mut opened_new = false;

    // Phase 2: open new container or leaf blocks while non-blank.
    while !cursor.is_blank(bytes) {
        let in_para = matches!(bp.arena[tip].kind, NodeKind::Paragraph { .. });
        let in_table = matches!(bp.arena[tip].kind, NodeKind::Table(_));
        let indent = cursor.indent(bytes);

        if indent >= 4 {
            if !in_para && !in_table && !maybe_lazy {
                open_indented_code(bp, bytes, raw, last_matched, &mut cursor);
                return;
            }
            break;
        }

        let depth = bp.container_depth(last_matched);
        let can_open = depth < bp.max_block_depth;

        if can_open {
            if let Some(next) = match_blockquote(bytes, cursor) {
                bp.close_unmatched(last_matched, false);
                let parent = bp.open[bp.open.len() - 1];
                let mut c0 = cursor;
                c0.skip_all_spaces(bytes);
                let id = bp.add_child(parent, NodeKind::BlockQuote, c0.pos, raw.end);
                bp.open.push(id);
                last_matched = bp.open.len() - 1;
                all_matched = true;
                maybe_lazy = false;
                tip = id;
                opened_new = true;
                cursor = next;
                continue;
            }
        }

        if let Some((level, sl, hash_start)) = match_atx_heading(bytes, cursor, raw.end) {
            bp.close_unmatched(last_matched, false);
            let parent = bp.open[bp.open.len() - 1];
            bp.add_child(
                parent,
                NodeKind::Heading {
                    level,
                    lines: SpanLines::One(sl),
                },
                hash_start,
                raw.end,
            );
            bp.clear_open_blank();
            bp.extend_open_ends(raw.end);
            return;
        }

        if let Some((fence, fence_start)) = match_code_fence_open(src, cursor) {
            bp.close_unmatched(last_matched, false);
            let parent = bp.open[bp.open.len() - 1];
            let id = bp.add_child(
                parent,
                NodeKind::CodeBlock {
                    fenced: true,
                    fence_char: fence.ch,
                    fence_len: fence.len,
                    fence_indent: fence.indent,
                    info: fence.info,
                    lines: Vec::new(),
                },
                fence_start,
                raw.end,
            );
            bp.open.push(id);
            bp.clear_open_blank();
            bp.extend_open_ends(raw.end);
            return;
        }

        let mut trimmed_c = cursor;
        trimmed_c.skip_all_spaces(bytes);
        if let Some(kind) =
            html::match_start(&src[trimmed_c.pos..raw.content_end], !in_para && !in_table)
        {
            bp.close_unmatched(last_matched, false);
            let parent = bp.open[bp.open.len() - 1];
            let sl = SpanLine {
                start: cursor.pos,
                end: raw.content_end,
                nl_end: raw.end,
            };
            let closes = html::matches_end(kind, &src[cursor.pos..raw.content_end]);
            let id = bp.add_child(
                parent,
                NodeKind::HtmlBlock {
                    kind,
                    lines: SpanLines::One(sl),
                },
                cursor.pos,
                raw.end,
            );
            if !closes {
                bp.open.push(id);
            }
            bp.clear_open_blank();
            bp.extend_open_ends(raw.end);
            return;
        }

        if all_matched && in_para {
            if let Some(level) = match_setext_underline(bytes, cursor) {
                let prev = mem::replace(&mut bp.arena[tip].kind, NodeKind::Removed);
                if let NodeKind::Paragraph { mut lines } = prev {
                    refdef::extract_refdefs(
                        src,
                        &mut lines,
                        &mut bp.refdefs,
                        &mut bp.arena[tip].refdef_state,
                        true,
                    );
                    if !lines.is_empty() {
                        bp.arena[tip].start = lines[0].start;
                        bp.arena[tip].end = raw.end;
                        bp.arena[tip].kind = NodeKind::Heading { level, lines };
                        bp.open.pop();
                        bp.clear_open_blank();
                        bp.extend_open_ends(raw.end);
                        return;
                    }
                    bp.open.pop();
                    last_matched = bp.open.len() - 1;
                    tip = bp.open[last_matched];
                }
            }
        }

        if all_matched && bp.options.contains(Options::ENABLE_TABLES) {
            let allow_interrupt = bp.options.contains(Options::TABLES_INTERRUPT_PARAGRAPH);
            let can_upgrade_table = {
                let node = &mut bp.arena[tip];
                match &node.kind {
                    NodeKind::Paragraph { lines } => {
                        lines.len() == 1
                            || (allow_interrupt && node.last_line_table_header && lines.len() > 1)
                            || refdef::can_retry_refdefs(src, lines, &mut node.refdef_state)
                    }
                    _ => false,
                }
            };
            if can_upgrade_table {
                if let Some(alignments) = parse_delimiter_row(&src[trimmed_c.pos..raw.content_end])
                {
                    match try_upgrade_table(bp, src, tip, alignments, raw.end) {
                        TableUpgrade::Upgraded => return,
                        TableUpgrade::Cleared => {
                            bp.open.pop();
                            last_matched = bp.open.len() - 1;
                            tip = bp.open[last_matched];
                        }
                        TableUpgrade::Unchanged => {}
                    }
                }
            }
        }

        if match_thematic_break(bytes, cursor) {
            bp.close_unmatched(last_matched, false);
            let parent = bp.open[bp.open.len() - 1];
            bp.add_child(parent, NodeKind::ThematicBreak, trimmed_c.pos, raw.end);
            bp.clear_open_blank();
            bp.extend_open_ends(raw.end);
            return;
        }

        if can_open {
            if let Some(next_item) = try_open_list_item(
                bp,
                bytes,
                raw.end,
                cursor,
                last_matched,
                depth,
                matches!(bp.arena[tip].kind, NodeKind::Paragraph { .. }),
            ) {
                last_matched = bp.open.len() - 1;
                all_matched = true;
                maybe_lazy = false;
                tip = bp.open[last_matched];
                opened_new = true;
                cursor = next_item;
                continue;
            }

            if bp.options.contains(Options::ENABLE_FOOTNOTES) {
                if let Some((label, def_start, next)) = match_footnote_def(src, cursor) {
                    bp.close_unmatched(last_matched, false);
                    let parent = bp.open[bp.open.len() - 1];
                    if let Some(norm) = normalize_label(label) {
                        bp.footnotes.insert(norm);
                    }
                    let id = bp.add_child(
                        parent,
                        NodeKind::FootnoteDef { label },
                        def_start,
                        raw.end,
                    );
                    bp.open.push(id);
                    last_matched = bp.open.len() - 1;
                    all_matched = true;
                    maybe_lazy = false;
                    tip = id;
                    opened_new = true;
                    cursor = next;
                    continue;
                }
            }
        }

        break;
    }

    // Phase 3: consume the remainder of the line.
    if cursor.is_blank(bytes) {
        let closed_tip = (last_matched + 1 < bp.open.len()).then(|| bp.open[bp.open.len() - 1]);
        bp.close_unmatched(last_matched, true);
        if !opened_new {
            if let Some(ct) = closed_tip {
                bp.arena[ct].last_line_blank = true;
            }
            let keep_upto = (last_matched + 1).min(bp.open.len());
            // Record the blank line on the kept container's last direct child as well so
            // already-closed blocks (headings, thematic breaks, closed fenced code,
            // single-line HTML) and just-closed blockquotes do not lose it when a later
            // sibling clears open-ancestor flags (CommonMark §5.3).
            if let Some(last_child) = bp.arena[bp.open[keep_upto - 1]].last_child {
                bp.arena[last_child].last_line_blank = true;
            }
            bp.mark_ancestors_blank(keep_upto);
        }
        return;
    }

    let continue_leaf = !opened_new
        && (maybe_lazy
            || (all_matched
                && matches!(
                    bp.arena[tip].kind,
                    NodeKind::Paragraph { .. } | NodeKind::Table(_)
                )));
    if continue_leaf {
        let can_be_table_header = all_matched && cursor.indent(bytes) < 4;
        let collect_cells = bp.collect_cells;
        cursor.skip_all_spaces(bytes);
        let node = &mut bp.arena[tip];
        match &mut node.kind {
            NodeKind::Paragraph { lines } => {
                lines.push(SpanLine {
                    start: cursor.pos,
                    end: raw.content_end,
                    nl_end: raw.end,
                });
                node.last_line_table_header = can_be_table_header;
            }
            NodeKind::Table(table) => {
                let row_range = cursor.pos..raw.content_end;
                let cell_end = if collect_cells {
                    let ncols = table.alignments.len();
                    split_table_row_into(
                        src,
                        cursor.pos,
                        raw.content_end,
                        ncols,
                        Some(&mut table.cells),
                    );
                    table.cells.len()
                } else {
                    0
                };
                table.rows.push(TableRow {
                    range: row_range,
                    cell_end,
                });
            }
            _ => {}
        }
        bp.clear_open_blank();
        bp.extend_open_ends(raw.end);
        return;
    }

    bp.close_unmatched(last_matched, false);
    let top = bp.open[bp.open.len() - 1];
    cursor.skip_all_spaces(bytes);
    let lines = SpanLines::One(SpanLine {
        start: cursor.pos,
        end: raw.content_end,
        nl_end: raw.end,
    });
    let id = bp.add_child(top, NodeKind::Paragraph { lines }, cursor.pos, raw.end);
    bp.open.push(id);
    bp.clear_open_blank();
    bp.extend_open_ends(raw.end);
}

fn open_indented_code(
    bp: &mut BlockParser<'_>,
    bytes: &[u8],
    raw: RawLine,
    last_matched: usize,
    cursor: &mut Cursor,
) {
    bp.close_unmatched(last_matched, false);
    let parent = bp.open[bp.open.len() - 1];
    let start = cursor.pos;
    cursor.skip_spaces_up_to(bytes, 4);
    let cl = CodeLine {
        start: cursor.pos,
        end: raw.content_end,
        nl_end: raw.end,
        virtual_spaces: cursor.virtual_spaces(),
    };
    let id = bp.add_child(
        parent,
        NodeKind::CodeBlock {
            fenced: false,
            fence_char: 0,
            fence_len: 0,
            fence_indent: 0,
            info: "",
            lines: vec![cl],
        },
        start,
        raw.end,
    );
    bp.open.push(id);
    bp.clear_open_blank();
    bp.extend_open_ends(raw.end);
}

enum TableUpgrade {
    Upgraded,
    Cleared,
    Unchanged,
}

fn try_upgrade_table<'a>(
    bp: &mut BlockParser<'a>,
    src: &'a str,
    tip: NodeId,
    alignments: Vec<crate::event::Alignment>,
    raw_end: usize,
) -> TableUpgrade {
    let prev = mem::replace(&mut bp.arena[tip].kind, NodeKind::Removed);
    let NodeKind::Paragraph { mut lines } = prev else {
        bp.arena[tip].kind = prev;
        return TableUpgrade::Unchanged;
    };
    if lines.len() > 1 || lines.first().is_some_and(|l| src.as_bytes()[l.start] == b'[') {
        refdef::extract_refdefs(
            src,
            &mut lines,
            &mut bp.refdefs,
            &mut bp.arena[tip].refdef_state,
            false,
        );
    }
    if !matches!(
        bp.arena[tip].refdef_state,
        refdef::RefDefState::WaitByte { .. }
    ) {
        if lines.len() == 1 {
            let hdr_line = lines[0];
            if let Some(table) = try_build_table(src, hdr_line, alignments, bp.collect_cells) {
                bp.arena[tip].start = hdr_line.start;
                bp.arena[tip].end = raw_end;
                bp.arena[tip].kind = NodeKind::Table(table);
                bp.clear_open_blank();
                bp.extend_open_ends(raw_end);
                return TableUpgrade::Upgraded;
            }
        } else if lines.len() > 1
            && bp.arena[tip].last_line_table_header
            && bp.options.contains(Options::TABLES_INTERRUPT_PARAGRAPH)
        {
            let hdr_line = lines[lines.len() - 1];
            let hdr_bytes = &src.as_bytes()[hdr_line.start..hdr_line.end];
            // Require at least one unescaped `|` in the interrupting header line (matching
            // `table.rs`'s backslash rule) so ordinary prose followed by `|---|` stays text.
            let has_pipe = hdr_bytes
                .iter()
                .enumerate()
                .any(|(i, &b)| b == b'|' && (i == 0 || hdr_bytes[i - 1] != b'\\'));
            if has_pipe {
                if let Some(table) = try_build_table(src, hdr_line, alignments, bp.collect_cells) {
                    lines.pop();
                    bp.arena[tip].start = lines[0].start;
                    bp.arena[tip].end = lines[lines.len() - 1].end;
                    bp.arena[tip].kind = NodeKind::Paragraph { lines };
                    bp.open.pop();
                    let parent = bp.open[bp.open.len() - 1];
                    let table_id = bp.add_child(
                        parent,
                        NodeKind::Table(table),
                        hdr_line.start,
                        raw_end,
                    );
                    bp.open.push(table_id);
                    bp.clear_open_blank();
                    bp.extend_open_ends(raw_end);
                    return TableUpgrade::Upgraded;
                }
            }
        }
    }
    if lines.is_empty() {
        return TableUpgrade::Cleared;
    }
    bp.arena[tip].start = lines[0].start;
    bp.arena[tip].kind = NodeKind::Paragraph { lines };
    TableUpgrade::Unchanged
}

fn try_build_table(
    src: &str,
    hdr_line: SpanLine,
    alignments: Vec<crate::event::Alignment>,
    collect_cells: bool,
) -> Option<Box<TableNode>> {
    let ncols = alignments.len();
    let mut cells = if collect_cells {
        Vec::with_capacity(ncols.min(16))
    } else {
        Vec::new()
    };
    let header_cols = split_table_row_into(
        src,
        hdr_line.start,
        hdr_line.end,
        ncols,
        collect_cells.then_some(&mut cells),
    );
    if header_cols != ncols {
        return None;
    }
    let header_end = cells.len();
    Some(Box::new(TableNode {
        alignments,
        header_range: hdr_line.start..hdr_line.end,
        header_end,
        cells,
        rows: Vec::new(),
    }))
}

fn try_open_list_item(
    bp: &mut BlockParser<'_>,
    bytes: &[u8],
    raw_end: usize,
    cursor: Cursor,
    last_matched: usize,
    depth: usize,
    interrupts: bool,
) -> Option<Cursor> {
    let marker = match_list_marker(bytes, cursor)?;
    let top_matched = bp.open[last_matched];
    let open_list = match bp.arena[top_matched].kind {
        NodeKind::List {
            ordered, delimiter, ..
        } => Some((ordered, delimiter)),
        _ => None,
    };
    let is_list = open_list.is_some();
    let same_list = open_list == Some((marker.ordered, marker.delimiter));
    // CommonMark §5.2/§5.3 (matching `pulldown-cmark` 0.13): the non-empty / start-at-1
    // restriction applies whenever interrupting an open paragraph (including across a lazy
    // container continuation), except at an enclosing list boundary (`is_list`).
    if interrupts && !is_list && (marker.rest_blank || (marker.ordered && marker.start != 1)) {
        return None;
    }
    let needed = if is_list { 1 } else { 2 };
    if depth + needed > bp.max_block_depth {
        return None;
    }
    bp.close_unmatched(last_matched, same_list);
    if !same_list {
        let parent = bp.open[bp.open.len() - 1];
        let list_id = bp.add_child(
            parent,
            NodeKind::List {
                ordered: marker.ordered,
                start: marker.start,
                delimiter: marker.delimiter,
                tight: true,
            },
            marker.marker_start,
            raw_end,
        );
        bp.open.push(list_id);
    }
    let list_id = bp.open[bp.open.len() - 1];
    let item_id = bp.add_child(
        list_id,
        NodeKind::Item {
            padding: marker.padding,
        },
        marker.marker_start,
        raw_end,
    );
    bp.open.push(item_id);
    Some(marker.next)
}
