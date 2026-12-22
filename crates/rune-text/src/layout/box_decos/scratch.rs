//! Per-thread pooled scratch storage for `span_box_decorations_in_lines`, bounded in steady state
//! and dropped to `0 B` retained capacity when thread trim or rest hooks fire.

#![forbid(unsafe_code)]

use std::{cell::{Cell, RefCell}, collections::hash_map::Entry, ops::Range};

use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};
use rune_core::{HashMap as FxHashMap, HashSet as FxHashSet, SmallVec};

use super::super::cursor::RangeBoxCache;
use super::{DENSE_LINE_CACHE_LIMIT, SpanBoxCluster, SpanBoxGlyphRun, SpanBoxLine, SpanBoxShapedRun};
use crate::{BoundingBox, LineView, hash_usable_cap};

/// Logical entry target for pooled sparse maps/sets and `RangeBoxCache` (`hash_usable_cap` -> `112`).
pub(super) const MAX_MAP_ENTRIES: usize = 64;
/// Maximum cleared `SpanBoxLine` backing vectors retained per free-list.
pub(super) const MAX_FREE_LINE_VECS: usize = 32;
/// Maximum retained element capacity for pooled geometry vectors and recycled line vectors.
pub(super) const MAX_VEC_CAP: usize = 256;

#[derive(Default)]
pub(super) struct SpanBoxLinePool {
    pub(super) inline_boxes: Vec<Vec<(u64, f32, f32)>>,
    pub(super) shaped_runs: Vec<Vec<SpanBoxShapedRun>>,
    pub(super) clusters: Vec<Vec<SpanBoxCluster>>,
    pub(super) glyph_runs: Vec<Vec<(SpanBoxGlyphRun, f32)>>,
    pub(super) zero_adv_runs: Vec<Vec<SpanBoxGlyphRun>>,
}

impl SpanBoxLinePool {
    #[inline]
    pub(super) fn take_inline_boxes(&mut self) -> SmallVec<(u64, f32, f32), 4> {
        let Some(mut buf) = self.inline_boxes.pop() else { return SmallVec::new(); };
        buf.clear();
        SmallVec::from_vec(buf)
    }

    fn recycle(&mut self, line: SpanBoxLine) {
        if line.inline_boxes.0.spilled() { push_free(&mut self.inline_boxes, line.inline_boxes.0.into_vec()); }
        push_free(&mut self.shaped_runs, line.shaped_runs);
        push_free(&mut self.clusters, line.clusters);
        push_free(&mut self.glyph_runs, line.glyph_runs.into_entries());
        push_free(&mut self.zero_adv_runs, line.zero_adv_runs);
    }
}

#[inline]
fn clear_and_cap_vec<T>(vec: &mut Vec<T>, max_cap: usize) {
    vec.clear();
    if vec.capacity() > max_cap { vec.shrink_to(max_cap); }
}

#[inline]
fn sanitize_free<T>(list: &mut Vec<Vec<T>>) {
    list.retain_mut(|buf| {
        let keep = buf.capacity() > 0 && buf.capacity() <= MAX_VEC_CAP;
        if keep { buf.clear(); }
        keep
    });
    list.truncate(MAX_FREE_LINE_VECS);
    if list.capacity() > MAX_FREE_LINE_VECS { list.shrink_to(MAX_FREE_LINE_VECS); }
}

#[inline]
fn push_free<T>(list: &mut Vec<Vec<T>>, mut buf: Vec<T>) {
    if buf.capacity() == 0 || buf.capacity() > MAX_VEC_CAP || list.len() >= MAX_FREE_LINE_VECS { return; }
    if list.len() == list.capacity() {
        list.reserve_exact((MAX_FREE_LINE_VECS - list.len()).min(list.capacity().max(4)));
    }
    buf.clear();
    list.push(buf);
}

#[derive(Default)]
pub(super) struct BoxDecoScratch {
    pub(super) box_cache: RangeBoxCache,
    pub(super) rects: Vec<(BoundingBox, usize)>,
    pub(super) intervals: Vec<(f64, f64, f64, f64)>,
    pub(super) line_min: usize,
    pub(super) line_span: usize,
    pub(super) line_dense_active: bool,
    pub(super) line_dense: Vec<Option<SpanBoxLine>>,
    pub(super) line_sparse: FxHashMap<usize, SpanBoxLine>,
    pub(super) first_hit_dense: Vec<bool>,
    pub(super) first_hit_sparse: FxHashSet<usize>,
    pub(super) free_vecs: SpanBoxLinePool,
}

impl BoxDecoScratch {
    #[inline]
    pub(super) fn prepare(&mut self, vis: Range<usize>) {
        self.line_min = vis.start;
        self.line_span = vis.end.saturating_sub(vis.start);
        self.line_dense_active = (1..=DENSE_LINE_CACHE_LIMIT).contains(&self.line_span);
    }

    #[inline]
    fn dense_offset(&self, line_idx: usize) -> Option<usize> {
        self.line_dense_active.then(|| line_idx.checked_sub(self.line_min).filter(|&o| o < self.line_span)).flatten()
    }

