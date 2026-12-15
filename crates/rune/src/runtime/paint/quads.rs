//! Per-node copied-quads cache for still text (`paint_content`), bounded in entries and bytes.
use super::*;
use crate::text::LayoutId;

mod evict;
mod packed;

pub(super) use packed::{
    GlideKey, GlyphQuad, QuadStyle, band_pen_metrics_in_x, quantize_glide, quarter_pens_mode,
};
#[cfg(test)]
use packed::{
    MAX_EXTRA_STYLES, band_pen_metrics, valid_axis_delta_for_test, x_half_dist_for_test,
    y_half_dist_for_test,
};
use packed::{GLIDE_PHASE_SLOTS, StyleMap, fill_bufs, translation_delta};

/// Sentinel `Entry::window` marking a full-band entry valid for any clip rectangle.
pub(super) const UNWINDOWED_CLIP: [f32; 4] = [
    f32::NEG_INFINITY,
    f32::NEG_INFINITY,
    f32::INFINITY,
    f32::INFINITY,
];

#[inline]
fn is_windowed_clip(window: [f32; 4]) -> bool {
    window[0].is_finite()
        || window[1].is_finite()
        || window[2].is_finite()
        || window[3].is_finite()
}

/// Entries kept at most across all text nodes and paragraphs.
pub(in crate::runtime) const MAX_TEXT_QUAD_ENTRIES: usize = 4096;
/// Heap bytes all entries may hold before LRU eviction (at 24 B per `GlyphQuad`, 2 MiB holds
/// ~17% more glyphs than the previous 4 MiB cap at 56 B).
pub(in crate::runtime) const MAX_TEXT_QUAD_BYTES: usize = 2 << 20;
/// Active `TrimUnused` soft byte target: unseen offscreen entries LRU-evict down to this cap
/// while currently visible/seen entries stay warm.
pub(in crate::runtime) const ACTIVE_SOFT_TEXT_QUAD_BYTES: usize = 1 << 20;
/// Entries kept at most across `RuntimeCore::rest()` once off-screen entries are evicted.
pub(in crate::runtime) const IDLE_TEXT_QUAD_ENTRIES: usize = 1024;
/// Live entry bytes (`TextQuads::bytes`) kept at most across `RuntimeCore::rest()` once
/// off-screen entries are evicted; `rune.runtime.text_quads` also reflects map table capacity.
pub(in crate::runtime) const IDLE_TEXT_QUAD_BYTES: usize = 512 << 10;
const PRUNE_FRAMES: u64 = 64;
const ACTIVE_STALE_PIECE_FRAMES: u64 = 16;
const MAX_SPARE_SLOTS: usize = 32;
const MAX_SPARE_ENTRY_BYTES: usize = 32 << 10;
const MAX_SPARE_POOL_BYTES: usize = 256 << 10;
/// Transient same-frame donor slots holding entries displaced from multi-paragraph slots so
/// forward piece shifts (`[A, B] -> [X, A, B]`) reuse `A` and `B` within the same paint pass.
const MAX_DISPLACED_DONORS: usize = 4;
const MAX_DISPLACED_BYTES: usize = 64 << 10;
/// Hashbrown 64-bucket capacity (`7/8 * 64 = 56`), avoiding no-op `shrink_to` churn.
const MAX_ACTIVE_STYLE_MAP_CAP: usize = 56;
const MAX_ACTIVE_COLOR_SCRATCH_CAP: usize = 64;
/// Bounded ring of `LayoutId`s whose whole-piece expansion proved uncacheable or incomplete.
const MAX_UNCACHEABLE_WHOLE: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Slot {
    node: NodeId,
    piece: u32,
    phase: u8,
}

const _: () = assert!(size_of::<Slot>() == 16);

impl Slot {
    #[inline]
    fn new(node: NodeId, piece: usize, phase: u8) -> Option<Self> {
        u32::try_from(piece).ok().map(|piece| Self { node, piece, phase })
    }

    #[cfg(test)]
    #[inline]
    fn rest(node: NodeId, piece: usize) -> Self {
        Self { node, piece: piece as u32, phase: 0 }
    }
}

#[derive(Default)]
struct SpareBufs {
    instances: Vec<GlyphQuad>,
    pages: Vec<(u16, u32)>,
    page_gens: Vec<u64>,
    extra_styles: Vec<QuadStyle>,
    extra_uvs: Vec<[f32; 4]>,
}

