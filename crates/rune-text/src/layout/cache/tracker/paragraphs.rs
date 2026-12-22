//! Pointer-keyed `LAYOUTS_GAUGE` tracking and idle capacity trimming for `Cache<Rc<ParagraphLayout>>`.

use std::rc::Rc;

use super::super::{Cache, Entry, TRACKED_WHOLE_BIT, estimate_layout_bytes};
use super::{CacheValue, DetachedWeak, LayoutTracker, layout_heap_bytes};
use crate::{Paragraph, ParagraphLayout};

/// Container-only Rust-heap bytes for a [`ParagraphLayout`] (excluding its inner shaped
/// `Rc<Layout<Ink>>`s, which are tracked individually by pointer in [`LayoutTracker`]).
#[inline]
fn paragraph_meta_bytes(pl: &ParagraphLayout) -> u32 {
    std::mem::size_of::<ParagraphLayout>()
        .saturating_add(2 * std::mem::size_of::<usize>())
        .saturating_add(
            pl.paragraphs
                .capacity()
                .saturating_mul(std::mem::size_of::<Paragraph>()),
        )
        .min(u32::MAX as usize) as u32
}

#[inline]
fn update_tracked_bytes_after_shrink(pl: &ParagraphLayout, old_meta: u32, new_meta: u32) {
    let prev = pl.tracked_bytes();
    if prev > 0 && new_meta < old_meta {
        let delta = old_meta - new_meta;
        pl.set_tracked_bytes(prev.saturating_sub(delta).max(prev.min(new_meta)));
    }
}

impl CacheValue for Rc<ParagraphLayout> {
    fn layout_cost(&self, text_len: usize) -> usize {
        // `ParagraphLayout::cache_cost` packs shaped text bytes, per-paragraph base cost, and
        // metadata into `LAYOUT_PER_BYTE` units for SLRU budgeting.
        estimate_layout_bytes(text_len)
    }

    fn tracker_acquire(&self, tracker: &mut LayoutTracker, _entry_cost: u32) {
        let meta = paragraph_meta_bytes(self);
        tracker.acquire_ptr(Rc::as_ptr(&self.paragraphs).addr(), meta);
        let (mut total, mut blank_buf, mut blank_len) = (u64::from(meta), [0usize; 4], 0usize);
        let mut blank_overflow: Option<rune_core::fx::FxHashSet<usize>> = None;
        for p in self.paragraphs.iter() {
            if p.is_shaped() {
                let addr = Rc::as_ptr(&p.layout).addr();
                let cost = layout_heap_bytes(&p.layout).min(u32::MAX as usize) as u32;
                tracker.acquire_ptr(addr, cost);
                if Rc::strong_count(&p.layout) > 1 {
                    if blank_buf[..blank_len].contains(&addr) {
                        continue;
                    }
                    if blank_len < blank_buf.len() {
                        blank_buf[blank_len] = addr;
                        blank_len += 1;
                    } else if !blank_overflow
                        .get_or_insert_with(rune_core::fx::FxHashSet::default)
                        .insert(addr)
                    {
                        continue;
                    }
                }
                total = total.saturating_add(u64::from(cost));
            }
        }
        self.set_tracked_bytes(total.min(u32::MAX as u64) as u32);
    }

    fn tracker_acquire_whole(&self, tracker: &mut LayoutTracker, entry_cost: u32) -> bool {
        let addr = Rc::as_ptr(&self.paragraphs).addr();
        let full = match self.tracked_bytes() {
            0 => paragraph_meta_bytes(self),
            b => b,
        };
        if tracker.detached_cost(addr).is_some_and(|c| c < full) {
            self.tracker_acquire(tracker, entry_cost);
            return false;
        }
        tracker.acquire_ptr(addr, full);
        true
    }

    fn tracker_release_whole(&self, tracker: &mut LayoutTracker) {
        let pinned = Rc::strong_count(self) > 1 || Rc::strong_count(&self.paragraphs) > 1;
        tracker.release_ptr(Rc::as_ptr(&self.paragraphs).addr(), || {
            pinned.then(|| DetachedWeak::Paragraph(Rc::downgrade(&self.paragraphs)))
        });
    }

    fn tracker_release(&self, tracker: &mut LayoutTracker) {
        let pinned = Rc::strong_count(self) > 1 || Rc::strong_count(&self.paragraphs) > 1;
        if pinned && try_release_standalone_paragraph(self, tracker) {
            return;
        }
        tracker.release_ptr(Rc::as_ptr(&self.paragraphs).addr(), || {
            pinned.then(|| DetachedWeak::Paragraph(Rc::downgrade(&self.paragraphs)))
        });
        release_paragraph_layouts(self, tracker, pinned);
    }
}

