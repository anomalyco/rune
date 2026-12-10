//! Per-node copied-quads cache for still text (`paint_content`), bounded in entries and bytes.
use super::*;
use crate::text::LayoutId;

/// Entries kept at most across all text nodes and paragraphs.
pub(in crate::runtime) const MAX_TEXT_QUAD_ENTRIES: usize = 4096;
/// Heap bytes all entries may hold before the least recently used go (holds more glyphs than
/// the previous 8 MiB `Instance` cap now that each cached entry is a 56 B `GlyphQuad`).
pub(in crate::runtime) const MAX_TEXT_QUAD_BYTES: usize = 4 << 20;
/// Entries kept at most across `RuntimeCore::rest()` once off-screen entries are evicted.
pub(in crate::runtime) const IDLE_TEXT_QUAD_ENTRIES: usize = 1024;
/// Live entry bytes (`TextQuads::bytes`) kept at most across `RuntimeCore::rest()` once
/// off-screen entries are evicted; `rune.runtime.text_quads` also reflects map table capacity.
pub(in crate::runtime) const IDLE_TEXT_QUAD_BYTES: usize = 1 << 20;
/// Frames an unused entry may stay before the periodic sweep drops it.
const PRUNE_FRAMES: u64 = 64;
/// Cap on a single recycled buffer pair kept in `spare`.
const MAX_SPARE_BYTES: usize = 32 << 10;

/// Compact cached rasterized glyph quad (56 B vs 128 B `Instance`). Omitted `Instance` fields
/// are constant for atlas glyphs (`radii[1..] == 0`, `border == 0`, `params[0] == 0`,
/// `params[1] == KIND_GLYPH`) or overwritten on emit (`clip`, `fade`).
#[derive(Clone, Copy)]
#[repr(C)]
pub(super) struct GlyphQuad {
    rect: [f32; 4],
    fill: [f32; 4],
    uv: [f32; 4],
    coverage: f32,
    page: u16,
    lcd: bool,
}

const _: () = assert!(size_of::<GlyphQuad>() == 56);
const _: () = assert!(size_of::<GlyphQuad>() <= 64);

impl GlyphQuad {
    #[inline]
    fn from_instance(inst: &Instance) -> Self {
        let page = inst.params[2] as u16;
        let lcd = inst.radii[0] != 0.0;
        let q = Self {
            rect: inst.rect,
            fill: inst.fill,
            uv: inst.uv,
            coverage: inst.params[3],
            page,
            lcd,
        };
        debug_assert_eq!(inst.radii.map(f32::to_bits), [lcd as u8 as f32, 0.0, 0.0, 0.0].map(f32::to_bits));
        debug_assert_eq!(inst.border.map(f32::to_bits), [0u32; 4]);
        debug_assert_eq!(inst.params[0].to_bits(), 0);
        debug_assert_eq!(inst.params[1].to_bits(), KIND_GLYPH.to_bits());
        debug_assert_eq!(inst.params[2].to_bits(), (page as f32).to_bits());
        q
    }

    #[inline]
    fn to_instance(self, dx: f32, dy: f32, clip: [f32; 4], fade: [u32; 4]) -> Instance {
        let mut rect = self.rect;
        if dx != 0.0 { rect[0] += dx; }
        if dy != 0.0 { rect[1] += dy; }
        Instance {
            rect,
            radii: [self.lcd as u8 as f32, 0.0, 0.0, 0.0],
            fill: self.fill,
            border: [0.0; 4],
            params: [0.0, KIND_GLYPH, self.page as f32, self.coverage],
            uv: self.uv,
            clip,
            fade,
        }
    }
}

type Slot = (NodeId, usize);
type SpareBufs = (Vec<GlyphQuad>, Vec<(u16, u32)>);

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
    pub(in crate::runtime) ltr_unindented: bool,
}

pub(in crate::runtime) struct CachedQuads<'a> {
    pub(super) instances: &'a [GlyphQuad],
    pub(in crate::runtime) pages: &'a [(u16, u32)],
    pub(in crate::runtime) delta: [f32; 2],
    pub(in crate::runtime) cull: [f32; 4],
}

