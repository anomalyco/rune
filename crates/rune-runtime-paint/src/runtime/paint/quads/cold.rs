//! Outlined `#[cold] #[inline(never)]` helpers for [`TextQuads`]: residency accounting,
//! uncacheable-layout overflow tracking, secondary donor/displaced lookup, slot removal, and
//! cache-miss admission/compaction.

#![forbid(unsafe_code)]

use super::packed::{GLIDE_PHASE_SLOTS, fill_bufs};
use super::*;

/// Bounded ring of `LayoutId`s whose whole-piece expansion proved uncacheable or incomplete.
const MAX_UNCACHEABLE_WHOLE: usize = 64;

pub(super) struct LookupProbe<'a> {
    pub(super) glide: GlideKey, pub(super) layout: LayoutId, pub(super) key: u64,
    pub(super) origin: [f32; 2], pub(super) clip: [f32; 4], pub(super) tk: f32, pub(super) raster: f32,
    pub(super) current_page_gens: &'a [u64; crate::text::MAX_OVERFLOW_PAGES], pub(super) cycles_open: bool,
}

pub(super) struct InsertSpec {
    pub(super) layout: LayoutId, pub(super) meta: QuadMeta, pub(super) window: [f32; 4],
    pub(super) complete: bool, pub(super) carry: [i8; 2],
}

pub(super) struct InsertSrc<'a> {
    pub(super) src: &'a [Instance], pub(super) src_pages: &'a [(u16, u32)],
    pub(super) current_page_gens: &'a [u64; crate::text::MAX_OVERFLOW_PAGES],
}

#[cold] #[inline(never)]
fn fill_page_gens(dst: &mut Vec<u64>, src_pages: &[(u16, u32)], current_gens: &[u64; crate::text::MAX_OVERFLOW_PAGES]) {
    dst.clear();
    dst.extend(src_pages.iter().map(|&(page, _)| {
        let idx = usize::from(page);
        current_gens.get(idx).copied().unwrap_or(0)
    }));
}

#[cold] #[inline(never)]
fn probe_fallback(e: &Entry, p: &LookupProbe<'_>) -> Option<[f32; 2]> {
    try_match_entry(
        e, p.layout, p.key, p.origin, p.glide.carry, p.clip, p.tk, p.raster,
        p.current_page_gens, p.cycles_open, false,
    )
}

#[cold] #[inline(never)]
fn touch_cached<'a>(e: &'a mut Entry, stamp: &mut u64, frame: u64, delta: [f32; 2]) -> CachedQuads<'a> {
    *stamp += 1;
    (e.used, e.stamp) = (frame, *stamp);
    CachedQuads {
        instances: &e.instances, base_style: e.base_style, extra_styles: &e.extra_styles,
        extra_uvs: &e.extra_uvs, pages: &e.pages, delta, cull: e.meta.cull,
    }
}

impl TextQuads {
    #[cold] #[inline(never)]
    pub(super) fn mark_whole_uncacheable_cold(&mut self, layout: LayoutId) {
        if self.uncacheable_whole.contains(&layout) { return; }
        if self.uncacheable_whole.len() < MAX_UNCACHEABLE_WHOLE {
            self.uncacheable_whole.push(layout);
        } else {
            self.uncacheable_whole[self.uncacheable_whole_next] = layout;
            self.uncacheable_whole_next = (self.uncacheable_whole_next + 1) % MAX_UNCACHEABLE_WHOLE;
        }
        self.sync_gauge();
    }

