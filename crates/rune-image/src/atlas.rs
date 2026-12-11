//! CPU/GPU page-backed RGBA atlas (`ImageAtlas`) placing `Pixels` slots across frames.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::animated::clock::AnimClock;
use crate::pixels::{FrameData, Pixels};
use crate::place::ImageFilter;
use crate::slots::{Slot, Slots};

mod allocate;
mod blocks;
mod budget;
mod lifecycle;
mod standalone;
mod tail;
mod upload;

pub use blocks::BlockUpload;
pub use crate::shelf::ImagePage;
pub use standalone::StandaloneUpload;
pub use upload::{DirtyAtlasRect, DirtyImages};

pub const IMAGE_ATLAS_SIZE: u32 = 1024;
/// Maximum retained atlas pages when evicting unshown slots across frames.
#[cfg(not(target_arch = "wasm32"))]
pub const IMAGE_ATLAS_MAX_PAGES: usize = 10;
/// Maximum retained atlas pages when evicting unshown slots across frames (tightened on `wasm32`).
#[cfg(target_arch = "wasm32")]
pub const IMAGE_ATLAS_MAX_PAGES: usize = 4;
/// Maximum retained decoded pixel bytes across atlas pages (40 MiB: 10 full 1024×1024 pages).
#[cfg(not(target_arch = "wasm32"))]
pub const IMAGE_ATLAS_MAX_BYTES: usize = 40 * 1024 * 1024;
/// Maximum retained decoded pixel bytes across atlas pages (16 MiB on `wasm32`: exact 4 × 4 MiB match).
#[cfg(target_arch = "wasm32")]
pub const IMAGE_ATLAS_MAX_BYTES: usize = 16 * 1024 * 1024;
/// Maximum retained slot entries in the atlas.
#[cfg(not(target_arch = "wasm32"))]
pub const IMAGE_ATLAS_MAX_SLOTS: usize = 2560;
/// Maximum retained slot entries in the atlas (tightened on `wasm32`).
#[cfg(target_arch = "wasm32")]
pub const IMAGE_ATLAS_MAX_SLOTS: usize = 1024;

/// The largest texture side of any GPU that draws images in this process (`limit_side`).
static LIMIT: AtomicU32 = AtomicU32::new(crate::MAX_SIDE);

/// Says a GPU draws images here whose textures are at most `side` texels a side. The atlas then
/// places nothing larger: a decoded image draws from its largest mip that fits.
pub fn limit_side(side: u32) {
    LIMIT.fetch_min(side.max(1), Ordering::Relaxed);
}

/// The largest side the atlas places.
pub fn max_side() -> u32 {
    LIMIT.load(Ordering::Relaxed)
}
/// Rows a shelf page starts with (`ImagePage::new`).
#[doc(hidden)]
pub const IMAGE_PAGE_START_ROWS: u32 = 64;
/// Unshown frames a live (`strong_count > 0`) slot on shelf page 0 stays resident before
/// [`ImageAtlas::end_frame`] evicts it (scales with frame rate: ~3.6 s at 165 Hz, ~10 s at
/// 60 Hz), stopping offscreen/closed-tab icons from fragmenting page 0 indefinitely while keeping
/// brief flickers warm.
pub(crate) const PAGE0_UNSHOWN_GRACE_FRAMES: u64 = 600;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placed {
    pub rect: [u32; 4],
    pub page: usize,
    pub premultiplied: bool,
    pub gamut: crate::ColorGamut,
    pub linear: bool,
}

/// Old and new atlas-texel bounds of a live slot moved when [`ImageAtlas::rest`] compacts a
/// shelf page so it can shrink to a smaller power-of-two height.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RelocatedSlot {
    pub page: usize,
    pub old: [u32; 4],
    pub new: [u32; 4],
}

/// Confirmed placement of a still image in [`ImageAtlas`], passed back to [`ImageAtlas::can_hold`]
/// or [`ImageAtlas::hold_all`] so paint keep can reuse an image instance without re-placing it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Held {
    id: u64,
    level: usize,
    generation: u64,
    limit: u32,
    placed: Placed,
}

/// Whether `ImageAtlas` retains a full-page CPU copy (`ImagePage::data`) beside GPU textures.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Backing {
    /// Keep `ImagePage::data` for CPU painting (`cpu_boot::Scene`) and standalone atlas inspection.
    #[default]
    Cpu,
    /// Do not retain `ImagePage::data`: stage dirty rectangles directly from `Pixels` on GPU
    /// upload, and re-upload live slots from `Pixels` after texture resize, hide/wake, or device loss.
    Gpu,
}

use upload::AnimTrack;

