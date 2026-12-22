//! Outlined cold and slow-path helpers for `glyphs::paint_text_glyphs`.

use std::cell::{Cell, RefCell};
use std::collections::BinaryHeap;
use std::ops::Range;
use std::rc::Rc;

use rune_core::Color;
use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};
use rune_core::tls::thread_local;
use rune_motion::{NodeId, Scene};

use super::super::field::byte_in_selected_ink_indexed;
use super::super::opening::{self, Opening};
use crate::el::TextSpec;
use crate::render::Instance;
use crate::runtime::motion::reveal_phase::Fade;
use crate::runtime::motion::tracks::wrap_glide::WrapGlide;
use crate::runtime::paint::blend::premul;
use crate::runtime::paint::paint_ext::PaintSlotExt;
use crate::runtime::paint::quads::{self, GlideKey, QuadMeta};
use crate::runtime::paint::state::{PaintState, TextLeaf};
use crate::runtime::selection::links::LinkFx;
use crate::runtime::types::TreeState;
use crate::runtime::{Elision, Node};
use crate::text::{
    BrokenParagraph, GlyphQuad, LayoutId, MAX_OVERFLOW_PAGES, PaintedDeco, Piece, RunLayout,
    TabularGlyphs, TextFlow, TextSystem,
};

#[cold] #[inline(never)]
pub(super) fn is_growing_edge(
    tree: &TreeState, paint: &PaintState, p: usize, clip_bottom: f32, s: f32,
) -> bool {
    let Some(edge) = paint.inh_cold_of(&paint.inh_scratch[p]).growth_bottom else { return false };
    // The card mask allows one extra pixel for its border. Include
    // the half-pixel tolerance used to clamp the presented edge.
    let clips_at = |bottom: f32| (bottom - clip_bottom).abs() <= 1.5;
    if clips_at(edge) { return true; }
    let mut parent = Some(p);
    while let Some(j) = parent {
        let a = tree.node(j);
        if a.vis.growth_card.is_some() {
            // The outer stream may already be growing past this card.
            // Its own presented bottom includes the scale and inset.
            let [_, y, _, h] = paint.drawn[j];
            if clips_at((y + h) * s) { return true; }
        }
        parent = a.parent();
    }
    false
}

#[cold] #[inline(never)]
pub(super) fn refresh_page_gens(text: &TextSystem, paint: &mut PaintState, stamp: (u64, u64, usize, u64)) {
    paint.cached_page_gens = text.atlas.page_gens();
    paint.cached_page_gens_stamp = stamp;
}

#[cold] #[inline(never)]
pub(super) fn collect_run_advance(
    text: &mut TextSystem, scratch: &mut Vec<GlyphQuad>, run: (&RunLayout, usize, f32),
    r_origin: [f32; 2], raster: f32, place_masks: bool,
) {
    let (r, at, x) = run;
    let cell = [r_origin[0] - x * raster, r_origin[1]];
    text.glyphs_in_scaled(r, at, cell, raster, scratch);
    if place_masks {
        let saved = scratch.len();
        text.set_emit(crate::text::outline::Emit::Atlas);
        text.glyphs_in_scaled(r, at, cell, raster, scratch);
        scratch.truncate(saved);
        text.set_emit(crate::text::outline::Emit::Outline);
    }
}

pub(super) struct SpecialCollect<'a> {
    pub(super) layout: &'a BrokenParagraph, pub(super) tabular: Option<&'a TabularGlyphs>,
    pub(super) wrap: Option<&'a WrapGlide>, pub(super) opening: Option<&'a Opening>,
    pub(super) band: &'a Range<f32>, pub(super) emit_lines: &'a Range<usize>,
    pub(super) x_cull_band: Option<&'a Range<f32>>, pub(super) r_origin: [f32; 2],
    pub(super) raster: f32, pub(super) bytes: bool,
}

