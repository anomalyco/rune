//! Vertical-band shelf allocator and `ImagePage` backing storage for `ImageAtlas`.
//!
//! Each shelf page (`IMAGE_ATLAS_SIZE × IMAGE_ATLAS_SIZE`) is partitioned top-to-bottom into
//! contiguous bands from `y = 0` to `used_rows`:
//! - Active bands (`live > 0`) hold slots of height `<= band.h` and maintain sorted, coalesced
//!   free horizontal spans `[x0, x1)` within `0..IMAGE_ATLAS_SIZE`.
//! - Empty bands (`live == 0`) represent freed vertical space; adjacent empty bands coalesce and
//!   trailing empty bands pop, shrinking `used_rows` so bottom rows can be reclaimed at rest or
//!   under memory pressure without moving any live slot.

use std::sync::atomic::{AtomicU64, Ordering};

use rune_core::machine::Effects;

use crate::pixels::{IMAGE_ATLAS_SIZE, IMAGE_PAGE_START_ROWS};

/// Process-wide allocator for unique non-zero [`ImagePage`] identities (`0` means wrapped/untracked).
static NEXT_PAGE_ID: AtomicU64 = AtomicU64::new(1);

fn next_page_id() -> u64 {
    let mut cur = NEXT_PAGE_ID.load(Ordering::Relaxed);
    loop {
        if cur == 0 {
            return 0;
        }
        let next = cur.wrapping_add(1);
        match NEXT_PAGE_ID.compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return cur,
            Err(actual) => cur = actual,
        }
    }
}

/// Explicit hysteresis state machine governing active shelf-page shrinking during `trim_unused`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ShelfShrinkState {
    #[default]
    Active,
    /// Observed one sparse `>= 2×` oversized active trim; a second consecutive sparse trim shrinks.
    SparseOnce,
}

/// Input event for [`ShelfShrinkState::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShelfShrinkEvent {
    /// Active trim tick observing the page's current `(used_rows, height)` and rounded `target_h`.
    Trim { used_rows: u32, height: u32, target_h: u32 },
    /// An allocation pushed `used_rows` above `height / 2` (or grew the page's height).
    Dense,
    /// The page was emptied, reset, or shrunk directly (`rest` / `shrink_to_fit_rows`).
    Reset,
}

/// Effect emitted by [`ShelfShrinkState::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShelfShrinkEffect {
    ShrinkToFit,
}

impl ShelfShrinkState {
    pub(crate) fn step(&mut self, event: ShelfShrinkEvent) -> Effects<ShelfShrinkEffect> {
        match (*self, event) {
            (_, ShelfShrinkEvent::Dense | ShelfShrinkEvent::Reset) => {
                *self = Self::Active;
                Effects::none()
            }
            (_, ShelfShrinkEvent::Trim { used_rows, height, target_h })
                if used_rows == 0 || height <= IMAGE_PAGE_START_ROWS || target_h >= height =>
            {
                *self = Self::Active;
                Effects::none()
            }
            (_, ShelfShrinkEvent::Trim { height, target_h, .. })
                if height >= target_h.saturating_mul(4) =>
            {
                *self = Self::Active;
                Effects::one(ShelfShrinkEffect::ShrinkToFit)
            }
            (Self::Active, ShelfShrinkEvent::Trim { used_rows, height, .. })
                if used_rows <= height / 2 =>
            {
                *self = Self::SparseOnce;
                Effects::none()
            }
            (Self::SparseOnce, ShelfShrinkEvent::Trim { used_rows, height, .. })
                if used_rows <= height / 2 =>
            {
                *self = Self::Active;
                Effects::one(ShelfShrinkEffect::ShrinkToFit)
            }
            (_, ShelfShrinkEvent::Trim { .. }) => {
                *self = Self::Active;
                Effects::none()
            }
        }
    }
}

struct Band {
    y: u32,
    h: u32,
    /// Sorted, non-overlapping, coalesced free horizontal spans `[x0, x1)`.
    free: Vec<(u32, u32)>,
    /// Live slots (plus any mid-frame deferred-free rects) currently occupying this band.
    live: u32,
}

#[derive(Default)]
pub(crate) struct Shelves {
    bands: Vec<Band>,
    /// Rows occupied from `0..used_rows` on a shelf page, or `0`/`h` on a standalone page.
    used_rows: u32,
}

impl Shelves {
    pub(crate) fn used_rows(&self) -> u32 {
        self.used_rows
    }

    /// Sum of heights of active (`live > 0`) bands on this shelf page.
    pub(crate) fn live_rows(&self) -> u32 {
        self.bands.iter().filter(|b| b.live > 0).map(|b| b.h).sum()
    }

    /// Removes empty bands (`live == 0`) and slides active bands up contiguously from `y = 0`,
    /// returning `(old_y, new_y, h)` in ascending `old_y` order for every moved band.
    pub(crate) fn compact_bands(&mut self) -> Vec<(u32, u32, u32)> {
        let mut shifts = Vec::new();
        let mut next_y = 0u32;
        self.bands.retain_mut(|band| {
            if band.live == 0 {
                return false;
            }
            let old_y = band.y;
            if old_y != next_y {
                shifts.push((old_y, next_y, band.h));
                band.y = next_y;
            }
            next_y += band.h;
            true
        });
        self.used_rows = next_y;
        shifts
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.used_rows == 0
    }

