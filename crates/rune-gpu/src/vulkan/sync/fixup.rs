//! Submission-time layout fixup planning and per-command-buffer preamble materialization (P1-1).
//!
//! Keeps a per-submit working subresource state map so:
//! - Command buffers that assumed `VK_IMAGE_LAYOUT_UNDEFINED` never emit an illegal
//!   `VkImageMemoryBarrier` with `newLayout = UNDEFINED` (`VUID-VkImageMemoryBarrier-newLayout-01198`),
//!   instead synchronizing prior accesses with a `VkMemoryBarrier`.
//! - Multi-command-buffer batches emit interleaved per-CB preambles immediately ahead of each `cb_i`,
//!   reconciling against `cb_{i-1}`'s final state without mutating global texture state before
//!   `vkQueueSubmit` succeeds.

use core::borrow::Borrow;
use std::sync::Arc;

use rune_alloc::SmallBuf;
use rune_core::FxHashMap;

use super::pending_init::SkippedPendingInits;
use super::submit::INLINE_SUBMIT_SCRATCH;
use crate::types::TextureAspect;
use crate::vulkan::buffer::pre_transfer_vk_flags;
use crate::vulkan::buffer_hazard::{PreTransferCheck, plan_batch_pre_transfer};
use crate::vulkan::command::{SubresourceTransition, VulkanCommandBuffer, VulkanCommandEncoder};
use crate::vulkan::device::{ImageAccessState, VulkanDeviceShared};
use crate::vulkan::texture::validate_transient_attachment_load;
use crate::vulkan::vk_ffi as vk;
use crate::vulkan::{VulkanError, texture_aspect_flags};

pub(super) const INLINE_MEMORY_BARRIERS: usize = 2;
pub(super) const INLINE_IMAGE_BARRIERS: usize = 8;
pub(super) const INLINE_WORKING_STATES: usize = 8;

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
    pub(crate) skip_preamble_fixup: bool,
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
    pub(crate) memory_barriers: SmallBuf<MemoryFixupBarrier, INLINE_MEMORY_BARRIERS>,
    pub(crate) image_barriers: SmallBuf<ImageFixupBarrier, INLINE_IMAGE_BARRIERS>,
}

impl CbFixupPlan {
    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.memory_barriers.is_empty() && self.image_barriers.is_empty()
    }
}

/// Resolves a valid Vulkan `srcStageMask` for `access`, never pairing `TOP_OF_PIPE` or
/// `BOTTOM_OF_PIPE` with a non-empty access mask (`VUID-vkCmdPipelineBarrier-srcAccessMask-02815`).
#[inline]
pub(crate) fn resolve_src_stage(
    stage: vk::PipelineStageFlags,
    access: vk::AccessFlags,
) -> vk::PipelineStageFlags {
    if stage.is_empty() {
        if access.is_empty() {
            vk::PipelineStageFlags::TOP_OF_PIPE
        } else {
            vk::PipelineStageFlags::ALL_COMMANDS
        }
    } else if matches!(
        stage,
        vk::PipelineStageFlags::TOP_OF_PIPE | vk::PipelineStageFlags::BOTTOM_OF_PIPE
    ) && !access.is_empty()
    {
        vk::PipelineStageFlags::ALL_COMMANDS
    } else {
        stage
    }
}

pub(super) type SubresourceKey = (usize, u32, u32);
pub(super) type SubresourceState = (ImageAccessState, vk::ImageAspectFlags);

/// Small inline subresource-state map that spills to `FxHashMap` once more than
/// `INLINE_WORKING_STATES` distinct subresources are touched in one submission.
pub(super) enum WorkingStates {
    Inline(SmallBuf<(SubresourceKey, SubresourceState), INLINE_WORKING_STATES>),
    Heap(FxHashMap<SubresourceKey, SubresourceState>),
}

impl WorkingStates {
    #[inline]
    pub(super) const fn new() -> Self {
        Self::Inline(SmallBuf::new())
    }

    #[inline]
    pub(super) fn get(&self, key: SubresourceKey) -> Option<SubresourceState> {
        match self {
            Self::Inline(entries) => entries.iter().find_map(|&(k, v)| (k == key).then_some(v)),
            Self::Heap(map) => map.get(&key).copied(),
        }
    }