impl SpareBufs {
    #[inline]
    fn cap_bytes(&self) -> usize {
        self.instances.capacity() * size_of::<GlyphQuad>()
            + self.pages.capacity() * size_of::<(u16, u32)>()
            + self.page_gens.capacity() * size_of::<u64>()
            + self.extra_styles.capacity() * size_of::<QuadStyle>()
            + self.extra_uvs.capacity() * size_of::<[f32; 4]>()
    }
}

/// Geometry and draw-state fingerprint at the origin where a text piece's quads were recorded.
#[derive(Clone, Copy)]
pub(in crate::runtime) struct QuadMeta {
    pub(in crate::runtime) key: u64,
    pub(in crate::runtime) origin: [f32; 2],
    /// `[min_x1, min_y1, max_x0, max_y0]` across `instances`, for exact `O(1)` unclipped checks.
    pub(in crate::runtime) cull: [f32; 4],
    /// `[min_x0, min_y0, max_x1, max_y1]` across `instances`, for zero-crossing checks.
    pub(in crate::runtime) bounds: [f32; 4],
    /// Conservative glyph-bearing window `(2.0 * em * s + 4.0).max(16.0)` around `0.0`.
    pub(in crate::runtime) margin: f32,
    /// Minimum `[x, y]` origin needed to keep every glyph pen in `band` non-negative.
    pub(in crate::runtime) lead: [f32; 2],
    /// Minimum `[x, y]` device-pixel clearance across every emitted line/glyph from a subpixel or
    /// half-integer rounding boundary (net of `old` ULP error); `0.0` fails closed to the exact
    /// dyadic translation check.
    pub(in crate::runtime) min_half_dist: [f32; 2],
    /// Whether every emitted pen on `[x, y]` sits strictly on the `1/256` dyadic grid.
    pub(in crate::runtime) dyadic_pens: [bool; 2],
    pub(in crate::runtime) ltr_unindented: bool,
}

pub(in crate::runtime) struct CachedQuads<'a> {
    pub(super) instances: &'a [GlyphQuad],
    pub(super) base_style: QuadStyle,
    pub(super) extra_styles: &'a [QuadStyle],
    pub(super) extra_uvs: &'a [[f32; 4]],
    pub(in crate::runtime) pages: &'a [(u16, u32)],
    pub(in crate::runtime) delta: [f32; 2],
    pub(in crate::runtime) cull: [f32; 4],
}

struct Entry {
    layout: LayoutId,
    meta: QuadMeta,
    /// Clip window at `meta.origin` this entry certifies (`UNWINDOWED_CLIP` for full-band entries).
    window: [f32; 4],
    base_style: QuadStyle,
    complete: bool,
    carry: [i8; 2],
    instances: Vec<GlyphQuad>,
    pages: Vec<(u16, u32)>,
    page_gens: Vec<u64>,
    extra_styles: Vec<QuadStyle>,
    extra_uvs: Vec<[f32; 4]>,
    used: u64,
    stamp: u64,
}

fn entry_bytes(
    inst_cap: usize,
    page_cap: usize,
    page_gen_cap: usize,
    style_cap: usize,
    uv_cap: usize,
) -> usize {
    size_of::<(Slot, Entry)>()
        + inst_cap * size_of::<GlyphQuad>()
        + page_cap * size_of::<(u16, u32)>()
        + page_gen_cap * size_of::<u64>()
        + style_cap * size_of::<QuadStyle>()
        + uv_cap * size_of::<[f32; 4]>()
}

#[inline]
fn fill_page_gens(
    dst: &mut Vec<u64>,
    src_pages: &[(u16, u32)],
    current_gens: &[u64; crate::text::MAX_OVERFLOW_PAGES],
) {
    dst.clear();
    dst.extend(src_pages.iter().map(|&(page, _)| {
        let idx = usize::from(page);
        current_gens.get(idx).copied().unwrap_or(0)
    }));
}

impl Entry {
    #[inline]
    fn is_windowed(&self) -> bool {
        is_windowed_clip(self.window)
    }

    #[inline]
    fn heap_bytes(&self) -> usize {
        entry_bytes(
            self.instances.capacity(),
            self.pages.capacity(),
            self.page_gens.capacity(),
            self.extra_styles.capacity(),
            self.extra_uvs.capacity(),
        )
    }