    /// Whether this shelf page has any unallocated vertical rows or free horizontal spans.
    pub(crate) fn has_free_space(&self) -> bool {
        self.used_rows < IMAGE_ATLAS_SIZE || self.bands.iter().any(|b| b.live == 0 || !b.free.is_empty())
    }

    /// Whether `(w, h)` can fit in an existing active or empty band strictly above `max_y`
    /// (`b.y < max_y`) without appending new rows below `used_rows`.
    pub(crate) fn can_fit_below(&self, w: u32, h: u32, max_y: u32) -> bool {
        if w == 0 || h == 0 || w > IMAGE_ATLAS_SIZE || h > IMAGE_ATLAS_SIZE || max_y == 0 {
            return false;
        }
        self.bands.iter().take_while(|b| b.y < max_y).any(|b| {
            b.h >= h && (b.live == 0 || b.free.iter().any(|&(a, c)| c - a >= w))
        })
    }

    pub(crate) fn reset(&mut self) {
        self.bands.clear();
        self.used_rows = 0;
    }

    pub(crate) fn release(&mut self) {
        self.bands = Vec::new();
        self.used_rows = 0;
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        let bands = self.bands.capacity().saturating_mul(std::mem::size_of::<Band>());
        let free: usize = self
            .bands
            .iter()
            .map(|b| b.free.capacity().saturating_mul(std::mem::size_of::<(u32, u32)>()))
            .sum();
        bands.saturating_add(free)
    }

    fn alloc_standalone(&mut self, page_w: u32, page_h: u32, w: u32, h: u32) -> Option<(u32, u32)> {
        if self.used_rows == 0 && w == page_w && h == page_h {
            self.used_rows = h;
            Some((0, 0))
        } else {
            None
        }
    }

    pub(crate) fn alloc_shelf(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        if w == 0 || h == 0 || w > IMAGE_ATLAS_SIZE || h > IMAGE_ATLAS_SIZE {
            return None;
        }
        // 1. Best-height active band within a tight height envelope so small icons don't fragment tall shelves.
        let max_tight = h.saturating_mul(2).max(h.saturating_add(32));
        if let Some((bi, fi)) = self.find_active_band(w, h, max_tight) {
            return Some(self.take_from_band(bi, fi, w));
        }
        // 2. Smallest coalesced empty band tall enough: split off top `h` rows.
        if let Some(bi) = self.bands.iter().enumerate()
            .filter(|(_, b)| b.live == 0 && b.h >= h)
            .min_by_key(|(_, b)| b.h)
            .map(|(i, _)| i)
        {
            return Some(self.split_empty_band(bi, w, h));
        }
        // 3. Append a new band below `used_rows` if it fits inside `IMAGE_ATLAS_SIZE`.
        if self.used_rows.saturating_add(h) <= IMAGE_ATLAS_SIZE {
            let y = self.used_rows;
            let mut free = Vec::new();
            if w < IMAGE_ATLAS_SIZE {
                free.push((w, IMAGE_ATLAS_SIZE));
            }
            self.bands.push(Band { y, h, free, live: 1 });
            self.used_rows = y + h;
            return Some((0, y));
        }
        // 4. Fallback: any active band tall enough when the page has no vertical room left.
        if let Some((bi, fi)) = self.find_active_band(w, h, IMAGE_ATLAS_SIZE) {
            return Some(self.take_from_band(bi, fi, w));
        }
        None
    }

    fn free(&mut self, is_shelf: bool, x: u32, y: u32, w: u32) {
        if !is_shelf {
            self.used_rows = 0;
            return;
        }
        let Ok(idx) = self.bands.binary_search_by_key(&y, |b| b.y) else { return; };
        let band = &mut self.bands[idx];
        band.live = band.live.saturating_sub(1);
        if band.live == 0 {
            band.free.clear();
            band.free.push((0, IMAGE_ATLAS_SIZE));
            if idx + 1 < self.bands.len() && self.bands[idx + 1].live == 0 {
                self.bands[idx].h += self.bands[idx + 1].h;
                self.bands.remove(idx + 1);
            }
            if idx > 0 && self.bands[idx - 1].live == 0 {
                self.bands[idx - 1].h += self.bands[idx].h;
                self.bands.remove(idx);
            }
            while self.bands.last().is_some_and(|b| b.live == 0) {
                self.bands.pop();
            }
            self.used_rows = self.bands.last().map_or(0, |b| b.y + b.h);
            return;
        }
        let (lo, hi) = (x, x + w);
        let pos = band.free.partition_point(|&(a, _)| a < lo);
        let merge_prev = pos > 0 && band.free[pos - 1].1 == lo;
        let merge_next = pos < band.free.len() && band.free[pos].0 == hi;
        match (merge_prev, merge_next) {
            (true, true) => {
                band.free[pos - 1].1 = band.free[pos].1;
                band.free.remove(pos);
            }
            (true, false) => band.free[pos - 1].1 = hi,
            (false, true) => band.free[pos].0 = lo,
            (false, false) => band.free.insert(pos, (lo, hi)),
        }
    }

