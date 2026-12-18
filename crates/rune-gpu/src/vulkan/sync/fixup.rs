//! Submission-time layout fixup planning and per-command-buffer preamble materialization (P1-1).
//!
//! Keeps a per-submit working subresource state map so:
//! - Command buffers that assumed `VK_IMAGE_LAYOUT_UNDEFINED` never emit an illegal
//!   `VkImageMemoryBarrier` with `newLayout = UNDEFINED` (`VUID-VkImageMemoryBarrier-newLayout-01198`),
//!   instead synchronizing prior accesses with a `VkMemoryBarrier`.
//! - Multi-command-buffer batches emit interleaved per-CB preambles immediately ahead of each `cb_i`,
//!   reconciling against `cb_{i-1}`'s final state without mutating global texture state before
//!   `vkQueueSubmit` succeeds.

use std::sync::Arc;

use rune_core::FxHashMap;

use crate::vulkan::vk_ffi as vk;

use crate::types::TextureAspect;
use crate::vulkan::command::{VulkanCommandBuffer, VulkanCommandEncoder};
use crate::vulkan::device::{ImageAccessState, VulkanDeviceShared};
use crate::vulkan::texture::validate_transient_attachment_load;
use crate::vulkan::{VulkanError, texture_aspect_flags};

/// Pure, hardware-free description of one subresource transition recorded in a command buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FixupTransition {
    pub(crate) tex_key: usize,
    pub(crate) image: vk::Image,
    pub(crate) aspect_mask: vk::ImageAspectFlags,
    pub(crate) mip: u32,
    pub(crate) layer: u32,
    pub(crate) assumed_initial: ImageAccessState,
    pub(crate) final_state: ImageAccessState,
    pub(crate) first_use_barrier: bool,
    pub(crate) required_aspects: vk::ImageAspectFlags,
    pub(crate) final_valid_aspects: Option<vk::ImageAspectFlags>,
}

/// Planned global `VkMemoryBarrier` emitted ahead of a command buffer when `assumed_initial` is
/// `UNDEFINED` and prior accesses or layout state must be synchronized without transitioning into
/// `UNDEFINED`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MemoryFixupBarrier {
    pub(crate) src_stage: vk::PipelineStageFlags,
    pub(crate) dst_stage: vk::PipelineStageFlags,
    pub(crate) barrier: vk::MemoryBarrier,
}

/// Planned `VkImageMemoryBarrier` reconciling a subresource's tracked state to `assumed_initial`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ImageFixupBarrier {
    pub(crate) src_stage: vk::PipelineStageFlags,
    pub(crate) dst_stage: vk::PipelineStageFlags,
    pub(crate) barrier: vk::ImageMemoryBarrier,
}

/// Barriers to emit in a preamble command buffer immediately before `cb_i`.
#[derive(Default, Debug)]
pub(crate) struct CbFixupPlan {
    pub(crate) memory_barriers: Vec<MemoryFixupBarrier>,
    pub(crate) image_barriers: Vec<ImageFixupBarrier>,
}

impl CbFixupPlan {
    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.memory_barriers.is_empty() && self.image_barriers.is_empty()
    }
}

/// Resolves a valid Vulkan `srcStageMask` for `access`, never pairing `TOP_OF_PIPE` with a
/// non-empty access mask.
#[inline]
fn resolve_src_stage(
    stage: vk::PipelineStageFlags,
    access: vk::AccessFlags,
) -> vk::PipelineStageFlags {
    if stage.is_empty() {
        if access.is_empty() {
            vk::PipelineStageFlags::TOP_OF_PIPE
        } else {
            vk::PipelineStageFlags::ALL_COMMANDS
        }
    } else if stage == vk::PipelineStageFlags::TOP_OF_PIPE && !access.is_empty() {
        vk::PipelineStageFlags::ALL_COMMANDS
    } else {
        stage
    }
}