    #[inline]
    fn take_bufs(&mut self) -> SpareBufs {
        SpareBufs {
            instances: std::mem::take(&mut self.instances),
            pages: std::mem::take(&mut self.pages),
            page_gens: std::mem::take(&mut self.page_gens),
            extra_styles: std::mem::take(&mut self.extra_styles),
            extra_uvs: std::mem::take(&mut self.extra_uvs),
        }
    }

    #[inline]
    fn into_bufs(self) -> SpareBufs {
        SpareBufs {
            instances: self.instances,
            pages: self.pages,
            page_gens: self.page_gens,
            extra_styles: self.extra_styles,
            extra_uvs: self.extra_uvs,
        }
    }
}

static TEXT_QUADS_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.runtime.text_quads");

#[inline]
#[allow(clippy::too_many_arguments)]
fn try_match_entry(
    e: &Entry,
    layout: LayoutId,
    key: u64,
    origin: [f32; 2],
    carry: [i8; 2],
    clip: [f32; 4],
    tk: f32,
    raster: f32,
    current_page_gens: &[u64; crate::text::MAX_OVERFLOW_PAGES],
    cycles_open: bool,
    allow_empty: bool,
) -> Option<[f32; 2]> {
    if !e.complete || e.layout != layout || e.meta.key != key {
        return None;
    }
    if !allow_empty && e.instances.is_empty() {
        return None;
    }
    let windowed = e.is_windowed();
    if windowed && cycles_open {
        return None;
    }
    if e.pages.len() != e.page_gens.len()
        || !e.pages.iter().zip(&e.page_gens).all(|(&(page, _), &page_gen)| {
            page_gen != 0 && current_page_gens.get(usize::from(page)).copied() == Some(page_gen)
        })
    {
        return None;
    }
    let delta = translation_delta(&e.meta, e.carry, &e.instances, origin, carry, clip, tk, raster)?;
    if windowed
        && !(clip[0] - delta[0] >= e.window[0]
            && clip[1] - delta[1] >= e.window[1]
            && clip[2] - delta[0] <= e.window[2]
            && clip[3] - delta[1] <= e.window[3])
    {
        return None;
    }
    Some(delta)
}

/// Each still text piece's quads as it last drew them, keyed by `(NodeId, piece_index)` so a
/// changing text drops its superseded quads immediately instead of holding every recent value
/// until the 64-frame sweep. Bounded in entries and heap bytes with least-recently-used eviction.


pub(in crate::runtime) struct TextQuads {
    entries: HashMap<Slot, Entry>,
    by_layout: HashMap<(LayoutId, u8), Slot>,
    displaced: Vec<(u8, Entry)>,
    displaced_bytes: usize,
    spare_pool: Vec<SpareBufs>,
    spare_pool_bytes: usize,
    style_map_scratch: StyleMap,
    piece_color_scratch: Vec<crate::text::ColorSpan>,
    /// Reusable scratch map for multi-piece / glided eviction in `trim_pass` so repeat `rest()`
    /// calls allocate zero temporary maps.
    newest_scratch: HashMap<NodeId, u64>,
    uncacheable_whole: Vec<LayoutId>,
    uncacheable_whole_next: usize,
    glide_entries: usize,
    bytes: usize,
    frame: u64,
    stamp: u64,
    max_entries: usize,
    max_bytes: usize,
    gauge: procwatch::Lease,
}

impl TextQuads {
    #[inline]
    pub(super) fn new() -> Self {
        Self {
            entries: HashMap::default(),
            by_layout: HashMap::default(),
            displaced: Vec::new(),
            displaced_bytes: 0,
            spare_pool: Vec::new(),
            spare_pool_bytes: 0,
            style_map_scratch: HashMap::default(),
            piece_color_scratch: Vec::new(),
            newest_scratch: HashMap::default(),
            uncacheable_whole: Vec::new(),
            uncacheable_whole_next: 0,
            glide_entries: 0,
            bytes: 0,
            frame: 0,
            stamp: 0,
            max_entries: MAX_TEXT_QUAD_ENTRIES,
            max_bytes: MAX_TEXT_QUAD_BYTES,
            gauge: procwatch::Lease::empty(&TEXT_QUADS_GAUGE),
        }
    }