    fn split_empty_band(&mut self, bi: usize, w: u32, h: u32) -> (u32, u32) {
        let y = self.bands[bi].y;
        let rem = self.bands[bi].h - h;
        self.bands[bi].h = h;
        self.bands[bi].live = 1;
        self.bands[bi].free.clear();
        if w < IMAGE_ATLAS_SIZE {
            self.bands[bi].free.push((w, IMAGE_ATLAS_SIZE));
        }
        if rem > 0 {
            self.bands.insert(bi + 1, Band {
                y: y + h,
                h: rem,
                free: vec![(0, IMAGE_ATLAS_SIZE)],
                live: 0,
            });
        }
        (0, y)
    }

    /// Allocates `(w, h)` strictly above `max_y` (`y < max_y`) without appending new rows below
    /// `used_rows`, packing relocated high-`y` slots down into lower active or empty bands.
    fn alloc_shelf_below(&mut self, w: u32, h: u32, max_y: u32) -> Option<(u32, u32)> {
        if w == 0 || h == 0 || w > IMAGE_ATLAS_SIZE || h > IMAGE_ATLAS_SIZE || max_y == 0 {
            return None;
        }
        let max_tight = h.saturating_mul(2).max(h.saturating_add(32));
        if let Some((bi, fi)) = self.find_active_band_below(w, h, max_tight, max_y) {
            return Some(self.take_from_band(bi, fi, w));
        }
        if let Some(bi) = self.bands.iter().take_while(|b| b.y < max_y).position(|b| b.live == 0 && b.h >= h) {
            return Some(self.split_empty_band(bi, w, h));
        }
        if let Some((bi, fi)) = self.find_active_band_below(w, h, IMAGE_ATLAS_SIZE, max_y) {
            return Some(self.take_from_band(bi, fi, w));
        }
        None
    }

    fn find_active_band(&self, w: u32, h: u32, max_h: u32) -> Option<(usize, usize)> {
        self.find_active_band_below(w, h, max_h, u32::MAX)
    }

    fn find_active_band_below(&self, w: u32, h: u32, max_h: u32, max_y: u32) -> Option<(usize, usize)> {
        self.bands.iter().enumerate()
            .take_while(|(_, b)| b.y < max_y)
            .filter(|(_, b)| b.live > 0 && b.h >= h && b.h <= max_h)
            .filter_map(|(bi, b)| {
                let fi = b.free.iter().position(|&(a, c)| c - a >= w)?;
                Some((bi, fi, b.h - h))
            })
            .min_by_key(|&(_, _, waste)| waste)
            .map(|(bi, fi, _)| (bi, fi))
    }

    fn take_from_band(&mut self, bi: usize, fi: usize, w: u32) -> (u32, u32) {
        let band = &mut self.bands[bi];
        let (x0, x1) = band.free[fi];
        if x0 + w == x1 {
            band.free.remove(fi);
        } else {
            band.free[fi].0 = x0 + w;
        }
        band.live += 1;
        (x0, band.y)
    }
}

/// Backing pixel snapshot for a queued GPU upload rectangle.
pub(crate) enum PendingData {
    /// Static image, eager animation, or raw RGBA buffer (full slot).
    Frame(crate::pixels::FrameData),
    /// Tightly packed RGBA8 bytes for a partial sub-rectangle update within a slot.
    Patch(Vec<u8>),
    /// Snapshotted streamed animation frame so advancing or trimming the stream before upload
    /// cannot invalidate the queued GPU write.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    StreamFrame(std::sync::Arc<[crate::Mip]>),
}

impl PendingData {
    pub(crate) fn slice(&self, level: usize, frame: usize, w: u32, h: u32) -> Option<&[u8]> {
        match self {
            PendingData::Frame(data) => data.slice(level, frame, w, h),
            PendingData::Patch(bytes) => {
                let need = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
                (bytes.len() == need).then_some(bytes.as_slice())
            }
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            PendingData::StreamFrame(mips) => {
                let need = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
                let mip = mips.get(level)?;
                (mip.width == w && mip.height == h && mip.pixels.len() == need)
                    .then_some(mip.pixels.as_ref())
            }
        }
    }

    pub(crate) fn is_patch(&self) -> bool {
        matches!(self, PendingData::Patch(_))
    }

    /// Owned heap bytes not already shared with `Decoded` or caller `Pixels` buffers.
    pub(crate) fn owned_heap_bytes(&self) -> usize {
        match self {
            PendingData::Patch(bytes) => bytes.capacity(),
            PendingData::Frame(_) => 0,
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            PendingData::StreamFrame(_) => 0,
        }
    }
}

/// Maximum distinct dirty atlas rectangles tracked per page before conservatively falling back
/// to whole-frame image damage.
const MAX_PAGE_DIRTY_RECTS: usize = 64;

