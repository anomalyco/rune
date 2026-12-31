//! Document-place tracking and [`SelectedText`](rune::SelectedText) resolution for [`Rendered`].

use std::ops::Range;

use super::super::{Block, BlockMap, Inline, Source, SpanMap, bidi};
use super::{RenderedBlock, visible};

/// One step from a Markdown document's root down to a [`Rendered::texts`](super::Rendered::texts)
/// entry, returned by [`Rendered::place`](super::Rendered::place).
///
/// Block quotes nest [`TextStep::Block`] directly inside the outer block's [`TextStep::Block`].
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextStep {
    /// Zero-based block index inside the document root, a list item, a block quote, or a
    /// `<details>` block (where a `<summary>`, when present, is `Block(0)`).
    Block(usize),
    /// Zero-based item index inside a list block.
    Item(usize),
    /// The header row of a table block.
    Head,
    /// Zero-based body row index inside a table block.
    Row(usize),
    /// Zero-based cell index inside a table header or body row.
    Cell(usize),
}

/// `(shown_pad_start, pad_len, cumulative_pad_including_this)` for non-monospace 4-column tab
/// expansion, matching `render/code.rs::prepare_code_spans`.
type TabPad = (u32, u32, u32);

/// UTF-8 byte length of each UAX #9 isolate mark (`\u{2066}` LRI / `\u{2069}` PDI) inserted by
/// [`El::isolate`](rune::El::isolate).
pub(in crate::markdown) const ISOLATE_MARK_LEN: u32 = 3;

/// `(drawn_start, drawn_end, vis_start)` mapping bytes of a drawn `Inline` / code string (which
/// may contain unmapped inline-code padding, inner isolate marks, or outer `El::isolate` marks)
/// into `RenderedBlock::text`.
type RawSpan = (u32, u32, u32);

#[derive(Clone, Debug)]
pub(super) struct DiffLine {
    raw_start: u32,
    raw_len: u32,
    expanded_len: u32,
    tabs: Box<[TabPad]>,
}

#[derive(Clone, Debug)]
pub(super) enum DrawnMap {
    /// Drawn bytes equal `RenderedBlock::text` bytes 1:1.
    Identity,
    /// Drawn bytes contain unmapped gaps (inline-code padding, isolate marks) omitted from `vis`.
    Spans(Box<[RawSpan]>),
    /// Code block (or fallback Mermaid fence) that may have non-monospace tab padding.
    Code {
        raw_len: u32,
        expanded_len: u32,
        tabs: Box<[TabPad]>,
        spans: Box<[RawSpan]>,
    },
    /// Diff block drawn as one selectable text element per line (`l0`, `l1`, ...).
    Diff {
        lines: Box<[DiffLine]>,
        spans: Box<[RawSpan]>,
    },
}

#[derive(Clone, Debug)]
pub(super) enum PlaceNode {
    None,
    Leaf(usize),
    Diff(usize),
    Quote(Vec<PlaceNode>),
    List(Vec<Vec<PlaceNode>>),
    Table {
        head: Vec<Option<usize>>,
        rows: Vec<Vec<Option<usize>>>,
    },
}

/// Computes non-overlapping, document-order top-level block source byte ranges from `starts`.
pub(super) fn build_block_sources(starts: &[usize], src_len: usize) -> Vec<Range<usize>> {
    let mut out = Vec::with_capacity(starts.len());
    let mut prev_end = 0usize;
    for (i, &raw_start) in starts.iter().enumerate() {
        let start = raw_start.min(src_len).max(prev_end);
        let end = starts
            .get(i + 1)
            .copied()
            .unwrap_or(src_len)
            .min(src_len)
            .max(start);
        out.push(start..end);
        prev_end = end;
    }
    out
}

fn compute_tab_pads(text: &str) -> (u32, Box<[TabPad]>) {
    if !text.contains('\t') {
        return (text.len() as u32, Box::new([]));
    }
    let mut tabs = Vec::new();
    let mut shown_len = 0usize;
    let mut total_pad = 0usize;
    let mut col = 0usize;
    for c in text.chars() {
        if c == '\t' {
            let pad = 3 - col % 4;
            if pad > 0 {
                total_pad += pad;
                tabs.push(((shown_len + 1) as u32, pad as u32, total_pad as u32));
            }
            shown_len += 1 + pad;
            col += 1 + pad;
        } else {
            col = if c == '\n' { 0 } else { col + 1 };
            shown_len += c.len_utf8();
        }
    }
    (shown_len as u32, tabs.into_boxed_slice())
}

