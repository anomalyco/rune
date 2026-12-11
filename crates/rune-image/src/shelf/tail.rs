//! Fixed-size shared tail-page metadata and allocation for budgeted `<= 64 px` mip levels.

use super::{ImagePage, Shelves, ShelfShrinkState, next_page_id};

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

impl ImagePage {
    /// Fixed-size tail-page metadata when this page packs budgeted `<= 64 px` tails.
    #[doc(hidden)]
    #[inline]
    pub fn tail_meta(&self) -> Option<TailPageMeta> {
        self.tail
    }

    #[inline]
    pub(crate) fn is_tail_page(&self) -> bool {
        self.tail.is_some()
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

    /// Allocates a fixed-size shared tail shelf page for budgeted `<= 64 px` mip levels.
    pub(crate) fn new_tail(meta: TailPageMeta, retain_cpu: bool) -> Self {
        let (width, height) = match meta {
            TailPageMeta::Rgba8 => (256, 256),
            TailPageMeta::Block { format, .. } => {
                let (bw, bh) = format.block_dimensions();
                (((512 / bw) * bw).max(bw), ((512 / bh) * bh).max(bh))
            }
        };
        let page_id = next_page_id();
        let cpu_data = if retain_cpu && matches!(meta, TailPageMeta::Rgba8) {
            vec![0; width as usize * height as usize * 4]
        } else {
            Vec::new()
        };
        Self::from_parts(width, height, cpu_data, Shelves::default(), page_id, None, None, Some(meta), false)
    }

    /// Allocates a fixed-size slot on a tail page (aligning block tails to block dimensions).
    pub(crate) fn allocate_tail(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        if !self.active {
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
        full_upload: bool,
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
            block,
            standalone,
            tail,
        }
    }
}