/// A dirty rectangle queued for direct GPU upload when no CPU page shadow buffer is retained.
pub(crate) struct PendingWrite {
    pub(crate) x: u32,
    pub(crate) y: u32,
    pub(crate) w: u32,
    pub(crate) h: u32,
    /// Owning slot's `(x, y, w, h)` on this page so freeing or fully replacing the slot clears its
    /// pending sub-rectangle patches and partial-damage tracking knows the full slot bounds.
    pub(crate) slot_x: u32,
    pub(crate) slot_y: u32,
    pub(crate) slot_w: u32,
    pub(crate) slot_h: u32,
    pub(crate) level: usize,
    pub(crate) frame: usize,
    pub(crate) data: PendingData,
}

impl PendingWrite {
    pub(crate) fn same_slot(&self, x: u32, y: u32, w: u32) -> bool {
        self.slot_x == x && self.slot_y == y && self.slot_w == w
    }

    pub(crate) fn is_full_slot(&self, x: u32, y: u32, w: u32, h: u32) -> bool {
        !self.data.is_patch() && self.x == x && self.y == y && self.w == w && self.h == h
    }
}

/// A `with_gpu_only(true)` decode copied into [`ImagePage::data`] for a specific slot while in
/// `Backing::Cpu`, tracked until that slot's rows are uploaded and `release_cpu_pages()` runs.
pub(crate) struct DeferredGpuOnlyRelease {
    pub(crate) x: u32,
    pub(crate) y: u32,
    pub(crate) w: u32,
    pub(crate) h: u32,
    pub(crate) uploaded: bool,
    pub(crate) handle: std::sync::Arc<crate::GpuOnlyImage>,
    pub(crate) decoded: std::sync::Weak<crate::Decoded>,
}

/// One stable shelf page, or an exact-size standalone page for a large image.
pub struct ImagePage {
    pub width: u32,
    pub height: u32,
    /// Optional CPU-side RGBA8 shadow buffer (empty in GPU-backed mode once uploaded).
    /// Private so callers cannot mutate texels without advancing `content_gen`; use
    /// [`Self::data`] for read-only access or [`Self::data_mut`] for mutable access.
    data: Vec<u8>,
    /// Rows `[y0, y1)` changed since the last upload.
    pub dirty: Option<(u32, u32)>,
    pub(crate) shelves: Shelves,
    /// Whether this page currently owns an allocated shelf or standalone surface (true even when
    /// `data` has been released in GPU-backed mode).
    active: bool,
    /// Whether the entire page needs re-upload from live slots on the next GPU upload
    /// (new page, `invalidate`, CPU->GPU switch with dirty rows, or row shrink).
    pub(crate) full_upload: bool,
    /// Whether this shelf page grew in height since the last GPU upload while previously uploaded
    /// rows remain intact on the old GPU texture (allowing GPU-to-GPU row copy on non-Apple).
    pub(crate) resized: bool,
    /// Whether this page's current live slots have been uploaded to a GPU texture.
    pub(crate) gpu_uploaded: bool,
    /// `with_gpu_only(true)` decoded buffers copied into `self.data` while in `Backing::Cpu`
    /// (e.g. CPU-to-GPU handover), tracked per written slot as weak references so
    /// `release_cpu_pages()` releases only buffers this atlas actually wrote and uploaded and
    /// never drops freshly reloaded pixels waiting for another atlas on a neighboring slot.
    pub(crate) deferred_gpu_only_releases: Vec<DeferredGpuOnlyRelease>,
    /// Dirty slot writes queued since the last GPU upload in GPU-backed mode.
    pub(crate) pending: Vec<PendingWrite>,
    /// Bounded list of `(dirty_rect, owning_slot)` atlas-texel rectangles written since the last
    /// upload, used to localize partial damage to the affected `KIND_IMAGE` instances.
    pub(crate) dirty_rects: Vec<([u32; 4], [u32; 4])>,
    /// Set when dirty rectangle tracking exceeded `MAX_PAGE_DIRTY_RECTS` so damage falls back to
    /// whole-frame redraw.
    pub(crate) dirty_overflow: bool,
    /// Drawn from in the last completed frame.
    pub(crate) shown: bool,
    /// Drawn from in this frame so far; only ever set until the frame ends.
    pub(crate) touched: bool,
    /// Active-trim hysteresis state for `2×` shelf-page shrinking.
    pub(crate) shrink_state: ShelfShrinkState,
    /// `ImageAtlas` slots on this page, kept exact by `Slots` on every insert and removal.
    pub(crate) live_slots: usize,
    /// Unique monotonic identity of this page allocation (`0` when wrapped/untracked).
    page_id: u64,
    /// Monotonic content epoch bumped on every write, refresh, resize, shrink, reset, or eviction
    /// of this page (never cleared by GPU upload; `0` when wrapped/untracked).
    content_gen: u64,
}

impl ImagePage {
    fn initial_size(w: u32, h: u32) -> (u32, u32) {
        if w > IMAGE_ATLAS_SIZE || h > IMAGE_ATLAS_SIZE { (w, h) }
        else { (IMAGE_ATLAS_SIZE, h.next_power_of_two().max(IMAGE_PAGE_START_ROWS)) }
    }