#[cold] #[inline(never)]
pub(super) fn collect_special_glyphs(text: &mut TextSystem, scratch: &mut Vec<GlyphQuad>, a: &SpecialCollect<'_>) {
    if let Some(tab) = a.tabular {
        text.glyphs_for_tabular(tab, a.r_origin, a.raster, a.bytes, a.band.clone(), scratch);
    } else if a.wrap.is_some() || a.opening.is_some_and(|o| o.gain[0] != 0.0 || a.layout.is_rtl()) {
        // Resolve one pen before choosing either an outline or a mask.
        // Even a run of outlines can fall back to the atlas mid-word.
        text.glyphs_in_lines_with_offsets(a.layout, a.emit_lines.clone(), a.r_origin, a.raster, true, scratch,
            Some(&|line, byte| {
                let [x, y] = a.wrap.map_or([0.0; 2], |w| w.offset(byte as usize));
                [x + a.opening.map_or(0.0, |o| o.shift(line, a.layout.is_rtl())), y]
            }));
    } else if let Some(xb) = a.x_cull_band {
        text.glyphs_in_lines_in_x(a.layout, a.emit_lines.clone(), a.r_origin, a.raster, a.bytes, xb.clone(), scratch);
    }
}

#[cold] #[inline(never)]
pub(super) fn place_atlas_masks(
    text: &mut TextSystem, scratch: &mut Vec<GlyphQuad>, tabular: Option<&TabularGlyphs>,
    shared: Option<&Rc<BrokenParagraph>>, ranges: (Range<f32>, Range<usize>, Option<Range<f32>>),
    params: ([f32; 2], f32, bool),
) {
    let ((band, emit_lines, x_cull_band), (r_origin, raster, bytes)) = (ranges, params);
    if let Some(tab) = tabular {
        let saved = scratch.len();
        text.set_emit(crate::text::outline::Emit::Atlas);
        text.glyphs_for_tabular(tab, r_origin, raster, bytes, band, scratch);
        scratch.truncate(saved);
        text.set_emit(crate::text::outline::Emit::Outline);
    } else if let Some(shared_layout) = shared {
        let saved = scratch.len();
        text.set_emit(crate::text::outline::Emit::Atlas);
        if let Some(xb) = x_cull_band {
            text.glyphs_in_lines_in_x(shared_layout, emit_lines, r_origin, raster, bytes, xb, scratch);
        } else {
            text.glyphs_in_lines_cached(shared_layout, emit_lines, r_origin, raster, bytes, scratch);
        }
        scratch.truncate(saved);
        text.set_emit(crate::text::outline::Emit::Outline);
    }
}

pub(super) struct FragmentState {
    line_cursor: usize, line_end: usize, pub(super) next: usize, pub(super) clearance: f32,
    line_index: u32, shift: f32, prev_right: f32,
}

impl FragmentState {
    #[inline]
    pub(super) fn new() -> Self {
        Self { line_cursor: 0, line_end: 0, next: 0, clearance: 1.0, line_index: 0, shift: 0.0, prev_right: f32::NEG_INFINITY }
    }
}

pub(super) struct FragmentPiece<'a> {
    pub(super) piece: &'a Piece<'a>, pub(super) flow: TextFlow<'a>, pub(super) text_str: &'a str,
    pub(super) spec: &'a TextSpec, pub(super) glyphs: &'a [GlyphQuad], pub(super) wrap: Option<&'a WrapGlide>,
    pub(super) deco_scratch: &'a [PaintedDeco], pub(super) origin: [f32; 2], pub(super) r_origin: [f32; 2],
    pub(super) zoom: f32, pub(super) growing: bool, pub(super) index: usize,
}