    /// Whether quad caching is enabled (`max_entries > 0 && max_bytes > 0`).
    #[inline]
    pub(super) fn is_enabled(&self) -> bool {
        self.max_entries > 0 && self.max_bytes > 0
    }

    /// Whether an entry holding `instance_count` quads can fit within `max_entries` and `max_bytes`.
    #[inline]
    pub(super) fn can_admit_instances(&self, instance_count: usize) -> bool {
        let min_pages = usize::from(instance_count > 0);
        self.max_entries > 0
            && instance_count <= self.max_bytes / size_of::<GlyphQuad>()
            && entry_bytes(instance_count, min_pages, min_pages, 0, 0) <= self.max_bytes
    }

    /// Whether `layout` previously proved uncacheable or incomplete under whole-piece expansion.
    #[inline]
    pub(super) fn is_whole_uncacheable(&self, layout: LayoutId) -> bool {
        self.uncacheable_whole.contains(&layout)
    }

    /// Records `layout` in a bounded ring so subsequent frames stay on `vis_lines` for it.
    pub(super) fn mark_whole_uncacheable(&mut self, layout: LayoutId) {
        if self.uncacheable_whole.contains(&layout) {
            return;
        }
        if self.uncacheable_whole.len() < MAX_UNCACHEABLE_WHOLE {
            self.uncacheable_whole.push(layout);
        } else {
            self.uncacheable_whole[self.uncacheable_whole_next] = layout;
            self.uncacheable_whole_next = (self.uncacheable_whole_next + 1) % MAX_UNCACHEABLE_WHOLE;
        }
        self.sync_gauge();
    }

    #[inline]
    pub(super) fn piece_color_scratch(&self) -> &[crate::text::ColorSpan] {
        &self.piece_color_scratch
    }

    #[inline]
    pub(super) fn piece_color_scratch_cap(&self) -> usize {
        self.piece_color_scratch.capacity()
    }

    #[inline]
    pub(super) fn piece_color_scratch_mut(&mut self) -> &mut Vec<crate::text::ColorSpan> {
        &mut self.piece_color_scratch
    }

    #[inline]
    pub(super) fn note_piece_color_scratch_cap(&mut self, cap_before: usize) {
        if self.piece_color_scratch.capacity() != cap_before {
            self.sync_gauge();
        }
    }

    #[inline]
    fn retained_bytes(&self) -> usize {
        let cap_slack = self.entries.capacity().saturating_sub(self.entries.len());
        let by_layout_bytes = self
            .by_layout
            .capacity()
            .saturating_mul(size_of::<((LayoutId, u8), Slot)>() + 1);
        let displaced_vec_bytes = self
            .displaced
            .capacity()
            .saturating_mul(size_of::<(u8, Entry)>());
        let spare_vec_bytes = self
            .spare_pool
            .capacity()
            .saturating_mul(size_of::<SpareBufs>());
        let style_map_bytes = self
            .style_map_scratch
            .capacity()
            .saturating_mul(size_of::<(([u32; 4], u32), u16)>() + 1);
        let color_scratch_bytes = self
            .piece_color_scratch
            .capacity()
            .saturating_mul(size_of::<crate::text::ColorSpan>());
        let newest_scratch_bytes = self
            .newest_scratch
            .capacity()
            .saturating_mul(size_of::<(NodeId, u64)>() + 1);
        let uncacheable_bytes = self
            .uncacheable_whole
            .capacity()
            .saturating_mul(size_of::<LayoutId>());
        self.bytes
            + cap_slack * size_of::<(Slot, Entry)>()
            + by_layout_bytes
            + self.displaced_bytes
            + displaced_vec_bytes
            + self.spare_pool_bytes
            + spare_vec_bytes
            + style_map_bytes
            + color_scratch_bytes
            + newest_scratch_bytes
            + uncacheable_bytes
    }

