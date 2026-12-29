//! Per-pass deferred descriptor set bind state (`PassBindState`) and Y-flipped Vulkan viewport
//! conversion (`flipped_viewport`).
//!
//! WebGPU permits calling `set_bind_group` before `set_pipeline`, overwriting or unbinding slots
//! before draw/dispatch, and retaining bind groups across pipeline switches whose layouts differ
//! in set count. Direct Vulkan requires a live `VkPipelineLayout` at `vkCmdBindDescriptorSets`
//! time and disturbs descriptor sets per Vulkan 1.3 §14.2.2, so this module stages slots on
//! `VulkanCommandEncoder` and flushes them lazily immediately before each draw or dispatch.

use std::sync::Arc;

use rune_alloc::SmallVec;

use super::vk_ffi as vk;

use crate::types::{TextureSelector, TextureUsages, TextureUses};

use super::command::VulkanCommandEncoder;
use super::command::pass::{self, INLINE_SEEN_VIEW_LAYOUTS, PassDedup, SeenViewLayout};
use super::descriptors::{VulkanBindGroup, VulkanPipelineLayout, VulkanTextureView};
use super::device::{TextureMemoryKind, VulkanDeviceShared, VulkanTexture};
use super::{VulkanError, check_same_device, state_for_layout};

pub(crate) const MAX_BIND_GROUPS: usize = 8;

/// Inline dynamic-offset capacity per bind group slot before spilling to a heap `Vec<u32>`.
pub(crate) const INLINE_DYNAMIC_OFFSETS: usize = 4;

/// Metadata for one dynamic uniform/storage buffer binding inside a `VulkanBindGroup`,
/// sorted by ascending `binding` number to match Vulkan 1.3 §14.2.7 `pDynamicOffsets` order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DynamicBufferBinding {
    pub(crate) binding: u32,
    pub(crate) is_storage: bool,
    pub(crate) base_offset: u64,
    pub(crate) bound_size: u64,
    pub(crate) buffer_size: u64,
}

/// Validates count, alignment, and `base_offset + dynamic_offset + bound_size <= buffer_size`
/// for every dynamic buffer binding before `vkCmdBindDescriptorSets` is ever reached.
pub(crate) fn validate_dynamic_buffer_offsets(
    bindings: &[DynamicBufferBinding],
    dynamic_offsets: &[u32],
    min_uniform_align: u32,
    min_storage_align: u32,
) -> Result<(), VulkanError> {
    if dynamic_offsets.len() != bindings.len() {
        return Err(VulkanError::InvalidArgument(
            "dynamic_offsets length does not match bind group layout",
        ));
    }
    for (binding, &dyn_off) in bindings.iter().zip(dynamic_offsets) {
        let align = u64::from(if binding.is_storage { min_storage_align } else { min_uniform_align }).max(1);
        let Some(effective) = binding.base_offset.checked_add(u64::from(dyn_off)) else {
            return Err(VulkanError::InvalidArgument(
                "dynamic offset plus binding range exceeds buffer size",
            ));
        };
        if !u64::from(dyn_off).is_multiple_of(align) || !effective.is_multiple_of(align) {
            return Err(VulkanError::InvalidArgument(
                "dynamic offset is not aligned to device minimum buffer offset alignment",
            ));
        }
        if effective.checked_add(binding.bound_size).is_none_or(|e| e > binding.buffer_size) {
            return Err(VulkanError::InvalidArgument(
                "dynamic offset plus binding range exceeds buffer size",
            ));
        }
    }
    Ok(())
}

/// Trait abstracting a bind group handle so `PassBindState` can be exhaustively tested in pure
/// Rust without a live Vulkan driver.
pub(crate) trait BindGroupRef: Clone {
    type SetId: Copy + Eq;
    type Layout: PipelineLayoutRef<Group = Self>;

    fn set_id(&self) -> Self::SetId;
    fn alloc_id(&self) -> usize { 0 }
    fn is_read_only(&self) -> bool { false }
    fn validate_dynamic_offsets(&self, dynamic_offsets: &[u32]) -> Result<(), VulkanError>;
    fn is_compatible_with_slot(&self, layout: &Self::Layout, slot: usize) -> bool;
}