    #[inline]
    pub(super) fn get_or_insert_with(
        &mut self,
        key: SubresourceKey,
        init: impl FnOnce() -> SubresourceState,
    ) -> SubresourceState {
        let spill_state = match self {
            Self::Inline(entries) => {
                if let Some(state) = entries.iter().find_map(|&(k, v)| (k == key).then_some(v)) {
                    return state;
                }
                let state = init();
                if entries.len() < INLINE_WORKING_STATES {
                    entries.push((key, state));
                    return state;
                }
                state
            }
            Self::Heap(map) => return *map.entry(key).or_insert_with(init),
        };
        self.spill_to_heap(key, spill_state);
        spill_state
    }

    #[inline]
    pub(super) fn insert(&mut self, key: SubresourceKey, state: SubresourceState) {
        match self {
            Self::Inline(entries) => {
                if let Some(entry) = entries.iter_mut().find(|entry| entry.0 == key) {
                    entry.1 = state;
                    return;
                }
                if entries.len() < INLINE_WORKING_STATES {
                    entries.push((key, state));
                    return;
                }
            }
            Self::Heap(map) => {
                map.insert(key, state);
                return;
            }
        }
        self.spill_to_heap(key, state);
    }

    #[cold]
    #[inline(never)]
    fn spill_to_heap(&mut self, key: SubresourceKey, state: SubresourceState) {
        let Self::Inline(entries) = self else {
            unreachable!("spill_to_heap is only called while inline");
        };
        let mut map = FxHashMap::default();
        map.reserve(entries.len() + 1);
        for &(k, v) in entries.iter() {
            map.insert(k, v);
        }
        map.insert(key, state);
        *self = Self::Heap(map);
    }

    #[cfg(test)]
    pub(super) fn spilled(&self) -> bool {
        matches!(self, Self::Heap(_))
    }
}

