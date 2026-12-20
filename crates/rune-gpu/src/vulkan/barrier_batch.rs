//! Stack-first coalescing batch for Vulkan [`vk::ImageMemoryBarrier`] transitions.
//!
//! Collects disjoint image layout/access transitions inside a single scope (a multi-mip/layer
//! subresource transition, render-pass pre-transitions, or post-pass shader-read transitions),
//! merges adjacent `(mip, layer)` rectangles with identical metadata, unions
//! `srcStageMask` / `dstStageMask`, and flushes early whenever an incoming barrier overlaps an
//! already-queued subresource or changes `dependencyFlags`.

#![forbid(unsafe_code)]

use rune_alloc::SmallVec;

use crate::vulkan::device::ImageAccessState;
use crate::vulkan::vk_ffi as vk;

/// Inline barrier capacity before spilling to a heap `Vec` (zero allocations for common batches).
pub(crate) const INLINE_IMAGE_BARRIERS: usize = 8;

/// Builds a single-subresource `(mip, layer)` image barrier from `prev` to `target`.
#[inline]
#[must_use]
pub(crate) fn image_barrier(
    image: vk::Image,
    aspect_mask: vk::ImageAspectFlags,
    mip: u32,
    layer: u32,
    prev: ImageAccessState,
    target: ImageAccessState,
) -> vk::ImageMemoryBarrier {
    vk::ImageMemoryBarrier {
        src_access_mask: prev.access,
        dst_access_mask: target.access,
        old_layout: prev.layout,
        new_layout: target.layout,
        src_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
        dst_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
        image,
        subresource_range: vk::ImageSubresourceRange {
            aspect_mask,
            base_mip_level: mip,
            level_count: 1,
            base_array_layer: layer,
            layer_count: 1,
        },
        ..Default::default()
    }
}

/// Accumulates disjoint `vk::ImageMemoryBarrier` entries to emit in one `vkCmdPipelineBarrier`.
#[derive(Clone, Debug, Default)]
pub(crate) struct ImageBarrierBatch {
    barriers: SmallVec<vk::ImageMemoryBarrier, INLINE_IMAGE_BARRIERS>,
    src_stage: vk::PipelineStageFlags,
    dst_stage: vk::PipelineStageFlags,
    dependency_flags: vk::DependencyFlags,
}

impl ImageBarrierBatch {
    /// Creates an empty batch backed by inline storage.
    #[inline]
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    #[inline]
    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.barriers.is_empty()
    }

    #[cfg(test)]
    #[inline]
    #[must_use]
    pub(crate) fn len(&self) -> usize {
        self.barriers.len()
    }

    /// Appends `barrier` to the batch, coalescing adjacent compatible subresource ranges.
    ///
    /// Flushes the existing batch via `emit` first if `dependency_flags` differs or if `barrier`
    /// overlaps any already-queued subresource (preserving strict sequential ordering when the
    /// same subresource transitions more than once). Empty subresource ranges are ignored.
    pub(crate) fn push(
        &mut self,
        src_stage: vk::PipelineStageFlags,
        dst_stage: vk::PipelineStageFlags,
        dependency_flags: vk::DependencyFlags,
        barrier: vk::ImageMemoryBarrier,
        emit: impl FnOnce(
            vk::PipelineStageFlags,
            vk::PipelineStageFlags,
            vk::DependencyFlags,
            &[vk::ImageMemoryBarrier],
        ),
    ) {
        if barrier.subresource_range.level_count == 0
            || barrier.subresource_range.layer_count == 0
        {
            return;
        }
        if !self.barriers.is_empty()
            && (self.dependency_flags != dependency_flags
                || self.barriers.iter().any(|existing| barriers_overlap(existing, &barrier)))
        {
            self.flush(emit);
        }
        if self.barriers.is_empty() {
            self.src_stage = src_stage;
            self.dst_stage = dst_stage;
            self.dependency_flags = dependency_flags;
        } else {
            self.src_stage |= src_stage;
            self.dst_stage |= dst_stage;
        }
        self.insert_coalesced(barrier);
    }

    /// Emits all pending barriers via `emit` and resets the batch (retaining capacity).
    pub(crate) fn flush(
        &mut self,
        emit: impl FnOnce(
            vk::PipelineStageFlags,
            vk::PipelineStageFlags,
            vk::DependencyFlags,
            &[vk::ImageMemoryBarrier],
        ),
    ) {
        if self.barriers.is_empty() {
            return;
        }
        emit(self.src_stage, self.dst_stage, self.dependency_flags, self.barriers.as_slice());
        self.barriers.clear();
        self.src_stage = vk::PipelineStageFlags::empty();
        self.dst_stage = vk::PipelineStageFlags::empty();
        self.dependency_flags = vk::DependencyFlags::empty();
    }

    /// Repeatedly merges `candidate` with any adjacent compatible barrier so completed mip rows
    /// and layer strips fold into a single `(level_count = M, layer_count = L)` rectangle.
    fn insert_coalesced(&mut self, mut candidate: vk::ImageMemoryBarrier) {
        loop {
            let merged_idx = (0..self.barriers.len()).rev().find(|&i| {
                same_barrier_meta(&self.barriers[i], &candidate)
                    && try_merge_ranges(
                        &mut candidate.subresource_range,
                        &self.barriers[i].subresource_range,
                    )
            });
            let Some(idx) = merged_idx else {
                self.barriers.push(candidate);
                break;
            };
            self.barriers.swap_remove(idx);
        }
    }
}

