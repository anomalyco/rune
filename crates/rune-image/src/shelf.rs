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
mod bands;
mod pending;
mod tail;

pub(crate) use bands::{ShelfShrinkEffect, ShelfShrinkEvent, ShelfShrinkState, Shelves};
pub(crate) use pending::{DeferredGpuOnlyRelease, DeferredGpuOnlyTarget, PendingData, PendingWrite};
pub use tail::{SharedTailPageRef, TailPageMeta, TailShelfAllocator, tail_page_dimensions, tail_page_logical_bytes};

/// Maximum distinct dirty atlas rectangles tracked per page before conservatively falling back
/// to whole-frame image damage.
const MAX_PAGE_DIRTY_RECTS: usize = 64;

/// One stable shelf page, fixed tail page, or an exact-size standalone page for a large image.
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
    /// Whether this page has a pre-uploaded GPU texture (standalone, block, or shared tail) waiting
    /// to be adopted by the renderer with `dirty == None`, so partial-damage planning still
    /// invalidates quads sampling this page.
    pub(crate) pending_adopt: bool,
    /// Dedup flag indicating this page index is already queued in `ImageAtlas::dirty_pages`.
    pub(crate) dirty_queued: bool,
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
    /// Metadata when this page is a standalone block-compressed (ASTC/BC7) mip view.
    block: Option<crate::blocks::BlockPageMeta>,
    /// Metadata when this page is a standalone per-image multi-mip RGBA8 view.
    standalone: Option<crate::gpu_upload::StandalonePageMeta>,
    /// Metadata when this page is a fixed-size shared tail shelf page (budgeted `<= 64 px` tails).
    tail: Option<TailPageMeta>,
    /// Device-shared GPU tail pool texture alias when uploaded off the UI thread (#6505).
    shared_tail: Option<SharedTailPageRef>,
    /// Direct weak reference to the owning source `FrameInner` for standalone/block pages so
    /// `page_gpu_handle` and fallback decoded lookup are O(1) instead of scanning `slots`.
    pub(crate) source_live: Option<std::sync::Weak<crate::pixels::FrameInner>>,
    /// Latest `Slot::upload_rev` for standalone/block single-slot pages (O(1) slot-tag sync).
    pub(crate) source_upload_rev: u64,
    /// Legacy flag retained for `shelf::tail` construction; disjointness now uses per-span
    /// `freed_after` timestamps inside `self.shelves`.
    #[allow(dead_code)]
    pub(crate) has_freed_since_reset: bool,
}

impl ImagePage {
    fn initial_size_for(w: u32, h: u32, full_shelf: bool) -> (u32, u32) {
        if w > IMAGE_ATLAS_SIZE || h > IMAGE_ATLAS_SIZE { (w, h) }
        else if full_shelf { (IMAGE_ATLAS_SIZE, IMAGE_ATLAS_SIZE) }
        else { (IMAGE_ATLAS_SIZE, Self::rounded_rows(h)) }
    }