impl Cache<Rc<ParagraphLayout>> {
    /// Removes `k` when the caller holds the sole remaining reference outside the cache and is
    /// about to mutate or unwrap the `ParagraphLayout` in place. Releases `LayoutTracker`
    /// accounting without creating a `DetachedWeak::Paragraph` (keeping `Rc::weak_count == 0`
    /// so `Rc::get_mut` succeeds) and without detaching single-owner inner `Layout<Ink>`s.
    #[inline]
    pub(crate) fn remove_for_inplace(&mut self, k: &u64) -> Option<Entry<Rc<ParagraphLayout>>> {
        let prev = self.map.remove(k)?;
        if let Some(l1) = self.l1.as_deref_mut() {
            l1.evict_slot(*k);
        }
        self.l1_len = self.map.len();
        self.note_removed_entry(prev.used, prev.cost, prev.is_promoted());
        self.bytes -= prev.cost as u64;
        self.direct_bytes -= prev.value.direct_gauge_bytes(prev.cost) as u64;
        self.sync_gauge();
        if procwatch::gauges_enabled() {
            self.tracker.with_mut(|tr| {
                tr.release_ptr(Rc::as_ptr(&prev.value.paragraphs).addr(), || None);
                if !prev.is_tracked_whole() {
                    release_paragraph_layouts(&prev.value, tr, false);
                }
            });
        }
        Some(prev)
    }

    /// Scans cached [`ParagraphLayout`] entries whose inline `shape` key matches `whole` and
    /// returns the best entry accepted by `accept`, returning `None` immediately when empty or
    /// when the table exceeds `max_entries` (or `4 * max_entries` bucket capacity) so miss paths
    /// stay strictly bounded.
    ///
    /// Filtering on `entry.shape() == whole` skips dereferencing unrelated `Rc<ParagraphLayout>`
    /// payloads. Ties break deterministically without touching SLRU recency: non-zero widths beat
    /// `Some(0.0)` probes, then promoted entries, smallest commit-generation age from `g`, width
    /// bits, paragraph count, and finally the unique `u64` cache key.
    pub(crate) fn find_paragraph_by_whole(
        &self,
        whole: u64,
        g: u32,
        max_entries: usize,
        mut accept: impl FnMut(u64, &ParagraphLayout) -> bool,
    ) -> Option<Rc<ParagraphLayout>> {
        if self.map.is_empty()
            || self.map.len() > max_entries
            || self.map.capacity() > max_entries.saturating_mul(4)
        {
            return None;
        }
        let mut best: Option<((bool, bool, u32, Option<u32>, usize, u64), &Rc<ParagraphLayout>)> =
            None;
        for (&cache_key, entry) in self.map.iter() {
            if entry.shape() != whole {
                continue;
            }
            let pl = &entry.value;
            if !accept(cache_key, pl) {
                continue;
            }
            let rank = (
                pl.max_width != Some(0.0),
                entry.is_promoted(),
                u32::MAX - g.wrapping_sub(entry.used),
                pl.max_width.map(f32::to_bits),
                pl.paragraphs.len(),
                cache_key,
            );
            if best.is_none_or(|(best_rank, _)| rank > best_rank) {
                best = Some((rank, pl));
            }
        }
        best.map(|(_, pl)| Rc::clone(pl))
    }

    pub(crate) fn replace_value_shared_paragraphs(
        &mut self,
        k: &u64,
        new_value: Rc<ParagraphLayout>,
    ) {
        let Some(e) = self.map.get_mut(k) else {
            return;
        };
        debug_assert!(Rc::ptr_eq(&e.value.paragraphs, &new_value.paragraphs));
        e.value = new_value;
        if let Some(l1) = self.l1.as_deref_mut() {
            l1.evict_slot(*k);
        }
    }