/// Plans per-command-buffer layout and memory fixup barriers for an entire submission batch without
/// mutating global texture subresource state.
///
/// The working `(tex_key, mip, layer) -> (ImageAccessState, vk::ImageAspectFlags)` map is lazily
/// seeded on first touch via `snapshot`, validated for any transient `LoadOp::Load`, and advanced
/// to each `cb_i`'s `final_state` (and `final_valid_aspects`) before planning `cb_{i+1}`.
pub(crate) fn plan_batch_layout_fixups_checked<I, T, B, F>(
    batches: I,
    mut snapshot: F,
) -> Result<SmallBuf<CbFixupPlan, INLINE_SUBMIT_SCRATCH>, VulkanError>
where
    I: IntoIterator<Item = T>,
    T: IntoIterator<Item = B>,
    T::IntoIter: Clone,
    B: Borrow<FixupTransition>,
    F: FnMut(usize, usize, &FixupTransition) -> (ImageAccessState, vk::ImageAspectFlags),
{
    let mut working = WorkingStates::new();
    let batches = batches.into_iter();
    let mut plans = SmallBuf::with_capacity(batches.size_hint().0);

    for (cb_idx, transitions) in batches.enumerate() {
        let transitions = transitions.into_iter();
        let mut plan = CbFixupPlan::default();

        for (tr_idx, tr) in transitions.clone().enumerate() {
            let tr: &FixupTransition = Borrow::borrow(&tr);
            let key = (tr.tex_key, tr.mip, tr.layer);
            let (cur, cur_valid) = working.get_or_insert_with(key, || snapshot(cb_idx, tr_idx, tr));

            validate_transient_attachment_load(tr.required_aspects, cur.layout, cur_valid)?;

            if tr.skip_preamble_fixup {
                continue;
            }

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
                // Synchronize any prior layout/access via a global VkMemoryBarrier targeting
                // `ALL_COMMANDS`; `cb_i`'s first `UNDEFINED -> dst` discard transition uses
                // `srcStageMask = ALL_COMMANDS` (with empty `srcAccessMask`) so both barriers chain.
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
            let tr: &FixupTransition = Borrow::borrow(&tr);
            let key = (tr.tex_key, tr.mip, tr.layer);
            let next_valid = tr.final_valid_aspects.unwrap_or_else(|| {
                working
                    .get(key)
                    .map_or(vk::ImageAspectFlags::empty(), |(_, v)| v)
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
    .into_vec()
}

#[inline]
fn subresource_to_fixup(tr: &SubresourceTransition) -> FixupTransition {
    FixupTransition {
        tex_key: Arc::as_ptr(&tr.texture.inner).addr(),
        image: tr.texture.raw(),
        aspect_mask: texture_aspect_flags(tr.texture.format(), TextureAspect::All),
        mip: tr.mip,
        layer: tr.layer,
        assumed_initial: tr.assumed_initial,
        final_state: tr.final_state,
        first_use_barrier: tr.first_use_barrier,
        skip_preamble_fixup: tr.skip_preamble_fixup,
        required_aspects: tr.required_aspects,
        final_valid_aspects: tr.final_valid_aspects,
    }
}

/// Appends one optional preamble `VulkanCommandBuffer` per input command buffer into `preambles`
/// (interleaved immediately ahead of `cbs[i]` in the same `vkQueueSubmit` batch).
///
/// Storing constructed encoders in `deferred_encoders` and finished preambles in `preambles` keeps
/// both alive in the caller's outer scope so partial work drops only after `submit_lock` unlocks.
pub(crate) fn build_interleaved_layout_fixups(
    shared: &Arc<VulkanDeviceShared>,
    prefix: Option<&VulkanCommandBuffer>,
    cbs: &[VulkanCommandBuffer],
    skipped_inits: &SkippedPendingInits,
    preambles: &mut SmallBuf<Option<VulkanCommandBuffer>, INLINE_SUBMIT_SCRATCH>,
    deferred_encoders: &mut SmallBuf<VulkanCommandEncoder, INLINE_SUBMIT_SCRATCH>,
) -> Result<(), VulkanError> {
    debug_assert!(preambles.is_empty());
    let total = usize::from(prefix.is_some()) + cbs.len();
    let has_images = prefix.into_iter().chain(cbs.iter()).any(|cb| !cb.uses.image_transitions.is_empty());
    let has_buf_writes = prefix.into_iter().chain(cbs.iter()).any(|cb| cb.uses.has_transfer_writes);
    let (buf_barriers, any_buf) = if has_buf_writes {
        let completed = shared.sync.last_completed_serial();
        plan_batch_pre_transfer(
            prefix,
            cbs,
            |cb| cb.uses.has_transfer_writes,
            |cb| {
                cb.uses.buffer_access.iter().filter_map(move |(&key, entry)| {
                    let (covered_reads, covered_writes) = entry.first_write_coverage()?;
                    let submitted_bits = entry.owner().access.submitted_bits_after(completed) as u8;
                    Some(PreTransferCheck { key, covered_reads, covered_writes, submitted_bits })
                })
            },
            |cb| cb.uses.buffer_access.iter().map(|(&key, entry)| (key, entry.bits())),
        )
    } else {
        (SmallBuf::new(), false)
    };
    if !has_images && !any_buf {
        preambles.extend(core::iter::repeat_with(|| None).take(total));
        return Ok(());
    }

    let plans = if has_images {
        plan_batch_layout_fixups_checked(
            prefix
                .into_iter()
                .chain(cbs.iter())
                .map(|cb| cb.uses.image_transitions.iter().map(subresource_to_fixup)),
            |cb_idx, tr_idx, tr| {
                if !skipped_inits.is_empty() && skipped_inits.contains(tr.tex_key) {
                    return (ImageAccessState::UNDEFINED, vk::ImageAspectFlags::empty());
                }
                let cb = match prefix {
                    Some(first) if cb_idx == 0 => first,
                    Some(_) => &cbs[cb_idx - 1],
                    None => &cbs[cb_idx],
                };
                let inner = &cb.uses.image_transitions[tr_idx].texture.inner;
                (
                    inner.snapshot_subresource(tr.mip, tr.layer),
                    inner.snapshot_transient_valid_aspects(tr.mip, tr.layer),
                )
            },
        )?
    } else {
        SmallBuf::new()
    };

    let mut plan_iter = plans.into_iter();
    preambles.reserve(total);
    for idx in 0..total {
        let plan = plan_iter.next();
        let buf_barrier = if any_buf { buf_barriers.get(idx).copied().flatten() } else { None };
        if plan.as_ref().is_none_or(CbFixupPlan::is_empty) && buf_barrier.is_none() {
            preambles.push(None);
            continue;
        }
        let enc_idx = deferred_encoders.len();
        deferred_encoders.push(VulkanCommandEncoder::new(shared)?);
        let enc = &mut deferred_encoders[enc_idx];
        if let Some(plan) = plan {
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
        }
        if let Some(bt) = buf_barrier {
            let (stages, access) = pre_transfer_vk_flags(bt);
            enc.emit_pre_transfer_barrier(stages, access);
        }
        preambles.push(Some(enc.finish_in_place()?));
    }
    Ok(())
}
