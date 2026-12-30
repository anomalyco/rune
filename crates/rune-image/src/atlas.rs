//! CPU/GPU page-backed RGBA atlas (`ImageAtlas`) placing `Pixels` slots across frames.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use rune_core::{FxHashMap, FxHashSet};

use crate::animated::clock::AnimClock;
use crate::pixels::{FrameData, Pixels};
use crate::place::ImageFilter;
use crate::slots::{Slot, SlotExposure, Slots};

mod allocate;
mod blocks;
mod budget;
mod capture;
mod dirty;
mod hold;
mod index;
mod latch;
mod lifecycle;
mod standalone;
mod tail;
mod upload;

pub use blocks::BlockUpload;
pub use crate::shelf::ImagePage;
pub use dirty::{DirtyAtlasRect, DirtyImages};
pub use standalone::StandaloneUpload;

pub const IMAGE_ATLAS_SIZE: u32 = 1024;
/// Maximum retained atlas pages when evicting unshown slots across frames (12 full 1024×1024 pages = 48 MiB).
pub const IMAGE_ATLAS_MAX_PAGES: usize = 12;
/// Maximum retained decoded pixel bytes across atlas pages (48 MiB: exact 12 × 4 MiB match).
pub const IMAGE_ATLAS_MAX_BYTES: usize = 48 * 1024 * 1024;
/// Maximum retained standalone per-image pages when evicting unshown slots (`12 + 128 = 140 <= 256`).
pub const IMAGE_ATLAS_MAX_STANDALONE_PAGES: usize = 128;
/// Maximum retained slot entries in the atlas (256 64×64 slots per page × 12 pages).
pub const IMAGE_ATLAS_MAX_SLOTS: usize = 3072;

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
/// Default per-frame byte budget for non-visible / deferred incremental shelf writes (2 MiB).
/// Visible current-frame writes always upload immediately regardless of this budget.
#[doc(hidden)]
pub const SHELF_UPLOAD_BUDGET_BYTES: usize = 2 * 1024 * 1024;
/// Unshown frames a live (`strong_count > 0`) slot on pages `0..IMAGE_ATLAS_MAX_PAGES` stays
/// resident before [`ImageAtlas::end_frame`] evicts it (~0.75 s at 120 Hz, ~1.5 s at 60 Hz),
/// keeping brief tab switches and flickers warm across pages without letting offscreen assets
/// fragment shelf pages indefinitely (still bounded by page/byte/slot caps and released
/// immediately on [`ImageAtlas::rest`]).
pub(crate) const UNSHOWN_GRACE_FRAMES: u64 = 90;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placed {
    pub rect: [u32; 4],
    pub page: usize,
    pub premultiplied: bool,
    pub gamut: crate::ColorGamut,
    pub linear: bool,
    pub opaque: bool,
}