#[inline]
fn ranges_overlap(a_start: u32, a_count: u32, b_start: u32, b_count: u32) -> bool {
    if a_count == 0 || b_count == 0 {
        return false;
    }
    let a0 = u64::from(a_start);
    let b0 = u64::from(b_start);
    a0 < b0 + u64::from(b_count) && b0 < a0 + u64::from(a_count)
}

#[inline]
fn barriers_overlap(a: &vk::ImageMemoryBarrier, b: &vk::ImageMemoryBarrier) -> bool {
    a.image == b.image
        && a.subresource_range.aspect_mask.intersects(b.subresource_range.aspect_mask)
        && ranges_overlap(
            a.subresource_range.base_mip_level,
            a.subresource_range.level_count,
            b.subresource_range.base_mip_level,
            b.subresource_range.level_count,
        )
        && ranges_overlap(
            a.subresource_range.base_array_layer,
            a.subresource_range.layer_count,
            b.subresource_range.base_array_layer,
            b.subresource_range.layer_count,
        )
}

#[inline]
fn same_barrier_meta(a: &vk::ImageMemoryBarrier, b: &vk::ImageMemoryBarrier) -> bool {
    a.image == b.image
        && a.old_layout == b.old_layout
        && a.new_layout == b.new_layout
        && a.src_access_mask == b.src_access_mask
        && a.dst_access_mask == b.dst_access_mask
        && a.src_queue_family_index == b.src_queue_family_index
        && a.dst_queue_family_index == b.dst_queue_family_index
        && a.subresource_range.aspect_mask == b.subresource_range.aspect_mask
        && a.s_type == b.s_type
        && core::ptr::eq(a.p_next, b.p_next)
}

#[inline]
fn merge_adjacent_1d(a_base: u32, a_len: u32, b_base: u32, b_len: u32) -> Option<(u32, u32)> {
    // Never merge zero-length ranges or Vulkan's `VK_REMAINING_*` (`u32::MAX`) sentinel.
    if a_len == 0 || b_len == 0 || a_len == u32::MAX || b_len == u32::MAX {
        return None;
    }
    let total = a_len.checked_add(b_len).filter(|&n| n < u32::MAX)?;
    if a_base.checked_add(a_len) == Some(b_base) {
        return a_base.checked_add(total).map(|_| (a_base, total));
    }
    if b_base.checked_add(b_len) == Some(a_base) {
        return b_base.checked_add(total).map(|_| (b_base, total));
    }
    None
}

#[inline]
fn try_merge_ranges(dst: &mut vk::ImageSubresourceRange, src: &vk::ImageSubresourceRange) -> bool {
    if dst.base_mip_level == src.base_mip_level && dst.level_count == src.level_count {
        if let Some((base, count)) = merge_adjacent_1d(
            dst.base_array_layer,
            dst.layer_count,
            src.base_array_layer,
            src.layer_count,
        ) {
            dst.base_array_layer = base;
            dst.layer_count = count;
            return true;
        }
    }
    if dst.base_array_layer == src.base_array_layer && dst.layer_count == src.layer_count {
        if let Some((base, count)) = merge_adjacent_1d(
            dst.base_mip_level,
            dst.level_count,
            src.base_mip_level,
            src.level_count,
        ) {
            dst.base_mip_level = base;
            dst.level_count = count;
            return true;
        }
    }
    false
}

#[cfg(test)]
#[path = "barrier_batch_tests.rs"]
mod tests;
