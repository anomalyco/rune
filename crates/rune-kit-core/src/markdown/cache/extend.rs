//! Incremental stream extension planning and in-place tail splicing for [`super::Parsed`].

use std::rc::Rc;

use super::super::memo::{self, PreBlock, PreItem};
use super::super::parser::{self, BlockMap, Cut, ParsedDoc};
use super::super::transform;
use super::super::{Block, Dialect, InputTransform};
#[cfg(test)]
use super::{PARSES, REPARSED_BLOCKS};
use super::{Meta, Parsed, bytes, deep_tail, last_newline_after, rc_into_inner, rc_into_vec, ref_def, table_tail};

pub(super) enum ExtendPlan {
    DeepTail {
        base_len: usize,
        cut_start: usize,
        min_cols: usize,
        cut_fallback: Option<(usize, Cut, ref_def::ScanState)>,
    },
    TableTail { base_len: usize, open: table_tail::OpenTableTail, eof_scan: ref_def::ScanState },
    Cut { base_len: usize, cut_idx: usize, cut: Cut, eof_scan: ref_def::ScanState },
}

pub(super) fn plan_extend(
    base: &Parsed,
    base_len: usize,
    src: &str,
    allow_deep_tail: bool,
    allow_table_tail: bool,
    has_transform: bool,
) -> Option<ExtendPlan> {
    if allow_deep_tail && let Some((cut_start, min_cols)) = can_extend_eof_deep_tail(base, base_len, src) {
        let cut_fallback = if has_transform { find_extend_cut(base, base_len, src) } else { None };
        return Some(ExtendPlan::DeepTail { base_len, cut_start, min_cols, cut_fallback });
    }
    if allow_table_tail && let Some((open, eof_scan)) = table_tail::plan_table_tail(base, base_len, src) {
        return Some(ExtendPlan::TableTail { base_len, open, eof_scan });
    }
    find_extend_cut(base, base_len, src)
        .map(|(cut_idx, cut, eof_scan)| ExtendPlan::Cut { base_len, cut_idx, cut, eof_scan })
}

/// Invalidates and rebuilds `base_meta`'s trailing `PreBlock` / `PreItem` chain along the spine
/// whose leaf `DeepTail` block was replaced by `extend_eof_deep_tail_owned`, keeping settled
/// earlier top-level `Rc<PreBlock>`s (`0..last`) and settled sibling `PreItem`s (`0..k-1`)
/// untouched.
fn replace_eof_deep_tail_last_meta(base_meta: &Meta, blocks: &[Block], maps: &[BlockMap]) -> Option<Rc<PreBlock>> {
    enum Spine<'a> { Quote(&'a PreBlock), List(Option<u64>, &'a PreBlock, &'a PreItem) }
    if blocks.is_empty() || base_meta.len() != blocks.len() || maps.len() != blocks.len() { return None; }
    let last = blocks.len() - 1;
    let (mut b, mut m, mut pb) = (&blocks[last], &maps[last], base_meta[last].as_ref());
    let mut spine = Vec::new();
    let mut cur = loop {
        match (b, m) {
            (Block::List { start, items }, BlockMap::List(imaps)) => {
                let pb_items = pb.items();
                if pb_items.len() != items.len() { return None; }
                let (item_pb, item_blocks, item_maps) = (pb_items.last()?, items.last()?, imaps.last()?);
                if item_pb.inner.len() != item_blocks.len() { return None; }
                spine.push(Spine::List(*start, pb, item_pb));
                b = item_blocks.last()?;
                m = item_maps.last()?;
                pb = item_pb.inner.last()?.as_ref();
            }
            (Block::Quote(inner), BlockMap::Quote(imaps)) => {
                let pb_inner = pb.inner();
                if pb_inner.len() != inner.len() { return None; }
                spine.push(Spine::Quote(pb));
                b = inner.last()?;
                m = imaps.last()?;
                pb = pb_inner.last()?.as_ref();
            }
            (Block::Para(_), BlockMap::DeepTail { .. }) => break memo::precompute_block(b, Some(m)),
            _ => return None,
        }
    };
    while let Some(step) = spine.pop() {
        cur = match step {
            Spine::Quote(old_q) => {
                let old_inner = old_q.inner();
                let mut children: Vec<_> = old_inner[..old_inner.len() - 1].to_vec();
                children.push(cur);
                memo::rebuild_quote_meta(children.into_boxed_slice())
            }
            Spine::List(start, old_l, old_it) => {
                let mut item_children: Vec<_> = old_it.inner[..old_it.inner.len() - 1].to_vec();
                item_children.push(cur);
                let new_item = memo::rebuild_item_meta(item_children.into_boxed_slice());
                let old_items = old_l.items();
                let mut items: Vec<_> = old_items[..old_items.len() - 1].to_vec();
                items.push(new_item);
                memo::rebuild_list_meta(start, items.into_boxed_slice())
            }
        };
    }
    Some(cur)
}

