//! Eviction, active soft trimming, and idle rest compaction for [`TextQuads`].

use super::*;

impl TextQuads {
    #[inline]
    #[doc(hidden)] pub fn unindex_layout(
        by_layout: &mut HashMap<(LayoutId, u8), Slot>,
        slot: Slot,
        layout: LayoutId,
    ) {
        if layout != 0 && by_layout.get(&(layout, slot.phase)).copied() == Some(slot) {
            by_layout.remove(&(layout, slot.phase));
        }
    }

    #[doc(hidden)] pub fn stash_spare(
        pool: &mut Vec<SpareBufs>,
        pool_bytes: &mut usize,
        max_bytes: usize,
        mut bufs: SpareBufs,
    ) {
        bufs.instances.clear();
        bufs.pages.clear();
        bufs.page_gens.clear();
        bufs.extra_styles.clear();
        bufs.extra_uvs.clear();
        let cap = bufs.cap_bytes();
        let budget = MAX_SPARE_POOL_BYTES.min(max_bytes);
        if cap == 0 || cap > MAX_SPARE_ENTRY_BYTES || cap > budget {
            return;
        }
        if pool.len() < MAX_SPARE_SLOTS && pool_bytes.saturating_add(cap) <= budget {
            *pool_bytes += cap;
            pool.push(bufs);
            return;
        }
        if let Some((min_idx, min_cap)) = pool
            .iter()
            .enumerate()
            .map(|(i, b)| (i, b.cap_bytes()))
            .min_by_key(|&(_, c)| c)
            && cap > min_cap
            && pool_bytes.saturating_sub(min_cap).saturating_add(cap) <= budget
        {
            *pool_bytes = pool_bytes.saturating_sub(min_cap).saturating_add(cap);
            pool[min_idx] = bufs;
        }
    }

    #[inline]
    #[doc(hidden)] pub fn pop_spare(&mut self, want_inst: usize) -> SpareBufs {
        if self.spare_pool.is_empty() {
            return SpareBufs::default();
        }
        let idx = self
            .spare_pool
            .iter()
            .enumerate()
            .filter(|(_, b)| b.instances.capacity() >= want_inst)
            .min_by_key(|(_, b)| b.instances.capacity())
            .map(|(i, _)| i)
            .unwrap_or(self.spare_pool.len() - 1);
        let bufs = self.spare_pool.swap_remove(idx);
        self.spare_pool_bytes = self.spare_pool_bytes.saturating_sub(bufs.cap_bytes());
        bufs
    }

    #[inline]
    #[doc(hidden)] pub fn clear_spare_pool(&mut self) {
        self.spare_pool = Vec::new();
        self.spare_pool_bytes = 0;
    }

    #[doc(hidden)] pub fn stash_displaced(&mut self, phase: u8, old: Entry) {
        let cost = old.heap_bytes().saturating_sub(size_of::<(Slot, Entry)>());
        let budget = MAX_DISPLACED_BYTES.min(self.max_bytes);
        if cost > budget {
            Self::stash_spare(
                &mut self.spare_pool,
                &mut self.spare_pool_bytes,
                self.max_bytes,
                old.into_bufs(),
            );
            return;
        }
        while self.displaced.len() >= MAX_DISPLACED_DONORS
            || self.displaced_bytes.saturating_add(cost) > budget
        {
            let Some((_, evicted)) = self.displaced.pop_front() else {
                break;
            };
            let ev_cost = evicted.heap_bytes().saturating_sub(size_of::<(Slot, Entry)>());
            self.displaced_bytes = self.displaced_bytes.saturating_sub(ev_cost);
            Self::stash_spare(
                &mut self.spare_pool,
                &mut self.spare_pool_bytes,
                self.max_bytes,
                evicted.into_bufs(),
            );
        }
        if self.displaced.len() < MAX_DISPLACED_DONORS
            && self.displaced_bytes.saturating_add(cost) <= budget
        {
            self.displaced_bytes = self.displaced_bytes.saturating_add(cost);
            self.displaced.push_back((phase, old));
        } else {
            Self::stash_spare(
                &mut self.spare_pool,
                &mut self.spare_pool_bytes,
                self.max_bytes,
                old.into_bufs(),
            );
        }
    }

    #[inline]
    #[doc(hidden)] pub fn clear_displaced(&mut self) {
        self.displaced = std::collections::VecDeque::new();
        self.displaced_bytes = 0;
    }

    #[doc(hidden)] pub fn retain_entries(&mut self, mut keep: impl FnMut(Slot, &Entry) -> bool) {
        let (bytes, glide_entries, by_layout) =
            (&mut self.bytes, &mut self.glide_entries, &mut self.by_layout);
        self.entries.retain(|&slot, e| {
            let k = keep(slot, e);
            if !k {
                Self::unindex_layout(by_layout, slot, e.layout);
                *bytes -= e.heap_bytes();
                if slot.phase != 0 {
                    *glide_entries -= 1;
                }
            }
            k
        });
    }

    #[doc(hidden)] pub fn evict_lru_to(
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
        let mut order = std::mem::take(&mut self.evict_order_scratch);
        order.clear();
        order.extend(
            self.entries
                .iter()
                .filter(|&(&slot, e)| eligible(slot, e))
                .map(|(&slot, e)| (e.stamp, slot)),
        );
        let base_drop = self.entries.len().saturating_sub(max_entries);
        let min_drop = if keep_stamp == u64::MAX {
            base_drop
        } else {
            base_drop.saturating_add(1)
        };
        let mut chunk = min_drop.clamp(32, 256);
        let mut start = 0usize;
        while start < order.len() && (self.entries.len() > max_entries || self.bytes > max_bytes) {
            let rem = &mut order[start..];
            let k = chunk.min(rem.len());
            if k < rem.len() {
                rem.select_nth_unstable_by_key(k - 1, |&(stamp, _)| stamp);
            }
            rune_core::sort::small_sort_unstable_by(&mut rem[..k], |a, b| a.0 < b.0);
            for &(stamp, slot) in &rem[..k] {
                if self.entries.len() <= max_entries && self.bytes <= max_bytes {
                    break;
                }
                if stamp != keep_stamp
                    && let Some(old) = self.entries.remove(&slot)
                {
                    Self::unindex_layout(&mut self.by_layout, slot, old.layout);
                    self.bytes -= old.heap_bytes();
                    if slot.phase != 0 {
                        self.glide_entries -= 1;
                    }
                    if stash {
                        Self::stash_spare(
                            &mut self.spare_pool,
                            &mut self.spare_pool_bytes,
                            self.max_bytes,
                            old.into_bufs(),
                        );
                    }
                }
            }
            start += k;
            chunk = chunk.saturating_mul(2);
        }
        order.clear();
        self.evict_order_scratch = order;
    }

    #[inline]
    #[doc(hidden)] pub fn begin_frame(&mut self) {
        self.frame += 1;
        let had_displaced = !self.displaced.is_empty();
        if had_displaced {
            let (spare_pool, spare_bytes, max_b) =
                (&mut self.spare_pool, &mut self.spare_pool_bytes, self.max_bytes);
            for (_, entry) in self.displaced.drain(..) {
                Self::stash_spare(spare_pool, spare_bytes, max_b, entry.into_bufs());
            }
            self.displaced_bytes = 0;
        }
        if !self.frame.is_multiple_of(PRUNE_FRAMES) || self.entries.is_empty() {
            if had_displaced {
                self.sync_gauge();
            }
            return;
        }
        let before = self.entries.len();
        let (frame, bytes, glide_entries) = (self.frame, &mut self.bytes, &mut self.glide_entries);
        let (spare_pool, spare_bytes, by_layout, max_b) = (
            &mut self.spare_pool,
            &mut self.spare_pool_bytes,
            &mut self.by_layout,
            self.max_bytes,
        );
        self.entries.retain(|&slot, e| {
            let keep = frame - e.used < PRUNE_FRAMES;
            if !keep {
                Self::unindex_layout(by_layout, slot, e.layout);
                *bytes -= e.heap_bytes();
                if slot.phase != 0 {
                    *glide_entries -= 1;
                }
                Self::stash_spare(spare_pool, spare_bytes, max_b, e.take_bufs());
            }
            keep
        });
        if self.entries.len() != before {
            self.sync_gauge();
        }
    }

    /// Drops every cached quad entry, spare buffer, and scratch table, freeing their heap storage.
    #[doc(hidden)] pub fn clear(&mut self) {
        self.entries = HashMap::default();
        self.by_layout = HashMap::default();
        self.clear_displaced();
        self.clear_spare_pool();
        self.style_map_scratch = HashMap::default();
        self.piece_color_scratch = Vec::new();
        self.newest_scratch = HashMap::default();
        self.evict_order_scratch = Vec::new();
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
    #[inline]
    #[doc(hidden)] pub fn trim_unused(
        &mut self,
        is_mounted: impl Fn(NodeId) -> bool,
        is_seen: impl Fn(NodeId) -> bool,
    ) {
        self.trim_pass(false, &is_mounted, &is_seen);
    }

    /// Drops cached quads for unkept nodes and shrinks the bucket table. When `idle_rest == false`,
    /// runs an active soft trim treating every `keep_node` match as mounted and seen.
    #[inline]
    #[doc(hidden)] pub fn rest(&mut self, idle_rest: bool, keep_node: impl Fn(NodeId) -> bool) {
        self.trim_pass(idle_rest, &keep_node, &keep_node);
    }

    #[inline(never)]
    fn trim_pass(
        &mut self,
        idle: bool,
        keep_node: &dyn Fn(NodeId) -> bool,
        is_seen: &dyn Fn(NodeId) -> bool,
    ) {
        self.clear_displaced();
        self.clear_spare_pool();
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
            let mut newest = std::mem::take(&mut self.newest_scratch);
            newest.clear();
            for (s, e) in &self.entries {
                let u = newest.entry(s.node).or_insert(e.used);
                *u = (*u).max(e.used);
            }
            let observed = newest.len();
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
            if idle && self.glide_entries == 0 && !self.entries.keys().any(|s| s.piece > 0) {
                self.newest_scratch = HashMap::default();
            } else {
                newest.clear();
                let keep_cap = observed.saturating_mul(2).max(16);
                if newest.capacity() > crate::runtime::hash_usable_cap(keep_cap) {
                    newest.shrink_to(keep_cap);
                }
                self.newest_scratch = newest;
            }
        } else if idle && self.newest_scratch.capacity() > 0 {
            self.newest_scratch = HashMap::default();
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
            if shrink(e.page_gens.len(), e.page_gens.capacity()) {
                e.page_gens.shrink_to_fit();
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
            self.by_layout = HashMap::default();
            self.style_map_scratch = HashMap::default();
            self.piece_color_scratch = Vec::new();
            self.newest_scratch = HashMap::default();
            self.evict_order_scratch = Vec::new();
            self.uncacheable_whole = Vec::new();
            self.uncacheable_whole_next = 0;
        } else {
            let cap = if idle {
                len.max(16)
            } else {
                len.saturating_mul(2).max(64)
            };
            let lim = if idle { cap.saturating_mul(2) } else { cap }
                .max(crate::runtime::hash_usable_cap(cap));
            if self.entries.capacity() > lim {
                self.entries.shrink_to(cap);
            }
            if self.by_layout.is_empty() {
                self.by_layout = HashMap::default();
            } else if self.by_layout.capacity() > lim {
                self.by_layout.shrink_to(cap);
            }
            if idle {
                self.evict_order_scratch = Vec::new();
            } else if self.evict_order_scratch.capacity() > cap {
                self.evict_order_scratch.shrink_to(cap);
            }
        }
        self.sync_gauge();
    }

    #[doc(hidden)] pub fn evict(&mut self, keep_stamp: u64) {
        if self.max_entries == 0 || self.max_bytes == 0 {
            self.entries.clear();
            self.by_layout.clear();
            self.clear_displaced();
            self.clear_spare_pool();
            self.style_map_scratch.clear();
            self.piece_color_scratch.clear();
            self.newest_scratch.clear();
            self.evict_order_scratch = Vec::new();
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
#[path = "evict_fast_tests.rs"]
mod evict_fast_tests;