/// Plans per-command-buffer layout and memory fixup barriers for an entire submission batch without
/// mutating global texture subresource state.
///
/// The working `(tex_key, mip, layer) -> (ImageAccessState, vk::ImageAspectFlags)` map is lazily
/// seeded on first touch via `snapshot`, validated for any transient `LoadOp::Load`, and advanced
/// to each `cb_i`'s `final_state` (and `final_valid_aspects`) before planning `cb_{i+1}`.
pub(crate) fn plan_batch_layout_fixups_checked<F>(
    batches: &[Vec<FixupTransition>],
    mut snapshot: F,
) -> Result<Vec<CbFixupPlan>, VulkanError>
where
    F: FnMut(usize, usize, &FixupTransition) -> (ImageAccessState, vk::ImageAspectFlags),
{
    let mut working: FxHashMap<(usize, u32, u32), (ImageAccessState, vk::ImageAspectFlags)> =
        FxHashMap::default();
    let mut plans = Vec::with_capacity(batches.len());

    for (cb_idx, transitions) in batches.iter().enumerate() {
        let mut plan = CbFixupPlan::default();

        for (tr_idx, tr) in transitions.iter().enumerate() {
            let key = (tr.tex_key, tr.mip, tr.layer);
            let (cur, cur_valid) = *working
                .entry(key)
                .or_insert_with(|| snapshot(cb_idx, tr_idx, tr));

            validate_transient_attachment_load(tr.required_aspects, cur.layout, cur_valid)?;

            if matches!(
                tr.assumed_initial.layout,
                vk::ImageLayout::UNDEFINED | vk::ImageLayout::PREINITIALIZED
            ) {
                if !tr.required_aspects.is_empty()
                    && tr.assumed_initial.layout == vk::ImageLayout::UNDEFINED
                {
                    return Err(VulkanError::InvalidArgument(
                        "cannot load transient attachment through a recorded UNDEFINED transition",
                    ));
                }
                // Never emit a VkImageMemoryBarrier with `newLayout = UNDEFINED` (VUID-01198).
                // Synchronize any prior layout/access via a global VkMemoryBarrier instead so
                // `cb_i`'s own `UNDEFINED -> dst` transition is ordered after prior GPU work.
                if cur.layout != vk::ImageLayout::UNDEFINED
                    || cur.has_write_access()
                    || !cur.access.is_empty()
                {
                    let src_stage = resolve_src_stage(cur.stage, cur.access);
                    plan.memory_barriers.push(MemoryFixupBarrier {
                        src_stage,
                        dst_stage: vk::PipelineStageFlags::ALL_COMMANDS,
                        barrier: vk::MemoryBarrier {
                            src_access_mask: cur.access,
                            dst_access_mask: vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE,
                            ..Default::default()
                        },
                    });
                }
            } else if cur.layout != tr.assumed_initial.layout || cur.has_write_access() {
                let src_stage = resolve_src_stage(cur.stage, cur.access);
                if tr.first_use_barrier
                    && cur == tr.assumed_initial
                    && tr.assumed_initial.stage == src_stage
                {
                    continue;
                }
                let dst_stage = if tr.assumed_initial.stage.is_empty() {
                    vk::PipelineStageFlags::ALL_COMMANDS
                } else {
                    tr.assumed_initial.stage
                };
                plan.image_barriers.push(ImageFixupBarrier {
                    src_stage,
                    dst_stage,
                    barrier: vk::ImageMemoryBarrier {
                        src_access_mask: cur.access,
                        dst_access_mask: tr.assumed_initial.access,
                        old_layout: cur.layout,
                        new_layout: tr.assumed_initial.layout,
                        src_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
                        dst_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
                        image: tr.image,
                        subresource_range: vk::ImageSubresourceRange {
                            aspect_mask: tr.aspect_mask,
                            base_mip_level: tr.mip,
                            level_count: 1,
                            base_array_layer: tr.layer,
                            layer_count: 1,
                        },
                        ..Default::default()
                    },
                });
            }
        }

        // Advance per-submit working state to `cb_i`'s final state before planning `cb_{i+1}`,
        // leaving global `subresource_states` untouched until `vkQueueSubmit` succeeds.
        for tr in transitions {
            let key = (tr.tex_key, tr.mip, tr.layer);
            let next_valid = tr.final_valid_aspects.unwrap_or_else(|| {
                working
                    .get(&key)
                    .map_or(vk::ImageAspectFlags::empty(), |(_, v)| *v)
            });
            working.insert(key, (tr.final_state, next_valid));
        }

        plans.push(plan);
    }

    Ok(plans)
}