impl CachedQuads<'_> {
    /// Appends the cached piece's visible instances translated by `self.delta` under `clip` and
    /// `packed_fade`, returning the number of emitted glyphs.
    pub(in crate::runtime) fn emit_into(
        &self,
        out: &mut Vec<Instance>,
        cycles: &mut super::keep::cycle::CyclePaint,
        clip: [f32; 4],
        packed_fade: [u32; 4],
    ) -> usize {
        let [dx, dy] = self.delta;
        let all_in = self.cull[2] + dx <= clip[2]
            && self.cull[0] + dx >= clip[0]
            && self.cull[3] + dy <= clip[3]
            && self.cull[1] + dy >= clip[1];
        if all_in {
            out.reserve(self.instances.len());
            for &q in self.instances {
                let inst = q.to_instance(dx, dy, clip, packed_fade);
                cycles.glyph([inst.rect[0], inst.rect[1], inst.rect[0] + inst.rect[2], inst.rect[1] + inst.rect[3]], true);
                out.push(inst);
            }
            return self.instances.len();
        }
        let mut emitted = 0usize;
        for &q in self.instances {
            let (x0, y0) = (q.rect[0] + dx, q.rect[1] + dy);
            let (x1, y1) = (x0 + q.rect[2], y0 + q.rect[3]);
            let clipped = y0 > clip[3] || y1 < clip[1] || x0 > clip[2] || x1 < clip[0];
            cycles.glyph([x0, y0, x1, y1], !clipped);
            if clipped {
                continue;
            }
            out.push(q.to_instance(dx, dy, clip, packed_fade));
            emitted += 1;
        }
        emitted
    }
}

struct Entry {
    layout: LayoutId,
    meta: QuadMeta,
    complete: bool,
    instances: Vec<GlyphQuad>,
    pages: Vec<(u16, u32)>,
    used: u64,
    stamp: u64,
}

fn entry_bytes(inst_cap: usize, page_cap: usize) -> usize {
    size_of::<(Slot, Entry)>()
        + inst_cap * size_of::<GlyphQuad>()
        + page_cap * size_of::<(u16, u32)>()
}

fn fill_bufs(
    instances: &mut Vec<GlyphQuad>,
    pages: &mut Vec<(u16, u32)>,
    src_instances: &[Instance],
    src_pages: &[(u16, u32)],
) -> usize {
    instances.clear();
    pages.clear();
    if instances.capacity() > src_instances.len().saturating_mul(2).max(16) {
        instances.shrink_to(src_instances.len().max(8));
    }
    if pages.capacity() > src_pages.len().saturating_mul(2).max(8) {
        pages.shrink_to(src_pages.len().max(4));
    }
    instances.extend(src_instances.iter().map(GlyphQuad::from_instance));
    pages.extend_from_slice(src_pages);
    entry_bytes(instances.capacity(), pages.capacity())
}

fn translation_delta(
    meta: &QuadMeta,
    instances: &[GlyphQuad],
    origin: [f32; 2],
    clip: [f32; 4],
    tk: f32,
    raster: f32,
) -> Option<[f32; 2]> {
    let same_x = origin[0].to_bits() == meta.origin[0].to_bits();
    let same_y = origin[1].to_bits() == meta.origin[1].to_bits();
    if same_x && same_y {
        return Some([0.0, 0.0]);
    }
    // Non-unit zoom scales glyph offsets around `origin`; empty entries match only at `meta.origin`.
    if instances.is_empty() || tk != 1.0 || raster != 1.0 {
        return None;
    }
    const MAX_COORD: f32 = 16_384.0;
    let m = meta.margin;
    let dx = if same_x {
        0.0
    } else {
        let d = origin[0] - meta.origin[0];
        if !d.is_finite()
            || d == 0.0
            || d != d.trunc()
            || meta.origin[0] + d != origin[0]
            || (origin[0] * 256.0).fract() != 0.0
            || origin[0].abs() >= MAX_COORD
            || meta.origin[0].abs() >= MAX_COORD
        {
            return None;
        }
        let safe_sign = (meta.ltr_unindented && meta.origin[0] >= meta.lead[0] && origin[0] >= meta.lead[0])
            || (meta.bounds[0] > m && meta.bounds[0] + d > m)
            || (meta.bounds[2] < -m && meta.bounds[2] + d < -m);
        if !safe_sign {
            return None;
        }
        d
    };
    let dy = if same_y {
        0.0
    } else {
        let d = origin[1] - meta.origin[1];
        if !d.is_finite()
            || d == 0.0
            || d != d.trunc()
            || meta.origin[1] + d != origin[1]
            || (origin[1] * 256.0).fract() != 0.0
            || origin[1].abs() >= MAX_COORD
            || meta.origin[1].abs() >= MAX_COORD
        {
            return None;
        }
        let safe_fast = (meta.origin[1] >= meta.lead[1] && origin[1] >= meta.lead[1])
            || (meta.bounds[1] > m && meta.bounds[1] + d > m)
            || (meta.bounds[3] < -m && meta.bounds[3] + d < -m);
        if !safe_fast {
            let crossed_visible = instances.iter().any(|q| {
                let (y0, y1) = (q.rect[1], q.rect[1] + q.rect[3]);
                y0.min(y0 + d) <= m
                    && y1.max(y1 + d) >= -m
                    && y1 + d + 1.0 >= clip[1]
                    && y0 + d - 1.0 <= clip[3]
            });
            if crossed_visible {
                return None;
            }
        }
        d
    };
    Some([dx, dy])
}