/// Streaming buffers keep one slot. Static images keep a slot per sampled mip level.
pub struct ImageAtlas {
    pub pages: Vec<ImagePage>,
    pub(crate) slots: Slots,
    /// When each animated image drawn here started playing, on the effective animation clock: its
    /// first draw, kept while the atlas holds it.
    starts: HashMap<u64, AnimTrack>,
    /// Window-level pause clock gate for animated images drawn through this atlas.
    anim_clock: AnimClock,
    /// Monotonic frame counter advanced by `end_frame`, used for LRU eviction.
    pub(super) frame: u64,
    /// Strictly monotonic counter bumped on every slot pixel write (lossless upload identity).
    pub(super) next_upload_rev: u64,
    /// Rects of touched slots replaced by a mid-frame resize, held until the frame finishes drawing.
    pub(super) deferred_this_frame: Vec<(usize, u32, u32, u32)>,
    /// Deferred rects from the previous frame, released on the next `end_frame` or `rest`.
    pub(super) deferred_prev_frame: Vec<(usize, u32, u32, u32)>,
    /// Page-backing mode: `Backing::Cpu` keeps `ImagePage::data`; `Backing::Gpu` drops it and
    /// uploads dirty rectangles directly from `Pixels`.
    pub(super) backing: Backing,
    /// Active GPU upload-worker device key when running on a live GPU renderer with off-UI-thread
    /// image uploads enabled (`None` on CPU-only/headless frame-0 or `wasm32`).
    pub(super) gpu_device_key: Option<u64>,
    /// Process-unique atlas identity for global GPU residency budgeting.
    pub(super) atlas_id: u64,
    /// Monotonic counter incremented whenever at-rest shelf compaction relocates live slots.
    layout_gen: u64,
    /// Page indices whose content, binding, or active state changed since the last GPU upload.
    pub(super) dirty_pages: Vec<usize>,
    /// Monotonic epoch bumped whenever any page is marked dirty.
    pub(super) dirty_epoch: u64,
    /// Monotonic epoch bumped on `invalidate()`, `clear()`, or full-sync transitions.
    pub(super) full_sync_epoch: u64,
    /// Freelist of inactive page indices for O(1) page slot reuse.
    pub(super) free_pages: Vec<usize>,
    /// True whenever any page may retain non-empty CPU `data` or `deferred_gpu_only_releases`.
    pub(super) has_cpu_page_data: bool,
    /// Slots marked `touched = true` in the current frame (O(visible) end_frame).
    pub(super) touched_slots: Vec<crate::slots::SlotKey>,
    /// Slots marked `shown = true` in the last completed frame (O(visible) end_frame / checks).
    pub(super) shown_slots: Vec<crate::slots::SlotKey>,
    /// Pages marked `touched = true` in the current frame.
    pub(super) touched_pages: Vec<usize>,
    /// Pages marked `shown = true` in the last completed frame.
    pub(super) shown_pages: Vec<usize>,
    /// O(1) index from `source_id` -> mip levels of standalone/block head slots in this atlas.
    pub(super) head_slots_by_source: HashMap<u64, Vec<usize>>,
    /// O(1) index from `source_id` -> mip levels of tail slots in this atlas.
    pub(super) tail_slots_by_source: HashMap<u64, Vec<usize>>,
    /// O(1) map from `(device_key, tail_page_id)` -> atlas page index for device-shared tail pages.
    pub(super) shared_tail_pages: HashMap<(u64, u64), usize>,
    /// Per-atlas cursor into `residency`'s monotonic eviction/drop event ring.
    pub(super) residency_event_cursor: u64,
    /// Count of live unmanaged (`Pixels` / non-head / non-tail) slots in this atlas.
    pub(super) unmanaged_slot_count: usize,
    /// Whether fallback per-atlas tail pages or unmanaged pages changed since last `sync_budget_pages`.
    pub(super) budget_pages_dirty: bool,
    /// Rust-heap gauge lease feeding `rune.image.caches` for CPU slot/page tables.
    gauge: procwatch::Lease,
    /// Frames copied in so far, so the idle meter sees new pixels in a slot it already drew.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub copies: u64,
    /// How long the last `place_at` call held `pixels.frame`.
    #[cfg(test)]
    pub(crate) last_lock_hold: std::time::Duration,
    /// Number of times `place_at_inner` acquired `pixels.inner.frame`.
    #[cfg(test)]
    pub(crate) frame_locks: u64,
}

impl ImageAtlas {
    /// Pauses (`true`) or resumes (`false`) every animated image evaluated through this atlas.
    ///
    /// Returns `true` when the paused state changed, or `false` when it was already `paused`.
    /// Unpaused (`false`) by default. While paused, timed placement calls hold each animated
    /// image's current frame (and newly inserted animated images hold their initial frame),
    /// return `None` for the next frame deadline, and skip background stream prefetches. Resuming
    /// re-anchors on the next timed animated draw so playback continues smoothly without
    /// fast-forwarding across the paused interval. Per-view [`AnimationControl`](crate::AnimationControl)
    /// pause flags are never mutated, so resuming the atlas never unpauses an individually paused
    /// view. Preserved across [`Self::clear`].
    pub fn set_animated_images_paused(&mut self, paused: bool) -> bool {
        self.anim_clock.set_paused(paused)
    }

    /// Whether animated images evaluated through this atlas are currently paused (`false` by
    /// default).
    #[inline]
    pub fn animated_images_paused(&self) -> bool {
        self.anim_clock.is_paused()
    }

    /// Queues `index` in `self.dirty_pages` (deduplicated) and advances `dirty_epoch`.
    #[inline]
    pub(super) fn mark_page_dirty(&mut self, index: usize) {
        if let Some(page) = self.pages.get_mut(index) {
            if !page.dirty_queued {
                page.dirty_queued = true;
                self.dirty_pages.push(index);
            }
            self.dirty_epoch = self.dirty_epoch.wrapping_add(1).max(1);
        }
    }

    /// Monotonic epoch advanced whenever any page's content, binding, or active state changes.
    #[doc(hidden)]
    #[inline]
    pub fn dirty_epoch(&self) -> u64 {
        self.dirty_epoch
    }

    /// Monotonic epoch advanced on `invalidate()`, `clear()`, or full-atlas resyncs.
    #[doc(hidden)]
    #[inline]
    pub fn full_sync_epoch(&self) -> u64 {
        self.full_sync_epoch
    }

    /// Drains the page indices changed since the last GPU upload into `out` in O(dirty) time.
    #[doc(hidden)]
    pub fn take_dirty_pages(&mut self, out: &mut Vec<usize>) {
        out.clear();
        for index in self.dirty_pages.drain(..) {
            if let Some(page) = self.pages.get_mut(index) {
                page.dirty_queued = false;
                out.push(index);
            }
        }
    }

    /// Total slot-table scan visits performed on this atlas (test hook for O(visible) assertions).
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    pub fn slot_visits(&self) -> usize {
        self.slots.visits()
    }

