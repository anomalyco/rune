//! Fixed-size shared tail-page metadata, device-shared tail references, and bounded shelf
//! allocation for budgeted `<= 64 px` mip levels.

use std::sync::Weak;
use std::sync::atomic::{AtomicBool, Ordering};

use super::{ImagePage, Shelves, ShelfShrinkState, next_page_id};
use crate::gpu_upload::GpuImageHandle;

/// Fixed-size shared tail-page format for budgeted `<= 64 px` mip levels.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TailPageMeta {
    /// Fixed `256 × 256` RGBA8 sRGB shared tail page (`256 KiB`, written once, never moved).
    Rgba8,
    /// Fixed block-compressed shared tail page (up to `512 × 512` aligned to block footprint,
    /// `256 KiB` for 4×4 ASTC/BC7, written once, never moved).
    Block {
        format: crate::BlockFormat,
        srgb: bool,
        premultiplied: bool,
    },
}

/// Fixed texture dimensions `(width, height)` for a shared tail page of `meta`.
#[doc(hidden)]
pub fn tail_page_dimensions(meta: TailPageMeta) -> (u32, u32) {
    match meta {
        TailPageMeta::Rgba8 => (256, 256),
        TailPageMeta::Block { format, .. } => {
            let (bw, bh) = format.block_dimensions();
            (((512 / bw) * bw).max(bw), ((512 / bh) * bh).max(bh))
        }
    }
}

/// Logical GPU byte size of one fixed shared tail page of `meta`.
#[doc(hidden)]
pub fn tail_page_logical_bytes(meta: TailPageMeta) -> u64 {
    let (w, h) = tail_page_dimensions(meta);
    match meta {
        TailPageMeta::Rgba8 => u64::from(w).saturating_mul(u64::from(h)).saturating_mul(4),
        TailPageMeta::Block { format, .. } => format.level_byte_len(w, h).unwrap_or(0) as u64,
    }
}

/// Device-shared GPU tail page texture reference bound into an [`crate::pixels::ImageAtlas`] page
/// without duplicating VRAM or performing UI-thread texture writes (#6505).
#[doc(hidden)]
#[derive(Clone)]
pub struct SharedTailPageRef {
    pub device_key: u64,
    pub tail_page_id: u64,
    pub texture: GpuImageHandle,
    pub alive: Weak<AtomicBool>,
}

impl SharedTailPageRef {
    #[inline]
    pub fn is_live(&self) -> bool {
        self.alive
            .upgrade()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
    }
}

/// Bounded fixed-size shelf allocator exposed to `rune-render`'s device-shared tail pool so GPU
/// tail packing shares the exact same shelf algorithm as CPU fallback tail pages.
#[doc(hidden)]
#[derive(Default)]
pub struct TailShelfAllocator(Shelves);

impl TailShelfAllocator {
    pub fn new() -> Self {
        Self(Shelves::default())
    }

    pub fn allocate(
        &mut self,
        meta: TailPageMeta,
        w: u32,
        h: u32,
        page_w: u32,
        page_h: u32,
    ) -> Option<(u32, u32)> {
        let (aw, ah) = match meta {
            TailPageMeta::Rgba8 => (w, h),
            TailPageMeta::Block { format, .. } => {
                let (bw, bh) = format.block_dimensions();
                (w.next_multiple_of(bw), h.next_multiple_of(bh))
            }
        };
        self.0.alloc_shelf_bounded(aw, ah, page_w, page_h)
    }

    pub fn free(&mut self, meta: TailPageMeta, x: u32, y: u32, w: u32, page_w: u32) {
        match meta {
            TailPageMeta::Rgba8 => self.0.free_bounded(true, x, y, w, page_w),
            TailPageMeta::Block { format, .. } => {
                let (bw, _) = format.block_dimensions();
                self.0.free_bounded(true, x, y, w.next_multiple_of(bw), page_w);
            }
        }
    }
}

impl ImagePage {
    /// Fixed-size tail-page metadata when this page packs budgeted `<= 64 px` tails.
    #[doc(hidden)]
    #[inline]
    pub fn tail_meta(&self) -> Option<TailPageMeta> {
        self.tail
    }

