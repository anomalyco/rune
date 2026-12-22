//! Per-node copied-quads cache for still text (`paint_content`), bounded in entries and bytes.
use super::*;
use crate::text::LayoutId;

mod cold;
#[doc(hidden)] pub mod evict;
#[doc(hidden)] pub mod packed;

#[doc(hidden)] pub use packed::{
    GlideKey, GlyphQuad, QuadStyle, band_pen_metrics_in_x, quantize_glide, quarter_pens_mode,
};
#[cfg(any(test, feature = "test-helpers"))]
#[allow(unused_imports)]
use packed::{
    MAX_EXTRA_STYLES, band_pen_metrics, valid_axis_delta_for_test, x_half_dist_for_test,
    y_half_dist_for_test,
};
use packed::{StyleMap, translation_delta};

/// Sentinel `Entry::window` marking a full-band entry valid for any clip rectangle.
#[doc(hidden)] pub const UNWINDOWED_CLIP: [f32; 4] = [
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
#[doc(hidden)] pub const MAX_TEXT_QUAD_ENTRIES: usize = 4096;
/// Heap bytes all entries may hold before LRU eviction (at 24 B per `GlyphQuad`, 2 MiB holds
/// ~17% more glyphs than the previous 4 MiB cap at 56 B).
#[doc(hidden)] pub const MAX_TEXT_QUAD_BYTES: usize = 2 << 20;
/// Active `TrimUnused` soft byte target: unseen offscreen entries LRU-evict down to this cap
/// while currently visible/seen entries stay warm.
#[doc(hidden)] pub const ACTIVE_SOFT_TEXT_QUAD_BYTES: usize = 1 << 20;
/// Entries kept at most across `RuntimeCore::rest()` once off-screen entries are evicted.
#[doc(hidden)] pub const IDLE_TEXT_QUAD_ENTRIES: usize = 1024;
/// Live entry bytes (`TextQuads::bytes`) kept at most across `RuntimeCore::rest()` once
/// off-screen entries are evicted; `rune.runtime.text_quads` also reflects map table capacity.
#[doc(hidden)] pub const IDLE_TEXT_QUAD_BYTES: usize = 512 << 10;
const PRUNE_FRAMES: u64 = 64;
#[doc(hidden)] pub const ACTIVE_STALE_PIECE_FRAMES: u64 = 16;
#[doc(hidden)] pub const MAX_SPARE_SLOTS: usize = 32;
const MAX_SPARE_ENTRY_BYTES: usize = 32 << 10;
#[doc(hidden)] pub const MAX_SPARE_POOL_BYTES: usize = 256 << 10;
/// Transient same-frame donor slots holding entries displaced from multi-paragraph slots so
/// forward piece shifts (`[A, B] -> [X, A, B]`) reuse `A` and `B` within the same paint pass.
const MAX_DISPLACED_DONORS: usize = 4;
const MAX_DISPLACED_BYTES: usize = 64 << 10;
/// Hashbrown 64-bucket capacity (`7/8 * 64 = 56`), avoiding no-op `shrink_to` churn.
const MAX_ACTIVE_STYLE_MAP_CAP: usize = 56;
const MAX_ACTIVE_COLOR_SCRATCH_CAP: usize = 64;
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[doc(hidden)] pub struct Slot {
    #[doc(hidden)] pub node: NodeId,
    #[doc(hidden)] pub piece: u32,
    #[doc(hidden)] pub phase: u8,
}

const _: () = assert!(size_of::<Slot>() == 16);

impl Slot {
    #[inline]
    #[doc(hidden)] pub fn new(node: NodeId, piece: usize, phase: u8) -> Option<Self> {
        u32::try_from(piece).ok().map(|piece| Self { node, piece, phase })
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn rest(node: NodeId, piece: usize) -> Self {
        Self { node, piece: piece as u32, phase: 0 }
    }
}

#[derive(Default)]
struct SpareBufs {
    #[doc(hidden)] pub instances: Vec<GlyphQuad>,
    #[doc(hidden)] pub pages: Vec<(u16, u32)>,
    page_gens: Vec<u64>,
    #[doc(hidden)] pub extra_styles: Vec<QuadStyle>,
    #[doc(hidden)] pub extra_uvs: Vec<[f32; 4]>,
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
#[doc(hidden)] pub struct QuadMeta {
    #[doc(hidden)] pub key: u64,
    #[doc(hidden)] pub origin: [f32; 2],
    /// `[min_x1, min_y1, max_x0, max_y0]` across `instances`, for exact `O(1)` unclipped checks.
    #[doc(hidden)] pub cull: [f32; 4],
    /// `[min_x0, min_y0, max_x1, max_y1]` across `instances`, for zero-crossing checks.
    #[doc(hidden)] pub bounds: [f32; 4],
    /// Conservative glyph-bearing window `(2.0 * em * s + 4.0).max(16.0)` around `0.0`.
    #[doc(hidden)] pub margin: f32,
    /// Minimum `[x, y]` origin needed to keep every glyph pen in `band` non-negative.
    #[doc(hidden)] pub lead: [f32; 2],
    /// Minimum `[x, y]` device-pixel clearance across every emitted line/glyph from a subpixel or
    /// half-integer rounding boundary (net of `old` ULP error); `0.0` fails closed to the exact
    /// dyadic translation check.
    #[doc(hidden)] pub min_half_dist: [f32; 2],
    /// Whether every emitted pen on `[x, y]` sits strictly on the `1/256` dyadic grid.
    #[doc(hidden)] pub dyadic_pens: [bool; 2],
    #[doc(hidden)] pub ltr_unindented: bool,
}

