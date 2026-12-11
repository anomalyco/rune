//! Per-node copied-quads cache for still text (`paint_content`), bounded in entries and bytes.
use super::*;
use crate::text::LayoutId;

mod packed;

pub(super) use packed::{
    GlideKey, GlyphQuad, QuadStyle, band_pen_metrics, quantize_glide, quarter_pens_mode,
};
#[cfg(test)]
use packed::{
    MAX_EXTRA_STYLES, valid_axis_delta_for_test, x_half_dist_for_test, y_half_dist_for_test,
};
use packed::{GLIDE_PHASE_SLOTS, StyleMap, fill_bufs, translation_delta};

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
const MAX_SPARE_BYTES: usize = 32 << 10;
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
    extra_styles: Vec<QuadStyle>,
    extra_uvs: Vec<[f32; 4]>,
}

impl SpareBufs {
    #[inline]
    fn cap_bytes(&self) -> usize {
        self.instances.capacity() * size_of::<GlyphQuad>()
            + self.pages.capacity() * size_of::<(u16, u32)>()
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
    base_style: QuadStyle,
    complete: bool,
    carry: [i8; 2],
    instances: Vec<GlyphQuad>,
    pages: Vec<(u16, u32)>,
    extra_styles: Vec<QuadStyle>,
    extra_uvs: Vec<[f32; 4]>,
    used: u64,
    stamp: u64,
}

fn entry_bytes(inst_cap: usize, page_cap: usize, style_cap: usize, uv_cap: usize) -> usize {
    size_of::<(Slot, Entry)>()
        + inst_cap * size_of::<GlyphQuad>()
        + page_cap * size_of::<(u16, u32)>()
        + style_cap * size_of::<QuadStyle>()
        + uv_cap * size_of::<[f32; 4]>()
}

impl Entry {
    #[inline]
    fn heap_bytes(&self) -> usize {
        entry_bytes(
            self.instances.capacity(),
            self.pages.capacity(),
            self.extra_styles.capacity(),
            self.extra_uvs.capacity(),
        )
    }

    #[inline]
    fn take_bufs(&mut self) -> SpareBufs {
        SpareBufs {
            instances: std::mem::take(&mut self.instances),
            pages: std::mem::take(&mut self.pages),
            extra_styles: std::mem::take(&mut self.extra_styles),
            extra_uvs: std::mem::take(&mut self.extra_uvs),
        }
    }

    #[inline]
    fn into_bufs(self) -> SpareBufs {
        SpareBufs {
            instances: self.instances,
            pages: self.pages,
            extra_styles: self.extra_styles,
            extra_uvs: self.extra_uvs,
        }
    }
}

static TEXT_QUADS_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.runtime.text_quads");

#[inline]
fn spare_bytes(spare: &Option<SpareBufs>) -> usize {
    spare.as_ref().map_or(0, SpareBufs::cap_bytes)
}

/// Each still text piece's quads as it last drew them, keyed by `(NodeId, piece_index)` so a
/// changing text drops its superseded quads immediately instead of holding every recent value
/// until the 64-frame sweep. Bounded in entries and heap bytes with least-recently-used eviction.
pub(in crate::runtime) struct TextQuads {
    entries: HashMap<Slot, Entry>,
    spare: Option<SpareBufs>,
    style_map_scratch: StyleMap,
    piece_color_scratch: Vec<crate::text::ColorSpan>,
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
            spare: None,
            style_map_scratch: HashMap::default(),
            piece_color_scratch: Vec::new(),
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
        let style_map_bytes = self
            .style_map_scratch
            .capacity()
            .saturating_mul(size_of::<(([u32; 4], u32), u16)>() + 1);
        let color_scratch_bytes = self
            .piece_color_scratch
            .capacity()
            .saturating_mul(size_of::<crate::text::ColorSpan>());
        let uncacheable_bytes = self
            .uncacheable_whole
            .capacity()
            .saturating_mul(size_of::<LayoutId>());
        self.bytes
            + cap_slack * size_of::<(Slot, Entry)>()
            + spare_bytes(&self.spare)
            + style_map_bytes
            + color_scratch_bytes
            + uncacheable_bytes
    }

