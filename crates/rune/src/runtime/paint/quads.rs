//! Per-node copied-quads cache for still text (`paint_content`), bounded in entries and bytes.
use super::*;
use crate::text::LayoutId;

mod packed;

#[cfg(test)]
use packed::MAX_EXTRA_STYLES;
pub(super) use packed::{GlyphQuad, QuadStyle};
use packed::{fill_bufs, translation_delta};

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
    instances: Vec<GlyphQuad>,
    pages: Vec<(u16, u32)>,
    extra_styles: Box<[QuadStyle]>,
    extra_uvs: Box<[[f32; 4]]>,
    used: u64,
    stamp: u64,
}

fn entry_bytes(inst_cap: usize, page_cap: usize, styles: usize, uvs: usize) -> usize {
    size_of::<(Slot, Entry)>()
        + inst_cap * size_of::<GlyphQuad>()
        + page_cap * size_of::<(u16, u32)>()
        + styles * size_of::<QuadStyle>()
        + uvs * size_of::<[f32; 4]>()
}

impl Entry {
    #[inline]
    fn heap_bytes(&self) -> usize {
        let (ic, pc) = (self.instances.capacity(), self.pages.capacity());
        entry_bytes(ic, pc, self.extra_styles.len(), self.extra_uvs.len())
    }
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

    #[inline]
    fn retained_bytes(&self) -> usize {
        let cap_slack = self.entries.capacity().saturating_sub(self.entries.len());
        self.bytes + cap_slack * size_of::<(Slot, Entry)>() + spare_bytes(&self.spare)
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
        mut insts: Vec<GlyphQuad>,
        mut pages: Vec<(u16, u32)>,
    ) {
        insts.clear();
        pages.clear();
        let cap =
            insts.capacity() * size_of::<GlyphQuad>() + pages.capacity() * size_of::<(u16, u32)>();
        if cap > 0 && cap <= MAX_SPARE_BYTES && cap <= max_bytes && spare_bytes(spare) < cap {
            *spare = Some((insts, pages));
        }
    }

    fn retain_entries(&mut self, mut keep: impl FnMut(Slot, &Entry) -> bool) {
        let bytes = &mut self.bytes;
        self.entries.retain(|&slot, e| {
            let k = keep(slot, e);
            if !k {
                *bytes -= e.heap_bytes();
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
                if stash {
                    Self::stash_spare(&mut self.spare, self.max_bytes, old.instances, old.pages);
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
        let (frame, bytes) = (self.frame, &mut self.bytes);
        let (spare, max_b) = (&mut self.spare, self.max_bytes);
        self.entries.retain(|_, e| {
            let keep = frame - e.used < PRUNE_FRAMES;
            if !keep {
                *bytes -= e.heap_bytes();
                let i = std::mem::take(&mut e.instances);
                let p = std::mem::take(&mut e.pages);
                Self::stash_spare(spare, max_b, i, p);
            }
            keep
        });
        if self.entries.len() != before {
            self.sync_gauge();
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
    pub(super) fn remove(&mut self, node: NodeId, piece: usize) {
        if !self.entries.is_empty()
            && let Some(old) = self.entries.remove(&(node, piece))
        {
            self.bytes -= old.heap_bytes();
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
        src: &[Instance],
        src_pages: &[(u16, u32)],
    ) {
        let slot = (node, piece);
        if self.max_entries == 0 || entry_bytes(src.len(), src_pages.len(), 0, 0) > self.max_bytes {
            self.remove(node, piece);
            return;
        }
        let newest = if let Some(e) = self.entries.get_mut(&slot) {
            self.bytes -= e.heap_bytes();
            let filled = fill_bufs(&mut e.instances, &mut e.pages, src, src_pages);
            let cost = filled.as_ref().map_or(usize::MAX, |(_, s, u)| {
                entry_bytes(e.instances.capacity(), e.pages.capacity(), s.len(), u.len())
            });
            let Some((base, styles, uvs)) = filled.filter(|_| cost <= self.max_bytes) else {
                if let Some(old) = self.entries.remove(&slot) {
                    Self::stash_spare(&mut self.spare, self.max_bytes, old.instances, old.pages);
                }
                self.sync_gauge();
                return;
            };
            self.stamp += 1;
            let s = self.stamp;
            (e.layout, e.meta, e.complete, e.used, e.stamp) =
                (layout, meta, complete, self.frame, s);
            (e.base_style, e.extra_styles, e.extra_uvs) = (base, styles, uvs);
            self.bytes += cost;
            s
        } else {
            let (mut insts, mut pages) = self.spare.take().unwrap_or_default();
            let Some((base, styles, uvs)) = fill_bufs(&mut insts, &mut pages, src, src_pages)
            else {
                Self::stash_spare(&mut self.spare, self.max_bytes, insts, pages);
                self.sync_gauge();
                return;
            };
            let cost = entry_bytes(insts.capacity(), pages.capacity(), styles.len(), uvs.len());
            if cost > self.max_bytes {
                self.sync_gauge();
                return;
            }
            self.stamp += 1;
            self.bytes += cost;
            self.entries.insert(
                slot,
                Entry {
                    layout,
                    meta,
                    base_style: base,
                    complete,
                    instances: insts,
                    pages,
                    extra_styles: styles,
                    extra_uvs: uvs,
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

    /// Drops every cached quad entry and spare buffer, freeing their heap storage.
    pub(in crate::runtime) fn clear(&mut self) {
        (self.entries, self.spare, self.bytes) = (HashMap::default(), None, 0);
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
        self.retain_entries(|(id, _), _| keep_node(id));
        if self.entries.keys().any(|&(_, piece)| piece > 0) {
            let mut newest: HashMap<NodeId, u64> = HashMap::default();
            for (&(id, _), e) in &self.entries {
                let u = newest.entry(id).or_insert(e.used);
                *u = (*u).max(e.used);
            }
            let frame = self.frame;
            self.retain_entries(|(id, piece), e| {
                let superseded = newest.get(&id).is_some_and(|&u| e.used < u);
                if idle {
                    !superseded
                } else {
                    let stale = frame.saturating_sub(e.used) >= ACTIVE_STALE_PIECE_FRAMES;
                    !(stale && (superseded || (piece > 0 && !is_seen(id))))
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
        self.evict_lru_to(max_e, cap_b, u64::MAX, false, |(id, _), _| {
            idle || !is_seen(id)
        });
        let len = self.entries.len();
        if len == 0 {
            self.entries = HashMap::default();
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
            (self.spare, self.bytes) = (None, 0);
            return;
        }
        let max_e = (self.max_entries - self.max_entries / 4).max(1);
        let max_b = self.max_bytes - self.max_bytes / 4;
        self.evict_lru_to(max_e, max_b, keep_stamp, true, |_, _| true);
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
        let e = self.entries.get(&(n, p))?;
        Some((e.instances.as_ptr(), e.instances.capacity()))
    }
    pub(super) fn cached_pages(&self, n: NodeId, p: usize) -> Option<&[(u16, u32)]> {
        self.entries.get(&(n, p)).map(|e| e.pages.as_slice())
    }
}

#[cfg(test)]
#[path = "quads_tests.rs"]
mod tests;