    #[cold] #[inline(never)]
    pub(super) fn retained_bytes_cold(&self) -> usize {
        let cap_slack = self.entries.capacity().saturating_sub(self.entries.len());
        let by_layout_bytes = self.by_layout.capacity().saturating_mul(size_of::<((LayoutId, u8), Slot)>() + 1);
        let displaced_vec_bytes = self.displaced.capacity().saturating_mul(size_of::<(u8, Entry)>());
        let spare_vec_bytes = self.spare_pool.capacity().saturating_mul(size_of::<SpareBufs>());
        let style_map_bytes = self.style_map_scratch.capacity().saturating_mul(size_of::<(([u32; 4], u32), u16)>() + 1);
        let color_scratch_bytes = self.piece_color_scratch.capacity().saturating_mul(size_of::<crate::text::ColorSpan>());
        let newest_scratch_bytes = self.newest_scratch.capacity().saturating_mul(size_of::<(NodeId, u64)>() + 1);
        let evict_order_bytes = self.evict_order_scratch.capacity().saturating_mul(size_of::<(u64, Slot)>());
        let uncacheable_bytes = self.uncacheable_whole.capacity().saturating_mul(size_of::<LayoutId>());
        self.bytes + cap_slack * size_of::<(Slot, Entry)>() + by_layout_bytes
            + self.displaced_bytes + displaced_vec_bytes + self.spare_pool_bytes + spare_vec_bytes
            + style_map_bytes + color_scratch_bytes + newest_scratch_bytes + evict_order_bytes
            + uncacheable_bytes
    }

    #[cold] #[inline(never)]
    pub(super) fn sync_gauge_cold(&mut self) {
        self.gauge.set(self.retained_bytes_cold());
    }

    #[cold] #[inline(never)]
    pub(super) fn get_fallback_cold<'a>(&'a mut self, slot: Slot, p: &LookupProbe<'_>) -> Option<CachedQuads<'a>> {
        if let Some(&donor) = self.by_layout.get(&(p.layout, p.glide.phase))
            && donor != slot
            && let Some(e) = self.entries.get_mut(&donor)
            && let Some(delta) = probe_fallback(e, p)
        {
            return Some(touch_cached(e, &mut self.stamp, self.frame, delta));
        }
        for (phase, e) in &mut self.displaced {
            if *phase == p.glide.phase && let Some(delta) = probe_fallback(e, p) {
                return Some(touch_cached(e, &mut self.stamp, self.frame, delta));
            }
        }
        None
    }

    #[cold] #[inline(never)]
    pub(super) fn remove_slot(&mut self, slot: Slot) -> bool {
        if let Some(old) = self.entries.remove(&slot) {
            Self::unindex_layout(&mut self.by_layout, slot, old.layout);
            self.bytes -= old.heap_bytes();
            if slot.phase != 0 { self.glide_entries -= 1; }
            Self::stash_spare(&mut self.spare_pool, &mut self.spare_pool_bytes, self.max_bytes, old.into_bufs());
            true
        } else {
            false
        }
    }

    #[cold] #[inline(never)]
    pub(super) fn remove_glided_phases(&mut self, node: NodeId, piece: u32) -> bool {
        let mut removed = false;
        for phase in 1..GLIDE_PHASE_SLOTS {
            removed |= self.remove_slot(Slot { node, piece, phase });
            if self.glide_entries == 0 { break; }
        }
        removed
    }

    #[cold] #[inline(never)]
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

    #[cold] #[inline(never)]
    fn preserve_displaced_slot(&mut self, slot: Slot, layout: LayoutId) {
        // On a multi-paragraph forward shift (`[A, B] -> [X, A, B]`), preserve the displaced
        // donor `A` in `self.displaced` for the remainder of this frame instead of overwriting it
        // in place before `piece + 1` reads `A`. Single-piece edits (`!has_next_piece`) overwrite
        // in place so their inner `Vec` capacities stay pinned.
        let preserve = slot
            .piece
            .checked_add(1)
            .is_some_and(|next_piece| {
                self.entries.contains_key(&Slot { node: slot.node, piece: next_piece, phase: slot.phase })
            })
            && self.entries.get(&slot).is_some_and(|e| {
                e.complete && !e.instances.is_empty() && e.layout != 0 && e.layout != layout
            });
        if preserve && let Some(old) = self.entries.remove(&slot) {
            Self::unindex_layout(&mut self.by_layout, slot, old.layout);
            self.bytes -= old.heap_bytes();
            if slot.phase != 0 { self.glide_entries -= 1; }
            self.stash_displaced(slot.phase, old);
        }
    }

    #[cold] #[inline(never)]
    fn stash_rejected_bufs(&mut self, bufs: SpareBufs) {
        Self::stash_spare(&mut self.spare_pool, &mut self.spare_pool_bytes, self.max_bytes, bufs);
        self.sync_gauge();
    }