    #[inline]
    pub(super) fn touch_page(&mut self, page_idx: usize) {
        if let Some(page) = self.pages.get_mut(page_idx)
            && !page.touched
        {
            page.touched = true;
            self.touched_pages.push(page_idx);
        }
    }

    #[inline]
    pub(super) fn touch_slot_key(&mut self, key: crate::slots::SlotKey) -> Option<usize> {
        let frame = self.frame;
        let (was_touched, page_idx) = {
            let slot = self.slots.get_mut(&key)?;
            let was = slot.touched;
            slot.touched = true;
            slot.last_frame = frame;
            (was, slot.page)
        };
        if !was_touched {
            self.touched_slots.push(key);
        }
        self.touch_page(page_idx);
        Some(page_idx)
    }

    fn index_slot_kind(&mut self, key: crate::slots::SlotKey, page_idx: usize) {
        let Some(page) = self.pages.get(page_idx) else { return };
        if page.is_standalone_image() {
            let list = self.head_slots_by_source.entry(key.0).or_default();
            if !list.contains(&key.1) {
                list.push(key.1);
            }
        } else if page.is_tail_page() {
            let list = self.tail_slots_by_source.entry(key.0).or_default();
            if !list.contains(&key.1) {
                list.push(key.1);
            }
        } else {
            self.unmanaged_slot_count = self.unmanaged_slot_count.saturating_add(1);
            self.budget_pages_dirty = true;
        }
    }

    fn unindex_slot_kind(&mut self, key: crate::slots::SlotKey, page_idx: usize) {
        let Some(page) = self.pages.get(page_idx) else { return };
        if page.is_standalone_image() {
            if let Some(list) = self.head_slots_by_source.get_mut(&key.0) {
                list.retain(|&lv| lv != key.1);
                if list.is_empty() {
                    self.head_slots_by_source.remove(&key.0);
                }
            }
        } else if page.is_tail_page() {
            if let Some(list) = self.tail_slots_by_source.get_mut(&key.0) {
                list.retain(|&lv| lv != key.1);
                if list.is_empty() {
                    self.tail_slots_by_source.remove(&key.0);
                }
            }
        } else {
            self.unmanaged_slot_count = self.unmanaged_slot_count.saturating_sub(1);
            self.budget_pages_dirty = true;
        }
    }

    pub(super) fn insert_indexed_slot(&mut self, key: crate::slots::SlotKey, slot: Slot) {
        let new_page = slot.page;
        let touched = slot.touched;
        if let Some(old) = self.slots.remove(&mut self.pages, &key) {
            self.unindex_slot_kind(key, old.page);
        }
        self.slots.insert(&mut self.pages, key, slot);
        self.index_slot_kind(key, new_page);
        if touched {
            self.touched_slots.push(key);
            self.touch_page(new_page);
        }
    }

    pub(super) fn remove_indexed_slot(&mut self, key: &crate::slots::SlotKey) -> Option<Slot> {
        let old = self.slots.remove(&mut self.pages, key)?;
        self.unindex_slot_kind(*key, old.page);
        Some(old)
    }

    pub(super) fn pop_free_page(&mut self) -> Option<usize> {
        while let Some(idx) = self.free_pages.pop() {
            if idx < self.pages.len()
                && !self.pages[idx].is_active()
                && !self.is_budget_page_deferred(idx)
            {
                return Some(idx);
            }
        }
        None
    }

    pub(super) fn empty_page_at(&mut self, index: usize) {
        let Some(page) = self.pages.get(index) else { return };
        if !page.is_active() {
            return;
        }
        if let Some(shared) = page.shared_tail_ref() {
            let key = (shared.device_key, shared.tail_page_id);
            if self.shared_tail_pages.get(&key).copied() == Some(index) {
                self.shared_tail_pages.remove(&key);
            }
        } else if page.is_tail_page() || !page.is_standalone_image() {
            self.budget_pages_dirty = true;
        }
        self.pages[index].empty();
        self.free_pages.push(index);
        self.mark_page_dirty(index);
    }

    /// Rebuilds the O(1) source/free/shown indices after a full-retain maintenance pass
    /// (`rest`, `trim_unused`, non-budgeted `end_frame`, or event-ring overflow resync).
    pub(super) fn rebuild_budget_indices(&mut self) {
        self.head_slots_by_source.clear();
        self.tail_slots_by_source.clear();
        self.shared_tail_pages.clear();
        self.free_pages.clear();
        self.shown_slots.clear();
        self.touched_slots.clear();
        self.shown_pages.clear();
        self.touched_pages.clear();
        self.unmanaged_slot_count = 0;
        self.has_cpu_page_data = false;
        for (idx, page) in self.pages.iter().enumerate() {
            if !page.is_active() {
                self.free_pages.push(idx);
                continue;
            }
            if !page.data().is_empty() || !page.deferred_gpu_only_releases.is_empty() {
                self.has_cpu_page_data = true;
            }
            if let Some(shared) = page.shared_tail_ref() {
                self.shared_tail_pages
                    .insert((shared.device_key, shared.tail_page_id), idx);
            }
            if page.shown {
                self.shown_pages.push(idx);
            }
            if page.touched {
                self.touched_pages.push(idx);
            }
        }
        for (&key, slot) in self.slots.iter() {
            let page = &self.pages[slot.page];
            if page.is_standalone_image() {
                let list = self.head_slots_by_source.entry(key.0).or_default();
                if !list.contains(&key.1) {
                    list.push(key.1);
                }
            } else if page.is_tail_page() {
                let list = self.tail_slots_by_source.entry(key.0).or_default();
                if !list.contains(&key.1) {
                    list.push(key.1);
                }
            } else {
                self.unmanaged_slot_count = self.unmanaged_slot_count.saturating_add(1);
            }
            if slot.shown {
                self.shown_slots.push(key);
            }
            if slot.touched {
                self.touched_slots.push(key);
            }
        }
        self.budget_pages_dirty = true;
    }