static TEXT_QUADS_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.runtime.text_quads");

#[inline]
fn spare_bytes(spare: &Option<SpareBufs>) -> usize {
    spare.as_ref().map_or(0, |(si, sp)| {
        si.capacity() * size_of::<GlyphQuad>() + sp.capacity() * size_of::<(u16, u32)>()
    })
}

/// Each still text piece's quads as it last drew them, keyed by `(NodeId, piece_index)` so a
/// changing text drops its superseded quads immediately instead of holding every recent value
/// until the 64-frame sweep. Bounded in entries and heap bytes with least-recently-used eviction.
pub(in crate::runtime) struct TextQuads {
    entries: HashMap<Slot, Entry>,
    spare: Option<SpareBufs>,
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
            bytes: 0,
            frame: 0,
            stamp: 0,
            max_entries: MAX_TEXT_QUAD_ENTRIES,
            max_bytes: MAX_TEXT_QUAD_BYTES,
            gauge: procwatch::Lease::empty(&TEXT_QUADS_GAUGE),
        }
    }

    /// Approximate O(1) retained heap bytes: live entry payloads and table slots (`self.bytes`),
    /// unused slot capacity in `entries` (excluding hashbrown bucket/control overhead), and the
    /// recycled `spare` buffer pair.
    #[inline]
    fn retained_bytes(&self) -> usize {
        let slack = self.entries.capacity().saturating_sub(self.entries.len()) * size_of::<(Slot, Entry)>();
        self.bytes + slack + spare_bytes(&self.spare)
    }

    #[inline]
    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.gauge.set(self.retained_bytes());
        }
    }

    fn stash_spare(
        spare: &mut Option<SpareBufs>,
        max_bytes: usize,
        mut instances: Vec<GlyphQuad>,
        mut pages: Vec<(u16, u32)>,
    ) {
        instances.clear();
        pages.clear();
        let cap_bytes = instances.capacity() * size_of::<GlyphQuad>() + pages.capacity() * size_of::<(u16, u32)>();
        if cap_bytes == 0 || cap_bytes > MAX_SPARE_BYTES || cap_bytes > max_bytes {
            return;
        }
        if spare_bytes(spare) < cap_bytes {
            *spare = Some((instances, pages));
        }
    }

    #[inline]
    pub(super) fn begin_frame(&mut self) {
        self.frame += 1;
        if self.frame.is_multiple_of(PRUNE_FRAMES) && !self.entries.is_empty() {
            let before = self.entries.len();
            let frame = self.frame;
            let bytes = &mut self.bytes;
            let spare = &mut self.spare;
            let max_bytes = self.max_bytes;
            self.entries.retain(|_, e| {
                let keep = frame - e.used < PRUNE_FRAMES;
                if !keep {
                    *bytes -= entry_bytes(e.instances.capacity(), e.pages.capacity());
                    Self::stash_spare(spare, max_bytes, std::mem::take(&mut e.instances), std::mem::take(&mut e.pages));
                }
                keep
            });
            if self.entries.len() != before {
                self.sync_gauge();
            }
        }
    }

    /// Returns cached quads when `(node, piece)` still holds `layout` under `key` and can
    /// translate bit-identically to `origin`. Leaves superseded entries in place on a miss so
    /// `insert` overwrites their buffers without bucket churn.
    #[allow(clippy::too_many_arguments)]
    #[inline]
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
        if self.entries.is_empty() {
            return None;
        }
        let e = self.entries.get_mut(&(node, piece))?;
        if !e.complete || e.layout != layout || e.meta.key != key {
            return None;
        }
        let delta = translation_delta(&e.meta, &e.instances, origin, clip, tk, raster)?;
        self.stamp += 1;
        e.used = self.frame;
        e.stamp = self.stamp;
        Some(CachedQuads {
            instances: &e.instances,
            pages: &e.pages,
            delta,
            cull: e.meta.cull,
        })
    }

    #[inline]
    pub(super) fn remove(&mut self, node: NodeId, piece: usize) {
        if !self.entries.is_empty()
            && let Some(old) = self.entries.remove(&(node, piece))
        {
            self.bytes -= entry_bytes(old.instances.capacity(), old.pages.capacity());
            Self::stash_spare(&mut self.spare, self.max_bytes, old.instances, old.pages);
            self.sync_gauge();
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn insert(
        &mut self,
        node: NodeId,
        piece: usize,
        layout: LayoutId,
        meta: QuadMeta,
        complete: bool,
        src_instances: &[Instance],
        src_pages: &[(u16, u32)],
    ) {
        let slot = (node, piece);
        if self.max_entries == 0 || entry_bytes(src_instances.len(), src_pages.len()) > self.max_bytes {
            self.remove(node, piece);
            return;
        }
        if let Some(e) = self.entries.get_mut(&slot) {
            self.bytes -= entry_bytes(e.instances.capacity(), e.pages.capacity());
            let cost = fill_bufs(&mut e.instances, &mut e.pages, src_instances, src_pages);
            if cost > self.max_bytes {
                if let Some(old) = self.entries.remove(&slot) {
                    Self::stash_spare(&mut self.spare, self.max_bytes, old.instances, old.pages);
                }
                self.sync_gauge();
                return;
            }
            self.stamp += 1;
            let newest = self.stamp;
            (e.layout, e.meta, e.complete, e.used, e.stamp) = (layout, meta, complete, self.frame, newest);
            self.bytes += cost;
            if self.bytes > self.max_bytes {
                self.evict(newest);
            }
            self.sync_gauge();
            return;
        }
        let (mut instances, mut pages) = self.spare.take().unwrap_or_default();
        let cost = fill_bufs(&mut instances, &mut pages, src_instances, src_pages);
        if cost > self.max_bytes {
            self.sync_gauge();
            return;
        }
        self.stamp += 1;
        let newest = self.stamp;
        self.bytes += cost;
        self.entries.insert(
            slot,
            Entry { layout, meta, complete, instances, pages, used: self.frame, stamp: newest },
        );
        if self.entries.len() > self.max_entries || self.bytes > self.max_bytes {
            self.evict(newest);
        }
        self.sync_gauge();
    }

    /// Drops every cached quad entry and spare buffer, freeing their heap storage.
    pub(in crate::runtime) fn clear(&mut self) {
        self.entries = HashMap::default();
        self.spare = None;
        self.bytes = 0;
        self.sync_gauge();
    }

    /// Drops cached quads for unkept nodes and shrinks the bucket table.
    ///
    /// During periodic soft trims (`idle_rest == false`), `keep_node` matches every live mounted
    /// node so off-screen scrolled text stays warm. At idle rest (`idle_rest == true`), `keep_node`
    /// matches only currently visible nodes, stale pieces of multi-piece nodes are dropped,
    /// per-entry buffer slack is reclaimed, and surviving entries are capped to
    /// `IDLE_TEXT_QUAD_ENTRIES` / `IDLE_TEXT_QUAD_BYTES`.
    pub(in crate::runtime) fn rest(&mut self, idle_rest: bool, keep_node: impl Fn(NodeId) -> bool) {
        self.spare = None;
        let bytes = &mut self.bytes;
        self.entries.retain(|&(id, _), e| {
            let keep = keep_node(id);
            if !keep {
                *bytes -= entry_bytes(e.instances.capacity(), e.pages.capacity());
            }
            keep
        });
        if !idle_rest {
            let cap = (self.entries.len().saturating_mul(2)).max(64);
            if self.entries.capacity() > cap {
                self.entries.shrink_to(cap);
            }
            self.sync_gauge();
            return;
        }
        if self.entries.keys().any(|&(_, piece)| piece > 0) {
            let mut newest_by_node: HashMap<NodeId, u64> = HashMap::default();
            for (&(id, _), e) in &self.entries {
                newest_by_node
                    .entry(id)
                    .and_modify(|u| *u = (*u).max(e.used))
                    .or_insert(e.used);
            }
            let bytes = &mut self.bytes;
            self.entries.retain(|&(id, _), e| {
                let keep = newest_by_node.get(&id).is_none_or(|&u| e.used == u);
                if !keep {
                    *bytes -= entry_bytes(e.instances.capacity(), e.pages.capacity());
                }
                keep
            });
        }
        for e in self.entries.values_mut() {
            if e.instances.capacity() > e.instances.len() || e.pages.capacity() > e.pages.len() {
                let before = entry_bytes(e.instances.capacity(), e.pages.capacity());
                e.instances.shrink_to_fit();
                e.pages.shrink_to_fit();
                let after = entry_bytes(e.instances.capacity(), e.pages.capacity());
                self.bytes = self.bytes - before + after;
            }
        }
        let idle_entries = self.max_entries.min(IDLE_TEXT_QUAD_ENTRIES);
        let idle_bytes = self.max_bytes.min(IDLE_TEXT_QUAD_BYTES);
        if self.entries.len() > idle_entries || self.bytes > idle_bytes {
            let mut order: Vec<(u64, Slot)> =
                self.entries.iter().map(|(&slot, e)| (e.stamp, slot)).collect();
            order.sort_unstable_by_key(|&(stamp, _)| stamp);
            for (_, slot) in order {
                if self.entries.len() <= idle_entries && self.bytes <= idle_bytes {
                    break;
                }
                if let Some(old) = self.entries.remove(&slot) {
                    self.bytes -= entry_bytes(old.instances.capacity(), old.pages.capacity());
                }
            }
        }
        if self.entries.is_empty() {
            self.entries = HashMap::default();
        } else {
            let cap = self.entries.len().max(16);
            if self.entries.capacity() > cap.saturating_mul(2) {
                self.entries.shrink_to(cap);
            }
        }
        self.sync_gauge();
    }

    fn evict(&mut self, keep_stamp: u64) {
        if self.max_entries == 0 || self.max_bytes == 0 {
            self.entries.clear();
            self.spare = None;
            self.bytes = 0;
            return;
        }
        let target_entries = (self.max_entries - self.max_entries / 4).max(1);
        let target_bytes = self.max_bytes - self.max_bytes / 4;
        let mut order: Vec<(u64, Slot)> = self.entries.iter().map(|(&slot, e)| (e.stamp, slot)).collect();
        order.sort_unstable_by_key(|&(stamp, _)| stamp);
        for (stamp, slot) in order {
            if self.entries.len() <= target_entries && self.bytes <= target_bytes {
                break;
            }
            if stamp == keep_stamp {
                continue;
            }
            if let Some(old) = self.entries.remove(&slot) {
                self.bytes -= entry_bytes(old.instances.capacity(), old.pages.capacity());
                Self::stash_spare(&mut self.spare, self.max_bytes, old.instances, old.pages);
            }
        }
    }
}

#[cfg(test)]
impl TextQuads {
    pub(in crate::runtime) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(in crate::runtime) fn bytes(&self) -> usize {
        self.bytes
    }

    pub(in crate::runtime) fn set_limits(&mut self, max_entries: usize, max_bytes: usize) {
        self.max_entries = max_entries;
        self.max_bytes = max_bytes;
        self.spare = None;
        if self.entries.len() > self.max_entries || self.bytes > self.max_bytes {
            self.evict(u64::MAX);
        }
        self.sync_gauge();
    }

    pub(super) fn gauge_bytes(&self) -> usize {
        self.gauge.bytes()
    }

    pub(super) fn instance_ptr_and_cap(&self, node: NodeId, piece: usize) -> Option<(*const GlyphQuad, usize)> {
        self.entries.get(&(node, piece)).map(|e| (e.instances.as_ptr(), e.instances.capacity()))
    }

    pub(super) fn cached_pages(&self, node: NodeId, piece: usize) -> Option<&[(u16, u32)]> {
        self.entries.get(&(node, piece)).map(|e| e.pages.as_slice())
    }
}

#[cfg(test)]
#[path = "quads_tests.rs"]
mod tests;
