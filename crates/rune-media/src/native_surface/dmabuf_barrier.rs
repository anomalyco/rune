//! Queue-family ownership transfer and cache barrier planning for imported Linux dmabufs.
//!
//! Pure data and selection logic shared by `linux.rs` and cross-platform unit tests so barrier
//! parameters, fallback behaviour when `VK_EXT_queue_family_foreign` is unavailable, and
//! per-batch image deduplication are verified on every host OS.

/// Matches `VK_QUEUE_FAMILY_EXTERNAL` (`~1u32` = `0xFFFF_FFFE`).
pub(crate) const VK_QUEUE_FAMILY_EXTERNAL: u32 = !1;
/// Matches `VK_QUEUE_FAMILY_FOREIGN_EXT` (`~2u32` = `0xFFFF_FFFD`).
pub(crate) const VK_QUEUE_FAMILY_FOREIGN_EXT: u32 = !2;

/// Which external queue family owns an imported dmabuf while the external producer writes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExternalQueueFamily {
    /// `VK_EXT_queue_family_foreign` is enabled on the Vulkan device (`VK_QUEUE_FAMILY_FOREIGN_EXT`).
    Foreign,
    /// Fallback when `VK_EXT_queue_family_foreign` is not enabled (`VK_QUEUE_FAMILY_EXTERNAL` +
    /// global memory barrier to force GPU cache invalidation and flushes).
    ExternalFallback,
}

impl ExternalQueueFamily {
    /// Picks `Foreign` when `VK_EXT_queue_family_foreign` is enabled on the device, otherwise
    /// `ExternalFallback`.
    pub(crate) fn from_extension_support(has_queue_family_foreign: bool) -> Self {
        if has_queue_family_foreign {
            Self::Foreign
        } else {
            Self::ExternalFallback
        }
    }

    /// Raw Vulkan queue-family sentinel (`VK_QUEUE_FAMILY_FOREIGN_EXT` or
    /// `VK_QUEUE_FAMILY_EXTERNAL`).
    pub(crate) fn raw(self) -> u32 {
        match self {
            Self::Foreign => VK_QUEUE_FAMILY_FOREIGN_EXT,
            Self::ExternalFallback => VK_QUEUE_FAMILY_EXTERNAL,
        }
    }
}

/// Direction of an external dmabuf ownership transfer around Rune's GPU copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TransferPhase {
    /// Before `copy_texture_to_texture`: acquire from the external producer into Rune's queue
    /// family and transition `GENERAL -> TRANSFER_SRC_OPTIMAL`.
    Acquire,
    /// After `copy_texture_to_texture`: release back to the external producer and transition
    /// `TRANSFER_SRC_OPTIMAL -> GENERAL` before `on_read` lets the producer overwrite the buffer.
    Release,
}

/// Abstract image layout used by dmabuf acquire/release barriers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImageLayout {
    General,
    TransferSrcOptimal,
}

/// Pipeline stage mask (subset needed for dmabuf transfer barriers).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PipelineStage {
    TopOfPipe,
    Transfer,
    BottomOfPipe,
    AllCommands,
}

/// Memory access mask (subset needed for dmabuf transfer barriers).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AccessMask {
    None,
    TransferRead,
    MemoryWrite,
    MemoryReadWrite,
}

/// Global `VkMemoryBarrier` emitted alongside image barriers in the `ExternalFallback` path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MemoryBarrierSpec {
    pub(crate) src_access: AccessMask,
    pub(crate) dst_access: AccessMask,
}

/// Complete specification for a single `vkCmdPipelineBarrier` call acquiring or releasing a
/// batch of imported dmabuf images.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BarrierSpec {
    pub(crate) src_stage: PipelineStage,
    pub(crate) dst_stage: PipelineStage,
    pub(crate) src_access: AccessMask,
    pub(crate) dst_access: AccessMask,
    pub(crate) old_layout: ImageLayout,
    pub(crate) new_layout: ImageLayout,
    pub(crate) src_queue_family: u32,
    pub(crate) dst_queue_family: u32,
    pub(crate) memory_barrier: Option<MemoryBarrierSpec>,
}

impl BarrierSpec {
    /// Computes the Vulkan barrier parameters for acquiring or releasing imported dmabufs on
    /// `queue_family_index`.
    pub(crate) fn plan(
        phase: TransferPhase,
        external: ExternalQueueFamily,
        queue_family_index: u32,
    ) -> Self {
        let external_raw = external.raw();
        match (phase, external) {
            (TransferPhase::Acquire, ExternalQueueFamily::Foreign) => Self {
                src_stage: PipelineStage::TopOfPipe,
                dst_stage: PipelineStage::Transfer,
                src_access: AccessMask::None,
                dst_access: AccessMask::TransferRead,
                old_layout: ImageLayout::General,
                new_layout: ImageLayout::TransferSrcOptimal,
                src_queue_family: external_raw,
                dst_queue_family: queue_family_index,
                memory_barrier: None,
            },
            (TransferPhase::Release, ExternalQueueFamily::Foreign) => Self {
                src_stage: PipelineStage::Transfer,
                dst_stage: PipelineStage::BottomOfPipe,
                src_access: AccessMask::TransferRead,
                dst_access: AccessMask::None,
                old_layout: ImageLayout::TransferSrcOptimal,
                new_layout: ImageLayout::General,
                src_queue_family: queue_family_index,
                dst_queue_family: external_raw,
                memory_barrier: None,
            },
            (TransferPhase::Acquire, ExternalQueueFamily::ExternalFallback) => Self {
                src_stage: PipelineStage::AllCommands,
                dst_stage: PipelineStage::Transfer,
                src_access: AccessMask::None,
                dst_access: AccessMask::TransferRead,
                old_layout: ImageLayout::General,
                new_layout: ImageLayout::TransferSrcOptimal,
                src_queue_family: external_raw,
                dst_queue_family: queue_family_index,
                memory_barrier: Some(MemoryBarrierSpec {
                    src_access: AccessMask::MemoryWrite,
                    dst_access: AccessMask::TransferRead,
                }),
            },
            (TransferPhase::Release, ExternalQueueFamily::ExternalFallback) => Self {
                src_stage: PipelineStage::Transfer,
                dst_stage: PipelineStage::AllCommands,
                src_access: AccessMask::TransferRead,
                dst_access: AccessMask::None,
                old_layout: ImageLayout::TransferSrcOptimal,
                new_layout: ImageLayout::General,
                src_queue_family: queue_family_index,
                dst_queue_family: external_raw,
                memory_barrier: Some(MemoryBarrierSpec {
                    src_access: AccessMask::TransferRead,
                    dst_access: AccessMask::MemoryReadWrite,
                }),
            },
        }
    }
}

/// Deduplicates image handles in a batch into `out` while preserving first-seen order so the same
/// `VkImage` is never transitioned twice in one acquire or release `vkCmdPipelineBarrier`.
pub(crate) fn dedup_handles_into<T: Copy + Eq>(handles: &[T], out: &mut Vec<T>) {
    out.clear();
    out.reserve(handles.len());
    for &handle in handles {
        if !out.contains(&handle) {
            out.push(handle);
        }
    }
}

/// Deduplicates image handles in a batch while preserving first-seen order so the same `VkImage`
/// is never transitioned twice in one acquire or release `vkCmdPipelineBarrier`.
#[cfg(test)]
pub(crate) fn dedup_handles<T: Copy + Eq>(handles: &[T]) -> Vec<T> {
    let mut unique = Vec::with_capacity(handles.len());
    dedup_handles_into(handles, &mut unique);
    unique
}