    pub(crate) fn initial_bytes(w: u32, h: u32) -> usize {
        let (pw, ph) = Self::initial_size(w, h);
        (pw as usize).saturating_mul(ph as usize).saturating_mul(4)
    }

    /// Read-only view of the CPU-side RGBA8 shadow buffer (empty in GPU-backed mode once uploaded).
    #[inline]
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Mutable access to the CPU-side RGBA8 shadow buffer.
    /// Automatically advances [`Self::content_gen`] so CPU observers cannot keep stale digests
    /// after in-place texel edits.
    #[inline]
    pub fn data_mut(&mut self) -> &mut Vec<u8> {
        self.bump_content_gen();
        &mut self.data
    }

    /// Allocated capacity in bytes of the CPU-side RGBA8 shadow buffer.
    #[inline]
    pub fn data_capacity(&self) -> usize {
        self.data.capacity()
    }

    /// Whether this page currently holds a live allocation (distinct from `data().is_empty()`, which
    /// is also true in GPU-backed mode once the CPU shadow buffer is released).
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Unique monotonic identity of this page allocation (`0` when wrapped/untracked).
    #[inline]
    pub fn page_id(&self) -> u64 {
        self.page_id
    }

    /// Monotonic content epoch bumped on every write, refresh, resize, shrink, reset, or eviction
    /// of this page (never cleared by GPU upload; `0` when wrapped/untracked).
    #[inline]
    pub fn content_gen(&self) -> u64 {
        self.content_gen
    }

    /// Advances `content_gen` monotonically; if `u64` ever wraps to `0`, latches `page_id = 0` so
    /// CPU observers conservatively forget cached digests and rehash exact texels.
    #[inline]
    pub fn bump_content_gen(&mut self) {
        if self.content_gen == 0 {
            return;
        }
        self.content_gen = self.content_gen.wrapping_add(1);
        if self.content_gen == 0 {
            self.page_id = 0;
        }
    }

    /// Logical RGBA8 footprint of this page's texture in bytes, or 0 when inactive.
    pub fn pixel_bytes(&self) -> usize {
        if self.active {
            (self.width as usize).saturating_mul(self.height as usize).saturating_mul(4)
        } else {
            0
        }
    }

    /// CPU heap bytes currently retained in `self.data`.
    pub fn cpu_bytes(&self) -> usize {
        self.data.len()
    }

    /// Total CPU heap bytes owned by this page (`data`, shelf tables, pending queue, and dirty
    /// rects; excludes `Arc`-shared `Decoded` pixel buffers).
    pub(crate) fn heap_bytes(&self) -> usize {
        let pending_vec = self.pending.capacity().saturating_mul(std::mem::size_of::<PendingWrite>());
        let pending_patches: usize = self.pending.iter().map(|p| p.data.owned_heap_bytes()).sum();
        let dirty_rects = self
            .dirty_rects
            .capacity()
            .saturating_mul(std::mem::size_of::<([u32; 4], [u32; 4])>());
        let deferred_releases = self
            .deferred_gpu_only_releases
            .capacity()
            .saturating_mul(std::mem::size_of::<DeferredGpuOnlyRelease>());
        self.data
            .capacity()
            .saturating_add(self.shelves.heap_bytes())
            .saturating_add(pending_vec)
            .saturating_add(pending_patches)
            .saturating_add(dirty_rects)
            .saturating_add(deferred_releases)
    }

    /// Logical RGBA8 bytes currently occupied by live shelf rows (`<= pixel_bytes()`).
    pub fn used_pixel_bytes(&self) -> usize {
        if self.active {
            let rows = self.shelves.used_rows().min(self.height) as usize;
            (self.width as usize).saturating_mul(rows).saturating_mul(4)
        } else {
            0
        }
    }

    /// Whether this page was drawn from in the last completed frame (or current frame in flight).
    pub fn is_shown(&self) -> bool {
        self.shown || self.touched
    }

    pub(crate) fn is_shelf(&self) -> bool {
        self.active && self.width == IMAGE_ATLAS_SIZE && self.height <= IMAGE_ATLAS_SIZE
    }

    /// Whether this page might accept a relocated slot without evicting a currently shown page.
    pub(crate) fn has_free_space(&self) -> bool {
        !self.active || !self.shown || (self.is_shelf() && self.shelves.has_free_space())
    }

    /// A shelf page starts with the rows its first image needs (at least
    /// `IMAGE_PAGE_START_ROWS`) and grows as its shelves fill (`allocate`), up to
    /// `IMAGE_ATLAS_SIZE`: a window that shows a few icons holds 256 KiB of it, not 4 MiB.
    /// In GPU-backed mode (`retain_cpu == false`), `data` stays empty (0 bytes) and dirty
    /// rectangles upload directly from `Pixels`.
    pub(crate) fn new(w: u32, h: u32, retain_cpu: bool) -> Self {
        let (width, height) = Self::initial_size(w, h);
        let page_id = next_page_id();
        Self {
            width,
            height,
            data: if retain_cpu { vec![0; width as usize * height as usize * 4] } else { Vec::new() },
            dirty: None,
            shelves: Shelves::default(),
            active: true,
            full_upload: true,
            resized: false,
            gpu_uploaded: false,
            deferred_gpu_only_releases: Vec::new(),
            pending: Vec::new(),
            dirty_rects: Vec::new(),
            dirty_overflow: false,
            shown: false,
            touched: false,
            shrink_state: ShelfShrinkState::Active,
            live_slots: 0,
            page_id,
            content_gen: u64::from(page_id != 0),
        }
    }