fn can_extend_eof_deep_tail(base: &Parsed, base_len: usize, src: &str) -> Option<(usize, usize)> {
    let (cut_start, min_cols) = base.eof_deep_tail?;
    if cut_start > base_len || base_len > src.len() { return None; }
    let check_from = base.last_nl.map_or(cut_start, |i| (i + 1).max(cut_start));
    if deep_tail::deep_tail_may_have_ref_def(src.as_bytes(), cut_start, check_from) { return None; }
    let bytes = src.as_bytes();
    let mut pos = check_from;
    while pos < bytes.len() {
        if let Some(rel_nl) = bytes[pos..].iter().position(|&b| b == b'\n') {
            let nl = pos + rel_nl;
            let (cols, _, fence) = parser::line_indent_cols(&bytes[pos..nl]);
            if fence || cols < min_cols { return None; }
            pos = nl + 1;
        } else {
            let (cols, blank, fence) = parser::line_indent_cols(&bytes[pos..]);
            if !blank && (fence || cols < min_cols) { return None; }
            break;
        }
    }
    let (mut b, mut m) = (base.doc.0.last()?, base.doc.4.last()?);
    loop {
        match (b, m) {
            (Block::List { items, .. }, BlockMap::List(imaps)) => { b = items.last()?.last()?; m = imaps.last()?.last()?; }
            (Block::Quote(inner), BlockMap::Quote(imaps)) => { b = inner.last()?; m = imaps.last()?; }
            (Block::Para(_), BlockMap::DeepTail { .. }) => return Some((cut_start, min_cols)),
            _ => return None,
        }
    }
}

pub(super) fn extend_eof_deep_tail_owned(
    base: Parsed,
    base_len: usize,
    (cut_start, min_cols): (usize, usize),
    src: &str,
    streaming: bool,
) -> Parsed {
    let (nb, nm) = parser::build_deep_tail(src, cut_start..src.len());
    let Parsed {
        doc: (blocks_rc, sources, tasks, starts, maps_rc),
        cuts, meta: meta_rc, chunks: chunks_rc, mut ast_bytes, mut meta_bytes,
        has_ref_def, eof_scan, last_nl, ..
    } = base;
    let (mut new_blocks, blocks_cloned) = rc_into_vec(blocks_rc);
    let (mut new_maps, maps_cloned) = rc_into_vec(maps_rc);
    let delta = deep_tail::replace_eof_deep_tail(&mut new_blocks, &mut new_maps, nb, nm);
    debug_assert!(delta.is_some(), "can_extend_eof_deep_tail validated trailing DeepTail");
    if blocks_cloned || maps_cloned {
        ast_bytes = bytes::doc_ast_bytes(&new_blocks, &new_maps, &sources);
    } else if let Some((old_b, new_b)) = delta {
        ast_bytes = ast_bytes.saturating_sub(old_b) + new_b;
    }
    let last = new_blocks.len().saturating_sub(1);
    let new_meta = match replace_eof_deep_tail_last_meta(&meta_rc, &new_blocks, &new_maps) {
        Some(cur) => {
            let (mut m, _) = rc_into_vec(meta_rc);
            if let Some(slot) = m.get_mut(last) {
                meta_bytes = meta_bytes.saturating_sub(slot.heap_bytes()) + cur.heap_bytes();
                *slot = cur;
            }
            m
        }
        None => {
            let m: Vec<_> = new_blocks.iter().enumerate().map(|(i, b)| memo::precompute_block(b, new_maps.get(i))).collect();
            meta_bytes = m.iter().map(|p| p.heap_bytes()).sum();
            m
        }
    };
    let mut chunks = rc_into_inner(chunks_rc);
    if streaming { chunks.sync(last, &new_blocks, &new_meta, &sources, &tasks, &new_maps); }
    Parsed {
        doc: (Rc::new(new_blocks), sources, tasks, starts, Rc::new(new_maps)),
        cuts, meta: Rc::new(new_meta), chunks: Rc::new(chunks), ast_bytes, meta_bytes, has_ref_def, edited: false,
        eof_scan: if has_ref_def { eof_scan } else { ref_def::scan_from(eof_scan, &src.as_bytes()[base_len..]).0 },
        last_nl: last_newline_after(src.as_bytes(), base_len, last_nl),
        eof_deep_tail: Some((cut_start, min_cols)),
        table_tail: table_tail::TableTail::None,
    }
}

