//! Per-pass deferred descriptor set bind state (`PassBindState`) and Y-flipped Vulkan viewport
//! conversion (`flipped_viewport`).
//!
//! WebGPU permits calling `set_bind_group` before `set_pipeline`, overwriting or unbinding slots
//! before draw/dispatch, and retaining bind groups across pipeline switches whose layouts differ
//! in set count. Direct Vulkan requires a live `VkPipelineLayout` at `vkCmdBindDescriptorSets`
//! time and disturbs descriptor sets per Vulkan 1.3 §14.2.2, so this module stages slots on
//! `VulkanCommandEncoder` and flushes them lazily immediately before each draw or dispatch.

use std::sync::Arc;

use super::vk_ffi as vk;

use crate::types::{
    Extent3d, Origin3d, TextureAspect, TextureDimension, TextureFormat, TextureSelector,
    TextureUsages, TextureUses,
};

use super::command::VulkanCommandEncoder;
use super::descriptors::{VulkanBindGroup, VulkanPipelineLayout, VulkanTextureView};
use super::device::{VulkanDeviceShared, VulkanTexture};
use super::{
    VulkanError, check_same_device, state_for_layout, texture_aspect_flags, validate_buffer_span,
};

type SeenViewLayout = (usize, u32, u32, u32, u32, vk::ImageLayout);

pub(crate) const MAX_BIND_GROUPS: usize = 8;

/// Metadata for one dynamic uniform/storage buffer binding inside a `VulkanBindGroup`,
/// sorted by ascending `binding` number to match Vulkan 1.3 §14.2.7 `pDynamicOffsets` order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    fn validate_dynamic_offsets(&self, dynamic_offsets: &[u32]) -> Result<(), VulkanError>;
    fn is_compatible_with_slot(&self, layout: &Self::Layout, slot: usize) -> bool;
}

/// Trait abstracting a pipeline layout handle for `PassBindState` §14.2.2 compatibility checks.
pub(crate) trait PipelineLayoutRef: Clone {
    type Group: BindGroupRef<Layout = Self>;

    fn set_count(&self) -> usize;
    fn compatible_through(&self, other: &Self, set_index: usize) -> bool;
    fn compatible_for_push_constants(&self, other: &Self) -> bool;
}

impl BindGroupRef for VulkanBindGroup {
    type SetId = vk::DescriptorSet;
    type Layout = Arc<VulkanPipelineLayout>;

    #[inline]
    fn set_id(&self) -> vk::DescriptorSet {
        self.inner.raw
    }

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

    #[inline]
    fn set_count(&self) -> usize {
        self.set_layouts.len()
    }

    #[inline]
    fn compatible_through(&self, other: &Self, set_index: usize) -> bool {
        VulkanPipelineLayout::compatible_through(self, other, set_index)
    }

    #[inline]
    fn compatible_for_push_constants(&self, other: &Self) -> bool {
        VulkanPipelineLayout::compatible_for_push_constants(self, other)
    }
}

#[derive(Clone)]
pub(crate) enum SlotState<G> {
    Empty,
    Invalid,
    Bound { group: G, dynamic_offsets: Vec<u32> },
}

#[derive(Clone)]
struct HwBoundGroup<L, Id> {
    layout: L,
    set_id: Id,
    dynamic_offsets: Vec<u32>,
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
}

pub(crate) type VkPassBindState = PassBindState<Arc<VulkanPipelineLayout>, VulkanBindGroup>;

impl<L, G: BindGroupRef<Layout = L>> Default for PassBindState<L, G> {
    fn default() -> Self {
        Self::new()
    }
}

impl<L, G: BindGroupRef<Layout = L>> PassBindState<L, G> {
    pub(crate) fn new() -> Self {
        Self {
            active_layout: None,
            staged: core::array::from_fn(|_| SlotState::Empty),
            hw_bound: core::array::from_fn(|_| None),
        }
    }

    pub(crate) fn reset(&mut self) {
        self.active_layout = None;
        for slot in &mut self.staged {
            *slot = SlotState::Empty;
        }
        for bound in &mut self.hw_bound {
            *bound = None;
        }
    }

    pub(crate) fn set_pipeline_layout(&mut self, layout: L) {
        self.active_layout = Some(layout);
    }

    pub(crate) fn clear_pipeline_layout(&mut self) {
        self.active_layout = None;
    }