#[cfg(test)]
pub(crate) fn plan_batch_layout_fixups<F>(
    batches: &[Vec<FixupTransition>],
    mut snapshot: F,
) -> Vec<CbFixupPlan>
where
    F: FnMut(usize, usize, &FixupTransition) -> ImageAccessState,
{
    plan_batch_layout_fixups_checked(batches, |cb_idx, tr_idx, tr| {
        let state = snapshot(cb_idx, tr_idx, tr);
        let valid = if state.layout == vk::ImageLayout::UNDEFINED {
            vk::ImageAspectFlags::empty()
        } else {
            tr.aspect_mask
        };
        (state, valid)
    })
    .expect("plan_batch_layout_fixups received invalid transient attachment load")
}

/// Appends one optional preamble `VulkanCommandBuffer` per input command buffer into `preambles`
/// (interleaved immediately ahead of `cbs[i]` in the same `vkQueueSubmit` batch).
///
/// Storing constructed encoders in `deferred_encoders` and finished preambles in `preambles` keeps
/// both alive in the caller's outer scope so partial work drops only after `submit_lock` unlocks.
pub(crate) fn build_interleaved_layout_fixups(
    shared: &Arc<VulkanDeviceShared>,
    cbs: &[VulkanCommandBuffer],
    preambles: &mut Vec<Option<VulkanCommandBuffer>>,
    deferred_encoders: &mut Vec<VulkanCommandEncoder>,
) -> Result<(), VulkanError> {
    debug_assert!(preambles.is_empty());
    if cbs.iter().all(|cb| cb.uses.image_transitions.is_empty()) {
        preambles.resize_with(cbs.len(), || None);
        return Ok(());
    }

    let batches: Vec<Vec<FixupTransition>> = cbs
        .iter()
        .map(|cb| {
            cb.uses
                .image_transitions
                .iter()
                .map(|tr| FixupTransition {
                    tex_key: Arc::as_ptr(&tr.texture.inner).addr(),
                    image: tr.texture.raw(),
                    aspect_mask: texture_aspect_flags(tr.texture.format(), TextureAspect::All),
                    mip: tr.mip,
                    layer: tr.layer,
                    assumed_initial: tr.assumed_initial,
                    final_state: tr.final_state,
                    first_use_barrier: tr.first_use_barrier,
                    required_aspects: tr.required_aspects,
                    final_valid_aspects: tr.final_valid_aspects,
                })
                .collect()
        })
        .collect();

    let plans = plan_batch_layout_fixups_checked(&batches, |cb_idx, tr_idx, tr| {
        let inner = &cbs[cb_idx].uses.image_transitions[tr_idx].texture.inner;
        (
            inner.snapshot_subresource(tr.mip, tr.layer),
            inner.snapshot_transient_valid_aspects(tr.mip, tr.layer),
        )
    })?;

    preambles.reserve(plans.len());
    for plan in plans {
        if plan.is_empty() {
            preambles.push(None);
            continue;
        }
        deferred_encoders.push(VulkanCommandEncoder::new(shared)?);
        let enc = deferred_encoders.last_mut().expect("pushed encoder above");
        for mb in plan.memory_barriers {
            // SAFETY: global memory barrier synchronizing prior GPU accesses before `cb_i`.
            unsafe {
                enc.pipeline_barrier_raw(mb.src_stage, mb.dst_stage, &[mb.barrier], &[], &[]);
            }
        }
        for ib in plan.image_barriers {
            // SAFETY: `ib.barrier.image` belongs to `cb_i` in the same `vkQueueSubmit` batch.
            unsafe {
                enc.pipeline_barrier_raw(ib.src_stage, ib.dst_stage, &[], &[], &[ib.barrier]);
            }
        }
        preambles.push(Some(enc.finish_in_place()?));
    }
    Ok(())
}
