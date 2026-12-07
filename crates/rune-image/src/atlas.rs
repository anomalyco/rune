//! CPU/GPU page-backed RGBA atlas (`ImageAtlas`) placing `Pixels` slots across frames.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::pixels::{FrameData, Pixels};
use crate::place::ImageFilter;
use crate::slots::{Slot, Slots};

pub use crate::shelf::ImagePage;

pub const IMAGE_ATLAS_SIZE: u32 = 1024;
/// Maximum retained atlas pages when evicting unshown slots across frames.
pub const IMAGE_ATLAS_MAX_PAGES: usize = 10;
/// Maximum retained decoded pixel bytes across atlas pages (40 MiB: 10 full 1024×1024 pages).
pub const IMAGE_ATLAS_MAX_BYTES: usize = 40 * 1024 * 1024;
/// Maximum retained slot entries in the atlas.
pub const IMAGE_ATLAS_MAX_SLOTS: usize = 2560;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placed {
    pub rect: [u32; 4],
    pub page: usize,
    pub premultiplied: bool,
    pub gamut: crate::ColorGamut,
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

/// Animation playback clock anchor and optional handle to trim a streamed decoder when evicted.
struct AnimTrack {
    start: f64,
    #[cfg(not(target_arch = "wasm32"))]
    stream: Option<(u64, std::sync::Weak<crate::animated::StreamMotion>)>,
}

impl AnimTrack {
    fn new(start: f64, _motion: &crate::animated::Motion) -> Self {
        Self {
            start,
            #[cfg(not(target_arch = "wasm32"))]
            stream: _motion.stream_id().zip(_motion.stream_weak()),
        }
    }

    fn trim(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some((_, stream)) = &self.stream
            && let Some(stream) = stream.upgrade()
        {
            stream.trim();
        }
    }
}

/// Sampled logical timestamp from [`AnimClock`], converting effective deadlines back to raw
/// animation-clock time without floating-point drift on resume frames.
#[derive(Clone, Copy)]
struct ClockSample {
    eff: f64,
    raw_anchor: f64,
    eff_anchor: f64,
    paused: bool,
}

impl ClockSample {
    #[inline]
    fn to_raw(self, eff_deadline: f64) -> f64 {
        let mut raw = self.raw_anchor + (eff_deadline - self.eff_anchor);
        if raw.is_finite() && self.eff_anchor + (raw - self.raw_anchor) < eff_deadline {
            raw = raw.next_up();
        }
        raw
    }
}

/// Per-atlas animation clock gate that freezes animated image playback while paused and absorbs
/// the paused duration on the first timed animated draw after resume.
#[derive(Clone, Copy, Debug)]
enum AnimClock {
    Running {
        raw_anchor: f64,
        eff_anchor: f64,
        last_eff: Option<f64>,
    },
    Paused {
        frozen_eff: f64,
    },
    Resuming {
        frozen_eff: f64,
    },
}

impl Default for AnimClock {
    fn default() -> Self {
        Self::Running { raw_anchor: 0.0, eff_anchor: 0.0, last_eff: None }
    }
}

impl AnimClock {
    #[inline]
    fn is_paused(&self) -> bool {
        matches!(self, Self::Paused { .. })
    }

    fn set_paused(&mut self, paused: bool) -> bool {
        match (*self, paused) {
            (Self::Running { last_eff, .. }, true) => {
                *self = Self::Paused { frozen_eff: last_eff.unwrap_or(0.0) };
                true
            }
            (Self::Resuming { frozen_eff }, true) => {
                *self = Self::Paused { frozen_eff };
                true
            }
            (Self::Paused { frozen_eff }, false) => {
                *self = Self::Resuming { frozen_eff };
                true
            }
            (Self::Paused { .. }, true) | (Self::Running { .. } | Self::Resuming { .. }, false) => {
                false
            }
        }
    }

    fn sample(&mut self, now: f64) -> ClockSample {
        let now = if now.is_finite() { now } else { 0.0 };
        match self {
            Self::Running { raw_anchor, eff_anchor, last_eff } => {
                let eff = *eff_anchor + (now - *raw_anchor);
                *last_eff = Some(eff);
                ClockSample { eff, raw_anchor: *raw_anchor, eff_anchor: *eff_anchor, paused: false }
            }
            Self::Resuming { frozen_eff } => {
                let eff = *frozen_eff;
                *self = Self::Running { raw_anchor: now, eff_anchor: eff, last_eff: Some(eff) };
                ClockSample { eff, raw_anchor: now, eff_anchor: eff, paused: false }
            }
            Self::Paused { frozen_eff } => {
                ClockSample { eff: *frozen_eff, raw_anchor: now, eff_anchor: *frozen_eff, paused: true }
            }
        }
    }
}

/// Streaming buffers keep one slot. Static images keep a slot per sampled mip level.
#[derive(Default)]
pub struct ImageAtlas {
    pub pages: Vec<ImagePage>,
    pub(crate) slots: Slots,
    /// When each animated image drawn here started playing, on the effective animation clock: its
    /// first draw, kept while the atlas holds it.
    starts: HashMap<u64, AnimTrack>,
    /// Window-level pause clock gate for animated images drawn through this atlas.
    anim_clock: AnimClock,
    /// Monotonic frame counter advanced by `end_frame`, used for LRU eviction.
    frame: u64,
    /// Rects of touched slots replaced by a mid-frame resize, held until the frame finishes drawing.
    deferred_this_frame: Vec<(usize, u32, u32, u32)>,
    /// Deferred rects from the previous frame, released on the next `end_frame` or `rest`.
    deferred_prev_frame: Vec<(usize, u32, u32, u32)>,
    /// Page-backing mode: `Backing::Cpu` keeps `ImagePage::data`; `Backing::Gpu` drops it and
    /// uploads dirty rectangles directly from `Pixels`.
    backing: Backing,
    /// Frames copied in so far, so the idle meter sees new pixels in a slot it already drew.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub copies: u64,
    /// How long the last `place_at` call held `pixels.frame`.
    #[cfg(test)]
    pub(crate) last_lock_hold: std::time::Duration,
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
        let existing_slot = self.slots.get(&(pixels.id, 0))
            .filter(|s| !s.relocate && s.generation != 0)
            .map(|s| (s.w, s.h, s.generation));
        #[cfg(test)]
        let lock_start = rune_core::time::now();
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
        let limit = max_side();
        let (mut w, mut h) = (frame_w, frame_h);
        let mut level = 0;
        let mut shown = 0;
        let mut next = None;
        let mut animated = false;
        let mut stream_frame: Option<Arc<Vec<crate::Mip>>> = None;
        let premultiplied = matches!(data, FrameData::Mips(_));
        let gamut = data.gamut();
        let bytes: &[u8] = match &data {
            FrameData::Mips(decoded) => {
                animated = decoded.motion.is_some();
                let mips: &[crate::Mip] = match (&decoded.motion, &pixels.control, now) {
                    (Some(motion), Some(control), now) => {
                        let sample = now.map(|t| self.anim_clock.sample(t));
                        let eff_now = sample.map(|s| s.eff);
                        let paused = sample.map_or_else(|| self.anim_clock.is_paused(), |s| s.paused);
                        if motion.is_stream_backed() {
                            self.starts.entry(pixels.id).or_insert_with(|| AnimTrack::new(eff_now.unwrap_or(0.0), motion));
                        }
                        let target_level = crate::mips::pick_mip_level(&decoded.mips, drawn, filter, limit);
                        let (mw, mh) = (decoded.mips[target_level].width, decoded.mips[target_level].height);
                        let existing = self.slots.get(&(pixels.id, target_level))
                            .filter(|s| s.generation == generation && s.w == mw && s.h == mh && !s.relocate)
                            .map(|s| s.frame);
                        let (i, change, streamed) = control.select_for_atlas(motion, eff_now, existing, &pixels.source, paused);
                        (shown, next) = (i, change.zip(sample).map(|(at, s)| s.to_raw(at)));
                        if let Some(arc) = streamed { stream_frame.insert(arc).as_slice() }
                        else if existing == Some(i) { &decoded.mips[..] }
                        else { motion.eager_frame(&decoded.mips, i) }
                    }
                    (Some(motion), None, Some(now)) => {
                        let sample = self.anim_clock.sample(now);
                        let start = self.starts.entry(pixels.id).or_insert_with(|| AnimTrack::new(sample.eff, motion)).start;
                        if sample.paused {
                            let target_level = crate::mips::pick_mip_level(&decoded.mips, drawn, filter, limit);
                            let (mw, mh) = (decoded.mips[target_level].width, decoded.mips[target_level].height);
                            let existing = self.slots.get(&(pixels.id, target_level))
                                .filter(|s| s.generation == generation && s.w == mw && s.h == mh && !s.relocate)
                                .map(|s| s.frame);
                            let (i, streamed) = motion.select_paused(sample.eff - start, existing, &pixels.source);
                            (shown, next) = (i, None);
                            if let Some(arc) = streamed { stream_frame.insert(arc).as_slice() }
                            else if existing == Some(i) { &decoded.mips[..] }
                            else { motion.eager_frame(&decoded.mips, i) }
                        } else {
                            let (i, change, streamed) = motion.select(sample.eff - start);
                            (shown, next) = (i, change.map(|t| sample.to_raw(start + t)));
                            if let Some(arc) = streamed { stream_frame.insert(arc).as_slice() }
                            else { motion.eager_frame(&decoded.mips, i) }
                        }
                    }
                    _ => &decoded.mips[..],
                };
                level = crate::mips::pick_mip_level(mips, drawn, filter, limit);
                let mip = &mips[level];
                (w, h) = (mip.width, mip.height);
                &mip.pixels
            }
            FrameData::Rgba(rgba, _) => rgba,
            FrameData::SharedRgba(rgba, _) => rgba,
            FrameData::Empty => return None,
        };
        if w > limit || h > limit { return None; }
        let key = (pixels.id, level);
        if self.slots.get(&key).is_some_and(|s| s.w != w || s.h != h)
            && let Some(old) = self.slots.remove(&mut self.pages, &key)
        {
            if old.touched {
                self.deferred_this_frame.push((old.page, old.x, old.y, old.w));
            } else {
                self.pages[old.page].free_rect(old.x, old.y, old.w);
            }
        } else if self.slots.get(&key).is_some_and(|s| s.relocate && !s.touched) {
            if let Some((page, x, y)) = self.try_allocate_within(w, h, IMAGE_ATLAS_MAX_PAGES, true) {
                if let Some(old) = self.slots.remove(&mut self.pages, &key) {
                    self.pages[old.page].free_rect(old.x, old.y, old.w);
                }
                self.slots.insert(&mut self.pages, key, Slot {
                    page, x, y, w, h, generation: 0, frame: 0,
                    live: Arc::downgrade(&pixels.inner),
                    shown: false, touched: false, last_frame: self.frame, relocate: false,
                });
            } else if let Some(slot) = self.slots.get_mut(&key) {
                slot.relocate = false;
            }
        }
        if !self.slots.contains_key(&key) {
            let (page, x, y) = self.allocate(w, h);
            self.slots.insert(&mut self.pages, key, Slot {
                page, x, y, w, h, generation: 0, frame: 0,
                live: Arc::downgrade(&pixels.inner),
                shown: false, touched: false, last_frame: self.frame, relocate: false,
            });
        }
        let slot = self.slots.get_mut(&key).unwrap();
        slot.touched = true;
        slot.last_frame = self.frame;
        self.pages[slot.page].touched = true;
        if slot.generation != generation || slot.frame != shown {
            let prev_gen = slot.generation;
            slot.generation = generation;
            slot.frame = shown;
            #[cfg(debug_assertions)]
            { self.copies += 1; }
            let partial = dirty_rects.filter(|_| level == 0 && shown == 0 && prev_gen != 0);
            let page = &mut self.pages[slot.page];
            if !page.data.is_empty() {
                if let Some(rects) = partial {
                    for r in rects {
                        page.copy_subrect_cpu(slot.x, slot.y, w, r, bytes, &mut on_copy_row);
                    }
                } else {
                    page.copy_subrect_cpu(slot.x, slot.y, w, [0, 0, w, h], bytes, &mut on_copy_row);
                }
            } else if let Some(rects) = partial {
                for r in rects {
                    let [rx, ry, rw, rh] = r;
                    let patch = crate::pixels::extract_subrect(bytes, w, r);
                    page.queue_pending(crate::shelf::PendingWrite {
                        x: slot.x + rx,
                        y: slot.y + ry,
                        w: rw,
                        h: rh,
                        slot_x: slot.x,
                        slot_y: slot.y,
                        slot_w: slot.w,
                        level: 0,
                        frame: 0,
                        data: crate::shelf::PendingData::Patch(patch),
                    });
                    page.mark_dirty_rows(slot.y + ry, slot.y + ry + rh);
                }
            } else {
                #[cfg(not(target_arch = "wasm32"))]
                let pending_data = match stream_frame {
                    Some(mips) => crate::shelf::PendingData::StreamFrame(mips),
                    None => crate::shelf::PendingData::Frame(data),
                };
                #[cfg(target_arch = "wasm32")]
                let pending_data = {
                    let _ = stream_frame;
                    crate::shelf::PendingData::Frame(data)
                };
                page.queue_pending(crate::shelf::PendingWrite {
                    x: slot.x,
                    y: slot.y,
                    w,
                    h,
                    slot_x: slot.x,
                    slot_y: slot.y,
                    slot_w: slot.w,
                    level,
                    frame: shown,
                    data: pending_data,
                });
                page.mark_dirty_rows(slot.y, slot.y + h);
            }
        }
        let placed = Placed { rect: [slot.x, slot.y, w, h], page: slot.page, premultiplied, gamut };
        let held = (!animated).then_some(Held { id: pixels.id, level, generation, limit, placed });
        Some((placed, next, held))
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
            && slot.live.upgrade().is_some_and(|i| i.generation.load(Ordering::Acquire) == held.generation)
    }

    /// Confirms `held` still sits unchanged in the atlas and marks its slot and page used this frame.
    #[doc(hidden)]
    pub fn hold(&mut self, held: &Held) -> bool {
        if !self.can_hold(held) { return false; }
        let Some(slot) = self.slots.get_mut(&(held.id, held.level)) else { return false; };
        slot.touched = true;
        slot.last_frame = self.frame;
        self.pages[slot.page].touched = true;
        true
    }

    /// Confirms every still image in `held` and marks all used this frame, or touches none if any fails.
    #[doc(hidden)]
    pub fn hold_all(&mut self, held: &[Held]) -> bool {
        if !held.iter().all(|h| self.can_hold(h)) { return false; }
        for h in held {
            if let Some(slot) = self.slots.get_mut(&(h.id, h.level)) {
                slot.touched = true;
                slot.last_frame = self.frame;
                self.pages[slot.page].touched = true;
            }
        }
        true
    }

    /// Whether the atlas currently holds a slot for `pixels` at mip `level`.
    #[doc(hidden)]
    pub fn has_slot(&self, pixels: &Pixels, level: usize) -> bool {
        self.slots.contains_key(&(pixels.id, level))
    }

    /// Whether every image slot drawn in the last frame still matches its live backing storage's
    /// generation, remains on frame 0 (static), and needs no overflow relocation.
    #[doc(hidden)]
    pub fn all_shown_current(&self) -> bool {
        self.slots.iter().all(|(&(id, _), s)| {
            !s.shown
                || (s.frame == 0
                    && !s.relocate
                    && !self.starts.contains_key(&id)
                    && s.live
                        .upgrade()
                        .is_some_and(|i| i.generation.load(Ordering::Acquire) == s.generation))
        })
    }

    /// Forgets dropped images everywhere, images on untouched pages above page 0, and oldest
    /// unshown slots past `IMAGE_ATLAS_MAX_SLOTS` / `IMAGE_ATLAS_MAX_BYTES` / `IMAGE_ATLAS_MAX_PAGES`,
    /// freeing their shelf spans and emptying pages left with zero slots.
    pub fn end_frame(&mut self) {
        self.frame = self.frame.saturating_add(1);
        if !self.deferred_prev_frame.is_empty() {
            for (page, x, y, w) in self.deferred_prev_frame.drain(..) {
                if let Some(p) = self.pages.get_mut(page) { p.free_rect(x, y, w); }
            }
        }
        let first_kept = self.pages.first().is_some_and(ImagePage::is_shelf);
        let Self { pages, slots, .. } = self;
        slots.retain(pages, |_, s, pages| {
            let keep = s.touched || (s.live.strong_count() > 0 && (pages[s.page].touched || (s.page == 0 && first_kept)));
            if !keep { pages[s.page].free_rect(s.x, s.y, s.w); }
            keep
        });
        self.enforce_bounds();
        self.retain_starts();
        for slot in self.slots.values_mut() {
            slot.shown = std::mem::take(&mut slot.touched);
        }
        let deferred = self.deferred_pages();
        let held = |i: usize| deferred.get(i).copied().unwrap_or(false);
        for (i, page) in self.pages.iter_mut().enumerate() {
            page.shown = std::mem::take(&mut page.touched);
            if page.live_slots == 0 && !held(i) {
                page.empty();
            }
        }
        let keep = self.pages.iter().enumerate()
            .rposition(|(i, page)| page.live_slots > 0 || held(i))
            .map_or(0, |i| i + 1);
        self.pages.truncate(keep);
        if self.pages.len() > IMAGE_ATLAS_MAX_PAGES
            && self.pages[..IMAGE_ATLAS_MAX_PAGES].iter().any(ImagePage::has_free_space)
        {
            for slot in self.slots.values_mut() {
                if slot.page >= IMAGE_ATLAS_MAX_PAGES { slot.relocate = true; }
            }
        }
        std::mem::swap(&mut self.deferred_prev_frame, &mut self.deferred_this_frame);
        #[cfg(test)]
        self.slots.check_live_slots(&self.pages);
    }

    /// A window at rest (`window::rest`): forgets the images no element showed in the last
    /// frame (or whose handles were dropped), the first page's included, shrinks shelf pages to
    /// their remaining rows, and frees the CPU copy of every page left empty.
    pub fn rest(&mut self) {
        for (page, x, y, w) in self.deferred_prev_frame.drain(..).chain(self.deferred_this_frame.drain(..)) {
            if let Some(p) = self.pages.get_mut(page) { p.free_rect(x, y, w); }
        }
        let Self { pages, slots, .. } = self;
        slots.retain(pages, |_, s, pages| {
            let keep = s.shown && s.live.strong_count() > 0;
            if !keep { pages[s.page].free_rect(s.x, s.y, s.w); }
            keep
        });
        self.retain_starts();
        for page in &mut self.pages {
            if page.live_slots == 0 {
                page.empty();
            } else {
                page.shrink_to_fit_rows();
            }
        }
        let keep = self.pages.iter().rposition(|page| page.live_slots > 0).map_or(0, |i| i + 1);
        self.pages.truncate(keep);
        self.shrink_sparse_tables();
        #[cfg(test)]
        self.slots.check_live_slots(&self.pages);
    }

    /// Periodic soft trim during sustained continuous drawing (`RestEffect::TrimUnused`): evicts
    /// unshown slots, empties pages left with zero live slots and no deferred rects, forgets
    /// orphaned animation starts without calling `StreamMotion::trim` on decoders another window's
    /// atlas may share, and shrinks sparse table capacities.
    ///
    /// Unlike [`Self::rest`], keeps currently `shown` slots intact (even if a transient `Pixels`
    /// owner dropped before the next ordinary paint), preserves `deferred_prev_frame` and
    /// `deferred_this_frame` rects, and skips `shrink_to_fit_rows` so live GPU textures are not
    /// dropped and re-uploaded mid-animation.
    pub fn trim_unused(&mut self) {
        let Self { pages, slots, .. } = self;
        slots.retain(pages, |_, s, pages| {
            let keep = s.shown || s.touched;
            if !keep { pages[s.page].free_rect(s.x, s.y, s.w); }
            keep
        });
        if !self.starts.is_empty() {
            let starts = &self.starts;
            let held: HashSet<u64> = self.slots.iter()
                .map(|(&(id, _), _)| id)
                .filter(|id| starts.contains_key(id))
                .collect();
            self.starts.retain(|id, _| held.contains(id));
        }
        let deferred = self.all_deferred_pages();
        let held = |i: usize| deferred.get(i).copied().unwrap_or(false);
        for (i, page) in self.pages.iter_mut().enumerate() {
            if page.live_slots == 0 && !held(i) {
                page.empty();
            }
        }
        let keep = self.pages.iter().enumerate()
            .rposition(|(i, page)| page.live_slots > 0 || held(i))
            .map_or(0, |i| i + 1);
        self.pages.truncate(keep);
        self.shrink_sparse_tables();
        #[cfg(test)]
        self.slots.check_live_slots(&self.pages);
    }

    fn shrink_sparse_tables(&mut self) {
        let pages_cap = (self.pages.len().saturating_mul(2)).max(4);
        if self.pages.capacity() > pages_cap {
            self.pages.shrink_to(pages_cap);
        }
        self.slots.shrink_sparse();
        let starts_cap = (self.starts.len().saturating_mul(2)).max(16);
        if self.starts.capacity() > starts_cap {
            self.starts.shrink_to(starts_cap);
        }
        let prev_cap = (self.deferred_prev_frame.len().saturating_mul(2)).max(32);
        if self.deferred_prev_frame.capacity() > prev_cap {
            self.deferred_prev_frame.shrink_to(prev_cap);
        }
        let this_cap = (self.deferred_this_frame.len().saturating_mul(2)).max(32);
        if self.deferred_this_frame.capacity() > this_cap {
            self.deferred_this_frame.shrink_to(this_cap);
        }
    }

    /// Per page, whether either deferred-free list still references a rect on it.
    fn all_deferred_pages(&self) -> Vec<bool> {
        if self.deferred_this_frame.is_empty() && self.deferred_prev_frame.is_empty() {
            return Vec::new();
        }
        let mut deferred = vec![false; self.pages.len()];
        for &(p, ..) in self.deferred_this_frame.iter().chain(&self.deferred_prev_frame) {
            if let Some(d) = deferred.get_mut(p) { *d = true; }
        }
        deferred
    }

    /// Forgets the animation start (trimming its stream) of every image left without a slot.
    fn retain_starts(&mut self) {
        if self.starts.is_empty() { return; }
        let starts = &self.starts;
        let held: HashSet<u64> = self.slots.iter().map(|(&(id, _), _)| id).filter(|id| starts.contains_key(id)).collect();
        #[cfg(not(target_arch = "wasm32"))]
        let live_streams: HashSet<u64> = self.starts.iter()
            .filter(|(id, _)| held.contains(id))
            .filter_map(|(_, t)| t.stream.as_ref().map(|(sid, _)| *sid))
            .collect();
        self.starts.retain(|id, track| {
            let keep = held.contains(id);
            #[cfg(not(target_arch = "wasm32"))]
            let shared = track.stream.as_ref().is_some_and(|(sid, _)| live_streams.contains(sid));
            #[cfg(target_arch = "wasm32")]
            let shared = false;
            if !keep && !shared { track.trim(); }
            keep
        });
    }

    /// Per page, whether a rect replaced mid-frame still holds it until the frame finishes drawing.
    /// Empty, without allocating, when no rect was replaced (every frame that resizes nothing).
    fn deferred_pages(&self) -> Vec<bool> {
        if self.deferred_this_frame.is_empty() { return Vec::new(); }
        let mut deferred = vec![false; self.pages.len()];
        for &(p, ..) in &self.deferred_this_frame {
            if let Some(d) = deferred.get_mut(p) { *d = true; }
        }
        deferred
    }

    /// Drops every page, slot and animation start, freeing all CPU image buffers. Returns whether
    /// the atlas held any pages or slots.
    pub fn clear(&mut self) -> bool {
        let had = !self.pages.is_empty() || !self.slots.is_empty() || !self.starts.is_empty();
        for (_, track) in self.starts.drain() {
            track.trim();
        }
        self.pages.clear();
        self.slots.clear();
        self.deferred_this_frame.clear();
        self.deferred_prev_frame.clear();
        had
    }

    /// Current page-backing mode (`Backing::Cpu` or `Backing::Gpu`).
    pub fn backing(&self) -> Backing {
        self.backing
    }

    /// Switches how the atlas stages pixel data. `Backing::Gpu` drops all retained
    /// `ImagePage::data` buffers immediately and uploads future dirty rectangles directly from
    /// `Pixels`. `Backing::Cpu` materializes `ImagePage::data` for active pages so the CPU
    /// painter can borrow them directly.
    pub fn set_backing(&mut self, backing: Backing) {
        self.backing = backing;
        match backing {
            Backing::Gpu => {
                for page in &mut self.pages {
                    if !page.data.is_empty() {
                        if page.dirty.is_some() { page.full_upload = true; }
                        page.drop_cpu_data();
                    }
                }
            }
            Backing::Cpu => {
                for index in 0..self.pages.len() {
                    if self.pages[index].is_active() && self.pages[index].data.is_empty() {
                        let buf = self.read_page_rgba(index);
                        self.pages[index].data = buf;
                    }
                }
            }
        }
    }

    /// Releases all retained `ImagePage::data` CPU buffers and switches to `Backing::Gpu`.
    pub fn release_cpu_pages(&mut self) {
        self.set_backing(Backing::Gpu);
    }

    /// Total CPU heap bytes currently retained in `ImagePage::data` buffers across all pages.
    pub fn cpu_bytes(&self) -> usize {
        self.pages.iter().map(ImagePage::cpu_bytes).sum()
    }

    /// Clears pending upload state on an inactive or oversized page.
    pub fn clear_page_uploads(&mut self, index: usize) {
        if let Some(page) = self.pages.get_mut(index) {
            page.dirty = None;
            page.full_upload = false;
            page.pending.clear();
        }
    }

    /// Calls `upload(x, y, width, height, rgba_bytes)` for every rectangle on active page `index`
    /// that needs to reach the GPU texture, then clears that page's pending/dirty upload state.
    /// When `force_full` is true (new/resized texture, wake from hide, or device loss) or the page
    /// was invalidated, uploads every live slot directly from `Pixels` (plus any in-frame pending
    /// snapshots) without needing a retained `ImagePage::data` buffer.
    pub fn drain_page_uploads(
        &mut self,
        index: usize,
        force_full: bool,
        mut upload: impl FnMut(u32, u32, u32, u32, &[u8]),
    ) {
        let Some(page) = self.pages.get_mut(index) else { return };
        if !page.is_active() {
            page.dirty = None;
            page.full_upload = false;
            page.pending.clear();
            return;
        }
        let (page_w, page_h) = (page.width, page.height);
        if !page.data.is_empty() {
            let rows = if force_full || page.full_upload {
                page.dirty = None;
                Some((0, page_h))
            } else {
                page.dirty.take()
            };
            page.full_upload = false;
            page.pending.clear();
            if let Some((y0, y1)) = rows {
                let row_bytes = page_w as usize * 4;
                let max_y = (page.data.len() / row_bytes.max(1)) as u32;
                let y1 = y1.min(page_h).min(max_y);
                if y1 > y0 {
                    upload(0, y0, page_w, y1 - y0, &page.data[(y0 as usize * row_bytes)..(y1 as usize * row_bytes)]);
                }
            }
            return;
        }
        let need_full = force_full || page.full_upload || (page.dirty.is_some() && page.pending.is_empty());
        let pending = std::mem::take(&mut page.pending);
        page.full_upload = false;
        page.dirty = None;
        if need_full {
            for (&(_, level), slot) in self.slots.iter_mut() {
                if slot.page != index || slot.x + slot.w > page_w || slot.y + slot.h > page_h {
                    continue;
                }
                if pending.iter().any(|p| p.is_full_slot(slot.x, slot.y, slot.w, slot.h)) {
                    continue;
                }
                let (sx, sy, sw, sh) = (slot.x, slot.y, slot.w, slot.h);
                Self::upload_live_slot(slot, level, |bytes| upload(sx, sy, sw, sh, bytes));
            }
        }
        for p in &pending {
            if need_full
                && p.data.is_patch()
                && !pending.iter().any(|q| !q.data.is_patch() && q.same_slot(p.slot_x, p.slot_y, p.slot_w))
            {
                continue;
            }
            if p.x + p.w <= page_w && p.y + p.h <= page_h
                && let Some(bytes) = p.data.slice(p.level, p.frame, p.w, p.h)
            {
                upload(p.x, p.y, p.w, p.h, bytes);
            }
        }
    }

    /// Reconstructs a full tightly packed RGBA8 buffer (`width * height * 4` bytes) for active
    /// page `index` from its live slots and pending writes, for CPU painting after `data` was
    /// released on GPU upload.
    pub fn read_page_rgba(&self, index: usize) -> Vec<u8> {
        let Some(page) = self.pages.get(index) else { return Vec::new() };
        if !page.is_active() { return Vec::new(); }
        if !page.data.is_empty() { return page.data.clone(); }
        let mut out = vec![0u8; page.pixel_bytes()];
        let stride = page.width as usize * 4;
        let blit = |out: &mut [u8], x: u32, y: u32, w: u32, h: u32, bytes: &[u8]| {
            let row_bytes = w as usize * 4;
            for line in 0..h as usize {
                let dst = (y as usize + line) * stride + x as usize * 4;
                let src = line * row_bytes;
                out[dst..dst + row_bytes].copy_from_slice(&bytes[src..src + row_bytes]);
            }
        };
        for (&(_, level), slot) in self.slots.iter() {
            if slot.page != index || slot.x + slot.w > page.width || slot.y + slot.h > page.height {
                continue;
            }
            if page.pending.iter().any(|p| p.is_full_slot(slot.x, slot.y, slot.w, slot.h)) {
                continue;
            }
            self.with_live_slot_bytes(slot, level, |bytes| blit(&mut out, slot.x, slot.y, slot.w, slot.h, bytes));
        }
        for p in &page.pending {
            if p.data.is_patch()
                && !page.pending.iter().any(|q| !q.data.is_patch() && q.same_slot(p.slot_x, p.slot_y, p.slot_w))
            {
                continue;
            }
            if p.x + p.w <= page.width && p.y + p.h <= page.height
                && let Some(bytes) = p.data.slice(p.level, p.frame, p.w, p.h)
            {
                blit(&mut out, p.x, p.y, p.w, p.h, bytes);
            }
        }
        out
    }

    fn with_live_slot_bytes(&self, slot: &Slot, level: usize, f: impl FnOnce(&[u8])) {
        let _ = Self::read_live_slot(slot, level, false, f);
    }

    fn upload_live_slot(slot: &mut Slot, level: usize, f: impl FnOnce(&[u8])) {
        if let Some(actual_frame) = Self::read_live_slot(slot, level, true, f) {
            slot.frame = actual_frame;
        }
    }

    /// Calls `f` with the bytes for `slot` at mip `level`. For streamed animations whose
    /// previously uploaded frame was trimmed or superseded, falls back to the currently held
    /// streamed frame (or frame 0), notifies the stream's live source when `notify_fallback` is
    /// set, and returns `Some(actual_frame)` so the caller can keep `slot.frame` accurate.
    fn read_live_slot(
        slot: &Slot,
        level: usize,
        #[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
        notify_fallback: bool,
        f: impl FnOnce(&[u8]),
    ) -> Option<usize> {
        let inner = slot.live.upgrade()?;
        let (frame_w, frame_h, data) = {
            let frame = inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            (frame.width, frame.height, frame.data.clone())
        };
        let need = (slot.w as usize).checked_mul(slot.h as usize)?.checked_mul(4)?;
        fn check_mip(mips: &[crate::Mip], level: usize, w: u32, h: u32, need: usize) -> Option<&[u8]> {
            let mip = mips.get(level)?;
            (mip.width == w && mip.height == h && mip.pixels.len() == need)
                .then_some(mip.pixels.as_slice())
        }
        match &data {
            FrameData::Empty => None,
            FrameData::Rgba(rgba, _) => {
                if frame_w == slot.w && frame_h == slot.h && rgba.len() == need {
                    f(rgba.as_slice());
                }
                None
            }
            FrameData::SharedRgba(rgba, _) => {
                if frame_w == slot.w && frame_h == slot.h && rgba.len() == need {
                    f(rgba.as_ref());
                }
                None
            }
            FrameData::Mips(decoded) => match &decoded.motion {
                None => {
                    if slot.frame == 0 && let Some(bytes) = check_mip(&decoded.mips, level, slot.w, slot.h, need) {
                        f(bytes);
                    }
                    None
                }
                Some(motion) => match motion.reconstruct_frame(&decoded.mips, slot.frame)? {
                    crate::animated::ReconstructedFrame::Borrowed(mips) => {
                        if let Some(bytes) = check_mip(mips, level, slot.w, slot.h, need) { f(bytes); }
                        None
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    crate::animated::ReconstructedFrame::StreamExact(mips) => {
                        if let Some(bytes) = check_mip(&mips, level, slot.w, slot.h, need) { f(bytes); }
                        None
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    crate::animated::ReconstructedFrame::StreamFallback { actual_frame, mips } => {
                        let slice = mips.as_deref().map_or(decoded.mips.as_slice(), Vec::as_slice);
                        if let Some(bytes) = check_mip(slice, level, slot.w, slot.h, need) {
                            f(bytes);
                        }
                        if notify_fallback {
                            motion.notify_stream();
                        }
                        Some(actual_frame)
                    }
                },
            },
        }
    }

    /// Marks every row for upload (a new texture or lost device).
    pub fn invalidate(&mut self) {
        for page in &mut self.pages {
            if page.is_active() {
                page.full_upload = true;
                page.dirty = Some((0, page.height));
            }
        }
    }

    fn try_allocate_within(&mut self, w: u32, h: u32, max_pages: usize, reclaim_stale: bool) -> Option<(usize, u32, u32)> {
        let retain_cpu = self.backing == Backing::Cpu;
        let limit = max_pages.min(self.pages.len());
        for (i, page) in self.pages[..limit].iter_mut().enumerate() {
            if !page.is_active() { *page = ImagePage::new(w, h, retain_cpu); }
            if let Some((x, y)) = page.allocate(w, h) { return Some((i, x, y)); }
        }
        let is_shelf_req = w <= IMAGE_ATLAS_SIZE && h <= IMAGE_ATLAS_SIZE;
        // Full: start over an idle shelf page before growing.
        if is_shelf_req && let Some(i) = self.pages[..limit].iter().enumerate().position(|(i, p)| {
            !p.shown && !p.touched && p.is_shelf() && !p.shelves.is_empty() && !self.page_pinned(i)
        }) {
            self.slots.drop_page(&mut self.pages, i);
            let page = &mut self.pages[i];
            page.shelves.reset();
            page.pending.clear();
            let (x, y) = page.allocate(w, h).unwrap();
            return Some((i, x, y));
        }
        if !reclaim_stale { return None; }
        // At or past the atlas bound: reclaim idle pages or stale unshown slots on shelf pages.
        if let Some(i) = self.pages[..limit].iter().enumerate().position(|(i, p)| !p.shown && !p.touched && !self.page_pinned(i)) {
            self.slots.drop_page(&mut self.pages, i);
            self.pages[i] = ImagePage::new(w, h, retain_cpu);
            let (x, y) = self.pages[i].allocate(w, h).unwrap();
            return Some((i, x, y));
        }
        if !is_shelf_req { return None; }
        let (pinned, stale) = self.slots.page_stats(&self.pages, limit);
        if stale {
            let need_area = u64::from(w) * u64::from(h);
            let max_area = u64::from(IMAGE_ATLAS_SIZE) * u64::from(IMAGE_ATLAS_SIZE);
            let mut evictable: Vec<((u64, usize), bool, u64)> = self.slots.iter()
                .filter(|(_, s)| s.page < limit && !s.touched && !s.shown && self.pages[s.page].is_shelf())
                .filter(|(_, s)| pinned[s.page].saturating_add(need_area) <= max_area)
                .map(|(&k, s)| (k, s.live.strong_count() > 0, s.last_frame))
                .collect();
            evictable.sort_by_key(|&(_, alive, last)| (alive, last));
            for (key, _, _) in evictable {
                if let Some(s) = self.slots.remove(&mut self.pages, &key) {
                    self.pages[s.page].free_rect(s.x, s.y, s.w);
                    if let Some((x, y)) = self.pages[s.page].allocate(w, h) {
                        return Some((s.page, x, y));
                    }
                }
            }
        }
        None
    }

    fn allocate(&mut self, w: u32, h: u32) -> (usize, u32, u32) {
        let need_bytes = ImagePage::initial_bytes(w, h);
        let reclaim = self.pages.len() >= IMAGE_ATLAS_MAX_PAGES
            || self.total_bytes().saturating_add(need_bytes) > IMAGE_ATLAS_MAX_BYTES;
        if let Some(placed) = self.try_allocate_within(w, h, self.pages.len(), reclaim) {
            return placed;
        }
        let mut page = ImagePage::new(w, h, self.backing == Backing::Cpu);
        let (x, y) = page.allocate(w, h).unwrap();
        self.pages.push(page);
        (self.pages.len() - 1, x, y)
    }

    fn page_pinned(&self, page: usize) -> bool {
        self.deferred_this_frame.iter().any(|&(p, ..)| p == page)
    }

    fn total_bytes(&self) -> usize {
        self.pages.iter().map(ImagePage::pixel_bytes).sum()
    }

    fn active_pages(&self) -> usize {
        self.pages.iter().filter(|p| p.is_active()).count()
    }

    fn enforce_bounds(&mut self) {
        // Emptying a page is the only change here to the page bytes and active count, so both
        // are tracked as slots go instead of summed over every page per eviction.
        let (mut bytes, mut active) = (self.total_bytes(), self.active_pages());
        let over = |slots: usize, bytes: usize, active: usize| {
            slots > IMAGE_ATLAS_MAX_SLOTS || bytes > IMAGE_ATLAS_MAX_BYTES || active > IMAGE_ATLAS_MAX_PAGES
        };
        if !over(self.slots.len(), bytes, active) { return; }
        let mut evictable: Vec<((u64, usize), u64)> = self.slots.iter()
            .filter(|(_, s)| !s.touched)
            .map(|(&k, s)| (k, s.last_frame))
            .collect();
        evictable.sort_by_key(|&(_, last)| last);
        let deferred = self.deferred_pages();
        for (key, _) in evictable {
            if !over(self.slots.len(), bytes, active) { break; }
            if let Some(s) = self.slots.remove(&mut self.pages, &key) {
                let page = &mut self.pages[s.page];
                page.free_rect(s.x, s.y, s.w);
                if !deferred.get(s.page).copied().unwrap_or(false) && page.live_slots == 0 {
                    bytes -= page.pixel_bytes();
                    active -= usize::from(page.is_active());
                    page.empty();
                }
            }
        }
        if self.total_bytes() > IMAGE_ATLAS_MAX_BYTES {
            for page in &mut self.pages { page.shrink_to_fit_rows(); }
        }
    }
}

impl Drop for ImageAtlas {
    fn drop(&mut self) {
        for (_, track) in self.starts.drain() {
            track.trim();
        }
    }
}

#[cfg(test)]
#[path = "atlas_tests.rs"]
mod atlas_tests;
#[cfg(test)]
#[path = "slots_tests.rs"]
mod slots_tests;