/// Trait abstracting a pipeline layout handle for `PassBindState` §14.2.2 compatibility checks.
pub(crate) trait PipelineLayoutRef: Clone {
    type Group: BindGroupRef<Layout = Self>;

    fn set_count(&self) -> usize;
    fn compatible_through(&self, other: &Self, set_index: usize) -> bool;
    fn compatible_for_push_constants(&self, other: &Self) -> bool;
    fn push_constant_size(&self) -> u32 { 0 }
    fn same_layout(&self, _other: &Self) -> bool { false }
}

impl BindGroupRef for VulkanBindGroup {
    type SetId = vk::DescriptorSet;
    type Layout = Arc<VulkanPipelineLayout>;

    #[inline] fn set_id(&self) -> vk::DescriptorSet { self.inner.raw }
    #[inline] fn alloc_id(&self) -> usize { Arc::as_ptr(&self.inner).addr() }
    #[inline] fn is_read_only(&self) -> bool { self.inner.bound_view_layouts.iter().all(|(_, l)| *l == vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL) }

    #[inline]
    fn validate_dynamic_offsets(&self, dynamic_offsets: &[u32]) -> Result<(), VulkanError> {
        validate_dynamic_buffer_offsets(
            &self.inner.dynamic_bindings,
            dynamic_offsets,
            self.inner.shared.limits.min_uniform_buffer_offset_alignment,
            self.inner.shared.limits.min_storage_buffer_offset_alignment,
        )
    }

    #[inline]
    fn is_compatible_with_slot(&self, layout: &Arc<VulkanPipelineLayout>, slot: usize) -> bool {
        layout
            .set_layouts
            .get(slot)
            .is_some_and(|expected| self.inner.layout.is_compatible_with(expected))
    }
}

impl PipelineLayoutRef for Arc<VulkanPipelineLayout> {
    type Group = VulkanBindGroup;

    #[inline] fn set_count(&self) -> usize { self.set_layouts.len() }
    #[inline] fn compatible_through(&self, other: &Self, set_index: usize) -> bool { VulkanPipelineLayout::compatible_through(self, other, set_index) }
    #[inline] fn compatible_for_push_constants(&self, other: &Self) -> bool { VulkanPipelineLayout::compatible_for_push_constants(self, other) }
    #[inline] fn push_constant_size(&self) -> u32 { VulkanPipelineLayout::push_constant_size(self) }
    #[inline] fn same_layout(&self, other: &Self) -> bool { Arc::ptr_eq(self, other) }
}

#[derive(Clone)]
pub(crate) enum SlotState<G> {
    Empty,
    Invalid,
    Bound { group: G, dynamic_offsets: SmallVec<u32, INLINE_DYNAMIC_OFFSETS> },
}

#[derive(Clone)]
struct HwBoundGroup<L, Id> {
    layout: L,
    set_id: Id,
    dynamic_offsets: SmallVec<u32, INLINE_DYNAMIC_OFFSETS>,
}

/// Staged and hardware-bound descriptor set state for the active render or compute pass.
///
/// Stored on `VulkanCommandEncoder` (never on `VulkanRenderPass`/`VulkanComputePass`, which the
/// export wrapper constructs temporarily and `core::mem::forget`s per call) and reset at every
/// pass boundary.
pub(crate) struct PassBindState<L, G: BindGroupRef<Layout = L>> {
    active_layout: Option<L>,
    staged: [SlotState<G>; MAX_BIND_GROUPS],
    hw_bound: [Option<HwBoundGroup<L, G::SetId>>; MAX_BIND_GROUPS],
    pub(crate) verified_readonly_sets: [Option<(G::SetId, usize)>; MAX_BIND_GROUPS],
    pub(crate) dedup: PassDedup,
    required_vertex_slots: u32,
    bound_vertex_slots: u32,
    has_index_buffer: bool,
    graphics_clean: bool,
    push_constants_layout: Option<L>,
    pub(crate) active_view_mask: u32,
    pub(crate) fragment_density_map: Option<crate::vulkan::vk_ffi::Format>,
}

pub(crate) type VkPassBindState = PassBindState<Arc<VulkanPipelineLayout>, VulkanBindGroup>;