    #[inline]
    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.gauge.set(self.retained_bytes());
        }
    }

    /// Single-probe primary slot lookup for `(node, piece, glide.phase)`.
    ///
    /// - `Ok(Some(quads))`: primary slot matched and LRU `(used, stamp)` was updated in place.
    /// - `Ok(None)`: cache empty, piece out of range, or primary slot matched `(layout, key)`
    ///   without a valid translation/page match (secondary fallback must be skipped).
    /// - `Err(())`: primary slot absent or held a different `(layout, key)`; caller may try
    ///   [`Self::get_fallback_glided_with_pages`] when `layout != 0`.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(super) fn get_primary_glided_with_pages(
        &mut self,
        node: NodeId,
        piece: usize,
        glide: GlideKey,
        layout: LayoutId,
        key: u64,
        origin: [f32; 2],
        clip: [f32; 4],
        tk: f32,
        raster: f32,
        current_page_gens: &[u64; crate::text::MAX_OVERFLOW_PAGES],
        cycles_open: bool,
    ) -> Result<Option<CachedQuads<'_>>, ()> {
        if self.entries.is_empty() {
            return Ok(None);
        }
        let Some(slot) = Slot::new(node, piece, glide.phase) else {
            return Ok(None);
        };
        if let Some(e) = self.entries.get_mut(&slot)
            && e.layout == layout
            && e.meta.key == key
        {
            let Some(delta) = try_match_entry(
                e,
                layout,
                key,
                origin,
                glide.carry,
                clip,
                tk,
                raster,
                current_page_gens,
                cycles_open,
                true,
            ) else {
                return if e.complete && e.is_windowed() && layout != 0 {
                    Err(())
                } else {
                    Ok(None)
                };
            };
            self.stamp += 1;
            (e.used, e.stamp) = (self.frame, self.stamp);
            return Ok(Some(CachedQuads {
                instances: &e.instances,
                base_style: e.base_style,
                extra_styles: &e.extra_styles,
                extra_uvs: &e.extra_uvs,
                pages: &e.pages,
                delta,
                cull: e.meta.cull,
            }));
        }
        if layout == 0 {
            Ok(None)
        } else {
            Err(())
        }
    }

    /// Cold secondary lookup by `(layout, glide.phase)` donor or same-frame displaced entry when
    /// [`Self::get_primary_glided_with_pages`] returns `Err(())`.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn get_fallback_glided_with_pages(
        &mut self,
        node: NodeId,
        piece: usize,
        glide: GlideKey,
        layout: LayoutId,
        key: u64,
        origin: [f32; 2],
        clip: [f32; 4],
        tk: f32,
        raster: f32,
        current_page_gens: &[u64; crate::text::MAX_OVERFLOW_PAGES],
        cycles_open: bool,
    ) -> Option<CachedQuads<'_>> {
        let slot = Slot::new(node, piece, glide.phase)?;
        if let Some(&donor) = self.by_layout.get(&(layout, glide.phase))
            && donor != slot
            && let Some(e) = self.entries.get_mut(&donor)
            && let Some(delta) = try_match_entry(
                e,
                layout,
                key,
                origin,
                glide.carry,
                clip,
                tk,
                raster,
                current_page_gens,
                cycles_open,
                false,
            )
        {
            self.stamp += 1;
            (e.used, e.stamp) = (self.frame, self.stamp);
            return Some(CachedQuads {
                instances: &e.instances,
                base_style: e.base_style,
                extra_styles: &e.extra_styles,
                extra_uvs: &e.extra_uvs,
                pages: &e.pages,
                delta,
                cull: e.meta.cull,
            });
        }
        for (phase, e) in &mut self.displaced {
            if *phase == glide.phase
                && let Some(delta) = try_match_entry(
                    e,
                    layout,
                    key,
                    origin,
                    glide.carry,
                    clip,
                    tk,
                    raster,
                    current_page_gens,
                    cycles_open,
                    false,
                )
            {
                self.stamp += 1;
                (e.used, e.stamp) = (self.frame, self.stamp);
                return Some(CachedQuads {
                    instances: &e.instances,
                    base_style: e.base_style,
                    extra_styles: &e.extra_styles,
                    extra_uvs: &e.extra_uvs,
                    pages: &e.pages,
                    delta,
                    cull: e.meta.cull,
                });
            }
        }
        None
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn get_glided_with_pages(
        &mut self,
        node: NodeId,
        piece: usize,
        glide: GlideKey,
        layout: LayoutId,
        key: u64,
        origin: [f32; 2],
        clip: [f32; 4],
        tk: f32,
        raster: f32,
        current_page_gens: &[u64; crate::text::MAX_OVERFLOW_PAGES],
        cycles_open: bool,
    ) -> Option<CachedQuads<'_>> {
        if self.entries.is_empty() {
            return None;
        }
        let slot = Slot::new(node, piece, glide.phase)?;
        let use_primary = self.entries.get(&slot).is_some_and(|e| {
            e.layout == layout
                && e.meta.key == key
                && (!(e.complete && e.is_windowed())
                    || try_match_entry(
                        e, layout, key, origin, glide.carry, clip, tk, raster, current_page_gens, cycles_open, true,
                    )
                    .is_some())
        });
        if use_primary {
            self.get_primary_glided_with_pages(
                node, piece, glide, layout, key, origin, clip, tk, raster, current_page_gens, cycles_open,
            )
            .ok()
            .flatten()
        } else if layout != 0 {
            self.get_fallback_glided_with_pages(
                node, piece, glide, layout, key, origin, clip, tk, raster, current_page_gens, cycles_open,
            )
        } else {
            None
        }
    }

    #[inline]
    fn remove_slot(&mut self, slot: Slot) -> bool {
        if let Some(old) = self.entries.remove(&slot) {
            Self::unindex_layout(&mut self.by_layout, slot, old.layout);
            self.bytes -= old.heap_bytes();
            if slot.phase != 0 {
                self.glide_entries -= 1;
            }
            Self::stash_spare(
                &mut self.spare_pool,
                &mut self.spare_pool_bytes,
                self.max_bytes,
                old.into_bufs(),
            );
            true
        } else {
            false
        }
    }

    #[inline]
    pub(super) fn remove_glided(&mut self, node: NodeId, piece: usize, glide: GlideKey) {
        if self.entries.is_empty() {
            return;
        }
        let Some(slot) = Slot::new(node, piece, glide.phase) else {
            return;
        };
        if self.remove_slot(slot) {
            self.sync_gauge();
        }
    }

    #[inline]
    pub(super) fn remove(&mut self, node: NodeId, piece: usize) {
        if self.entries.is_empty() {
            return;
        }
        let Some(piece) = u32::try_from(piece).ok() else {
            return;
        };
        let mut removed = self.remove_slot(Slot { node, piece, phase: 0 });
        if self.glide_entries > 0 {
            for phase in 1..GLIDE_PHASE_SLOTS {
                removed |= self.remove_slot(Slot { node, piece, phase });
                if self.glide_entries == 0 {
                    break;
                }
            }
        }
        if removed {
            self.sync_gauge();
        }
    }

    #[inline]
    fn index_layout(&mut self, layout: LayoutId, slot: Slot, window: [f32; 4]) {
        if is_windowed_clip(window)
            && let Some(&existing) = self.by_layout.get(&(layout, slot.phase))
            && existing != slot
            && self.entries.get(&existing).is_some_and(|e| !e.is_windowed())
        {
            return;
        }
        self.by_layout.insert((layout, slot.phase), slot);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn insert_glided_with_pages(
        &mut self,
        node: NodeId,
        piece: usize,
        glide: GlideKey,
        layout: LayoutId,
        meta: QuadMeta,
        window: [f32; 4],
        complete: bool,
        src: &[Instance],
        src_pages: &[(u16, u32)],
        current_page_gens: &[u64; crate::text::MAX_OVERFLOW_PAGES],
    ) {
        let Some(slot) = Slot::new(node, piece, glide.phase) else {
            return;
        };
        if self.max_entries == 0
            || entry_bytes(src.len(), src_pages.len(), src_pages.len(), 0, 0) > self.max_bytes
        {
            if self.remove_slot(slot) {
                self.sync_gauge();
            }
            return;
        }
        // On a multi-paragraph forward shift (`[A, B] -> [X, A, B]`), preserve the displaced
        // donor `A` in `self.displaced` for the remainder of this frame instead of overwriting it
        // in place before `piece + 1` reads `A`. Single-piece edits (`!has_next_piece`) overwrite
        // in place so their inner `Vec` capacities stay pinned.
        let preserve_displaced = slot
            .piece
            .checked_add(1)
            .is_some_and(|next_piece| {
                self.entries.contains_key(&Slot { node: slot.node, piece: next_piece, phase: slot.phase })
            })
            && self.entries.get(&slot).is_some_and(|e| {
                e.complete && !e.instances.is_empty() && e.layout != 0 && e.layout != layout
            });
        if preserve_displaced && let Some(old) = self.entries.remove(&slot) {
            Self::unindex_layout(&mut self.by_layout, slot, old.layout);
            self.bytes -= old.heap_bytes();
            if slot.phase != 0 {
                self.glide_entries -= 1;
            }
            self.stash_displaced(slot.phase, old);
        }
        let newest = if let Some(e) = self.entries.get_mut(&slot) {
            let prev_layout = e.layout;
            self.bytes -= e.heap_bytes();
            let filled = fill_bufs(
                &mut e.instances,
                &mut e.pages,
                &mut e.extra_styles,
                &mut e.extra_uvs,
                &mut self.style_map_scratch,
                src,
                src_pages,
            );
            fill_page_gens(&mut e.page_gens, &e.pages, current_page_gens);
            let cost = filled.map_or(usize::MAX, |_| e.heap_bytes());
            let Some(base) = filled.filter(|_| cost <= self.max_bytes) else {
                if let Some(old) = self.entries.remove(&slot) {
                    Self::unindex_layout(&mut self.by_layout, slot, old.layout);
                    if slot.phase != 0 {
                        self.glide_entries -= 1;
                    }
                    Self::stash_spare(
                        &mut self.spare_pool,
                        &mut self.spare_pool_bytes,
                        self.max_bytes,
                        old.into_bufs(),
                    );
                }
                self.sync_gauge();
                return;
            };
            let non_empty = !e.instances.is_empty();
            self.stamp += 1;
            let s = self.stamp;
            (e.layout, e.meta, e.window, e.base_style, e.complete, e.carry, e.used, e.stamp) =
                (layout, meta, window, base, complete, glide.carry, self.frame, s);
            self.bytes += cost;
            if prev_layout != layout || !complete || !non_empty {
                Self::unindex_layout(&mut self.by_layout, slot, prev_layout);
            }
            if layout != 0 && complete && non_empty {
                self.index_layout(layout, slot, window);
            }
            s
        } else {
            let mut bufs = self.pop_spare(src.len());
            let Some(base) = fill_bufs(
                &mut bufs.instances,
                &mut bufs.pages,
                &mut bufs.extra_styles,
                &mut bufs.extra_uvs,
                &mut self.style_map_scratch,
                src,
                src_pages,
            ) else {
                Self::stash_spare(
                    &mut self.spare_pool,
                    &mut self.spare_pool_bytes,
                    self.max_bytes,
                    bufs,
                );
                self.sync_gauge();
                return;
            };
            fill_page_gens(&mut bufs.page_gens, &bufs.pages, current_page_gens);
            let cost = entry_bytes(
                bufs.instances.capacity(),
                bufs.pages.capacity(),
                bufs.page_gens.capacity(),
                bufs.extra_styles.capacity(),
                bufs.extra_uvs.capacity(),
            );
            if cost > self.max_bytes {
                Self::stash_spare(
                    &mut self.spare_pool,
                    &mut self.spare_pool_bytes,
                    self.max_bytes,
                    bufs,
                );
                self.sync_gauge();
                return;
            }
            let non_empty = !bufs.instances.is_empty();
            self.stamp += 1;
            self.bytes += cost;
            if slot.phase != 0 {
                self.glide_entries += 1;
            }
            self.entries.insert(
                slot,
                Entry {
                    layout,
                    meta,
                    window,
                    base_style: base,
                    complete,
                    carry: glide.carry,
                    instances: bufs.instances,
                    pages: bufs.pages,
                    page_gens: bufs.page_gens,
                    extra_styles: bufs.extra_styles,
                    extra_uvs: bufs.extra_uvs,
                    used: self.frame,
                    stamp: self.stamp,
                },
            );
            if layout != 0 && complete && non_empty {
                self.index_layout(layout, slot, window);
            }
            self.stamp
        };
        if self.entries.len() > self.max_entries || self.bytes > self.max_bytes {
            self.evict(newest);
        }
        self.sync_gauge();
    }

}