    pub(crate) fn drop_cpu_data(&mut self) {
        self.data = Vec::new();
        self.bump_content_gen();
    }

    pub(crate) fn mark_dirty_rows(&mut self, y0: u32, y1: u32) {
        self.dirty = Some(self.dirty.map_or((y0, y1), |(a, b)| (a.min(y0), b.max(y1))));
    }

    /// Records a modified atlas-texel rectangle `rect` within `slot` for partial-damage planning.
    /// Must be called before `mark_dirty_rows` so a page whose `dirty` flag was cleared starts
    /// with a fresh list.
    pub(crate) fn record_dirty_rect(&mut self, rect: [u32; 4], slot: [u32; 4]) {
        if self.dirty.is_none() {
            self.dirty_rects.clear();
            self.dirty_overflow = false;
        }
        if self.full_upload || self.resized || self.dirty_overflow || rect[2] == 0 || rect[3] == 0 {
            return;
        }
        if self.dirty_rects.iter().any(|&(r, s)| s == slot && crate::pixels::rect_contains(r, rect)) {
            return;
        }
        self.dirty_rects.retain(|&(r, s)| !(s == slot && crate::pixels::rect_contains(rect, r)));
        if self.dirty_rects.len() >= MAX_PAGE_DIRTY_RECTS {
            self.dirty_overflow = true;
            self.dirty_rects.clear();
        } else {
            self.dirty_rects.push((rect, slot));
        }
    }

    /// Copies a sub-rectangle `[rx, ry, rw, rh]` from a `slot[2]`-wide RGBA frame into `self.data`
    /// at `(slot[0] + rx, slot[1] + ry)`, records its dirty atlas rect, and marks its rows dirty.
    pub(crate) fn copy_subrect_cpu(
        &mut self,
        slot: [u32; 4],
        [rx, ry, rw, rh]: [u32; 4],
        bytes: &[u8],
        mut on_copy_row: impl FnMut(usize),
    ) {
        let [slot_x, slot_y, src_w, _] = slot;
        let dst_row = (self.width * 4) as usize;
        let src_row = (src_w * 4) as usize;
        let copy_bytes = (rw * 4) as usize;
        for line in 0..rh as usize {
            let dst = ((slot_y + ry) as usize + line) * dst_row + (slot_x + rx) as usize * 4;
            let src = (ry as usize + line) * src_row + rx as usize * 4;
            self.data[dst..dst + copy_bytes].copy_from_slice(&bytes[src..src + copy_bytes]);
            on_copy_row(ry as usize + line);
        }
        self.record_dirty_rect([slot_x + rx, slot_y + ry, rw, rh], slot);
        self.mark_dirty_rows(slot_y + ry, slot_y + ry + rh);
        self.bump_content_gen();
    }

    pub(crate) fn queue_pending(&mut self, write: PendingWrite) {
        self.record_dirty_rect(
            [write.x, write.y, write.w, write.h],
            [write.slot_x, write.slot_y, write.slot_w, write.slot_h],
        );
        if !write.data.is_patch() {
            // A full-slot write supersedes every earlier full or sub-rect write for this slot.
            self.pending.retain(|p| !p.same_slot(write.slot_x, write.slot_y, write.slot_w));
        } else {
            // Drop any earlier patch for this slot covered by the new patch while preserving
            // chronological order after any earlier full-slot write.
            let outer = [write.x, write.y, write.w, write.h];
            self.pending.retain(|p| {
                !(p.data.is_patch()
                    && p.same_slot(write.slot_x, write.slot_y, write.slot_w)
                    && crate::pixels::rect_contains(outer, [p.x, p.y, p.w, p.h]))
            });
        }
        self.pending.push(write);
        self.bump_content_gen();
    }

    pub(crate) fn record_cpu_gpu_only_write(
        &mut self,
        slot: [u32; 4],
        handle: &std::sync::Arc<crate::GpuOnlyImage>,
        decoded: &std::sync::Arc<crate::Decoded>,
    ) {
        let [x, y, w, h] = slot;
        self.deferred_gpu_only_releases.retain(|e| {
            e.decoded.strong_count() > 0 && (e.uploaded || !(e.x == x && e.y == y && e.w == w))
        });
        self.deferred_gpu_only_releases.push(DeferredGpuOnlyRelease {
            x,
            y,
            w,
            h,
            uploaded: false,
            handle: std::sync::Arc::clone(handle),
            decoded: std::sync::Arc::downgrade(decoded),
        });
    }