#[cold] #[inline(never)]
pub(super) fn advance_fragment(
    st: &mut FragmentState, leaf: &TextLeaf, fp: &FragmentPiece<'_>, mut opening: Option<&mut Opening>,
) {
    // One fade per moving line fragment, including its deepest
    // descender. Never reveal individual letters at different times.
    let layout = fp.piece.layout;
    let byte = fp.glyphs[fp.index].byte;
    while st.line_end <= byte as usize {
        let Some(line) = layout.get(st.line_cursor) else { st.line_end = usize::MAX; break; };
        let li = st.line_cursor;
        st.line_cursor += 1;
        st.line_end = line.text_range().end;
        if let Some(open) = &opening {
            st.line_index = (li + fp.flow.piece_line_offset(fp.piece)) as u32;
            st.shift = open.shift(&line, layout.is_rtl());
            st.prev_right = f32::NEG_INFINITY;
        }
    }
    let dy = |at: u32| fp.wrap.map_or(0.0, |w| w.offset(at as usize)[1]);
    let (mut left, mut right, mut bottom) = (f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
    let mut prev = byte;
    for g in &fp.glyphs[fp.index..] {
        if g.byte as usize >= st.line_end || dy(g.byte) != dy(byte) { break; }
        if opening.is_some() {
            // Masks omit spaces. Check between adjacent cluster
            // starts in either reading direction so an appended
            // word cannot hide an already visible prefix.
            let a = fp.piece.content(prev.min(g.byte) as usize);
            let b = fp.piece.content(prev.max(g.byte) as usize);
            if fp.wrap.is_some_and(|w| w.separates(prev, g.byte))
                || fp.text_str.get(a..b).is_some_and(|s| s.contains(opening::breakable_space)) { break; }
            prev = g.byte;
            left = left.min(g.rect[0]);
            right = right.max(g.rect[0] + g.rect[2]);
        }
        bottom = bottom.max(g.rect[1] + g.rect[3]);
        st.next += 1;
    }
    let edge = fp.origin[1] + (bottom - fp.r_origin[1]) * fp.zoom;
    let fade_px = leaf.s * leaf.tk * 4.0;
    st.clearance = if fp.growing { ((leaf.clip[3] - edge) / fade_px).clamp(0.0, 1.0) } else { 1.0 };
    if let Some(open) = &mut opening {
        let x = |p: f32| fp.origin[0] + (p - fp.r_origin[0]) * fp.zoom;
        let next_left = fp.glyphs.get(st.next).filter(|g| (g.byte as usize) < st.line_end)
            .map_or(f32::INFINITY, |g| x(g.rect[0]));
        let bytes = [byte.min(prev), byte.max(prev)].map(|at| fp.piece.content(at as usize) as u32);
        let rich = !fp.deco_scratch.is_empty() || !fp.spec.cold.pills.is_empty();
        st.clearance = open.word(leaf, st.line_index, st.shift, [st.prev_right, next_left],
            [x(left), x(right), edge], st.clearance, bytes, fp.deco_scratch, rich);
        st.prev_right = x(right);
    }
}

/// Maximum non-empty entries scanned inline (zero heap allocation) before spilling to a sorted,
/// disjoint, adjacent-coalesced table for `O(log N)` binary search.
pub(crate) const FLAT_LINEAR_MAX: usize = 8;

/// Step-function mapping half-open byte intervals `[start, end)` to `Copy` values.
///
/// Holds up to [`FLAT_LINEAR_MAX`] non-empty entries inline with zero heap allocation. Larger
/// inputs flatten once (`O(N)` when already sorted and disjoint; `O(N log N)` sweep-line
/// otherwise) and answer point lookups in `O(log N)` via `partition_point`. Defined here (rather
/// than under `build::snapshot`) so live glyph painting can share it even when snapshot features
/// are disabled.
#[derive(Clone, Debug)]
pub(crate) enum FlatByteMap<T> {
    Empty,
    Inline { entries: [(usize, usize, T); FLAT_LINEAR_MAX], len: u8, first_wins: bool },
    Sorted(Vec<(usize, usize, T)>),
}

impl<T> Default for FlatByteMap<T> {
    #[inline]
    fn default() -> Self {
        Self::Empty
    }
}

impl<T: Copy + PartialEq> FlatByteMap<T> {
    /// Builds a last-wins interval map (matching `iter().rev().find_map`), skipping `start >= end`.
    #[inline]
    pub(crate) fn from_last_wins(iter: impl IntoIterator<Item = (usize, usize, T)>) -> Self {
        Self::build(iter, false)
    }

    /// Builds a first-wins interval map (matching `iter().find_map`), skipping `start >= end`.
    #[cfg_attr(
        any(
            not(any(feature = "headless", feature = "devtools", feature = "tooling", test, feature = "test-helpers")),
            all(target_arch = "wasm32", target_os = "unknown", not(debug_assertions), not(test), not(feature = "test-helpers")),
        ),
        allow(dead_code),
    )]
    #[inline]
    pub(crate) fn from_first_wins(iter: impl IntoIterator<Item = (usize, usize, T)>) -> Self {
        Self::build(iter, true)
    }

    fn build(iter: impl IntoIterator<Item = (usize, usize, T)>, first_wins: bool) -> Self {
        let mut iter = iter.into_iter().filter(|&(a, b, _)| a < b);
        let Some(first) = iter.next() else {
            return Self::Empty;
        };
        let mut inline = [first; FLAT_LINEAR_MAX];
        let mut len = 1usize;
        let mut sorted_disjoint = true;
        let mut prev_end = first.1;
        while let Some(item) = iter.next() {
            if item.0 < prev_end {
                sorted_disjoint = false;
            } else {
                prev_end = item.1;
            }
            if len < FLAT_LINEAR_MAX {
                inline[len] = item;
                len += 1;
            } else {
                let mut raw = Vec::with_capacity(iter.size_hint().0.saturating_add(FLAT_LINEAR_MAX + 1));
                raw.extend_from_slice(&inline);
                raw.push(item);
                for rest in iter {
                    if rest.0 < prev_end {
                        sorted_disjoint = false;
                    } else {
                        prev_end = rest.1;
                    }
                    raw.push(rest);
                }
                return Self::Sorted(finalize_flat_entries(raw, sorted_disjoint, first_wins));
            }
        }
        Self::Inline { entries: inline, len: len as u8, first_wins }
    }

    /// Returns the winning value covering `byte`, if any.
    #[inline]
    pub(crate) fn get(&self, byte: usize) -> Option<T> {
        match self {
            Self::Empty => None,
            Self::Inline { entries, len, first_wins } => {
                let slice = &entries[..usize::from(*len)];
                if *first_wins {
                    slice.iter().find_map(|&(a, b, v)| (a..b).contains(&byte).then_some(v))
                } else {
                    slice.iter().rev().find_map(|&(a, b, v)| (a..b).contains(&byte).then_some(v))
                }
            }
            Self::Sorted(entries) => {
                let idx = entries.partition_point(|&(_, b, _)| b <= byte);
                entries.get(idx).filter(|&&(a, _, _)| a <= byte).map(|&(_, _, v)| v)
            }
        }
    }

    /// Whether any non-empty interval covers `byte`.
    #[inline]
    pub(crate) fn contains(&self, byte: usize) -> bool {
        self.get(byte).is_some()
    }
}