#[cfg(test)]
impl TextQuads {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn get_glided(
        &mut self,
        node: NodeId,
        piece: usize,
        glide: GlideKey,
        layout: LayoutId,
        key: u64,
        origin: [f32; 2],
        clip: [f32; 4],
        tk: f32,
        raster: f32,
    ) -> Option<CachedQuads<'_>> {
        self.get_glided_with_pages(
            node,
            piece,
            glide,
            layout,
            key,
            origin,
            clip,
            tk,
            raster,
            &[1u64; crate::text::MAX_OVERFLOW_PAGES],
            false,
        )
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) fn insert_glided(
        &mut self,
        node: NodeId,
        piece: usize,
        glide: GlideKey,
        layout: LayoutId,
        meta: QuadMeta,
        complete: bool,
        src: &[Instance],
        src_pages: &[(u16, u32)],
    ) {
        self.insert_glided_with_pages(
            node,
            piece,
            glide,
            layout,
            meta,
            UNWINDOWED_CLIP,
            complete,
            src,
            src_pages,
            &[1u64; crate::text::MAX_OVERFLOW_PAGES],
        );
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) fn get(
        &mut self,
        node: NodeId,
        piece: usize,
        layout: LayoutId,
        key: u64,
        origin: [f32; 2],
        clip: [f32; 4],
        tk: f32,
        raster: f32,
    ) -> Option<CachedQuads<'_>> {
        self.get_glided(node, piece, GlideKey::REST, layout, key, origin, clip, tk, raster)
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) fn insert(
        &mut self,
        node: NodeId,
        piece: usize,
        layout: LayoutId,
        meta: QuadMeta,
        complete: bool,
        src: &[Instance],
        src_pages: &[(u16, u32)],
    ) {
        self.insert_glided(node, piece, GlideKey::REST, layout, meta, complete, src, src_pages);
    }
    pub(in crate::runtime) fn len(&self) -> usize {
        self.entries.len()
    }
    pub(in crate::runtime) fn glide_len(&self) -> usize {
        self.glide_entries
    }
    pub(in crate::runtime) fn bytes(&self) -> usize {
        self.bytes
    }
    pub(super) fn gauge_bytes(&self) -> usize {
        self.gauge.bytes()
    }
    pub(in crate::runtime) fn set_limits(&mut self, max_entries: usize, max_bytes: usize) {
        (self.max_entries, self.max_bytes) = (max_entries, max_bytes);
        self.clear_displaced();
        self.clear_spare_pool();
        if self.entries.len() > self.max_entries || self.bytes > self.max_bytes {
            self.evict(u64::MAX);
        }
        self.sync_gauge();
    }
    pub(super) fn spare_pool_len(&self) -> usize {
        self.spare_pool.len()
    }
    pub(super) fn spare_pool_bytes(&self) -> usize {
        self.spare_pool_bytes
    }
    pub(super) fn instance_ptr_and_cap(
        &self,
        n: NodeId,
        p: usize,
    ) -> Option<(*const GlyphQuad, usize)> {
        let e = self.entries.get(&Slot::new(n, p, 0)?)?;
        Some((e.instances.as_ptr(), e.instances.capacity()))
    }
    pub(super) fn extra_ptrs_and_caps(
        &self,
        n: NodeId,
        p: usize,
    ) -> Option<((*const QuadStyle, usize), (*const [f32; 4], usize))> {
        let e = self.entries.get(&Slot::new(n, p, 0)?)?;
        Some((
            (e.extra_styles.as_ptr(), e.extra_styles.capacity()),
            (e.extra_uvs.as_ptr(), e.extra_uvs.capacity()),
        ))
    }
    pub(super) fn scratch_caps(&self) -> (usize, usize) {
        (
            self.style_map_scratch.capacity(),
            self.piece_color_scratch.capacity(),
        )
    }
    pub(super) fn cached_pages(&self, n: NodeId, p: usize) -> Option<&[(u16, u32)]> {
        self.entries.get(&Slot::new(n, p, 0)?).map(|e| e.pages.as_slice())
    }
}

#[cfg(test)]
#[path = "quads_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "quads_fractional_tests.rs"]
mod fractional_tests;

#[cfg(test)]
#[path = "quads/glide_tests.rs"]
mod glide_tests;

#[cfg(test)]
#[path = "quads/pool_tests.rs"]
mod pool_tests;

#[cfg(test)]
#[path = "quads/admission_tests.rs"]
mod admission_tests;

#[cfg(test)]
#[path = "quads/window_tests.rs"]
mod window_tests;

#[cfg(test)]
#[path = "quads/probe_tests.rs"]
mod probe_tests;