    /// Shrinks oversized `Vec<Paragraph>` buffers on cache-only entries surviving `IdleRest`
    /// (`strong_count == 1 && weak_count == 0` on both the outer `Rc` and `paragraphs`).
    pub(crate) fn trim_idle_unpinned(&mut self) {
        let mut lazy_counts: rune_core::fx::FxHashMap<usize, (usize, usize, usize, usize)> =
            rune_core::fx::FxHashMap::default();
        for entry in self.map.values() {
            if Rc::strong_count(&entry.value) == 1
                && Rc::weak_count(&entry.value) == 0
                && let Some((lz_addr, lz_sc, 0, wc_addr, wc_sc, 0)) = entry.value.wrap_cache_ref_info()
            {
                lazy_counts.entry(lz_addr).and_modify(|e| e.0 += 1).or_insert((1, lz_sc, wc_addr, wc_sc));
            }
        }
        if !lazy_counts.is_empty() {
            let mut wc_counts: rune_core::fx::FxHashMap<usize, (usize, usize)> =
                rune_core::fx::FxHashMap::default();
            for &(seen_lz, lz_sc, wc_addr, wc_sc) in lazy_counts.values() {
                if seen_lz == lz_sc {
                    wc_counts.entry(wc_addr).and_modify(|e| e.0 += 1).or_insert((1, wc_sc));
                }
            }
            let mut trimmed_wc: rune_core::fx::FxHashSet<usize> = rune_core::fx::FxHashSet::default();
            for entry in self.map.values_mut() {
                if Rc::strong_count(&entry.value) != 1 || Rc::weak_count(&entry.value) != 0 {
                    continue;
                }
                let Some((_, _, _, wc_addr, _, _)) = entry.value.wrap_cache_ref_info() else {
                    continue;
                };
                if !wc_counts.get(&wc_addr).is_some_and(|&(seen, sc)| seen == sc) {
                    continue;
                }
                if trimmed_wc.insert(wc_addr) {
                    entry.value.trim_idle_wrap_cache_unchecked(true);
                }
                if entry.value.wrap_cache_is_empty()
                    && let Some(pl) = Rc::get_mut(&mut entry.value)
                {
                    pl.drop_empty_wrap_cache();
                }
            }
        }
        for entry in self.map.values_mut() {
            let Some(target) = entry.value.idle_trim_target() else {
                continue;
            };
            if Rc::strong_count(&entry.value) != 1
                || Rc::weak_count(&entry.value) != 0
                || Rc::strong_count(&entry.value.paragraphs) != 1
                || Rc::weak_count(&entry.value.paragraphs) != 0
            {
                continue;
            }
            let addr = Rc::as_ptr(&entry.value.paragraphs).addr();
            let old_meta = paragraph_meta_bytes(&entry.value);
            let cap_before = entry.value.paragraphs.capacity();
            let is_whole = entry.is_tracked_whole();
            if let Some(pl) = Rc::get_mut(&mut entry.value)
                && let Some(vec) = Rc::get_mut(&mut pl.paragraphs)
            {
                vec.shrink_to(target);
                if vec.capacity() < cap_before {
                    let new_meta = paragraph_meta_bytes(pl);
                    update_tracked_bytes_after_shrink(pl, old_meta, new_meta);
                    if procwatch::gauges_enabled() {
                        self.tracker.with_mut(|tr| {
                            tr.shrink_active_paragraph(addr, old_meta, new_meta, is_whole);
                        });
                    }
                }
            }
        }
    }

    /// Clears `FixedWrapCache` payload across both unpinned (`strong_count == 1`) and externally
    /// held (`strong_count > 1`) cached [`ParagraphLayout`] entries via `RefCell` interior
    /// mutability without replacing `Rc<ParagraphLayout>`, `Rc<Vec<Paragraph>>`,
    /// [`ParagraphLayout::id`], `BrokenParagraph` lines, or `PaintKeep`. Drops the empty
    /// `Rc<RefCell<FixedWrapCache>>` header when this entry exclusively owns the layout and `Lazy`.
    pub(crate) fn trim_idle_wrap_caches(&mut self) {
        for entry in self.map.values_mut() {
            if !entry.value.has_wrap_cache() {
                continue;
            }
            entry.value.trim_idle_wrap_cache_unchecked(true);
            if entry.value.wrap_cache_is_empty()
                && let Some(pl) = Rc::get_mut(&mut entry.value)
            {
                pl.drop_empty_wrap_cache();
            }
        }
    }