#[doc(hidden)] pub struct CachedQuads<'a> {
    #[doc(hidden)] pub instances: &'a [GlyphQuad],
    #[doc(hidden)] pub base_style: QuadStyle,
    #[doc(hidden)] pub extra_styles: &'a [QuadStyle],
    #[doc(hidden)] pub extra_uvs: &'a [[f32; 4]],
    #[doc(hidden)] pub pages: &'a [(u16, u32)],
    #[doc(hidden)] pub delta: [f32; 2],
    #[doc(hidden)] pub cull: [f32; 4],
}

#[doc(hidden)] pub struct Entry {
    #[doc(hidden)] pub layout: LayoutId,
    #[doc(hidden)] pub meta: QuadMeta,
    /// Clip window at `meta.origin` this entry certifies (`UNWINDOWED_CLIP` for full-band entries).
    window: [f32; 4],
    #[doc(hidden)] pub base_style: QuadStyle,
    complete: bool,
    #[doc(hidden)] pub carry: [i8; 2],
    #[doc(hidden)] pub instances: Vec<GlyphQuad>,
    #[doc(hidden)] pub pages: Vec<(u16, u32)>,
    page_gens: Vec<u64>,
    #[doc(hidden)] pub extra_styles: Vec<QuadStyle>,
    #[doc(hidden)] pub extra_uvs: Vec<[f32; 4]>,
    used: u64,
    #[doc(hidden)] pub stamp: u64,
}

#[doc(hidden)] pub fn entry_bytes(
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

impl Entry {
    #[inline]
    fn is_windowed(&self) -> bool {
        is_windowed_clip(self.window)
    }

    #[inline]
    #[doc(hidden)] pub fn heap_bytes(&self) -> usize {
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

#[doc(hidden)] pub static TEXT_QUADS_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.runtime.text_quads");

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
#[doc(hidden)] pub struct TextQuads {
    #[doc(hidden)] pub entries: HashMap<Slot, Entry>,
    by_layout: HashMap<(LayoutId, u8), Slot>,
    displaced: std::collections::VecDeque<(u8, Entry)>,
    displaced_bytes: usize,
    spare_pool: Vec<SpareBufs>,
    #[doc(hidden)] pub spare_pool_bytes: usize,
    style_map_scratch: StyleMap,
    piece_color_scratch: Vec<crate::text::ColorSpan>,
    /// Reusable scratch map for multi-piece / glided eviction in `trim_pass` so repeat `rest()`
    /// calls allocate zero temporary maps.
    newest_scratch: HashMap<NodeId, u64>,
    /// Reusable scratch buffer for LRU eviction ordering in `evict_lru_to`.
    pub(super) evict_order_scratch: Vec<(u64, Slot)>,
    uncacheable_whole: Vec<LayoutId>,
    uncacheable_whole_next: usize,
    glide_entries: usize,
    #[doc(hidden)] pub bytes: usize,
    #[doc(hidden)] pub frame: u64,
    #[doc(hidden)] pub stamp: u64,
    max_entries: usize,
    max_bytes: usize,
    gauge: procwatch::Lease,
}

impl TextQuads {
    #[inline]
    #[doc(hidden)] pub fn new() -> Self {
        Self {
            entries: HashMap::default(),
            by_layout: HashMap::default(),
            displaced: std::collections::VecDeque::new(),
            displaced_bytes: 0,
            spare_pool: Vec::new(),
            spare_pool_bytes: 0,
            style_map_scratch: HashMap::default(),
            piece_color_scratch: Vec::new(),
            newest_scratch: HashMap::default(),
            evict_order_scratch: Vec::new(),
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
    #[doc(hidden)] pub fn is_enabled(&self) -> bool {
        self.max_entries > 0 && self.max_bytes > 0
    }