#[cold]
#[inline(never)]
fn finalize_flat_entries<T: Copy + PartialEq>(
    mut raw: Vec<(usize, usize, T)>,
    sorted_disjoint: bool,
    first_wins: bool,
) -> Vec<(usize, usize, T)> {
    if sorted_disjoint {
        let mut write = 0usize;
        for read in 0..raw.len() {
            let item = raw[read];
            if write > 0 && raw[write - 1].1 == item.0 && raw[write - 1].2 == item.2 {
                raw[write - 1].1 = item.1;
            } else {
                raw[write] = item;
                write += 1;
            }
        }
        raw.truncate(write);
        return raw;
    }
    with_flat_sweep_scratch(|scratch| {
        let coords = &mut scratch.coords;
        let order = &mut scratch.order;
        let active = &mut scratch.active;
        coords.reserve(raw.len().saturating_mul(2));
        order.reserve(raw.len());
        for (idx, &(a, b, _)) in raw.iter().enumerate() {
            coords.push(a);
            coords.push(b);
            order.push(idx);
        }
        rune_core::sort::sort_usize(coords);
        coords.dedup();
        rune_core::sort::small_sort_unstable_by(order, |&a, &b| raw[a].0 < raw[b].0);
        // Max-heap keyed by unique priority (`idx` for last-wins, `usize::MAX - idx` for first-wins);
        // intervals whose `end <= a` are evicted lazily when they surface at the top.
        let mut out: Vec<(usize, usize, T)> = Vec::with_capacity(coords.len().saturating_sub(1));
        let mut next = 0usize;
        for w in coords.windows(2) {
            let (a, b) = (w[0], w[1]);
            while next < order.len() && raw[order[next]].0 <= a {
                let idx = order[next];
                let prio = if first_wins { usize::MAX - idx } else { idx };
                active.push((prio, idx));
                next += 1;
            }
            while active.peek().is_some_and(|&(_, idx)| raw[idx].1 <= a) {
                active.pop();
            }
            if let Some(&(_, idx)) = active.peek() {
                let val = raw[idx].2;
                if let Some(last) = out.last_mut() && last.1 == a && last.2 == val {
                    last.1 = b;
                } else {
                    out.push((a, b, val));
                }
            }
        }
        out
    })
}