    pub(crate) fn mark_deferred_gpu_only_uploaded(&mut self, y0: u32, y1: u32) {
        self.deferred_gpu_only_releases.retain_mut(|e| {
            if e.decoded.strong_count() == 0 {
                return false;
            }
            if e.y >= y0 && e.y.saturating_add(e.h) <= y1 {
                e.uploaded = true;
            }
            true
        });
    }

    pub(crate) fn reset_deferred_gpu_only_uploaded(&mut self) {
        let height = self.height;
        self.deferred_gpu_only_releases.retain_mut(|e| {
            e.uploaded = false;
            e.decoded.strong_count() > 0 && e.y.saturating_add(e.h) <= height
        });
    }

    pub(crate) fn free_rect(&mut self, x: u32, y: u32, w: u32) {
        if self.active {
            self.shelves.free(self.is_shelf(), x, y, w);
            self.pending.retain(|p| !p.same_slot(x, y, w));
            self.deferred_gpu_only_releases
                .retain(|e| e.uploaded || !(e.x == x && e.y == y && e.w == w));
            self.bump_content_gen();
        }
    }

    /// Whether this page holds a queued incremental sub-rectangle patch (`update_rects`) that
    /// depends on the existing GPU texture contents until drained.
    pub(crate) fn has_pending_patch(&self) -> bool {
        self.pending.iter().any(|p| p.data.is_patch())
    }

    pub(crate) fn reset_shelves(&mut self) {
        self.shelves.reset();
        self.pending.clear();
        self.gpu_uploaded = false;
        self.deferred_gpu_only_releases.clear();
        let _ = self.shrink_state.step(ShelfShrinkEvent::Reset);
        self.bump_content_gen();
    }

    pub(crate) fn empty(&mut self) {
        debug_assert_eq!(self.live_slots, 0, "emptied a page that still holds slots");
        self.shelves.release();
        self.active = false;
        self.dirty = None;
        self.full_upload = false;
        self.resized = false;
        self.gpu_uploaded = false;
        self.deferred_gpu_only_releases = Vec::new();
        self.pending = Vec::new();
        self.dirty_rects = Vec::new();
        self.dirty_overflow = false;
        let _ = self.shrink_state.step(ShelfShrinkEvent::Reset);
        self.data = Vec::new();
        self.bump_content_gen();
    }

    pub(crate) fn rounded_rows(rows: u32) -> u32 {
        rows.next_power_of_two().clamp(IMAGE_PAGE_START_ROWS, IMAGE_ATLAS_SIZE)
    }

    pub(crate) fn target_rows(&self) -> u32 {
        Self::rounded_rows(self.shelves.used_rows())
    }

    /// Shifts CPU pixel rows in place for vertically compacted bands `(old_y, new_y, h)` (sorted
    /// by ascending `old_y` with `new_y < old_y`).
    pub(crate) fn shift_cpu_bands(&mut self, shifts: &[(u32, u32, u32)]) {
        if self.data.is_empty() || shifts.is_empty() {
            return;
        }
        let row_bytes = self.width as usize * 4;
        for &(old_y, new_y, h) in shifts {
            let src_start = old_y as usize * row_bytes;
            let src_end = (old_y + h) as usize * row_bytes;
            let dst_start = new_y as usize * row_bytes;
            if src_end <= self.data.len() && dst_start < src_start {
                self.data.copy_within(src_start..src_end, dst_start);
            }
        }
    }

    /// Rebuilds `self.data` at `target_h` rows by copying each live slot from `old` to `new`.
    pub(crate) fn repack_cpu_slots(&mut self, target_h: u32, placements: &[([u32; 4], [u32; 4])]) {
        if self.data.is_empty() {
            return;
        }
        let stride = self.width as usize * 4;
        let mut out = vec![0u8; stride.saturating_mul(target_h as usize)];
        for &([ox, oy, w, h], [nx, ny, _, _]) in placements {
            let copy_bytes = w as usize * 4;
            for line in 0..h as usize {
                let src = (oy as usize + line) * stride + ox as usize * 4;
                let dst = (ny as usize + line) * stride + nx as usize * 4;
                if src + copy_bytes <= self.data.len() && dst + copy_bytes <= out.len() {
                    out[dst..dst + copy_bytes].copy_from_slice(&self.data[src..src + copy_bytes]);
                }
            }
        }
        self.data = out;
    }

    /// Remaps queued GPU writes and deferred `gpu_only` release records after vertical band compaction.
    pub(crate) fn shift_pending_bands(&mut self, shifts: &[(u32, u32, u32)]) {
        if shifts.is_empty() {
            return;
        }
        for p in &mut self.pending {
            if let Ok(idx) = shifts.binary_search_by_key(&p.slot_y, |&(old_y, _, _)| old_y) {
                let (old_y, new_y, _) = shifts[idx];
                p.y = p.y.saturating_sub(old_y).saturating_add(new_y);
                p.slot_y = new_y;
            }
        }
        for e in &mut self.deferred_gpu_only_releases {
            if let Ok(idx) = shifts.binary_search_by_key(&e.y, |&(old_y, _, _)| old_y) {
                e.y = shifts[idx].1;
            }
        }
    }