    pub(crate) fn active_layout(&self) -> Option<&L> {
        self.active_layout.as_ref()
    }

    pub(crate) fn poison_bind_group(&mut self, index: u32) -> Result<(), VulkanError> {
        let slot = usize::try_from(index)
            .ok()
            .filter(|&i| i < MAX_BIND_GROUPS)
            .ok_or(VulkanError::InvalidArgument("bind group index out of range"))?;
        self.staged[slot] = SlotState::Invalid;
        self.hw_bound[slot] = None;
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
            }
            Some(group) => {
                group.validate_dynamic_offsets(dynamic_offsets)?;
                self.staged[slot] = SlotState::Bound {
                    group: group.clone(),
                    dynamic_offsets: dynamic_offsets.to_vec(),
                };
            }
        }
        Ok(())
    }

    pub(crate) fn note_push_constants(&mut self, layout: &L)
    where
        L: PipelineLayoutRef<Group = G>,
    {
        for bound_slot in &mut self.hw_bound {
            if let Some(bound) = bound_slot.as_ref() {
                if !bound.layout.compatible_for_push_constants(layout) {
                    *bound_slot = None;
                }
            }
        }
    }

    pub(crate) fn validate_active_with<C>(&self, mut check: C) -> Result<(), VulkanError>
    where
        L: PipelineLayoutRef<Group = G>,
        C: FnMut(&G) -> Result<(), VulkanError>,
    {
        let Some(layout) = self.active_layout.as_ref() else {
            return Err(VulkanError::InvalidArgument("pipeline must be bound before draw or dispatch"));
        };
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
                SlotState::Bound { group, dynamic_offsets } => {
                    if !group.is_compatible_with_slot(layout, i) {
                        return Err(VulkanError::InvalidArgument("bind group layout is incompatible with active pipeline"));
                    }
                    group.validate_dynamic_offsets(dynamic_offsets)?;
                    check(group)?;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn flush_with<F>(&mut self, mut bind: F) -> Result<(), VulkanError>
    where
        L: PipelineLayoutRef<Group = G>,
        F: FnMut(&L, u32, &G, &[u32]),
    {
        self.validate_active_with(|_| Ok(()))?;
        let layout = self.active_layout.clone().expect("validated above");
        let set_count = layout.set_count();
        for i in 0..set_count {
            let SlotState::Bound { group, dynamic_offsets } = &self.staged[i] else {
                unreachable!("validated above");
            };
            let set_id = group.set_id();
            let already_bound = self.hw_bound[i].as_ref().is_some_and(|bound| {
                bound.set_id == set_id
                    && bound.dynamic_offsets == *dynamic_offsets
                    && bound.layout.compatible_through(&layout, i)
            });
            if already_bound {
                continue;
            }
            let prev_compat = self.hw_bound[i]
                .as_ref()
                .is_some_and(|bound| bound.layout.compatible_through(&layout, i));
            bind(&layout, i as u32, group, dynamic_offsets);
            self.hw_bound[i] = Some(HwBoundGroup {
                layout: layout.clone(),
                set_id,
                dynamic_offsets: dynamic_offsets.clone(),
            });
            // Vulkan 1.3 §14.2.2: binding set `i` disturbs all `k > i` if the prior binding at `i`
            // was absent or incompatible, and invalidates any stale `k >= set_count`.
            for k in (i + 1)..MAX_BIND_GROUPS {
                if !prev_compat || k >= set_count {
                    self.hw_bound[k] = None;
                }
            }
        }
        Ok(())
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

#[inline]
fn view_subresource_range(view: &VulkanTextureView) -> (u32, u32, u32, u32) {
    (
        view.inner.base_mip_level,
        view.inner.mip_level_count,
        view.inner.base_array_layer,
        view.inner.array_layer_count,
    )
}

fn check_view_layout_conflicts(
    group: &VulkanBindGroup,
    seen: &mut Vec<SeenViewLayout>,
) -> Result<(), VulkanError> {
    for (view, req_layout) in &group.inner.bound_view_layouts {
        let Some(tex) = view.texture() else { continue };
        let key = Arc::as_ptr(&tex.inner).addr();
        let (bm, mc, bl, lc) = view_subresource_range(view);
        let (me, le) = (bm.saturating_add(mc), bl.saturating_add(lc));
        if bm == me || bl == le {
            continue;
        }
        if seen.iter().any(|&(k, sbm, sme, sbl, sle, layout)| {
            k == key && bm < sme && sbm < me && bl < sle && sbl < le && layout != *req_layout
        }) {
            return Err(VulkanError::InvalidArgument(
                "conflicting image layouts required for overlapping bound texture subresources",
            ));
        }
        seen.push((key, bm, me, bl, le, *req_layout));
    }
    Ok(())
}

fn for_each_active_view(
    binds: &VkPassBindState,
    mut f: impl FnMut(&VulkanTextureView, vk::ImageLayout),
) {
    let Some(layout) = binds.active_layout.as_ref() else { return };
    let set_count = layout.set_count().min(MAX_BIND_GROUPS);
    for slot in &binds.staged[..set_count] {
        if let SlotState::Bound { group, .. } = slot {
            for (view, req_layout) in &group.inner.bound_view_layouts {
                f(view, *req_layout);
            }
        }
    }
}

fn queue_general_post_pass_transition(
    encoder: &mut VulkanCommandEncoder,
    tex: VulkanTexture,
    bm: u32,
    mc: u32,
    bl: u32,
    lc: u32,
    req_layout: vk::ImageLayout,
) {
    if req_layout == vk::ImageLayout::GENERAL
        && tex.usage().contains(TextureUsages::TEXTURE_BINDING)
    {
        encoder.pending_post_pass_transitions.push((tex, bm, mc, bl, lc));
    }
}

pub(crate) fn flush_graphics(encoder: &mut VulkanCommandEncoder) -> Result<(), VulkanError> {
    let mut binds = core::mem::take(&mut encoder.pass_binds);
    let mut seen = Vec::new();
    let res = binds
        .validate_active_with(|group| {
            check_view_layout_conflicts(group, &mut seen)?;
            for (view, req_layout) in &group.inner.bound_view_layouts {
                let Some(tex) = view.texture() else { continue };
                let key = Arc::as_ptr(&tex.inner).addr();
                let (bm, mc, bl, lc) = view_subresource_range(view);
                for mip in bm..bm.saturating_add(mc) {
                    for layer in bl..bl.saturating_add(lc) {
                        if let Some((_, _, current)) = encoder.local_images.get(&(key, mip, layer)) {
                            if current.layout != *req_layout {
                                return Err(VulkanError::InvalidArgument(
                                    "bound texture subresource is in an incompatible layout for render pass",
                                ));
                            }
                        }
                    }
                }
            }
            Ok(())
        })
        .and_then(|()| {
            binds.flush_with(|layout, slot, group, offsets| {
                // SAFETY: `encoder.active` is recording inside an active render pass; `layout`
                // and `group` belong to `encoder.shared` and are retained in `encoder.uses`.
                unsafe {
                    encoder.shared.raw.cmd_bind_descriptor_sets(
                        encoder.active,
                        vk::PipelineBindPoint::GRAPHICS,
                        layout.raw(),
                        slot,
                        &[group.raw()],
                        offsets,
                    );
                }
                encoder.uses.bind_groups.push(group.clone());
                encoder.record_cmd(1);
            })?;
            for_each_active_view(&binds, |view, req_layout| {
                let Some(tex) = view.texture() else { return };
                let (key, req) = (Arc::as_ptr(&tex.inner).addr(), state_for_layout(req_layout));
                let (bm, mc, bl, lc) = view_subresource_range(view);
                for mip in bm..bm.saturating_add(mc) {
                    for layer in bl..bl.saturating_add(lc) {
                        let entry = encoder
                            .local_images
                            .entry((key, mip, layer))
                            .or_insert_with(|| (tex.clone(), req, req));
                        entry.2.stage |= req.stage;
                        entry.2.access |= req.access;
                    }
                }
                queue_general_post_pass_transition(encoder, tex, bm, mc, bl, lc, req_layout);
            });
            Ok(())
        });
    encoder.pass_binds = binds;
    res
}

pub(crate) fn flush_compute(encoder: &mut VulkanCommandEncoder) -> Result<(), VulkanError> {
    let mut binds = core::mem::take(&mut encoder.pass_binds);
    let mut seen = Vec::new();
    let res = binds
        .validate_active_with(|group| check_view_layout_conflicts(group, &mut seen))
        .and_then(|()| {
            for_each_active_view(&binds, |view, req_layout| {
                let Some(tex) = view.texture() else { return };
                let (bm, mc, bl, lc) = view_subresource_range(view);
                encoder.transition_subresources(&tex, bm, mc, bl, lc, state_for_layout(req_layout));
                queue_general_post_pass_transition(encoder, tex, bm, mc, bl, lc, req_layout);
            });
            binds.flush_with(|layout, slot, group, offsets| {
                // SAFETY: `encoder.active` is recording outside a render pass; `layout` and `group`
                // belong to `encoder.shared` and are retained in `encoder.uses`.
                unsafe {
                    encoder.shared.raw.cmd_bind_descriptor_sets(
                        encoder.active,
                        vk::PipelineBindPoint::COMPUTE,
                        layout.raw(),
                        slot,
                        &[group.raw()],
                        offsets,
                    );
                }
                encoder.uses.bind_groups.push(group.clone());
                encoder.record_cmd(1);
            })
        });
    encoder.pass_binds = binds;
    res
}

/// Validates a buffer-image copy against Vulkan single-sample (`VUID-00179`), single-aspect
/// (`VUID-00212`), non-zero-extent (`VUID-06659`), and bounds (`VUID-01700`) rules.
///
/// Returns `Ok(None)` when any extent dimension is zero after validating metadata, bounds,
/// `buffer_offset`, and non-zero `bytes_per_row` block alignment.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_buf_img_copy_checked(
    buf_size: u64,
    buffer_offset: u64,
    bytes_per_row: u32,
    rows_per_image: u32,
    tex: &VulkanTexture,
    mip_level: u32,
    origin: Origin3d,
    extent: Extent3d,
    aspect: TextureAspect,
) -> Result<Option<vk::BufferImageCopy>, VulkanError> {
    if tex.sample_count() != 1 {
        return Err(VulkanError::InvalidArgument(
            "cannot copy between a buffer and a multisampled texture",
        ));
    }
    let format = tex.format();
    match aspect {
        TextureAspect::All => {
            if format.is_combined_depth_stencil_format() || format.is_multi_planar_format() {
                return Err(VulkanError::InvalidArgument(
                    "buffer-image copy requires a single aspect for combined depth-stencil or multi-planar formats",
                ));
            }
        }
        TextureAspect::DepthOnly if !format.has_depth_aspect() => {
            return Err(VulkanError::InvalidArgument(
                "DepthOnly copy requires a texture format with a depth aspect",
            ));
        }
        TextureAspect::StencilOnly if !format.has_stencil_aspect() => {
            return Err(VulkanError::InvalidArgument(
                "StencilOnly copy requires a texture format with a stencil aspect",
            ));
        }
        TextureAspect::Plane0 | TextureAspect::Plane1 | TextureAspect::Plane2
            if format.aspect_specific_format(aspect).is_none() =>
        {
            return Err(VulkanError::InvalidArgument(
                "planar copy aspect is not valid for texture format",
            ));
        }
        _ => {}
    }
    let aspect_key = if matches!(aspect, TextureAspect::All)
        && matches!(
            format,
            TextureFormat::Depth16Unorm | TextureFormat::Depth32Float | TextureFormat::Stencil8
        ) {
        None
    } else {
        Some(aspect)
    };
    let Some(block_bytes) = format.block_copy_size(aspect_key).filter(|&b| b > 0) else {
        return Err(VulkanError::InvalidArgument(
            "texture format and aspect cannot be copied to or from a buffer",
        ));
    };
    if mip_level >= tex.mip_level_count() {
        return Err(VulkanError::InvalidArgument("copy mip_level out of bounds"));
    }
    let is_3d = tex.inner.dimension == TextureDimension::D3;
    let mip_ext = tex.extent().mip_level_size(mip_level, tex.inner.dimension);
    let z_limit = if is_3d { mip_ext.depth_or_array_layers } else { tex.array_layer_count() };
    if origin.x.checked_add(extent.width).is_none_or(|e| e > mip_ext.width)
        || origin.y.checked_add(extent.height).is_none_or(|e| e > mip_ext.height)
        || origin.z.checked_add(extent.depth_or_array_layers).is_none_or(|e| e > z_limit)
    {
        return Err(VulkanError::InvalidArgument("copy texture extent out of bounds"));
    }
    let (bw, bh) = format.block_dimensions();
    if !origin.x.is_multiple_of(bw)
        || !origin.y.is_multiple_of(bh)
        || !extent.width.is_multiple_of(bw)
        || !extent.height.is_multiple_of(bh)
    {
        return Err(VulkanError::InvalidArgument(
            "copy origin or extent is not aligned to texture block dimensions",
        ));
    }
    if extent.width == 0 || extent.height == 0 || extent.depth_or_array_layers == 0 {
        if buffer_offset > buf_size {
            return Err(VulkanError::InvalidArgument("buffer copy range out of bounds"));
        }
        if bytes_per_row != 0 && !bytes_per_row.is_multiple_of(block_bytes) {
            return Err(VulkanError::InvalidArgument("invalid bytes_per_row for texture format"));
        }
        return Ok(None);
    }
    let row_blocks = u64::from(extent.width / bw);
    let min_row_bytes = row_blocks
        .checked_mul(u64::from(block_bytes))
        .ok_or(VulkanError::InvalidArgument("copy row byte size overflowed"))?;
    let row_stride = if bytes_per_row == 0 {
        min_row_bytes
    } else if u64::from(bytes_per_row) < min_row_bytes || !bytes_per_row.is_multiple_of(block_bytes)
    {
        return Err(VulkanError::InvalidArgument("invalid bytes_per_row for texture format"));
    } else {
        u64::from(bytes_per_row)
    };
    let rows_in_blocks = u64::from(extent.height / bh);
    let (img_rows_blocks, buffer_image_height) = if rows_per_image == 0 {
        (rows_in_blocks, 0u32)
    } else if u64::from(rows_per_image) < rows_in_blocks {
        return Err(VulkanError::InvalidArgument(
            "rows_per_image is smaller than copy height in blocks",
        ));
    } else {
        let height_texels = rows_per_image
            .checked_mul(bh)
            .ok_or(VulkanError::InvalidArgument("rows_per_image overflowed"))?;
        (u64::from(rows_per_image), height_texels)
    };
    let slices = u64::from(extent.depth_or_array_layers);
    let last_slice_bytes = (rows_in_blocks - 1)
        .checked_mul(row_stride)
        .and_then(|v| v.checked_add(min_row_bytes))
        .ok_or(VulkanError::InvalidArgument("buffer copy range overflowed"))?;
    let total_bytes = if slices == 1 {
        last_slice_bytes
    } else {
        (slices - 1)
            .checked_mul(img_rows_blocks)
            .and_then(|v| v.checked_mul(row_stride))
            .and_then(|v| v.checked_add(last_slice_bytes))
            .ok_or(VulkanError::InvalidArgument("buffer copy range overflowed"))?
    };
    validate_buffer_span(buf_size, buffer_offset, total_bytes)?;
    let buffer_row_length = if bytes_per_row > 0 {
        (bytes_per_row / block_bytes)
            .checked_mul(bw)
            .ok_or(VulkanError::InvalidArgument("bytes_per_row overflowed buffer_row_length"))?
    } else {
        0
    };
    let offset_i32 = |v: u32| {
        i32::try_from(v).map_err(|_| VulkanError::InvalidArgument("copy origin out of range"))
    };
    Ok(Some(vk::BufferImageCopy {
        buffer_offset,
        buffer_row_length,
        buffer_image_height,
        image_subresource: vk::ImageSubresourceLayers {
            aspect_mask: texture_aspect_flags(format, aspect),
            mip_level,
            base_array_layer: if is_3d { 0 } else { origin.z },
            layer_count: if is_3d { 1 } else { extent.depth_or_array_layers },
        },
        image_offset: vk::Offset3D {
            x: offset_i32(origin.x)?,
            y: offset_i32(origin.y)?,
            z: if is_3d { offset_i32(origin.z)? } else { 0 },
        },
        image_extent: vk::Extent3D {
            width: extent.width,
            height: extent.height,
            depth: if is_3d { extent.depth_or_array_layers } else { 1 },
        },
    }))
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

pub(crate) fn transition_texture_selector(
    enc: &mut VulkanCommandEncoder,
    tex: &VulkanTexture,
    selector: Option<TextureSelector>,
    state: TextureUses,
) -> Result<(), VulkanError> {
    check_same_device(&enc.shared, &tex.inner.shared)?;
    let Some(layout) = texture_uses_to_vk_layout(state, tex.format().is_depth_stencil_format())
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