    /// Associates this atlas with a live off-UI-thread GPU upload worker (`Some(device_key)`) or
    /// clears the association (`None` on CPU fallback or device loss).
    #[doc(hidden)]
    #[inline]
    pub fn set_gpu_device_key(&mut self, key: Option<u64>) {
        let old_scope = self.budget_scope();
        self.gpu_device_key = key;
        let new_scope = self.budget_scope();
        if old_scope != new_scope && crate::residency::gpu_budget_active() {
            crate::residency::migrate_scope(old_scope, new_scope);
        }
    }

    /// Active off-UI-thread GPU upload worker device key associated with this atlas, if any.
    #[doc(hidden)]
    #[inline]
    pub fn gpu_device_key(&self) -> Option<u64> {
        self.gpu_device_key
    }

    /// The atlas origin and size of `pixels`, copying a new frame in when it changed. None while
    /// it's empty or doesn't fit.
    pub fn place(&mut self, pixels: &Pixels, drawn: [f32; 2]) -> Option<Placed> {
        self.place_at(pixels, drawn, None).map(|(placed, _)| placed)
    }

    /// [`Self::place`] at `now` on the animation clock: an animated image shows the frame for
    /// the time since it was first drawn here, and says when (on the same clock) the next one
    /// shows, or `None` for a still or an animation that has stopped. `None` for `now` shows
    /// an animation's first frame.
    #[doc(hidden)]
    pub fn place_at(&mut self, pixels: &Pixels, drawn: [f32; 2], now: Option<f64>) -> Option<(Placed, Option<f64>)> {
        self.place_at_filtered(pixels, drawn, now, ImageFilter::Linear)
    }

    /// [`Self::place_at`] with an explicit sampling filter: [`ImageFilter::Nearest`] selects mip
    /// level 0 (the highest level within `max_side()`) instead of linear-prefiltered downsampled
    /// mips so crisp pixel edges stay sharp even when scaled down.
    #[doc(hidden)]
    pub fn place_at_filtered(
        &mut self,
        pixels: &Pixels,
        drawn: [f32; 2],
        now: Option<f64>,
        filter: ImageFilter,
    ) -> Option<(Placed, Option<f64>)> {
        self.place_at_inner(pixels, drawn, now, filter, |_| {}).map(|(p, next, _)| (p, next))
    }

    /// [`Self::place_at_filtered`] also returning a [`Held`] token for still images (`None` for
    /// animations) so paint keep can verify and touch the slot without re-placing.
    #[doc(hidden)]
    pub fn place_at_filtered_held(
        &mut self,
        pixels: &Pixels,
        drawn: [f32; 2],
        now: Option<f64>,
        filter: ImageFilter,
    ) -> Option<(Placed, Option<f64>, Option<Held>)> {
        self.place_at_inner(pixels, drawn, now, filter, |_| {})
    }

    #[cfg(test)]
    pub(crate) fn place_at_with_copy_hook(
        &mut self,
        pixels: &Pixels,
        drawn: [f32; 2],
        now: Option<f64>,
        on_copy_row: impl FnMut(usize),
    ) -> Option<(Placed, Option<f64>)> {
        self.place_at_inner(pixels, drawn, now, ImageFilter::Linear, on_copy_row).map(|(p, next, _)| (p, next))
    }