/// Old and new atlas page and texel bounds of a live slot moved when [`ImageAtlas::rest`]
/// compacts shelf pages within or across pages.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RelocatedSlot {
    pub old_page: usize,
    pub new_page: usize,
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
    gpu_alloc_id: u64,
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
    starts: FxHashMap<u64, AnimTrack>,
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
    pub(super) gpu_pins: crate::gpu_upload::GpuPinSet,
    /// Process-unique atlas identity for global GPU residency budgeting.
    pub(super) atlas_id: u64,
    /// Monotonic counter incremented whenever at-rest shelf compaction relocates live slots.
    layout_gen: u64,
    /// Page indices whose content, binding, or active state changed since the last GPU upload.
    pub(super) dirty_pages: Vec<usize>,
    /// Set whenever a page is evicted, dropped, reset, or the whole atlas is invalidated/cleared,
    /// cleared on `take_dirty_pages`, forcing [`Self::dirty_images`] to return `DirtyImages::Whole`.
    pub(super) dirty_whole: bool,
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
    pub(super) touched_cached: Vec<(u64, u64, std::sync::Weak<crate::pixels::FrameInner>)>,
    pub(super) touched_cached_index: FxHashMap<u64, usize>,
    pub(super) shown_cached: Vec<(u64, u64, std::sync::Weak<crate::pixels::FrameInner>)>,
    /// O(1) index from `source_id` -> mip levels of standalone/block head slots in this atlas.
    pub(super) head_slots_by_source: FxHashMap<u64, Vec<usize>>,
    /// O(1) index from `source_id` -> mip levels of tail slots in this atlas.
    pub(super) tail_slots_by_source: FxHashMap<u64, Vec<usize>>,
    /// O(1) map from `(device_key, tail_page_id)` -> atlas page index for device-shared tail pages.
    pub(super) shared_tail_pages: FxHashMap<(u64, u64), usize>,
    /// Per-atlas cursor into `residency`'s monotonic eviction/drop event ring.
    pub(super) residency_event_cursor: u64,
    /// Disjoint index of live unmanaged (`Pixels` / non-head / non-tail) slots so budgeted
    /// `end_frame` never scans budgeted slots even when unmanaged shelf images coexist (#6505).
    pub(super) unmanaged_slots: FxHashSet<crate::slots::SlotKey>,
    /// Disjoint index of active unmanaged page indices.
    pub(super) unmanaged_pages: FxHashSet<usize>,
    /// Whether fallback per-atlas tail pages or unmanaged pages changed since last `sync_budget_pages`.
    pub(super) budget_pages_dirty: bool,
    /// True after non-budgeted mutations skip budget-only indices; triggers one rebuild on reactivation.
    pub(super) budget_indices_dirty: bool,
    budget_scratch: dirty::BudgetPlanScratch,
    /// Rust-heap gauge lease feeding `rune.image.caches` for CPU slot/page tables.
    gauge: procwatch::Lease,
    /// Frames copied in so far, used by the idle meter and tooltip overlay redraws to detect new
    /// atlas writes.
    #[doc(hidden)]
    pub copies: u64,
    /// How long the last `place_at` call held `pixels.frame`.
    #[cfg(test)]
    pub(crate) last_lock_hold: std::time::Duration,
    /// Number of times `place_at_inner` acquired `pixels.inner.frame`.
    #[cfg(test)]
    pub(crate) frame_locks: u64,
    #[cfg(all(any(test, feature = "test-hooks"), not(all(target_arch = "wasm32", target_os = "unknown"))))]
    pub(super) test_gpu_epoch: u64,
}

impl ImageAtlas {
    #[inline]
    pub(crate) fn gpu_budget_active(&self) -> bool {
        #[cfg(all(any(test, feature = "test-hooks"), not(all(target_arch = "wasm32", target_os = "unknown"))))]
        {
            let ae = crate::gpu_upload::test_scope::active_epoch();
            crate::residency::gpu_budget_active() && (ae == 0 || self.test_gpu_epoch == ae)
        }
        #[cfg(not(all(any(test, feature = "test-hooks"), not(all(target_arch = "wasm32", target_os = "unknown")))))]
        {
            crate::residency::gpu_budget_active()
        }
    }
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