    /// Shrinks an oversized `Vec<Paragraph>` buffer on a uniquely held mounted `ParagraphLayout`
    /// in place while preserving both `Rc` pointers, `ParagraphLayout::id()`, SLRU entry metadata,
    /// and `LayoutTracker` accounting across both cached and detached-mounted entries.
    pub(crate) fn trim_idle_held(
        &mut self,
        laid: &mut Rc<ParagraphLayout>,
        last_paragraphs: &mut Option<Rc<ParagraphLayout>>,
    ) -> bool {
        let target = laid.idle_trim_target();
        if target.is_none() && !laid.has_wrap_cache() {
            return false;
        }
        let cached_key = laid
            .cache_key_hint()
            .filter(|k| self.map.get(k).is_some_and(|e| Rc::ptr_eq(&e.value, laid)))
            .or_else(|| {
                self.map
                    .iter()
                    .find_map(|(&k, e)| Rc::ptr_eq(&e.value, laid).then_some(k))
            });
        let in_last = last_paragraphs
            .as_ref()
            .is_some_and(|l| Rc::ptr_eq(l, laid));
        let expected_strong = 1 + usize::from(cached_key.is_some()) + usize::from(in_last);
        if Rc::strong_count(laid) != expected_strong || Rc::weak_count(laid) != 0 {
            return false;
        }
        let Some(target) = target else {
            let shrunk = laid.trim_idle_wrap_cache_unique(false);
            if laid.wrap_cache_is_empty()
                && Rc::strong_count(laid) == 1
                && let Some(pl) = Rc::get_mut(laid)
            {
                return pl.drop_empty_wrap_cache() || shrunk;
            }
            return shrunk;
        };
        if Rc::strong_count(&laid.paragraphs) != 1 {
            return false;
        }

        let addr = Rc::as_ptr(&laid.paragraphs).addr();
        let old_meta = paragraph_meta_bytes(laid);
        let cap_before = laid.paragraphs.capacity();

        if let Some(key) = cached_key {
            if Rc::weak_count(&laid.paragraphs) != 0 {
                return false;
            }
            if in_last {
                *last_paragraphs = None;
            }
            let Some(entry) = self.map.remove(&key) else {
                if in_last {
                    *last_paragraphs = Some(Rc::clone(laid));
                }
                return false;
            };
            let Entry {
                value: cached_rc,
                used,
                cost,
                shape,
                prepared,
                single_line_adv,
            } = entry;
            let is_whole = (prepared & TRACKED_WHOLE_BIT) != 0;
            drop(cached_rc);

            let mut shrunk = false;
            if let Some(pl) = Rc::get_mut(laid)
                && let Some(vec) = Rc::get_mut(&mut pl.paragraphs)
            {
                vec.shrink_to(target);
                if vec.capacity() < cap_before {
                    let new_meta = paragraph_meta_bytes(pl);
                    update_tracked_bytes_after_shrink(pl, old_meta, new_meta);
                    if procwatch::gauges_enabled() {
                        self.tracker.with_mut(|tr| {
                            tr.shrink_active_paragraph(addr, old_meta, new_meta, is_whole);
                        });
                    }
                    shrunk = true;
                }
                shrunk |= pl.trim_idle_wrap_cache_unique(false);
                if pl.wrap_cache_is_empty() {
                    shrunk |= pl.drop_empty_wrap_cache();
                }
            }

            self.map.insert(
                key,
                Entry {
                    value: Rc::clone(laid),
                    used,
                    cost,
                    shape,
                    prepared,
                    single_line_adv,
                },
            );
            if in_last {
                *last_paragraphs = Some(Rc::clone(laid));
            }
            return shrunk;
        }

        if in_last {
            *last_paragraphs = None;
        }
        let mut detached_cost = None;
        self.tracker.with_mut(|tr| {
            detached_cost = tr.take_detached_paragraph(addr);
        });

        let mut shrunk = false;
        let mut new_meta = old_meta;
        if Rc::weak_count(&laid.paragraphs) == 0
            && let Some(pl) = Rc::get_mut(laid)
            && let Some(vec) = Rc::get_mut(&mut pl.paragraphs)
        {
            vec.shrink_to(target);
            if vec.capacity() < cap_before {
                new_meta = paragraph_meta_bytes(pl);
                update_tracked_bytes_after_shrink(pl, old_meta, new_meta);
                shrunk = true;
            }
            shrunk |= pl.trim_idle_wrap_cache_unique(false);
            if pl.wrap_cache_is_empty() {
                shrunk |= pl.drop_empty_wrap_cache();
            }
        }

        if let Some(old_cost) = detached_cost {
            let restored_cost = if shrunk {
                let delta = old_meta.saturating_sub(new_meta);
                old_cost.saturating_sub(delta).max(old_cost.min(new_meta))
            } else {
                old_cost
            };
            let weak = DetachedWeak::Paragraph(Rc::downgrade(&laid.paragraphs));
            self.tracker.with_mut(|tr| {
                tr.restore_detached_paragraph(addr, weak, restored_cost);
            });
        }
        if in_last {
            *last_paragraphs = Some(Rc::clone(laid));
        }
        shrunk
    }

