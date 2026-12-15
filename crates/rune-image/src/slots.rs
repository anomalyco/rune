//! `ImageAtlas`'s slot table. Every insert and removal goes through it, so each page's
//! `ImagePage::live_slots` stays exact and "is this page empty?" never scans the table.

use rune_core::HashMap;

use crate::pixels::FrameInner;
use crate::shelf::ImagePage;

pub(crate) type SlotKey = (u64, usize);

/// Explicit visibility and frame-residency lifecycle for one [`crate::ImageAtlas`] slot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SlotExposure {
    /// Not drawn in the current or last completed frame.
    #[default]
    Cold,
    /// Placed or held during the current frame solely for clipped/off-screen overscan.
    OffscreenTouched,
    /// Placed or held during the current frame for at least one viewport-visible quad.
    VisibleTouched,
    /// Settled at `end_frame()`: records whether the last completed frame drew it on-screen.
    Settled { on_screen: bool },
}

impl SlotExposure {
    #[inline]
    pub(crate) const fn from_touched(touched: bool) -> Self {
        if touched { Self::VisibleTouched } else { Self::Cold }
    }

    #[inline]
    pub(crate) const fn is_touched(self) -> bool {
        matches!(self, Self::OffscreenTouched | Self::VisibleTouched)
    }

    #[inline]
    pub(crate) const fn is_shown(self) -> bool {
        matches!(self, Self::Settled { .. })
    }

    #[inline]
    pub(crate) const fn is_active(self) -> bool {
        !matches!(self, Self::Cold)
    }

    /// Marks this slot drawn in the current frame; `on_screen: true` upgrades an earlier
    /// `OffscreenTouched` draw in the same frame. Returns whether it was already touched.
    #[inline]
    pub(crate) fn touch(&mut self, on_screen: bool) -> bool {
        let was = self.is_touched();
        *self = match (*self, on_screen) {
            (Self::VisibleTouched, _) | (_, true) => Self::VisibleTouched,
            _ => Self::OffscreenTouched,
        };
        was
    }

    /// Completes the current frame: touched slots settle with their visibility, untouched slots go `Cold`.
    #[inline]
    pub(crate) fn finish_frame(&mut self) -> bool {
        match *self {
            Self::VisibleTouched => {
                *self = Self::Settled { on_screen: true };
                true
            }
            Self::OffscreenTouched => {
                *self = Self::Settled { on_screen: false };
                true
            }
            Self::Cold | Self::Settled { .. } => {
                *self = Self::Cold;
                false
            }
        }
    }

    #[inline]
    pub(crate) fn clear_shown(&mut self) {
        if matches!(*self, Self::Settled { .. }) {
            *self = Self::Cold;
        }
    }

    #[inline]
    pub(crate) fn set_settled_on_screen(&mut self, on_screen: bool) {
        if matches!(*self, Self::Settled { .. }) {
            *self = Self::Settled { on_screen };
        }
    }
}

impl FrameInner {
    /// Whether this frame holds reloadable `RgbaGpuOnly` pixels with an `on_reload` callback
    /// registered, allowing idle rest to evict clipped off-screen overscan slots cleanly.
    pub(crate) fn has_reload_callback(&self) -> bool {
        let frame = self.frame.lock().unwrap_or_else(|e| e.into_inner());
        matches!(frame.data, crate::pixels::FrameData::RgbaGpuOnly { .. })
            && frame.on_reload.is_some()
    }

    /// Whether this frame can safely relocate on a GPU-backed atlas page without losing pixels:
    /// either CPU pixel bytes are still resident or an `on_reload` callback is registered.
    pub(crate) fn can_relocate_gpu(&self) -> bool {
        let frame = self.frame.lock().unwrap_or_else(|e| e.into_inner());
        match &frame.data {
            crate::pixels::FrameData::Rgba(..)
            | crate::pixels::FrameData::SharedRgba(..)
            | crate::pixels::FrameData::Mips(_)
            | crate::pixels::FrameData::RgbaGpuOnly { bytes: Some(_), .. }
            | crate::pixels::FrameData::GpuOnly { decoded: Some(_), .. } => true,
            crate::pixels::FrameData::RgbaGpuOnly { bytes: None, .. } => frame.on_reload.is_some(),
            crate::pixels::FrameData::GpuOnly { decoded: None, .. }
            | crate::pixels::FrameData::Empty => false,
        }
    }
}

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
    /// Explicit frame-residency and viewport-visibility state.
    pub(crate) exposure: SlotExposure,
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
    /// True when this slot holds released `RgbaGpuOnly` pixels (`bytes: None`) with an `on_reload`
    /// callback registered, exempting live non-overflow shelf slots from the active-frame grace
    /// drop and periodic `trim_unused()` pass until atlas capacity pressure or idle rest.
    pub(crate) gpu_only_reloadable: bool,
}

impl Slot {
    pub(crate) fn area(&self) -> u64 {
        u64::from(self.w) * u64::from(self.h)
    }

    /// Refreshes and returns whether this live slot currently holds released `RgbaGpuOnly` pixels
    /// with an `on_reload` callback registered, lock-free against the frame's atomic mirrors.
    #[inline]
    pub(crate) fn refresh_gpu_only_reloadable(&mut self) -> bool {
        if !self.static_rgba || self.generation == 0 {
            self.gpu_only_reloadable = false;
            return false;
        }
        let reloadable = self.live.upgrade().is_some_and(|inner| inner.is_gpu_only_reloadable());
        self.gpu_only_reloadable = reloadable;
        reloadable
    }

    /// Whether this live slot on a non-overflow shelf page is exempt from active-frame unshown
    /// grace expiry and periodic `trim_unused()` eviction.
    #[inline]
    pub(crate) fn keep_unshown_gpu_only_reloadable(&mut self, page: &ImagePage, max_pages: usize) -> bool {
        if self.page >= max_pages || self.generation == 0 || !page.is_shelf() || self.live.strong_count() == 0 {
            return false;
        }
        self.refresh_gpu_only_reloadable()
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

    /// Relocates `key` to `(new_page, new_x, new_y)` while keeping `ImagePage::live_slots` exact.
    pub(crate) fn move_slot(
        &mut self,
        pages: &mut [ImagePage],
        key: &SlotKey,
        new_page: usize,
        new_x: u32,
        new_y: u32,
    ) -> bool {
        self.probes.tick();
        let Some(slot) = self.map.get_mut(key) else {
            return false;
        };
        if slot.page != new_page {
            pages[slot.page].live_slots -= 1;
            pages[new_page].live_slots += 1;
            slot.page = new_page;
        }
        slot.x = new_x;
        slot.y = new_y;
        true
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
        if self.map.capacity() > hash_usable_cap(cap) {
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
            if s.exposure.is_active() {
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

/// Usable element capacity `hashbrown` allocates for `shrink_to(cap)`, keeping repeated sparse
/// trims idempotent with zero reallocations.
#[inline]
const fn hash_usable_cap(cap: usize) -> usize {
    if cap == 0 {
        return 0;
    }
    if cap <= 3 {
        return 3;
    }
    if cap <= 7 {
        return 7;
    }
    let Some(scaled) = cap.checked_mul(8) else {
        return usize::MAX;
    };
    let Some(buckets) = (scaled / 7).checked_next_power_of_two() else {
        return usize::MAX;
    };
    (buckets / 8) * 7
}