/// Logical entry floor retained per pooled sweep-line buffer after an active thread trim.
pub(crate) const ACTIVE_TRIM_CAP: usize = 64;
/// Logical entry ceiling retained per pooled sweep-line buffer in steady state.
pub(crate) const MAX_RETAINED_CAP: usize = 1024;

/// Reusable thread-local scratch for overlapping [`FlatByteMap`] sweep-line flattening.
#[derive(Default)]
pub(crate) struct FlatSweepScratch {
    pub(crate) coords: Vec<usize>,
    pub(crate) order: Vec<usize>,
    pub(crate) active: BinaryHeap<(usize, usize)>,
}

impl FlatSweepScratch {
    #[inline]
    fn clear(&mut self) {
        self.coords.clear();
        self.order.clear();
        self.active.clear();
    }

    #[inline]
    fn has_capacity(&self) -> bool {
        self.coords.capacity() > 0 || self.order.capacity() > 0 || self.active.capacity() > 0
    }

    #[inline]
    fn clear_and_cap(&mut self, max_cap: usize) -> bool {
        let keep_coords = clear_and_cap_vec(&mut self.coords, max_cap);
        let keep_order = clear_and_cap_vec(&mut self.order, max_cap);
        let keep_active = clear_and_cap_heap(&mut self.active, max_cap);
        keep_coords || keep_order || keep_active
    }
}

thread_local! {
    pub(crate) static FLAT_SWEEP_SCRATCH: RefCell<Option<FlatSweepScratch>> = const { RefCell::new(None) };
    pub(crate) static FLAT_SWEEP_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    static FLAT_SWEEP_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

#[inline]
fn clear_and_cap_vec<T>(vec: &mut Vec<T>, max_cap: usize) -> bool {
    vec.clear();
    if vec.capacity() > max_cap {
        vec.shrink_to(max_cap);
        if vec.capacity() > max_cap {
            *vec = Vec::new();
        }
    }
    vec.capacity() > 0
}

#[inline]
fn clear_and_cap_heap<T: Ord>(heap: &mut BinaryHeap<T>, max_cap: usize) -> bool {
    heap.clear();
    if heap.capacity() > max_cap {
        heap.shrink_to(max_cap);
        if heap.capacity() > max_cap {
            *heap = BinaryHeap::new();
        }
    }
    heap.capacity() > 0
}

#[inline]
fn take_flat_sweep_scratch() -> Option<FlatSweepScratch> {
    FLAT_SWEEP_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten()
}

#[inline]
fn bump_flat_sweep_rest_epoch() -> Option<u64> {
    FLAT_SWEEP_REST_EPOCH
        .try_with(|epoch| {
            let next = epoch.get().wrapping_add(1);
            epoch.set(next);
            next
        })
        .ok()
}

pub(crate) fn park_flat_sweep_scratch(scratch: FlatSweepScratch, expected_epoch: u64) {
    let stale_epoch = expected_epoch.wrapping_add(1);
    let mut incoming = Some(scratch);
    FLAT_SWEEP_SCRATCH
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut()
                && slot.is_none()
                && FLAT_SWEEP_REST_EPOCH.try_with(Cell::get).unwrap_or(stale_epoch) == expected_epoch
            {
                *slot = incoming.take();
            }
        })
        .ok();
    drop(incoming);
}

pub(crate) fn trim_flat_sweep_scratch() {
    let epoch = bump_flat_sweep_rest_epoch();
    let Some(mut scratch) = take_flat_sweep_scratch() else { return };
    let Some(epoch) = epoch else { drop(scratch); return; };
    if scratch.clear_and_cap(ACTIVE_TRIM_CAP) {
        park_flat_sweep_scratch(scratch, epoch);
    }
}