fn unexpand_tab_offset(drawn: usize, tabs: &[TabPad]) -> usize {
    let idx = tabs.partition_point(|&(pad_start, _, _)| (pad_start as usize) <= drawn);
    if idx == 0 {
        return drawn;
    }
    let (pad_start, pad_len, total) = tabs[idx - 1];
    let (ps, pl, tot) = (pad_start as usize, pad_len as usize, total as usize);
    let prev_total = tot - pl;
    if drawn < ps + pl {
        ps - prev_total
    } else {
        drawn - tot
    }
}

/// Sorted byte offsets in `inl.text` where `bidi::apply_inline_bidi` inserts a 3-byte
/// `El::isolate` mark (matching `El::isolate`'s bounds, char-boundary, and first-writer-wins
/// disjointness checks on `inline_dir_and_units`'s start-sorted runs). Touching runs `a..b` and
/// `b..c` emit `b` twice so both the closing PDI and opening LRI are counted.
pub(in crate::markdown) fn inline_isolate_marks(inl: &Inline) -> Vec<u32> {
    let (_, runs) = bidi::inline_dir_and_units(inl);
    if runs.is_empty() {
        return Vec::new();
    }
    let text = inl.text.as_str();
    let mut marks = Vec::with_capacity(runs.len() * 2);
    let mut prev_end = 0usize;
    for r in runs {
        if r.start >= prev_end
            && r.start < r.end
            && r.end <= text.len()
            && text.is_char_boundary(r.start)
            && text.is_char_boundary(r.end)
        {
            prev_end = r.end;
            marks.push(r.start as u32);
            marks.push(r.end as u32);
        }
    }
    marks
}

fn build_raw_spans(text: &str, map: &SpanMap, marks: &[u32]) -> Box<[RawSpan]> {
    let contiguous = marks.is_empty()
        && !map.0.is_empty()
        && map.0[0].out_start == 0
        && map.0[map.0.len() - 1].out_end as usize == text.len()
        && map.0.windows(2).all(|w| w[0].out_end == w[1].out_start);
    if contiguous {
        return Box::new([]);
    }
    let mut spans = Vec::with_capacity(map.0.len() + marks.len());
    let mut vis_pos = 0u32;
    let mut mi = 0usize;
    let mut shift = 0u32;
    for e in &map.0 {
        let out_r = e.out();
        let Some(slice) = text.get(out_r.clone()) else { continue };
        if slice.is_empty() {
            continue;
        }
        let mut cur = out_r.start as u32;
        let end = out_r.end as u32;
        while mi < marks.len() && marks[mi] <= cur {
            shift += ISOLATE_MARK_LEN;
            mi += 1;
        }
        while mi < marks.len() && marks[mi] < end {
            let m = marks[mi];
            if m > cur {
                spans.push((cur + shift, m + shift, vis_pos));
                vis_pos += m - cur;
                cur = m;
            }
            shift += ISOLATE_MARK_LEN;
            mi += 1;
        }
        if cur < end {
            spans.push((cur + shift, end + shift, vis_pos));
            vis_pos += end - cur;
        }
    }
    spans.into_boxed_slice()
}

fn map_raw_to_vis(vis: &str, spans: &[RawSpan], raw: Range<usize>) -> Range<usize> {
    let (mut v0, mut v1) = if spans.is_empty() {
        (raw.start.min(vis.len()), raw.end.min(vis.len()))
    } else {
        let si = spans.partition_point(|&(_, re, _)| (re as usize) <= raw.start);
        let v0 = match spans.get(si) {
            Some(&(rs, _, vs)) => {
                let (rs, vs) = (rs as usize, vs as usize);
                if raw.start <= rs { vs } else { vs + (raw.start - rs) }
            }
            None => vis.len(),
        };
        let ei = spans.partition_point(|&(rs, _, _)| (rs as usize) < raw.end);
        let v1 = if ei == 0 {
            0
        } else {
            let (rs, re, vs) = spans[ei - 1];
            let (rs, re, vs) = (rs as usize, re as usize, vs as usize);
            if raw.end >= re { vs + (re - rs) } else { vs + (raw.end - rs) }
        };
        (v0.min(vis.len()), v1.min(vis.len()))
    };
    v0 = vis.floor_char_boundary(v0);
    v1 = vis.ceil_char_boundary(v1);
    if v1 < v0 {
        v1 = v0;
    }
    v0..v1
}