/// Finds the last top-level block boundary on a finished line at or before `base_len`, advancing
/// `base.eof_scan` over only `base_len..src.len()` (`O(delta)`). A real reference definition
/// (`[x]: url`) can change links anywhere, so a source that has or may complete one parses whole.
fn find_extend_cut(base: &Parsed, base_len: usize, src: &str) -> Option<(usize, Cut, ref_def::ScanState)> {
    if base.has_ref_def { return None; }
    let last_nl = base.last_nl?;
    let i = base.cuts.iter().rposition(|c| c.at <= last_nl)?;
    let cut = base.cuts[i];
    if !(cut.at > 0 && cut.blocks <= base.doc.0.len()) { return None; }
    let (next_scan, may_have_ref_def) = ref_def::scan_from(base.eof_scan, &src.as_bytes()[base_len..]);
    if may_have_ref_def { return None; }
    Some((i, cut, next_scan))
}

fn splice_vec<T: Clone>(rc: Rc<Vec<T>>, at: usize, tail: impl IntoIterator<Item = T>) -> Vec<T> {
    let (mut v, _) = rc_into_vec(rc);
    v.truncate(at);
    v.extend(tail);
    v
}

fn splice_counted<T: Clone>(rc: Rc<Vec<T>>, at: usize, tail: impl IntoIterator<Item = T>, size: fn(&T) -> usize) -> (Vec<T>, bool, usize) {
    let (mut v, cloned) = rc_into_vec(rc);
    let dropped = if cloned { 0 } else { v[at..].iter().map(size).sum() };
    v.truncate(at);
    v.extend(tail);
    (v, cloned, dropped)
}