    /// Whether an entry holding `instance_count` quads can fit within `max_entries` and `max_bytes`.
    #[inline]
    #[doc(hidden)] pub fn can_admit_instances(&self, instance_count: usize) -> bool {
        let min_pages = usize::from(instance_count > 0);
        self.max_entries > 0
            && instance_count <= self.max_bytes / size_of::<GlyphQuad>()
            && entry_bytes(instance_count, min_pages, min_pages, 0, 0) <= self.max_bytes
    }

    /// Whether `layout` previously proved uncacheable or incomplete under whole-piece expansion.
    #[inline]
    #[doc(hidden)] pub fn is_whole_uncacheable(&self, layout: LayoutId) -> bool {
        self.uncacheable_whole.contains(&layout)
    }

    /// Records `layout` in a bounded ring so subsequent frames stay on `vis_lines` for it.
    #[doc(hidden)] pub fn mark_whole_uncacheable(&mut self, layout: LayoutId) {
        self.mark_whole_uncacheable_cold(layout);
    }

    #[inline]
    #[doc(hidden)] pub fn piece_color_scratch(&self) -> &[crate::text::ColorSpan] {
        &self.piece_color_scratch
    }

    #[inline]
    #[doc(hidden)] pub fn piece_color_scratch_cap(&self) -> usize {
        self.piece_color_scratch.capacity()
    }

    #[inline]
    #[doc(hidden)] pub fn piece_color_scratch_mut(&mut self) -> &mut Vec<crate::text::ColorSpan> {
        &mut self.piece_color_scratch
    }

    #[inline]
    #[doc(hidden)] pub fn note_piece_color_scratch_cap(&mut self, cap_before: usize) {
        if self.piece_color_scratch.capacity() != cap_before {
            self.sync_gauge();
        }
    }

    #[inline]
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        self.retained_bytes_cold()
    }

    #[inline]
    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.sync_gauge_cold();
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
    #[doc(hidden)] pub fn get_primary_glided_with_pages(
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
    #[doc(hidden)] pub fn get_fallback_glided_with_pages(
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
        let probe = cold::LookupProbe {
            glide, layout, key, origin, clip, tk, raster, current_page_gens, cycles_open,
        };
        self.get_fallback_cold(slot, &probe)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn get_glided_with_pages(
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
    #[doc(hidden)] pub fn remove_glided(&mut self, node: NodeId, piece: usize, glide: GlideKey) {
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
    #[doc(hidden)] pub fn remove(&mut self, node: NodeId, piece: usize) {
        if self.entries.is_empty() {
            return;
        }
        let Some(piece) = u32::try_from(piece).ok() else {
            return;
        };
        let mut removed = self.remove_slot(Slot { node, piece, phase: 0 });
        if self.glide_entries > 0 {
            removed |= self.remove_glided_phases(node, piece);
        }
        if removed {
            self.sync_gauge();
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn insert_glided_with_pages(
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
        let spec = cold::InsertSpec { layout, meta, window, complete, carry: glide.carry };
        let data = cold::InsertSrc { src, src_pages, current_page_gens };
        self.insert_glided_cold(slot, spec, data);
    }

}

#[cfg(any(test, feature = "test-helpers"))]
impl TextQuads {
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn get_glided(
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
    #[doc(hidden)] pub fn insert_glided(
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
    #[doc(hidden)] pub fn get(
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
    #[doc(hidden)] pub fn insert(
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
    #[doc(hidden)] pub fn len(&self) -> usize {
        self.entries.len()
    }
    #[doc(hidden)] pub fn glide_len(&self) -> usize {
        self.glide_entries
    }
    #[doc(hidden)] pub fn bytes(&self) -> usize {
        self.bytes
    }
    #[doc(hidden)] pub fn gauge_bytes(&self) -> usize {
        self.gauge.bytes()
    }
    #[doc(hidden)] pub fn set_limits(&mut self, max_entries: usize, max_bytes: usize) {
        (self.max_entries, self.max_bytes) = (max_entries, max_bytes);
        self.clear_displaced();
        self.clear_spare_pool();
        if self.entries.len() > self.max_entries || self.bytes > self.max_bytes {
            self.evict(u64::MAX);
        }
        self.sync_gauge();
    }
    #[doc(hidden)] pub fn spare_pool_len(&self) -> usize {
        self.spare_pool.len()
    }
    #[doc(hidden)] pub fn spare_pool_bytes(&self) -> usize {
        self.spare_pool_bytes
    }
    #[doc(hidden)] pub fn instance_ptr_and_cap(
        &self,
        n: NodeId,
        p: usize,
    ) -> Option<(*const GlyphQuad, usize)> {
        let e = self.entries.get(&Slot::new(n, p, 0)?)?;
        Some((e.instances.as_ptr(), e.instances.capacity()))
    }
    #[doc(hidden)] pub fn extra_ptrs_and_caps(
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
    #[doc(hidden)] pub fn scratch_caps(&self) -> (usize, usize) {
        (
            self.style_map_scratch.capacity(),
            self.piece_color_scratch.capacity(),
        )
    }
    #[doc(hidden)] pub fn cached_pages(&self, n: NodeId, p: usize) -> Option<&[(u16, u32)]> {
        self.entries.get(&Slot::new(n, p, 0)?).map(|e| e.pages.as_slice())
    }
}