#[derive(Clone, Copy)]
enum LeafKind<'a> {
    Inline(&'a Inline),
    Plain,
    Code,
    Diff,
}

fn push_leaf(
    src: &str,
    text: &str,
    map: &SpanMap,
    kind: LeafKind<'_>,
    is_mermaid: bool,
    place: &[TextStep],
    out: &mut Vec<RenderedBlock>,
) -> Option<usize> {
    #[cfg(not(feature = "mermaid"))]
    let _ = is_mermaid;
    let (vis, segments) = visible(src, text, map)?;
    let marks = match kind {
        LeafKind::Inline(inl) => inline_isolate_marks(inl),
        LeafKind::Plain | LeafKind::Code | LeafKind::Diff => Vec::new(),
    };
    let spans = build_raw_spans(text, map, &marks);
    let drawn = match kind {
        LeafKind::Inline(_) | LeafKind::Plain => {
            if spans.is_empty() { DrawnMap::Identity } else { DrawnMap::Spans(spans) }
        }
        LeafKind::Code => {
            let (expanded_len, tabs) = compute_tab_pads(text);
            if tabs.is_empty() && spans.is_empty() {
                DrawnMap::Identity
            } else {
                DrawnMap::Code { raw_len: text.len() as u32, expanded_len, tabs, spans }
            }
        }
        LeafKind::Diff => {
            let mut lines = Vec::new();
            let mut line_start = 0usize;
            for raw_line in text.split('\n') {
                let raw_len = raw_line.len();
                let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
                let (expanded_len, tabs) = compute_tab_pads(line);
                lines.push(DiffLine {
                    raw_start: line_start as u32,
                    raw_len: line.len() as u32,
                    expanded_len,
                    tabs,
                });
                line_start += raw_len + 1;
            }
            DrawnMap::Diff { lines: lines.into_boxed_slice(), spans }
        }
    };
    let idx = out.len();
    out.push(RenderedBlock {
        text: vis.into_owned(),
        segments,
        place: place.to_vec().into_boxed_slice(),
        drawn,
        #[cfg(feature = "mermaid")]
        is_mermaid,
    });
    Some(idx)
}