    #[inline]
    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.gauge.set(self.retained_bytes());
        }
    }

    fn stash_spare(spare: &mut Option<SpareBufs>, max_bytes: usize, mut bufs: SpareBufs) {
        bufs.instances.clear();
        bufs.pages.clear();
        bufs.extra_styles.clear();
        bufs.extra_uvs.clear();
        let cap = bufs.cap_bytes();
        if cap > 0 && cap <= MAX_SPARE_BYTES && cap <= max_bytes && spare_bytes(spare) < cap {
            *spare = Some(bufs);
        }
    }

    fn retain_entries(&mut self, mut keep: impl FnMut(Slot, &Entry) -> bool) {
        let (bytes, glide_entries) = (&mut self.bytes, &mut self.glide_entries);
        self.entries.retain(|&slot, e| {
            let k = keep(slot, e);
            if !k {
                *bytes -= e.heap_bytes();
                if slot.phase != 0 {
                    *glide_entries -= 1;
                }
            }
            k
        });
    }

    fn evict_lru_to(
        &mut self,
        max_entries: usize,
        max_bytes: usize,
        keep_stamp: u64,
        stash: bool,
        eligible: impl Fn(Slot, &Entry) -> bool,
    ) {
        if self.entries.len() <= max_entries && self.bytes <= max_bytes {
            return;
        }
        let mut order: Vec<(u64, Slot)> = self
            .entries
            .iter()
            .filter(|&(&slot, e)| eligible(slot, e))
            .map(|(&slot, e)| (e.stamp, slot))
            .collect();
        order.sort_unstable_by_key(|&(stamp, _)| stamp);
        for (stamp, slot) in order {
            if self.entries.len() <= max_entries && self.bytes <= max_bytes {
                break;
            }
            if stamp != keep_stamp
                && let Some(old) = self.entries.remove(&slot)
            {
                self.bytes -= old.heap_bytes();
                if slot.phase != 0 {
                    self.glide_entries -= 1;
                }
                if stash {
                    Self::stash_spare(&mut self.spare, self.max_bytes, old.into_bufs());
                }
            }
        }
    }

    #[inline]
    pub(super) fn begin_frame(&mut self) {
        self.frame += 1;
        if !self.frame.is_multiple_of(PRUNE_FRAMES) || self.entries.is_empty() {
            return;
        }
        let before = self.entries.len();
        let (frame, bytes, glide_entries) = (self.frame, &mut self.bytes, &mut self.glide_entries);
        let (spare, max_b) = (&mut self.spare, self.max_bytes);
        self.entries.retain(|slot, e| {
            let keep = frame - e.used < PRUNE_FRAMES;
            if !keep {
                *bytes -= e.heap_bytes();
                if slot.phase != 0 {
                    *glide_entries -= 1;
                }
                Self::stash_spare(spare, max_b, e.take_bufs());
            }
            keep
        });
        if self.entries.len() != before {
            self.sync_gauge();
        }
    }

    /// Returns cached quads when `(node, piece, glide.phase)` still holds `layout` under `key`
    /// and can translate bit-identically to `(origin, glide.carry)`. Leaves superseded entries in
    /// place on a miss so `insert_glided` overwrites their buffers without bucket churn.
    #[allow(clippy::too_many_arguments)]
    #[inline]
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
        if self.entries.is_empty() {
            return None;
        }
        let slot = Slot::new(node, piece, glide.phase)?;
        let e = self.entries.get_mut(&slot)?;
        if !e.complete || e.layout != layout || e.meta.key != key {
            return None;
        }
        let delta = translation_delta(
            &e.meta,
            e.carry,
            &e.instances,
            origin,
            glide.carry,
            clip,
            tk,
            raster,
        )?;
        self.stamp += 1;
        (e.used, e.stamp) = (self.frame, self.stamp);
        Some(CachedQuads {
            instances: &e.instances,
            base_style: e.base_style,
            extra_styles: &e.extra_styles,
            extra_uvs: &e.extra_uvs,
            pages: &e.pages,
            delta,
            cull: e.meta.cull,
        })
    }

    #[inline]
    fn remove_slot(&mut self, slot: Slot) -> bool {
        if let Some(old) = self.entries.remove(&slot) {
            self.bytes -= old.heap_bytes();
            if slot.phase != 0 {
                self.glide_entries -= 1;
            }
            Self::stash_spare(&mut self.spare, self.max_bytes, old.into_bufs());
            true
        } else {
            false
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
        let Some(slot) = Slot::new(node, piece, glide.phase) else {
            return;
        };
        if self.max_entries == 0 || entry_bytes(src.len(), src_pages.len(), 0, 0) > self.max_bytes {
            if self.remove_slot(slot) {
                self.sync_gauge();
            }
            return;
        }
        let newest = if let Some(e) = self.entries.get_mut(&slot) {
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
            let cost = filled.map_or(usize::MAX, |_| e.heap_bytes());
            let Some(base) = filled.filter(|_| cost <= self.max_bytes) else {
                if let Some(old) = self.entries.remove(&slot) {
                    if slot.phase != 0 {
                        self.glide_entries -= 1;
                    }
                    Self::stash_spare(&mut self.spare, self.max_bytes, old.into_bufs());
                }
                self.sync_gauge();
                return;
            };
            self.stamp += 1;
            let s = self.stamp;
            (e.layout, e.meta, e.base_style, e.complete, e.carry, e.used, e.stamp) =
                (layout, meta, base, complete, glide.carry, self.frame, s);
            self.bytes += cost;
            s
        } else {
            let mut bufs = self.spare.take().unwrap_or_default();
            let Some(base) = fill_bufs(
                &mut bufs.instances,
                &mut bufs.pages,
                &mut bufs.extra_styles,
                &mut bufs.extra_uvs,
                &mut self.style_map_scratch,
                src,
                src_pages,
            ) else {
                Self::stash_spare(&mut self.spare, self.max_bytes, bufs);
                self.sync_gauge();
                return;
            };
            let cost = entry_bytes(
                bufs.instances.capacity(),
                bufs.pages.capacity(),
                bufs.extra_styles.capacity(),
                bufs.extra_uvs.capacity(),
            );
            if cost > self.max_bytes {
                Self::stash_spare(&mut self.spare, self.max_bytes, bufs);
                self.sync_gauge();
                return;
            }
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
                    base_style: base,
                    complete,
                    carry: glide.carry,
                    instances: bufs.instances,
                    pages: bufs.pages,
                    extra_styles: bufs.extra_styles,
                    extra_uvs: bufs.extra_uvs,
                    used: self.frame,
                    stamp: self.stamp,
                },
            );
            self.stamp
        };
        if self.entries.len() > self.max_entries || self.bytes > self.max_bytes {
            self.evict(newest);
        }
        self.sync_gauge();
    }

    /// Drops every cached quad entry, spare buffer, and scratch table, freeing their heap storage.
    pub(in crate::runtime) fn clear(&mut self) {
        self.entries = HashMap::default();
        self.spare = None;
        self.style_map_scratch = HashMap::default();
        self.piece_color_scratch = Vec::new();
        self.uncacheable_whole = Vec::new();
        self.uncacheable_whole_next = 0;
        self.glide_entries = 0;
        self.bytes = 0;
        self.sync_gauge();
    }

    /// Active soft trim (`TrimUnused`): drops unmounted nodes and spare buffers, drops stale
    /// secondary/superseded multi-piece entries not used recently, shrinks per-entry `Vec` slack
    /// over 25%, and LRU-evicts unseen offscreen entries (`!is_seen(id)`) down to
    /// `ACTIVE_SOFT_TEXT_QUAD_BYTES` while keeping currently visible/seen entries warm.
    pub(in crate::runtime) fn trim_unused(
        &mut self,
        is_mounted: impl Fn(NodeId) -> bool,
        is_seen: impl Fn(NodeId) -> bool,
    ) {
        self.trim_pass(false, is_mounted, is_seen);
    }

    /// Drops cached quads for unkept nodes and shrinks the bucket table. When `idle_rest == false`,
    /// runs an active soft trim treating every `keep_node` match as mounted and seen.
    pub(in crate::runtime) fn rest(&mut self, idle_rest: bool, keep_node: impl Fn(NodeId) -> bool) {
        self.trim_pass(idle_rest, &keep_node, &keep_node);
    }

    fn trim_pass(
        &mut self,
        idle: bool,
        keep_node: impl Fn(NodeId) -> bool,
        is_seen: impl Fn(NodeId) -> bool,
    ) {
        self.spare = None;
        self.style_map_scratch.clear();
        self.piece_color_scratch.clear();
        if idle {
            self.style_map_scratch = HashMap::default();
            self.piece_color_scratch = Vec::new();
            self.uncacheable_whole = Vec::new();
            self.uncacheable_whole_next = 0;
        } else {
            if self.style_map_scratch.capacity() > MAX_ACTIVE_STYLE_MAP_CAP {
                self.style_map_scratch.shrink_to(MAX_ACTIVE_STYLE_MAP_CAP);
            }
            if self.piece_color_scratch.capacity() > MAX_ACTIVE_COLOR_SCRATCH_CAP {
                self.piece_color_scratch
                    .shrink_to(MAX_ACTIVE_COLOR_SCRATCH_CAP);
            }
        }
        self.retain_entries(|s, _| keep_node(s.node));
        if self.glide_entries > 0 || self.entries.keys().any(|s| s.piece > 0) {
            let mut newest: HashMap<NodeId, u64> = HashMap::default();
            for (s, e) in &self.entries {
                let u = newest.entry(s.node).or_insert(e.used);
                *u = (*u).max(e.used);
            }
            let frame = self.frame;
            self.retain_entries(|s, e| {
                let superseded = newest.get(&s.node).is_some_and(|&u| e.used < u);
                if idle {
                    !superseded && s.phase == 0
                } else {
                    let stale = frame.saturating_sub(e.used) >= ACTIVE_STALE_PIECE_FRAMES;
                    !(stale && (superseded || ((s.piece > 0 || s.phase > 0) && !is_seen(s.node))))
                }
            });
        }
        let shrink =
            |len: usize, cap: usize| cap > len && (idle || (cap - len).saturating_mul(4) > cap);
        for e in self.entries.values_mut() {
            let before = e.heap_bytes();
            if shrink(e.instances.len(), e.instances.capacity()) {
                e.instances.shrink_to_fit();
            }
            if shrink(e.pages.len(), e.pages.capacity()) {
                e.pages.shrink_to_fit();
            }
            if shrink(e.extra_styles.len(), e.extra_styles.capacity()) {
                e.extra_styles.shrink_to_fit();
            }
            if shrink(e.extra_uvs.len(), e.extra_uvs.capacity()) {
                e.extra_uvs.shrink_to_fit();
            }
            self.bytes = self.bytes - before + e.heap_bytes();
        }
        let max_e = if idle {
            self.max_entries.min(IDLE_TEXT_QUAD_ENTRIES)
        } else {
            usize::MAX
        };
        let cap_b = self.max_bytes.min(if idle {
            IDLE_TEXT_QUAD_BYTES
        } else {
            ACTIVE_SOFT_TEXT_QUAD_BYTES
        });
        self.evict_lru_to(max_e, cap_b, u64::MAX, false, |s, _| {
            idle || !is_seen(s.node)
        });
        let len = self.entries.len();
        if len == 0 {
            self.entries = HashMap::default();
            self.style_map_scratch = HashMap::default();
            self.piece_color_scratch = Vec::new();
            self.uncacheable_whole = Vec::new();
            self.uncacheable_whole_next = 0;
        } else {
            let cap = if idle {
                len.max(16)
            } else {
                len.saturating_mul(2).max(64)
            };
            let lim = if idle { cap.saturating_mul(2) } else { cap };
            if self.entries.capacity() > lim {
                self.entries.shrink_to(cap);
            }
        }
        self.sync_gauge();
    }

    fn evict(&mut self, keep_stamp: u64) {
        if self.max_entries == 0 || self.max_bytes == 0 {
            self.entries.clear();
            self.spare = None;
            self.style_map_scratch.clear();
            self.piece_color_scratch.clear();
            self.uncacheable_whole.clear();
            self.uncacheable_whole_next = 0;
            self.glide_entries = 0;
            self.bytes = 0;
            return;
        }
        let max_e = (self.max_entries - self.max_entries / 4).max(1);
        let max_b = self.max_bytes - self.max_bytes / 4;
        self.evict_lru_to(max_e, max_b, keep_stamp, true, |_, _| true);
    }
}

#[cfg(test)]
impl TextQuads {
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
        (self.max_entries, self.max_bytes, self.spare) = (max_entries, max_bytes, None);
        if self.entries.len() > self.max_entries || self.bytes > self.max_bytes {
            self.evict(u64::MAX);
        }
        self.sync_gauge();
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