    /// Remaps queued GPU writes and deferred `gpu_only` release records after full shelf repacking.
    pub(crate) fn remap_pending(&mut self, placements: &[([u32; 4], [u32; 4])]) {
        if placements.is_empty() {
            return;
        }
        for p in &mut self.pending {
            if let Some(&([ox, oy, _, _], [nx, ny, _, _])) = placements.iter().find(|&&([ox, oy, ow, oh], _)| {
                p.slot_x == ox && p.slot_y == oy && p.slot_w == ow && p.slot_h == oh
            }) {
                p.x = p.x.saturating_sub(ox).saturating_add(nx);
                p.y = p.y.saturating_sub(oy).saturating_add(ny);
                p.slot_x = nx;
                p.slot_y = ny;
            }
        }
        for e in &mut self.deferred_gpu_only_releases {
            if let Some(&(_, [nx, ny, _, _])) = placements.iter().find(|&&([ox, oy, ow, oh], _)| {
                e.x == ox && e.y == oy && e.w == ow && e.h == oh
            }) {
                e.x = nx;
                e.y = ny;
            }
        }
    }

    pub(crate) fn shrink_to_fit_rows(&mut self) {
        if !self.active || !self.is_shelf() { return; }
        let target_h = self.target_rows();
        if target_h < self.height {
            self.height = target_h;
            if !self.data.is_empty() {
                self.data.truncate(self.width as usize * self.height as usize * 4);
                self.data.shrink_to_fit();
            }
            self.full_upload = true;
            self.resized = false;
            self.gpu_uploaded = false;
            self.reset_deferred_gpu_only_uploaded();
            self.dirty = Some((0, self.height));
            self.dirty_rects.clear();
            self.dirty_overflow = false;
            let _ = self.shrink_state.step(ShelfShrinkEvent::Reset);
            self.bump_content_gen();
        }
    }

    /// Shrinks an active shelf page during sustained drawing: immediately when `>= 4×` oversized
    /// relative to its rounded power-of-two target height, or after 2 consecutive sparse active
    /// trims when `>= 2×` oversized (`used_rows <= height / 2`, `height > IMAGE_PAGE_START_ROWS`).
    pub(crate) fn shrink_if_oversized(&mut self) -> bool {
        if !self.active || !self.is_shelf() { return false; }
        let used_rows = self.shelves.used_rows();
        let target_h = self.target_rows();
        let mut shrunk = false;
        for effect in self.shrink_state.step(ShelfShrinkEvent::Trim {
            used_rows,
            height: self.height,
            target_h,
        }) {
            match effect {
                ShelfShrinkEffect::ShrinkToFit => {
                    self.shrink_to_fit_rows();
                    shrunk = true;
                }
            }
        }
        shrunk
    }

    pub(crate) fn allocate_below(&mut self, w: u32, h: u32, max_y: u32) -> Option<(u32, u32)> {
        if !self.active || !self.is_shelf() { return None; }
        self.shelves.alloc_shelf_below(w, h, max_y)
    }

    pub(crate) fn allocate(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        if !self.active { return None; }
        if !self.is_shelf() {
            return self.shelves.alloc_standalone(self.width, self.height, w, h);
        }
        let at = self.shelves.alloc_shelf(w, h)?;
        if self.shelves.used_rows() > self.height {
            self.height = self.shelves.used_rows().next_power_of_two().min(IMAGE_ATLAS_SIZE);
            if !self.data.is_empty() {
                self.data.resize(self.width as usize * self.height as usize * 4, 0);
            }
            self.resized = true;
            self.gpu_uploaded = false;
            self.reset_deferred_gpu_only_uploaded();
            self.dirty = Some((0, self.height));
            self.dirty_rects.clear();
            self.dirty_overflow = false;
            let _ = self.shrink_state.step(ShelfShrinkEvent::Dense);
            self.bump_content_gen();
        } else if self.shelves.used_rows() > self.height / 2 {
            let _ = self.shrink_state.step(ShelfShrinkEvent::Dense);
        }
        Some(at)
    }
}

#[cfg(test)]
mod tests {
    use super::ImagePage;

    #[test]
    fn content_gen_monotonic_and_wrap_latches_untracked() {
        let mut page = ImagePage::new(16, 16, true);
        let id = page.page_id();
        assert_ne!(id, 0);
        assert_eq!(page.content_gen(), 1);
        page.bump_content_gen();
        assert_eq!(page.content_gen(), 2);
        page.content_gen = u64::MAX;
        page.bump_content_gen();
        assert_eq!(page.content_gen(), 0);
        assert_eq!(page.page_id(), 0);
        page.bump_content_gen();
        assert_eq!(page.content_gen(), 0);
        assert_eq!(page.page_id(), 0);
    }

    #[test]
    fn data_mut_auto_bumps_content_gen_and_read_does_not() {
        let mut page = ImagePage::new(8, 8, true);
        let gen0 = page.content_gen();
        assert!(!page.data().is_empty());
        assert_eq!(page.content_gen(), gen0);
        page.data_mut()[0] = 42;
        assert_eq!(page.content_gen(), gen0 + 1);
        assert_eq!(page.data()[0], 42);
    }
}