    /// Total pointer-deduplicated Rust-heap bytes held by live `FixedWrapCache` instances across
    /// cached [`ParagraphLayout`] entries.
    pub(crate) fn wrap_cache_heap_bytes(&self) -> usize {
        let mut seen: rune_core::fx::FxHashSet<usize> = rune_core::fx::FxHashSet::default();
        let mut total = 0usize;
        for entry in self.map.values() {
            entry.value.visit_wrap_cache_allocs(|addr, bytes| {
                if seen.insert(addr) {
                    total = total.saturating_add(bytes);
                }
            });
        }
        total
    }
}

fn try_release_standalone_paragraph(pl: &ParagraphLayout, tracker: &mut LayoutTracker) -> bool {
    let pl_addr = Rc::as_ptr(&pl.paragraphs).addr();
    if !procwatch::gauges_enabled() || tracker.active_refs(pl_addr) != 1 {
        return false;
    }
    let (mut blank_buf, mut blank_len) = ([(0usize, 0u32, 0usize); 4], 0usize);
    let mut blank_overflow: Option<rune_core::fx::FxHashMap<usize, (u32, usize)>> = None;
    for p in pl.paragraphs.iter() {
        if !p.is_shaped() {
            continue;
        }
        let (addr, sc) = (Rc::as_ptr(&p.layout).addr(), Rc::strong_count(&p.layout));
        if sc > 1 {
            if let Some((_, c, _)) = blank_buf[..blank_len].iter_mut().find(|(a, _, _)| *a == addr)
            {
                *c += 1;
            } else if blank_len < blank_buf.len() {
                blank_buf[blank_len] = (addr, 1, sc);
                blank_len += 1;
            } else {
                blank_overflow
                    .get_or_insert_with(rune_core::fx::FxHashMap::default)
                    .entry(addr)
                    .or_insert((0, sc))
                    .0 += 1;
            }
        } else if tracker.active_refs(addr) != 1 {
            return false;
        }
    }
    if blank_buf[..blank_len]
        .iter()
        .any(|&(a, c, sc)| sc > c as usize || tracker.active_refs(a) != c)
        || blank_overflow
            .as_ref()
            .is_some_and(|m| m.iter().any(|(&a, &(c, sc))| sc > c as usize || tracker.active_refs(a) != c))
    {
        return false;
    }
    let mut total = u64::from(tracker.remove_active_exact(pl_addr));
    for p in pl.paragraphs.iter() {
        if p.is_shaped() {
            total = total.saturating_add(u64::from(
                tracker.remove_active_exact(Rc::as_ptr(&p.layout).addr()),
            ));
        }
    }
    tracker.sync_active_gauge();
    tracker.track_detached(
        pl_addr,
        DetachedWeak::Paragraph(Rc::downgrade(&pl.paragraphs)),
        total.min(u32::MAX as u64) as u32,
    );
    true
}

fn release_paragraph_layouts(pl: &ParagraphLayout, tracker: &mut LayoutTracker, para_pinned: bool) {
    let (mut blank_buf, mut blank_len) = ([(0usize, 0usize); 4], 0usize);
    let mut blank_overflow: Option<rune_core::fx::FxHashMap<usize, usize>> = None;
    if !para_pinned && procwatch::gauges_enabled() {
        for p in pl.paragraphs.iter() {
            if p.is_shaped() && Rc::strong_count(&p.layout) > 1 {
                let addr = Rc::as_ptr(&p.layout).addr();
                if let Some((_, c)) = blank_buf[..blank_len].iter_mut().find(|(a, _)| *a == addr) {
                    *c += 1;
                } else if blank_len < blank_buf.len() {
                    blank_buf[blank_len] = (addr, 1);
                    blank_len += 1;
                } else {
                    *blank_overflow
                        .get_or_insert_with(rune_core::fx::FxHashMap::default)
                        .entry(addr)
                        .or_insert(0) += 1;
                }
            }
        }
    }
    for p in pl.paragraphs.iter() {
        if !p.is_shaped() {
            continue;
        }
        let addr = Rc::as_ptr(&p.layout).addr();
        tracker.release_ptr(addr, || {
            let pinned = if para_pinned {
                true
            } else if Rc::strong_count(&p.layout) == 1 {
                false
            } else {
                let self_refs = blank_buf[..blank_len]
                    .iter()
                    .find_map(|&(a, c)| (a == addr).then_some(c))
                    .or_else(|| blank_overflow.as_ref().and_then(|m| m.get(&addr).copied()))
                    .unwrap_or(1);
                Rc::strong_count(&p.layout) > self_refs
            };
            pinned.then(|| DetachedWeak::Layout(Rc::downgrade(&p.layout)))
        });
    }
}

#[cfg(test)]
#[path = "idle_wrap_tests.rs"]
mod idle_wrap_tests;
