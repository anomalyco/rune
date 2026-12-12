//! `ImageAtlas`'s slot table. Every insert and removal goes through it, so each page's
//! `ImagePage::live_slots` stays exact and "is this page empty?" never scans the table.

use rune_core::HashMap;

use crate::pixels::FrameInner;
use crate::shelf::ImagePage;

pub(crate) type SlotKey = (u64, usize);

pub(crate) struct Slot {
    pub(crate) page: usize,
    pub(crate) x: u32,
    pub(crate) y: u32,
    pub(crate) w: u32,
    pub(crate) h: u32,
    pub(crate) generation: u64,
    /// Monotonic GPU head allocation identity bound to this slot (`0` for shelves/tails/unbudgeted).
    pub(crate) gpu_alloc_id: u64,
    /// Monotonic revision assigned on every slot pixel write so upload gating is lossless.
    pub(crate) upload_rev: u64,
    /// The animation frame copied in.
    pub(crate) frame: usize,
    /// Weak reference to the `Pixels` backing storage; once dropped and not drawn this frame,
    /// the slot can never be drawn again and is reclaimed immediately.
    pub(crate) live: std::sync::Weak<FrameInner>,
    /// Drawn in the last completed frame.
    pub(crate) shown: bool,
    /// Drawn in this frame so far.
    pub(crate) touched: bool,
    /// `ImageAtlas::frame` when this slot was last drawn, for LRU eviction under bound pressure.
    pub(crate) last_frame: u64,
    /// Set on slots left on overflow pages above `IMAGE_ATLAS_MAX_PAGES` so their next draw
    /// relocates them onto an earlier page.
    pub(crate) relocate: bool,
    /// Colour gamut of the frame bytes stored in this slot.
    pub(crate) gamut: crate::ColorGamut,
    /// True when this slot holds straight RGBA8 bytes (`Rgba`/`SharedRgba`, level 0, non-animated),
    /// enabling the unlocked single-probe fast path in `ImageAtlas`.
    pub(crate) static_rgba: bool,
}

impl Slot {
    pub(crate) fn area(&self) -> u64 {
        u64::from(self.w) * u64::from(self.h)
    }
}

#[derive(Default)]
pub(crate) struct Slots {
    map: HashMap<SlotKey, Slot>,
    visits: Visits,
    probes: Visits,
}

impl Slots {
    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub(crate) fn get(&self, key: &SlotKey) -> Option<&Slot> {
        self.probes.tick();
        self.map.get(key)
    }

    /// The slot for `key`. Callers may change its flags and contents but never its `page`.
    pub(crate) fn get_mut(&mut self, key: &SlotKey) -> Option<&mut Slot> {
        self.probes.tick();
        self.map.get_mut(key)
    }

    pub(crate) fn contains_key(&self, key: &SlotKey) -> bool {
        self.probes.tick();
        self.map.contains_key(key)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&SlotKey, &Slot)> + '_ {
        self.visits.counted(self.map.iter())
    }

    pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = (&SlotKey, &mut Slot)> + '_ {
        self.visits.counted(self.map.iter_mut())
    }

    pub(crate) fn values(&self) -> impl Iterator<Item = &Slot> + '_ {
        self.visits.counted(self.map.values())
    }

    pub(crate) fn values_mut(&mut self) -> impl Iterator<Item = &mut Slot> + '_ {
        self.visits.counted(self.map.values_mut())
    }

    pub(crate) fn insert(&mut self, pages: &mut [ImagePage], key: SlotKey, slot: Slot) {
        self.probes.tick();
        pages[slot.page].live_slots += 1;
        if let Some(old) = self.map.insert(key, slot) {
            pages[old.page].live_slots -= 1;
        }
    }

    pub(crate) fn remove(&mut self, pages: &mut [ImagePage], key: &SlotKey) -> Option<Slot> {
        self.probes.tick();
        let slot = self.map.remove(key)?;
        pages[slot.page].live_slots -= 1;
        Some(slot)
    }

    /// Keeps the slots `keep` returns true for; `keep` may free a dropped slot's rect on `pages`.
    pub(crate) fn retain(
        &mut self,
        pages: &mut [ImagePage],
        mut keep: impl FnMut(&SlotKey, &mut Slot, &mut [ImagePage]) -> bool,
    ) {
        let visits = &self.visits;
        self.map.retain(|key, slot| {
            visits.tick();
            let kept = keep(key, slot, pages);
            if !kept { pages[slot.page].live_slots -= 1; }
            kept
        });
    }

    /// Forgets every slot on page `index` without freeing their rects: the caller resets the page.
    pub(crate) fn drop_page(&mut self, pages: &mut [ImagePage], index: usize) {
        if pages[index].live_slots > 0 {
            self.retain(pages, |_, s, _| s.page != index);
        }
        debug_assert_eq!(pages[index].live_slots, 0);
    }

    pub(crate) fn clear_and_shrink(&mut self) {
        self.map = HashMap::default();
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        self.map
            .capacity()
            .saturating_mul(std::mem::size_of::<(SlotKey, Slot)>() + 1)
    }

    /// Releases excess bucket capacity after a burst of evicted slots while keeping 2x headroom.
    pub(crate) fn shrink_sparse(&mut self) {
        let cap = (self.map.len().saturating_mul(2)).max(64);
        if self.map.capacity() > cap {
            self.map.shrink_to(cap);
        }
    }

    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        self.map.capacity()
    }

    /// Per page in `..limit`: the area of slots drawn this frame or the last, which an eviction
    /// can't free, and whether a shelf page there holds a slot drawn in neither.
    pub(crate) fn page_stats(&self, pages: &[ImagePage], limit: usize) -> (Vec<u64>, bool) {
        let mut pinned = vec![0u64; limit];
        let mut stale = false;
        for s in self.values().filter(|s| s.page < limit) {
            if s.touched || s.shown {
                pinned[s.page] += s.area();
            } else if pages[s.page].is_shelf() {
                stale = true;
            }
        }
        (pinned, stale)
    }

    /// Asserts each page's `live_slots` equals the slots that name it, and none names a missing page.
    #[cfg(test)]
    pub(crate) fn check_live_slots(&self, pages: &[ImagePage]) {
        let mut counts = vec![0usize; pages.len()];
        for s in self.map.values() {
            assert!(s.page < pages.len(), "slot names page {} of {}", s.page, pages.len());
            counts[s.page] += 1;
        }
        for (i, (page, count)) in pages.iter().zip(counts).enumerate() {
            assert_eq!(page.live_slots, count, "page {i}: live_slots {} but {count} slots", page.live_slots);
        }
    }

    /// Slots visited by scans since the table was made, so tests can bound the work per call.
    #[cfg(any(test, feature = "test-hooks"))]
    pub(crate) fn visits(&self) -> usize {
        self.visits.0.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Hash lookups performed since the table was made, so tests can verify single-probe hits.
    #[cfg(test)]
    pub(crate) fn probes(&self) -> usize {
        self.probes.0.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// Counts slots visited by `Slots` scans in tests; nothing otherwise.
#[derive(Default)]
struct Visits(#[cfg(any(test, feature = "test-hooks"))] std::sync::atomic::AtomicUsize);

impl Visits {
    #[inline]
    fn tick(&self) {
        #[cfg(any(test, feature = "test-hooks"))]
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    fn counted<'a, I: Iterator + 'a>(&'a self, it: I) -> impl Iterator<Item = I::Item> + 'a {
        it.inspect(move |_| self.tick())
    }
}
