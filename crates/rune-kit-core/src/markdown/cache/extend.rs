//! Incremental stream extension planning and in-place tail splicing for [`super::Parsed`].

use std::rc::Rc;

use super::super::memo::{self, PreBlock, PreItem};
use super::super::parser::{self, BlockMap, Cut, ParsedDoc, QuoteMeta, Source};
use super::super::transform;
use super::super::{Block, Dialect, InputTransform, TaskState};
#[cfg(test)]
use super::{PARSES, REPARSED_BLOCKS};
use super::{Chunks, Meta, Parsed, bytes, code_tail, deep_tail, last_newline_after, rc_into_inner, rc_into_vec, ref_def, table_tail};

#[cfg(test)]
thread_local! {
    static BLOCK_EXTEND_CLONES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(in crate::markdown) fn reset_block_extend_clones() {
    BLOCK_EXTEND_CLONES.with(|n| n.set(0));
}

#[cfg(test)]
pub(in crate::markdown) fn block_extend_clones() -> usize {
    BLOCK_EXTEND_CLONES.with(std::cell::Cell::get)
}

#[cfg(test)]
fn note_block_extend_clone(cloned: bool) {
    if cloned {
        BLOCK_EXTEND_CLONES.with(|n| n.set(n.get() + 1));
    }
}

#[cfg(not(test))]
fn note_block_extend_clone(_cloned: bool) {}

pub(super) enum ExtendPlan {
    DeepTail {
        base_len: usize,
        cut_start: usize,
        min_cols: usize,
        cut_fallback: Option<(usize, Cut, ref_def::ScanState)>,
    },
    CodeTail { base_len: usize, line_state: code_tail::LineState, eof_scan: ref_def::ScanState },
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
    code_tail: Option<&code_tail::OpenCodeTail>,
) -> Option<ExtendPlan> {
    if let Some(open) = code_tail
        && let Some((line_state, eof_scan)) = code_tail::plan_code_tail(base, base_len, src, open)
    {
        return Some(ExtendPlan::CodeTail { base_len, line_state, eof_scan });
    }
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
#[inline(never)]
fn replace_eof_deep_tail_last_meta(base_meta: &Meta, blocks: &[Block], maps: &[BlockMap]) -> Option<Rc<PreBlock>> {
    enum Spine<'a> { Quote(&'a PreBlock, &'a QuoteMeta), List(Option<u64>, &'a PreBlock, &'a PreItem) }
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
            (Block::Quote(inner), BlockMap::Quote(imaps, qm)) => {
                let pb_inner = pb.inner();
                if pb_inner.len() != inner.len() { return None; }
                spine.push(Spine::Quote(pb, qm));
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
            Spine::Quote(old_q, qm) => {
                let old_inner = old_q.inner();
                let mut children: Vec<_> = old_inner[..old_inner.len() - 1].to_vec();
                children.push(cur);
                memo::rebuild_quote_meta(children.into_boxed_slice(), qm)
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
            (Block::Quote(inner), BlockMap::Quote(imaps, _)) => { b = inner.last()?; m = imaps.last()?; }
            (Block::Para(_), BlockMap::DeepTail { .. }) => return Some((cut_start, min_cols)),
            _ => return None,
        }
    }
}

#[cold]
#[inline(never)]
fn recompute_cloned_ast_bytes(blocks: &[Block], maps: &[BlockMap], sources: &[Source]) -> usize {
    bytes::doc_ast_bytes(blocks, maps, sources)
}

#[inline(never)]
fn precompute_tail_meta(blocks: &[Block], maps: &[BlockMap]) -> (Vec<Rc<PreBlock>>, usize) {
    let meta: Vec<Rc<PreBlock>> =
        blocks.iter().enumerate().map(|(k, b)| memo::precompute_block(b, maps.get(k))).collect();
    let total: usize = meta.iter().map(|p| p.heap_bytes()).sum();
    (meta, total)
}

#[cold]
#[inline(never)]
fn rebuild_deep_tail_meta_full(blocks: &[Block], maps: &[BlockMap]) -> (Vec<Rc<PreBlock>>, usize) {
    precompute_tail_meta(blocks, maps)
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
        ast_bytes = recompute_cloned_ast_bytes(&new_blocks, &new_maps, &sources);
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
            let (m, total) = rebuild_deep_tail_meta_full(&new_blocks, &new_maps);
            meta_bytes = total;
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
    if cut.at == 0 { return None; }
    match cut.list_items {
        None => {
            if cut.blocks > base.doc.0.len() { return None; }
        }
        Some(settled) => {
            if settled == 0
                || cut.blocks >= base.doc.0.len()
                || !matches!(base.doc.0.get(cut.blocks), Some(Block::List { items, .. }) if settled <= items.len())
                || !matches!(base.doc.4.get(cut.blocks), Some(BlockMap::List(imaps)) if settled <= imaps.len())
            {
                return None;
            }
        }
    }
    let (next_scan, may_have_ref_def) = ref_def::scan_from(base.eof_scan, &src.as_bytes()[base_len..]);
    if may_have_ref_def { return None; }
    Some((i, cut, next_scan))
}

#[inline(never)]
fn splice_vec<T: Clone>(rc: Rc<Vec<T>>, at: usize, tail: impl IntoIterator<Item = T>) -> (Vec<T>, bool) {
    let (mut v, cloned) = rc_into_vec(rc);
    v.truncate(at);
    v.extend(tail);
    (v, cloned)
}

#[inline(never)]
fn splice_counted<T: Clone>(rc: Rc<Vec<T>>, at: usize, tail: Vec<T>, size: fn(&T) -> usize) -> (Vec<T>, bool, usize) {
    let (mut v, cloned) = rc_into_vec(rc);
    let dropped = if cloned { 0 } else { v[at..].iter().map(size).sum() };
    v.truncate(at);
    v.extend(tail);
    (v, cloned, dropped)
}

#[inline(never)]
fn splice_meta(
    meta_rc: Meta,
    at: usize,
    first: Option<Rc<PreBlock>>,
    tail: Vec<Rc<PreBlock>>,
    meta_bytes: usize,
    added_meta_bytes: usize,
) -> (Vec<Rc<PreBlock>>, bool, usize) {
    let (mut meta, cloned) = rc_into_vec(meta_rc);
    let dropped: usize = meta[at..].iter().map(|p| p.heap_bytes()).sum();
    meta.truncate(at);
    if let Some(head) = first {
        meta.push(head);
    }
    meta.extend(tail);
    (meta, cloned, meta_bytes.saturating_sub(dropped) + added_meta_bytes)
}

#[inline(never)]
fn splice_cuts(
    cuts_rc: Rc<Vec<Cut>>,
    cut_idx: usize,
    cut: Cut,
    settled_items: Option<usize>,
    tail_cuts: Vec<Cut>,
) -> (Vec<Cut>, usize) {
    let prev_last_cut_at = cuts_rc.last().map_or(0, |c| c.at);
    let (mut cuts, _) = rc_into_vec(cuts_rc);
    cuts.truncate(cut_idx);
    cuts.extend(tail_cuts.into_iter().map(|c| {
        let list_items = match settled_items {
            Some(settled) if c.blocks == 0 => Some(settled + c.list_items.unwrap_or(0)),
            _ => c.list_items,
        };
        Cut {
            at: c.at,
            blocks: c.blocks + cut.blocks,
            sources: c.sources + cut.sources,
            tasks: c.tasks + cut.tasks,
            list_items,
            list_tight: c.list_tight,
        }
    }));
    (cuts, prev_last_cut_at)
}

struct CutTarget {
    base_len: usize,
    cut_idx: usize,
    cut: Cut,
    eof_scan: ref_def::ScanState,
}

struct ExtendConfig<'a> {
    src: &'a str,
    parse: fn(&str, Dialect) -> (ParsedDoc, bool, Option<usize>),
    streaming: bool,
    dialect: Dialect,
    transform: Option<&'a InputTransform>,
    bail_on_edit: bool,
}

struct ExtendTailParts {
    blocks: Vec<Block>,
    sources: Vec<Source>,
    tasks: Vec<Option<(TaskState, usize)>>,
    starts: Vec<usize>,
    maps: Vec<BlockMap>,
    cuts: Vec<Cut>,
    meta: Vec<Rc<PreBlock>>,
    chunks_rc: Chunks,
}

struct ExtendFinishMeta {
    base_len: usize,
    cut_at: usize,
    cut_blocks: usize,
    prev_last_cut_at: usize,
    ast_bytes: usize,
    meta_bytes: usize,
    base_edited: bool,
    edited: bool,
    base_last_nl: Option<usize>,
    patch_start: Option<usize>,
    eof_scan: ref_def::ScanState,
    streaming: bool,
    dialect: Dialect,
}

#[cold]
#[inline(never)]
fn resync_eof_scan(
    src: &str,
    table_tail: table_tail::TableTail,
    min_cut_at: usize,
    cuts: &[Cut],
    sources: &[Source],
    maps: &[BlockMap],
    eof_scan: ref_def::ScanState,
) -> ref_def::ScanState {
    match table_tail {
        table_tail::TableTail::Open(open) => {
            ref_def::scan_from(ref_def::ScanState::default(), &src.as_bytes()[open.tail_start.min(src.len())..]).0
        }
        table_tail::TableTail::None
            if eof_scan.in_fence()
                && let Some(last_cut) = cuts.last()
                && last_cut.at > min_cut_at
                && !deep_tail::tail_ends_in_open_code(sources, maps) =>
        {
            let scan_from = last_cut.at.min(src.len());
            ref_def::scan_from(ref_def::ScanState::default(), &src.as_bytes()[scan_from..]).0
        }
        table_tail::TableTail::None => eof_scan,
    }
}

#[inline(never)]
fn finish_extended(src: &str, parts: ExtendTailParts, info: ExtendFinishMeta) -> Parsed {
    let mut chunks = rc_into_inner(parts.chunks_rc);
    if info.streaming {
        chunks.sync(info.cut_blocks, &parts.blocks, &parts.meta, &parts.sources, &parts.tasks, &parts.maps);
    }
    let eof_deep_tail = if !info.edited {
        deep_tail::detect_eof_deep_tail(src, &parts.blocks, &parts.maps)
    } else {
        None
    };
    let table_tail = table_tail::detect_table_tail(
        src, &parts.blocks, &parts.cuts, &parts.starts, &parts.maps,
        false, info.edited, info.patch_start, info.streaming, info.dialect,
    );
    let eof_scan = if matches!(table_tail, table_tail::TableTail::Open(_)) || info.eof_scan.in_fence() {
        resync_eof_scan(
            src, table_tail, info.prev_last_cut_at.max(info.cut_at),
            &parts.cuts, &parts.sources, &parts.maps, info.eof_scan,
        )
    } else {
        info.eof_scan
    };
    Parsed {
        doc: (Rc::new(parts.blocks), Rc::new(parts.sources), Rc::new(parts.tasks), Rc::new(parts.starts), Rc::new(parts.maps)),
        cuts: Rc::new(parts.cuts),
        meta: Rc::new(parts.meta),
        chunks: Rc::new(chunks),
        ast_bytes: info.ast_bytes,
        meta_bytes: info.meta_bytes,
        has_ref_def: false,
        edited: info.base_edited || info.edited,
        eof_scan,
        last_nl: last_newline_after(src.as_bytes(), info.base_len, info.base_last_nl),
        eof_deep_tail,
        table_tail,
    }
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
    if let Some(settled_items) = cut.list_items {
        return extend_list_cut_owned(
            base,
            CutTarget { base_len, cut_idx, cut, eof_scan },
            settled_items,
            ExtendConfig { src, parse, streaming, dialect, transform, bail_on_edit },
        );
    }
    let tail_src = &src[cut.at..];
    let ((tail, tail_sources, tail_tasks, tail_cuts, tail_starts, shifted_maps), _, edited, patch_start) =
        transform::parse_slice(tail_src, cut.at, dialect, parse, transform, true)?;
    if bail_on_edit && edited { return None; }
    #[cfg(test)]
    PARSES.with(|p| p.set((p.get().0, p.get().1 + 1)));
    #[cfg(test)]
    REPARSED_BLOCKS.with(|n| n.set(n.get() + tail.len()));
    let (tail_meta, added_meta_bytes) = precompute_tail_meta(&tail, &shifted_maps);
    let added_ast_bytes = bytes::doc_ast_bytes(&tail, &shifted_maps, &tail_sources);

    let Parsed {
        doc: (blocks_rc, sources_rc, tasks_rc, starts_rc, maps_rc),
        cuts: cuts_rc, meta: meta_rc, chunks: chunks_rc, ast_bytes, meta_bytes,
        edited: base_edited, last_nl: base_last_nl, ..
    } = base;

    let (blocks, blocks_cloned, dropped_blocks_bytes) = splice_counted(blocks_rc, cut.blocks, tail, bytes::block_heap_bytes);
    let (meta, meta_cloned, meta_bytes) = splice_meta(meta_rc, cut.blocks, None, tail_meta, meta_bytes, added_meta_bytes);
    let (sources, sources_cloned, dropped_sources_bytes) = splice_counted(sources_rc, cut.sources, tail_sources, bytes::source_heap_bytes);
    let (tasks, tasks_cloned) = splice_vec(tasks_rc, cut.tasks, tail_tasks);
    let (starts, starts_cloned) = splice_vec(starts_rc, cut.blocks, tail_starts);
    let (maps, maps_cloned, dropped_maps_bytes) = splice_counted(maps_rc, cut.blocks, shifted_maps, bytes::block_map_heap_bytes);
    note_block_extend_clone(
        blocks_cloned || meta_cloned || sources_cloned || tasks_cloned || starts_cloned || maps_cloned,
    );
    let ast_bytes = if blocks_cloned || sources_cloned || maps_cloned {
        recompute_cloned_ast_bytes(&blocks, &maps, &sources)
    } else {
        ast_bytes.saturating_sub(dropped_blocks_bytes + dropped_maps_bytes + dropped_sources_bytes) + added_ast_bytes
    };
    let (cuts, prev_last_cut_at) = splice_cuts(cuts_rc, cut_idx, cut, None, tail_cuts);

    Some(finish_extended(
        src,
        ExtendTailParts { blocks, sources, tasks, starts, maps, cuts, meta, chunks_rc },
        ExtendFinishMeta {
            base_len, cut_at: cut.at, cut_blocks: cut.blocks, prev_last_cut_at,
            ast_bytes, meta_bytes, base_edited, edited, base_last_nl, patch_start,
            eof_scan, streaming, dialect,
        },
    ))
}

/// Extends `base` in place from an in-list sibling item sub-cut (`cut.list_items == Some(settled)`),
/// keeping items `0..settled` and their precomputed `PreItem` digests untouched while re-parsing
/// only `src[cut.at..]` in `O(tail_item)`.
#[cold]
#[inline(never)]
fn extend_list_cut_owned(
    base: Parsed,
    target: CutTarget,
    settled_items: usize,
    cfg: ExtendConfig<'_>,
) -> Option<Parsed> {
    let CutTarget { base_len, cut_idx, cut, eof_scan } = target;
    let ExtendConfig { src, parse, streaming, dialect, transform, bail_on_edit } = cfg;
    let tail_src = &src[cut.at..];
    let ((tail, tail_sources, tail_tasks, tail_cuts, tail_starts, shifted_maps), _, edited, patch_start) =
        transform::parse_slice(tail_src, cut.at, dialect, parse, transform, true)?;
    if bail_on_edit && edited { return None; }
    if tail.is_empty() || tail.len() != shifted_maps.len() || tail.len() != tail_starts.len() {
        return None;
    }
    let Some(Block::List { start: base_start, items: base_items }) = base.doc.0.get(cut.blocks) else {
        return None;
    };
    let base_start = *base_start;
    if settled_items == 0 || settled_items > base_items.len() {
        return None;
    }
    let Some(BlockMap::List(base_imaps)) = base.doc.4.get(cut.blocks) else {
        return None;
    };
    if settled_items > base_imaps.len() {
        return None;
    }
    let Some(Block::List { start: tail_start, .. }) = tail.first() else {
        return None;
    };
    if tail_start.is_some() != base_start.is_some()
        || !matches!(shifted_maps.first(), Some(BlockMap::List(_)))
        || tail_cuts.first()
            != Some(&Cut {
                at: cut.at,
                blocks: 0,
                sources: 0,
                tasks: 0,
                list_items: None,
                list_tight: cut.list_tight,
            })
        || base.meta.get(cut.blocks).is_none_or(|pb| pb.items().len() < settled_items)
    {
        return None;
    }
    if cut.list_tight {
        let list_end = tail_starts
            .get(1)
            .and_then(|&st| st.checked_sub(cut.at))
            .unwrap_or(tail_src.len())
            .min(tail_src.len());
        if has_blank_line_before_content(&tail_src[..list_end]) {
            return None;
        }
    }

    let mut tail_iter = tail.into_iter();
    let Some(Block::List { items: tail_first_items, .. }) = tail_iter.next() else {
        return None;
    };
    let extra_blocks: Vec<Block> = tail_iter.collect();
    let mut maps_iter = shifted_maps.into_iter();
    let Some(BlockMap::List(tail_first_imaps)) = maps_iter.next() else {
        return None;
    };
    let extra_maps: Vec<BlockMap> = maps_iter.collect();
    if tail_first_items.len() != tail_first_imaps.len() {
        return None;
    }

    #[cfg(test)]
    PARSES.with(|p| p.set((p.get().0, p.get().1 + 1)));
    #[cfg(test)]
    REPARSED_BLOCKS.with(|n| n.set(n.get() + 1 + extra_blocks.len()));

    let mut combined_pre_items = Vec::with_capacity(settled_items + tail_first_items.len());
    combined_pre_items.extend_from_slice(&base.meta[cut.blocks].items()[..settled_items]);
    for (item, imap) in tail_first_items.iter().zip(tail_first_imaps.iter()) {
        let children: Box<[Rc<PreBlock>]> = item
            .iter()
            .enumerate()
            .map(|(j, b)| memo::precompute_block(b, imap.get(j)))
            .collect();
        combined_pre_items.push(memo::rebuild_item_meta(children));
    }
    let merged_list_meta = memo::rebuild_list_meta(base_start, combined_pre_items.into_boxed_slice());
    let (extra_meta, extra_meta_bytes) = precompute_tail_meta(&extra_blocks, &extra_maps);
    let added_meta_bytes = merged_list_meta.heap_bytes() + extra_meta_bytes;
    let added_extra_ast_bytes = bytes::doc_ast_bytes(&extra_blocks, &extra_maps, &tail_sources);

    let Parsed {
        doc: (blocks_rc, sources_rc, tasks_rc, starts_rc, maps_rc),
        cuts: cuts_rc, meta: meta_rc, chunks: chunks_rc, ast_bytes, meta_bytes,
        edited: base_edited, last_nl: base_last_nl, ..
    } = base;

    let (mut blocks, blocks_cloned) = rc_into_vec(blocks_rc);
    let dropped_trailing_blocks = if blocks_cloned {
        0
    } else {
        blocks[cut.blocks + 1..].iter().map(bytes::block_heap_bytes).sum::<usize>()
    };
    blocks.truncate(cut.blocks + 1);
    let (old_items_cap, dropped_items_bytes, new_items_cap, added_items_bytes) = {
        let Some(Block::List { items, .. }) = blocks.get_mut(cut.blocks) else {
            return None;
        };
        let old_cap = items.capacity();
        let dropped = if blocks_cloned { 0 } else { bytes::list_items_slice_heap_bytes(&items[settled_items..]) };
        items.truncate(settled_items);
        items.extend(tail_first_items);
        let added = if blocks_cloned { 0 } else { bytes::list_items_slice_heap_bytes(&items[settled_items..]) };
        (old_cap, dropped, items.capacity(), added)
    };
    blocks.extend(extra_blocks);

    let (mut maps, maps_cloned) = rc_into_vec(maps_rc);
    let dropped_trailing_maps = if maps_cloned {
        0
    } else {
        maps[cut.blocks + 1..].iter().map(bytes::block_map_heap_bytes).sum::<usize>()
    };
    maps.truncate(cut.blocks + 1);
    let (old_imaps_cap, dropped_imaps_bytes, new_imaps_cap, added_imaps_bytes) = {
        let Some(BlockMap::List(imaps)) = maps.get_mut(cut.blocks) else {
            return None;
        };
        let old_cap = imaps.capacity();
        let dropped = if maps_cloned { 0 } else { bytes::list_map_items_slice_heap_bytes(&imaps[settled_items..]) };
        imaps.truncate(settled_items);
        imaps.extend(tail_first_imaps);
        let added = if maps_cloned { 0 } else { bytes::list_map_items_slice_heap_bytes(&imaps[settled_items..]) };
        (old_cap, dropped, imaps.capacity(), added)
    };
    maps.extend(extra_maps);

    let (sources, sources_cloned, dropped_sources_bytes) =
        splice_counted(sources_rc, cut.sources, tail_sources, bytes::source_heap_bytes);
    let (tasks, _) = splice_vec(tasks_rc, cut.tasks, tail_tasks);
    let (starts, _) = splice_vec(starts_rc, cut.blocks + 1, tail_starts.into_iter().skip(1));

    let ast_bytes = if blocks_cloned || maps_cloned || sources_cloned {
        recompute_cloned_ast_bytes(&blocks, &maps, &sources)
    } else {
        let cap_removed = old_items_cap * std::mem::size_of::<Vec<Block>>()
            + old_imaps_cap * std::mem::size_of::<Vec<BlockMap>>();
        let cap_added = new_items_cap * std::mem::size_of::<Vec<Block>>()
            + new_imaps_cap * std::mem::size_of::<Vec<BlockMap>>();
        ast_bytes
            .saturating_sub(
                cap_removed
                    + dropped_items_bytes
                    + dropped_trailing_blocks
                    + dropped_imaps_bytes
                    + dropped_trailing_maps
                    + dropped_sources_bytes,
            )
            + cap_added
            + added_items_bytes
            + added_imaps_bytes
            + added_extra_ast_bytes
    };

    let (meta, _, meta_bytes) =
        splice_meta(meta_rc, cut.blocks, Some(merged_list_meta), extra_meta, meta_bytes, added_meta_bytes);
    let (cuts, prev_last_cut_at) = splice_cuts(cuts_rc, cut_idx, cut, Some(settled_items), tail_cuts);

    Some(finish_extended(
        src,
        ExtendTailParts { blocks, sources, tasks, starts, maps, cuts, meta, chunks_rc },
        ExtendFinishMeta {
            base_len, cut_at: cut.at, cut_blocks: cut.blocks, prev_last_cut_at,
            ast_bytes, meta_bytes, base_edited, edited, base_last_nl, patch_start,
            eof_scan, streaming, dialect,
        },
    ))
}

/// True when `slice` contains a blank line (spaces/tabs/CR only) followed by any non-blank line.
/// A tight list that gains an internal blank line transitions to loose across its entire enclosing
/// list, which can change how earlier items parse (e.g. `list_interrupts` or display math).
#[cold]
#[inline(never)]
fn has_blank_line_before_content(slice: &str) -> bool {
    let mut saw_blank = false;
    for line in slice.split('\n') {
        if line.bytes().all(|b| matches!(b, b' ' | b'\t' | b'\r')) {
            saw_blank = true;
        } else if saw_blank {
            return true;
        }
    }
    false
}

#[cfg(test)]
#[path = "extend_tests.rs"]
mod tests;