impl<L, G: BindGroupRef<Layout = L>> Default for PassBindState<L, G> {
    fn default() -> Self { Self::new() }
}

impl<L, G: BindGroupRef<Layout = L>> PassBindState<L, G> {
    pub(crate) fn new() -> Self {
        Self {
            active_layout: None,
            staged: core::array::from_fn(|_| SlotState::Empty),
            hw_bound: core::array::from_fn(|_| None),
            verified_readonly_sets: [None; MAX_BIND_GROUPS],
            dedup: PassDedup::new(),
            required_vertex_slots: 0,
            bound_vertex_slots: 0,
            has_index_buffer: false,
            graphics_clean: false,
            push_constants_layout: None,
            active_view_mask: 0,
            fragment_density_map: None,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.active_layout = None;
        for slot in &mut self.staged { *slot = SlotState::Empty; }
        for bound in &mut self.hw_bound { *bound = None; }
        self.clear_verified_readonly_sets();
        self.dedup.clear();
        self.required_vertex_slots = 0;
        self.bound_vertex_slots = 0;
        self.has_index_buffer = false;
        self.graphics_clean = false;
        self.push_constants_layout = None;
        self.active_view_mask = 0;
        self.fragment_density_map = None;
    }

    #[inline]
    pub(crate) fn set_vertex_buffer(&mut self, slot: u32) {
        if slot < 32 { self.bound_vertex_slots |= 1u32 << slot; }
    }

    #[inline]
    pub(crate) fn clear_vertex_buffer(&mut self, slot: u32) {
        if slot < 32 { self.bound_vertex_slots &= !(1u32 << slot); }
    }

    #[inline]
    pub(crate) fn set_index_buffer(&mut self) { self.has_index_buffer = true; }

    #[inline]
    pub(crate) fn clear_index_buffer(&mut self) { self.has_index_buffer = false; }

    #[inline]
    pub(crate) fn validate_index_buffer(&self) -> Result<(), VulkanError> {
        if self.has_index_buffer {
            Ok(())
        } else {
            Err(VulkanError::InvalidArgument("index buffer must be bound before indexed draw"))
        }
    }

    #[inline]
    pub(crate) fn validate_vertex_slots(&self) -> Result<(), VulkanError> {
        if (self.required_vertex_slots & !self.bound_vertex_slots) == 0 {
            Ok(())
        } else {
            Err(VulkanError::InvalidArgument("required vertex buffer slot must be bound before draw"))
        }
    }

    pub(crate) fn set_pipeline_layout(&mut self, layout: L)
    where
        L: PipelineLayoutRef<Group = G>,
    {
        self.set_graphics_pipeline(layout, 0);
    }

    pub(crate) fn set_graphics_pipeline(&mut self, layout: L, required_vertex_slots: u32)
    where
        L: PipelineLayoutRef<Group = G>,
    {
        // Compare while `self.active_layout` still retains the prior `Arc` (zero ABA).
        if self.required_vertex_slots != required_vertex_slots
            || !self.active_layout.as_ref().is_some_and(|prev| prev.same_layout(&layout))
        {
            self.graphics_clean = false;
        }
        self.active_layout = Some(layout);
        self.required_vertex_slots = required_vertex_slots;
    }

    pub(crate) fn clear_pipeline_layout(&mut self) {
        self.active_layout = None;
        self.required_vertex_slots = 0;
        self.bound_vertex_slots = 0;
        self.graphics_clean = false;
    }

    pub(crate) fn active_layout(&self) -> Option<&L> { self.active_layout.as_ref() }

    pub(crate) fn poison_bind_group(&mut self, index: u32) -> Result<(), VulkanError> {
        let slot = usize::try_from(index)
            .ok()
            .filter(|&i| i < MAX_BIND_GROUPS)
            .ok_or(VulkanError::InvalidArgument("bind group index out of range"))?;
        self.staged[slot] = SlotState::Invalid;
        self.hw_bound[slot] = None;
        self.verified_readonly_sets[slot] = None;
        self.graphics_clean = false;
        Ok(())
    }

    pub(crate) fn set_bind_group(
        &mut self,
        index: u32,
        group: Option<&G>,
        dynamic_offsets: &[u32],
    ) -> Result<(), VulkanError> {
        let slot = usize::try_from(index)
            .ok()
            .filter(|&i| i < MAX_BIND_GROUPS)
            .ok_or(VulkanError::InvalidArgument("bind group index out of range"))?;
        match group {
            None => {
                if !dynamic_offsets.is_empty() {
                    return Err(VulkanError::InvalidArgument(
                        "dynamic_offsets must be empty when unbinding a bind group",
                    ));
                }
                self.staged[slot] = SlotState::Empty;
                self.hw_bound[slot] = None;
                self.verified_readonly_sets[slot] = None;
            }
            Some(group) => {
                group.validate_dynamic_offsets(dynamic_offsets)?;
                if !group.is_read_only() {
                    self.clear_verified_readonly_sets();
                } else if self.verified_readonly_sets[slot] != Some((group.set_id(), group.alloc_id())) {
                    self.verified_readonly_sets[slot] = None;
                }
                self.staged[slot] = SlotState::Bound {
                    group: group.clone(),
                    dynamic_offsets: SmallVec::from(dynamic_offsets),
                };
            }
        }
        self.graphics_clean = false;
        Ok(())
    }

    pub(crate) fn note_push_constants(&mut self, layout: &L)
    where
        L: PipelineLayoutRef<Group = G>,
    {
        for bound_slot in &mut self.hw_bound {
            if bound_slot.as_ref().is_some_and(|b| !b.layout.compatible_for_push_constants(layout)) {
                *bound_slot = None;
            }
        }
        self.push_constants_layout = Some(layout.clone());
        self.graphics_clean = false;
    }

    #[inline]
    pub(crate) fn needs_push_constants_zero(&self, layout: &L) -> bool
    where
        L: PipelineLayoutRef<Group = G>,
    {
        self.push_constants_layout
            .as_ref()
            .is_none_or(|prev| !prev.compatible_for_push_constants(layout))
    }

    pub(crate) fn validate_active_with<C>(&self, mut check: C) -> Result<(), VulkanError>
    where
        L: PipelineLayoutRef<Group = G>,
        C: FnMut(&G) -> Result<(), VulkanError>,
    {
        let Some(layout) = self.active_layout.as_ref() else {
            return Err(VulkanError::InvalidArgument("pipeline must be bound before draw or dispatch"));
        };
        self.validate_vertex_slots()?;
        if layout.push_constant_size() > 0 && self.needs_push_constants_zero(layout) {
            return Err(VulkanError::InvalidArgument(
                "push constants must be set for active pipeline layout before draw or dispatch",
            ));
        }
        let set_count = layout.set_count();
        if set_count > MAX_BIND_GROUPS {
            return Err(VulkanError::InvalidArgument("pipeline layout exceeds maximum bind group count"));
        }
        for i in 0..set_count {
            match &self.staged[i] {
                SlotState::Empty => {
                    return Err(VulkanError::InvalidArgument("missing bind group for active pipeline layout"));
                }
                SlotState::Invalid => {
                    return Err(VulkanError::InvalidArgument("invalid bind group bound for active pipeline layout"));
                }
                SlotState::Bound { group, .. } => {
                    if !group.is_compatible_with_slot(layout, i) {
                        return Err(VulkanError::InvalidArgument("bind group layout is incompatible with active pipeline"));
                    }
                    // Dynamic offsets are already validated when staging in `set_bind_group`.
                    check(group)?;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn flush_with<F>(&mut self, bind: F) -> Result<(), VulkanError>
    where
        L: PipelineLayoutRef<Group = G>,
        F: FnMut(&L, u32, &G, &[u32]),
    {
        if self.graphics_clean { return self.validate_vertex_slots(); }
        self.validate_active_with(|_| Ok(()))?;
        self.flush_validated_with(bind);
        Ok(())
    }

    fn flush_validated_with<F>(&mut self, mut bind: F)
    where
        L: PipelineLayoutRef<Group = G>,
        F: FnMut(&L, u32, &G, &[u32]),
    {
        let layout = self.active_layout.clone().expect("validated above");
        let set_count = layout.set_count();
        for i in 0..set_count {
            let SlotState::Bound { group, dynamic_offsets } = &self.staged[i] else {
                unreachable!("validated above");
            };
            let set_id = group.set_id();
            let prev_compat = self.hw_bound[i].as_ref().is_some_and(|b| b.layout.compatible_through(&layout, i));
            if prev_compat && self.hw_bound[i].as_ref().is_some_and(|b| b.set_id == set_id && b.dynamic_offsets == *dynamic_offsets) {
                continue;
            }
            bind(&layout, i as u32, group, dynamic_offsets);
            self.hw_bound[i] = Some(HwBoundGroup { layout: layout.clone(), set_id, dynamic_offsets: dynamic_offsets.clone() });
            // Vulkan 1.3 §14.2.2: binding set `i` disturbs all `k > i` if the prior binding at `i`
            // was absent or incompatible, and invalidates any stale `k >= set_count`.
            for k in (i + 1)..MAX_BIND_GROUPS {
                if !prev_compat || k >= set_count { self.hw_bound[k] = None; }
            }
        }
    }

    #[inline]
    pub(crate) fn clear_verified_readonly_sets(&mut self) { self.verified_readonly_sets = [None; MAX_BIND_GROUPS]; }

    fn prepare_graphics_readonly_mask(&mut self) -> Option<u8> where L: PipelineLayoutRef<Group = G> {
        const { assert!(MAX_BIND_GROUPS <= u8::BITS as usize) };
        let set_count = self.active_layout.as_ref()?.set_count().min(MAX_BIND_GROUPS);
        let mut mask = 0u8;
        for i in 0..set_count {
            let SlotState::Bound { group, .. } = &self.staged[i] else { continue };
            if self.verified_readonly_sets[i] == Some((group.set_id(), group.alloc_id())) {
                mask |= 1u8 << i;
            } else if !group.is_read_only() {
                self.clear_verified_readonly_sets();
                return None;
            }
        }
        Some(mask)
    }

    fn record_graphics_verified_readonly(&mut self, skip_mask: u8) where L: PipelineLayoutRef<Group = G> {
        let Some(layout) = self.active_layout.as_ref() else { return };
        for i in 0..layout.set_count().min(MAX_BIND_GROUPS) {
            if (skip_mask & (1u8 << i)) != 0 { continue; }
            if let SlotState::Bound { group, .. } = &self.staged[i] {
                self.verified_readonly_sets[i] = Some((group.set_id(), group.alloc_id()));
            }
        }
    }

    fn validate_graphics_with<C>(&mut self, mut check: C) -> Result<Option<u8>, VulkanError>
    where L: PipelineLayoutRef<Group = G>, C: FnMut(&G) -> Result<(), VulkanError> {
        let readonly_mask = self.prepare_graphics_readonly_mask();
        let skip = readonly_mask.unwrap_or(0);
        let mut idx = 0usize;
        self.validate_active_with(|g| {
            let i = idx;
            idx += 1;
            if (skip & (1u8 << i)) != 0 { return Ok(()); }
            check(g)
        })?;
        Ok(readonly_mask)
    }

    #[cfg(test)]
    pub(crate) fn is_graphics_clean(&self) -> bool { self.graphics_clean }

    #[cfg(test)]
    pub(crate) fn flush_graphics_for_test<C, F>(&mut self, check: C, bind: F) -> Result<(), VulkanError>
    where
        L: PipelineLayoutRef<Group = G>,
        C: FnMut(&G) -> Result<(), VulkanError>,
        F: FnMut(&L, u32, &G, &[u32]),
    {
        if self.graphics_clean { return self.validate_vertex_slots(); }
        let readonly_mask = self.validate_graphics_with(check)?;
        self.flush_validated_with(bind);
        if let Some(mask) = readonly_mask { self.record_graphics_verified_readonly(mask); }
        self.graphics_clean = true;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn staged_dynamic_offsets_spilled(&self, slot: usize) -> Option<bool> {
        match &self.staged[slot] {
            SlotState::Bound { dynamic_offsets, .. } => Some(dynamic_offsets.spilled()),
            SlotState::Empty | SlotState::Invalid => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn hw_bound_dynamic_offsets_spilled(&self, slot: usize) -> Option<bool> {
        self.hw_bound[slot].as_ref().map(|bound| bound.dynamic_offsets.spilled())
    }
}

impl VkPassBindState {
    pub(crate) fn set_vk_bind_group(
        &mut self,
        device: &Arc<VulkanDeviceShared>,
        index: u32,
        group: Option<&VulkanBindGroup>,
        dynamic_offsets: &[u32],
    ) -> Result<(), VulkanError> {
        if let Some(g) = group {
            check_same_device(device, &g.inner.shared)?;
        }
        self.set_bind_group(index, group, dynamic_offsets)
    }
}

fn for_each_active_view(
    binds: &VkPassBindState,
    skip_mask: u8,
    mut f: impl FnMut(&VulkanTextureView, vk::ImageLayout),
) {
    let Some(layout) = binds.active_layout.as_ref() else { return };
    let set_count = layout.set_count().min(MAX_BIND_GROUPS);
    for (i, slot) in binds.staged[..set_count].iter().enumerate() {
        if (skip_mask & (1u8 << i)) != 0 { continue; }
        if let SlotState::Bound { group, .. } = slot {
            for (view, req_layout) in &group.inner.bound_view_layouts {
                f(view, *req_layout);
            }
        }
    }
}

pub(crate) fn flush_graphics(encoder: &mut VulkanCommandEncoder) -> Result<(), VulkanError> {
    if encoder.pass_binds.graphics_clean {
        return encoder.pass_binds.validate_vertex_slots();
    }
    let mut binds = core::mem::take(&mut encoder.pass_binds);
    let mut seen: SmallVec<SeenViewLayout, INLINE_SEEN_VIEW_LAYOUTS> = SmallVec::new();
    let res = match binds.validate_graphics_with(|group| pass::validate_graphics_group_views(encoder, group, &mut seen)) {
        Ok(readonly_mask) => {
            let mut dedup = binds.dedup;
            binds.flush_validated_with(|layout, slot, group, offsets| {
                // SAFETY: `encoder.active` is recording inside an active render pass; `layout`
                // and `group` belong to `encoder.shared` and are retained in `encoder.uses`.
                unsafe {
                    encoder.shared.raw.cmd_bind_descriptor_sets(
                        encoder.active, vk::PipelineBindPoint::GRAPHICS, layout.raw(), slot, &[group.raw()], offsets,
                    );
                }
                if dedup.retain_bind_group(&mut encoder.uses.bind_groups, group) {
                    encoder.note_bind_group_buffers(group, false);
                }
                encoder.record_cmd(1);
            });
            binds.dedup = dedup;
            let skip = readonly_mask.unwrap_or(0);
            for_each_active_view(&binds, skip, |view, req_layout| pass::record_graphics_view(encoder, view, req_layout));
            if let Some(mask) = readonly_mask { binds.record_graphics_verified_readonly(mask); }
            binds.graphics_clean = true;
            Ok(())
        }
        Err(err) => Err(err),
    };
    encoder.pass_binds = binds;
    res
}

pub(crate) fn flush_graphics_draw(encoder: &mut VulkanCommandEncoder, indexed: bool) -> bool {
    let res = if indexed { encoder.pass_binds.validate_index_buffer() } else { Ok(()) }
        .and_then(|()| flush_graphics(encoder));
    if let Err(err) = res {
        encoder.shared.error_hub.report_validation(err.to_string());
        return false;
    }
    true
}

pub(crate) fn flush_compute(encoder: &mut VulkanCommandEncoder) -> Result<(), VulkanError> {
    let mut binds = core::mem::take(&mut encoder.pass_binds);
    binds.graphics_clean = false;
    binds.clear_verified_readonly_sets();
    let mut seen: SmallVec<SeenViewLayout, INLINE_SEEN_VIEW_LAYOUTS> = SmallVec::new();
    let res = binds.validate_active_with(|group| pass::check_view_layout_conflicts(group, &mut seen));
    if res.is_ok() {
        for_each_active_view(&binds, 0, |view, req_layout| {
            let Some(tex) = view.texture() else { return };
            let range = pass::view_subresource_range(view);
            encoder.transition_subresources(&tex, range.0, range.1, range.2, range.3, state_for_layout(req_layout));
            pass::queue_general_post_pass_transition(encoder, tex, range, req_layout);
        });
        let mut dedup = binds.dedup;
        binds.flush_validated_with(|layout, slot, group, offsets| {
            // SAFETY: `encoder.active` is recording outside a render pass; `layout` and `group`
            // belong to `encoder.shared` and are retained in `encoder.uses`.
            unsafe {
                encoder.shared.raw.cmd_bind_descriptor_sets(
                    encoder.active, vk::PipelineBindPoint::COMPUTE, layout.raw(), slot, &[group.raw()], offsets,
                );
            }
            if dedup.retain_bind_group(&mut encoder.uses.bind_groups, group) {
                encoder.note_bind_group_buffers(group, true);
            }
            encoder.record_cmd(1);
        });
        binds.dedup = dedup;
    }
    encoder.pass_binds = binds;
    res
}

#[must_use]
pub(crate) fn texture_uses_to_vk_layout(
    state: TextureUses,
    is_depth_stencil: bool,
) -> Option<vk::ImageLayout> {
    let ignored = TextureUses::UNINITIALIZED
        | TextureUses::TRANSIENT
        | TextureUses::COMPLEX
        | TextureUses::UNKNOWN;
    let active = state - ignored;
    if active.is_empty() {
        return None;
    }
    if active.contains(TextureUses::PRESENT) {
        return (active == TextureUses::PRESENT).then_some(vk::ImageLayout::PRESENT_SRC_KHR);
    }
    if active == TextureUses::COPY_DST {
        return Some(vk::ImageLayout::TRANSFER_DST_OPTIMAL);
    }
    if active == TextureUses::COPY_SRC {
        return Some(vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
    }
    if active == TextureUses::COLOR_TARGET {
        return (!is_depth_stencil).then_some(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
    }
    let ds_bits = TextureUses::DEPTH_STENCIL_WRITE | TextureUses::DEPTH_STENCIL_READ;
    if active.intersects(ds_bits) && (active - ds_bits).is_empty() {
        return is_depth_stencil.then_some(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL);
    }
    if active == TextureUses::RESOURCE {
        return Some(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
    }
    Some(vk::ImageLayout::GENERAL)
}

/// Validates that `state` is permitted by `usage`, format kind, and swapchain backing, returning
/// the target `vk::ImageLayout` (`Ok(None)` when only ignored flags are present).
pub(crate) fn validate_texture_transition(
    state: TextureUses,
    usage: TextureUsages,
    is_depth_stencil: bool,
    is_swapchain: bool,
) -> Result<Option<vk::ImageLayout>, VulkanError> {
    if !TextureUses::all().contains(state) {
        return Err(VulkanError::InvalidArgument(
            "transition_resources texture state contains unknown bits",
        ));
    }
    let ignored = TextureUses::UNINITIALIZED
        | TextureUses::TRANSIENT
        | TextureUses::COMPLEX
        | TextureUses::UNKNOWN;
    let active = state - ignored;
    if active.is_empty() {
        return Ok(None);
    }
    if active.contains(TextureUses::PRESENT) && !is_swapchain {
        return Err(VulkanError::InvalidArgument(
            "transition_resources PRESENT requires a swapchain texture",
        ));
    }
    let mut required = TextureUsages::empty();
    if active.contains(TextureUses::COPY_SRC) {
        required |= TextureUsages::COPY_SRC;
    }
    if active.contains(TextureUses::COPY_DST) {
        required |= TextureUsages::COPY_DST;
    }
    if active.contains(TextureUses::RESOURCE) {
        required |= TextureUsages::TEXTURE_BINDING;
    }
    let ds_bits = TextureUses::DEPTH_STENCIL_READ | TextureUses::DEPTH_STENCIL_WRITE;
    if active.contains(TextureUses::COLOR_TARGET) || active.intersects(ds_bits) {
        required |= TextureUsages::RENDER_ATTACHMENT;
    }
    if active.intersects(
        TextureUses::STORAGE_READ_ONLY
            | TextureUses::STORAGE_WRITE_ONLY
            | TextureUses::STORAGE_READ_WRITE,
    ) {
        required |= TextureUsages::STORAGE_BINDING;
    }
    if active.contains(TextureUses::STORAGE_ATOMIC) {
        required |= TextureUsages::STORAGE_BINDING | TextureUsages::STORAGE_ATOMIC;
    }
    if !usage.contains(required) {
        return Err(VulkanError::InvalidArgument(
            "transition_resources requested TextureUses not permitted by texture usage",
        ));
    }
    if (active.contains(TextureUses::COLOR_TARGET) && is_depth_stencil)
        || (active.intersects(ds_bits) && !is_depth_stencil)
    {
        return Err(VulkanError::InvalidArgument(
            "transition_resources requested TextureUses incompatible with texture format",
        ));
    }
    texture_uses_to_vk_layout(state, is_depth_stencil).map(Some).ok_or(
        VulkanError::InvalidArgument(
            "transition_resources requested invalid TextureUses combination",
        ),
    )
}

pub(crate) fn transition_texture_selector(
    enc: &mut VulkanCommandEncoder,
    tex: &VulkanTexture,
    selector: Option<TextureSelector>,
    state: TextureUses,
) -> Result<(), VulkanError> {
    check_same_device(&enc.shared, &tex.inner.shared)?;
    let Some(layout) = validate_texture_transition(
        state,
        tex.usage(),
        tex.format().is_depth_stencil_format(),
        matches!(tex.inner.memory, TextureMemoryKind::Swapchain),
    )?
    else {
        return Ok(());
    };
    let (bm, mc, bl, lc) = match selector {
        Some(sel) => {
            if sel.mips.start > sel.mips.end
                || sel.mips.end > tex.mip_level_count()
                || sel.layers.start > sel.layers.end
                || sel.layers.end > tex.array_layer_count()
            {
                return Err(VulkanError::InvalidArgument(
                    "transition_resources texture selector out of bounds",
                ));
            }
            (
                sel.mips.start,
                sel.mips.end - sel.mips.start,
                sel.layers.start,
                sel.layers.end - sel.layers.start,
            )
        }
        None => (0, tex.mip_level_count(), 0, tex.array_layer_count()),
    };
    if tex.usage().contains(TextureUsages::TRANSIENT_ATTACHMENT) {
        // Render passes own transient attachment transitions; an explicit `UNDEFINED -> optimal`
        // barrier neither initializes contents nor is safe ahead of an earlier unsubmitted `Store`.
        return Ok(());
    }
    if mc > 0 && lc > 0 {
        enc.transition_subresources(tex, bm, mc, bl, lc, state_for_layout(layout));
    }
    Ok(())
}

/// Converts a WebGPU top-left-origin viewport into a Vulkan Y-flipped viewport
/// (`VK_KHR_maintenance1` / Vulkan 1.1+ negative height).
///
/// Preserves negative `x`/`y` origins used by offscreen effect/damage sub-passes while rejecting
/// non-finite parameters, non-positive extents, or out-of-range depth bounds.
pub(crate) fn flipped_viewport(
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    min_depth: f32,
    max_depth: f32,
) -> Result<vk::Viewport, VulkanError> {
    if !(x.is_finite()
        && y.is_finite()
        && width.is_finite()
        && height.is_finite()
        && min_depth.is_finite()
        && max_depth.is_finite())
    {
        return Err(VulkanError::InvalidArgument("viewport parameters must be finite"));
    }
    if width <= 0.0 || height <= 0.0 {
        return Err(VulkanError::InvalidArgument("viewport width and height must be positive"));
    }
    let flipped_y = y + height;
    if !flipped_y.is_finite() {
        return Err(VulkanError::InvalidArgument("viewport y + height overflowed"));
    }
    if !(0.0..=1.0).contains(&min_depth) || !(0.0..=1.0).contains(&max_depth) || min_depth > max_depth {
        return Err(VulkanError::InvalidArgument(
            "viewport depth bounds must satisfy 0.0 <= min_depth <= max_depth <= 1.0",
        ));
    }
    Ok(vk::Viewport { x, y: flipped_y, width, height: -height, min_depth, max_depth })
}