    /// Associates this atlas with a live off-UI-thread GPU upload worker (`Some(device_key)`) or
    /// clears the association (`None` on CPU fallback or device loss).
    #[doc(hidden)]
    #[inline]
    pub fn set_gpu_device_key(&mut self, key: Option<u64>) {
        let old_scope = self.budget_scope();
        if self.gpu_device_key != key {
            if rune_core::render_used::image_used() { self.on_gpu_device_key_changed(key); }
            else { self.gpu_pins.set_empty_device(key); }
            self.gpu_device_key = key;
        }
        let new_scope = self.budget_scope();
        if rune_core::render_used::image_used() && old_scope != new_scope && self.gpu_budget_active() {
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
    #[inline] pub fn place(&mut self, pixels: &Pixels, drawn: [f32; 2]) -> Option<Placed> {
        self.place_at(pixels, drawn, None).map(|(placed, _)| placed)
    }

    /// [`Self::place`] at `now` on the animation clock: an animated image shows the frame for
    /// the time since it was first drawn here, and says when (on the same clock) the next one
    /// shows, or `None` for a still or an animation that has stopped. `None` for `now` shows
    /// an animation's first frame.
    #[doc(hidden)] #[inline]
    pub fn place_at(&mut self, pixels: &Pixels, drawn: [f32; 2], now: Option<f64>) -> Option<(Placed, Option<f64>)> {
        self.place_at_filtered(pixels, drawn, now, ImageFilter::Linear)
    }

    /// [`Self::place_at`] with an explicit sampling filter: [`ImageFilter::Nearest`] selects mip
    /// level 0 (the highest level within `max_side()`) instead of linear-prefiltered downsampled
    /// mips so crisp pixel edges stay sharp even when scaled down.
    #[doc(hidden)] #[inline]
    pub fn place_at_filtered(&mut self, pixels: &Pixels, drawn: [f32; 2], now: Option<f64>, filter: ImageFilter) -> Option<(Placed, Option<f64>)> {
        if !rune_core::render_used::image_used() {
            debug_assert!(false, "ImageAtlas::place_at_filtered called without mark_image()");
            return None;
        }
        self.place_at_inner(pixels, drawn, now, filter, &mut |_| {}, true).map(|(p, next, _)| (p, next))
    }

    /// [`Self::place_at_filtered`] also returning a [`Held`] token for still images (`None` for
    /// animations) so paint keep can verify and touch the slot without re-placing.
    #[doc(hidden)] #[inline]
    pub fn place_at_filtered_held(&mut self, pixels: &Pixels, drawn: [f32; 2], now: Option<f64>, filter: ImageFilter) -> Option<(Placed, Option<f64>, Option<Held>)> {
        if !rune_core::render_used::image_used() {
            debug_assert!(false, "ImageAtlas::place_at_filtered_held called without mark_image()");
            return None;
        }
        self.place_at_inner(pixels, drawn, now, filter, &mut |_| {}, true)
    }

    #[cfg(test)]
    pub(crate) fn place_at_with_copy_hook(
        &mut self,
        pixels: &Pixels,
        drawn: [f32; 2],
        now: Option<f64>,
        mut on_copy_row: impl FnMut(usize),
    ) -> Option<(Placed, Option<f64>)> {
        self.place_at_inner(pixels, drawn, now, ImageFilter::Linear, &mut on_copy_row, true).map(|(p, next, _)| (p, next))
    }

    #[inline(never)] fn place_at_inner(
        &mut self,
        pixels: &Pixels,
        drawn: [f32; 2],
        now: Option<f64>,
        filter: ImageFilter,
        on_copy_row: &mut dyn FnMut(usize), allow_reload: bool,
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
                slot.gpu_only_reloadable = pixels.inner.is_gpu_only_reloadable();
                let was_touched = slot.exposure.touch(true);
                slot.last_frame = self.frame;
                let page_idx = slot.page;
                let placed = Placed { rect: [slot.x, slot.y, slot.w, slot.h], page: page_idx, premultiplied: false, gamut: slot.gamut, linear: false, opaque: false };
                let held = Some(Held { id: pixels.id, level: 0, generation: slot.generation, gpu_alloc_id: 0, limit, placed });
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
        let static_rgba = matches!(data, FrameData::Rgba(..) | FrameData::SharedRgba(..) | FrameData::RgbaGpuOnly { .. });
        let gamut = data.gamut();
        let opaque = data.opaque();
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
                        if self.gpu_budget_active() {
                            self.set_gpu_device_key(Some(dev_key));
                        }
                    } else if self.gpu_budget_active()
                        && let Some(tail) = g.get_any_live_tail(generation)
                    {
                        self.set_gpu_device_key(Some(tail.device_key));
                    }
                }
            }
        }
        if self.gpu_budget_active()
            && pixels.gpu_slot().is_some()
            && let Some(placed) =
                self.try_place_budgeted(pixels, drawn, filter, limit, generation, &data, pre_uploaded)
        {
            return placed;
        }
        if let Some(dispatch) = block_dispatch {
            let mut block_pre_uploaded = pre_uploaded;
            self.pin_and_refresh_pre_uploaded(pixels, generation, &mut block_pre_uploaded);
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
                    self.mark_gpu_pin_deferred(pixels);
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
        // small-image threshold (> 512 px) or explicitly warmed with `Image::warm()`.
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
            self.pin_and_refresh_pre_uploaded(pixels, generation, &mut pre_uploaded);
            return match dispatch {
                StandaloneDispatch::Retained(decoded) => {
                    let base_size = decoded.size()?;
                    let (lv, mw, mh) = decoded.mips.pick_level(drawn, filter, limit);
                    let mut pre = pre_uploaded;
                    if self.defer_standalone_upload(pixels, generation, Some(&decoded), &mut pre) {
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
                        0,
                        decoded.gamut,
                        decoded.opaque,
                        Some(data),
                        pre,
                    )
                }
                StandaloneDispatch::GpuOnly(handle, Some(decoded)) => {
                    let base_size = handle.meta.size;
                    let (lv, mw, mh) = decoded.mips.pick_level(drawn, filter, limit);
                    let mut pre = pre_uploaded;
                    if self.defer_standalone_upload(pixels, generation, None, &mut pre) {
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
                        0,
                        decoded.gamut,
                        decoded.opaque,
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
                        if slot.relocate && !slot.exposure.is_touched() {
                            handle.request_reload();
                        }
                        let was_touched = slot.exposure.touch(true);
                        slot.last_frame = self.frame;
                        let page_idx = slot.page;
                        let placed = Placed { rect: [slot.x, slot.y, w, h], page: page_idx, premultiplied: true, gamut, linear: false, opaque };
                        let held = (!slot.relocate).then_some(Held { id: pixels.id, level, generation, gpu_alloc_id: 0, limit, placed });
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
            FrameData::RgbaGpuOnly { bytes, .. } => match bytes {
                Some(rgba) => MipSource::Raw(rgba.as_slice()),
                None => {
                    if w > limit || h > limit { return None; }
                    let key = (pixels.id, 0);
                    if let Some(slot) = self.slots.get_mut(&key)
                        .filter(|s| s.w == w && s.h == h && s.generation == generation && s.frame == 0)
                    {
                        slot.gpu_only_reloadable = pixels.inner.is_gpu_only_reloadable();
                        let need_relocate = slot.relocate && !slot.exposure.is_touched();
                        let was_touched = slot.exposure.touch(true);
                        slot.last_frame = self.frame;
                        let page_idx = slot.page;
                        let placed = Placed { rect: [slot.x, slot.y, w, h], page: page_idx, premultiplied: false, gamut, linear: false, opaque };
                        let held = (!slot.relocate).then_some(Held { id: pixels.id, level: 0, generation, gpu_alloc_id: 0, limit, placed });
                        if !was_touched { self.touched_slots.push(key); }
                        self.touch_page(page_idx);
                        self.sync_gauge();
                        if need_relocate { pixels.inner.request_gpu_only_reload(); }
                        return Some((placed, None, held));
                    }
                    if allow_reload {
                        pixels.inner.request_gpu_only_reload();
                        if pixels.inner.generation.load(Ordering::Acquire) != generation || !pixels.inner.is_gpu_only_released() { return self.place_at_inner(pixels, drawn, now, filter, on_copy_row, false); }
                    }
                    return None;
                }
            },
            FrameData::Empty => return None,
        };
        if w > limit || h > limit { return None; }
        let key = (pixels.id, level);
        let mut alloc_disjoint = false;
        if self.slots.get(&key).is_some_and(|s| s.w != w || s.h != h)
            && let Some(old) = self.remove_indexed_slot(&key)
        {
            if old.exposure.is_touched() {
                self.deferred_this_frame.push((old.page, old.x, old.y, old.w));
            } else {
                self.pages[old.page].free_rect(old.x, old.y, old.w);
            }
        } else if let Some((cur_page, cur_y)) = self.slots.get(&key).and_then(|s| (s.relocate && !s.exposure.is_touched()).then_some((s.page, s.y))) {
            let cutoff = self.non_standalone_slot_cutoff();
            let moved = if cur_page >= cutoff {
                self.try_allocate_within(w, h, cutoff, true)
            } else {
                self.pages[cur_page]
                    .allocate_below(w, h, cur_y)
                    .map(|(x, y, d)| (cur_page, x, y, d))
            };
            if let Some((page, x, y, disjoint)) = moved {
                alloc_disjoint = disjoint;
                if let Some(old) = self.remove_indexed_slot(&key) {
                    if old.exposure.is_shown() {
                        self.deferred_prev_frame.push((old.page, old.x, old.y, old.w));
                    } else {
                        self.pages[old.page].free_rect(old.x, old.y, old.w);
                    }
                }
                self.insert_indexed_slot(key, Slot {
                    page, x, y, w, h, generation: 0, gpu_alloc_id: 0, upload_rev: 0, frame: 0,
                    live: Arc::downgrade(&pixels.inner),
                    exposure: SlotExposure::Cold, last_frame: self.frame, relocate: false,
                    gamut: crate::ColorGamut::Srgb, static_rgba: false, gpu_only_reloadable: false,
                });
            } else if let Some(slot) = self.slots.get_mut(&key) {
                slot.relocate = false;
            }
        }
        if !self.slots.contains_key(&key) {
            let (page, x, y, disjoint) = self.allocate(w, h);
            alloc_disjoint = disjoint;
            self.insert_indexed_slot(key, Slot {
                page, x, y, w, h, generation: 0, gpu_alloc_id: 0, upload_rev: 0, frame: 0,
                live: Arc::downgrade(&pixels.inner),
                exposure: SlotExposure::Cold, last_frame: self.frame, relocate: false,
                gamut: crate::ColorGamut::Srgb, static_rgba: false, gpu_only_reloadable: false,
            });
        }
        let touched_page = self.touch_slot_key(key).unwrap();
        let slot = self.slots.get_mut(&key).unwrap();
        slot.gpu_only_reloadable = static_rgba && pixels.inner.is_gpu_only_reloadable();
        if slot.generation != generation || slot.frame != shown {
            let prev_gen = slot.generation;
            self.next_upload_rev = self.next_upload_rev.wrapping_add(1).max(1);
            slot.upload_rev = self.next_upload_rev;
            slot.generation = generation;
            slot.frame = shown;
            slot.gamut = gamut;
            slot.static_rgba = static_rgba;
            self.copies += 1;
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
                    for r in rects { page.copy_subrect_cpu(slot_rect, r, bytes, &mut *on_copy_row); }
                } else {
                    page.copy_subrect_cpu(slot_rect, [0, 0, w, h], bytes, on_copy_row);
                }
                if let FrameData::GpuOnly { handle, decoded: Some(decoded) } = &data {
                    page.record_cpu_gpu_only_write(slot_rect, handle, decoded);
                } else if let FrameData::RgbaGpuOnly { bytes: Some(rgba), .. } = &data {
                    page.record_cpu_gpu_only_pixels_write(slot_rect, rgba);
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
                        level: 0, frame: 0, disjoint: false, data: crate::shelf::PendingData::Patch(patch),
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
                let disjoint = prev_gen == 0 && alloc_disjoint;
                page.queue_pending(crate::shelf::PendingWrite {
                    x: slot.x, y: slot.y, w, h,
                    slot_x: slot.x, slot_y: slot.y, slot_w: slot.w, slot_h: slot.h,
                    level, frame: shown, disjoint, data: pending_data,
                });
                page.mark_dirty_rows(slot.y, slot.y + h);
            }
            if !page.data().is_empty() || !page.deferred_gpu_only_releases.is_empty() {
                self.has_cpu_page_data = true;
            }
            self.mark_page_dirty(touched_page);
        }
        let slot = self.slots.get(&key).unwrap();
        let placed = Placed { rect: [slot.x, slot.y, w, h], page: slot.page, premultiplied, gamut, linear: false, opaque };
        let held = (!animated).then_some(Held { id: pixels.id, level, generation, gpu_alloc_id: 0, limit, placed });
        self.sync_gauge();
        Some((placed, next, held))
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
