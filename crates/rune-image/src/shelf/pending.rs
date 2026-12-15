//! Queued GPU uploads and deferred `gpu_only` release tracking for [`super::ImagePage`].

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
    /// True when this write targets freshly allocated virgin shelf texels never sampled by any
    /// prior GPU frame, allowing direct `replaceRegion` without waiting or rotating.
    pub(crate) disjoint: bool,
    pub(crate) data: PendingData,
}

impl PendingWrite {
    pub(crate) fn same_slot(&self, x: u32, y: u32, w: u32) -> bool {
        self.slot_x == x && self.slot_y == y && self.slot_w == w
    }

    pub(crate) fn is_full_slot(&self, x: u32, y: u32, w: u32, h: u32) -> bool {
        !self.data.is_patch() && self.x == x && self.y == y && self.w == w && self.h == h
    }

    /// Tightly packed RGBA8 upload footprint of this write in bytes.
    #[inline]
    pub(crate) fn byte_len(&self) -> usize {
        (self.w as usize)
            .saturating_mul(self.h as usize)
            .saturating_mul(4)
    }
}

/// Target buffer recorded for deferred CPU release after a `Backing::Cpu` upload drains and
/// `ImageAtlas::release_cpu_pages()` commits the transition to `Backing::Gpu`.
pub(crate) enum DeferredGpuOnlyTarget {
    Decoded {
        handle: std::sync::Arc<crate::GpuOnlyImage>,
        decoded: std::sync::Weak<crate::Decoded>,
    },
    Pixels(std::sync::Weak<crate::pixels::GpuOnlyRgbaBytes>),
}

/// A `gpu_only` buffer copied into [`super::ImagePage::data`] for a specific slot while in
/// `Backing::Cpu`, tracked until that slot's rows are uploaded and `release_cpu_pages()` runs.
pub(crate) struct DeferredGpuOnlyRelease {
    pub(crate) x: u32,
    pub(crate) y: u32,
    pub(crate) w: u32,
    pub(crate) h: u32,
    pub(crate) uploaded: bool,
    pub(crate) target: DeferredGpuOnlyTarget,
}

impl DeferredGpuOnlyRelease {
    #[inline]
    pub(crate) fn is_alive(&self) -> bool {
        match &self.target {
            DeferredGpuOnlyTarget::Decoded { decoded, .. } => decoded.strong_count() > 0,
            DeferredGpuOnlyTarget::Pixels(bytes) => bytes.strong_count() > 0,
        }
    }
}