    pub(crate) fn initial_bytes_for(w: u32, h: u32, full_shelf: bool) -> usize {
        let (pw, ph) = Self::initial_size_for(w, h, full_shelf);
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

    /// Block-compressed metadata when this page displays a standalone ASTC/BC7 mip level.
    #[doc(hidden)]
    #[inline]
    pub fn block_meta(&self) -> Option<crate::blocks::BlockPageMeta> {
        self.block
    }

    /// Whether this page displays a standalone block-compressed (ASTC/BC7) mip level.
    #[inline]
    pub(crate) fn is_block(&self) -> bool {
        self.block.is_some()
    }

    /// Standalone per-image RGBA8 metadata when this page displays a standalone mip view.
    #[doc(hidden)]
    #[inline]
    pub fn standalone_meta(&self) -> Option<crate::gpu_upload::StandalonePageMeta> {
        self.standalone
    }

    /// Whether this page displays a standalone per-image RGBA8 mip view.
    #[inline]
    pub(crate) fn is_standalone_rgba(&self) -> bool {
        self.standalone.is_some()
    }

    /// Whether this page displays any standalone per-image multi-mip view (block or RGBA8).
    #[inline]
    pub(crate) fn is_standalone_image(&self) -> bool {
        self.block.is_some() || self.standalone.is_some()
    }

    pub(crate) fn set_block_meta(&mut self, meta: crate::blocks::BlockPageMeta) {
        self.block = Some(meta);
        self.standalone = None;
        self.bump_content_gen();
    }

    pub(crate) fn set_standalone_meta(&mut self, meta: crate::gpu_upload::StandalonePageMeta) {
        self.standalone = Some(meta);
        self.block = None;
        self.bump_content_gen();
    }

    /// Logical footprint of this page's texture in bytes, or 0 when inactive.
    pub fn pixel_bytes(&self) -> usize {
        if !self.active {
            return 0;
        }
        if self.tail.is_some() {
            self.tail_page_bytes() as usize
        } else if let Some(meta) = self.block {
            meta.level_bytes
        } else if let Some(meta) = self.standalone {
            meta.level_bytes
        } else {
            (self.width as usize).saturating_mul(self.height as usize).saturating_mul(4)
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

    /// Logical bytes currently occupied by live shelf rows or block data (`<= pixel_bytes()`).
    pub fn used_pixel_bytes(&self) -> usize {
        if !self.active {
            return 0;
        }
        if let Some(meta) = self.block {
            meta.level_bytes
        } else if let Some(meta) = self.standalone {
            meta.level_bytes
        } else {
            let rows = self.shelves.used_rows().min(self.height) as usize;
            (self.width as usize).saturating_mul(rows).saturating_mul(4)
        }
    }

    /// Whether this page was drawn from in the last completed frame (or current frame in flight).
    pub fn is_shown(&self) -> bool {
        self.shown || self.touched
    }

    pub(crate) fn is_shelf(&self) -> bool {
        !self.is_standalone_image() && !self.is_tail_page() && self.active && self.width == IMAGE_ATLAS_SIZE && self.height <= IMAGE_ATLAS_SIZE
    }

    /// Whether this page might accept a relocated slot without evicting a currently shown page.
    pub(crate) fn has_free_space(&self) -> bool {
        !self.active || (!self.is_standalone_image() && !self.is_tail_page() && (!self.shown || (self.is_shelf() && self.shelves.has_free_space())))
    }

    /// A shelf page starts with the rows its first image needs (at least
    /// `IMAGE_PAGE_START_ROWS`) and grows as its shelves fill (`allocate`), up to
    /// `IMAGE_ATLAS_SIZE`: a window that shows a few icons holds 256 KiB of it, not 4 MiB.
    /// In GPU-backed mode (`retain_cpu == false`), `data` stays empty (0 bytes) and dirty
    /// rectangles upload directly from `Pixels`.
    #[cfg(test)]
    pub(crate) fn new(w: u32, h: u32, retain_cpu: bool) -> Self {
        Self::new_with_shelf_rows(w, h, retain_cpu, false)
    }

    /// Creates a shelf or oversized page; when `full_shelf` is true (2nd+ shelf page once page 0
    /// has already filled), allocates all `IMAGE_ATLAS_SIZE` rows upfront to avoid growth spikes.
    pub(crate) fn new_with_shelf_rows(w: u32, h: u32, retain_cpu: bool, full_shelf: bool) -> Self {
        let (width, height) = Self::initial_size_for(w, h, full_shelf);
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
            pending_adopt: false,
            dirty_queued: false,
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
            block: None,
            standalone: None,
            tail: None,
            shared_tail: None,
            source_live: None,
            source_upload_rev: 0,
            has_freed_since_reset: false,
        }
    }

    /// Allocates a standalone block-compressed page holding one mip-level view; CPU RGBA fallback
    /// pixels stay unallocated on the GPU path and materialize lazily via `read_page_rgba` or
    /// `ImageAtlas::set_backing(Backing::Cpu)`.
    pub(crate) fn new_block(w: u32, h: u32, meta: crate::blocks::BlockPageMeta) -> Self {
        let page_id = next_page_id();
        let mut shelves = Shelves::default();
        shelves.alloc_standalone(w, h, w, h);
        Self {
            width: w,
            height: h,
            data: Vec::new(),
            dirty: Some((0, h)),
            shelves,
            active: true,
            full_upload: true,
            resized: false,
            gpu_uploaded: false,
            pending_adopt: false,
            dirty_queued: false,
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
            block: Some(meta),
            standalone: None,
            tail: None,
            shared_tail: None,
            source_live: None,
            source_upload_rev: 0,
            has_freed_since_reset: false,
        }
    }

    /// Allocates a standalone per-image RGBA8 page holding one mip-level view.
    pub(crate) fn new_standalone(
        w: u32,
        h: u32,
        meta: crate::gpu_upload::StandalonePageMeta,
        pre_uploaded: bool,
    ) -> Self {
        let page_id = next_page_id();
        let mut shelves = Shelves::default();
        shelves.alloc_standalone(w, h, w, h);
        Self {
            width: w,
            height: h,
            data: Vec::new(),
            dirty: (!pre_uploaded).then_some((0, h)),
            shelves,
            active: true,
            full_upload: !pre_uploaded,
            resized: false,
            gpu_uploaded: pre_uploaded,
            pending_adopt: pre_uploaded,
            dirty_queued: false,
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
            block: None,
            standalone: Some(meta),
            tail: None,
            shared_tail: None,
            source_live: None,
            source_upload_rev: 0,
            has_freed_since_reset: false,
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

    pub(crate) fn record_deferred_gpu_only(&mut self, slot: [u32; 4], target: DeferredGpuOnlyTarget) {
        let [x, y, w, h] = slot;
        self.deferred_gpu_only_releases.retain(|e| {
            e.is_alive() && (e.uploaded || !(e.x == x && e.y == y && e.w == w))
        });
        self.deferred_gpu_only_releases.push(DeferredGpuOnlyRelease {
            x, y, w, h, uploaded: false, target,
        });
    }

    pub(crate) fn record_cpu_gpu_only_write(
        &mut self,
        slot: [u32; 4],
        handle: &std::sync::Arc<crate::GpuOnlyImage>,
        decoded: &std::sync::Arc<crate::Decoded>,
    ) {
        self.record_deferred_gpu_only(slot, DeferredGpuOnlyTarget::Decoded {
            handle: std::sync::Arc::clone(handle),
            decoded: std::sync::Arc::downgrade(decoded),
        });
    }

    pub(crate) fn record_cpu_gpu_only_pixels_write(
        &mut self,
        slot: [u32; 4],
        bytes: &std::sync::Arc<crate::pixels::GpuOnlyRgbaBytes>,
    ) {
        self.record_deferred_gpu_only(slot, DeferredGpuOnlyTarget::Pixels(std::sync::Arc::downgrade(bytes)));
    }

    pub(crate) fn mark_deferred_gpu_only_uploaded(&mut self, y0: u32, y1: u32) {
        self.deferred_gpu_only_releases.retain_mut(|e| {
            if !e.is_alive() { return false; }
            if e.y >= y0 && e.y.saturating_add(e.h) <= y1 { e.uploaded = true; }
            true
        });
    }

    pub(crate) fn reset_deferred_gpu_only_uploaded(&mut self) {
        let height = self.height;
        self.deferred_gpu_only_releases.retain_mut(|e| {
            e.uploaded = false;
            e.is_alive() && e.y.saturating_add(e.h) <= height
        });
    }

    pub(crate) fn free_rect(&mut self, x: u32, y: u32, w: u32) {
        if self.active {
            if self.shared_tail.is_none() {
                match self.tail {
                    Some(TailPageMeta::Rgba8) => self.shelves.free_bounded(true, x, y, w, self.width),
                    Some(TailPageMeta::Block { format, .. }) => {
                        let (bw, _) = format.block_dimensions();
                        self.shelves.free_bounded(true, x, y, w.next_multiple_of(bw), self.width);
                    }
                    None => self.shelves.free(self.is_shelf(), x, y, w),
                }
            }
            self.has_freed_since_reset = true;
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
        self.shelves.reset_with_current_serial();
        self.has_freed_since_reset = false;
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
        self.pending_adopt = false;
        self.deferred_gpu_only_releases = Vec::new();
        self.pending = Vec::new();
        self.dirty_rects = Vec::new();
        self.dirty_overflow = false;
        let _ = self.shrink_state.step(ShelfShrinkEvent::Reset);
        self.data = Vec::new();
        self.block = None;
        self.standalone = None;
        self.tail = None;
        self.shared_tail = None;
        self.source_live = None;
        self.source_upload_rev = 0;
        self.has_freed_since_reset = false;
        self.bump_content_gen();
    }

    /// Quantizes shelf height: power-of-two (`64, 128, 256`) up to `256` rows, and `128`-row
    /// (`512 KiB`) increments above `256` (`384, 512, 640, 768, 896, 1024`), clamped at max height.
    pub(crate) fn rounded_rows(rows: u32) -> u32 {
        if rows <= 256 {
            rows.next_power_of_two().clamp(IMAGE_PAGE_START_ROWS, IMAGE_ATLAS_SIZE)
        } else {
            rows.min(IMAGE_ATLAS_SIZE).next_multiple_of(128).min(IMAGE_ATLAS_SIZE)
        }
    }

    /// Tight `64`-row (`256 KiB`) fit used at `Rest::Idle` to drop oversized idle GPU textures.
    pub(crate) fn tight_rows(rows: u32) -> u32 {
        rows.min(IMAGE_ATLAS_SIZE).next_multiple_of(IMAGE_PAGE_START_ROWS).clamp(IMAGE_PAGE_START_ROWS, IMAGE_ATLAS_SIZE)
    }

    pub(crate) fn target_rows(&self) -> u32 { Self::rounded_rows(self.shelves.used_rows()) }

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

    fn shrink_to_rows(&mut self, target_h: u32) {
        if !self.active || !self.is_shelf() || target_h >= self.height { return; }
        self.height = target_h;
        if !self.data.is_empty() {
            self.data.truncate(self.width as usize * self.height as usize * 4);
            self.data.shrink_to_fit();
        }
        self.shelves.reset_virgin_after_recreate();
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

    pub(crate) fn shrink_to_fit_rows(&mut self) { self.shrink_to_rows(self.target_rows()); }

    pub(crate) fn shrink_to_tight_rows(&mut self) { self.shrink_to_rows(Self::tight_rows(self.shelves.used_rows())); }

    /// Shrinks an active shelf page during sustained drawing: immediately when `>= 4×` oversized
    /// relative to its quantized target height, or after 2 consecutive sparse active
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

    pub(crate) fn allocate_below(&mut self, w: u32, h: u32, max_y: u32) -> Option<(u32, u32, bool)> {
        if !self.active || !self.is_shelf() { return None; }
        self.shelves.alloc_shelf_below_checked(w, h, max_y, self.data.is_empty())
    }

    pub(crate) fn allocate(&mut self, w: u32, h: u32) -> Option<(u32, u32, bool)> {
        if !self.active || self.is_standalone_image() || self.is_tail_page() { return None; }
        if !self.is_shelf() {
            return self.shelves.alloc_standalone_checked(self.width, self.height, w, h);
        }
        let at = self.shelves.alloc_shelf_checked(w, h, self.data.is_empty())?;
        if self.shelves.used_rows() > self.height {
            self.height = Self::rounded_rows(self.shelves.used_rows());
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

    #[test]
    fn rounded_rows_uses_128_row_steps_above_256_and_tight_rows_uses_64_row_steps() {
        for (rows, expected) in [
            (0, 64), (1, 64), (64, 64), (65, 128), (128, 128), (129, 256), (256, 256),
            (257, 384), (360, 384), (384, 384), (385, 512), (512, 512),
            (513, 640), (640, 640), (641, 768), (768, 768),
            (769, 896), (896, 896), (897, 1024), (1024, 1024), (u32::MAX, 1024),
        ] {
            assert_eq!(ImagePage::rounded_rows(rows), expected, "rounded_rows({rows})");
        }
        for (rows, expected) in [
            (0, 64), (64, 64), (65, 128), (129, 192), (192, 192), (193, 256),
            (257, 320), (360, 384), (392, 448), (513, 576), (769, 832), (1024, 1024), (u32::MAX, 1024),
        ] {
            assert_eq!(ImagePage::tight_rows(rows), expected, "tight_rows({rows})");
        }
    }
}