pub(super) fn collect_blocks(
    src: &str,
    blocks: &[Block],
    sources: &[Source],
    next_source: &mut usize,
    maps: &[BlockMap],
    place: &mut Vec<TextStep>,
    out: &mut Vec<RenderedBlock>,
) -> Vec<PlaceNode> {
    let empty = &BlockMap::None;
    let mut nodes = Vec::with_capacity(blocks.len());
    for (bi, (b, map)) in blocks.iter().zip(maps.iter().chain(std::iter::repeat(empty))).enumerate() {
        place.push(TextStep::Block(bi));
        let node = match (b, map) {
            (Block::Para(inl) | Block::Heading(_, inl), BlockMap::Inline(m)) => {
                push_leaf(src, &inl.text, m, LeafKind::Inline(inl), false, place, out)
                    .map_or(PlaceNode::None, PlaceNode::Leaf)
            }
            (Block::Para(inl), BlockMap::DeepTail { map, .. }) => {
                push_leaf(src, &inl.text, map, LeafKind::Code, false, place, out)
                    .map_or(PlaceNode::None, PlaceNode::Leaf)
            }
            (Block::Image { alt, .. }, BlockMap::Inline(m)) => {
                push_leaf(src, alt, m, LeafKind::Plain, false, place, out)
                    .map_or(PlaceNode::None, PlaceNode::Leaf)
            }
            (Block::Code(code), BlockMap::Code(m)) => {
                let n = *next_source;
                *next_source += 1;
                if super::skip_math_code(sources, n, code) {
                    PlaceNode::None
                } else {
                    push_leaf(src, code, m, LeafKind::Code, false, place, out)
                        .map_or(PlaceNode::None, PlaceNode::Leaf)
                }
            }
            (Block::Diff(code), BlockMap::Diff { map: m, .. } | BlockMap::Code(m)) => {
                push_leaf(src, code, m, LeafKind::Diff, false, place, out)
                    .map_or(PlaceNode::None, PlaceNode::Diff)
            }
            (Block::Mermaid(code), BlockMap::Code(m)) => {
                *next_source += 1;
                if super::skip_mermaid_code(code) {
                    PlaceNode::None
                } else {
                    push_leaf(src, code, m, LeafKind::Code, true, place, out)
                        .map_or(PlaceNode::None, PlaceNode::Leaf)
                }
            }
            (Block::Table(t), BlockMap::Table(tm)) => {
                let mut head = Vec::with_capacity(t.head.len());
                place.push(TextStep::Head);
                for (ci, (cell, cm)) in t.head.iter().zip(&tm.head).enumerate() {
                    place.push(TextStep::Cell(ci));
                    head.push(push_leaf(src, &cell.text, cm, LeafKind::Inline(cell), false, place, out));
                    place.pop();
                }
                place.pop();
                let mut rows = Vec::with_capacity(t.rows.len());
                for (ri, (row, rmaps)) in t.rows.iter().zip(&tm.rows).enumerate() {
                    place.push(TextStep::Row(ri));
                    let mut r_out = Vec::with_capacity(row.len());
                    for (ci, (cell, cm)) in row.iter().zip(rmaps).enumerate() {
                        place.push(TextStep::Cell(ci));
                        r_out.push(push_leaf(src, &cell.text, cm, LeafKind::Inline(cell), false, place, out));
                        place.pop();
                    }
                    place.pop();
                    rows.push(r_out);
                }
                PlaceNode::Table { head, rows }
            }
            (Block::List { items, .. }, BlockMap::List(item_maps)) => {
                let mut list_nodes = Vec::with_capacity(items.len());
                for (ii, (item, imap)) in items.iter().zip(item_maps).enumerate() {
                    place.push(TextStep::Item(ii));
                    list_nodes.push(collect_blocks(src, item, sources, next_source, imap, place, out));
                    place.pop();
                }
                PlaceNode::List(list_nodes)
            }
            (Block::Quote(inner), BlockMap::Quote(inner_maps, _)) => {
                PlaceNode::Quote(collect_blocks(src, inner, sources, next_source, inner_maps, place, out))
            }
            (Block::Code(_) | Block::Mermaid(_), _) => {
                *next_source += 1;
                PlaceNode::None
            }
            _ => PlaceNode::None,
        };
        place.pop();
        nodes.push(node);
    }
    nodes
}

fn parse_prefixed(seg: &str, prefix: &str) -> Option<usize> {
    let digits = seg.strip_prefix(prefix)?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn strip_chunk_prefix(path: &str) -> &str {
    let Some((g, rest)) = path.split_once('/') else { return path };
    if parse_prefixed(g, "g").is_none() {
        return path;
    }
    let Some((c, tail)) = rest.split_once('/') else { return path };
    if parse_prefixed(c, "c").is_none() {
        return path;
    }
    tail
}

fn match_named_block<'a>(names: &[String], rel: &'a str) -> Option<(usize, &'a str)> {
    let (idx, key) = names
        .iter()
        .enumerate()
        .filter(|(_, k)| {
            rel == k.as_str() || rel.strip_prefix(k.as_str()).is_some_and(|r| r.starts_with('/'))
        })
        .max_by_key(|(_, k)| k.len())?;
    let tail = rel.strip_prefix(key.as_str()).unwrap_or("");
    Some((idx, tail.strip_prefix('/').unwrap_or(tail)))
}

fn resolve_top_block<'a>(names: &[String], rel: &'a str) -> Option<(usize, &'a str)> {
    if !names.is_empty() {
        if let Some(hit) = match_named_block(names, rel) {
            return Some(hit);
        }
        if let Some(after_win) = rel.strip_prefix("vblocks/")
            && let Some(hit) = match_named_block(names, after_win)
        {
            return Some(hit);
        }
        let after_win = rel.strip_prefix("vblocks/").unwrap_or(rel);
        let stripped = strip_chunk_prefix(after_win);
        if stripped.len() != after_win.len() {
            return match_named_block(names, stripped);
        }
        return None;
    }
    let after_win = rel.strip_prefix("vblocks/").unwrap_or(rel);
    let stripped = strip_chunk_prefix(after_win);
    let (head, tail) = stripped.split_once('/').unwrap_or((stripped, ""));
    Some((parse_prefixed(head, "b")?, tail))
}