    fn place_at_inner(
        &mut self,
        pixels: &Pixels,
        drawn: [f32; 2],
        now: Option<f64>,
        filter: ImageFilter,
        mut on_copy_row: impl FnMut(usize),
    ) -> Option<(Placed, Option<f64>, Option<Held>)> {
        let limit = max_side();
        let existing_slot = if let Some(slot) = self.slots.get_mut(&(pixels.id, 0)) {
            if slot.static_rgba
                && !slot.relocate
                && slot.w <= limit
                && slot.h <= limit
                && slot.generation != 0
                && pixels.inner.generation.load(Ordering::Acquire) == slot.generation
            {
                let was_touched = slot.touched;
                slot.touched = true;
                slot.last_frame = self.frame;
                let page_idx = slot.page;
                let placed = Placed { rect: [slot.x, slot.y, slot.w, slot.h], page: page_idx, premultiplied: false, gamut: slot.gamut, linear: false };
                let held = Some(Held { id: pixels.id, level: 0, generation: slot.generation, limit, placed });
                if !was_touched {
                    self.touched_slots.push((pixels.id, 0));
                }
                self.touch_page(page_idx);
                #[cfg(test)]
                { self.last_lock_hold = std::time::Duration::ZERO; }
                return Some((placed, None, held));
            }
            (!slot.relocate && slot.generation != 0).then_some((slot.w, slot.h, slot.generation))
        } else {
            None
        };
        #[cfg(test)]
        let lock_start = rune_core::time::now();
        #[cfg(test)]
        { self.frame_locks += 1; }
        let (frame_w, frame_h, generation, data, dirty_rects) = {
            let frame = pixels.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            if frame.width == 0 || frame.height == 0 || frame.width > crate::MAX_SIDE || frame.height > crate::MAX_SIDE {
                #[cfg(test)]
                { self.last_lock_hold = lock_start.elapsed(); }
                return None;
            }
            let dirty_rects = match (&frame.data, existing_slot) {
                (FrameData::Rgba(..), Some((sw, sh, sgen)))
                    if sw == frame.width && sh == frame.height && sgen != frame.generation =>
                {
                    frame.dirty.rects_since(sgen, frame.width, frame.height)
                }
                _ => None,
            };
            (frame.width, frame.height, frame.generation, frame.data.clone(), dirty_rects)
        };
        #[cfg(test)]
        { self.last_lock_hold = lock_start.elapsed(); }
        let (mut w, mut h) = (frame_w, frame_h);
        let mut level = 0;
        let mut shown = 0;
        let mut next = None;
        let mut animated = false;
        let mut stream_frame: Option<Arc<[crate::Mip]>> = None;
        let premultiplied = matches!(data, FrameData::Mips(_) | FrameData::GpuOnly { .. });
        let static_rgba = matches!(data, FrameData::Rgba(..) | FrameData::SharedRgba(..));
        let gamut = data.gamut();
        enum MipSource<'a> {
            Chain(&'a crate::MipChain),
            Slice(&'a [crate::Mip]),
            Raw(&'a [u8]),
        }
        enum BlockDispatch {
            Retained(Arc<crate::Decoded>),
            GpuOnly(Arc<crate::GpuOnlyImage>, Option<Arc<crate::Decoded>>, crate::blocks::BlockGpuOnlyMeta),
        }
        let block_dispatch = match &data {
            FrameData::Mips(decoded) if decoded.blocks.is_some() => Some(BlockDispatch::Retained(Arc::clone(decoded))),
            FrameData::GpuOnly { handle, decoded } if handle.meta.block.is_some() => Some(BlockDispatch::GpuOnly(
                Arc::clone(handle),
                decoded.clone(),
                handle.meta.block.unwrap(),
            )),
            _ => None,
        };
        let mut pre_uploaded = false;
        if let Some(g) = pixels.gpu_slot() {
            match self.gpu_device_key {
                Some(key) => {
                    pre_uploaded = g.get_handle(key, generation).is_some();
                }
                None => {
                    if let Some((dev_key, _)) = g.get_any_live_handle(generation) {
                        pre_uploaded = true;
                        if crate::residency::gpu_budget_active() {
                            self.set_gpu_device_key(Some(dev_key));
                        }
                    } else if crate::residency::gpu_budget_active()
                        && let Some(tail) = g.get_any_live_tail(generation)
                    {
                        self.set_gpu_device_key(Some(tail.device_key));
                    }
                }
            }
        }
        if crate::residency::gpu_budget_active()
            && pixels.gpu_slot().is_some()
            && let Some(placed) =
                self.try_place_budgeted(pixels, drawn, filter, limit, generation, &data, pre_uploaded)
        {
            return placed;
        }
        if let Some(dispatch) = block_dispatch {
            let mut block_pre_uploaded = pre_uploaded;
            if !block_pre_uploaded
                && self.backing == Backing::Gpu
                && let Some(device_key) = self.gpu_device_key
                && crate::gpu_upload::has_live_uploader(device_key)
                && !self.has_uploaded_block_sibling(pixels.id, generation)
                && crate::gpu_upload::dispatch_gpu_upload_for_pixels(pixels, device_key)
            {
                if pixels
                    .gpu_slot()
                    .is_some_and(|g| g.get_handle(device_key, generation).is_some())
                {
                    block_pre_uploaded = true;
                } else {
                    return None;
                }
            }
            return match dispatch {
                BlockDispatch::Retained(decoded) => {
                    let blocks = decoded.blocks.as_deref().unwrap();
                    self.place_block_image(pixels, drawn, filter, limit, generation, data, blocks, decoded.gamut)
                }
                BlockDispatch::GpuOnly(handle, decoded, bmeta) => self.place_block_gpu_only(
                    pixels,
                    drawn,
                    filter,
                    limit,
                    generation,
                    data,
                    &handle,
                    decoded.as_ref(),
                    bmeta,
                    block_pre_uploaded,
                ),
            };
        }
        // Standalone per-image multi-mip RGBA8 placement for decoded still images above the
        // small-image threshold (> 256 px) or explicitly warmed with `Image::warm()`.
        enum StandaloneDispatch {
            Retained(Arc<crate::Decoded>),
            GpuOnly(Arc<crate::GpuOnlyImage>, Option<Arc<crate::Decoded>>),
        }
        let standalone_dispatch = match &data {
            FrameData::Mips(decoded)
                if decoded.motion.is_none()
                    && decoded.size().is_some_and(|[bw, bh]| {
                        pre_uploaded || crate::gpu_upload::is_standalone_size(bw, bh)
                    }) =>
            {
                Some(StandaloneDispatch::Retained(Arc::clone(decoded)))
            }
            FrameData::GpuOnly { handle, decoded }
                if pre_uploaded
                    || crate::gpu_upload::is_standalone_size(
                        handle.meta.size[0],
                        handle.meta.size[1],
                    ) =>
            {
                Some(StandaloneDispatch::GpuOnly(Arc::clone(handle), decoded.clone()))
            }
            _ => None,
        };
        if let Some(dispatch) = standalone_dispatch {
            return match dispatch {
                StandaloneDispatch::Retained(decoded) => {
                    let base_size = decoded.size()?;
                    let (lv, mw, mh) = decoded.mips.pick_level(drawn, filter, limit);
                    let mut pre = pre_uploaded;
                    if self.defer_standalone_upload(pixels, generation, &mut pre) {
                        return None;
                    }
                    self.place_standalone_image(
                        pixels,
                        base_size,
                        decoded.mips.len(),
                        lv,
                        mw,
                        mh,
                        limit,
                        generation,
                        decoded.gamut,
                        Some(data),
                        pre,
                    )
                }
                StandaloneDispatch::GpuOnly(handle, Some(decoded)) => {
                    let base_size = handle.meta.size;
                    let (lv, mw, mh) = decoded.mips.pick_level(drawn, filter, limit);
                    let mut pre = pre_uploaded;
                    if self.defer_standalone_upload(pixels, generation, &mut pre) {
                        return None;
                    }
                    self.place_standalone_image(
                        pixels,
                        base_size,
                        decoded.mips.len(),
                        lv,
                        mw,
                        mh,
                        limit,
                        generation,
                        decoded.gamut,
                        Some(data),
                        pre,
                    )
                }
                StandaloneDispatch::GpuOnly(handle, None) => self.place_standalone_gpu_only(
                    pixels,
                    drawn,
                    filter,
                    limit,
                    generation,
                    &handle,
                    pre_uploaded,
                ),
            };
        }
        let source: MipSource<'_> = match &data {
            FrameData::Mips(decoded) => {
                animated = decoded.motion.is_some();
                let selected = match (&decoded.motion, &pixels.control, now) {
                    (Some(motion), Some(control), now) => {
                        let sample = now.map(|t| self.anim_clock.sample(t));
                        let eff_now = sample.map(|s| s.eff);
                        let paused = sample.map_or_else(|| self.anim_clock.is_frozen(), |s| s.paused);
                        let stamp = self.anim_clock.stamp();
                        if motion.is_stream_backed() {
                            self.starts.entry(pixels.id).or_insert_with(|| AnimTrack::new(eff_now.unwrap_or(0.0), motion));
                        }
                        let (target_level, mw, mh) = decoded.mips.pick_level(drawn, filter, limit);
                        let existing = self.slots.get(&(pixels.id, target_level))
                            .filter(|s| s.generation == generation && s.w == mw && s.h == mh && !s.relocate)
                            .map(|s| s.frame);
                        let (i, change, streamed) = control.select_for_atlas(motion, eff_now, existing, &pixels.source, paused, Some(stamp));
                        (shown, next) = (i, change.zip(sample).map(|(at, s)| s.to_raw(at)));
                        if let Some(arc) = streamed { MipSource::Slice(&stream_frame.insert(arc)[..]) }
                        else if existing == Some(i) { MipSource::Chain(&decoded.mips) }
                        else { MipSource::Chain(motion.eager_frame(&decoded.mips, i)) }
                    }
                    (Some(motion), None, Some(now)) => {
                        let sample = self.anim_clock.sample(now);
                        let start = self.starts.entry(pixels.id).or_insert_with(|| AnimTrack::new(sample.eff, motion)).start;
                        if sample.paused {
                            let (target_level, mw, mh) = decoded.mips.pick_level(drawn, filter, limit);
                            let existing = self.slots.get(&(pixels.id, target_level))
                                .filter(|s| s.generation == generation && s.w == mw && s.h == mh && !s.relocate)
                                .map(|s| s.frame);
                            let (i, streamed) = motion.select_paused(sample.eff - start, existing, &pixels.source);
                            (shown, next) = (i, None);
                            if let Some(arc) = streamed { MipSource::Slice(&stream_frame.insert(arc)[..]) }
                            else if existing == Some(i) { MipSource::Chain(&decoded.mips) }
                            else { MipSource::Chain(motion.eager_frame(&decoded.mips, i)) }
                        } else {
                            let (i, change, streamed) = motion.select(sample.eff - start);
                            (shown, next) = (i, change.map(|t| sample.to_raw(start + t)));
                            if let Some(arc) = streamed { MipSource::Slice(&stream_frame.insert(arc)[..]) }
                            else { MipSource::Chain(motion.eager_frame(&decoded.mips, i)) }
                        }
                    }
                    _ => MipSource::Chain(&decoded.mips),
                };
                match selected {
                    MipSource::Chain(chain) => {
                        let (lv, mw, mh) = chain.pick_level(drawn, filter, limit);
                        if lv >= chain.len() { return None; }
                        level = lv;
                        (w, h) = (mw, mh);
                    }
                    MipSource::Slice(mips) => {
                        let base = mips.first()?;
                        let (lv, _, _) = crate::mips::pick_mip_level_for_size(base.width, base.height, drawn, filter, limit);
                        level = lv.min(mips.len().saturating_sub(1));
                        (w, h) = (mips[level].width, mips[level].height);
                    }
                    MipSource::Raw(_) => unreachable!(),
                }
                selected
            }
            FrameData::GpuOnly { handle, decoded } => match decoded {
                Some(decoded) => {
                    let (lv, mw, mh) = decoded.mips.pick_level(drawn, filter, limit);
                    if lv >= decoded.mips.len() { return None; }
                    level = lv;
                    (w, h) = (mw, mh);
                    MipSource::Chain(&decoded.mips)
                }
                None => {
                    let (lv, mw, mh) = handle.meta.pick_level(drawn, filter, limit);
                    if lv >= handle.meta.mip_count() || mw > limit || mh > limit { return None; }
                    level = lv;
                    (w, h) = (mw, mh);
                    let key = (pixels.id, level);
                    if let Some(slot) = self.slots.get_mut(&key)
                        .filter(|s| s.w == w && s.h == h && s.generation == generation && s.frame == 0)
                    {
                        if slot.relocate && !slot.touched {
                            handle.request_reload();
                        }
                        let was_touched = slot.touched;
                        slot.touched = true;
                        slot.last_frame = self.frame;
                        let page_idx = slot.page;
                        let placed = Placed { rect: [slot.x, slot.y, w, h], page: page_idx, premultiplied: true, gamut, linear: false };
                        let held = (!slot.relocate).then_some(Held { id: pixels.id, level, generation, limit, placed });
                        if !was_touched {
                            self.touched_slots.push(key);
                        }
                        self.touch_page(page_idx);
                        self.sync_gauge();
                        return Some((placed, None, held));
                    }
                    handle.request_reload();
                    return None;
                }
            },
            FrameData::Rgba(rgba, _) => MipSource::Raw(rgba),
            FrameData::SharedRgba(rgba, _) => MipSource::Raw(rgba),
            FrameData::Empty => return None,
        };
        if w > limit || h > limit { return None; }
        let key = (pixels.id, level);
        if self.slots.get(&key).is_some_and(|s| s.w != w || s.h != h)
            && let Some(old) = self.remove_indexed_slot(&key)
        {
            if old.touched {
                self.deferred_this_frame.push((old.page, old.x, old.y, old.w));
            } else {
                self.pages[old.page].free_rect(old.x, old.y, old.w);
            }
        } else if let Some((cur_page, cur_y)) = self.slots.get(&key).and_then(|s| (s.relocate && !s.touched).then_some((s.page, s.y))) {
            let moved = if cur_page >= IMAGE_ATLAS_MAX_PAGES {
                self.try_allocate_within(w, h, IMAGE_ATLAS_MAX_PAGES, true)
            } else {
                self.pages[cur_page].allocate_below(w, h, cur_y).map(|(x, y)| (cur_page, x, y))
            };
            if let Some((page, x, y)) = moved {
                if let Some(old) = self.remove_indexed_slot(&key) {
                    if old.shown {
                        self.deferred_prev_frame.push((old.page, old.x, old.y, old.w));
                    } else {
                        self.pages[old.page].free_rect(old.x, old.y, old.w);
                    }
                }
                self.insert_indexed_slot(key, Slot {
                    page, x, y, w, h, generation: 0, upload_rev: 0, frame: 0,
                    live: Arc::downgrade(&pixels.inner),
                    shown: false, touched: false, last_frame: self.frame, relocate: false,
                    gamut: crate::ColorGamut::Srgb, static_rgba: false,
                });
            } else if let Some(slot) = self.slots.get_mut(&key) {
                slot.relocate = false;
            }
        }
        if !self.slots.contains_key(&key) {
            let (page, x, y) = self.allocate(w, h);
            self.insert_indexed_slot(key, Slot {
                page, x, y, w, h, generation: 0, upload_rev: 0, frame: 0,
                live: Arc::downgrade(&pixels.inner),
                shown: false, touched: false, last_frame: self.frame, relocate: false,
                gamut: crate::ColorGamut::Srgb, static_rgba: false,
            });
        }
        let touched_page = self.touch_slot_key(key).unwrap();
        let slot = self.slots.get_mut(&key).unwrap();
        if slot.generation != generation || slot.frame != shown {
            let prev_gen = slot.generation;
            self.next_upload_rev = self.next_upload_rev.wrapping_add(1).max(1);
            slot.upload_rev = self.next_upload_rev;
            slot.generation = generation;
            slot.frame = shown;
            slot.gamut = gamut;
            slot.static_rgba = static_rgba;
            #[cfg(debug_assertions)]
            { self.copies += 1; }
            let partial = dirty_rects.filter(|_| level == 0 && shown == 0 && prev_gen != 0);
            let page = &mut self.pages[slot.page];
            let slot_rect = [slot.x, slot.y, slot.w, slot.h];
            if !page.data().is_empty() {
                let bytes: &[u8] = match source {
                    MipSource::Chain(chain) => &chain.get(level)?.pixels,
                    MipSource::Slice(mips) => &mips[level].pixels,
                    MipSource::Raw(rgba) => rgba,
                };
                if let Some(rects) = partial {
                    for r in rects { page.copy_subrect_cpu(slot_rect, r, bytes, &mut on_copy_row); }
                } else {
                    page.copy_subrect_cpu(slot_rect, [0, 0, w, h], bytes, &mut on_copy_row);
                }
                if let FrameData::GpuOnly { handle, decoded: Some(decoded) } = &data {
                    page.record_cpu_gpu_only_write(slot_rect, handle, decoded);
                }
            } else if let Some(rects) = partial {
                let bytes: &[u8] = match source {
                    MipSource::Chain(chain) => &chain.get(level)?.pixels,
                    MipSource::Slice(mips) => &mips[level].pixels,
                    MipSource::Raw(rgba) => rgba,
                };
                for r in rects {
                    let [rx, ry, rw, rh] = r;
                    let patch = crate::pixels::extract_subrect(bytes, w, r);
                    page.queue_pending(crate::shelf::PendingWrite {
                        x: slot.x + rx, y: slot.y + ry, w: rw, h: rh,
                        slot_x: slot.x, slot_y: slot.y, slot_w: slot.w, slot_h: slot.h,
                        level: 0, frame: 0, data: crate::shelf::PendingData::Patch(patch),
                    });
                    page.mark_dirty_rows(slot.y + ry, slot.y + ry + rh);
                }
            } else {
                #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
                let pending_data = match stream_frame {
                    Some(mips) => crate::shelf::PendingData::StreamFrame(mips),
                    None => crate::shelf::PendingData::Frame(data),
                };
                #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
                let pending_data = {
                    let _ = stream_frame;
                    crate::shelf::PendingData::Frame(data)
                };
                page.queue_pending(crate::shelf::PendingWrite {
                    x: slot.x, y: slot.y, w, h,
                    slot_x: slot.x, slot_y: slot.y, slot_w: slot.w, slot_h: slot.h,
                    level, frame: shown, data: pending_data,
                });
                page.mark_dirty_rows(slot.y, slot.y + h);
            }
            if !page.data().is_empty() || !page.deferred_gpu_only_releases.is_empty() {
                self.has_cpu_page_data = true;
            }
            self.mark_page_dirty(touched_page);
        }
        let slot = self.slots.get(&key).unwrap();
        let placed = Placed { rect: [slot.x, slot.y, w, h], page: slot.page, premultiplied, gamut, linear: false };
        let held = (!animated).then_some(Held { id: pixels.id, level, generation, limit, placed });
        self.sync_gauge();
        Some((placed, next, held))
    }

    /// Returns a lossless content tag `(pixels_id, upload_rev)` for a slot placed by
    /// `place_at*` on `pixels`, without locking `pixels`.
    #[doc(hidden)]
    pub fn placed_version(&self, pixels: &Pixels, placed: &Placed) -> (u64, u64) {
        for level in 0..16 {
            if let Some(slot) = self.slots.get(&(pixels.id, level))
                && slot.page == placed.page
                && [slot.x, slot.y, slot.w, slot.h] == placed.rect
            {
                return (pixels.id, slot.upload_rev);
            }
        }
        (pixels.id, 0)
    }

    /// Populates `out` with the lossless content tags of every live, in-bounds slot currently
    /// resident on active `page`, so renderers can verify a slot has actually been uploaded
    /// before binding or sampling it in custom element shaders.
    #[doc(hidden)]
    pub fn collect_page_slot_tags(&self, page: usize, out: &mut Vec<(u64, u64)>) {
        out.clear();
        let Some(p) = self.pages.get(page) else { return };
        if !p.is_active() {
            return;
        }
        if let Some(meta) = p.block_meta() {
            if meta.generation != 0 && p.source_upload_rev != 0 {
                out.push((meta.source_id, p.source_upload_rev));
            }
            return;
        }
        if let Some(meta) = p.standalone_meta() {
            if meta.generation != 0 && p.source_upload_rev != 0 {
                out.push((meta.source_id, p.source_upload_rev));
            }
            return;
        }
        for (&(id, _level), slot) in self.slots.iter() {
            if slot.page == page
                && slot.generation != 0
                && slot.upload_rev != 0
                && slot.x + slot.w <= p.width
                && slot.y + slot.h <= p.height
            {
                out.push((id, slot.upload_rev));
            }
        }
    }

    /// Whether placing the still image `held` describes would yield the same placement without
    /// copying or relocating, without touching the slot.
    #[doc(hidden)]
    pub fn can_hold(&self, held: &Held) -> bool {
        if max_side() != held.limit { return false; }
        let Some(slot) = self.slots.get(&(held.id, held.level)) else { return false; };
        slot.page == held.placed.page
            && [slot.x, slot.y, slot.w, slot.h] == held.placed.rect
            && slot.generation == held.generation
            && slot.frame == 0
            && !slot.relocate
            && self.is_held_budget_valid(held.id, slot.page, held.generation)
            && slot.live.upgrade().is_some_and(|i| i.generation.load(Ordering::Acquire) == held.generation)
    }

    /// Confirms `held` still sits unchanged in the atlas and marks its slot and page used this frame.
    #[doc(hidden)]
    pub fn hold(&mut self, held: &Held) -> bool {
        if !self.can_hold(held) { return false; }
        let Some(page) = self.touch_slot_key((held.id, held.level)) else { return false; };
        self.touch_held_budget_head(held.id, page, held.generation);
        true
    }

    /// Confirms every still image in `held` and marks all used this frame, or touches none if any fails.
    #[doc(hidden)]
    pub fn hold_all(&mut self, held: &[Held]) -> bool {
        if !held.iter().all(|h| self.can_hold(h)) { return false; }
        for h in held {
            if let Some(page) = self.touch_slot_key((h.id, h.level)) {
                self.touch_held_budget_head(h.id, page, h.generation);
            }
        }
        true
    }

    /// Whether the atlas currently holds a slot for `pixels` at mip `level`.
    #[doc(hidden)]
    pub fn has_slot(&self, pixels: &Pixels, level: usize) -> bool {
        self.slots.contains_key(&(pixels.id, level))
    }

    /// Monotonic generation incremented whenever at-rest shelf compaction relocates live slots.
    #[doc(hidden)]
    #[inline]
    pub fn layout_gen(&self) -> u64 {
        self.layout_gen
    }

    /// Whether every image slot drawn in the last frame still matches its live backing storage's
    /// generation, remains on frame 0 (static), and needs no overflow relocation.
    #[doc(hidden)]
    pub fn all_shown_current(&self) -> bool {
        self.shown_slots.iter().all(|&key @ (id, _)| {
            let Some(s) = self.slots.get(&key) else {
                return true;
            };
            !s.shown
                || (s.frame == 0
                    && !s.relocate
                    && !self.starts.contains_key(&id)
                    && s.live
                        .upgrade()
                        .is_some_and(|i| i.generation.load(Ordering::Acquire) == s.generation))
        })
    }

    /// Drops every page, slot and animation start, freeing all CPU image buffers. Returns whether
    /// the atlas held any pages or slots.
    pub fn clear(&mut self) -> bool {
        let had = !self.pages.is_empty() || !self.slots.is_empty() || !self.starts.is_empty();
        for (_, track) in self.starts.drain() {
            track.trim();
        }
        self.pages = Vec::new();
        self.slots.clear_and_shrink();
        self.starts = HashMap::new();
        self.deferred_this_frame = Vec::new();
        self.deferred_prev_frame = Vec::new();
        self.dirty_pages = Vec::new();
        self.dirty_epoch = self.dirty_epoch.wrapping_add(1).max(1);
        self.full_sync_epoch = self.full_sync_epoch.wrapping_add(1).max(1);
        self.free_pages = Vec::new();
        self.has_cpu_page_data = false;
        self.touched_slots = Vec::new();
        self.shown_slots = Vec::new();
        self.touched_pages = Vec::new();
        self.shown_pages = Vec::new();
        self.head_slots_by_source.clear();
        self.tail_slots_by_source.clear();
        self.shared_tail_pages.clear();
        self.residency_event_cursor = crate::residency::current_event_seq();
        self.unmanaged_slot_count = 0;
        self.budget_pages_dirty = false;
        crate::residency::unregister_atlas(self.atlas_id, self.budget_scope(), true);
        self.sync_gauge();
        had
    }

    /// Process-unique identifier for this `ImageAtlas` (used to pin drawn heads through GPU submit).
    #[doc(hidden)]
    #[inline]
    pub fn atlas_id(&self) -> u64 {
        self.atlas_id
    }
}

#[cfg(test)]
#[path = "atlas_tests.rs"]
mod atlas_tests;
#[cfg(test)]
#[path = "slots_tests.rs"]
mod slots_tests;
#[cfg(test)]
#[path = "atlas/trim_tests.rs"]
mod trim_tests;