    #[cold] #[inline(never)]
    fn drop_oversized_existing(&mut self, slot: Slot) {
        if let Some(old) = self.entries.remove(&slot) {
            Self::unindex_layout(&mut self.by_layout, slot, old.layout);
            if slot.phase != 0 { self.glide_entries -= 1; }
            Self::stash_spare(&mut self.spare_pool, &mut self.spare_pool_bytes, self.max_bytes, old.into_bufs());
        }
        self.sync_gauge();
    }

    #[cold] #[inline(never)]
    fn insert_fresh(&mut self, slot: Slot, spec: InsertSpec, data: InsertSrc<'_>) -> Option<u64> {
        let mut bufs = self.pop_spare(data.src.len());
        let Some(base) = fill_bufs(
            &mut bufs.instances, &mut bufs.pages, &mut bufs.extra_styles, &mut bufs.extra_uvs,
            &mut self.style_map_scratch, data.src, data.src_pages,
        ) else {
            self.stash_rejected_bufs(bufs);
            return None;
        };
        fill_page_gens(&mut bufs.page_gens, &bufs.pages, data.current_page_gens);
        let cost = entry_bytes(
            bufs.instances.capacity(), bufs.pages.capacity(), bufs.page_gens.capacity(),
            bufs.extra_styles.capacity(), bufs.extra_uvs.capacity(),
        );
        if cost > self.max_bytes {
            self.stash_rejected_bufs(bufs);
            return None;
        }
        let non_empty = !bufs.instances.is_empty();
        self.stamp += 1;
        self.bytes += cost;
        if slot.phase != 0 { self.glide_entries += 1; }
        self.entries.insert(
            slot,
            Entry {
                layout: spec.layout, meta: spec.meta, window: spec.window, base_style: base,
                complete: spec.complete, carry: spec.carry, instances: bufs.instances,
                pages: bufs.pages, page_gens: bufs.page_gens, extra_styles: bufs.extra_styles,
                extra_uvs: bufs.extra_uvs, used: self.frame, stamp: self.stamp,
            },
        );
        if spec.layout != 0 && spec.complete && non_empty {
            self.index_layout(spec.layout, slot, spec.window);
        }
        Some(self.stamp)
    }

    #[cold] #[inline(never)]
    pub(super) fn insert_glided_cold(&mut self, slot: Slot, spec: InsertSpec, data: InsertSrc<'_>) {
        self.preserve_displaced_slot(slot, spec.layout);
        let newest = if let Some(e) = self.entries.get_mut(&slot) {
            let prev_layout = e.layout;
            self.bytes -= e.heap_bytes();
            let filled = fill_bufs(
                &mut e.instances, &mut e.pages, &mut e.extra_styles, &mut e.extra_uvs,
                &mut self.style_map_scratch, data.src, data.src_pages,
            );
            fill_page_gens(&mut e.page_gens, &e.pages, data.current_page_gens);
            let cost = filled.map_or(usize::MAX, |_| e.heap_bytes());
            let Some(base) = filled.filter(|_| cost <= self.max_bytes) else {
                self.drop_oversized_existing(slot);
                return;
            };
            let non_empty = !e.instances.is_empty();
            self.stamp += 1;
            let s = self.stamp;
            (e.layout, e.meta, e.window, e.base_style, e.complete, e.carry, e.used, e.stamp) =
                (spec.layout, spec.meta, spec.window, base, spec.complete, spec.carry, self.frame, s);
            self.bytes += cost;
            if prev_layout != spec.layout || !spec.complete || !non_empty {
                Self::unindex_layout(&mut self.by_layout, slot, prev_layout);
            }
            if spec.layout != 0 && spec.complete && non_empty {
                self.index_layout(spec.layout, slot, spec.window);
            }
            s
        } else {
            let Some(s) = self.insert_fresh(slot, spec, data) else {
                return;
            };
            s
        };
        if self.entries.len() > self.max_entries || self.bytes > self.max_bytes { self.evict(newest); }
        self.sync_gauge();
    }
}