fn resolve_node(mut cur: &PlaceNode, rest: &str) -> Option<(usize, Option<usize>)> {
    let mut segs = rest.split('/').filter(|s| !s.is_empty());
    loop {
        match cur {
            PlaceNode::None => return None,
            PlaceNode::Leaf(idx) => {
                if segs.any(|s| s == "more" || s == "placeholder") {
                    return None;
                }
                return Some((*idx, None));
            }
            PlaceNode::Diff(idx) => {
                let line = segs.find_map(|s| parse_prefixed(s, "l"));
                return Some((*idx, line));
            }
            PlaceNode::Quote(children) => {
                let idx = loop {
                    let seg = segs.next()?;
                    if matches!(seg, "alert-title" | "details-title" | "details-mark") {
                        return None;
                    }
                    if let Some(b) = parse_prefixed(seg, "b") {
                        break b;
                    }
                };
                cur = children.get(idx)?;
            }
            PlaceNode::List(items) => {
                let item_idx = segs.find_map(|s| parse_prefixed(s, "i"))?;
                let blk_idx = segs.find_map(|s| parse_prefixed(s, "b"))?;
                cur = items.get(item_idx)?.get(blk_idx)?;
            }
            PlaceNode::Table { head, rows } => {
                let cells = loop {
                    let seg = segs.next()?;
                    if seg == "trunc" {
                        return None;
                    }
                    if seg == "th" {
                        break head.as_slice();
                    }
                    if let Some(r) = parse_prefixed(seg, "r").or_else(|| parse_prefixed(seg, "vr")) {
                        break rows.get(r)?.as_slice();
                    }
                };
                let col_idx = segs.find_map(|s| parse_prefixed(s, "c"))?;
                return cells.get(col_idx).copied().flatten().map(|idx| (idx, None));
            }
        }
    }
}

pub(super) fn resolve_text_at(
    blocks: &[RenderedBlock],
    tree: &[PlaceNode],
    names: &[String],
    root: &str,
    piece: &rune::SelectedText,
) -> Option<(usize, Range<usize>)> {
    let path = piece.path();
    let rel = if root.is_empty() {
        path
    } else {
        let prefix = root.strip_suffix('/').unwrap_or(root);
        let after = path.strip_prefix(prefix)?;
        after.strip_prefix('/')?
    };
    let (block_idx, tail) = resolve_top_block(names, rel)?;
    let (text_idx, diff_line) = resolve_node(tree.get(block_idx)?, tail)?;
    let entry = blocks.get(text_idx)?;
    let drawn_range = piece.range();
    let piece_len = piece.len();
    let vis_range = match &entry.drawn {
        DrawnMap::Identity => map_raw_to_vis(&entry.text, &[], drawn_range),
        DrawnMap::Spans(spans) => map_raw_to_vis(&entry.text, spans, drawn_range),
        DrawnMap::Code { raw_len, expanded_len, tabs, spans } => {
            let expanded = *expanded_len > *raw_len && piece_len == *expanded_len as usize;
            let raw = if expanded {
                unexpand_tab_offset(drawn_range.start, tabs)..unexpand_tab_offset(drawn_range.end, tabs)
            } else {
                drawn_range
            };
            map_raw_to_vis(&entry.text, spans, raw)
        }
        DrawnMap::Diff { lines, spans } => {
            let line = lines.get(diff_line?)?;
            let base = line.raw_start as usize;
            let rlen = line.raw_len as usize;
            let raw = if rlen == 0 {
                base..base
            } else {
                let expanded = line.expanded_len > line.raw_len && piece_len == line.expanded_len as usize;
                let (a, b) = if expanded {
                    (
                        unexpand_tab_offset(drawn_range.start, &line.tabs),
                        unexpand_tab_offset(drawn_range.end, &line.tabs),
                    )
                } else {
                    (drawn_range.start, drawn_range.end)
                };
                (base + a.min(rlen))..(base + b.min(rlen))
            };
            map_raw_to_vis(&entry.text, spans, raw)
        }
    };
    Some((text_idx, vis_range))
}