    /// Returns the cached or newly materialized [`SpanBoxLine`], or `None` on the first
    /// single-fragment hit so single-hit lines stay on the zero-build direct scan.
    #[inline]
    pub(super) fn line_for_scan(&mut self, line_idx: usize, line: &LineView<'_>, multi_frag_on_line: bool) -> Option<&mut SpanBoxLine> {
        if let Some(off) = self.dense_offset(line_idx) {
            if self.line_dense.get(off).is_some_and(Option::is_some) { return self.line_dense[off].as_mut(); }
            if !multi_frag_on_line {
                if self.first_hit_dense.len() < self.line_span { self.first_hit_dense.resize(self.line_span, false); }
                if !std::mem::replace(&mut self.first_hit_dense[off], true) { return None; }
            }
            if self.line_dense.len() < self.line_span { self.line_dense.resize_with(self.line_span, || None); }
            let free = &mut self.free_vecs;
            return Some(self.line_dense[off].get_or_insert_with(|| SpanBoxLine::new_from_pool(line, free)));
        }
        match self.line_sparse.entry(line_idx) {
            Entry::Occupied(entry) => Some(entry.into_mut()),
            Entry::Vacant(entry) => {
                if !multi_frag_on_line && self.first_hit_sparse.insert(line_idx) { return None; }
                Some(entry.insert(SpanBoxLine::new_from_pool(line, &mut self.free_vecs)))
            }
        }
    }

    fn clear_and_cap(&mut self) {
        sanitize_free(&mut self.free_vecs.inline_boxes);
        sanitize_free(&mut self.free_vecs.shaped_runs);
        sanitize_free(&mut self.free_vecs.clusters);
        sanitize_free(&mut self.free_vecs.glyph_runs);
        sanitize_free(&mut self.free_vecs.zero_adv_runs);
        for line in self.line_dense.drain(..).flatten() { self.free_vecs.recycle(line); }
        for (_, line) in self.line_sparse.drain() { self.free_vecs.recycle(line); }
        clear_and_cap_vec(&mut self.line_dense, MAX_VEC_CAP);
        clear_and_cap_vec(&mut self.first_hit_dense, MAX_VEC_CAP);
        self.first_hit_sparse.clear();
        let usable = hash_usable_cap(MAX_MAP_ENTRIES);
        if self.line_sparse.capacity() > usable { self.line_sparse.shrink_to(MAX_MAP_ENTRIES); }
        if self.first_hit_sparse.capacity() > usable { self.first_hit_sparse.shrink_to(MAX_MAP_ENTRIES); }
        (self.line_min, self.line_span, self.line_dense_active) = (0, 0, false);
        self.box_cache.clear_and_cap(MAX_MAP_ENTRIES);
        clear_and_cap_vec(&mut self.rects, MAX_VEC_CAP);
        clear_and_cap_vec(&mut self.intervals, MAX_VEC_CAP);
    }
}

rune_core::tls::thread_local! {
    static BOX_DECO_SCRATCH: RefCell<Option<BoxDecoScratch>> = const { RefCell::new(None) };
    static REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    static HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn take_pooled() -> Option<BoxDecoScratch> {
    BOX_DECO_SCRATCH.try_with(|c| c.try_borrow_mut().ok().and_then(|mut s| s.take())).ok().flatten()
}

fn release_box_deco_scratch() {
    REST_EPOCH.try_with(|epoch| epoch.set(epoch.get().wrapping_add(1))).ok();
    drop(take_pooled());
}

#[cold]
#[inline(never)]
fn register_hooks() {
    register_thread_trim_hook(release_box_deco_scratch);
    register_thread_rest_hook(release_box_deco_scratch);
}

struct BoxDecoScratchGuard { scratch: BoxDecoScratch, rest_epoch: u64 }

impl Drop for BoxDecoScratchGuard {
    fn drop(&mut self) {
        let stale = self.rest_epoch.wrapping_add(1);
        if REST_EPOCH.try_with(Cell::get).unwrap_or(stale) != self.rest_epoch { return; }
        let mut scratch = std::mem::take(&mut self.scratch);
        scratch.clear_and_cap();
        let mut incoming = Some(scratch);
        let evicted = BOX_DECO_SCRATCH.try_with(|cell| {
            let mut slot = cell.try_borrow_mut().ok()?;
            if REST_EPOCH.try_with(Cell::get).unwrap_or(stale) != self.rest_epoch { return None; }
            slot.replace(incoming.take()?)
        }).ok().flatten();
        drop(evicted);
        drop(incoming);
    }
}

/// Runs `f` with a freshly cleared [`BoxDecoScratch`] from this thread's pool, or a fresh fallback.
pub(super) fn with_box_deco_scratch<R>(f: impl FnOnce(&mut BoxDecoScratch) -> R) -> R {
    if !HOOKS_REGISTERED.try_with(|flag| flag.replace(true)).unwrap_or(true) { register_hooks(); }
    let rest_epoch = REST_EPOCH.try_with(Cell::get).unwrap_or(0);
    let mut guard = BoxDecoScratchGuard { scratch: take_pooled().unwrap_or_default(), rest_epoch };
    f(&mut guard.scratch)
}