pub(crate) fn release_flat_sweep_scratch() {
    bump_flat_sweep_rest_epoch();
    let evicted = take_flat_sweep_scratch();
    drop(evicted);
}

#[cold]
#[inline(never)]
fn register_flat_sweep_hooks() {
    register_thread_trim_hook(trim_flat_sweep_scratch);
    register_thread_rest_hook(release_flat_sweep_scratch);
}

struct FlatSweepScratchGuard {
    scratch: FlatSweepScratch,
    rest_epoch: u64,
}

impl Drop for FlatSweepScratchGuard {
    fn drop(&mut self) {
        if std::thread::panicking() || !self.scratch.has_capacity() {
            self.scratch.clear();
            return;
        }
        let stale_epoch = self.rest_epoch.wrapping_add(1);
        if FLAT_SWEEP_REST_EPOCH.try_with(Cell::get).unwrap_or(stale_epoch) != self.rest_epoch {
            self.scratch.clear();
            return;
        }
        let mut scratch = std::mem::take(&mut self.scratch);
        if scratch.clear_and_cap(MAX_RETAINED_CAP) {
            park_flat_sweep_scratch(scratch, self.rest_epoch);
        }
    }
}

pub(crate) fn with_flat_sweep_scratch<R>(f: impl FnOnce(&mut FlatSweepScratch) -> R) -> R {
    if !FLAT_SWEEP_HOOKS_REGISTERED.try_with(|flag| flag.replace(true)).unwrap_or(true) {
        register_flat_sweep_hooks();
    }
    let rest_epoch = FLAT_SWEEP_REST_EPOCH.try_with(Cell::get).unwrap_or(0);
    let mut scratch = take_flat_sweep_scratch().unwrap_or_default();
    scratch.clear();
    let mut guard = FlatSweepScratchGuard { scratch, rest_epoch };
    let out = f(&mut guard.scratch);
    drop(guard);
    out
}

/// Pre-indexes elision-mapped foreground highlight colours once per text node (last-wins,
/// skipping highlights without `fg` or with empty mapped ranges).
#[inline]
pub(crate) fn index_highlight_fg(
    highlights: &[crate::text::TextHighlight],
    elided: Option<Elision>,
) -> FlatByteMap<Color> {
    FlatByteMap::from_last_wins(highlights.iter().filter_map(|h| {
        let fg = h.fg?;
        let (a, b) = elided.map_or(
            (h.start as usize, h.end as usize),
            |e| e.mark(h.start as usize, h.end as usize, false),
        );
        (a < b).then_some((a, b, fg))
    }))
}

pub(super) struct ByteGlyphCtx<'a> {
    pub(super) node: &'a Node, pub(super) piece: &'a Piece<'a>,
    pub(super) link_fx: &'a LinkFx, pub(super) scene: &'a Scene, pub(super) piece_reveal: Option<Fade<'a>>,
    pub(super) selected_ink: Option<(usize, usize, [f32; 4])>,
    pub(super) secondary_sel: &'a FlatByteMap<()>,
    pub(super) hl_fg: &'a FlatByteMap<Color>,
    pub(super) o: f32, pub(super) srgb: bool,
}

#[cold] #[inline(never)]
pub(super) fn resolve_byte_glyph(
    q_byte: u32, ctx: &ByteGlyphCtx<'_>, override_color: &mut Option<[f32; 4]>, custom_override: &mut bool,
) -> Option<f32> {
    let cbyte = ctx.piece.content(q_byte as usize);
    if let Some((a, b, c)) = ctx.selected_ink
        && byte_in_selected_ink_indexed((a, b), ctx.secondary_sel, cbyte)
    {
        *override_color = Some(c);
        *custom_override = true;
    }
    if let Some(c) = ctx.hl_fg.get(cbyte) {
        *override_color = Some(premul(c, ctx.o, ctx.srgb));
        *custom_override = true;
    }
    if !ctx.link_fx.is_empty() && let Some(c) = ctx.link_fx.glyph_color(cbyte as u32) {
        *override_color = Some(premul(c, ctx.o, ctx.srgb));
        *custom_override = true;
    }
    if let Some(fade_rev) = ctx.piece_reveal {
        let a = fade_rev.alpha(cbyte as u32, ctx.scene.store().node_time(ctx.node.id));
        if a <= 0.0 { return None; }
        Some(a)
    } else {
        Some(1.0)
    }
}