/// Extends `base` in place (when uniquely owned) from `cut`, reusing every settled top-level
/// block, map, precomputed digest, and chunk summary before `cut.blocks`.
///
/// Returns `None` if `transform` synthesizes a reference definition or `pulldown-cmark` records
/// any real CommonMark §4.7 reference definition inside the tail so the caller falls back cleanly
/// to a whole-document parse.
#[allow(clippy::too_many_arguments)]
pub(super) fn extend_owned(
    base: Parsed,
    base_len: usize,
    cut_idx: usize,
    cut: Cut,
    eof_scan: ref_def::ScanState,
    src: &str,
    parse: fn(&str, Dialect) -> (ParsedDoc, bool, Option<usize>),
    streaming: bool,
    dialect: Dialect,
    transform: Option<&InputTransform>,
    bail_on_edit: bool,
) -> Option<Parsed> {
    let tail_src = &src[cut.at..];
    let ((tail, tail_sources, tail_tasks, tail_cuts, tail_starts, shifted_maps), _, edited, patch_start) =
        transform::parse_slice(tail_src, cut.at, dialect, parse, transform, true)?;
    if bail_on_edit && edited { return None; }
    #[cfg(test)]
    PARSES.with(|p| p.set((p.get().0, p.get().1 + 1)));
    #[cfg(test)]
    REPARSED_BLOCKS.with(|n| n.set(n.get() + tail.len()));
    let tail_meta: Vec<Rc<PreBlock>> =
        tail.iter().enumerate().map(|(k, b)| memo::precompute_block(b, shifted_maps.get(k))).collect();
    let added_ast_bytes: usize = tail.iter().map(bytes::block_heap_bytes).sum::<usize>()
        + shifted_maps.iter().map(bytes::block_map_heap_bytes).sum::<usize>()
        + tail_sources.iter().map(bytes::source_heap_bytes).sum::<usize>();
    let added_meta_bytes: usize = tail_meta.iter().map(|p| p.heap_bytes()).sum();

    let Parsed {
        doc: (blocks_rc, sources_rc, tasks_rc, starts_rc, maps_rc),
        cuts: cuts_rc, meta: meta_rc, chunks: chunks_rc, mut ast_bytes, mut meta_bytes,
        edited: base_edited, last_nl: base_last_nl, ..
    } = base;

    let (blocks, blocks_cloned, dropped_blocks_bytes) = splice_counted(blocks_rc, cut.blocks, tail, bytes::block_heap_bytes);
    let (mut meta, _) = rc_into_vec(meta_rc);
    let dropped_meta_bytes: usize = meta[cut.blocks..].iter().map(|p| p.heap_bytes()).sum();
    meta.truncate(cut.blocks);
    meta.extend(tail_meta);
    meta_bytes = meta_bytes.saturating_sub(dropped_meta_bytes) + added_meta_bytes;
    let (sources, sources_cloned, dropped_sources_bytes) = splice_counted(sources_rc, cut.sources, tail_sources, bytes::source_heap_bytes);
    let tasks = splice_vec(tasks_rc, cut.tasks, tail_tasks);
    let starts = splice_vec(starts_rc, cut.blocks, tail_starts);
    let (maps, maps_cloned, dropped_maps_bytes) = splice_counted(maps_rc, cut.blocks, shifted_maps, bytes::block_map_heap_bytes);
    if blocks_cloned || sources_cloned || maps_cloned {
        ast_bytes = bytes::doc_ast_bytes(&blocks, &maps, &sources);
    } else {
        ast_bytes = ast_bytes.saturating_sub(dropped_blocks_bytes + dropped_maps_bytes + dropped_sources_bytes) + added_ast_bytes;
    }

    let prev_last_cut_at = cuts_rc.last().map_or(0, |c| c.at);
    let cuts = splice_vec(cuts_rc, cut_idx, tail_cuts.into_iter().map(|c| Cut {
        at: c.at, blocks: c.blocks + cut.blocks, sources: c.sources + cut.sources, tasks: c.tasks + cut.tasks,
    }));

    let mut chunks = rc_into_inner(chunks_rc);
    if streaming { chunks.sync(cut.blocks, &blocks, &meta, &sources, &tasks, &maps); }
    let eof_deep_tail = if !edited { deep_tail::detect_eof_deep_tail(src, &blocks, &maps) } else { None };
    let table_tail = table_tail::detect_table_tail(src, &blocks, &cuts, &starts, &maps, false, edited, patch_start, streaming, dialect);
    let eof_scan = match table_tail {
        table_tail::TableTail::Open(open) => {
            ref_def::scan_from(ref_def::ScanState::default(), &src.as_bytes()[open.tail_start.min(src.len())..]).0
        }
        table_tail::TableTail::None
            if eof_scan.in_fence()
                && let Some(last_cut) = cuts.last()
                && last_cut.at > prev_last_cut_at.max(cut.at)
                && !deep_tail::tail_ends_in_open_code(&sources, &maps) =>
        {
            let scan_from = last_cut.at.min(src.len());
            ref_def::scan_from(ref_def::ScanState::default(), &src.as_bytes()[scan_from..]).0
        }
        table_tail::TableTail::None => eof_scan,
    };
    Some(Parsed {
        doc: (Rc::new(blocks), Rc::new(sources), Rc::new(tasks), Rc::new(starts), Rc::new(maps)),
        cuts: Rc::new(cuts), meta: Rc::new(meta), chunks: Rc::new(chunks), ast_bytes, meta_bytes,
        has_ref_def: false, edited: base_edited || edited, eof_scan,
        last_nl: last_newline_after(src.as_bytes(), base_len, base_last_nl),
        eof_deep_tail, table_tail,
    })
}