    /// Device-shared GPU tail page texture reference when this page aliases a per-device tail
    /// pool texture uploaded off the UI thread.
    #[doc(hidden)]
    #[inline]
    pub fn shared_tail_ref(&self) -> Option<&SharedTailPageRef> {
        self.shared_tail.as_ref()
    }

    #[inline]
    pub(crate) fn is_tail_page(&self) -> bool {
        self.tail.is_some()
    }

    #[inline]
    pub(crate) fn is_shared_tail_page(&self) -> bool {
        self.shared_tail.is_some()
    }

    /// Whether a previous upload attempt saw missing `with_gpu_only(true)` CPU pixels and queued
    /// an async reload, requiring a follow-up full upload once decoded pixels return.
    #[doc(hidden)]
    #[inline]
    pub fn needs_upload_retry(&self) -> bool {
        self.full_upload && !self.gpu_uploaded
    }

    /// Logical GPU byte footprint of this fixed tail page (`0` if not a tail page or inactive).
    #[inline]
    pub(crate) fn tail_page_bytes(&self) -> u64 {
        if !self.active {
            return 0;
        }
        match self.tail {
            Some(TailPageMeta::Rgba8) => {
                u64::from(self.width).saturating_mul(u64::from(self.height)).saturating_mul(4)
            }
            Some(TailPageMeta::Block { format, .. }) => {
                format.level_byte_len(self.width, self.height).unwrap_or(0) as u64
            }
            None => 0,
        }
    }

    /// Allocates a fixed-size per-atlas fallback tail shelf page (CPU-only / `wasm32`).
    pub(crate) fn new_tail(meta: TailPageMeta, retain_cpu: bool) -> Self {
        let (width, height) = tail_page_dimensions(meta);
        let page_id = next_page_id();
        let cpu_data = if retain_cpu && matches!(meta, TailPageMeta::Rgba8) {
            vec![0; width as usize * height as usize * 4]
        } else {
            Vec::new()
        };
        Self::from_parts(
            width,
            height,
            cpu_data,
            Shelves::default(),
            page_id,
            None,
            None,
            Some(meta),
            None,
            false,
            false,
        )
    }

    /// Creates a zero-copy atlas page view aliasing a device-shared GPU tail pool texture.
    pub(crate) fn new_shared_tail(
        width: u32,
        height: u32,
        meta: TailPageMeta,
        shared: SharedTailPageRef,
    ) -> Self {
        let page_id = next_page_id();
        Self::from_parts(
            width,
            height,
            Vec::new(),
            Shelves::default(),
            page_id,
            None,
            None,
            Some(meta),
            Some(shared),
            false,
            true,
        )
    }

    /// Allocates a fixed-size slot on a fallback per-atlas tail page.
    pub(crate) fn allocate_tail(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        if !self.active || self.shared_tail.is_some() {
            return None;
        }
        let (aw, ah) = match self.tail? {
            TailPageMeta::Rgba8 => (w, h),
            TailPageMeta::Block { format, .. } => {
                let (bw, bh) = format.block_dimensions();
                (w.next_multiple_of(bw), h.next_multiple_of(bh))
            }
        };
        self.shelves.alloc_shelf_bounded(aw, ah, self.width, self.height)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn from_parts(
        width: u32,
        height: u32,
        data: Vec<u8>,
        shelves: Shelves,
        page_id: u64,
        block: Option<crate::blocks::BlockPageMeta>,
        standalone: Option<crate::gpu_upload::StandalonePageMeta>,
        tail: Option<TailPageMeta>,
        shared_tail: Option<SharedTailPageRef>,
        full_upload: bool,
        gpu_uploaded: bool,
    ) -> Self {
        Self {
            width,
            height,
            data,
            dirty: None,
            shelves,
            active: true,
            full_upload,
            resized: false,
            gpu_uploaded,
            pending_adopt: shared_tail.is_some(),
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
            block,
            standalone,
            tail,
            shared_tail,
            source_live: None,
            source_upload_rev: 0,
            has_freed_since_reset: false,
        }
    }
}