pub(super) struct PendingQuads {
    pub(super) node: NodeId, pub(super) piece_index: usize, pub(super) glide_key: GlideKey,
    pub(super) layout_id: LayoutId, pub(super) key: u64, pub(super) band_key: (usize, usize),
    pub(super) margin: f32, pub(super) ltr_unindented: bool, pub(super) em: f32, pub(super) emit_key: u64,
    pub(super) page_gens_before: [u64; MAX_OVERFLOW_PAGES], pub(super) missed_before: u64, pub(super) start: usize,
}

pub(super) struct FinishQuadsOpts<'a> {
    pub(super) cacheable: bool, pub(super) whole_piece: bool, pub(super) all_alpha_atlas: bool,
    pub(super) any_culled: bool, pub(super) max_em_px: f32, pub(super) s: f32, pub(super) tk: f32,
    pub(super) raster: f32, pub(super) origin: [f32; 2], pub(super) cull: [f32; 4],
    pub(super) bounds: [f32; 4], pub(super) cull_clip: [f32; 4], pub(super) x_cull_band: Option<&'a Range<f32>>,
}

#[cold] #[inline(never)]
pub(super) fn finish_quads_cache(
    p: PendingQuads, layout: &BrokenParagraph, text: &mut TextSystem,
    paint: &mut PaintState, instances: &[Instance], opts: &FinishQuadsOpts<'_>,
) {
    if opts.cacheable {
        let after_stamp = (text.atlas.clock(), text.atlas.resets(), text.atlas.page_count(), text.atlas.page_epoch(0));
        if paint.cached_page_gens_stamp != after_stamp { refresh_page_gens(text, paint, after_stamp); }
        let page_gens_after = &paint.cached_page_gens;
        let pages_intact = paint.pages_scratch.iter().all(|&(pg, _)| {
            let idx = usize::from(pg);
            idx < MAX_OVERFLOW_PAGES && page_gens_after[idx] != 0
                && (p.page_gens_before[idx] == 0 || page_gens_after[idx] == p.page_gens_before[idx])
        });
        let complete = text.atlas.page_count() < MAX_OVERFLOW_PAGES
            && text.atlas.missed() == p.missed_before
            && p.em * opts.s * opts.raster <= opts.max_em_px
            && text.emit_key_alpha_atlas() == p.emit_key
            && pages_intact;
        if opts.whole_piece && !complete { paint.text_quads.or_insert().mark_whole_uncacheable(p.layout_id); }
        let quarter_pens = quads::quarter_pens_mode(text);
        let (lead, min_half_dist, dyadic_pens) = quads::band_pen_metrics_in_x(
            layout, p.band_key, opts.origin, opts.tk, opts.raster, quarter_pens, opts.x_cull_band,
        );
        let meta = QuadMeta {
            key: p.key, origin: opts.origin, cull: opts.cull, bounds: opts.bounds,
            margin: p.margin, lead, min_half_dist, dyadic_pens, ltr_unindented: p.ltr_unindented,
        };
        let window = if opts.x_cull_band.is_some() { opts.cull_clip } else { quads::UNWINDOWED_CLIP };
        let src = if opts.any_culled { &paint.quad_inst_scratch[..] } else { &instances[p.start..] };
        paint.text_quads.or_insert().insert_glided_with_pages(
            p.node, p.piece_index, p.glide_key, p.layout_id,
            meta, window, complete, src, &paint.pages_scratch, page_gens_after,
        );
    } else {
        if opts.whole_piece { paint.text_quads.or_insert().mark_whole_uncacheable(p.layout_id); }
        if let Some(text_quads) = paint.text_quads.get_mut() {
            if opts.all_alpha_atlas { text_quads.remove_glided(p.node, p.piece_index, p.glide_key); }
            else { text_quads.remove(p.node, p.piece_index); }
        }
    }
}
